# GEEKOM Updater Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A single Rust binary, `geekom-updater`, that runs on the GEEKOM and lets Claude (MCP), scripts (REST) and Gekkotron (a tiny web page) run allowlisted per-project update scripts and read their results, with no shell access.

**Architecture:** One core: `ProjectStore` (projects.json, admin-managed) and `JobRunner` (global serial queue, logs on disk). It is exposed by three thin axum adapters: `/api` and `/mcp`, both behind a bearer token, and `/` behind an admin session. The adapter is the only thing that differs; the token's routes never mutate projects.

**Tech Stack:** Rust 2024 (rustc 1.99), tokio 1.54, axum 0.8, rmcp 3.12 (`server`, `macros`, `transport-streamable-http-server`), serde/serde_json, toml 1.2, clap 4.6, argon2 0.6, subtle 2.6, rand 0.10, reqwest 0.13 (`rustls`, no default features), maud (HTML), nix 0.32 (`signal`), tempfile + reqwest for tests.

**Spec:** `docs/superpowers/specs/2026-11-28-geekom-updater-design.md`

## Global Constraints

- Package and binary name `geekom-updater`; `authors = ["Gekkotron <60887050+Gekkotron@users.noreply.github.com>"]`; license MIT, `LICENSE` copyright "Gekkotron".
- Every commit: `git -c user.name=Gekkotron -c user.email=60887050+Gekkotron@users.noreply.github.com commit …`, message ending `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`.
- No per-repo `.cargo/config.toml` and no `CARGO_TARGET_DIR` override. The shared `$DEV_SCRATCH` target dir is intentional.
- Nothing committed may contain hostnames, IPs, tokens, or real home paths. Examples use `<tailscale-ip>`, `<user>`, `<port>`.
- Never run Docker on the Mac. Tests use fake scripts (`sh`), never `docker`.
- Commands are argv, never a shell string. Nothing from an HTTP request is ever part of argv or a path except a project **name** looked up in the store.
- Only `update.sh`, then `tools/update.sh` (relative to `dir`, must be executable) can ever be run. No configurable command.
- Bearer token routes: list projects, start update, read job. Project add/edit/remove: admin session only.
- Defaults: port 7878, `timeout_minutes` 30, `keep_jobs` 20, default log tail 100 lines, health poll window 2 min, bind retry 5 min, session 12 h, login rate limit 5 failures/min, project name regex `^[a-z0-9-]{1,40}$`, repo regex `^[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+$`.
- `health_url` host must be `127.0.0.1` or `localhost`, scheme http/https.

## Review Focus

1. **A script leaves a background child holding stdout open** (e.g. `some-daemon &`). The job should finish when the script exits, not hang until the child dies. Test in Task 3.
2. **The project folder was deleted or renamed after saving.** The update should be a `failed` job with a clear message. `list_projects` and the page must keep working, and nothing may panic. Tests in Tasks 2 and 3.
3. **`projects.json` is hand-edited into invalid JSON or invalid entries.** The service should refuse to start and name the file and the error, never silently starting with zero projects. Test in Task 2.
4. **Script output is not valid UTF-8, or contains ANSI/`\r` progress noise** (Docker build output). The API should return lossy UTF-8 and the page should show it escaped, never erroring. Tests in Tasks 3 and 7.
5. **A project is removed or edited while its job is queued.** The queued job should fail with "project removed" instead of running a stale folder, and an edit should take effect for the next job. Test in Task 3.

---

## File Structure

