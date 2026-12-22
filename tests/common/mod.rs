//! Shared integration-test harness: a real server on an ephemeral port with
//! temp dirs, a token file and optional fake projects.
//!
//! ```ignore
//! let env = TestEnv::builder().project("demo", "echo hi").start().await;
//! ```
#![allow(dead_code)]

use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, Instant};

use geekom_updater::app::{self, AppState};
use geekom_updater::config::ServiceConfig;
use geekom_updater::projects::{ProjectInput, ProjectStore};
use tempfile::TempDir;

pub struct TestEnv {
    /// `http://127.0.0.1:<port>`
    pub base: String,
    /// Valid bearer token (64 hex chars).
    pub token: String,
    /// Keeps the temp dirs alive; `root.path()/projects` is the projects root.
    pub root: TempDir,
    pub projects_root: PathBuf,
    pub state: AppState,
    pub client: reqwest::Client,
}

#[derive(Default)]
pub struct TestEnvBuilder {
    projects: Vec<(String, String)>,
    password_hash: Option<String>,
}

impl TestEnvBuilder {
    /// Add a fake project (git repo with an executable `update.sh`) before start.
    pub fn project(mut self, name: &str, script_body: &str) -> Self {
        self.projects.push((name.into(), script_body.into()));
        self
    }

    /// Configure the admin password hash (for web tests).
    pub fn admin_password_hash(mut self, hash: &str) -> Self {
        self.password_hash = Some(hash.into());
        self
    }

    pub async fn start(self) -> TestEnv {
        let root = tempfile::tempdir().unwrap();
        let projects_root = std::fs::canonicalize(root.path()).unwrap().join("projects");
        std::fs::create_dir_all(&projects_root).unwrap();
        let state_dir = root.path().join("state");
        std::fs::create_dir_all(&state_dir).unwrap();
        let token = "0123456789abcdef".repeat(4);
        let token_file = root.path().join("token");
        std::fs::write(&token_file, format!("{token}\n")).unwrap();

        let cfg = ServiceConfig {
            listen: "127.0.0.1:0".parse().unwrap(),
            projects_root: projects_root.clone(),
            token_file,
            admin_password_hash: self.password_hash,
            state_dir: state_dir.clone(),
            keep_jobs: 20,
            path: std::env::var("PATH").unwrap_or_default(),
        };

        {
            let store = ProjectStore::open(&projects_root, &state_dir).unwrap();
            for (name, body) in &self.projects {
                add_fake_project(&store, &projects_root, name, body);
            }
        }

        let state = app::build_state(cfg).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr: SocketAddr = listener.local_addr().unwrap();
        tokio::spawn(app::run(listener, state.clone()));
        TestEnv {
            base: format!("http://{addr}"),
            token,
            root,
            projects_root,
            state,
            client: reqwest::Client::new(),
        }
    }
}

/// Create `<root>/<Name>/update.sh` (mode 755), `git init` with one commit, and register it.
fn add_fake_project(store: &ProjectStore, root: &std::path::Path, name: &str, body: &str) {
    use std::os::unix::fs::PermissionsExt;
    let folder = name.to_string();
    let dir = root.join(&folder);
    std::fs::create_dir_all(&dir).unwrap();
    let script = dir.join("update.sh");
    std::fs::write(&script, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .arg("-C")
            .arg(&dir)
            .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {out:?}");
    };
    git(&["init", "-q"]);
    git(&["add", "."]);
    git(&["commit", "-q", "-m", "init"]);
    store
        .add(ProjectInput {
            name: Some(name.into()),
            repo: format!("owner/{name}"),
            folder,
            timeout_minutes: None,
            health_url: None,
            env: Default::default(),
            auto_update: None,
        })
        .unwrap();
}

impl TestEnv {
    pub fn builder() -> TestEnvBuilder {
        TestEnvBuilder::default()
    }

    /// Server with no projects.
    pub async fn start() -> TestEnv {
        Self::builder().start().await
    }

    pub fn url(&self, path: &str) -> String {
        format!("{}{path}", self.base)
    }

    /// Authenticated request builder.
    pub fn req(&self, method: reqwest::Method, path: &str) -> reqwest::RequestBuilder {
        self.client
            .request(method, self.url(path))
            .bearer_auth(&self.token)
    }

    /// Poll `GET /api/jobs/{id}` until terminal (10 s max); returns the JSON body.
    pub async fn wait_job(&self, id: &str) -> serde_json::Value {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let v: serde_json::Value = self
                .req(reqwest::Method::GET, &format!("/api/jobs/{id}"))
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
            let state = v["state"].as_str().unwrap_or("");
            if !matches!(state, "queued" | "running") {
                return v;
            }
            assert!(Instant::now() < deadline, "job {id} did not finish: {v}");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
}
