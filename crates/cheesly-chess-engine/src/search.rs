use crate::bitboard::{FILE_A, FILE_H};
use crate::eval::{evaluate_with_cache, score_to_wdl, PawnTable};
use crate::movegen::{generate_moves, generate_quiet_moves};
use crate::position::Position;
use crate::tt::{TranspositionTable, TT_EXACT, TT_LOWER, TT_NO_EVAL, TT_UPPER};
use crate::types::*;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

const MVV_LVA_VICTIM: [i32; 6] = [100, 320, 330, 500, 900, 10_000];
const MVV_LVA_ATTACKER: [i32; 6] = [10, 30, 32, 50, 90, 100];
const CORR_HIST_SIZE: usize = 16_384;
const CORR_HIST_MASK: usize = CORR_HIST_SIZE - 1;
const CONT_HIST_LEN: usize = 12 * 64 * 12 * 64;
const CONT_HIST_MAX: i32 = 16_384;
const CAP_HIST_MAX: i32 = 16_384;

#[derive(Clone, Debug)]
pub struct SearchLimits {
    pub max_depth: u8,
    pub max_time: Option<Duration>,
    pub max_nodes: Option<u64>,
    pub multipv: usize,
    pub threads: usize,
    pub show_wdl: bool,
}

impl Default for SearchLimits {
    fn default() -> Self {
        Self {
            max_depth: 64,
            max_time: Some(Duration::from_millis(2500)),
            max_nodes: None,
            multipv: 1,
            threads: 1,
            show_wdl: true,
        }
    }
}

#[derive(Clone, Debug)]
pub struct PvLine {
    pub multipv: usize,
    pub depth: u8,
    pub seldepth: u8,
    pub score: i32,
    pub pv: Vec<Move>,
}

#[derive(Clone, Debug)]
pub struct SearchResult {
    pub best_move: Move,
    pub ponder: Option<Move>,
    pub lines: Vec<PvLine>,
    pub total_nodes: u64,
    pub elapsed_ms: u64,
}

#[derive(Copy, Clone, PartialEq, Eq)]
enum PickStage {
    TtMove,
    GenCaptures,
    GoodCaptures,
    Killer0,
    Killer1,
    Countermove,
    GenQuiets,
    Quiets,
    BadCaptures,
    Done,
}

/// Lightweight 56-byte staged move picker (`MovePicker`):
/// Zero stack `MoveList` zeroing! Uses pre-allocated per-ply scratch buffers in `SearchWorker`
/// so TT-move cutoffs pay ZERO move generation AND ZERO stack memset overhead.
struct MovePicker {
    stage: PickStage,
    slot: usize,
    tt_move: Move,
    k0: Move,
    k1: Move,
    cm: Move,
    enemy_pawn_att: u64,
    cap_idx: usize,
    bad_cap_len: usize,
    bad_cap_idx: usize,
    quiet_idx: usize,
}

impl MovePicker {
    #[inline(always)]
    fn new(slot: usize, tt_move: Move, k0: Move, k1: Move, cm: Move, enemy_pawn_att: u64) -> Self {
        let stage = if !tt_move.is_none() {
            PickStage::TtMove
        } else {
            PickStage::GenCaptures
        };
        Self {
            stage,
            slot,
            tt_move,
            k0,
            k1,
            cm,
            enemy_pawn_att,
            cap_idx: 0,
            bad_cap_len: 0,
            bad_cap_idx: 0,
            quiet_idx: 0,
        }
    }

    #[inline(always)]
    fn next(
        &mut self,
        pos: &Position,
        worker: &mut SearchWorker,
        ply: usize,
    ) -> Option<(Move, i32)> {
        let slot = self.slot;
        loop {
            match self.stage {
                PickStage::TtMove => {
                    self.stage = PickStage::GenCaptures;
                    if pos.is_pseudo_legal(self.tt_move) {
                        let see = if self.tt_move.is_capture() && !self.tt_move.is_promotion() {
                            pos.see(self.tt_move)
                        } else {
                            0
                        };
                        return Some((self.tt_move, see));
                    }
                }
                PickStage::GenCaptures => {
                    {
                        let caps = &mut worker.cap_bufs[slot];
                        generate_moves(pos, caps, true);
                        for i in 0..caps.len {
                            let mv = caps.moves[i];
                            if mv == self.tt_move {
                                caps.scores[i] = i32::MIN;
                                continue;
                            }
                            if mv.is_capture() {
                                let victim = if mv.is_en_passant() {
                                    PAWN
                                } else {
                                    piece_type(pos.mailbox[mv.to_sq()])
                                };
                                let moved_pc = pos.mailbox[mv.from_sq()];
                                let attacker = piece_type(moved_pc);
                                let mvv_lva =
                                    MVV_LVA_VICTIM[victim] * 10 - MVV_LVA_ATTACKER[attacker];
                                let ch = if moved_pc < 12 && victim < 6 {
                                    worker.cap_hist[moved_pc as usize][mv.to_sq()][victim] as i32
                                } else {
                                    0
                                };
                                caps.scores[i] = 1_000_000 + mvv_lva + ch / 4;
                            } else {
                                caps.scores[i] = 950_000;
                            }
                        }
                    }
                    self.cap_idx = 0;
                    self.bad_cap_len = 0;
                    self.stage = PickStage::GoodCaptures;
                }
                PickStage::GoodCaptures => {
                    while self.cap_idx < worker.cap_bufs[slot].len {
                        let mv = worker.cap_bufs[slot].pick_best(self.cap_idx);
                        self.cap_idx += 1;
                        if mv == self.tt_move {
                            continue;
                        }
                        if mv.is_capture() && !mv.is_promotion() {
                            let see = pos.see(mv);
                            if see < 0 {
                                if self.bad_cap_len < 64 {
                                    worker.bad_cap_bufs[slot][self.bad_cap_len] = (mv, see);
                                    self.bad_cap_len += 1;
                                }
                                continue;
                            }
                            return Some((mv, see));
                        }
                        return Some((mv, 0));
                    }
                    self.stage = PickStage::Killer0;
                }
                PickStage::Killer0 => {
                    self.stage = PickStage::Killer1;
                    let mv = self.k0;
                    if !mv.is_none()
                        && mv != self.tt_move
                        && !mv.is_capture()
                        && !mv.is_promotion()
                        && pos.is_pseudo_legal(mv)
                    {
                        return Some((mv, 0));
                    }
                }
                PickStage::Killer1 => {
                    self.stage = PickStage::Countermove;
                    let mv = self.k1;
                    if !mv.is_none()
                        && mv != self.tt_move
                        && mv != self.k0
                        && !mv.is_capture()
                        && !mv.is_promotion()
                        && pos.is_pseudo_legal(mv)
                    {
                        return Some((mv, 0));
                    }
                }
                PickStage::Countermove => {
                    self.stage = PickStage::GenQuiets;
                    let mv = self.cm;
                    if !mv.is_none()
                        && mv != self.tt_move
                        && mv != self.k0
                        && mv != self.k1
                        && !mv.is_capture()
                        && !mv.is_promotion()
                        && pos.is_pseudo_legal(mv)
                    {
                        return Some((mv, 0));
                    }
                }
                PickStage::GenQuiets => {
                    generate_quiet_moves(pos, &mut worker.quiet_bufs[slot]);
                    let qlen = worker.quiet_bufs[slot].len;
                    let pawn_att = self.enemy_pawn_att;
                    for i in 0..qlen {
                        let mv = worker.quiet_bufs[slot].moves[i];
                        if mv == self.tt_move || mv == self.k0 || mv == self.k1 || mv == self.cm {
                            worker.quiet_bufs[slot].scores[i] = i32::MIN;
                            continue;
                        }
                        if mv.is_promotion() {
                            worker.quiet_bufs[slot].scores[i] = 400_000;
                            continue;
                        }
                        let moved_pc = pos.mailbox[mv.from_sq()];
                        let mut sc = worker.quiet_history_score(pos.side, mv, moved_pc, ply);
                        if piece_type(moved_pc) != PAWN {
                            let from_hit = (pawn_att & (1u64 << mv.from_sq())) != 0;
                            let to_hit = (pawn_att & (1u64 << mv.to_sq())) != 0;
                            if from_hit && !to_hit {
                                sc += 14_000;
                            } else if !from_hit && to_hit {
                                sc -= 9_000;
                            }
                        }
                        worker.quiet_bufs[slot].scores[i] = sc;
                    }
                    self.quiet_idx = 0;
                    self.stage = PickStage::Quiets;
                }
                PickStage::Quiets => {
                    while self.quiet_idx < worker.quiet_bufs[slot].len {
                        let mv = worker.quiet_bufs[slot].pick_best(self.quiet_idx);
                        self.quiet_idx += 1;
                        if mv == self.tt_move || mv == self.k0 || mv == self.k1 || mv == self.cm {
                            continue;
                        }
                        return Some((mv, 0));
                    }
                    self.bad_cap_idx = 0;
                    self.stage = PickStage::BadCaptures;
                }
                PickStage::BadCaptures => {
                    if self.bad_cap_idx < self.bad_cap_len {
                        let idx = self.bad_cap_idx;
                        self.bad_cap_idx += 1;
                        return Some(worker.bad_cap_bufs[slot][idx]);
                    }
                    self.stage = PickStage::Done;
                    return None;
                }
                PickStage::Done => return None,
            }
        }
    }
}