| File | Responsibility |
|---|---|
| `Cargo.toml` | package `geekom-updater`, deps |
| `src/main.rs` | clap CLI: `serve`, `check`, `set-password`; `--config <path>` (default `~/.config/geekom-updater/config.toml`) |
| `src/lib.rs` | module declarations; re-exports for integration tests |
| `src/config.rs` | `ServiceConfig` load + validation, `~` expansion |
| `src/projects.rs` | `Project`, `ProjectInput`, `ProjectStore` (validation, root containment, script detection, persistence) |
| `src/jobs.rs` | `Job`, `JobState`, `JobRunner` (queue, spawn, timeout, health, persistence, recovery, pruning, log tail) |
| `src/auth.rs` | token compare, password hash/verify, `SessionStore`, `LoginLimiter` |
| `src/app.rs` | `AppState`, router assembly, bearer middleware, bind-with-retry, `serve` |
| `src/api.rs` | REST handlers + shared JSON view types (`ProjectView`, `JobView`) |
| `src/mcp.rs` | rmcp server handler with three tools |
| `src/web.rs` | maud pages, login/session/CSRF, project forms |
| `src/check.rs` | `check` subcommand |
| `tests/common/mod.rs` | `TestEnv`: temp root, fake projects, config, spawned server on `127.0.0.1:0` |
| `tests/api.rs`, `tests/mcp.rs`, `tests/web.rs` | integration tests |
| `config.example.toml`, `packaging/geekom-updater.service`, `install.sh` | delivery |
| `.github/workflows/ci.yml`, `.github/workflows/release.yml` | CI + releases |
| `README.md`, `LICENSE`, `.gitignore` | docs |

---

### Task 1: Scaffold, `ServiceConfig`, CI

**Files:**
- Modify: `Cargo.toml`, `src/main.rs`
- Create: `src/lib.rs`, `src/config.rs`, `config.example.toml`, `.gitignore` (`/target`, `*.log`), `LICENSE`, `.github/workflows/ci.yml`

**Interfaces:**
- Produces:
  ```rust
  pub struct ServiceConfig {
      pub listen: SocketAddr,
      pub projects_root: PathBuf,        // canonicalized, must exist
      pub token_file: PathBuf,
      pub admin_password_hash: Option<String>, // None => web login disabled
      pub state_dir: PathBuf,            // created if missing
      pub keep_jobs: usize,              // default 20
      pub path: String,                  // default "~/.local/bin:/usr/local/bin:/usr/bin:/bin", ~ expanded per segment
  }
  impl ServiceConfig {
      pub fn load(path: &Path) -> anyhow::Result<Self>;
      pub fn read_token(&self) -> anyhow::Result<String>; // trimmed; error if empty or < 32 chars
  }
  pub fn expand_tilde(p: &str) -> PathBuf;
  ```

- [ ] **Step 1: Rename the package to `geekom-updater` and add dependencies** (versions from the Tech Stack, plus `anyhow`, `thiserror`, `tracing`, `tracing-subscriber`, `time` with `serde`/`formatting`). Add `[dev-dependencies] tempfile`. Add the authors and license from Global Constraints. `cargo build` should pass.
- [ ] **Step 2: Write failing tests in `src/config.rs`**: `loads_full_example` (parses `config.example.toml` with placeholders swapped for temp paths and asserts every field), `defaults_applied` (only `listen`, `projects_root`, `token_file`, `state_dir` given → `keep_jobs == 20`, default `path`), `rejects_missing_projects_root`, `rejects_unknown_field` (`deny_unknown_fields`), `token_too_short_is_error`, `expand_tilde_uses_home`.
- [ ] **Step 3: Run `cargo test config`**. Expected: FAIL (does not compile).
- [ ] **Step 4: Implement `config.rs`** (serde raw struct → validated `ServiceConfig`; error messages include the config path).
- [ ] **Step 5: Run `cargo test config`**. Expected: PASS.
- [ ] **Step 6: Add `ci.yml`**, triggered on push and pull_request:
  - `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test`, on `ubuntu-latest`.
  - A `private-info` job that fails if `git grep -nIE '(192\.168\.|\b10\.[0-9]+\.[0-9]+\.|ts\.net|geekoma|/home/[a-z]|/Users/)' -- ':!docs/superpowers/plans' ':!.github/workflows/ci.yml'` matches anything (the plan and the workflow contain the pattern itself). Run it locally first; it should print nothing.
- [ ] **Step 7: Commit** `feat: scaffold geekom-updater with service config and CI`.

