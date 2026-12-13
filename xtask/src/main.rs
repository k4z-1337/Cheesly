use anyhow::{bail, Context, Result};
use cheesly_core::{PublicClientConfig, ReleaseChannel, TrustedPublicKey, TARGET_PLATFORM};
use cheesly_protocol::{
    PublishReleaseRequest, RollbackReleaseRequest, SignedUpdateManifest, UpdateManifest,
};
use cheesly_security::{
    generate_keypair, load_signing_key, save_signing_key, sha256_file, sign_artifact_sha256,
    sign_manifest, verify_signed_manifest, ManifestValidationPolicy,
};
use chrono::{Duration, Utc};
use clap::{Parser, Subcommand};
use semver::Version;
use std::env;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

#[derive(Debug, Parser)]
#[command(
    name = "xtask",
    about = "Cheesly Release Pipeline & Remote Server Management"
)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Debug, Subcommand)]
enum Cmd {
    /// Generate isolated Ed25519 signing keypair and write public config
    Keygen {
        #[arg(long, default_value = "primary-2026")]
        key_id: String,
    },
    /// Validate, build, sign, upload, verify, and atomically publish a Windows release
    Release {
        #[arg(long)]
        version: String,
        #[arg(long, default_value = "stable")]
        channel: String,
        #[arg(long)]
        notes: Vec<String>,
        #[arg(long, default_value_t = false)]
        mandatory: bool,
        #[arg(long, default_value = "1.0.0")]
        min_supported: String,
        #[arg(long, default_value_t = false)]
        skip_checks: bool,
    },
    /// Deploy Cheesly backend server, remote cheesly-uci engine, PostgreSQL schema, systemd & firewall
    DeployServer,
    /// Show systemd service status and live /api/v1/health + /api/v1/status
    ServerStatus,
    /// Tail remote cheesly-server logs from journalctl
    ServerLogs {
        #[arg(long, default_value_t = 100)]
        lines: usize,
    },
    /// Inspect structured remote chess engine debug logs (timings, moves, timeouts, stderr)
    EngineLogs {
        #[arg(long, default_value_t = 60)]
        lines: usize,
        #[arg(long, default_value_t = false)]
        errors_only: bool,
    },
    /// Restart remote cheesly-server service cleanly
    ServerRestart,
    /// Roll back remote cheesly-server binary to previous preserved version
    RollbackServer,
    /// Roll back active desktop release manifest for a channel to a previously retained version
    RollbackRelease {
        #[arg(long, default_value = "stable")]
        channel: String,
        #[arg(long)]
        version: String,
        #[arg(long, default_value = TARGET_PLATFORM)]
        platform: String,
    },
}

#[derive(Debug, Clone)]
struct DeployEnv {
    host: String,
    port: u16,
    ssh_user: String,
    ssh_key_path: Option<PathBuf>,
    ssh_password: Option<String>,
    deploy_path: String,
    domain: String,
    api_base_url: String,
    websocket_url: String,
    update_base_url: String,
    signing_key_path: PathBuf,
    update_public_key: Option<String>,
    update_key_id: String,
    admin_api_token: Option<String>,
    database_url: Option<String>,
    jwt_secret: Option<String>,
    initial_admin_email: Option<String>,
    initial_admin_password: Option<String>,
    engine_threads: usize,
    engine_hash_mb: usize,
    engine_max_instances: usize,
}

impl DeployEnv {
    fn load(root: &Path) -> Result<Self> {
        let env_file = root.join(".env");
        if env_file.is_file() {
            let _ = dotenvy::from_path(&env_file);
        }

        let host = env::var("SERVER_HOST")
            .or_else(|_| env::var("LINUX_HOST"))
            .context("SERVER_HOST or LINUX_HOST must be set in .env")?;
        let ssh_user = env::var("SERVER_SSH_USER")
            .or_else(|_| env::var("LINUX_USER"))
            .unwrap_or_else(|_| "ubuntu".into());
        let ssh_key_path = env::var("SERVER_SSH_KEY_PATH")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from);
        let ssh_password = env::var("SERVER_SSH_PASSWORD")
            .or_else(|_| env::var("LINUX_PASSWORD"))
            .ok()
            .filter(|s| !s.trim().is_empty());
        let port: u16 = env::var("SERVER_PORT")
            .or_else(|_| env::var("PORT"))
            .unwrap_or_else(|_| "8991".into())
            .parse()
            .unwrap_or(8991);
        let domain = env::var("DOMAIN").unwrap_or_else(|_| "cheesly.k4z.dev".into());
        let deploy_path = env::var("SERVER_DEPLOY_PATH").unwrap_or_else(|_| "/opt/cheesly".into());

        let api_base_url = env::var("API_BASE_URL")
            .unwrap_or_else(|_| format!("https://{domain}"))
            .trim_end_matches('/')
            .to_string();
        let websocket_url =
            env::var("WEBSOCKET_URL").unwrap_or_else(|_| format!("wss://{domain}/api/v1/ws"));
        let update_base_url = env::var("UPDATE_BASE_URL")
            .unwrap_or_else(|_| format!("{api_base_url}/api/v1/updates"))
            .trim_end_matches('/')
            .to_string();

