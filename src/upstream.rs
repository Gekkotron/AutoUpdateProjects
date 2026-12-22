//! How far each project's checkout is behind its upstream branch, refreshed in
//! the background and cached for the web page, REST and MCP.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::Serialize;
use time::OffsetDateTime;
use tokio::sync::Notify;

use crate::autoupdate::{self, SettingsStore};
use crate::check::run_output;
use crate::config::ServiceConfig;
use crate::jobs::JobRunner;
use crate::projects::{Project, ProjectStore};

const FETCH_INTERVAL: Duration = Duration::from_secs(15 * 60);
const TICK: Duration = Duration::from_secs(30);
const FETCH_TIMEOUT: Duration = Duration::from_secs(60);
const LOCAL_TIMEOUT: Duration = Duration::from_secs(10);

/// Result of the last probe. Either `behind` and `ahead` or `error` is `Some`.
#[derive(Clone, Serialize, Debug)]
pub struct Upstream {
    /// Commits in the upstream branch that the checkout does not have.
    pub behind: Option<u32>,
    /// Commits in the checkout that the upstream branch does not have (local,
    /// unpushed work).
    pub ahead: Option<u32>,
    pub upstream_head: Option<String>,
    pub error: Option<String>,
    #[serde(with = "time::serde::rfc3339")]
    pub checked_at: OffsetDateTime,
    /// Last successful `git fetch`.
    #[serde(with = "time::serde::rfc3339::option")]
    pub fetched_at: Option<OffsetDateTime>,
}

/// Probe results by project name, plus the "check now" signal.
#[derive(Default)]
pub struct UpstreamCache {
    entries: Mutex<HashMap<String, Upstream>>,
    force: AtomicBool,
    notify: Notify,
}

impl UpstreamCache {
    pub fn get(&self, name: &str) -> Option<Upstream> {
        self.entries.lock().unwrap().get(name).cloned()
    }

    /// Asks the refresher to fetch every project now.
    pub fn request_refresh(&self) {
        self.force.store(true, Ordering::SeqCst);
        self.notify.notify_one();
    }

    fn insert(&self, name: &str, upstream: Upstream) {
        self.entries
            .lock()
            .unwrap()
            .insert(name.to_string(), upstream);
    }

    fn retain(&self, names: &HashSet<&str>) {
        self.entries
            .lock()
            .unwrap()
            .retain(|name, _| names.contains(name.as_str()));
    }
}

/// The checkout's canonical path, if it is inside the projects root (the same
/// containment rule as jobs and `check`).
fn contained(cfg: &ServiceConfig, dir: &Path) -> Result<PathBuf, String> {
    let dir = dir
        .canonicalize()
        .map_err(|_| "project folder missing".to_string())?;
    if dir == cfg.projects_root || !dir.starts_with(&cfg.projects_root) {
        return Err("folder outside projects root".into());
    }
    Ok(dir)
}

async fn git(
    cfg: &ServiceConfig,
    dir: &Path,
    args: &[&str],
    limit: Duration,
) -> Result<String, String> {
    let dir = dir.to_string_lossy();
    let argv: Vec<&str> = ["-C", &dir]
        .into_iter()
        .chain(args.iter().copied())
        .collect();
    run_output(cfg, "git", &argv, limit).await
}

/// How the checkout compares with its upstream branch.
struct Measure {
    upstream_head: String,
    behind: u32,
    ahead: u32,
}

/// Compares the checkout at `dir` with its upstream branch, without fetching.
async fn measure(cfg: &ServiceConfig, dir: &Path) -> Result<Measure, String> {
    let upstream_head = git(cfg, dir, &["rev-parse", "@{u}"], LOCAL_TIMEOUT)
        .await
        .map_err(|_| "no upstream branch".to_string())?;
    // "<ahead>\t<behind>": commits only in HEAD, then only in @{u}.
    let counts = git(
        cfg,
        dir,
        &["rev-list", "--left-right", "--count", "HEAD...@{u}"],
        LOCAL_TIMEOUT,
    )
    .await
    .map_err(|e| format!("cannot count commits: {e}"))?;
    let bad = || format!("cannot count commits: unexpected output {counts:?}");
    let (ahead, behind) = counts.split_once('\t').ok_or_else(bad)?;
    Ok(Measure {
        upstream_head,
        ahead: ahead.trim().parse().map_err(|_| bad())?,
        behind: behind.trim().parse().map_err(|_| bad())?,
    })
}

