use crate::db::record_audit;
use crate::state::AppState;
use axum::extract::ws::{Message, WebSocket};
use cheesly_engine::{AnalysisJob, EngineError};
use cheesly_protocol::{ClientMessage, ServerMessage, PROTOCOL_VERSION};
use cheesly_security::verify_jwt;
use chrono::Utc;
use futures_util::{SinkExt, StreamExt};
use sqlx::Row;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use tokio::sync::mpsc;
use tracing::{debug, info, warn};
use uuid::Uuid;

#[derive(Debug, Clone)]
pub struct WsAuthedUser {
    pub id: Uuid,
    pub email: String,
    pub role: String,
}

pub async fn authenticate_ws_token(state: &AppState, token: &str) -> Result<WsAuthedUser, String> {
    let claims = verify_jwt(&state.config.jwt_secret, token)
        .map_err(|_| "invalid or expired token".to_string())?;
    let user_id = Uuid::parse_str(&claims.sub).map_err(|_| "invalid user id".to_string())?;

    if claims.role == "desktop_client" {
        return Ok(WsAuthedUser {
            id: user_id,
            email: claims.email,
            role: "desktop_client".into(),
        });
    }

    let row = sqlx::query("SELECT email, role, status FROM users WHERE id = $1")
        .bind(user_id)
        .fetch_optional(&state.db)
        .await
        .map_err(|e| format!("database error: {e}"))?
        .ok_or_else(|| "account not found".to_string())?;

    let status: String = row.try_get("status").unwrap_or_default();
    if status != "active" {
        return Err(format!(
            "account status is '{status}'; administrator approval or valid invite required"
        ));
    }
    let email: String = row.try_get("email").unwrap_or_default();
    let role: String = row.try_get("role").unwrap_or_else(|_| "client".into());
    Ok(WsAuthedUser {
        id: user_id,
        email,
        role,
    })
}

pub async fn consume_daily_quota(
    state: &AppState,
    user_id: Uuid,
    role: &str,
) -> Result<(), String> {
    if role == "desktop_client" {
        return Ok(());
    }
    // Reset counter if new UTC date, then increment atomically only if below daily_quota
    let row = sqlx::query(
        r#"
        UPDATE users
        SET daily_used = CASE WHEN quota_reset_date < CURRENT_DATE THEN 1 ELSE daily_used + 1 END,
            quota_reset_date = CURRENT_DATE,
            updated_at = NOW()
        WHERE id = $1
          AND status = 'active'
          AND (quota_reset_date < CURRENT_DATE OR daily_used < daily_quota)
        RETURNING daily_used, daily_quota
        "#,
    )
    .bind(user_id)
    .fetch_optional(&state.db)
    .await
    .map_err(|e| format!("quota check failed: {e}"))?;

    if row.is_none() {
        return Err("daily analysis quota reached or account inactive".into());
    }
    Ok(())
}