        let signing_key_path = PathBuf::from(
            env::var("UPDATE_SIGNING_KEY_PATH")
                .unwrap_or_else(|_| root.join("keys/update-signing.key").display().to_string()),
        );
        let update_public_key = env::var("UPDATE_PUBLIC_KEY")
            .ok()
            .filter(|s| !s.trim().is_empty());
        let update_key_id = env::var("UPDATE_KEY_ID").unwrap_or_else(|_| "primary-2026".into());

        Ok(Self {
            host,
            port,
            ssh_user,
            ssh_key_path,
            ssh_password,
            deploy_path,
            domain,
            api_base_url,
            websocket_url,
            update_base_url,
            signing_key_path,
            update_public_key,
            update_key_id,
            admin_api_token: env::var("ADMIN_API_TOKEN")
                .ok()
                .filter(|s| !s.trim().is_empty()),
            database_url: env::var("DATABASE_URL")
                .ok()
                .filter(|s| !s.trim().is_empty()),
            jwt_secret: env::var("JWT_SECRET").ok().filter(|s| !s.trim().is_empty()),
            initial_admin_email: env::var("INITIAL_ADMIN_EMAIL")
                .ok()
                .filter(|s| !s.trim().is_empty()),
            initial_admin_password: env::var("INITIAL_ADMIN_PASSWORD")
                .ok()
                .filter(|s| !s.trim().is_empty()),
            engine_threads: env::var("CHEESLY_ENGINE_THREADS")
                .or_else(|_| env::var("STOCKFISH_THREADS"))
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(2),
            engine_hash_mb: env::var("CHEESLY_ENGINE_HASH_MB")
                .or_else(|_| env::var("STOCKFISH_HASH_MB"))
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(256),
            engine_max_instances: env::var("CHEESLY_ENGINE_MAX_INSTANCES")
                .or_else(|_| env::var("STOCKFISH_MAX_INSTANCES"))
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(4),
        })
    }
}

fn workspace_root() -> Result<PathBuf> {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    manifest_dir
        .parent()
        .map(Path::to_path_buf)
        .context("could not resolve workspace root")
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    let root = workspace_root()?;

    match cli.cmd {
        Cmd::Keygen { key_id } => cmd_keygen(&root, &key_id),
        Cmd::Release {
            version,
            channel,
            notes,
            mandatory,
            min_supported,
            skip_checks,
        } => {
            cmd_release(
                &root,
                &version,
                &channel,
                notes,
                mandatory,
                &min_supported,
                skip_checks,
            )
            .await
        }
        Cmd::DeployServer => cmd_deploy_server(&root).await,
        Cmd::ServerStatus => cmd_server_status(&root).await,
        Cmd::ServerLogs { lines } => cmd_server_logs(&root, lines),
        Cmd::EngineLogs { lines, errors_only } => cmd_engine_logs(&root, lines, errors_only).await,
        Cmd::ServerRestart => cmd_server_restart(&root),
        Cmd::RollbackServer => cmd_rollback_server(&root),
        Cmd::RollbackRelease {
            channel,
            version,
            platform,
        } => cmd_rollback_release(&root, &channel, &version, &platform).await,
    }
}

fn cmd_keygen(root: &Path, key_id: &str) -> Result<()> {
    let env_cfg = DeployEnv::load(root).ok();
    let key_path = env_cfg
        .as_ref()
        .map(|e| e.signing_key_path.clone())
        .unwrap_or_else(|| root.join("keys/update-signing.key"));

    if key_path.exists() {
        bail!(
            "Signing key already exists at {}. Back it up or remove manually before regenerating.",
            key_path.display()
        );
    }

    let kp = generate_keypair(key_id);
    save_signing_key(&key_path, &kp.private_key_b64)?;

    let api_base = env_cfg
        .as_ref()
        .map(|e| e.api_base_url.clone())
        .unwrap_or_else(|| "https://cheesly.k4z.dev".into());
    let ws_url = env_cfg
        .as_ref()
        .map(|e| e.websocket_url.clone())
        .unwrap_or_else(|| "wss://cheesly.k4z.dev/api/v1/ws".into());
    let upd_base = env_cfg
        .as_ref()
        .map(|e| e.update_base_url.clone())
        .unwrap_or_else(|| format!("{api_base}/api/v1/updates"));

    let pub_cfg = PublicClientConfig {
        api_base_url: api_base,
        websocket_url: ws_url,
        update_base_url: upd_base,
        default_channel: ReleaseChannel::Stable,
        trusted_public_keys: vec![TrustedPublicKey {
            key_id: kp.key_id.clone(),
            public_key_b64: kp.public_key_b64.clone(),
        }],
    };
    let pub_cfg_path = root.join("assets/client_config.json");
    if let Some(p) = pub_cfg_path.parent() {
        fs::create_dir_all(p)?;
    }
    fs::write(&pub_cfg_path, serde_json::to_string_pretty(&pub_cfg)?)?;

    println!("Generated Ed25519 keypair:");
    println!("  Private key saved (isolated): {}", key_path.display());
    println!("  Public client config written: {}", pub_cfg_path.display());
    println!("  UPDATE_KEY_ID={}", kp.key_id);
    println!("  UPDATE_PUBLIC_KEY={}", kp.public_key_b64);
    Ok(())
}

