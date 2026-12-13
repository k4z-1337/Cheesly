use crate::canonical::canonical_json_bytes;
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use cheesly_core::{ReleaseChannel, TrustedPublicKey};
use cheesly_protocol::{SignedUpdateManifest, UpdateManifest};
use chrono::Utc;
use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use rand::rngs::OsRng;
use semver::Version;
use sha2::{Digest, Sha256};
use std::fs::File;
use std::io::Read;
use std::path::Path;
use thiserror::Error;
use url::Url;
use zeroize::Zeroize;

#[derive(Debug, Error)]
pub enum SecurityError {
    #[error("Cryptographic key error: {0}")]
    KeyError(String),
    #[error("Unknown signing key id '{0}'")]
    UnknownKeyId(String),
    #[error("Invalid signature: {0}")]
    InvalidSignature(String),
    #[error("Manifest expired at {0}")]
    ManifestExpired(String),
    #[error("Manifest replay rejected: sequence {found} < last seen {last_seen}")]
    ReplayDetected { found: u64, last_seen: u64 },
    #[error("Unauthorized downgrade rejected: candidate {candidate} < installed {installed}")]
    DowngradeRejected {
        candidate: String,
        installed: String,
    },
    #[error("Platform mismatch: expected {expected}, found {found}")]
    PlatformMismatch { expected: String, found: String },
    #[error("Channel mismatch: expected {expected}, found {found}")]
    ChannelMismatch { expected: String, found: String },
    #[error("Insecure download URL (HTTPS required): {0}")]
    InsecureUrl(String),
    #[error("Version incompatible: installed {installed} < minimum supported {minimum}")]
    BelowMinimumSupported { installed: String, minimum: String },
    #[error("Checksum mismatch: expected {expected}, actual {actual}")]
    ChecksumMismatch { expected: String, actual: String },
    #[error("Size mismatch: expected {expected} bytes, actual {actual} bytes")]
    SizeMismatch { expected: u64, actual: u64 },
    #[error("Authenticode verification failed: {0}")]
    AuthenticodeFailed(String),
    #[error("Serialization error: {0}")]
    Serialization(String),
    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),
}

#[derive(Debug, Clone)]
pub struct KeypairMaterial {
    pub key_id: String,
    pub private_key_b64: String,
    pub public_key_b64: String,
}

impl Drop for KeypairMaterial {
    fn drop(&mut self) {
        self.private_key_b64.zeroize();
    }
}

pub fn generate_keypair(key_id: impl Into<String>) -> KeypairMaterial {
    let signing = SigningKey::generate(&mut OsRng);
    let verifying = signing.verifying_key();
    KeypairMaterial {
        key_id: key_id.into(),
        private_key_b64: B64.encode(signing.to_bytes()),
        public_key_b64: B64.encode(verifying.to_bytes()),
    }
}

pub fn save_signing_key(path: &Path, private_key_b64: &str) -> Result<(), SecurityError> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(path, format!("{}\n", private_key_b64.trim()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}

pub fn load_signing_key(path: &Path) -> Result<SigningKey, SecurityError> {
    let mut raw = std::fs::read_to_string(path)?;
    let trimmed = raw.trim();
    let mut bytes = B64
        .decode(trimmed)
        .map_err(|e| SecurityError::KeyError(format!("invalid base64 signing key: {e}")))?;
    raw.zeroize();
    if bytes.len() != 32 {
        bytes.zeroize();
        return Err(SecurityError::KeyError(format!(
            "expected 32-byte Ed25519 private key, got {} bytes",
            bytes.len()
        )));
    }
    let mut arr = [0u8; 32];
    arr.copy_from_slice(&bytes);
    bytes.zeroize();
    let key = SigningKey::from_bytes(&arr);
    arr.zeroize();
    Ok(key)
}

pub fn parse_verifying_key(public_key_b64: &str) -> Result<VerifyingKey, SecurityError> {
    let bytes = B64
        .decode(public_key_b64.trim())
        .map_err(|e| SecurityError::KeyError(format!("invalid base64 public key: {e}")))?;
    if bytes.len() != 32 {
        return Err(SecurityError::KeyError(format!(
            "expected 32-byte Ed25519 public key, got {} bytes",
            bytes.len()
        )));
    }
    let mut arr = [0u8; 32];
    arr.copy_from_slice(&bytes);
    VerifyingKey::from_bytes(&arr)
        .map_err(|e| SecurityError::KeyError(format!("invalid Ed25519 public key: {e}")))
}

pub fn sha256_bytes(data: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(data);
    hex::encode(hasher.finalize())
}

pub fn sha256_file(path: &Path) -> Result<(String, u64), SecurityError> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        total += n as u64;
    }
    Ok((hex::encode(hasher.finalize()), total))
}

