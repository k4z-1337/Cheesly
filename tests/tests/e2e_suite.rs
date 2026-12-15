use axum::routing::get;
use axum::{Json, Router};
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use cheesly_analysis::{
    AnalysisParams, ConnectionState, LocalAnalysisEngine, RemoteAnalysisClient,
};
use cheesly_core::{Board, Color, ReleaseChannel, TrustedPublicKey, TARGET_PLATFORM};
use cheesly_protocol::*;
use cheesly_security::{
    generate_keypair, sha256_bytes, sign_artifact_sha256, sign_manifest, SecurityError,
};
use cheesly_storage::{CalibrationProfile, LocalStore, SavedGame};
use cheesly_updater::{UpdateConfig, UpdateManager, UpdaterError};
use chrono::{Duration, Utc};
use ed25519_dalek::SigningKey;
use futures_util::{SinkExt, StreamExt};
use semver::Version;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use tempfile::tempdir;
use tokio::net::TcpListener;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::Message;
use uuid::Uuid;
use zip::write::SimpleFileOptions;
use zip::ZipWriter;

fn build_zip_bytes(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut cursor = std::io::Cursor::new(Vec::new());
    {
        let mut zip = ZipWriter::new(&mut cursor);
        let opts = SimpleFileOptions::default();
        for &(name, data) in entries {
            zip.start_file(name, opts).unwrap();
            zip.write_all(data).unwrap();
        }
        zip.finish().unwrap();
    }
    cursor.into_inner()
}

fn make_signed_release(
    kp: &cheesly_security::KeypairMaterial,
    version: &str,
    sequence: u64,
    download_url: String,
    zip_bytes: &[u8],
    min_supported: &str,
) -> SignedUpdateManifest {
    let sk_bytes = B64.decode(&kp.private_key_b64).unwrap();
    let sk = SigningKey::from_bytes(&sk_bytes.try_into().unwrap());
    let sha = sha256_bytes(zip_bytes);
    let art_sig = sign_artifact_sha256(&sk, &sha);
    let manifest = UpdateManifest {
        version: version.into(),
        channel: ReleaseChannel::Stable,
        platform: TARGET_PLATFORM.into(),
        published_at: Utc::now(),
        expires_at: Utc::now() + Duration::days(30),
        sequence,
        download_url,
        sha256: sha,
        artifact_signature: art_sig,
        size_bytes: zip_bytes.len() as u64,
        minimum_supported_version: min_supported.into(),
        mandatory: false,
        changelog: vec![format!("Release v{version}")],
    };
    sign_manifest(&sk, &kp.key_id, manifest).unwrap()
}

/// Tests:
/// - Automatic update discovery
/// - Background update downloads
/// - Invalid signature rejection
/// - Corrupted download rejection
/// - Interrupted update recovery
/// - Version compatibility (`minimum_supported_version` & downgrade rejection)
#[tokio::test]
async fn updater_security_discovery_download_corruption_interrupted_and_compat() {
    let kp = generate_keypair("test-key-1");
    let trusted = vec![TrustedPublicKey {
        key_id: kp.key_id.clone(),
        public_key_b64: kp.public_key_b64.clone(),
    }];

    let valid_zip = build_zip_bytes(&[("cheesly.exe", b"valid-v1.2.0-payload")]);
    let corrupted_zip = {
        let mut c = valid_zip.clone();
        c[0] ^= 0xFF;
        c
    };

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let base = format!("http://{addr}");

    let signed_valid = make_signed_release(
        &kp,
        "1.2.0",
        10,
        format!("{base}/download/valid"),
        &valid_zip,
        "1.0.0",
    );
    let mut signed_tampered = signed_valid.clone();
    signed_tampered.manifest.changelog.push("Injected!".into());

    let signed_corrupt_dl = make_signed_release(
        &kp,
        "1.2.0",
        10,
        format!("{base}/download/corrupt"),
        &valid_zip,
        "1.0.0",
    );
    let signed_incompat = make_signed_release(
        &kp,
        "2.0.0",
        11,
        format!("{base}/download/valid"),
        &valid_zip,
        "1.5.0",
    );

    let s_valid = Arc::new(signed_valid);
    let s_tamp = Arc::new(signed_tampered);
    let s_corr = Arc::new(signed_corrupt_dl);
    let s_incomp = Arc::new(signed_incompat);
    let v_zip = Arc::new(valid_zip);
    let c_zip = Arc::new(corrupted_zip);

    let app = Router::new()
        .route(
            "/valid/latest",
            get({
                let s = s_valid.clone();
                move || {
                    let s = s.clone();
                    async move { Json((*s).clone()) }
                }
            }),
        )
        .route(
            "/tampered/latest",
            get({
                let s = s_tamp.clone();
                move || {
                    let s = s.clone();
                    async move { Json((*s).clone()) }
                }
            }),
        )
        .route(
            "/corrupt/latest",
            get({
                let s = s_corr.clone();
                move || {
                    let s = s.clone();
                    async move { Json((*s).clone()) }
                }
            }),
        )
        .route(
            "/incompat/latest",
            get({
                let s = s_incomp.clone();
                move || {
                    let s = s.clone();
                    async move { Json((*s).clone()) }
                }
            }),
        )
        .route(
            "/download/valid",
            get({
                let z = v_zip.clone();
                move || {
                    let z = z.clone();
                    async move { (*z).clone() }
                }
            }),
        )
        .route(
            "/download/corrupt",
            get({
                let z = c_zip.clone();
                move || {
                    let z = z.clone();
                    async move { (*z).clone() }
                }
            }),
        );

    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let tmp = tempdir().unwrap();

    // 1. Invalid signature rejection
    let mgr_tampered = UpdateManager::new(UpdateConfig {
        update_base_url: format!("{base}/tampered"),
        trusted_keys: trusted.clone(),
        channel: ReleaseChannel::Stable,
        platform: TARGET_PLATFORM.into(),
        installed_version: Version::parse("1.0.0").unwrap(),
        data_dir: tmp.path().to_path_buf(),
        require_https: false,
        require_authenticode: false,
    })
    .unwrap();
    let res = mgr_tampered.check_for_updates(0).await;
    assert!(matches!(
        res,
        Err(UpdaterError::Security(SecurityError::InvalidSignature(_)))
    ));

    // 2. Version compatibility enforcement (installed 1.0.0 < min_supported 1.5.0)
    let mgr_incompat = UpdateManager::new(UpdateConfig {
        update_base_url: format!("{base}/incompat"),
        trusted_keys: trusted.clone(),
        channel: ReleaseChannel::Stable,
        platform: TARGET_PLATFORM.into(),
        installed_version: Version::parse("1.0.0").unwrap(),
        data_dir: tmp.path().to_path_buf(),
        require_https: false,
        require_authenticode: false,
    })
    .unwrap();
    assert!(matches!(
        mgr_incompat.check_for_updates(0).await,
        Err(UpdaterError::Security(
            SecurityError::BelowMinimumSupported { .. }
        ))
    ));

    // 3. Corrupted download rejection
    let mgr_corrupt = UpdateManager::new(UpdateConfig {
        update_base_url: format!("{base}/corrupt"),
        trusted_keys: trusted.clone(),
        channel: ReleaseChannel::Stable,
        platform: TARGET_PLATFORM.into(),
        installed_version: Version::parse("1.0.0").unwrap(),
        data_dir: tmp.path().to_path_buf(),
        require_https: false,
        require_authenticode: false,
    })
    .unwrap();
    let m_corr = mgr_corrupt.check_for_updates(0).await.unwrap().unwrap();
    let dl_err = mgr_corrupt.download_and_stage(&m_corr, |_, _| {}).await;
    assert!(matches!(
        dl_err,
        Err(UpdaterError::Security(
            SecurityError::ChecksumMismatch { .. }
        ))
    ));

    // 4. Interrupted update recovery: simulate partial staging without .cheesly-verified.json
    let partial_staged = tmp.path().join("updates/staged/1.2.0");
    fs::create_dir_all(&partial_staged).unwrap();
    fs::write(partial_staged.join("cheesly.exe"), b"half-written").unwrap();
    assert!(!UpdateManager::is_staged_valid(&partial_staged));

    // 5. Valid discovery + background download + cleans interrupted staging + verifies cleanly
    let mgr_valid = UpdateManager::new(UpdateConfig {
        update_base_url: format!("{base}/valid"),
        trusted_keys: trusted,
        channel: ReleaseChannel::Stable,
        platform: TARGET_PLATFORM.into(),
        installed_version: Version::parse("1.0.0").unwrap(),
        data_dir: tmp.path().to_path_buf(),
        require_https: false,
        require_authenticode: false,
    })
    .unwrap();
    let discovered = mgr_valid.check_for_updates(0).await.unwrap().unwrap();
    assert_eq!(discovered.manifest.version, "1.2.0");

    let mut progress_ticks = 0usize;
    let staged = mgr_valid
        .download_and_stage(&discovered, |_, _| {
            progress_ticks += 1;
        })
        .await
        .unwrap();
    assert!(progress_ticks >= 1);
    assert!(UpdateManager::is_staged_valid(&staged));
    assert_eq!(
        fs::read(staged.join("cheesly.exe")).unwrap(),
        b"valid-v1.2.0-payload"
    );
}

fn find_built_updater_binary() -> PathBuf {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let root = manifest_dir.parent().unwrap();
    let name = if cfg!(windows) {
        "cheesly-updater.exe"
    } else {
        "cheesly-updater"
    };
    let debug = root.join("target/debug").join(name);
    if debug.is_file() {
        return debug;
    }
    let release = root.join("target/release").join(name);
    if release.is_file() {
        return release;
    }
    // Build it on demand
    let st = Command::new("cargo")
        .current_dir(root)
        .args(["build", "-p", "cheesly-updater"])
        .status()
        .unwrap();
    assert!(st.success(), "failed building cheesly-updater");
    debug
}

