pub mod chess;
pub mod config;
pub mod pgn;

pub use chess::{
    Board, CastlingRights, ChessMove, Color, CoreError, GameStatus, Piece, PieceKind, Square,
};
pub use config::{PublicClientConfig, ReleaseChannel, TrustedPublicKey};
pub use pgn::export_pgn;

pub const APP_NAME: &str = "Cheesly";
pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const TARGET_PLATFORM: &str = "windows-x86_64";