/// Probes one checkout. `fetched_at` is set only if this call fetched
/// successfully; the caller keeps the previous value otherwise.
async fn probe(cfg: &ServiceConfig, dir: &Path, fetch: bool) -> Upstream {
    // Taken before probing, so a job that finishes meanwhile is newer.
    let checked_at = OffsetDateTime::now_utc();
    let mut fetched_at = None;
    let result = async {
        let dir = contained(cfg, dir)?;
        if fetch {
            git(cfg, &dir, &["fetch", "--quiet"], FETCH_TIMEOUT)
                .await
                .map_err(|e| format!("fetch failed: {e}"))?;
            fetched_at = Some(OffsetDateTime::now_utc());
        }
        measure(cfg, &dir).await
    }
    .await;
    let (upstream_head, behind, ahead, error) = match result {
        Ok(m) => (Some(m.upstream_head), Some(m.behind), Some(m.ahead), None),
        Err(e) => (None, None, None, Some(e)),
    };
    Upstream {
        behind,
        ahead,
        upstream_head,
        error,
        checked_at,
        fetched_at,
    }
}

/// `Some(fetch)` if `project` should be probed in this pass.
fn plan(
    entry: Option<&Upstream>,
    force: bool,
    runner: &JobRunner,
    project: &Project,
) -> Option<bool> {
    let Some(entry) = entry else {
        return Some(true);
    };
    let now = OffsetDateTime::now_utc();
    let stale = entry
        .fetched_at
        .is_none_or(|t| now - t >= FETCH_INTERVAL)
        // A failed check waits a full interval too, so a broken remote is not
        // fetched every tick; "Check now" still forces a retry.
        && (entry.error.is_none() || now - entry.checked_at >= FETCH_INTERVAL);
    if force || stale {
        return Some(true);
    }
    let updated = runner
        .last_for(&project.name)
        .and_then(|j| j.finished_at)
        .is_some_and(|t| t > entry.checked_at);
    updated.then_some(false)
}

async fn refresh_pass(
    store: &ProjectStore,
    runner: &JobRunner,
    cfg: &ServiceConfig,
    cache: &UpstreamCache,
) {
    let force = cache.force.swap(false, Ordering::SeqCst);
    for project in store.list() {
        // Do not run git in a folder an update script is working in.
        if runner.is_busy(&project.name) {
            continue;
        }
        let entry = cache.get(&project.name);
        let Some(fetch) = plan(entry.as_ref(), force, runner, &project) else {
            continue;
        };
        let mut upstream = probe(cfg, &project.dir, fetch).await;
        upstream.fetched_at = upstream
            .fetched_at
            .or_else(|| entry.and_then(|e| e.fetched_at));
        cache.insert(&project.name, upstream);
    }
    let projects = store.list();
    cache.retain(&projects.iter().map(|p| p.name.as_str()).collect());
}