### Task 2: `ProjectStore`

**Files:**
- Create: `src/projects.rs`

**Interfaces:**
- Consumes: `ServiceConfig.projects_root`, `ServiceConfig.state_dir`
- Produces:
  ```rust
  #[derive(Clone, Serialize, Deserialize, PartialEq, Debug)]
  pub struct Project { pub name: String, pub repo: String, pub dir: PathBuf,
      pub timeout_minutes: u32, pub health_url: Option<String>, pub env: BTreeMap<String, String> }
  pub struct ProjectInput { pub name: Option<String>, pub repo: String, pub folder: String, // folder = child name of projects_root
      pub timeout_minutes: Option<u32>, pub health_url: Option<String>, pub env: BTreeMap<String, String> }
  #[derive(thiserror::Error, Debug)] pub enum ProjectError { InvalidName, InvalidRepo, FolderOutsideRoot, FolderMissing,
      NoUpdateScript, InvalidHealthUrl, InvalidEnvKey, DuplicateName, NotFound }
  pub struct ProjectStore { /* RwLock<Vec<Project>>, file path, root */ }
  impl ProjectStore {
      pub fn open(root: &Path, state_dir: &Path) -> anyhow::Result<Self>; // missing file => empty; invalid => Err naming file
      pub fn list(&self) -> Vec<Project>;
      pub fn get(&self, name: &str) -> Option<Project>;
      pub fn add(&self, input: ProjectInput) -> Result<Project, ProjectError>;
      pub fn update(&self, name: &str, input: ProjectInput) -> Result<Project, ProjectError>; // may rename
      pub fn remove(&self, name: &str) -> Result<(), ProjectError>;
      pub fn candidate_folders(&self) -> Vec<String>; // direct child dirs of root, sorted, hidden excluded
  }
  pub fn detect_update_script(dir: &Path) -> Option<PathBuf>; // "update.sh" then "tools/update.sh", relative, executable bit set
  ```

- [ ] **Step 1: Write failing tests** (use `tempfile` roots with folders containing `chmod +x` scripts):
  - `add_defaults_name_to_lowercased_folder` (`Hoopoe` → `hoopoe`), `add_rejects_bad_repo("not a repo")`, `add_rejects_bad_name("Bad Name")`, `add_rejects_dotdot_folder("../etc")`, `add_rejects_symlink_escaping_root` (a symlink inside the root pointing outside it gives `FolderOutsideRoot`), `add_rejects_folder_without_script`.
  - `detect_prefers_update_sh_over_tools`, `detect_ignores_non_executable`.
  - `health_url_must_be_local` (`http://example.com/h` rejected, `http://127.0.0.1:8081/health` accepted), `env_key_must_match("[A-Z_][A-Z0-9_]*")`, `duplicate_name_rejected`.
  - `persists_across_reopen`, `update_can_rename`, `remove_then_get_none`.
  - **Review Focus 3:** `invalid_json_fails_open_with_path` asserts the error string contains `projects.json`.
  - **Review Focus 2:** `list_works_when_saved_folder_deleted` deletes the folder after `add`, then `list()` still returns the project and nothing panics.
  - `candidate_folders_lists_children_only`.
- [ ] **Step 2: Run `cargo test projects`**. Expected: FAIL.
- [ ] **Step 3: Implement.** Containment works as `canonicalize(root.join(folder))` followed by `starts_with(canonical_root)`, and `folder` must be a single normal path component. Writes are atomic (`projects.json.tmp` then rename).
- [ ] **Step 4: Run `cargo test projects`**. Expected: PASS.
- [ ] **Step 5: Commit** `feat: project store with root containment and script detection`.

### Task 3: `JobRunner`

**Files:**
- Create: `src/jobs.rs`

