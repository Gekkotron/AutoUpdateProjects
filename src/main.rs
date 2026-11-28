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
    SetPassword,
}

fn main() {
    let cli = Cli::parse();
    let config_path = expand_tilde(&cli.config);
    let result = match cli.command {
        Command::SetPassword => set_password(&config_path),
        Command::Serve | Command::Check => {
            eprintln!("not implemented yet");
            std::process::exit(2);
        }
    };
    if let Err(e) = result {
        eprintln!("error: {e:#}");
        std::process::exit(1);
    }
}

fn set_password(config_path: &Path) -> anyhow::Result<()> {
    let text = std::fs::read_to_string(config_path)
        .with_context(|| format!("reading config {}", config_path.display()))?;
    let first = rpassword::prompt_password("New admin password: ")?;
    let second = rpassword::prompt_password("Repeat: ")?;
    if first != second {
        bail!("passwords do not match");
    }
    if first.chars().count() < MIN_PASSWORD_LEN {
        bail!("password must be at least {MIN_PASSWORD_LEN} characters");
    }
    let hash = hash_password(&first)?;
    let updated = write_hash(&text, &hash)?;
    write_atomic(config_path, &updated)?;
    println!("Admin password updated in {}", config_path.display());
    Ok(())
}

/// Write via a temp file in the same directory, then rename over the target.
fn write_atomic(path: &Path, contents: &str) -> anyhow::Result<()> {
    let mut tmp: PathBuf = path.as_os_str().to_owned().into();
    tmp.set_extension("toml.tmp");
    std::fs::write(&tmp, contents).with_context(|| format!("writing {}", tmp.display()))?;
    if let Ok(meta) = std::fs::metadata(path) {
        let _ = std::fs::set_permissions(&tmp, meta.permissions());
    }
    std::fs::rename(&tmp, path).with_context(|| format!("replacing {}", path.display()))?;
    Ok(())
}
