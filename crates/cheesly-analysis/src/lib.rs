pub mod local;
pub use local::{parse_local_uci_info, LocalAnalysisEngine};

use cheesly_core::Color;
use cheesly_protocol::{AnalysisLine, ClientMessage, ServerMessage};
use chrono::Utc;
use futures_util::{SinkExt, StreamExt};
use parking_lot::RwLock;
use rand::Rng;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::Message;
use tracing::{debug, info, warn};
use uuid::Uuid;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConnectionState {
    LocalReady { threads: usize, hash_mb: usize },
    Disconnected(String),
    Connecting,
    Reconnecting { attempt: u32, next_retry_ms: u64 },
    Connected,
    AuthFailed(String),
}

#[derive(Debug, Clone)]
pub struct AnalysisParams {
    pub fen: String,
    pub player_color: Color,
    pub depth: u8,
    pub multipv: u8,
    pub time_limit_ms: Option<u64>,
    pub infinite: bool,
    pub engine: Option<String>,
}

impl AnalysisParams {
    fn dedup_key(&self) -> String {
        format!(
            "{}|{}|{}|{:?}|{}|{}",
            self.fen.trim(),
            self.depth,
            self.multipv,
            self.time_limit_ms,
            self.infinite,
            self.engine.as_deref().unwrap_or("cheesly")
        )
    }
}

/// Snapshot of live Cheesly Engine analysis state consumed by the desktop UI.
#[derive(Debug, Clone)]
pub struct LiveAnalysisSnapshot {
    pub connection: ConnectionState,
    pub latency_ms: Option<u64>,
    pub active_request_id: Option<String>,
    pub active_fen: Option<String>,
    pub active_engine: Option<String>,
    pub analyzing: bool,
    pub lines: BTreeMap<u8, AnalysisLine>,
    pub cached: bool,
    pub last_error: Option<String>,
    pub server_protocol_version: Option<String>,
}

impl Default for LiveAnalysisSnapshot {
    fn default() -> Self {
        Self {
            connection: ConnectionState::Disconnected("Not connected".into()),
            latency_ms: None,
            active_request_id: None,
            active_fen: None,
            active_engine: None,
            analyzing: false,
            lines: BTreeMap::new(),
            cached: false,
            last_error: None,
            server_protocol_version: None,
        }
    }
}

enum ClientCommand {
    Analyze { params: AnalysisParams, force: bool },
    CancelActive,
    UpdateAuthToken(Option<String>),
    ReconnectNow,
    Shutdown,
}

#[derive(Clone)]
pub struct RemoteAnalysisClient {
    cmd_tx: mpsc::UnboundedSender<ClientCommand>,
    snapshot: Arc<RwLock<LiveAnalysisSnapshot>>,
}

impl RemoteAnalysisClient {
    pub fn start(
        websocket_url: String,
        initial_token: Option<String>,
        runtime: &tokio::runtime::Handle,
    ) -> Self {
        // Ensure rustls default crypto provider is installed once
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();

        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
        let snapshot = Arc::new(RwLock::new(LiveAnalysisSnapshot::default()));
        let snap_clone = snapshot.clone();

        runtime.spawn(async move {
            run_ws_loop(websocket_url, initial_token, cmd_rx, snap_clone).await;
        });

        Self { cmd_tx, snapshot }
    }

    pub fn snapshot(&self) -> LiveAnalysisSnapshot {
        self.snapshot.read().clone()
    }

    /// Requests remote analysis for `params`.
    /// Automatically suppresses duplicate in-flight/completed requests unless `force == true`,
    /// cancels outdated requests, and rejects stale responses.
    pub fn request_analysis(&self, params: AnalysisParams, force: bool) {
        let _ = self.cmd_tx.send(ClientCommand::Analyze { params, force });
    }

    pub fn cancel_active(&self) {
        let _ = self.cmd_tx.send(ClientCommand::CancelActive);
    }

    pub fn set_auth_token(&self, token: Option<String>) {
        let _ = self.cmd_tx.send(ClientCommand::UpdateAuthToken(token));
    }

    pub fn reconnect_now(&self) {
        let _ = self.cmd_tx.send(ClientCommand::ReconnectNow);
    }

    pub fn shutdown(&self) {
        let _ = self.cmd_tx.send(ClientCommand::Shutdown);
    }
}

