use crate::{AnalysisParams, ConnectionState, LiveAnalysisSnapshot};
use cheesly_chess_engine::position::Position;
use cheesly_chess_engine::search::{run_search, SearchLimits};
use cheesly_chess_engine::tt::TranspositionTable;
use cheesly_chess_engine::uci::ENGINE_NAME;
use cheesly_core::{Board, Color};
use cheesly_protocol::{AnalysisLine, WdlScore};
use lru::LruCache;
use parking_lot::{Condvar, Mutex, RwLock};
use std::collections::BTreeMap;
use std::num::NonZeroUsize;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;
use tracing::{debug, info, warn};
use uuid::Uuid;

const LOCAL_CACHE_CAPACITY: usize = 256;
const MIN_HASH_MB: usize = 16;
const MAX_HASH_MB: usize = 1024;
const MAX_LOCAL_THREADS: usize = 16;

struct PendingJob {
    generation: u64,
    request_id: String,
    params: AnalysisParams,
    dedup_key: String,
}

struct EngineControl {
    generation: u64,
    stop_flag: Arc<AtomicBool>,
    pending: Option<PendingJob>,
    pending_config: Option<(usize, usize)>,
    last_dedup_key: Option<String>,
    threads: usize,
    hash_mb: usize,
    shutdown: bool,
}

/// Self-contained, 100% offline in-process local Cheesly chess engine client.
///
/// Runs `cheesly-chess-engine` (Cheesly Engine 4.0) directly inside the desktop application
/// on a dedicated background coordinator thread with a persistent transposition table, LRU
/// position cache, instant preemption/cancellation, progressive MultiPV + WDL streaming,
/// and strict stale-response rejection.
#[derive(Clone)]
pub struct LocalAnalysisEngine {
    control: Arc<(Mutex<EngineControl>, Condvar)>,
    cache: Arc<Mutex<LruCache<String, BTreeMap<u8, AnalysisLine>>>>,
    snapshot: Arc<RwLock<LiveAnalysisSnapshot>>,
    worker: Arc<Mutex<Option<JoinHandle<()>>>>,
}

impl LocalAnalysisEngine {
    /// Starts the local in-process Cheesly Engine coordinator with `threads` CPU threads and
    /// `hash_mb` megabytes of transposition table memory.
    pub fn start(threads: usize, hash_mb: usize) -> Self {
        let max_cpus = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4)
            .min(MAX_LOCAL_THREADS);
        let threads = threads.clamp(1, max_cpus.max(1));
        let hash_mb = hash_mb.clamp(MIN_HASH_MB, MAX_HASH_MB);

        // Warm up static bitboard/Zobrist lookup tables once so the first position analyzes instantly
        let _ = cheesly_chess_engine::bitboard::tables();
        let _ = cheesly_chess_engine::zobrist::zobrist();

        let snapshot = Arc::new(RwLock::new(LiveAnalysisSnapshot {
            connection: ConnectionState::LocalReady { threads, hash_mb },
            latency_ms: Some(0),
            active_request_id: None,
            active_fen: None,
            active_engine: Some(ENGINE_NAME.to_string()),
            analyzing: false,
            lines: BTreeMap::new(),
            cached: false,
            last_error: None,
            server_protocol_version: Some("local-inproc".into()),
        }));

        let control = Arc::new((
            Mutex::new(EngineControl {
                generation: 0,
                stop_flag: Arc::new(AtomicBool::new(false)),
                pending: None,
                pending_config: None,
                last_dedup_key: None,
                threads,
                hash_mb,
                shutdown: false,
            }),
            Condvar::new(),
        ));

        let cache = Arc::new(Mutex::new(LruCache::new(
            NonZeroUsize::new(LOCAL_CACHE_CAPACITY).unwrap(),
        )));

        let ctrl_bg = control.clone();
        let cache_bg = cache.clone();
        let snap_bg = snapshot.clone();

        let handle = std::thread::Builder::new()
            .name("cheesly-local-engine".into())
            .stack_size(8 * 1024 * 1024)
            .spawn(move || {
                run_local_coordinator(threads, hash_mb, ctrl_bg, cache_bg, snap_bg);
            })
            .expect("failed to spawn cheesly-local-engine thread");