async fn cmd_release(
    root: &Path,
    version_str: &str,
    channel_str: &str,
    notes: Vec<String>,
    mandatory: bool,
    min_supported: &str,
    skip_checks: bool,
) -> Result<()> {
    let env_cfg = DeployEnv::load(root)?;

    // 1. Validate semantic version & channel
    let version = Version::parse(version_str).context("invalid semantic version")?;
    let _min_ver = Version::parse(min_supported).context("invalid minimum supported version")?;
    let channel: ReleaseChannel = channel_str
        .parse()
        .map_err(|e: String| anyhow::anyhow!(e))?;

    println!("[1/14] Validated release v{version} on channel '{channel}'");

    // Synchronize workspace Cargo.toml version so compiled binary reports exact release version!
    sync_workspace_version(root, &version.to_string())?;

    if !skip_checks {
        // 2. Formatting checks
        println!("[2/14] Running cargo fmt --all -- --check...");
        run_local(root, "cargo", &["fmt", "--all", "--", "--check"], &[])?;

        // 3. Clippy
        println!("[3/14] Running cargo clippy --workspace --all-targets -- -D warnings...");
        run_local(
            root,
            "cargo",
            &[
                "clippy",
                "--workspace",
                "--all-targets",
                "--",
                "-D",
                "warnings",
            ],
            &[],
        )?;

        // 4. Automated tests
        println!("[4/14] Running cargo test --workspace...");
        run_local(root, "cargo", &["test", "--workspace"], &[])?;
    } else {
        println!("[2-4/14] Skipped fmt/clippy/test per --skip-checks");
    }

    // Load Ed25519 signing key & verify public key matches
    let signing_key = load_signing_key(&env_cfg.signing_key_path).with_context(|| {
        format!(
            "failed loading isolated Ed25519 private key at {}; run `cargo xtask keygen` first",
            env_cfg.signing_key_path.display()
        )
    })?;
    let derived_pub_b64 = base64::Engine::encode(
        &base64::engine::general_purpose::STANDARD,
        signing_key.verifying_key().to_bytes(),
    );
    if let Some(ref env_pub) = env_cfg.update_public_key {
        if env_pub.trim() != derived_pub_b64 {
            bail!(
                "UPDATE_PUBLIC_KEY in .env does not match private key at {}",
                env_cfg.signing_key_path.display()
            );
        }
    }

    // Public-only build environment for desktop client (NEVER pass secrets!)
    let client_build_env = [
        ("CHEESLY_PUBLIC_API_BASE_URL", env_cfg.api_base_url.as_str()),
        (
            "CHEESLY_PUBLIC_WEBSOCKET_URL",
            env_cfg.websocket_url.as_str(),
        ),
        (
            "CHEESLY_PUBLIC_UPDATE_BASE_URL",
            env_cfg.update_base_url.as_str(),
        ),
        ("CHEESLY_PUBLIC_UPDATE_KEY", derived_pub_b64.as_str()),
        (
            "CHEESLY_PUBLIC_UPDATE_KEY_ID",
            env_cfg.update_key_id.as_str(),
        ),
    ];

    // 5. Build optimized Windows release binary `cheesly.exe`
    println!("[5/14] Building optimized Windows release cheesly...");
    run_local(
        root,
        "cargo",
        &["build", "--release", "-p", "cheesly-client"],
        &client_build_env,
    )?;

    // 6. Build optimized Windows updater binary `cheesly-updater.exe`
    println!("[6/14] Building optimized Windows release cheesly-updater...");
    run_local(
        root,
        "cargo",
        &["build", "--release", "-p", "cheesly-updater"],
        &[],
    )?;

    let exe_suffix = if cfg!(windows) { ".exe" } else { "" };
    let client_bin = root
        .join("target/release")
        .join(format!("cheesly{exe_suffix}"));
    let updater_bin = root
        .join("target/release")
        .join(format!("cheesly-updater{exe_suffix}"));
    if !client_bin.is_file() || !updater_bin.is_file() {
        bail!("Expected release binaries missing in target/release");
    }

    // Optional Windows Authenticode signing when AUTHENTICODE_PFX_PATH is configured
    if let Ok(pfx_path) = env::var("AUTHENTICODE_PFX_PATH") {
        if !pfx_path.trim().is_empty() {
            println!("Signing Windows binaries with Authenticode (signtool)...");
            let pfx_pass = env::var("AUTHENTICODE_PFX_PASSWORD").unwrap_or_default();
            let ts_url = env::var("AUTHENTICODE_TIMESTAMP_URL")
                .unwrap_or_else(|_| "http://timestamp.digicert.com".into());
            for bin in [&client_bin, &updater_bin] {
                run_local(
                    root,
                    "signtool",
                    &[
                        "sign",
                        "/fd",
                        "SHA256",
                        "/f",
                        &pfx_path,
                        "/p",
                        &pfx_pass,
                        "/tr",
                        &ts_url,
                        "/td",
                        "SHA256",
                        &bin.display().to_string(),
                    ],
                    &[],
                )?;
            }
        }
    }

    // 7. Package release archive (strictly NO .env, NO Stockfish, NO private keys!)
    println!("[7/14] Packaging release archive...");
    let dist_dir = root.join("dist");
    fs::create_dir_all(&dist_dir)?;
    let zip_name = format!("Cheesly-{version}-{TARGET_PLATFORM}.zip");
    let zip_path = dist_dir.join(&zip_name);

    // Ensure fresh public-only client_config.json
    let pub_cfg = PublicClientConfig {
        api_base_url: env_cfg.api_base_url.clone(),
        websocket_url: env_cfg.websocket_url.clone(),
        update_base_url: env_cfg.update_base_url.clone(),
        default_channel: ReleaseChannel::Stable,
        trusted_public_keys: vec![TrustedPublicKey {
            key_id: env_cfg.update_key_id.clone(),
            public_key_b64: derived_pub_b64.clone(),
        }],
    };
    let pub_cfg_bytes = serde_json::to_vec_pretty(&pub_cfg)?;
    fs::create_dir_all(root.join("assets"))?;
    fs::write(root.join("assets/client_config.json"), &pub_cfg_bytes)?;

    {
        let zip_file = File::create(&zip_path)?;
        let mut zip = ZipWriter::new(zip_file);
        let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);

        add_file_to_zip(&mut zip, &client_bin, &format!("cheesly{exe_suffix}"), opts)?;
        add_file_to_zip(
            &mut zip,
            &updater_bin,
            &format!("cheesly-updater{exe_suffix}"),
            opts,
        )?;
        zip.start_file("client_config.json", opts)?;
        zip.write_all(&pub_cfg_bytes)?;

        // Include non-sensitive legal docs in the package
        let docs_dir = root.join("docs");
        if docs_dir.is_dir() {
            for entry in fs::read_dir(&docs_dir)? {
                let entry = entry?;
                let p = entry.path();
                if p.is_file() {
                    let name = format!("docs/{}", entry.file_name().to_string_lossy());
                    add_file_to_zip(&mut zip, &p, &name, opts)?;
                }
            }
        }
        zip.finish()?;
    }

    // 8. Generate SHA-256 checksum
    let (sha256, size_bytes) = sha256_file(&zip_path)?;
    fs::write(
        dist_dir.join(format!("{zip_name}.sha256")),
        format!("{sha256}  {zip_name}\n"),
    )?;
    println!("[8/14] Computed SHA-256: {sha256} ({size_bytes} bytes)");

    // 9. Sign release artifact digest with Ed25519
    let artifact_signature = sign_artifact_sha256(&signing_key, &sha256);
    fs::write(
        dist_dir.join(format!("{zip_name}.sig")),
        &artifact_signature,
    )?;
    println!(
        "[9/14] Signed artifact digest with Ed25519 key '{}'",
        env_cfg.update_key_id
    );

    // 10. Generate & sign canonical update manifest
    let changelog = if notes.is_empty() {
        vec![format!("Cheesly v{version} ({channel}) release")]
    } else {
        notes
    };
    let now = Utc::now();
    let sequence = now.timestamp() as u64;
    let manifest = UpdateManifest {
        version: version.to_string(),
        channel,
        platform: TARGET_PLATFORM.to_string(),
        published_at: now,
        expires_at: now + Duration::days(90),
        sequence,
        download_url: format!(
            "{}/download/{}/{}",
            env_cfg.update_base_url, version, TARGET_PLATFORM
        ),
        sha256: sha256.clone(),
        artifact_signature,
        size_bytes,
        minimum_supported_version: min_supported.to_string(),
        mandatory,
        changelog,
    };
    let signed_manifest = sign_manifest(&signing_key, &env_cfg.update_key_id, manifest)?;
    let manifest_path = dist_dir.join(format!("manifest-{version}-{channel}.json"));
    fs::write(&manifest_path, serde_json::to_vec_pretty(&signed_manifest)?)?;
    println!("[10/14] Generated and signed canonical manifest");

    // 11. Upload release archive to remote server via authenticated Admin API
    let admin_token = env_cfg
        .admin_api_token
        .as_deref()
        .context("ADMIN_API_TOKEN must be set in .env to publish releases")?;
    let http = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(300))
        .build()?;

    println!("[11/14] Uploading archive to {}...", env_cfg.api_base_url);
    let upload_url = format!(
        "{}/api/v1/admin/releases/upload/{}/{}",
        env_cfg.api_base_url, version, TARGET_PLATFORM
    );
    let zip_bytes = fs::read(&zip_path)?;
    let upload_resp = http
        .post(&upload_url)
        .header("X-Admin-Token", admin_token)
        .header("Content-Type", "application/zip")
        .body(zip_bytes)
        .send()
        .await?;
    if !upload_resp.status().is_success() {
        let st = upload_resp.status();
        let body = upload_resp.text().await.unwrap_or_default();
        bail!("Release upload failed (HTTP {st}): {body}");
    }
    let upload_json: serde_json::Value = upload_resp.json().await?;

    // 12. Verify uploaded file SHA-256 and size on server
    let remote_sha = upload_json
        .get("sha256")
        .and_then(|v| v.as_str())
        .unwrap_or_default();
    let remote_size = upload_json
        .get("size_bytes")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    if !remote_sha.eq_ignore_ascii_case(&sha256) || remote_size != size_bytes {
        bail!(
            "Uploaded artifact verification mismatch! local=({sha256}, {size_bytes}) remote=({remote_sha}, {remote_size})"
        );
    }
    println!("[12/14] Verified uploaded artifact SHA-256 & byte size on remote server");

    // 13. Atomically publish the signed manifest
    println!("[13/14] Atomically publishing signed manifest...");
    let publish_url = format!("{}/api/v1/admin/releases/publish", env_cfg.api_base_url);
    let pub_resp = http
        .post(&publish_url)
        .header("X-Admin-Token", admin_token)
        .json(&PublishReleaseRequest {
            signed_manifest: signed_manifest.clone(),
            set_active: true,
        })
        .send()
        .await?;
    if !pub_resp.status().is_success() {
        let st = pub_resp.status();
        let body = pub_resp.text().await.unwrap_or_default();
        bail!("Manifest publish failed (HTTP {st}): {body}");
    }

    // 14. Verify live public update endpoint serves the new release with valid Ed25519 signature!
    println!("[14/14] Verifying live update endpoint serves v{version}...");
    let latest_url = format!(
        "{}/latest?channel={}&platform={}",
        env_cfg.update_base_url,
        channel.as_str(),
        TARGET_PLATFORM
    );
    let verify_resp = http.get(&latest_url).send().await?;
    if !verify_resp.status().is_success() {
        bail!(
            "Verification GET {latest_url} failed with HTTP {}",
            verify_resp.status()
        );
    }
    let live_manifest: SignedUpdateManifest = verify_resp.json().await?;
    let policy = ManifestValidationPolicy {
        expected_platform: TARGET_PLATFORM.to_string(),
        expected_channel: channel,
        installed_version: Version::parse(min_supported).unwrap_or_else(|_| Version::new(0, 0, 0)),
        last_seen_sequence: 0,
        trusted_keys: vec![TrustedPublicKey {
            key_id: env_cfg.update_key_id.clone(),
            public_key_b64: derived_pub_b64,
        }],
        require_https: latest_url.starts_with("https://"),
    };
    let live_ver = verify_signed_manifest(&live_manifest, &policy)?;
    if live_ver != version {
        bail!("Live endpoint returned v{live_ver} instead of expected v{version}");
    }

    println!(
        "SUCCESS: Cheesly v{version} ({channel}) is live, signed, and verified at {latest_url}"
    );
    Ok(())
}

