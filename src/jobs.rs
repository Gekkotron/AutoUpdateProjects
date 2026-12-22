//! Serialized update job runner.
//!
//! One worker task consumes a queue of job ids, so at most one update script
//! runs at a time across all projects. Scripts write straight to a log file
//! (no pipes held by the runner) and run in their own process group.

use crate::config::ServiceConfig;
use crate::projects::{Project, ProjectError, ProjectStore, detect_update_script};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use time::OffsetDateTime;
use tokio::sync::mpsc;

const HEALTH_WINDOW: Duration = Duration::from_secs(120);
const HEALTH_POLL: Duration = Duration::from_secs(3);
const HEALTH_REQUEST_TIMEOUT: Duration = Duration::from_secs(5);
const KILL_GRACE: Duration = Duration::from_secs(10);
const LOG_TAIL_MAX_BYTES: u64 = 1024 * 1024;

#[derive(Clone, Copy, Serialize, Deserialize, PartialEq, Debug)]
#[serde(rename_all = "snake_case")]
pub enum JobState {
    Queued,
    Running,
    Succeeded,
    Failed,
    TimedOut,
}

#[derive(Clone, Serialize, Deserialize, Debug)]
pub struct Job {
    /// `"{project}-{unix_millis}"`.
    pub id: String,
    pub project: String,
    pub state: JobState,
    pub queued_at: OffsetDateTime,
    pub started_at: Option<OffsetDateTime>,
    pub finished_at: Option<OffsetDateTime>,
    pub exit_code: Option<i32>,
    pub head_before: Option<String>,
    pub head_after: Option<String>,
    pub script: Option<String>,
    /// `"ok"` or the error text of the last health probe.
    pub health: Option<String>,
    pub error: Option<String>,
}

#[derive(Default)]
struct State {
    jobs: HashMap<String, Job>,
    last_millis: i64,
}

struct Inner {
    store: Arc<ProjectStore>,
    cfg: Arc<ServiceConfig>,
    tx: mpsc::UnboundedSender<String>,
    state: Mutex<State>,
    timeout_override: Option<Duration>,
    health_window: Duration,
    kill_grace: Duration,
}

#[derive(Clone)]
pub struct JobRunner {
    inner: Arc<Inner>,
}

