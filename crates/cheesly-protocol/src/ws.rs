use cheesly_core::Color;
use serde::{Deserialize, Serialize};

/// Messages sent from Cheesly Desktop Client to Remote Analysis Server over WSS.
/// Strictly contains ONLY chess position (FEN) and analysis parameters — NEVER screenshots or screen data.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ClientMessage {
    Auth {
        token: String,
    },
    Analyze {
        request_id: String,
        fen: String,
        #[serde(default = "default_player_color")]
        player_color: Color,
        #[serde(default = "default_depth")]
        depth: u8,
        #[serde(default = "default_multipv")]
        multipv: u8,
        #[serde(default)]
        time_limit_ms: Option<u64>,
        #[serde(default)]
        infinite: bool,
        #[serde(default)]
        engine: Option<String>,
    },
    Cancel {
        request_id: String,
    },
    Ping {
        timestamp_ms: i64,
    },
}

fn default_player_color() -> Color {
    Color::White
}
fn default_depth() -> u8 {
    20
}
fn default_multipv() -> u8 {
    3
}

/// Win / Draw / Loss probabilities in per-mille (sum = 1000) reported by Stockfish UCI_ShowWDL.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct WdlScore {
    pub win: u16,
    pub draw: u16,
    pub loss: u16,
}

/// Messages streamed from Remote Analysis Server to Cheesly Desktop Client over WSS.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerMessage {
    AuthOk {
        user_id: String,
        email: String,
        role: String,
        protocol_version: String,
    },
    AuthError {
        message: String,
    },
    Analysis {
        request_id: String,
        depth: u8,
        #[serde(default)]
        seldepth: u8,
        #[serde(default = "default_one")]
        multipv: u8,
        best_move: String,
        #[serde(default)]
        ponder: Option<String>,
        evaluation_cp: Option<i32>,
        mate: Option<i32>,
        #[serde(default)]
        wdl: Option<WdlScore>,
        nodes: u64,
        nps: u64,
        #[serde(default)]
        time_ms: u64,
        #[serde(default)]
        hashfull: Option<u16>,
        #[serde(default)]
        tbhits: Option<u64>,
        principal_variation: Vec<String>,
        #[serde(default)]
        is_final: bool,
        #[serde(default)]
        cached: bool,
        #[serde(default)]
        engine_id: Option<String>,
    },
    Cancelled {
        request_id: String,
    },
    Pong {
        timestamp_ms: i64,
        server_time_ms: i64,
    },
    Error {
        request_id: Option<String>,
        code: String,
        message: String,
    },
}

fn default_one() -> u8 {
    1
}