**Interfaces:**
- Consumes: `ProjectStore::get`, `detect_update_script`, `ServiceConfig.{state_dir, keep_jobs, path}`
- Produces:
  ```rust
  #[derive(Clone, Copy, Serialize, Deserialize, PartialEq, Debug)] #[serde(rename_all = "snake_case")]
  pub enum JobState { Queued, Running, Succeeded, Failed, TimedOut }
  #[derive(Clone, Serialize, Deserialize, Debug)]
  pub struct Job { pub id: String /* "{project}-{unix_millis}" */, pub project: String, pub state: JobState,
      pub queued_at: OffsetDateTime, pub started_at: Option<OffsetDateTime>, pub finished_at: Option<OffsetDateTime>,
      pub exit_code: Option<i32>, pub head_before: Option<String>, pub head_after: Option<String>,
      pub script: Option<String>, pub health: Option<String> /* "ok" or error text */, pub error: Option<String> }
  pub struct JobRunner { /* Arc inner: store, cfg, mpsc queue, jobs map */ }
  impl JobRunner {
      pub fn start(store: Arc<ProjectStore>, cfg: Arc<ServiceConfig>) -> anyhow::Result<Self>; // loads history, marks Running/Queued as Failed("interrupted"), spawns worker
      pub fn enqueue(&self, project: &str) -> Result<Job, ProjectError>; // NotFound, or existing queued/running job for that project
      pub fn get(&self, id: &str) -> Option<Job>;
      pub fn last_for(&self, project: &str) -> Option<Job>;
      pub fn history(&self, project: &str) -> Vec<Job>; // newest first, ≤ keep_jobs
      pub fn log_tail(&self, id: &str, lines: usize) -> Option<String>; // lossy UTF-8
  }
  ```
- Job files: `state_dir/jobs/<id>.json` and `<id>.log`. Pruning deletes both files beyond `keep_jobs` per project.

- [ ] **Step 1: Write failing tests** (tokio; fake projects whose `update.sh` is a small `sh` script; temp git repos via `git init` and one commit):
  - `success_records_exit_and_heads`: the script appends to a file and makes a commit, then `state == Succeeded`, `exit_code == Some(0)`, `head_before != head_after`, and `log_tail` contains the script's echo.
  - `failure_is_failed`: `exit 3` gives `Failed`, `exit_code == Some(3)`.
  - `timeout_kills_process_group`: `timeout_minutes` is overridden to a test-only `Duration` of 1 s through `#[cfg(test)]` on `JobRunner`, with `sleep 30`. Expect `TimedOut` within 5 s, and the grandchild `sleep` (whose pid the script writes to a file) is gone.
  - `serialized_globally`: two projects each `sleep 1` and write start/end timestamps. The intervals must not overlap.
  - `dedupe_returns_existing_job`: two `enqueue` calls for the same project return the same id.
  - `health_failure_marks_failed`: `health_url` points to a closed local port and the poll window is overridden to 1 s, giving `Failed` with `health` set.
  - `health_ok`: a tiny tokio TCP listener returns `HTTP/1.1 200`, giving `health == Some("ok")`.
  - `restart_marks_running_interrupted`: write a `Running` job json, then `start` gives `Failed` with `error == Some("interrupted")`.
  - `prunes_beyond_keep_jobs` (keep_jobs = 2, three jobs, giving two json and two log files).
  - `env_and_path_passed` (the script echoes `$FOO $PATH`).
  - **Review Focus 1:** `background_child_does_not_hang`, with the script `sleep 30 & echo done; exit 0`. Expect `Succeeded` within 5 s.
  - **Review Focus 2:** `deleted_folder_fails_cleanly` gives `Failed` with `error` containing "folder".
  - **Review Focus 4:** `non_utf8_output_is_lossy`, with the script `printf '\377\376ok\r\n'`. `log_tail` contains `ok` and `\u{FFFD}`.
  - **Review Focus 5:** `removed_while_queued_fails`: project A runs `sleep 1`, B is queued then removed from the store, giving B `Failed` with `error == Some("project removed")`.