/// Current `HEAD` of the git repository at `dir`, or `None` on any failure.
pub fn git_head(dir: &Path) -> Option<String> {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["rev-parse", "HEAD"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (!s.is_empty()).then_some(s)
}

fn jobs_dir(cfg: &ServiceConfig) -> PathBuf {
    cfg.state_dir.join("jobs")
}

fn is_active(s: JobState) -> bool {
    matches!(s, JobState::Queued | JobState::Running)
}

impl Inner {
    fn json_path(&self, id: &str) -> PathBuf {
        jobs_dir(&self.cfg).join(format!("{id}.json"))
    }

    fn log_path(&self, id: &str) -> PathBuf {
        jobs_dir(&self.cfg).join(format!("{id}.log"))
    }

    /// Writes the job json atomically (tmp file + rename). Best effort: a disk
    /// error must not take the worker down.
    fn persist(&self, job: &Job) {
        let path = self.json_path(&job.id);
        let tmp = path.with_extension("json.tmp");
        if let Ok(bytes) = serde_json::to_vec_pretty(job)
            && std::fs::write(&tmp, bytes).is_ok()
        {
            let _ = std::fs::rename(&tmp, &path);
        }
    }

    /// Applies `f` to the job, persists it and returns the updated copy.
    fn update(&self, id: &str, f: impl FnOnce(&mut Job)) -> Option<Job> {
        let mut st = self.state.lock().unwrap();
        let job = st.jobs.get_mut(id)?;
        f(job);
        let job = job.clone();
        self.persist(&job);
        Some(job)
    }

    fn finish(&self, id: &str, state: JobState, f: impl FnOnce(&mut Job)) {
        self.update(id, |j| {
            j.state = state;
            j.finished_at = Some(OffsetDateTime::now_utc());
            f(j);
        });
    }

    fn fail(&self, id: &str, msg: &str) {
        self.finish(id, JobState::Failed, |j| j.error = Some(msg.to_string()));
    }

    /// Keeps the newest `keep_jobs` finished jobs of a project.
    fn prune(&self, project: &str) {
        let mut st = self.state.lock().unwrap();
        let mut all: Vec<(OffsetDateTime, String, bool)> = st
            .jobs
            .values()
            .filter(|j| j.project == project)
            .map(|j| (j.queued_at, j.id.clone(), is_active(j.state)))
            .collect();
        all.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
        for (_, id, active) in all.into_iter().skip(self.cfg.keep_jobs) {
            if active {
                continue;
            }
            st.jobs.remove(&id);
            let _ = std::fs::remove_file(self.json_path(&id));
            let _ = std::fs::remove_file(self.log_path(&id));
        }
    }
}

impl JobRunner {
    /// Loads history, marks leftover queued/running jobs as interrupted and
    /// spawns the worker. Must be called inside a tokio runtime.
    pub fn start(store: Arc<ProjectStore>, cfg: Arc<ServiceConfig>) -> anyhow::Result<Self> {
        Self::start_inner(store, cfg, None, HEALTH_WINDOW, KILL_GRACE)
    }

    fn start_inner(
        store: Arc<ProjectStore>,
        cfg: Arc<ServiceConfig>,
        timeout_override: Option<Duration>,
        health_window: Duration,
        kill_grace: Duration,
    ) -> anyhow::Result<Self> {
        let dir = jobs_dir(&cfg);
        std::fs::create_dir_all(&dir)?;
        let (tx, rx) = mpsc::unbounded_channel();
        let inner = Arc::new(Inner {
            store,
            cfg,
            tx,
            state: Mutex::new(State::default()),
            timeout_override,
            health_window,
            kill_grace,
        });

        for entry in std::fs::read_dir(&dir)? {
            let path = entry?.path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            let Ok(bytes) = std::fs::read(&path) else {
                continue;
            };
            let Ok(mut job) = serde_json::from_slice::<Job>(&bytes) else {
                eprintln!("skipping unreadable job file {}", path.display());
                continue;
            };
            if is_active(job.state) {
                job.state = JobState::Failed;
                job.error = Some("interrupted".into());
                job.finished_at = Some(OffsetDateTime::now_utc());
                inner.persist(&job);
            }
            inner.state.lock().unwrap().jobs.insert(job.id.clone(), job);
        }

        tokio::spawn(worker(inner.clone(), rx));
        Ok(Self { inner })
    }

    /// Queues an update for `project`. If one is already queued or running
    /// for it, that job is returned instead.
    pub fn enqueue(&self, project: &str) -> Result<Job, ProjectError> {
        if self.inner.store.get(project).is_none() {
            return Err(ProjectError::NotFound);
        }
        let mut st = self.inner.state.lock().unwrap();
        if let Some(j) = st
            .jobs
            .values()
            .find(|j| j.project == project && is_active(j.state))
        {
            return Ok(j.clone());
        }
        let now = OffsetDateTime::now_utc();
        let mut millis = (now.unix_timestamp_nanos() / 1_000_000) as i64;
        if millis <= st.last_millis {
            millis = st.last_millis + 1;
        }
        st.last_millis = millis;
        let job = Job {
            id: format!("{project}-{millis}"),
            project: project.to_string(),
            state: JobState::Queued,
            queued_at: now,
            started_at: None,
            finished_at: None,
            exit_code: None,
            head_before: None,
            head_after: None,
            script: None,
            health: None,
            error: None,
        };
        st.jobs.insert(job.id.clone(), job.clone());
        self.inner.persist(&job);
        let _ = self.inner.tx.send(job.id.clone());
        Ok(job)
    }

    /// Whether an update of `project` is queued or running.
    pub fn is_busy(&self, project: &str) -> bool {
        let st = self.inner.state.lock().unwrap();
        st.jobs
            .values()
            .any(|j| j.project == project && is_active(j.state))
    }

    pub fn get(&self, id: &str) -> Option<Job> {
        self.inner.state.lock().unwrap().jobs.get(id).cloned()
    }

    pub fn last_for(&self, project: &str) -> Option<Job> {
        self.history(project).into_iter().next()
    }

    /// Newest first, at most `keep_jobs`.
    pub fn history(&self, project: &str) -> Vec<Job> {
        let st = self.inner.state.lock().unwrap();
        let mut v: Vec<Job> = st
            .jobs
            .values()
            .filter(|j| j.project == project)
            .cloned()
            .collect();
        v.sort_by(|a, b| b.queued_at.cmp(&a.queued_at).then_with(|| b.id.cmp(&a.id)));
        v.truncate(self.inner.cfg.keep_jobs);
        v
    }

    /// Last `lines` lines of the job log, lossy UTF-8. `None` if the job (or
    /// its log) does not exist. Only ids known to the runner are looked up.
    pub fn log_tail(&self, id: &str, lines: usize) -> Option<String> {
        let id = self.inner.state.lock().unwrap().jobs.get(id)?.id.clone();
        let mut f = std::fs::File::open(self.inner.log_path(&id)).ok()?;
        let len = f.metadata().ok()?.len();
        let start = len.saturating_sub(LOG_TAIL_MAX_BYTES);
        f.seek(SeekFrom::Start(start)).ok()?;
        let mut buf = Vec::new();
        f.take(LOG_TAIL_MAX_BYTES).read_to_end(&mut buf).ok()?;
        let text = String::from_utf8_lossy(&buf);
        let all: Vec<&str> = text.lines().collect();
        let from = all.len().saturating_sub(lines);
        Some(all[from..].join("\n"))
    }
}

async fn worker(inner: Arc<Inner>, mut rx: mpsc::UnboundedReceiver<String>) {
    while let Some(id) = rx.recv().await {
        let project = inner
            .state
            .lock()
            .unwrap()
            .jobs
            .get(&id)
            .map(|j| j.project.clone());
        run_job(&inner, &id).await;
        if let Some(p) = project {
            inner.prune(&p);
        }
    }
}

fn canonical_project_dir(inner: &Inner, project: &Project) -> Result<PathBuf, &'static str> {
    let dir = project
        .dir
        .canonicalize()
        .map_err(|_| "project folder missing")?;
    if dir == inner.cfg.projects_root || !dir.starts_with(&inner.cfg.projects_root) {
        return Err("folder outside projects root");
    }
    Ok(dir)
}

