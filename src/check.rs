//! `geekom-updater check`: one-shot setup diagnostics (config, token, admin
//! password, projects.json, per-project folder/script/git, docker).
//!
//! Subprocesses (`git`, `docker`) run with a cleared environment: only
//! `PATH = cfg.path`, `HOME`, `LANG=C.UTF-8` and `GIT_TERMINAL_PROMPT=0`.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use tokio::process::Command;
use tokio::time::timeout;

use crate::config::ServiceConfig;
use crate::projects::{Project, ProjectStore, detect_update_script};

const GIT_TIMEOUT: Duration = Duration::from_secs(30);
const DOCKER_TIMEOUT: Duration = Duration::from_secs(15);

/// One entry per check: `(label, Ok(detail) | Err(reason))`. A warning is an
/// `Ok` line whose label starts with `"! "`; it never makes `ok()` false.
#[derive(Debug, Default)]
pub struct CheckReport {
    pub lines: Vec<(String, Result<String, String>)>,
}

impl CheckReport {
    pub fn ok(&self) -> bool {
        self.lines.iter().all(|(_, r)| r.is_ok())
    }
}

impl CheckReport {
    /// Display form: `✔ label[: detail]`, `✘ label: reason`, or `! warning`.
    pub fn render(&self) -> Vec<String> {
        self.lines
            .iter()
            .map(|(label, r)| match r {
                _ if label.starts_with("! ") => label.clone(),
                Ok(d) if d.is_empty() => format!("✔ {label}"),
                Ok(d) => format!("✔ {label}: {d}"),
                Err(e) => format!("✘ {label}: {e}"),
            })
            .collect()
    }
}

impl CheckReport {
    fn push(&mut self, label: impl Into<String>, r: Result<(), String>) {
        self.lines.push((label.into(), r.map(|()| String::new())));
    }
}

pub async fn run_check(cfg: &ServiceConfig) -> CheckReport {
    let mut rep = CheckReport::default();
    rep.push("config loaded", Ok(()));
    rep.push(
        "token readable",
        cfg.read_token().map(|_| ()).map_err(|e| format!("{e:#}")),
    );
    if cfg.admin_password_hash.is_some() {
        rep.push("admin password set", Ok(()));
    } else {
        rep.push(
            "! admin password not set — run geekom-updater set-password",
            Ok(()),
        );
    }
    let projects = match ProjectStore::open(&cfg.projects_root, &cfg.state_dir) {
        Ok(store) => {
            let list = store.list();
            let n = list.len();
            rep.push(format!("projects.json valid ({n} projects)"), Ok(()));
            list
        }
        Err(e) => {
            rep.push("projects.json valid", Err(format!("{e:#}")));
            Vec::new()
        }
    };
    for p in &projects {
        check_project(cfg, p, &mut rep).await;
    }
    rep.push(
        "docker info",
        run(cfg, "docker", &["info"], DOCKER_TIMEOUT).await,
    );
    rep
}

async fn check_project(cfg: &ServiceConfig, p: &Project, rep: &mut CheckReport) {
    let name = &p.name;
    let inside = match p.dir.canonicalize() {
        Err(_) => Err("missing".to_string()),
        Ok(d) if d == cfg.projects_root || !d.starts_with(&cfg.projects_root) => {
            Err(format!("{} is not inside the projects root", d.display()))
        }
        Ok(_) => Ok(()),
    };
    let folder_ok = inside.is_ok();
    rep.push(format!("{name}: folder inside projects root"), inside);
    match detect_update_script(&p.dir) {
        Some(rel) => rep.push(format!("{name}: update script ({})", rel.display()), Ok(())),
        None => rep.push(
            format!("{name}: update script"),
            Err("no executable update.sh or tools/update.sh".into()),
        ),
    }
    let git = if folder_ok {
        let dir = p.dir.to_string_lossy();
        run(cfg, "git", &["-C", &dir, "fetch", "--dry-run"], GIT_TIMEOUT).await
    } else {
        Err("skipped (folder check failed)".into())
    };
    rep.push(format!("{name}: git fetch"), git);
}

/// First executable regular file named `prog` in the `PATH`-style list `path`.
fn which(prog: &str, path: &str) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    path.split(':').map(|d| Path::new(d).join(prog)).find(|c| {
        std::fs::metadata(c).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    })
}

/// `run_output` for callers that only care whether the command succeeded.
async fn run(
    cfg: &ServiceConfig,
    prog: &str,
    args: &[&str],
    limit: Duration,
) -> Result<(), String> {
    run_output(cfg, prog, args, limit).await.map(drop)
}