async fn cmd_deploy_server(root: &Path) -> Result<()> {
    let env_cfg = DeployEnv::load(root)?;
    println!(
        "Deploying Cheesly remote server to {}@{}:{} ({})...",
        env_cfg.ssh_user, env_cfg.host, env_cfg.port, env_cfg.domain
    );

    // Build clean source tarball excluding target/, .env, keys/, dist/
    let bundle_path = root.join("target/cheesly-server-src.tar.gz");
    fs::create_dir_all(root.join("target"))?;
    create_source_bundle(root, &bundle_path)?;

    let admin_token = env_cfg
        .admin_api_token
        .clone()
        .context("ADMIN_API_TOKEN must be set in .env before deploying server")?;
    let jwt_secret = env_cfg
        .jwt_secret
        .clone()
        .context("JWT_SECRET must be set in .env before deploying server")?;
    let db_url = env_cfg
        .database_url
        .clone()
        .context("DATABASE_URL must be set in .env before deploying server")?;
    let update_pub = env_cfg
        .update_public_key
        .clone()
        .context("UPDATE_PUBLIC_KEY must be set in .env before deploying server")?;

    // Build isolated /etc/cheesly/server.env content (never touches unrelated services)
    let mut server_env = format!(
        "SERVER_BIND_HOST=0.0.0.0\n\
         SERVER_PORT={}\n\
         DOMAIN={}\n\
         API_BASE_URL={}\n\
         DATABASE_URL={}\n\
         JWT_SECRET={}\n\
         ADMIN_API_TOKEN={}\n\
         UPDATE_PUBLIC_KEY={}\n\
         UPDATE_KEY_ID={}\n\
         CHEESLY_ENGINE_PATH=/opt/cheesly/bin/cheesly-uci\n\
         CHEESLY_ENGINE_THREADS={}\n\
         CHEESLY_ENGINE_HASH_MB={}\n\
         CHEESLY_ENGINE_MAX_INSTANCES={}\n\
         CHEESLY_ENGINE_MAX_QUEUE=64\n\
         CHEESLY_ENGINE_MAX_DEPTH=30\n\
         CHEESLY_ENGINE_MAX_TIME_MS=30000\n\
         CHEESLY_ENGINE_RECYCLE_AFTER_JOBS=250\n\
         CHEESLY_RELEASES_DIR=/var/lib/cheesly/releases\n\
         CHEESLY_MANIFESTS_DIR=/var/lib/cheesly/manifests\n\
         CHEESLY_LOG_DIR=/var/log/cheesly\n\
         RUST_LOG=info,cheesly_server=info,cheesly_engine=info\n",
        env_cfg.port,
        env_cfg.domain,
        env_cfg.api_base_url,
        db_url,
        jwt_secret,
        admin_token,
        update_pub,
        env_cfg.update_key_id,
        env_cfg.engine_threads,
        env_cfg.engine_hash_mb,
        env_cfg.engine_max_instances
    );
    if let (Some(em), Some(pw)) = (
        &env_cfg.initial_admin_email,
        &env_cfg.initial_admin_password,
    ) {
        server_env.push_str(&format!(
            "INITIAL_ADMIN_EMAIL={em}\nINITIAL_ADMIN_PASSWORD={pw}\n"
        ));
    }

    let tmp_env = root.join("target/cheesly-server.env.tmp");
    fs::write(&tmp_env, &server_env)?;

    // Upload source tarball, server.env, and deployment scripts
    remote_upload(&env_cfg, &bundle_path, "/tmp/cheesly-server-src.tar.gz")?;
    remote_upload(&env_cfg, &tmp_env, "/tmp/cheesly-server.env")?;
    let _ = fs::remove_file(&tmp_env);

    remote_upload(
        &env_cfg,
        &root.join("deployment/cheesly-server.service"),
        "/tmp/cheesly-server.service",
    )?;
    remote_upload(
        &env_cfg,
        &root.join("deployment/cheesly.logrotate"),
        "/tmp/cheesly.logrotate",
    )?;
    remote_upload(
        &env_cfg,
        &root.join("deployment/deploy_remote.sh"),
        "/tmp/cheesly-deploy-remote.sh",
    )?;

    let out = remote_exec(
        &env_cfg,
        &format!(
            "chmod +x /tmp/cheesly-deploy-remote.sh && \
             CHEESLY_PORT={} CHEESLY_DEPLOY_PATH={} bash /tmp/cheesly-deploy-remote.sh",
            env_cfg.port, env_cfg.deploy_path
        ),
    )?;
    println!("{out}");

    // Verify local & public health endpoints
    let http = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(15))
        .build()?;
    let health_url = format!("{}/api/v1/health", env_cfg.api_base_url);
    println!("Verifying public health endpoint {health_url}...");
    match http.get(&health_url).send().await {
        Ok(r) if r.status().is_success() => {
            println!("Public health OK: {}", r.text().await.unwrap_or_default());
        }
        Ok(r) => {
            println!(
                "Warning: Public URL returned HTTP {} ({})",
                r.status(),
                r.text().await.unwrap_or_default()
            );
        }
        Err(e) => {
            println!("Warning: Public URL check error ({e}); check Cloudflare Origin SSL/port 8991 settings.");
        }
    }
    Ok(())
}