async fn run_job(inner: &Arc<Inner>, id: &str) {
    let Some(job) = inner.get_job(id) else { return };
    // Re-read the project now so edits and removals since enqueue apply.
    let Some(project) = inner.store.get(&job.project) else {
        inner.fail(id, "project removed");
        return;
    };
    inner.update(id, |j| {
        j.state = JobState::Running;
        j.started_at = Some(OffsetDateTime::now_utc());
    });

    let dir = match canonical_project_dir(inner, &project) {
        Ok(d) => d,
        Err(e) => return inner.fail(id, e),
    };
    let Some(rel) = detect_update_script(&dir) else {
        return inner.fail(id, "no executable update script in project folder");
    };
    let script = match dir.join(&rel).canonicalize() {
        Ok(s) if s.starts_with(&dir) => s,
        _ => return inner.fail(id, "update script outside project folder"),
    };
    let rel_s = rel.to_string_lossy().into_owned();
    inner.update(id, |j| j.script = Some(rel_s.clone()));

    let head_before = {
        let d = dir.clone();
        tokio::task::spawn_blocking(move || git_head(&d))
            .await
            .ok()
            .flatten()
    };
    inner.update(id, |j| j.head_before = head_before.clone());

    let log = match std::fs::File::create(inner.log_path(id)).and_then(|f| Ok((f.try_clone()?, f)))
    {
        Ok(l) => l,
        Err(e) => return inner.fail(id, &format!("cannot create log file: {e}")),
    };

    let mut cmd = tokio::process::Command::new(&script);
    cmd.current_dir(&dir)
        .env_clear()
        .stdin(Stdio::null())
        .stdout(Stdio::from(log.0))
        .stderr(Stdio::from(log.1))
        .process_group(0)
        .kill_on_drop(false);
    for key in [
        "HOME",
        "USER",
        "XDG_RUNTIME_DIR",
        "DBUS_SESSION_BUS_ADDRESS",
    ] {
        if let Some(v) = std::env::var_os(key) {
            cmd.env(key, v);
        }
    }
    cmd.env("PATH", &inner.cfg.path).env("LANG", "C.UTF-8");
    for (k, v) in &project.env {
        cmd.env(k, v);
    }
    // Set last so a project env entry cannot override it.
    cmd.env("GEEKOM_UPDATER_JOB", "1");
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => return inner.fail(id, &format!("failed to start script: {e}")),
    };
    // Drop our copies of the log fds held by `cmd` before waiting.
    drop(cmd);
    let pgid = child.id().map(|p| nix::unistd::Pid::from_raw(p as i32));

    let limit = inner
        .timeout_override
        .unwrap_or_else(|| Duration::from_secs(u64::from(project.timeout_minutes) * 60));
    let status = match tokio::time::timeout(limit, child.wait()).await {
        Ok(Ok(s)) => s,
        Ok(Err(e)) => {
            kill_group(pgid, &mut child, inner.kill_grace).await;
            return inner.fail(id, &format!("waiting for script failed: {e}"));
        }
        Err(_) => {
            kill_group(pgid, &mut child, inner.kill_grace).await;
            let after = head_after(&dir).await;
            inner.finish(id, JobState::TimedOut, |j| {
                j.head_after = after;
                j.error = Some(format!("timed out after {}s", limit.as_secs()));
            });
            return;
        }
    };

    let after = head_after(&dir).await;
    let code = status.code();
    if !status.success() {
        inner.finish(id, JobState::Failed, |j| {
            j.exit_code = code;
            j.head_after = after;
            j.error = Some(match code {
                Some(c) => format!("script exited with code {c}"),
                None => "script terminated by signal".into(),
            });
        });
        return;
    }

    let health = match &project.health_url {
        Some(url) => Some(check_health(url, inner.health_window).await),
        None => None,
    };
    let unhealthy = matches!(&health, Some(Err(_)));
    let health_text = health.map(|h| match h {
        Ok(()) => "ok".to_string(),
        Err(e) => e,
    });
    let state = if unhealthy {
        JobState::Failed
    } else {
        JobState::Succeeded
    };
    inner.finish(id, state, |j| {
        j.exit_code = code;
        j.head_after = after;
        j.health = health_text;
        if unhealthy {
            j.error = Some("health check failed".into());
        }
    });
}