async fn run_ws_loop(
    ws_url: String,
    mut auth_token: Option<String>,
    mut cmd_rx: mpsc::UnboundedReceiver<ClientCommand>,
    snapshot: Arc<RwLock<LiveAnalysisSnapshot>>,
) {
    let mut attempt: u32 = 0;
    let mut last_dedup_key: Option<String> = None;
    let mut pending_after_connect: Option<AnalysisParams> = None;
    let mut last_requested: Option<AnalysisParams> = None;

    loop {
        if auth_token.as_deref().unwrap_or("").is_empty() {
            {
                let mut s = snapshot.write();
                s.connection =
                    ConnectionState::Disconnected("Connecting to remote Cheesly server...".into());
                s.analyzing = false;
            }
            match cmd_rx.recv().await {
                Some(ClientCommand::UpdateAuthToken(tok)) => {
                    auth_token = tok;
                    attempt = 0;
                    continue;
                }
                Some(ClientCommand::Analyze { params, .. }) => {
                    last_requested = Some(params.clone());
                    pending_after_connect = Some(params);
                    continue;
                }
                Some(ClientCommand::Shutdown) | None => return,
                _ => continue,
            }
        }

        {
            let mut s = snapshot.write();
            s.connection = if attempt == 0 {
                ConnectionState::Connecting
            } else {
                ConnectionState::Reconnecting {
                    attempt,
                    next_retry_ms: 0,
                }
            };
        }

        let mut req = match ws_url.as_str().into_client_request() {
            Ok(r) => r,
            Err(e) => {
                let mut s = snapshot.write();
                s.connection = ConnectionState::Disconnected(format!("Invalid WS URL: {e}"));
                return;
            }
        };
        if let Some(ref tok) = auth_token {
            if let Ok(val) = HeaderValue::from_str(&format!("Bearer {tok}")) {
                req.headers_mut().insert("Authorization", val);
            }
        }

        match tokio::time::timeout(
            Duration::from_secs(12),
            tokio_tungstenite::connect_async(req),
        )
        .await
        {
            Ok(Ok((ws_stream, _))) => {
                info!(url = %ws_url, "Connected to remote Cheesly analysis WebSocket");
                attempt = 0;
                let (mut ws_tx, mut ws_rx) = ws_stream.split();

                // Send explicit Auth frame in addition to Authorization header
                if let Some(ref tok) = auth_token {
                    let auth_msg =
                        serde_json::to_string(&ClientMessage::Auth { token: tok.clone() }).unwrap();
                    let _ = ws_tx.send(Message::Text(auth_msg)).await;
                }

                {
                    let mut s = snapshot.write();
                    s.connection = ConnectionState::Connected;
                    s.last_error = None;
                }

                let mut active_started_at: Option<Instant> = None;
                let mut active_watchdog_ms: u64 = 10_000;
                let mut active_retried = false;
                let mut last_rx_at = Instant::now();

                // If a position was queued while offline, analyze it immediately
                if let Some(pending) = pending_after_connect.take() {
                    let req_id = Uuid::new_v4().to_string();
                    last_dedup_key = Some(pending.dedup_key());
                    if send_analyze(&mut ws_tx, &snapshot, req_id, &pending).await {
                        active_started_at = if pending.infinite {
                            None
                        } else {
                            Some(Instant::now())
                        };
                        active_watchdog_ms = pending
                            .time_limit_ms
                            .unwrap_or(3000)
                            .saturating_add(6_500)
                            .max(8_000);
                        active_retried = false;
                    }
                }

                let mut heartbeat = tokio::time::interval(Duration::from_secs(15));
                heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                let mut watchdog = tokio::time::interval(Duration::from_secs(1));
                watchdog.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                let mut auth_failed = false;

                loop {
                    tokio::select! {
                        _ = heartbeat.tick() => {
                            let ping = ClientMessage::Ping {
                                timestamp_ms: Utc::now().timestamp_millis(),
                            };
                            if let Ok(txt) = serde_json::to_string(&ping) {
                                if ws_tx.send(Message::Text(txt)).await.is_err() {
                                    break;
                                }
                            }
                        }
                        _ = watchdog.tick() => {
                            // 1. Detect dead/half-open TCP socket (missed 2+ heartbeats with zero frames)
                            if last_rx_at.elapsed() >= Duration::from_secs(35) {
                                warn!("Remote WS silent for 35s; forcing reconnect");
                                let need_resume = {
                                    let s = snapshot.read();
                                    s.analyzing || (s.active_fen.is_some() && s.lines.is_empty())
                                };
                                if need_resume {
                                    pending_after_connect = last_requested.clone();
                                }
                                let _ = ws_tx.close().await;
                                break;
                            }
                            // 2. Stuck-thinking watchdog: never allow non-infinite analysis to hang indefinitely!
                            if let Some(started) = active_started_at {
                                if started.elapsed() >= Duration::from_millis(active_watchdog_ms) {
                                    let stuck_id = snapshot.read().active_request_id.clone();
                                    if let Some(ref sid) = stuck_id {
                                        let cmsg = serde_json::to_string(&ClientMessage::Cancel {
                                            request_id: sid.clone(),
                                        })
                                        .unwrap();
                                        let _ = ws_tx.send(Message::Text(cmsg)).await;
                                    }
                                    if !active_retried {
                                        if let Some(params) = last_requested.clone() {
                                            active_retried = true;
                                            warn!(
                                                stuck_request_id = ?stuck_id,
                                                elapsed_ms = started.elapsed().as_millis() as u64,
                                                fen = %params.fen,
                                                "Analysis watchdog fired (stuck thinking); retrying once"
                                            );
                                            let retry_id = Uuid::new_v4().to_string();
                                            if send_analyze(&mut ws_tx, &snapshot, retry_id, &params).await {
                                                active_started_at = Some(Instant::now());
                                            } else {
                                                pending_after_connect = Some(params);
                                                break;
                                            }
                                            continue;
                                        }
                                    }
                                    warn!(
                                        stuck_request_id = ?stuck_id,
                                        elapsed_ms = started.elapsed().as_millis() as u64,
                                        "Analysis watchdog fired after retry; clearing stuck thinking state"
                                    );
                                    active_started_at = None;
                                    active_retried = false;
                                    let mut s = snapshot.write();
                                    s.analyzing = false;
                                    s.active_request_id = None;
                                    s.last_error = Some(
                                        "Engine response timed out; will resume on next move".into(),
                                    );
                                }
                            }
                        }
                        cmd = cmd_rx.recv() => {
                            match cmd {
                                Some(ClientCommand::Shutdown) | None => {
                                    let _ = ws_tx.close().await;
                                    return;
                                }
                                Some(ClientCommand::UpdateAuthToken(tok)) => {
                                    if auth_token == tok {
                                        continue;
                                    }
                                    let need_resume = {
                                        let s = snapshot.read();
                                        s.analyzing || (s.active_fen.is_some() && s.lines.is_empty())
                                    };
                                    if need_resume {
                                        pending_after_connect = last_requested.clone();
                                    }
                                    auth_token = tok;
                                    last_dedup_key = None;
                                    let _ = ws_tx.close().await;
                                    break;
                                }
                                Some(ClientCommand::ReconnectNow) => {
                                    let need_resume = {
                                        let s = snapshot.read();
                                        s.analyzing || (s.active_fen.is_some() && s.lines.is_empty())
                                    };
                                    if need_resume {
                                        pending_after_connect = last_requested.clone();
                                    }
                                    let _ = ws_tx.close().await;
                                    break;
                                }
                                Some(ClientCommand::CancelActive) => {
                                    let active_id = snapshot.read().active_request_id.clone();
                                    if let Some(rid) = active_id {
                                        let msg = serde_json::to_string(&ClientMessage::Cancel { request_id: rid }).unwrap();
                                        let _ = ws_tx.send(Message::Text(msg)).await;
                                        let mut s = snapshot.write();
                                        s.analyzing = false;
                                        s.active_request_id = None;
                                    }
                                    active_started_at = None;
                                    active_retried = false;
                                    last_dedup_key = None;
                                    last_requested = None;
                                    pending_after_connect = None;
                                }
                                Some(ClientCommand::Analyze { params, force }) => {
                                    let key = params.dedup_key();
                                    if !force && last_dedup_key.as_deref() == Some(key.as_str()) {
                                        debug!("Suppressing duplicate analysis request");
                                        continue;
                                    }
                                    // Cancel outdated active request cleanly
                                    let prev_id = snapshot.read().active_request_id.clone();
                                    if let Some(old_id) = prev_id {
                                        let cmsg = serde_json::to_string(&ClientMessage::Cancel { request_id: old_id }).unwrap();
                                        let _ = ws_tx.send(Message::Text(cmsg)).await;
                                    }
                                    last_dedup_key = Some(key);
                                    last_requested = Some(params.clone());
                                    let req_id = Uuid::new_v4().to_string();
                                    if !send_analyze(&mut ws_tx, &snapshot, req_id, &params).await {
                                        pending_after_connect = Some(params);
                                        break;
                                    }
                                    active_started_at = if params.infinite {
                                        None
                                    } else {
                                        Some(Instant::now())
                                    };
                                    active_watchdog_ms = params
                                        .time_limit_ms
                                        .unwrap_or(3000)
                                        .saturating_add(6_500)
                                        .max(8_000);
                                    active_retried = false;
                                }
                            }
                        }
                        frame = ws_rx.next() => {
                            match frame {
                                Some(Ok(Message::Text(txt))) => {
                                    last_rx_at = Instant::now();
                                    match serde_json::from_str::<ServerMessage>(&txt) {
                                        Ok(ServerMessage::AuthOk { protocol_version, .. }) => {
                                            let mut s = snapshot.write();
                                            s.connection = ConnectionState::Connected;
                                            s.server_protocol_version = Some(protocol_version);
                                            s.last_error = None;
                                        }
                                        Ok(ServerMessage::AuthError { message }) => {
                                            let mut s = snapshot.write();
                                            s.connection = ConnectionState::AuthFailed(message.clone());
                                            s.last_error = Some(message);
                                            s.analyzing = false;
                                            auth_failed = true;
                                            break;
                                        }
                                        Ok(ServerMessage::Pong { timestamp_ms, .. }) => {
                                            let rtt = (Utc::now().timestamp_millis() - timestamp_ms).max(0) as u64;
                                            snapshot.write().latency_ms = Some(rtt);
                                        }
                                        Ok(ServerMessage::Analysis {
                                            request_id,
                                            depth,
                                            seldepth,
                                            multipv,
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
                                            principal_variation,
                                            is_final,
                                            cached,
                                            engine_id,
                                        }) => {
                                            let mut s = snapshot.write();
                                            // Strict stale response rejection!
                                            if s.active_request_id.as_deref() != Some(request_id.as_str()) {
                                                debug!(stale_id = %request_id, "Rejected stale engine evaluation");
                                                continue;
                                            }
                                            if engine_id.is_some() {
                                                s.active_engine = engine_id;
                                            }
                                            s.lines.insert(
                                                multipv,
                                                AnalysisLine {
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
                                                    principal_variation,
                                                },
                                            );
                                            s.cached = cached;
                                            if is_final {
                                                let elapsed_ms = active_started_at
                                                    .map(|t| t.elapsed().as_millis() as u64)
                                                    .unwrap_or(time_ms);
                                                info!(
                                                    request_id = %request_id,
                                                    depth,
                                                    multipv,
                                                    elapsed_ms,
                                                    cached,
                                                    "WS analysis finalized"
                                                );
                                                s.analyzing = false;
                                                active_started_at = None;
                                                active_retried = false;
                                            }
                                        }
                                        Ok(ServerMessage::Cancelled { request_id }) => {
                                            let mut s = snapshot.write();
                                            if s.active_request_id.as_deref() == Some(request_id.as_str()) {
                                                info!(request_id = %request_id, "WS analysis cancelled by server");
                                                s.analyzing = false;
                                                active_started_at = None;
                                                active_retried = false;
                                            }
                                        }
                                        Ok(ServerMessage::Error { request_id, code, message }) => {
                                            warn!(request_id = ?request_id, code = %code, message = %message, "WS analysis error from server");
                                            let mut s = snapshot.write();
                                            if request_id.is_none() || s.active_request_id == request_id {
                                                s.last_error = Some(format!("[{code}] {message}"));
                                                s.analyzing = false;
                                                active_started_at = None;
                                                active_retried = false;
                                            }
                                        }
                                        Err(e) => {
                                            warn!(error = %e, "Unrecognized WS server frame");
                                        }
                                    }
                                }
                                Some(Ok(Message::Ping(p))) => {
                                    last_rx_at = Instant::now();
                                    let _ = ws_tx.send(Message::Pong(p)).await;
                                }
                                Some(Ok(Message::Pong(_))) => {
                                    last_rx_at = Instant::now();
                                }
                                Some(Ok(Message::Close(_))) | Some(Err(_)) | None => {
                                    warn!("Remote Cheesly analysis WebSocket disconnected; will reconnect");
                                    let need_resume = {
                                        let s = snapshot.read();
                                        s.analyzing || (s.active_fen.is_some() && s.lines.is_empty())
                                    };
                                    if need_resume {
                                        pending_after_connect = last_requested.clone();
                                    }
                                    break;
                                }
                                _ => {}
                            }
                        }
                    }
                }

                if auth_failed {
                    // Wait for updated token or manual reconnect instead of spamming invalid auth
                    while let Some(cmd) = cmd_rx.recv().await {
                        match cmd {
                            ClientCommand::UpdateAuthToken(tok) => {
                                auth_token = tok;
                                attempt = 0;
                                if pending_after_connect.is_none() {
                                    pending_after_connect = last_requested.clone();
                                }
                                break;
                            }
                            ClientCommand::ReconnectNow => {
                                attempt = 0;
                                break;
                            }
                            ClientCommand::Analyze { params, .. } => {
                                last_requested = Some(params.clone());
                                pending_after_connect = Some(params);
                            }
                            ClientCommand::CancelActive => {
                                last_requested = None;
                                pending_after_connect = None;
                            }
                            ClientCommand::Shutdown => return,
                        }
                    }
                    continue;
                }
            }
            Ok(Err(e)) => {
                warn!(error = %e, "Failed to connect to remote Cheesly analysis WebSocket");
                let mut s = snapshot.write();
                s.last_error = Some(format!("Connection failed: {e}"));
                s.analyzing = false;
            }
            Err(_) => {
                warn!("Remote Cheesly analysis WebSocket connect timeout");
                let mut s = snapshot.write();
                s.last_error = Some("Connection timed out".into());
                s.analyzing = false;
            }
        }

        // Exponential backoff with jitter (500ms -> 30s)
        attempt = attempt.saturating_add(1);
        let base_ms = 500u64.saturating_mul(1u64 << attempt.min(6)).min(30_000);
        let jitter: u64 = rand::thread_rng().gen_range(0..=300);
        let wait_ms = base_ms + jitter;
        {
            let mut s = snapshot.write();
            s.connection = ConnectionState::Reconnecting {
                attempt,
                next_retry_ms: wait_ms,
            };
            s.analyzing = false;
        }

        let sleep = tokio::time::sleep(Duration::from_millis(wait_ms));
        tokio::pin!(sleep);
        loop {
            tokio::select! {
                _ = &mut sleep => break,
                cmd = cmd_rx.recv() => {
                    match cmd {
                        Some(ClientCommand::Shutdown) | None => return,
                        Some(ClientCommand::ReconnectNow) => {
                            attempt = 0;
                            break;
                        }
                        Some(ClientCommand::UpdateAuthToken(tok)) => {
                            auth_token = tok;
                            attempt = 0;
                            break;
                        }
                        Some(ClientCommand::Analyze { params, .. }) => {
                            last_requested = Some(params.clone());
                            pending_after_connect = Some(params);
                        }
                        Some(ClientCommand::CancelActive) => {
                            last_requested = None;
                            pending_after_connect = None;
                        }
                    }
                }
            }
        }
    }
}