async fn cmd_server_status(root: &Path) -> Result<()> {
    let env_cfg = DeployEnv::load(root)?;
    let out = remote_exec(
        &env_cfg,
        &format!(
            "sudo systemctl status cheesly-server --no-pager -l; \
             echo '--- LOCAL HEALTH ---'; \
             curl -sS http://127.0.0.1:{}/api/v1/health; echo ''; \
             echo '--- LOCAL STATUS ---'; \
             curl -sS http://127.0.0.1:{}/api/v1/status; echo ''",
            env_cfg.port, env_cfg.port
        ),
    )?;
    println!("{out}");
    Ok(())
}

fn cmd_server_logs(root: &Path, lines: usize) -> Result<()> {
    let env_cfg = DeployEnv::load(root)?;
    let out = remote_exec(
        &env_cfg,
        &format!("sudo journalctl -u cheesly-server -n {lines} --no-pager"),
    )?;
    println!("{out}");
    Ok(())
}

fn cmd_server_restart(root: &Path) -> Result<()> {
    let env_cfg = DeployEnv::load(root)?;
    let out = remote_exec(
        &env_cfg,
        &format!(
            "sudo systemctl restart cheesly-server && sleep 2 && \
             sudo systemctl is-active cheesly-server && \
             curl -fsS http://127.0.0.1:{}/api/v1/health",
            env_cfg.port
        ),
    )?;
    println!("{out}");
    Ok(())
}