/// Probes the projects one at a time and queues due auto-updates, forever. Must be called inside a tokio
/// runtime.
pub fn spawn_refresher(
    store: Arc<ProjectStore>,
    runner: JobRunner,
    cfg: Arc<ServiceConfig>,
    cache: Arc<UpstreamCache>,
    settings: Arc<SettingsStore>,
) {
    tokio::spawn(async move {
        let mut memory = HashMap::new();
        loop {
            refresh_pass(&store, &runner, &cfg, &cache).await;
            autoupdate::run_pass(&store, &runner, &cache, &settings, &mut memory);
            tokio::select! {
                () = tokio::time::sleep(TICK) => {}
                () = cache.notify.notified() => {}
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;
    use std::process::Command;

    fn find_git() -> PathBuf {
        std::env::var("PATH")
            .unwrap()
            .split(':')
            .map(|d| Path::new(d).join("git"))
            .find(|p| p.is_file())
            .expect("git on PATH")
    }

    fn git(dir: &Path, args: &[&str]) {
        let out = Command::new(find_git())
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.name=t", "-c", "user.email=t@t"])
            .args(["-c", "commit.gpgsign=false"])
            .args(["-c", "core.hooksPath=/dev/null"])
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {out:?}");
    }

    fn commit_and_push(dir: &Path, message: &str) {
        git(dir, &["commit", "-q", "--allow-empty", "-m", message]);
        git(dir, &["push", "-q", "origin", "HEAD"]);
    }

    /// Temp `base`, its projects root, and a config whose PATH only holds `git`.
    fn env() -> (tempfile::TempDir, PathBuf, PathBuf, ServiceConfig) {
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path().canonicalize().unwrap();
        let bin = base.join("bin");
        let root = base.join("root");
        for d in [&bin, &root] {
            std::fs::create_dir(d).unwrap();
        }
        symlink(find_git(), bin.join("git")).unwrap();
        let cfg = ServiceConfig {
            listen: "127.0.0.1:7878".parse().unwrap(),
            projects_root: root.clone(),
            token_file: base.join("token"),
            admin_password_hash: None,
            state_dir: base.join("state"),
            keep_jobs: 20,
            path: bin.display().to_string(),
        };
        (tmp, base, root, cfg)
    }

    #[tokio::test]
    async fn counts_commits_behind_upstream() {
        let (_tmp, base, root, cfg) = env();
        git(&base, &["init", "--bare", "-q", "app.git"]);
        git(&base, &["clone", "-q", "app.git", "other"]);
        let other = base.join("other");
        commit_and_push(&other, "c1");
        git(&root, &["clone", "-q", "../app.git", "app"]);
        let dir = root.join("app");
        git(&dir, &["config", "core.hooksPath", "/dev/null"]);
        commit_and_push(&other, "c2");
        commit_and_push(&other, "c3");

        let u = probe(&cfg, &dir, true).await;
        assert_eq!(u.behind, Some(2), "{u:?}");
        assert!(u.upstream_head.is_some() && u.error.is_none());
        assert!(u.fetched_at.is_some());

        git(&dir, &["pull", "-q", "--ff-only"]);
        let u = probe(&cfg, &dir, false).await;
        assert_eq!(u.behind, Some(0), "{u:?}");
        assert_eq!(u.ahead, Some(0), "{u:?}");
        assert!(u.fetched_at.is_none());
    }

    #[tokio::test]
    async fn counts_local_commits_ahead_and_divergence() {
        let (_tmp, base, root, cfg) = env();
        git(&base, &["init", "--bare", "-q", "app.git"]);
        git(&base, &["clone", "-q", "app.git", "other"]);
        let other = base.join("other");
        commit_and_push(&other, "c1");
        git(&root, &["clone", "-q", "../app.git", "app"]);
        let dir = root.join("app");
        git(&dir, &["commit", "-q", "--allow-empty", "-m", "local"]);

        let u = probe(&cfg, &dir, true).await;
        assert_eq!((u.behind, u.ahead), (Some(0), Some(1)), "{u:?}");

        commit_and_push(&other, "c2");
        let u = probe(&cfg, &dir, true).await;
        assert_eq!((u.behind, u.ahead), (Some(1), Some(1)), "{u:?}");
    }

    #[tokio::test]
    async fn reports_missing_upstream() {
        let (_tmp, _base, root, cfg) = env();
        git(&root, &["init", "-q", "solo"]);
        let dir = root.join("solo");
        git(&dir, &["commit", "-q", "--allow-empty", "-m", "c1"]);
        let u = probe(&cfg, &dir, true).await;
        assert_eq!((u.behind, u.ahead), (None, None));
        assert!(u.error.as_deref().unwrap().contains("no upstream"), "{u:?}");
        assert!(u.fetched_at.is_some());
    }
}
