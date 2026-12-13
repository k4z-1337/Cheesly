use crate::db::record_audit;
use crate::legal::get_legal_document;
use crate::portal::{ADMIN_PORTAL_HTML, PORTAL_HTML};
use crate::state::AppState;
use crate::ws::{consume_daily_quota, handle_socket};
use axum::body::Body;
use axum::extract::{DefaultBodyLimit, Path, Query, State, WebSocketUpgrade};
use axum::http::{header, HeaderMap, HeaderValue, Request, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use cheesly_core::{ReleaseChannel, APP_NAME, APP_VERSION};
use cheesly_engine::{AnalysisJob, EngineError};
use cheesly_protocol::*;
use cheesly_security::{
    constant_time_eq, hash_password, issue_jwt, verify_artifact_file, verify_jwt, verify_password,
    verify_signed_manifest, ManifestValidationPolicy,
};
use chrono::{Duration, Utc};
use futures_util::StreamExt;
use semver::Version;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::Row;
use std::path::PathBuf;
use std::str::FromStr;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use tokio::io::AsyncWriteExt;
use tokio::sync::mpsc;
use tokio_util::io::ReaderStream;
use tracing::{info, warn};
use uuid::Uuid;

pub fn build_router(state: Arc<AppState>) -> Router {
    let upload_route = Router::new()
        .route(
            "/api/v1/admin/releases/upload/:version/:platform",
            post(admin_upload_release_artifact),
        )
        .layer(DefaultBodyLimit::max(256 * 1024 * 1024)); // 256 MiB release zip limit

    Router::new()
        // Public Download & Status Site + Separate Admin Console
        .route("/", get(portal_index))
        .route("/admin", get(admin_portal_index))
        // Public health, status, engine info, legal docs
        .route("/api/v1/health", get(health))
        .route("/api/v1/status", get(status))
        .route("/api/v1/engine/info", get(engine_info))
        .route("/api/v1/legal/:doc", get(legal_doc))
        // Authentication & Client Portal
        .route("/api/v1/auth/register", post(register))
        .route("/api/v1/auth/login", post(login))
        .route("/api/v1/auth/device", post(device_session))
        .route("/api/v1/me", get(get_me))
        .route("/api/v1/billing/invoices", get(list_my_invoices))
        .route("/api/v1/billing/invoices/export", get(export_my_invoices))
        // Remote Stockfish Analysis
        .route("/api/v1/analyze", post(analyze_http))
        .route("/api/v1/analyze/cancel", post(analyze_cancel))
        .route("/api/v1/ws", get(ws_upgrade))
        // Automatic Updates
        .route("/api/v1/updates/latest", get(updates_latest))
        .route("/api/v1/updates/releases", get(updates_releases))
        .route(
            "/api/v1/updates/download/:version/:platform",
            get(updates_download),
        )
        .route("/api/v1/updates/changelog", get(updates_changelog))
        // Protected Admin APIs
        .route("/api/v1/admin/users", get(admin_list_users))
        .route("/api/v1/admin/users/:id/status", post(admin_update_user))
        .route(
            "/api/v1/admin/invites",
            get(admin_list_invites).post(admin_create_invite),
        )
        .route("/api/v1/admin/invites/:code", delete(admin_revoke_invite))
        .route(
            "/api/v1/admin/invoices",
            get(admin_list_invoices).post(admin_create_invoice),
        )
        .route(
            "/api/v1/admin/invoices/:id/status",
            post(admin_update_invoice_status),
        )
        .route("/api/v1/admin/audit-logs", get(admin_audit_logs))
        .route("/api/v1/admin/engine/logs", get(admin_engine_logs))
        .route("/api/v1/admin/engine/recycle", post(admin_recycle_engine))
        .route(
            "/api/v1/admin/releases/publish",
            post(admin_publish_release),
        )
        .route(
            "/api/v1/admin/releases/rollback",
            post(admin_rollback_release),
        )
        .merge(upload_route)
        .layer(middleware::from_fn(security_headers_middleware))
        .with_state(state)
}

async fn security_headers_middleware(req: Request<Body>, next: Next) -> Response {
    let mut resp = next.run(req).await;
    let headers = resp.headers_mut();
    headers.insert(
        "X-Content-Type-Options",
        HeaderValue::from_static("nosniff"),
    );
    headers.insert("X-Frame-Options", HeaderValue::from_static("DENY"));
    headers.insert("Referrer-Policy", HeaderValue::from_static("no-referrer"));
    headers.insert(
        "Strict-Transport-Security",
        HeaderValue::from_static("max-age=31536000; includeSubDomains"),
    );
    headers.insert(
        "Permissions-Policy",
        HeaderValue::from_static("camera=(), microphone=(), geolocation=()"),
    );
    headers.insert(
        "Content-Security-Policy",
        HeaderValue::from_static(
            "default-src 'self'; script-src 'self' 'unsafe-inline'; style-src 'self' 'unsafe-inline'; connect-src 'self' wss: https:;",
        ),
    );
    resp
}

#[derive(Debug, Serialize)]
struct ErrorBody {
    error: String,
    message: String,
}

fn api_error(status: StatusCode, code: &str, message: impl Into<String>) -> Response {
    (
        status,
        Json(ErrorBody {
            error: code.to_string(),
            message: message.into(),
        }),
    )
        .into_response()
}

fn client_ip(headers: &HeaderMap) -> Option<String> {
    if let Some(v) = headers
        .get("cf-connecting-ip")
        .and_then(|v| v.to_str().ok())
    {
        return Some(v.trim().to_string());
    }
    if let Some(v) = headers.get("x-forwarded-for").and_then(|v| v.to_str().ok()) {
        return v.split(',').next().map(|s| s.trim().to_string());
    }
    None
}

fn bearer_token(headers: &HeaderMap) -> Option<String> {
    let auth = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    auth.strip_prefix("Bearer ").map(|t| t.trim().to_string())
}

struct AuthedUser {
    id: Uuid,
    email: String,
    role: String,
    status: String,
}

async fn require_user(
    state: &AppState,
    headers: &HeaderMap,
    require_active: bool,
) -> Result<AuthedUser, Response> {
    let Some(token) = bearer_token(headers) else {
        return Err(api_error(
            StatusCode::UNAUTHORIZED,
            "unauthorized",
            "missing Bearer token",
        ));
    };
    let claims = verify_jwt(&state.config.jwt_secret, &token).map_err(|_| {
        api_error(
            StatusCode::UNAUTHORIZED,
            "invalid_token",
            "invalid or expired authentication token",
        )
    })?;
    let id = Uuid::parse_str(&claims.sub)
        .map_err(|_| api_error(StatusCode::UNAUTHORIZED, "invalid_token", "invalid subject"))?;
    let row = sqlx::query("SELECT email, role, status FROM users WHERE id = $1")
        .bind(id)
        .fetch_optional(&state.db)
        .await
        .map_err(|e| api_error(StatusCode::INTERNAL_SERVER_ERROR, "db_error", e.to_string()))?
        .ok_or_else(|| api_error(StatusCode::UNAUTHORIZED, "unauthorized", "user not found"))?;

    let email: String = row.try_get("email").unwrap_or_default();
    let role: String = row.try_get("role").unwrap_or_else(|_| "client".into());
    let status: String = row.try_get("status").unwrap_or_default();
    if require_active && status != "active" {
        return Err(api_error(
            StatusCode::FORBIDDEN,
            "account_not_active",
            format!("account status is '{status}'; admin approval or invite code required"),
        ));
    }
    Ok(AuthedUser {
        id,
        email,
        role,
        status,
    })
}

async fn require_admin(state: &AppState, headers: &HeaderMap) -> Result<Option<Uuid>, Response> {
    if let Some(admin_hdr) = headers.get("x-admin-token").and_then(|v| v.to_str().ok()) {
        if constant_time_eq(admin_hdr.trim(), &state.config.admin_api_token) {
            return Ok(None);
        }
        return Err(api_error(
            StatusCode::FORBIDDEN,
            "forbidden",
            "invalid administrator token",
        ));
    }
    let user = require_user(state, headers, true).await?;
    if user.role != "admin" {
        return Err(api_error(
            StatusCode::FORBIDDEN,
            "forbidden",
            "administrator privileges required",
        ));
    }
    Ok(Some(user.id))
}

fn validate_safe_segment(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
        && !s.contains("..")
}

// ============================================================================
// Public Handlers
// ============================================================================

async fn portal_index() -> Html<&'static str> {
    Html(PORTAL_HTML)
}