/// Domain-separated artifact signature over the SHA-256 hex digest of the release archive.
pub fn sign_artifact_sha256(signing_key: &SigningKey, sha256_hex: &str) -> String {
    let payload = format!("cheesly-artifact-v1:{sha256_hex}");
    let sig: Signature = signing_key.sign(payload.as_bytes());
    B64.encode(sig.to_bytes())
}

pub fn sign_manifest(
    signing_key: &SigningKey,
    key_id: impl Into<String>,
    manifest: UpdateManifest,
) -> Result<SignedUpdateManifest, SecurityError> {
    let canonical =
        canonical_json_bytes(&manifest).map_err(|e| SecurityError::Serialization(e.to_string()))?;
    let mut domain_payload = Vec::with_capacity(24 + canonical.len());
    domain_payload.extend_from_slice(b"cheesly-manifest-v1:");
    domain_payload.extend_from_slice(&canonical);
    let sig: Signature = signing_key.sign(&domain_payload);
    Ok(SignedUpdateManifest {
        key_id: key_id.into(),
        manifest,
        signature: B64.encode(sig.to_bytes()),
    })
}

#[derive(Debug, Clone)]
pub struct ManifestValidationPolicy {
    pub expected_platform: String,
    pub expected_channel: ReleaseChannel,
    pub installed_version: Version,
    pub last_seen_sequence: u64,
    pub trusted_keys: Vec<TrustedPublicKey>,
    /// Always true in production! Only set false in isolated localhost integration tests.
    pub require_https: bool,
}

