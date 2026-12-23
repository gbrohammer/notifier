//! Starting at login: systemd on Linux, a launch agent on macOS, the Run key on Windows.

use anyhow::{Context, Result, ensure};
use std::path::{Path, PathBuf};
use std::process::Command;

pub const UNIT: &str = "notifier.service";
const RUN_KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";
const AGENT: &str = "io.github.gbrohammer.notifier";

/// The program file that stays when this process ends: for an AppImage, the image.
pub fn program() -> Result<PathBuf> {
    if let Some(image) = std::env::var_os("APPIMAGE") {
        return Ok(image.into());
    }
    Ok(std::env::current_exe()?)
}

pub fn enabled() -> bool {
    if cfg!(windows) {
        let mut c = crate::tools::command("reg");
        c.args(["query", RUN_KEY, "/v", "Notifier"]);
        return quiet(c).is_ok();
    }
    if cfg!(target_os = "macos") {
        return agent_file().is_ok_and(|f| f.is_file());
    }
    systemctl(&["is-enabled", "--quiet", UNIT]).is_ok()
}

/// Takes effect at the next login; a running app keeps running.
pub fn set(on: bool) -> Result<()> {
    let program = program()?;
    let path = program.to_str().context("the program's path is not valid text")?;
    if cfg!(windows) {
        let mut c = crate::tools::command("reg");
        if on {
            c.args(["add", RUN_KEY, "/v", "Notifier", "/t", "REG_SZ", "/d", &format!("\"{path}\" daemon"), "/f"]);
        } else {
            c.args(["delete", RUN_KEY, "/v", "Notifier", "/f"]);
        }
        return quiet(c);
    }
    let (file, text) = if cfg!(target_os = "macos") {
        (agent_file()?, agent(path))
    } else {
        let paths = std::env::var("PATH").unwrap_or_default();
        (unit_file()?, unit(path, &paths, std::env::var_os("APPIMAGE").is_some()))
    };
    if on {
        std::fs::create_dir_all(file.parent().context("no folder")?)?;
        std::fs::write(&file, text)?;
    }
    if cfg!(target_os = "linux") {
        systemctl(&["daemon-reload"])?;
        systemctl(&[if on { "enable" } else { "disable" }, UNIT])?;
    }
    if !on && Path::new(&file).exists() {
        std::fs::remove_file(&file)?;
    }
    Ok(())
}

fn base() -> Result<directories::BaseDirs> {
    directories::BaseDirs::new().context("no home directory found")
}

fn unit_file() -> Result<PathBuf> {
    Ok(base()?.config_dir().join("systemd/user").join(UNIT))
}

fn agent_file() -> Result<PathBuf> {
    Ok(base()?.home_dir().join("Library/LaunchAgents").join(format!("{AGENT}.plist")))
}

fn agent(program: &str) -> String {
    let program = program.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key><string>{AGENT}</string>
  <key>ProgramArguments</key><array><string>{program}</string><string>daemon</string></array>
  <key>RunAtLoad</key><true/>
  <key>LimitLoadToSessionType</key><string>Aqua</string>
</dict>
</plist>
"#
    )
}

fn unit(program: &str, path: &str, appimage: bool) -> String {
    let quote = |s: &str| s.replace('\\', "\\\\").replace('"', "\\\"").replace('%', "%%");
    // An AppImage mounts itself with a set-uid helper, which this setting would block.
    let hardening = if appimage { "" } else { "NoNewPrivileges=true\n" };
    format!(
        "[Unit]
Description=Notifier: mentions, reviews and tasks
PartOf=graphical-session.target
After=graphical-session.target

[Service]
ExecStart=\"{}\" daemon
Environment=\"PATH={}\"
Restart=on-failure
RestartSec=30
{hardening}
[Install]
WantedBy=graphical-session.target
",
        quote(program).replace('$', "$$"),
        quote(path)
    )
}

pub fn systemctl(args: &[&str]) -> Result<()> {
    let mut c = crate::tools::command("systemctl");
    c.arg("--user").args(args);
    quiet(c)
}

fn quiet(mut c: Command) -> Result<()> {
    let out = c.output()?;
    ensure!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr).trim());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files_quote_the_program() {
        let u = unit("/a b/50%/$x", "/bin", false);
        assert!(u.contains("ExecStart=\"/a b/50%%/$$x\" daemon\n") && u.contains("NoNewPrivileges"));
        assert!(!unit("/x.AppImage", "/bin", true).contains("NoNewPrivileges"));
        assert!(agent("/A&B").contains("<string>/A&amp;B</string>"));
    }
}