async fn admin_portal_index() -> Html<&'static str> {
    Html(ADMIN_PORTAL_HTML)
}

async fn health(State(state): State<Arc<AppState>>) -> Json<HealthResponse> {
    let db_ok = sqlx::query("SELECT 1").execute(&state.db).await.is_ok();
    let engine_ok = state.engine.is_ready();
    Json(HealthResponse {
        status: if db_ok && engine_ok {
            "ok".into()
        } else {
            "degraded".into()
        },
        service: format!("{APP_NAME} Remote Analysis & Update Server"),
        version: APP_VERSION.to_string(),
        protocol_version: PROTOCOL_VERSION.to_string(),
        database_ok: db_ok,
        engine_pool_ready: engine_ok,
        timestamp: Utc::now(),
    })
}

async fn status(State(state): State<Arc<AppState>>) -> Json<StatusResponse> {
    let stats = state.engine.stats();
    Json(StatusResponse {
        service: APP_NAME.to_string(),
        version: APP_VERSION.to_string(),
        uptime_seconds: state.started_at.elapsed().as_secs(),
        active_ws_clients: state.active_ws_clients.load(Ordering::Relaxed),
        engine_instances_total: stats.total_instances,
        engine_instances_busy: stats.busy_instances,
        queued_requests: stats.queued_requests,
        completed_analyses: stats.completed_analyses,
        cache_hits: stats.cache_hits,
        cache_entries: stats.cache_entries,
        server_time: Utc::now(),
    })
}

async fn engine_info(State(state): State<Arc<AppState>>) -> Json<EngineInfoResponse> {
    let mut info = state.engine.engine_info();
    info.available_engines = state.available_engines();
    Json(info)
}

async fn legal_doc(Path(doc): Path<String>) -> Response {
    match get_legal_document(&doc) {
        Some(d) => Json(d).into_response(),
        None => api_error(
            StatusCode::NOT_FOUND,
            "not_found",
            "available legal docs: terms, privacy, disclaimer, acceptable-use",
        ),
    }
}

// ============================================================================
// Auth & Client Portal
// ============================================================================

async fn register(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<RegisterRequest>,
) -> Response {
    let ip = client_ip(&headers);
    if !state
        .rate_limiter
        .check_and_record(&format!("reg:{}", ip.as_deref().unwrap_or("unknown")))
    {
        return api_error(
            StatusCode::TOO_MANY_REQUESTS,
            "rate_limited",
            "too many registration attempts",
        );
    }

    if !req.accepted_terms {
        return api_error(
            StatusCode::BAD_REQUEST,
            "terms_required",
            "you must accept the Terms of Service and Permitted Use Policy",
        );
    }
    let email = req.email.trim().to_ascii_lowercase();
    if !email.contains('@') || email.len() < 5 || email.len() > 254 {
        return api_error(
            StatusCode::BAD_REQUEST,
            "invalid_email",
            "valid email required",
        );
    }
    let password_hash = match hash_password(&req.password) {
        Ok(h) => h,
        Err(e) => return api_error(StatusCode::BAD_REQUEST, "weak_password", e.to_string()),
    };

    let display_name = req
        .display_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| email.split('@').next().unwrap_or("User"))
        .to_string();

    let mut tx = match state.db.begin().await {
        Ok(t) => t,
        Err(e) => return api_error(StatusCode::INTERNAL_SERVER_ERROR, "db_error", e.to_string()),
    };

    // Determine account status: invite code activates immediately; otherwise requires admin approval.
    let mut initial_status = "pending_approval";
    let mut used_invite: Option<String> = None;

    if let Some(code_raw) = req
        .invite_code
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let updated = sqlx::query(
            r#"
            UPDATE invite_codes
            SET uses = uses + 1
            WHERE code = $1
              AND active = TRUE
              AND uses < max_uses
              AND (expires_at IS NULL OR expires_at > NOW())
            RETURNING code
            "#,
        )
        .bind(code_raw)
        .fetch_optional(&mut *tx)
        .await;

        match updated {
            Ok(Some(_)) => {
                initial_status = "active";
                used_invite = Some(code_raw.to_string());
            }
            Ok(None) => {
                let _ = tx.rollback().await;
                return api_error(
                    StatusCode::BAD_REQUEST,
                    "invalid_invite_code",
                    "invite code is invalid, expired, or fully redeemed",
                );
            }
            Err(e) => {
                let _ = tx.rollback().await;
                return api_error(StatusCode::INTERNAL_SERVER_ERROR, "db_error", e.to_string());
            }
        }
    }

    let user_id = Uuid::new_v4();
    let inserted = sqlx::query(
        r#"
        INSERT INTO users (id, email, display_name, password_hash, role, status, plan_tier, daily_quota, invite_code_used)
        VALUES ($1, $2, $3, $4, 'client', $5, 'standard', 500, $6)
        RETURNING created_at
        "#,
    )
    .bind(user_id)
    .bind(&email)
    .bind(&display_name)
    .bind(&password_hash)
    .bind(initial_status)
    .bind(&used_invite)
    .fetch_one(&mut *tx)
    .await;

    let created_at = match inserted {
        Ok(r) => r
            .try_get::<chrono::DateTime<Utc>, _>("created_at")
            .unwrap_or_else(|_| Utc::now()),
        Err(e) => {
            let _ = tx.rollback().await;
            if e.to_string().contains("unique") || e.to_string().contains("duplicate") {
                return api_error(
                    StatusCode::CONFLICT,
                    "email_exists",
                    "an account with this email already exists",
                );
            }
            return api_error(StatusCode::INTERNAL_SERVER_ERROR, "db_error", e.to_string());
        }
    };

    if let Err(e) = tx.commit().await {
        return api_error(StatusCode::INTERNAL_SERVER_ERROR, "db_error", e.to_string());
    }

    record_audit(
        &state.db,
        Some(user_id),
        "user_register",
        "users",
        ip.as_deref(),
        serde_json::json!({ "email": email, "status": initial_status, "invite_used": used_invite.is_some() }),
    )
    .await;

    let ttl = 86_400;
    let token = issue_jwt(
        &state.config.jwt_secret,
        &user_id.to_string(),
        &email,
        "client",
        ttl,
    )
    .unwrap_or_default();

    (
        StatusCode::CREATED,
        Json(AuthResponse {
            access_token: token,
            token_type: "Bearer".into(),
            expires_in_seconds: ttl,
            user: UserProfile {
                id: user_id.to_string(),
                email,
                display_name,
                role: "client".into(),
                status: initial_status.into(),
                plan_tier: "standard".into(),
                daily_quota: 500,
                daily_used: 0,
                created_at,
            },
        }),
    )
        .into_response()
}

