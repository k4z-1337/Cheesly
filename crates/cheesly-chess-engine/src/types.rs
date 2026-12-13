use std::fmt;

pub const WHITE: usize = 0;
pub const BLACK: usize = 1;

pub const PAWN: usize = 0;
pub const KNIGHT: usize = 1;
pub const BISHOP: usize = 2;
pub const ROOK: usize = 3;
pub const QUEEN: usize = 4;
pub const KING: usize = 5;

pub const WP: u8 = 0;
pub const WN: u8 = 1;
pub const WB: u8 = 2;
pub const WR: u8 = 3;
pub const WQ: u8 = 4;
pub const WK: u8 = 5;
pub const BP: u8 = 6;
pub const BN: u8 = 7;
pub const BB: u8 = 8;
pub const BR: u8 = 9;
pub const BQ: u8 = 10;
pub const BK: u8 = 11;
pub const EMPTY: u8 = 12;

pub const CASTLE_WK: u8 = 1;
pub const CASTLE_WQ: u8 = 2;
pub const CASTLE_BK: u8 = 4;
pub const CASTLE_BQ: u8 = 8;

pub const INF_SCORE: i32 = 32_000;
pub const MATE_SCORE: i32 = 31_000;
pub const MATE_THRESHOLD: i32 = 30_000;
pub const MAX_PLY: usize = 128;

#[inline(always)]
pub const fn make_piece(color: usize, pt: usize) -> u8 {
    (color * 6 + pt) as u8
}

#[inline(always)]
pub const fn piece_color(p: u8) -> usize {
    (p / 6) as usize
}

#[inline(always)]
pub const fn piece_type(p: u8) -> usize {
    (p % 6) as usize
}

#[inline(always)]
pub const fn sq_rank(sq: usize) -> usize {
    sq >> 3
}

#[inline(always)]
pub const fn sq_file(sq: usize) -> usize {
    sq & 7
}

#[inline(always)]
pub const fn make_sq(file: usize, rank: usize) -> usize {
    (rank << 3) | file
}

pub fn sq_to_str(sq: usize) -> String {
    let f = (b'a' + (sq & 7) as u8) as char;
    let r = (b'1' + (sq >> 3) as u8) as char;
    let mut s = String::with_capacity(2);
    s.push(f);
    s.push(r);
    s
}

pub fn parse_sq(s: &str) -> Option<usize> {
    let b = s.as_bytes();
    if b.len() != 2 {
        return None;
    }
    let f = b[0].checked_sub(b'a')?;
    let r = b[1].checked_sub(b'1')?;
    if f < 8 && r < 8 {
        Some(((r as usize) << 3) | (f as usize))
    } else {
        None
    }
}

/// Compact 32-bit move representation:
/// bits 0..6:   from square (0..63)
/// bits 6..12:  to square (0..63)
/// bits 12..16: move flags (0 = quiet, 1 = double push, 2 = king castle, 3 = queen castle,
///              4 = capture, 5 = ep capture, 8..11 = quiet promo N/B/R/Q, 12..15 = capture promo N/B/R/Q)
#[derive(Copy, Clone, PartialEq, Eq, Default)]
pub struct Move(pub u32);

pub const FLAG_QUIET: u32 = 0;
pub const FLAG_DOUBLE_PUSH: u32 = 1;
pub const FLAG_KING_CASTLE: u32 = 2;
pub const FLAG_QUEEN_CASTLE: u32 = 3;
pub const FLAG_CAPTURE: u32 = 4;
pub const FLAG_EP_CAPTURE: u32 = 5;
pub const FLAG_PROMO_N: u32 = 8;
pub const FLAG_PROMO_B: u32 = 9;
pub const FLAG_PROMO_R: u32 = 10;
pub const FLAG_PROMO_Q: u32 = 11;
pub const FLAG_PROMO_CAP_N: u32 = 12;
pub const FLAG_PROMO_CAP_B: u32 = 13;
pub const FLAG_PROMO_CAP_R: u32 = 14;
pub const FLAG_PROMO_CAP_Q: u32 = 15;

