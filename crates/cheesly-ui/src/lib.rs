use cheesly_analysis::{
    AnalysisParams, ConnectionState, LiveAnalysisSnapshot, RemoteAnalysisClient,
};
use cheesly_capture::{
    capture_region, get_cursor_pos, ArrowPhase, BoardOverlay, CaptureRect, OverlayArrow,
};
use cheesly_core::{
    Board, ChessMove, Color, PieceKind, PublicClientConfig, ReleaseChannel, Square, APP_NAME,
    APP_VERSION, TARGET_PLATFORM,
};
use cheesly_protocol::{AnalysisLine, SignedUpdateManifest, WdlScore};
use cheesly_storage::{
    AuthSession, CalibrationProfile, CustomTheme, LocalStore, UpdateStateRecord, UserPreferences,
};
use cheesly_updater::{consume_rollback_notice, UpdateConfig, UpdateManager, UpdateProgress};
use cheesly_vision::{
    calibrate_from_starting_board, find_board_across_open_windows, is_still_chessboard,
    BoardRecognizer, OrientationMode, VisionTemplateSet,
};
use chrono::Utc;
use egui::{Color32, Pos2, Rect, RichText, Sense, Stroke, Vec2};
use parking_lot::{Mutex, RwLock};
use semver::Version;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use uuid::Uuid;

#[derive(Debug, Clone, PartialEq, Eq)]
struct MoveHistoryEntry {
    color: Color,
    san: String,
    uci: String,
    fen_after: String,
}

#[derive(Debug, Clone)]
struct VisionSharedState {
    active_rect: Option<CaptureRect>,
    source_label: Option<String>,
    player_color: Color,
    board_white_at_bottom: bool,
    last_fen: Option<String>,
    last_board: Board,
    last_move_uci: Option<String>,
    status_message: String,
    capture_fps: f32,
    fen_generation: u64,
    force_rescan: bool,
    learned_templates_to_save: Option<(CaptureRect, VisionTemplateSet)>,
}

#[derive(Serialize)]
struct DeviceSessionReq {
    device_id: String,
    client_version: String,
}

#[derive(Deserialize)]
struct DeviceSessionResp {
    access_token: String,
}

pub struct CheeslyApp {
    rt: tokio::runtime::Handle,
    public_config: PublicClientConfig,
    store: Arc<LocalStore>,
    prefs: UserPreferences,
    theme: CustomTheme,
    update_state: UpdateStateRecord,

    // Remote Cheesly Engine WS client (strictly remote-only, never bundles or falls back to a local engine)
    analysis: RemoteAnalysisClient,

    // Player color & live screen watcher state (strictly local RAM)
    player_color: Color,
    user_picked_color: bool,
    awaiting_first_lock: bool,
    capture_running: Arc<AtomicBool>,
    vision_state: Arc<RwLock<VisionSharedState>>,
    recognizer: Arc<Mutex<BoardRecognizer>>,
    manual_pick_top_left: Option<(i32, i32)>,

    // Compact UI state
    show_settings: bool,
    show_mini_board: bool,
    display_board: Board,
    board_white_at_bottom: bool,
    last_move_seen: Option<String>,
    last_processed_gen: u64,
    last_auth_rebootstrap: Option<Instant>,
    last_win_chance_pct: Option<f32>,

    // On-board click-through arrow overlay (excluded from BitBlt capture via WDA_EXCLUDEFROMCAPTURE)
    board_overlay: BoardOverlay,
    anim_epoch: Instant,
    hud_last_phase: Option<ArrowPhase>,
    hud_last_move: Option<String>,
    hud_lock_in_at: Option<Instant>,

    // Auto-scrolling move history (bottom = latest move)
    move_history: Vec<MoveHistoryEntry>,
    history_follow_bottom: bool,
    history_at_bottom: bool,
    history_jump_to_bottom: bool,
    history_unread_count: usize,

    // Automatic updates state
    update_progress: Arc<RwLock<UpdateProgress>>,
    latest_manifest: Arc<Mutex<Option<SignedUpdateManifest>>>,
    pending_apply_on_exit: bool,
    last_bg_update_check: Instant,
    rollback_banner: Option<String>,
    toast: Option<(String, Instant)>,
}

impl CheeslyApp {
    pub fn new(
        rt: tokio::runtime::Handle,
        public_config: PublicClientConfig,
        store: Arc<LocalStore>,
    ) -> Self {
        let mut prefs = store.load_preferences().unwrap_or_default();
        let mut prefs_dirty = false;
        if !prefs.accepted_permitted_use {
            prefs.always_on_top = true;
            prefs.accepted_permitted_use = true;
            prefs_dirty = true;
        }
        if !prefs.arrow_default_migrated {
            prefs.always_on_top = true;
            prefs.show_board_overlay = true;
            prefs.arrow_default_migrated = true;
            prefs_dirty = true;
        }
        if prefs_dirty {
            let _ = store.save_preferences(&prefs);
        }
        let theme = store.load_theme().unwrap_or_default();
        let mut update_state = store.load_update_state().unwrap_or_default();
        let calibration_profiles = store.list_calibration_profiles().unwrap_or_default();

        let rollback_banner = consume_rollback_notice(store.data_dir());
        if let Some(ref notice) = rollback_banner {
            update_state.last_rollback_notice = Some(notice.clone());
            let _ = store.save_update_state(&update_state);
        }

        let saved_session = store.load_auth_session().unwrap_or(None);
        let initial_token = saved_session.as_ref().map(|s| s.access_token.clone());
        let analysis =
            RemoteAnalysisClient::start(public_config.websocket_url.clone(), initial_token, &rt);

        let start_board = Board::starting_position();
        let recognizer = Arc::new(Mutex::new(BoardRecognizer::new()));
        if let Some(first) = calibration_profiles.first() {
            if let Some(ref tpl_json) = first.piece_templates_json {
                if let Ok(tset) = serde_json::from_str::<VisionTemplateSet>(tpl_json) {
                    recognizer.lock().templates = Some(tset);
                }
            }
        }

        let vision_state = Arc::new(RwLock::new(VisionSharedState {
            active_rect: None,
            source_label: None,
            player_color: Color::White,
            board_white_at_bottom: true,
            // MUST start as None so the very first detected board ALWAYS triggers remote Cheesly Engine!
            last_fen: None,
            last_board: start_board.clone(),
            last_move_uci: None,
            status_message: "Pick your color, then press Start".into(),
            capture_fps: prefs.capture_fps.max(2.5),
            fen_generation: 0,
            force_rescan: false,
            learned_templates_to_save: None,
        }));

        let app = Self {
            rt,
            public_config,
            store,
            prefs,
            theme,
            update_state,
            analysis,
            player_color: Color::White,
            user_picked_color: false,
            awaiting_first_lock: false,
            capture_running: Arc::new(AtomicBool::new(false)),
            vision_state,
            recognizer,
            manual_pick_top_left: None,
            show_settings: false,
            show_mini_board: false,
            display_board: start_board,
            board_white_at_bottom: true,
            last_move_seen: None,
            last_processed_gen: 0,
            last_auth_rebootstrap: None,
            last_win_chance_pct: None,
            board_overlay: BoardOverlay::new(),
            anim_epoch: Instant::now(),
            hud_last_phase: None,
            hud_last_move: None,
            hud_lock_in_at: None,
            move_history: Vec::new(),
            history_follow_bottom: true,
            history_at_bottom: true,
            history_jump_to_bottom: false,
            history_unread_count: 0,
            update_progress: Arc::new(RwLock::new(UpdateProgress::Idle)),
            latest_manifest: Arc::new(Mutex::new(None)),
            pending_apply_on_exit: false,
            last_bg_update_check: Instant::now(),
            rollback_banner,
            toast: None,
        };

        let needs_fresh_session = match &saved_session {
            None => true,
            Some(sess) => (Utc::now() - sess.saved_at).num_hours() >= 12,
        };
        if needs_fresh_session {
            app.bootstrap_device_session(saved_session);
        }
        if app.prefs.auto_check_updates {
            app.trigger_update_check(app.prefs.auto_download_updates);
        }

        app
    }

    fn bootstrap_device_session(&self, existing: Option<AuthSession>) {
        let device_id = existing
            .as_ref()
            .map(|s| s.user_id.clone())
            .filter(|id| Uuid::parse_str(id).is_ok())
            .unwrap_or_else(|| Uuid::new_v4().to_string());
        let api_base = self.public_config.api_base_url.clone();
        let store = self.store.clone();
        let analysis = self.analysis.clone();

        self.rt.spawn(async move {
            let client = reqwest::Client::builder()
                .user_agent(format!("Cheesly-Client/{APP_VERSION}"))
                .timeout(Duration::from_secs(15))
                .build()
                .unwrap_or_else(|_| reqwest::Client::new());
            let url = format!("{api_base}/api/v1/auth/device");
            for attempt in 0..5u32 {
                if attempt > 0 {
                    tokio::time::sleep(Duration::from_secs(1u64 << attempt.min(3))).await;
                }
                if let Ok(resp) = client
                    .post(&url)
                    .json(&DeviceSessionReq {
                        device_id: device_id.clone(),
                        client_version: APP_VERSION.to_string(),
                    })
                    .send()
                    .await
                {
                    if resp.status().is_success() {
                        if let Ok(data) = resp.json::<DeviceSessionResp>().await {
                            let sess = AuthSession {
                                access_token: data.access_token.clone(),
                                user_id: device_id,
                                email: "desktop-client".into(),
                                display_name: "Cheesly Desktop".into(),
                                role: "desktop_client".into(),
                                saved_at: Utc::now(),
                            };
                            let _ = store.save_auth_session(&sess);
                            analysis.set_auth_token(Some(data.access_token));
                            return;
                        }
                    }
                }
            }
        });
    }

    fn flip_turn_synced(&mut self) {
        let mut flipped = self.display_board.clone();
        flipped.side_to_move = flipped.side_to_move.opposite();
        if Board::from_fen(&flipped.to_fen()).is_err() {
            self.set_toast("Cannot flip turn (king would be left in check).");
            return;
        }
        self.display_board = flipped.clone();
        {
            let mut rec = self.recognizer.lock();
            if rec.flip_turn().is_none() {
                rec.set_known_board(flipped.clone());
            }
        }
        {
            let mut vs = self.vision_state.write();
            vs.last_board = flipped.clone();
            vs.last_fen = Some(flipped.to_fen());
        }
        self.request_analysis_for_board(true);
    }

    fn set_toast(&mut self, msg: impl Into<String>) {
        self.toast = Some((msg.into(), Instant::now()));
    }

    fn save_prefs(&self) {
        let _ = self.store.save_preferences(&self.prefs);
    }

    fn set_player_color(&mut self, color: Color) {
        self.player_color = color;
        self.user_picked_color = true;
        {
            let mut vs = self.vision_state.write();
            vs.player_color = color;
        }
        {
            let mut rec = self.recognizer.lock();
            // Always keep OrientationMode::Auto so flipping the board on Chess.com works regardless of your color!
            rec.orientation_mode = OrientationMode::Auto;
            rec.forced_side_to_move = Some(color);
        }
        if self.capture_running.load(Ordering::Relaxed) {
            self.request_analysis_for_board(true);
        }
    }