async fn login(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<LoginRequest>,
) -> Response {
    let ip = client_ip(&headers);
    if !state
        .rate_limiter
        .check_and_record(&format!("login:{}", ip.as_deref().unwrap_or("unknown")))
    {
        return api_error(
            StatusCode::TOO_MANY_REQUESTS,
            "rate_limited",
            "too many login attempts",
        );
    }

    let email = req.email.trim().to_ascii_lowercase();
    let row = sqlx::query(
        "SELECT id, email, display_name, password_hash, role, status, plan_tier, daily_quota, daily_used, created_at FROM users WHERE email = $1",
    )
    .bind(&email)
    .fetch_optional(&state.db)
    .await;

    let Ok(Some(row)) = row else {
        return api_error(
            StatusCode::UNAUTHORIZED,
            "invalid_credentials",
            "invalid email or password",
        );
    };

    let hash: String = row.try_get("password_hash").unwrap_or_default();
    if !verify_password(&req.password, &hash) {
        record_audit(
            &state.db,
            None,
            "login_failed",
            "auth",
            ip.as_deref(),
            serde_json::json!({ "email": email }),
        )
        .await;
        return api_error(
            StatusCode::UNAUTHORIZED,
            "invalid_credentials",
            "invalid email or password",
        );
    }

    let id: Uuid = row.try_get("id").unwrap();
    let role: String = row.try_get("role").unwrap_or_else(|_| "client".into());
    let status: String = row.try_get("status").unwrap_or_default();
    if status == "suspended" {
        return api_error(
            StatusCode::FORBIDDEN,
            "account_suspended",
            "this account has been suspended",
        );
    }

    let ttl = 86_400;
    let token = match issue_jwt(
        &state.config.jwt_secret,
        &id.to_string(),
        &email,
        &role,
        ttl,
    ) {
        Ok(t) => t,
        Err(e) => {
            return api_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "jwt_error",
                e.to_string(),
            )
        }
    };

    record_audit(
        &state.db,
        Some(id),
        "login_success",
        "auth",
        ip.as_deref(),
        serde_json::json!({ "role": role }),
    )
    .await;

    Json(AuthResponse {
        access_token: token,
        token_type: "Bearer".into(),
        expires_in_seconds: ttl,
        user: UserProfile {
            id: id.to_string(),
            email,
            display_name: row.try_get("display_name").unwrap_or_default(),
            role,
            status,
            plan_tier: row
                .try_get("plan_tier")
                .unwrap_or_else(|_| "standard".into()),
            daily_quota: row.try_get("daily_quota").unwrap_or(500),
            daily_used: row.try_get("daily_used").unwrap_or(0),
            created_at: row.try_get("created_at").unwrap_or_else(|_| Utc::now()),
        },
    })
    .into_response()
}

#[derive(Deserialize)]
struct DeviceSessionRequest {
    device_id: String,
    client_version: Option<String>,
}

/// Issues a rate-limited, scoped client JWT for the Cheesly desktop app so users can
/// press Start immediately without an account wall, while Admin endpoints remain strictly RBAC-protected.
async fn device_session(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<DeviceSessionRequest>,
) -> Response {
    let ip = client_ip(&headers);
    if !state
        .rate_limiter
        .check_and_record(&format!("dev:{}", ip.as_deref().unwrap_or("unknown")))
    {
        return api_error(
            StatusCode::TOO_MANY_REQUESTS,
            "rate_limited",
            "too many session requests",
        );
    }

    let Ok(device_uuid) = Uuid::parse_str(req.device_id.trim()) else {
        return api_error(
            StatusCode::BAD_REQUEST,
            "invalid_device_id",
            "device_id must be a valid UUID",
        );
    };

    let email = format!("device-{}@client.cheesly.local", device_uuid.simple());
    let ttl = 86_400;
    let token = match issue_jwt(
        &state.config.jwt_secret,
        &device_uuid.to_string(),
        &email,
        "desktop_client",
        ttl,
    ) {
        Ok(t) => t,
        Err(e) => {
            return api_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "jwt_error",
                e.to_string(),
            )
        }
    };

    record_audit(
        &state.db,
        None,
        "device_session_issued",
        "auth",
        ip.as_deref(),
        serde_json::json!({ "device_id": device_uuid.to_string(), "client_version": req.client_version }),
    )
    .await;

    Json(serde_json::json!({
        "access_token": token,
        "token_type": "Bearer",
        "expires_in_seconds": ttl,
        "device_id": device_uuid.to_string()
    }))
    .into_response()
}

async fn get_me(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    let user = match require_user(&state, &headers, false).await {
        Ok(u) => u,
        Err(resp) => return resp,
    };
    let row = sqlx::query(
        "SELECT id, email, display_name, role, status, plan_tier, daily_quota, daily_used, created_at FROM users WHERE id = $1",
    )
    .bind(user.id)
    .fetch_one(&state.db)
    .await;
    match row {
        Ok(r) => Json(UserProfile {
            id: user.id.to_string(),
            email: r.try_get("email").unwrap_or(user.email),
            display_name: r.try_get("display_name").unwrap_or_default(),
            role: r.try_get("role").unwrap_or(user.role),
            status: r.try_get("status").unwrap_or(user.status),
            plan_tier: r.try_get("plan_tier").unwrap_or_else(|_| "standard".into()),
            daily_quota: r.try_get("daily_quota").unwrap_or(500),
            daily_used: r.try_get("daily_used").unwrap_or(0),
            created_at: r.try_get("created_at").unwrap_or_else(|_| Utc::now()),
        })
        .into_response(),
        Err(e) => api_error(StatusCode::INTERNAL_SERVER_ERROR, "db_error", e.to_string()),
    }
}

async fn list_my_invoices(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    let user = match require_user(&state, &headers, false).await {
        Ok(u) => u,
        Err(resp) => return resp,
    };
    let rows = sqlx::query(
        "SELECT id, invoice_number, user_id, amount_cents, currency, status, description, period_start, period_end, created_at FROM invoices WHERE user_id = $1 ORDER BY created_at DESC",
    )
    .bind(user.id)
    .fetch_all(&state.db)
    .await;

    match rows {
        Ok(rows) => {
            let list: Vec<InvoiceDto> = rows.into_iter().map(row_to_invoice).collect();
            Json(list).into_response()
        }
        Err(e) => api_error(StatusCode::INTERNAL_SERVER_ERROR, "db_error", e.to_string()),
    }
}

#[derive(Deserialize)]
struct ExportQuery {
    format: Option<String>,
}

async fn export_my_invoices(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(q): Query<ExportQuery>,
) -> Response {
    let user = match require_user(&state, &headers, false).await {
        Ok(u) => u,
        Err(resp) => return resp,
    };
    let rows = sqlx::query(
        "SELECT id, invoice_number, user_id, amount_cents, currency, status, description, period_start, period_end, created_at FROM invoices WHERE user_id = $1 ORDER BY created_at DESC",
    )
    .bind(user.id)
    .fetch_all(&state.db)
    .await;
    let Ok(rows) = rows else {
        return api_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "db_error",
            "query failed",
        );
    };
    let list: Vec<InvoiceDto> = rows.into_iter().map(row_to_invoice).collect();

    if q.format.as_deref() == Some("csv") {
        let mut csv =
            String::from("invoice_number,amount_cents,currency,status,description,created_at\n");
        for inv in list {
            csv.push_str(&format!(
                "{},{},{},{},\"{}\",{}\n",
                inv.invoice_number,
                inv.amount_cents,
                inv.currency,
                inv.status,
                inv.description.replace('"', "\"\""),
                inv.created_at.to_rfc3339()
            ));
        }
        return (
            [
                (header::CONTENT_TYPE, "text/csv; charset=utf-8"),
                (
                    header::CONTENT_DISPOSITION,
                    "attachment; filename=\"cheesly-invoices.csv\"",
                ),
            ],
            csv,
        )
            .into_response();
    }

    (
        [
            (header::CONTENT_TYPE, "application/json"),
            (
                header::CONTENT_DISPOSITION,
                "attachment; filename=\"cheesly-invoices.json\"",
            ),
        ],
        serde_json::to_string_pretty(&list).unwrap_or_else(|_| "[]".into()),
    )
        .into_response()
}

// ============================================================================
// Remote Stockfish Analysis (REST + WS)
// ============================================================================

