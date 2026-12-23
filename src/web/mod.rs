//! Admin web page. Session-cookie auth, never the bearer token: project
//! add/edit/remove (and starting updates from the page) require a session.

mod pages;

use std::collections::BTreeMap;
use std::sync::OnceLock;

use axum::{
    Router,
    extract::{Form, Path, Query, Request, State},
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Redirect, Response},
    routing::{get, post},
};
use maud::Markup;
use serde::Deserialize;

use crate::api::{enqueue_all, project_views};
use crate::app::AppState;
use crate::auth::verify_password;
use crate::autoupdate::{AutoUpdate, TimeOfDay};
use crate::projects::{ProjectInput, detect_update_script};
use pages::{FormPage, FormValues};

const COOKIE: &str = "gu_session";
const LOG_LINES: usize = 2000;
const CSP: &str = "default-src 'none'; style-src 'unsafe-inline'; script-src 'unsafe-inline'; \
img-src 'self'; connect-src 'self'; form-action 'self'; frame-ancestors 'none'";

/// Serializes check -> verify -> record in the login handler so concurrent
/// wrong guesses cannot all slip past the limiter.
static LOGIN_LOCK: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();

pub fn routes(state: AppState) -> Router<AppState> {
    Router::new()
        .route("/login", get(login_page).post(login))
        .route("/favicon.svg", get(favicon))
        .route("/favicon.ico", get(favicon))
        .route("/logout", post(logout))
        .route("/", get(list))
        .route("/projects/new", get(new_page))
        .route("/projects", post(add))
        .route("/projects/{name}/edit", get(edit_page).post(edit))
        .route("/projects/{name}/remove", post(remove))
        .route("/projects/{name}/update", post(update))
        .route("/update-all", post(update_all))
        .route("/check-updates", post(check_updates))
        .route("/settings/auto-update", post(set_auto_update))
        .route("/projects/{name}/log", get(log_page))
        .route("/projects/{name}/log.txt", get(log_txt))
        .layer(middleware::from_fn_with_state(state, guard))
}

fn session_id(headers: &HeaderMap) -> Option<String> {
    let raw = headers.get(header::COOKIE)?.to_str().ok()?;
    raw.split(';')
        .filter_map(|kv| kv.trim().split_once('='))
        .find(|(k, _)| *k == COOKIE)
        .map(|(_, v)| v.to_string())
}

/// `Origin` must be present and its host:port must equal `Host`.
fn origin_ok(headers: &HeaderMap) -> bool {
    let origin = headers.get(header::ORIGIN).and_then(|v| v.to_str().ok());
    let host = headers.get(header::HOST).and_then(|v| v.to_str().ok());
    match (origin, host) {
        (Some(o), Some(h)) => o
            .split_once("://")
            .map(|(_, rest)| rest.trim_end_matches('/'))
            .is_some_and(|authority| authority.eq_ignore_ascii_case(h)),
        _ => false,
    }
}

/// Outer layer for every web route: CSP, disabled check, Origin check, session check.
async fn guard(State(state): State<AppState>, req: Request, next: Next) -> Response {
    let mut resp = guard_inner(&state, req, next).await;
    resp.headers_mut().insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(CSP),
    );
    resp
}

async fn guard_inner(state: &AppState, req: Request, next: Next) -> Response {
    // The icon is public: the login and "disabled" pages show it too.
    if matches!(req.uri().path(), "/favicon.svg" | "/favicon.ico") {
        return next.run(req).await;
    }
    if state.cfg.admin_password_hash.is_none() {
        return pages::disabled().into_response();
    }
    let safe = matches!(*req.method(), Method::GET | Method::HEAD);
    if !safe && !origin_ok(req.headers()) {
        return (StatusCode::FORBIDDEN, "bad origin").into_response();
    }
    let is_login = req.uri().path() == "/login";
    let authed = session_id(req.headers()).is_some_and(|s| state.sessions.valid(&s));
    if !is_login && !authed {
        return Redirect::to("/login").into_response();
    }
    next.run(req).await
}

// The service runs plain HTTP over the tailnet, so `Secure` would make
// browsers drop the cookie; HttpOnly + SameSite=Strict + the Origin check cover it.
fn set_cookie(value: &str, max_age: u32) -> (header::HeaderName, String) {
    (
        header::SET_COOKIE,
        format!("{COOKIE}={value}; HttpOnly; SameSite=Strict; Path=/; Max-Age={max_age}"),
    )
}

/// Browsers that ignore `<link rel=icon>` still ask for `/favicon.ico`; they
/// accept SVG there when the content type says so.
async fn favicon() -> impl IntoResponse {
    (
        [
            (header::CONTENT_TYPE, "image/svg+xml"),
            (header::CACHE_CONTROL, "public, max-age=86400"),
        ],
        pages::FAVICON,
    )
}

async fn login_page() -> Markup {
    pages::login(None)
}

#[derive(Deserialize)]
struct LoginForm {
    password: String,
}

