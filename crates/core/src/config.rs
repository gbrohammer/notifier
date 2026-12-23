use anyhow::{Context, Result};
use serde::Deserialize;
use std::path::PathBuf;

/// Checking more often would load the computer and the services for little gain.
pub const MIN_CHECK_MINUTES: u64 = 15;

/// Settings from `config.toml`. Every field is optional in the file.
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    /// Minutes between checks of all sources, at least 15. The settings page overrides it.
    pub check_minutes: u64,
    /// Hours before an unread item that needs you is shown again. 0 turns it off.
    pub reminder_hours: i64,
    /// Also treat review requests to your teams as requests to you.
    pub team_reviews: bool,
    /// List a review request only if at most this many people were asked, you included.
    /// Larger groups usually mean the whole team was added. 0 lists every request.
    pub review_max_people: usize,
    /// Event kinds that show a popup which stays until dealt with.
    pub popups: Vec<String>,
    /// Show a short message for every other new or changed task.
    pub toasts: bool,
    /// Let Claude read unexpected errors of the command-line tools and suggest a fix.
    pub ai_errors: bool,
    /// Claude model for background work.
    pub ai_model: String,
    /// Bots that use normal user accounts.
    pub extra_bots: Vec<String>,
    /// Jira project keys, such as ["ABC"]. Empty accepts any plausible key.
    pub ticket_projects: Vec<String>,
    /// Command used to reach GitHub.
    pub gh: String,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            check_minutes: MIN_CHECK_MINUTES,
            reminder_hours: 4,
            team_reviews: false,
            review_max_people: 2,
            popups: ["mention", "review_requested", "assigned", "incident", "build_failed"]
                .map(String::from)
                .to_vec(),
            toasts: true,
            ai_errors: true,
            ai_model: "haiku".into(),
            extra_bots: vec![],
            ticket_projects: vec![],
            gh: "gh".into(),
        }
    }
}

fn dirs() -> Result<directories::ProjectDirs> {
    directories::ProjectDirs::from("", "", "notifier").context("no home directory found")
}

pub fn config_path() -> Result<PathBuf> {
    Ok(dirs()?.config_dir().join("config.toml"))
}

/// Folder for the database. `NOTIFIER_DATA_DIR` overrides it, for testing.
pub fn data_dir() -> Result<PathBuf> {
    match std::env::var_os("NOTIFIER_DATA_DIR") {
        Some(d) => Ok(d.into()),
        None => Ok(dirs()?.data_dir().to_path_buf()),
    }
}

impl Config {
    /// The program to run for a tool.
    pub fn program(&self, tool: crate::tools::Tool) -> &str {
        match tool {
            crate::tools::Tool::Gh => &self.gh,
            other => other.name(),
        }
    }

    /// Changes when a setting that decides which tasks exist changes. The number is raised
    /// when the rules in the code change.
    pub fn rules(&self) -> String {
        format!(
            "2 {} {} {:?} {:?}",
            self.team_reviews, self.review_max_people, self.extra_bots, self.ticket_projects
        )
    }

    pub fn load() -> Result<Config> {
        let path = config_path()?;
        let text = match std::fs::read_to_string(&path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Config::default()),
            Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
        };
        let c: Config =
            toml::from_str(&text).with_context(|| format!("in {}", path.display()))?;
        for p in &c.popups {
            anyhow::ensure!(
                crate::model::Kind::parse(p).is_some(),
                "unknown popup kind \"{p}\" in {}",
                path.display()
            );
        }
        Ok(c)
    }
}
