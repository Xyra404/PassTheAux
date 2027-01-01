mod admin_auth;
mod config;
mod http;
mod protocol;
mod state;
mod tidal;
mod update_check;
mod ws;

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::{DefaultBodyLimit, Request, State};
use axum::http::{header, HeaderName, HeaderValue, Method, StatusCode};
use axum::middleware::{self, Next};
use axum::response::Response;
use axum::routing::{get, post};
use axum::Router;
use tokio::net::TcpListener;
use tokio::sync::watch;
use tower_http::cors::CorsLayer;
use tower_http::trace::TraceLayer;
use tracing::{info, warn};
use tracing_subscriber::EnvFilter;

use crate::config::Config;
use crate::state::AppState;
use crate::tidal::TidalClient;

const MAX_HTTP_BODY_BYTES: usize = 16 * 1024;

#[derive(Clone)]
struct SecurityHeaders {
    enable_hsts: bool,
    html_csp: HeaderValue,
}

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
    let enable_hsts = config.public_base_url.starts_with("https://");
    let security_headers = SecurityHeaders {
        enable_hsts,
        html_csp: build_html_csp(config.public_origin().as_deref(), &allowed_origins),
    };

    if config.trust_proxy && !is_loopback_bind(&bind_addr) {
        warn!(
            "TRUST_PROXY=true while binding to {bind_addr}; ensure direct external access is blocked (e.g., bind host port to 127.0.0.1 in Docker or firewall it)"
        );
    }
    if config.tidal_client_id.is_some() ^ config.tidal_client_secret.is_some() {
        warn!("Only one of TIDAL_CLIENT_ID / TIDAL_CLIENT_SECRET is set; catalog search remains disabled until both are set");
    }
    if config.admin_enabled() {
        info!("Admin console enabled");
    } else {
        info!("Admin console disabled");
    }
    if !enable_hsts && !is_loopback_bind(&bind_addr) {
        warn!(
            "PUBLIC_BASE_URL uses http:// while binding to {bind_addr}; use HTTPS in production to protect tokens and guest traffic"
        );
    }

    let tidal = TidalClient::new(
        config.tidal_client_id.clone(),
        config.tidal_client_secret.clone(),
        config.tidal_country_code.clone(),
    );

    if tidal.is_configured() {
        info!(
            "Tidal catalog search enabled (country={})",
            config.tidal_country_code
        );
    } else {
        warn!("TIDAL_CLIENT_ID/SECRET not set: guests can add tracks by Tidal link or ID only");
    }

    info!(
        "Server policy: trust_proxy={}, max_guests={}, hsts={}",
        config.trust_proxy, config.max_guests, enable_hsts
    );

    let state = Arc::new(AppState::new(config, tidal));
    let cleanup_state = Arc::clone(&state);
    let (cleanup_stop_tx, mut cleanup_stop_rx) = watch::channel(false);
    let cleanup_task = tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(30));
        loop {
            tokio::select! {
                _ = interval.tick() => cleanup_state.cleanup_expired_admin_sessions().await,
                result = cleanup_stop_rx.changed() => {
                    if result.is_err() || *cleanup_stop_rx.borrow() {
                        break;
                    }
                }
            }
        }
    });

    let mut app = Router::new()
        .route("/", get(http::root_redirect))
        .route("/healthz", get(http::healthz))
        .route("/join", get(http::join_page))
        .route("/admin", get(http::admin_page))
        .route("/ws", get(ws::ws_handler))
        .route("/api/room", get(http::get_room))
        .route("/api/search", get(http::search))
        .route("/api/queue/add", post(http::queue_add))
        .route("/api/admin/session", get(http::admin_session))
        .route("/api/admin/login", post(http::admin_login))
        .route("/api/admin/logout", post(http::admin_logout))
        .route("/api/admin/search", get(http::admin_search))
        .route("/api/admin/queue/add", post(http::admin_queue_add))
        .layer(DefaultBodyLimit::max(MAX_HTTP_BODY_BYTES))
        .layer(TraceLayer::new_for_http())
        .with_state(state);

    if !allowed_origins.is_empty() {
        let mut parsed: Vec<HeaderValue> = Vec::with_capacity(allowed_origins.len());
        for origin in &allowed_origins {
            match HeaderValue::from_str(origin) {
                Ok(val) => parsed.push(val),
                Err(e) => warn!(
                    origin = %origin,
                    error = %e,
                    "skipping invalid ALLOWED_ORIGINS header value"
                ),
            }
        }
        if !parsed.is_empty() {
            let cors = CorsLayer::new()
                .allow_origin(parsed)
                .allow_methods([Method::GET, Method::POST])
                .allow_headers([header::ACCEPT, header::AUTHORIZATION, header::CONTENT_TYPE])
                .expose_headers([header::RETRY_AFTER])
                .max_age(Duration::from_secs(600));
            app = app.layer(cors);
        }
    }

    // Outermost layer so CORS preflight and error responses also receive security headers.
    app = app.layer(middleware::from_fn_with_state(
        security_headers,
        apply_security_headers,
    ));

    let listener = TcpListener::bind(&bind_addr)
        .await
        .unwrap_or_else(|e| panic!("failed to bind {bind_addr}: {e}"));

    info!("PassTheAux server listening on http://{bind_addr}");

    let stop_cleanup = async move {
        shutdown_signal().await;
        let _ = cleanup_stop_tx.send(true);
    };
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(stop_cleanup)
    .await
    .expect("server error");
    let _ = cleanup_task.await;
}

