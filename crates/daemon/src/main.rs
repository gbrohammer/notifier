//! Background service: polls GitHub, shows popups, and reminds.

mod popup;
#[cfg(target_os = "linux")]
mod tray;

use anyhow::{Context, Result};
use notifier_core::ai;
use notifier_core::config::{self, Config};
use notifier_core::model::{Fresh, Kind};
use notifier_core::store::Store;
use notifier_core::sync::{self, Outcome};
use notifier_core::tools::{Access, Tool};
use popup::Popup;
use std::time::Duration;

const TICK: Duration = Duration::from_secs(15);
const MAX_WAIT: i64 = 15 * 60;
/// How often to ask the other tools whether they are signed in, and how often while one is not.
const ACCESS_EVERY: i64 = 3600;
const ACCESS_RETRY: i64 = 120;
/// Failures in a row before Claude is asked what is wrong.
const ASK_AFTER: u32 = 3;
/// More new items than this in one go are shown as a single popup.
const MAX_POPUPS: usize = 3;

fn main() -> Result<()> {
    let config = Config::load()?;
    let mut store = Store::open_default()?;
    let lock = std::fs::File::create(config::data_dir()?.join("daemon.lock"))?;
    if lock.try_lock().is_err() {
        anyhow::bail!("notifier-daemon is already running");
    }
    println!("started, checking GitHub every {} s", config.poll_seconds);

    #[cfg(target_os = "linux")]
    let tray = tray::start();

    let normal = config.poll_seconds as i64;
    let mut wait = normal;
    let mut failures = 0;
    let mut next_sync = 0;
    let mut next_clean = 0;
    let mut next_access = 0;
    let mut gh = Health::new(Tool::Gh);
    let mut others = [Health::new(Tool::Twg), Health::new(Tool::Claude)];
    loop {
        // Wall-clock times, so that a laptop waking from sleep checks at once.
        let now = notifier_core::now();
        if now >= next_sync {
            match sync::github(&mut store, &config) {
                Ok(outcome) => {
                    if failures > 0 {
                        println!("GitHub works again");
                    }
                    (failures, wait) = (0, normal);
                    gh.update(&mut store, &config, Access::Ok, "");
                    announce(outcome, &config);
                }
                Err(e) => {
                    failures += 1;
                    // A check that works while the sync fails is still a failure.
                    let state = match Tool::Gh.check(&config.gh).0 {
                        Access::Ok => Access::Unknown,
                        other => other,
                    };
                    let known = gh.update(&mut store, &config, state, &format!("{e:#}"));
                    eprintln!("GitHub check failed: {e:#}");
                    // While signed out, look often, so that signing in works at once.
                    wait = if matches!(state, Access::SignedOut | Access::Missing) { normal } else { (wait * 2).min(MAX_WAIT) };
                    // Silence would look the same as "nothing new".
                    if failures == 5 && !known {
                        Popup::info("Notifier cannot reach GitHub", &format!("{e:#}. It keeps trying.")).show();
                    }
                }
            }
            next_sync = notifier_core::now() + wait;
        }
        if now >= next_access {
            next_access = now + ACCESS_EVERY;
            for h in &mut others {
                let (state, error) = h.tool.check(h.tool.name());
                h.update(&mut store, &config, state, &error);
                if matches!(state, Access::SignedOut | Access::Unknown) {
                    next_access = now + ACCESS_RETRY;
                }
            }
        }
        if let Err(e) = timers(&store, &config, now) {
            eprintln!("timers: {e:#}");
        }
        if now >= next_clean {
            store.clean(now).context("cleaning up")?;
            next_clean = now + 86400;
        }
        #[cfg(target_os = "linux")]
        if let Some(tray) = &tray {
            tray::update(tray, store.count_needing_you(now)?);
        }
        std::thread::sleep(TICK);
    }
}

/// Health of one command-line tool.
struct Health {
    tool: Tool,
    failures: u32,
    /// Error that Claude has already been asked about.
    asked: String,
}

impl Health {
    fn new(tool: Tool) -> Health {
        Health { tool, failures: 0, asked: String::new() }
    }

    /// Keep the task about this tool up to date. Returns whether the user has to act.
    fn update(&mut self, store: &mut Store, config: &Config, state: Access, error: &str) -> bool {
        let name = self.tool.name();
        self.failures = if state == Access::Unknown { self.failures + 1 } else { 0 };
        let problem = match state {
            Access::Unknown => match self.advice(config, error) {
                Some(p) => Some(p),
                // Not understood, or it passes by itself: leave things as they are.
                None => return store.tool_has_problem(name).unwrap_or(false),
            },
            _ => {
                self.asked.clear();
                self.tool.problem(state)
            }
        };
        let act = problem.is_some();
        match store.set_tool_problem(name, problem, notifier_core::now()) {
            Ok(Some(new)) => {
                println!("{name}: {}", new.text);
                announce(Outcome { first: false, fresh: vec![new] }, config);
            }
            Ok(None) => {}
            Err(e) => eprintln!("{name}: {e:#}"),
        }
        act
    }

