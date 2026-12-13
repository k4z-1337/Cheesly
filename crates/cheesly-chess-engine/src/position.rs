use crate::bitboard::{pop_lsb, tables};
use crate::types::*;
use crate::zobrist::zobrist;

pub const STARTING_FEN: &str = "rnbqkbnr/pppppppp/8/8/8/8/PPPPPPPP/RNBQKBNR w KQkq - 0 1";

const CASTLE_MASK: [u8; 64] = {
    let mut m = [15u8; 64];
    m[0] &= !CASTLE_WQ; // a1
    m[4] &= !(CASTLE_WK | CASTLE_WQ); // e1
    m[7] &= !CASTLE_WK; // h1
    m[56] &= !CASTLE_BQ; // a8
    m[60] &= !(CASTLE_BK | CASTLE_BQ); // e8
    m[63] &= !CASTLE_BK; // h8
    m
};

#[derive(Copy, Clone, Debug)]
pub struct UndoState {
    pub captured: u8,
    pub castling: u8,
    pub ep_sq: Option<u8>,
    pub halfmove: u16,
    pub hash: u64,
    pub pawn_hash: u64,
    pub non_pawn_hash: [u64; 2],
}

#[derive(Clone)]
pub struct Position {
    pub pieces: [u64; 12],
    pub occ: [u64; 3], // 0 = White, 1 = Black, 2 = All
    pub mailbox: [u8; 64],
    pub side: usize,
    pub castling: u8,
    pub ep_sq: Option<u8>,
    pub halfmove: u16,
    pub fullmove: u16,
    pub hash: u64,
    pub pawn_hash: u64,
    pub non_pawn_hash: [u64; 2],
    pub history: Vec<UndoState>,
}

impl Default for Position {
    fn default() -> Self {
        Self::starting_position()
    }
}

impl Position {
    pub fn starting_position() -> Self {
        Self::from_fen(STARTING_FEN).expect("valid starting FEN")
    }

    pub fn from_fen(fen: &str) -> Result<Self, String> {
        let parts: Vec<&str> = fen.split_whitespace().collect();
        if parts.len() < 4 {
            return Err("FEN must contain at least 4 fields".into());
        }

        let mut pos = Self {
            pieces: [0; 12],
            occ: [0; 3],
            mailbox: [EMPTY; 64],
            side: WHITE,
            castling: 0,
            ep_sq: None,
            halfmove: 0,
            fullmove: 1,
            hash: 0,
            pawn_hash: 0,
            non_pawn_hash: [0; 2],
            history: Vec::with_capacity(256),
        };

        let ranks: Vec<&str> = parts[0].split('/').collect();
        if ranks.len() != 8 {
            return Err("FEN board must have 8 ranks".into());
        }

        for (r_idx, rank_str) in ranks.iter().enumerate() {
            let rank = 7 - r_idx;
            let mut file = 0usize;
            for ch in rank_str.chars() {
                if let Some(d) = ch.to_digit(10) {
                    file += d as usize;
                } else {
                    if file >= 8 {
                        return Err("FEN rank overflow".into());
                    }
                    let piece = match ch {
                        'P' => WP,
                        'N' => WN,
                        'B' => WB,
                        'R' => WR,
                        'Q' => WQ,
                        'K' => WK,
                        'p' => BP,
                        'n' => BN,
                        'b' => BB,
                        'r' => BR,
                        'q' => BQ,
                        'k' => BK,
                        _ => return Err(format!("invalid FEN piece '{ch}'")),
                    };
                    let sq = make_sq(file, rank);
                    pos.put_piece(piece, sq);
                    file += 1;
                }
            }
            if file != 8 {
                return Err(format!("FEN rank {rank} did not have 8 squares"));
            }
        }

        if pos.pieces[WK as usize].count_ones() != 1 || pos.pieces[BK as usize].count_ones() != 1 {
            return Err("position must contain exactly one white king and one black king".into());
        }

        pos.side = match parts[1] {
            "w" => WHITE,
            "b" => BLACK,
            other => return Err(format!("invalid side to move '{other}'")),
        };

        if parts[2] != "-" {
            for ch in parts[2].chars() {
                match ch {
                    'K' => pos.castling |= CASTLE_WK,
                    'Q' => pos.castling |= CASTLE_WQ,
                    'k' => pos.castling |= CASTLE_BK,
                    'q' => pos.castling |= CASTLE_BQ,
                    _ => return Err(format!("invalid castling char '{ch}'")),
                }
            }
        }

        if parts[3] != "-" {
            let sq =
                parse_sq(parts[3]).ok_or_else(|| format!("invalid ep square '{}'", parts[3]))?;
            pos.ep_sq = Some(sq as u8);
        }

        if parts.len() >= 5 {
            pos.halfmove = parts[4].parse().unwrap_or(0);
        }
        if parts.len() >= 6 {
            pos.fullmove = parts[5].parse().unwrap_or(1).max(1);
        }

        pos.hash = pos.compute_hash();
        pos.pawn_hash = pos.compute_pawn_hash();
        pos.non_pawn_hash = pos.compute_non_pawn_hash();
        if pos.in_check(pos.side ^ 1) {
            return Err("non-moving side cannot already be in check".into());
        }
        Ok(pos)
    }

