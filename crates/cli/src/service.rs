//! Runs the daemon at login, through systemd.

use anyhow::{Context, Result, ensure};
use clap::Subcommand;
use std::path::PathBuf;
use std::process::Command;

const UNIT: &str = "notifier.service";

#[derive(Subcommand)]
pub enum Action {
    /// Start now and at every login
    Install,
    /// Stop, and no longer start at login
    Uninstall,
    /// Show whether it is running
    Status,
}

pub fn run(action: Action) -> Result<()> {
    ensure!(cfg!(target_os = "linux"), "the service is only set up for Linux so far; run notifier-daemon yourself");
    match action {
        Action::Install => {
            let daemon = std::env::current_exe()?.with_file_name("notifier-daemon");
            ensure!(daemon.is_file(), "{} is missing; put both programs in the same folder", daemon.display());
            let file = unit_file()?;
            std::fs::create_dir_all(file.parent().context("no unit folder")?)?;
            // gh may live outside the default service PATH, for example in Homebrew.
            let path = std::env::var("PATH").unwrap_or_default();
            std::fs::write(&file, unit(&daemon.to_string_lossy(), &path))?;
            systemctl(&["daemon-reload"])?;
            systemctl(&["enable", UNIT])?;
            systemctl(&["restart", UNIT])?;
            println!("Running, and will start at login.\nLog: journalctl --user -u {UNIT}");
        }
        Action::Uninstall => {
            systemctl(&["disable", "--now", UNIT])?;
            std::fs::remove_file(unit_file()?)?;
            systemctl(&["daemon-reload"])?;
            println!("Stopped and removed. Your tasks are kept.");
        }
        Action::Status => {
            // systemctl reports a stopped service through its exit code; the text is enough.
            Command::new("systemctl").args(["--user", "--no-pager", "status", UNIT]).status()?;
        }
    }
    Ok(())
}

fn unit_file() -> Result<PathBuf> {
    let base = directories::BaseDirs::new().context("no home directory found")?;
    Ok(base.config_dir().join("systemd/user").join(UNIT))
}

fn unit(daemon: &str, path: &str) -> String {
    let quote = |s: &str| s.replace('\\', "\\\\").replace('"', "\\\"").replace('%', "%%");
    format!(
        "[Unit]
Description=Notifier: mentions, reviews and tasks
PartOf=graphical-session.target
After=graphical-session.target

[Service]
ExecStart=\"{}\"
Environment=\"PATH={}\"
Restart=on-failure
RestartSec=30
NoNewPrivileges=true

[Install]
WantedBy=graphical-session.target
",
        quote(daemon).replace('$', "$$"),
        quote(path)
    )
}

fn systemctl(args: &[&str]) -> Result<()> {
    let ok = Command::new("systemctl").arg("--user").args(args).status()?.success();
    ensure!(ok, "systemctl --user {} failed", args.join(" "));
    Ok(())
}
