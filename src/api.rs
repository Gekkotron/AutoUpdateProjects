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
use crate::jobs::{Job, git_head};
use crate::projects::{Project, detect_update_script};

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
    }
}

async fn list_projects(State(state): State<AppState>) -> Json<Vec<ProjectView>> {
    let views = tokio::task::spawn_blocking(move || {
        state
            .store
            .list()
            .iter()
            .map(|p| project_view(&state, p))
            .collect()
    })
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

async fn get_job(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(q): Query<TailQuery>,
) -> Response {
    let tail = q.tail.unwrap_or(DEFAULT_TAIL).clamp(1, MAX_TAIL);
    let Some(job) = state.runner.get(&id) else {
        return not_found("unknown job");
    };
    let log_tail = state.runner.log_tail(&id, tail).unwrap_or_default();
    Json(JobView { job, log_tail }).into_response()
}
