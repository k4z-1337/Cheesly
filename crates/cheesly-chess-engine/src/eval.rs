use crate::bitboard::{pop_lsb, tables, FILE_A, FILE_H, FILE_MASKS, RANK_MASKS};
use crate::position::Position;
use crate::types::*;

// Tapered PeSTO piece values (Middlegame / Endgame)
const MG_VALUE: [i32; 6] = [82, 337, 365, 477, 1025, 0];
const EG_VALUE: [i32; 6] = [94, 281, 297, 512, 936, 0];
const PHASE_INC: [i32; 6] = [0, 1, 1, 2, 4, 0];

// PeSTO Piece-Square Tables (oriented top-down: index 0 = a8, index 63 = h1).
// For square `sq` (a1=0..h8=63): White uses `sq ^ 56`, Black uses `sq`.
#[rustfmt::skip]
const MG_PST: [[i32; 64]; 6] = [
    // Pawn
    [
          0,   0,   0,   0,   0,   0,  0,   0,
         98, 134,  61,  95,  68, 126, 34, -11,
         -6,   7,  26,  31,  65,  56, 25, -20,
        -14,  13,   6,  21,  23,  12, 17, -23,
        -27,  -2,  -5,  12,  17,   6, 10, -25,
        -26,  -4,  -4, -10,   3,   3, 33, -12,
        -35,  -1, -20, -23, -15,  24, 38, -22,
          0,   0,   0,   0,   0,   0,  0,   0,
    ],
    // Knight
    [
       -167, -89, -34, -49,  61, -97, -15, -107,
        -73, -41,  72,  36,  23,  62,   7,  -17,
        -47,  60,  37,  65,  84, 129,  73,   44,
         -9,  17,  19,  53,  37,  69,  18,   22,
        -13,   4,  16,  13,  28,  19,  21,   -8,
        -23,  -9,  12,  10,  19,  17,  25,   -16,
        -29, -53, -12,  -3,  -1,  18, -14,  -19,
       -105, -21, -58, -33, -17, -28, -19,  -23,
    ],
    // Bishop
    [
        -29,   4, -82, -37, -25, -42,   7,  -8,
        -26,  16, -18, -13,  30,  59,  18, -47,
        -16,  37,  43,  40,  35,  50,  37,  -2,
         -4,   5,  19,  50,  37,  37,   7,  -2,
         -6,  13,  13,  26,  34,  12,  10,   4,
          0,  15,  15,  15,  14,  27,  18,  10,
          4,  15,  16,   0,   7,  21,  33,   1,
        -33,  -3, -14, -21, -13, -12, -39, -21,
    ],
    // Rook
    [
         32,  42,  32,  51, 63,  9,  31,  43,
         27,  32,  58,  62, 80, 67,  26,  44,
         -5,  19,  26,  36, 17, 45,  61,  16,
        -24, -11,   7,  26, 24, 35,  -8, -20,
        -36, -26, -12,  -1,  9, -7,   6, -23,
        -45, -25, -16, -17,  3,  0,  -5, -33,
        -44, -16, -20,  -9, -1, 11,  -6, -71,
        -19, -13,   1,  17, 16,  7, -37, -26,
    ],
    // Queen
    [
        -28,   0,  29,  12,  59,  44,  43,  45,
        -24, -39,  -5,   1, -16,  57,  28,  54,
        -13, -17,   7,   8,  29,  56,  47,  57,
        -27, -27, -16, -16,  -1,  17,  -2,   1,
         -9, -26,  -9, -10,  -2,  -4,   3,  -3,
        -14,   2, -11,  -2,  -5,   2,  14,   5,
        -35,  -8,  11,   2,   8,  15,  -3,   1,
         -1, -18,  -9,  10, -15, -25, -31, -50,
    ],
    // King
    [
        -65,  23,  16, -15, -56, -34,   2,  13,
         29,  -1, -20,  -7,  -8,  -4, -38, -29,
         -9,  24,   2, -16, -20,   6,  22, -22,
        -17, -20, -12, -27, -30, -25, -14, -36,
        -49,  -1, -27, -39, -46, -44, -33, -51,
        -14, -14, -22, -46, -44, -30, -15, -27,
          1,   7,  -8, -64, -43, -16,   9,   8,
        -15,  36,  12, -54,   8, -28,  24,  14,
    ],
];

