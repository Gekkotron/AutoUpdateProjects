//! Project list: validation, containment inside `projects_root`, update-script
//! detection and persistence in `projects.json`.

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Component, Path, PathBuf};
use std::sync::RwLock;

use anyhow::Context;
use serde::{Deserialize, Serialize};

use crate::autoupdate::AutoUpdate;

const DEFAULT_TIMEOUT_MINUTES: u32 = 30;
const FILE_NAME: &str = "projects.json";

#[derive(Clone, Serialize, Deserialize, PartialEq, Debug)]
pub struct Project {
    pub name: String,
    pub repo: String,
    pub dir: PathBuf,
    pub timeout_minutes: u32,
    pub health_url: Option<String>,
    pub env: BTreeMap<String, String>,
    /// `None` follows the global default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_update: Option<AutoUpdate>,
}

#[derive(Clone, Debug)]
pub struct ProjectInput {
    pub name: Option<String>,
    pub repo: String,
    /// Child folder name of `projects_root`.
    pub folder: String,
    pub timeout_minutes: Option<u32>,
    pub health_url: Option<String>,
    pub env: BTreeMap<String, String>,
    pub auto_update: Option<AutoUpdate>,
}

#[derive(thiserror::Error, Debug)]
pub enum ProjectError {
    #[error("invalid project name (expected ^[a-z0-9-]{{1,40}}$)")]
    InvalidName,
    #[error("invalid repo (expected owner/name)")]
    InvalidRepo,
    #[error("folder must be a direct child of the projects root")]
    FolderOutsideRoot,
    #[error("folder does not exist")]
    FolderMissing,
    #[error("no executable update.sh or tools/update.sh in folder")]
    NoUpdateScript,
    #[error("health_url must be http(s) on 127.0.0.1 or localhost")]
    InvalidHealthUrl,
    #[error("invalid env key (expected [A-Z_][A-Z0-9_]*)")]
    InvalidEnvKey,
    #[error("a project with this name already exists")]
    DuplicateName,
    #[error("timeout_minutes must be at least 1")]
    InvalidTimeout,
    #[error("project not found")]
    NotFound,
    #[error("could not save projects: {0}")]
    Io(String),
}

pub struct ProjectStore {
    projects: RwLock<Vec<Project>>,
    file: PathBuf,
    root: PathBuf,
}

fn valid_name(s: &str) -> bool {
    (1..=40).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

fn valid_repo(s: &str) -> bool {
    let ok = |p: &str| {
        !p.is_empty()
            && p.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
    };
    match s.split_once('/') {
        Some((a, b)) => ok(a) && ok(b),
        None => false,
    }
}

fn valid_env_key(s: &str) -> bool {
    let mut b = s.bytes();
    match b.next() {
        Some(c) if c.is_ascii_uppercase() || c == b'_' => {}
        _ => return false,
    }
    b.all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == b'_')
}

fn valid_health_url(s: &str) -> bool {
    let Some(rest) = s
        .strip_prefix("http://")
        .or_else(|| s.strip_prefix("https://"))
    else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let (host, port) = match authority.split_once(':') {
        Some((h, p)) => (h, Some(p)),
        None => (authority, None),
    };
    if host != "127.0.0.1" && host != "localhost" {
        return false;
    }
    match port {
        None => true,
        Some(p) => !p.is_empty() && p.len() <= 5 && p.bytes().all(|b| b.is_ascii_digit()),
    }
}

