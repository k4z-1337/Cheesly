use crate::hardware::detect_hardware;
use crate::uci::{parse_bestmove_line, parse_info_line};
use cheesly_core::Board;
use cheesly_protocol::{
    AnalysisLine, AvailableEngineInfo, EngineInfoResponse, HardwareInfo, WdlScore,
};
use chrono::Utc;
use dashmap::DashMap;
use lru::LruCache;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, VecDeque};
use std::fs::OpenOptions;
use std::io::Write;
use std::num::NonZeroUsize;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use thiserror::Error;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::{mpsc, watch, Mutex as AsyncMutex, Semaphore};
use tracing::{debug, error, info, warn};

const ENGINE_LOG_RING_CAP: usize = 250;
const ENGINE_LOG_MAX_BYTES: u64 = 10 * 1024 * 1024; // 10 MiB before rotation

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EngineLogEntry {
    pub timestamp: String,
    pub event: String,
    pub worker_id: Option<usize>,
    pub request_id: Option<String>,
    pub fen: Option<String>,
    pub depth_req: Option<u8>,
    pub multipv_req: Option<u8>,
    pub time_limit_ms: Option<u64>,
    pub queue_wait_ms: Option<u64>,
    pub elapsed_ms: Option<u64>,
    pub final_depth: Option<u8>,
    pub best_move: Option<String>,
    pub eval_cp: Option<i32>,
    pub mate: Option<i32>,
    pub nodes: Option<u64>,
    pub nps: Option<u64>,
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stderr_tail: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct EngineLogCounters {
    pub ok_count: u64,
    pub cache_hit_count: u64,
    pub cancel_count: u64,
    pub timeout_count: u64,
    pub error_count: u64,
    pub stderr_lines: u64,
    pub respawn_count: u64,
}

struct EngineDebugLogger {
    log_path: Option<PathBuf>,
    ring: Mutex<VecDeque<EngineLogEntry>>,
    file_lock: Mutex<()>,
    ok_count: AtomicU64,
    cache_hit_count: AtomicU64,
    cancel_count: AtomicU64,
    timeout_count: AtomicU64,
    error_count: AtomicU64,
    stderr_lines: AtomicU64,
    respawn_count: AtomicU64,
}

impl EngineDebugLogger {
    fn new(log_path: Option<PathBuf>) -> Arc<Self> {
        if let Some(ref p) = log_path {
            if let Some(parent) = p.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
        }
        Arc::new(Self {
            log_path,
            ring: Mutex::new(VecDeque::with_capacity(ENGINE_LOG_RING_CAP)),
            file_lock: Mutex::new(()),
            ok_count: AtomicU64::new(0),
            cache_hit_count: AtomicU64::new(0),
            cancel_count: AtomicU64::new(0),
            timeout_count: AtomicU64::new(0),
            error_count: AtomicU64::new(0),
            stderr_lines: AtomicU64::new(0),
            respawn_count: AtomicU64::new(0),
        })
    }

    fn record(&self, entry: EngineLogEntry) {
        match entry.event.as_str() {
            "analysis_ok" => {
                self.ok_count.fetch_add(1, Ordering::Relaxed);
            }
            "analysis_cache_hit" => {
                self.cache_hit_count.fetch_add(1, Ordering::Relaxed);
            }
            "analysis_cancelled" => {
                self.cancel_count.fetch_add(1, Ordering::Relaxed);
            }
            "analysis_timeout" => {
                self.timeout_count.fetch_add(1, Ordering::Relaxed);
            }
            "analysis_error" | "worker_drain_failed" => {
                self.error_count.fetch_add(1, Ordering::Relaxed);
            }
            "worker_stderr" => {
                self.stderr_lines.fetch_add(1, Ordering::Relaxed);
            }
            "worker_respawn" => {
                self.respawn_count.fetch_add(1, Ordering::Relaxed);
            }
            _ => {}
        }

        if let Some(ref path) = self.log_path {
            if let Ok(line) = serde_json::to_string(&entry) {
                let _g = self.file_lock.lock();
                if let Ok(meta) = std::fs::metadata(path) {
                    if meta.len() >= ENGINE_LOG_MAX_BYTES {
                        let p1 = PathBuf::from(format!("{}.1", path.display()));
                        let p2 = PathBuf::from(format!("{}.2", path.display()));
                        let _ = std::fs::remove_file(&p2);
                        let _ = std::fs::rename(&p1, &p2);
                        let _ = std::fs::rename(path, &p1);
                    }
                }
                if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(path) {
                    let _ = writeln!(f, "{line}");
                }
            }
        }

        let mut ring = self.ring.lock();
        if ring.len() >= ENGINE_LOG_RING_CAP {
            ring.pop_front();
        }
        ring.push_back(entry);
    }

    fn recent(&self, limit: usize, only_errors: bool) -> Vec<EngineLogEntry> {
        let ring = self.ring.lock();
        let iter = ring.iter().rev().filter(|e| {
            if !only_errors {
                true
            } else {
                matches!(
                    e.event.as_str(),
                    "analysis_timeout"
                        | "analysis_error"
                        | "worker_stderr"
                        | "worker_drain_failed"
                        | "worker_respawn"
                )
            }
        });
        let mut out: Vec<EngineLogEntry> = iter
            .take(limit.clamp(1, ENGINE_LOG_RING_CAP))
            .cloned()
            .collect();
        out.reverse();
        out
    }

    fn counters(&self) -> EngineLogCounters {
        EngineLogCounters {
            ok_count: self.ok_count.load(Ordering::Relaxed),
            cache_hit_count: self.cache_hit_count.load(Ordering::Relaxed),
            cancel_count: self.cancel_count.load(Ordering::Relaxed),
            timeout_count: self.timeout_count.load(Ordering::Relaxed),
            error_count: self.error_count.load(Ordering::Relaxed),
            stderr_lines: self.stderr_lines.load(Ordering::Relaxed),
            respawn_count: self.respawn_count.load(Ordering::Relaxed),
        }
    }
}

#[derive(Debug, Error)]
pub enum EngineError {
    #[error("Invalid FEN: {0}")]
    InvalidFen(String),
    #[error("Engine queue is full (backpressure active); retry shortly")]
    QueueFull,
    #[error("Engine process error: {0}")]
    Process(String),
    #[error("Analysis cancelled")]
    Cancelled,
    #[error("Analysis timed out")]
    Timeout,
    #[error("Engine pool shut down")]
    Shutdown,
}

#[derive(Debug, Clone)]
pub struct EnginePoolConfig {
    pub engine_path: PathBuf,
    pub max_instances: usize,
    pub threads_per_instance: usize,
    pub hash_mb_per_instance: usize,
    pub max_queue: usize,
    pub max_depth: u8,
    pub max_multipv: u8,
    pub max_time_ms: u64,
    pub infinite_max_seconds: u64,
    pub recycle_after_jobs: u64,
    pub cache_capacity: usize,
    pub cache_ttl_seconds: u64,
    /// Optional path to rotating JSONL engine debug log (e.g. `/var/log/cheesly/engine-debug.jsonl`).
    pub debug_log_path: Option<PathBuf>,
}

impl EnginePoolConfig {
    /// Adjusts thread count and instance count so simultaneous UCI engine instances
    /// never oversubscribe the host CPU (never gives every instance all CPU threads).
    pub fn normalized_for_hardware(mut self, hw: &HardwareInfo) -> Self {
        let logical = hw.logical_threads.max(1);
        self.max_instances = self.max_instances.clamp(1, logical);

        // Leave headroom for OS/HTTP/DB when logical_threads >= 4
        let cpu_budget = if logical >= 4 {
            (logical * 3) / 4
        } else {
            logical
        }
        .max(1);

        let max_safe_threads_per_inst = (cpu_budget / self.max_instances).max(1);
        if self.threads_per_instance > max_safe_threads_per_inst {
            warn!(
                requested = self.threads_per_instance,
                capped = max_safe_threads_per_inst,
                instances = self.max_instances,
                logical_threads = logical,
                "Capping engine threads per instance to prevent CPU oversubscription"
            );
            self.threads_per_instance = max_safe_threads_per_inst;
        }
        self.threads_per_instance = self.threads_per_instance.max(1);

        // Ensure total hash stays well below available RAM
        let max_total_hash_mb = (hw.total_memory_mb / 4).max(128) as usize;
        let max_hash_per_inst = (max_total_hash_mb / self.max_instances).clamp(16, 4096);
        if self.hash_mb_per_instance > max_hash_per_inst {
            self.hash_mb_per_instance = max_hash_per_inst;
        }
        self.hash_mb_per_instance = self.hash_mb_per_instance.max(16);

        self.max_depth = self.max_depth.clamp(1, 35);
        self.max_multipv = self.max_multipv.clamp(1, 5);
        self.max_time_ms = self.max_time_ms.clamp(250, 60_000);
        self.max_queue = self.max_queue.clamp(4, 512);
        self.recycle_after_jobs = self.recycle_after_jobs.max(10);
        self
    }
}

#[derive(Debug, Clone)]
pub struct AnalysisJob {
    pub request_id: String,
    pub fen: String,
    pub depth: u8,
    pub multipv: u8,
    pub time_limit_ms: Option<u64>,
    pub infinite: bool,
}

#[derive(Debug, Clone)]
pub struct AnalysisUpdate {
    pub request_id: String,
    pub depth: u8,
    pub seldepth: u8,
    pub multipv: u8,
    pub best_move: String,
    pub ponder: Option<String>,
    pub evaluation_cp: Option<i32>,
    pub mate: Option<i32>,
    pub wdl: Option<WdlScore>,
    pub nodes: u64,
    pub nps: u64,
    pub time_ms: u64,
    pub hashfull: Option<u16>,
    pub tbhits: Option<u64>,
    pub principal_variation: Vec<String>,
    pub is_final: bool,
    pub cached: bool,
}

#[derive(Debug, Clone)]
pub struct PoolStats {
    pub total_instances: usize,
    pub busy_instances: usize,
    pub queued_requests: usize,
    pub completed_analyses: u64,
    pub cache_hits: u64,
    pub cache_entries: usize,
}

#[derive(Debug, Clone)]
struct CachedAnalysis {
    lines: Vec<AnalysisLine>,
    best_move: String,
    ponder: Option<String>,
    inserted_at: Instant,
}

struct EngineProcess {
    worker_id: usize,
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    stderr_tail: Arc<Mutex<VecDeque<String>>>,
    engine_name: String,
    engine_author: String,
    jobs_completed: u64,
    last_multipv: u8,
    corrupted: bool,
    spawned_at: Instant,
}

impl EngineProcess {
    async fn spawn(
        worker_id: usize,
        cfg: &EnginePoolConfig,
        logger: &Arc<EngineDebugLogger>,
    ) -> Result<Self, EngineError> {
        let mut cmd = Command::new(&cfg.engine_path);
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        let mut child = cmd.spawn().map_err(|e| {
            EngineError::Process(format!(
                "failed to spawn UCI engine at '{}': {e}",
                cfg.engine_path.display()
            ))
        })?;

        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| EngineError::Process("missing stdin pipe".into()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| EngineError::Process("missing stdout pipe".into()))?;
        let stderr_tail = Arc::new(Mutex::new(VecDeque::with_capacity(32)));

        // Continuously drain child `stderr` so the pipe NEVER fills/blocks and any engine panic
        // or warning is captured immediately into both journalctl and the structured debug log!
        if let Some(stderr) = child.stderr.take() {
            let tail_clone = stderr_tail.clone();
            let log_clone = logger.clone();
            tokio::spawn(async move {
                let mut reader = BufReader::new(stderr);
                let mut buf = String::new();
                while let Ok(n) = reader.read_line(&mut buf).await {
                    if n == 0 {
                        break;
                    }
                    let trimmed = buf.trim().to_string();
                    buf.clear();
                    if trimmed.is_empty() {
                        continue;
                    }
                    warn!(worker_id, stderr = %trimmed, "UCI engine stderr");
                    {
                        let mut q = tail_clone.lock();
                        if q.len() >= 30 {
                            q.pop_front();
                        }
                        q.push_back(trimmed.clone());
                    }
                    log_clone.record(EngineLogEntry {
                        timestamp: Utc::now().to_rfc3339(),
                        event: "worker_stderr".into(),
                        worker_id: Some(worker_id),
                        request_id: None,
                        fen: None,
                        depth_req: None,
                        multipv_req: None,
                        time_limit_ms: None,
                        queue_wait_ms: None,
                        elapsed_ms: None,
                        final_depth: None,
                        best_move: None,
                        eval_cp: None,
                        mate: None,
                        nodes: None,
                        nps: None,
                        error: Some(trimmed),
                        stderr_tail: Vec::new(),
                    });
                }
            });
        }

        let mut proc = Self {
            worker_id,
            child,
            stdin,
            stdout: BufReader::new(stdout),
            stderr_tail,
            engine_name: "Cheesly Engine".into(),
            engine_author: "Cheesly Contributors".into(),
            jobs_completed: 0,
            last_multipv: 1,
            corrupted: false,
            spawned_at: Instant::now(),
        };

        proc.send_cmd("uci").await?;
        let deadline = tokio::time::sleep(Duration::from_secs(10));
        tokio::pin!(deadline);
        let mut line = String::new();
        loop {
            line.clear();
            tokio::select! {
                _ = &mut deadline => {
                    return Err(EngineError::Process("timeout waiting for uciok".into()));
                }
                res = proc.stdout.read_line(&mut line) => {
                    let n = res.map_err(|e| EngineError::Process(e.to_string()))?;
                    if n == 0 {
                        return Err(EngineError::Process("engine exited before uciok".into()));
                    }
                    let t = line.trim();
                    if let Some(name) = t.strip_prefix("id name ") {
                        proc.engine_name = name.trim().to_string();
                    } else if let Some(author) = t.strip_prefix("id author ") {
                        proc.engine_author = author.trim().to_string();
                    } else if t == "uciok" {
                        break;
                    }
                }
            }
        }

        // Configure persistent engine options
        proc.send_cmd(&format!(
            "setoption name Threads value {}",
            cfg.threads_per_instance
        ))
        .await?;
        proc.send_cmd(&format!(
            "setoption name Hash value {}",
            cfg.hash_mb_per_instance
        ))
        .await?;
        proc.send_cmd("setoption name UCI_ShowWDL value true")
            .await?;
        proc.send_cmd("setoption name MultiPV value 1").await?;
        proc.wait_ready().await?;

        info!(
            worker_id,
            engine = %proc.engine_name,
            threads = cfg.threads_per_instance,
            hash_mb = cfg.hash_mb_per_instance,
            "Persistent UCI engine worker ready"
        );
        Ok(proc)
    }

    async fn send_cmd(&mut self, cmd: &str) -> Result<(), EngineError> {
        self.stdin
            .write_all(cmd.as_bytes())
            .await
            .map_err(|e| EngineError::Process(format!("stdin write failed: {e}")))?;
        self.stdin
            .write_all(b"\n")
            .await
            .map_err(|e| EngineError::Process(format!("stdin newline failed: {e}")))?;
        self.stdin
            .flush()
            .await
            .map_err(|e| EngineError::Process(format!("stdin flush failed: {e}")))?;
        Ok(())
    }

    async fn wait_ready(&mut self) -> Result<(), EngineError> {
        self.send_cmd("isready").await?;
        let mut line = String::new();
        let timeout = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                line.clear();
                let n = self
                    .stdout
                    .read_line(&mut line)
                    .await
                    .map_err(|e| EngineError::Process(e.to_string()))?;
                if n == 0 {
                    return Err(EngineError::Process("engine EOF during isready".into()));
                }
                if line.trim() == "readyok" {
                    return Ok(());
                }
            }
        });
        timeout
            .await
            .map_err(|_| EngineError::Process("engine timed out waiting for readyok".into()))?
    }

    fn is_alive(&mut self) -> bool {
        !self.corrupted && matches!(self.child.try_wait(), Ok(None))
    }

    fn recent_stderr(&self) -> Vec<String> {
        self.stderr_tail.lock().iter().cloned().collect()
    }

    async fn shutdown(mut self) {
        let _ = self.send_cmd("quit").await;
        let _ = tokio::time::timeout(Duration::from_secs(2), self.child.wait()).await;
        let _ = self.child.kill().await;
    }
}