const SCRATCH_SLOTS: usize = MAX_PLY * 2;

struct SearchWorker {
    tt: Arc<TranspositionTable>,
    stop: Arc<AtomicBool>,
    shared_nodes: Arc<AtomicU64>,
    local_nodes: u64,
    seldepth: usize,
    start_time: Instant,
    max_time: Option<Duration>,
    max_nodes: Option<u64>,
    is_main: bool,
    allow_time_abort: bool,
    aborted: bool,
    pawn_table: PawnTable,
    /// Pre-allocated per-ply scratch buffers (zero stack MoveList zeroing on every node!)
    cap_bufs: Vec<MoveList>,
    quiet_bufs: Vec<MoveList>,
    bad_cap_bufs: Vec<[(Move, i32); 64]>,
    quiets_tried_bufs: Vec<[(Move, u8); 64]>,
    caps_tried_bufs: Vec<[(Move, u8, usize); 32]>,
    killers: [[Move; 2]; MAX_PLY],
    history: [[[i32; 64]; 64]; 2],
    /// 1-ply Countermove Continuation History: [prev_piece][prev_to][cur_piece][cur_to]
    cont_hist_1: Vec<i16>,
    /// 2-ply Follow-Up Continuation History: [prev2_piece][prev2_to][cur_piece][cur_to]
    cont_hist_2: Vec<i16>,
    /// Capture History: [moved_piece][to_sq][captured_piece_type]
    cap_hist: [[[i16; 6]; 64]; 12],
    /// Pawn-Structure Evaluation Correction History: [side][pawn_hash & mask]
    corr_hist: Vec<i32>,
    /// Non-Pawn Material/Skeleton Correction History: [side][piece_color][non_pawn_hash & mask]
    non_pawn_corr: Vec<i32>,
    countermoves: [[Move; 64]; 64],
    eval_stack: [i32; MAX_PLY],
    /// Stack of (moved_piece 0..12 or EMPTY, to_sq 0..64) along the search path
    move_stack: [(u8, u8); MAX_PLY],
    double_ext_stack: [u8; MAX_PLY],
    pv_table: [[Move; MAX_PLY]; MAX_PLY],
    pv_len: [usize; MAX_PLY],
    lmr_table: [[u8; 64]; 64],
}

impl SearchWorker {
    fn new(
        tt: Arc<TranspositionTable>,
        stop: Arc<AtomicBool>,
        shared_nodes: Arc<AtomicU64>,
        start_time: Instant,
        max_time: Option<Duration>,
        max_nodes: Option<u64>,
        is_main: bool,
    ) -> Self {
        let mut lmr_table = [[0u8; 64]; 64];
        for (d, row) in lmr_table.iter_mut().enumerate().skip(1) {
            for (m, cell) in row.iter_mut().enumerate().skip(1) {
                let r = (0.74 + (d as f64).ln() * (m as f64).ln() / 2.30).floor() as i32;
                *cell = r.clamp(0, 6) as u8;
            }
        }

        Self {
            tt,
            stop,
            shared_nodes,
            local_nodes: 0,
            seldepth: 0,
            start_time,
            max_time,
            max_nodes,
            is_main,
            allow_time_abort: false,
            aborted: false,
            pawn_table: PawnTable::new(),
            cap_bufs: vec![MoveList::new(); SCRATCH_SLOTS],
            quiet_bufs: vec![MoveList::new(); SCRATCH_SLOTS],
            bad_cap_bufs: vec![[(Move::NONE, 0); 64]; SCRATCH_SLOTS],
            quiets_tried_bufs: vec![[(Move::NONE, EMPTY); 64]; SCRATCH_SLOTS],
            caps_tried_bufs: vec![[(Move::NONE, EMPTY, 0); 32]; SCRATCH_SLOTS],
            killers: [[Move::NONE; 2]; MAX_PLY],
            history: [[[0; 64]; 64]; 2],
            cont_hist_1: vec![0i16; CONT_HIST_LEN],
            cont_hist_2: vec![0i16; CONT_HIST_LEN],
            cap_hist: [[[0i16; 6]; 64]; 12],
            corr_hist: vec![0i32; 2 * CORR_HIST_SIZE],
            non_pawn_corr: vec![0i32; 4 * CORR_HIST_SIZE],
            countermoves: [[Move::NONE; 64]; 64],
            eval_stack: [-INF_SCORE; MAX_PLY],
            move_stack: [(EMPTY, 0); MAX_PLY],
            double_ext_stack: [0; MAX_PLY],
            pv_table: [[Move::NONE; MAX_PLY]; MAX_PLY],
            pv_len: [0; MAX_PLY],
            lmr_table,
        }
    }

    #[inline(always)]
    fn cont_index(prev_pc: u8, prev_to: u8, cur_pc: u8, cur_to: usize) -> usize {
        (((prev_pc as usize * 64 + prev_to as usize) * 12 + cur_pc as usize) * 64) + cur_to
    }

    #[inline(always)]
    fn quiet_history_score(&self, side: usize, mv: Move, moved_pc: u8, ply: usize) -> i32 {
        let mut score = self.history[side][mv.from_sq()][mv.to_sq()];
        if moved_pc < 12 {
            let to = mv.to_sq();
            if ply >= 1 {
                let (p1, t1) = self.move_stack[ply - 1];
                if p1 < 12 {
                    score += self.cont_hist_1[Self::cont_index(p1, t1, moved_pc, to)] as i32 * 2;
                }
            }
            if ply >= 2 {
                let (p2, t2) = self.move_stack[ply - 2];
                if p2 < 12 {
                    score += self.cont_hist_2[Self::cont_index(p2, t2, moved_pc, to)] as i32;
                }
            }
        }
        score
    }

    #[inline(always)]
    fn update_cont_slot(slot: &mut i16, delta: i32) {
        let cur = *slot as i32;
        let next = cur + delta - (cur * delta.abs()) / CONT_HIST_MAX;
        *slot = next.clamp(-CONT_HIST_MAX, CONT_HIST_MAX) as i16;
    }

    #[inline(always)]
    fn update_cap_slot(slot: &mut i16, delta: i32) {
        let cur = *slot as i32;
        let next = cur + delta - (cur * delta.abs()) / CAP_HIST_MAX;
        *slot = next.clamp(-CAP_HIST_MAX, CAP_HIST_MAX) as i16;
    }

