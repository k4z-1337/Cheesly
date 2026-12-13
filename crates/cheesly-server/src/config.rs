use cheesly_core::TrustedPublicKey;
use cheesly_engine::EnginePoolConfig;
use std::env;
use std::path::PathBuf;

#[derive(Debug, Clone)]
pub struct ServerConfig {
    pub bind_addr: String,
    #[allow(dead_code)]
    pub port: u16,
    pub public_base_url: String,
    pub database_url: String,
    pub jwt_secret: String,
    pub admin_api_token: String,
    pub initial_admin_email: Option<String>,
    pub initial_admin_password: Option<String>,
    pub releases_dir: PathBuf,
    pub manifests_dir: PathBuf,
    pub trusted_update_keys: Vec<TrustedPublicKey>,
    pub rate_limit_per_minute: u32,
    pub max_concurrent_ws_per_user: usize,
    pub engine: EnginePoolConfig,
}

impl ServerConfig {
    pub fn from_env() -> anyhow::Result<Self> {
        let _ = dotenvy::dotenv();

        let port: u16 = env::var("SERVER_PORT")
            .or_else(|_| env::var("PORT"))
            .unwrap_or_else(|_| "8991".into())
            .parse()?;

        let bind_host = env::var("SERVER_BIND_HOST").unwrap_or_else(|_| "0.0.0.0".into());
        let bind_addr = format!("{bind_host}:{port}");

        let domain = env::var("DOMAIN").unwrap_or_else(|_| "cheesly.k4z.dev".into());
        let public_base_url = env::var("API_BASE_URL")
            .unwrap_or_else(|_| format!("https://{domain}"))
            .trim_end_matches('/')
            .to_string();

        let database_url = env::var("DATABASE_URL")
            .map_err(|_| anyhow::anyhow!("DATABASE_URL must be set in environment"))?;
        let jwt_secret = env::var("JWT_SECRET")
            .map_err(|_| anyhow::anyhow!("JWT_SECRET must be set in environment"))?;
        if jwt_secret.len() < 32 {
            anyhow::bail!("JWT_SECRET must be at least 32 characters");
        }
        let admin_api_token = env::var("ADMIN_API_TOKEN")
            .map_err(|_| anyhow::anyhow!("ADMIN_API_TOKEN must be set in environment"))?;
        if admin_api_token.len() < 32 {
            anyhow::bail!("ADMIN_API_TOKEN must be at least 32 characters");
        }

        let releases_dir = PathBuf::from(
            env::var("CHEESLY_RELEASES_DIR").unwrap_or_else(|_| "/var/lib/cheesly/releases".into()),
        );
        let manifests_dir = PathBuf::from(
            env::var("CHEESLY_MANIFESTS_DIR")
                .unwrap_or_else(|_| "/var/lib/cheesly/manifests".into()),
        );

        let mut trusted_update_keys = Vec::new();
        if let Ok(pk) = env::var("UPDATE_PUBLIC_KEY") {
            let trimmed = pk.trim();
            if !trimmed.is_empty() {
                trusted_update_keys.push(TrustedPublicKey {
                    key_id: env::var("UPDATE_KEY_ID").unwrap_or_else(|_| "primary-2026".into()),
                    public_key_b64: trimmed.to_string(),
                });
            }
        }
        if let Ok(pk2) = env::var("UPDATE_PUBLIC_KEY_ROTATION") {
            let trimmed = pk2.trim();
            if !trimmed.is_empty() {
                trusted_update_keys.push(TrustedPublicKey {
                    key_id: env::var("UPDATE_KEY_ROTATION_ID")
                        .unwrap_or_else(|_| "rotation-2026".into()),
                    public_key_b64: trimmed.to_string(),
                });
            }
        }

        let engine_path = PathBuf::from(
            env::var("CHEESLY_ENGINE_PATH")
                .unwrap_or_else(|_| "/opt/cheesly/bin/cheesly-uci".into()),
        );
        let threads_per_instance: usize = env::var("CHEESLY_ENGINE_THREADS")
            .unwrap_or_else(|_| "2".into())
            .parse()
            .unwrap_or(2);
        let hash_mb_per_instance: usize = env::var("CHEESLY_ENGINE_HASH_MB")
            .unwrap_or_else(|_| "256".into())
            .parse()
            .unwrap_or(256);
        let max_instances: usize = env::var("CHEESLY_ENGINE_MAX_INSTANCES")
            .unwrap_or_else(|_| "4".into())
            .parse()
            .unwrap_or(4);
        let max_queue: usize = env::var("CHEESLY_ENGINE_MAX_QUEUE")
            .unwrap_or_else(|_| "64".into())
            .parse()
            .unwrap_or(64);
        let max_depth: u8 = env::var("CHEESLY_ENGINE_MAX_DEPTH")
            .unwrap_or_else(|_| "30".into())
            .parse()
            .unwrap_or(30);
        let max_time_ms: u64 = env::var("CHEESLY_ENGINE_MAX_TIME_MS")
            .unwrap_or_else(|_| "30000".into())
            .parse()
            .unwrap_or(30_000);
        let recycle_after_jobs: u64 = env::var("CHEESLY_ENGINE_RECYCLE_AFTER_JOBS")
            .unwrap_or_else(|_| "250".into())
            .parse()
            .unwrap_or(250);

        Ok(Self {
            bind_addr,
            port,
            public_base_url,
            database_url,
            jwt_secret,
            admin_api_token,
            initial_admin_email: env::var("INITIAL_ADMIN_EMAIL")
                .ok()
                .filter(|s| !s.trim().is_empty()),
            initial_admin_password: env::var("INITIAL_ADMIN_PASSWORD")
                .ok()
                .filter(|s| !s.trim().is_empty()),
            releases_dir,
            manifests_dir,
            trusted_update_keys,
            rate_limit_per_minute: env::var("RATE_LIMIT_PER_MINUTE")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(120),
            max_concurrent_ws_per_user: env::var("MAX_CONCURRENT_WS_PER_USER")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(4),
            engine: EnginePoolConfig {
                engine_path,
                max_instances,
                threads_per_instance,
                hash_mb_per_instance,
                max_queue,
                max_depth,
                max_multipv: 5,
                max_time_ms,
                infinite_max_seconds: 180,
                recycle_after_jobs,
                cache_capacity: 2048,
                cache_ttl_seconds: 1800,
                debug_log_path: env::var("CHEESLY_ENGINE_LOG_PATH")
                    .ok()
                    .filter(|s| !s.trim().is_empty())
                    .map(PathBuf::from)
                    .or_else(|| {
                        if cfg!(unix) {
                            Some(PathBuf::from("/var/log/cheesly/engine-debug.jsonl"))
                        } else {
                            None
                        }
                    }),
            },
        })
    }
}
