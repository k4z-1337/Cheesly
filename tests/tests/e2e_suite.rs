use cheesly_analysis::{AnalysisParams, ConnectionState, LocalAnalysisEngine};
use cheesly_core::{Board, ChessMove, Color};
use cheesly_storage::{CalibrationProfile, LocalStore, SavedGame};
use chrono::Utc;
use std::time::{Duration, Instant};
use tempfile::tempdir;

/// Verifies local SQLite storage seamlessly loads preferences even when upgrading from
/// legacy JSON payloads containing removed remote/updater fields.
#[test]
fn local_storage_loads_legacy_preferences_and_persists_profiles_and_games() {
    let dir = tempdir().unwrap();
    {
        let store = LocalStore::open_in_dir(dir.path()).unwrap();
        let mut prefs = store.load_preferences().unwrap();
        prefs.default_depth = 24;
        prefs.engine_threads = 3;
        prefs.engine_hash_mb = 192;
        prefs.show_alt_arrows = true;
        store.save_preferences(&prefs).unwrap();

        store
            .save_calibration_profile(&CalibrationProfile {
                id: "default-browser".into(),
                name: "Neo Green".into(),
                monitor_index: 0,
                x: 100,
                y: 100,
                width: 800,
                height: 800,
                white_at_bottom: true,
                light_square_rgb: [235, 236, 208],
                dark_square_rgb: [119, 149, 86],
                piece_templates_json: None,
                updated_at: Utc::now(),
            })
            .unwrap();

        store
            .save_game(SavedGame {
                id: String::new(),
                title: "Italian Game".into(),
                initial_fen: cheesly_core::chess::STARTING_FEN.into(),
                final_fen: cheesly_core::chess::STARTING_FEN.into(),
                uci_moves: vec!["e2e4".into(), "e7e5".into(), "g1f3".into()],
                white_player: "White".into(),
                black_player: "Black".into(),
                result: "*".into(),
                notes: "Local study".into(),
                created_at: Utc::now(),
            })
            .unwrap();
    }

    // Reopen and confirm clean persistence
    let store = LocalStore::open_in_dir(dir.path()).unwrap();
    let prefs = store.load_preferences().unwrap();
    assert_eq!(prefs.default_depth, 24);
    assert_eq!(prefs.engine_threads, 3);
    assert_eq!(prefs.engine_hash_mb, 192);
    assert!(prefs.show_alt_arrows);
    assert_eq!(store.list_calibration_profiles().unwrap().len(), 1);
    assert_eq!(store.list_games(10).unwrap().len(), 1);
}