    #[inline(always)]
    fn correct_eval(&self, pos: &Position, raw_eval: i32) -> i32 {
        let s = pos.side;
        let p_idx = s * CORR_HIST_SIZE + ((pos.pawn_hash as usize) & CORR_HIST_MASK);
        let w_idx =
            (s * 2) * CORR_HIST_SIZE + ((pos.non_pawn_hash[WHITE] as usize) & CORR_HIST_MASK);
        let b_idx =
            (s * 2 + 1) * CORR_HIST_SIZE + ((pos.non_pawn_hash[BLACK] as usize) & CORR_HIST_MASK);
        let combined = self.corr_hist[p_idx]
            + (self.non_pawn_corr[w_idx] * 2) / 3
            + (self.non_pawn_corr[b_idx] * 2) / 3;
        let corr = (combined / 256).clamp(-240, 240);
        (raw_eval + corr).clamp(-MATE_THRESHOLD + 1, MATE_THRESHOLD - 1)
    }

    #[inline(always)]
    fn update_corr_slot(slot: &mut i32, scaled: i32, weight: i32) {
        let cur = *slot;
        let next = (cur * (256 - weight) + scaled * weight) / 256;
        *slot = next.clamp(-48_000, 48_000);
    }

    #[inline(always)]
    fn update_corr_hist(&mut self, pos: &Position, diff: i32, depth: u8) {
        let s = pos.side;
        let weight = ((depth as i32) * (depth as i32)).min(144);
        let scaled = diff.clamp(-400, 400) * 256;

        let p_idx = s * CORR_HIST_SIZE + ((pos.pawn_hash as usize) & CORR_HIST_MASK);
        Self::update_corr_slot(&mut self.corr_hist[p_idx], scaled, weight);

        let np_weight = (weight * 2) / 3;
        let w_idx =
            (s * 2) * CORR_HIST_SIZE + ((pos.non_pawn_hash[WHITE] as usize) & CORR_HIST_MASK);
        let b_idx =
            (s * 2 + 1) * CORR_HIST_SIZE + ((pos.non_pawn_hash[BLACK] as usize) & CORR_HIST_MASK);
        Self::update_corr_slot(&mut self.non_pawn_corr[w_idx], scaled, np_weight);
        Self::update_corr_slot(&mut self.non_pawn_corr[b_idx], scaled, np_weight);
    }

    #[inline(always)]
    fn enemy_pawn_attacks(pos: &Position) -> u64 {
        if pos.side == WHITE {
            let bp = pos.pieces[BP as usize];
            ((bp & !FILE_A) >> 9) | ((bp & !FILE_H) >> 7)
        } else {
            let wp = pos.pieces[WP as usize];
            ((wp & !FILE_A) << 7) | ((wp & !FILE_H) << 9)
        }
    }

    #[inline(always)]
    fn flush_nodes(&mut self) {
        if self.local_nodes > 0 {
            self.shared_nodes
                .fetch_add(self.local_nodes, Ordering::Relaxed);
            self.local_nodes = 0;
        }
    }

    #[inline(always)]
    fn check_limits(&mut self) -> bool {
        if self.aborted {
            return true;
        }
        self.local_nodes += 1;
        if (self.local_nodes & 2047) == 0 {
            let total = self
                .shared_nodes
                .fetch_add(self.local_nodes, Ordering::Relaxed)
                + self.local_nodes;
            self.local_nodes = 0;
            if self.stop.load(Ordering::Relaxed) {
                self.aborted = true;
                return true;
            }
            if self.is_main && self.allow_time_abort {
                if let Some(limit) = self.max_time {
                    if self.start_time.elapsed() >= limit {
                        self.stop.store(true, Ordering::Relaxed);
                        self.aborted = true;
                        return true;
                    }
                }
                if let Some(max_n) = self.max_nodes {
                    if total >= max_n {
                        self.stop.store(true, Ordering::Relaxed);
                        self.aborted = true;
                        return true;
                    }
                }
            }
        }
        false
    }

    #[allow(clippy::too_many_arguments)]
    fn update_quiet_heuristics(
        &mut self,
        side: usize,
        mv: Move,
        moved_pc: u8,
        ply: usize,
        prev_move: Move,
        depth: u8,
        slot: usize,
        quiets_len: usize,
    ) {
        if self.killers[ply][0] != mv {
            self.killers[ply][1] = self.killers[ply][0];
            self.killers[ply][0] = mv;
        }
        if !prev_move.is_none() {
            self.countermoves[prev_move.from_sq()][prev_move.to_sq()] = mv;
        }
        let bonus = ((depth as i32) * (depth as i32)).min(400);
        let cont_bonus = (bonus * 16).min(3000);
        let h = &mut self.history[side][mv.from_sq()][mv.to_sq()];
        *h = (*h + bonus * 32 - (*h * bonus) / 512).clamp(-400_000, 400_000);
        let p1_opt = if ply >= 1 && self.move_stack[ply - 1].0 < 12 {
            Some(self.move_stack[ply - 1])
        } else {
            None
        };
        let p2_opt = if ply >= 2 && self.move_stack[ply - 2].0 < 12 {
            Some(self.move_stack[ply - 2])
        } else {
            None
        };
        if moved_pc < 12 {
            let to = mv.to_sq();
            if let Some((p1, t1)) = p1_opt {
                let idx = Self::cont_index(p1, t1, moved_pc, to);
                Self::update_cont_slot(&mut self.cont_hist_1[idx], cont_bonus);
            }
            if let Some((p2, t2)) = p2_opt {
                let idx = Self::cont_index(p2, t2, moved_pc, to);
                Self::update_cont_slot(&mut self.cont_hist_2[idx], cont_bonus);
            }
        }
        for i in 0..quiets_len {
            let (qm, qpc) = self.quiets_tried_bufs[slot][i];
            if qm != mv {
                let qh = &mut self.history[side][qm.from_sq()][qm.to_sq()];
                *qh = (*qh - bonus * 24 - (*qh * bonus) / 512).clamp(-400_000, 400_000);
                if qpc < 12 {
                    let qto = qm.to_sq();
                    if let Some((p1, t1)) = p1_opt {
                        let idx = Self::cont_index(p1, t1, qpc, qto);
                        Self::update_cont_slot(&mut self.cont_hist_1[idx], -cont_bonus);
                    }
                    if let Some((p2, t2)) = p2_opt {
                        let idx = Self::cont_index(p2, t2, qpc, qto);
                        Self::update_cont_slot(&mut self.cont_hist_2[idx], -cont_bonus);
                    }
                }
            }
        }
    }

    fn update_capture_heuristics(
        &mut self,
        mv: Move,
        moved_pc: u8,
        victim_pt: usize,
        depth: u8,
        slot: usize,
        captures_len: usize,
    ) {
        let bonus = ((depth as i32) * (depth as i32) * 16).min(3000);
        if moved_pc < 12 && victim_pt < 6 {
            Self::update_cap_slot(
                &mut self.cap_hist[moved_pc as usize][mv.to_sq()][victim_pt],
                bonus,
            );
        }
        for i in 0..captures_len {
            let (cm, cpc, cvic) = self.caps_tried_bufs[slot][i];
            if cm != mv && cpc < 12 && cvic < 6 {
                Self::update_cap_slot(&mut self.cap_hist[cpc as usize][cm.to_sq()][cvic], -bonus);
            }
        }
    }

    fn update_pv(&mut self, ply: usize, mv: Move) {
        self.pv_table[ply][0] = mv;
        let child_len = if ply + 1 < MAX_PLY {
            self.pv_len[ply + 1].min(MAX_PLY - 1)
        } else {
            0
        };
        for i in 0..child_len {
            self.pv_table[ply][i + 1] = self.pv_table[ply + 1][i];
        }
        self.pv_len[ply] = child_len + 1;
    }