pub async fn handle_socket(
    socket: WebSocket,
    state: Arc<AppState>,
    initial_token: Option<String>,
    client_ip: Option<String>,
) {
    state.active_ws_clients.fetch_add(1, Ordering::Relaxed);
    let (mut ws_tx, mut ws_rx) = socket.split();

    let (out_tx, mut out_rx) = mpsc::channel::<ServerMessage>(128);

    // Writer task
    let writer = tokio::spawn(async move {
        while let Some(msg) = out_rx.recv().await {
            match serde_json::to_string(&msg) {
                Ok(text) => {
                    if ws_tx.send(Message::Text(text)).await.is_err() {
                        break;
                    }
                }
                Err(e) => warn!(error = %e, "Failed to serialize WS server message"),
            }
        }
        let _ = ws_tx.close().await;
    });

    let mut authed_user: Option<WsAuthedUser> = None;
    let mut active_request_id: Option<String> = None;

    if let Some(tok) = initial_token {
        match authenticate_ws_token(&state, &tok).await {
            Ok(user) => {
                if try_acquire_user_ws_slot(&state, user.id) {
                    let _ = out_tx
                        .send(ServerMessage::AuthOk {
                            user_id: user.id.to_string(),
                            email: user.email.clone(),
                            role: user.role.clone(),
                            protocol_version: PROTOCOL_VERSION.to_string(),
                        })
                        .await;
                    authed_user = Some(user);
                } else {
                    let _ = out_tx
                        .send(ServerMessage::AuthError {
                            message: "maximum concurrent WebSocket connections exceeded".into(),
                        })
                        .await;
                    drop(out_tx);
                    let _ = writer.await;
                    state.active_ws_clients.fetch_sub(1, Ordering::Relaxed);
                    return;
                }
            }
            Err(err) => {
                let _ = out_tx.send(ServerMessage::AuthError { message: err }).await;
            }
        }
    }

    while let Some(Ok(frame)) = ws_rx.next().await {
        match frame {
            Message::Text(text) => {
                if text.len() > 8192 {
                    let _ = out_tx
                        .send(ServerMessage::Error {
                            request_id: None,
                            code: "payload_too_large".into(),
                            message: "WebSocket frame exceeds 8KB limit".into(),
                        })
                        .await;
                    continue;
                }
                let parsed: ClientMessage = match serde_json::from_str(&text) {
                    Ok(m) => m,
                    Err(e) => {
                        let _ = out_tx
                            .send(ServerMessage::Error {
                                request_id: None,
                                code: "invalid_json".into(),
                                message: format!("malformed request: {e}"),
                            })
                            .await;
                        continue;
                    }
                };

                match parsed {
                    ClientMessage::Ping { timestamp_ms } => {
                        let _ = out_tx
                            .send(ServerMessage::Pong {
                                timestamp_ms,
                                server_time_ms: Utc::now().timestamp_millis(),
                            })
                            .await;
                    }
                    ClientMessage::Auth { token } => {
                        if let Some(prev) = authed_user.take() {
                            release_user_ws_slot(&state, prev.id);
                        }
                        match authenticate_ws_token(&state, &token).await {
                            Ok(user) => {
                                if !try_acquire_user_ws_slot(&state, user.id) {
                                    let _ = out_tx
                                        .send(ServerMessage::AuthError {
                                            message: "maximum concurrent connections exceeded"
                                                .into(),
                                        })
                                        .await;
                                    continue;
                                }
                                let _ = out_tx
                                    .send(ServerMessage::AuthOk {
                                        user_id: user.id.to_string(),
                                        email: user.email.clone(),
                                        role: user.role.clone(),
                                        protocol_version: PROTOCOL_VERSION.to_string(),
                                    })
                                    .await;
                                authed_user = Some(user);
                            }
                            Err(msg) => {
                                let _ =
                                    out_tx.send(ServerMessage::AuthError { message: msg }).await;
                            }
                        }
                    }
                    ClientMessage::Cancel { request_id } => {
                        let cancelled = state.cancel_any(&request_id);
                        if active_request_id.as_deref() == Some(&request_id) {
                            active_request_id = None;
                        }
                        if cancelled {
                            let _ = out_tx.send(ServerMessage::Cancelled { request_id }).await;
                        }
                    }
                    ClientMessage::Analyze {
                        request_id,
                        fen,
                        player_color: _,
                        depth,
                        multipv,
                        time_limit_ms,
                        infinite,
                        engine: requested_engine,
                    } => {
                        let Some(ref user) = authed_user else {
                            let _ = out_tx
                                .send(ServerMessage::Error {
                                    request_id: Some(request_id),
                                    code: "unauthorized".into(),
                                    message: "authentication required before analysis".into(),
                                })
                                .await;
                            continue;
                        };

                        if request_id.trim().is_empty() || request_id.len() > 128 {
                            let _ = out_tx
                                .send(ServerMessage::Error {
                                    request_id: None,
                                    code: "invalid_request_id".into(),
                                    message: "request_id must be 1..128 characters".into(),
                                })
                                .await;
                            continue;
                        }

                        if !state
                            .rate_limiter
                            .check_and_record(&format!("ws:{}", user.id))
                        {
                            let _ = out_tx
                                .send(ServerMessage::Error {
                                    request_id: Some(request_id),
                                    code: "rate_limited".into(),
                                    message: "rate limit exceeded; slow down requests".into(),
                                })
                                .await;
                            continue;
                        }

                        if let Err(quota_err) =
                            consume_daily_quota(&state, user.id, &user.role).await
                        {
                            let _ = out_tx
                                .send(ServerMessage::Error {
                                    request_id: Some(request_id),
                                    code: "quota_exceeded".into(),
                                    message: quota_err,
                                })
                                .await;
                            continue;
                        }

                        let (engine_id, engine) =
                            match state.resolve_engine(requested_engine.as_deref()) {
                                Ok(pair) => pair,
                                Err(msg) => {
                                    let _ = out_tx
                                        .send(ServerMessage::Error {
                                            request_id: Some(request_id),
                                            code: "invalid_engine".into(),
                                            message: msg,
                                        })
                                        .await;
                                    continue;
                                }
                            };

                        // Cancel any prior in-flight analysis on this connection automatically
                        if let Some(prev_id) = active_request_id.replace(request_id.clone()) {
                            if prev_id != request_id {
                                state.cancel_any(&prev_id);
                            }
                        }

                        let out_tx_clone = out_tx.clone();
                        let req_id_clone = request_id.clone();
                        let engine_id_str = engine_id.to_string();
                        let job = AnalysisJob {
                            request_id: request_id.clone(),
                            fen,
                            depth,
                            multipv,
                            time_limit_ms,
                            infinite,
                        };
                        let user_id = user.id;
                        let db = state.db.clone();
                        let ip_clone = client_ip.clone();

                        tokio::spawn(async move {
                            let (prog_tx, mut prog_rx) =
                                mpsc::channel::<cheesly_engine::AnalysisUpdate>(64);
                            let fwd_tx = out_tx_clone.clone();
                            let forwarder = tokio::spawn(async move {
                                while let Some(upd) = prog_rx.recv().await {
                                    let best_move = upd.best_move;
                                    if fwd_tx
                                        .send(ServerMessage::Analysis {
                                            request_id: upd.request_id,
                                            depth: upd.depth,
                                            seldepth: upd.seldepth,
                                            multipv: upd.multipv,
                                            best_move,
                                            ponder: upd.ponder,
                                            evaluation_cp: upd.evaluation_cp,
                                            mate: upd.mate,
                                            wdl: upd.wdl,
                                            nodes: upd.nodes,
                                            nps: upd.nps,
                                            time_ms: upd.time_ms,
                                            hashfull: upd.hashfull,
                                            tbhits: upd.tbhits,
                                            principal_variation: upd.principal_variation,
                                            is_final: upd.is_final,
                                            cached: upd.cached,
                                            engine_id: Some(engine_id_str.clone()),
                                        })
                                        .await
                                        .is_err()
                                    {
                                        break;
                                    }
                                }
                            });

                            let res = engine.analyze_stream(job, prog_tx).await;
                            let _ = forwarder.await;

                            match res {
                                Ok(_) => {
                                    debug!(user_id = %user_id, request_id = %req_id_clone, "WS analysis finished");
                                }
                                Err(EngineError::Cancelled) => {
                                    let _ = out_tx_clone
                                        .send(ServerMessage::Cancelled {
                                            request_id: req_id_clone,
                                        })
                                        .await;
                                }
                                Err(EngineError::InvalidFen(msg)) => {
                                    let _ = out_tx_clone
                                        .send(ServerMessage::Error {
                                            request_id: Some(req_id_clone),
                                            code: "invalid_fen".into(),
                                            message: msg,
                                        })
                                        .await;
                                }
                                Err(EngineError::QueueFull) => {
                                    let _ = out_tx_clone
                                        .send(ServerMessage::Error {
                                            request_id: Some(req_id_clone),
                                            code: "server_busy".into(),
                                            message: "analysis queue full; retry shortly".into(),
                                        })
                                        .await;
                                }
                                Err(err) => {
                                    record_audit(
                                        &db,
                                        Some(user_id),
                                        "ws_analysis_error",
                                        "engine",
                                        ip_clone.as_deref(),
                                        serde_json::json!({ "error": err.to_string() }),
                                    )
                                    .await;
                                    let _ = out_tx_clone
                                        .send(ServerMessage::Error {
                                            request_id: Some(req_id_clone),
                                            code: "engine_error".into(),
                                            message: err.to_string(),
                                        })
                                        .await;
                                }
                            }
                        });
                    }
                }
            }
            Message::Ping(_) => {}
            Message::Close(_) => break,
            _ => {}
        }
    }

    // Cleanup session & cancel in-flight engine analysis immediately
    if let Some(req_id) = active_request_id {
        state.cancel_any(&req_id);
    }
    if let Some(user) = authed_user {
        release_user_ws_slot(&state, user.id);
        info!(user_id = %user.id, "WS client disconnected");
    }
    drop(out_tx);
    let _ = writer.await;
    state.active_ws_clients.fetch_sub(1, Ordering::Relaxed);
}

fn try_acquire_user_ws_slot(state: &AppState, user_id: Uuid) -> bool {
    let mut entry = state.ws_per_user.entry(user_id).or_insert(0);
    if *entry >= state.config.max_concurrent_ws_per_user {
        return false;
    }
    *entry += 1;
    true
}

fn release_user_ws_slot(state: &AppState, user_id: Uuid) {
    if let Some(mut entry) = state.ws_per_user.get_mut(&user_id) {
        if *entry > 0 {
            *entry -= 1;
        }
    }
}
