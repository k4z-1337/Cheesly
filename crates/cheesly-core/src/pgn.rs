use crate::chess::{Board, ChessMove, STARTING_FEN};
use chrono::{DateTime, Utc};

pub struct PgnMetadata<'a> {
    pub event: &'a str,
    pub white: &'a str,
    pub black: &'a str,
    pub result: &'a str,
    pub date: DateTime<Utc>,
    pub initial_fen: &'a str,
}

pub fn export_pgn(meta: &PgnMetadata<'_>, uci_moves: &[String]) -> String {
    let mut out = String::new();
    out.push_str(&format!("[Event \"{}\"]\n", meta.event));
    out.push_str("[Site \"Cheesly Desktop\"]\n");
    out.push_str(&format!("[Date \"{}\"]\n", meta.date.format("%Y.%m.%d")));
    out.push_str(&format!("[White \"{}\"]\n", meta.white));
    out.push_str(&format!("[Black \"{}\"]\n", meta.black));
    out.push_str(&format!("[Result \"{}\"]\n", meta.result));
    if meta.initial_fen != STARTING_FEN {
        out.push_str("[SetUp \"1\"]\n");
        out.push_str(&format!("[FEN \"{}\"]\n", meta.initial_fen));
    }
    out.push('\n');

    let mut board =
        Board::from_fen(meta.initial_fen).unwrap_or_else(|_| Board::starting_position());
    let mut line = String::new();
    for (idx, uci) in uci_moves.iter().enumerate() {
        let Ok(mv) = ChessMove::from_uci(uci) else {
            break;
        };
        let Ok(san) = board.move_to_san(mv) else {
            break;
        };
        if board.side_to_move == crate::Color::White {
            line.push_str(&format!("{}. {} ", board.fullmove_number, san));
        } else {
            if idx == 0 {
                line.push_str(&format!("{}... {} ", board.fullmove_number, san));
            } else {
                line.push_str(&format!("{} ", san));
            }
        }
        let Ok(next) = board.apply_move(mv) else {
            break;
        };
        board = next;
    }
    line.push_str(meta.result);
    out.push_str(line.trim());
    out.push('\n');
    out
}