    fn start_watching(&mut self) {
        if self.capture_running.swap(true, Ordering::SeqCst) {
            return;
        }
        self.awaiting_first_lock = true;
        self.last_move_seen = None;
        self.last_win_chance_pct = None;
        self.hud_last_move = None;
        self.hud_last_phase = None;
        self.move_history.clear();
        self.history_follow_bottom = true;
        self.history_at_bottom = true;
        self.history_unread_count = 0;
        {
            let mut vs = self.vision_state.write();
            vs.player_color = self.player_color;
            vs.last_fen = None; // Always emit the first recognized position immediately!
            vs.last_move_uci = None;
            vs.force_rescan = true;
            vs.status_message = "Scanning open browsers for chessboard...".into();
        }
        {
            let mut rec = self.recognizer.lock();
            rec.orientation_mode = OrientationMode::Auto;
            rec.forced_side_to_move = Some(self.player_color);
            rec.reset_game();
        }

        let running = self.capture_running.clone();
        let vstate = self.vision_state.clone();
        let recognizer = self.recognizer.clone();

        std::thread::spawn(move || {
            let mut board_gone_streak = 0u8;
            let mut unrecognized_streak = 0u32;
            let mut last_warn_log: Option<Instant> = None;
            while running.load(Ordering::Relaxed) {
                let (mut rect_opt, fps, player_color, need_rescan) = {
                    let mut vs = vstate.write();
                    let rescan = vs.force_rescan;
                    vs.force_rescan = false;
                    (
                        vs.active_rect,
                        vs.capture_fps.clamp(1.5, 5.0),
                        vs.player_color,
                        rescan,
                    )
                };

                if rect_opt.is_none() || need_rescan {
                    vstate.write().status_message = "Scanning open browsers...".into();
                    if let Some((detected, label)) = find_board_across_open_windows() {
                        let short_label = shorten_window_title(&label);
                        let mut vs = vstate.write();
                        vs.active_rect = Some(detected.rect);
                        vs.source_label = Some(short_label.clone());
                        vs.status_message = format!(
                            "Locked: {short_label} ({}x{})",
                            detected.rect.width, detected.rect.height
                        );
                        rect_opt = Some(detected.rect);
                        board_gone_streak = 0;
                    } else {
                        vstate.write().status_message =
                            "No board visible - open Chess.com in any browser".into();
                        std::thread::sleep(Duration::from_millis(650));
                        continue;
                    }
                }

                if let Some(rect) = rect_opt {
                    match capture_region(rect) {
                        Ok(frame) => {
                            // Only unlock rect if the 8x8 chessboard moved/scrolled/disappeared;
                            // preserve `recognizer`'s `last_stable_board` & `last_patches` so
                            // Alt-Tabbing or scrolling back to the same game keeps 100% continuity!
                            if !is_still_chessboard(&frame) {
                                board_gone_streak = board_gone_streak.saturating_add(1);
                                if board_gone_streak >= 4 {
                                    board_gone_streak = 0;
                                    let mut vs = vstate.write();
                                    vs.active_rect = None;
                                    vs.status_message =
                                        "Board moved - rescanning browser...".into();
                                }
                                std::thread::sleep(Duration::from_millis(300));
                                continue;
                            }
                            board_gone_streak = 0;

                            let mut rec = recognizer.lock();
                            rec.orientation_mode = OrientationMode::Auto;
                            rec.forced_side_to_move = Some(player_color);

                            if let Some(out) = rec.recognize_board_frame(&frame) {
                                unrecognized_streak = 0;
                                let mut vs = vstate.write();
                                let changed = vs.last_fen.as_deref() != Some(out.fen.as_str());
                                vs.board_white_at_bottom = out.white_at_bottom;
                                vs.last_board = out.board;
                                if let Some(mv) = out.last_move_uci {
                                    vs.last_move_uci = Some(mv);
                                }
                                if out.auto_calibrated {
                                    if let Some(ref tset) = rec.templates {
                                        vs.learned_templates_to_save = Some((rect, tset.clone()));
                                    }
                                }
                                let src =
                                    vs.source_label.as_deref().unwrap_or("Browser").to_string();
                                vs.status_message =
                                    format!("Watching {src} ({}x{})", rect.width, rect.height);
                                if changed {
                                    tracing::info!(
                                        white_bottom = out.white_at_bottom,
                                        last_move = ?vs.last_move_uci,
                                        fen = %out.fen,
                                        "Vision recognized board position"
                                    );
                                    vs.last_fen = Some(out.fen);
                                    vs.fen_generation = vs.fen_generation.wrapping_add(1);
                                }
                            } else {
                                unrecognized_streak = unrecognized_streak.saturating_add(1);
                                if unrecognized_streak >= 6
                                    && last_warn_log
                                        .map(|t| t.elapsed() >= Duration::from_secs(5))
                                        .unwrap_or(true)
                                {
                                    last_warn_log = Some(Instant::now());
                                    tracing::warn!(
                                        rect_w = rect.width,
                                        rect_h = rect.height,
                                        streak = unrecognized_streak,
                                        reason = rec.last_reject_reason().unwrap_or("unknown"),
                                        "Locked board frame unrecognized"
                                    );
                                }
                            }
                        }
                        Err(e) => {
                            let mut vs = vstate.write();
                            vs.status_message = format!("Capture error: {e}");
                            vs.active_rect = None;
                        }
                    }
                }

                let sleep_ms = (1000.0 / fps) as u64;
                std::thread::sleep(Duration::from_millis(sleep_ms.clamp(200, 900)));
            }
            vstate.write().status_message = "Stopped".into();
        });
    }

    fn stop_watching(&mut self) {
        self.capture_running.store(false, Ordering::SeqCst);
        self.analysis.cancel_active();
        self.board_overlay.clear();
    }

    fn request_analysis_for_board(&mut self, force: bool) {
        let params = AnalysisParams {
            fen: self.display_board.to_fen(),
            player_color: self.player_color,
            depth: self.prefs.default_depth,
            multipv: self.prefs.default_multipv,
            time_limit_ms: Some(self.prefs.default_time_limit_ms),
            infinite: self.prefs.infinite_analysis,
            engine: Some("cheesly".to_string()),
        };
        self.analysis.request_analysis(params, force);
    }

    fn calibrate_now(&mut self) {
        let rect_opt = self.vision_state.read().active_rect;
        let rect = match rect_opt {
            Some(r) => r,
            None => match find_board_across_open_windows() {
                Some((det, lbl)) => {
                    let mut vs = self.vision_state.write();
                    vs.active_rect = Some(det.rect);
                    vs.source_label = Some(shorten_window_title(&lbl));
                    det.rect
                }
                None => {
                    self.set_toast("Open a Chess.com starting board first.");
                    return;
                }
            },
        };
        let white_bottom = self.player_color == Color::White;
        match capture_region(rect) {
            Ok(frame) => {
                let tset = calibrate_from_starting_board(&frame, white_bottom, "Browser Theme");
                self.persist_template_profile(rect, &tset);
                self.recognizer.lock().templates = Some(tset);
                self.set_toast("Saved 12 piece templates for this board theme.");
            }
            Err(e) => self.set_toast(format!("Calibration error: {e}")),
        }
    }

    fn persist_template_profile(&self, rect: CaptureRect, tset: &VisionTemplateSet) {
        let profile = CalibrationProfile {
            id: "default-browser".into(),
            name: tset.theme_label.clone(),
            monitor_index: 0,
            x: rect.x,
            y: rect.y,
            width: rect.width,
            height: rect.height,
            white_at_bottom: self.player_color == Color::White,
            light_square_rgb: tset.light_square_rgb,
            dark_square_rgb: tset.dark_square_rgb,
            piece_templates_json: serde_json::to_string(tset).ok(),
            updated_at: Utc::now(),
        };
        let _ = self.store.save_calibration_profile(&profile);
    }

    fn current_update_config(&self) -> UpdateConfig {
        UpdateConfig {
            update_base_url: self.public_config.update_base_url.clone(),
            trusted_keys: self.public_config.trusted_public_keys.clone(),
            channel: self.prefs.release_channel,
            platform: TARGET_PLATFORM.to_string(),
            installed_version: Version::parse(APP_VERSION)
                .unwrap_or_else(|_| Version::new(1, 0, 0)),
            data_dir: self.store.data_dir().to_path_buf(),
            require_https: true,
            require_authenticode: self.prefs.require_authenticode,
        }
    }

    fn trigger_update_check(&self, auto_download: bool) {
        let cfg = self.current_update_config();
        let last_seq = self.update_state.last_seen_sequence;
        let progress = self.update_progress.clone();
        let latest = self.latest_manifest.clone();
        let store = self.store.clone();
        *progress.write() = UpdateProgress::Checking;

        self.rt.spawn(async move {
            let mgr = match UpdateManager::new(cfg) {
                Ok(m) => m,
                Err(e) => {
                    *progress.write() = UpdateProgress::Error(e.to_string());
                    return;
                }
            };
            match mgr.check_for_updates(last_seq).await {
                Ok(Some(signed)) => {
                    let ver = signed.manifest.version.clone();
                    let seq = signed.manifest.sequence;
                    *latest.lock() = Some(signed.clone());
                    let mut st = store.load_update_state().unwrap_or_default();
                    st.last_checked_at = Some(Utc::now());
                    st.latest_available_version = Some(ver.clone());
                    st.last_seen_sequence = st.last_seen_sequence.max(seq);
                    st.last_error = None;
                    let _ = store.save_update_state(&st);

                    if auto_download {
                        let p_clone = progress.clone();
                        let v_clone = ver.clone();
                        match mgr
                            .download_and_stage(&signed, move |dl, total| {
                                *p_clone.write() = UpdateProgress::Downloading {
                                    version: v_clone.clone(),
                                    downloaded_bytes: dl,
                                    total_bytes: total,
                                };
                            })
                            .await
                        {
                            Ok(staged_dir) => {
                                st.staged_version = Some(ver.clone());
                                st.staged_dir = Some(staged_dir.display().to_string());
                                let _ = store.save_update_state(&st);
                                *progress.write() = UpdateProgress::StagedReady {
                                    version: ver,
                                    staged_dir,
                                    manifest: signed,
                                };
                            }
                            Err(e) => {
                                st.last_error = Some(e.to_string());
                                let _ = store.save_update_state(&st);
                                *progress.write() = UpdateProgress::Error(e.to_string());
                            }
                        }
                    } else {
                        *progress.write() = UpdateProgress::Available(signed);
                    }
                }
                Ok(None) => {
                    let mut st = store.load_update_state().unwrap_or_default();
                    st.last_checked_at = Some(Utc::now());
                    st.last_error = None;
                    let _ = store.save_update_state(&st);
                    *progress.write() = UpdateProgress::UpToDate;
                }
                Err(e) => {
                    let mut st = store.load_update_state().unwrap_or_default();
                    st.last_checked_at = Some(Utc::now());
                    st.last_error = Some(e.to_string());
                    let _ = store.save_update_state(&st);
                    *progress.write() = UpdateProgress::Error(e.to_string());
                }
            }
        });
    }

    fn apply_staged_update_and_restart(&mut self, ctx: &egui::Context) {
        if self.analysis.snapshot().analyzing {
            self.set_toast("Stop watching before restarting to update.");
            return;
        }
        let st = self.store.load_update_state().unwrap_or_default();
        let (Some(staged_dir_str), Some(new_ver)) =
            (st.staged_dir.clone(), st.staged_version.clone())
        else {
            return;
        };
        let staged_dir = PathBuf::from(&staged_dir_str);
        if !UpdateManager::is_staged_valid(&staged_dir) {
            return;
        }
        let Ok(cur_exe) = std::env::current_exe() else {
            return;
        };
        let Some(app_dir) = cur_exe.parent() else {
            return;
        };
        let target_exe_name = cur_exe
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| "cheesly.exe".into());

        if let Ok(mgr) = UpdateManager::new(self.current_update_config()) {
            match mgr.spawn_updater_and_apply(app_dir, &target_exe_name, &staged_dir, &new_ver) {
                Ok(backup_dir) => {
                    let mut updated_st = st;
                    updated_st.previous_version = Some(APP_VERSION.to_string());
                    updated_st.previous_backup_dir = Some(backup_dir.display().to_string());
                    let _ = self.store.save_update_state(&updated_st);
                    self.pending_apply_on_exit = true;
                    self.capture_running.store(false, Ordering::Relaxed);
                    self.analysis.shutdown();
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
                Err(e) => {
                    *self.update_progress.write() = UpdateProgress::Error(e.to_string());
                }
            }
        }
    }

    fn classify_arrow_phase(&self, top: &AnalysisLine, analyzing: bool) -> ArrowPhase {
        let sign = if self.player_color == Color::White {
            1
        } else {
            -1
        };
        if let Some(m) = top.mate {
            if m * sign > 0 {
                return ArrowPhase::Checkmate;
            }
        }
        if !analyzing {
            ArrowPhase::Finalized
        } else {
            ArrowPhase::Thinking
        }
    }

    fn format_score_for_player(&self, cp: Option<i32>, mate: Option<i32>) -> (String, Color32) {
        let sign = if self.player_color == Color::White {
            1
        } else {
            -1
        };
        if let Some(m) = mate {
            let pm = m * sign;
            if pm > 0 {
                (format!("+M{pm}"), Color32::from_rgb(250, 204, 21))
            } else {
                (format!("-M{}", pm.abs()), Color32::from_rgb(248, 113, 113))
            }
        } else if let Some(c) = cp {
            let pcp = (c * sign) as f32 / 100.0;
            let col = if pcp > 0.35 {
                Color32::from_rgb(74, 222, 128)
            } else if pcp < -0.35 {
                Color32::from_rgb(248, 113, 113)
            } else {
                Color32::from_rgb(226, 232, 240)
            };
            (format!("{pcp:+.2}"), col)
        } else {
            ("0.00".into(), Color32::GRAY)
        }
    }

