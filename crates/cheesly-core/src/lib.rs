pub mod chess;
pub mod pgn;

pub use chess::{
    Board, CastlingRights, ChessMove, Color, CoreError, GameStatus, Piece, PieceKind, Square,
};
pub use pgn::export_pgn;

pub const APP_NAME: &str = "Cheesly";
pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");