    /// Ask Claude about an error that keeps coming back, once per different error.
    fn advice(&mut self, config: &Config, error: &str) -> Option<(String, String)> {
        // Numbers such as times and ids differ each time.
        let same: String = error.chars().filter(|c| !c.is_ascii_digit()).collect();
        let ask = config.ai_errors
            && self.tool != Tool::Claude
            && self.failures >= ASK_AFTER
            && !same.trim().is_empty()
            && self.asked != same;
        if !ask {
            return None;
        }
        self.asked = same;
        match ai::explain_error(config, self.tool.name(), error) {
            Ok(a) if a.user_must_act => Some((a.title, format!("{} (suggested by Claude)", a.fix))),
            Ok(a) => {
                println!("{}: {} (should pass by itself)", self.tool.name(), a.title);
                None
            }
            Err(e) => {
                eprintln!("could not ask Claude: {e:#}");
                None
            }
        }
    }
}

fn announce(outcome: Outcome, config: &Config) {
    let (wanted, other): (Vec<_>, Vec<_>) =
        outcome.fresh.into_iter().partition(|f| config.popups.iter().any(|p| p == f.kind.as_str()));
    if outcome.first || wanted.len() > MAX_POPUPS {
        let title = if outcome.first { "Notifier is set up" } else { "Several things need you" };
        let found = counts(wanted.iter().map(|f| f.kind));
        let found = if found.is_empty() { "Nothing needs you right now".into() } else { found };
        Popup::info(title, &format!("{found}. Run “notifier list” to see your tasks.")).show();
    } else {
        show_each(wanted, false);
    }
    // The first sync finds everything at once, which is not news.
    if config.toasts && !outcome.first {
        if other.len() > MAX_POPUPS {
            Popup::info("Tasks updated", &counts(other.iter().map(|f| f.kind))).show();
        } else {
            show_each(other, true);
        }
    }
}

fn show_each(news: Vec<Fresh>, toast: bool) {
    for f in news {
        let title = match f.kind {
            Kind::Mention => "You were mentioned",
            Kind::ReviewRequested => "Your review is wanted",
            Kind::Assigned => "Assigned to you",
            Kind::BuildFailed => "Build failed on your PR",
            Kind::ChangesRequested => "Changes requested",
            Kind::Approved => "Approved",
            Kind::Comment | Kind::BotComment => "New comment",
            Kind::SignIn => {
                Popup::task(f.task_id, &f.task_title, &f.text, "").show();
                continue;
            }
            Kind::Created => "New task",
            Kind::Closed => "Task finished",
        };
        let body = match f.kind {
            Kind::Created | Kind::Closed => f.task_title,
            _ => format!("{}\n{}", f.text, f.task_title),
        };
        let popup = Popup::task(f.task_id, title, &body, &f.url);
        if toast { popup.brief().show() } else { popup.show() }
    }
}

/// For example `1 mention, 23 review requests`.
fn counts(kinds: impl Iterator<Item = Kind>) -> String {
    let all: Vec<Kind> = kinds.collect();
    let mut parts = vec![];
    for k in Kind::ALL {
        let n = all.iter().filter(|a| **a == k).count();
        let name = match k {
            Kind::Mention => "mention",
            Kind::ReviewRequested => "review request",
            Kind::Assigned => "assignment",
            Kind::BuildFailed => "failed build",
            Kind::ChangesRequested => "change request",
            Kind::Approved => "approval",
            Kind::Comment => "comment",
            Kind::BotComment => "bot comment",
            Kind::SignIn => "sign-in",
            Kind::Created => "new task",
            Kind::Closed => "finished task",
        };
        if n > 0 {
            parts.push(format!("{n} {name}{}", if n == 1 { "" } else { "s" }));
        }
    }
    parts.join(", ")
}

fn timers(store: &Store, config: &Config, now: i64) -> Result<()> {
    let first_link = |id| -> Result<String> {
        Ok(store.links(id)?.into_iter().map(|l| l.url).find(|u| !u.is_empty()).unwrap_or_default())
    };
    for t in store.wake_snoozed(now)? {
        Popup::task(t.id, "Snooze is over", &t.title, &first_link(t.id)?).show();
    }
    for t in store.take_due(now)? {
        Popup::task(t.id, "Due now", &t.title, &first_link(t.id)?).show();
    }
    let waiting = store.take_reminders(config.reminder_hours, now)?;
    match waiting.as_slice() {
        [] => {}
        [t] => Popup::task(t.id, "Still waiting for you", &t.title, &first_link(t.id)?).show(),
        many => {
            let names: Vec<&str> = many.iter().take(3).map(|t| t.title.as_str()).collect();
            let rest = many.len() - names.len();
            let more = if rest > 0 { format!("\nand {rest} more") } else { String::new() };
            Popup::info(&format!("{} tasks still wait for you", many.len()), &format!("{}{more}", names.join("\n"))).show();
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_read_naturally() {
        let k = [Kind::ReviewRequested, Kind::Mention, Kind::ReviewRequested];
        assert_eq!(counts(k.into_iter()), "1 mention, 2 review requests");
    }
}
