use cheesly_core::ReleaseChannel;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// Canonical update manifest payload signed with Ed25519.
/// Every field participates in deterministic canonical serialization.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateManifest {
    pub version: String,
    pub channel: ReleaseChannel,
    pub platform: String,
    pub published_at: DateTime<Utc>,
    /// Expiration timestamp to reject stale/replayed manifests.
    pub expires_at: DateTime<Utc>,
    /// Strictly increasing release sequence number per channel to prevent replay attacks.
    pub sequence: u64,
    pub download_url: String,
    pub sha256: String,
    /// Detached Ed25519 signature (base64) over the raw release artifact SHA-256 digest bytes.
    pub artifact_signature: String,
    pub size_bytes: u64,
    pub minimum_supported_version: String,
    pub mandatory: bool,
    pub changelog: Vec<String>,
}

/// Cryptographically signed envelope served by `/api/v1/updates/latest`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignedUpdateManifest {
    /// Identifies which Ed25519 public key in the client's trusted keyring verifies this envelope.
    pub key_id: String,
    pub manifest: UpdateManifest,
    /// Base64-encoded Ed25519 signature over canonical JSON bytes of `manifest`.
    pub signature: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReleaseSummary {
    pub version: String,
    pub channel: ReleaseChannel,
    pub platform: String,
    pub published_at: DateTime<Utc>,
    pub size_bytes: u64,
    pub sha256: String,
    pub mandatory: bool,
    pub active: bool,
    pub changelog: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReleasesListResponse {
    pub releases: Vec<ReleaseSummary>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChangelogEntry {
    pub version: String,
    pub channel: ReleaseChannel,
    pub published_at: DateTime<Utc>,
    pub changes: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChangelogResponse {
    pub entries: Vec<ChangelogEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PublishReleaseRequest {
    pub signed_manifest: SignedUpdateManifest,
    pub set_active: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RollbackReleaseRequest {
    pub channel: ReleaseChannel,
    pub platform: String,
    pub target_version: String,
}
