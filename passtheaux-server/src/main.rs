mod config;
mod http;
mod protocol;
mod state;
mod tidal;
mod update_check;
mod ws;

use std::sync::Arc;

use axum::http::HeaderValue;
use axum::routing::{get, post};
use axum::Router;
use tokio::net::TcpListener;
use tower_http::cors::{Any, CorsLayer};
use tower_http::trace::TraceLayer;
use tracing::{info, warn};
use tracing_subscriber::EnvFilter;

use crate::config::Config;
use crate::state::AppState;
use crate::tidal::TidalClient;

#[tokio::main]
async fn main() {
    let _ = dotenvy::dotenv();

    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| EnvFilter::new("passtheaux_server=info,tower_http=info")),
        )
        .init();

    update_check::spawn_update_check();

    let config = match Config::from_env() {
        Ok(cfg) => cfg,
        Err(err) => {
            eprintln!("Configuration error: {err}");
            std::process::exit(1);
        }
    };

    let bind_addr = config.bind_addr.clone();
    let allowed_origins = config.allowed_origins.clone();
    let tidal = TidalClient::new(
        config.tidal_client_id.clone(),
        config.tidal_client_secret.clone(),
        config.tidal_country_code.clone(),
    );

    if tidal.is_configured() {
        info!("Tidal catalog search enabled (country={})", config.tidal_country_code);
    } else {
        warn!("TIDAL_CLIENT_ID/SECRET not set: guests can add tracks by Tidal link or ID only");
    }

    let state = Arc::new(AppState::new(config, tidal));

    let mut app = Router::new()
        .route("/", get(http::root_redirect))
        .route("/healthz", get(http::healthz))
        .route("/join", get(http::join_page))
        .route("/ws", get(ws::ws_handler))
        .route("/api/room", get(http::get_room))
        .route("/api/search", get(http::search))
        .route("/api/queue/add", post(http::queue_add))
        .layer(TraceLayer::new_for_http())
        .with_state(state);

    if !allowed_origins.is_empty() {
        let cors = if allowed_origins.iter().any(|o| o == "*") {
            CorsLayer::new()
                .allow_origin(Any)
                .allow_methods(Any)
                .allow_headers(Any)
        } else {
            let parsed: Vec<HeaderValue> = allowed_origins
                .iter()
                .filter_map(|o| HeaderValue::from_str(o).ok())
                .collect();
            CorsLayer::new()
                .allow_origin(parsed)
                .allow_methods(Any)
                .allow_headers(Any)
        };
        app = app.layer(cors);
    }

    let listener = TcpListener::bind(&bind_addr)
        .await
        .unwrap_or_else(|e| panic!("failed to bind {bind_addr}: {e}"));

    info!("PassTheAux server listening on http://{bind_addr}");

    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await
        .expect("server error");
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

    info!("shutdown signal received, exiting");
}