//! The command-line tools this app relies on, and whether they are signed in.

use crate::store::Store;
use anyhow::{Context, Result, bail};
use std::io::{ErrorKind, Read, Write};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tool {
    Gh,
    Twg,
    Claude,
    /// Not a program: a service on the web.
    PagerDuty,
}

/// The user changed a setting that makes the tasks on screen out of date. The check starts when
/// they leave the settings, so that several changes need only one.
pub fn changed(store: &Store, only: Option<Tool>) -> Result<()> {
    let all = store.state("tools_changed")?.is_some_and(|s| s == "all");
    let what = if only == Some(Tool::PagerDuty) && !all { "pagerduty" } else { "all" };
    store.set_state("tools_changed", what)
}

/// The settings are left: ask for a check when something changed.
pub fn settled(store: &Store) -> Result<()> {
    let name = match store.state("tools_changed")?.as_deref() {
        Some("pagerduty") => "pagerduty_now",
        Some("all") => "sync_now",
        _ => return Ok(()),
    };
    store.set_state("tools_changed", "")?;
    store.set_state(name, "1")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
    Ok,
    SignedOut,
    Missing,
    /// Offline or an unexpected answer. Never treated as signed out.
    Unknown,
    /// Keeps failing for a reason the user has to fix.
    Failing,
}

impl Access {
    pub fn as_str(self) -> &'static str {
        match self {
            Access::Ok => "ok",
            Access::SignedOut => "signed_out",
            Access::Missing => "missing",
            Access::Unknown => "unknown",
            Access::Failing => "failing",
        }
    }

    pub fn parse(s: &str) -> Access {
        match s {
            "ok" => Access::Ok,
            "signed_out" => Access::SignedOut,
            "missing" => Access::Missing,
            "failing" => Access::Failing,
            _ => Access::Unknown,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Access::Ok => "Ready",
            Access::SignedOut => "Signed out",
            Access::Missing => "Not installed",
            Access::Unknown => "No answer, perhaps offline",
            Access::Failing => "Not working",
        }
    }
}

/// Last known state of a tool.
#[derive(Debug, Clone, PartialEq)]
pub struct ToolState {
    pub tool: Tool,
    pub access: Access,
    /// What is wrong, when the user has to act.
    pub problem: Option<String>,
    /// None until the tool is first found; then it is switched on.
    pub enabled: Option<bool>,
}

impl Tool {
    pub const ALL: [Tool; 4] = [Tool::Gh, Tool::Twg, Tool::PagerDuty, Tool::Claude];

    pub fn name(self) -> &'static str {
        match self {
            Tool::Gh => "gh",
            Tool::Twg => "twg",
            Tool::Claude => "claude",
            Tool::PagerDuty => "pagerduty",
        }
    }

    pub fn parse(name: &str) -> Option<Tool> {
        Tool::ALL.into_iter().find(|t| t.name() == name)
    }

    pub fn service(self) -> &'static str {
        match self {
            Tool::Gh => "GitHub",
            Tool::Twg => "Jira and Confluence",
            Tool::Claude => "Claude",
            Tool::PagerDuty => "PagerDuty",
        }
    }

    pub fn purpose(self) -> &'static str {
        match self {
            Tool::Gh => "Finds mentions, reviews and builds. Required.",
            Tool::Twg => "Finds your tickets and mentions in comments and pages. Optional.",
            Tool::PagerDuty => "Finds the incidents assigned to you. Done can resolve or reassign them. Optional.",
            Tool::Claude => "Groups and words your tasks, and reads how your Jira boards work. Optional.",
        }
    }

    pub fn required(self) -> bool {
        self == Tool::Gh
    }

    /// Command that fixes this state, to be run by the user in a terminal.
    pub fn command(self, access: Access) -> Option<&'static str> {
        match (access, self) {
            (Access::Missing, Tool::Gh) if cfg!(windows) => Some("winget install --id GitHub.cli"),
            (Access::Missing, Tool::Gh) => has_brew().then_some("brew install gh"),
            (Access::Missing, Tool::Twg) if cfg!(windows) => None,
            (Access::Missing, Tool::Twg) => Some(
                "curl -fsSL https://teamwork-graph.atlassian.com/cli/install | DO_NOT_TRACK=1 bash -s -- --skip-skills",
            ),
            (Access::Missing, Tool::Claude) if cfg!(windows) => {
                Some("powershell -Command \"irm https://claude.ai/install.ps1 | iex\"")
            }
            (Access::Missing, Tool::Claude) => Some("curl -fsSL https://claude.ai/install.sh | bash"),
            (Access::SignedOut, Tool::Gh) => Some("gh auth login"),
            (Access::SignedOut, Tool::Twg) => Some("twg login"),
            (Access::SignedOut, Tool::Claude) => Some("claude auth login"),
            _ => None,
        }
    }

    /// Page with install instructions, for when there is no command.
    pub fn page(self) -> &'static str {
        match self {
            Tool::Gh => "https://cli.github.com",
            Tool::Twg => "https://developer.atlassian.com/cloud/twg-cli/getting-started/installation/",
            Tool::PagerDuty => "https://docs.pagerduty.com/developer/register-an-app",
            Tool::Claude => "https://code.claude.com/docs/en/setup",
        }
    }

    /// One line for the user when this state keeps the app from working.
    pub fn problem(self, access: Access) -> Option<String> {
        match access {
            Access::SignedOut => Some(format!("Signed out of {}", self.service())),
            Access::Missing if self.required() => Some(format!("{} is not being checked: {} is not installed", self.service(), self.name())),
            _ => None,
        }
    }

    /// Ask the tool whether it is signed in. Also returns its error output.
    pub fn check(self, program: &str) -> (Access, String) {
        let args: &[&str] = match self {
            Tool::Gh => &["api", "user", "--silent"],
            Tool::Twg => &["whoami", "--output", "json"],
            Tool::Claude => &["auth", "status"],
            Tool::PagerDuty => return crate::pagerduty::check(),
        };
        let mut cmd = command(program);
        cmd.args(args).env("GH_PROMPT_DISABLED", "1");
        match run(cmd, None, Duration::from_secs(30)) {
            Ok(out) => (self.judge(&out), String::from_utf8_lossy(&out.stderr).into_owned()),
            Err(e) if is_missing(&e) => (Access::Missing, String::new()),
            Err(e) => (Access::Unknown, format!("{e:#}")),
        }
    }

    fn judge(self, out: &Output) -> Access {
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        let signed_out = match self {
            Tool::Gh => out.status.code() == Some(4) || stderr.contains("HTTP 401"),
            Tool::Twg => stdout.contains("\"AUTH_REQUIRED\""),
            Tool::Claude => serde_json::from_str::<serde_json::Value>(&stdout)
                .is_ok_and(|v| v["loggedIn"] == false),
            Tool::PagerDuty => false,
        };
        match (signed_out, out.status.success()) {
            (true, _) => Access::SignedOut,
            (false, true) => Access::Ok,
            _ => Access::Unknown,
        }
    }
}