- [ ] **Step 2: Run `cargo test jobs`**. Expected: FAIL.
- [ ] **Step 3: Implement.** Re-read the project from the store when the job **starts**. Spawn `tokio::process::Command` with:
  - argv `[script]`, `current_dir(dir)`, `env_clear()` then `HOME`, `USER`, `PATH = cfg.path`, `LANG=C.UTF-8`, plus the project's `env`;
  - `process_group(0)`, and stdout+stderr both redirected to the log file (`Stdio::from(file)`, so no pipe is held by the runner);
  - `wait` under `tokio::time::timeout`; on timeout `nix::sys::signal::killpg(pgid, SIGTERM)`, then `SIGKILL` after 10 s.
  - HEAD via `git -C dir rev-parse HEAD`, where a non-git folder gives `None`, not an error.
  - Health: GET every 3 s until 2xx or the window ends, using reqwest with a 5 s per-request timeout.
- [ ] **Step 4: Run `cargo test jobs`**. Expected: PASS.
- [ ] **Step 5: Commit** `feat: serialized job runner with timeouts, health and history`.

### Task 4: Auth primitives and `set-password`

**Files:**
- Create: `src/auth.rs`
- Modify: `src/main.rs` (clap skeleton with `serve`, `check`, `set-password`; only `set-password` is wired now)

**Interfaces:**
- Produces:
  ```rust
  pub fn token_matches(expected: &str, header_value: Option<&str>) -> bool; // "Bearer <t>", constant-time (subtle)
  pub fn hash_password(pw: &str) -> anyhow::Result<String>;   // argon2id PHC string
  pub fn verify_password(hash: &str, pw: &str) -> bool;
  pub struct SessionStore; impl SessionStore {
      pub fn new(ttl: Duration) -> Self; pub fn create(&self) -> String; // 32 random bytes, hex
      pub fn valid(&self, id: &str) -> bool; pub fn remove(&self, id: &str); }
  pub struct LoginLimiter; impl LoginLimiter {
      pub fn new(max_failures: u32, window: Duration) -> Self;
      pub fn allowed(&self) -> bool; pub fn record_failure(&self); } // global, not per-IP (single admin)
  ```
- `set-password`: reads the password twice from the TTY (`rpassword`, add the dep), then rewrites only the `admin_password_hash` line of the config with `toml_edit` (add the dep), keeping comments.

- [ ] **Step 1: Write failing tests**: `bearer_ok`, `bearer_wrong_token`, `bearer_missing_prefix`, `bearer_none`, `password_roundtrip`, `password_wrong`, `session_expires` (ttl 50 ms), `session_removed`, `limiter_blocks_after_5_then_recovers` (window 100 ms), `set_password_preserves_comments` (calls the internal `fn write_hash(config_text: &str, hash: &str) -> anyhow::Result<String>`).
- [ ] **Step 2: Run `cargo test auth`**. Expected: FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run `cargo test auth`**. Expected: PASS.
- [ ] **Step 5: Commit** `feat: token, password and session primitives; set-password command`.

### Task 5: HTTP app and REST API

**Files:**
- Create: `src/app.rs`, `src/api.rs`, `tests/common/mod.rs`, `tests/api.rs`
- Modify: `src/main.rs` (wire `serve`)

**Interfaces:**
- Consumes: Tasks 1–4.
- Produces:
  ```rust
  #[derive(Clone)] pub struct AppState { pub cfg: Arc<ServiceConfig>, pub store: Arc<ProjectStore>, pub runner: JobRunner,
      pub token: Arc<str>, pub sessions: Arc<SessionStore>, pub limiter: Arc<LoginLimiter> }
  pub fn router(state: AppState) -> axum::Router;   // merges api, mcp (Task 6), web (Task 7); /healthz open
  pub async fn serve(cfg: ServiceConfig) -> anyhow::Result<()>; // bind retry every 5 s up to 5 min, then Err
  #[derive(Serialize)] pub struct ProjectView { name, repo, dir, script: Option<String>, head: Option<String>, last_job: Option<Job> }
  #[derive(Serialize)] pub struct JobView { #[serde(flatten)] job: Job, log_tail: String }
  ```