/// Verifies cryptographic signature, key trust, expiration, anti-replay, anti-downgrade,
/// platform/channel match, minimum supported version, and HTTPS URL requirement.
pub fn verify_signed_manifest(
    envelope: &SignedUpdateManifest,
    policy: &ManifestValidationPolicy,
) -> Result<Version, SecurityError> {
    let trusted = policy
        .trusted_keys
        .iter()
        .find(|k| k.key_id == envelope.key_id)
        .ok_or_else(|| SecurityError::UnknownKeyId(envelope.key_id.clone()))?;
    let verifying_key = parse_verifying_key(&trusted.public_key_b64)?;

    let sig_bytes = B64
        .decode(envelope.signature.trim())
        .map_err(|e| SecurityError::InvalidSignature(format!("invalid signature base64: {e}")))?;
    let signature = Signature::from_slice(&sig_bytes).map_err(|e| {
        SecurityError::InvalidSignature(format!("malformed Ed25519 signature: {e}"))
    })?;

    let canonical = canonical_json_bytes(&envelope.manifest)
        .map_err(|e| SecurityError::Serialization(e.to_string()))?;
    let mut domain_payload = Vec::with_capacity(24 + canonical.len());
    domain_payload.extend_from_slice(b"cheesly-manifest-v1:");
    domain_payload.extend_from_slice(&canonical);

    verifying_key
        .verify(&domain_payload, &signature)
        .map_err(|e| SecurityError::InvalidSignature(format!("manifest signature failed: {e}")))?;

    let m = &envelope.manifest;

    // Platform & channel validation
    if m.platform != policy.expected_platform {
        return Err(SecurityError::PlatformMismatch {
            expected: policy.expected_platform.clone(),
            found: m.platform.clone(),
        });
    }
    if m.channel != policy.expected_channel {
        return Err(SecurityError::ChannelMismatch {
            expected: policy.expected_channel.to_string(),
            found: m.channel.to_string(),
        });
    }

    // Expiration check (rejects expired or replayed old manifests)
    let now = Utc::now();
    if m.expires_at <= now {
        return Err(SecurityError::ManifestExpired(m.expires_at.to_rfc3339()));
    }

    // Anti-replay monotonic sequence check
    if m.sequence < policy.last_seen_sequence {
        return Err(SecurityError::ReplayDetected {
            found: m.sequence,
            last_seen: policy.last_seen_sequence,
        });
    }

    // HTTPS download URL enforcement
    let parsed_url = Url::parse(&m.download_url)
        .map_err(|_| SecurityError::InsecureUrl(m.download_url.clone()))?;
    if policy.require_https && parsed_url.scheme() != "https" {
        return Err(SecurityError::InsecureUrl(m.download_url.clone()));
    }
    if !policy.require_https && parsed_url.scheme() != "https" && parsed_url.scheme() != "http" {
        return Err(SecurityError::InsecureUrl(m.download_url.clone()));
    }

    // Semantic version checks (reject unauthorized downgrades)
    let candidate_ver = Version::parse(&m.version)
        .map_err(|e| SecurityError::Serialization(format!("invalid candidate semver: {e}")))?;
    let min_ver = Version::parse(&m.minimum_supported_version)
        .map_err(|e| SecurityError::Serialization(format!("invalid minimum semver: {e}")))?;

    if policy.installed_version < min_ver {
        return Err(SecurityError::BelowMinimumSupported {
            installed: policy.installed_version.to_string(),
            minimum: min_ver.to_string(),
        });
    }
    if candidate_ver < policy.installed_version {
        return Err(SecurityError::DowngradeRejected {
            candidate: candidate_ver.to_string(),
            installed: policy.installed_version.to_string(),
        });
    }

    Ok(candidate_ver)
}

/// Verifies downloaded artifact file size, SHA-256 digest, AND Ed25519 artifact signature.
pub fn verify_artifact_file(
    artifact_path: &Path,
    envelope: &SignedUpdateManifest,
    trusted_keys: &[TrustedPublicKey],
) -> Result<(), SecurityError> {
    let trusted = trusted_keys
        .iter()
        .find(|k| k.key_id == envelope.key_id)
        .ok_or_else(|| SecurityError::UnknownKeyId(envelope.key_id.clone()))?;
    let verifying_key = parse_verifying_key(&trusted.public_key_b64)?;

    let (actual_sha256, actual_size) = sha256_file(artifact_path)?;
    if actual_size != envelope.manifest.size_bytes {
        return Err(SecurityError::SizeMismatch {
            expected: envelope.manifest.size_bytes,
            actual: actual_size,
        });
    }
    if !actual_sha256.eq_ignore_ascii_case(&envelope.manifest.sha256) {
        return Err(SecurityError::ChecksumMismatch {
            expected: envelope.manifest.sha256.clone(),
            actual: actual_sha256,
        });
    }

    let sig_bytes = B64
        .decode(envelope.manifest.artifact_signature.trim())
        .map_err(|e| SecurityError::InvalidSignature(format!("invalid artifact sig b64: {e}")))?;
    let signature = Signature::from_slice(&sig_bytes).map_err(|e| {
        SecurityError::InvalidSignature(format!("malformed artifact Ed25519 signature: {e}"))
    })?;
    let payload = format!("cheesly-artifact-v1:{}", actual_sha256.to_ascii_lowercase());
    verifying_key
        .verify(payload.as_bytes(), &signature)
        .map_err(|e| SecurityError::InvalidSignature(format!("artifact signature failed: {e}")))?;

    Ok(())
}