#[rustfmt::skip]
const EG_PST: [[i32; 64]; 6] = [
    // Pawn
    [
          0,   0,   0,   0,   0,   0,   0,   0,
        178, 173, 158, 134, 147, 132, 165, 187,
         94, 100,  85,  67,  56,  53,  82,  84,
         32,  24,  13,   5,  -2,   4,  17,  17,
         13,   9,  -3,  -7,  -7,  -8,   3,  -1,
          4,   7,  -6,   1,   0,  -5,  -1,  -8,
         13,   8,   8,  10,  13,   0,   2,  -7,
          0,   0,   0,   0,   0,   0,   0,   0,
    ],
    // Knight
    [
        -58, -38, -13, -28, -31, -27, -63, -99,
        -25,  -8, -25,  -2,  -9, -25, -24, -52,
        -24, -20,  10,   9,  -1,  -9, -19, -41,
        -17,   3,  22,  22,  22,  11,   8, -18,
        -18,  -6,  16,  25,  16,  17,   4, -18,
        -23,  -3,  -1,  15,  10,  -3, -20, -22,
        -42, -20, -10,  -5,  -2, -20, -23, -44,
        -29, -51, -23, -15, -22, -18, -50, -64,
    ],
    // Bishop
    [
        -14, -21, -11,  -8, -7,  -9, -17, -24,
         -8,  -4,   7, -12, -3, -13,  -4, -14,
          2,  -8,   0,  -1, -2,   6,   0,   4,
         -3,   9,  12,   9, 14,  10,   3,   2,
         -6,   3,  13,  19,  7,  10,  -3,  -9,
        -12,  -3,   8,  10, 13,   3,  -7, -15,
        -14, -18,  -7,  -1,  4,  -9, -15, -27,
        -23,  -9, -23,  -5, -9, -16,  -5, -17,
    ],
    // Rook
    [
         13, 10, 18, 15, 12,  12,   8,   5,
         11, 13, 13, 11, -3,   3,   8,   3,
          7,  7,  7,  5,  4,  -3,  -5,  -3,
          4,  3, 13,  1,  2,   1,  -1,   2,
          3,  5,  8,  4, -5,  -6,  -8, -11,
         -4,  0, -5, -1, -7, -12,  -8, -16,
         -6, -6,  0,  2, -9,  -9, -11,  -3,
         -9,  2,  3, -1, -5, -13,   4, -20,
    ],
    // Queen
    [
         -9,  22,  22,  27,  27,  19,  10,  20,
        -17,  20,  32,  41,  58,  25,  30,   0,
        -20,   6,   9,  49,  47,  35,  19,   9,
          3,  22,  24,  45,  57,  40,  57,  36,
        -18,  28,  19,  47,  31,  34,  39,  23,
        -16, -27,  15,   6,   9,  17,  10,   5,
        -22, -23, -30, -16, -16, -23, -36, -32,
        -33, -28, -22, -43,  -5, -32, -20, -41,
    ],
    // King
    [
        -74, -35, -18, -18, -11,  15,   4, -17,
        -12,  17,  14,  17,  17,  38,  23,  11,
         10,  17,  23,  15,  20,  45,  44,  13,
         -8,  22,  24,  27,  26,  33,  26,   3,
        -18,  -4,  21,  24,  27,  23,   9, -11,
        -19,  -3,  11,  21,  23,  16,   7,  -9,
        -27, -11,   4,  13,  14,   4,  -5, -17,
        -53, -34, -21, -11, -28, -14, -24, -43,
    ],
];

const PASSED_PAWN_MG: [i32; 8] = [0, 5, 10, 20, 38, 70, 120, 0];
const PASSED_PAWN_EG: [i32; 8] = [0, 12, 22, 40, 75, 130, 210, 0];
const CONNECTED_PAWN_MG: [i32; 8] = [0, 6, 8, 12, 18, 28, 42, 0];
const CONNECTED_PAWN_EG: [i32; 8] = [0, 5, 8, 12, 20, 34, 52, 0];