        info!(
            engine = ENGINE_NAME,
            threads, hash_mb, "Local in-process Cheesly Engine started"
        );

        Self {
            control,
            cache,
            snapshot,
            worker: Arc::new(Mutex::new(Some(handle))),
        }
    }

    pub fn snapshot(&self) -> LiveAnalysisSnapshot {
        self.snapshot.read().clone()
    }

    /// Requests local analysis for `params`.
    /// Suppresses duplicate requests unless `force == true`, serves instant LRU cache hits,
    /// immediately cancels any active older search, and rejects stale updates by generation ID.
    pub fn request_analysis(&self, params: AnalysisParams, force: bool) {
        let dedup_key = params.dedup_key();
        let (lock, cvar) = &*self.control;
        let mut ctrl = lock.lock();
        if ctrl.shutdown {
            return;
        }
        if !force && ctrl.last_dedup_key.as_deref() == Some(dedup_key.as_str()) {
            return;
        }

        ctrl.generation = ctrl.generation.wrapping_add(1);
        let gen = ctrl.generation;
        ctrl.last_dedup_key = Some(dedup_key.clone());
        ctrl.stop_flag.store(true, Ordering::Relaxed);

        let request_id = Uuid::new_v4().to_string();

        // Fast-path LRU cache hit for non-infinite queries (0ms instant response!)
        if !force && !params.infinite {
            if let Some(cached_lines) = self.cache.lock().get(&dedup_key).cloned() {
                ctrl.pending = None;
                let mut s = self.snapshot.write();
                s.active_request_id = Some(request_id.clone());
                s.active_fen = Some(params.fen.clone());
                s.active_engine = Some(ENGINE_NAME.to_string());
                s.analyzing = false;
                s.lines = cached_lines;
                s.cached = true;
                s.last_error = None;
                debug!(request_id = %request_id, fen = %params.fen, "Local engine cache hit");
                cvar.notify_one();
                return;
            }
        }

        {
            let mut s = self.snapshot.write();
            s.active_request_id = Some(request_id.clone());
            s.active_fen = Some(params.fen.clone());
            s.active_engine = Some(ENGINE_NAME.to_string());
            s.analyzing = true;
            s.lines.clear();
            s.cached = false;
            s.last_error = None;
        }

        ctrl.pending = Some(PendingJob {
            generation: gen,
            request_id,
            params,
            dedup_key,
        });
        cvar.notify_one();
    }

    /// Updates thread count and transposition table size (MB) live without restarting the app.
    pub fn configure(&self, threads: usize, hash_mb: usize) {
        let max_cpus = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4)
            .min(MAX_LOCAL_THREADS);
        let threads = threads.clamp(1, max_cpus.max(1));
        let hash_mb = hash_mb.clamp(MIN_HASH_MB, MAX_HASH_MB);

        let (lock, cvar) = &*self.control;
        let mut ctrl = lock.lock();
        if ctrl.shutdown || (ctrl.threads == threads && ctrl.hash_mb == hash_mb) {
            return;
        }
        ctrl.threads = threads;
        ctrl.hash_mb = hash_mb;
        ctrl.pending_config = Some((threads, hash_mb));
        ctrl.stop_flag.store(true, Ordering::Relaxed);
        self.snapshot.write().connection = ConnectionState::LocalReady { threads, hash_mb };
        cvar.notify_one();
    }

    /// Immediately cancels any running local search.
    pub fn cancel_active(&self) {
        let (lock, cvar) = &*self.control;
        let mut ctrl = lock.lock();
        ctrl.generation = ctrl.generation.wrapping_add(1);
        ctrl.stop_flag.store(true, Ordering::Relaxed);
        ctrl.pending = None;
        ctrl.last_dedup_key = None;
        self.snapshot.write().analyzing = false;
        cvar.notify_one();
    }

    /// Stops any active search and cleanly shuts down the coordinator thread.
    pub fn shutdown(&self) {
        {
            let (lock, cvar) = &*self.control;
            let mut ctrl = lock.lock();
            ctrl.shutdown = true;
            ctrl.generation = ctrl.generation.wrapping_add(1);
            ctrl.stop_flag.store(true, Ordering::Relaxed);
            ctrl.pending = None;
            cvar.notify_all();
        }
        if let Some(handle) = self.worker.lock().take() {
            let _ = handle.join();
        }
    }
}