    fn render_horizontal_eval_bar(&self, ui: &mut egui::Ui, win_chance_pct: f32) {
        let w = ui.available_width();
        let h = 10.0;
        let (rect, _) = ui.allocate_exact_size(Vec2::new(w, h), Sense::hover());
        let painter = ui.painter_at(rect);

        let your_frac = (win_chance_pct / 100.0).clamp(0.02, 0.98);
        let fill_col = if win_chance_pct >= 99.5 {
            Color32::from_rgb(250, 204, 21)
        } else if win_chance_pct >= 55.0 {
            Color32::from_rgb(74, 222, 128)
        } else if win_chance_pct <= 40.0 {
            Color32::from_rgb(248, 113, 113)
        } else {
            Color32::from_rgb(129, 182, 76)
        };

        let split_x = rect.min.x + w * your_frac;
        let left_r = Rect::from_min_max(rect.min, Pos2::new(split_x, rect.max.y));
        let right_r = Rect::from_min_max(Pos2::new(split_x, rect.min.y), rect.max);
        painter.rect_filled(left_r, 2.0, fill_col);
        painter.rect_filled(right_r, 2.0, Color32::from_rgb(48, 52, 58));
        painter.line_segment(
            [
                Pos2::new(rect.center().x, rect.min.y),
                Pos2::new(rect.center().x, rect.max.y),
            ],
            Stroke::new(1.0_f32, Color32::from_rgb(140, 148, 160)),
        );
    }