    pub fn to_fen(&self) -> String {
        let mut s = String::with_capacity(80);
        for rank in (0..8).rev() {
            let mut empty = 0;
            for file in 0..8 {
                let p = self.mailbox[make_sq(file, rank)];
                if p == EMPTY {
                    empty += 1;
                } else {
                    if empty > 0 {
                        s.push((b'0' + empty) as char);
                        empty = 0;
                    }
                    let ch = match p {
                        WP => 'P',
                        WN => 'N',
                        WB => 'B',
                        WR => 'R',
                        WQ => 'Q',
                        WK => 'K',
                        BP => 'p',
                        BN => 'n',
                        BB => 'b',
                        BR => 'r',
                        BQ => 'q',
                        BK => 'k',
                        _ => '?',
                    };
                    s.push(ch);
                }
            }
            if empty > 0 {
                s.push((b'0' + empty) as char);
            }
            if rank > 0 {
                s.push('/');
            }
        }
        s.push(' ');
        s.push(if self.side == WHITE { 'w' } else { 'b' });
        s.push(' ');
        if self.castling == 0 {
            s.push('-');
        } else {
            if (self.castling & CASTLE_WK) != 0 {
                s.push('K');
            }
            if (self.castling & CASTLE_WQ) != 0 {
                s.push('Q');
            }
            if (self.castling & CASTLE_BK) != 0 {
                s.push('k');
            }
            if (self.castling & CASTLE_BQ) != 0 {
                s.push('q');
            }
        }
        s.push(' ');
        if let Some(ep) = self.ep_sq {
            s.push_str(&sq_to_str(ep as usize));
        } else {
            s.push('-');
        }
        s.push_str(&format!(" {} {}", self.halfmove, self.fullmove));
        s
    }

    #[inline(always)]
    fn put_piece(&mut self, piece: u8, sq: usize) {
        let bit = 1u64 << sq;
        let color = piece_color(piece);
        self.pieces[piece as usize] |= bit;
        self.occ[color] |= bit;
        self.occ[2] |= bit;
        self.mailbox[sq] = piece;
    }

    #[inline(always)]
    fn remove_piece(&mut self, piece: u8, sq: usize) {
        let bit = !(1u64 << sq);
        let color = piece_color(piece);
        self.pieces[piece as usize] &= bit;
        self.occ[color] &= bit;
        self.occ[2] &= bit;
        self.mailbox[sq] = EMPTY;
    }

    #[inline(always)]
    fn move_piece(&mut self, piece: u8, from: usize, to: usize) {
        let mask = (1u64 << from) | (1u64 << to);
        let color = piece_color(piece);
        self.pieces[piece as usize] ^= mask;
        self.occ[color] ^= mask;
        self.occ[2] ^= mask;
        self.mailbox[from] = EMPTY;
        self.mailbox[to] = piece;
    }

    pub fn compute_hash(&self) -> u64 {
        let z = zobrist();
        let mut h = 0u64;
        for (sq, &p) in self.mailbox.iter().enumerate() {
            if p != EMPTY {
                h ^= z.pieces[p as usize][sq];
            }
        }
        if self.side == BLACK {
            h ^= z.side;
        }
        h ^= z.castling[self.castling as usize];
        if let Some(ep) = self.ep_sq {
            h ^= z.ep_file[(ep as usize) & 7];
        }
        h
    }

