use serde::{Deserialize, Serialize};
use std::fmt;
use thiserror::Error;

pub const STARTING_FEN: &str = "rnbqkbnr/pppppppp/8/8/8/8/PPPPPPPP/RNBQKBNR w KQkq - 0 1";

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum CoreError {
    #[error("Invalid FEN: {0}")]
    InvalidFen(String),
    #[error("Invalid square: {0}")]
    InvalidSquare(String),
    #[error("Invalid UCI move: {0}")]
    InvalidMove(String),
    #[error("Illegal chess move: {0}")]
    IllegalMove(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Color {
    White,
    Black,
}

impl Color {
    pub fn opposite(self) -> Self {
        match self {
            Color::White => Color::Black,
            Color::Black => Color::White,
        }
    }

    pub fn as_fen_char(self) -> char {
        match self {
            Color::White => 'w',
            Color::Black => 'b',
        }
    }
}

impl fmt::Display for Color {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Color::White => write!(f, "white"),
            Color::Black => write!(f, "black"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PieceKind {
    Pawn,
    Knight,
    Bishop,
    Rook,
    Queen,
    King,
}

impl PieceKind {
    pub fn from_char(c: char) -> Option<Self> {
        match c.to_ascii_lowercase() {
            'p' => Some(Self::Pawn),
            'n' => Some(Self::Knight),
            'b' => Some(Self::Bishop),
            'r' => Some(Self::Rook),
            'q' => Some(Self::Queen),
            'k' => Some(Self::King),
            _ => None,
        }
    }

    pub fn as_upper_char(self) -> char {
        match self {
            Self::Pawn => 'P',
            Self::Knight => 'N',
            Self::Bishop => 'B',
            Self::Rook => 'R',
            Self::Queen => 'Q',
            Self::King => 'K',
        }
    }

    pub fn as_lower_char(self) -> char {
        self.as_upper_char().to_ascii_lowercase()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Piece {
    pub color: Color,
    pub kind: PieceKind,
}

impl Piece {
    pub const fn new(color: Color, kind: PieceKind) -> Self {
        Self { color, kind }
    }

    pub fn from_fen_char(c: char) -> Option<Self> {
        let color = if c.is_ascii_uppercase() {
            Color::White
        } else if c.is_ascii_lowercase() {
            Color::Black
        } else {
            return None;
        };
        let kind = PieceKind::from_char(c)?;
        Some(Self { color, kind })
    }

    pub fn to_fen_char(self) -> char {
        match self.color {
            Color::White => self.kind.as_upper_char(),
            Color::Black => self.kind.as_lower_char(),
        }
    }

    pub fn unicode_symbol(self) -> &'static str {
        match (self.color, self.kind) {
            (Color::White, PieceKind::King) => "♔",
            (Color::White, PieceKind::Queen) => "♕",
            (Color::White, PieceKind::Rook) => "♖",
            (Color::White, PieceKind::Bishop) => "♗",
            (Color::White, PieceKind::Knight) => "♘",
            (Color::White, PieceKind::Pawn) => "♙",
            (Color::Black, PieceKind::King) => "♚",
            (Color::Black, PieceKind::Queen) => "♛",
            (Color::Black, PieceKind::Rook) => "♜",
            (Color::Black, PieceKind::Bishop) => "♝",
            (Color::Black, PieceKind::Knight) => "♞",
            (Color::Black, PieceKind::Pawn) => "♟",
        }
    }
}

/// Square index 0..64 where 0 = a1, 7 = h1, 56 = a8, 63 = h8.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Square(pub u8);

impl Square {
    pub fn from_coords(file: u8, rank: u8) -> Option<Self> {
        if file < 8 && rank < 8 {
            Some(Self(rank * 8 + file))
        } else {
            None
        }
    }

    pub fn file(self) -> u8 {
        self.0 % 8
    }

    pub fn rank(self) -> u8 {
        self.0 / 8
    }

    pub fn from_algebraic(s: &str) -> Result<Self, CoreError> {
        let bytes = s.as_bytes();
        if bytes.len() != 2 {
            return Err(CoreError::InvalidSquare(s.to_string()));
        }
        let f = bytes[0];
        let r = bytes[1];
        if !(b'a'..=b'h').contains(&f) || !(b'1'..=b'8').contains(&r) {
            return Err(CoreError::InvalidSquare(s.to_string()));
        }
        Ok(Self((r - b'1') * 8 + (f - b'a')))
    }

    pub fn to_algebraic(self) -> String {
        let f = (b'a' + self.file()) as char;
        let r = (b'1' + self.rank()) as char;
        format!("{f}{r}")
    }
}

impl fmt::Display for Square {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.to_algebraic())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub struct CastlingRights {
    pub white_kingside: bool,
    pub white_queenside: bool,
    pub black_kingside: bool,
    pub black_queenside: bool,
}

impl CastlingRights {
    pub fn to_fen_string(self) -> String {
        let mut s = String::with_capacity(4);
        if self.white_kingside {
            s.push('K');
        }
        if self.white_queenside {
            s.push('Q');
        }
        if self.black_kingside {
            s.push('k');
        }
        if self.black_queenside {
            s.push('q');
        }
        if s.is_empty() {
            s.push('-');
        }
        s
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ChessMove {
    pub from: Square,
    pub to: Square,
    pub promotion: Option<PieceKind>,
}

impl ChessMove {
    pub fn new(from: Square, to: Square, promotion: Option<PieceKind>) -> Self {
        Self {
            from,
            to,
            promotion,
        }
    }

    pub fn from_uci(s: &str) -> Result<Self, CoreError> {
        let s = s.trim();
        if s.len() != 4 && s.len() != 5 {
            return Err(CoreError::InvalidMove(s.to_string()));
        }
        let from = Square::from_algebraic(&s[0..2])?;
        let to = Square::from_algebraic(&s[2..4])?;
        let promotion = if s.len() == 5 {
            let p = match s.as_bytes()[4].to_ascii_lowercase() as char {
                'q' => PieceKind::Queen,
                'r' => PieceKind::Rook,
                'b' => PieceKind::Bishop,
                'n' => PieceKind::Knight,
                _ => return Err(CoreError::InvalidMove(s.to_string())),
            };
            Some(p)
        } else {
            None
        };
        Ok(Self {
            from,
            to,
            promotion,
        })
    }

    pub fn to_uci(self) -> String {
        let mut s = format!("{}{}", self.from.to_algebraic(), self.to.to_algebraic());
        if let Some(p) = self.promotion {
            s.push(p.as_lower_char());
        }
        s
    }
}

impl fmt::Display for ChessMove {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.to_uci())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum GameStatus {
    Ongoing,
    Check,
    Checkmate(Color), // Winner color
    Stalemate,
    FiftyMoveDraw,
    InsufficientMaterial,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Board {
    pub squares: [Option<Piece>; 64],
    pub side_to_move: Color,
    pub castling: CastlingRights,
    pub en_passant: Option<Square>,
    pub halfmove_clock: u32,
    pub fullmove_number: u32,
}

impl Default for Board {
    fn default() -> Self {
        Self::starting_position()
    }
}

impl Board {
    pub fn starting_position() -> Self {
        Self::from_fen(STARTING_FEN).expect("starting FEN is always valid")
    }

    pub fn get(&self, sq: Square) -> Option<Piece> {
        self.squares[sq.0 as usize]
    }

    pub fn set(&mut self, sq: Square, piece: Option<Piece>) {
        self.squares[sq.0 as usize] = piece;
    }

    /// Strict FEN parser and position validator.
    pub fn from_fen(fen: &str) -> Result<Self, CoreError> {
        let fen = fen.trim();
        if fen.is_empty() || fen.len() > 128 {
            return Err(CoreError::InvalidFen("FEN length out of bounds".into()));
        }
        let parts: Vec<&str> = fen.split_whitespace().collect();
        if parts.len() != 6 {
            return Err(CoreError::InvalidFen(format!(
                "expected 6 space-separated fields, found {}",
                parts.len()
            )));
        }

        let ranks: Vec<&str> = parts[0].split('/').collect();
        if ranks.len() != 8 {
            return Err(CoreError::InvalidFen(format!(
                "expected 8 ranks, found {}",
                ranks.len()
            )));
        }

        let mut squares = [None; 64];
        let mut white_kings = 0u8;
        let mut black_kings = 0u8;
        let mut white_total = 0u8;
        let mut black_total = 0u8;
        let mut white_pawns = 0u8;
        let mut black_pawns = 0u8;

        for (rank_idx, rank_str) in ranks.iter().enumerate() {
            let rank = 7u8 - (rank_idx as u8);
            let mut file = 0u8;
            let mut prev_digit = false;
            for ch in rank_str.chars() {
                if let Some(d) = ch.to_digit(10) {
                    if !(1..=8).contains(&d) || prev_digit {
                        return Err(CoreError::InvalidFen(format!(
                            "invalid empty square digit '{ch}' in rank {}",
                            rank + 1
                        )));
                    }
                    file = file.saturating_add(d as u8);
                    prev_digit = true;
                } else {
                    prev_digit = false;
                    let piece = Piece::from_fen_char(ch).ok_or_else(|| {
                        CoreError::InvalidFen(format!("invalid piece character '{ch}'"))
                    })?;
                    if piece.kind == PieceKind::Pawn && (rank == 0 || rank == 7) {
                        return Err(CoreError::InvalidFen(
                            "pawns cannot be placed on rank 1 or rank 8".into(),
                        ));
                    }
                    match piece.color {
                        Color::White => {
                            white_total += 1;
                            if piece.kind == PieceKind::Pawn {
                                white_pawns += 1;
                            }
                            if piece.kind == PieceKind::King {
                                white_kings += 1;
                            }
                        }
                        Color::Black => {
                            black_total += 1;
                            if piece.kind == PieceKind::Pawn {
                                black_pawns += 1;
                            }
                            if piece.kind == PieceKind::King {
                                black_kings += 1;
                            }
                        }
                    }
                    if file >= 8 {
                        return Err(CoreError::InvalidFen(format!(
                            "rank {} exceeds 8 files",
                            rank + 1
                        )));
                    }
                    squares[(rank * 8 + file) as usize] = Some(piece);
                    file += 1;
                }
            }
            if file != 8 {
                return Err(CoreError::InvalidFen(format!(
                    "rank {} has {} files instead of 8",
                    rank + 1,
                    file
                )));
            }
        }

        if white_kings != 1 || black_kings != 1 {
            return Err(CoreError::InvalidFen(format!(
                "expected 1 white king and 1 black king, found {white_kings} and {black_kings}"
            )));
        }
        if white_total > 16 || black_total > 16 {
            return Err(CoreError::InvalidFen(format!(
                "too many pieces on board (white={white_total}, black={black_total}; max 16 per side)"
            )));
        }
        if white_pawns > 8 || black_pawns > 8 {
            return Err(CoreError::InvalidFen(format!(
                "too many pawns on board (white={white_pawns}, black={black_pawns}; max 8 per side)"
            )));
        }

        let side_to_move = match parts[1] {
            "w" => Color::White,
            "b" => Color::Black,
            other => {
                return Err(CoreError::InvalidFen(format!(
                    "invalid active color '{other}'"
                )))
            }
        };

        let mut castling = CastlingRights::default();
        if parts[2] != "-" {
            if parts[2].len() > 4 {
                return Err(CoreError::InvalidFen("invalid castling rights".into()));
            }
            for ch in parts[2].chars() {
                match ch {
                    'K' if !castling.white_kingside => castling.white_kingside = true,
                    'Q' if !castling.white_queenside => castling.white_queenside = true,
                    'k' if !castling.black_kingside => castling.black_kingside = true,
                    'q' if !castling.black_queenside => castling.black_queenside = true,
                    _ => {
                        return Err(CoreError::InvalidFen(format!(
                            "invalid or duplicate castling flag '{ch}'"
                        )))
                    }
                }
            }
        }

        let en_passant = if parts[3] == "-" {
            None
        } else {
            let sq = Square::from_algebraic(parts[3])
                .map_err(|_| CoreError::InvalidFen(format!("invalid en passant '{}'", parts[3])))?;
            let valid_rank = match side_to_move {
                Color::White => sq.rank() == 5, // rank 6
                Color::Black => sq.rank() == 2, // rank 3
            };
            if !valid_rank {
                return Err(CoreError::InvalidFen(format!(
                    "en passant square '{}' invalid for side to move",
                    parts[3]
                )));
            }
            Some(sq)
        };

        let halfmove_clock: u32 = parts[4]
            .parse()
            .map_err(|_| CoreError::InvalidFen(format!("invalid halfmove clock '{}'", parts[4])))?;
        let fullmove_number: u32 = parts[5].parse().map_err(|_| {
            CoreError::InvalidFen(format!("invalid fullmove number '{}'", parts[5]))
        })?;
        if fullmove_number == 0 {
            return Err(CoreError::InvalidFen("fullmove number must be >= 1".into()));
        }

        let board = Self {
            squares,
            side_to_move,
            castling,
            en_passant,
            halfmove_clock,
            fullmove_number,
        };

        // Side NOT to move cannot already be in check.
        if board.in_check(board.side_to_move.opposite()) {
            return Err(CoreError::InvalidFen(
                "non-active side's king cannot be in check".into(),
            ));
        }

        Ok(board)
    }

    pub fn to_fen(&self) -> String {
        let mut s = String::with_capacity(96);
        for rank in (0..8u8).rev() {
            let mut empty = 0u8;
            for file in 0..8u8 {
                if let Some(p) = self.squares[(rank * 8 + file) as usize] {
                    if empty > 0 {
                        s.push((b'0' + empty) as char);
                        empty = 0;
                    }
                    s.push(p.to_fen_char());
                } else {
                    empty += 1;
                }
            }
            if empty > 0 {
                s.push((b'0' + empty) as char);
            }
            if rank > 0 {
                s.push('/');
            }
        }
        let ep = self
            .en_passant
            .map(|sq| sq.to_algebraic())
            .unwrap_or_else(|| "-".to_string());
        format!(
            "{} {} {} {} {} {}",
            s,
            self.side_to_move.as_fen_char(),
            self.castling.to_fen_string(),
            ep,
            self.halfmove_clock,
            self.fullmove_number
        )
    }

    /// Position key ignoring move counters (suitable for transposition/analysis caching).
    pub fn position_key(&self) -> String {
        let fen = self.to_fen();
        let mut parts = fen.split_whitespace();
        format!(
            "{} {} {} {}",
            parts.next().unwrap_or_default(),
            parts.next().unwrap_or_default(),
            parts.next().unwrap_or_default(),
            parts.next().unwrap_or_default(),
        )
    }

    pub fn king_square(&self, color: Color) -> Option<Square> {
        self.squares.iter().enumerate().find_map(|(i, p)| {
            if *p == Some(Piece::new(color, PieceKind::King)) {
                Some(Square(i as u8))
            } else {
                None
            }
        })
    }

    pub fn is_square_attacked(&self, target: Square, by: Color) -> bool {
        let tf = target.file() as i8;
        let tr = target.rank() as i8;

        // Pawn attacks
        let pawn_rank = match by {
            Color::White => tr - 1,
            Color::Black => tr + 1,
        };
        if (0..8).contains(&pawn_rank) {
            for df in [-1i8, 1i8] {
                let pf = tf + df;
                if (0..8).contains(&pf) {
                    let sq = Square((pawn_rank as u8) * 8 + (pf as u8));
                    if self.get(sq) == Some(Piece::new(by, PieceKind::Pawn)) {
                        return true;
                    }
                }
            }
        }

        // Knight attacks
        const KNIGHT_OFFSETS: [(i8, i8); 8] = [
            (-2, -1),
            (-2, 1),
            (-1, -2),
            (-1, 2),
            (1, -2),
            (1, 2),
            (2, -1),
            (2, 1),
        ];
        for (df, dr) in KNIGHT_OFFSETS {
            let f = tf + df;
            let r = tr + dr;
            if (0..8).contains(&f) && (0..8).contains(&r) {
                let sq = Square((r as u8) * 8 + (f as u8));
                if self.get(sq) == Some(Piece::new(by, PieceKind::Knight)) {
                    return true;
                }
            }
        }

        // King attacks
        for df in -1..=1i8 {
            for dr in -1..=1i8 {
                if df == 0 && dr == 0 {
                    continue;
                }
                let f = tf + df;
                let r = tr + dr;
                if (0..8).contains(&f) && (0..8).contains(&r) {
                    let sq = Square((r as u8) * 8 + (f as u8));
                    if self.get(sq) == Some(Piece::new(by, PieceKind::King)) {
                        return true;
                    }
                }
            }
        }

        // Orthogonal rays (Rook / Queen)
        const ORTHO: [(i8, i8); 4] = [(1, 0), (-1, 0), (0, 1), (0, -1)];
        for (df, dr) in ORTHO {
            let mut f = tf + df;
            let mut r = tr + dr;
            while (0..8).contains(&f) && (0..8).contains(&r) {
                let sq = Square((r as u8) * 8 + (f as u8));
                if let Some(p) = self.get(sq) {
                    if p.color == by && matches!(p.kind, PieceKind::Rook | PieceKind::Queen) {
                        return true;
                    }
                    break;
                }
                f += df;
                r += dr;
            }
        }

        // Diagonal rays (Bishop / Queen)
        const DIAG: [(i8, i8); 4] = [(1, 1), (1, -1), (-1, 1), (-1, -1)];
        for (df, dr) in DIAG {
            let mut f = tf + df;
            let mut r = tr + dr;
            while (0..8).contains(&f) && (0..8).contains(&r) {
                let sq = Square((r as u8) * 8 + (f as u8));
                if let Some(p) = self.get(sq) {
                    if p.color == by && matches!(p.kind, PieceKind::Bishop | PieceKind::Queen) {
                        return true;
                    }
                    break;
                }
                f += df;
                r += dr;
            }
        }

        false
    }

    pub fn in_check(&self, color: Color) -> bool {
        self.king_square(color)
            .map(|ksq| self.is_square_attacked(ksq, color.opposite()))
            .unwrap_or(false)
    }

    pub fn legal_moves(&self) -> Vec<ChessMove> {
        let mut pseudo = Vec::with_capacity(48);
        let us = self.side_to_move;
        let them = us.opposite();

        for idx in 0..64u8 {
            let from = Square(idx);
            let Some(piece) = self.get(from) else {
                continue;
            };
            if piece.color != us {
                continue;
            }
            let f = from.file() as i8;
            let r = from.rank() as i8;

            match piece.kind {
                PieceKind::Pawn => {
                    let dir: i8 = if us == Color::White { 1 } else { -1 };
                    let start_rank: i8 = if us == Color::White { 1 } else { 6 };
                    let promo_rank: i8 = if us == Color::White { 7 } else { 0 };
                    let nr = r + dir;
                    if (0..8).contains(&nr) {
                        let fwd = Square((nr as u8) * 8 + (f as u8));
                        if self.get(fwd).is_none() {
                            Self::push_pawn_moves(&mut pseudo, from, fwd, nr == promo_rank);
                            if r == start_rank {
                                let nr2 = r + 2 * dir;
                                let fwd2 = Square((nr2 as u8) * 8 + (f as u8));
                                if self.get(fwd2).is_none() {
                                    pseudo.push(ChessMove::new(from, fwd2, None));
                                }
                            }
                        }
                        for df in [-1i8, 1i8] {
                            let nf = f + df;
                            if (0..8).contains(&nf) {
                                let cap = Square((nr as u8) * 8 + (nf as u8));
                                let is_enemy = self.get(cap).is_some_and(|p| p.color == them);
                                let is_ep = self.en_passant == Some(cap);
                                if is_enemy || is_ep {
                                    Self::push_pawn_moves(&mut pseudo, from, cap, nr == promo_rank);
                                }
                            }
                        }
                    }
                }
                PieceKind::Knight => {
                    const OFF: [(i8, i8); 8] = [
                        (-2, -1),
                        (-2, 1),
                        (-1, -2),
                        (-1, 2),
                        (1, -2),
                        (1, 2),
                        (2, -1),
                        (2, 1),
                    ];
                    for (df, dr) in OFF {
                        let nf = f + df;
                        let nr = r + dr;
                        if (0..8).contains(&nf) && (0..8).contains(&nr) {
                            let to = Square((nr as u8) * 8 + (nf as u8));
                            if self.get(to).is_none_or(|p| p.color == them) {
                                pseudo.push(ChessMove::new(from, to, None));
                            }
                        }
                    }
                }
                PieceKind::Bishop => {
                    self.gen_rays(&mut pseudo, from, &[(1, 1), (1, -1), (-1, 1), (-1, -1)])
                }
                PieceKind::Rook => {
                    self.gen_rays(&mut pseudo, from, &[(1, 0), (-1, 0), (0, 1), (0, -1)])
                }
                PieceKind::Queen => self.gen_rays(
                    &mut pseudo,
                    from,
                    &[
                        (1, 0),
                        (-1, 0),
                        (0, 1),
                        (0, -1),
                        (1, 1),
                        (1, -1),
                        (-1, 1),
                        (-1, -1),
                    ],
                ),
                PieceKind::King => {
                    for df in -1..=1i8 {
                        for dr in -1..=1i8 {
                            if df == 0 && dr == 0 {
                                continue;
                            }
                            let nf = f + df;
                            let nr = r + dr;
                            if (0..8).contains(&nf) && (0..8).contains(&nr) {
                                let to = Square((nr as u8) * 8 + (nf as u8));
                                if self.get(to).is_none_or(|p| p.color == them) {
                                    pseudo.push(ChessMove::new(from, to, None));
                                }
                            }
                        }
                    }
                    // Castling
                    if !self.in_check(us) {
                        match us {
                            Color::White if from == Square(4) => {
                                if self.castling.white_kingside
                                    && self.get(Square(5)).is_none()
                                    && self.get(Square(6)).is_none()
                                    && self.get(Square(7))
                                        == Some(Piece::new(Color::White, PieceKind::Rook))
                                    && !self.is_square_attacked(Square(5), them)
                                    && !self.is_square_attacked(Square(6), them)
                                {
                                    pseudo.push(ChessMove::new(Square(4), Square(6), None));
                                }
                                if self.castling.white_queenside
                                    && self.get(Square(3)).is_none()
                                    && self.get(Square(2)).is_none()
                                    && self.get(Square(1)).is_none()
                                    && self.get(Square(0))
                                        == Some(Piece::new(Color::White, PieceKind::Rook))
                                    && !self.is_square_attacked(Square(3), them)
                                    && !self.is_square_attacked(Square(2), them)
                                {
                                    pseudo.push(ChessMove::new(Square(4), Square(2), None));
                                }
                            }
                            Color::Black if from == Square(60) => {
                                if self.castling.black_kingside
                                    && self.get(Square(61)).is_none()
                                    && self.get(Square(62)).is_none()
                                    && self.get(Square(63))
                                        == Some(Piece::new(Color::Black, PieceKind::Rook))
                                    && !self.is_square_attacked(Square(61), them)
                                    && !self.is_square_attacked(Square(62), them)
                                {
                                    pseudo.push(ChessMove::new(Square(60), Square(62), None));
                                }
                                if self.castling.black_queenside
                                    && self.get(Square(59)).is_none()
                                    && self.get(Square(58)).is_none()
                                    && self.get(Square(57)).is_none()
                                    && self.get(Square(56))
                                        == Some(Piece::new(Color::Black, PieceKind::Rook))
                                    && !self.is_square_attacked(Square(59), them)
                                    && !self.is_square_attacked(Square(58), them)
                                {
                                    pseudo.push(ChessMove::new(Square(60), Square(58), None));
                                }
                            }
                            _ => {}
                        }
                    }
                }
            }
        }

        pseudo
            .into_iter()
            .filter(|&mv| !self.apply_unchecked(mv).in_check(us))
            .collect()
    }

    fn push_pawn_moves(out: &mut Vec<ChessMove>, from: Square, to: Square, is_promo: bool) {
        if is_promo {
            for p in [
                PieceKind::Queen,
                PieceKind::Rook,
                PieceKind::Bishop,
                PieceKind::Knight,
            ] {
                out.push(ChessMove::new(from, to, Some(p)));
            }
        } else {
            out.push(ChessMove::new(from, to, None));
        }
    }

    fn gen_rays(&self, out: &mut Vec<ChessMove>, from: Square, dirs: &[(i8, i8)]) {
        let us = self.side_to_move;
        let f0 = from.file() as i8;
        let r0 = from.rank() as i8;
        for &(df, dr) in dirs {
            let mut f = f0 + df;
            let mut r = r0 + dr;
            while (0..8).contains(&f) && (0..8).contains(&r) {
                let to = Square((r as u8) * 8 + (f as u8));
                match self.get(to) {
                    None => out.push(ChessMove::new(from, to, None)),
                    Some(p) => {
                        if p.color != us {
                            out.push(ChessMove::new(from, to, None));
                        }
                        break;
                    }
                }
                f += df;
                r += dr;
            }
        }
    }

    fn apply_unchecked(&self, mv: ChessMove) -> Self {
        let mut next = self.clone();
        let piece = next.get(mv.from).expect("move from square must have piece");
        let captured = next.get(mv.to);
        next.set(mv.from, None);

        // En passant capture
        let mut is_ep = false;
        if piece.kind == PieceKind::Pawn && Some(mv.to) == self.en_passant {
            let cap_sq = match piece.color {
                Color::White => Square(mv.to.0 - 8),
                Color::Black => Square(mv.to.0 + 8),
            };
            next.set(cap_sq, None);
            is_ep = true;
        }

        // Castling rook move
        if piece.kind == PieceKind::King {
            let df = mv.to.file() as i8 - mv.from.file() as i8;
            if df == 2 {
                let rook_from = Square(mv.from.rank() * 8 + 7);
                let rook_to = Square(mv.from.rank() * 8 + 5);
                let rook = next.get(rook_from);
                next.set(rook_from, None);
                next.set(rook_to, rook);
            } else if df == -2 {
                let rook_from = Square(mv.from.rank() * 8);
                let rook_to = Square(mv.from.rank() * 8 + 3);
                let rook = next.get(rook_from);
                next.set(rook_from, None);
                next.set(rook_to, rook);
            }
        }

        let placed = match mv.promotion {
            Some(pk) => Piece::new(piece.color, pk),
            None => piece,
        };
        next.set(mv.to, Some(placed));

        // Update castling rights
        if piece.kind == PieceKind::King {
            match piece.color {
                Color::White => {
                    next.castling.white_kingside = false;
                    next.castling.white_queenside = false;
                }
                Color::Black => {
                    next.castling.black_kingside = false;
                    next.castling.black_queenside = false;
                }
            }
        }
        for sq in [mv.from, mv.to] {
            match sq.0 {
                0 => next.castling.white_queenside = false,
                7 => next.castling.white_kingside = false,
                56 => next.castling.black_queenside = false,
                63 => next.castling.black_kingside = false,
                _ => {}
            }
        }

        // En passant square
        next.en_passant = None;
        if piece.kind == PieceKind::Pawn {
            let dr = (mv.to.rank() as i8 - mv.from.rank() as i8).abs();
            if dr == 2 {
                let ep_rank = (mv.from.rank() + mv.to.rank()) / 2;
                next.en_passant = Some(Square(ep_rank * 8 + mv.from.file()));
            }
        }

        // Clocks
        if piece.kind == PieceKind::Pawn || captured.is_some() || is_ep {
            next.halfmove_clock = 0;
        } else {
            next.halfmove_clock += 1;
        }
        if self.side_to_move == Color::Black {
            next.fullmove_number += 1;
        }
        next.side_to_move = self.side_to_move.opposite();
        next
    }

    pub fn is_legal_move(&self, mv: ChessMove) -> bool {
        self.legal_moves().contains(&mv)
    }

    pub fn apply_move(&self, mv: ChessMove) -> Result<Self, CoreError> {
        if !self.is_legal_move(mv) {
            return Err(CoreError::IllegalMove(mv.to_uci()));
        }
        Ok(self.apply_unchecked(mv))
    }

    pub fn apply_uci(&self, uci: &str) -> Result<Self, CoreError> {
        let mv = ChessMove::from_uci(uci)?;
        self.apply_move(mv)
    }

    pub fn move_to_san(&self, mv: ChessMove) -> Result<String, CoreError> {
        let legal = self.legal_moves();
        if !legal.contains(&mv) {
            return Err(CoreError::IllegalMove(mv.to_uci()));
        }
        let piece = self
            .get(mv.from)
            .ok_or_else(|| CoreError::IllegalMove(mv.to_uci()))?;
        let is_capture = self.get(mv.to).is_some()
            || (piece.kind == PieceKind::Pawn && self.en_passant == Some(mv.to));

        let mut san = String::new();
        if piece.kind == PieceKind::King && (mv.to.file() as i8 - mv.from.file() as i8).abs() == 2 {
            if mv.to.file() > mv.from.file() {
                san.push_str("O-O");
            } else {
                san.push_str("O-O-O");
            }
        } else {
            if piece.kind != PieceKind::Pawn {
                san.push(piece.kind.as_upper_char());
                let ambiguous: Vec<_> = legal
                    .iter()
                    .filter(|m| {
                        m.to == mv.to && m.from != mv.from && self.get(m.from) == Some(piece)
                    })
                    .collect();
                if !ambiguous.is_empty() {
                    let same_file = ambiguous.iter().any(|m| m.from.file() == mv.from.file());
                    let same_rank = ambiguous.iter().any(|m| m.from.rank() == mv.from.rank());
                    if !same_file {
                        san.push((b'a' + mv.from.file()) as char);
                    } else if !same_rank {
                        san.push((b'1' + mv.from.rank()) as char);
                    } else {
                        san.push_str(&mv.from.to_algebraic());
                    }
                }
            } else if is_capture {
                san.push((b'a' + mv.from.file()) as char);
            }
            if is_capture {
                san.push('x');
            }
            san.push_str(&mv.to.to_algebraic());
            if let Some(promo) = mv.promotion {
                san.push('=');
                san.push(promo.as_upper_char());
            }
        }

        let after = self.apply_unchecked(mv);
        if after.in_check(after.side_to_move) {
            if after.legal_moves().is_empty() {
                san.push('#');
            } else {
                san.push('+');
            }
        }
        Ok(san)
    }

    pub fn game_status(&self) -> GameStatus {
        let legal = self.legal_moves();
        if legal.is_empty() {
            if self.in_check(self.side_to_move) {
                return GameStatus::Checkmate(self.side_to_move.opposite());
            } else {
                return GameStatus::Stalemate;
            }
        }
        if self.halfmove_clock >= 100 {
            return GameStatus::FiftyMoveDraw;
        }
        if self.is_insufficient_material() {
            return GameStatus::InsufficientMaterial;
        }
        if self.in_check(self.side_to_move) {
            GameStatus::Check
        } else {
            GameStatus::Ongoing
        }
    }

    fn is_insufficient_material(&self) -> bool {
        let mut minors = 0;
        for p in self.squares.iter().flatten() {
            match p.kind {
                PieceKind::King => {}
                PieceKind::Bishop | PieceKind::Knight => minors += 1,
                _ => return false,
            }
        }
        minors <= 1
    }

    /// Given a newly observed 64-square piece layout (e.g. from vision),
    /// find if any legal move from `self` produces that exact piece layout.
    pub fn find_legal_transition(&self, next_pieces: &[Option<Piece>; 64]) -> Option<ChessMove> {
        for mv in self.legal_moves() {
            let candidate = self.apply_unchecked(mv);
            if candidate.squares == *next_pieces {
                return Some(mv);
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn starting_position_has_20_legal_moves() {
        let b = Board::starting_position();
        assert_eq!(b.legal_moves().len(), 20);
        assert_eq!(b.to_fen(), STARTING_FEN);
    }

    #[test]
    fn fools_mate_detection() {
        let b = Board::starting_position()
            .apply_uci("f2f3")
            .unwrap()
            .apply_uci("e7e5")
            .unwrap()
            .apply_uci("g2g4")
            .unwrap()
            .apply_uci("d8h4")
            .unwrap();
        assert_eq!(b.game_status(), GameStatus::Checkmate(Color::Black));
    }

    #[test]
    fn invalid_fens_rejected() {
        assert!(Board::from_fen("").is_err());
        assert!(Board::from_fen("8/8/8/8/8/8/8/8 w - - 0 1").is_err()); // no kings
        assert!(
            Board::from_fen("rnbqkbnr/pppppppp/8/8/8/8/PPPPPPPP/RNBQKBNR x KQkq - 0 1").is_err()
        );
        assert!(
            Board::from_fen("Pnbqkbnr/pppppppp/8/8/8/8/PPPPPPP1/RNBQKBNR w KQkq - 0 1").is_err()
        ); // pawn on rank 8
           // White to move while Black king is already in check -> illegal
        assert!(Board::from_fen("4k3/4Q3/8/8/8/8/8/4K3 w - - 0 1").is_err());
        // >16 pieces of one color (e.g. legal-move dots misread as extra pieces) -> MUST reject so Stockfish never crashes!
        assert!(
            Board::from_fen("rnbqkbnr/pppppppp/qqqqqqqq/8/8/8/PPPPPPPP/RNBQKBNR w KQkq - 0 1")
                .is_err()
        );
        // >8 pawns of one color -> illegal
        assert!(Board::from_fen("4k3/pppppppp/p7/8/8/8/PPPPPPPP/4K3 w - - 0 1").is_err());
    }

    #[test]
    fn castling_and_en_passant() {
        let b = Board::from_fen("r3k2r/8/8/8/8/8/8/R3K2R w KQkq - 0 1").unwrap();
        let moves = b.legal_moves();
        assert!(moves.contains(&ChessMove::from_uci("e1g1").unwrap()));
        assert!(moves.contains(&ChessMove::from_uci("e1c1").unwrap()));
        let after = b.apply_uci("e1g1").unwrap();
        assert_eq!(
            after.get(Square::from_algebraic("f1").unwrap()),
            Some(Piece::new(Color::White, PieceKind::Rook))
        );

        let ep = Board::from_fen("rnbqkbnr/ppp1pppp/8/3pP3/8/8/PPPP1PPP/RNBQKBNR w KQkq d6 0 3")
            .unwrap();
        let after_ep = ep.apply_uci("e5d6").unwrap();
        assert!(after_ep
            .get(Square::from_algebraic("d5").unwrap())
            .is_none());
    }

    #[test]
    fn finds_legal_transition_for_vision() {
        let start = Board::starting_position();
        let next = start.apply_uci("e2e4").unwrap();
        let found = start.find_legal_transition(&next.squares);
        assert_eq!(found, Some(ChessMove::from_uci("e2e4").unwrap()));
    }
}