impl Inner {
    fn get_job(&self, id: &str) -> Option<Job> {
        self.state.lock().unwrap().jobs.get(id).cloned()
    }
}

async fn head_after(dir: &Path) -> Option<String> {
    let d = dir.to_path_buf();
    tokio::task::spawn_blocking(move || git_head(&d))
        .await
        .ok()
        .flatten()
}

/// SIGTERM the group, then give every member up to `grace` (measured from the
/// SIGTERM) to exit on its own, and only then SIGKILL what is left. The grace
/// period covers the whole group, not just the script leader: a `git` or
/// `docker` child needs time to clean up (e.g. remove `.git/index.lock`).
async fn kill_group(
    pgid: Option<nix::unistd::Pid>,
    child: &mut tokio::process::Child,
    grace: Duration,
) {
    use nix::errno::Errno;
    use nix::sys::signal::{Signal, killpg};
    let deadline = tokio::time::Instant::now() + grace;
    if let Some(p) = pgid {
        let _ = killpg(p, Signal::SIGTERM);
    }
    if tokio::time::timeout(grace, child.wait()).await.is_err() {
        let _ = child.start_kill();
        let _ = child.wait().await;
    }
    if let Some(p) = pgid {
        while killpg(p, None) != Err(Errno::ESRCH) && tokio::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let _ = killpg(p, Signal::SIGKILL);
    }
}

