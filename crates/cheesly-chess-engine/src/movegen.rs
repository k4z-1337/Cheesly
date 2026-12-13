use crate::bitboard::{pop_lsb, tables, FILE_A, FILE_H, RANK_2, RANK_7};
use crate::position::Position;
use crate::types::*;

/// Generates all pseudo-legal moves for the side to move.
/// When `captures_only == true`, generates captures and queen/knight promotions for Quiescence Search.
pub fn generate_moves(pos: &Position, list: &mut MoveList, captures_only: bool) {
    list.len = 0;
    let tbl = tables();
    let us = pos.side;
    let them = us ^ 1;
    let us_occ = pos.occ[us];
    // Never generate pseudo-legal king captures even if queried on an unusual position
    let enemy_king = pos.pieces[them * 6 + KING];
    let them_occ = pos.occ[them] & !enemy_king;
    let all_occ = pos.occ[2];
    let empty = !all_occ;
    let base = us * 6;

    // 1. Pawns
    let pawns = pos.pieces[base + PAWN];
    if us == WHITE {
        let promo_pawns = pawns & RANK_7;
        let non_promo = pawns & !RANK_7;

        // Quiet single & double pushes
        if !captures_only {
            let mut push1 = (non_promo << 8) & empty;
            let mut push2 = (((non_promo & RANK_2) << 8) & empty) << 8 & empty;
            while push1 != 0 {
                let to = pop_lsb(&mut push1);
                list.push(Move::new(to - 8, to, FLAG_QUIET));
            }
            while push2 != 0 {
                let to = pop_lsb(&mut push2);
                list.push(Move::new(to - 16, to, FLAG_DOUBLE_PUSH));
            }
        }

        // Promotion pushes
        let mut promo_push = (promo_pawns << 8) & empty;
        while promo_push != 0 {
            let to = pop_lsb(&mut promo_push);
            let from = to - 8;
            list.push(Move::new(from, to, FLAG_PROMO_Q));
            if !captures_only {
                list.push(Move::new(from, to, FLAG_PROMO_R));
                list.push(Move::new(from, to, FLAG_PROMO_B));
                list.push(Move::new(from, to, FLAG_PROMO_N));
            }
        }

        // Diagonal captures (non-promo)
        let mut cap_left = ((non_promo & !FILE_A) << 7) & them_occ;
        let mut cap_right = ((non_promo & !FILE_H) << 9) & them_occ;
        while cap_left != 0 {
            let to = pop_lsb(&mut cap_left);
            list.push(Move::new(to - 7, to, FLAG_CAPTURE));
        }
        while cap_right != 0 {
            let to = pop_lsb(&mut cap_right);
            list.push(Move::new(to - 9, to, FLAG_CAPTURE));
        }

        // Promotion captures
        let mut pcap_left = ((promo_pawns & !FILE_A) << 7) & them_occ;
        let mut pcap_right = ((promo_pawns & !FILE_H) << 9) & them_occ;
        while pcap_left != 0 {
            let to = pop_lsb(&mut pcap_left);
            let from = to - 7;
            list.push(Move::new(from, to, FLAG_PROMO_CAP_Q));
            list.push(Move::new(from, to, FLAG_PROMO_CAP_R));
            list.push(Move::new(from, to, FLAG_PROMO_CAP_B));
            list.push(Move::new(from, to, FLAG_PROMO_CAP_N));
        }
        while pcap_right != 0 {
            let to = pop_lsb(&mut pcap_right);
            let from = to - 9;
            list.push(Move::new(from, to, FLAG_PROMO_CAP_Q));
            list.push(Move::new(from, to, FLAG_PROMO_CAP_R));
            list.push(Move::new(from, to, FLAG_PROMO_CAP_B));
            list.push(Move::new(from, to, FLAG_PROMO_CAP_N));
        }

        // En passant
        if let Some(ep) = pos.ep_sq {
            let ep_sq = ep as usize;
            let mut ep_attackers = tbl.pawn[BLACK][ep_sq] & pawns;
            while ep_attackers != 0 {
                let from = pop_lsb(&mut ep_attackers);
                list.push(Move::new(from, ep_sq, FLAG_EP_CAPTURE));
            }
        }
    } else {
        let promo_pawns = pawns & RANK_2;
        let non_promo = pawns & !RANK_2;

        if !captures_only {
            let mut push1 = (non_promo >> 8) & empty;
            let mut push2 = (((non_promo & RANK_7) >> 8) & empty) >> 8 & empty;
            while push1 != 0 {
                let to = pop_lsb(&mut push1);
                list.push(Move::new(to + 8, to, FLAG_QUIET));
            }
            while push2 != 0 {
                let to = pop_lsb(&mut push2);
                list.push(Move::new(to + 16, to, FLAG_DOUBLE_PUSH));
            }
        }

        let mut promo_push = (promo_pawns >> 8) & empty;
        while promo_push != 0 {
            let to = pop_lsb(&mut promo_push);
            let from = to + 8;
            list.push(Move::new(from, to, FLAG_PROMO_Q));
            if !captures_only {
                list.push(Move::new(from, to, FLAG_PROMO_R));
                list.push(Move::new(from, to, FLAG_PROMO_B));
                list.push(Move::new(from, to, FLAG_PROMO_N));
            }
        }

        let mut cap_left = ((non_promo & !FILE_A) >> 9) & them_occ;
        let mut cap_right = ((non_promo & !FILE_H) >> 7) & them_occ;
        while cap_left != 0 {
            let to = pop_lsb(&mut cap_left);
            list.push(Move::new(to + 9, to, FLAG_CAPTURE));
        }
        while cap_right != 0 {
            let to = pop_lsb(&mut cap_right);
            list.push(Move::new(to + 7, to, FLAG_CAPTURE));
        }

        let mut pcap_left = ((promo_pawns & !FILE_A) >> 9) & them_occ;
        let mut pcap_right = ((promo_pawns & !FILE_H) >> 7) & them_occ;
        while pcap_left != 0 {
            let to = pop_lsb(&mut pcap_left);
            let from = to + 9;
            list.push(Move::new(from, to, FLAG_PROMO_CAP_Q));
            list.push(Move::new(from, to, FLAG_PROMO_CAP_R));
            list.push(Move::new(from, to, FLAG_PROMO_CAP_B));
            list.push(Move::new(from, to, FLAG_PROMO_CAP_N));
        }
        while pcap_right != 0 {
            let to = pop_lsb(&mut pcap_right);
            let from = to + 7;
            list.push(Move::new(from, to, FLAG_PROMO_CAP_Q));
            list.push(Move::new(from, to, FLAG_PROMO_CAP_R));
            list.push(Move::new(from, to, FLAG_PROMO_CAP_B));
            list.push(Move::new(from, to, FLAG_PROMO_CAP_N));
        }

        if let Some(ep) = pos.ep_sq {
            let ep_sq = ep as usize;
            let mut ep_attackers = tbl.pawn[WHITE][ep_sq] & pawns;
            while ep_attackers != 0 {
                let from = pop_lsb(&mut ep_attackers);
                list.push(Move::new(from, ep_sq, FLAG_EP_CAPTURE));
            }
        }
    }

    let targets = if captures_only {
        them_occ
    } else {
        (!us_occ) & !enemy_king
    };

    // 2. Knights
    let mut knights = pos.pieces[base + KNIGHT];
    while knights != 0 {
        let from = pop_lsb(&mut knights);
        let mut att = tbl.knight[from] & targets;
        while att != 0 {
            let to = pop_lsb(&mut att);
            let flag = if (them_occ & (1u64 << to)) != 0 {
                FLAG_CAPTURE
            } else {
                FLAG_QUIET
            };
            list.push(Move::new(from, to, flag));
        }
    }

    // 3. Bishops
    let mut bishops = pos.pieces[base + BISHOP];
    while bishops != 0 {
        let from = pop_lsb(&mut bishops);
        let mut att = tbl.bishop_attacks(from, all_occ) & targets;
        while att != 0 {
            let to = pop_lsb(&mut att);
            let flag = if (them_occ & (1u64 << to)) != 0 {
                FLAG_CAPTURE
            } else {
                FLAG_QUIET
            };
            list.push(Move::new(from, to, flag));
        }
    }

    // 4. Rooks
    let mut rooks = pos.pieces[base + ROOK];
    while rooks != 0 {
        let from = pop_lsb(&mut rooks);
        let mut att = tbl.rook_attacks(from, all_occ) & targets;
        while att != 0 {
            let to = pop_lsb(&mut att);
            let flag = if (them_occ & (1u64 << to)) != 0 {
                FLAG_CAPTURE
            } else {
                FLAG_QUIET
            };
            list.push(Move::new(from, to, flag));
        }
    }

    // 5. Queens
    let mut queens = pos.pieces[base + QUEEN];
    while queens != 0 {
        let from = pop_lsb(&mut queens);
        let mut att = tbl.queen_attacks(from, all_occ) & targets;
        while att != 0 {
            let to = pop_lsb(&mut att);
            let flag = if (them_occ & (1u64 << to)) != 0 {
                FLAG_CAPTURE
            } else {
                FLAG_QUIET
            };
            list.push(Move::new(from, to, flag));
        }
    }

    // 6. King + Castling
    let ksq = pos.king_sq(us);
    let mut katt = tbl.king[ksq] & targets;
    while katt != 0 {
        let to = pop_lsb(&mut katt);
        let flag = if (them_occ & (1u64 << to)) != 0 {
            FLAG_CAPTURE
        } else {
            FLAG_QUIET
        };
        list.push(Move::new(ksq, to, flag));
    }

    if !captures_only {
        if us == WHITE {
            if (pos.castling & CASTLE_WK) != 0
                && (all_occ & ((1u64 << 5) | (1u64 << 6))) == 0
                && !pos.is_square_attacked(4, BLACK)
                && !pos.is_square_attacked(5, BLACK)
                && !pos.is_square_attacked(6, BLACK)
            {
                list.push(Move::new(4, 6, FLAG_KING_CASTLE));
            }
            if (pos.castling & CASTLE_WQ) != 0
                && (all_occ & ((1u64 << 1) | (1u64 << 2) | (1u64 << 3))) == 0
                && !pos.is_square_attacked(4, BLACK)
                && !pos.is_square_attacked(3, BLACK)
                && !pos.is_square_attacked(2, BLACK)
            {
                list.push(Move::new(4, 2, FLAG_QUEEN_CASTLE));
            }
        } else {
            if (pos.castling & CASTLE_BK) != 0
                && (all_occ & ((1u64 << 61) | (1u64 << 62))) == 0
                && !pos.is_square_attacked(60, WHITE)
                && !pos.is_square_attacked(61, WHITE)
                && !pos.is_square_attacked(62, WHITE)
            {
                list.push(Move::new(60, 62, FLAG_KING_CASTLE));
            }
            if (pos.castling & CASTLE_BQ) != 0
                && (all_occ & ((1u64 << 57) | (1u64 << 58) | (1u64 << 59))) == 0
                && !pos.is_square_attacked(60, WHITE)
                && !pos.is_square_attacked(59, WHITE)
                && !pos.is_square_attacked(58, WHITE)
            {
                list.push(Move::new(60, 58, FLAG_QUEEN_CASTLE));
            }
        }
    }
}

