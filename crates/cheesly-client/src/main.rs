use cheesly_analysis::{AnalysisParams, LocalAnalysisEngine};
use cheesly_core::{Color, PublicClientConfig, APP_NAME, APP_VERSION};
use cheesly_storage::LocalStore;
use cheesly_ui::CheeslyApp;
use cheesly_updater::write_startup_handshake_ack;
use clap::Parser;
use std::fs::OpenOptions;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tracing::{info, warn};
use tracing_subscriber::fmt::MakeWriter;
use tracing_subscriber::EnvFilter;

const CLIENT_LOG_MAX_BYTES: u64 = 2 * 1024 * 1024; // 2 MiB rotating local debug log

/// Dual tee writer: writes structured debug logs to a rotating local file (`logs/cheesly-debug.log`)
/// AND mirrors to stderr when running from a terminal. Strictly logs FEN/WS/timing metadata only.
#[derive(Clone)]
struct TeeLogWriter {
    path: PathBuf,
    lock: Arc<Mutex<()>>,
}

impl TeeLogWriter {
    fn new(log_dir: &Path) -> Self {
        let _ = std::fs::create_dir_all(log_dir);
        Self {
            path: log_dir.join("cheesly-debug.log"),
            lock: Arc::new(Mutex::new(())),
        }
    }
}

struct TeeLogGuard {
    path: PathBuf,
    lock: Arc<Mutex<()>>,
}

impl Write for TeeLogGuard {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let _ = io::stderr().write_all(buf);
        let _g = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        if let Ok(meta) = std::fs::metadata(&self.path) {
            if meta.len() >= CLIENT_LOG_MAX_BYTES {
                let p1 = PathBuf::from(format!("{}.1", self.path.display()));
                let p2 = PathBuf::from(format!("{}.2", self.path.display()));
                let _ = std::fs::remove_file(&p2);
                let _ = std::fs::rename(&p1, &p2);
                let _ = std::fs::rename(&self.path, &p1);
            }
        }
        if let Ok(mut f) = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
        {
            let _ = f.write_all(buf);
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        let _ = io::stderr().flush();
        Ok(())
    }
}

impl<'a> MakeWriter<'a> for TeeLogWriter {
    type Writer = TeeLogGuard;

    fn make_writer(&'a self) -> Self::Writer {
        TeeLogGuard {
            path: self.path.clone(),
            lock: self.lock.clone(),
        }
    }
}

#[derive(Debug, Parser)]
#[command(name = "cheesly", version = APP_VERSION, about = "Cheesly Native Windows Chess Analysis Client")]
struct CliArgs {
    /// Set by cheesly-updater.exe after an update to confirm healthy startup.
    #[arg(long)]
    post_update_handshake: Option<PathBuf>,
    /// Nonce paired with --post-update-handshake.
    #[arg(long)]
    handshake_nonce: Option<String>,
    /// Optional isolated data directory override (useful for automated tests).
    #[arg(long)]
    data_dir: Option<PathBuf>,
    /// Performs startup initialization, DB check, and handshake ACK without opening a GUI window.
    #[arg(long, default_value_t = false)]
    headless_verify: bool,
}