fn cmd_rollback_server(root: &Path) -> Result<()> {
    let env_cfg = DeployEnv::load(root)?;
    let out = remote_exec(
        &env_cfg,
        &format!(
            "set -e; \
             if [ ! -f /opt/cheesly/bin/cheesly-server.prev ]; then echo 'No previous backend binary found'; exit 1; fi; \
             sudo systemctl stop cheesly-server; \
             sudo cp /opt/cheesly/bin/cheesly-server /opt/cheesly/bin/cheesly-server.failed; \
             sudo mv /opt/cheesly/bin/cheesly-server.prev /opt/cheesly/bin/cheesly-server; \
             sudo chmod 755 /opt/cheesly/bin/cheesly-server; \
             sudo systemctl start cheesly-server; \
             sleep 2; \
             curl -fsS http://127.0.0.1:{}/api/v1/health",
            env_cfg.port
        ),
    )?;
    println!("Backend rollback succeeded:\n{out}");
    Ok(())
}

async fn cmd_rollback_release(
    root: &Path,
    channel_str: &str,
    target_version: &str,
    platform: &str,
) -> Result<()> {
    let env_cfg = DeployEnv::load(root)?;
    let channel: ReleaseChannel = channel_str
        .parse()
        .map_err(|e: String| anyhow::anyhow!(e))?;
    let admin_token = env_cfg
        .admin_api_token
        .as_deref()
        .context("ADMIN_API_TOKEN must be set in .env")?;

    let http = reqwest::Client::new();
    let url = format!("{}/api/v1/admin/releases/rollback", env_cfg.api_base_url);
    let resp = http
        .post(&url)
        .header("X-Admin-Token", admin_token)
        .json(&RollbackReleaseRequest {
            channel,
            platform: platform.to_string(),
            target_version: target_version.to_string(),
        })
        .send()
        .await?;
    let status = resp.status();
    let body = resp.text().await.unwrap_or_default();
    if !status.is_success() {
        bail!("Rollback release failed (HTTP {status}): {body}");
    }
    println!("Release rolled back: {body}");
    Ok(())
}