    pub fn compute_pawn_hash(&self) -> u64 {
        let z = zobrist();
        let mut h = 0u64;
        for &p in &[WP, BP] {
            let mut bb = self.pieces[p as usize];
            while bb != 0 {
                let sq = pop_lsb(&mut bb);
                h ^= z.pieces[p as usize][sq];
            }
        }
        h
    }

    pub fn compute_non_pawn_hash(&self) -> [u64; 2] {
        let z = zobrist();
        let mut nh = [0u64; 2];
        for (color, slot) in nh.iter_mut().enumerate() {
            let base = color * 6;
            for pt in KNIGHT..=KING {
                let p = base + pt;
                let mut bb = self.pieces[p];
                while bb != 0 {
                    let sq = pop_lsb(&mut bb);
                    *slot ^= z.pieces[p][sq];
                }
            }
        }
        nh
    }

    /// Fast O(1) pseudo-legality validator for TT moves, killers, and countermoves
    /// used by Staged Move Generation so cut-nodes skip full move generation completely!
    pub fn is_pseudo_legal(&self, mv: Move) -> bool {
        if mv.is_none() {
            return false;
        }
        let from = mv.from_sq();
        let to = mv.to_sq();
        if from == to || from >= 64 || to >= 64 {
            return false;
        }
        let us = self.side;
        let them = us ^ 1;
        let piece = self.mailbox[from];
        if piece == EMPTY || piece_color(piece) != us {
            return false;
        }
        let dst = self.mailbox[to];
        if dst != EMPTY && (piece_color(dst) == us || piece_type(dst) == KING) {
            return false;
        }

        let pt = piece_type(piece);
        let flags = mv.flags();
        let to_bit = 1u64 << to;
        let all_occ = self.occ[2];
        let tbl = tables();

        match flags {
            FLAG_EP_CAPTURE => {
                pt == PAWN
                    && dst == EMPTY
                    && self.ep_sq == Some(to as u8)
                    && (tbl.pawn[them][to] & (1u64 << from)) != 0
            }
            FLAG_KING_CASTLE => {
                if pt != KING || dst != EMPTY {
                    return false;
                }
                if us == WHITE {
                    from == 4
                        && to == 6
                        && self.mailbox[7] == WR
                        && (self.castling & CASTLE_WK) != 0
                        && (all_occ & ((1u64 << 5) | (1u64 << 6))) == 0
                        && !self.is_square_attacked(4, BLACK)
                        && !self.is_square_attacked(5, BLACK)
                        && !self.is_square_attacked(6, BLACK)
                } else {
                    from == 60
                        && to == 62
                        && self.mailbox[63] == BR
                        && (self.castling & CASTLE_BK) != 0
                        && (all_occ & ((1u64 << 61) | (1u64 << 62))) == 0
                        && !self.is_square_attacked(60, WHITE)
                        && !self.is_square_attacked(61, WHITE)
                        && !self.is_square_attacked(62, WHITE)
                }
            }
            FLAG_QUEEN_CASTLE => {
                if pt != KING || dst != EMPTY {
                    return false;
                }
                if us == WHITE {
                    from == 4
                        && to == 2
                        && self.mailbox[0] == WR
                        && (self.castling & CASTLE_WQ) != 0
                        && (all_occ & ((1u64 << 1) | (1u64 << 2) | (1u64 << 3))) == 0
                        && !self.is_square_attacked(4, BLACK)
                        && !self.is_square_attacked(3, BLACK)
                        && !self.is_square_attacked(2, BLACK)
                } else {
                    from == 60
                        && to == 58
                        && self.mailbox[56] == BR
                        && (self.castling & CASTLE_BQ) != 0
                        && (all_occ & ((1u64 << 57) | (1u64 << 58) | (1u64 << 59))) == 0
                        && !self.is_square_attacked(60, WHITE)
                        && !self.is_square_attacked(59, WHITE)
                        && !self.is_square_attacked(58, WHITE)
                }
            }
            FLAG_DOUBLE_PUSH => {
                if pt != PAWN || dst != EMPTY {
                    return false;
                }
                if us == WHITE {
                    sq_rank(from) == 1 && to == from + 16 && self.mailbox[from + 8] == EMPTY
                } else {
                    sq_rank(from) == 6 && to + 16 == from && self.mailbox[from - 8] == EMPTY
                }
            }
            FLAG_PROMO_N | FLAG_PROMO_B | FLAG_PROMO_R | FLAG_PROMO_Q => {
                if pt != PAWN || dst != EMPTY {
                    return false;
                }
                if us == WHITE {
                    sq_rank(from) == 6 && to == from + 8
                } else {
                    sq_rank(from) == 1 && to + 8 == from
                }
            }
            FLAG_PROMO_CAP_N | FLAG_PROMO_CAP_B | FLAG_PROMO_CAP_R | FLAG_PROMO_CAP_Q => {
                if pt != PAWN || dst == EMPTY {
                    return false;
                }
                let ok_rank = if us == WHITE {
                    sq_rank(from) == 6
                } else {
                    sq_rank(from) == 1
                };
                ok_rank && (tbl.pawn[us][from] & to_bit) != 0
            }
            FLAG_QUIET | FLAG_CAPTURE => {
                let is_cap = flags == FLAG_CAPTURE;
                if is_cap != (dst != EMPTY) {
                    return false;
                }
                match pt {
                    PAWN => {
                        let promo_rank = if us == WHITE { 6 } else { 1 };
                        if sq_rank(from) == promo_rank {
                            return false;
                        }
                        if is_cap {
                            (tbl.pawn[us][from] & to_bit) != 0
                        } else if us == WHITE {
                            to == from + 8
                        } else {
                            to + 8 == from
                        }
                    }
                    KNIGHT => (tbl.knight[from] & to_bit) != 0,
                    BISHOP => (tbl.bishop_attacks(from, all_occ) & to_bit) != 0,
                    ROOK => (tbl.rook_attacks(from, all_occ) & to_bit) != 0,
                    QUEEN => (tbl.queen_attacks(from, all_occ) & to_bit) != 0,
                    KING => (tbl.king[from] & to_bit) != 0,
                    _ => false,
                }
            }
            _ => false,
        }
    }