    /// Quiescence Search with 4-way TT probing/storing, safe per-move delta pruning,
    /// MVV-LVA + Capture History + SEE capture filtering, and full check evasions.
    fn qsearch(&mut self, pos: &mut Position, mut alpha: i32, beta: i32, ply: usize) -> i32 {
        if self.check_limits() {
            return 0;
        }
        if ply > self.seldepth {
            self.seldepth = ply;
        }
        if pos.is_draw() {
            return 0;
        }
        if ply >= MAX_PLY - 1 {
            let raw = evaluate_with_cache(pos, &mut self.pawn_table);
            return self.correct_eval(pos, raw);
        }

        let is_pv = beta - alpha > 1;
        let orig_alpha = alpha;

        let mut tt_move = Move::NONE;
        let mut tt_static_eval = TT_NO_EVAL;
        let mut tt_pv = is_pv;
        if let Some(entry) = self.tt.probe(pos.hash, ply) {
            tt_move = entry.best_move;
            tt_static_eval = entry.static_eval;
            tt_pv = is_pv || entry.was_pv;
            if !is_pv {
                match entry.flag {
                    TT_EXACT => return entry.score,
                    TT_LOWER if entry.score >= beta => return entry.score,
                    TT_UPPER if entry.score <= alpha => return entry.score,
                    _ => {}
                }
            }
        }

        let in_check = pos.in_check(pos.side);
        let mut best_score = -INF_SCORE;
        let mut stand_pat = -INF_SCORE;
        let mut raw_eval_i16 = TT_NO_EVAL;
        if !in_check {
            let raw = if tt_static_eval != TT_NO_EVAL {
                tt_static_eval as i32
            } else {
                evaluate_with_cache(pos, &mut self.pawn_table)
            };
            raw_eval_i16 = raw.clamp(i16::MIN as i32 + 1, i16::MAX as i32 - 1) as i16;
            stand_pat = self.correct_eval(pos, raw);
            best_score = stand_pat;
            if stand_pat >= beta {
                return stand_pat;
            }
            if stand_pat > alpha {
                alpha = stand_pat;
            }
        }

        // Use pre-allocated per-ply `cap_bufs[ply]` (zero 2KB stack memset on every qsearch leaf!)
        generate_moves(pos, &mut self.cap_bufs[ply], !in_check);
        let qlen = self.cap_bufs[ply].len;

        for i in 0..qlen {
            let mv = self.cap_bufs[ply].moves[i];
            if mv == tt_move {
                self.cap_bufs[ply].scores[i] = 2_000_000;
            } else if mv.is_capture() {
                let victim = if mv.is_en_passant() {
                    PAWN
                } else {
                    piece_type(pos.mailbox[mv.to_sq()])
                };
                let moved_pc = pos.mailbox[mv.from_sq()];
                let attacker = piece_type(moved_pc);
                let ch = if moved_pc < 12 && victim < 6 {
                    self.cap_hist[moved_pc as usize][mv.to_sq()][victim] as i32 / 8
                } else {
                    0
                };
                self.cap_bufs[ply].scores[i] =
                    1_000_000 + MVV_LVA_VICTIM[victim] * 10 - MVV_LVA_ATTACKER[attacker] + ch;
            } else if mv.promo_piece_type() == Some(QUEEN) {
                self.cap_bufs[ply].scores[i] = 900_000;
            } else {
                self.cap_bufs[ply].scores[i] = 0;
            }
        }

        let mut best_move = Move::NONE;
        let mut legal_moves = 0;

        for i in 0..qlen {
            let mv = self.cap_bufs[ply].pick_best(i);

            if !in_check && !mv.is_promotion() && mv.is_capture() {
                let victim_val = if mv.is_en_passant() {
                    MVV_LVA_VICTIM[PAWN]
                } else {
                    MVV_LVA_VICTIM[piece_type(pos.mailbox[mv.to_sq()])]
                };
                if stand_pat + victim_val + 220 < alpha {
                    continue;
                }
                if pos.see(mv) < 0 {
                    continue;
                }
            }

            if !pos.make_move(mv) {
                continue;
            }
            self.tt.prefetch(pos.hash);
            legal_moves += 1;
            let score = -self.qsearch(pos, -beta, -alpha, ply + 1);
            pos.unmake_move(mv);

            if self.aborted {
                return 0;
            }
            if score > best_score {
                best_score = score;
                best_move = mv;
                if score > alpha {
                    alpha = score;
                    if score >= beta {
                        self.tt
                            .store(pos.hash, mv, score, raw_eval_i16, 0, TT_LOWER, tt_pv, ply);
                        return score;
                    }
                }
            }
        }

        if in_check && legal_moves == 0 {
            return -MATE_SCORE + ply as i32;
        }

        let flag = if best_score > orig_alpha {
            TT_EXACT
        } else {
            TT_UPPER
        };
        self.tt.store(
            pos.hash,
            best_move,
            best_score,
            raw_eval_i16,
            0,
            flag,
            tt_pv,
            ply,
        );
        best_score
    }