fn is_missing(e: &anyhow::Error) -> bool {
    e.downcast_ref::<std::io::Error>().is_some_and(|e| e.kind() == ErrorKind::NotFound)
}

/// A command that opens no console window on Windows.
pub fn command(program: &str) -> Command {
    #[allow(unused_mut)]
    let mut c = Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        c.creation_flags(CREATE_NO_WINDOW);
    }
    c
}

/// Folders where the tools are usually installed. An app started from the desktop often gets
/// a shorter search path than a terminal, and a new install is not on it until the next login.
pub fn search_path() -> Option<std::ffi::OsString> {
    let home = directories::BaseDirs::new()?.home_dir().to_path_buf();
    let mut more = vec![home.join(".local/bin")];
    if cfg!(windows) {
        let var = |name: &str| std::env::var_os(name).map(std::path::PathBuf::from);
        more.extend(var("ProgramFiles").map(|p| p.join("GitHub CLI")));
        more.extend(var("LOCALAPPDATA").map(|p| p.join(r"Microsoft\WinGet\Links")));
    } else {
        more.extend(["/opt/homebrew/bin", "/usr/local/bin", "/home/linuxbrew/.linuxbrew/bin"].map(Into::into));
    }
    let old = std::env::var_os("PATH").unwrap_or_default();
    let mut all: Vec<_> = std::env::split_paths(&old).collect();
    for dir in more {
        if !all.contains(&dir) {
            all.push(dir);
        }
    }
    std::env::join_paths(all).ok()
}

fn has_brew() -> bool {
    let mut cmd = command("brew");
    cmd.arg("--prefix");
    run(cmd, None, Duration::from_secs(5)).is_ok_and(|o| o.status.success())
}

/// Open a terminal that runs one of the commands from [`Tool::command`].
pub fn run_in_terminal(command: &'static str) -> Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // cmd has its own quoting rules, so pass the line as it is.
        let mut c = self::command("cmd");
        c.raw_arg(format!("/c start \"Notifier\" cmd /k {command}"));
        let status = c.status().context("opening a terminal")?;
        anyhow::ensure!(status.success(), "could not open a terminal; copy the command and run it yourself");
        Ok(())
    }
    #[cfg(not(windows))]
    unix_terminal(command)
}

#[cfg(not(windows))]
fn unix_terminal(command: &'static str) -> Result<()> {
    let bash = format!("echo '$ {command}'; {command}; echo; read -rp 'Press Enter to close. '");
    let candidates: Vec<Vec<&str>> = if cfg!(target_os = "macos") {
        vec![vec![
            "osascript",
            "-e",
            "on run argv",
            "-e",
            "tell application \"Terminal\" to do script (item 1 of argv)",
            "-e",
            "tell application \"Terminal\" to activate",
            "-e",
            "end run",
            command,
        ]]
    } else {
        [["konsole", "-e"], ["ptyxis", "--"], ["gnome-terminal", "--"], ["xterm", "-e"]]
            .iter()
            .map(|t| [&t[..], &["bash", "-c", &bash]].concat())
            .collect()
    };
    for c in candidates {
        let started = Command::new(c[0])
            .args(&c[1..])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
        match started {
            Ok(mut child) => {
                std::thread::spawn(move || child.wait());
                return Ok(());
            }
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => return Err(e).context("opening a terminal"),
        }
    }
    bail!("no terminal found; copy the command and run it yourself")
}

