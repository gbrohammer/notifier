//! Shared logic for the notifier daemon, command-line tool and window.

pub mod ai;
pub mod answered;
pub mod atlassian;
pub mod autostart;
pub mod boards;
pub mod check;
pub mod config;
pub mod derive;
pub mod done;
pub mod find;
pub mod github;
pub mod groups;
pub mod inbox;
pub mod intake;
pub mod model;
pub mod notes;
pub mod pagerduty;
pub mod reviews;
pub mod secret;
pub mod store;
pub mod sync;
pub mod tickets;
pub mod tools;
pub mod update;
pub mod view;
pub mod web;
pub mod when;

/// Current time in Unix seconds.
pub fn now() -> i64 {
    jiff::Timestamp::now().as_second()
}

/// Open a web page in the default browser.
pub fn open_url(url: &str) -> anyhow::Result<()> {
    anyhow::ensure!(
        url.starts_with("https://") || url.starts_with("http://"),
        "not a web address: {url}"
    );
    let mut cmd = if cfg!(target_os = "macos") {
        tools::command("open")
    } else if cfg!(windows) {
        let mut c = tools::command("rundll32");
        c.arg("url.dll,FileProtocolHandler");
        c
    } else {
        tools::command("xdg-open")
    };
    cmd.arg(url)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    let status = cmd.status()?;
    anyhow::ensure!(status.success(), "could not open {url}");
    Ok(())
}
