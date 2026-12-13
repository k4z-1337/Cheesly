pub mod bitboard;
pub mod eval;
pub mod movegen;
pub mod position;
pub mod search;
pub mod tt;
pub mod types;
pub mod uci;
pub mod zobrist;

#[cfg(test)]
mod tests {
    use crate::movegen::perft;
    use crate::position::{Position, STARTING_FEN};
    use crate::search::{run_search, SearchLimits};
    use crate::tt::TranspositionTable;
    use std::sync::atomic::AtomicBool;
    use std::sync::Arc;
    use std::time::Duration;

    #[test]
    fn perft_starting_position_exact() {
        let mut pos = Position::from_fen(STARTING_FEN).unwrap();
        assert_eq!(perft(&mut pos, 1), 20);
        assert_eq!(perft(&mut pos, 2), 400);
        assert_eq!(perft(&mut pos, 3), 8_902);
        assert_eq!(perft(&mut pos, 4), 197_281);
        assert_eq!(pos.hash, pos.compute_hash());
    }

    #[test]
    fn perft_kiwipete_exact() {
        let mut pos = Position::from_fen(
            "r3k2r/p1ppqpb1/bn2pnp1/3PN3/1p2P3/2N2Q1p/PPPBBPPP/R3K2R w KQkq - 0 1",
        )
        .unwrap();
        assert_eq!(perft(&mut pos, 1), 48);
        assert_eq!(perft(&mut pos, 2), 2_039);
        assert_eq!(perft(&mut pos, 3), 97_862);
        assert_eq!(pos.hash, pos.compute_hash());
    }

    #[test]
    fn perft_position3_en_passant_pin_exact() {
        let mut pos = Position::from_fen("8/2p5/3p4/KP5r/1R3p1k/8/4P1P1/8 w - - 0 1").unwrap();
        assert_eq!(perft(&mut pos, 1), 14);
        assert_eq!(perft(&mut pos, 2), 191);
        assert_eq!(perft(&mut pos, 3), 2_812);
        assert_eq!(perft(&mut pos, 4), 43_238);
        assert_eq!(pos.hash, pos.compute_hash());
    }

    #[test]
    fn perft_position4_promotions_and_castling_exact() {
        let mut pos =
            Position::from_fen("r3k2r/Pppp1ppp/1b3nbN/nP6/BBP1P3/q4N2/Pp1P2PP/R2Q1RK1 w kq - 0 1")
                .unwrap();
        assert_eq!(perft(&mut pos, 1), 6);
        assert_eq!(perft(&mut pos, 2), 264);
        assert_eq!(perft(&mut pos, 3), 9_467);
        assert_eq!(pos.hash, pos.compute_hash());
    }

    #[test]
    fn perft_position5_exact() {
        let mut pos =
            Position::from_fen("rnbq1k1r/pp1Pbppp/2p5/8/2B5/8/PPP1NnPP/RNBQK2R w KQ - 1 8")
                .unwrap();
        assert_eq!(perft(&mut pos, 1), 44);
        assert_eq!(perft(&mut pos, 2), 1_486);
        assert_eq!(perft(&mut pos, 3), 62_379);
        assert_eq!(pos.hash, pos.compute_hash());
    }

    #[test]
    fn finds_forced_mate_in_3_on_real_s5_position() {
        // Real user screenshot S5 (move 22): White to move has forced Mate in 3 starting with d3a6 (Bxa6)
        let pos =
            Position::from_fen("1k3r2/p4p2/n1Q5/P5p1/3b3p/3B3P/P4PP1/2B2RK1 w - - 0 1").unwrap();
        let tt = Arc::new(TranspositionTable::new_mb(16));
        let stop = Arc::new(AtomicBool::new(false));
        let limits = SearchLimits {
            max_depth: 6,
            max_time: Some(Duration::from_secs(15)),
            max_nodes: None,
            multipv: 3,
            threads: 2,
            show_wdl: true,
        };
        let mut infos = Vec::new();
        let res = run_search(&pos, tt, stop, &limits, |s| infos.push(s));
        assert_eq!(
            res.best_move.to_uci(),
            "d3a6",
            "Cheesly Engine should find Bxa6 (+M3) on S5; got {} (lines: {:?})",
            res.best_move.to_uci(),
            res.lines
        );
        assert!(
            infos.iter().any(|l| l.contains("score mate 3")
                && l.contains("multipv 1")
                && l.contains("wdl ")),
            "Expected UCI info line with mate 3, multipv 1, and wdl; got: {:?}",
            infos.last()
        );
        assert_eq!(
            res.lines.len(),
            3,
            "MultiPV 3 should return 3 distinct lines"
        );
    }