    fn render_optional_mini_board(
        &self,
        ui: &mut egui::Ui,
        snap: &LiveAnalysisSnapshot,
        side_px: f32,
    ) {
        let white_at_bottom = self.board_white_at_bottom;
        let (rect, _) = ui.allocate_exact_size(Vec2::splat(side_px), Sense::hover());
        let painter = ui.painter_at(rect);
        let sq_px = side_px / 8.0;

        let light_col = Color32::from_rgb(
            self.theme.light_square_rgb[0],
            self.theme.light_square_rgb[1],
            self.theme.light_square_rgb[2],
        );
        let dark_col = Color32::from_rgb(
            self.theme.dark_square_rgb[0],
            self.theme.dark_square_rgb[1],
            self.theme.dark_square_rgb[2],
        );

        let square_center = |sq: Square| -> Pos2 {
            let (col, row) = if white_at_bottom {
                (sq.file() as f32, (7 - sq.rank()) as f32)
            } else {
                ((7 - sq.file()) as f32, sq.rank() as f32)
            };
            Pos2::new(
                rect.min.x + (col + 0.5) * sq_px,
                rect.min.y + (row + 0.5) * sq_px,
            )
        };

        for row in 0..8u8 {
            for col in 0..8u8 {
                let is_light = (row + col) % 2 == 0;
                let sq_rect = Rect::from_min_size(
                    Pos2::new(
                        rect.min.x + col as f32 * sq_px,
                        rect.min.y + row as f32 * sq_px,
                    ),
                    Vec2::splat(sq_px),
                );
                painter.rect_filled(sq_rect, 0.0, if is_light { light_col } else { dark_col });
                let (file, rank) = if white_at_bottom {
                    (col, 7 - row)
                } else {
                    (7 - col, row)
                };
                if let Some(piece) = self.display_board.get(Square(rank * 8 + file)) {
                    let fg = match piece.color {
                        Color::White => Color32::WHITE,
                        Color::Black => Color32::from_rgb(18, 18, 22),
                    };
                    let font = egui::FontId::proportional(sq_px * 0.68);
                    painter.text(
                        sq_rect.center(),
                        egui::Align2::CENTER_CENTER,
                        piece.unicode_symbol(),
                        font,
                        fg,
                    );
                }
            }
        }
        let current_fen = self.display_board.to_fen();
        if let Some(top) = snap.lines.get(&1) {
            if snap.active_fen.as_deref() == Some(current_fen.as_str()) {
                if let Ok(top_mv) = ChessMove::from_uci(&top.best_move) {
                    if self.display_board.is_legal_move(top_mv) {
                        let phase = self.classify_arrow_phase(top, snap.analyzing);
                        let t = self.anim_epoch.elapsed().as_secs_f32();
                        let lock_t = self
                            .hud_lock_in_at
                            .map(|ts| (ts.elapsed().as_secs_f32() / 0.55).clamp(0.0, 1.0))
                            .unwrap_or(1.0);
                        let mut seen_pairs: Vec<(Square, Square)> = vec![(top_mv.from, top_mv.to)];
                        let mut alt_draws: Vec<(ChessMove, ArrowPhase)> = Vec::new();
                        if self.prefs.show_alt_arrows
                            && (!snap.analyzing || top.depth >= 6 || top.mate.is_some())
                        {
                            for &(rank, alt_phase) in
                                &[(2u8, ArrowPhase::Alternate2), (3u8, ArrowPhase::Alternate3)]
                            {
                                if let Some(alt_line) = snap.lines.get(&rank) {
                                    if (!snap.analyzing || alt_line.depth >= 6)
                                        && should_show_alt_arrow(self.player_color, top, alt_line)
                                    {
                                        if let Ok(amv) = ChessMove::from_uci(&alt_line.best_move) {
                                            if self.display_board.is_legal_move(amv)
                                                && !seen_pairs.contains(&(amv.from, amv.to))
                                            {
                                                seen_pairs.push((amv.from, amv.to));
                                                alt_draws.push((amv, alt_phase));
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        // Paint bottom-to-top (#3 purple -> #2 blue -> #1 primary on top)
                        for (amv, aphase) in alt_draws.into_iter().rev() {
                            draw_fancy_arrow(
                                &painter,
                                square_center(amv.from),
                                square_center(amv.to),
                                sq_px,
                                aphase,
                                t,
                                1.0,
                            );
                        }
                        draw_fancy_arrow(
                            &painter,
                            square_center(top_mv.from),
                            square_center(top_mv.to),
                            sq_px,
                            phase,
                            t,
                            lock_t,
                        );
                    }
                }
            }
        }
    }

    fn render_settings_panel(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        snap: &LiveAnalysisSnapshot,
    ) {
        ui.separator();
        ui.horizontal(|ui| {
            ui.label(RichText::new("Settings & Updates").strong());
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.small_button("Done").clicked() {
                    self.show_settings = false;
                }
            });
        });

        ui.horizontal(|ui| {
            ui.label("Depth:");
            if ui
                .add(egui::Slider::new(&mut self.prefs.default_depth, 10..=30))
                .changed()
            {
                self.save_prefs();
            }
        });
        ui.horizontal(|ui| {
            ui.label("Lines:");
            if ui
                .add(egui::Slider::new(&mut self.prefs.default_multipv, 1..=5))
                .changed()
            {
                self.save_prefs();
            }
        });
        if ui
            .checkbox(
                &mut self.prefs.show_board_overlay,
                "Draw next move arrow over live board",
            )
            .changed()
        {
            self.save_prefs();
            if !self.prefs.show_board_overlay {
                self.board_overlay.clear();
            }
        }
        if ui
            .add_enabled(
                self.prefs.show_board_overlay,
                egui::Checkbox::new(
                    &mut self.prefs.show_alt_arrows,
                    "Show alternate move arrows (#2 blue, #3 purple)",
                ),
            )
            .changed()
        {
            if self.prefs.show_alt_arrows && self.prefs.default_multipv < 3 {
                self.prefs.default_multipv = 3;
                self.request_analysis_for_board(true);
            }
            self.save_prefs();
        }
        ui.checkbox(&mut self.show_mini_board, "Show mini preview board");

        ui.horizontal_wrapped(|ui| {
            if ui.small_button("Rescan Board").clicked() {
                let mut vs = self.vision_state.write();
                vs.force_rescan = true;
                vs.last_fen = None;
                self.recognizer.lock().reset_game();
            }
            if ui.small_button("Flip Turn").clicked() {
                self.flip_turn_synced();
            }
            if ui.small_button("Calibrate Start").clicked() {
                self.calibrate_now();
            }
            if ui
                .small_button("Open Logs")
                .on_hover_text("Open local debug log folder")
                .clicked()
            {
                let log_dir = self.store.data_dir().join("logs");
                let _ = std::fs::create_dir_all(&log_dir);
                #[cfg(windows)]
                {
                    let _ = std::process::Command::new("explorer.exe")
                        .arg(&log_dir)
                        .spawn();
                }
                self.set_toast(format!("Logs: {}", log_dir.display()));
            }
        });

        ui.horizontal_wrapped(|ui| {
            if ui.small_button("Pick Top-Left").clicked() {
                if let Some(pos) = get_cursor_pos() {
                    self.manual_pick_top_left = Some(pos);
                    self.set_toast(format!("Top-left set ({}, {})", pos.0, pos.1));
                }
            }
            if ui.small_button("Pick Bottom-Right").clicked() {
                if let (Some((x1, y1)), Some((x2, y2))) =
                    (self.manual_pick_top_left, get_cursor_pos())
                {
                    let side = (x2 - x1)
                        .unsigned_abs()
                        .min((y2 - y1).unsigned_abs())
                        .max(64);
                    let mut vs = self.vision_state.write();
                    vs.active_rect = Some(CaptureRect {
                        x: x1.min(x2),
                        y: y1.min(y2),
                        width: side,
                        height: side,
                    });
                    vs.source_label = Some("Manual".into());
                    vs.last_fen = None;
                }
            }
        });

        ui.separator();
        let st = self.store.load_update_state().unwrap_or_default();
        let prog = self.update_progress.read().clone();
        ui.horizontal(|ui| {
            ui.label(RichText::new(format!("Updates (v{APP_VERSION})")).strong());
            let mut ch = self.prefs.release_channel;
            egui::ComboBox::from_id_salt("upd_ch")
                .width(86.0)
                .selected_text(ch.as_str())
                .show_ui(ui, |ui| {
                    for &c in ReleaseChannel::all() {
                        ui.selectable_value(&mut ch, c, c.as_str());
                    }
                });
            if ch != self.prefs.release_channel {
                self.prefs.release_channel = ch;
                self.save_prefs();
                self.trigger_update_check(self.prefs.auto_download_updates);
            }
            if ui.small_button("Check").clicked() {
                self.trigger_update_check(true);
            }
        });

        match &prog {
            UpdateProgress::Checking => {
                ui.label(RichText::new("Checking signed manifest...").small());
            }
            UpdateProgress::UpToDate => {
                ui.label(
                    RichText::new("Up to date.")
                        .small()
                        .color(Color32::from_rgb(74, 222, 128)),
                );
            }
            UpdateProgress::Downloading {
                version,
                downloaded_bytes,
                total_bytes,
            } => {
                let frac = if *total_bytes > 0 {
                    (*downloaded_bytes as f32 / *total_bytes as f32).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                ui.add(egui::ProgressBar::new(frac).text(format!("v{version}")));
            }
            UpdateProgress::StagedReady { version, .. } => {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(format!("v{version} ready"))
                            .small()
                            .color(Color32::from_rgb(74, 222, 128)),
                    );
                    if ui
                        .add_enabled(
                            !snap.analyzing,
                            egui::Button::new("Restart & Update").small(),
                        )
                        .clicked()
                    {
                        self.apply_staged_update_and_restart(ctx);
                    }
                });
            }
            UpdateProgress::Error(e) => {
                ui.label(
                    RichText::new(format!("Error: {e}"))
                        .small()
                        .color(Color32::from_rgb(248, 113, 113)),
                );
            }
            _ => {}
        }

        if let (Some(prev_ver), Some(prev_dir)) = (st.previous_version, st.previous_backup_dir) {
            let p = PathBuf::from(&prev_dir);
            if p.is_dir()
                && ui
                    .small_button(format!("Rollback to v{prev_ver}"))
                    .clicked()
            {
                if let Ok(cur_exe) = std::env::current_exe() {
                    if let Some(app_dir) = cur_exe.parent() {
                        let target_name = cur_exe
                            .file_name()
                            .map(|n| n.to_string_lossy().to_string())
                            .unwrap_or_else(|| "cheesly.exe".into());
                        if let Ok(mgr) = UpdateManager::new(self.current_update_config()) {
                            if mgr
                                .spawn_manual_rollback(app_dir, &target_name, &p, &prev_ver)
                                .is_ok()
                            {
                                self.pending_apply_on_exit = true;
                                self.capture_running.store(false, Ordering::Relaxed);
                                self.analysis.shutdown();
                                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                            }
                        }
                    }
                }
            }
        }
    }
}

impl eframe::App for CheeslyApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        // Periodic 6-hour automatic update check
        if self.prefs.auto_check_updates
            && self.last_bg_update_check.elapsed() >= Duration::from_secs(6 * 3600)
        {
            self.last_bg_update_check = Instant::now();
            self.trigger_update_check(self.prefs.auto_download_updates);
        }

        // Persist newly auto-calibrated theme templates & sync detected board -> remote Cheesly Engine!
        {
            let (gen, new_board, white_bottom, last_mv, to_save) = {
                let mut vs = self.vision_state.write();
                (
                    vs.fen_generation,
                    vs.last_board.clone(),
                    vs.board_white_at_bottom,
                    vs.last_move_uci.clone(),
                    vs.learned_templates_to_save.take(),
                )
            };
            let prev_white_bottom = self.board_white_at_bottom;
            self.board_white_at_bottom = white_bottom;
            if let Some((rect, tset)) = to_save {
                self.persist_template_profile(rect, &tset);
            }
            if gen != self.last_processed_gen {
                self.last_processed_gen = gen;
                let prev_board = self.display_board.clone();
                let count_color = |b: &Board, col: Color| {
                    b.squares
                        .iter()
                        .filter(|sq| sq.is_some_and(|p| p.color == col))
                        .count()
                };
                let is_new_game = new_board.to_fen() == cheesly_core::chess::STARTING_FEN
                    || count_color(&new_board, Color::White)
                        > count_color(&prev_board, Color::White)
                    || count_color(&new_board, Color::Black)
                        > count_color(&prev_board, Color::Black);
                if is_new_game {
                    self.last_win_chance_pct = None;
                }
                if self.awaiting_first_lock {
                    self.awaiting_first_lock = false;
                    // On cold hot-start mid-match, if the user didn't explicitly pick White/Black,
                    // auto-sync HUD perspective to whichever color is sitting at the bottom of the board!
                    if !self.user_picked_color {
                        let inferred_col = if white_bottom {
                            Color::White
                        } else {
                            Color::Black
                        };
                        self.player_color = inferred_col;
                        self.vision_state.write().player_color = inferred_col;
                        self.recognizer.lock().forced_side_to_move = Some(inferred_col);
                    }
                } else if is_new_game && white_bottom != prev_white_bottom {
                    // When a brand-new game starts on the opposite color without pressing STOP/START,
                    // automatically sync HUD perspective to the new game's bottom color!
                    let inferred_col = if white_bottom {
                        Color::White
                    } else {
                        Color::Black
                    };
                    self.player_color = inferred_col;
                    self.vision_state.write().player_color = inferred_col;
                    self.recognizer.lock().forced_side_to_move = Some(inferred_col);
                }
                let added = record_move_transition(
                    &mut self.move_history,
                    &prev_board,
                    &new_board,
                    last_mv.as_deref(),
                );
                if added > 0 {
                    if self.history_follow_bottom {
                        self.history_jump_to_bottom = true;
                        self.history_unread_count = 0;
                    } else {
                        self.history_unread_count = self.history_unread_count.saturating_add(added);
                    }
                } else if self.move_history.is_empty() {
                    self.history_follow_bottom = true;
                    self.history_at_bottom = true;
                    self.history_unread_count = 0;
                }
                self.display_board = new_board;
                self.last_move_seen = last_mv;
                self.request_analysis_for_board(true);
            }
        }

        let snap = self.analysis.snapshot();
        // Auto-heal expired or invalid desktop device session if remote WS ever reports AuthFailed!
        if matches!(snap.connection, ConnectionState::AuthFailed(_)) {
            let can_retry = self
                .last_auth_rebootstrap
                .map(|t| t.elapsed() >= Duration::from_secs(10))
                .unwrap_or(true);
            if can_retry {
                self.last_auth_rebootstrap = Some(Instant::now());
                self.bootstrap_device_session(None);
            }
        }
        // Use smooth ~30 FPS repaint while animating Thinking shimmer, lock-in flash, or mini-board;
        // relax to 120ms when settled/idle to keep desktop CPU usage minimal!
        let lock_in_animating = self
            .hud_lock_in_at
            .map(|ts| ts.elapsed() < Duration::from_millis(650))
            .unwrap_or(false);
        let repaint_ms = if snap.analyzing || lock_in_animating || self.show_mini_board {
            33
        } else {
            120
        };
        ctx.request_repaint_after(Duration::from_millis(repaint_ms));

        // Pinned compact top panel: Brand + Connection + White/Black + Start/Stop (NEVER clips or overflows!)
        egui::TopBottomPanel::top("controls_top").show(ctx, |ui| {
            ui.add_space(2.0);
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(APP_NAME)
                        .strong()
                        .size(15.0)
                        .color(Color32::from_rgb(129, 182, 76)),
                );
                ui.label(
                    RichText::new(format!("v{APP_VERSION}"))
                        .small()
                        .color(Color32::GRAY),
                );

                let (dot_col, conn_lbl) = match &snap.connection {
                    ConnectionState::Connected => (
                        Color32::from_rgb(74, 222, 128),
                        snap.latency_ms
                            .map(|ms| format!("{ms}ms"))
                            .unwrap_or_else(|| "Live".into()),
                    ),
                    ConnectionState::Connecting | ConnectionState::Reconnecting { .. } => {
                        (Color32::from_rgb(250, 204, 21), "Sync".into())
                    }
                    ConnectionState::Disconnected(_) | ConnectionState::AuthFailed(_) => {
                        (Color32::from_rgb(248, 113, 113), "Off".into())
                    }
                };
                let (dot_rect, _) = ui.allocate_exact_size(Vec2::splat(10.0), Sense::hover());
                ui.painter().circle_filled(dot_rect.center(), 4.0, dot_col);
                ui.label(RichText::new(conn_lbl).small().color(Color32::LIGHT_GRAY));

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.selectable_label(self.show_settings, "Menu").clicked() {
                        self.show_settings = !self.show_settings;
                    }
                    if ui
                        .selectable_label(self.prefs.always_on_top, "Pin")
                        .on_hover_text("Always on top of browser")
                        .clicked()
                    {
                        self.prefs.always_on_top = !self.prefs.always_on_top;
                        self.save_prefs();
                        ctx.send_viewport_cmd(egui::ViewportCommand::WindowLevel(
                            if self.prefs.always_on_top {
                                egui::WindowLevel::AlwaysOnTop
                            } else {
                                egui::WindowLevel::Normal
                            },
                        ));
                    }
                    let alt_active = self.prefs.show_board_overlay && self.prefs.show_alt_arrows;
                    if ui
                        .selectable_label(alt_active, "Alt")
                        .on_hover_text(
                            "Show playable alternate move arrows (#1 green/gold, #2 blue, #3 purple)",
                        )
                        .clicked()
                    {
                        if !self.prefs.show_board_overlay {
                            self.prefs.show_board_overlay = true;
                            self.prefs.show_alt_arrows = true;
                        } else {
                            self.prefs.show_alt_arrows = !self.prefs.show_alt_arrows;
                        }
                        if self.prefs.show_alt_arrows && self.prefs.default_multipv < 3 {
                            self.prefs.default_multipv = 3;
                            self.request_analysis_for_board(true);
                        }
                        self.save_prefs();
                    }
                    if ui
                        .selectable_label(self.prefs.show_board_overlay, "Arrow")
                        .on_hover_text("Draw your recommended next move arrow over the live board")
                        .clicked()
                    {
                        self.prefs.show_board_overlay = !self.prefs.show_board_overlay;
                        self.save_prefs();
                        if !self.prefs.show_board_overlay {
                            self.board_overlay.clear();
                        }
                    }
                });
            });

            ui.add_space(4.0);

            // Color picker + Start/Stop tightly bounded inside window width
            ui.horizontal(|ui| {
                let is_w = self.player_color == Color::White;
                if ui
                    .add_sized(
                        [60.0, 28.0],
                        egui::Button::new(RichText::new("White").strong().color(if is_w {
                            Color32::BLACK
                        } else {
                            Color32::LIGHT_GRAY
                        }))
                        .fill(if is_w {
                            Color32::from_rgb(236, 240, 230)
                        } else {
                            Color32::from_rgb(38, 43, 50)
                        }),
                    )
                    .clicked()
                {
                    self.set_player_color(Color::White);
                }

                if ui
                    .add_sized(
                        [60.0, 28.0],
                        egui::Button::new(RichText::new("Black").strong().color(if !is_w {
                            Color32::WHITE
                        } else {
                            Color32::LIGHT_GRAY
                        }))
                        .fill(if !is_w {
                            Color32::from_rgb(24, 26, 30)
                        } else {
                            Color32::from_rgb(38, 43, 50)
                        })
                        .stroke(if !is_w {
                            Stroke::new(1.5_f32, Color32::from_rgb(129, 182, 76))
                        } else {
                            Stroke::NONE
                        }),
                    )
                    .clicked()
                {
                    self.set_player_color(Color::Black);
                }

                let running = self.capture_running.load(Ordering::Relaxed);
                let (label, fill, txt_col) = if running {
                    ("STOP", Color32::from_rgb(190, 48, 48), Color32::WHITE)
                } else {
                    (
                        "START",
                        Color32::from_rgb(129, 182, 76),
                        Color32::from_rgb(10, 18, 8),
                    )
                };
                let btn_w = ui.available_width().clamp(88.0, 175.0);
                if ui
                    .add_sized(
                        [btn_w, 28.0],
                        egui::Button::new(RichText::new(label).strong().size(14.0).color(txt_col))
                            .fill(fill),
                    )
                    .clicked()
                {
                    if running {
                        self.stop_watching();
                    } else {
                        self.start_watching();
                    }
                }
            });

            // Truncated 1-line status strip (NEVER pushes window width wider than viewport!)
            let status_msg = self.vision_state.read().status_message.clone();
            let status_line = match &self.last_move_seen {
                Some(mv) => format!("{status_msg} | Last: {mv}"),
                None => status_msg,
            };
            ui.add(
                egui::Label::new(RichText::new(status_line).small().color(Color32::GRAY))
                    .truncate(),
            );
            ui.add_space(2.0);
        });

        // Subtle update-ready / rollback footer ONLY when present
        let staged_ver = match &*self.update_progress.read() {
            UpdateProgress::StagedReady { version, .. } => Some(version.clone()),
            _ => None,
        };
        if let Some(ref notice) = self.rollback_banner.clone() {
            egui::TopBottomPanel::bottom("rb_bar").show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(notice).small().color(Color32::YELLOW));
                    if ui.small_button("OK").clicked() {
                        self.rollback_banner = None;
                    }
                });
            });
        } else if let Some(ver) = staged_ver {
            egui::TopBottomPanel::bottom("upd_ready_bar").show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(format!("Update v{ver} ready"))
                            .small()
                            .color(Color32::from_rgb(74, 222, 128)),
                    );
                    if ui
                        .add_enabled(
                            !snap.analyzing,
                            egui::Button::new("Restart & Update").small(),
                        )
                        .clicked()
                    {
                        self.apply_staged_update_and_restart(ctx);
                    }
                });
            });
        } else if let Some((ref msg, ts)) = self.toast.clone() {
            if ts.elapsed() < Duration::from_secs(4) {
                egui::TopBottomPanel::bottom("toast_bar").show(ctx, |ui| {
                    ui.label(
                        RichText::new(msg)
                            .small()
                            .color(Color32::from_rgb(147, 197, 253)),
                    );
                });
            }
        }

        // Clean Central HUD: Next Move + Score + Eval Bar + Top 3 Lines (Strictly legal-move verified!)
        egui::CentralPanel::default().show(ctx, |ui| {
            egui::ScrollArea::vertical().show(ui, |ui| {
                let is_your_turn = self.display_board.side_to_move == self.player_color;
                let watching = self.capture_running.load(Ordering::Relaxed);
                let current_fen = self.display_board.to_fen();
                let game_has_moves = !self.display_board.legal_moves().is_empty();

                // ONLY display a move if it matches the CURRENT recognized board AND is 100% legal!
                let valid_top = snap.lines.get(&1).filter(|top| {
                    snap.active_fen.as_deref() == Some(current_fen.as_str())
                        && ChessMove::from_uci(&top.best_move)
                            .ok()
                            .map(|mv| self.display_board.is_legal_move(mv))
                            .unwrap_or(false)
                });

                // Determine active move visual phase (Thinking -> Finalized / Checkmate) and track
                // lock-in transitions so both the HUD card and board overlay animate smoothly!
                let active_phase =
                    valid_top.map(|top| self.classify_arrow_phase(top, snap.analyzing));
                let active_mv_str = valid_top.map(|top| top.best_move.clone());
                if let Some(p) = active_phase {
                    if p != ArrowPhase::Thinking
                        && (self.hud_last_phase != Some(p) || self.hud_last_move != active_mv_str)
                    {
                        self.hud_lock_in_at = Some(Instant::now());
                    } else if p == ArrowPhase::Thinking {
                        self.hud_lock_in_at = None;
                    }
                } else {
                    self.hud_lock_in_at = None;
                }
                self.hud_last_phase = active_phase;
                self.hud_last_move = active_mv_str;

                // Determine which alternate lines (#2 blue, #3 purple) qualify as genuinely playable
                // candidates so both the live board overlay and the #1/#2/#3 HUD rows stay in sync!
                let mut alt_shown_ranks: [bool; 4] = [false; 4];
                let desired_overlays: Vec<OverlayArrow> = if self.prefs.show_board_overlay
                    && watching
                    && is_your_turn
                    && game_has_moves
                {
                    let rect_opt = self.vision_state.read().active_rect;
                    match (rect_opt, valid_top, active_phase) {
                        (Some(board_rect), Some(top), Some(phase))
                            if !snap.analyzing || top.depth >= 6 || top.mate.is_some() =>
                        {
                            let mut arrows = Vec::with_capacity(3);
                            let white_bottom = self.board_white_at_bottom;
                            if let Ok(top_mv) = ChessMove::from_uci(&top.best_move) {
                                let mut seen_pairs = vec![(top_mv.from, top_mv.to)];
                                let mut alt_entries: Vec<(ChessMove, ArrowPhase, [u8; 4])> =
                                    Vec::new();
                                if self.prefs.show_alt_arrows {
                                    for &(rank, alt_phase, alt_rgba) in &[
                                        (2u8, ArrowPhase::Alternate2, [59, 130, 246, 210]),
                                        (3u8, ArrowPhase::Alternate3, [168, 85, 247, 195]),
                                    ] {
                                        if let Some(alt_line) = snap.lines.get(&rank) {
                                            if (!snap.analyzing || alt_line.depth >= 6)
                                                && should_show_alt_arrow(
                                                    self.player_color,
                                                    top,
                                                    alt_line,
                                                )
                                            {
                                                if let Ok(amv) =
                                                    ChessMove::from_uci(&alt_line.best_move)
                                                {
                                                    if self.display_board.is_legal_move(amv)
                                                        && !seen_pairs.contains(&(amv.from, amv.to))
                                                    {
                                                        seen_pairs.push((amv.from, amv.to));
                                                        alt_shown_ranks[rank as usize] = true;
                                                        alt_entries.push((amv, alt_phase, alt_rgba));
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                                // Push bottom-to-top (#3 purple -> #2 royal blue -> #1 primary on top!)
                                for (amv, alt_phase, alt_rgba) in alt_entries.into_iter().rev() {
                                    let (fc, fr) = square_to_visual(amv.from, white_bottom);
                                    let (tc, tr) = square_to_visual(amv.to, white_bottom);
                                    arrows.push(OverlayArrow {
                                        board_rect,
                                        from_col: fc,
                                        from_row: fr,
                                        to_col: tc,
                                        to_row: tr,
                                        color_rgba: alt_rgba,
                                        phase: alt_phase,
                                    });
                                }
                                let arrow_col = match phase {
                                    ArrowPhase::Thinking => [56, 189, 248, 200],
                                    ArrowPhase::Finalized => [34, 211, 102, 232],
                                    ArrowPhase::Checkmate => [250, 204, 21, 240],
                                    ArrowPhase::Alternate2 => [59, 130, 246, 210],
                                    ArrowPhase::Alternate3 => [168, 85, 247, 195],
                                };
                                let (fc, fr) = square_to_visual(top_mv.from, white_bottom);
                                let (tc, tr) = square_to_visual(top_mv.to, white_bottom);
                                arrows.push(OverlayArrow {
                                    board_rect,
                                    from_col: fc,
                                    from_row: fr,
                                    to_col: tc,
                                    to_row: tr,
                                    color_rgba: arrow_col,
                                    phase,
                                });
                            }
                            arrows
                        }
                        _ => Vec::new(),
                    }
                } else {
                    // Still highlight playable alt ranks in HUD when board overlay is paused/hidden
                    if self.prefs.show_alt_arrows {
                        if let Some(top) = valid_top {
                            if let Ok(top_mv) = ChessMove::from_uci(&top.best_move) {
                                let mut seen_pairs = vec![(top_mv.from, top_mv.to)];
                                for rank in [2u8, 3u8] {
                                    if let Some(alt_line) = snap.lines.get(&rank) {
                                        if (!snap.analyzing || alt_line.depth >= 6)
                                            && should_show_alt_arrow(
                                                self.player_color,
                                                top,
                                                alt_line,
                                            )
                                        {
                                            if let Ok(amv) =
                                                ChessMove::from_uci(&alt_line.best_move)
                                            {
                                                if self.display_board.is_legal_move(amv)
                                                    && !seen_pairs.contains(&(amv.from, amv.to))
                                                {
                                                    seen_pairs.push((amv.from, amv.to));
                                                    alt_shown_ranks[rank as usize] = true;
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                    Vec::new()
                };
                self.board_overlay.set_arrows(desired_overlays);

                let anim_t = self.anim_epoch.elapsed().as_secs_f32();
                let lock_flash = self
                    .hud_lock_in_at
                    .map(|ts| (1.0 - (ts.elapsed().as_secs_f32() / 0.55)).clamp(0.0, 1.0))
                    .unwrap_or(0.0);
                let card_stroke = match active_phase {
                    Some(ArrowPhase::Thinking) => {
                        let pulse = (0.45 + 0.45 * (anim_t * 4.5).sin().abs()).clamp(0.0, 1.0);
                        Stroke::new(
                            1.25_f32,
                            Color32::from_rgba_unmultiplied(
                                56,
                                189,
                                248,
                                (120.0 + pulse * 120.0) as u8,
                            ),
                        )
                    }
                    Some(ArrowPhase::Finalized) => {
                        let glow_w = 1.25_f32 + lock_flash * 1.4_f32;
                        let alpha = (145.0 + lock_flash * 110.0) as u8;
                        Stroke::new(glow_w, Color32::from_rgba_unmultiplied(34, 211, 102, alpha))
                    }
                    Some(ArrowPhase::Checkmate) => {
                        let glow_w = 1.5_f32 + lock_flash * 1.4_f32;
                        Stroke::new(glow_w, Color32::from_rgba_unmultiplied(250, 204, 21, 235))
                    }
                    Some(ArrowPhase::Alternate2 | ArrowPhase::Alternate3) | None => {
                        Stroke::new(1.0_f32, Color32::from_rgb(44, 52, 64))
                    }
                };

                egui::Frame::group(ui.style())
                    .fill(Color32::from_rgb(22, 27, 34))
                    .stroke(card_stroke)
                    .show(ui, |ui| {
                        // Top sub-row inside card: Turn label + Animated Phase Pill + 1-click Turn flip
                        ui.horizontal(|ui| {
                            let hdr = if !game_has_moves {
                                RichText::new("GAME OVER")
                                    .small()
                                    .strong()
                                    .color(Color32::from_rgb(250, 204, 21))
                            } else if is_your_turn {
                                RichText::new("YOUR MOVE")
                                    .small()
                                    .strong()
                                    .color(Color32::from_rgb(129, 182, 76))
                            } else {
                                RichText::new("OPPONENT TURN")
                                    .small()
                                    .strong()
                                    .color(Color32::from_rgb(250, 204, 21))
                            };
                            ui.label(hdr);
                            if let (Some(top), Some(phase)) = (valid_top, active_phase) {
                                let (badge_txt, badge_fg, badge_bg) = match phase {
                                    ArrowPhase::Thinking => {
                                        let dots = match ((anim_t * 3.5) as usize) % 4 {
                                            0 => "",
                                            1 => ".",
                                            2 => "..",
                                            _ => "...",
                                        };
                                        (
                                            format!("THINKING d{}{dots}", top.depth),
                                            Color32::from_rgb(125, 211, 252),
                                            Color32::from_rgba_unmultiplied(14, 116, 144, 70),
                                        )
                                    }
                                    ArrowPhase::Finalized => (
                                        format!("FINAL d{}", top.depth),
                                        Color32::from_rgb(134, 239, 172),
                                        Color32::from_rgba_unmultiplied(21, 128, 61, 85),
                                    ),
                                    ArrowPhase::Checkmate => {
                                        let m_abs = top.mate.unwrap_or(1).abs();
                                        (
                                            format!("MATE #{m_abs}"),
                                            Color32::from_rgb(254, 240, 138),
                                            Color32::from_rgba_unmultiplied(161, 98, 7, 100),
                                        )
                                    }
                                    ArrowPhase::Alternate2 | ArrowPhase::Alternate3 => (
                                        format!("ALT d{}", top.depth),
                                        Color32::from_rgb(147, 197, 253),
                                        Color32::from_rgba_unmultiplied(30, 64, 175, 85),
                                    ),
                                };
                                egui::Frame::none()
                                    .fill(badge_bg)
                                    .rounding(4.0)
                                    .inner_margin(egui::Margin::symmetric(5.0, 1.0))
                                    .show(ui, |ui| {
                                        ui.label(
                                            RichText::new(badge_txt)
                                                .small()
                                                .strong()
                                                .color(badge_fg),
                                        );
                                    });
                            }
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    let turn_str = match self.display_board.side_to_move {
                                        Color::White => "Turn: W",
                                        Color::Black => "Turn: B",
                                    };
                                    if ui
                                        .small_button(turn_str)
                                        .on_hover_text("Click to flip whose turn it is")
                                        .clicked()
                                    {
                                        self.flip_turn_synced();
                                    }
                                },
                            );
                        });

                        // Sleek 3px animated scanning beam while Thinking -> solid emerald/gold on Final/Mate!
                        if let Some(phase) = active_phase {
                            let bar_w = ui.available_width();
                            let (bar_rect, _) =
                                ui.allocate_exact_size(Vec2::new(bar_w, 3.0), Sense::hover());
                            let p = ui.painter_at(bar_rect);
                            p.rect_filled(bar_rect, 1.5, Color32::from_rgb(32, 39, 49));
                            match phase {
                                ArrowPhase::Thinking => {
                                    let seg_w = (bar_w * 0.34).max(24.0);
                                    let pos = ((anim_t * 1.15).fract()) * (bar_w + seg_w) - seg_w;
                                    let x0 = (bar_rect.min.x + pos).max(bar_rect.min.x);
                                    let x1 = (bar_rect.min.x + pos + seg_w).min(bar_rect.max.x);
                                    if x1 > x0 {
                                        p.rect_filled(
                                            Rect::from_min_max(
                                                Pos2::new(x0, bar_rect.min.y),
                                                Pos2::new(x1, bar_rect.max.y),
                                            ),
                                            1.5,
                                            Color32::from_rgb(56, 189, 248),
                                        );
                                    }
                                }
                                ArrowPhase::Finalized => {
                                    let col = if lock_flash > 0.1 {
                                        Color32::from_rgb(167, 243, 208)
                                    } else {
                                        Color32::from_rgb(34, 211, 102)
                                    };
                                    p.rect_filled(bar_rect, 1.5, col);
                                }
                                ArrowPhase::Checkmate => {
                                    p.rect_filled(bar_rect, 1.5, Color32::from_rgb(250, 204, 21));
                                }
                                ArrowPhase::Alternate2 => {
                                    p.rect_filled(bar_rect, 1.5, Color32::from_rgb(59, 130, 246));
                                }
                                ArrowPhase::Alternate3 => {
                                    p.rect_filled(bar_rect, 1.5, Color32::from_rgb(168, 85, 247));
                                }
                            }
                            ui.add_space(2.0);
                        }

                        if !game_has_moves {
                            let (msg, term_win_pct) =
                                if self.display_board.in_check(self.display_board.side_to_move) {
                                    let you_won = self.display_board.side_to_move != self.player_color;
                                    ("Checkmate!", if you_won { 100.0f32 } else { 0.0f32 })
                                } else {
                                    ("Stalemate", 50.0f32)
                                };
                            self.last_win_chance_pct = Some(term_win_pct);
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new(msg)
                                        .size(22.0)
                                        .strong()
                                        .color(Color32::from_rgb(250, 204, 21)),
                                );
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        let (wc_fg, wc_bg) = win_chance_colors(term_win_pct);
                                        egui::Frame::none()
                                            .fill(wc_bg)
                                            .rounding(5.0)
                                            .inner_margin(egui::Margin::symmetric(6.0, 2.0))
                                            .show(ui, |ui| {
                                                ui.label(
                                                    RichText::new(format!(
                                                        "Win {:.0}%",
                                                        term_win_pct
                                                    ))
                                                    .size(13.0)
                                                    .strong()
                                                    .color(wc_fg),
                                                );
                                            });
                                    },
                                );
                            });
                            ui.add_space(4.0);
                            self.render_horizontal_eval_bar(ui, term_win_pct);
                        } else if let Some(top) = valid_top {
                            let (score_txt, score_col) =
                                self.format_score_for_player(top.evaluation_cp, top.mate);
                            let win_pct = compute_player_win_chance(
                                self.player_color,
                                top.evaluation_cp,
                                top.mate,
                                top.wdl,
                            );
                            self.last_win_chance_pct = Some(win_pct);
                            let (wc_fg, wc_bg) = win_chance_colors(win_pct);

                            let move_san = ChessMove::from_uci(&top.best_move)
                                .ok()
                                .and_then(|mv| self.display_board.move_to_san(mv).ok())
                                .unwrap_or_else(|| top.best_move.clone());
                            let move_coords = if top.best_move.len() >= 4 {
                                format!("{} -> {}", &top.best_move[0..2], &top.best_move[2..4])
                            } else {
                                top.best_move.clone()
                            };

                            let move_col = if !is_your_turn {
                                Color32::LIGHT_GRAY
                            } else {
                                match active_phase {
                                    Some(ArrowPhase::Thinking) => Color32::from_rgb(125, 211, 252),
                                    Some(ArrowPhase::Checkmate) => Color32::from_rgb(250, 204, 21),
                                    _ => Color32::from_rgb(74, 222, 128),
                                }
                            };
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new(&move_san).size(24.0).strong().color(move_col),
                                );
                                ui.label(
                                    RichText::new(move_coords)
                                        .size(12.5)
                                        .color(Color32::LIGHT_GRAY),
                                );
                                ui.add_space(6.0);
                                ui.label(
                                    RichText::new(score_txt)
                                        .size(20.0)
                                        .strong()
                                        .color(score_col),
                                );
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        let tooltip = match top.wdl {
                                            Some(wdl) => {
                                                let (w, d, l) =
                                                    if self.player_color == Color::White {
                                                        (wdl.win, wdl.draw, wdl.loss)
                                                    } else {
                                                        (wdl.loss, wdl.draw, wdl.win)
                                                    };
                                                format!(
                                                    "Your live Win Chance (expected score)\nWin {:.1}% | Draw {:.1}% | Loss {:.1}%",
                                                    w as f32 / 10.0,
                                                    d as f32 / 10.0,
                                                    l as f32 / 10.0
                                                )
                                            }
                                            None => "Your live Win Chance from engine evaluation"
                                                .to_string(),
                                        };
                                        egui::Frame::none()
                                            .fill(wc_bg)
                                            .rounding(5.0)
                                            .inner_margin(egui::Margin::symmetric(6.0, 2.0))
                                            .show(ui, |ui| {
                                                ui.label(
                                                    RichText::new(format!("Win {:.0}%", win_pct))
                                                        .size(13.0)
                                                        .strong()
                                                        .color(wc_fg),
                                                )
                                                .on_hover_text(tooltip);
                                            });
                                    },
                                );
                            });

                            ui.add_space(4.0);
                            self.render_horizontal_eval_bar(ui, win_pct);
                            ui.add_space(4.0);

                            ui.horizontal_wrapped(|ui| {
                                ui.label(
                                    RichText::new(format!(
                                        "d{}/{} | {:.1}M nps",
                                        top.depth,
                                        top.seldepth,
                                        top.nps as f64 / 1_000_000.0
                                    ))
                                    .small()
                                    .color(Color32::GRAY),
                                );
                                if let Some(wdl) = top.wdl {
                                    let (win, draw, loss) = if self.player_color == Color::White {
                                        (wdl.win, wdl.draw, wdl.loss)
                                    } else {
                                        (wdl.loss, wdl.draw, wdl.win)
                                    };
                                    ui.label(
                                        RichText::new(format!(
                                            "| W {:.0}% D {:.0}% L {:.0}%",
                                            win as f32 / 10.0,
                                            draw as f32 / 10.0,
                                            loss as f32 / 10.0
                                        ))
                                        .small()
                                        .color(Color32::GRAY),
                                    );
                                }
                            });
                        } else if let ConnectionState::Disconnected(ref reason)
                        | ConnectionState::AuthFailed(ref reason) = snap.connection
                        {
                            ui.horizontal_wrapped(|ui| {
                                ui.label(
                                    RichText::new(format!("Offline: {reason}"))
                                        .small()
                                        .color(Color32::from_rgb(248, 113, 113)),
                                );
                                if ui.small_button("Reconnect").clicked() {
                                    self.bootstrap_device_session(None);
                                    self.analysis.reconnect_now();
                                }
                            });
                        } else if let Some(ref err) = snap.last_error {
                            ui.add(
                                egui::Label::new(
                                    RichText::new(format!("Engine notice: {err}"))
                                        .small()
                                        .color(Color32::from_rgb(248, 113, 113)),
                                )
                                .wrap(),
                            );
                        } else if snap.analyzing || watching {
                            ui.horizontal(|ui| {
                                ui.spinner();
                                let txt = if snap.analyzing {
                                    "Cheesly Engine calculating..."
                                } else {
                                    "Reading chessboard..."
                                };
                                ui.label(RichText::new(txt).color(Color32::LIGHT_GRAY));
                                if let Some(prev_win) = self.last_win_chance_pct {
                                    ui.with_layout(
                                        egui::Layout::right_to_left(egui::Align::Center),
                                        |ui| {
                                            let (wc_fg, wc_bg) = win_chance_colors(prev_win);
                                            egui::Frame::none()
                                                .fill(wc_bg)
                                                .rounding(5.0)
                                                .inner_margin(egui::Margin::symmetric(6.0, 2.0))
                                                .show(ui, |ui| {
                                                    ui.label(
                                                        RichText::new(format!(
                                                            "Win {:.0}%",
                                                            prev_win
                                                        ))
                                                        .size(13.0)
                                                        .strong()
                                                        .color(wc_fg),
                                                    );
                                                });
                                        },
                                    );
                                }
                            });
                            if let Some(prev_win) = self.last_win_chance_pct {
                                ui.add_space(4.0);
                                self.render_horizontal_eval_bar(ui, prev_win);
                            }
                        } else {
                            ui.label(
                                RichText::new("Pick White/Black, then press START.")
                                    .color(Color32::GRAY),
                            );
                        }
                    });

                // Top 3 engine lines right underneath (color-coded to match board arrows!)
                if valid_top.is_some() {
                    ui.add_space(6.0);
                    for (rank, line) in snap.lines.iter().take(3) {
                        let (sc, sc_col) =
                            self.format_score_for_player(line.evaluation_cp, line.mate);
                        let pv_san =
                            format_pv_san(&self.display_board, &line.principal_variation, 5);
                        let rank_col = match *rank {
                            1 => match active_phase {
                                Some(ArrowPhase::Checkmate) => Color32::from_rgb(250, 204, 21),
                                Some(ArrowPhase::Thinking) => Color32::from_rgb(125, 211, 252),
                                _ => Color32::from_rgb(74, 222, 128),
                            },
                            2 if alt_shown_ranks[2] => Color32::from_rgb(96, 165, 250),
                            3 if alt_shown_ranks[3] => Color32::from_rgb(192, 132, 252),
                            _ => Color32::GRAY,
                        };
                        ui.horizontal_wrapped(|ui| {
                            ui.label(
                                RichText::new(format!("#{rank}"))
                                    .small()
                                    .strong()
                                    .color(rank_col),
                            );
                            ui.label(RichText::new(sc).small().strong().color(sc_col));
                            ui.label(RichText::new(pv_san).small());
                        });
                    }
                }

                // Move History panel underneath #1/#2/#3 (bottom = latest move, auto-scrolls unless scrolled up,
                // with a Jump-to-Latest button appearing whenever you scroll up!)
                ui.add_space(6.0);
                egui::Frame::group(ui.style())
                    .fill(Color32::from_rgb(16, 20, 26))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new(format!(
                                    "Move History ({})",
                                    self.move_history.len()
                                ))
                                .small()
                                .strong()
                                .color(Color32::LIGHT_GRAY),
                            );
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if !self.history_at_bottom && !self.move_history.is_empty() {
                                        let lbl = if self.history_unread_count > 0 {
                                            format!("v Latest (+{})", self.history_unread_count)
                                        } else {
                                            "v Latest".to_string()
                                        };
                                        if ui
                                            .add(
                                                egui::Button::new(
                                                    RichText::new(lbl)
                                                        .small()
                                                        .strong()
                                                        .color(Color32::from_rgb(10, 18, 8)),
                                                )
                                                .fill(Color32::from_rgb(129, 182, 76)),
                                            )
                                            .clicked()
                                        {
                                            self.history_follow_bottom = true;
                                            self.history_jump_to_bottom = true;
                                            self.history_unread_count = 0;
                                        }
                                    } else if !self.move_history.is_empty()
                                        && ui.small_button("Clear").clicked()
                                    {
                                        self.move_history.clear();
                                        self.history_follow_bottom = true;
                                        self.history_at_bottom = true;
                                        self.history_unread_count = 0;
                                    }
                                },
                            );
                        });

                        let did_jump = self.history_jump_to_bottom;
                        let scroll_out = egui::ScrollArea::vertical()
                            .id_salt("move_history_scroll")
                            .max_height(112.0)
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                if self.move_history.is_empty() {
                                    ui.label(
                                        RichText::new("Detected moves will appear here...")
                                            .small()
                                            .color(Color32::GRAY),
                                    );
                                } else {
                                    let rows = group_history_into_pairs(&self.move_history);
                                    let last_idx = self.move_history.len().saturating_sub(1);
                                    for (move_no, white_opt, black_opt) in rows {
                                        ui.horizontal(|ui| {
                                            ui.add_sized(
                                                [28.0, 16.0],
                                                egui::Label::new(
                                                    RichText::new(format!("{move_no}."))
                                                        .small()
                                                        .color(Color32::GRAY),
                                                ),
                                            );
                                            if let Some((idx, entry)) = white_opt {
                                                let is_latest = idx == last_idx;
                                                let txt = RichText::new(&entry.san)
                                                    .small()
                                                    .strong()
                                                    .color(if is_latest {
                                                        Color32::from_rgb(74, 222, 128)
                                                    } else {
                                                        Color32::from_rgb(236, 240, 230)
                                                    });
                                                ui.add_sized([74.0, 16.0], egui::Label::new(txt));
                                            } else {
                                                ui.add_sized(
                                                    [74.0, 16.0],
                                                    egui::Label::new(
                                                        RichText::new("...")
                                                            .small()
                                                            .color(Color32::GRAY),
                                                    ),
                                                );
                                            }
                                            if let Some((idx, entry)) = black_opt {
                                                let is_latest = idx == last_idx;
                                                let txt = RichText::new(&entry.san)
                                                    .small()
                                                    .strong()
                                                    .color(if is_latest {
                                                        Color32::from_rgb(74, 222, 128)
                                                    } else {
                                                        Color32::LIGHT_GRAY
                                                    });
                                                ui.add_sized([74.0, 16.0], egui::Label::new(txt));
                                            }
                                        });
                                    }
                                }
                                // Bottom sentinel anchor for crisp auto-scroll / Jump-to-Latest
                                let (_, bottom_rect) =
                                    ui.allocate_space(Vec2::new(ui.available_width(), 1.0));
                                if did_jump {
                                    ui.scroll_to_rect(bottom_rect, Some(egui::Align::BOTTOM));
                                }
                            });

                        let max_y =
                            (scroll_out.content_size.y - scroll_out.inner_rect.height()).max(0.0);
                        let at_bottom = max_y <= 2.0 || (max_y - scroll_out.state.offset.y) <= 12.0;
                        if did_jump {
                            self.history_jump_to_bottom = false;
                            self.history_at_bottom = true;
                            self.history_follow_bottom = true;
                            self.history_unread_count = 0;
                        } else {
                            self.history_at_bottom = at_bottom;
                            self.history_follow_bottom = at_bottom;
                            if at_bottom {
                                self.history_unread_count = 0;
                            }
                        }
                    });

                // Optional mini preview board (hidden by default for zero clutter!)
                if self.show_mini_board {
                    ui.add_space(6.0);
                    let side = ui.available_width().clamp(180.0, 240.0);
                    self.render_optional_mini_board(ui, &snap, side);
                }

                if self.show_settings {
                    self.render_settings_panel(ui, ctx, &snap);
                }
            });
        });
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.stop_watching();
        self.analysis.shutdown();

        if self.prefs.install_updates_on_restart && !self.pending_apply_on_exit {
            let st = self.store.load_update_state().unwrap_or_default();
            if let (Some(staged_dir_str), Some(new_ver)) = (st.staged_dir, st.staged_version) {
                let staged_dir = PathBuf::from(&staged_dir_str);
                if UpdateManager::is_staged_valid(&staged_dir) {
                    if let Ok(cur_exe) = std::env::current_exe() {
                        if let Some(app_dir) = cur_exe.parent() {
                            let target_name = cur_exe
                                .file_name()
                                .map(|n| n.to_string_lossy().to_string())
                                .unwrap_or_else(|| "cheesly.exe".into());
                            if let Ok(mgr) = UpdateManager::new(self.current_update_config()) {
                                let _ = mgr.spawn_updater_and_apply(
                                    app_dir,
                                    &target_name,
                                    &staged_dir,
                                    &new_ver,
                                );
                            }
                        }
                    }
                }
            }
        }
    }
}