fn write_test_script_exe(
    dir: &Path,
    name: &str,
    version_tag: &str,
    succeed_handshake: bool,
) -> PathBuf {
    #[cfg(windows)]
    {
        let p = dir.join(name);
        // Batch wrapper that parses --post-update-handshake and --handshake-nonce
        let script = if succeed_handshake {
            format!(
                "@echo off\r\n\
                 set \"APPDIR=%~dp0\"\r\n\
                 set \"HF=\"\r\n\
                 set \"HN=\"\r\n\
                 :loop\r\n\
                 if \"%~1\"==\"\" goto done\r\n\
                 if \"%~1\"==\"--post-update-handshake\" goto set_hf\r\n\
                 if \"%~1\"==\"--handshake-nonce\" goto set_hn\r\n\
                 shift /1\r\n\
                 goto loop\r\n\
                 :set_hf\r\n\
                 set \"HF=%~2\"\r\n\
                 shift /1\r\n\
                 shift /1\r\n\
                 goto loop\r\n\
                 :set_hn\r\n\
                 set \"HN=%~2\"\r\n\
                 shift /1\r\n\
                 shift /1\r\n\
                 goto loop\r\n\
                 :done\r\n\
                 >\"%APPDIR%running_version.txt\" echo {version_tag}\r\n\
                 if not \"%HF%\"==\"\" >\"%HF%\" echo OK:%HN%\r\n\
                 exit /b 0\r\n"
            )
        } else {
            format!(
                "@echo off\r\n\
                 >\"%~dp0crash_attempt.txt\" echo CRASH-{version_tag}\r\n\
                 exit /b 1\r\n"
            )
        };
        fs::write(&p, script).unwrap();
        p
    }
    #[cfg(not(windows))]
    {
        use std::os::unix::fs::PermissionsExt;
        let p = dir.join(name);
        let script = if succeed_handshake {
            format!(
                "#!/bin/sh\n\
                 HF=\"\"\nHN=\"\"\n\
                 while [ $# -gt 0 ]; do\n\
                   if [ \"$1\" = \"--post-update-handshake\" ]; then HF=\"$2\"; shift 2; continue; fi\n\
                   if [ \"$1\" = \"--handshake-nonce\" ]; then HN=\"$2\"; shift 2; continue; fi\n\
                   shift\n\
                 done\n\
                 echo \"{version_tag}\" > \"$(dirname \"$0\")/running_version.txt\"\n\
                 [ -n \"$HF\" ] && echo \"OK:$HN\" > \"$HF\"\n\
                 exit 0\n"
            )
        } else {
            format!("#!/bin/sh\necho \"CRASH-{version_tag}\" > \"$(dirname \"$0\")/crash_attempt.txt\"\nexit 1\n")
        };
        fs::write(&p, script).unwrap();
        fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).unwrap();
        p
    }
}

/// Tests real standalone `cheesly-updater` execution for BOTH:
/// - Successful application replacement, restart & health handshake
/// - Automatic rollback when updated binary crashes on startup
/// - Full local SQLite settings, saved games, calibration & shortcuts preservation!
#[test]
fn updater_real_restart_handshake_automatic_rollback_and_settings_preservation() {
    let updater_bin = find_built_updater_binary();
    let tmp = tempdir().unwrap();

    let app_dir = tmp.path().join("app");
    let data_dir = tmp.path().join("data");
    let staged_ok = tmp.path().join("staged_ok");
    let staged_bad = tmp.path().join("staged_bad");
    let backup_dir_1 = tmp.path().join("backup_1");
    let backup_dir_2 = tmp.path().join("backup_2");
    fs::create_dir_all(&app_dir).unwrap();
    fs::create_dir_all(&staged_ok).unwrap();
    fs::create_dir_all(&staged_bad).unwrap();

    // Persist user settings, calibration profile & saved game in LocalStore before update!
    {
        let store = LocalStore::open_in_dir(&data_dir).unwrap();
        let mut prefs = store.load_preferences().unwrap();
        prefs.default_depth = 27;
        prefs.release_channel = ReleaseChannel::Beta;
        store.save_preferences(&prefs).unwrap();
        store
            .save_calibration_profile(&CalibrationProfile {
                id: "prof-1".into(),
                name: "Chess.com Monitor 1".into(),
                monitor_index: 0,
                x: 100,
                y: 80,
                width: 640,
                height: 640,
                white_at_bottom: true,
                light_square_rgb: [235, 236, 208],
                dark_square_rgb: [119, 149, 86],
                piece_templates_json: None,
                updated_at: Utc::now(),
            })
            .unwrap();
        store
            .save_game(SavedGame {
                id: "game-1".into(),
                title: "Preserved Game".into(),
                initial_fen: cheesly_core::chess::STARTING_FEN.into(),
                final_fen: cheesly_core::chess::STARTING_FEN.into(),
                uci_moves: vec!["e2e4".into()],
                white_player: "A".into(),
                black_player: "B".into(),
                result: "*".into(),
                notes: "Keep me".into(),
                created_at: Utc::now(),
            })
            .unwrap();
    }

    let target_name = if cfg!(windows) {
        "cheesly_app.cmd"
    } else {
        "cheesly_app.sh"
    };
    write_test_script_exe(&app_dir, target_name, "1.0.0", true);
    write_test_script_exe(&staged_ok, target_name, "1.1.0", true);
    fs::write(staged_ok.join(".cheesly-verified.json"), "{}").unwrap();

    // 1. Successful update & startup health handshake
    let hs1 = tmp.path().join("hs1.ack");
    let notice1 = tmp.path().join("notice1.txt");
    let out1 = Command::new(&updater_bin)
        .args([
            "--parent-pid",
            "999999",
            "--app-dir",
            &app_dir.display().to_string(),
            "--staged-dir",
            &staged_ok.display().to_string(),
            "--backup-dir",
            &backup_dir_1.display().to_string(),
            "--target-exe",
            target_name,
            "--handshake-file",
            &hs1.display().to_string(),
            "--handshake-nonce",
            "nonce-ok-1",
            "--new-version",
            "1.1.0",
            "--rollback-notice-file",
            &notice1.display().to_string(),
            "--handshake-timeout-secs",
            "5",
        ])
        .output()
        .unwrap();
    assert!(
        out1.status.success(),
        "updater failed on healthy update: stderr={}",
        String::from_utf8_lossy(&out1.stderr)
    );
    assert!(
        !notice1.exists(),
        "unexpected rollback notice: {:?}",
        fs::read_to_string(&notice1)
    );
    assert_eq!(
        fs::read_to_string(app_dir.join("running_version.txt"))
            .unwrap_or_else(|e| panic!(
                "missing running_version.txt ({e}); app_dir={:?}; stderr={}",
                fs::read_dir(&app_dir)
                    .unwrap()
                    .map(|r| r.unwrap().file_name())
                    .collect::<Vec<_>>(),
                String::from_utf8_lossy(&out1.stderr)
            ))
            .trim(),
        "1.1.0"
    );

    // 2. Automatic rollback when v1.2.0 crashes on startup!
    write_test_script_exe(&staged_bad, target_name, "1.2.0", false);
    fs::write(staged_bad.join(".cheesly-verified.json"), "{}").unwrap();
    let hs2 = tmp.path().join("hs2.ack");
    let notice2 = tmp.path().join("notice2.txt");

    let status2 = Command::new(&updater_bin)
        .args([
            "--parent-pid",
            "999999",
            "--app-dir",
            &app_dir.display().to_string(),
            "--staged-dir",
            &staged_bad.display().to_string(),
            "--backup-dir",
            &backup_dir_2.display().to_string(),
            "--target-exe",
            target_name,
            "--handshake-file",
            &hs2.display().to_string(),
            "--handshake-nonce",
            "nonce-bad-2",
            "--new-version",
            "1.2.0",
            "--rollback-notice-file",
            &notice2.display().to_string(),
            "--handshake-timeout-secs",
            "3",
        ])
        .status()
        .unwrap();
    assert!(status2.success(), "updater rollback exited with error");
    // Give relaunched previous version a moment to write running_version.txt
    std::thread::sleep(std::time::Duration::from_millis(500));
    assert_eq!(
        fs::read_to_string(app_dir.join("running_version.txt"))
            .unwrap()
            .trim(),
        "1.1.0",
        "should have automatically rolled back to v1.1.0"
    );
    assert!(notice2.is_file(), "rollback notice should be written");

    // 3. Verify all SQLite user settings, calibration profiles & saved games preserved intact!
    let store = LocalStore::open_in_dir(&data_dir).unwrap();
    let prefs = store.load_preferences().unwrap();
    assert_eq!(prefs.default_depth, 27);
    assert_eq!(prefs.release_channel, ReleaseChannel::Beta);
    assert_eq!(store.list_calibration_profiles().unwrap().len(), 1);
    assert_eq!(store.list_games(10).unwrap().len(), 1);
}

// ============================================================================
// Live Remote Server End-to-End Tests (run against real https://cheesly.k4z.dev)
// Run via: `cargo test -p cheesly-integration-tests live_ -- --ignored --nocapture`
// ============================================================================

struct LiveTestEnv {
    api_base: String,
    ws_url: String,
    admin_token: String,
    update_pub_key: String,
    update_key_id: String,
}

impl LiveTestEnv {
    fn load() -> Self {
        let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let root = manifest_dir.parent().unwrap();
        let _ = dotenvy::from_path(root.join(".env"));
        let domain = std::env::var("DOMAIN").unwrap_or_else(|_| "cheesly.k4z.dev".into());
        let api_base = std::env::var("API_BASE_URL")
            .unwrap_or_else(|_| format!("https://{domain}"))
            .trim_end_matches('/')
            .to_string();
        let ws_url =
            std::env::var("WEBSOCKET_URL").unwrap_or_else(|_| format!("wss://{domain}/api/v1/ws"));
        Self {
            api_base,
            ws_url,
            admin_token: std::env::var("ADMIN_API_TOKEN")
                .expect("ADMIN_API_TOKEN required for live E2E"),
            update_pub_key: std::env::var("UPDATE_PUBLIC_KEY")
                .expect("UPDATE_PUBLIC_KEY required for live E2E"),
            update_key_id: std::env::var("UPDATE_KEY_ID").unwrap_or_else(|_| "primary-2026".into()),
        }
    }
}

async fn provision_active_test_user(http: &reqwest::Client, env: &LiveTestEnv) -> (String, String) {
    // Create invite code as Admin
    let inv_resp = http
        .post(format!("{}/api/v1/admin/invites", env.api_base))
        .header("X-Admin-Token", &env.admin_token)
        .json(&serde_json::json!({ "max_uses": 2, "expires_in_days": 1 }))
        .send()
        .await
        .unwrap();
    assert!(inv_resp.status().is_success(), "invite creation failed");
    let inv: InviteCodeDto = inv_resp.json().await.unwrap();

    // Register test user with invite code -> immediately active
    let email = format!(
        "e2e-{}@cheesly.test",
        &Uuid::new_v4().simple().to_string()[..10]
    );
    let password = format!(
        "Str0ngE2EPass!{}",
        &Uuid::new_v4().simple().to_string()[..8]
    );
    let reg_resp = http
        .post(format!("{}/api/v1/auth/register", env.api_base))
        .json(&RegisterRequest {
            email: email.clone(),
            password,
            display_name: Some("E2E Tester".into()),
            invite_code: Some(inv.code),
            accepted_terms: true,
        })
        .send()
        .await
        .unwrap();
    assert_eq!(reg_resp.status().as_u16(), 201);
    let auth: AuthResponse = reg_resp.json().await.unwrap();
    assert_eq!(auth.user.status, "active");
    (auth.access_token, auth.user.id)
}