/// Generates ONLY quiet moves (non-captures, underpromotions, and castling) for Staged Move Generation.
/// Captures & queen promotions are already produced by `generate_moves(pos, list, true)`.
pub fn generate_quiet_moves(pos: &Position, list: &mut MoveList) {
    list.len = 0;
    let tbl = tables();
    let us = pos.side;
    let all_occ = pos.occ[2];
    let empty = !all_occ;
    let base = us * 6;

    // 1. Quiet pawn pushes & non-queen underpromotions (queen promos were in capture/promo stage)
    let pawns = pos.pieces[base + PAWN];
    if us == WHITE {
        let promo_pawns = pawns & RANK_7;
        let non_promo = pawns & !RANK_7;
        let mut push1 = (non_promo << 8) & empty;
        let mut push2 = (((non_promo & RANK_2) << 8) & empty) << 8 & empty;
        while push1 != 0 {
            let to = pop_lsb(&mut push1);
            list.push(Move::new(to - 8, to, FLAG_QUIET));
        }
        while push2 != 0 {
            let to = pop_lsb(&mut push2);
            list.push(Move::new(to - 16, to, FLAG_DOUBLE_PUSH));
        }
        let mut promo_push = (promo_pawns << 8) & empty;
        while promo_push != 0 {
            let to = pop_lsb(&mut promo_push);
            let from = to - 8;
            list.push(Move::new(from, to, FLAG_PROMO_R));
            list.push(Move::new(from, to, FLAG_PROMO_B));
            list.push(Move::new(from, to, FLAG_PROMO_N));
        }
    } else {
        let promo_pawns = pawns & RANK_2;
        let non_promo = pawns & !RANK_2;
        let mut push1 = (non_promo >> 8) & empty;
        let mut push2 = (((non_promo & RANK_7) >> 8) & empty) >> 8 & empty;
        while push1 != 0 {
            let to = pop_lsb(&mut push1);
            list.push(Move::new(to + 8, to, FLAG_QUIET));
        }
        while push2 != 0 {
            let to = pop_lsb(&mut push2);
            list.push(Move::new(to + 16, to, FLAG_DOUBLE_PUSH));
        }
        let mut promo_push = (promo_pawns >> 8) & empty;
        while promo_push != 0 {
            let to = pop_lsb(&mut promo_push);
            let from = to + 8;
            list.push(Move::new(from, to, FLAG_PROMO_R));
            list.push(Move::new(from, to, FLAG_PROMO_B));
            list.push(Move::new(from, to, FLAG_PROMO_N));
        }
    }

    // 2. Knights
    let mut knights = pos.pieces[base + KNIGHT];
    while knights != 0 {
        let from = pop_lsb(&mut knights);
        let mut att = tbl.knight[from] & empty;
        while att != 0 {
            let to = pop_lsb(&mut att);
            list.push(Move::new(from, to, FLAG_QUIET));
        }
    }

    // 3. Bishops
    let mut bishops = pos.pieces[base + BISHOP];
    while bishops != 0 {
        let from = pop_lsb(&mut bishops);
        let mut att = tbl.bishop_attacks(from, all_occ) & empty;
        while att != 0 {
            let to = pop_lsb(&mut att);
            list.push(Move::new(from, to, FLAG_QUIET));
        }
    }

    // 4. Rooks
    let mut rooks = pos.pieces[base + ROOK];
    while rooks != 0 {
        let from = pop_lsb(&mut rooks);
        let mut att = tbl.rook_attacks(from, all_occ) & empty;
        while att != 0 {
            let to = pop_lsb(&mut att);
            list.push(Move::new(from, to, FLAG_QUIET));
        }
    }

    // 5. Queens
    let mut queens = pos.pieces[base + QUEEN];
    while queens != 0 {
        let from = pop_lsb(&mut queens);
        let mut att = tbl.queen_attacks(from, all_occ) & empty;
        while att != 0 {
            let to = pop_lsb(&mut att);
            list.push(Move::new(from, to, FLAG_QUIET));
        }
    }

    // 6. King + Castling
    let ksq = pos.king_sq(us);
    let mut katt = tbl.king[ksq] & empty;
    while katt != 0 {
        let to = pop_lsb(&mut katt);
        list.push(Move::new(ksq, to, FLAG_QUIET));
    }

    if us == WHITE {
        if (pos.castling & CASTLE_WK) != 0
            && (all_occ & ((1u64 << 5) | (1u64 << 6))) == 0
            && !pos.is_square_attacked(4, BLACK)
            && !pos.is_square_attacked(5, BLACK)
            && !pos.is_square_attacked(6, BLACK)
        {
            list.push(Move::new(4, 6, FLAG_KING_CASTLE));
        }
        if (pos.castling & CASTLE_WQ) != 0
            && (all_occ & ((1u64 << 1) | (1u64 << 2) | (1u64 << 3))) == 0
            && !pos.is_square_attacked(4, BLACK)
            && !pos.is_square_attacked(3, BLACK)
            && !pos.is_square_attacked(2, BLACK)
        {
            list.push(Move::new(4, 2, FLAG_QUEEN_CASTLE));
        }
    } else {
        if (pos.castling & CASTLE_BK) != 0
            && (all_occ & ((1u64 << 61) | (1u64 << 62))) == 0
            && !pos.is_square_attacked(60, WHITE)
            && !pos.is_square_attacked(61, WHITE)
            && !pos.is_square_attacked(62, WHITE)
        {
            list.push(Move::new(60, 62, FLAG_KING_CASTLE));
        }
        if (pos.castling & CASTLE_BQ) != 0
            && (all_occ & ((1u64 << 57) | (1u64 << 58) | (1u64 << 59))) == 0
            && !pos.is_square_attacked(60, WHITE)
            && !pos.is_square_attacked(59, WHITE)
            && !pos.is_square_attacked(58, WHITE)
        {
            list.push(Move::new(60, 58, FLAG_QUEEN_CASTLE));
        }
    }
}

/// Finds a legal move matching a UCI string like `"e2e4"` or `"e7e8q"`.
pub fn parse_uci_move(pos: &Position, uci: &str) -> Option<Move> {
    let mut list = MoveList::new();
    generate_moves(pos, &mut list, false);
    let mut copy = pos.clone();
    for i in 0..list.len {
        let mv = list.moves[i];
        if mv.to_uci() == uci && copy.make_move(mv) {
            copy.unmake_move(mv);
            return Some(mv);
        }
    }
    None
}

/// Exact recursive legal move count (Perft) for validating move generator correctness.
pub fn perft(pos: &mut Position, depth: u8) -> u64 {
    if depth == 0 {
        return 1;
    }
    let mut list = MoveList::new();
    generate_moves(pos, &mut list, false);
    let mut nodes = 0u64;
    for i in 0..list.len {
        let mv = list.moves[i];
        if pos.make_move(mv) {
            nodes += if depth == 1 { 1 } else { perft(pos, depth - 1) };
            pos.unmake_move(mv);
        }
    }
    nodes
}