    #[inline(always)]
    pub fn king_sq(&self, color: usize) -> usize {
        self.pieces[make_piece(color, KING) as usize].trailing_zeros() as usize
    }

    #[inline(always)]
    pub fn is_square_attacked(&self, sq: usize, by_color: usize) -> bool {
        if sq >= 64 {
            return false;
        }
        let tbl = tables();
        let base = by_color * 6;
        // Pawns of `by_color` attacking `sq` sit on the opposite color's pawn-attack mask from `sq`
        if (tbl.pawn[by_color ^ 1][sq] & self.pieces[base + PAWN]) != 0 {
            return true;
        }
        if (tbl.knight[sq] & self.pieces[base + KNIGHT]) != 0 {
            return true;
        }
        if (tbl.king[sq] & self.pieces[base + KING]) != 0 {
            return true;
        }
        let occ = self.occ[2];
        let diag = self.pieces[base + BISHOP] | self.pieces[base + QUEEN];
        if (tbl.bishop_attacks(sq, occ) & diag) != 0 {
            return true;
        }
        let orth = self.pieces[base + ROOK] | self.pieces[base + QUEEN];
        if (tbl.rook_attacks(sq, occ) & orth) != 0 {
            return true;
        }
        false
    }

    #[inline(always)]
    pub fn in_check(&self, color: usize) -> bool {
        self.is_square_attacked(self.king_sq(color), color ^ 1)
    }

    #[inline(always)]
    pub fn has_non_pawn_material(&self, color: usize) -> bool {
        let b = color * 6;
        (self.pieces[b + KNIGHT]
            | self.pieces[b + BISHOP]
            | self.pieces[b + ROOK]
            | self.pieces[b + QUEEN])
            != 0
    }