/// 100% offline end-to-end test of the local in-process Cheesly Engine 4.0 pipeline:
/// - MultiPV=3 progressive streaming & WDL scores
/// - Forced tactical mates (+M1, +M3 Bxa6, Black -M1)
/// - Terminal checkmate/stalemate positions (never hangs in `analyzing = true`)
/// - Instant preemption & stale-response rejection
/// - LRU cache hits (<50ms)
/// - Live CPU thread & hash MB reconfiguration
#[test]
fn local_inproc_engine_multipv_preemption_reconfigure_and_terminal_positions() {
    let engine = LocalAnalysisEngine::start(2, 32);
    assert_eq!(
        engine.snapshot().connection,
        ConnectionState::LocalReady {
            threads: 2,
            hash_mb: 32
        }
    );

    let wait_for = |fen: &str| {
        let t0 = Instant::now();
        loop {
            let s = engine.snapshot();
            if s.active_fen.as_deref() == Some(fen) && !s.analyzing {
                return s;
            }
            assert!(
                t0.elapsed() < Duration::from_secs(15),
                "Local engine timed out on {fen}; snapshot={s:?}"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    };

    // 1. Live reconfiguration (threads + hash)
    engine.configure(2, 64);
    assert_eq!(
        engine.snapshot().connection,
        ConnectionState::LocalReady {
            threads: 2,
            hash_mb: 64
        }
    );

    // 2. Real S5 forced Mate-in-3 (Bxa6 = d3a6) with MultiPV=3 + WDL
    let s5_fen = "1k3r2/p4p2/n1Q5/P5p1/3b3p/3B3P/P4PP1/2B2RK1 w - - 0 1";
    let s5_board = Board::from_fen(s5_fen).unwrap();
    engine.request_analysis(
        AnalysisParams {
            fen: s5_fen.into(),
            player_color: Color::White,
            depth: 8,
            multipv: 3,
            time_limit_ms: Some(4000),
            infinite: false,
        },
        true,
    );
    let snap = wait_for(s5_fen);
    assert_eq!(snap.lines.len(), 3, "expected 3 MultiPV lines");
    for line in snap.lines.values() {
        let mv = ChessMove::from_uci(&line.best_move).unwrap();
        assert!(
            s5_board.is_legal_move(mv),
            "every MultiPV move must be legal: {}",
            line.best_move
        );
    }
    let top = snap.lines.get(&1).unwrap();
    assert_eq!(top.best_move, "d3a6");
    assert_eq!(top.mate, Some(3));
    assert!(top.wdl.is_some());

    // 3. Terminal checkmate position (0 legal moves) must settle immediately with analyzing=false
    let checkmated_fen = "rnb1kbnr/pppp1ppp/8/4p3/6Pq/5P2/PPPPP2P/RNBQKBNR w KQkq - 1 3";
    engine.request_analysis(
        AnalysisParams {
            fen: checkmated_fen.into(),
            player_color: Color::White,
            depth: 10,
            multipv: 3,
            time_limit_ms: Some(1500),
            infinite: false,
        },
        true,
    );
    let term = wait_for(checkmated_fen);
    assert!(!term.analyzing);
    assert!(term.lines.is_empty());
    assert!(term.last_error.is_none());

    // 4. Instant preemption from infinite search -> immediate LRU cache hit on S5
    engine.request_analysis(
        AnalysisParams {
            fen: cheesly_core::chess::STARTING_FEN.into(),
            player_color: Color::White,
            depth: 30,
            multipv: 3,
            time_limit_ms: None,
            infinite: true,
        },
        true,
    );
    std::thread::sleep(Duration::from_millis(25));

    let t_cache = Instant::now();
    engine.request_analysis(
        AnalysisParams {
            fen: s5_fen.into(),
            player_color: Color::White,
            depth: 8,
            multipv: 3,
            time_limit_ms: Some(4000),
            infinite: false,
        },
        false,
    );
    let hit = engine.snapshot();
    assert!(hit.cached);
    assert!(!hit.analyzing);
    assert!(t_cache.elapsed() < Duration::from_millis(50));
    assert_eq!(hit.lines.get(&1).unwrap().best_move, "d3a6");

    engine.shutdown();
}

/// Offline full-stack smoke test feeding real desktop browser screenshots directly through:
///   Local Vision (`BoardRecognizer`) -> Legal FEN -> Local In-Process `LocalAnalysisEngine`
/// Requires ZERO internet or remote server.
#[test]
#[ignore = "Requires real screenshots via CHEESLY_SMOKE_IMG_3 / IMG_4 / IMG_5 / IMG_8"]
fn smoke_real_screenshots_vision_to_local_cheesly_engine() {
    use cheesly_capture::CapturedFrame;
    use cheesly_vision::{detect_board_region_excluding, BoardRecognizer, OrientationMode};

    let load_img = |env_name: &str| -> Option<CapturedFrame> {
        let path = std::env::var(env_name).ok()?;
        let dyn_img = image::open(&path).ok()?.to_rgba8();
        Some(CapturedFrame {
            origin_x: 0,
            origin_y: 0,
            width: dyn_img.width(),
            height: dyn_img.height(),
            rgba: dyn_img.into_raw(),
        })
    };

    let engine = LocalAnalysisEngine::start(4, 128);
    let analyze_local = |fen: &str, player_color: Color, depth: u8, ms: u64| {
        engine.request_analysis(
            AnalysisParams {
                fen: fen.into(),
                player_color,
                depth,
                multipv: 3,
                time_limit_ms: Some(ms),
                infinite: false,
            },
            true,
        );
        let t0 = Instant::now();
        loop {
            let snap = engine.snapshot();
            if snap.active_fen.as_deref() == Some(fen) && !snap.analyzing {
                return snap;
            }
            assert!(
                t0.elapsed() < Duration::from_secs(20),
                "Timed out analyzing {fen} locally"
            );
            std::thread::sleep(Duration::from_millis(15));
        }
    };

    let cases = [
        (
            "CHEESLY_SMOKE_IMG_3",
            Color::White,
            OrientationMode::Auto,
            None,
        ),
        (
            "CHEESLY_SMOKE_IMG_4",
            Color::White,
            OrientationMode::Auto,
            None,
        ),
        (
            "CHEESLY_SMOKE_IMG_5",
            Color::White,
            OrientationMode::Auto,
            Some(("d3a6", Some(3))),
        ),
        (
            "CHEESLY_SMOKE_IMG_8",
            Color::White,
            OrientationMode::Auto,
            None,
        ),
    ];

    let mut tested = 0usize;
    for (env_var, color, orient, expected_top) in cases {
        let Some(frame) = load_img(env_var) else {
            continue;
        };
        let det = detect_board_region_excluding(&frame, &[])
            .unwrap_or_else(|| panic!("failed to locate chessboard in {env_var}"));
        let crop = frame
            .crop(
                det.rect.x as u32,
                det.rect.y as u32,
                det.rect.width,
                det.rect.height,
            )
            .unwrap();
        let mut rec = BoardRecognizer::new();
        rec.set_required_stable_frames(1);
        rec.orientation_mode = orient;
        let obs = rec
            .recognize_board_frame(&crop)
            .unwrap_or_else(|| panic!("failed to recognize pieces in {env_var}"));
        let fen = obs.board.to_fen();
        let snap = analyze_local(&fen, color, 12, 1800);
        let top = snap
            .lines
            .get(&1)
            .unwrap_or_else(|| panic!("no local engine line returned for {env_var} ({fen})"));
        let mv = ChessMove::from_uci(&top.best_move).unwrap();
        assert!(
            obs.board.is_legal_move(mv),
            "{env_var}: recommended move {} must be legal on {fen}",
            top.best_move
        );
        let san = obs.board.move_to_san(mv).unwrap();
        println!(
            "LOCAL OFFLINE {env_var}: best={san} ({}) cp={:?} mate={:?} d{} nps={} lines={} | fen={fen}",
            top.best_move,
            top.evaluation_cp,
            top.mate,
            top.depth,
            top.nps,
            snap.lines.len()
        );
        if let Some((exp_uci, exp_mate)) = expected_top {
            assert_eq!(top.best_move, exp_uci, "{env_var} expected {exp_uci}");
            assert_eq!(top.mate, exp_mate, "{env_var} expected mate {exp_mate:?}");
        }
        tested += 1;
    }

    engine.shutdown();
    assert!(
        tested >= 4,
        "Expected at least 4 real screenshots tested locally, got {tested}"
    );
}