const LIGHT_SQUARES: u64 = 0x55AA_55AA_55AA_55AA;

const CENTER_MANHATTAN: [i32; 64] = {
    let mut t = [0i32; 64];
    let mut sq = 0;
    while sq < 64 {
        let f = (sq & 7) as i32;
        let r = (sq >> 3) as i32;
        let df = if f > 3 { f - 4 } else { 3 - f };
        let dr = if r > 3 { r - 4 } else { 3 - r };
        t[sq] = df + dr;
        sq += 1;
    }
    t
};

const PAWN_TABLE_SIZE: usize = 16_384;
const PAWN_TABLE_MASK: usize = PAWN_TABLE_SIZE - 1;

#[derive(Copy, Clone, Default)]
struct PawnEntry {
    key: u64,
    mg: [i16; 2],
    eg: [i16; 2],
    passed_bb: [u64; 2],
}

/// Fast per-worker L2-resident Pawn Structure Hash Table (~384 KB).
/// Pawn structure changes in <15% of search nodes, yielding ~90% cache hit rates.
pub struct PawnTable {
    entries: Vec<PawnEntry>,
}

impl PawnTable {
    pub fn new() -> Self {
        Self {
            entries: vec![PawnEntry::default(); PAWN_TABLE_SIZE],
        }
    }

    #[inline]
    fn probe_or_eval(&mut self, pos: &Position) -> PawnEntry {
        let key = pos.pawn_hash;
        let idx = (key as usize) & PAWN_TABLE_MASK;
        let slot = self.entries[idx];
        // Guard against key == 0 colliding with empty default slot when pawns exist
        if slot.key == key && (key != 0 || (pos.pieces[WP as usize] | pos.pieces[BP as usize]) == 0)
        {
            return slot;
        }
        let computed = compute_pawn_structure(pos);
        self.entries[idx] = computed;
        computed
    }
}

impl Default for PawnTable {
    fn default() -> Self {
        Self::new()
    }
}

#[inline]
fn compute_pawn_structure(pos: &Position) -> PawnEntry {
    let tbl = tables();
    let wp = pos.pieces[WP as usize];
    let bp = pos.pieces[BP as usize];
    let pawn_attacks = [
        ((wp & !FILE_A) << 7) | ((wp & !FILE_H) << 9),
        ((bp & !FILE_A) >> 9) | ((bp & !FILE_H) >> 7),
    ];

    let mut mg = [0i32; 2];
    let mut eg = [0i32; 2];
    let mut passed_bb = [0u64; 2];

    for color in 0..2 {
        let enemy = color ^ 1;
        let own_pawns = pos.pieces[color * 6 + PAWN];
        let enemy_pawns = pos.pieces[enemy * 6 + PAWN];
        let enemy_pawn_att = pawn_attacks[enemy];

        let mut bb = own_pawns;
        while bb != 0 {
            let sq = pop_lsb(&mut bb);
            let file = sq_file(sq);
            let rank = sq_rank(sq);
            let rel_rank = if color == WHITE { rank } else { 7 - rank };

            // Passed pawn
            if (tbl.passed_pawn_mask[color][sq] & enemy_pawns) == 0 {
                passed_bb[color] |= 1u64 << sq;
                mg[color] += PASSED_PAWN_MG[rel_rank];
                eg[color] += PASSED_PAWN_EG[rel_rank];
            }

            let adj_own = tbl.adjacent_files[file] & own_pawns;
            // Isolated pawn
            if adj_own == 0 {
                mg[color] -= 13;
                eg[color] -= 16;
            } else {
                // Connected (supported by own pawn) or Phalanx (side-by-side on same rank)
                let supported = (tbl.pawn[enemy][sq] & own_pawns) != 0;
                let phalanx = (adj_own & RANK_MASKS[rank]) != 0;
                if supported || phalanx {
                    let mult = if supported && phalanx { 3 } else { 2 };
                    mg[color] += (CONNECTED_PAWN_MG[rel_rank] * mult) / 2;
                    eg[color] += (CONNECTED_PAWN_EG[rel_rank] * mult) / 2;
                } else {
                    // Backward pawn: no friendly pawn behind or alongside on adjacent files,
                    // and its stop square is controlled by an enemy pawn
                    let stop_sq = if color == WHITE { sq + 8 } else { sq - 8 };
                    let behind_mask = if color == WHITE {
                        !0u64 >> (64 - (rank + 1) * 8)
                    } else {
                        !0u64 << (rank * 8)
                    };
                    if (adj_own & behind_mask) == 0 && (enemy_pawn_att & (1u64 << stop_sq)) != 0 {
                        mg[color] -= 11;
                        eg[color] -= 12;
                    }
                }
            }
        }

        // Doubled pawn penalty per file
        for &fmask in &FILE_MASKS {
            let cnt = (own_pawns & fmask).count_ones() as i32;
            if cnt > 1 {
                mg[color] -= (cnt - 1) * 11;
                eg[color] -= (cnt - 1) * 18;
            }
        }
    }

    PawnEntry {
        key: pos.pawn_hash,
        mg: [mg[0] as i16, mg[1] as i16],
        eg: [eg[0] as i16, eg[1] as i16],
        passed_bb,
    }
}