- Routes (bearer via `from_fn_with_state` layer on `/api` and `/mcp`):
  - `GET /healthz` → `200 "ok"`.
  - `GET /api/projects` → `[ProjectView]`.
  - `POST /api/projects/{name}/update` → `202 Job`, or `404 {"error": "unknown project"}`.
  - `GET /api/jobs/{id}?tail=N` → `JobView` (N clamped to 1..=2000, default 100), or `404`.
- `tests/common::TestEnv::start() -> TestEnv { base: String, token: String, root: TempDir, … }` with `add_fake_project(name, script_body)` (via `ProjectStore` before the server starts) and `wait_job(id) -> Job` (polls up to 10 s).

- [ ] **Step 1: Write failing tests in `tests/api.rs`**:
  - `healthz_open`, `api_requires_token` (401 without a token and with a wrong one).
  - `list_shows_project_with_script_and_head`.
  - `update_runs_and_job_readable` (202, then `wait_job` gives `succeeded` and `log_tail` contains the echo).
  - `unknown_project_404`, `tail_is_clamped` (`tail=999999` → ≤ 2000 lines).
  - `bind_retry_gives_up`: call `serve` with a non-local address (`203.0.113.1:7878`) and the retry window overridden to 200 ms, giving `Err`.
- [ ] **Step 2: Run `cargo test --test api`**. Expected: FAIL.
- [ ] **Step 3: Implement.** Use `tracing` request logs, but never log the `Authorization` header.
- [ ] **Step 4: Run `cargo test --test api`**. Expected: PASS.
- [ ] **Step 5: Commit** `feat: REST API with bearer auth and serve command`.

### Task 6: MCP endpoint

**Files:**
- Create: `src/mcp.rs`, `tests/mcp.rs`
- Modify: `src/app.rs` (nest the rmcp `StreamableHttpService` at `/mcp` behind the bearer layer)

**Interfaces:**
- Consumes: `AppState`, `ProjectView`, `JobView`.
- Produces three tools, each returning JSON text content that matches the REST bodies:
  - `list_projects {}`. Description: "List projects on the GEEKOM with their GitHub repo, current git HEAD and last update. Use `repo` to map merged PRs to project names."
  - `update_project { project: String }`. Description: "Start the project's update script. Returns immediately with a job; poll get_job until state is succeeded, failed or timed_out."
  - `get_job { job_id: String, tail_lines: Option<u32> }`.
  - Unknown project or job → a tool error result (`is_error: true`) with the message, not a protocol error.
- Transport is stateless with JSON responses (`StreamableHttpServerConfig` stateful mode off). **First, check the exact 3.12 API on docs.rs (`rmcp::transport::streamable_http_server`) and the `tool_router`/`tool` macros**, and adapt the names. The behaviour above is fixed.

- [ ] **Step 1: Write failing tests in `tests/mcp.rs`**, driving raw JSON-RPC over reqwest with headers `Accept: application/json, text/event-stream` and `Content-Type: application/json`:
  - `mcp_requires_token` (401).
  - `initialize_then_tools_list` (three tools with the names above).
  - `call_update_then_get_job` (`succeeded`).
  - `unknown_project_is_tool_error` (`result.isError == true`).
- [ ] **Step 2: Run `cargo test --test mcp`**. Expected: FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run `cargo test --test mcp`**. Expected: PASS.
- [ ] **Step 5: Commit** `feat: MCP endpoint with list/update/get_job tools`.

### Task 7: Web page

**Files:**
- Create: `src/web.rs`, `tests/web.rs`
- Modify: `src/app.rs` (merge the web routes)