struct WorkerSlot {
    id: usize,
    inner: AsyncMutex<Option<EngineProcess>>,
}

pub struct EnginePool {
    config: EnginePoolConfig,
    hardware: HardwareInfo,
    engine_name: parking_lot::RwLock<String>,
    engine_author: parking_lot::RwLock<String>,
    workers: Vec<Arc<WorkerSlot>>,
    worker_permits: Arc<Semaphore>,
    queue_permits: Arc<Semaphore>,
    busy_instances: AtomicUsize,
    queued_requests: AtomicUsize,
    completed_analyses: AtomicU64,
    cache_hits: AtomicU64,
    cache: Mutex<LruCache<String, CachedAnalysis>>,
    active_cancellations: DashMap<String, watch::Sender<bool>>,
    debug_logger: Arc<EngineDebugLogger>,
}

impl EnginePool {
    pub async fn new(raw_config: EnginePoolConfig) -> Result<Arc<Self>, EngineError> {
        let hardware = detect_hardware();
        let config = raw_config.normalized_for_hardware(&hardware);
        let debug_logger = EngineDebugLogger::new(config.debug_log_path.clone());

        let mut workers = Vec::with_capacity(config.max_instances);
        let mut engine_name = "Cheesly Engine".to_string();
        let mut engine_author = "Cheesly Contributors".to_string();

        for i in 0..config.max_instances {
            let proc = EngineProcess::spawn(i, &config, &debug_logger).await?;
            if i == 0 {
                engine_name = proc.engine_name.clone();
                engine_author = proc.engine_author.clone();
            }
            workers.push(Arc::new(WorkerSlot {
                id: i,
                inner: AsyncMutex::new(Some(proc)),
            }));
        }

        let cache_cap = NonZeroUsize::new(config.cache_capacity.max(64)).unwrap();

        Ok(Arc::new(Self {
            worker_permits: Arc::new(Semaphore::new(config.max_instances)),
            queue_permits: Arc::new(Semaphore::new(config.max_instances + config.max_queue)),
            config,
            hardware,
            engine_name: parking_lot::RwLock::new(engine_name),
            engine_author: parking_lot::RwLock::new(engine_author),
            workers,
            busy_instances: AtomicUsize::new(0),
            queued_requests: AtomicUsize::new(0),
            completed_analyses: AtomicU64::new(0),
            cache_hits: AtomicU64::new(0),
            cache: Mutex::new(LruCache::new(cache_cap)),
            active_cancellations: DashMap::new(),
            debug_logger,
        }))
    }