fn run_local_coordinator(
    initial_threads: usize,
    initial_hash_mb: usize,
    control: Arc<(Mutex<EngineControl>, Condvar)>,
    cache: Arc<Mutex<LruCache<String, BTreeMap<u8, AnalysisLine>>>>,
    snapshot: Arc<RwLock<LiveAnalysisSnapshot>>,
) {
    let mut threads = initial_threads;
    let mut hash_mb = initial_hash_mb;
    let mut tt = Arc::new(TranspositionTable::new_mb(hash_mb));
    let (lock, cvar) = &*control;

    loop {
        let (job, job_stop) = {
            let mut ctrl = lock.lock();
            while !ctrl.shutdown && ctrl.pending.is_none() && ctrl.pending_config.is_none() {
                cvar.wait(&mut ctrl);
            }
            if ctrl.shutdown {
                return;
            }
            if let Some((new_threads, new_hash)) = ctrl.pending_config.take() {
                threads = new_threads;
                if new_hash != hash_mb {
                    hash_mb = new_hash;
                    tt = Arc::new(TranspositionTable::new_mb(hash_mb));
                    cache.lock().clear();
                    info!(threads, hash_mb, "Reconfigured local Cheesly Engine TT");
                }
                snapshot.write().connection = ConnectionState::LocalReady { threads, hash_mb };
            }
            let Some(job) = ctrl.pending.take() else {
                continue;
            };
            let stop = Arc::new(AtomicBool::new(false));
            ctrl.stop_flag = stop.clone();
            (job, stop)
        };

        let board = match Board::from_fen(&job.params.fen) {
            Ok(b) => b,
            Err(e) => {
                warn!(fen = %job.params.fen, error = %e, "Rejected invalid FEN in local engine");
                if lock.lock().generation == job.generation {
                    let mut s = snapshot.write();
                    s.analyzing = false;
                    s.last_error = Some(format!("Invalid FEN: {e}"));
                }
                continue;
            }
        };

        let side_to_move = board.side_to_move;

        // Terminal positions (checkmate or stalemate) have 0 legal moves -> finish cleanly
        if board.legal_moves().is_empty() {
            if lock.lock().generation == job.generation {
                let mut s = snapshot.write();
                s.analyzing = false;
                s.lines.clear();
                s.last_error = None;
            }
            continue;
        }

        let pos = match Position::from_fen(&job.params.fen) {
            Ok(p) => p,
            Err(e) => {
                warn!(fen = %job.params.fen, error = %e, "Engine rejected FEN");
                if lock.lock().generation == job.generation {
                    let mut s = snapshot.write();
                    s.analyzing = false;
                    s.last_error = Some(format!("Invalid position: {e}"));
                }
                continue;
            }
        };

        let limits = SearchLimits {
            max_depth: if job.params.infinite {
                64
            } else {
                job.params.depth.clamp(1, 40)
            },
            max_time: if job.params.infinite {
                None
            } else {
                Some(Duration::from_millis(
                    job.params.time_limit_ms.unwrap_or(2500).clamp(50, 60_000),
                ))
            },
            max_nodes: None,
            multipv: job.params.multipv.clamp(1, 5) as usize,
            threads,
            show_wdl: true,
        };

        let gen = job.generation;
        let snap_cb = snapshot.clone();
        let lock_cb = control.clone();
        let mut collected: BTreeMap<u8, AnalysisLine> = BTreeMap::new();

        let res = run_search(&pos, tt.clone(), job_stop.clone(), &limits, |uci_line| {
            if lock_cb.0.lock().generation != gen {
                return;
            }
            if let Some(parsed) = parse_local_uci_info(&uci_line, side_to_move) {
                collected.insert(parsed.multipv, parsed.clone());
                let mut s = snap_cb.write();
                if s.active_request_id.as_deref() == Some(job.request_id.as_str()) {
                    s.lines.insert(parsed.multipv, parsed);
                }
            }
        });

        // Note: `run_search` itself sets `job_stop = true` on normal completion to terminate
        // its Lazy SMP helper threads, so cancellation MUST be checked via `generation != gen`!
        let cancelled = lock.lock().generation != gen;
        if cancelled {
            debug!(
                request_id = %job.request_id,
                elapsed_ms = res.elapsed_ms,
                "Local Cheesly Engine search cancelled for newer position"
            );
            continue;
        }

        // Attach ponder move to line #1 if available
        if let Some(top) = collected.get_mut(&1) {
            if top.ponder.is_none() {
                top.ponder = res.ponder.map(|m| m.to_uci());
            }
        }

        // Fallback if search returned immediately before emitting info (e.g. single legal move)
        if collected.is_empty() && !res.best_move.is_none() {
            let bm = res.best_move.to_uci();
            collected.insert(
                1,
                AnalysisLine {
                    multipv: 1,
                    depth: res.lines.first().map(|l| l.depth).unwrap_or(1),
                    seldepth: res.lines.first().map(|l| l.seldepth).unwrap_or(1),
                    best_move: bm.clone(),
                    ponder: res.ponder.map(|m| m.to_uci()),
                    evaluation_cp: Some(0),
                    mate: None,
                    wdl: Some(WdlScore {
                        win: 0,
                        draw: 1000,
                        loss: 0,
                    }),
                    nodes: res.total_nodes,
                    nps: (res.total_nodes * 1000)
                        .checked_div(res.elapsed_ms)
                        .unwrap_or(res.total_nodes),
                    time_ms: res.elapsed_ms,
                    hashfull: Some(tt.hashfull()),
                    tbhits: Some(0),
                    principal_variation: vec![bm],
                },
            );
        }

        if !job.params.infinite && !collected.is_empty() {
            cache.lock().put(job.dedup_key.clone(), collected.clone());
        }

        let top_bm = collected
            .get(&1)
            .map(|l| l.best_move.clone())
            .unwrap_or_else(|| "-".to_string());
        let top_d = collected.get(&1).map(|l| l.depth).unwrap_or(0);
        let top_nps = collected.get(&1).map(|l| l.nps).unwrap_or(0);

        {
            let mut s = snapshot.write();
            if s.active_request_id.as_deref() == Some(job.request_id.as_str()) {
                s.lines = collected;
                s.analyzing = false;
                s.cached = false;
                s.last_error = None;
            }
        }

        info!(
            request_id = %job.request_id,
            depth = top_d,
            best_move = top_bm,
            elapsed_ms = res.elapsed_ms,
            nps = top_nps,
            fen = %job.params.fen,
            "Local Cheesly Engine analysis finished"
        );
    }
}