    #[test]
    fn finds_mate_in_1_and_mate_in_2_tactics() {
        let tt = Arc::new(TranspositionTable::new_mb(8));

        // Mate in 1: Scholar's mate Qxf7#
        let p1 = Position::from_fen(
            "r1bqkb1r/pppp1ppp/2n2n2/4p2Q/2B1P3/8/PPPP1PPP/RNB1K1NR w KQkq - 4 4",
        )
        .unwrap();
        let r1 = run_search(
            &p1,
            tt.clone(),
            Arc::new(AtomicBool::new(false)),
            &SearchLimits {
                max_depth: 5,
                max_time: Some(Duration::from_secs(2)),
                max_nodes: None,
                multipv: 1,
                threads: 1,
                show_wdl: true,
            },
            |_| {},
        );
        assert_eq!(r1.best_move.to_uci(), "h5f7");

        // Back-rank mate in 2 (doubled rooks on e-file): 1. Re8+ Rxe8 2. Rxe8#
        let p2 = Position::from_fen("3r2k1/5ppp/8/8/8/4R3/5PPP/4R1K1 w - - 0 1").unwrap();
        let r2 = run_search(
            &p2,
            tt.clone(),
            Arc::new(AtomicBool::new(false)),
            &SearchLimits {
                max_depth: 6,
                max_time: Some(Duration::from_secs(2)),
                max_nodes: None,
                multipv: 1,
                threads: 1,
                show_wdl: true,
            },
            |_| {},
        );
        assert_eq!(r2.best_move.to_uci(), "e3e8");

        // Philidor smothered mate in 2: 1. Qg8+ Rxg8 2. Nf7#
        let p3 = Position::from_fen("r4r1k/6pp/7N/8/8/1Q6/6PP/6K1 w - - 0 1").unwrap();
        let r3 = run_search(
            &p3,
            tt.clone(),
            Arc::new(AtomicBool::new(false)),
            &SearchLimits {
                max_depth: 6,
                max_time: Some(Duration::from_secs(5)),
                max_nodes: None,
                multipv: 1,
                threads: 1,
                show_wdl: true,
            },
            |_| {},
        );
        assert_eq!(r3.best_move.to_uci(), "b3g8");

        // WAC.001 (quiet queen sacrifice Qg6!! threatening Qh7# / Nxg6# — now found immediately by depth 6!)
        let wac1 =
            Position::from_fen("2rr3k/pp3pp1/1nnqbN1p/3pN3/2pP4/2P3Q1/PPB4P/R4RK1 w - - 0 1")
                .unwrap();
        let rw1 = run_search(
            &wac1,
            tt,
            Arc::new(AtomicBool::new(false)),
            &SearchLimits {
                max_depth: 6,
                max_time: Some(Duration::from_secs(10)),
                max_nodes: None,
                multipv: 1,
                threads: 1,
                show_wdl: true,
            },
            |_| {},
        );
        assert_eq!(rw1.best_move.to_uci(), "g3g6");
    }

    #[test]
    fn nested_singular_extension_production_fens_never_panic_or_hang() {
        // Exact 3 production FENs that previously triggered `slot = MAX_PLY` nested Singular
        // Extension buffer aliasing under deep MultiPV=3 Lazy SMP searches!
        let tt = Arc::new(TranspositionTable::new_mb(32));
        let fens = [
            "r1bqkbnr/pppp1ppp/2n5/4p3/2B1P3/5N2/PPPP1PPP/RNBQK2R b KQkq - 3 4",
            "r3kb1r/pppq1ppp/8/n2Np1N1/8/8/PPPP1PPP/R1BQK2R b KQkq - 0 6",
            "2kr3b/ppp1pp1p/6pr/8/PP1B2b1/1P6/3PQK2/R1R2B2 b - - 0 1",
        ];
        for fen in fens {
            let pos = Position::from_fen(fen).unwrap();
            let res = run_search(
                &pos,
                tt.clone(),
                Arc::new(AtomicBool::new(false)),
                &SearchLimits {
                    max_depth: 18,
                    max_time: Some(Duration::from_millis(600)),
                    max_nodes: None,
                    multipv: 3,
                    threads: 2,
                    show_wdl: true,
                },
                |_| {},
            );
            assert!(
                !res.best_move.is_none(),
                "must return a legal best move for {fen}"
            );
            assert!(
                res.elapsed_ms < 2500,
                "must respect movetime without stalling on {fen} (took {}ms)",
                res.elapsed_ms
            );
        }
    }