impl Move {
    pub const NONE: Move = Move(0);

    #[inline(always)]
    pub const fn new(from: usize, to: usize, flags: u32) -> Self {
        Move((from as u32) | ((to as u32) << 6) | (flags << 12))
    }

    #[inline(always)]
    pub const fn is_none(self) -> bool {
        self.0 == 0
    }

    #[inline(always)]
    pub const fn from_sq(self) -> usize {
        (self.0 & 0x3F) as usize
    }

    #[inline(always)]
    pub const fn to_sq(self) -> usize {
        ((self.0 >> 6) & 0x3F) as usize
    }

    #[inline(always)]
    pub const fn flags(self) -> u32 {
        (self.0 >> 12) & 0xF
    }

    #[inline(always)]
    pub const fn is_capture(self) -> bool {
        (self.flags() & 4) != 0
    }

    #[inline(always)]
    pub const fn is_promotion(self) -> bool {
        (self.flags() & 8) != 0
    }

    #[inline(always)]
    pub const fn is_en_passant(self) -> bool {
        self.flags() == FLAG_EP_CAPTURE
    }

    #[inline(always)]
    pub const fn is_castle(self) -> bool {
        let f = self.flags();
        f == FLAG_KING_CASTLE || f == FLAG_QUEEN_CASTLE
    }

    #[inline(always)]
    pub const fn promo_piece_type(self) -> Option<usize> {
        if self.is_promotion() {
            Some(((self.flags() & 3) as usize) + KNIGHT)
        } else {
            None
        }
    }

    #[inline(always)]
    pub const fn to_u16(self) -> u16 {
        self.0 as u16
    }

    #[inline(always)]
    pub const fn from_u16(raw: u16) -> Self {
        Move(raw as u32)
    }

    pub fn to_uci(self) -> String {
        if self.is_none() {
            return "0000".into();
        }
        let mut s = String::with_capacity(5);
        let from = self.from_sq();
        let to = self.to_sq();
        s.push((b'a' + (from & 7) as u8) as char);
        s.push((b'1' + (from >> 3) as u8) as char);
        s.push((b'a' + (to & 7) as u8) as char);
        s.push((b'1' + (to >> 3) as u8) as char);
        if let Some(pt) = self.promo_piece_type() {
            let c = match pt {
                KNIGHT => 'n',
                BISHOP => 'b',
                ROOK => 'r',
                QUEEN => 'q',
                _ => 'q',
            };
            s.push(c);
        }
        s
    }
}

impl fmt::Debug for Move {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_uci())
    }
}

impl fmt::Display for Move {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_uci())
    }
}

/// Zero-allocation fixed-capacity move list stored on the stack or per-ply worker scratch buffer.
#[derive(Clone)]
pub struct MoveList {
    pub moves: [Move; 256],
    pub scores: [i32; 256],
    pub len: usize,
}

impl Default for MoveList {
    fn default() -> Self {
        Self::new()
    }
}

impl MoveList {
    #[inline(always)]
    pub const fn new() -> Self {
        Self {
            moves: [Move::NONE; 256],
            scores: [0; 256],
            len: 0,
        }
    }

    #[inline(always)]
    pub fn push(&mut self, mv: Move) {
        self.moves[self.len] = mv;
        self.len += 1;
    }

    #[inline(always)]
    pub fn slice(&self) -> &[Move] {
        &self.moves[..self.len]
    }

    /// Selection-sort pick: brings the highest-scoring move in `start..len` to `start`.
    #[inline(always)]
    pub fn pick_best(&mut self, start: usize) -> Move {
        let mut best_idx = start;
        let mut best_score = self.scores[start];
        let mut i = start + 1;
        while i < self.len {
            if self.scores[i] > best_score {
                best_score = self.scores[i];
                best_idx = i;
            }
            i += 1;
        }
        if best_idx != start {
            self.moves.swap(start, best_idx);
            self.scores.swap(start, best_idx);
        }
        self.moves[start]
    }
}