/// Polls `url` every few seconds until a 2xx answer or the window ends.
async fn check_health(url: &str, window: Duration) -> Result<(), String> {
    let client = reqwest::Client::builder()
        .timeout(HEALTH_REQUEST_TIMEOUT)
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|e| e.to_string())?;
    let deadline = tokio::time::Instant::now() + window;
    loop {
        let err = match client.get(url).send().await {
            Ok(r) if r.status().is_success() => return Ok(()),
            Ok(r) => format!("HTTP {}", r.status().as_u16()),
            Err(e) => e.to_string(),
        };
        let now = tokio::time::Instant::now();
        if now >= deadline {
            return Err(err);
        }
        tokio::time::sleep(HEALTH_POLL.min(deadline - now)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::projects::ProjectInput;
    use std::collections::BTreeMap;
    use std::os::unix::fs::{PermissionsExt, symlink};

    struct Fx {
        _tmp: tempfile::TempDir,
        root: PathBuf,
        state: PathBuf,
        store: Arc<ProjectStore>,
        cfg: Arc<ServiceConfig>,
    }

    fn fx(keep_jobs: usize) -> Fx {
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path().canonicalize().unwrap();
        let root = base.join("projects");
        let state = base.join("state");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&state).unwrap();
        let store = Arc::new(ProjectStore::open(&root, &state).unwrap());
        let cfg = Arc::new(ServiceConfig {
            listen: "127.0.0.1:0".parse().unwrap(),
            projects_root: root.clone(),
            token_file: base.join("token"),
            admin_password_hash: None,
            state_dir: state.clone(),
            keep_jobs,
            path: std::env::var("PATH").unwrap(),
        });
        Fx {
            _tmp: tmp,
            root,
            state,
            store,
            cfg,
        }
    }

    fn write_script(path: &Path, body: &str) {
        std::fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn git(dir: &Path, args: &[&str]) {
        let st = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.name=t", "-c", "user.email=t@t"])
            .args(args)
            .output()
            .unwrap();
        assert!(st.status.success(), "git {args:?} failed");
    }

    fn add(
        f: &Fx,
        name: &str,
        script: &str,
        health: Option<String>,
        env: &[(&str, &str)],
    ) -> PathBuf {
        let dir = f.root.join(name);
        std::fs::create_dir_all(&dir).unwrap();
        write_script(&dir.join("update.sh"), script);
        f.store
            .add(ProjectInput {
                name: Some(name.to_string()),
                repo: format!("o/{name}"),
                folder: name.to_string(),
                timeout_minutes: None,
                health_url: health,
                env: env
                    .iter()
                    .map(|(k, v)| (k.to_string(), v.to_string()))
                    .collect::<BTreeMap<_, _>>(),
                auto_update: None,
            })
            .unwrap();
        dir
    }

    fn runner(f: &Fx, timeout: Option<Duration>, window: Duration) -> JobRunner {
        JobRunner::start_inner(f.store.clone(), f.cfg.clone(), timeout, window, KILL_GRACE).unwrap()
    }

    async fn wait_done(r: &JobRunner, id: &str) -> Job {
        for _ in 0..200 {
            let j = r.get(id).unwrap();
            if !matches!(j.state, JobState::Queued | JobState::Running) {
                return j;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("job {id} did not finish");
    }

    const WIN: Duration = Duration::from_secs(2);

    #[tokio::test]
    async fn success_records_exit_and_heads() {
        let f = fx(20);
        let dir = add(
            &f,
            "a",
            "echo hello-from-script\necho x >> f.txt\ngit add f.txt\ngit -c user.name=t -c user.email=t@t commit -q -m c2",
            None,
            &[],
        );
        git(&dir, &["init", "-q"]);
        std::fs::write(dir.join("f.txt"), "0\n").unwrap();
        git(&dir, &["add", "."]);
        git(&dir, &["commit", "-q", "-m", "c1"]);
        let r = runner(&f, None, WIN);
        let j = r.enqueue("a").unwrap();
        let j = wait_done(&r, &j.id).await;
        assert_eq!(j.state, JobState::Succeeded, "{j:?}");
        assert_eq!(j.exit_code, Some(0));
        assert!(j.head_before.is_some() && j.head_after.is_some());
        assert_ne!(j.head_before, j.head_after);
        assert_eq!(j.script.as_deref(), Some("update.sh"));
        assert!(
            r.log_tail(&j.id, 100)
                .unwrap()
                .contains("hello-from-script")
        );
    }

    #[tokio::test]
    async fn failure_is_failed() {
        let f = fx(20);
        add(&f, "a", "exit 3", None, &[]);
        let r = runner(&f, None, WIN);
        let j = r.enqueue("a").unwrap();
        let j = wait_done(&r, &j.id).await;
        assert_eq!(j.state, JobState::Failed);
        assert_eq!(j.exit_code, Some(3));
        assert_eq!(j.head_before, None);
    }

    #[tokio::test]
    async fn timeout_kills_process_group() {
        let f = fx(20);
        let dir = add(&f, "a", "sleep 30 &\necho $! > child.pid\nwait", None, &[]);
        let r = runner(&f, Some(Duration::from_secs(3)), WIN);
        let start = std::time::Instant::now();
        let j = r.enqueue("a").unwrap();
        let j = wait_done(&r, &j.id).await;
        assert_eq!(j.state, JobState::TimedOut, "{j:?}");
        // Generous limit: script start-up can be slow under parallel test load,
        // so the timeout is 3 s rather than 1 s to make sure the script ran.
        assert!(start.elapsed() < Duration::from_secs(8));
        let mut pid_text = None;
        for _ in 0..100 {
            if let Ok(t) = std::fs::read_to_string(dir.join("child.pid"))
                && t.ends_with('\n')
            {
                pid_text = Some(t);
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let pid: i32 = pid_text
            .expect("script never wrote child.pid within 5 s")
            .trim()
            .parse()
            .expect("child.pid is not a number");
        let mut gone = false;
        for _ in 0..40 {
            if nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid), None)
                == Err(nix::errno::Errno::ESRCH)
            {
                gone = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(gone, "grandchild still alive");
    }

    #[tokio::test]
    async fn sigterm_grace_before_sigkill() {
        let f = fx(20);
        let dir = add(
            &f,
            "a",
            "sh -c 'trap \"sleep 1; echo graceful > done.txt; exit 0\" TERM; while :; do sleep 0.1; done' &\nwait",
            None,
            &[],
        );
        let r = JobRunner::start_inner(
            f.store.clone(),
            f.cfg.clone(),
            Some(Duration::from_secs(3)),
            WIN,
            Duration::from_secs(8),
        )
        .unwrap();
        let j = r.enqueue("a").unwrap();
        let j = wait_done(&r, &j.id).await;
        assert_eq!(j.state, JobState::TimedOut, "{j:?}");
        assert_eq!(
            std::fs::read_to_string(dir.join("done.txt"))
                .ok()
                .as_deref(),
            Some("graceful\n"),
            "grandchild was killed before finishing its SIGTERM handler"
        );
    }

    #[tokio::test]
    async fn serialized_globally() {
        let f = fx(20);
        let log = f.state.join("order.txt");
        let body = format!("echo start >> {0}\nsleep 1\necho end >> {0}", log.display());
        add(&f, "a", &body, None, &[]);
        add(&f, "b", &body, None, &[]);
        let r = runner(&f, None, WIN);
        let ja = r.enqueue("a").unwrap();
        let jb = r.enqueue("b").unwrap();
        wait_done(&r, &ja.id).await;
        wait_done(&r, &jb.id).await;
        let text = std::fs::read_to_string(&log).unwrap();
        assert_eq!(text, "start\nend\nstart\nend\n");
    }

    #[tokio::test]
    async fn dedupe_returns_existing_job() {
        let f = fx(20);
        add(&f, "a", "sleep 1", None, &[]);
        let r = runner(&f, None, WIN);
        let j1 = r.enqueue("a").unwrap();
        let j2 = r.enqueue("a").unwrap();
        assert_eq!(j1.id, j2.id);
        assert!(matches!(r.enqueue("nope"), Err(ProjectError::NotFound)));
        wait_done(&r, &j1.id).await;
    }

    #[tokio::test]
    async fn health_failure_marks_failed() {
        let f = fx(20);
        let port = {
            let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            l.local_addr().unwrap().port()
        };
        add(
            &f,
            "a",
            "exit 0",
            Some(format!("http://127.0.0.1:{port}/")),
            &[],
        );
        let r = runner(&f, None, Duration::from_secs(1));
        let j = r.enqueue("a").unwrap();
        let j = wait_done(&r, &j.id).await;
        assert_eq!(j.state, JobState::Failed, "{j:?}");
        assert!(j.health.is_some() && j.health.as_deref() != Some("ok"));
    }

    #[tokio::test]
    async fn health_ok() {
        let f = fx(20);
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = l.local_addr().unwrap().port();
        tokio::spawn(async move {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            loop {
                let Ok((mut s, _)) = l.accept().await else {
                    break;
                };
                let mut buf = [0u8; 1024];
                let _ = s.read(&mut buf).await;
                let _ = s
                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                    .await;
            }
        });
        add(
            &f,
            "a",
            "exit 0",
            Some(format!("http://127.0.0.1:{port}/")),
            &[],
        );
        let r = runner(&f, None, WIN);
        let j = r.enqueue("a").unwrap();
        let j = wait_done(&r, &j.id).await;
        assert_eq!(j.state, JobState::Succeeded, "{j:?}");
        assert_eq!(j.health.as_deref(), Some("ok"));
    }

    #[tokio::test]
    async fn restart_marks_running_interrupted() {
        let f = fx(20);
        add(&f, "a", "exit 0", None, &[]);
        let jobs = f.state.join("jobs");
        std::fs::create_dir_all(&jobs).unwrap();
        for (id, st) in [("a-1", JobState::Running), ("a-2", JobState::Queued)] {
            let job = Job {
                id: id.into(),
                project: "a".into(),
                state: st,
                queued_at: OffsetDateTime::now_utc(),
                started_at: None,
                finished_at: None,
                exit_code: None,
                head_before: None,
                head_after: None,
                script: None,
                health: None,
                error: None,
            };
            std::fs::write(
                jobs.join(format!("{id}.json")),
                serde_json::to_vec(&job).unwrap(),
            )
            .unwrap();
        }
        let r = runner(&f, None, WIN);
        for id in ["a-1", "a-2"] {
            let j = r.get(id).unwrap();
            assert_eq!(j.state, JobState::Failed);
            assert_eq!(j.error.as_deref(), Some("interrupted"));
        }
        let on_disk: Job =
            serde_json::from_slice(&std::fs::read(jobs.join("a-1.json")).unwrap()).unwrap();
        assert_eq!(on_disk.state, JobState::Failed);
    }

    #[tokio::test]
    async fn prunes_beyond_keep_jobs() {
        let f = fx(2);
        add(&f, "a", "echo hi", None, &[]);
        let r = runner(&f, None, WIN);
        let mut ids = vec![];
        for _ in 0..3 {
            let j = r.enqueue("a").unwrap();
            wait_done(&r, &j.id).await;
            ids.push(j.id);
        }
        // Pruning runs right after the state is persisted; poll briefly.
        let count = |ext: &str| {
            std::fs::read_dir(f.state.join("jobs"))
                .unwrap()
                .filter(|e| {
                    e.as_ref()
                        .unwrap()
                        .path()
                        .extension()
                        .and_then(|s| s.to_str())
                        == Some(ext)
                })
                .count()
        };
        for _ in 0..100 {
            if count("json") == 2 && count("log") == 2 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert_eq!(count("json"), 2);
        assert_eq!(count("log"), 2);
        let h = r.history("a");
        assert_eq!(h.len(), 2);
        assert_eq!(h[0].id, ids[2]);
        assert_eq!(h[1].id, ids[1]);
    }

    #[tokio::test]
    async fn env_and_path_passed() {
        let f = fx(20);
        add(
            &f,
            "a",
            "echo \"foo=$FOO path=$PATH\"",
            None,
            &[("FOO", "bar")],
        );
        let r = runner(&f, None, WIN);
        let j = r.enqueue("a").unwrap();
        let j = wait_done(&r, &j.id).await;
        let log = r.log_tail(&j.id, 10).unwrap();
        assert!(log.contains("foo=bar"), "{log}");
        assert!(log.contains(&format!("path={}", f.cfg.path)), "{log}");
    }

    #[tokio::test]
    async fn runtime_dir_and_bus_passed_through() {
        // SAFETY: only this test touches these two variables.
        unsafe {
            std::env::set_var("XDG_RUNTIME_DIR", "/run/user/test-1234");
            std::env::set_var(
                "DBUS_SESSION_BUS_ADDRESS",
                "unix:path=/run/user/test-1234/bus",
            );
        }
        let f = fx(20);
        add(
            &f,
            "a",
            "echo \"xdg=$XDG_RUNTIME_DIR bus=$DBUS_SESSION_BUS_ADDRESS\"",
            None,
            &[],
        );
        let r = runner(&f, None, WIN);
        let j = r.enqueue("a").unwrap();
        let j = wait_done(&r, &j.id).await;
        let log = r.log_tail(&j.id, 10).unwrap();
        assert!(log.contains("xdg=/run/user/test-1234"), "{log}");
        assert!(
            log.contains("bus=unix:path=/run/user/test-1234/bus"),
            "{log}"
        );
    }

    #[tokio::test]
    async fn job_env_marks_updater_job() {
        let f = fx(20);
        add(
            &f,
            "a",
            "echo \"job=$GEEKOM_UPDATER_JOB\"",
            None,
            &[("GEEKOM_UPDATER_JOB", "0")],
        );
        let r = runner(&f, None, WIN);
        let j = r.enqueue("a").unwrap();
        let j = wait_done(&r, &j.id).await;
        let log = r.log_tail(&j.id, 10).unwrap();
        assert!(log.contains("job=1"), "{log}");
    }

    #[tokio::test]
    async fn background_child_does_not_hang() {
        let f = fx(20);
        add(&f, "a", "sleep 30 &\necho done\nexit 0", None, &[]);
        let r = runner(&f, None, WIN);
        let j = r.enqueue("a").unwrap();
        let j = tokio::time::timeout(Duration::from_secs(5), wait_done(&r, &j.id))
            .await
            .expect("job hung on background child");
        assert_eq!(j.state, JobState::Succeeded);
    }

    #[tokio::test]
    async fn deleted_folder_fails_cleanly() {
        let f = fx(20);
        let dir = add(&f, "a", "exit 0", None, &[]);
        std::fs::remove_dir_all(&dir).unwrap();
        let r = runner(&f, None, WIN);
        let j = r.enqueue("a").unwrap();
        let j = wait_done(&r, &j.id).await;
        assert_eq!(j.state, JobState::Failed);
        assert!(j.error.unwrap().contains("folder"));
    }

    #[tokio::test]
    async fn non_utf8_output_is_lossy() {
        let f = fx(20);
        add(&f, "a", "printf '\\377\\376ok\\r\\n'", None, &[]);
        let r = runner(&f, None, WIN);
        let j = r.enqueue("a").unwrap();
        let j = wait_done(&r, &j.id).await;
        let log = r.log_tail(&j.id, 10).unwrap();
        assert!(log.contains("ok") && log.contains('\u{FFFD}'), "{log:?}");
    }

    #[tokio::test]
    async fn removed_while_queued_fails() {
        let f = fx(20);
        add(&f, "a", "sleep 1", None, &[]);
        add(&f, "b", "exit 0", None, &[]);
        let r = runner(&f, None, WIN);
        let ja = r.enqueue("a").unwrap();
        let jb = r.enqueue("b").unwrap();
        f.store.remove("b").unwrap();
        wait_done(&r, &ja.id).await;
        let jb = wait_done(&r, &jb.id).await;
        assert_eq!(jb.state, JobState::Failed);
        assert_eq!(jb.error.as_deref(), Some("project removed"));
    }

    #[tokio::test]
    async fn symlinked_script_outside_folder_fails() {
        let f = fx(20);
        let other = tempfile::tempdir().unwrap();
        let target = other.path().join("evil.sh");
        write_script(&target, "echo pwned > /dev/null");
        let dir = add(&f, "a", "exit 0", None, &[]);
        std::fs::remove_file(dir.join("update.sh")).unwrap();
        symlink(&target, dir.join("update.sh")).unwrap();
        let r = runner(&f, None, WIN);
        let j = r.enqueue("a").unwrap();
        let j = wait_done(&r, &j.id).await;
        assert_eq!(j.state, JobState::Failed);
        assert_eq!(
            j.error.as_deref(),
            Some("update script outside project folder")
        );
    }

    #[tokio::test]
    async fn symlinked_dir_outside_root_fails() {
        let f = fx(20);
        let other = tempfile::tempdir().unwrap();
        write_script(&other.path().join("update.sh"), "exit 0");
        let link = f.root.join("sneaky");
        symlink(other.path(), &link).unwrap();
        let p = Project {
            name: "sneaky".into(),
            repo: "o/sneaky".into(),
            dir: link,
            timeout_minutes: 1,
            health_url: None,
            env: BTreeMap::new(),
            auto_update: None,
        };
        std::fs::write(
            f.state.join("projects.json"),
            serde_json::to_vec(&vec![p]).unwrap(),
        )
        .unwrap();
        let store = Arc::new(ProjectStore::open(&f.root, &f.state).unwrap());
        let r = JobRunner::start_inner(store, f.cfg.clone(), None, WIN, KILL_GRACE).unwrap();
        let j = r.enqueue("sneaky").unwrap();
        let j = wait_done(&r, &j.id).await;
        assert_eq!(j.state, JobState::Failed);
        assert_eq!(j.error.as_deref(), Some("folder outside projects root"));
    }
}