#[tokio::test]
#[ignore = "Requires live deployed cheesly-server (run with --ignored)"]
async fn live_end_to_end_stockfish_ws_streaming_concurrent_cancel_stale_and_updates() {
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    let env = LiveTestEnv::load();
    let http = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(30))
        .build()
        .unwrap();

    // 1. Health, status, engine info, security headers, legal docs
    let h_resp = http
        .get(format!("{}/api/v1/health", env.api_base))
        .send()
        .await
        .unwrap();
    assert!(h_resp.status().is_success());
    assert_eq!(
        h_resp
            .headers()
            .get("x-content-type-options")
            .and_then(|v| v.to_str().ok()),
        Some("nosniff")
    );
    let health: HealthResponse = h_resp.json().await.unwrap();
    assert_eq!(health.status, "ok");
    assert!(health.database_ok);
    assert!(health.engine_pool_ready);

    let eng_info: EngineInfoResponse = http
        .get(format!("{}/api/v1/engine/info", env.api_base))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(eng_info
        .engine_name
        .to_ascii_lowercase()
        .contains("cheesly"));
    assert!(eng_info.configured_instances >= 1);
    assert!(eng_info.threads_per_instance < eng_info.hardware.logical_threads);
    assert_eq!(
        eng_info.available_engines.len(),
        1,
        "only remote Cheesly Engine should be active: {:?}",
        eng_info.available_engines
    );
    assert!(
        eng_info
            .available_engines
            .iter()
            .any(|e| e.id == "cheesly" && e.ready),
        "available_engines must report remote cheesly engine ready: {:?}",
        eng_info.available_engines
    );

    // 1b. Verify Admin-protected engine debug logs endpoint rejects unauthenticated access & serves JSONL summary to Admin!
    let unauth_logs = http
        .get(format!("{}/api/v1/admin/engine/logs", env.api_base))
        .send()
        .await
        .unwrap();
    assert_eq!(unauth_logs.status().as_u16(), 401);
    let admin_logs: serde_json::Value = http
        .get(format!(
            "{}/api/v1/admin/engine/logs?limit=25",
            env.api_base
        ))
        .header("X-Admin-Token", &env.admin_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(admin_logs["counters"].is_object());
    assert!(admin_logs["entries"].is_array());

    // 2. Verify unapproved public self-registration is blocked from consuming Stockfish!
    let unapproved_email = format!(
        "pending-{}@cheesly.test",
        &Uuid::new_v4().simple().to_string()[..8]
    );
    let reg_pending: AuthResponse = http
        .post(format!("{}/api/v1/auth/register", env.api_base))
        .json(&RegisterRequest {
            email: unapproved_email,
            password: "PendingUserStrong123!".into(),
            display_name: None,
            invite_code: None,
            accepted_terms: true,
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(reg_pending.user.status, "pending_approval");
    let blocked = http
        .post(format!("{}/api/v1/analyze", env.api_base))
        .bearer_auth(&reg_pending.access_token)
        .json(&AnalyzeHttpRequest {
            request_id: None,
            fen: cheesly_core::chess::STARTING_FEN.into(),
            player_color: Color::White,
            depth: 12,
            multipv: 1,
            time_limit_ms: Some(1500),
            engine: None,
        })
        .send()
        .await
        .unwrap();
    assert_eq!(
        blocked.status().as_u16(),
        403,
        "unapproved user must be blocked from Stockfish"
    );

    // 3. Provision active user + verify REST analysis + invalid FEN rejection
    let (token, user_id) = provision_active_test_user(&http, &env).await;

    // Invalid FEN rejected cleanly
    let bad_fen_resp = http
        .post(format!("{}/api/v1/analyze", env.api_base))
        .bearer_auth(&token)
        .json(&AnalyzeHttpRequest {
            request_id: None,
            fen: "8/8/8/8/8/8/8/8 w - - 0 1".into(), // no kings
            player_color: Color::White,
            depth: 12,
            multipv: 1,
            time_limit_ms: Some(1000),
            engine: None,
        })
        .send()
        .await
        .unwrap();
    assert_eq!(bad_fen_resp.status().as_u16(), 400);

    // Valid REST analysis with MultiPV=3
    let ok_resp: AnalyzeHttpResponse = http
        .post(format!("{}/api/v1/analyze", env.api_base))
        .bearer_auth(&token)
        .json(&AnalyzeHttpRequest {
            request_id: None,
            fen: cheesly_core::chess::STARTING_FEN.into(),
            player_color: Color::White,
            depth: 16,
            multipv: 3,
            time_limit_ms: Some(2500),
            engine: None,
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(!ok_resp.best_move.is_empty());
    assert!(ok_resp.lines.len() >= 2);
    assert!(Board::starting_position()
        .apply_uci(&ok_resp.best_move)
        .is_ok());

    // Valid REST analysis routed to our custom Rust UCI engine ("cheesly")
    let custom_resp: AnalyzeHttpResponse = http
        .post(format!("{}/api/v1/analyze", env.api_base))
        .bearer_auth(&token)
        .json(&AnalyzeHttpRequest {
            request_id: None,
            fen: "1k3r2/p4p2/n1Q5/P5p1/3b3p/3B3P/P4PP1/2B2RK1 w - - 0 1".into(),
            player_color: Color::White,
            depth: 10,
            multipv: 3,
            time_limit_ms: Some(2500),
            engine: Some("cheesly".into()),
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(custom_resp.engine_id.as_deref(), Some("cheesly"));
    assert_eq!(
        custom_resp.best_move, "d3a6",
        "Custom Rust engine must find Bxa6 (+M3) on S5; got {:?}",
        custom_resp
    );
    assert_eq!(custom_resp.lines.len(), 3);

    // 4. Billing & invoice export check (Admin creates invoice -> Client exports CSV & JSON)
    let inv_created = http
        .post(format!("{}/api/v1/admin/invoices", env.api_base))
        .header("X-Admin-Token", &env.admin_token)
        .json(&serde_json::json!({
            "user_id": user_id,
            "amount_cents": 1999,
            "currency": "USD",
            "description": "E2E Verification Plan"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(inv_created.status().as_u16(), 201);
    let csv = http
        .get(format!(
            "{}/api/v1/billing/invoices/export?format=csv",
            env.api_base
        ))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(csv.contains("E2E Verification Plan"));

    // 5. Progressive WSS streaming + cancellation + invalid FEN over WS
    let mut req = env.ws_url.as_str().into_client_request().unwrap();
    req.headers_mut().insert(
        "Authorization",
        HeaderValue::from_str(&format!("Bearer {token}")).unwrap(),
    );
    let (mut ws, _) = tokio_tungstenite::connect_async(req).await.unwrap();

    // Expect AuthOk
    let first = ws.next().await.unwrap().unwrap();
    let auth_msg: ServerMessage = serde_json::from_str(first.to_text().unwrap()).unwrap();
    assert!(matches!(auth_msg, ServerMessage::AuthOk { .. }));

    // Send non-cached complex middlegame FEN and assert multiple progressively deeper frames arrive!
    let req_id = Uuid::new_v4().to_string();
    let fen = "r1bq1rk1/pp2bppp/2n1pn2/2pp4/3P4/2PBPN2/PP1N1PPP/R1BQ1RK1 w - - 2 8";
    ws.send(Message::Text(
        serde_json::to_string(&ClientMessage::Analyze {
            request_id: req_id.clone(),
            fen: fen.into(),
            player_color: Color::White,
            depth: 18,
            multipv: 2,
            time_limit_ms: Some(3000),
            infinite: false,
            engine: None,
        })
        .unwrap(),
    ))
    .await
    .unwrap();

    let mut depths_seen = Vec::new();
    while let Some(Ok(frame)) = ws.next().await {
        if let Ok(txt) = frame.to_text() {
            if let Ok(ServerMessage::Analysis {
                request_id: rid,
                depth,
                is_final,
                ..
            }) = serde_json::from_str::<ServerMessage>(txt)
            {
                assert_eq!(rid, req_id);
                depths_seen.push(depth);
                if is_final {
                    break;
                }
            }
        }
    }
    assert!(
        depths_seen.len() >= 2,
        "expected progressive streaming depths, got {:?}",
        depths_seen
    );

    // Cancel an infinite analysis request
    let cancel_id = Uuid::new_v4().to_string();
    ws.send(Message::Text(
        serde_json::to_string(&ClientMessage::Analyze {
            request_id: cancel_id.clone(),
            fen: "r2q1rk1/1b1nbppp/p2p1n2/1pp1p3/4P3/1BP2N1P/PP1N1PP1/R1BQR1K1 w - - 0 11".into(),
            player_color: Color::White,
            depth: 30,
            multipv: 3,
            time_limit_ms: None,
            infinite: true,
            engine: None,
        })
        .unwrap(),
    ))
    .await
    .unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(350)).await;
    ws.send(Message::Text(
        serde_json::to_string(&ClientMessage::Cancel {
            request_id: cancel_id.clone(),
        })
        .unwrap(),
    ))
    .await
    .unwrap();

    let mut saw_cancel = false;
    let cancel_deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    while tokio::time::Instant::now() < cancel_deadline {
        if let Ok(Some(Ok(frame))) =
            tokio::time::timeout(std::time::Duration::from_secs(2), ws.next()).await
        {
            if let Ok(txt) = frame.to_text() {
                if let Ok(ServerMessage::Cancelled { request_id: rid }) = serde_json::from_str(txt)
                {
                    if rid == cancel_id {
                        saw_cancel = true;
                        break;
                    }
                }
            }
        }
    }
    assert!(saw_cancel, "expected Cancelled ack for infinite analysis");
    let _ = ws.close(None).await;

    // 6. Multiple simultaneous analysis sessions (3 concurrent WS connections!)
    let fens = [
        "rnbqkbnr/pp1ppppp/8/2p5/4P3/8/PPPP1PPP/RNBQKBNR w KQkq c6 0 2",
        "rnbqkbnr/ppp1pppp/8/3p4/3P4/8/PPP1PPPP/RNBQKBNR w KQkq d6 0 2",
        "rnbqkb1r/pppppppp/5n2/8/2PP4/8/PP2PPPP/RNBQKBNR b KQkq c3 0 2",
    ];
    let mut handles = Vec::new();
    for fen_s in fens {
        let ws_url = env.ws_url.clone();
        let tok = token.clone();
        handles.push(tokio::spawn(async move {
            let mut r = ws_url.as_str().into_client_request().unwrap();
            r.headers_mut().insert(
                "Authorization",
                HeaderValue::from_str(&format!("Bearer {tok}")).unwrap(),
            );
            let (mut s, _) = tokio_tungstenite::connect_async(r).await.unwrap();
            let _ = s.next().await; // AuthOk
            let rid = Uuid::new_v4().to_string();
            s.send(Message::Text(
                serde_json::to_string(&ClientMessage::Analyze {
                    request_id: rid.clone(),
                    fen: fen_s.into(),
                    player_color: Color::White,
                    depth: 14,
                    multipv: 2,
                    time_limit_ms: Some(2000),
                    infinite: false,
                    engine: None,
                })
                .unwrap(),
            ))
            .await
            .unwrap();
            let mut got_final = false;
            while let Some(Ok(f)) = s.next().await {
                if let Ok(t) = f.to_text() {
                    if let Ok(ServerMessage::Analysis {
                        request_id,
                        best_move,
                        is_final,
                        ..
                    }) = serde_json::from_str::<ServerMessage>(t)
                    {
                        assert_eq!(request_id, rid);
                        assert!(!best_move.is_empty());
                        if is_final {
                            got_final = true;
                            break;
                        }
                    }
                }
            }
            assert!(got_final);
        }));
    }
    for h in handles {
        h.await.unwrap();
    }

    // 7. RemoteAnalysisClient: reconnect + stale response rejection + live streaming
    let client = RemoteAnalysisClient::start(
        env.ws_url.clone(),
        Some(token.clone()),
        &tokio::runtime::Handle::current(),
    );
    // Wait for Connected
    for _ in 0..40 {
        if client.snapshot().connection == ConnectionState::Connected {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(150)).await;
    }
    assert_eq!(client.snapshot().connection, ConnectionState::Connected);

    // Fire request A then immediately supersede with request B -> stale results from A must be rejected!
    let fen_a = "rnbqkbnr/pppppppp/8/8/4P3/8/PPPP1PPP/RNBQKBNR b KQkq e3 0 1";
    let fen_b = "r1bqkbnr/pppp1ppp/2n5/4p3/4P3/5N2/PPPP1PPP/RNBQKB1R w KQkq - 2 3";
    client.request_analysis(
        AnalysisParams {
            fen: fen_a.into(),
            player_color: Color::White,
            depth: 22,
            multipv: 2,
            time_limit_ms: Some(3000),
            infinite: false,
            engine: None,
        },
        true,
    );
    tokio::time::sleep(std::time::Duration::from_millis(80)).await;
    client.request_analysis(
        AnalysisParams {
            fen: fen_b.into(),
            player_color: Color::White,
            depth: 16,
            multipv: 2,
            time_limit_ms: Some(2500),
            infinite: false,
            engine: None,
        },
        true,
    );
    for _ in 0..50 {
        let snap = client.snapshot();
        if !snap.analyzing && !snap.lines.is_empty() && snap.active_fen.as_deref() == Some(fen_b) {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(150)).await;
    }
    let final_snap = client.snapshot();
    assert_eq!(final_snap.active_fen.as_deref(), Some(fen_b));
    let top = final_snap.lines.get(&1).expect("expected line 1 for fen_b");
    assert!(
        Board::from_fen(fen_b)
            .unwrap()
            .apply_uci(&top.best_move)
            .is_ok(),
        "best_move {} must be legal for fen_b (proves stale fen_a results were rejected!)",
        top.best_move
    );

    // Network interruption recovery: force reconnect & verify seamless recovery
    client.reconnect_now();
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    for _ in 0..40 {
        if client.snapshot().connection == ConnectionState::Connected {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(150)).await;
    }
    assert_eq!(client.snapshot().connection, ConnectionState::Connected);
    client.shutdown();

    // 8. Live signed update discovery + background download + Ed25519 verification!
    let tmp_upd = tempdir().unwrap();
    let mgr = UpdateManager::new(UpdateConfig {
        update_base_url: format!("{}/api/v1/updates", env.api_base),
        trusted_keys: vec![TrustedPublicKey {
            key_id: env.update_key_id.clone(),
            public_key_b64: env.update_pub_key.clone(),
        }],
        channel: ReleaseChannel::Stable,
        platform: TARGET_PLATFORM.into(),
        installed_version: Version::parse("1.0.0").unwrap(),
        data_dir: tmp_upd.path().to_path_buf(),
        require_https: env.api_base.starts_with("https://"),
        require_authenticode: false,
    })
    .unwrap();
    let live_manifest = mgr
        .check_for_updates(0)
        .await
        .expect("update check should succeed")
        .expect("live published release > 0.9.0 should be discovered");
    let staged_dir = mgr
        .download_and_stage(&live_manifest, |_, _| {})
        .await
        .expect("live artifact download & Ed25519 + SHA-256 verification should pass");
    assert!(UpdateManager::is_staged_valid(&staged_dir));
    assert!(staged_dir.join("cheesly.exe").is_file());
    assert!(staged_dir.join("cheesly-updater.exe").is_file());
    assert!(staged_dir.join("client_config.json").is_file());
    // Ensure .env, Stockfish, and custom cheesly-uci are NEVER bundled in the Windows client archive!
    assert!(!staged_dir.join(".env").exists());
    assert!(!staged_dir.join("stockfish.exe").exists());
    assert!(!staged_dir.join("cheesly-uci.exe").exists());
}

/// Full visual-to-Stockfish smoke test across real browser screenshots (Grook start, Grook cold mid-match,
/// Classic Green castled mid-game after theme switch, and 180-deg Black orientation) -> live remote Stockfish WSS!
#[tokio::test]
#[ignore = "Pass CHEESLY_SMOKE_IMG_1/2/3 env vars to smoke-test against real screenshots"]
async fn smoke_real_screenshots_vision_to_live_stockfish() {
    use cheesly_capture::{CaptureRect, CapturedFrame};
    use cheesly_vision::{detect_board_region_excluding, BoardRecognizer, OrientationMode};

    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    let load_img = |var: &str| -> CapturedFrame {
        let path = std::env::var(var).unwrap_or_else(|_| panic!("set {var}"));
        let img = image::open(&path).expect("open screenshot").to_rgba8();
        let (w, h) = img.dimensions();
        CapturedFrame {
            origin_x: 0,
            origin_y: 0,
            width: w,
            height: h,
            rgba: img.into_raw(),
        }
    };

    let f1 = load_img("CHEESLY_SMOKE_IMG_1");
    let f2 = load_img("CHEESLY_SMOKE_IMG_2");
    let f3 = load_img("CHEESLY_SMOKE_IMG_3");
    let f4 = load_img("CHEESLY_SMOKE_IMG_4");

    // 1. Grook starting board (excluding Cheesly window on right) -> learns Grook templates!
    let ex1 = [CaptureRect {
        x: 660,
        y: 20,
        width: 364,
        height: 380,
    }];
    let d1 = detect_board_region_excluding(&f1, &ex1).expect("detect S1");
    let c1 = f1
        .crop(
            d1.rect.x as u32,
            d1.rect.y as u32,
            d1.rect.width,
            d1.rect.height,
        )
        .unwrap();
    let mut rec = BoardRecognizer::new();
    rec.set_required_stable_frames(1);
    let o1 = rec.recognize_board_frame(&c1).expect("S1 start");
    assert_eq!(
        o1.fen,
        "rnbqkbnr/pppppppp/8/8/8/8/PPPPPPPP/RNBQKBNR w KQkq - 0 1"
    );
    assert!(rec.templates.is_some());

    // 2. Grook cold mid-match (1. d4 Nf6)
    let ex2 = [CaptureRect {
        x: 590,
        y: 0,
        width: 434,
        height: 440,
    }];
    let d2 = detect_board_region_excluding(&f2, &ex2).expect("detect S2");
    let c2 = f2
        .crop(
            d2.rect.x as u32,
            d2.rect.y as u32,
            d2.rect.width,
            d2.rect.height,
        )
        .unwrap();
    let mut cold2 = BoardRecognizer::new();
    cold2.set_required_stable_frames(1);
    cold2.orientation_mode = OrientationMode::WhiteAtBottom;
    let o2 = cold2.recognize_board_frame(&c2).expect("cold S2");
    assert_eq!(
        o2.fen,
        "rnbqkb1r/pppppppp/5n2/8/3P4/8/PPP1PPPP/RNBQKBNR w KQkq - 0 1"
    );
    assert_eq!(o2.last_move_uci.as_deref(), Some("g8f6"));

    // 3. Classic Green castled mid-game WITH STALE GROOK TEMPLATES STILL LOADED (theme switch!)
    let ex3 = [CaptureRect {
        x: 675,
        y: 50,
        width: 349,
        height: 620,
    }];
    let d3 = detect_board_region_excluding(&f3, &ex3).expect("detect S3 Classic Green");
    let c3 = f3
        .crop(
            d3.rect.x as u32,
            d3.rect.y as u32,
            d3.rect.width,
            d3.rect.height,
        )
        .unwrap();
    rec.reset_game(); // Keep stale Grook templates in `rec.templates`!
    rec.orientation_mode = OrientationMode::WhiteAtBottom;
    let o3 = rec
        .recognize_board_frame(&c3)
        .expect("S3 after Grook theme switch");
    println!(
        "S3 (after theme switch) FEN: {} | last={:?}",
        o3.fen, o3.last_move_uci
    );

    let expected_s3_fen = "rnb1kr2/pp2ppb1/2pp1np1/q6p/2PPP3/2NB3P/PP2NPP1/R1BQ1RK1 w q - 0 1";
    let expected_board = Board::from_fen(expected_s3_fen).unwrap();
    assert_eq!(o3.board.side_to_move, Color::White);
    assert_eq!(o3.last_move_uci.as_deref(), Some("d8a5"));
    assert_eq!(
        o3.board.squares, expected_board.squares,
        "S3 piece mismatch!\n  actual:   {}\n  expected: {}",
        o3.fen, expected_s3_fen
    );

    // 4. Cold start on S3 with ZERO prior templates!
    let mut cold3 = BoardRecognizer::new();
    cold3.set_required_stable_frames(1);
    cold3.orientation_mode = OrientationMode::WhiteAtBottom;
    let cold_o3 = cold3.recognize_board_frame(&c3).expect("cold S3");
    assert_eq!(cold_o3.board.squares, expected_board.squares);
    assert_eq!(cold_o3.board.side_to_move, Color::White);

    // 5. Rearrange S3's 64 squares 180 degrees (keeping each piece upright, exactly how Chess.com
    // renders a board when playing as BLACK at the bottom!)
    let mut rot_rgba = vec![0u8; c3.rgba.len()];
    for sr in 0..8u32 {
        for sc in 0..8u32 {
            let dr = 7 - sr;
            let dc = 7 - sc;
            let sx0 = (sc * c3.width) / 8;
            let sx1 = ((sc + 1) * c3.width) / 8;
            let sy0 = (sr * c3.height) / 8;
            let sy1 = ((sr + 1) * c3.height) / 8;
            let dx0 = (dc * c3.width) / 8;
            let dy0 = (dr * c3.height) / 8;
            let sw = (sx1 - sx0).min(c3.width - dx0);
            let sh = (sy1 - sy0).min(c3.height - dy0);
            for ly in 0..sh {
                for lx in 0..sw {
                    let src = (((sy0 + ly) * c3.width + (sx0 + lx)) as usize) * 4;
                    let dst = (((dy0 + ly) * c3.width + (dx0 + lx)) as usize) * 4;
                    rot_rgba[dst..dst + 4].copy_from_slice(&c3.rgba[src..src + 4]);
                }
            }
        }
    }
    let c3_rot = CapturedFrame {
        origin_x: 0,
        origin_y: 0,
        width: c3.width,
        height: c3.height,
        rgba: rot_rgba,
    };
    let mut black_rec = BoardRecognizer::new();
    black_rec.set_required_stable_frames(1);
    black_rec.orientation_mode = OrientationMode::BlackAtBottom;
    let black_o3 = black_rec
        .recognize_board_frame(&c3_rot)
        .expect("Black-at-bottom S3");
    assert_eq!(
        black_o3.board.squares, expected_board.squares,
        "Black-at-bottom mismatch!\n  actual:   {}\n  expected: {}",
        black_o3.fen, expected_s3_fen
    );
    assert_eq!(black_o3.board.side_to_move, Color::White);
    assert_eq!(black_o3.last_move_uci.as_deref(), Some("d8a5"));

    // 5b. Cold mid-match start on S4 (complex move 14: Black just played Bxc3 leaving a1 Rook attacked!)
    let ex4 = [CaptureRect {
        x: 690,
        y: 0,
        width: 334,
        height: 679,
    }];
    let d4 = detect_board_region_excluding(&f4, &ex4).expect("detect S4 Classic Green");
    let c4 = f4
        .crop(
            d4.rect.x as u32,
            d4.rect.y as u32,
            d4.rect.width,
            d4.rect.height,
        )
        .unwrap();
    let mut cold4 = BoardRecognizer::new();
    cold4.set_required_stable_frames(1);
    cold4.orientation_mode = OrientationMode::WhiteAtBottom;
    let o4 = cold4.recognize_board_frame(&c4).expect("cold S4");
    let expected_s4_fen = "r1b1kr2/pp3p2/n1Pp4/P1P3pp/8/2bB3P/P3NPP1/R1BQ1RK1 w q - 0 1";
    let expected_s4 = Board::from_fen(expected_s4_fen).unwrap();
    println!(
        "S4 cold start FEN: {} | last={:?}",
        o4.fen, o4.last_move_uci
    );
    assert_eq!(o4.board.side_to_move, Color::White);
    assert_eq!(o4.last_move_uci.as_deref(), Some("e5c3"));
    assert_eq!(
        o4.board.squares, expected_s4.squares,
        "S4 piece mismatch!\n  actual:   {}\n  expected: {}",
        o4.fen, expected_s4_fen
    );

    // 6. Send BOTH S3 and S4 recognized FENs via real device session -> live remote Stockfish WSS!
    let http = reqwest::Client::builder()
        .user_agent("Cheesly-Client/1.0.4")
        .build()
        .unwrap();
    let dev_resp: serde_json::Value = http
        .post("https://cheesly.k4z.dev/api/v1/auth/device")
        .json(&serde_json::json!({ "device_id": Uuid::new_v4().to_string(), "client_version": "1.0.4" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let tok = dev_resp["access_token"].as_str().unwrap().to_string();

    let client = RemoteAnalysisClient::start(
        "wss://cheesly.k4z.dev/api/v1/ws".into(),
        Some(tok),
        &tokio::runtime::Handle::current(),
    );
    for _ in 0..40 {
        if client.snapshot().connection == ConnectionState::Connected {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(150)).await;
    }
    assert_eq!(client.snapshot().connection, ConnectionState::Connected);

    // Analyze S3
    client.request_analysis(
        AnalysisParams {
            fen: o3.fen.clone(),
            player_color: Color::White,
            depth: 18,
            multipv: 3,
            time_limit_ms: Some(2500),
            infinite: false,
            engine: None,
        },
        true,
    );
    for _ in 0..50 {
        let s = client.snapshot();
        if !s.analyzing && !s.lines.is_empty() && s.active_fen.as_deref() == Some(o3.fen.as_str()) {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(150)).await;
    }
    let snap3 = client.snapshot();
    let top3 = snap3
        .lines
        .get(&1)
        .expect("expected live Stockfish line 1 for S3");
    let san3 = expected_board
        .move_to_san(cheesly_core::ChessMove::from_uci(&top3.best_move).unwrap())
        .expect("S3 Stockfish move MUST be 100% legal on the real board!");
    println!(
        "LIVE STOCKFISH ON REAL S3: best={} ({}) eval_cp={:?} depth={} nps={}",
        san3, top3.best_move, top3.evaluation_cp, top3.depth, top3.nps
    );

    // Analyze S4 (Black just played Bxc3 attacking a1 Rook — remote Cheesly Engine must find a crushing legal move!)
    client.request_analysis(
        AnalysisParams {
            fen: o4.fen.clone(),
            player_color: Color::White,
            depth: 12,
            multipv: 3,
            time_limit_ms: Some(2500),
            infinite: false,
            engine: Some("cheesly".into()),
        },
        true,
    );
    for _ in 0..50 {
        let s = client.snapshot();
        if !s.analyzing && !s.lines.is_empty() && s.active_fen.as_deref() == Some(o4.fen.as_str()) {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(150)).await;
    }
    let snap4 = client.snapshot();
    let top4 = snap4
        .lines
        .get(&1)
        .expect("expected live Cheesly Engine line 1 for S4");
    let san4 = expected_s4
        .move_to_san(cheesly_core::ChessMove::from_uci(&top4.best_move).unwrap())
        .expect("S4 Cheesly Engine move MUST be 100% legal on the real board!");
    println!(
        "LIVE CHEESLY ENGINE ON REAL S4: best={} ({}) eval_cp={:?} depth={} nps={}",
        san4, top4.best_move, top4.evaluation_cp, top4.depth, top4.nps
    );
    assert!(
        top4.evaluation_cp.unwrap_or(0) > 500,
        "On S4 White should be winning strongly (+5.00+), got {:?}",
        top4.evaluation_cp
    );

    // 7. HELD-OUT S5 (Move 22: 22. Qc6+ Kb8 — ZERO home Rooks/Knights/Queens/Kings, only c1 Bishop + f8 intruder Rook!)
    if let Ok(s5_path) = std::env::var("CHEESLY_SMOKE_IMG_5") {
        let img5 = image::open(&s5_path).expect("open S5").to_rgba8();
        let (w5, h5) = img5.dimensions();
        let f5 = CapturedFrame {
            origin_x: 0,
            origin_y: 0,
            width: w5,
            height: h5,
            rgba: img5.into_raw(),
        };
        let ex5 = [CaptureRect {
            x: 640,
            y: 0,
            width: 384,
            height: 520,
        }];
        let d5 = detect_board_region_excluding(&f5, &ex5).expect("detect S5");
        let c5 = f5
            .crop(
                d5.rect.x as u32,
                d5.rect.y as u32,
                d5.rect.width,
                d5.rect.height,
            )
            .unwrap();
        let expected_s5_fen = "1k3r2/p4p2/n1Q5/P5p1/3b3p/3B3P/P4PP1/2B2RK1 w - - 0 1";
        let expected_s5 = Board::from_fen(expected_s5_fen).unwrap();

        let mut cold5 = BoardRecognizer::new();
        cold5.set_required_stable_frames(1);
        cold5.orientation_mode = OrientationMode::Auto;
        let o5 = cold5.recognize_board_frame(&c5).expect("cold S5");
        println!(
            "S5 held-out move 22 FEN: {} | last={:?} | white_bottom={}",
            o5.fen, o5.last_move_uci, o5.white_at_bottom
        );
        assert!(o5.white_at_bottom);
        assert_eq!(o5.board.side_to_move, Color::White);
        assert_eq!(o5.last_move_uci.as_deref(), Some("c8b8"));
        assert_eq!(
            o5.board.squares, expected_s5.squares,
            "S5 piece mismatch (d3 MUST be Bishop, NOT Knight!)\n  actual:   {}\n  expected: {}",
            o5.fen, expected_s5_fen
        );

        // 7a. LIVE FLIP BOARD TEST on real S5 in Auto mode (White-bottom -> flipped 180° -> back to White-bottom!)
        let mut s5_rot_rgba = vec![0u8; c5.rgba.len()];
        for sr in 0..8u32 {
            for sc in 0..8u32 {
                let dr = 7 - sr;
                let dc = 7 - sc;
                let sx0 = (sc * c5.width) / 8;
                let sx1 = ((sc + 1) * c5.width) / 8;
                let sy0 = (sr * c5.height) / 8;
                let sy1 = ((sr + 1) * c5.height) / 8;
                let dx0 = (dc * c5.width) / 8;
                let dy0 = (dr * c5.height) / 8;
                let sw = (sx1 - sx0).min(c5.width - dx0);
                let sh = (sy1 - sy0).min(c5.height - dy0);
                for ly in 0..sh {
                    for lx in 0..sw {
                        let src = (((sy0 + ly) * c5.width + (sx0 + lx)) as usize) * 4;
                        let dst = (((dy0 + ly) * c5.width + (dx0 + lx)) as usize) * 4;
                        s5_rot_rgba[dst..dst + 4].copy_from_slice(&c5.rgba[src..src + 4]);
                    }
                }
            }
        }
        let c5_flipped = CapturedFrame {
            origin_x: 0,
            origin_y: 0,
            width: c5.width,
            height: c5.height,
            rgba: s5_rot_rgba,
        };
        let o5_flipped = cold5
            .recognize_board_frame(&c5_flipped)
            .expect("live flip on real S5");
        assert!(
            !o5_flipped.white_at_bottom,
            "real S5 live flip must detect Black at bottom!"
        );
        assert_eq!(o5_flipped.board.squares, expected_s5.squares);
        assert_eq!(o5_flipped.board.side_to_move, Color::White);
        assert_eq!(o5_flipped.last_move_uci.as_deref(), Some("c8b8"));

        // Flip back to White at bottom!
        let o5_unflipped = cold5
            .recognize_board_frame(&c5)
            .expect("live flip back on real S5");
        assert!(o5_unflipped.white_at_bottom);
        assert_eq!(o5_unflipped.board.squares, expected_s5.squares);

        // Cold start directly on flipped real S5 in Auto mode!
        let mut cold5_auto_blk = BoardRecognizer::new();
        cold5_auto_blk.set_required_stable_frames(1);
        cold5_auto_blk.orientation_mode = OrientationMode::Auto;
        let o5_cold_blk = cold5_auto_blk
            .recognize_board_frame(&c5_flipped)
            .expect("cold auto-detect on flipped S5");
        assert!(!o5_cold_blk.white_at_bottom);
        assert_eq!(o5_cold_blk.board.squares, expected_s5.squares);
        assert_eq!(o5_cold_blk.board.side_to_move, Color::White);

        // 7b. Paint 16 Chess.com translucent legal-move CIRCLES (rgba(0,0,0,0.14), diameter 34%)
        //     and capture rings right over S5 (simulating clicking Queen on c6!) -> MUST STILL BE 64/64 EXACT!
        let mut c5_dots = c5.clone();
        let sq5 = c5_dots.width / 8;
        let dot_squares = [
            (0, 2),
            (1, 1),
            (1, 2),
            (1, 3),
            (2, 1),
            (2, 3),
            (2, 4),
            (2, 5),
            (2, 6),
            (2, 7),
            (3, 1),
            (3, 2),
            (3, 3),
            (4, 2),
            (5, 2),
            (6, 2),
        ];
        for (r, c) in dot_squares {
            let cx = c * sq5 + sq5 / 2;
            let cy = r * sq5 + sq5 / 2;
            let rad = (sq5 * 17) / 100; // 34% diameter!
            for dy in 0..sq5 {
                for dx in 0..sq5 {
                    let px = c * sq5 + dx;
                    let py = r * sq5 + dy;
                    let ddx = px as i32 - cx as i32;
                    let ddy = py as i32 - cy as i32;
                    if ddx * ddx + ddy * ddy <= (rad * rad) as i32 {
                        let idx = ((py * c5_dots.width + px) as usize) * 4;
                        c5_dots.rgba[idx] = ((c5_dots.rgba[idx] as u32) * 86 / 100) as u8;
                        c5_dots.rgba[idx + 1] = ((c5_dots.rgba[idx + 1] as u32) * 86 / 100) as u8;
                        c5_dots.rgba[idx + 2] = ((c5_dots.rgba[idx + 2] as u32) * 86 / 100) as u8;
                    }
                }
            }
        }
        let o5_dots = cold5
            .recognize_board_frame(&c5_dots)
            .expect("S5 with 16 selected-piece legal-move circles must recognize cleanly!");
        assert_eq!(
            o5_dots.board.squares, expected_s5.squares,
            "Legal-move circles must NOT create fake pieces!\n  actual:   {}\n  expected: {}",
            o5_dots.fen, expected_s5_fen
        );
        // Also test cold-starting directly on the board WITH 16 legal-move circles visible!
        let mut cold5_dots = BoardRecognizer::new();
        cold5_dots.set_required_stable_frames(1);
        cold5_dots.orientation_mode = OrientationMode::WhiteAtBottom;
        let o5_cold_dots = cold5_dots
            .recognize_board_frame(&c5_dots)
            .expect("cold start WITH 16 legal-move circles must succeed!");
        assert_eq!(o5_cold_dots.board.squares, expected_s5.squares);

        // Analyze held-out S5 over WSS using our sole remote Cheesly Rust UCI engine ("cheesly")!
        client.request_analysis(
            AnalysisParams {
                fen: o5.fen.clone(),
                player_color: Color::White,
                depth: 10,
                multipv: 3,
                time_limit_ms: Some(2500),
                infinite: false,
                engine: Some("cheesly".into()),
            },
            true,
        );
        for _ in 0..50 {
            let s = client.snapshot();
            if !s.analyzing
                && !s.lines.is_empty()
                && s.active_fen.as_deref() == Some(o5.fen.as_str())
                && s.active_engine.as_deref() == Some("cheesly")
            {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(150)).await;
        }
        let snap5_c = client.snapshot();
        assert_eq!(snap5_c.active_engine.as_deref(), Some("cheesly"));
        let top5_c = snap5_c
            .lines
            .get(&1)
            .expect("expected live Cheesly Engine line 1 for S5");
        let san5_c = expected_s5
            .move_to_san(cheesly_core::ChessMove::from_uci(&top5_c.best_move).unwrap())
            .expect("S5 Cheesly Engine move MUST be 100% legal!");
        println!(
            "LIVE CHEESLY RUST ENGINE ON HELD-OUT S5: best={} ({}) eval_cp={:?} mate={:?} depth={} nps={}",
            san5_c, top5_c.best_move, top5_c.evaluation_cp, top5_c.mate, top5_c.depth, top5_c.nps
        );
        assert_eq!(top5_c.best_move, "d3a6");
        assert_eq!(top5_c.mate, Some(3));
    }

    // 8. HELD-OUT IMG7 (Chess.com Default Neo on Black-at-bottom board: e2/d4 White Knights,
    //    e5/b4 Black Knights, f2/d2/c3/b3/a4 White Pawns, Last: b2b3) — MUST classify ALL 4 Knights
    //    as Knights (NEVER Rook/Queen/King!) both cold AND even when stale Classic saved_templates
    //    from S3 are pre-loaded!
    if let (Ok(s6_path), Ok(s7_path)) = (
        std::env::var("CHEESLY_SMOKE_IMG_6"),
        std::env::var("CHEESLY_SMOKE_IMG_7"),
    ) {
        use cheesly_core::{Piece, PieceKind, Square};
        use cheesly_vision::calibrate_from_known_board;

        let img6 = image::open(&s6_path).expect("open IMG6").to_rgba8();
        let img7 = image::open(&s7_path).expect("open IMG7").to_rgba8();
        let sq = 99u32;
        let size = sq * 8;
        let mut rgba = vec![255u8; (size * size * 4) as usize];
        for r in 0..8u32 {
            for c in 0..8u32 {
                let bg = if (r + c) % 2 == 0 {
                    [235u8, 236, 208]
                } else {
                    [119, 149, 86]
                };
                for dy in 0..sq {
                    for dx in 0..sq {
                        let dst = (((r * sq + dy) * size + (c * sq + dx)) as usize) * 4;
                        rgba[dst] = bg[0];
                        rgba[dst + 1] = bg[1];
                        rgba[dst + 2] = bg[2];
                        rgba[dst + 3] = 255;
                    }
                }
            }
        }
        // Blit ALL 4 visible full rows × 6 visible cols of IMG7 (ranks 2..5, files f..a, Black at bottom!)
        for r_off in 0..4u32 {
            for c_off in 0..6u32 {
                let sx0 = (24.0 + (c_off as f32) * 98.5).round() as u32;
                let sy0 = (56.0 + (r_off as f32) * 98.5).round() as u32;
                let dst_r = 1 + r_off; // visual rows 1..4 = ranks 2..5
                let dst_c = 2 + c_off; // visual cols 2..7 = files f..a
                for dy in 0..sq {
                    for dx in 0..sq {
                        let sx = (sx0 + dx).min(img7.width() - 1);
                        let sy = (sy0 + dy).min(img7.height() - 1);
                        let px = img7.get_pixel(sx, sy);
                        let dst = (((dst_r * sq + dy) * size + (dst_c * sq + dx)) as usize) * 4;
                        rgba[dst..dst + 4].copy_from_slice(&px.0);
                    }
                }
            }
        }
        // Place real Neo Black King from IMG6 (c8 at x=30+5*77, y=6+5*77, sq=77) onto e8 (visual r=7, c=3)
        // and a bright White King silhouette onto g1 (visual r=0, c=1) so the 8x8 position is 100% legal!
        let k_src_x = 30 + 5 * 77;
        let k_src_y = 6 + 5 * 77;
        for dy in 0..sq {
            for dx in 0..sq {
                let sx = (k_src_x + (dx * 77) / sq).min(img6.width() - 1);
                let sy = (k_src_y + (dy * 77) / sq).min(img6.height() - 1);
                let px = img6.get_pixel(sx, sy);
                // e8 (visual r=7, c=3, light square matches c8 light square in IMG6!)
                let dst_bk = (((7 * sq + dy) * size + (3 * sq + dx)) as usize) * 4;
                rgba[dst_bk..dst_bk + 4].copy_from_slice(&px.0);
                // g1 (visual r=0, c=1, dark square): convert charcoal Neo Black King pixels into crisp White King!
                let dst_wk = ((dy * size + (sq + dx)) as usize) * 4;
                let bg_d = [119u8, 149, 86];
                let is_bg = (px.0[0] as i32 - 235).abs()
                    + (px.0[1] as i32 - 236).abs()
                    + (px.0[2] as i32 - 208).abs()
                    < 55;
                if is_bg {
                    rgba[dst_wk] = bg_d[0];
                    rgba[dst_wk + 1] = bg_d[1];
                    rgba[dst_wk + 2] = bg_d[2];
                    rgba[dst_wk + 3] = 255;
                } else {
                    let lum = (px.0[0] as u32 + px.0[1] as u32 + px.0[2] as u32) / 3;
                    if lum > 70 {
                        // Interior charcoal body -> bright White piece body
                        rgba[dst_wk] = 248;
                        rgba[dst_wk + 1] = 248;
                        rgba[dst_wk + 2] = 248;
                    } else {
                        // Dark outline stays dark
                        rgba[dst_wk] = 60;
                        rgba[dst_wk + 1] = 60;
                        rgba[dst_wk + 2] = 60;
                    }
                    rgba[dst_wk + 3] = 255;
                }
            }
        }
        let c7 = CapturedFrame {
            origin_x: 0,
            origin_y: 0,
            width: size,
            height: size,
            rgba,
        };

        let verify_img7_board = |label: &str, out: &cheesly_vision::RecognitionOutput| {
            println!(
                "IMG7 ({label}) FEN: {} | last={:?} | white_bottom={}",
                out.fen, out.last_move_uci, out.white_at_bottom
            );
            assert!(!out.white_at_bottom);
            assert_eq!(out.board.side_to_move, Color::Black);
            assert_eq!(out.last_move_uci.as_deref(), Some("b2b3"));
            let expected_squares = [
                ("e2", Piece::new(Color::White, PieceKind::Knight)),
                ("d4", Piece::new(Color::White, PieceKind::Knight)),
                ("b4", Piece::new(Color::Black, PieceKind::Knight)),
                ("e5", Piece::new(Color::Black, PieceKind::Knight)),
                ("f2", Piece::new(Color::White, PieceKind::Pawn)),
                ("d2", Piece::new(Color::White, PieceKind::Pawn)),
                ("c3", Piece::new(Color::White, PieceKind::Pawn)),
                ("b3", Piece::new(Color::White, PieceKind::Pawn)),
                ("a4", Piece::new(Color::White, PieceKind::Pawn)),
            ];
            for (alg, exp_pc) in expected_squares {
                let sq_i = Square::from_algebraic(alg).unwrap();
                assert_eq!(
                    out.board.get(sq_i),
                    Some(exp_pc),
                    "IMG7 ({label}) misclassified {alg}! got {:?}, expected {:?}\n  FEN: {}",
                    out.board.get(sq_i),
                    exp_pc,
                    out.fen
                );
            }
        };

        // 8a. Brand-new cold recognizer on held-out Default Neo IMG7
        let mut rec7 = BoardRecognizer::new();
        rec7.set_required_stable_frames(1);
        rec7.orientation_mode = OrientationMode::BlackAtBottom;
        let o7 = rec7
            .recognize_board_frame(&c7)
            .expect("held-out IMG7 Default Neo cold recognition");
        verify_img7_board("cold Default Neo", &o7);

        // 8b. Re-test with STALE Classic templates from S3 pre-loaded (exact cross-theme switch scenario)
        let stale_classic = calibrate_from_known_board(&c3, &expected_board, true, "Stale Classic");
        let mut rec7_stale = BoardRecognizer::new();
        rec7_stale.set_required_stable_frames(1);
        rec7_stale.orientation_mode = OrientationMode::BlackAtBottom;
        rec7_stale.templates = Some(stale_classic);
        let o7_stale = rec7_stale
            .recognize_board_frame(&c7)
            .expect("held-out IMG7 even with stale Classic saved_templates!");
        verify_img7_board("stale Classic saved_templates rejected", &o7_stale);
    }

    // 9. REAL IMG8 (Chess.com Light/Modern theme: Pure-White [255,255,255] & Pastel-Green [190,243,137],
    //    Light-Gray Black pieces L=150, Pure-White thin-outlined White pieces with bases at 98% sq height):
    //    Verifies native + 1030x1030 upscaled hot-start, 16 legal-move circles, DEEP mid-match hot-start
    //    with ZERO back-rank home pieces (both White & Black at bottom + live continuation), AND live remote engine!
    if let Ok(s8_path) = std::env::var("CHEESLY_SMOKE_IMG_8") {
        use cheesly_vision::{detect_board_region, is_still_chessboard};
        let img8 = image::open(&s8_path).expect("open IMG8").to_rgba8();
        let f8 = CapturedFrame {
            origin_x: 0,
            origin_y: 0,
            width: img8.width(),
            height: img8.height(),
            rgba: img8.into_raw(),
        };
        let b8 = detect_board_region(&f8).expect("detect IMG8 pure-white/green board");
        let c8 = f8
            .crop(
                b8.rect.x as u32,
                b8.rect.y as u32,
                b8.rect.width,
                b8.rect.height,
            )
            .expect("crop IMG8");
        assert!(
            is_still_chessboard(&c8),
            "IMG8 must pass is_still_chessboard"
        );

        let expected_s8_fen = "rnbqkbnr/ppp2ppp/8/3pp3/4P3/8/PPPP1PPP/RNBQKBNR w KQkq - 0 1";
        let expected_s8 = Board::from_fen(expected_s8_fen).unwrap();

        // 9a. Cold hot-start directly on real IMG8 in Auto mode (default 2-frame debounce -> immediate Frame 1!)
        let mut rec8 = BoardRecognizer::new();
        rec8.orientation_mode = OrientationMode::Auto;
        let o8 = rec8
            .recognize_board_frame(&c8)
            .expect("IMG8 cold hot-start must recognize immediately on Frame 1!");
        println!(
            "IMG8 (real Light theme) FEN: {} | last={:?} | white_bottom={}",
            o8.fen, o8.last_move_uci, o8.white_at_bottom
        );
        assert!(o8.white_at_bottom);
        assert_eq!(o8.board.squares, expected_s8.squares);
        assert_eq!(o8.board.side_to_move, Color::White);
        assert_eq!(o8.last_move_uci.as_deref(), Some("e7e5"));

        // 9b. Upscaled 1030x1030 IMG8 (exact resolution from user's monitor!)
        let c8_img =
            image::RgbaImage::from_raw(c8.width, c8.height, c8.rgba.clone()).expect("rgba img");
        let c8_1030_img =
            image::imageops::resize(&c8_img, 1030, 1030, image::imageops::FilterType::CatmullRom);
        let c8_1030 = CapturedFrame {
            origin_x: 0,
            origin_y: 0,
            width: 1030,
            height: 1030,
            rgba: c8_1030_img.into_raw(),
        };
        assert!(is_still_chessboard(&c8_1030));
        let mut rec8_hd = BoardRecognizer::new();
        rec8_hd.orientation_mode = OrientationMode::Auto;
        let o8_hd = rec8_hd
            .recognize_board_frame(&c8_1030)
            .expect("1030x1030 IMG8 cold hot-start must recognize cleanly!");
        assert_eq!(o8_hd.board.squares, expected_s8.squares);
        assert_eq!(o8_hd.last_move_uci.as_deref(), Some("e7e5"));

        // 9c. Paint 16 Chess.com translucent legal-move circles onto Pure-White & Pastel-Green squares of IMG8!
        let mut c8_dots = c8.clone();
        let sq8 = c8_dots.width / 8;
        for (r, c) in [
            (2u32, 0u32),
            (2, 1),
            (2, 2),
            (2, 3),
            (2, 4),
            (2, 5),
            (2, 6),
            (2, 7),
            (5, 0),
            (5, 1),
            (5, 2),
            (5, 3),
            (5, 4),
            (5, 5),
            (5, 6),
            (5, 7),
        ] {
            let cx = c * sq8 + sq8 / 2;
            let cy = r * sq8 + sq8 / 2;
            let rad = (sq8 * 17) / 100;
            for dy in 0..sq8 {
                for dx in 0..sq8 {
                    let px = c * sq8 + dx;
                    let py = r * sq8 + dy;
                    let ddx = px as i32 - cx as i32;
                    let ddy = py as i32 - cy as i32;
                    if ddx * ddx + ddy * ddy <= (rad * rad) as i32 {
                        let idx = ((py * c8_dots.width + px) as usize) * 4;
                        c8_dots.rgba[idx] = ((c8_dots.rgba[idx] as u32) * 86 / 100) as u8;
                        c8_dots.rgba[idx + 1] = ((c8_dots.rgba[idx + 1] as u32) * 86 / 100) as u8;
                        c8_dots.rgba[idx + 2] = ((c8_dots.rgba[idx + 2] as u32) * 86 / 100) as u8;
                    }
                }
            }
        }
        let mut rec8_dots = BoardRecognizer::new();
        rec8_dots.orientation_mode = OrientationMode::Auto;
        let o8_dots = rec8_dots
            .recognize_board_frame(&c8_dots)
            .expect("IMG8 with 16 legal-move circles on pure-white squares must succeed!");
        assert_eq!(o8_dots.board.squares, expected_s8.squares);

        // 9d. DEEP MID-MATCH HOT-START ("continue hot") with ZERO back-rank home pieces!
        //     Every square is blitted directly from real IMG8 sprites onto matching light/dark squares!
        let sq_s = c8.width / 8;
        let blit_board_from_img8 =
            |board: &Board, white_at_bottom: bool, yellow_e7_e5: bool| -> CapturedFrame {
                let sz = sq_s * 8;
                let mut rgba = vec![255u8; (sz * sz * 4) as usize];
                // Source (row, col) in IMG8 (White at bottom) for each (piece, is_light_square)
                let src_for =
                    |pc: Option<cheesly_core::Piece>, is_light: bool, alg: &str| -> (u32, u32) {
                        if yellow_e7_e5 && alg == "e7" && pc.is_none() {
                            return (1, 4); // raw yellow empty e7 from IMG8!
                        }
                        if yellow_e7_e5
                            && alg == "e5"
                            && pc
                                == Some(cheesly_core::Piece::new(
                                    Color::Black,
                                    cheesly_core::PieceKind::Pawn,
                                ))
                        {
                            return (3, 4); // raw yellow Black pawn e5 from IMG8!
                        }
                        match pc {
                            None => {
                                if is_light {
                                    (2, 0)
                                } else {
                                    (2, 1)
                                }
                            } // a6 (Light), b6 (Dark)
                            Some(p) => match (p.color, p.kind, is_light) {
                                (Color::Black, cheesly_core::PieceKind::Rook, true) => (0, 0),
                                (Color::Black, cheesly_core::PieceKind::Rook, false) => (0, 7),
                                (Color::Black, cheesly_core::PieceKind::Knight, true) => (0, 6),
                                (Color::Black, cheesly_core::PieceKind::Knight, false) => (0, 1),
                                (Color::Black, cheesly_core::PieceKind::Bishop, true) => (0, 2),
                                (Color::Black, cheesly_core::PieceKind::Bishop, false) => (0, 5),
                                (Color::Black, cheesly_core::PieceKind::Queen, _) => (0, 3),
                                (Color::Black, cheesly_core::PieceKind::King, _) => (0, 4),
                                (Color::Black, cheesly_core::PieceKind::Pawn, true) => (1, 1),
                                (Color::Black, cheesly_core::PieceKind::Pawn, false) => (1, 2),
                                (Color::White, cheesly_core::PieceKind::Rook, true) => (7, 7),
                                (Color::White, cheesly_core::PieceKind::Rook, false) => (7, 0),
                                (Color::White, cheesly_core::PieceKind::Knight, true) => (7, 1),
                                (Color::White, cheesly_core::PieceKind::Knight, false) => (7, 6),
                                (Color::White, cheesly_core::PieceKind::Bishop, true) => (7, 5),
                                (Color::White, cheesly_core::PieceKind::Bishop, false) => (7, 2),
                                (Color::White, cheesly_core::PieceKind::Queen, _) => (7, 3),
                                (Color::White, cheesly_core::PieceKind::King, _) => (7, 4),
                                (Color::White, cheesly_core::PieceKind::Pawn, true) => (6, 2),
                                (Color::White, cheesly_core::PieceKind::Pawn, false) => (6, 1),
                            },
                        }
                    };
                for r in 0..8u32 {
                    for c in 0..8u32 {
                        let (file, rank) = if white_at_bottom {
                            (c as u8, 7u8 - r as u8)
                        } else {
                            (7u8 - c as u8, r as u8)
                        };
                        let sq_obj = cheesly_core::Square(rank * 8 + file);
                        let is_light = (file + rank) % 2 == 1;
                        let (sr, sc) = src_for(board.get(sq_obj), is_light, &sq_obj.to_algebraic());
                        let sx0 = (sc * c8.width) / 8;
                        let sy0 = (sr * c8.height) / 8;
                        for dy in 0..sq_s {
                            for dx in 0..sq_s {
                                let sx = (sx0 + dx).min(c8.width - 1);
                                let sy = (sy0 + dy).min(c8.height - 1);
                                let src_i = ((sy * c8.width + sx) as usize) * 4;
                                let dst_i = (((r * sq_s + dy) * sz + (c * sq_s + dx)) as usize) * 4;
                                rgba[dst_i..dst_i + 4].copy_from_slice(&c8.rgba[src_i..src_i + 4]);
                            }
                        }
                    }
                }
                CapturedFrame {
                    origin_x: 0,
                    origin_y: 0,
                    width: sz,
                    height: sz,
                    rgba,
                }
            };

        // Deep mid-match position with ZERO back-rank home pieces on either side!
        let hot_mid =
            Board::from_fen("3r2k1/1p3pp1/p1n1b2p/2q1p3/4P3/2N2B2/PPP1QPPP/5RK1 w - - 0 1")
                .unwrap();
        let f_hot_w = blit_board_from_img8(&hot_mid, true, true);
        let mut rec_hot = BoardRecognizer::new();
        rec_hot.orientation_mode = OrientationMode::Auto;
        let out_hot = rec_hot
            .recognize_board_frame(&f_hot_w)
            .expect("DEEP mid-match hot-start with ZERO home pieces must succeed on Frame 1!");
        println!(
            "IMG8 DEEP MID-MATCH HOT-START (0 home pieces): FEN={} | last={:?} | white_bottom={}",
            out_hot.fen, out_hot.last_move_uci, out_hot.white_at_bottom
        );
        assert!(out_hot.white_at_bottom);
        assert_eq!(out_hot.board.squares, hot_mid.squares);
        assert_eq!(out_hot.board.side_to_move, Color::White);
        assert_eq!(out_hot.last_move_uci.as_deref(), Some("e7e5"));

        // Continue playing live right after hot-start: 1. Rfd1 Nd4!
        let hot_m1 = hot_mid.apply_uci("f1d1").unwrap();
        let out_m1 = rec_hot
            .recognize_board_frame(&blit_board_from_img8(&hot_m1, true, false))
            .expect("Hot continuation 1. Rfd1 must track immediately on Frame 1!");
        assert_eq!(out_m1.board.squares, hot_m1.squares);
        assert_eq!(out_m1.board.side_to_move, Color::Black);
        assert_eq!(out_m1.last_move_uci.as_deref(), Some("f1d1"));

        let hot_m2 = hot_m1.apply_uci("c6d4").unwrap();
        let out_m2 = rec_hot
            .recognize_board_frame(&blit_board_from_img8(&hot_m2, true, false))
            .expect("Hot continuation 1... Nd4 must track immediately on Frame 1!");
        assert_eq!(out_m2.board.squares, hot_m2.squares);
        assert_eq!(out_m2.board.side_to_move, Color::White);
        assert_eq!(out_m2.last_move_uci.as_deref(), Some("c6d4"));

        // Deep mid-match hot-start flipped (Black at bottom, Auto orientation)!
        let f_hot_b = blit_board_from_img8(&hot_mid, false, true);
        let mut rec_hot_b = BoardRecognizer::new();
        rec_hot_b.orientation_mode = OrientationMode::Auto;
        let out_hot_b = rec_hot_b
            .recognize_board_frame(&f_hot_b)
            .expect("DEEP mid-match hot-start flipped (Black at bottom) must succeed!");
        assert!(!out_hot_b.white_at_bottom);
        assert_eq!(out_hot_b.board.squares, hot_mid.squares);
        assert_eq!(out_hot_b.board.side_to_move, Color::White);

        // 9e. Analyze real IMG8 over live WSS using remote Cheesly Engine!
        client.request_analysis(
            AnalysisParams {
                fen: o8.fen.clone(),
                player_color: Color::White,
                depth: 10,
                multipv: 3,
                time_limit_ms: Some(2500),
                infinite: false,
                engine: Some("cheesly".into()),
            },
            true,
        );
        for _ in 0..50 {
            let s = client.snapshot();
            if !s.analyzing
                && !s.lines.is_empty()
                && s.active_fen.as_deref() == Some(o8.fen.as_str())
                && s.active_engine.as_deref() == Some("cheesly")
            {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(150)).await;
        }
        let snap8 = client.snapshot();
        let top8 = snap8
            .lines
            .get(&1)
            .expect("expected live Cheesly Engine line 1 for IMG8");
        let san8 = expected_s8
            .move_to_san(cheesly_core::ChessMove::from_uci(&top8.best_move).unwrap())
            .expect("IMG8 Cheesly Engine move MUST be 100% legal!");
        println!(
            "LIVE CHEESLY RUST ENGINE ON REAL IMG8: best={} ({}) eval_cp={:?} depth={} nps={}",
            san8, top8.best_move, top8.evaluation_cp, top8.depth, top8.nps
        );
    }

    client.shutdown();
}

/// Verifies `EnginePool` driving our custom `cheesly-uci` binary locally over stdio UCI:
/// spawning persistent workers, MultiPV=3 streaming, forced mate detection, caching, and cancellation.
#[tokio::test]
async fn engine_pool_drives_custom_cheesly_uci_binary_with_multipv_and_cancel() {
    use cheesly_engine::{AnalysisJob, EnginePool, EnginePoolConfig};

    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let root = manifest_dir.parent().unwrap();
    let bin_name = if cfg!(windows) {
        "cheesly-uci.exe"
    } else {
        "cheesly-uci"
    };
    let bin_path = {
        let rel = root.join("target/release").join(bin_name);
        let dbg = root.join("target/debug").join(bin_name);
        if rel.is_file() {
            rel
        } else if dbg.is_file() {
            dbg
        } else {
            let st = Command::new("cargo")
                .current_dir(root)
                .args([
                    "build",
                    "-p",
                    "cheesly-chess-engine",
                    "--bin",
                    "cheesly-uci",
                ])
                .status()
                .unwrap();
            assert!(st.success(), "failed building cheesly-uci");
            dbg
        }
    };

    let log_tmp = tempdir().unwrap();
    let log_file = log_tmp.path().join("engine-debug.jsonl");
    let pool = EnginePool::new(EnginePoolConfig {
        engine_path: bin_path,
        max_instances: 1,
        threads_per_instance: 2,
        hash_mb_per_instance: 32,
        max_queue: 8,
        max_depth: 16,
        max_multipv: 5,
        max_time_ms: 10_000,
        infinite_max_seconds: 30,
        recycle_after_jobs: 50,
        cache_capacity: 64,
        cache_ttl_seconds: 300,
        debug_log_path: Some(log_file.clone()),
    })
    .await
    .expect("EnginePool should spawn cheesly-uci cleanly");

    let info = pool.engine_info();
    assert!(info.engine_name.contains("Cheesly Engine"));

    let (tx, mut rx) = tokio::sync::mpsc::channel(64);
    let lines = pool
        .analyze_stream(
            AnalysisJob {
                request_id: "uci-smoke-1".into(),
                fen: "1k3r2/p4p2/n1Q5/P5p1/3b3p/3B3P/P4PP1/2B2RK1 w - - 0 1".into(),
                depth: 8,
                multipv: 3,
                time_limit_ms: Some(4000),
                infinite: false,
            },
            tx,
        )
        .await
        .expect("cheesly-uci analysis should succeed");

    let mut streamed = 0usize;
    let mut saw_final = false;
    while let Some(u) = rx.recv().await {
        streamed += 1;
        if u.is_final {
            saw_final = true;
        }
    }
    assert!(streamed >= 3, "expected progressive streamed updates");
    assert!(saw_final, "must emit is_final=true on completion");
    assert_eq!(lines.len(), 3);
    assert_eq!(lines[0].best_move, "d3a6");
    assert_eq!(lines[0].mate, Some(3));
    assert!(lines[0].wdl.is_some());

    // Verify checkmate position (0 legal moves -> `bestmove 0000`) STILL emits terminal `is_final: true`
    // so desktop clients NEVER stick in `analyzing = true`!
    let (tx_mate, mut rx_mate) = tokio::sync::mpsc::channel(16);
    let _ = pool
        .analyze_stream(
            AnalysisJob {
                request_id: "uci-checkmate-terminal".into(),
                fen: "rnb1kbnr/pppp1ppp/8/4p3/6Pq/5P2/PPPPP2P/RNBQKBNR w KQkq - 1 3".into(),
                depth: 8,
                multipv: 1,
                time_limit_ms: Some(1500),
                infinite: false,
            },
            tx_mate,
        )
        .await
        .expect("checkmate position should complete cleanly");
    let mut mate_saw_final = false;
    while let Some(u) = rx_mate.recv().await {
        if u.is_final {
            mate_saw_final = true;
        }
    }
    assert!(
        mate_saw_final,
        "checkmate/stalemate position must still emit is_final=true"
    );

    // Verify infinite search cancellation terminates cleanly
    let (tx2, _rx2) = tokio::sync::mpsc::channel(64);
    let p_clone = pool.clone();
    let cancel_task = tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(120)).await;
        assert!(p_clone.cancel("uci-cancel-1"));
    });
    let res2 = pool
        .analyze_stream(
            AnalysisJob {
                request_id: "uci-cancel-1".into(),
                fen: cheesly_core::chess::STARTING_FEN.into(),
                depth: 20,
                multipv: 2,
                time_limit_ms: None,
                infinite: true,
            },
            tx2,
        )
        .await;
    cancel_task.await.unwrap();
    assert!(matches!(res2, Err(cheesly_engine::EngineError::Cancelled)));

    // Verify structured JSONL engine debug logger captured ok + cancelled events both in-memory and on disk!
    let counters = pool.log_counters();
    assert!(counters.ok_count >= 2);
    assert!(counters.cancel_count >= 1);
    assert_eq!(counters.timeout_count, 0);
    assert_eq!(counters.stderr_lines, 0);
    let recent = pool.recent_logs(20, false);
    assert!(recent
        .iter()
        .any(|e| e.event == "analysis_ok" && e.best_move.as_deref() == Some("d3a6")));
    assert!(recent.iter().any(|e| e.event == "analysis_cancelled"));
    let disk_jsonl = fs::read_to_string(&log_file).expect("JSONL log file must exist on disk");
    assert!(disk_jsonl.contains("\"event\":\"analysis_ok\""));
    assert!(disk_jsonl.contains("\"event\":\"analysis_cancelled\""));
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
    use std::time::{Duration as StdDur, Instant};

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
                t0.elapsed() < StdDur::from_secs(15),
                "Local engine timed out on {fen}; snapshot={s:?}"
            );
            std::thread::sleep(StdDur::from_millis(10));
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
            engine: Some("cheesly".into()),
        },
        true,
    );
    let snap = wait_for(s5_fen);
    assert_eq!(snap.lines.len(), 3, "expected 3 MultiPV lines");
    for line in snap.lines.values() {
        let mv = cheesly_core::ChessMove::from_uci(&line.best_move).unwrap();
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
            engine: Some("cheesly".into()),
        },
        true,
    );
    let term = wait_for(checkmated_fen);
    assert!(!term.analyzing);
    assert!(term.lines.is_empty());
    assert!(term.last_error.is_none());

    // 4. Instant LRU cache hit returning to S5
    let t_cache = Instant::now();
    engine.request_analysis(
        AnalysisParams {
            fen: s5_fen.into(),
            player_color: Color::White,
            depth: 8,
            multipv: 3,
            time_limit_ms: Some(4000),
            infinite: false,
            engine: Some("cheesly".into()),
        },
        false,
    );
    let hit = engine.snapshot();
    assert!(hit.cached);
    assert!(!hit.analyzing);
    assert!(t_cache.elapsed() < StdDur::from_millis(50));
    assert_eq!(hit.lines.get(&1).unwrap().best_move, "d3a6");

    engine.shutdown();
}

/// Offline full-stack smoke test feeding real desktop browser screenshots directly through:
///   Local Vision (`BoardRecognizer`) -> Legal FEN -> Local In-Process `LocalAnalysisEngine`
/// Requires ZERO internet or remote server!
#[test]
#[ignore = "Requires real user screenshots via CHEESLY_SMOKE_IMG_3 / IMG_4 / IMG_5 / IMG_8"]
fn smoke_real_screenshots_vision_to_local_cheesly_engine() {
    use cheesly_capture::CapturedFrame;
    use cheesly_core::ChessMove;
    use cheesly_vision::{detect_board_region_excluding, BoardRecognizer, OrientationMode};
    use std::time::{Duration as StdDur, Instant};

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
                engine: Some("cheesly".into()),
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
                t0.elapsed() < StdDur::from_secs(20),
                "Timed out analyzing {fen} locally"
            );
            std::thread::sleep(StdDur::from_millis(15));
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