**Interfaces:**
- Consumes: `AppState`, `ProjectStore` mutations, `JobRunner`.
- Routes (session cookie `gu_session`, `HttpOnly; SameSite=Strict; Path=/`):
  - `GET /login`, `POST /login` (form `password`; on success 303 to `/`; on failure re-render with "Wrong password"; when the limiter blocks, 429).
  - `POST /logout`.
  - `GET /` shows the list table: name, repo, folder, last state + time, `head_before[..7]→head_after[..7]`, and buttons Update / Log / Edit / Remove.
  - `GET /projects/new`, `POST /projects`, `GET /projects/{name}/edit`, `POST /projects/{name}`, `POST /projects/{name}/remove`, `POST /projects/{name}/update`.
  - `GET /projects/{name}/log?job=<id>` shows the `<pre>` log plus links to the history. While the job is running, about 10 lines of inline JS refetch `GET /projects/{name}/log.txt?job=<id>` every 2 s.
- The form has: repository (text), folder (`<select>` of `candidate_folders`), name (optional), timeout, health URL, env (textarea, `KEY=value` per line), and a read-only "Update script: ./update.sh ✔ / none found". `ProjectError` is shown inline in the form.
- Any non-GET request whose `Origin` header is missing or doesn't match the `Host` gets 403.
- If `admin_password_hash` is `None`, every web route shows "Web login disabled — run `geekom-updater set-password`".
- One `<style>` block, no external assets, maud for automatic HTML escaping.

- [ ] **Step 1: Write failing tests in `tests/web.rs`** (reqwest with a cookie store; the `TestEnv` gains `admin_password`):
  - `redirects_to_login_without_session`, `login_wrong_password`, `login_rate_limited_after_5` (429), `login_then_list_shows_projects`.
  - `add_project_via_form` (it appears in `GET /api/projects`), `add_rejects_folder_outside_root` (a forged `folder=../x` form is rejected and the page shows the error), `edit_and_remove`.
  - `post_without_origin_403`.
  - **The bearer token cannot mutate:** `token_cannot_mutate_projects` sends `Authorization: Bearer <token>` to `POST /projects`, `POST /projects/{name}`, `POST /projects/{name}/remove`, and gets 303-to-login or 403, with the store unchanged.
  - **Review Focus 4:** `log_page_escapes_html`, with a script printing `<script>alert(1)</script>`. The page body contains `&lt;script&gt;`.
  - `web_disabled_without_hash`.
- [ ] **Step 2: Run `cargo test --test web`**. Expected: FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run `cargo test --test web`**. Expected: PASS.
- [ ] **Step 5: Commit** `feat: minimal admin web page`.

### Task 8: `check` command

**Files:**
- Create: `src/check.rs`
- Modify: `src/main.rs`

**Interfaces:**
- Produces `pub async fn run_check(cfg: &ServiceConfig) -> CheckReport`, where `CheckReport { lines: Vec<(String, Result<String, String>)> }`, plus `ok() -> bool`. It prints `✔`/`✘` per line and the process exits 1 if anything failed.
- Checks, run in order:
  1. config loaded;
  2. token readable;
  3. admin password set (a warning only);
  4. `projects.json` valid.
  5. Then for each project: folder exists inside the root; update script found; `git -C dir fetch --dry-run` succeeds (30 s timeout); `docker info` succeeds (once, not per project).

- [ ] **Step 1: Write failing tests**: `check_reports_missing_script`, `check_reports_folder_gone`, and `check_ok_for_valid_project`. On machines without docker the `docker info` line is a failure, so assert only on the per-project lines. Use a git repo cloned from a local bare repo so `fetch --dry-run` works offline.
- [ ] **Step 2: Run `cargo test check`**. Expected: FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run `cargo test check`**. Expected: PASS.
- [ ] **Step 5: Commit** `feat: check command`.

### Task 9: Delivery and docs

**Files:**
- Create: `packaging/geekom-updater.service`, `install.sh`, `.github/workflows/release.yml`, `README.md`
- Modify: `config.example.toml` (final comments)

**Content decisions:**
- **Unit file:**
  - `[Unit]` with `After=network-online.target tailscaled.service` and `Wants=network-online.target`. `tailscaled` is a system unit, so for a user unit `After=` is best-effort; the bind retry covers it.
  - `ExecStart=%h/.local/bin/geekom-updater serve`, with `Restart=on-failure` and `RestartSec=10`.
  - `WantedBy=default.target`.