    /// Makes a pseudo-legal move and returns `true` if legal (mover's king not left in check).
    /// If illegal, automatically unmakes the move before returning `false`.
    pub fn make_move(&mut self, mv: Move) -> bool {
        let z = zobrist();
        let us = self.side;
        let them = us ^ 1;
        let from = mv.from_sq();
        let to = mv.to_sq();
        let flags = mv.flags();
        let piece = self.mailbox[from];

        let captured = if flags == FLAG_EP_CAPTURE {
            make_piece(them, PAWN)
        } else {
            self.mailbox[to]
        };

        self.history.push(UndoState {
            captured,
            castling: self.castling,
            ep_sq: self.ep_sq,
            halfmove: self.halfmove,
            hash: self.hash,
            pawn_hash: self.pawn_hash,
            non_pawn_hash: self.non_pawn_hash,
        });

        let mut h = self.hash;
        let mut ph = self.pawn_hash;
        let mut nh = self.non_pawn_hash;
        if let Some(ep) = self.ep_sq {
            h ^= z.ep_file[(ep as usize) & 7];
        }
        h ^= z.castling[self.castling as usize];

        self.ep_sq = None;
        let is_pawn_move = piece_type(piece) == PAWN;
        self.halfmove = if is_pawn_move || captured != EMPTY {
            0
        } else {
            self.halfmove + 1
        };

        // Handle capture
        if flags == FLAG_EP_CAPTURE {
            let cap_sq = if us == WHITE { to - 8 } else { to + 8 };
            self.remove_piece(captured, cap_sq);
            h ^= z.pieces[captured as usize][cap_sq];
            ph ^= z.pieces[captured as usize][cap_sq];
        } else if captured != EMPTY {
            self.remove_piece(captured, to);
            h ^= z.pieces[captured as usize][to];
            if piece_type(captured) == PAWN {
                ph ^= z.pieces[captured as usize][to];
            } else {
                nh[them] ^= z.pieces[captured as usize][to];
            }
        }

        // Move primary piece (or replace with promoted piece)
        if let Some(promo_pt) = mv.promo_piece_type() {
            let promo_piece = make_piece(us, promo_pt);
            self.remove_piece(piece, from);
            self.put_piece(promo_piece, to);
            h ^= z.pieces[piece as usize][from];
            h ^= z.pieces[promo_piece as usize][to];
            ph ^= z.pieces[piece as usize][from];
            nh[us] ^= z.pieces[promo_piece as usize][to];
        } else {
            self.move_piece(piece, from, to);
            h ^= z.pieces[piece as usize][from];
            h ^= z.pieces[piece as usize][to];
            if is_pawn_move {
                ph ^= z.pieces[piece as usize][from];
                ph ^= z.pieces[piece as usize][to];
            } else {
                nh[us] ^= z.pieces[piece as usize][from];
                nh[us] ^= z.pieces[piece as usize][to];
            }
        }

        // Handle double pawn push ep square & castling rook hop
        match flags {
            FLAG_DOUBLE_PUSH => {
                let ep = if us == WHITE { from + 8 } else { from - 8 };
                self.ep_sq = Some(ep as u8);
                h ^= z.ep_file[ep & 7];
            }
            FLAG_KING_CASTLE => {
                let rook = make_piece(us, ROOK);
                let (r_from, r_to) = if us == WHITE { (7, 5) } else { (63, 61) };
                self.move_piece(rook, r_from, r_to);
                h ^= z.pieces[rook as usize][r_from];
                h ^= z.pieces[rook as usize][r_to];
                nh[us] ^= z.pieces[rook as usize][r_from];
                nh[us] ^= z.pieces[rook as usize][r_to];
            }
            FLAG_QUEEN_CASTLE => {
                let rook = make_piece(us, ROOK);
                let (r_from, r_to) = if us == WHITE { (0, 3) } else { (56, 59) };
                self.move_piece(rook, r_from, r_to);
                h ^= z.pieces[rook as usize][r_from];
                h ^= z.pieces[rook as usize][r_to];
                nh[us] ^= z.pieces[rook as usize][r_from];
                nh[us] ^= z.pieces[rook as usize][r_to];
            }
            _ => {}
        }

        self.castling &= CASTLE_MASK[from] & CASTLE_MASK[to];
        h ^= z.castling[self.castling as usize];

        if us == BLACK {
            self.fullmove += 1;
        }
        self.side = them;
        h ^= z.side;
        self.hash = h;
        self.pawn_hash = ph;
        self.non_pawn_hash = nh;

        if self.in_check(us) {
            self.unmake_move(mv);
            false
        } else {
            true
        }
    }