    pub fn recent_logs(&self, limit: usize, only_errors: bool) -> Vec<EngineLogEntry> {
        self.debug_logger.recent(limit, only_errors)
    }

    pub fn log_counters(&self) -> EngineLogCounters {
        self.debug_logger.counters()
    }

    pub fn debug_log_path(&self) -> Option<String> {
        self.config
            .debug_log_path
            .as_ref()
            .map(|p| p.display().to_string())
    }

    pub fn engine_info(&self) -> EngineInfoResponse {
        EngineInfoResponse {
            engine_name: self.engine_name.read().clone(),
            engine_author: self.engine_author.read().clone(),
            binary_path: self.config.engine_path.display().to_string(),
            configured_instances: self.config.max_instances,
            threads_per_instance: self.config.threads_per_instance,
            hash_mb_per_instance: self.config.hash_mb_per_instance,
            max_depth: self.config.max_depth,
            max_multipv: self.config.max_multipv,
            max_time_ms: self.config.max_time_ms,
            hardware: self.hardware.clone(),
            available_engines: Vec::new(),
        }
    }

    pub fn summary(&self, id: &str) -> AvailableEngineInfo {
        AvailableEngineInfo {
            id: id.to_string(),
            name: self.engine_name.read().clone(),
            author: self.engine_author.read().clone(),
            configured_instances: self.config.max_instances,
            threads_per_instance: self.config.threads_per_instance,
            hash_mb_per_instance: self.config.hash_mb_per_instance,
            ready: self.is_ready(),
        }
    }