- **`install.sh [--version vX.Y.Z]`** (bash, `set -euo pipefail`, refuses to run as root):
  - Download `geekom-updater-x86_64-unknown-linux-musl.tar.gz` plus its `.sha256` from `https://github.com/Gekkotron/AutoUpdateProjects/releases/latest/download/…` (or the tag given), verify the checksum, and install it to `~/.local/bin`.
  - On first install only: create `~/.config/geekom-updater/config.toml` from the example (prompting for `listen` and `projects_root`), write the token with `openssl rand -hex 32` and `chmod 600`, and run `geekom-updater set-password`.
  - Install the unit to `~/.config/systemd/user/`, run `systemctl --user daemon-reload` and `enable --now` (or `restart` on an upgrade), run `loginctl enable-linger "$USER"`, then run `geekom-updater check`.
  - Finally print the `claude mcp add` command with `<token>` left as a placeholder, plus where the token file is.
- **`release.yml`:** triggered on tag `v*`. On `ubuntu-latest`:
  - `sudo apt-get install -y musl-tools`, `rustup target add x86_64-unknown-linux-musl`, `cargo build --release --target x86_64-unknown-linux-musl`.
  - Tar the binary, `sha256sum`, and run `gh release create "$GITHUB_REF_NAME" --generate-notes` with both files. Use `permissions: contents: write`.
- **README:**
  - What the tool is, and its security model (two credentials, the token can't mutate, root containment, script names fixed).
  - Install and upgrade; adding a project on the page; the `check` command; the REST reference.
  - The MCP setup: `claude mcp add --scope user --transport http geekom http://<tailscale-host>:7878/mcp --header "Authorization: Bearer <token>"`.
  - **Claude's post-merge routine** (spec §"Claude's post-merge routine"), verbatim as numbered steps.

- [ ] **Step 1: Run `bash -n install.sh` and `shellcheck install.sh`** (if installed). Expected: no output.
- [ ] **Step 2: Cross-build check on the Mac**: `rustup target add x86_64-unknown-linux-musl`, `cargo install cargo-zigbuild` and `cargo zigbuild --release --target x86_64-unknown-linux-musl`. Expected: build succeeds and `file` reports "ELF 64-bit … statically linked". This only proves the musl build is clean; CI produces the shipped binary. If any of this needs installing and permission is declined, skip it and rely on CI.
- [ ] **Step 3: Run the CI `private-info` grep locally.** Expected: no matches.
- [ ] **Step 4: Commit** `feat: systemd unit, installer, release workflow and README`.

### Task 10: End-to-end check with a real Claude Code client (on the Mac, no Docker)

- [ ] **Step 1:** In the scratchpad, create a fake projects root with a `demo` git repo whose `update.sh` is `echo updating; git log -1 --oneline`. Add a config with `listen = "127.0.0.1:7878"`, a token file, and a password set via `set-password` piped from a test value.
- [ ] **Step 2:** `cargo run -- serve --config <scratch config>` (in the background). Then add the project through the web page using `curl` with a cookie jar and an `Origin` header, and check that `GET /api/projects` lists `demo`.
- [ ] **Step 3:** `claude mcp add --scope local --transport http geekom-test http://127.0.0.1:7878/mcp --header "Authorization: Bearer <token>"`, then `claude mcp list` should show `geekom-test` as connected. Expected: ✔ connected.
- [ ] **Step 4:** In a non-interactive session, run `claude -p "Using the geekom-test MCP tools, update the demo project and report the job state"` with `--allowedTools 'mcp__geekom-test__*'`. Expected: the reply reports `succeeded`.
- [ ] **Step 5:** Clean up with `claude mcp remove --scope local geekom-test` and stop the server.
- [ ] **Step 6:** Run `cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test`. Expected: all green. No commit unless fixes were needed.
