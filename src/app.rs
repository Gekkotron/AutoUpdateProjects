//! The HTTP app: shared state, router, bearer-token middleware, bind and serve.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Context;
use axum::{
    Router,
    extract::{Request, State},
    http::{StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::get,
};
use tokio::net::TcpListener;

use crate::auth::{LoginLimiter, SessionStore, token_matches};
use crate::autoupdate::SettingsStore;
use crate::config::ServiceConfig;
use crate::jobs::JobRunner;
use crate::projects::ProjectStore;
use crate::upstream::{UpstreamCache, spawn_refresher};

const BIND_RETRY_INTERVAL: Duration = Duration::from_secs(5);
const BIND_RETRY_WINDOW: Duration = Duration::from_secs(300);
const SESSION_TTL: Duration = Duration::from_secs(12 * 3600);
const LOGIN_MAX_FAILURES: u32 = 5;
const LOGIN_WINDOW: Duration = Duration::from_secs(60);

#[derive(Clone)]
pub struct AppState {
    pub cfg: Arc<ServiceConfig>,
    pub store: Arc<ProjectStore>,
    pub runner: JobRunner,
    pub token: Arc<str>,
    pub sessions: Arc<SessionStore>,
    pub limiter: Arc<LoginLimiter>,
    pub upstream: Arc<UpstreamCache>,
    pub settings: Arc<SettingsStore>,
}

/// Build the shared state: open the store, start the job runner and the
/// upstream refresher, read the token.
pub fn build_state(cfg: ServiceConfig) -> anyhow::Result<AppState> {
    let cfg = Arc::new(cfg);
    let store = Arc::new(ProjectStore::open(&cfg.projects_root, &cfg.state_dir)?);
    let runner = JobRunner::start(store.clone(), cfg.clone())?;
    let token = cfg.read_token()?;
    let upstream = Arc::new(UpstreamCache::default());
    let settings = Arc::new(SettingsStore::open(&cfg.state_dir)?);
    spawn_refresher(
        store.clone(),
        runner.clone(),
        cfg.clone(),
        upstream.clone(),
        settings.clone(),
    );
    Ok(AppState {
        cfg,
        store,
        runner,
        token: token.into(),
        sessions: Arc::new(SessionStore::new(SESSION_TTL)),
        limiter: Arc::new(LoginLimiter::new(LOGIN_MAX_FAILURES, LOGIN_WINDOW)),
        upstream,
        settings,
    })
}

/// Bearer-token middleware (`from_fn_with_state`). Never logs the header.
pub async fn require_token(State(state): State<AppState>, req: Request, next: Next) -> Response {
    let header_value = req
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok());
    if token_matches(&state.token, header_value) {
        next.run(req).await
    } else {
        tracing::warn!(method = %req.method(), path = %req.uri().path(), "unauthorized request");
        (
            StatusCode::UNAUTHORIZED,
            [(header::WWW_AUTHENTICATE, "Bearer")],
            axum::Json(serde_json::json!({"error": "unauthorized"})),
        )
            .into_response()
    }
}

/// Full router. Task 7 (web) adds one `.merge(..)` each.
pub fn router(state: AppState) -> Router {
    let bearer = middleware::from_fn_with_state(state.clone(), require_token);
    Router::new()
        .route("/healthz", get(|| async { "ok" }))
        .merge(crate::api::routes().layer(bearer.clone()))
        .merge(
            Router::new()
                .nest_service("/mcp", crate::mcp::service(state.clone()))
                .layer(bearer),
        )
        .merge(crate::web::routes(state.clone()))
        .with_state(state)
}

/// Bind `addr`, retrying every 5 s (or `retry` if shorter) until `retry` elapsed.
pub async fn bind_with_retry(addr: SocketAddr, retry: Duration) -> anyhow::Result<TcpListener> {
    let start = Instant::now();
    loop {
        match TcpListener::bind(addr).await {
            Ok(l) => return Ok(l),
            Err(e) => {
                let elapsed = start.elapsed();
                if elapsed >= retry {
                    return Err(e).with_context(|| {
                        format!("could not bind {addr} after {}s", elapsed.as_secs())
                    });
                }
                tracing::warn!("cannot bind {addr}: {e}; retrying");
                tokio::time::sleep(BIND_RETRY_INTERVAL.min(retry)).await;
            }
        }
    }
}

/// Serve the router on `listener` until the server stops.
pub async fn run(listener: TcpListener, state: AppState) -> anyhow::Result<()> {
    axum::serve(listener, router(state)).await?;
    Ok(())
}

pub async fn serve(cfg: ServiceConfig) -> anyhow::Result<()> {
    let listen = cfg.listen;
    let state = build_state(cfg)?;
    let listener = bind_with_retry(listen, BIND_RETRY_WINDOW).await?;
    tracing::info!("listening on {listen}");
    run(listener, state).await
}
