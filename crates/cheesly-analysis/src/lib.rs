pub mod local;
pub use local::{parse_local_uci_info, LocalAnalysisEngine};

use cheesly_core::Color;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Win / Draw / Loss probabilities in per-mille (sum = 1000) normalized to White's perspective.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct WdlScore {
    pub win: u16,
    pub draw: u16,
    pub loss: u16,
}

/// Single MultiPV evaluation line streamed from the local Cheesly Engine.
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConnectionState {
    LocalReady { threads: usize, hash_mb: usize },
}

#[derive(Debug, Clone)]
pub struct AnalysisParams {
    pub fen: String,
    pub player_color: Color,
    pub depth: u8,
    pub multipv: u8,
    pub time_limit_ms: Option<u64>,
    pub infinite: bool,
}

impl AnalysisParams {
    pub(crate) fn dedup_key(&self) -> String {
        format!(
            "{}|{}|{}|{:?}|{}",
            self.fen.trim(),
            self.depth,
            self.multipv,
            self.time_limit_ms,
            self.infinite
        )
    }
}

/// Snapshot of live local Cheesly Engine analysis state consumed by the desktop UI.
#[derive(Debug, Clone)]
pub struct LiveAnalysisSnapshot {
    pub connection: ConnectionState,
    pub active_request_id: Option<String>,
    pub active_fen: Option<String>,
    pub active_engine: Option<String>,
    pub analyzing: bool,
    pub lines: BTreeMap<u8, AnalysisLine>,
    pub cached: bool,
    pub last_error: Option<String>,
}