async fn send_analyze<S>(
    ws_tx: &mut S,
    snapshot: &Arc<RwLock<LiveAnalysisSnapshot>>,
    request_id: String,
    params: &AnalysisParams,
) -> bool
where
    S: futures_util::Sink<Message> + Unpin,
{
    let msg = ClientMessage::Analyze {
        request_id: request_id.clone(),
        fen: params.fen.clone(),
        player_color: params.player_color,
        depth: params.depth,
        multipv: params.multipv,
        time_limit_ms: params.time_limit_ms,
        infinite: params.infinite,
        engine: params.engine.clone(),
    };
    let Ok(txt) = serde_json::to_string(&msg) else {
        return false;
    };
    {
        let mut s = snapshot.write();
        s.active_request_id = Some(request_id.clone());
        s.active_fen = Some(params.fen.clone());
        s.active_engine = Some(
            params
                .engine
                .clone()
                .unwrap_or_else(|| "cheesly".to_string()),
        );
        s.analyzing = true;
        s.lines.clear();
        s.cached = false;
        s.last_error = None;
    }
    info!(
        request_id = %request_id,
        depth = params.depth,
        multipv = params.multipv,
        time_limit_ms = ?params.time_limit_ms,
        infinite = params.infinite,
        fen = %params.fen,
        "WS analyze sent"
    );
    ws_tx.send(Message::Text(txt)).await.is_ok()
}