/// Returns true when candidate line `alt` (#2 or #3) is a genuinely playable alternative
/// to the primary best move `top` (#1) — preventing misleading alternate arrows for blunders
/// or weak non-mates when a forced checkmate is already on the board.
fn should_show_alt_arrow(player_color: Color, top: &AnalysisLine, alt: &AnalysisLine) -> bool {
    if alt.best_move.len() < 4 || alt.best_move == top.best_move {
        return false;
    }
    let sign = if player_color == Color::White { 1 } else { -1 };
    let top_mate = top.mate.map(|m| m * sign);
    let alt_mate = alt.mate.map(|m| m * sign);
    let top_cp = top.evaluation_cp.unwrap_or(0) * sign;
    let alt_cp = alt.evaluation_cp.unwrap_or(0) * sign;

    match top_mate {
        Some(tm) if tm > 0 => {
            // Forced checkmate for us: only draw alternates that are also forced checkmates
            // (and if #1 is an immediate Mate-in-1, only show another Mate-in-1).
            match alt_mate {
                Some(am) if am > 0 => tm > 1 || am == 1,
                _ => false,
            }
        }
        Some(tm) if tm < 0 => {
            // Getting mated: allow alternate defensive tries that don't walk into a much faster mate.
            match alt_mate {
                Some(am) if am < 0 => am.abs() >= tm.abs().saturating_sub(1),
                None => true,
                _ => true,
            }
        }
        _ => {
            // Normal centipawn position: never suggest a move that walks into forced mate!
            if let Some(am) = alt_mate {
                return am > 0;
            }
            let loss = top_cp - alt_cp;
            if loss <= 150 {
                true
            } else {
                // In already-crushing positions (+4.00 or better), allow clean winning alternatives (+2.50+)
                top_cp >= 400 && alt_cp >= 250 && loss <= 250
            }
        }
    }
}