    pub fn unmake_move(&mut self, mv: Move) {
        let undo = self.history.pop().expect("undo history underflow");
        let them = self.side;
        let us = them ^ 1;
        let from = mv.from_sq();
        let to = mv.to_sq();
        let flags = mv.flags();

        self.side = us;
        if us == BLACK {
            self.fullmove -= 1;
        }
        self.castling = undo.castling;
        self.ep_sq = undo.ep_sq;
        self.halfmove = undo.halfmove;
        self.hash = undo.hash;
        self.pawn_hash = undo.pawn_hash;
        self.non_pawn_hash = undo.non_pawn_hash;

        if let Some(promo_pt) = mv.promo_piece_type() {
            let promo_piece = make_piece(us, promo_pt);
            let pawn = make_piece(us, PAWN);
            self.remove_piece(promo_piece, to);
            self.put_piece(pawn, from);
        } else {
            let piece = self.mailbox[to];
            self.move_piece(piece, to, from);
        }

        if flags == FLAG_EP_CAPTURE {
            let cap_sq = if us == WHITE { to - 8 } else { to + 8 };
            self.put_piece(undo.captured, cap_sq);
        } else if undo.captured != EMPTY {
            self.put_piece(undo.captured, to);
        }

        match flags {
            FLAG_KING_CASTLE => {
                let rook = make_piece(us, ROOK);
                let (r_from, r_to) = if us == WHITE { (7, 5) } else { (63, 61) };
                self.move_piece(rook, r_to, r_from);
            }
            FLAG_QUEEN_CASTLE => {
                let rook = make_piece(us, ROOK);
                let (r_from, r_to) = if us == WHITE { (0, 3) } else { (56, 59) };
                self.move_piece(rook, r_to, r_from);
            }
            _ => {}
        }
    }

    pub fn make_null_move(&mut self) {
        let z = zobrist();
        self.history.push(UndoState {
            captured: EMPTY,
            castling: self.castling,
            ep_sq: self.ep_sq,
            halfmove: self.halfmove,
            hash: self.hash,
            pawn_hash: self.pawn_hash,
            non_pawn_hash: self.non_pawn_hash,
        });
        let mut h = self.hash;
        if let Some(ep) = self.ep_sq {
            h ^= z.ep_file[(ep as usize) & 7];
        }
        self.ep_sq = None;
        self.halfmove += 1;
        self.side ^= 1;
        h ^= z.side;
        self.hash = h;
    }

    pub fn unmake_null_move(&mut self) {
        let undo = self.history.pop().expect("null undo underflow");
        self.side ^= 1;
        self.castling = undo.castling;
        self.ep_sq = undo.ep_sq;
        self.halfmove = undo.halfmove;
        self.hash = undo.hash;
        self.pawn_hash = undo.pawn_hash;
        self.non_pawn_hash = undo.non_pawn_hash;
    }

    /// Detects 50-move rule draw, repetition draw, or insufficient mating material.
    pub fn is_draw(&self) -> bool {
        if self.halfmove >= 100 {
            return true;
        }
        // Repetition check across reversible history (step by 2 plies)
        let len = self.history.len();
        let max_back = (self.halfmove as usize).min(len);
        let mut back = 2usize;
        while back <= max_back {
            if self.history[len - back].hash == self.hash {
                return true;
            }
            back += 2;
        }
        self.is_insufficient_material()
    }

    #[inline]
    pub fn is_insufficient_material(&self) -> bool {
        if (self.pieces[WP as usize]
            | self.pieces[BP as usize]
            | self.pieces[WR as usize]
            | self.pieces[BR as usize]
            | self.pieces[WQ as usize]
            | self.pieces[BQ as usize])
            != 0
        {
            return false;
        }
        let wn = self.pieces[WN as usize].count_ones();
        let wb = self.pieces[WB as usize].count_ones();
        let bn = self.pieces[BN as usize].count_ones();
        let bb = self.pieces[BB as usize].count_ones();
        let total_minors = wn + wb + bn + bb;
        if total_minors <= 1 {
            return true;
        }
        // K+B vs K+B on same square color
        if total_minors == 2 && wb == 1 && bb == 1 {
            let w_sq = self.pieces[WB as usize].trailing_zeros() as usize;
            let b_sq = self.pieces[BB as usize].trailing_zeros() as usize;
            let w_col = (sq_rank(w_sq) + sq_file(w_sq)) & 1;
            let b_col = (sq_rank(b_sq) + sq_file(b_sq)) & 1;
            return w_col == b_col;
        }
        false
    }