    pub fn stats(&self) -> PoolStats {
        PoolStats {
            total_instances: self.workers.len(),
            busy_instances: self.busy_instances.load(Ordering::Relaxed),
            queued_requests: self.queued_requests.load(Ordering::Relaxed),
            completed_analyses: self.completed_analyses.load(Ordering::Relaxed),
            cache_hits: self.cache_hits.load(Ordering::Relaxed),
            cache_entries: self.cache.lock().len(),
        }
    }

    pub fn is_ready(&self) -> bool {
        !self.workers.is_empty()
    }

    /// Cancels an active or queued analysis request by `request_id`.
    pub fn cancel(&self, request_id: &str) -> bool {
        if let Some(entry) = self.active_cancellations.get(request_id) {
            let _ = entry.value().send(true);
            true
        } else {
            false
        }
    }

    /// Forces all persistent engine workers to recycle cleanly on next use (e.g. after binary upgrade).
    pub async fn recycle_all(&self) -> Result<(), EngineError> {
        for slot in &self.workers {
            let mut guard = slot.inner.lock().await;
            if let Some(old) = guard.take() {
                old.shutdown().await;
            }
            let fresh = EngineProcess::spawn(slot.id, &self.config, &self.debug_logger).await?;
            if slot.id == 0 {
                *self.engine_name.write() = fresh.engine_name.clone();
                *self.engine_author.write() = fresh.engine_author.clone();
            }
            *guard = Some(fresh);
        }
        self.cache.lock().clear();
        Ok(())
    }