fn load_public_config() -> PublicClientConfig {
    let mut cfg = PublicClientConfig::load_default();

    // Optionally load ONLY non-secret public client_config.json bundled alongside cheesly.exe
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            for candidate in [
                dir.join("client_config.json"),
                dir.join("assets").join("client_config.json"),
            ] {
                if candidate.is_file() {
                    if let Ok(raw) = std::fs::read_to_string(&candidate) {
                        if let Ok(parsed) = serde_json::from_str::<PublicClientConfig>(&raw) {
                            cfg = parsed;
                            break;
                        }
                    }
                }
            }
        }
    }
    cfg
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args = CliArgs::parse();
    let public_config = load_public_config();

    let store = match &args.data_dir {
        Some(dir) => Arc::new(LocalStore::open_in_dir(dir)?),
        None => Arc::new(LocalStore::open_default()?),
    };

    let log_dir = store.data_dir().join("logs");
    let tee_writer = TeeLogWriter::new(&log_dir);
    let env_filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new("info,cheesly_analysis=debug,cheesly_updater=debug"));
    tracing_subscriber::fmt()
        .with_env_filter(env_filter)
        .with_ansi(false)
        .with_writer(tee_writer)
        .init();
    info!(log_dir = %log_dir.display(), version = APP_VERSION, "Cheesly local debug logging active");

    // Confirm SQLite preferences load cleanly before acknowledging post-update startup health!
    let prefs = store.load_preferences()?;
    let start_always_on_top = !prefs.arrow_default_migrated || prefs.always_on_top;

    if let (Some(handshake_file), Some(nonce)) =
        (&args.post_update_handshake, &args.handshake_nonce)
    {
        match write_startup_handshake_ack(handshake_file, nonce) {
            Ok(()) => info!(
                version = APP_VERSION,
                "Post-update startup health handshake acknowledged"
            ),
            Err(e) => warn!(error = %e, "Failed to write post-update health handshake"),
        }
    }

    if args.headless_verify {
        // Verify local in-process Cheesly Engine 4.0 starts, solves Mate-in-1 (Qxf7# = h5f7), and shuts down cleanly!
        let local_engine = LocalAnalysisEngine::start(2, 32);
        let test_fen = "r1bqkb1r/pppp1ppp/2n2n2/4p2Q/2B1P3/8/PPPP1PPP/RNB1K1NR w KQkq - 4 4";
        local_engine.request_analysis(
            AnalysisParams {
                fen: test_fen.into(),
                player_color: Color::White,
                depth: 6,
                multipv: 3,
                time_limit_ms: Some(2000),
                infinite: false,
                engine: Some("cheesly".into()),
            },
            true,
        );
        let start = std::time::Instant::now();
        let mut verified_best = None;
        let mut verified_lines = 0usize;
        while start.elapsed() < std::time::Duration::from_secs(10) {
            let snap = local_engine.snapshot();
            if snap.active_fen.as_deref() == Some(test_fen) && !snap.analyzing {
                verified_lines = snap.lines.len();
                verified_best = snap.lines.get(&1).map(|l| (l.best_move.clone(), l.mate));
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        local_engine.shutdown();
        match verified_best {
            Some((ref bm, Some(1))) if bm == "h5f7" && verified_lines >= 1 => {
                info!(
                    app = APP_NAME,
                    version = APP_VERSION,
                    mode = "local",
                    best_move = %bm,
                    multipv_lines = verified_lines,
                    elapsed_ms = start.elapsed().as_millis() as u64,
                    "Headless startup & local Cheesly Engine verification succeeded"
                );
                return Ok(());
            }
            other => {
                return Err(format!(
                    "Local engine headless verification failed (expected h5f7 +M1, got {other:?}, lines={verified_lines})"
                )
                .into());
            }
        }
    }

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    let handle = rt.handle().clone();

    let mut vp = egui::ViewportBuilder::default()
        .with_title(format!("{APP_NAME} v{APP_VERSION}"))
        .with_inner_size([345.0, 445.0])
        .with_min_inner_size([300.0, 320.0])
        .with_max_inner_size([460.0, 680.0])
        .with_position([24.0, 80.0]);
    if start_always_on_top {
        vp = vp.with_always_on_top();
    }

    let native_options = eframe::NativeOptions {
        // Never restore old oversized persisted window geometry from earlier builds
        persist_window: false,
        viewport: vp,
        ..Default::default()
    };

    eframe::run_native(
        APP_NAME,
        native_options,
        Box::new(move |_cc| Ok(Box::new(CheeslyApp::new(handle, public_config, store)))),
    )?;

    Ok(())
}