async fn apply_security_headers(
    State(cfg): State<SecurityHeaders>,
    req: Request,
    next: Next,
) -> Response {
    let path = req.uri().path();
    let is_api_path = path.starts_with("/api/");
    let is_admin_page = path == "/admin";
    let mut res = next.run(req).await;

    if res.status() == StatusCode::SWITCHING_PROTOCOLS {
        return res;
    }

    let headers = res.headers_mut();
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    headers.insert(
        HeaderName::from_static("permissions-policy"),
        HeaderValue::from_static("camera=(), microphone=(), geolocation=(), payment=()"),
    );
    headers.insert(
        HeaderName::from_static("cross-origin-opener-policy"),
        HeaderValue::from_static("same-origin"),
    );

    if cfg.enable_hsts {
        headers.insert(
            header::STRICT_TRANSPORT_SECURITY,
            HeaderValue::from_static("max-age=31536000; includeSubDomains"),
        );
    }

    if (is_api_path || is_admin_page) && !headers.contains_key(header::CACHE_CONTROL) {
        headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    }

    let is_html = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|ct| ct.to_ascii_lowercase().starts_with("text/html"));

    if !headers.contains_key(header::CONTENT_SECURITY_POLICY) {
        let csp = if is_html {
            cfg.html_csp.clone()
        } else {
            HeaderValue::from_static("default-src 'none'; frame-ancestors 'none'; base-uri 'none'")
        };
        headers.insert(header::CONTENT_SECURITY_POLICY, csp);
    }

    res
}

fn build_html_csp(public_origin: Option<&str>, allowed_origins: &[String]) -> HeaderValue {
    let mut connect_src = vec!["'self'".to_string()];
    for origin in public_origin
        .into_iter()
        .chain(allowed_origins.iter().map(String::as_str))
    {
        if let Some(ws_origin) = origin_to_ws(origin) {
            if !connect_src.contains(&ws_origin) {
                connect_src.push(ws_origin);
            }
        }
    }

    // 'unsafe-inline' is retained while join.html uses inline script/style.
    let policy = format!(
        "default-src 'none'; \
         script-src 'unsafe-inline'; \
         style-src 'unsafe-inline'; \
         img-src 'self' https://resources.tidal.com https://*.tidal.com data:; \
         connect-src {}; \
         base-uri 'none'; \
         form-action 'self'; \
         frame-ancestors 'none'; \
         object-src 'none'",
        connect_src.join(" ")
    );

    HeaderValue::from_str(&policy).expect("CSP header must be valid ASCII")
}

fn origin_to_ws(origin: &str) -> Option<String> {
    if let Some(rest) = origin.strip_prefix("https://") {
        Some(format!("wss://{rest}"))
    } else {
        origin
            .strip_prefix("http://")
            .map(|rest| format!("ws://{rest}"))
    }
}

fn is_loopback_bind(bind_addr: &str) -> bool {
    bind_addr
        .parse::<SocketAddr>()
        .is_ok_and(|addr| addr.ip().is_loopback())
        || bind_addr.starts_with("localhost:")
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