    #[test]
    fn rejects_illegal_fen_where_opponent_king_is_already_in_check() {
        assert!(Position::from_fen("5k2/4P1pp/5K2/8/8/8/8/8 w - - 0 1").is_err());
        assert!(Position::from_fen("6rk/5Npp/8/8/8/7Q/6PP/6K1 w - - 0 1").is_err());
    }

    #[test]
    fn incremental_pawn_and_non_pawn_hashes_and_staged_movegen_are_exact() {
        use crate::movegen::{generate_moves, generate_quiet_moves};
        use crate::types::{Move, MoveList, FLAG_CAPTURE, FLAG_EP_CAPTURE, FLAG_QUIET};
        use std::collections::HashSet;

        // Positions covering en passant, promotions, promo-captures, castling, pins, and endgames
        let fens = [
            "r3k2r/p1ppqpb1/bn2pnp1/3PN3/1p2P3/2N2Q1p/PPPBBPPP/R3K2R w KQkq - 0 1",
            "8/2p5/3p4/KP5r/1R3p1k/8/4P1P1/8 w - - 0 1",
            "rnbqkbnr/ppp1p1pp/8/3pPp2/8/8/PPPP1PPP/RNBQKBNR w KQkq f6 0 3",
            "4k3/1P6/8/8/8/8/6p1/4K3 w - - 0 1",
            "r3k2r/Pppp1ppp/1b3nbN/nP6/BBP1P3/q4N2/Pp1P2PP/R2Q1RK1 w kq - 0 1",
        ];
        for fen in fens {
            let mut pos = Position::from_fen(fen).unwrap();
            assert_eq!(pos.pawn_hash, pos.compute_pawn_hash());
            assert_eq!(pos.non_pawn_hash, pos.compute_non_pawn_hash());

            let mut full = MoveList::new();
            generate_moves(&pos, &mut full, false);

            let mut caps = MoveList::new();
            generate_moves(&pos, &mut caps, true);
            let mut quiets = MoveList::new();
            generate_quiet_moves(&pos, &mut quiets);

            let full_set: HashSet<u16> = (0..full.len).map(|i| full.moves[i].to_u16()).collect();
            let mut staged_set = HashSet::new();
            for i in 0..caps.len {
                let raw = caps.moves[i].to_u16();
                assert!(
                    staged_set.insert(raw),
                    "Duplicate capture/promo move {} on {}",
                    caps.moves[i].to_uci(),
                    fen
                );
            }
            for i in 0..quiets.len {
                let raw = quiets.moves[i].to_u16();
                assert!(
                    staged_set.insert(raw),
                    "Overlap between captures and quiets {} on {}",
                    quiets.moves[i].to_uci(),
                    fen
                );
            }
            assert_eq!(
                full_set, staged_set,
                "Staged movegen (caps U quiets) must equal full movegen on {}",
                fen
            );

            // Every generated move must pass is_pseudo_legal; bogus moves must fail!
            assert!(!pos.is_pseudo_legal(Move::NONE));
            assert!(!pos.is_pseudo_legal(Move::new(0, 0, FLAG_QUIET)));
            assert!(!pos.is_pseudo_legal(Move::new(0, 63, FLAG_EP_CAPTURE)));
            for i in 0..full.len {
                let mv = full.moves[i];
                assert!(
                    pos.is_pseudo_legal(mv),
                    "Generated move {} rejected by is_pseudo_legal on {}",
                    mv.to_uci(),
                    fen
                );
                // Flipping capture <-> quiet flag must be rejected
                if mv.flags() == FLAG_QUIET {
                    assert!(!pos.is_pseudo_legal(Move::new(
                        mv.from_sq(),
                        mv.to_sq(),
                        FLAG_CAPTURE
                    )));
                } else if mv.flags() == FLAG_CAPTURE {
                    assert!(!pos.is_pseudo_legal(Move::new(mv.from_sq(), mv.to_sq(), FLAG_QUIET)));
                }
                if pos.make_move(mv) {
                    assert_eq!(
                        pos.pawn_hash,
                        pos.compute_pawn_hash(),
                        "pawn_hash mismatch after {} on {}",
                        mv.to_uci(),
                        fen
                    );
                    assert_eq!(
                        pos.non_pawn_hash,
                        pos.compute_non_pawn_hash(),
                        "non_pawn_hash mismatch after {} on {}",
                        mv.to_uci(),
                        fen
                    );
                    pos.unmake_move(mv);
                    assert_eq!(pos.pawn_hash, pos.compute_pawn_hash());
                    assert_eq!(pos.non_pawn_hash, pos.compute_non_pawn_hash());
                }
            }
        }
    }
}