async fn login(State(state): State<AppState>, Form(f): Form<LoginForm>) -> Response {
    let Some(hash) = state.cfg.admin_password_hash.clone() else {
        return pages::disabled().into_response();
    };
    let _guard = LOGIN_LOCK.get_or_init(Default::default).lock().await;
    if !state.limiter.allowed() {
        return (
            StatusCode::TOO_MANY_REQUESTS,
            pages::login(Some("Too many failed attempts, try again in a minute")),
        )
            .into_response();
    }
    let ok = tokio::task::spawn_blocking(move || verify_password(&hash, &f.password))
        .await
        .unwrap_or(false);
    if ok {
        let id = state.sessions.create();
        ([set_cookie(&id, 12 * 3600)], Redirect::to("/")).into_response()
    } else {
        state.limiter.record_failure();
        pages::login(Some("Wrong password")).into_response()
    }
}

async fn logout(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Some(id) = session_id(&headers) {
        state.sessions.remove(&id);
    }
    ([set_cookie("", 0)], Redirect::to("/login")).into_response()
}

/// The project list, as a 422 when it carries a settings `error`.
async fn render_list(state: AppState, error: Option<String>) -> Response {
    let default = state.settings.get().auto_update;
    match tokio::task::spawn_blocking(move || project_views(&state)).await {
        Ok(views) => {
            let status = match error {
                Some(_) => StatusCode::UNPROCESSABLE_ENTITY,
                None => StatusCode::OK,
            };
            (status, pages::list(&views, default, error.as_deref())).into_response()
        }
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

async fn list(State(state): State<AppState>) -> Response {
    render_list(state, None).await
}

#[derive(Deserialize)]
struct SettingsForm {
    #[serde(default)]
    auto_update: String,
    #[serde(default)]
    auto_update_at: String,
}

/// The mode chosen in a form. `at` only matters for "daily".
fn parse_mode(mode: &str, at: &str) -> Result<AutoUpdate, String> {
    match mode {
        "off" => Ok(AutoUpdate::Off),
        "new_commits" => Ok(AutoUpdate::OnNewCommits),
        "daily" => TimeOfDay::parse(at.trim())
            .map(|at| AutoUpdate::Daily { at })
            .ok_or_else(|| "auto-update time must be HH:MM".to_string()),
        _ => Err("unknown auto-update mode".to_string()),
    }
}

async fn set_auto_update(State(state): State<AppState>, Form(f): Form<SettingsForm>) -> Response {
    let result = parse_mode(&f.auto_update, &f.auto_update_at)
        .and_then(|mode| state.settings.set_auto_update(mode));
    match result {
        Ok(()) => Redirect::to("/").into_response(),
        Err(e) => render_list(state, Some(e)).await,
    }
}

#[derive(Deserialize, Default)]
struct ProjectForm {
    #[serde(default)]
    repo: String,
    #[serde(default)]
    folder: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    timeout_minutes: String,
    #[serde(default)]
    health_url: String,
    #[serde(default)]
    env: String,
    #[serde(default)]
    auto_update: String,
    #[serde(default)]
    auto_update_at: String,
}

fn non_empty(s: &str) -> Option<String> {
    let t = s.trim();
    (!t.is_empty()).then(|| t.to_string())
}

fn parse_env(text: &str) -> Result<BTreeMap<String, String>, String> {
    let mut env = BTreeMap::new();
    for line in text.lines().map(|l| l.trim_end_matches('\r')) {
        if line.trim().is_empty() {
            continue;
        }
        let (k, v) = line
            .split_once('=')
            .ok_or_else(|| format!("env line without '=': {line}"))?;
        env.insert(k.trim().to_string(), v.to_string());
    }
    Ok(env)
}

impl ProjectForm {
    /// `keep_name` is the existing name when editing, so a blank field keeps it.
    fn input(&self, keep_name: Option<&str>) -> Result<ProjectInput, String> {
        let timeout_minutes = match non_empty(&self.timeout_minutes) {
            None => None,
            Some(t) => Some(t.parse().map_err(|_| "timeout must be a whole number")?),
        };
        Ok(ProjectInput {
            name: non_empty(&self.name).or_else(|| keep_name.map(String::from)),
            repo: self.repo.trim().to_string(),
            folder: self.folder.clone(),
            timeout_minutes,
            health_url: non_empty(&self.health_url),
            env: parse_env(&self.env)?,
            auto_update: match self.auto_update.as_str() {
                "" | "default" => None,
                mode => Some(parse_mode(mode, &self.auto_update_at)?),
            },
        })
    }

    fn values(&self) -> FormValues {
        FormValues {
            repo: self.repo.clone(),
            folder: self.folder.clone(),
            name: self.name.clone(),
            timeout_minutes: self.timeout_minutes.clone(),
            health_url: self.health_url.clone(),
            env: self.env.clone(),
            auto_update: self.auto_update.clone(),
            auto_update_at: self.auto_update_at.clone(),
        }
    }
}

fn render_form(
    state: &AppState,
    editing: Option<&str>,
    values: &FormValues,
    error: Option<&str>,
) -> Markup {
    let script = editing
        .and_then(|n| state.store.get(n))
        .and_then(|p| detect_update_script(&p.dir))
        .map(|s| s.display().to_string());
    let folders: Vec<(String, bool)> = state
        .store
        .candidate_folders()
        .into_iter()
        .map(|f| {
            let has_script = detect_update_script(&state.cfg.projects_root.join(&f)).is_some();
            (f, has_script)
        })
        .collect();
    pages::form(&FormPage {
        editing,
        values,
        folders: &folders,
        script,
        default_mode: state.settings.get().auto_update,
        error,
    })
}

async fn new_page(State(state): State<AppState>) -> Markup {
    render_form(&state, None, &FormValues::default(), None)
}

async fn add(State(state): State<AppState>, Form(f): Form<ProjectForm>) -> Response {
    let result = f
        .input(None)
        .and_then(|i| state.store.add(i).map_err(|e| e.to_string()));
    match result {
        Ok(_) => Redirect::to("/").into_response(),
        Err(e) => (
            StatusCode::UNPROCESSABLE_ENTITY,
            render_form(&state, None, &f.values(), Some(&e)),
        )
            .into_response(),
    }
}

async fn edit_page(State(state): State<AppState>, Path(name): Path<String>) -> Response {
    let Some(p) = state.store.get(&name) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let values = FormValues {
        repo: p.repo.clone(),
        folder: p
            .dir
            .file_name()
            .map(|f| f.to_string_lossy().into_owned())
            .unwrap_or_default(),
        name: p.name.clone(),
        timeout_minutes: p.timeout_minutes.to_string(),
        health_url: p.health_url.clone().unwrap_or_default(),
        env: p
            .env
            .iter()
            .map(|(k, v)| format!("{k}={v}\n"))
            .collect::<String>(),
        auto_update: match p.auto_update {
            None => "default",
            Some(mode) => pages::mode_value(mode),
        }
        .to_string(),
        auto_update_at: match p.auto_update {
            Some(AutoUpdate::Daily { at }) => at.to_string(),
            _ => String::new(),
        },
    };
    render_form(&state, Some(&name), &values, None).into_response()
}

async fn edit(
    State(state): State<AppState>,
    Path(name): Path<String>,
    Form(f): Form<ProjectForm>,
) -> Response {
    if state.store.get(&name).is_none() {
        return StatusCode::NOT_FOUND.into_response();
    }
    let result = f
        .input(Some(&name))
        .and_then(|i| state.store.update(&name, i).map_err(|e| e.to_string()));
    match result {
        Ok(_) => Redirect::to("/").into_response(),
        Err(e) => (
            StatusCode::UNPROCESSABLE_ENTITY,
            render_form(&state, Some(&name), &f.values(), Some(&e)),
        )
            .into_response(),
    }
}

async fn remove(State(state): State<AppState>, Path(name): Path<String>) -> Response {
    match state.store.remove(&name) {
        Ok(()) => Redirect::to("/").into_response(),
        Err(_) => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn update(State(state): State<AppState>, Path(name): Path<String>) -> Response {
    match state.runner.enqueue(&name) {
        Ok(job) => Redirect::to(&format!("/projects/{name}/log?job={}", job.id)).into_response(),
        Err(_) => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn update_all(State(state): State<AppState>) -> Redirect {
    enqueue_all(&state);
    Redirect::to("/")
}

async fn check_updates(State(state): State<AppState>) -> Redirect {
    state.upstream.request_refresh();
    Redirect::to("/")
}

#[derive(Deserialize)]
struct JobQuery {
    job: Option<String>,
}

/// The requested job (or the latest) if it belongs to `name`.
fn pick_job(state: &AppState, name: &str, job: Option<&str>) -> Option<crate::jobs::Job> {
    match job {
        Some(id) => state.runner.get(id).filter(|j| j.project == name),
        None => state.runner.last_for(name),
    }
}

async fn log_page(
    State(state): State<AppState>,
    Path(name): Path<String>,
    Query(q): Query<JobQuery>,
) -> Response {
    let job = pick_job(&state, &name, q.job.as_deref());
    if job.is_none() && (q.job.is_some() || state.store.get(&name).is_none()) {
        return StatusCode::NOT_FOUND.into_response();
    }
    let text = job
        .as_ref()
        .and_then(|j| state.runner.log_tail(&j.id, LOG_LINES))
        .unwrap_or_default();
    pages::log(&name, job.as_ref(), &text, &state.runner.history(&name)).into_response()
}

async fn log_txt(
    State(state): State<AppState>,
    Path(name): Path<String>,
    Query(q): Query<JobQuery>,
) -> Response {
    let Some(job) = pick_job(&state, &name, q.job.as_deref()) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let text = state
        .runner
        .log_tail(&job.id, LOG_LINES)
        .unwrap_or_default();
    (
        [
            (header::CONTENT_TYPE, "text/plain; charset=utf-8"),
            (
                header::HeaderName::from_static("x-job-state"),
                pages::state_label(job.state),
            ),
        ],
        text,
    )
        .into_response()
}