async fn analyze_http(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<AnalyzeHttpRequest>,
) -> Response {
    let user = match require_user(&state, &headers, true).await {
        Ok(u) => u,
        Err(resp) => return resp,
    };
    if !state
        .rate_limiter
        .check_and_record(&format!("http:{}", user.id))
    {
        return api_error(
            StatusCode::TOO_MANY_REQUESTS,
            "rate_limited",
            "analysis rate limit exceeded",
        );
    }
    if let Err(err) = consume_daily_quota(&state, user.id, &user.role).await {
        return api_error(StatusCode::TOO_MANY_REQUESTS, "quota_exceeded", err);
    }

    let request_id = req
        .request_id
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| Uuid::new_v4().to_string());

    let (tx, mut rx) = mpsc::channel::<cheesly_engine::AnalysisUpdate>(64);
    let drain = tokio::spawn(async move {
        let mut cached = false;
        while let Some(u) = rx.recv().await {
            if u.cached {
                cached = true;
            }
        }
        cached
    });

    let (engine_id, pool) = match state.resolve_engine(req.engine.as_deref()) {
        Ok(pair) => pair,
        Err(msg) => return api_error(StatusCode::BAD_REQUEST, "invalid_engine", msg),
    };

    let job = AnalysisJob {
        request_id: request_id.clone(),
        fen: req.fen.clone(),
        depth: req.depth,
        multipv: req.multipv,
        time_limit_ms: req.time_limit_ms,
        infinite: false,
    };

    match pool.analyze_stream(job, tx).await {
        Ok(lines) => {
            let cached = drain.await.unwrap_or(false);
            let best = lines
                .first()
                .map(|l| l.best_move.clone())
                .unwrap_or_default();
            let ponder = lines.first().and_then(|l| l.ponder.clone());
            let depth = lines.first().map(|l| l.depth).unwrap_or(0);
            Json(AnalyzeHttpResponse {
                request_id,
                fen: req.fen,
                best_move: best,
                ponder,
                depth,
                lines,
                cached,
                engine_id: Some(engine_id.to_string()),
            })
            .into_response()
        }
        Err(EngineError::InvalidFen(msg)) => api_error(StatusCode::BAD_REQUEST, "invalid_fen", msg),
        Err(EngineError::QueueFull) => api_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "server_busy",
            "engine queue full; retry shortly",
        ),
        Err(EngineError::Cancelled) => api_error(
            StatusCode::REQUEST_TIMEOUT,
            "cancelled",
            "analysis request was cancelled",
        ),
        Err(err) => api_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "engine_error",
            err.to_string(),
        ),
    }
}

async fn analyze_cancel(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<CancelAnalysisRequest>,
) -> Response {
    if let Err(resp) = require_user(&state, &headers, true).await {
        return resp;
    }
    let cancelled = state.cancel_any(&req.request_id);
    Json(CancelAnalysisResponse {
        request_id: req.request_id,
        cancelled,
    })
    .into_response()
}

#[derive(Deserialize)]
struct WsQuery {
    token: Option<String>,
}

async fn ws_upgrade(
    ws: WebSocketUpgrade,
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(q): Query<WsQuery>,
) -> Response {
    let initial_token = bearer_token(&headers).or(q.token);
    let ip = client_ip(&headers);
    ws.max_message_size(16 * 1024)
        .on_upgrade(move |socket| handle_socket(socket, state, initial_token, ip))
}

// ============================================================================
// Update Distribution Endpoints
// ============================================================================

#[derive(Deserialize)]
struct LatestUpdateQuery {
    channel: Option<String>,
    platform: Option<String>,
}

async fn updates_latest(
    State(state): State<Arc<AppState>>,
    Query(q): Query<LatestUpdateQuery>,
) -> Response {
    let channel = q
        .channel
        .as_deref()
        .unwrap_or("stable")
        .to_ascii_lowercase();
    if ReleaseChannel::from_str(&channel).is_err() {
        return api_error(
            StatusCode::BAD_REQUEST,
            "invalid_channel",
            "channel must be stable, beta, or development",
        );
    }
    let platform = q.platform.unwrap_or_else(|| "windows-x86_64".into());
    if !validate_safe_segment(&platform) {
        return api_error(
            StatusCode::BAD_REQUEST,
            "invalid_platform",
            "invalid platform",
        );
    }

    let row = sqlx::query(
        "SELECT manifest_json FROM releases WHERE channel = $1 AND platform = $2 AND active = TRUE ORDER BY published_at DESC LIMIT 1",
    )
    .bind(&channel)
    .bind(&platform)
    .fetch_optional(&state.db)
    .await;

    match row {
        Ok(Some(r)) => {
            let val: serde_json::Value = r.try_get("manifest_json").unwrap_or_default();
            Json(val).into_response()
        }
        Ok(None) => api_error(
            StatusCode::NOT_FOUND,
            "no_release",
            format!("no active release found for channel '{channel}' and platform '{platform}'"),
        ),
        Err(e) => api_error(StatusCode::INTERNAL_SERVER_ERROR, "db_error", e.to_string()),
    }
}

async fn updates_releases(State(state): State<Arc<AppState>>) -> Response {
    let rows = sqlx::query(
        "SELECT version, channel, platform, published_at, size_bytes, sha256, mandatory, active, manifest_json FROM releases ORDER BY published_at DESC LIMIT 100",
    )
    .fetch_all(&state.db)
    .await;

    match rows {
        Ok(rows) => {
            let releases = rows
                .into_iter()
                .filter_map(|r| {
                    let ch_str: String = r.try_get("channel").ok()?;
                    let channel = ReleaseChannel::from_str(&ch_str).ok()?;
                    let manifest_val: serde_json::Value = r.try_get("manifest_json").ok()?;
                    let changelog = manifest_val
                        .get("manifest")
                        .and_then(|m| m.get("changelog"))
                        .and_then(|c| serde_json::from_value::<Vec<String>>(c.clone()).ok())
                        .unwrap_or_default();
                    Some(ReleaseSummary {
                        version: r.try_get("version").ok()?,
                        channel,
                        platform: r.try_get("platform").ok()?,
                        published_at: r.try_get("published_at").ok()?,
                        size_bytes: r.try_get::<i64, _>("size_bytes").ok()? as u64,
                        sha256: r.try_get("sha256").ok()?,
                        mandatory: r.try_get("mandatory").unwrap_or(false),
                        active: r.try_get("active").unwrap_or(false),
                        changelog,
                    })
                })
                .collect();
            Json(ReleasesListResponse { releases }).into_response()
        }
        Err(e) => api_error(StatusCode::INTERNAL_SERVER_ERROR, "db_error", e.to_string()),
    }
}

async fn updates_changelog(State(state): State<Arc<AppState>>) -> Response {
    let rows = sqlx::query(
        "SELECT version, channel, published_at, manifest_json FROM releases ORDER BY published_at DESC LIMIT 50",
    )
    .fetch_all(&state.db)
    .await;
    match rows {
        Ok(rows) => {
            let entries = rows
                .into_iter()
                .filter_map(|r| {
                    let ch_str: String = r.try_get("channel").ok()?;
                    let channel = ReleaseChannel::from_str(&ch_str).ok()?;
                    let manifest_val: serde_json::Value = r.try_get("manifest_json").ok()?;
                    let changes = manifest_val
                        .get("manifest")
                        .and_then(|m| m.get("changelog"))
                        .and_then(|c| serde_json::from_value::<Vec<String>>(c.clone()).ok())
                        .unwrap_or_default();
                    Some(ChangelogEntry {
                        version: r.try_get("version").ok()?,
                        channel,
                        published_at: r.try_get("published_at").ok()?,
                        changes,
                    })
                })
                .collect();
            Json(ChangelogResponse { entries }).into_response()
        }
        Err(e) => api_error(StatusCode::INTERNAL_SERVER_ERROR, "db_error", e.to_string()),
    }
}