#[inline(always)]
fn chebyshev_dist(a: usize, b: usize) -> i32 {
    let df = (sq_file(a) as i32 - sq_file(b) as i32).abs();
    let dr = (sq_rank(a) as i32 - sq_rank(b) as i32).abs();
    df.max(dr)
}

/// Evaluates the position statically in centipawns from the side-to-move's perspective (uncached helper).
pub fn evaluate(pos: &Position) -> i32 {
    if pos.is_insufficient_material() {
        return 0;
    }
    let pe = compute_pawn_structure(pos);
    evaluate_inner(pos, &pe)
}

/// High-speed static evaluation using a per-worker `PawnTable` cache.
/// Combines tapered PeSTO PSTs, cached pawn structure, full piece attack maps (hanging pieces,
/// pawn/minor/rook threats), King Safety 2.0 (safe checks + attack zone + pawn storm),
/// dynamic passed-pawn king/rook support, trapped pieces, and endgame drawish scaling.
pub fn evaluate_with_cache(pos: &Position, pawn_table: &mut PawnTable) -> i32 {
    if pos.is_insufficient_material() {
        return 0;
    }
    let pe = pawn_table.probe_or_eval(pos);
    evaluate_inner(pos, &pe)
}

fn evaluate_inner(pos: &Position, pe: &PawnEntry) -> i32 {
    let tbl = tables();
    let all_occ = pos.occ[2];
    let wp = pos.pieces[WP as usize];
    let bp = pos.pieces[BP as usize];
    let all_pawns = wp | bp;
    let total_pawns = all_pawns.count_ones() as i32;

    // O(1) bitboard pawn attack maps
    let pawn_attacks = [
        ((wp & !FILE_A) << 7) | ((wp & !FILE_H) << 9),
        ((bp & !FILE_A) >> 9) | ((bp & !FILE_H) >> 7),
    ];

    let king_sq = [pos.king_sq(WHITE), pos.king_sq(BLACK)];
    if king_sq[WHITE] >= 64 || king_sq[BLACK] >= 64 {
        return 0;
    }
    let king_zone = [
        tbl.king[king_sq[WHITE]] | (1u64 << king_sq[WHITE]),
        tbl.king[king_sq[BLACK]] | (1u64 << king_sq[BLACK]),
    ];

    let mut mg = [pe.mg[WHITE] as i32, pe.mg[BLACK] as i32];
    let mut eg = [pe.eg[WHITE] as i32, pe.eg[BLACK] as i32];
    let mut phase = 0i32;
    let mut king_attackers = [0i32; 2];
    let mut king_attack_weight = [0i32; 2];

    // Full attack bitboards per side & piece type for threats, hanging pieces, and safe checks
    let mut attacked_by = [[0u64; 6]; 2];
    let mut attacked = [0u64; 2];
    let mut attacked_by_two = [0u64; 2];

    for color in 0..2 {
        attacked_by[color][PAWN] = pawn_attacks[color];
        attacked[color] = pawn_attacks[color];
        let k_att = tbl.king[king_sq[color]];
        attacked_by[color][KING] = k_att;
        attacked_by_two[color] |= attacked[color] & k_att;
        attacked[color] |= k_att;
    }

    // 1. Material + Tapered PeSTO PST + Safe Mobility + King Attack Zone + Structural Bonuses
    for color in 0..2 {
        let enemy = color ^ 1;
        let base = color * 6;
        let own_pawns = pos.pieces[base + PAWN];
        let enemy_pawns = pos.pieces[enemy * 6 + PAWN];
        let own_occ = pos.occ[color];
        let safe_mobility_mask = !own_occ & !pawn_attacks[enemy];
        let enemy_kzone = king_zone[enemy];

        // Knight/Bishop pawn-count adjustments (Knights like closed boards, Bishops like open boards)
        let pawn_delta = total_pawns - 8;

        for pt in 0..6 {
            let mut bb = pos.pieces[base + pt];
            while bb != 0 {
                let sq = pop_lsb(&mut bb);
                let pst_idx = if color == WHITE { sq ^ 56 } else { sq };
                mg[color] += MG_VALUE[pt] + MG_PST[pt][pst_idx];
                eg[color] += EG_VALUE[pt] + EG_PST[pt][pst_idx];
                phase += PHASE_INC[pt];

                let file = sq_file(sq);
                let rank = sq_rank(sq);
                let rel_rank = if color == WHITE { rank } else { 7 - rank };

                match pt {
                    KNIGHT => {
                        mg[color] += pawn_delta * 2;
                        let att = tbl.knight[sq];
                        attacked_by[color][KNIGHT] |= att;
                        attacked_by_two[color] |= attacked[color] & att;
                        attacked[color] |= att;

                        let mob = (att & safe_mobility_mask).count_ones() as i32;
                        mg[color] += (mob - 4) * 5;
                        eg[color] += (mob - 4) * 4;
                        let kz_hits = (att & enemy_kzone).count_ones() as i32;
                        if kz_hits > 0 {
                            king_attackers[color] += 1;
                            king_attack_weight[color] += kz_hits * 2;
                        }
                        // Knight outpost: ranks 4..6, supported by own pawn, unchaseable by enemy pawn
                        if (3..=5).contains(&rel_rank)
                            && (tbl.pawn[enemy][sq] & own_pawns) != 0
                            && (tbl.passed_pawn_mask[color][sq]
                                & tbl.adjacent_files[file]
                                & enemy_pawns)
                                == 0
                        {
                            mg[color] += 26;
                            eg[color] += 18;
                        }
                    }
                    BISHOP => {
                        mg[color] -= pawn_delta * 2;
                        let att = tbl.bishop_attacks(sq, all_occ);
                        attacked_by[color][BISHOP] |= att;
                        attacked_by_two[color] |= attacked[color] & att;
                        attacked[color] |= att;

                        let mob = (att & safe_mobility_mask).count_ones() as i32;
                        mg[color] += (mob - 6) * 5;
                        eg[color] += (mob - 6) * 4;
                        let kz_hits = (att & enemy_kzone).count_ones() as i32;
                        if kz_hits > 0 {
                            king_attackers[color] += 1;
                            king_attack_weight[color] += kz_hits * 2;
                        }
                        // Trapped corner bishop (a7/h7 for White, a2/h2 for Black locked in by enemy pawn)
                        if color == WHITE {
                            if (sq == 48 && (enemy_pawns & (1u64 << 41)) != 0)
                                || (sq == 55 && (enemy_pawns & (1u64 << 46)) != 0)
                            {
                                mg[color] -= 90;
                                eg[color] -= 80;
                            }
                        } else if (sq == 8 && (enemy_pawns & (1u64 << 17)) != 0)
                            || (sq == 15 && (enemy_pawns & (1u64 << 22)) != 0)
                        {
                            mg[color] -= 90;
                            eg[color] -= 80;
                        }
                    }
                    ROOK => {
                        let file_mask = FILE_MASKS[file];
                        if (file_mask & all_pawns) == 0 {
                            mg[color] += 24;
                            eg[color] += 12;
                        } else if (file_mask & own_pawns) == 0 {
                            mg[color] += 12;
                            eg[color] += 7;
                        }
                        if rel_rank == 6 {
                            mg[color] += 20;
                            eg[color] += 32;
                        }
                        let att = tbl.rook_attacks(sq, all_occ);
                        attacked_by[color][ROOK] |= att;
                        attacked_by_two[color] |= attacked[color] & att;
                        attacked[color] |= att;

                        // Connected rooks (rooks defending each other)
                        if (att & pos.pieces[base + ROOK]) != 0 {
                            mg[color] += 8;
                            eg[color] += 5;
                        }

                        let mob = (att & safe_mobility_mask).count_ones() as i32;
                        mg[color] += (mob - 7) * 3;
                        eg[color] += (mob - 7) * 4;
                        let kz_hits = (att & enemy_kzone).count_ones() as i32;
                        if kz_hits > 0 {
                            king_attackers[color] += 1;
                            king_attack_weight[color] += kz_hits * 3;
                        }
                    }
                    QUEEN => {
                        let att = tbl.queen_attacks(sq, all_occ);
                        attacked_by[color][QUEEN] |= att;
                        attacked_by_two[color] |= attacked[color] & att;
                        attacked[color] |= att;

                        let mob = (att & safe_mobility_mask).count_ones() as i32;
                        mg[color] += (mob - 14) * 2;
                        eg[color] += (mob - 14) * 2;
                        let kz_hits = (att & enemy_kzone).count_ones() as i32;
                        if kz_hits > 0 {
                            king_attackers[color] += 1;
                            king_attack_weight[color] += kz_hits * 5;
                        }
                    }
                    KING => {
                        let k_files = FILE_MASKS[file] | tbl.adjacent_files[file];
                        // Castled king pawn shield + enemy pawn storm penalty
                        if rel_rank <= 1 && !(3..=4).contains(&file) {
                            let shield_rank = if color == WHITE { rank + 1 } else { rank - 1 };
                            let shield_mask = k_files & RANK_MASKS[shield_rank];
                            let shield_count = (shield_mask & own_pawns).count_ones() as i32;
                            mg[color] += shield_count * 15;
                            if (FILE_MASKS[file] & own_pawns) == 0 {
                                mg[color] -= 22;
                            }
                            // Enemy pawn storm advancing on our castled king wing
                            let storm_ranks = if color == WHITE {
                                RANK_MASKS[2] | RANK_MASKS[3]
                            } else {
                                RANK_MASKS[4] | RANK_MASKS[5]
                            };
                            let storm_cnt =
                                (k_files & storm_ranks & enemy_pawns).count_ones() as i32;
                            mg[color] -= storm_cnt * 10;
                        } else if rel_rank == 0
                            && (3..=4).contains(&file)
                            && (FILE_MASKS[file] & own_pawns) == 0
                        {
                            // Open/semi-open file on uncastled center king
                            mg[color] -= 28;
                        }
                    }
                    _ => {}
                }
            }
        }

        // Bishop pair bonus
        if pos.pieces[base + BISHOP].count_ones() >= 2 {
            mg[color] += 32;
            eg[color] += 52;
        }
    }

    // 2. Dynamic Passed Pawn Evaluation (unobstructed push, king proximity, rook behind passer)
    for color in 0..2 {
        let enemy = color ^ 1;
        let own_rooks = pos.pieces[color * 6 + ROOK];
        let enemy_rooks = pos.pieces[enemy * 6 + ROOK];
        let mut pbb = pe.passed_bb[color];
        while pbb != 0 {
            let sq = pop_lsb(&mut pbb);
            let rank = sq_rank(sq);
            let file = sq_file(sq);
            let rel_rank = if color == WHITE { rank } else { 7 - rank };
            let ahead_sq = if color == WHITE { sq + 8 } else { sq - 8 };

            // Free / unobstructed advance (especially if next square isn't controlled by enemy)
            if (all_occ & (1u64 << ahead_sq)) == 0 {
                let safe_push = (attacked[enemy] & (1u64 << ahead_sq)) == 0;
                mg[color] += rel_rank as i32 * if safe_push { 4 } else { 2 };
                eg[color] += rel_rank as i32 * if safe_push { 9 } else { 5 };
            }

            // Endgame king proximity to passed pawn (crucial for K+P & R+P endgames!)
            if rel_rank >= 3 {
                let w_rank = (rel_rank as i32 - 2).max(1);
                let enemy_k_dist = chebyshev_dist(king_sq[enemy], ahead_sq);
                let own_k_dist = chebyshev_dist(king_sq[color], ahead_sq);
                eg[color] += (enemy_k_dist * 5 - own_k_dist * 2) * w_rank;

                // Rook behind passed pawn (Tarrasch rule)
                let behind_mask = if color == WHITE {
                    FILE_MASKS[file] & ((1u64 << sq) - 1)
                } else {
                    FILE_MASKS[file] & !((1u64 << (sq + 1)).wrapping_sub(1))
                };
                if (behind_mask & own_rooks) != 0 {
                    eg[color] += 18;
                }
                if (behind_mask & enemy_rooks) != 0 {
                    eg[color] -= 14;
                }
            }
        }
    }

    // 3. Tactical Threats & Hanging Pieces + Safe King-Check Danger (uses complete attack maps!)
    for color in 0..2 {
        let enemy = color ^ 1;
        let enemy_base = enemy * 6;
        let enemy_minors = pos.pieces[enemy_base + KNIGHT] | pos.pieces[enemy_base + BISHOP];
        let enemy_rooks = pos.pieces[enemy_base + ROOK];
        let enemy_queens = pos.pieces[enemy_base + QUEEN];
        let enemy_non_pawns = enemy_minors | enemy_rooks | enemy_queens;

        // Pawn threats on enemy pieces
        let p_att = attacked_by[color][PAWN];
        let p_minors = (p_att & enemy_minors).count_ones() as i32;
        let p_rooks = (p_att & enemy_rooks).count_ones() as i32;
        let p_queens = (p_att & enemy_queens).count_ones() as i32;
        mg[color] += p_minors * 36 + p_rooks * 52 + p_queens * 70;
        eg[color] += p_minors * 26 + p_rooks * 38 + p_queens * 48;

        // Minor piece threats on enemy rooks & queens
        let minor_att = attacked_by[color][KNIGHT] | attacked_by[color][BISHOP];
        let m_rooks = (minor_att & enemy_rooks).count_ones() as i32;
        let m_queens = (minor_att & enemy_queens).count_ones() as i32;
        mg[color] += m_rooks * 28 + m_queens * 42;
        eg[color] += m_rooks * 22 + m_queens * 30;

        // Rook threats on enemy queens
        let r_queens = (attacked_by[color][ROOK] & enemy_queens).count_ones() as i32;
        mg[color] += r_queens * 32;
        eg[color] += r_queens * 22;

        // Hanging / undefended enemy pieces (attacked by us and not defended by enemy at all!)
        let hanging = enemy_non_pawns & attacked[color] & !attacked[enemy];
        let hang_cnt = hanging.count_ones() as i32;
        if hang_cnt > 0 {
            mg[color] += hang_cnt * 28;
            eg[color] += hang_cnt * 24;
        }

        // Safe check squares on enemy king: spots tactical mating threats 2-3 plies early!
        let ek = king_sq[enemy];
        let safe_for_us = !pos.occ[color]
            & !attacked_by[enemy][PAWN]
            & !(attacked[enemy] & !attacked_by_two[color]);
        let n_checks = tbl.knight[ek] & attacked_by[color][KNIGHT] & safe_for_us;
        let b_checks = tbl.bishop_attacks(ek, all_occ) & attacked_by[color][BISHOP] & safe_for_us;
        let r_checks = tbl.rook_attacks(ek, all_occ) & attacked_by[color][ROOK] & safe_for_us;
        let q_checks = tbl.queen_attacks(ek, all_occ) & attacked_by[color][QUEEN] & safe_for_us;
        if n_checks != 0 {
            king_attack_weight[color] += 3;
            king_attackers[color] += 1;
        }
        if b_checks != 0 {
            king_attack_weight[color] += 2;
        }
        if r_checks != 0 {
            king_attack_weight[color] += 4;
            king_attackers[color] += 1;
        }
        if q_checks != 0 {
            king_attack_weight[color] += 6;
            king_attackers[color] += 1;
        }

        // Quadratic King Attack Zone Danger
        let attackers = king_attackers[color];
        if attackers >= 2 && pos.pieces[color * 6 + QUEEN] != 0 {
            let w = king_attack_weight[color].min(24);
            let danger = (w * w * 3) / 5;
            mg[color] += danger.min(360);
        } else if attackers >= 2 {
            let w = king_attack_weight[color].min(18);
            let danger = (w * w) / 4;
            mg[color] += danger.min(125);
        }
    }

    let mg_score = mg[WHITE] - mg[BLACK];
    let mut eg_score = eg[WHITE] - eg[BLACK];
    let clamped_phase = phase.min(24);

    // 4. Endgame Drawish Scaling (Opposite-Colored Bishops & 0-pawn low-material leads)
    if clamped_phase <= 6 {
        let w_b = pos.pieces[WB as usize];
        let b_b = pos.pieces[BB as usize];
        let pure_bishops = clamped_phase == 2
            && w_b.count_ones() == 1
            && b_b.count_ones() == 1
            && ((w_b & LIGHT_SQUARES != 0) != (b_b & LIGHT_SQUARES != 0));
        if pure_bishops {
            // Opposite-colored bishop endgames are notoriously drawish!
            eg_score = (eg_score * 58) / 100;
        } else {
            // Winning side has ZERO pawns and small material edge (e.g. K+N vs K, K+R+B vs K+R)
            let strong = if eg_score > 0 { WHITE } else { BLACK };
            if pos.pieces[strong * 6 + PAWN] == 0 && eg_score.abs() < 420 {
                eg_score = (eg_score * 35) / 100;
            }
        }
    }

    // 5. Endgame Mop-Up Evaluation (drives lone enemy king to corner & brings own king close)
    if clamped_phase <= 6 && eg_score.abs() >= 250 {
        let wk = king_sq[WHITE];
        let bk = king_sq[BLACK];
        let dist = (sq_file(wk) as i32 - sq_file(bk) as i32).abs()
            + (sq_rank(wk) as i32 - sq_rank(bk) as i32).abs();
        if eg_score > 0 {
            eg_score += CENTER_MANHATTAN[bk] * 12 + (14 - dist) * 5;
        } else {
            eg_score -= CENTER_MANHATTAN[wk] * 12 + (14 - dist) * 5;
        }
    }

    let mut white_score = (mg_score * clamped_phase + eg_score * (24 - clamped_phase)) / 24;
    // Small tempo bonus (6 cp) reduces odd-even horizon oscillation while keeping initiative preference
    let tempo = 6;
    if pos.side == WHITE {
        white_score += tempo;
        white_score
    } else {
        white_score -= tempo;
        -white_score
    }
}

/// Converts a side-to-move centipawn or mate score into `(win, draw, loss)` per-mille (sum = 1000)
/// for UCI `UCI_ShowWDL` output.
pub fn score_to_wdl(score: i32) -> (u16, u16, u16) {
    if score >= MATE_THRESHOLD {
        return (1000, 0, 0);
    }
    if score <= -MATE_THRESHOLD {
        return (0, 0, 1000);
    }
    let cp = score as f64;
    let win_f = 1000.0 / (1.0 + (-(cp - 180.0) / 110.0).exp());
    let loss_f = 1000.0 / (1.0 + ((cp + 180.0) / 110.0).exp());
    let w = (win_f.round() as i32).clamp(0, 1000) as u16;
    let l = (loss_f.round() as i32).clamp(0, 1000u16.saturating_sub(w) as i32) as u16;
    let d = 1000u16.saturating_sub(w + l);
    (w, d, l)
}