    /// Static Exchange Evaluation (SEE): estimates centipawn material gain/loss of a capture sequence on `mv.to_sq()`.
    pub fn see(&self, mv: Move) -> i32 {
        const SEE_VAL: [i32; 6] = [100, 320, 330, 500, 900, 20_000];
        let from = mv.from_sq();
        let to = mv.to_sq();
        let attacker = self.mailbox[from];
        if attacker == EMPTY {
            return 0;
        }

        let mut gain = [0i32; 32];
        let mut d = 0usize;

        let target_val = if mv.is_en_passant() {
            SEE_VAL[PAWN]
        } else if self.mailbox[to] != EMPTY {
            SEE_VAL[piece_type(self.mailbox[to])]
        } else {
            0
        };
        let mut next_victim = if let Some(pt) = mv.promo_piece_type() {
            gain[0] = target_val + SEE_VAL[pt] - SEE_VAL[PAWN];
            pt
        } else {
            gain[0] = target_val;
            piece_type(attacker)
        };

        let mut occ = self.occ[2] ^ (1u64 << from);
        if mv.is_en_passant() {
            let ep_cap = if self.side == WHITE { to - 8 } else { to + 8 };
            occ ^= 1u64 << ep_cap;
        }
        let tbl = tables();
        let diag_sliders = self.pieces[WB as usize]
            | self.pieces[WQ as usize]
            | self.pieces[BB as usize]
            | self.pieces[BQ as usize];
        let orth_sliders = self.pieces[WR as usize]
            | self.pieces[WQ as usize]
            | self.pieces[BR as usize]
            | self.pieces[BQ as usize];

        let mut attackers = self.attackers_to(to, occ) & occ;
        let mut stm = self.side ^ 1;

        loop {
            let side_attackers = attackers & self.occ[stm];
            if side_attackers == 0 {
                break;
            }
            d += 1;
            if d >= 32 {
                break;
            }
            gain[d] = SEE_VAL[next_victim] - gain[d - 1];
            if (-gain[d - 1]).max(gain[d]) < 0 {
                break;
            }

            // Pick least valuable attacker for `stm`
            let base = stm * 6;
            let mut chosen_pt = KING;
            let mut chosen_sq = 0usize;
            for pt in 0..6 {
                let mut bb = side_attackers & self.pieces[base + pt];
                if bb != 0 {
                    chosen_pt = pt;
                    chosen_sq = pop_lsb(&mut bb);
                    break;
                }
            }
            next_victim = chosen_pt;
            occ ^= 1u64 << chosen_sq;
            // Reveal X-ray sliders behind the removed piece
            if matches!(chosen_pt, PAWN | BISHOP | QUEEN) {
                attackers |= tbl.bishop_attacks(to, occ) & diag_sliders;
            }
            if matches!(chosen_pt, ROOK | QUEEN) {
                attackers |= tbl.rook_attacks(to, occ) & orth_sliders;
            }
            attackers &= occ;
            stm ^= 1;
        }

        while d > 0 {
            d -= 1;
            gain[d] = -(-gain[d]).max(gain[d + 1]);
        }
        gain[0]
    }

    #[inline]
    fn attackers_to(&self, sq: usize, occ: u64) -> u64 {
        let tbl = tables();
        let mut att = 0u64;
        att |= tbl.pawn[BLACK][sq] & self.pieces[WP as usize];
        att |= tbl.pawn[WHITE][sq] & self.pieces[BP as usize];
        att |= tbl.knight[sq] & (self.pieces[WN as usize] | self.pieces[BN as usize]);
        att |= tbl.king[sq] & (self.pieces[WK as usize] | self.pieces[BK as usize]);
        att |= tbl.bishop_attacks(sq, occ)
            & (self.pieces[WB as usize]
                | self.pieces[WQ as usize]
                | self.pieces[BB as usize]
                | self.pieces[BQ as usize]);
        att |= tbl.rook_attacks(sq, occ)
            & (self.pieces[WR as usize]
                | self.pieces[WQ as usize]
                | self.pieces[BR as usize]
                | self.pieces[BQ as usize]);
        att
    }
}