async fn updates_download(
    State(state): State<Arc<AppState>>,
    Path((version, platform)): Path<(String, String)>,
) -> Response {
    if !validate_safe_segment(&version) || !validate_safe_segment(&platform) {
        return api_error(
            StatusCode::BAD_REQUEST,
            "invalid_params",
            "invalid version or platform",
        );
    }

    let row = sqlx::query(
        "SELECT artifact_path, sha256, size_bytes, manifest_json FROM releases WHERE version = $1 AND platform = $2 ORDER BY active DESC, published_at DESC LIMIT 1",
    )
    .bind(&version)
    .bind(&platform)
    .fetch_optional(&state.db)
    .await;

    let Ok(Some(r)) = row else {
        return api_error(
            StatusCode::NOT_FOUND,
            "not_found",
            "release artifact not found",
        );
    };

    let artifact_path: String = r.try_get("artifact_path").unwrap_or_default();
    let sha256: String = r.try_get("sha256").unwrap_or_default();
    let size_bytes: i64 = r.try_get("size_bytes").unwrap_or(0);
    let manifest_val: serde_json::Value = r.try_get("manifest_json").unwrap_or_default();
    let art_sig = manifest_val
        .get("manifest")
        .and_then(|m| m.get("artifact_signature"))
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();

    let file = match tokio::fs::File::open(&artifact_path).await {
        Ok(f) => f,
        Err(_) => {
            return api_error(
                StatusCode::NOT_FOUND,
                "artifact_missing",
                "release archive missing on server storage",
            )
        }
    };

    let stream = ReaderStream::new(file);
    let body = Body::from_stream(stream);

    let filename = format!("Cheesly-{version}-{platform}.zip");
    let mut resp = Response::new(body);
    let h = resp.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/zip"),
    );
    if let Ok(v) = HeaderValue::from_str(&size_bytes.to_string()) {
        h.insert(header::CONTENT_LENGTH, v);
    }
    if let Ok(v) = HeaderValue::from_str(&format!("attachment; filename=\"{filename}\"")) {
        h.insert(header::CONTENT_DISPOSITION, v);
    }
    if let Ok(v) = HeaderValue::from_str(&sha256) {
        h.insert("X-Cheesly-Sha256", v);
    }
    if let Ok(v) = HeaderValue::from_str(&art_sig) {
        h.insert("X-Cheesly-Signature", v);
    }
    resp
}

// ============================================================================
// Admin Endpoints
// ============================================================================

async fn admin_list_users(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if let Err(resp) = require_admin(&state, &headers).await {
        return resp;
    }
    let rows = sqlx::query(
        "SELECT id, email, display_name, role, status, plan_tier, daily_quota, daily_used, created_at FROM users ORDER BY created_at DESC LIMIT 200",
    )
    .fetch_all(&state.db)
    .await;
    match rows {
        Ok(rows) => {
            let users: Vec<UserProfile> = rows
                .into_iter()
                .map(|r| UserProfile {
                    id: r.try_get::<Uuid, _>("id").unwrap().to_string(),
                    email: r.try_get("email").unwrap_or_default(),
                    display_name: r.try_get("display_name").unwrap_or_default(),
                    role: r.try_get("role").unwrap_or_default(),
                    status: r.try_get("status").unwrap_or_default(),
                    plan_tier: r.try_get("plan_tier").unwrap_or_default(),
                    daily_quota: r.try_get("daily_quota").unwrap_or(500),
                    daily_used: r.try_get("daily_used").unwrap_or(0),
                    created_at: r.try_get("created_at").unwrap_or_else(|_| Utc::now()),
                })
                .collect();
            Json(users).into_response()
        }
        Err(e) => api_error(StatusCode::INTERNAL_SERVER_ERROR, "db_error", e.to_string()),
    }
}

#[derive(Deserialize)]
struct UpdateUserRequest {
    status: Option<String>,
    role: Option<String>,
    plan_tier: Option<String>,
    daily_quota: Option<i32>,
}

async fn admin_update_user(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id_str): Path<String>,
    Json(req): Json<UpdateUserRequest>,
) -> Response {
    let actor = match require_admin(&state, &headers).await {
        Ok(a) => a,
        Err(resp) => return resp,
    };
    let Ok(target_id) = Uuid::parse_str(&id_str) else {
        return api_error(StatusCode::BAD_REQUEST, "invalid_id", "invalid UUID");
    };
    if let Some(ref st) = req.status {
        if !matches!(st.as_str(), "active" | "pending_approval" | "suspended") {
            return api_error(
                StatusCode::BAD_REQUEST,
                "invalid_status",
                "invalid user status",
            );
        }
    }
    if let Some(ref rl) = req.role {
        if !matches!(rl.as_str(), "client" | "admin") {
            return api_error(StatusCode::BAD_REQUEST, "invalid_role", "invalid user role");
        }
    }

    let updated = sqlx::query(
        r#"
        UPDATE users
        SET status = COALESCE($2, status),
            role = COALESCE($3, role),
            plan_tier = COALESCE($4, plan_tier),
            daily_quota = COALESCE($5, daily_quota),
            updated_at = NOW()
        WHERE id = $1
        RETURNING id
        "#,
    )
    .bind(target_id)
    .bind(&req.status)
    .bind(&req.role)
    .bind(&req.plan_tier)
    .bind(req.daily_quota)
    .fetch_optional(&state.db)
    .await;

    match updated {
        Ok(Some(_)) => {
            record_audit(
                &state.db,
                actor,
                "admin_update_user",
                &format!("users/{target_id}"),
                client_ip(&headers).as_deref(),
                serde_json::json!({ "status": req.status, "role": req.role, "plan_tier": req.plan_tier, "daily_quota": req.daily_quota }),
            )
            .await;
            Json(serde_json::json!({ "updated": true, "user_id": target_id.to_string() }))
                .into_response()
        }
        Ok(None) => api_error(StatusCode::NOT_FOUND, "not_found", "user not found"),
        Err(e) => api_error(StatusCode::INTERNAL_SERVER_ERROR, "db_error", e.to_string()),
    }
}

async fn admin_list_invites(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if let Err(resp) = require_admin(&state, &headers).await {
        return resp;
    }
    let rows = sqlx::query(
        "SELECT code, max_uses, uses, active, expires_at, created_at FROM invite_codes ORDER BY created_at DESC LIMIT 100",
    )
    .fetch_all(&state.db)
    .await;
    match rows {
        Ok(rows) => {
            let list: Vec<InviteCodeDto> = rows
                .into_iter()
                .map(|r| InviteCodeDto {
                    code: r.try_get("code").unwrap_or_default(),
                    max_uses: r.try_get("max_uses").unwrap_or(1),
                    uses: r.try_get("uses").unwrap_or(0),
                    active: r.try_get("active").unwrap_or(false),
                    expires_at: r.try_get("expires_at").ok(),
                    created_at: r.try_get("created_at").unwrap_or_else(|_| Utc::now()),
                })
                .collect();
            Json(list).into_response()
        }
        Err(e) => api_error(StatusCode::INTERNAL_SERVER_ERROR, "db_error", e.to_string()),
    }
}

#[derive(Deserialize)]
struct CreateInviteRequest {
    code: Option<String>,
    max_uses: Option<i32>,
    expires_in_days: Option<i64>,
}

