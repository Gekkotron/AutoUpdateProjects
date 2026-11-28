use std::path::{Path, PathBuf};

use anyhow::{Context, bail};
use clap::{Parser, Subcommand};
use geekom_updater::auth::{hash_password, write_hash};
use geekom_updater::config::expand_tilde;

const MIN_PASSWORD_LEN: usize = 12;

#[derive(Parser)]
#[command(name = "geekom-updater", version, about)]
struct Cli {
    /// Path to the service config file.
    #[arg(
        long,
        global = true,
        default_value = "~/.config/geekom-updater/config.toml"
    )]
    config: String,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Run the service.
    Serve,
    /// Validate the config and the stored projects.
    Check,
    /// Set the admin password (stored as an argon2id hash in the config).
    SetPassword {
        /// Read the password as one line from stdin (no prompts, no repeat).
        #[arg(long)]
        stdin: bool,
    },
}

fn main() {
    let cli = Cli::parse();
    let config_path = expand_tilde(&cli.config);
    let result = match cli.command {
        Command::SetPassword { stdin } => set_password(&config_path, stdin),
        Command::Serve => serve(&config_path),
        Command::Check => check(&config_path),
    };
    if let Err(e) = result {
        eprintln!("error: {e:#}");
        std::process::exit(1);
    }
}

fn serve(config_path: &Path) -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();
    let cfg = geekom_updater::config::ServiceConfig::load(config_path)?;
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?
        .block_on(geekom_updater::app::serve(cfg))
}

fn check(config_path: &Path) -> anyhow::Result<()> {
    let cfg = match geekom_updater::config::ServiceConfig::load(config_path) {
        Ok(cfg) => cfg,
        Err(e) => {
            println!("✘ config loaded: {e:#}");
            std::process::exit(1);
        }
    };
    let report = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?
        .block_on(geekom_updater::check::run_check(&cfg));
    for line in report.render() {
        println!("{line}");
    }
    if !report.ok() {
        std::process::exit(1);
    }
    Ok(())
}

fn set_password(config_path: &Path, from_stdin: bool) -> anyhow::Result<()> {
    // Fail early (before prompting) if the config is missing.
    std::fs::metadata(config_path)
        .with_context(|| format!("reading config {}", config_path.display()))?;
    let password = if from_stdin {
        let mut line = String::new();
        std::io::stdin().read_line(&mut line)?;
        line.trim_end_matches(['\n', '\r']).to_string()
    } else {
        let first = rpassword::prompt_password("New admin password: ")?;
        let second = rpassword::prompt_password("Repeat: ")?;
        if first != second {
            bail!("passwords do not match");
        }
        first
    };
    set_password_in(config_path, &password)?;
    println!("Admin password updated in {}", config_path.display());
    Ok(())
}

/// Validate, hash and store `password` in the config at `config_path`.
fn set_password_in(config_path: &Path, password: &str) -> anyhow::Result<()> {
    if password.chars().count() < MIN_PASSWORD_LEN {
        bail!("password must be at least {MIN_PASSWORD_LEN} characters");
    }
    let text = std::fs::read_to_string(config_path)
        .with_context(|| format!("reading config {}", config_path.display()))?;
    let hash = hash_password(password)?;
    let updated = write_hash(&text, &hash)?;
    write_atomic(config_path, &updated)
}

/// Write via a same-directory temp file created with the target's mode (0600 if
/// unknown), fsync, then rename over the target. The temp file is removed on failure.
fn write_atomic(path: &Path, contents: &str) -> anyhow::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};

    let mode = std::fs::metadata(path)
        .map(|m| m.mode() & 0o7777)
        .unwrap_or(0o600);
    let mut tmp_name = path.as_os_str().to_owned();
    tmp_name.push(".tmp");
    let tmp = PathBuf::from(tmp_name);
    match std::fs::remove_file(&tmp) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e).with_context(|| format!("removing stale {}", tmp.display())),
    }
    let result = (|| -> anyhow::Result<()> {
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(mode)
            .open(&tmp)
            .with_context(|| format!("creating {}", tmp.display()))?;
        // umask may have stripped bits; restore the exact mode.
        f.set_permissions(std::os::unix::fs::PermissionsExt::from_mode(mode))
            .with_context(|| format!("setting mode on {}", tmp.display()))?;
        f.write_all(contents.as_bytes())
            .with_context(|| format!("writing {}", tmp.display()))?;
        f.sync_all()
            .with_context(|| format!("syncing {}", tmp.display()))?;
        std::fs::rename(&tmp, path).with_context(|| format!("replacing {}", path.display()))
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn config_with_mode(dir: &Path, mode: u32) -> PathBuf {
        let p = dir.join("config.toml");
        std::fs::write(&p, "# keep me\nport = 7878\n").unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(mode)).unwrap();
        p
    }

    #[test]
    fn set_password_in_writes_verifiable_hash_and_keeps_mode() {
        let dir = tempfile::tempdir().unwrap();
        let p = config_with_mode(dir.path(), 0o600);
        set_password_in(&p, "a long enough password").unwrap();
        let text = std::fs::read_to_string(&p).unwrap();
        assert!(text.contains("# keep me"));
        let doc: toml_edit::DocumentMut = text.parse().unwrap();
        let hash = doc["admin_password_hash"].as_str().unwrap();
        assert!(geekom_updater::auth::verify_password(
            hash,
            "a long enough password"
        ));
        let mode = std::fs::metadata(&p).unwrap().permissions().mode() & 0o7777;
        assert_eq!(mode, 0o600);
        assert!(!dir.path().join("config.toml.tmp").exists());
    }

    #[test]
    fn set_password_in_rejects_short_and_leaves_file() {
        let dir = tempfile::tempdir().unwrap();
        let p = config_with_mode(dir.path(), 0o600);
        assert!(set_password_in(&p, "short").is_err());
        assert_eq!(
            std::fs::read_to_string(&p).unwrap(),
            "# keep me\nport = 7878\n"
        );
    }

    #[test]
    fn stale_tmp_is_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let p = config_with_mode(dir.path(), 0o640);
        std::fs::write(dir.path().join("config.toml.tmp"), "junk").unwrap();
        set_password_in(&p, "a long enough password").unwrap();
        let mode = std::fs::metadata(&p).unwrap().permissions().mode() & 0o7777;
        assert_eq!(mode, 0o640);
        assert!(!dir.path().join("config.toml.tmp").exists());
    }

    #[test]
    fn failed_rename_removes_tmp() {
        let dir = tempfile::tempdir().unwrap();
        // Target is a non-empty directory: rename of a file over it fails.
        let target = dir.path().join("config.toml");
        std::fs::create_dir(&target).unwrap();
        std::fs::write(target.join("x"), "x").unwrap();
        assert!(write_atomic(&target, "data").is_err());
        assert!(!dir.path().join("config.toml.tmp").exists());
    }
}