    /// Principal Variation Search (PVS) — Cheesly Engine 4.0:
    /// 4-way cache-line TT with `tt_pv`, Staged `MovePicker`, Pawn + Non-Pawn Correction History,
    /// 1/2-ply Continuation & Capture History, `cut_node` tracking, ProbCut, Singular + Double +
    /// Negative Extensions, Threat-Aware LMR with Deeper Re-Search, and Zugzwang-Verified NMP.
    #[allow(clippy::too_many_arguments)]
    fn negamax(
        &mut self,
        pos: &mut Position,
        mut depth: u8,
        mut alpha: i32,
        beta: i32,
        ply: usize,
        allow_null: bool,
        cut_node: bool,
        prev_move: Move,
        excluded_move: Move,
        root_hint_move: Move,
        excluded_root_moves: &[Move],
    ) -> i32 {
        let is_root = ply == 0;
        let is_pv = beta - alpha > 1;
        let has_exclusion = !excluded_move.is_none() || !excluded_root_moves.is_empty();
        self.pv_len[ply] = 0;

        if !is_root && self.check_limits() {
            return 0;
        }
        if ply > self.seldepth {
            self.seldepth = ply;
        }

        if !is_root {
            if pos.is_draw() {
                return 0;
            }
            let mate_alpha = (-MATE_SCORE + ply as i32).max(alpha);
            let mate_beta = (MATE_SCORE - ply as i32 - 1).min(beta);
            if mate_alpha >= mate_beta {
                return mate_alpha;
            }
        }

        if ply >= MAX_PLY - 1 {
            let raw = evaluate_with_cache(pos, &mut self.pawn_table);
            return self.correct_eval(pos, raw);
        }

        if is_root {
            self.double_ext_stack[0] = 0;
        } else {
            self.double_ext_stack[ply] = self.double_ext_stack[ply - 1];
        }

        let in_check = pos.in_check(pos.side);
        if in_check && depth < 64 && ply < 22 {
            depth += 1;
        }
        if depth == 0 {
            return self.qsearch(pos, alpha, beta, ply);
        }

        // 4-way Transposition Table probe
        let mut tt_move = if is_root && !root_hint_move.is_none() {
            root_hint_move
        } else {
            Move::NONE
        };
        let mut tt_entry = None;
        let mut tt_pv = is_pv;
        if !has_exclusion {
            if let Some(entry) = self.tt.probe(pos.hash, ply) {
                if tt_move.is_none() {
                    tt_move = entry.best_move;
                }
                tt_pv = is_pv || entry.was_pv;
                tt_entry = Some(entry);
                if !is_pv && entry.depth >= depth {
                    match entry.flag {
                        TT_EXACT => return entry.score,
                        TT_LOWER if entry.score >= beta => return entry.score,
                        TT_UPPER if entry.score <= alpha => return entry.score,
                        _ => {}
                    }
                }
            }
        }

        // Internal Iterative Reductions (IIR) on PV and cut-nodes lacking a TT move
        if !is_root && !has_exclusion && tt_move.is_none() && (is_pv || cut_node) && depth >= 4 {
            depth -= 1;
        }

        let (static_eval, eval, raw_eval_i16) = if in_check {
            self.eval_stack[ply] = -INF_SCORE;
            (-INF_SCORE, -INF_SCORE, TT_NO_EVAL)
        } else {
            let raw = match tt_entry {
                Some(e) if e.static_eval != TT_NO_EVAL => e.static_eval as i32,
                _ => evaluate_with_cache(pos, &mut self.pawn_table),
            };
            let raw_i16 = raw.clamp(i16::MIN as i32 + 1, i16::MAX as i32 - 1) as i16;
            let corrected = self.correct_eval(pos, raw);
            self.eval_stack[ply] = corrected;

            let mut refined = corrected;
            if let Some(e) = tt_entry {
                if e.score.abs() < MATE_THRESHOLD
                    && (e.flag == TT_EXACT
                        || (e.flag == TT_LOWER && e.score > refined)
                        || (e.flag == TT_UPPER && e.score < refined))
                {
                    refined = e.score;
                }
            }
            (corrected, refined, raw_i16)
        };

        let improving = !in_check
            && ((ply >= 2
                && self.eval_stack[ply - 2] != -INF_SCORE
                && static_eval > self.eval_stack[ply - 2])
                || (ply >= 4
                    && self.eval_stack[ply - 2] == -INF_SCORE
                    && self.eval_stack[ply - 4] != -INF_SCORE
                    && static_eval > self.eval_stack[ply - 4]));

        // Reverse Futility Pruning (Static Null Move Pruning) — `tt_pv`-aware & WAC.001-safe
        if !is_root
            && ply > 1
            && !is_pv
            && !in_check
            && !has_exclusion
            && depth <= 4
            && beta.abs() < 600
        {
            let base_m = if improving { 92 } else { 122 } + if tt_pv { 25 } else { 0 };
            let margin = base_m * (depth as i32);
            if eval - margin >= beta {
                return eval - margin;
            }
        }

        // Razoring only at depth 1 and ply > 2
        if !is_root
            && ply > 2
            && !is_pv
            && !in_check
            && !has_exclusion
            && depth == 1
            && alpha.abs() < 500
            && static_eval + 350 < alpha
        {
            let q = self.qsearch(pos, alpha, beta, ply);
            if q <= alpha {
                return q;
            }
        }

        // Null-Move Pruning (NMP) with eval-scaled R, Mate Threat detection, and Zugzwang verification
        let mut mate_threat = false;
        if !is_root
            && allow_null
            && !is_pv
            && !in_check
            && !has_exclusion
            && depth >= 3
            && eval >= beta
            && static_eval >= beta - 140
            && pos.has_non_pawn_material(pos.side)
        {
            let r = (3 + depth / 3 + ((eval - beta) / 200).clamp(0, 3) as u8).min(depth - 1);
            let next_depth = depth.saturating_sub(1 + r);
            self.move_stack[ply] = (EMPTY, 0);
            pos.make_null_move();
            self.tt.prefetch(pos.hash);
            let null_score = -self.negamax(
                pos,
                next_depth,
                -beta,
                -beta + 1,
                ply + 1,
                false,
                !cut_node,
                Move::NONE,
                Move::NONE,
                Move::NONE,
                &[],
            );
            pos.unmake_null_move();
            if self.aborted {
                return 0;
            }
            if null_score >= beta && null_score < MATE_THRESHOLD {
                if depth < 12 {
                    return beta;
                }
                let v_score = self.negamax(
                    pos,
                    next_depth,
                    beta - 1,
                    beta,
                    ply,
                    false,
                    false,
                    prev_move,
                    excluded_move,
                    Move::NONE,
                    &[],
                );
                if self.aborted {
                    return 0;
                }
                if v_score >= beta {
                    return beta;
                }
            }
            if null_score <= -MATE_THRESHOLD {
                mate_threat = true;
            }
        }

        // ProbCut: prune early if a winning capture already crushes beta + margin at depth - 4
        // Use strictly disjoint scratch slots for normal search (`0..MAX_PLY`) vs Singular Extension
        // search (`MAX_PLY..2*MAX_PLY`) so nested Singular Extensions at `ply` and `ply + k` NEVER
        // alias or overwrite each other's `MovePicker` buffers!
        let slot = if !excluded_move.is_none() {
            MAX_PLY + ply
        } else {
            ply
        };
        if !is_root
            && !is_pv
            && !in_check
            && !has_exclusion
            && depth >= 5
            && beta.abs() < MATE_THRESHOLD
        {
            let prob_beta = (beta + 200).min(MATE_THRESHOLD - 1);
            let tt_allows_pc = match tt_entry {
                Some(e) => e.depth + 3 < depth || e.score >= prob_beta,
                None => true,
            };
            if tt_allows_pc {
                generate_moves(pos, &mut self.cap_bufs[slot], true);
                let pc_len = self.cap_bufs[slot].len;
                for i in 0..pc_len {
                    let mv = self.cap_bufs[slot].moves[i];
                    if mv.is_capture() {
                        let vic = if mv.is_en_passant() {
                            PAWN
                        } else {
                            piece_type(pos.mailbox[mv.to_sq()])
                        };
                        let att = piece_type(pos.mailbox[mv.from_sq()]);
                        self.cap_bufs[slot].scores[i] =
                            MVV_LVA_VICTIM[vic] * 10 - MVV_LVA_ATTACKER[att];
                    } else {
                        self.cap_bufs[slot].scores[i] = 8000;
                    }
                }
                let pc_depth = depth - 4;
                for i in 0..pc_len {
                    let mv = self.cap_bufs[slot].pick_best(i);
                    if !mv.is_capture() && !mv.is_promotion() {
                        continue;
                    }
                    let see = pos.see(mv);
                    if see < 0 || static_eval + see < prob_beta - 120 {
                        continue;
                    }
                    let moved_pc = pos.mailbox[mv.from_sq()];
                    if !pos.make_move(mv) {
                        continue;
                    }
                    self.tt.prefetch(pos.hash);
                    self.move_stack[ply] = (moved_pc, mv.to_sq() as u8);
                    let mut pc_score = -self.qsearch(pos, -prob_beta, -prob_beta + 1, ply + 1);
                    if !self.aborted && pc_score >= prob_beta {
                        pc_score = -self.negamax(
                            pos,
                            pc_depth,
                            -prob_beta,
                            -prob_beta + 1,
                            ply + 1,
                            true,
                            !cut_node,
                            mv,
                            Move::NONE,
                            Move::NONE,
                            &[],
                        );
                    }
                    pos.unmake_move(mv);
                    if self.aborted {
                        return 0;
                    }
                    if pc_score >= prob_beta {
                        self.tt.store(
                            pos.hash,
                            mv,
                            pc_score,
                            raw_eval_i16,
                            pc_depth + 1,
                            TT_LOWER,
                            tt_pv,
                            ply,
                        );
                        return pc_score;
                    }
                }
            }
        }

        let orig_alpha = alpha;
        let mut best_move = Move::NONE;
        let mut best_score = -INF_SCORE;
        let mut legal_moves = 0usize;
        let mut quiets_len = 0usize;
        let mut captures_len = 0usize;
        let k0 = self.killers[ply][0];
        let k1 = self.killers[ply][1];
        let cm = if !prev_move.is_none() {
            self.countermoves[prev_move.from_sq()][prev_move.to_sq()]
        } else {
            Move::NONE
        };
        let enemy_pawn_att = Self::enemy_pawn_attacks(pos);
        let mut picker = MovePicker::new(slot, tt_move, k0, k1, cm, enemy_pawn_att);

        while let Some((mv, capture_see)) = picker.next(pos, self, ply) {
            if mv == excluded_move {
                continue;
            }
            if is_root && excluded_root_moves.contains(&mv) {
                continue;
            }

            let is_quiet = !mv.is_capture() && !mv.is_promotion();
            let moved_pc = pos.mailbox[mv.from_sq()];
            let moved_pt = piece_type(moved_pc);
            let victim_pt = if mv.is_en_passant() {
                PAWN
            } else if mv.is_capture() {
                piece_type(pos.mailbox[mv.to_sq()])
            } else {
                0
            };
            let to_rank = sq_rank(mv.to_sq());
            let pawn_push_7th = moved_pt == PAWN
                && ((pos.side == WHITE && to_rank == 6) || (pos.side == BLACK && to_rank == 1));
            let quiet_hist = if is_quiet {
                self.quiet_history_score(pos.side, mv, moved_pc, ply)
            } else {
                0
            };

            // Pre-move SEE pruning of clearly losing captures at low non-PV depths
            if mv.is_capture()
                && !mv.is_promotion()
                && !is_root
                && !is_pv
                && !in_check
                && !mate_threat
                && mv != tt_move
                && depth <= 4
                && legal_moves > 0
                && capture_see < -105 * (depth as i32)
            {
                continue;
            }

            // Singular Extension (SE) + Double Extensions (+2) + Negative Extensions (-1) + Multi-Cut!
            let mut extension: i8 = 0;
            if !is_root && !has_exclusion && mv == tt_move && depth >= 7 && ply < 26 {
                if let Some(entry) = tt_entry {
                    if entry.depth + 3 >= depth
                        && entry.flag != TT_UPPER
                        && entry.score.abs() < MATE_THRESHOLD
                    {
                        let s_beta = (entry.score - 2 * (depth as i32)).max(-MATE_THRESHOLD + 1);
                        let s_depth = (depth - 1) / 2;
                        let s_score = self.negamax(
                            pos,
                            s_depth,
                            s_beta - 1,
                            s_beta,
                            ply,
                            false,
                            cut_node,
                            prev_move,
                            mv,
                            Move::NONE,
                            &[],
                        );
                        if self.aborted {
                            return 0;
                        }
                        if s_score < s_beta {
                            extension = 1;
                            if !is_pv
                                && s_score < s_beta - 45
                                && self.double_ext_stack[ply] < 5
                                && ply < 22
                            {
                                extension = 2;
                                self.double_ext_stack[ply] += 1;
                            }
                        } else if s_beta >= beta && !is_pv {
                            return s_beta;
                        } else if !is_pv && entry.score >= beta {
                            extension = -1;
                        }
                    }
                }
            }

            if extension == 0 && pawn_push_7th && ply < 20 {
                extension = 1;
            }

            if !pos.make_move(mv) {
                continue;
            }
            self.tt.prefetch(pos.hash);
            legal_moves += 1;

            let gives_check = pos.in_check(pos.side);

            // Safe Futility, LMP, and History Leaf Pruning (AFTER make_move so checks are NEVER pruned!)
            if !is_root
                && !is_pv
                && !in_check
                && !gives_check
                && !mate_threat
                && !pawn_push_7th
                && extension <= 0
                && legal_moves > 1
                && is_quiet
                && alpha.abs() < MATE_THRESHOLD
            {
                if depth <= 3 {
                    let fut_margin = (if improving { 140 } else { 110 }
                        + if tt_pv { 25 } else { 0 })
                        * (depth as i32);
                    if static_eval + fut_margin <= alpha {
                        pos.unmake_move(mv);
                        continue;
                    }
                }
                if depth <= 3 {
                    let lmp_limit = if improving {
                        5 + (depth as usize) * (depth as usize)
                    } else {
                        3 + ((depth as usize) * (depth as usize)) / 2
                    } + usize::from(tt_pv);
                    if quiets_len >= lmp_limit {
                        pos.unmake_move(mv);
                        continue;
                    }
                }
                if depth <= 2 && quiet_hist < -24_000 * (depth as i32) {
                    pos.unmake_move(mv);
                    continue;
                }
            }

            self.move_stack[ply] = (moved_pc, mv.to_sq() as u8);
            let new_depth = (depth as i32 - 1 + extension as i32).clamp(0, 64) as u8;
            let mut score;

            if legal_moves == 1 {
                let child_cut = if is_pv { false } else { !cut_node };
                score = -self.negamax(
                    pos,
                    new_depth,
                    -beta,
                    -alpha,
                    ply + 1,
                    true,
                    child_cut,
                    mv,
                    Move::NONE,
                    Move::NONE,
                    &[],
                );
            } else {
                // Late Move Reductions (LMR) with cut_node, tt_pv, improving, threat-awareness & history
                let mut reduction = 0u8;
                if depth >= 3
                    && legal_moves >= 4
                    && !in_check
                    && !gives_check
                    && !mate_threat
                    && !pawn_push_7th
                    && extension <= 0
                {
                    if is_quiet {
                        let d_idx = (depth as usize).min(63);
                        let m_idx = legal_moves.min(63);
                        let mut r = self.lmr_table[d_idx][m_idx] as i32;
                        if tt_pv {
                            r -= 1;
                        }
                        if cut_node && !is_pv {
                            r += 1;
                        }
                        if !improving && ply >= 2 {
                            r += 1;
                        }
                        if mv == k0 || mv == k1 || mv == cm {
                            r -= 1;
                        }
                        // Threat-aware LMR: protect pieces escaping pawn threats;
                        // only penalize walking into enemy pawns on non-PV/non-root quiet moves
                        if moved_pt != PAWN {
                            let from_hit = (enemy_pawn_att & (1u64 << mv.from_sq())) != 0;
                            let to_hit = (enemy_pawn_att & (1u64 << mv.to_sq())) != 0;
                            if from_hit && !to_hit {
                                r -= 1;
                            } else if !is_pv && !from_hit && to_hit {
                                r += 1;
                            }
                        }
                        r -= (quiet_hist / 16_384).clamp(-2, 2);
                        reduction = r.clamp(0, new_depth.saturating_sub(1) as i32) as u8;
                    } else if !is_pv
                        && depth >= 4
                        && legal_moves >= 6
                        && !mv.is_promotion()
                        && capture_see < 0
                    {
                        reduction = 1.min(new_depth.saturating_sub(1));
                    }
                }

                // Zero-window scout search (reduced if LMR applies, child is an expected cut-node)
                score = -self.negamax(
                    pos,
                    new_depth - reduction,
                    -alpha - 1,
                    -alpha,
                    ply + 1,
                    true,
                    true,
                    mv,
                    Move::NONE,
                    Move::NONE,
                    &[],
                );

                // Stockfish 16/17 Deeper Re-Search when LMR scout fails high strongly!
                if score > alpha && reduction > 0 {
                    let do_deeper = !is_pv
                        && new_depth < 60
                        && score > best_score + 44 + 2 * (new_depth as i32);
                    let re_depth = new_depth + u8::from(do_deeper);
                    score = -self.negamax(
                        pos,
                        re_depth,
                        -alpha - 1,
                        -alpha,
                        ply + 1,
                        true,
                        !cut_node,
                        mv,
                        Move::NONE,
                        Move::NONE,
                        &[],
                    );
                }

                // Full-window PVS re-search if scout beats alpha inside a PV node
                if score > alpha && score < beta {
                    score = -self.negamax(
                        pos,
                        new_depth,
                        -beta,
                        -alpha,
                        ply + 1,
                        true,
                        false,
                        mv,
                        Move::NONE,
                        Move::NONE,
                        &[],
                    );
                }
            }

            pos.unmake_move(mv);

            if self.aborted {
                return 0;
            }

            if score > best_score {
                best_score = score;
                best_move = mv;
                if score > alpha {
                    alpha = score;
                    self.update_pv(ply, mv);
                    if alpha >= beta {
                        if is_quiet {
                            self.update_quiet_heuristics(
                                pos.side, mv, moved_pc, ply, prev_move, depth, slot, quiets_len,
                            );
                        } else if mv.is_capture() {
                            self.update_capture_heuristics(
                                mv,
                                moved_pc,
                                victim_pt,
                                depth,
                                slot,
                                captures_len,
                            );
                        }
                        break;
                    }
                }
            }
            if is_quiet && quiets_len < 64 {
                self.quiets_tried_bufs[slot][quiets_len] = (mv, moved_pc);
                quiets_len += 1;
            } else if mv.is_capture() && captures_len < 32 {
                self.caps_tried_bufs[slot][captures_len] = (mv, moved_pc, victim_pt);
                captures_len += 1;
            }
        }

        if legal_moves == 0 {
            return if !excluded_move.is_none() {
                alpha
            } else if in_check {
                -MATE_SCORE + ply as i32
            } else {
                0 // Stalemate
            };
        }

        if !has_exclusion {
            let flag = if best_score >= beta {
                TT_LOWER
            } else if best_score > orig_alpha {
                TT_EXACT
            } else {
                TT_UPPER
            };
            self.tt.store(
                pos.hash,
                best_move,
                best_score,
                raw_eval_i16,
                depth,
                flag,
                tt_pv,
                ply,
            );

            // Update Pawn + Non-Pawn Correction History on quiet/non-check non-mate nodes
            let best_is_quiet =
                best_move.is_none() || (!best_move.is_capture() && !best_move.is_promotion());
            if !in_check
                && best_is_quiet
                && best_score.abs() < MATE_THRESHOLD
                && static_eval.abs() < MATE_THRESHOLD
                && (flag == TT_EXACT
                    || (flag == TT_LOWER && best_score > static_eval)
                    || (flag == TT_UPPER && best_score < static_eval))
            {
                self.update_corr_hist(pos, best_score - static_eval, depth);
            }
        }

        best_score
    }
}