async fn admin_create_invite(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<CreateInviteRequest>,
) -> Response {
    let actor = match require_admin(&state, &headers).await {
        Ok(a) => a,
        Err(resp) => return resp,
    };
    let code = req
        .code
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| {
            let raw = Uuid::new_v4().simple().to_string();
            format!("CHEESLY-{}", raw[..10].to_ascii_uppercase())
        });
    let max_uses = req.max_uses.unwrap_or(1).clamp(1, 10_000);
    let expires_at = req
        .expires_in_days
        .map(|d| Utc::now() + Duration::days(d.clamp(1, 365)));

    let res = sqlx::query(
        "INSERT INTO invite_codes (code, max_uses, expires_at, created_by) VALUES ($1, $2, $3, $4) RETURNING created_at",
    )
    .bind(&code)
    .bind(max_uses)
    .bind(expires_at)
    .bind(actor)
    .fetch_one(&state.db)
    .await;

    match res {
        Ok(r) => {
            record_audit(
                &state.db,
                actor,
                "admin_create_invite",
                &format!("invites/{code}"),
                client_ip(&headers).as_deref(),
                serde_json::json!({ "max_uses": max_uses }),
            )
            .await;
            (
                StatusCode::CREATED,
                Json(InviteCodeDto {
                    code,
                    max_uses,
                    uses: 0,
                    active: true,
                    expires_at,
                    created_at: r.try_get("created_at").unwrap_or_else(|_| Utc::now()),
                }),
            )
                .into_response()
        }
        Err(e) => api_error(StatusCode::BAD_REQUEST, "invite_error", e.to_string()),
    }
}

async fn admin_revoke_invite(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(code): Path<String>,
) -> Response {
    let actor = match require_admin(&state, &headers).await {
        Ok(a) => a,
        Err(resp) => return resp,
    };
    let _ = sqlx::query("UPDATE invite_codes SET active = FALSE WHERE code = $1")
        .bind(&code)
        .execute(&state.db)
        .await;
    record_audit(
        &state.db,
        actor,
        "admin_revoke_invite",
        &format!("invites/{code}"),
        client_ip(&headers).as_deref(),
        serde_json::json!({}),
    )
    .await;
    Json(serde_json::json!({ "revoked": true, "code": code })).into_response()
}

async fn admin_list_invoices(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if let Err(resp) = require_admin(&state, &headers).await {
        return resp;
    }
    let rows = sqlx::query(
        "SELECT id, invoice_number, user_id, amount_cents, currency, status, description, period_start, period_end, created_at FROM invoices ORDER BY created_at DESC LIMIT 200",
    )
    .fetch_all(&state.db)
    .await;
    match rows {
        Ok(rows) => {
            let list: Vec<InvoiceDto> = rows.into_iter().map(row_to_invoice).collect();
            Json(list).into_response()
        }
        Err(e) => api_error(StatusCode::INTERNAL_SERVER_ERROR, "db_error", e.to_string()),
    }
}

#[derive(Deserialize)]
struct CreateInvoiceRequest {
    user_id: String,
    amount_cents: i64,
    currency: Option<String>,
    description: String,
}

async fn admin_create_invoice(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<CreateInvoiceRequest>,
) -> Response {
    let actor = match require_admin(&state, &headers).await {
        Ok(a) => a,
        Err(resp) => return resp,
    };
    let Ok(uid) = Uuid::parse_str(&req.user_id) else {
        return api_error(StatusCode::BAD_REQUEST, "invalid_user_id", "invalid UUID");
    };
    if req.amount_cents < 0 {
        return api_error(
            StatusCode::BAD_REQUEST,
            "invalid_amount",
            "amount must be >= 0",
        );
    }
    let id = Uuid::new_v4();
    let now = Utc::now();
    let inv_num = format!(
        "INV-{}-{}",
        now.format("%Y%m%d"),
        id.simple().to_string()[..6].to_ascii_uppercase()
    );
    let currency = req.currency.unwrap_or_else(|| "USD".into());
    let period_end = now + Duration::days(30);

    let res = sqlx::query(
        r#"
        INSERT INTO invoices (id, invoice_number, user_id, amount_cents, currency, status, description, period_start, period_end)
        VALUES ($1, $2, $3, $4, $5, 'open', $6, $7, $8)
        RETURNING created_at
        "#,
    )
    .bind(id)
    .bind(&inv_num)
    .bind(uid)
    .bind(req.amount_cents)
    .bind(&currency)
    .bind(&req.description)
    .bind(now)
    .bind(period_end)
    .fetch_one(&state.db)
    .await;

    match res {
        Ok(r) => {
            record_audit(
                &state.db,
                actor,
                "admin_create_invoice",
                &format!("invoices/{inv_num}"),
                client_ip(&headers).as_deref(),
                serde_json::json!({ "user_id": uid.to_string(), "amount_cents": req.amount_cents }),
            )
            .await;
            (
                StatusCode::CREATED,
                Json(InvoiceDto {
                    id: id.to_string(),
                    invoice_number: inv_num,
                    user_id: uid.to_string(),
                    amount_cents: req.amount_cents,
                    currency,
                    status: "open".into(),
                    description: req.description,
                    period_start: now,
                    period_end,
                    created_at: r.try_get("created_at").unwrap_or(now),
                }),
            )
                .into_response()
        }
        Err(e) => api_error(StatusCode::BAD_REQUEST, "invoice_error", e.to_string()),
    }
}

#[derive(Deserialize)]
struct UpdateInvoiceStatusRequest {
    status: String,
}

async fn admin_update_invoice_status(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id_str): Path<String>,
    Json(req): Json<UpdateInvoiceStatusRequest>,
) -> Response {
    let actor = match require_admin(&state, &headers).await {
        Ok(a) => a,
        Err(resp) => return resp,
    };
    let Ok(inv_id) = Uuid::parse_str(&id_str) else {
        return api_error(
            StatusCode::BAD_REQUEST,
            "invalid_id",
            "invalid invoice UUID",
        );
    };
    if !matches!(req.status.as_str(), "open" | "paid" | "void") {
        return api_error(
            StatusCode::BAD_REQUEST,
            "invalid_status",
            "must be open, paid, or void",
        );
    }
    let res = sqlx::query("UPDATE invoices SET status = $2 WHERE id = $1 RETURNING id")
        .bind(inv_id)
        .bind(&req.status)
        .fetch_optional(&state.db)
        .await;
    match res {
        Ok(Some(_)) => {
            record_audit(
                &state.db,
                actor,
                "admin_update_invoice",
                &format!("invoices/{inv_id}"),
                client_ip(&headers).as_deref(),
                serde_json::json!({ "status": req.status }),
            )
            .await;
            Json(serde_json::json!({ "updated": true, "status": req.status })).into_response()
        }
        Ok(None) => api_error(StatusCode::NOT_FOUND, "not_found", "invoice not found"),
        Err(e) => api_error(StatusCode::INTERNAL_SERVER_ERROR, "db_error", e.to_string()),
    }
}

async fn admin_audit_logs(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if let Err(resp) = require_admin(&state, &headers).await {
        return resp;
    }
    let rows = sqlx::query(
        "SELECT id, actor_user_id, action, resource, ip_address, details, created_at FROM audit_logs ORDER BY created_at DESC LIMIT 200",
    )
    .fetch_all(&state.db)
    .await;
    match rows {
        Ok(rows) => {
            let logs: Vec<AuditLogDto> = rows
                .into_iter()
                .map(|r| AuditLogDto {
                    id: r.try_get("id").unwrap_or(0),
                    actor_user_id: r
                        .try_get::<Option<Uuid>, _>("actor_user_id")
                        .ok()
                        .flatten()
                        .map(|u| u.to_string()),
                    action: r.try_get("action").unwrap_or_default(),
                    resource: r.try_get("resource").unwrap_or_default(),
                    ip_address: r.try_get("ip_address").ok(),
                    details: r.try_get("details").unwrap_or(serde_json::json!({})),
                    created_at: r.try_get("created_at").unwrap_or_else(|_| Utc::now()),
                })
                .collect();
            Json(logs).into_response()
        }
        Err(e) => api_error(StatusCode::INTERNAL_SERVER_ERROR, "db_error", e.to_string()),
    }
}