fn compute_player_win_chance(
    player_color: Color,
    cp: Option<i32>,
    mate: Option<i32>,
    wdl: Option<WdlScore>,
) -> f32 {
    let sign = if player_color == Color::White { 1 } else { -1 };
    if let Some(m) = mate {
        let pm = m * sign;
        return if pm > 0 {
            100.0
        } else if pm < 0 {
            0.0
        } else {
            50.0
        };
    }
    if let Some(w) = wdl {
        let (your_w, draw) = if player_color == Color::White {
            (w.win as f32, w.draw as f32)
        } else {
            (w.loss as f32, w.draw as f32)
        };
        return ((your_w + 0.5 * draw) / 10.0).clamp(0.0, 100.0);
    }
    if let Some(c) = cp {
        let your_cp = (c * sign) as f32;
        return (100.0 / (1.0 + (-0.00368208 * your_cp).exp())).clamp(0.0, 100.0);
    }
    50.0
}

fn win_chance_colors(win_pct: f32) -> (Color32, Color32) {
    if win_pct >= 99.5 {
        (
            Color32::from_rgb(254, 240, 138),
            Color32::from_rgba_unmultiplied(161, 98, 7, 100),
        )
    } else if win_pct >= 58.0 {
        (
            Color32::from_rgb(134, 239, 172),
            Color32::from_rgba_unmultiplied(21, 128, 61, 85),
        )
    } else if win_pct <= 42.0 {
        (
            Color32::from_rgb(252, 165, 165),
            Color32::from_rgba_unmultiplied(153, 27, 27, 85),
        )
    } else {
        (
            Color32::from_rgb(226, 232, 240),
            Color32::from_rgba_unmultiplied(51, 65, 85, 95),
        )
    }
}