fn is_executable_file(p: &Path) -> bool {
    fs::metadata(p)
        .map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

/// First of `update.sh`, `tools/update.sh` (relative to `dir`) that is an
/// executable file.
pub fn detect_update_script(dir: &Path) -> Option<PathBuf> {
    ["update.sh", "tools/update.sh"]
        .iter()
        .map(PathBuf::from)
        .find(|rel| is_executable_file(&dir.join(rel)))
}

impl ProjectStore {
    pub fn open(root: &Path, state_dir: &Path) -> anyhow::Result<Self> {
        let file = state_dir.join(FILE_NAME);
        let root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
        let projects: Vec<Project> = match fs::read_to_string(&file) {
            Ok(text) => {
                let list: Vec<Project> = serde_json::from_str(&text)
                    .with_context(|| format!("invalid {}", file.display()))?;
                for p in &list {
                    let dir_ok = p.dir != root
                        && p.dir.starts_with(&root)
                        && p.dir
                            .components()
                            .all(|c| !matches!(c, Component::ParentDir | Component::CurDir));
                    let valid = valid_name(&p.name)
                        && valid_repo(&p.repo)
                        && dir_ok
                        && p.timeout_minutes >= 1
                        && p.health_url.as_deref().is_none_or(valid_health_url)
                        && p.env.keys().all(|k| valid_env_key(k));
                    if !valid {
                        anyhow::bail!("invalid entry {:?} in {}", p.name, file.display());
                    }
                }
                let mut names: Vec<&str> = list.iter().map(|p| p.name.as_str()).collect();
                names.sort_unstable();
                if names.windows(2).any(|w| w[0] == w[1]) {
                    anyhow::bail!("duplicate project name in {}", file.display());
                }
                list
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(e) => return Err(e).with_context(|| format!("reading {}", file.display())),
        };
        Ok(Self {
            projects: RwLock::new(projects),
            file,
            root,
        })
    }

    pub fn list(&self) -> Vec<Project> {
        self.projects.read().unwrap().clone()
    }

    pub fn get(&self, name: &str) -> Option<Project> {
        self.projects
            .read()
            .unwrap()
            .iter()
            .find(|p| p.name == name)
            .cloned()
    }

    pub fn add(&self, input: ProjectInput) -> Result<Project, ProjectError> {
        let project = self.validate(input)?;
        let mut guard = self.projects.write().unwrap();
        if guard.iter().any(|p| p.name == project.name) {
            return Err(ProjectError::DuplicateName);
        }
        let mut next = guard.clone();
        next.push(project.clone());
        self.save(&next)?;
        *guard = next;
        Ok(project)
    }

    pub fn update(&self, name: &str, input: ProjectInput) -> Result<Project, ProjectError> {
        let project = self.validate(input)?;
        let mut guard = self.projects.write().unwrap();
        let idx = guard
            .iter()
            .position(|p| p.name == name)
            .ok_or(ProjectError::NotFound)?;
        if guard
            .iter()
            .enumerate()
            .any(|(i, p)| i != idx && p.name == project.name)
        {
            return Err(ProjectError::DuplicateName);
        }
        let mut next = guard.clone();
        next[idx] = project.clone();
        self.save(&next)?;
        *guard = next;
        Ok(project)
    }

    pub fn remove(&self, name: &str) -> Result<(), ProjectError> {
        let mut guard = self.projects.write().unwrap();
        let idx = guard
            .iter()
            .position(|p| p.name == name)
            .ok_or(ProjectError::NotFound)?;
        let mut next = guard.clone();
        next.remove(idx);
        self.save(&next)?;
        *guard = next;
        Ok(())
    }

    /// Direct child directories of the root, sorted, hidden ones excluded.
    pub fn candidate_folders(&self) -> Vec<String> {
        let Ok(rd) = fs::read_dir(&self.root) else {
            return Vec::new();
        };
        let mut out: Vec<String> = rd
            .flatten()
            .filter(|e| fs::metadata(e.path()).map(|m| m.is_dir()).unwrap_or(false))
            .filter_map(|e| e.file_name().into_string().ok())
            .filter(|n| !n.starts_with('.'))
            .collect();
        out.sort();
        out
    }

    fn validate(&self, input: ProjectInput) -> Result<Project, ProjectError> {
        let dir = self.resolve_folder(&input.folder)?;
        let name = input
            .name
            .clone()
            .unwrap_or_else(|| input.folder.to_lowercase());
        if !valid_name(&name) {
            return Err(ProjectError::InvalidName);
        }
        if !valid_repo(&input.repo) {
            return Err(ProjectError::InvalidRepo);
        }
        if detect_update_script(&dir).is_none() {
            return Err(ProjectError::NoUpdateScript);
        }
        if let Some(url) = &input.health_url
            && !valid_health_url(url)
        {
            return Err(ProjectError::InvalidHealthUrl);
        }
        if input.timeout_minutes == Some(0) {
            return Err(ProjectError::InvalidTimeout);
        }
        if !input.env.keys().all(|k| valid_env_key(k)) {
            return Err(ProjectError::InvalidEnvKey);
        }
        Ok(Project {
            name,
            repo: input.repo,
            dir,
            timeout_minutes: input.timeout_minutes.unwrap_or(DEFAULT_TIMEOUT_MINUTES),
            health_url: input.health_url,
            env: input.env,
            auto_update: input.auto_update,
        })
    }

    fn resolve_folder(&self, folder: &str) -> Result<PathBuf, ProjectError> {
        let mut comps = Path::new(folder).components();
        match (comps.next(), comps.next()) {
            (Some(Component::Normal(_)), None) => {}
            _ => return Err(ProjectError::FolderOutsideRoot),
        }
        let dir = self
            .root
            .join(folder)
            .canonicalize()
            .map_err(|_| ProjectError::FolderMissing)?;
        if dir == self.root || !dir.starts_with(&self.root) {
            return Err(ProjectError::FolderOutsideRoot);
        }
        if !dir.is_dir() {
            return Err(ProjectError::FolderMissing);
        }
        Ok(dir)
    }

    /// Atomic write: `projects.json.tmp` then rename.
    fn save(&self, projects: &[Project]) -> Result<(), ProjectError> {
        let io = |e: std::io::Error| ProjectError::Io(e.to_string());
        let json =
            serde_json::to_string_pretty(projects).map_err(|e| ProjectError::Io(e.to_string()))?;
        let tmp = self.file.with_extension("json.tmp");
        fs::write(&tmp, json).map_err(io)?;
        fs::rename(&tmp, &self.file).map_err(io)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::{PermissionsExt, symlink};
    use tempfile::TempDir;

    struct Env {
        _tmp: TempDir,
        root: PathBuf,
        state: PathBuf,
    }

    fn env() -> Env {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path().join("root");
        let state = tmp.path().join("state");
        fs::create_dir_all(&root).unwrap();
        fs::create_dir_all(&state).unwrap();
        let root = root.canonicalize().unwrap();
        Env {
            _tmp: tmp,
            root,
            state,
        }
    }

    fn script(path: &Path, mode: u32) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, "#!/bin/sh\nexit 0\n").unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    }

    fn project_dir(e: &Env, folder: &str) {
        script(&e.root.join(folder).join("update.sh"), 0o755);
    }

    fn input(folder: &str) -> ProjectInput {
        ProjectInput {
            name: None,
            repo: "Gekkotron/hoopoe".into(),
            folder: folder.into(),
            timeout_minutes: None,
            health_url: None,
            env: BTreeMap::new(),
            auto_update: None,
        }
    }

    fn store(e: &Env) -> ProjectStore {
        ProjectStore::open(&e.root, &e.state).unwrap()
    }

    #[test]
    fn add_defaults_name_to_lowercased_folder() {
        let e = env();
        project_dir(&e, "Hoopoe");
        let p = store(&e).add(input("Hoopoe")).unwrap();
        assert_eq!(p.name, "hoopoe");
        assert_eq!(p.timeout_minutes, 30);
        assert_eq!(p.dir, e.root.join("Hoopoe"));
    }

    #[test]
    fn add_rejects_bad_repo() {
        let e = env();
        project_dir(&e, "a");
        let mut i = input("a");
        i.repo = "not a repo".into();
        assert!(matches!(store(&e).add(i), Err(ProjectError::InvalidRepo)));
    }

    #[test]
    fn add_rejects_bad_name() {
        let e = env();
        project_dir(&e, "a");
        let mut i = input("a");
        i.name = Some("Bad Name".into());
        assert!(matches!(store(&e).add(i), Err(ProjectError::InvalidName)));
    }

    #[test]
    fn add_rejects_dotdot_folder() {
        let e = env();
        for f in ["../etc", "..", ".", "a/b", "/etc", ""] {
            assert!(
                matches!(
                    store(&e).add(input(f)),
                    Err(ProjectError::FolderOutsideRoot)
                ),
                "{f}"
            );
        }
    }

    #[test]
    fn add_rejects_symlink_escaping_root() {
        let e = env();
        let outside = e.root.parent().unwrap().join("outside");
        script(&outside.join("update.sh"), 0o755);
        symlink(&outside, e.root.join("evil")).unwrap();
        assert!(matches!(
            store(&e).add(input("evil")),
            Err(ProjectError::FolderOutsideRoot)
        ));
    }

    #[test]
    fn add_rejects_missing_folder() {
        let e = env();
        assert!(matches!(
            store(&e).add(input("nope")),
            Err(ProjectError::FolderMissing)
        ));
    }

    #[test]
    fn add_rejects_folder_without_script() {
        let e = env();
        fs::create_dir(e.root.join("empty")).unwrap();
        assert!(matches!(
            store(&e).add(input("empty")),
            Err(ProjectError::NoUpdateScript)
        ));
    }

    #[test]
    fn detect_prefers_update_sh_over_tools() {
        let e = env();
        let d = e.root.join("p");
        script(&d.join("update.sh"), 0o755);
        script(&d.join("tools/update.sh"), 0o755);
        assert_eq!(detect_update_script(&d), Some(PathBuf::from("update.sh")));
        fs::remove_file(d.join("update.sh")).unwrap();
        assert_eq!(
            detect_update_script(&d),
            Some(PathBuf::from("tools/update.sh"))
        );
    }

    #[test]
    fn detect_ignores_non_executable() {
        let e = env();
        let d = e.root.join("p");
        script(&d.join("update.sh"), 0o644);
        assert_eq!(detect_update_script(&d), None);
    }

    #[test]
    fn health_url_must_be_local() {
        let e = env();
        project_dir(&e, "a");
        let s = store(&e);
        let mut i = input("a");
        i.health_url = Some("http://example.com/h".into());
        assert!(matches!(
            s.add(i.clone()),
            Err(ProjectError::InvalidHealthUrl)
        ));
        for bad in [
            "ftp://127.0.0.1/h",
            "http://127.0.0.1.evil.com/h",
            "http://127.0.0.1@evil.com/",
            "http://127.0.0.1:abc/",
            "127.0.0.1:80",
        ] {
            i.health_url = Some(bad.into());
            assert!(
                matches!(s.add(i.clone()), Err(ProjectError::InvalidHealthUrl)),
                "{bad}"
            );
        }
        i.health_url = Some("http://127.0.0.1:8081/health".into());
        assert!(s.add(i).is_ok());
    }

    #[test]
    fn health_url_localhost_https_ok() {
        let e = env();
        project_dir(&e, "a");
        let mut i = input("a");
        i.health_url = Some("https://localhost/".into());
        assert!(store(&e).add(i).is_ok());
    }

    #[test]
    fn env_key_must_match() {
        let e = env();
        project_dir(&e, "a");
        let s = store(&e);
        for bad in ["lower", "1A", "A-B", ""] {
            let mut i = input("a");
            i.env.insert(bad.into(), "v".into());
            assert!(
                matches!(s.add(i), Err(ProjectError::InvalidEnvKey)),
                "{bad}"
            );
        }
        let mut i = input("a");
        i.env.insert("_OK9".into(), "v".into());
        assert!(s.add(i).is_ok());
    }

    #[test]
    fn duplicate_name_rejected() {
        let e = env();
        project_dir(&e, "a");
        let s = store(&e);
        s.add(input("a")).unwrap();
        assert!(matches!(
            s.add(input("a")),
            Err(ProjectError::DuplicateName)
        ));
    }

    #[test]
    fn persists_across_reopen() {
        let e = env();
        project_dir(&e, "a");
        let p = store(&e).add(input("a")).unwrap();
        let again = store(&e);
        assert_eq!(again.list(), vec![p.clone()]);
        assert_eq!(again.get("a"), Some(p));
    }

    #[test]
    fn auto_update_is_optional_in_projects_json() {
        let e = env();
        let dir = e.root.join("a");
        let entry = format!(
            r#"[{{"name":"a","repo":"a/b","dir":"{}","timeout_minutes":3,"health_url":null,"env":{{}}}}]"#,
            dir.display()
        );
        fs::write(e.state.join("projects.json"), entry).unwrap();
        assert_eq!(store(&e).get("a").unwrap().auto_update, None);

        project_dir(&e, "a");
        let mut i = input("a");
        i.auto_update = Some(AutoUpdate::OnNewCommits);
        store(&e).update("a", i).unwrap();
        let p = store(&e).get("a").unwrap();
        assert_eq!(p.auto_update, Some(AutoUpdate::OnNewCommits));
    }

    #[test]
    fn update_can_rename() {
        let e = env();
        project_dir(&e, "a");
        project_dir(&e, "b");
        let s = store(&e);
        s.add(input("a")).unwrap();
        let mut i = input("a");
        i.name = Some("renamed".into());
        i.timeout_minutes = Some(5);
        let p = s.update("a", i).unwrap();
        assert_eq!(p.name, "renamed");
        assert_eq!(p.timeout_minutes, 5);
        assert!(s.get("a").is_none());
        assert!(store(&e).get("renamed").is_some());
        // updating with the same name does not collide with itself
        let mut same = input("a");
        same.name = Some("renamed".into());
        assert!(s.update("renamed", same).is_ok());
        // renaming onto another project is a duplicate
        s.add(input("b")).unwrap();
        let mut clash = input("b");
        clash.name = Some("renamed".into());
        assert!(matches!(
            s.update("b", clash),
            Err(ProjectError::DuplicateName)
        ));
        assert!(matches!(
            s.update("missing", input("a")),
            Err(ProjectError::NotFound)
        ));
    }

    #[test]
    fn remove_then_get_none() {
        let e = env();
        project_dir(&e, "a");
        let s = store(&e);
        s.add(input("a")).unwrap();
        s.remove("a").unwrap();
        assert!(s.get("a").is_none());
        assert!(store(&e).list().is_empty());
        assert!(matches!(s.remove("a"), Err(ProjectError::NotFound)));
    }

    #[test]
    fn invalid_json_fails_open_with_path() {
        let e = env();
        fs::write(e.state.join("projects.json"), "{ not json").unwrap();
        let err = ProjectStore::open(&e.root, &e.state).err().unwrap();
        assert!(format!("{err:#}").contains("projects.json"));
    }

    #[test]
    fn invalid_entry_fails_open_with_path() {
        let e = env();
        fs::write(
            e.state.join("projects.json"),
            r#"[{"name":"Bad Name","repo":"a/b","dir":"/x","timeout_minutes":3,"health_url":null,"env":{}}]"#,
        )
        .unwrap();
        let err = ProjectStore::open(&e.root, &e.state).err().unwrap();
        assert!(format!("{err:#}").contains("projects.json"));
    }

    fn open_err_for(e: &Env, entry: &str) -> String {
        fs::write(e.state.join("projects.json"), format!("[{entry}]")).unwrap();
        format!("{:#}", ProjectStore::open(&e.root, &e.state).err().unwrap())
    }

    #[test]
    fn invalid_dir_outside_root_fails_open_with_path() {
        let e = env();
        for dir in ["/etc".to_string(), format!("{}/../x", e.root.display())] {
            let msg = open_err_for(
                &e,
                &format!(
                    r#"{{"name":"a","repo":"a/b","dir":"{dir}","timeout_minutes":3,"health_url":null,"env":{{}}}}"#
                ),
            );
            assert!(msg.contains("projects.json"), "{dir}: {msg}");
        }
    }

    #[test]
    fn invalid_health_url_fails_open_with_path() {
        let e = env();
        let dir = e.root.join("a");
        let msg = open_err_for(
            &e,
            &format!(
                r#"{{"name":"a","repo":"a/b","dir":"{}","timeout_minutes":3,"health_url":"http://example.com/","env":{{}}}}"#,
                dir.display()
            ),
        );
        assert!(msg.contains("projects.json"), "{msg}");
    }

    #[test]
    fn invalid_env_key_fails_open_with_path() {
        let e = env();
        let dir = e.root.join("a");
        let msg = open_err_for(
            &e,
            &format!(
                r#"{{"name":"a","repo":"a/b","dir":"{}","timeout_minutes":3,"health_url":null,"env":{{"bad":"v"}}}}"#,
                dir.display()
            ),
        );
        assert!(msg.contains("projects.json"), "{msg}");
    }

    #[test]
    fn zero_timeout_rejected() {
        let e = env();
        project_dir(&e, "a");
        let s = store(&e);
        let mut i = input("a");
        i.timeout_minutes = Some(0);
        assert!(matches!(
            s.add(i.clone()),
            Err(ProjectError::InvalidTimeout)
        ));
        s.add(input("a")).unwrap();
        assert!(matches!(
            s.update("a", i),
            Err(ProjectError::InvalidTimeout)
        ));
        let dir = e.root.join("a");
        let msg = open_err_for(
            &e,
            &format!(
                r#"{{"name":"a","repo":"a/b","dir":"{}","timeout_minutes":0,"health_url":null,"env":{{}}}}"#,
                dir.display()
            ),
        );
        assert!(msg.contains("projects.json"), "{msg}");
    }

    #[test]
    fn list_works_when_saved_folder_deleted() {
        let e = env();
        project_dir(&e, "a");
        let s = store(&e);
        s.add(input("a")).unwrap();
        fs::remove_dir_all(e.root.join("a")).unwrap();
        assert_eq!(s.list().len(), 1);
        assert!(s.get("a").is_some());
        assert_eq!(store(&e).list().len(), 1);
    }

    #[test]
    fn candidate_folders_lists_children_only() {
        let e = env();
        fs::create_dir_all(e.root.join("zeta/sub")).unwrap();
        fs::create_dir(e.root.join("alpha")).unwrap();
        fs::create_dir(e.root.join(".hidden")).unwrap();
        fs::write(e.root.join("file.txt"), "x").unwrap();
        assert_eq!(store(&e).candidate_folders(), vec!["alpha", "zeta"]);
    }
}