// ============================================================================
// Helpers
// ============================================================================

fn sync_workspace_version(root: &Path, version: &str) -> Result<()> {
    let cargo_path = root.join("Cargo.toml");
    let content = fs::read_to_string(&cargo_path)?;
    let mut out = String::with_capacity(content.len());
    let mut in_pkg = false;
    let mut replaced = false;
    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed == "[workspace.package]" {
            in_pkg = true;
        } else if trimmed.starts_with('[') {
            in_pkg = false;
        }
        if in_pkg && trimmed.starts_with("version = ") && !replaced {
            out.push_str(&format!("version = \"{version}\"\n"));
            replaced = true;
        } else {
            out.push_str(line);
            out.push('\n');
        }
    }
    fs::write(&cargo_path, out)?;
    Ok(())
}

fn run_local(cwd: &Path, program: &str, args: &[&str], extra_env: &[(&str, &str)]) -> Result<()> {
    let mut cmd = Command::new(program);
    cmd.current_dir(cwd).args(args);
    for &(k, v) in extra_env {
        cmd.env(k, v);
    }
    let status = cmd
        .status()
        .with_context(|| format!("failed to run {program}"))?;
    if !status.success() {
        bail!(
            "command `{program} {}` failed with {status}",
            args.join(" ")
        );
    }
    Ok(())
}

fn add_file_to_zip(
    zip: &mut ZipWriter<File>,
    src: &Path,
    zip_name: &str,
    opts: SimpleFileOptions,
) -> Result<()> {
    zip.start_file(zip_name, opts)?;
    let mut f = File::open(src)?;
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        zip.write_all(&buf[..n])?;
    }
    Ok(())
}

fn create_source_bundle(root: &Path, out_tar_gz: &Path) -> Result<()> {
    // Use tar on Windows/Linux (bsdtar is built into Windows 10/11)
    let status = Command::new("tar")
        .current_dir(root)
        .args([
            "-czf",
            &out_tar_gz.display().to_string(),
            "--exclude=target",
            "--exclude=.env",
            "--exclude=keys",
            "--exclude=dist",
            "--exclude=.git",
            "Cargo.toml",
            "Cargo.lock",
            "crates",
            "xtask",
            "tests",
            "deployment",
            "assets",
            "docs",
        ])
        .status()
        .context("failed to execute tar for server source bundle")?;
    if !status.success() {
        // Retry without Cargo.lock if not yet generated
        let status2 = Command::new("tar")
            .current_dir(root)
            .args([
                "-czf",
                &out_tar_gz.display().to_string(),
                "--exclude=target",
                "--exclude=.env",
                "--exclude=keys",
                "--exclude=dist",
                "--exclude=.git",
                "Cargo.toml",
                "crates",
                "xtask",
                "tests",
                "deployment",
                "assets",
                "docs",
            ])
            .status()?;
        if !status2.success() {
            bail!("tar failed creating source bundle");
        }
    }
    Ok(())
}

/// Executes a remote command over SSH.
/// Uses OpenSSH key auth when `SERVER_SSH_KEY_PATH` is configured; falls back to paramiko via env var
/// (never placing passwords on command line arguments!) when password auth is configured in `.env`.
fn remote_exec(cfg: &DeployEnv, remote_cmd: &str) -> Result<String> {
    if let Some(ref key_path) = cfg.ssh_key_path {
        let output = Command::new("ssh")
            .args([
                "-i",
                &key_path.display().to_string(),
                "-o",
                "StrictHostKeyChecking=accept-new",
                &format!("{}@{}", cfg.ssh_user, cfg.host),
                remote_cmd,
            ])
            .output()
            .context("ssh command failed")?;
        let stdout = String::from_utf8_lossy(&output.stdout).to_string();
        let stderr = String::from_utf8_lossy(&output.stderr).to_string();
        if !output.status.success() {
            bail!("remote SSH command failed:\nSTDOUT:\n{stdout}\nSTDERR:\n{stderr}");
        }
        return Ok(stdout);
    }

    let password = cfg
        .ssh_password
        .as_deref()
        .context("Neither SERVER_SSH_KEY_PATH nor LINUX_PASSWORD is configured in .env")?;

    let py_script = r#"
import os, sys, paramiko
c = paramiko.SSHClient()
c.set_missing_host_key_policy(paramiko.AutoAddPolicy())
c.connect(os.environ['CHEESLY_SSH_HOST'], username=os.environ['CHEESLY_SSH_USER'], password=os.environ['CHEESLY_SSH_PASS'], timeout=30)
stdin, stdout, stderr = c.exec_command(os.environ['CHEESLY_REMOTE_CMD'])
out = stdout.read().decode('utf-8', 'replace')
err = stderr.read().decode('utf-8', 'replace')
code = stdout.channel.recv_exit_status()
c.close()
sys.stdout.write(out)
if err:
    sys.stderr.write(err)
sys.exit(code)
"#;

    let output = Command::new("python")
        .arg("-c")
        .arg(py_script)
        .env("CHEESLY_SSH_HOST", &cfg.host)
        .env("CHEESLY_SSH_USER", &cfg.ssh_user)
        .env("CHEESLY_SSH_PASS", password)
        .env("CHEESLY_REMOTE_CMD", remote_cmd)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .context("python paramiko SSH execution failed")?;

    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();
    if !output.status.success() {
        bail!("remote SSH command failed:\nSTDOUT:\n{stdout}\nSTDERR:\n{stderr}");
    }
    Ok(stdout)
}