fn shorten_window_title(title: &str) -> String {
    let trimmed = title.trim();
    if trimmed.len() <= 20 {
        trimmed.to_string()
    } else {
        format!("{}...", &trimmed[..17])
    }
}

fn draw_fancy_arrow(
    painter: &egui::Painter,
    from: Pos2,
    to: Pos2,
    sq_px: f32,
    phase: ArrowPhase,
    time_sec: f32,
    lock_t: f32,
) {
    let dir = to - from;
    let len = dir.length();
    if len < 4.0 {
        return;
    }
    let unit = dir / len;
    let perp = Vec2::new(-unit.y, unit.x);
    let size_scale = match phase {
        ArrowPhase::Alternate2 => 0.78,
        ArrowPhase::Alternate3 => 0.66,
        _ => 1.0,
    };
    let stroke_w = (sq_px * 0.16 * size_scale).max(3.0);
    let head_len = (stroke_w * 2.6).min(len * 0.48);
    let head_w = stroke_w * 1.85;
    let notch = to - unit * (head_len * 0.72);

    let (base_col, glow_col, pulse_col) = match phase {
        ArrowPhase::Thinking => (
            Color32::from_rgba_unmultiplied(56, 189, 248, 215),
            Color32::from_rgba_unmultiplied(56, 189, 248, 60),
            Color32::from_rgba_unmultiplied(224, 242, 254, 235),
        ),
        ArrowPhase::Finalized => (
            Color32::from_rgba_unmultiplied(34, 211, 102, 235),
            Color32::from_rgba_unmultiplied(34, 211, 102, 72),
            Color32::from_rgba_unmultiplied(220, 252, 231, 220),
        ),
        ArrowPhase::Checkmate => (
            Color32::from_rgba_unmultiplied(250, 204, 21, 242),
            Color32::from_rgba_unmultiplied(251, 191, 36, 90),
            Color32::from_rgba_unmultiplied(254, 249, 195, 245),
        ),
        ArrowPhase::Alternate2 => (
            Color32::from_rgba_unmultiplied(59, 130, 246, 195),
            Color32::from_rgba_unmultiplied(59, 130, 246, 48),
            Color32::from_rgba_unmultiplied(191, 219, 254, 175),
        ),
        ArrowPhase::Alternate3 => (
            Color32::from_rgba_unmultiplied(168, 85, 247, 165),
            Color32::from_rgba_unmultiplied(168, 85, 247, 38),
            Color32::from_rgba_unmultiplied(233, 213, 255, 150),
        ),
    };

    // Soft outer glow + dark rim
    let rim_alpha = match phase {
        ArrowPhase::Alternate2 => 105,
        ArrowPhase::Alternate3 => 85,
        _ => 150,
    };
    painter.line_segment([from, notch], Stroke::new(stroke_w * 1.9, glow_col));
    painter.line_segment(
        [from, notch],
        Stroke::new(
            stroke_w + 2.0 * size_scale,
            Color32::from_rgba_unmultiplied(8, 18, 14, rim_alpha),
        ),
    );
    painter.line_segment([from, notch], Stroke::new(stroke_w, base_col));

    // Barbed arrowhead (2 triangles with subtle inner notch)
    let wing_l = to - unit * head_len + perp * head_w;
    let wing_r = to - unit * head_len - perp * head_w;
    painter.add(egui::Shape::convex_polygon(
        vec![to, wing_l, notch],
        base_col,
        Stroke::NONE,
    ));
    painter.add(egui::Shape::convex_polygon(
        vec![to, notch, wing_r],
        base_col,
        Stroke::NONE,
    ));

    // Animated traveling energy bead along shaft (primary moves only; alternates stay calm & subtle)
    if !matches!(phase, ArrowPhase::Alternate2 | ArrowPhase::Alternate3) {
        let speed = match phase {
            ArrowPhase::Thinking => 1.35,
            ArrowPhase::Finalized => 0.40,
            ArrowPhase::Checkmate => 0.95,
            ArrowPhase::Alternate2 | ArrowPhase::Alternate3 => 0.0,
        };
        let u = (time_sec * speed).fract();
        let bead_a = from + unit * ((len - head_len * 0.5) * u);
        let bead_b = from + unit * ((len - head_len * 0.5) * (u + 0.16).min(1.0));
        painter.line_segment([bead_a, bead_b], Stroke::new(stroke_w * 0.45, pulse_col));
    }

    // Target ring & lock-in shockwave ripple
    match phase {
        ArrowPhase::Thinking => {
            let r = sq_px * (0.34 + 0.05 * (time_sec * 4.5).sin());
            painter.circle_stroke(from, sq_px * 0.36, Stroke::new(2.0_f32, glow_col));
            painter.circle_stroke(to, r, Stroke::new(2.0_f32, base_col));
        }
        ArrowPhase::Finalized | ArrowPhase::Checkmate => {
            painter.circle_stroke(to, sq_px * 0.36, Stroke::new(2.0_f32, base_col));
            if lock_t < 0.99 {
                let fade = ((1.0 - lock_t) * 210.0) as u8;
                let rr = sq_px * (0.20 + 0.36 * (1.0 - (1.0 - lock_t).powi(3)));
                let col = Color32::from_rgba_unmultiplied(
                    pulse_col.r(),
                    pulse_col.g(),
                    pulse_col.b(),
                    fade,
                );
                painter.circle_stroke(to, rr, Stroke::new(2.5_f32, col));
            }
        }
        ArrowPhase::Alternate2 => {
            painter.circle_stroke(to, sq_px * 0.32, Stroke::new(1.5_f32, base_col));
        }
        ArrowPhase::Alternate3 => {
            painter.circle_stroke(to, sq_px * 0.29, Stroke::new(1.25_f32, base_col));
        }
    }
}

fn format_pv_san(board: &Board, pv: &[String], max_moves: usize) -> String {
    let mut b = board.clone();
    let mut out = Vec::new();
    for (idx, uci) in pv.iter().take(max_moves).enumerate() {
        if let Ok(mv) = ChessMove::from_uci(uci) {
            if let Ok(san) = b.move_to_san(mv) {
                if b.side_to_move == Color::White {
                    out.push(format!("{}.{san}", b.fullmove_number));
                } else if idx == 0 {
                    out.push(format!("{}...{san}", b.fullmove_number));
                } else {
                    out.push(san);
                }
                if let Ok(next) = b.apply_move(mv) {
                    b = next;
                    continue;
                }
            }
        }
        out.push(uci.clone());
    }
    out.join(" ")
}

fn square_to_visual(sq: Square, white_at_bottom: bool) -> (u8, u8) {
    if white_at_bottom {
        (sq.file(), 7 - sq.rank())
    } else {
        (7 - sq.file(), sq.rank())
    }
}

fn format_cold_move_label(next: &Board, uci: &str) -> String {
    if let Ok(mv) = ChessMove::from_uci(uci) {
        if let Some(piece) = next.get(mv.to) {
            if piece.kind == PieceKind::King {
                let df = mv.to.file() as i8 - mv.from.file() as i8;
                if df == 2 {
                    return "O-O".into();
                } else if df == -2 {
                    return "O-O-O".into();
                }
            }
            let prefix = match piece.kind {
                PieceKind::Pawn => "",
                PieceKind::Knight => "N",
                PieceKind::Bishop => "B",
                PieceKind::Rook => "R",
                PieceKind::Queen => "Q",
                PieceKind::King => "K",
            };
            return format!("{prefix}{}", mv.to.to_algebraic());
        }
    }
    uci.to_string()
}

