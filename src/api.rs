//! REST endpoints under `/api` (bearer-protected by the router).

use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::{Deserialize, Serialize};

use crate::app::AppState;
use crate::autoupdate::AutoUpdate;
use crate::jobs::{Job, git_head};
use crate::projects::{Project, detect_update_script};
use crate::upstream::Upstream;

const DEFAULT_TAIL: usize = 100;
const MAX_TAIL: usize = 2000;

#[derive(Serialize)]
pub struct ProjectView {
    pub name: String,
    pub repo: String,
    pub dir: String,
    pub script: Option<String>,
    pub head: Option<String>,
    pub last_job: Option<Job>,
    /// `None` until the first check of this project.
    pub upstream: Option<Upstream>,
    /// Effective mode: the project's override, else the global default.
    pub auto_update: AutoUpdate,
    /// True when the project follows the global default.
    pub auto_update_default: bool,
}

#[derive(Serialize)]
pub struct JobView {
    #[serde(flatten)]
    pub job: Job,
    pub log_tail: String,
}

#[derive(Deserialize)]
struct TailQuery {
    tail: Option<usize>,
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/projects", get(list_projects))
        .route("/api/projects/{name}/update", post(start_update))
        .route("/api/update-all", post(update_all))
        .route("/api/jobs/{id}", get(get_job))
}

fn not_found(what: &str) -> Response {
    (
        StatusCode::NOT_FOUND,
        Json(serde_json::json!({ "error": what })),
    )
        .into_response()
}

pub fn project_view(state: &AppState, p: &Project) -> ProjectView {
    ProjectView {
        name: p.name.clone(),
        repo: p.repo.clone(),
        dir: p.dir.display().to_string(),
        script: detect_update_script(&p.dir).map(|s| s.display().to_string()),
        head: git_head(&p.dir),
        last_job: state.runner.last_for(&p.name),
        upstream: state.upstream.get(&p.name),
        auto_update: p
            .auto_update
            .unwrap_or_else(|| state.settings.get().auto_update),
        auto_update_default: p.auto_update.is_none(),
    }
}

/// All projects as REST/MCP views. Blocking (runs `git`); call from a blocking context.
pub(crate) fn project_views(state: &AppState) -> Vec<ProjectView> {
    state
        .store
        .list()
        .iter()
        .map(|p| project_view(state, p))
        .collect()
}

/// This service's own repository. Its `update.sh` restarts the service a few
/// seconds after it finishes, which would interrupt any job queued after it.
pub(crate) const SELF_REPO: &str = "Gekkotron/AutoUpdateProjects";

/// Queues an update of every project, this service's own project last; an
/// already active job is returned as is.
pub(crate) fn enqueue_all(state: &AppState) -> Vec<Job> {
    let mut projects = state.store.list();
    // Stable sort: store order otherwise.
    projects.sort_by_key(|p| p.repo.eq_ignore_ascii_case(SELF_REPO));
    projects
        .iter()
        .filter_map(|p| match state.runner.enqueue(&p.name) {
            Ok(job) => Some(job),
            // Only possible if the project was removed since `list`.
            Err(e) => {
                tracing::warn!("cannot queue {}: {e}", p.name);
                None
            }
        })
        .collect()
}

/// A job with its clamped log tail (default 100, range 1..=2000), or `None` if unknown.
pub(crate) fn job_view(state: &AppState, id: &str, tail: Option<usize>) -> Option<JobView> {
    let tail = tail.unwrap_or(DEFAULT_TAIL).clamp(1, MAX_TAIL);
    let job = state.runner.get(id)?;
    let log_tail = state.runner.log_tail(id, tail).unwrap_or_default();
    Some(JobView { job, log_tail })
}

async fn list_projects(State(state): State<AppState>) -> Json<Vec<ProjectView>> {
    let views = tokio::task::spawn_blocking(move || project_views(&state))
        .await
        .unwrap_or_default();
    Json(views)
}

async fn start_update(State(state): State<AppState>, Path(name): Path<String>) -> Response {
    match state.runner.enqueue(&name) {
        Ok(job) => (StatusCode::ACCEPTED, Json(job)).into_response(),
        Err(_) => not_found("unknown project"),
    }
}

async fn update_all(State(state): State<AppState>) -> Response {
    (StatusCode::ACCEPTED, Json(enqueue_all(&state))).into_response()
}

async fn get_job(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(q): Query<TailQuery>,
) -> Response {
    match job_view(&state, &id, q.tail) {
        Some(view) => Json(view).into_response(),
        None => not_found("unknown job"),
    }
}