fn remote_upload(cfg: &DeployEnv, local_path: &Path, remote_path: &str) -> Result<()> {
    if let Some(ref key_path) = cfg.ssh_key_path {
        let status = Command::new("scp")
            .args([
                "-i",
                &key_path.display().to_string(),
                "-o",
                "StrictHostKeyChecking=accept-new",
                &local_path.display().to_string(),
                &format!("{}@{}:{}", cfg.ssh_user, cfg.host, remote_path),
            ])
            .status()?;
        if !status.success() {
            bail!("scp upload failed for {}", local_path.display());
        }
        return Ok(());
    }

    let password = cfg
        .ssh_password
        .as_deref()
        .context("Neither SERVER_SSH_KEY_PATH nor LINUX_PASSWORD is configured in .env")?;

    let py_script = r#"
import os, paramiko
c = paramiko.SSHClient()
c.set_missing_host_key_policy(paramiko.AutoAddPolicy())
c.connect(os.environ['CHEESLY_SSH_HOST'], username=os.environ['CHEESLY_SSH_USER'], password=os.environ['CHEESLY_SSH_PASS'], timeout=30)
sftp = c.open_sftp()
sftp.put(os.environ['CHEESLY_LOCAL_PATH'], os.environ['CHEESLY_REMOTE_PATH'])
sftp.close()
c.close()
"#;

    let status = Command::new("python")
        .arg("-c")
        .arg(py_script)
        .env("CHEESLY_SSH_HOST", &cfg.host)
        .env("CHEESLY_SSH_USER", &cfg.ssh_user)
        .env("CHEESLY_SSH_PASS", password)
        .env("CHEESLY_LOCAL_PATH", local_path)
        .env("CHEESLY_REMOTE_PATH", remote_path)
        .status()
        .context("python paramiko SFTP upload failed")?;
    if !status.success() {
        bail!("SFTP upload failed for {}", local_path.display());
    }
    Ok(())
}

async fn cmd_engine_logs(root: &Path, lines: usize, errors_only: bool) -> Result<()> {
    let cfg = DeployEnv::load(root)?;
    let admin_token = cfg
        .admin_api_token
        .as_deref()
        .context("ADMIN_API_TOKEN must be set in .env to fetch remote engine logs")?;
    let client = reqwest::Client::builder()
        .user_agent("Cheesly-XTask/1.2.2")
        .timeout(std::time::Duration::from_secs(20))
        .build()?;
    let url = format!(
        "{}/api/v1/admin/engine/logs?limit={}&errors_only={}",
        cfg.api_base_url, lines, errors_only
    );
    let resp = client
        .get(&url)
        .header("X-Admin-Token", admin_token)
        .send()
        .await
        .context("Failed to query /api/v1/admin/engine/logs")?;
    if !resp.status().is_success() {
        let code = resp.status();
        let body = resp.text().await.unwrap_or_default();
        bail!("Engine logs endpoint returned {code}: {body}");
    }
    let body: serde_json::Value = resp.json().await?;
    println!("=== Remote Cheesly Engine Debug Summary ===");
    println!(
        "Log file : {}",
        body["log_file"].as_str().unwrap_or("(in-memory)")
    );
    println!("Counters : {}", body["counters"]);
    println!("Pool     : {}", body["stats"]);
    println!("=== Recent Events ({}) ===", body["count"]);
    if let Some(arr) = body["entries"].as_array() {
        for e in arr {
            let ts = e["timestamp"].as_str().unwrap_or("");
            let ev = e["event"].as_str().unwrap_or("");
            let wid = e["worker_id"]
                .as_u64()
                .map(|w| format!("w{w}"))
                .unwrap_or_else(|| "w-".into());
            let dt = e["elapsed_ms"]
                .as_u64()
                .map(|m| format!("{m}ms"))
                .unwrap_or_else(|| "-".into());
            let d = e["final_depth"]
                .as_u64()
                .map(|x| format!("d{x}"))
                .unwrap_or_else(|| "-".into());
            let bm = e["best_move"].as_str().unwrap_or("-");
            let fen = e["fen"].as_str().unwrap_or("");
            let err = e["error"].as_str().unwrap_or("");
            if err.is_empty() {
                println!("[{ts}] {ev:18} {wid} {dt:>6} {d:>3} bm={bm:<6} fen={fen}");
            } else {
                println!("[{ts}] {ev:18} {wid} {dt:>6} err=\"{err}\" fen={fen}");
            }
            if let Some(tail) = e["stderr_tail"].as_array() {
                for line in tail {
                    if let Some(s) = line.as_str() {
                        println!("    stderr: {s}");
                    }
                }
            }
        }
    }
    Ok(())
}
