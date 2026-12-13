use serde::{Deserialize, Serialize};
use std::fmt;
use std::str::FromStr;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum ReleaseChannel {
    #[default]
    Stable,
    Beta,
    Development,
}

impl ReleaseChannel {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Stable => "stable",
            Self::Beta => "beta",
            Self::Development => "development",
        }
    }

    pub fn all() -> &'static [ReleaseChannel] {
        &[Self::Stable, Self::Beta, Self::Development]
    }
}

impl fmt::Display for ReleaseChannel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.as_str())
    }
}

impl FromStr for ReleaseChannel {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "stable" => Ok(Self::Stable),
            "beta" => Ok(Self::Beta),
            "dev" | "development" => Ok(Self::Development),
            other => Err(format!(
                "invalid release channel '{other}' (expected stable, beta, development)"
            )),
        }
    }
}

/// Public verification key embedded in the desktop client.
/// Supports key rotation by allowing multiple active public keys indexed by `key_id`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrustedPublicKey {
    pub key_id: String,
    /// Base64-encoded 32-byte Ed25519 verifying key.
    pub public_key_b64: String,
}

/// Strictly non-secret public desktop client configuration.
/// NEVER contains SSH keys, database passwords, admin tokens, or signing private keys.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PublicClientConfig {
    pub api_base_url: String,
    pub websocket_url: String,
    pub update_base_url: String,
    pub default_channel: ReleaseChannel,
    pub trusted_public_keys: Vec<TrustedPublicKey>,
}

impl PublicClientConfig {
    /// Load public configuration from compile-time public defaults or explicit runtime overrides.
    pub fn load_default() -> Self {
        let api_base = option_env!("CHEESLY_PUBLIC_API_BASE_URL")
            .unwrap_or("https://cheesly.k4z.dev")
            .trim_end_matches('/')
            .to_string();
        let ws_url = option_env!("CHEESLY_PUBLIC_WEBSOCKET_URL")
            .map(String::from)
            .unwrap_or_else(|| {
                let ws_base = api_base
                    .replacen("https://", "wss://", 1)
                    .replacen("http://", "ws://", 1);
                format!("{ws_base}/api/v1/ws")
            });
        let update_base = option_env!("CHEESLY_PUBLIC_UPDATE_BASE_URL")
            .map(String::from)
            .unwrap_or_else(|| format!("{api_base}/api/v1/updates"));

        let mut trusted_public_keys = Vec::new();
        if let Some(pk) = option_env!("CHEESLY_PUBLIC_UPDATE_KEY") {
            let trimmed = pk.trim();
            if !trimmed.is_empty() {
                trusted_public_keys.push(TrustedPublicKey {
                    key_id: option_env!("CHEESLY_PUBLIC_UPDATE_KEY_ID")
                        .unwrap_or("primary-2026")
                        .to_string(),
                    public_key_b64: trimmed.to_string(),
                });
            }
        }
        if let Some(pk2) = option_env!("CHEESLY_PUBLIC_UPDATE_KEY_ROTATION") {
            let trimmed = pk2.trim();
            if !trimmed.is_empty() {
                trusted_public_keys.push(TrustedPublicKey {
                    key_id: option_env!("CHEESLY_PUBLIC_UPDATE_KEY_ROTATION_ID")
                        .unwrap_or("rotation-2026")
                        .to_string(),
                    public_key_b64: trimmed.to_string(),
                });
            }
        }

        Self {
            api_base_url: api_base,
            websocket_url: ws_url,
            update_base_url: update_base,
            default_channel: ReleaseChannel::Stable,
            trusted_public_keys,
        }
    }
}