async fn admin_recycle_engine(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    let actor = match require_admin(&state, &headers).await {
        Ok(a) => a,
        Err(resp) => return resp,
    };
    if let Err(e) = state.engine.recycle_all().await {
        return api_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "recycle_failed",
            e.to_string(),
        );
    }
    record_audit(
        &state.db,
        actor,
        "admin_recycle_engine",
        "engine_pool",
        client_ip(&headers).as_deref(),
        serde_json::json!({}),
    )
    .await;
    let mut info = state.engine.engine_info();
    info.available_engines = state.available_engines();
    Json(serde_json::json!({ "recycled": true, "engine": info })).into_response()
}

fn artifact_file_path(releases_dir: &std::path::Path, version: &str, platform: &str) -> PathBuf {
    releases_dir
        .join(version)
        .join(platform)
        .join(format!("Cheesly-{version}-{platform}.zip"))
}

#[derive(Serialize)]
struct UploadArtifactResponse {
    version: String,
    platform: String,
    sha256: String,
    size_bytes: u64,
    stored_path: String,
}

async fn admin_upload_release_artifact(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path((version, platform)): Path<(String, String)>,
    body: Body,
) -> Response {
    let actor = match require_admin(&state, &headers).await {
        Ok(a) => a,
        Err(resp) => return resp,
    };
    if Version::parse(&version).is_err()
        || !validate_safe_segment(&version)
        || !validate_safe_segment(&platform)
    {
        return api_error(
            StatusCode::BAD_REQUEST,
            "invalid_params",
            "invalid semver version or platform",
        );
    }

    let final_path = artifact_file_path(&state.config.releases_dir, &version, &platform);
    let Some(parent) = final_path.parent() else {
        return api_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "path_error",
            "invalid target path",
        );
    };
    if let Err(e) = tokio::fs::create_dir_all(parent).await {
        return api_error(StatusCode::INTERNAL_SERVER_ERROR, "io_error", e.to_string());
    }

    let tmp_path = parent.join(format!(".upload-{}.tmp", Uuid::new_v4()));
    let mut file = match tokio::fs::File::create(&tmp_path).await {
        Ok(f) => f,
        Err(e) => return api_error(StatusCode::INTERNAL_SERVER_ERROR, "io_error", e.to_string()),
    };

    let mut hasher = Sha256::new();
    let mut total_bytes = 0u64;
    let mut stream = body.into_data_stream();

    while let Some(chunk_res) = stream.next().await {
        let chunk = match chunk_res {
            Ok(c) => c,
            Err(e) => {
                let _ = tokio::fs::remove_file(&tmp_path).await;
                return api_error(StatusCode::BAD_REQUEST, "stream_error", e.to_string());
            }
        };
        hasher.update(&chunk);
        total_bytes += chunk.len() as u64;
        if let Err(e) = file.write_all(&chunk).await {
            let _ = tokio::fs::remove_file(&tmp_path).await;
            return api_error(StatusCode::INTERNAL_SERVER_ERROR, "io_error", e.to_string());
        }
    }

    if let Err(e) = file.flush().await {
        let _ = tokio::fs::remove_file(&tmp_path).await;
        return api_error(StatusCode::INTERNAL_SERVER_ERROR, "io_error", e.to_string());
    }
    drop(file);

    if total_bytes == 0 {
        let _ = tokio::fs::remove_file(&tmp_path).await;
        return api_error(
            StatusCode::BAD_REQUEST,
            "empty_upload",
            "uploaded release archive is empty",
        );
    }

    if let Err(e) = tokio::fs::rename(&tmp_path, &final_path).await {
        let _ = tokio::fs::remove_file(&tmp_path).await;
        return api_error(StatusCode::INTERNAL_SERVER_ERROR, "io_error", e.to_string());
    }

    let sha256 = hex::encode(hasher.finalize());
    record_audit(
        &state.db,
        actor,
        "admin_upload_release",
        &format!("releases/{version}/{platform}"),
        client_ip(&headers).as_deref(),
        serde_json::json!({ "sha256": sha256, "size_bytes": total_bytes }),
    )
    .await;

    info!(version = %version, platform = %platform, size_bytes = total_bytes, sha256 = %sha256, "Uploaded release artifact");

    Json(UploadArtifactResponse {
        version,
        platform,
        sha256,
        size_bytes: total_bytes,
        stored_path: final_path.display().to_string(),
    })
    .into_response()
}

async fn admin_publish_release(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<PublishReleaseRequest>,
) -> Response {
    let actor = match require_admin(&state, &headers).await {
        Ok(a) => a,
        Err(resp) => return resp,
    };

    let signed = &req.signed_manifest;
    let m = &signed.manifest;

    if !validate_safe_segment(&m.version) || !validate_safe_segment(&m.platform) {
        return api_error(
            StatusCode::BAD_REQUEST,
            "invalid_manifest",
            "unsafe version or platform",
        );
    }

    // Server verifies Ed25519 manifest signature AND artifact checksum & artifact signature
    // before publishing! Even a compromised upload cannot publish an unsigned release.
    if state.config.trusted_update_keys.is_empty() {
        return api_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "missing_update_public_key",
            "server UPDATE_PUBLIC_KEY is not configured",
        );
    }

    let min_ver =
        Version::parse(&m.minimum_supported_version).unwrap_or_else(|_| Version::new(0, 0, 0));
    let policy = ManifestValidationPolicy {
        expected_platform: m.platform.clone(),
        expected_channel: m.channel,
        installed_version: min_ver,
        last_seen_sequence: 0,
        trusted_keys: state.config.trusted_update_keys.clone(),
        require_https: m.download_url.starts_with("https://"),
    };
    if let Err(e) = verify_signed_manifest(signed, &policy) {
        warn!(error = %e, "Rejected invalid release manifest during publish");
        return api_error(
            StatusCode::BAD_REQUEST,
            "invalid_manifest_signature",
            e.to_string(),
        );
    }

    let artifact_path = artifact_file_path(&state.config.releases_dir, &m.version, &m.platform);
    if !artifact_path.exists() {
        return api_error(
            StatusCode::BAD_REQUEST,
            "artifact_not_uploaded",
            format!(
                "artifact file not found for {} ({}); upload first",
                m.version, m.platform
            ),
        );
    }

    if let Err(e) = verify_artifact_file(&artifact_path, signed, &state.config.trusted_update_keys)
    {
        warn!(error = %e, "Rejected artifact verification during publish");
        return api_error(
            StatusCode::BAD_REQUEST,
            "invalid_artifact_verification",
            e.to_string(),
        );
    }

    let manifest_json = match serde_json::to_value(signed) {
        Ok(v) => v,
        Err(e) => {
            return api_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "serde_error",
                e.to_string(),
            )
        }
    };

    // Atomic filesystem manifest write (write temp -> rename)
    let manifest_dir = state
        .config
        .manifests_dir
        .join(m.channel.as_str())
        .join(&m.platform);
    if let Err(e) = tokio::fs::create_dir_all(&manifest_dir).await {
        return api_error(StatusCode::INTERNAL_SERVER_ERROR, "io_error", e.to_string());
    }
    let versioned_manifest = manifest_dir.join(format!("{}.json", m.version));
    let tmp_manifest = manifest_dir.join(format!(".manifest-{}.tmp", Uuid::new_v4()));
    let pretty = serde_json::to_vec_pretty(signed).unwrap_or_default();
    if let Err(e) = tokio::fs::write(&tmp_manifest, &pretty).await {
        return api_error(StatusCode::INTERNAL_SERVER_ERROR, "io_error", e.to_string());
    }
    let _ = tokio::fs::copy(&tmp_manifest, &versioned_manifest).await;

    // Atomic DB transaction
    let mut tx = match state.db.begin().await {
        Ok(t) => t,
        Err(e) => {
            let _ = tokio::fs::remove_file(&tmp_manifest).await;
            return api_error(StatusCode::INTERNAL_SERVER_ERROR, "db_error", e.to_string());
        }
    };

    if req.set_active {
        if let Err(e) =
            sqlx::query("UPDATE releases SET active = FALSE WHERE channel = $1 AND platform = $2")
                .bind(m.channel.as_str())
                .bind(&m.platform)
                .execute(&mut *tx)
                .await
        {
            let _ = tx.rollback().await;
            let _ = tokio::fs::remove_file(&tmp_manifest).await;
            return api_error(StatusCode::INTERNAL_SERVER_ERROR, "db_error", e.to_string());
        }
    }

    let rel_id = Uuid::new_v4();
    let res = sqlx::query(
        r#"
        INSERT INTO releases (id, version, channel, platform, sequence, key_id, sha256, size_bytes, artifact_path, manifest_json, mandatory, active, published_at)
        VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13)
        ON CONFLICT (version, channel, platform) DO UPDATE
        SET sequence = EXCLUDED.sequence,
            key_id = EXCLUDED.key_id,
            sha256 = EXCLUDED.sha256,
            size_bytes = EXCLUDED.size_bytes,
            artifact_path = EXCLUDED.artifact_path,
            manifest_json = EXCLUDED.manifest_json,
            mandatory = EXCLUDED.mandatory,
            active = EXCLUDED.active,
            published_at = EXCLUDED.published_at
        "#,
    )
    .bind(rel_id)
    .bind(&m.version)
    .bind(m.channel.as_str())
    .bind(&m.platform)
    .bind(m.sequence as i64)
    .bind(&signed.key_id)
    .bind(&m.sha256)
    .bind(m.size_bytes as i64)
    .bind(artifact_path.display().to_string())
    .bind(&manifest_json)
    .bind(m.mandatory)
    .bind(req.set_active)
    .bind(m.published_at)
    .execute(&mut *tx)
    .await;

    if let Err(e) = res {
        let _ = tx.rollback().await;
        let _ = tokio::fs::remove_file(&tmp_manifest).await;
        return api_error(StatusCode::INTERNAL_SERVER_ERROR, "db_error", e.to_string());
    }

    if let Err(e) = tx.commit().await {
        let _ = tokio::fs::remove_file(&tmp_manifest).await;
        return api_error(StatusCode::INTERNAL_SERVER_ERROR, "db_error", e.to_string());
    }

    if req.set_active {
        let latest_path = manifest_dir.join("latest.json");
        let _ = tokio::fs::rename(&tmp_manifest, &latest_path).await;
    } else {
        let _ = tokio::fs::remove_file(&tmp_manifest).await;
    }

    record_audit(
        &state.db,
        actor,
        "admin_publish_release",
        &format!("releases/{}/{}/{}", m.channel, m.platform, m.version),
        client_ip(&headers).as_deref(),
        serde_json::json!({ "sha256": m.sha256, "active": req.set_active, "sequence": m.sequence }),
    )
    .await;

    info!(version = %m.version, channel = %m.channel, platform = %m.platform, "Atomically published verified release");

    Json(serde_json::json!({
        "published": true,
        "version": m.version,
        "channel": m.channel,
        "platform": m.platform,
        "active": req.set_active
    }))
    .into_response()
}