/// Runs a complete Iterative Deepening + Lazy SMP + MultiPV search with:
/// - Persistent MultiPV root move ordering across depths
/// - Smart Stockfish-style Aspiration Window widening on fail-low/fail-high
/// - Move-stability hysteresis (prevents 1-8 cp horizon noise from flipping `#1` back and forth)
/// - Suppression of noisy shallow `depth < 6` bursts so the HUD shows settled, tactically vetted moves!
pub fn run_search<F>(
    root_pos: &Position,
    tt: Arc<TranspositionTable>,
    stop: Arc<AtomicBool>,
    limits: &SearchLimits,
    mut on_info: F,
) -> SearchResult
where
    F: FnMut(String),
{
    let start_time = Instant::now();
    tt.new_search();
    // Never overwrite a pre-set `stop` flag here (prevents a race where `stop` arrives right after
    // `go` spawns the search thread!). Callers pass a fresh `AtomicBool::new(false)` per search.
    if stop.load(Ordering::Relaxed) {
        return SearchResult {
            best_move: Move::NONE,
            ponder: None,
            lines: Vec::new(),
            total_nodes: 0,
            elapsed_ms: 0,
        };
    }

    let mut root_list = MoveList::new();
    generate_moves(root_pos, &mut root_list, false);
    let mut probe_pos = root_pos.clone();
    let mut legal_root_moves = Vec::with_capacity(root_list.len);
    for i in 0..root_list.len {
        let mv = root_list.moves[i];
        if probe_pos.make_move(mv) {
            probe_pos.unmake_move(mv);
            legal_root_moves.push(mv);
        }
    }

    if legal_root_moves.is_empty() {
        return SearchResult {
            best_move: Move::NONE,
            ponder: None,
            lines: Vec::new(),
            total_nodes: 0,
            elapsed_ms: 0,
        };
    }

    let multipv = limits.multipv.clamp(1, legal_root_moves.len().min(5));
    let shared_nodes = Arc::new(AtomicU64::new(0));

    // Spawn Lazy SMP helper threads sharing the 4-way lock-free XOR transposition table
    let helper_count = limits.threads.saturating_sub(1).min(31);
    let mut helpers = Vec::with_capacity(helper_count);
    for tid in 1..=helper_count {
        let mut h_pos = root_pos.clone();
        let h_tt = tt.clone();
        let h_stop = stop.clone();
        let h_nodes = shared_nodes.clone();
        let max_d = limits.max_depth;
        helpers.push(std::thread::spawn(move || {
            let mut worker =
                SearchWorker::new(h_tt, h_stop, h_nodes, start_time, None, None, false);
            let mut d = 1 + (tid as u8 % 2);
            let mut prev_sc = 0i32;
            while d <= max_d && !worker.stop.load(Ordering::Relaxed) {
                let (alpha, beta) = if d >= 5 && prev_sc.abs() < MATE_THRESHOLD {
                    let w = 22 + (tid as i32 * 7) % 18;
                    ((prev_sc - w).max(-INF_SCORE), (prev_sc + w).min(INF_SCORE))
                } else {
                    (-INF_SCORE, INF_SCORE)
                };
                let mut sc = worker.negamax(
                    &mut h_pos,
                    d,
                    alpha,
                    beta,
                    0,
                    true,
                    false,
                    Move::NONE,
                    Move::NONE,
                    Move::NONE,
                    &[],
                );
                if !worker.aborted && (sc <= alpha || sc >= beta) {
                    sc = worker.negamax(
                        &mut h_pos,
                        d,
                        -INF_SCORE,
                        INF_SCORE,
                        0,
                        true,
                        false,
                        Move::NONE,
                        Move::NONE,
                        Move::NONE,
                        &[],
                    );
                }
                if worker.aborted {
                    break;
                }
                prev_sc = sc;
                #[allow(clippy::manual_is_multiple_of)]
                let step = if (tid & 1) == 0 && d % 3 == 0 { 2 } else { 1 };
                d += step;
            }
            worker.flush_nodes();
        }));
    }

    let mut main_worker = SearchWorker::new(
        tt.clone(),
        stop.clone(),
        shared_nodes.clone(),
        start_time,
        limits.max_time,
        limits.max_nodes,
        true,
    );
    let mut pos = root_pos.clone();
    let mut best_lines: Vec<PvLine> = Vec::new();
    let mut prev_scores: Vec<i32> = vec![0; multipv];
    let mut prev_best_moves: Vec<Move> = vec![Move::NONE; multipv];
    let mut settled_top_move = Move::NONE;
    let mut stable_depths: u8 = 0;
    let mut emitted_any = false;

    for depth in 1..=limits.max_depth {
        main_worker.allow_time_abort = depth > 1;
        main_worker.seldepth = depth as usize;
        let mut excluded: Vec<Move> = Vec::with_capacity(multipv);
        let mut depth_lines: Vec<PvLine> = Vec::with_capacity(multipv);
        let mut completed_all = true;

        for (pv_idx, prev_slot) in prev_scores.iter_mut().enumerate().take(multipv) {
            let hint_mv = if !excluded.contains(&prev_best_moves[pv_idx]) {
                prev_best_moves[pv_idx]
            } else {
                Move::NONE
            };
            let mut score;
            if depth >= 5 && prev_slot.abs() < MATE_THRESHOLD {
                let mut delta = 25;
                let mut alpha = (*prev_slot - delta).max(-INF_SCORE);
                let mut beta = (*prev_slot + delta).min(INF_SCORE);
                let mut asp_iters = 0u8;
                loop {
                    score = main_worker.negamax(
                        &mut pos,
                        depth,
                        alpha,
                        beta,
                        0,
                        true,
                        false,
                        Move::NONE,
                        Move::NONE,
                        hint_mv,
                        &excluded,
                    );
                    if main_worker.aborted {
                        break;
                    }
                    if alpha <= -INF_SCORE && beta >= INF_SCORE {
                        break;
                    }
                    asp_iters = asp_iters.saturating_add(1);
                    if asp_iters >= 10 {
                        alpha = -INF_SCORE;
                        beta = INF_SCORE;
                        continue;
                    }
                    if score <= alpha {
                        beta = (alpha + beta) / 2;
                        if delta >= 350 || alpha <= -INF_SCORE + 1 {
                            alpha = -INF_SCORE;
                        } else {
                            alpha = (alpha - delta).max(-INF_SCORE);
                            delta = (delta * 2).min(INF_SCORE);
                        }
                    } else if score >= beta {
                        if delta >= 350 || beta >= INF_SCORE - 1 {
                            beta = INF_SCORE;
                        } else {
                            beta = (beta + delta).min(INF_SCORE);
                            delta = (delta * 2).min(INF_SCORE);
                        }
                    } else {
                        break;
                    }
                }
            } else {
                score = main_worker.negamax(
                    &mut pos,
                    depth,
                    -INF_SCORE,
                    INF_SCORE,
                    0,
                    true,
                    false,
                    Move::NONE,
                    Move::NONE,
                    hint_mv,
                    &excluded,
                );
            }

            if main_worker.aborted {
                completed_all = false;
                break;
            }

            let pv_len = main_worker.pv_len[0];
            let mut pv_moves = Vec::with_capacity(pv_len.max(1));
            for i in 0..pv_len {
                let m = main_worker.pv_table[0][i];
                if !m.is_none() {
                    pv_moves.push(m);
                }
            }
            if pv_moves.is_empty() {
                if let Some(&fallback) = legal_root_moves.iter().find(|m| !excluded.contains(m)) {
                    pv_moves.push(fallback);
                }
            }

            if let Some(&first_mv) = pv_moves.first() {
                excluded.push(first_mv);
                *prev_slot = score;
                depth_lines.push(PvLine {
                    multipv: pv_idx + 1,
                    depth,
                    seldepth: main_worker.seldepth.min(255) as u8,
                    score,
                    pv: pv_moves,
                });
            }
        }

        if completed_all && !depth_lines.is_empty() {
            depth_lines.sort_by_key(|b| std::cmp::Reverse(b.score));

            // Stability hysteresis: prevent 1..=8 cp horizon noise from flipping `#1` at depth >= 6
            if depth >= 6 && !settled_top_move.is_none() && depth_lines.len() >= 2 {
                let top_score = depth_lines[0].score;
                let top_mv = depth_lines[0].pv.first().copied().unwrap_or(Move::NONE);
                if top_mv != settled_top_move && top_score.abs() < MATE_THRESHOLD {
                    if let Some(prev_idx) = depth_lines
                        .iter()
                        .position(|l| l.pv.first().copied() == Some(settled_top_move))
                    {
                        let prev_sc = depth_lines[prev_idx].score;
                        if top_score - prev_sc <= 8 {
                            let kept = depth_lines.remove(prev_idx);
                            depth_lines.insert(0, kept);
                        }
                    }
                }
            }

            for (idx, line) in depth_lines.iter_mut().enumerate() {
                line.multipv = idx + 1;
                prev_scores[idx] = line.score;
                prev_best_moves[idx] = line.pv.first().copied().unwrap_or(Move::NONE);
            }

            let cur_top = depth_lines[0].pv.first().copied().unwrap_or(Move::NONE);
            if cur_top == settled_top_move {
                stable_depths = stable_depths.saturating_add(1);
            } else {
                settled_top_move = cur_top;
                stable_depths = 1;
            }

            main_worker.flush_nodes();
            let nodes = shared_nodes.load(Ordering::Relaxed).max(1);
            let elapsed_ms = start_time.elapsed().as_millis() as u64;
            let nps = (nodes * 1000)
                .checked_div(elapsed_ms)
                .unwrap_or(nodes * 1000);
            let hashfull = tt.hashfull();

            let should_emit = depth >= 6
                || depth == limits.max_depth
                || depth_lines[0].score.abs() >= MATE_THRESHOLD
                || elapsed_ms >= 100;

            if should_emit {
                emit_uci_lines(
                    &depth_lines,
                    limits.show_wdl,
                    nodes,
                    nps,
                    hashfull,
                    elapsed_ms,
                    &mut on_info,
                );
                emitted_any = true;
            }

            best_lines = depth_lines;

            if legal_root_moves.len() == 1 && depth >= 4 && limits.max_time.is_some() {
                break;
            }
            if best_lines[0].score.abs() >= MATE_THRESHOLD && depth >= 8 && stable_depths >= 2 {
                let mate_plies = MATE_SCORE - best_lines[0].score.abs();
                if (depth as i32) >= mate_plies + 3 {
                    break;
                }
            }
            if let Some(max_t) = limits.max_time {
                if depth >= 14
                    && stable_depths >= 5
                    && start_time.elapsed() >= max_t / 2
                    && best_lines.len() >= 2
                    && best_lines[0].score - best_lines[1].score >= 250
                {
                    break;
                }
            }
        } else {
            break;
        }
    }

    stop.store(true, Ordering::Relaxed);
    main_worker.flush_nodes();
    for h in helpers {
        let _ = h.join();
    }

    if !emitted_any && !best_lines.is_empty() {
        let nodes = shared_nodes.load(Ordering::Relaxed).max(1);
        let elapsed_ms = start_time.elapsed().as_millis() as u64;
        let nps = (nodes * 1000)
            .checked_div(elapsed_ms)
            .unwrap_or(nodes * 1000);
        emit_uci_lines(
            &best_lines,
            limits.show_wdl,
            nodes,
            nps,
            tt.hashfull(),
            elapsed_ms,
            &mut on_info,
        );
    }

    let best_move = best_lines
        .first()
        .and_then(|l| l.pv.first().copied())
        .unwrap_or(legal_root_moves[0]);
    let ponder = best_lines.first().and_then(|l| l.pv.get(1).copied());

    SearchResult {
        best_move,
        ponder,
        lines: best_lines,
        total_nodes: shared_nodes.load(Ordering::Relaxed),
        elapsed_ms: start_time.elapsed().as_millis() as u64,
    }
}

