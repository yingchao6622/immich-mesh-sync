use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::Arc;
use std::time::Duration;

use tokio::net::TcpListener;
use tracing::info;
use tracing_subscriber::EnvFilter;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;

use coordinator::api::{AppState, build_router};
use coordinator::config::Config;
use coordinator::immich::ImmichClient;
use coordinator::logbuf::{LogBuffer, LogBufferLayer};
use coordinator::store::Store;
use coordinator::syncengine::SyncEngine;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "--version" || a == "-V") {
        println!("coordinator {}", env!("CARGO_PKG_VERSION"));
        return;
    }
    if args.iter().any(|a| a == "--healthcheck") {
        std::process::exit(if run_local_healthcheck() { 0 } else { 1 });
    }

    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("failed to build Tokio runtime")
        .block_on(async_main());
}

fn run_local_healthcheck() -> bool {
    let bind_addr = std::env::var("BIND_ADDR").unwrap_or_else(|_| "0.0.0.0:8090".to_string());
    let port = bind_addr
        .rsplit(':')
        .next()
        .and_then(|p| p.parse::<u16>().ok())
        .unwrap_or(8090);
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let timeout = Duration::from_secs(3);
    let Ok(mut stream) = TcpStream::connect_timeout(&addr, timeout) else {
        return false;
    };
    let _ = stream.set_read_timeout(Some(timeout));
    let _ = stream.set_write_timeout(Some(timeout));
    if stream
        .write_all(b"GET /healthz HTTP/1.0\r\nHost: localhost\r\nConnection: close\r\n\r\n")
        .is_err()
    {
        return false;
    }
    let mut buf = [0u8; 256];
    let Ok(n) = stream.read(&mut buf) else {
        return false;
    };
    let head = String::from_utf8_lossy(&buf[..n]);
    head.starts_with("HTTP/1.1 200") || head.starts_with("HTTP/1.0 200")
}

async fn async_main() {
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
    let (swept_files, swept_bytes) = coordinator::config::sweep_abandoned_temp_files(
        &cfg.temp_dir(),
        Duration::from_secs(3600),
    );
    if swept_files > 0 {
        info!(
            "swept {} abandoned temp files ({} bytes)",
            swept_files, swept_bytes
        );
    }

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
    engine.spawn_retention_reconcile_loop();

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
        .with_graceful_shutdown(shutdown_signal(engine))
        .await
        .expect("server exited with error");
}

async fn shutdown_signal(engine: Arc<SyncEngine>) {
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
    info!("shutdown signal received, stopping background tasks and draining connections...");
    let _ = engine.stop_payload_hash_indexing();
}