/// Optional Windows Authenticode verification using PowerShell `Get-AuthenticodeSignature`.
/// Only enforced when `require_authenticode == true`.
pub fn verify_authenticode(
    binary_path: &Path,
    require_authenticode: bool,
) -> Result<(), SecurityError> {
    if !require_authenticode {
        return Ok(());
    }
    #[cfg(target_os = "windows")]
    {
        let output = std::process::Command::new("powershell")
            .args([
                "-NoProfile",
                "-Command",
                &format!(
                    "$s = Get-AuthenticodeSignature -LiteralPath '{}'; if ($s.Status -eq 'Valid') {{ exit 0 }} else {{ Write-Error $s.StatusMessage; exit 1 }}",
                    binary_path.display().to_string().replace('\'', "''")
                ),
            ])
            .output()?;
        if !output.status.success() {
            let err = String::from_utf8_lossy(&output.stderr).trim().to_string();
            return Err(SecurityError::AuthenticodeFailed(err));
        }
        Ok(())
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = binary_path;
        Err(SecurityError::AuthenticodeFailed(
            "Authenticode verification is only supported on Windows".into(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Duration;

    fn sample_manifest(
        version: &str,
        seq: u64,
        sha: &str,
        art_sig: &str,
        size: u64,
    ) -> UpdateManifest {
        UpdateManifest {
            version: version.into(),
            channel: ReleaseChannel::Stable,
            platform: "windows-x86_64".into(),
            published_at: Utc::now(),
            expires_at: Utc::now() + Duration::days(30),
            sequence: seq,
            download_url: "https://cheesly.k4z.dev/api/v1/updates/download/1.2.0/windows-x86_64"
                .into(),
            sha256: sha.into(),
            artifact_signature: art_sig.into(),
            size_bytes: size,
            minimum_supported_version: "1.0.0".into(),
            mandatory: false,
            changelog: vec!["Improved detection".into()],
        }
    }

    #[test]
    fn sign_and_verify_manifest_and_reject_tampering_downgrade_replay() {
        let kp = generate_keypair("k1");
        let sk_bytes = B64.decode(&kp.private_key_b64).unwrap();
        let sk = SigningKey::from_bytes(&sk_bytes.try_into().unwrap());
        let trusted = vec![TrustedPublicKey {
            key_id: "k1".into(),
            public_key_b64: kp.public_key_b64.clone(),
        }];

        let data = b"hello cheesly zip";
        let sha = sha256_bytes(data);
        let art_sig = sign_artifact_sha256(&sk, &sha);
        let manifest = sample_manifest("1.2.0", 2, &sha, &art_sig, data.len() as u64);
        let signed = sign_manifest(&sk, "k1", manifest).unwrap();

        let policy = ManifestValidationPolicy {
            expected_platform: "windows-x86_64".into(),
            expected_channel: ReleaseChannel::Stable,
            installed_version: Version::parse("1.0.0").unwrap(),
            last_seen_sequence: 1,
            trusted_keys: trusted.clone(),
            require_https: true,
        };
        assert_eq!(
            verify_signed_manifest(&signed, &policy).unwrap(),
            Version::parse("1.2.0").unwrap()
        );

        // Tampered manifest rejected
        let mut tampered = signed.clone();
        tampered.manifest.mandatory = true;
        assert!(matches!(
            verify_signed_manifest(&tampered, &policy),
            Err(SecurityError::InvalidSignature(_))
        ));

        // Downgrade rejected
        let mut downgrade_policy = policy.clone();
        downgrade_policy.installed_version = Version::parse("1.3.0").unwrap();
        assert!(matches!(
            verify_signed_manifest(&signed, &downgrade_policy),
            Err(SecurityError::DowngradeRejected { .. })
        ));

        // Replay rejected
        let mut replay_policy = policy.clone();
        replay_policy.last_seen_sequence = 5;
        assert!(matches!(
            verify_signed_manifest(&signed, &replay_policy),
            Err(SecurityError::ReplayDetected { .. })
        ));
    }
}