/// Parses a `cheesly-chess-engine` UCI `info ...` line and normalizes scores & WDL to
/// standard White perspective (`+` favors White, `-` favors Black).
pub fn parse_local_uci_info(line: &str, side_to_move: Color) -> Option<AnalysisLine> {
    let line = line.trim();
    if !line.starts_with("info ") {
        return None;
    }

    let tokens: Vec<&str> = line.split_whitespace().collect();
    let mut i = 1usize;

    let mut depth: Option<u8> = None;
    let mut seldepth: u8 = 0;
    let mut multipv: u8 = 1;
    let mut evaluation_cp: Option<i32> = None;
    let mut mate: Option<i32> = None;
    let mut wdl: Option<WdlScore> = None;
    let mut nodes: u64 = 0;
    let mut nps: u64 = 0;
    let mut time_ms: u64 = 0;
    let mut hashfull: Option<u16> = None;
    let mut tbhits: Option<u64> = None;
    let mut pv: Vec<String> = Vec::new();

    while i < tokens.len() {
        match tokens[i] {
            "string" => return None,
            "depth" if i + 1 < tokens.len() => {
                depth = tokens[i + 1].parse().ok();
                i += 2;
            }
            "seldepth" if i + 1 < tokens.len() => {
                seldepth = tokens[i + 1].parse().unwrap_or(0);
                i += 2;
            }
            "multipv" if i + 1 < tokens.len() => {
                multipv = tokens[i + 1].parse().unwrap_or(1);
                i += 2;
            }
            "score" if i + 2 < tokens.len() => {
                match tokens[i + 1] {
                    "cp" => {
                        if let Ok(raw_cp) = tokens[i + 2].parse::<i32>() {
                            evaluation_cp = Some(match side_to_move {
                                Color::White => raw_cp,
                                Color::Black => -raw_cp,
                            });
                            mate = None;
                        }
                    }
                    "mate" => {
                        if let Ok(raw_mate) = tokens[i + 2].parse::<i32>() {
                            mate = Some(match side_to_move {
                                Color::White => raw_mate,
                                Color::Black => -raw_mate,
                            });
                            evaluation_cp = None;
                        }
                    }
                    _ => {}
                }
                i += 3;
                if i < tokens.len() && (tokens[i] == "lowerbound" || tokens[i] == "upperbound") {
                    i += 1;
                }
            }
            "wdl" if i + 3 < tokens.len() => {
                if let (Ok(w), Ok(d), Ok(l)) = (
                    tokens[i + 1].parse::<u16>(),
                    tokens[i + 2].parse::<u16>(),
                    tokens[i + 3].parse::<u16>(),
                ) {
                    wdl = Some(match side_to_move {
                        Color::White => WdlScore {
                            win: w,
                            draw: d,
                            loss: l,
                        },
                        Color::Black => WdlScore {
                            win: l,
                            draw: d,
                            loss: w,
                        },
                    });
                }
                i += 4;
            }
            "nodes" if i + 1 < tokens.len() => {
                nodes = tokens[i + 1].parse().unwrap_or(0);
                i += 2;
            }
            "nps" if i + 1 < tokens.len() => {
                nps = tokens[i + 1].parse().unwrap_or(0);
                i += 2;
            }
            "time" if i + 1 < tokens.len() => {
                time_ms = tokens[i + 1].parse().unwrap_or(0);
                i += 2;
            }
            "hashfull" if i + 1 < tokens.len() => {
                hashfull = tokens[i + 1].parse().ok();
                i += 2;
            }
            "tbhits" if i + 1 < tokens.len() => {
                tbhits = tokens[i + 1].parse().ok();
                i += 2;
            }
            "pv" => {
                pv = tokens[i + 1..].iter().map(|s| (*s).to_string()).collect();
                break;
            }
            _ => {
                i += 1;
            }
        }
    }

    let depth = depth?;
    let best_move = pv.first()?.clone();
    let ponder = pv.get(1).cloned();

    Some(AnalysisLine {
        multipv,
        depth,
        seldepth,
        best_move,
        ponder,
        evaluation_cp,
        mate,
        wdl,
        nodes,
        nps,
        time_ms,
        hashfull,
        tbhits,
        principal_variation: pv,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    fn wait_done(
        engine: &LocalAnalysisEngine,
        fen: &str,
        timeout: Duration,
    ) -> LiveAnalysisSnapshot {
        let start = Instant::now();
        loop {
            let snap = engine.snapshot();
            if snap.active_fen.as_deref() == Some(fen) && !snap.analyzing {
                return snap;
            }
            assert!(
                start.elapsed() < timeout,
                "Timed out waiting for local analysis on {fen}; snapshot={snap:?}"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn local_engine_streams_multipv_caches_preempts_and_finds_forced_mates() {
        let engine = LocalAnalysisEngine::start(2, 32);
        assert!(matches!(
            engine.snapshot().connection,
            ConnectionState::LocalReady { .. }
        ));

        // 1. Forced Mate-in-1 (Qxf7# = h5f7) + MultiPV=3 + WDL
        let mate1_fen = "r1bqkb1r/pppp1ppp/2n2n2/4p2Q/2B1P3/8/PPPP1PPP/RNB1K1NR w KQkq - 4 4";
        engine.request_analysis(
            AnalysisParams {
                fen: mate1_fen.into(),
                player_color: Color::White,
                depth: 8,
                multipv: 3,
                time_limit_ms: Some(1500),
                infinite: false,
                engine: Some("cheesly".into()),
            },
            true,
        );
        let s1 = wait_done(&engine, mate1_fen, Duration::from_secs(10));
        let top1 = s1.lines.get(&1).expect("line #1 present");
        assert_eq!(top1.best_move, "h5f7");
        assert_eq!(top1.mate, Some(1));
        assert!(top1.wdl.is_some());
        assert_eq!(
            s1.lines.len(),
            3,
            "MultiPV=3 should return 3 distinct lines"
        );

        // 2. LRU Cache Hit: switch away and back -> instant cached result!
        let start_fen = cheesly_core::chess::STARTING_FEN;
        engine.request_analysis(
            AnalysisParams {
                fen: start_fen.into(),
                player_color: Color::White,
                depth: 6,
                multipv: 3,
                time_limit_ms: Some(400),
                infinite: false,
                engine: Some("cheesly".into()),
            },
            true,
        );
        let _ = wait_done(&engine, start_fen, Duration::from_secs(10));

        let t0 = Instant::now();
        engine.request_analysis(
            AnalysisParams {
                fen: mate1_fen.into(),
                player_color: Color::White,
                depth: 8,
                multipv: 3,
                time_limit_ms: Some(1500),
                infinite: false,
                engine: Some("cheesly".into()),
            },
            false,
        );
        let cached = engine.snapshot();
        assert!(cached.cached, "Second identical lookup must hit LRU cache");
        assert!(!cached.analyzing);
        assert!(t0.elapsed() < Duration::from_millis(50));
        assert_eq!(cached.lines.get(&1).unwrap().best_move, "h5f7");

        // 3. Instant cancellation & preemption: launch slow infinite search, immediately preempt with S5 (+M3 Bxa6)
        engine.request_analysis(
            AnalysisParams {
                fen: start_fen.into(),
                player_color: Color::White,
                depth: 30,
                multipv: 3,
                time_limit_ms: None,
                infinite: true,
                engine: Some("cheesly".into()),
            },
            true,
        );
        std::thread::sleep(Duration::from_millis(30));

        let s5_fen = "1k3r2/p4p2/n1Q5/P5p1/3b3p/3B3P/P4PP1/2B2RK1 w - - 0 1";
        engine.request_analysis(
            AnalysisParams {
                fen: s5_fen.into(),
                player_color: Color::White,
                depth: 8,
                multipv: 3,
                time_limit_ms: Some(3000),
                infinite: false,
                engine: Some("cheesly".into()),
            },
            true,
        );
        let s5 = wait_done(&engine, s5_fen, Duration::from_secs(15));
        assert_eq!(s5.active_fen.as_deref(), Some(s5_fen));
        assert_eq!(s5.lines.get(&1).unwrap().best_move, "d3a6");
        assert_eq!(s5.lines.get(&1).unwrap().mate, Some(3));

        // 4. Black-to-move score normalization (Black mating in 1 via d8h4 -> mate = -1 from White POV!)
        let black_m1 = "rnbqkbnr/pppp1ppp/8/4p3/6P1/5P2/PPPPP2P/RNBQKBNR b KQkq - 0 2";
        engine.request_analysis(
            AnalysisParams {
                fen: black_m1.into(),
                player_color: Color::Black,
                depth: 6,
                multipv: 1,
                time_limit_ms: Some(1500),
                infinite: false,
                engine: Some("cheesly".into()),
            },
            true,
        );
        let bm = wait_done(&engine, black_m1, Duration::from_secs(10));
        assert_eq!(bm.lines.get(&1).unwrap().best_move, "d8h4");
        assert_eq!(bm.lines.get(&1).unwrap().mate, Some(-1));

        // 5. Invalid FEN is rejected gracefully and engine recovers cleanly
        let bad_fen = "not a valid fen";
        engine.request_analysis(
            AnalysisParams {
                fen: bad_fen.into(),
                player_color: Color::White,
                depth: 6,
                multipv: 1,
                time_limit_ms: Some(500),
                infinite: false,
                engine: Some("cheesly".into()),
            },
            true,
        );
        let err_snap = wait_done(&engine, bad_fen, Duration::from_secs(5));
        assert!(err_snap.last_error.is_some());

        engine.shutdown();
    }
}
