use crate::ws::WdlScore;
use cheesly_core::Color;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HealthResponse {
    pub status: String,
    pub service: String,
    pub version: String,
    pub protocol_version: String,
    pub database_ok: bool,
    pub engine_pool_ready: bool,
    pub timestamp: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StatusResponse {
    pub service: String,
    pub version: String,
    pub uptime_seconds: u64,
    pub active_ws_clients: usize,
    pub engine_instances_total: usize,
    pub engine_instances_busy: usize,
    pub queued_requests: usize,
    pub completed_analyses: u64,
    pub cache_hits: u64,
    pub cache_entries: usize,
    pub server_time: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HardwareInfo {
    pub arch: String,
    pub cpu_brand: String,
    pub physical_cores: usize,
    pub logical_threads: usize,
    pub total_memory_mb: u64,
    pub available_memory_mb: u64,
    pub instruction_sets: Vec<String>,
    pub recommended_stockfish_arch: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AvailableEngineInfo {
    pub id: String,
    pub name: String,
    pub author: String,
    pub configured_instances: usize,
    pub threads_per_instance: usize,
    pub hash_mb_per_instance: usize,
    pub ready: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EngineInfoResponse {
    pub engine_name: String,
    pub engine_author: String,
    pub binary_path: String,
    pub configured_instances: usize,
    pub threads_per_instance: usize,
    pub hash_mb_per_instance: usize,
    pub max_depth: u8,
    pub max_multipv: u8,
    pub max_time_ms: u64,
    pub hardware: HardwareInfo,
    #[serde(default)]
    pub available_engines: Vec<AvailableEngineInfo>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AnalyzeHttpRequest {
    pub request_id: Option<String>,
    pub fen: String,
    #[serde(default = "default_white")]
    pub player_color: Color,
    #[serde(default = "default_depth")]
    pub depth: u8,
    #[serde(default = "default_multipv")]
    pub multipv: u8,
    #[serde(default)]
    pub time_limit_ms: Option<u64>,
    #[serde(default)]
    pub engine: Option<String>,
}

fn default_white() -> Color {
    Color::White
}
fn default_depth() -> u8 {
    18
}
fn default_multipv() -> u8 {
    3
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AnalysisLine {
    pub multipv: u8,
    pub depth: u8,
    pub seldepth: u8,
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
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AnalyzeHttpResponse {
    pub request_id: String,
    pub fen: String,
    pub best_move: String,
    pub ponder: Option<String>,
    pub depth: u8,
    pub lines: Vec<AnalysisLine>,
    pub cached: bool,
    #[serde(default)]
    pub engine_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CancelAnalysisRequest {
    pub request_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CancelAnalysisResponse {
    pub request_id: String,
    pub cancelled: bool,
}

// --- Auth & Commercial Portal DTOs ---

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RegisterRequest {
    pub email: String,
    pub password: String,
    pub display_name: Option<String>,
    pub invite_code: Option<String>,
    pub accepted_terms: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LoginRequest {
    pub email: String,
    pub password: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuthResponse {
    pub access_token: String,
    pub token_type: String,
    pub expires_in_seconds: i64,
    pub user: UserProfile,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UserProfile {
    pub id: String,
    pub email: String,
    pub display_name: String,
    pub role: String,
    pub status: String,
    pub plan_tier: String,
    pub daily_quota: i32,
    pub daily_used: i32,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InvoiceDto {
    pub id: String,
    pub invoice_number: String,
    pub user_id: String,
    pub amount_cents: i64,
    pub currency: String,
    pub status: String,
    pub description: String,
    pub period_start: DateTime<Utc>,
    pub period_end: DateTime<Utc>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InviteCodeDto {
    pub code: String,
    pub max_uses: i32,
    pub uses: i32,
    pub active: bool,
    pub expires_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditLogDto {
    pub id: i64,
    pub actor_user_id: Option<String>,
    pub action: String,
    pub resource: String,
    pub ip_address: Option<String>,
    pub details: serde_json::Value,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LegalDocumentResponse {
    pub document: String,
    pub version: String,
    pub effective_date: String,
    pub content_markdown: String,
}