async fn admin_rollback_release(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<RollbackReleaseRequest>,
) -> Response {
    let actor = match require_admin(&state, &headers).await {
        Ok(a) => a,
        Err(resp) => return resp,
    };

    let mut tx = match state.db.begin().await {
        Ok(t) => t,
        Err(e) => return api_error(StatusCode::INTERNAL_SERVER_ERROR, "db_error", e.to_string()),
    };

    let row = sqlx::query(
        "SELECT manifest_json FROM releases WHERE channel = $1 AND platform = $2 AND version = $3",
    )
    .bind(req.channel.as_str())
    .bind(&req.platform)
    .bind(&req.target_version)
    .fetch_optional(&mut *tx)
    .await;

    let Ok(Some(r)) = row else {
        let _ = tx.rollback().await;
        return api_error(
            StatusCode::NOT_FOUND,
            "not_found",
            "target rollback release version not found",
        );
    };
    let manifest_val: serde_json::Value = r.try_get("manifest_json").unwrap_or_default();

    let _ = sqlx::query("UPDATE releases SET active = FALSE WHERE channel = $1 AND platform = $2")
        .bind(req.channel.as_str())
        .bind(&req.platform)
        .execute(&mut *tx)
        .await;
    let _ = sqlx::query(
        "UPDATE releases SET active = TRUE WHERE channel = $1 AND platform = $2 AND version = $3",
    )
    .bind(req.channel.as_str())
    .bind(&req.platform)
    .bind(&req.target_version)
    .execute(&mut *tx)
    .await;

    if let Err(e) = tx.commit().await {
        return api_error(StatusCode::INTERNAL_SERVER_ERROR, "db_error", e.to_string());
    }

    // Update latest.json atomically on disk too
    let manifest_dir = state
        .config
        .manifests_dir
        .join(req.channel.as_str())
        .join(&req.platform);
    let _ = tokio::fs::create_dir_all(&manifest_dir).await;
    let tmp = manifest_dir.join(format!(".rollback-{}.tmp", Uuid::new_v4()));
    if let Ok(bytes) = serde_json::to_vec_pretty(&manifest_val) {
        if tokio::fs::write(&tmp, bytes).await.is_ok() {
            let _ = tokio::fs::rename(&tmp, manifest_dir.join("latest.json")).await;
        }
    }

    record_audit(
        &state.db,
        actor,
        "admin_rollback_release",
        &format!("releases/{}/{}", req.channel, req.platform),
        client_ip(&headers).as_deref(),
        serde_json::json!({ "target_version": req.target_version }),
    )
    .await;

    Json(serde_json::json!({
        "rolled_back": true,
        "channel": req.channel,
        "platform": req.platform,
        "active_version": req.target_version
    }))
    .into_response()
}

#[derive(Debug, Deserialize)]
struct EngineLogsQuery {
    #[serde(default = "default_engine_log_limit")]
    limit: usize,
    #[serde(default)]
    errors_only: bool,
}

fn default_engine_log_limit() -> usize {
    100
}

async fn admin_engine_logs(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(q): Query<EngineLogsQuery>,
) -> Response {
    if let Err(resp) = require_admin(&state, &headers).await {
        return resp;
    }
    let stats = state.engine.stats();
    let counters = state.engine.log_counters();
    let entries = state.engine.recent_logs(q.limit, q.errors_only);
    Json(serde_json::json!({
        "log_file": state.engine.debug_log_path(),
        "stats": {
            "total_instances": stats.total_instances,
            "busy_instances": stats.busy_instances,
            "queued_requests": stats.queued_requests,
            "completed_analyses": stats.completed_analyses,
            "cache_hits": stats.cache_hits,
            "cache_entries": stats.cache_entries,
        },
        "counters": counters,
        "count": entries.len(),
        "entries": entries,
    }))
    .into_response()
}

fn row_to_invoice(r: sqlx::postgres::PgRow) -> InvoiceDto {
    InvoiceDto {
        id: r.try_get::<Uuid, _>("id").unwrap().to_string(),
        invoice_number: r.try_get("invoice_number").unwrap_or_default(),
        user_id: r.try_get::<Uuid, _>("user_id").unwrap().to_string(),
        amount_cents: r.try_get("amount_cents").unwrap_or(0),
        currency: r.try_get("currency").unwrap_or_else(|_| "USD".into()),
        status: r.try_get("status").unwrap_or_default(),
        description: r.try_get("description").unwrap_or_default(),
        period_start: r.try_get("period_start").unwrap_or_else(|_| Utc::now()),
        period_end: r.try_get("period_end").unwrap_or_else(|_| Utc::now()),
        created_at: r.try_get("created_at").unwrap_or_else(|_| Utc::now()),
    }
}
