//! The command-line tools this app relies on, and whether they are signed in.

use anyhow::{Context, Result, bail};
use std::io::{ErrorKind, Read, Write};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tool {
    Gh,
    Twg,
    Claude,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
    Ok,
    SignedOut,
    Missing,
    /// Offline or an unexpected answer. Never treated as signed out.
    Unknown,
}

impl Tool {
    pub fn name(self) -> &'static str {
        match self {
            Tool::Gh => "gh",
            Tool::Twg => "twg",
            Tool::Claude => "claude",
        }
    }

    fn service(self) -> &'static str {
        match self {
            Tool::Gh => "GitHub",
            Tool::Twg => "Jira and Confluence",
            Tool::Claude => "Claude",
        }
    }

    /// Title and explanation of the task for a problem the user has to fix.
    pub fn problem(self, access: Access) -> Option<(String, String)> {
        let service = self.service();
        let login = match self {
            Tool::Gh => "gh auth login",
            Tool::Twg => "twg login",
            Tool::Claude => "claude auth login",
        };
        match access {
            Access::SignedOut => {
                Some((format!("Sign in to {service}"), format!("Signed out. Run in a terminal: {login}")))
            }
            // Only GitHub is required.
            Access::Missing if self == Tool::Gh => Some((
                "Install the GitHub command-line tool".into(),
                "The program gh was not found, so GitHub is not being checked".into(),
            )),
            _ => None,
        }
    }

    /// Ask the tool whether it is signed in. Also returns its error output.
    pub fn check(self, program: &str) -> (Access, String) {
        let args: &[&str] = match self {
            Tool::Gh => &["api", "user", "--silent"],
            Tool::Twg => &["whoami", "--output", "json"],
            Tool::Claude => &["auth", "status"],
        };
        let mut cmd = Command::new(program);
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