fn emit_uci_lines<F>(
    lines: &[PvLine],
    show_wdl: bool,
    nodes: u64,
    nps: u64,
    hashfull: u16,
    elapsed_ms: u64,
    on_info: &mut F,
) where
    F: FnMut(String),
{
    for line in lines {
        let score_str = if line.score >= MATE_THRESHOLD {
            let plies = MATE_SCORE - line.score;
            format!("mate {}", (plies + 1) / 2)
        } else if line.score <= -MATE_THRESHOLD {
            let plies = MATE_SCORE + line.score;
            format!("mate -{}", (plies + 1) / 2)
        } else {
            format!("cp {}", line.score)
        };
        let pv_str = line
            .pv
            .iter()
            .map(|m| m.to_uci())
            .collect::<Vec<_>>()
            .join(" ");
        let wdl_part = if show_wdl {
            let (w, d, l) = score_to_wdl(line.score);
            format!(" wdl {w} {d} {l}")
        } else {
            String::new()
        };
        on_info(format!(
            "info depth {} seldepth {} multipv {} score {}{} nodes {} nps {} hashfull {} time {} pv {}",
            line.depth,
            line.seldepth,
            line.multipv,
            score_str,
            wdl_part,
            nodes,
            nps,
            hashfull,
            elapsed_ms,
            pv_str
        ));
    }
}
