mod config;
mod db;
mod legal;
mod portal;
mod rate_limit;
mod routes;
mod state;
mod ws;

use crate::config::ServerConfig;
use crate::db::init_db;
use crate::routes::build_router;
use crate::state::AppState;
use cheesly_engine::EnginePool;
use std::net::SocketAddr;
use tracing::info;
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let env_filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new("info,cheesly_server=debug,cheesly_engine=debug"));

    if std::env::var("CHEESLY_LOG_JSON").as_deref() == Ok("1") {
        tracing_subscriber::fmt()
            .with_env_filter(env_filter)
            .json()
            .init();
    } else {
        tracing_subscriber::fmt().with_env_filter(env_filter).init();
    }

    let cfg = ServerConfig::from_env()?;

    // Ensure isolated release and manifest storage directories exist
    tokio::fs::create_dir_all(&cfg.releases_dir).await?;
    tokio::fs::create_dir_all(&cfg.manifests_dir).await?;

    info!(
        bind = %cfg.bind_addr,
        public_url = %cfg.public_base_url,
        engine_bin = %cfg.engine.engine_path.display(),
        instances = cfg.engine.max_instances,
        threads = cfg.engine.threads_per_instance,
        hash_mb = cfg.engine.hash_mb_per_instance,
        "Starting Cheesly remote analysis & update server"
    );

    let db = init_db(
        &cfg.database_url,
        cfg.initial_admin_email.as_deref(),
        cfg.initial_admin_password.as_deref(),
    )
    .await?;

    let engine = EnginePool::new(cfg.engine.clone()).await?;
    let hw = engine.engine_info();
    info!(
        engine_name = %hw.engine_name,
        cpu = %hw.hardware.cpu_brand,
        cores = hw.hardware.physical_cores,
        threads = hw.hardware.logical_threads,
        instances = hw.configured_instances,
        threads_per_instance = hw.threads_per_instance,
        hash_mb = hw.hash_mb_per_instance,
        "Remote Cheesly Engine pool initialized"
    );

    let state = AppState::new(cfg.clone(), db, engine);
    let router = build_router(state);

    let addr: SocketAddr = cfg.bind_addr.parse()?;
    let listener = tokio::net::TcpListener::bind(addr).await?;
    info!(%addr, "Cheesly server listening");

    axum::serve(listener, router)
        .with_graceful_shutdown(shutdown_signal())
        .await?;

    Ok(())
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut sig) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            sig.recv().await;
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
    info!("Shutdown signal received; draining Cheesly server");
}