    /// Runs a position analysis, streaming progressive depth evaluations into `tx`.
    pub async fn analyze_stream(
        self: &Arc<Self>,
        job: AnalysisJob,
        tx: mpsc::Sender<AnalysisUpdate>,
    ) -> Result<Vec<AnalysisLine>, EngineError> {
        // Strict server-side FEN validation before touching any engine process!
        let board =
            Board::from_fen(&job.fen).map_err(|e| EngineError::InvalidFen(e.to_string()))?;

        let depth = job.depth.clamp(1, self.config.max_depth);
        let multipv = job.multipv.clamp(1, self.config.max_multipv);
        let time_limit_ms = if job.infinite {
            None
        } else {
            Some(
                job.time_limit_ms
                    .unwrap_or(3000)
                    .clamp(100, self.config.max_time_ms),
            )
        };

        let cache_key = format!("{}|d={}|mpv={}", board.position_key(), depth, multipv);

        // Serve from cache if non-infinite and fresh
        if !job.infinite {
            let cached_opt = {
                let mut cache = self.cache.lock();
                if let Some(entry) = cache.get(&cache_key) {
                    if entry.inserted_at.elapsed()
                        < Duration::from_secs(self.config.cache_ttl_seconds)
                    {
                        Some(entry.clone())
                    } else {
                        cache.pop(&cache_key);
                        None
                    }
                } else {
                    None
                }
            };
            if let Some(cached) = cached_opt {
                self.cache_hits.fetch_add(1, Ordering::Relaxed);
                let top = cached.lines.first();
                self.debug_logger.record(EngineLogEntry {
                    timestamp: Utc::now().to_rfc3339(),
                    event: "analysis_cache_hit".into(),
                    worker_id: None,
                    request_id: Some(job.request_id.clone()),
                    fen: Some(board.to_fen()),
                    depth_req: Some(depth),
                    multipv_req: Some(multipv),
                    time_limit_ms,
                    queue_wait_ms: Some(0),
                    elapsed_ms: Some(0),
                    final_depth: top.map(|l| l.depth),
                    best_move: Some(cached.best_move.clone()),
                    eval_cp: top.and_then(|l| l.evaluation_cp),
                    mate: top.and_then(|l| l.mate),
                    nodes: top.map(|l| l.nodes),
                    nps: top.map(|l| l.nps),
                    error: None,
                    stderr_tail: Vec::new(),
                });
                for (idx, line) in cached.lines.iter().enumerate() {
                    let is_last = idx + 1 == cached.lines.len();
                    let _ = tx
                        .send(AnalysisUpdate {
                            request_id: job.request_id.clone(),
                            depth: line.depth,
                            seldepth: line.seldepth,
                            multipv: line.multipv,
                            best_move: if line.multipv == 1 {
                                cached.best_move.clone()
                            } else {
                                line.best_move.clone()
                            },
                            ponder: if line.multipv == 1 {
                                cached.ponder.clone()
                            } else {
                                line.ponder.clone()
                            },
                            evaluation_cp: line.evaluation_cp,
                            mate: line.mate,
                            wdl: line.wdl,
                            nodes: line.nodes,
                            nps: line.nps,
                            time_ms: line.time_ms,
                            hashfull: line.hashfull,
                            tbhits: line.tbhits,
                            principal_variation: line.principal_variation.clone(),
                            is_final: is_last,
                            cached: true,
                        })
                        .await;
                }
                return Ok(cached.lines);
            }
        }

        // Backpressure check
        let _queue_permit = self
            .queue_permits
            .clone()
            .try_acquire_owned()
            .map_err(|_| EngineError::QueueFull)?;

        // Register cancellation channel
        let (cancel_tx, mut cancel_rx) = watch::channel(false);
        self.active_cancellations
            .insert(job.request_id.clone(), cancel_tx);

        struct CancelCleanup<'a> {
            map: &'a DashMap<String, watch::Sender<bool>>,
            key: String,
        }
        impl Drop for CancelCleanup<'_> {
            fn drop(&mut self) {
                self.map.remove(&self.key);
            }
        }
        let _cancel_guard = CancelCleanup {
            map: &self.active_cancellations,
            key: job.request_id.clone(),
        };

        let queue_start = Instant::now();
        self.queued_requests.fetch_add(1, Ordering::Relaxed);
        let worker_permit = tokio::select! {
            p = self.worker_permits.clone().acquire_owned() => {
                self.queued_requests.fetch_sub(1, Ordering::Relaxed);
                p.map_err(|_| EngineError::Shutdown)?
            }
            _ = cancel_rx.changed() => {
                self.queued_requests.fetch_sub(1, Ordering::Relaxed);
                self.debug_logger.record(EngineLogEntry {
                    timestamp: Utc::now().to_rfc3339(),
                    event: "analysis_cancelled".into(),
                    worker_id: None,
                    request_id: Some(job.request_id.clone()),
                    fen: Some(board.to_fen()),
                    depth_req: Some(depth),
                    multipv_req: Some(multipv),
                    time_limit_ms,
                    queue_wait_ms: Some(queue_start.elapsed().as_millis() as u64),
                    elapsed_ms: Some(0),
                    final_depth: None,
                    best_move: None,
                    eval_cp: None,
                    mate: None,
                    nodes: None,
                    nps: None,
                    error: Some("cancelled while queued".into()),
                    stderr_tail: Vec::new(),
                });
                return Err(EngineError::Cancelled);
            }
        };
        let queue_wait_ms = queue_start.elapsed().as_millis() as u64;

        // Acquire first free worker slot
        let mut acquired_slot = None;
        for slot in &self.workers {
            if let Ok(guard) = slot.inner.try_lock() {
                acquired_slot = Some((slot, guard));
                break;
            }
        }
        let (slot, mut guard) = match acquired_slot {
            Some(pair) => pair,
            None => {
                // Fallback await first worker lock
                let s = &self.workers[0];
                let g = s.inner.lock().await;
                (s, g)
            }
        };

        self.busy_instances.fetch_add(1, Ordering::Relaxed);
        struct BusyGuard<'a>(&'a AtomicUsize);
        impl Drop for BusyGuard<'_> {
            fn drop(&mut self) {
                self.0.fetch_sub(1, Ordering::Relaxed);
            }
        }
        let _busy_guard = BusyGuard(&self.busy_instances);
        let _worker_permit = worker_permit;

        // Ensure process is healthy; respawn on crash or recycle limit
        let needs_respawn = match guard.as_mut() {
            None => true,
            Some(proc) => {
                !proc.is_alive()
                    || proc.jobs_completed >= self.config.recycle_after_jobs
                    || proc.spawned_at.elapsed() > Duration::from_secs(3600)
            }
        };
        if needs_respawn {
            if let Some(old) = guard.take() {
                debug!(worker_id = slot.id, "Recycling UCI engine worker process");
                old.shutdown().await;
            }
            let fresh = EngineProcess::spawn(slot.id, &self.config, &self.debug_logger).await?;
            *guard = Some(fresh);
        }

        let exec_start = Instant::now();
        let mut proc = guard.as_mut().unwrap();
        let mut run_result = self
            .execute_on_worker(
                proc,
                &board,
                &job,
                depth,
                multipv,
                time_limit_ms,
                &tx,
                &mut cancel_rx,
            )
            .await;

        // If a worker dies mid-job (e.g. EOF during isready), respawn cleanly and transparently retry ONCE!
        if let Err(EngineError::Process(ref first_err)) = run_result {
            let stderr_snap = proc.recent_stderr();
            warn!(
                worker_id = slot.id,
                fen = %board.to_fen(),
                error = %first_err,
                "UCI engine worker process failed; respawning and retrying job once"
            );
            self.debug_logger.record(EngineLogEntry {
                timestamp: Utc::now().to_rfc3339(),
                event: "worker_respawn".into(),
                worker_id: Some(slot.id),
                request_id: Some(job.request_id.clone()),
                fen: Some(board.to_fen()),
                depth_req: Some(depth),
                multipv_req: Some(multipv),
                time_limit_ms,
                queue_wait_ms: Some(queue_wait_ms),
                elapsed_ms: Some(exec_start.elapsed().as_millis() as u64),
                final_depth: None,
                best_move: None,
                eval_cp: None,
                mate: None,
                nodes: None,
                nps: None,
                error: Some(format!("retry after process error: {first_err}")),
                stderr_tail: stderr_snap,
            });
            if let Some(old) = guard.take() {
                old.shutdown().await;
            }
            match EngineProcess::spawn(slot.id, &self.config, &self.debug_logger).await {
                Ok(fresh) => {
                    *guard = Some(fresh);
                    proc = guard.as_mut().unwrap();
                    run_result = self
                        .execute_on_worker(
                            proc,
                            &board,
                            &job,
                            depth,
                            multipv,
                            time_limit_ms,
                            &tx,
                            &mut cancel_rx,
                        )
                        .await;
                }
                Err(spawn_err) => {
                    error!(worker_id = slot.id, error = %spawn_err, "Failed to respawn UCI engine worker for retry");
                    return Err(spawn_err);
                }
            }
        }

        let elapsed_ms = exec_start.elapsed().as_millis() as u64;
        match run_result {
            Ok((lines, best_move, ponder)) => {
                proc.jobs_completed += 1;
                self.completed_analyses.fetch_add(1, Ordering::Relaxed);
                let top = lines.first();
                self.debug_logger.record(EngineLogEntry {
                    timestamp: Utc::now().to_rfc3339(),
                    event: "analysis_ok".into(),
                    worker_id: Some(slot.id),
                    request_id: Some(job.request_id.clone()),
                    fen: Some(board.to_fen()),
                    depth_req: Some(depth),
                    multipv_req: Some(multipv),
                    time_limit_ms,
                    queue_wait_ms: Some(queue_wait_ms),
                    elapsed_ms: Some(elapsed_ms),
                    final_depth: top.map(|l| l.depth),
                    best_move: Some(best_move.clone()),
                    eval_cp: top.and_then(|l| l.evaluation_cp),
                    mate: top.and_then(|l| l.mate),
                    nodes: top.map(|l| l.nodes),
                    nps: top.map(|l| l.nps),
                    error: None,
                    stderr_tail: Vec::new(),
                });
                if !job.infinite && !lines.is_empty() {
                    self.cache.lock().put(
                        cache_key,
                        CachedAnalysis {
                            lines: lines.clone(),
                            best_move,
                            ponder,
                            inserted_at: Instant::now(),
                        },
                    );
                }
                Ok(lines)
            }
            Err(EngineError::Cancelled) => {
                let stderr_snap = proc.recent_stderr();
                let was_corrupted = !proc.is_alive();
                self.debug_logger.record(EngineLogEntry {
                    timestamp: Utc::now().to_rfc3339(),
                    event: "analysis_cancelled".into(),
                    worker_id: Some(slot.id),
                    request_id: Some(job.request_id.clone()),
                    fen: Some(board.to_fen()),
                    depth_req: Some(depth),
                    multipv_req: Some(multipv),
                    time_limit_ms,
                    queue_wait_ms: Some(queue_wait_ms),
                    elapsed_ms: Some(elapsed_ms),
                    final_depth: None,
                    best_move: None,
                    eval_cp: None,
                    mate: None,
                    nodes: None,
                    nps: None,
                    error: if was_corrupted {
                        Some("worker desynced on cancel; respawning".into())
                    } else {
                        None
                    },
                    stderr_tail: if was_corrupted {
                        stderr_snap
                    } else {
                        Vec::new()
                    },
                });
                if was_corrupted {
                    if let Some(old) = guard.take() {
                        old.shutdown().await;
                    }
                    if let Ok(fresh) =
                        EngineProcess::spawn(slot.id, &self.config, &self.debug_logger).await
                    {
                        *guard = Some(fresh);
                    }
                }
                Err(EngineError::Cancelled)
            }
            Err(err) => {
                let stderr_snap = proc.recent_stderr();
                let ev = if matches!(err, EngineError::Timeout) {
                    "analysis_timeout"
                } else {
                    "analysis_error"
                };
                self.debug_logger.record(EngineLogEntry {
                    timestamp: Utc::now().to_rfc3339(),
                    event: ev.into(),
                    worker_id: Some(slot.id),
                    request_id: Some(job.request_id.clone()),
                    fen: Some(board.to_fen()),
                    depth_req: Some(depth),
                    multipv_req: Some(multipv),
                    time_limit_ms,
                    queue_wait_ms: Some(queue_wait_ms),
                    elapsed_ms: Some(elapsed_ms),
                    final_depth: None,
                    best_move: None,
                    eval_cp: None,
                    mate: None,
                    nodes: None,
                    nps: None,
                    error: Some(err.to_string()),
                    stderr_tail: stderr_snap,
                });
                error!(worker_id = slot.id, fen = %board.to_fen(), error = %err, "UCI engine worker failed; scheduling respawn");
                if let Some(old) = guard.take() {
                    old.shutdown().await;
                }
                match EngineProcess::spawn(slot.id, &self.config, &self.debug_logger).await {
                    Ok(fresh) => *guard = Some(fresh),
                    Err(e) => {
                        error!(worker_id = slot.id, error = %e, "Failed to respawn UCI engine worker")
                    }
                }
                Err(err)
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn execute_on_worker(
        &self,
        proc: &mut EngineProcess,
        board: &Board,
        job: &AnalysisJob,
        depth: u8,
        multipv: u8,
        time_limit_ms: Option<u64>,
        tx: &mpsc::Sender<AnalysisUpdate>,
        cancel_rx: &mut watch::Receiver<bool>,
    ) -> Result<(Vec<AnalysisLine>, String, Option<String>), EngineError> {
        if proc.last_multipv != multipv {
            proc.send_cmd(&format!("setoption name MultiPV value {multipv}"))
                .await?;
            proc.last_multipv = multipv;
        }
        proc.send_cmd(&format!("position fen {}", board.to_fen()))
            .await?;
        proc.wait_ready().await?;

        let go_cmd = if job.infinite {
            "go infinite".to_string()
        } else if let Some(ms) = time_limit_ms {
            format!("go depth {depth} movetime {ms}")
        } else {
            format!("go depth {depth}")
        };
        proc.send_cmd(&go_cmd).await?;

        let safety_timeout = if job.infinite {
            Duration::from_secs(self.config.infinite_max_seconds)
        } else {
            Duration::from_millis(time_limit_ms.unwrap_or(self.config.max_time_ms) + 10_000)
        };
        let deadline = tokio::time::sleep(safety_timeout);
        tokio::pin!(deadline);

        let mut latest_lines: BTreeMap<u8, AnalysisLine> = BTreeMap::new();
        let mut last_emitted_depth: BTreeMap<u8, u8> = BTreeMap::new();
        let mut line_buf = String::new();
        let mut was_cancelled = false;

        let (best_move, ponder) = loop {
            line_buf.clear();
            tokio::select! {
                _ = &mut deadline => {
                    let _ = proc.send_cmd("stop").await;
                    if let Err(e) = Self::drain_until_bestmove(proc).await {
                        proc.corrupted = true;
                        warn!(worker_id = proc.worker_id, error = %e, "Failed to drain bestmove after timeout");
                    }
                    if job.infinite {
                        let bm = latest_lines.get(&1).map(|l| l.best_move.clone()).unwrap_or_default();
                        break (bm, None);
                    }
                    return Err(EngineError::Timeout);
                }
                _ = cancel_rx.changed() => {
                    if *cancel_rx.borrow() {
                        was_cancelled = true;
                        let _ = proc.send_cmd("stop").await;
                        if let Err(e) = Self::drain_until_bestmove(proc).await {
                            proc.corrupted = true;
                            warn!(worker_id = proc.worker_id, error = %e, "Worker desynced draining stop on cancel; marking corrupted");
                            self.debug_logger.record(EngineLogEntry {
                                timestamp: Utc::now().to_rfc3339(),
                                event: "worker_drain_failed".into(),
                                worker_id: Some(proc.worker_id),
                                request_id: Some(job.request_id.clone()),
                                fen: Some(board.to_fen()),
                                depth_req: Some(depth),
                                multipv_req: Some(multipv),
                                time_limit_ms,
                                queue_wait_ms: None,
                                elapsed_ms: None,
                                final_depth: None,
                                best_move: None,
                                eval_cp: None,
                                mate: None,
                                nodes: None,
                                nps: None,
                                error: Some(e.to_string()),
                                stderr_tail: proc.recent_stderr(),
                            });
                        }
                        break (String::new(), None);
                    }
                }
                _ = tx.closed() => {
                    was_cancelled = true;
                    let _ = proc.send_cmd("stop").await;
                    if Self::drain_until_bestmove(proc).await.is_err() {
                        proc.corrupted = true;
                    }
                    break (String::new(), None);
                }
                res = proc.stdout.read_line(&mut line_buf) => {
                    let n = res.map_err(|e| EngineError::Process(format!("stdout read error: {e}")))?;
                    if n == 0 {
                        return Err(EngineError::Process("UCI engine process terminated unexpectedly".into()));
                    }
                    let trimmed = line_buf.trim();
                    if let Some((bm, ponder)) = parse_bestmove_line(trimmed) {
                        break (bm, ponder);
                    }
                    if let Some(info) = parse_info_line(trimmed, board.side_to_move) {
                        let line_best = info.pv.first().cloned().unwrap_or_default();
                        let line_ponder = info.pv.get(1).cloned();
                        let analysis_line = AnalysisLine {
                            multipv: info.multipv,
                            depth: info.depth,
                            seldepth: info.seldepth,
                            best_move: line_best.clone(),
                            ponder: line_ponder.clone(),
                            evaluation_cp: info.evaluation_cp,
                            mate: info.mate,
                            wdl: info.wdl,
                            nodes: info.nodes,
                            nps: info.nps,
                            time_ms: info.time_ms,
                            hashfull: info.hashfull,
                            tbhits: info.tbhits,
                            principal_variation: info.pv.clone(),
                        };
                        latest_lines.insert(info.multipv, analysis_line);

                        // Stream progressively deeper settled updates (suppress shallow depth < 6 horizon noise unless mate)
                        let prev_d = last_emitted_depth.get(&info.multipv).copied().unwrap_or(0);
                        if info.depth > prev_d && (info.depth >= 6 || info.mate.is_some()) {
                            last_emitted_depth.insert(info.multipv, info.depth);
                            let _ = tx.try_send(AnalysisUpdate {
                                request_id: job.request_id.clone(),
                                depth: info.depth,
                                seldepth: info.seldepth,
                                multipv: info.multipv,
                                best_move: line_best,
                                ponder: line_ponder,
                                evaluation_cp: info.evaluation_cp,
                                mate: info.mate,
                                wdl: info.wdl,
                                nodes: info.nodes,
                                nps: info.nps,
                                time_ms: info.time_ms,
                                hashfull: info.hashfull,
                                tbhits: info.tbhits,
                                principal_variation: info.pv,
                                is_final: false,
                                cached: false,
                            });
                        }
                    }
                }
            }
        };

        if was_cancelled {
            return Err(EngineError::Cancelled);
        }

        // Emit final authoritative update for each PV line.
        // ALWAYS emit at least one `is_final: true` message even when `lines.is_empty()` (e.g.
        // checkmate/stalemate returning `bestmove 0000` or `(none)`) so clients NEVER stick in Thinking!
        let lines: Vec<AnalysisLine> = latest_lines.into_values().collect();
        if lines.is_empty() {
            let safe_bm = if best_move == "(none)" || best_move == "0000" {
                String::new()
            } else {
                best_move.clone()
            };
            let pv = if safe_bm.is_empty() {
                Vec::new()
            } else {
                vec![safe_bm.clone()]
            };
            let _ = tx
                .send(AnalysisUpdate {
                    request_id: job.request_id.clone(),
                    depth: 1,
                    seldepth: 1,
                    multipv: 1,
                    best_move: safe_bm,
                    ponder: ponder.clone(),
                    evaluation_cp: Some(0),
                    mate: None,
                    wdl: None,
                    nodes: 0,
                    nps: 0,
                    time_ms: 0,
                    hashfull: None,
                    tbhits: None,
                    principal_variation: pv,
                    is_final: true,
                    cached: false,
                })
                .await;
        } else {
            for (idx, line) in lines.iter().enumerate() {
                let is_last = idx + 1 == lines.len();
                let _ = tx
                    .send(AnalysisUpdate {
                        request_id: job.request_id.clone(),
                        depth: line.depth,
                        seldepth: line.seldepth,
                        multipv: line.multipv,
                        best_move: if line.multipv == 1
                            && !best_move.is_empty()
                            && best_move != "(none)"
                        {
                            best_move.clone()
                        } else {
                            line.best_move.clone()
                        },
                        ponder: if line.multipv == 1 {
                            ponder.clone().or_else(|| line.ponder.clone())
                        } else {
                            line.ponder.clone()
                        },
                        evaluation_cp: line.evaluation_cp,
                        mate: line.mate,
                        wdl: line.wdl,
                        nodes: line.nodes,
                        nps: line.nps,
                        time_ms: line.time_ms,
                        hashfull: line.hashfull,
                        tbhits: line.tbhits,
                        principal_variation: line.principal_variation.clone(),
                        is_final: is_last,
                        cached: false,
                    })
                    .await;
            }
        }

        Ok((lines, best_move, ponder))
    }

    async fn drain_until_bestmove(proc: &mut EngineProcess) -> Result<(), EngineError> {
        let mut line = String::new();
        let res = tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                line.clear();
                let n = proc
                    .stdout
                    .read_line(&mut line)
                    .await
                    .map_err(|e| EngineError::Process(e.to_string()))?;
                if n == 0 {
                    return Err(EngineError::Process("engine EOF during drain".into()));
                }
                if line.trim().starts_with("bestmove ") {
                    return Ok(());
                }
            }
        })
        .await;
        match res {
            Ok(inner) => inner,
            Err(_) => Err(EngineError::Process("timeout draining stop".into())),
        }
    }
}