/// Run a program to the end, and stop it if it takes longer than `limit`.
pub fn run(mut cmd: Command, input: Option<Vec<u8>>, limit: Duration) -> Result<Output> {
    let name = cmd.get_program().to_string_lossy().into_owned();
    let mut child = cmd
        .stdin(if input.is_some() { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("could not run \"{name}\""))?;
    let stdin = child.stdin.take();
    let mut stdout = child.stdout.take().context("no output pipe")?;
    let mut stderr = child.stderr.take().context("no error pipe")?;
    std::thread::scope(|s| {
        // Each pipe has its own thread, so that a full one cannot block the others.
        s.spawn(move || {
            if let (Some(mut pipe), Some(data)) = (stdin, input) {
                // The program may stop reading early; its exit code tells the story.
                let _ = pipe.write_all(&data);
            }
        });
        let out = s.spawn(move || read(&mut stdout));
        let err = s.spawn(move || read(&mut stderr));
        let start = Instant::now();
        let status = loop {
            if let Some(status) = child.try_wait()? {
                break status;
            }
            if start.elapsed() > limit {
                let _ = child.kill();
                let _ = child.wait();
                bail!("{name} did not answer within {} s", limit.as_secs());
            }
            std::thread::sleep(Duration::from_millis(25));
        };
        let (Ok(stdout), Ok(stderr)) = (out.join(), err.join()) else {
            bail!("reading from {name} failed");
        };
        Ok(Output { status, stdout, stderr })
    })
}

fn read(pipe: &mut impl Read) -> Vec<u8> {
    let mut data = vec![];
    let _ = pipe.read_to_end(&mut data);
    data
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn changes_start_one_check_when_the_settings_are_left() {
        let s = Store::in_memory().unwrap();
        let asked = |name| s.state(name).unwrap().is_some_and(|v| v == "1");
        settled(&s).unwrap();
        assert!(!asked("sync_now") && !asked("pagerduty_now"));
        changed(&s, Some(Tool::PagerDuty)).unwrap();
        assert!(!asked("pagerduty_now"));
        settled(&s).unwrap();
        assert!(asked("pagerduty_now") && !asked("sync_now"));
        changed(&s, None).unwrap();
        changed(&s, Some(Tool::PagerDuty)).unwrap();
        settled(&s).unwrap();
        assert!(asked("sync_now"));
    }

    fn sh(script: &str) -> Command {
        let mut c = Command::new("sh");
        c.args(["-c", script]);
        c
    }

    fn judged(tool: Tool, script: &str) -> Access {
        tool.judge(&run(sh(script), None, Duration::from_secs(5)).unwrap())
    }

    #[test]
    fn tells_signed_out_from_offline() {
        assert_eq!(judged(Tool::Gh, "exit 4"), Access::SignedOut);
        assert_eq!(judged(Tool::Gh, "echo 'gh: Bad credentials (HTTP 401)' >&2; exit 1"), Access::SignedOut);
        assert_eq!(judged(Tool::Gh, "echo 'connection refused' >&2; exit 1"), Access::Unknown);
        assert_eq!(judged(Tool::Gh, "exit 0"), Access::Ok);
        assert_eq!(judged(Tool::Twg, r#"echo '{"error":{"code":"AUTH_REQUIRED"}}'; exit 77"#), Access::SignedOut);
        assert_eq!(judged(Tool::Twg, "exit 1"), Access::Unknown);
        assert_eq!(judged(Tool::Claude, r#"echo '{"loggedIn": false}'; exit 1"#), Access::SignedOut);
        assert_eq!(judged(Tool::Claude, r#"echo '{"loggedIn": true}'"#), Access::Ok);
        assert_eq!(judged(Tool::Claude, "echo oops; exit 1"), Access::Unknown);
    }

    #[test]
    fn only_a_missing_gh_is_a_problem() {
        assert_eq!(Tool::Gh.check("/nonexistent/gh").0, Access::Missing);
        assert!(Tool::Gh.problem(Access::Missing).is_some());
        assert!(Tool::Twg.problem(Access::Missing).is_none());
        assert!(Tool::Gh.problem(Access::Unknown).is_none());
        for t in Tool::ALL {
            assert_eq!(Tool::parse(t.name()), Some(t));
            for a in [Access::Missing, Access::SignedOut] {
                // The terminal script puts the command between single quotes.
                assert!(!t.command(a).unwrap_or_default().contains('\''));
            }
        }
    }

    #[test]
    fn stops_a_hanging_program_and_copes_with_much_output() {
        let start = Instant::now();
        assert!(run(sh("exec sleep 20"), None, Duration::from_millis(200)).is_err());
        assert!(start.elapsed() < Duration::from_secs(5));
        let big = vec![b'x'; 300_000];
        let out = run(sh("cat"), Some(big.clone()), Duration::from_secs(10)).unwrap();
        assert_eq!(out.stdout, big);
    }
}
