use cheesly_core::{ReleaseChannel, TrustedPublicKey};
use cheesly_protocol::SignedUpdateManifest;
use cheesly_security::{
    safe_extract_zip, verify_artifact_file, verify_authenticode, verify_signed_manifest,
    ManifestValidationPolicy, SafeExtractLimits, SecurityError,
};
use futures_util::StreamExt;
use semver::Version;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use thiserror::Error;
use tokio::io::AsyncWriteExt;
use tracing::{info, warn};
use uuid::Uuid;

#[derive(Debug, Error)]
pub enum UpdaterError {
    #[error("HTTP error: {0}")]
    Http(#[from] reqwest::Error),
    #[error("Security verification failed: {0}")]
    Security(#[from] SecurityError),
    #[error("Server returned status {status}: {body}")]
    ServerStatus { status: u16, body: String },
    #[error("Version parse error: {0}")]
    Semver(#[from] semver::Error),
    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),
    #[error("Serialization error: {0}")]
    Serde(#[from] serde_json::Error),
    #[error("Updater binary missing: {0}")]
    MissingUpdaterBinary(String),
}

#[derive(Debug, Clone)]
pub struct UpdateConfig {
    pub update_base_url: String,
    pub trusted_keys: Vec<TrustedPublicKey>,
    pub channel: ReleaseChannel,
    pub platform: String,
    pub installed_version: Version,
    pub data_dir: PathBuf,
    pub require_https: bool,
    pub require_authenticode: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StagedMarker {
    pub version: String,
    pub channel: ReleaseChannel,
    pub sha256: String,
    pub verified_at: chrono::DateTime<chrono::Utc>,
}

#[derive(Debug, Clone)]
pub enum UpdateProgress {
    Idle,
    Checking,
    UpToDate,
    Available(SignedUpdateManifest),
    Downloading {
        version: String,
        downloaded_bytes: u64,
        total_bytes: u64,
    },
    Verifying {
        version: String,
    },
    StagedReady {
        version: String,
        staged_dir: PathBuf,
        manifest: SignedUpdateManifest,
    },
    Installing {
        version: String,
    },
    Error(String),
}

pub struct UpdateManager {
    config: UpdateConfig,
    http: reqwest::Client,
}

impl UpdateManager {
    pub fn new(config: UpdateConfig) -> Result<Self, UpdaterError> {
        let http = reqwest::Client::builder()
            .user_agent(format!("Cheesly-Updater/{}", config.installed_version))
            .timeout(std::time::Duration::from_secs(120))
            .build()?;
        Ok(Self { config, http })
    }

    pub fn config(&self) -> &UpdateConfig {
        &self.config
    }

    /// Queries `/api/v1/updates/latest` and verifies signature, expiry, replay sequence,
    /// platform, channel, HTTPS URL, and non-downgrade policy.
    /// Returns `Ok(Some(manifest))` strictly if a verified NEWER release is available.
    pub async fn check_for_updates(
        &self,
        last_seen_sequence: u64,
    ) -> Result<Option<SignedUpdateManifest>, UpdaterError> {
        let base = self.config.update_base_url.trim_end_matches('/');
        if self.config.require_https && !base.starts_with("https://") {
            return Err(UpdaterError::Security(SecurityError::InsecureUrl(
                base.to_string(),
            )));
        }

        let url = format!(
            "{base}/latest?channel={}&platform={}",
            self.config.channel.as_str(),
            self.config.platform
        );
        let resp = self.http.get(&url).send().await?;
        let status = resp.status();
        if status.as_u16() == 404 {
            return Ok(None);
        }
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            return Err(UpdaterError::ServerStatus {
                status: status.as_u16(),
                body,
            });
        }

        let signed: SignedUpdateManifest = resp.json().await?;
        let policy = ManifestValidationPolicy {
            expected_platform: self.config.platform.clone(),
            expected_channel: self.config.channel,
            installed_version: self.config.installed_version.clone(),
            last_seen_sequence,
            trusted_keys: self.config.trusted_keys.clone(),
            require_https: self.config.require_https,
        };

        let candidate = verify_signed_manifest(&signed, &policy)?;
        if candidate > self.config.installed_version {
            info!(
                installed = %self.config.installed_version,
                available = %candidate,
                channel = %self.config.channel,
                "Verified newer Cheesly release available"
            );
            Ok(Some(signed))
        } else {
            Ok(None)
        }
    }

    /// Downloads the update archive in the background, verifies SHA-256 + Ed25519 artifact signature,
    /// safely extracts it into a clean staging directory, and writes a verified marker.
    pub async fn download_and_stage<F>(
        &self,
        signed: &SignedUpdateManifest,
        mut on_progress: F,
    ) -> Result<PathBuf, UpdaterError>
    where
        F: FnMut(u64, u64) + Send,
    {
        let m = &signed.manifest;
        if self.config.require_https && !m.download_url.starts_with("https://") {
            return Err(UpdaterError::Security(SecurityError::InsecureUrl(
                m.download_url.clone(),
            )));
        }

        let downloads_dir = self.config.data_dir.join("updates").join("downloads");
        let staged_root = self.config.data_dir.join("updates").join("staged");
        fs::create_dir_all(&downloads_dir)?;
        fs::create_dir_all(&staged_root)?;

        // Clean any partial previous staging for this version (interrupted update recovery!)
        let staged_dir = staged_root.join(&m.version);
        if staged_dir.exists() {
            fs::remove_dir_all(&staged_dir)?;
        }

        let part_path = downloads_dir.join(format!("Cheesly-{}.zip.part", m.version));
        let zip_path = downloads_dir.join(format!("Cheesly-{}.zip", m.version));
        let _ = fs::remove_file(&part_path);

        let resp = self.http.get(&m.download_url).send().await?;
        let status = resp.status();
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            return Err(UpdaterError::ServerStatus {
                status: status.as_u16(),
                body,
            });
        }

        let total = resp.content_length().unwrap_or(m.size_bytes);
        let mut file = tokio::fs::File::create(&part_path).await?;
        let mut downloaded = 0u64;
        let mut stream = resp.bytes_stream();

        while let Some(chunk_res) = stream.next().await {
            let chunk = chunk_res?;
            file.write_all(&chunk).await?;
            downloaded += chunk.len() as u64;
            on_progress(downloaded, total);
        }
        file.flush().await?;
        drop(file);

        // Move to final download path before verification
        if zip_path.exists() {
            let _ = fs::remove_file(&zip_path);
        }
        fs::rename(&part_path, &zip_path)?;

        // Verify size, SHA-256, and Ed25519 artifact signature!
        if let Err(err) = verify_artifact_file(&zip_path, signed, &self.config.trusted_keys) {
            let _ = fs::remove_file(&zip_path);
            return Err(UpdaterError::Security(err));
        }

        // Safely extract archive (zip-slip, symlink, and zip-bomb protected)
        let extracted = safe_extract_zip(&zip_path, &staged_dir, SafeExtractLimits::default())?;
        if extracted.is_empty() {
            let _ = fs::remove_dir_all(&staged_dir);
            return Err(UpdaterError::Io(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "update archive contained no files",
            )));
        }

        // Optional Windows Authenticode signature verification on extracted main executable
        if self.config.require_authenticode {
            let main_exe = staged_dir.join("cheesly.exe");
            if main_exe.exists() {
                if let Err(err) = verify_authenticode(&main_exe, true) {
                    let _ = fs::remove_dir_all(&staged_dir);
                    return Err(UpdaterError::Security(err));
                }
            }
        }

        // Write verified marker ONLY after every security check passed
        let marker = StagedMarker {
            version: m.version.clone(),
            channel: m.channel,
            sha256: m.sha256.clone(),
            verified_at: chrono::Utc::now(),
        };
        fs::write(
            staged_dir.join(".cheesly-verified.json"),
            serde_json::to_vec_pretty(&marker)?,
        )?;

        info!(version = %m.version, path = %staged_dir.display(), "Update verified and staged");
        Ok(staged_dir)
    }

    /// Checks whether a staged directory completed full verification (guards against interrupted updates).
    pub fn is_staged_valid(staged_dir: &Path) -> bool {
        staged_dir.join(".cheesly-verified.json").is_file()
    }

    /// Spawns the standalone `cheesly-updater` executable from a temporary copy so the running
    /// desktop application (and even the updater itself!) can be replaced safely on Windows.
    pub fn spawn_updater_and_apply(
        &self,
        app_dir: &Path,
        target_exe_name: &str,
        staged_dir: &Path,
        new_version: &str,
    ) -> Result<PathBuf, UpdaterError> {
        if !Self::is_staged_valid(staged_dir) {
            return Err(UpdaterError::Io(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "staged update is incomplete or unverified",
            )));
        }

        let updater_name = if cfg!(windows) {
            "cheesly-updater.exe"
        } else {
            "cheesly-updater"
        };
        let installed_updater = app_dir.join(updater_name);
        let source_updater = if installed_updater.is_file() {
            installed_updater
        } else {
            let staged_updater = staged_dir.join(updater_name);
            if staged_updater.is_file() {
                staged_updater
            } else {
                return Err(UpdaterError::MissingUpdaterBinary(format!(
                    "could not locate {updater_name} in {} or {}",
                    app_dir.display(),
                    staged_dir.display()
                )));
            }
        };

        let runner_dir = self.config.data_dir.join("updates").join("runner");
        fs::create_dir_all(&runner_dir)?;
        let runner_copy =
            runner_dir.join(format!("runner-{}-{updater_name}", Uuid::new_v4().simple()));
        fs::copy(&source_updater, &runner_copy)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&runner_copy, fs::Permissions::from_mode(0o755));
        }

        let backup_dir = self
            .config
            .data_dir
            .join("backups")
            .join(self.config.installed_version.to_string());
        let handshake_file = runner_dir.join(format!("handshake-{}.ack", Uuid::new_v4().simple()));
        let handshake_nonce = Uuid::new_v4().to_string();
        let notice_file = self
            .config
            .data_dir
            .join("updates")
            .join("rollback_notice.txt");

        let mut cmd = std::process::Command::new(&runner_copy);
        cmd.arg("--parent-pid")
            .arg(std::process::id().to_string())
            .arg("--app-dir")
            .arg(app_dir)
            .arg("--staged-dir")
            .arg(staged_dir)
            .arg("--backup-dir")
            .arg(&backup_dir)
            .arg("--target-exe")
            .arg(target_exe_name)
            .arg("--handshake-file")
            .arg(&handshake_file)
            .arg("--handshake-nonce")
            .arg(&handshake_nonce)
            .arg("--new-version")
            .arg(new_version)
            .arg("--rollback-notice-file")
            .arg(&notice_file);

        if self.config.require_authenticode {
            cmd.arg("--require-authenticode");
        }

        cmd.spawn()?;
        info!(
            updater = %runner_copy.display(),
            backup = %backup_dir.display(),
            new_version = %new_version,
            "Spawned standalone Cheesly updater helper"
        );
        Ok(backup_dir)
    }

    /// Manual rollback to a previously preserved backup directory.
    pub fn spawn_manual_rollback(
        &self,
        app_dir: &Path,
        target_exe_name: &str,
        backup_dir: &Path,
        previous_version: &str,
    ) -> Result<(), UpdaterError> {
        if !backup_dir.is_dir() {
            return Err(UpdaterError::Io(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                format!("backup directory not found: {}", backup_dir.display()),
            )));
        }
        // Mark backup as valid staged source for restore
        let marker = StagedMarker {
            version: previous_version.to_string(),
            channel: self.config.channel,
            sha256: "local-backup-restore".into(),
            verified_at: chrono::Utc::now(),
        };
        let _ = fs::write(
            backup_dir.join(".cheesly-verified.json"),
            serde_json::to_vec_pretty(&marker)?,
        );
        self.spawn_updater_and_apply(app_dir, target_exe_name, backup_dir, previous_version)?;
        Ok(())
    }
}

/// Called by `cheesly.exe` on startup after an update when launched with
/// `--post-update-handshake <path> --handshake-nonce <nonce>`.
pub fn write_startup_handshake_ack(handshake_file: &Path, nonce: &str) -> std::io::Result<()> {
    if let Some(parent) = handshake_file.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = handshake_file.with_extension("tmp");
    fs::write(&tmp, format!("OK:{nonce}\n"))?;
    fs::rename(&tmp, handshake_file)?;
    Ok(())
}

/// Reads and clears any rollback notice left by `cheesly-updater` after an automatic rollback.
pub fn consume_rollback_notice(data_dir: &Path) -> Option<String> {
    let path = data_dir.join("updates").join("rollback_notice.txt");
    if path.is_file() {
        match fs::read_to_string(&path) {
            Ok(msg) => {
                let _ = fs::remove_file(&path);
                Some(msg.trim().to_string())
            }
            Err(e) => {
                warn!(error = %e, "Failed reading rollback notice");
                None
            }
        }
    } else {
        None
    }
}