/// Runs `prog args` (argv, no shell) with a minimal environment and a timeout.
/// `Ok` carries the trimmed stdout; `Err` carries the first stderr line (200 chars max) or the spawn/timeout error.
pub(crate) async fn run_output(
    cfg: &ServiceConfig,
    prog: &str,
    args: &[&str],
    limit: Duration,
) -> Result<String, String> {
    let bin = which(prog, &cfg.path).ok_or_else(|| format!("{prog} not found in service PATH"))?;
    let mut cmd = Command::new(bin);
    cmd.args(args)
        .env_clear()
        .env("PATH", &cfg.path)
        .env("LANG", "C.UTF-8")
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .kill_on_drop(true);
    if let Some(home) = std::env::var_os("HOME") {
        cmd.env("HOME", home);
    }
    match timeout(limit, cmd.output()).await {
        Err(_) => Err(format!("timed out after {}s", limit.as_secs())),
        Ok(Err(e)) => Err(format!("cannot run {prog}: {e}")),
        Ok(Ok(out)) if out.status.success() => {
            Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
        }
        Ok(Ok(out)) => {
            let err = String::from_utf8_lossy(&out.stderr);
            let first = err.lines().next().unwrap_or("").trim();
            let reason = if first.is_empty() {
                format!("exit status {}", out.status)
            } else {
                first.chars().take(200).collect()
            };
            Err(reason)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::projects::Project;
    use std::collections::BTreeMap;
    use std::os::unix::fs::{PermissionsExt, symlink};
    use std::path::{Path, PathBuf};
    use std::process::Command;

    struct Env {
        _tmp: tempfile::TempDir,
        root: PathBuf,
        cfg: ServiceConfig,
    }

    fn find_on_path(prog: &str) -> PathBuf {
        std::env::var("PATH")
            .unwrap()
            .split(':')
            .map(|d| Path::new(d).join(prog))
            .find(|p| p.is_file())
            .unwrap_or_else(|| panic!("{prog} on PATH"))
    }

    fn find_git() -> PathBuf {
        find_on_path("git")
    }

    /// Config whose PATH is a temp dir holding a fake `docker` (exit code
    /// `docker_exit`, 0 or 1) and a symlink to the real `git`. Real docker
    /// never runs. The fake is a symlink to `true`/`false`, not a script
    /// written here: executing a file just written can fail with ETXTBSY when
    /// another test thread forks meanwhile.
    fn env(docker_exit: i32) -> Env {
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path().canonicalize().unwrap();
        let bin = base.join("bin");
        let root = base.join("root");
        let state = base.join("state");
        for d in [&bin, &root, &state] {
            std::fs::create_dir(d).unwrap();
        }
        let docker = bin.join("docker");
        let fake = match docker_exit {
            0 => "true",
            1 => "false",
            n => panic!("unsupported docker exit code {n}"),
        };
        symlink(find_on_path(fake), &docker).unwrap();
        symlink(find_git(), bin.join("git")).unwrap();
        let token = base.join("token");
        std::fs::write(&token, "t".repeat(40)).unwrap();
        let cfg = ServiceConfig {
            listen: "127.0.0.1:7878".parse().unwrap(),
            projects_root: root.clone(),
            token_file: token,
            admin_password_hash: Some("x".into()),
            state_dir: state,
            keep_jobs: 20,
            path: bin.display().to_string(),
        };
        Env {
            _tmp: tmp,
            root,
            cfg,
        }
    }

    fn git(dir: &Path, args: &[&str]) {
        let st = Command::new(find_git())
            .arg("-C")
            .arg(dir)
            .args(args)
            .status()
            .unwrap();
        assert!(st.success(), "git {args:?}");
    }

    /// Project `name` cloned from a local bare repo; `script` adds update.sh.
    fn project(e: &Env, name: &str, script: bool) -> Project {
        let bare = e.root.parent().unwrap().join(format!("{name}.git"));
        let st = Command::new(find_git())
            .args(["init", "--bare", "-q"])
            .arg(&bare)
            .status()
            .unwrap();
        assert!(st.success());
        let dir = e.root.join(name);
        let st = Command::new(find_git())
            .args(["clone", "-q"])
            .arg(&bare)
            .arg(&dir)
            .stderr(std::process::Stdio::null())
            .status()
            .unwrap();
        assert!(st.success());
        git(&dir, &["config", "core.hooksPath", "/dev/null"]);
        if script {
            let s = dir.join("update.sh");
            std::fs::write(&s, "#!/bin/sh\nexit 0\n").unwrap();
            std::fs::set_permissions(&s, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        Project {
            name: name.into(),
            repo: "o/r".into(),
            dir,
            timeout_minutes: 30,
            health_url: None,
            auto_update: None,
            env: BTreeMap::new(),
        }
    }

    fn save(e: &Env, ps: &[Project]) {
        std::fs::write(
            e.cfg.state_dir.join("projects.json"),
            serde_json::to_string(ps).unwrap(),
        )
        .unwrap();
    }

    fn rendered(r: &CheckReport) -> Vec<String> {
        r.render()
    }

    fn line<'a>(lines: &'a [String], needle: &str) -> &'a str {
        lines
            .iter()
            .find(|l| l.contains(needle))
            .unwrap_or_else(|| panic!("no line {needle}: {lines:?}"))
    }

    #[tokio::test]
    async fn check_ok_for_valid_project() {
        let e = env(0);
        save(&e, &[project(&e, "app", true)]);
        let r = run_check(&e.cfg).await;
        let l = rendered(&r);
        assert!(r.ok(), "{l:?}");
        assert_eq!(l[0], "✔ config loaded");
        assert_eq!(l[1], "✔ token readable");
        assert_eq!(l[2], "✔ admin password set");
        assert_eq!(l[3], "✔ projects.json valid (1 projects)");
        assert_eq!(l[4], "✔ app: folder inside projects root");
        assert_eq!(l[5], "✔ app: update script (update.sh)");
        assert_eq!(l[6], "✔ app: git fetch");
        assert_eq!(l[7], "✔ docker info");
    }

    #[tokio::test]
    async fn check_reports_missing_script() {
        let e = env(0);
        save(&e, &[project(&e, "app", false)]);
        let r = run_check(&e.cfg).await;
        assert!(!r.ok());
        let l = rendered(&r);
        assert!(line(&l, "app: update script").starts_with("✘ "));
        assert!(line(&l, "app: git fetch").starts_with("✔ "));
    }

    #[tokio::test]
    async fn check_reports_folder_gone() {
        let e = env(0);
        let p = project(&e, "app", true);
        save(&e, std::slice::from_ref(&p));
        std::fs::remove_dir_all(&p.dir).unwrap();
        let r = run_check(&e.cfg).await;
        let l = rendered(&r);
        assert!(!r.ok());
        let f = line(&l, "app: folder inside projects root");
        assert!(f.starts_with("✘ ") && f.contains("missing"), "{f}");
        assert!(line(&l, "app: git fetch").starts_with("✘ "));
    }

    #[tokio::test]
    async fn docker_line_uses_cfg_path() {
        let bad = run_check(&env(1).cfg).await;
        assert!(line(&bad.render(), "docker info").starts_with("✘ "));
        let good = run_check(&env(0).cfg).await;
        assert!(line(&good.render(), "docker info").starts_with("✔ "));
    }

    #[tokio::test]
    async fn missing_admin_password_warns_without_failing() {
        let mut e = env(0);
        e.cfg.admin_password_hash = None;
        let r = run_check(&e.cfg).await;
        assert!(r.ok());
        assert_eq!(
            r.render()[2],
            "! admin password not set — run geekom-updater set-password"
        );
    }

    #[tokio::test]
    async fn bad_token_and_bad_projects_json_fail() {
        let e = env(0);
        std::fs::write(&e.cfg.token_file, "short").unwrap();
        std::fs::write(e.cfg.state_dir.join("projects.json"), "{nope").unwrap();
        let r = run_check(&e.cfg).await;
        let l = r.render();
        assert!(line(&l, "token readable").starts_with("✘ "));
        assert!(line(&l, "projects.json valid").starts_with("✘ "));
        assert!(!r.ok());
    }

    #[tokio::test]
    async fn folder_outside_root_fails() {
        let e = env(0);
        let mut p = project(&e, "app", true);
        // A symlinked folder pointing outside the root.
        let outside = e.root.parent().unwrap().join("outside");
        std::fs::create_dir(&outside).unwrap();
        std::fs::remove_dir_all(&p.dir).unwrap();
        symlink(&outside, &p.dir).unwrap();
        p.dir = e.root.join("app");
        save(&e, &[p]);
        let l = run_check(&e.cfg).await.render();
        assert!(line(&l, "app: folder inside projects root").starts_with("✘ "));
    }
}
