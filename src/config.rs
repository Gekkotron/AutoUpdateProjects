//! Service configuration (`config.toml`).

use anyhow::{Context, bail};
use serde::Deserialize;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};

const DEFAULT_KEEP_JOBS: usize = 20;
const DEFAULT_PATH: &str = "~/.local/bin:/usr/local/bin:/usr/bin:/bin";
const MIN_TOKEN_LEN: usize = 32;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceConfig {
    pub listen: SocketAddr,
    pub projects_root: PathBuf,
    pub token_file: PathBuf,
    pub admin_password_hash: Option<String>,
    pub state_dir: PathBuf,
    pub keep_jobs: usize,
    pub path: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawConfig {
    listen: SocketAddr,
    projects_root: String,
    token_file: String,
    admin_password_hash: Option<String>,
    state_dir: String,
    keep_jobs: Option<usize>,
    path: Option<String>,
}

/// Expands a leading `~` or `~/` using `$HOME`. Other input is returned as is.
pub fn expand_tilde(p: &str) -> PathBuf {
    let home = std::env::var_os("HOME");
    match (p, home) {
        ("~", Some(h)) => PathBuf::from(h),
        (_, Some(h)) if p.starts_with("~/") => PathBuf::from(h).join(&p[2..]),
        _ => PathBuf::from(p),
    }
}

fn expand_path_list(list: &str) -> String {
    list.split(':')
        .map(|seg| expand_tilde(seg).to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join(":")
}

impl ServiceConfig {
    pub fn load(path: &Path) -> anyhow::Result<Self> {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("reading config {}", path.display()))?;
        let raw: RawConfig =
            toml::from_str(&text).with_context(|| format!("parsing config {}", path.display()))?;

        let root = expand_tilde(&raw.projects_root);
        let projects_root = root.canonicalize().with_context(|| {
            format!(
                "config {}: projects_root {} must exist",
                path.display(),
                root.display()
            )
        })?;
        let state_dir = expand_tilde(&raw.state_dir);
        std::fs::create_dir_all(&state_dir).with_context(|| {
            format!(
                "config {}: creating state_dir {}",
                path.display(),
                state_dir.display()
            )
        })?;

        let keep_jobs = raw.keep_jobs.unwrap_or(DEFAULT_KEEP_JOBS);
        if keep_jobs == 0 {
            bail!("config {}: keep_jobs must be at least 1", path.display());
        }

        if raw.listen.ip().is_unspecified() {
            bail!(
                "config {}: listen address {} binds every interface; use the Tailscale address (or 127.0.0.1)",
                path.display(),
                raw.listen
            );
        }

        Ok(Self {
            listen: raw.listen,
            projects_root,
            token_file: expand_tilde(&raw.token_file),
            admin_password_hash: raw.admin_password_hash,
            state_dir,
            keep_jobs,
            path: expand_path_list(raw.path.as_deref().unwrap_or(DEFAULT_PATH)),
        })
    }

    /// Reads the bearer token: trimmed, at least 32 characters.
    pub fn read_token(&self) -> anyhow::Result<String> {
        let raw = std::fs::read_to_string(&self.token_file)
            .with_context(|| format!("reading token file {}", self.token_file.display()))?;
        let token = raw.trim();
        if token.is_empty() {
            bail!("token file {} is empty", self.token_file.display());
        }
        if token.chars().count() < MIN_TOKEN_LEN {
            bail!(
                "token in {} is too short (need at least {MIN_TOKEN_LEN} characters)",
                self.token_file.display()
            );
        }
        Ok(token.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    fn write_cfg(dir: &TempDir, body: &str) -> PathBuf {
        let p = dir.path().join("config.toml");
        fs::write(&p, body).unwrap();
        p
    }

    #[test]
    fn loads_full_example() {
        let dir = TempDir::new().unwrap();
        let root = dir.path().join("projects");
        fs::create_dir(&root).unwrap();
        let token = dir.path().join("token");
        let state = dir.path().join("state");
        let example = include_str!("../config.example.toml")
            .replace("<server-lan-ip>", "127.0.0.1")
            .replace("<projects-root>", root.to_str().unwrap())
            .replace("<token-file>", token.to_str().unwrap())
            .replace("# admin_password_hash", "admin_password_hash")
            .replace("<password-hash>", "hash-value")
            .replace("<state-dir>", state.to_str().unwrap());
        let cfg = ServiceConfig::load(&write_cfg(&dir, &example)).unwrap();
        assert_eq!(cfg.listen, "127.0.0.1:7878".parse().unwrap());
        assert_eq!(cfg.projects_root, root.canonicalize().unwrap());
        assert_eq!(cfg.token_file, token);
        assert_eq!(cfg.admin_password_hash.as_deref(), Some("hash-value"));
        assert_eq!(cfg.state_dir, state);
        assert!(state.is_dir());
        assert_eq!(cfg.keep_jobs, 20);
        assert_eq!(cfg.path, expand_path_list(DEFAULT_PATH));
    }

    #[test]
    fn defaults_applied() {
        let dir = TempDir::new().unwrap();
        let body = format!(
            "listen = \"127.0.0.1:7878\"\nprojects_root = \"{}\"\ntoken_file = \"t\"\nstate_dir = \"{}\"\n",
            dir.path().display(),
            dir.path().join("s").display()
        );
        let cfg = ServiceConfig::load(&write_cfg(&dir, &body)).unwrap();
        assert_eq!(cfg.keep_jobs, 20);
        assert_eq!(cfg.path, expand_path_list(DEFAULT_PATH));
        assert_eq!(cfg.admin_password_hash, None);
    }

    #[test]
    fn rejects_missing_projects_root() {
        let dir = TempDir::new().unwrap();
        let body = format!(
            "listen = \"127.0.0.1:7878\"\nprojects_root = \"{}\"\ntoken_file = \"t\"\nstate_dir = \"{}\"\n",
            dir.path().join("nope").display(),
            dir.path().join("s").display()
        );
        let path = write_cfg(&dir, &body);
        let err = format!("{:#}", ServiceConfig::load(&path).unwrap_err());
        assert!(err.contains("projects_root"), "{err}");
        assert!(err.contains("config.toml"), "{err}");
    }

    #[test]
    fn rejects_wildcard_listen() {
        for listen in ["0.0.0.0:7878", "[::]:7878"] {
            let dir = TempDir::new().unwrap();
            let body = format!(
                "listen = \"{listen}\"\nprojects_root = \"{}\"\ntoken_file = \"t\"\nstate_dir = \"{}\"\n",
                dir.path().display(),
                dir.path().join("s").display()
            );
            let err = format!(
                "{:#}",
                ServiceConfig::load(&write_cfg(&dir, &body)).unwrap_err()
            );
            assert!(err.contains("every interface"), "{err}");
        }
    }

    #[test]
    fn rejects_unknown_field() {
        let dir = TempDir::new().unwrap();
        let body = format!(
            "listen = \"127.0.0.1:7878\"\nprojects_root = \"{}\"\ntoken_file = \"t\"\nstate_dir = \"s\"\nbogus = 1\n",
            dir.path().display()
        );
        let err = format!(
            "{:#}",
            ServiceConfig::load(&write_cfg(&dir, &body)).unwrap_err()
        );
        assert!(err.contains("bogus"), "{err}");
    }

    #[test]
    fn token_too_short_is_error() {
        let dir = TempDir::new().unwrap();
        let token = dir.path().join("token");
        let cfg = ServiceConfig {
            listen: "127.0.0.1:7878".parse().unwrap(),
            projects_root: dir.path().to_path_buf(),
            token_file: token.clone(),
            admin_password_hash: None,
            state_dir: dir.path().to_path_buf(),
            keep_jobs: 20,
            path: String::new(),
        };
        fs::write(&token, "short\n").unwrap();
        assert!(cfg.read_token().is_err());
        fs::write(&token, "  \n").unwrap();
        assert!(cfg.read_token().is_err());
        let good = "a".repeat(32);
        fs::write(&token, format!("{good}\n")).unwrap();
        assert_eq!(cfg.read_token().unwrap(), good);
    }

    #[test]
    fn expand_tilde_uses_home() {
        let home = PathBuf::from(std::env::var_os("HOME").expect("HOME set"));
        assert_eq!(expand_tilde("~"), home);
        assert_eq!(expand_tilde("~/x/y"), home.join("x/y"));
        assert_eq!(expand_tilde("/abs"), PathBuf::from("/abs"));
        assert_eq!(expand_tilde("rel~"), PathBuf::from("rel~"));
    }
}