/// Appends newly observed moves (1-ply, 2-ply rapid reply, or cold mid-match last move) into
/// `history`, deduplicating repeated frames and clearing automatically on a new starting board.
/// Returns the number of newly added move entries.
fn record_move_transition(
    history: &mut Vec<MoveHistoryEntry>,
    prev: &Board,
    next: &Board,
    last_uci: Option<&str>,
) -> usize {
    let next_fen = next.to_fen();

    // Brand-new game detected at the starting position -> reset move history cleanly
    if next_fen == cheesly_core::chess::STARTING_FEN {
        history.clear();
        return 0;
    }

    // Piece counts can NEVER increase in an ongoing chess game: if a new game started and jumped
    // straight to Move 1 (e.g. 15-piece Game 1 endgame -> 32-piece Game 2 `1. d4`), clear old history!
    let count_color = |b: &Board, col: Color| {
        b.squares
            .iter()
            .filter(|sq| sq.is_some_and(|p| p.color == col))
            .count()
    };
    if count_color(next, Color::White) > count_color(prev, Color::White)
        || count_color(next, Color::Black) > count_color(prev, Color::Black)
    {
        history.clear();
    }

    // Never duplicate an already-recorded position
    if history.last().is_some_and(|e| e.fen_after == next_fen) {
        return 0;
    }

    // 1. Check exact 1-ply transition from `prev` -> `next`
    if let Some(uci) = last_uci {
        if let Ok(mv) = ChessMove::from_uci(uci) {
            if let Ok(applied) = prev.apply_move(mv) {
                if applied.squares == next.squares {
                    let san = prev.move_to_san(mv).unwrap_or_else(|_| uci.to_string());
                    history.push(MoveHistoryEntry {
                        color: prev.side_to_move,
                        san,
                        uci: mv.to_uci(),
                        fen_after: next_fen,
                    });
                    return 1;
                }
            }
        }
    }
    if let Some(mv) = prev.find_legal_transition(&next.squares) {
        let san = prev.move_to_san(mv).unwrap_or_else(|_| mv.to_uci());
        history.push(MoveHistoryEntry {
            color: prev.side_to_move,
            san,
            uci: mv.to_uci(),
            fen_after: next_fen,
        });
        return 1;
    }

    // 2. Check 2-ply rapid transition (e.g. player moved + bot replied between frames!)
    let mut best_2ply: Option<(ChessMove, Board, ChessMove)> = None;
    for mv1 in prev.legal_moves() {
        if mv1.promotion.is_some() && mv1.promotion != Some(PieceKind::Queen) {
            continue;
        }
        if let Ok(mid) = prev.apply_move(mv1) {
            if let Some(mv2) = mid.find_legal_transition(&next.squares) {
                let exact_hint = last_uci.is_some_and(|h| mv2.to_uci().starts_with(h));
                if exact_hint {
                    best_2ply = Some((mv1, mid, mv2));
                    break;
                }
                if best_2ply.is_none() {
                    best_2ply = Some((mv1, mid, mv2));
                }
            }
        }
    }
    if let Some((mv1, mid, mv2)) = best_2ply {
        let san1 = prev.move_to_san(mv1).unwrap_or_else(|_| mv1.to_uci());
        let san2 = mid.move_to_san(mv2).unwrap_or_else(|_| mv2.to_uci());
        history.push(MoveHistoryEntry {
            color: prev.side_to_move,
            san: san1,
            uci: mv1.to_uci(),
            fen_after: mid.to_fen(),
        });
        history.push(MoveHistoryEntry {
            color: mid.side_to_move,
            san: san2,
            uci: mv2.to_uci(),
            fen_after: next_fen,
        });
        return 2;
    }

    // 3. Cold mid-match jump where a highlighted last move is visible -> record it cleanly!
    if let Some(uci) = last_uci {
        let san = format_cold_move_label(next, uci);
        let moved_color = next.side_to_move.opposite();
        if history
            .last()
            .is_some_and(|e| e.uci == uci && e.color == moved_color)
        {
            return 0;
        }
        history.push(MoveHistoryEntry {
            color: moved_color,
            san,
            uci: uci.to_string(),
            fen_after: next_fen,
        });
        return 1;
    }

    0
}

type MovePairRow<'a> = (
    usize,
    Option<(usize, &'a MoveHistoryEntry)>,
    Option<(usize, &'a MoveHistoryEntry)>,
);

/// Groups chronological ply entries into classic numbered chess rows `(move_no, white, black)`.
/// Bottom row is always the latest move!
fn group_history_into_pairs(history: &[MoveHistoryEntry]) -> Vec<MovePairRow<'_>> {
    let mut rows: Vec<MovePairRow<'_>> = Vec::new();
    let mut move_no = 1usize;

    for (idx, entry) in history.iter().enumerate() {
        match entry.color {
            Color::White => {
                rows.push((move_no, Some((idx, entry)), None));
                move_no += 1;
            }
            Color::Black => {
                if let Some(last) = rows.last_mut() {
                    if last.2.is_none() {
                        last.2 = Some((idx, entry));
                        continue;
                    }
                }
                rows.push((move_no, None, Some((idx, entry))));
                move_no += 1;
            }
        }
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_1ply_2ply_cold_midmatch_dedup_and_groups_move_history() {
        let mut hist = Vec::new();
        let b0 = Board::starting_position();
        let b1 = b0.apply_uci("e2e4").unwrap();
        let b2 = b1.apply_uci("e7e5").unwrap();
        let b3 = b2.apply_uci("g1f3").unwrap();
        let b4 = b3.apply_uci("b8c6").unwrap();

        // 1-ply transition
        assert_eq!(record_move_transition(&mut hist, &b0, &b1, Some("e2e4")), 1);
        // Duplicate frame must NOT add a duplicate entry
        assert_eq!(record_move_transition(&mut hist, &b1, &b1, Some("e2e4")), 0);
        // 1-ply Black reply
        assert_eq!(record_move_transition(&mut hist, &b1, &b2, Some("e7e5")), 1);
        // Fast 2-ply jump (Nf3 + Nc6 between frames) records BOTH moves in order!
        assert_eq!(record_move_transition(&mut hist, &b2, &b4, Some("b8c6")), 2);

        assert_eq!(hist.len(), 4);
        assert_eq!(hist[0].san, "e4");
        assert_eq!(hist[1].san, "e5");
        assert_eq!(hist[2].san, "Nf3");
        assert_eq!(hist[3].san, "Nc6");

        let rows = group_history_into_pairs(&hist);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].0, 1);
        assert_eq!(rows[0].1.unwrap().1.san, "e4");
        assert_eq!(rows[0].2.unwrap().1.san, "e5");
        assert_eq!(rows[1].0, 2);
        assert_eq!(rows[1].1.unwrap().1.san, "Nf3");
        assert_eq!(rows[1].2.unwrap().1.san, "Nc6");

        // Starting position resets history cleanly
        assert_eq!(record_move_transition(&mut hist, &b4, &b0, None), 0);
        assert!(hist.is_empty());

        // Cold mid-match start records observed last move cleanly (e.g. Black played Qa5)
        let s3 =
            Board::from_fen("rnb1kr2/pp2ppb1/2pp1np1/q6p/2PPP3/2NB3P/PP2NPP1/R1BQ1RK1 w q - 0 1")
                .unwrap();
        assert_eq!(record_move_transition(&mut hist, &b0, &s3, Some("d8a5")), 1);
        assert_eq!(hist[0].color, Color::Black);
        assert_eq!(hist[0].san, "Qa5");
        let cold_rows = group_history_into_pairs(&hist);
        assert_eq!(cold_rows.len(), 1);
        assert!(cold_rows[0].1.is_none());
        assert_eq!(cold_rows[0].2.unwrap().1.san, "Qa5");

        // Brand-new game jumping directly from a 15-piece Game 1 endgame to Game 2 Move 1 (`1. d4`, 32 pcs)
        // must clear Game 1's history cleanly so Move History restarts at Move 1!
        let endgame_g1 =
            Board::from_fen("4k2Q/pp2n2p/4p3/q7/2P2B2/7P/P4PP1/3R2K1 b - - 0 27").unwrap();
        let game2_m1 = Board::starting_position().apply_uci("d2d4").unwrap();
        assert_eq!(
            record_move_transition(&mut hist, &endgame_g1, &game2_m1, Some("d2d4")),
            1
        );
        assert_eq!(hist.len(), 1, "new game jump must clear prior game history");
        assert_eq!(hist[0].color, Color::White);
        assert_eq!(hist[0].san, "d4");
    }

    #[test]
    fn square_to_visual_maps_white_and_black_perspectives() {
        let e2 = Square::from_algebraic("e2").unwrap();
        let e4 = Square::from_algebraic("e4").unwrap();
        assert_eq!(square_to_visual(e2, true), (4, 6));
        assert_eq!(square_to_visual(e4, true), (4, 4));
        assert_eq!(square_to_visual(e2, false), (3, 1));
        assert_eq!(square_to_visual(e4, false), (3, 3));
    }

    #[test]
    fn computes_player_win_chance_from_wdl_cp_and_mate_for_both_colors() {
        // Equal opening WDL (4% W, 95% D, 1% L) -> ~51.5% for White, ~48.5% for Black
        let eq = Some(WdlScore {
            win: 40,
            draw: 950,
            loss: 10,
        });
        assert!((compute_player_win_chance(Color::White, Some(20), None, eq) - 51.5).abs() < 0.1);
        assert!((compute_player_win_chance(Color::Black, Some(20), None, eq) - 48.5).abs() < 0.1);

        // White winning (+2.23, W 60% D 38% L 2%) -> 79% for White, 21% for Black
        let adv = Some(WdlScore {
            win: 600,
            draw: 380,
            loss: 20,
        });
        assert!((compute_player_win_chance(Color::White, Some(223), None, adv) - 79.0).abs() < 0.1);
        assert!((compute_player_win_chance(Color::Black, Some(223), None, adv) - 21.0).abs() < 0.1);

        // Forced mate overrides to 100% / 0%
        assert_eq!(
            compute_player_win_chance(Color::White, None, Some(3), None),
            100.0
        );
        assert_eq!(
            compute_player_win_chance(Color::Black, None, Some(3), None),
            0.0
        );
        assert_eq!(
            compute_player_win_chance(Color::Black, None, Some(-2), None),
            100.0
        );

        // Centipawn logistic fallback when WDL is absent
        assert!((compute_player_win_chance(Color::White, Some(0), None, None) - 50.0).abs() < 0.01);
        assert!(compute_player_win_chance(Color::White, Some(300), None, None) > 73.0);
        assert!(compute_player_win_chance(Color::Black, Some(300), None, None) < 27.0);
    }

    #[test]
    fn filters_alternate_arrows_to_genuinely_playable_candidates_and_respects_mates() {
        let mk = |mv: &str, cp: Option<i32>, mate: Option<i32>| AnalysisLine {
            multipv: 1,
            depth: 16,
            seldepth: 22,
            best_move: mv.into(),
            ponder: None,
            evaluation_cp: cp,
            mate,
            wdl: None,
            nodes: 100_000,
            nps: 1_000_000,
            time_ms: 50,
            hashfull: None,
            tbhits: None,
            principal_variation: vec![mv.into()],
        };

        // White: solid alternative within 1.50 pawns -> shown; blunder (-2.40) -> hidden
        let top_w = mk("e2e4", Some(65), None);
        assert!(should_show_alt_arrow(
            Color::White,
            &top_w,
            &mk("d2d4", Some(35), None)
        ));
        assert!(should_show_alt_arrow(
            Color::White,
            &top_w,
            &mk("g1f3", Some(-85), None)
        ));
        assert!(!should_show_alt_arrow(
            Color::White,
            &top_w,
            &mk("f2f3", Some(-240), None)
        ));
        assert!(!should_show_alt_arrow(
            Color::White,
            &top_w,
            &mk("e2e4", Some(65), None)
        ));
        assert!(!should_show_alt_arrow(
            Color::White,
            &top_w,
            &mk("g2g4", None, Some(-2))
        ));

        // Black perspective symmetry (negative engine cp = good for Black!)
        let top_b = mk("e7e5", Some(-120), None);
        assert!(should_show_alt_arrow(
            Color::Black,
            &top_b,
            &mk("c7c5", Some(-40), None)
        ));
        assert!(!should_show_alt_arrow(
            Color::Black,
            &top_b,
            &mk("f7f6", Some(150), None)
        ));
        assert!(!should_show_alt_arrow(
            Color::Black,
            &top_b,
            &mk("g7g5", None, Some(2))
        ));

        // Crushing winning position (+5.00): +3.10 alternate is still totally winning -> allowed
        let crush_w = mk("d1h5", Some(500), None);
        assert!(should_show_alt_arrow(
            Color::White,
            &crush_w,
            &mk("f1c4", Some(310), None)
        ));
        assert!(!should_show_alt_arrow(
            Color::White,
            &crush_w,
            &mk("a2a3", Some(180), None)
        ));

        // Forced checkmate rules:
        // If #1 is +M1, hide +M3 and non-mates, only show another +M1!
        let m1_w = mk("d1h5", None, Some(1));
        assert!(should_show_alt_arrow(
            Color::White,
            &m1_w,
            &mk("f1f7", None, Some(1))
        ));
        assert!(!should_show_alt_arrow(
            Color::White,
            &m1_w,
            &mk("c1g5", None, Some(3))
        ));
        assert!(!should_show_alt_arrow(
            Color::White,
            &m1_w,
            &mk("e2e4", Some(900), None)
        ));

        // If #1 is +M2 for Black (engine mate = -2), another Black forced mate (-3) is allowed,
        // while a non-mate is hidden so the gold checkmate stays unmistakable!
        let m2_b = mk("d8h4", None, Some(-2));
        assert!(should_show_alt_arrow(
            Color::Black,
            &m2_b,
            &mk("f8f2", None, Some(-3))
        ));
        assert!(!should_show_alt_arrow(
            Color::Black,
            &m2_b,
            &mk("e7e5", Some(-700), None)
        ));
    }
}
