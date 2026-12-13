use crate::config::ServerConfig;
use crate::rate_limit::RateLimiter;
use cheesly_engine::EnginePool;
use cheesly_protocol::AvailableEngineInfo;
use dashmap::DashMap;
use sqlx::PgPool;
use std::sync::atomic::AtomicUsize;
use std::sync::Arc;
use std::time::Instant;
use uuid::Uuid;

pub struct AppState {
    pub config: ServerConfig,
    pub db: PgPool,
    pub engine: Arc<EnginePool>,
    pub rate_limiter: RateLimiter,
    pub started_at: Instant,
    pub active_ws_clients: AtomicUsize,
    pub ws_per_user: DashMap<Uuid, usize>,
}

impl AppState {
    pub fn new(config: ServerConfig, db: PgPool, engine: Arc<EnginePool>) -> Arc<Self> {
        let rate_limiter = RateLimiter::new(config.rate_limit_per_minute);
        Arc::new(Self {
            config,
            db,
            engine,
            rate_limiter,
            started_at: Instant::now(),
            active_ws_clients: AtomicUsize::new(0),
            ws_per_user: DashMap::new(),
        })
    }

    /// Resolves incoming engine requests to our sole remote Cheesly Engine pool.
    /// Gracefully maps legacy default requests so older desktop installs seamlessly auto-update.
    pub fn resolve_engine(
        &self,
        requested: Option<&str>,
    ) -> Result<(&'static str, Arc<EnginePool>), String> {
        match requested
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_ascii_lowercase)
            .as_deref()
        {
            None | Some("cheesly") | Some("cheesly-uci") | Some("stockfish") => {
                Ok(("cheesly", self.engine.clone()))
            }
            Some(other) => Err(format!(
                "unknown engine '{other}'; available engine: cheesly"
            )),
        }
    }

    pub fn cancel_any(&self, request_id: &str) -> bool {
        self.engine.cancel(request_id)
    }

    pub fn available_engines(&self) -> Vec<AvailableEngineInfo> {
        vec![self.engine.summary("cheesly")]
    }
}
