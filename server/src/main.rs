use std::sync::Arc;

use tokio::net::TcpListener;
use tracing::info;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;
use tracing_subscriber::EnvFilter;

use coordinator::api::{build_router, AppState};
use coordinator::config::Config;
use coordinator::immich::ImmichClient;
use coordinator::logbuf::{LogBuffer, LogBufferLayer};
use coordinator::store::Store;
use coordinator::syncengine::SyncEngine;

#[tokio::main]
async fn main() {
    let log_buffer = LogBuffer::new(300);
    let env_filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new("coordinator=info,tower_http=info"));
    tracing_subscriber::registry()
        .with(env_filter)
        .with(tracing_subscriber::fmt::layer())
        .with(LogBufferLayer::new(log_buffer.clone()))
        .init();

    let cfg = Config::from_env().unwrap_or_else(|e| {
        eprintln!("Configuration error: {e}");
        std::process::exit(1);
    });

    std::fs::create_dir_all(&cfg.data_dir).expect("failed to create DATA_DIR");
    std::fs::create_dir_all(cfg.temp_dir()).expect("failed to create temp dir");

    let store = Arc::new(Store::open(&cfg.db_path()).expect("failed to open SQLite store"));
    let immich = Arc::new(
        ImmichClient::new(
            cfg.immich_base_url.clone(),
            cfg.immich_api_key.clone(),
            cfg.retention_album_name.clone(),
            cfg.retention_album_id.clone(),
        )
        .expect("failed to create Immich client"),
    );

    let bind_addr = cfg.bind_addr.clone();
    let engine = Arc::new(SyncEngine::with_log_buffer(
        cfg,
        store,
        immich,
        log_buffer,
        true,
    ));
    engine.spawn_auto_bootstrap_loop();

    let app = build_router(AppState {
        engine: engine.clone(),
    });

    let listener = TcpListener::bind(&bind_addr)
        .await
        .expect("failed to bind TCP listener");
    info!(
        "immich-mesh-sync coordinator v{} listening on {} (HEIC full-res transcode: {})",
        env!("CARGO_PKG_VERSION"),
        bind_addr,
        if engine.heic_transcode_available() {
            "enabled"
        } else {
            "unavailable"
        }
    );

    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await
        .expect("server exited with error");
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
    info!("shutdown signal received, draining connections...");
}
