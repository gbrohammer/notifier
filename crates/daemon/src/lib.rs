//! Background service: polls GitHub, shows popups, and reminds.

#[cfg(any(windows, test))]
mod badge;
mod popup;
#[cfg(target_os = "linux")]
mod tray;
#[cfg(any(windows, target_os = "macos"))]
mod tray_native;
mod window;

use anyhow::{Context, Result};
use notifier_core::{ai, answered, autostart, check, done, groups, intake, notes, update};
use notifier_core::config::{self, Config};
use notifier_core::model::{Fresh, Kind};
use notifier_core::store::Store;
use notifier_core::sync::{self, Outcome};
use notifier_core::tools::{Access, Tool};
use popup::Popup;
use std::time::Duration;

const TICK: Duration = Duration::from_secs(60);
/// Set for the program that takes over after an update.
const RESTARTED: &str = "NOTIFIER_RESTARTED";
const UPDATE_EVERY: i64 = 3600;
/// At most this often, so that a busy hour does not cost a question per task.
const GROUPS_EVERY: i64 = 600;
const NOTES_EVERY: i64 = 60;
/// Failures in a row before Claude is asked what is wrong.
const ASK_AFTER: u32 = 3;
/// More new items than this in one go are shown as a single popup.
const MAX_POPUPS: usize = 3;

/// Runs until the user quits. If it is running already, only opens the window.
pub fn run() -> Result<()> {
    let store = Store::open_default()?;
    let lock = std::fs::File::create(config::data_dir()?.join("daemon.lock"))?;
    // After an update, the previous version may need a moment to end.
    let restarted = std::env::var_os(RESTARTED).is_some();
    let mut tries = if restarted { 40 } else { 0 };
    while tries > 0 && lock.try_lock().is_err() {
        std::thread::sleep(Duration::from_millis(250));
        tries -= 1;
    }
    if !restarted && lock.try_lock().is_err() || restarted && tries == 0 {
        window::start(&[])?;
        return Ok(());
    }
    let config = Config::load()?;
    if store.state("onboarded")?.is_none() {
        // Collected in the background, so that a closed window does not linger as a process.
        let mut first = window::start(&[])?;
        std::thread::spawn(move || first.wait());
    }
    popup::register();
    update::clean();
    if store.state("version")?.is_some_and(|v| v != update::VERSION) {
        Popup::updated(update::VERSION).show();
    }
    store.set_state("version", update::VERSION)?;
    for key in ["update_status", "update_ready", "update_installed", "update_now"] {
        store.set_state(key, "")?;
    }

    #[cfg(any(windows, target_os = "macos"))]
    return tray_native::run(move |proxy| {
        let result = work(config, store, |needs, unseen, problem| {
            let _ = proxy.send_event(tray_native::Msg::State(needs, unseen, problem));
        });
        if let Err(e) = result {
            eprintln!("{e:#}");
            Popup::info("Notifier stopped", &format!("{e:#}")).show();
            std::process::exit(1);
        }
    });
    #[cfg(target_os = "linux")]
    {
        let tray = tray::start();
        work(config, store, |needs, unseen, problem| {
            if let Some(tray) = &tray {
                tray::update(tray, needs, unseen, problem);
            }
        })
    }
}

fn work(config: Config, mut store: Store, show: impl Fn(usize, usize, Option<String>)) -> Result<()> {
    println!("started, checking every {} s", store.check_every(&config)?);

    let mut failures = 0;
    let mut last_sync = 0;
    let mut next_clean = 0;
    let mut next_groups = 0;
    let mut next_notes = 0;
    let mut next_intake = 0;
    let mut next_access = 0;
    let mut next_inbox = 0;
    let mut next_check = 0;
    // Not at once: at login the network may not be up yet.
    std::thread::Builder::new().stack_size(1 << 20).spawn(|| {
        while let Err(e) = updates() {
            eprintln!("updates: {e:#}");
            std::thread::sleep(Duration::from_secs(60));
        }
    })?;
    let mut gh = Health::new(Tool::Gh);
    let mut others = [Health::new(Tool::Twg), Health::new(Tool::Claude), Health::new(Tool::PagerDuty)];
    loop {
        // Wall-clock times, so that a laptop waking from sleep checks at once.
        let now = notifier_core::now();
        let every = store.check_every(&config)?;
        let sync_now = store.state("sync_now")?.is_some_and(|s| s == "1");
        let due = sync_now || now >= last_sync + every;
        if due {
            store.set_state("sync_now", "")?;
            last_sync = now;
        }
        if due && !store.tool_is_off(Tool::Gh)? {
            store.set_activity("Checking GitHub", now)?;
            match sync::github(&mut store, &config) {
                Ok(outcome) => {
                    if failures > 0 {
                        println!("GitHub works again");
                    }
                    failures = 0;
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
                    gh.update(&mut store, &config, state, &format!("{e:#}"));
                    eprintln!("GitHub check failed: {e:#}");
                    // Silence would look the same as "nothing new".
                    let known = store.tools()?.iter().any(|t| t.tool == Tool::Gh && t.problem.is_some());
                    if failures == 2 && !known {
                        Popup::info("Notifier cannot reach GitHub", &format!("{e:#}. It keeps trying.")).show();
                    }
                }
            }
            store.set_activity("", now)?;
        }
        if sync_now || now >= next_access {
            next_access = now + every;
            for h in &mut others {
                if store.tool_is_off(h.tool)? {
                    continue;
                }
                let (state, error) = h.tool.check(h.tool.name());
                if state == Access::Ok && h.failures > 0 {
                    continue;
                }
                h.update(&mut store, &config, state, &error);
            }
        }
        let ready = |store: &Store, tool: Tool| -> Result<bool> {
            Ok(store.tools()?.iter().any(|t| t.tool == tool && matches!(t.access, Access::Ok | Access::Failing | Access::Unknown) && t.enabled != Some(false)))
        };
        // Before Jira, which can take minutes.
        let asked = store.state("pagerduty_now")?.is_some_and(|s| !s.is_empty());
        if asked {
            store.set_state("pagerduty_now", "")?;
        }
        if (due || asked) && ready(&store, Tool::PagerDuty)? {
            store.set_activity("Reading PagerDuty", now)?;
            match sync::pagerduty(&mut store) {
                Ok(Some(outcome)) => {
                    others[2].update(&mut store, &config, Access::Ok, "");
                    announce(outcome, &config);
                }
                Ok(None) => others[2].update(&mut store, &config, Access::SignedOut, ""),
                Err(e) => {
                    eprintln!("PagerDuty: {e:#}");
                    others[2].update(&mut store, &config, Access::Unknown, &format!("{e:#}"));
                }
            }
            store.set_activity("", now)?;
        }
        let (atlassian, claude) = (ready(&store, Tool::Twg)?, ready(&store, Tool::Claude)?);
        if now >= next_inbox && !store.ticked_off()?.is_empty() && let Err(e) = done::after(done::PROVIDERS, &store, &config) {
            eprintln!("after a finished task: {e:#}");
            next_inbox = now + every;
        }
        if due && atlassian {
            store.set_activity("Reading Jira and Confluence", now)?;
            match sync::atlassian(&mut store, &config, claude) {
                Ok(outcome) => {
                    others[0].update(&mut store, &config, Access::Ok, "");
                    announce(outcome, &config);
                }
                Err(e) => {
                    eprintln!("Jira and Confluence: {e:#}");
                    let state = match Tool::Twg.check(Tool::Twg.name()).0 {
                        Access::Ok => Access::Unknown,
                        other => other,
                    };
                    others[0].update(&mut store, &config, state, &format!("{e:#}"));
                }
            }
            store.set_activity("", now)?;
        }
        // For mentions of every service.
        if due && claude && !store.unread_replies()?.is_empty() {
            store.set_activity("Claude is reading new comments", now)?;
            if let Err(e) = answered::update(&store, &config) {
                eprintln!("reading comments: {e:#}");
            }
            store.set_activity("", now)?;
        }
        // When GitHub does not answer, its pull requests would seem to be gone.
        let off = store.tool_is_off(Tool::Gh)?;
        if (due || now >= next_check && store.check_again()?) && atlassian && claude && (off || failures == 0) && check::enabled(&store)? {
            next_check = 0;
            store.set_activity("Checking your tickets", now)?;
            if let Err(e) = check::update(&mut store, &config, !off, now) {
                eprintln!("checking tickets: {e:#}");
                next_check = now + 300;
            }
            store.set_activity("", now)?;
        }
        if let Err(e) = timers(&store, &config, now) {
            eprintln!("timers: {e:#}");
        }
        // The user just chose another level.
        if store.state("group_now")?.is_some_and(|s| !s.is_empty()) {
            store.set_state("group_now", "")?;
            next_groups = now;
        }
        if now >= next_groups && claude && groups::enabled(&store)? && groups::wanted(&store)? {
            next_groups = now + GROUPS_EVERY;
            store.set_activity("Claude is grouping your tasks", now)?;
            if let Err(e) = groups::update(&mut store, &config) {
                eprintln!("grouping: {e:#}");
                next_groups = now + 3600;
            }
        }
        let github = !store.tool_is_off(Tool::Gh)? && failures == 0;
        if now >= next_intake && claude && intake::enabled(&store)? && store.next_intake(now)?.is_some() {
            store.set_activity("Claude is looking at your task", now)?;
            match intake::next(&mut store, &config, github, now) {
                Ok(None) => {}
                Ok(Some(a)) => Popup::question(a.task_id, &a.question, &a.heading).show(),
                Err(e) => {
                    eprintln!("looking at a new task: {e:#}");
                    next_intake = now + 300;
                }
            }
        }
        if now >= next_notes && claude && github && notes::enabled(&store)? && !notes::wanted(&store, now)?.is_empty() {
            next_notes = now + NOTES_EVERY;
            store.set_activity("Claude is summing up finished tasks", now)?;
            if let Err(e) = notes::update(&mut store, &config, now) {
                eprintln!("notes: {e:#}");
                next_notes = now + 3600;
            }
        }
        if now >= next_clean {
            store.clean(now).context("cleaning up")?;
            next_clean = now + 86400;
        }
        let problem = store.tools()?.into_iter().find_map(|t| t.problem);
        show(store.count_needing_you(now)?, store.count_unseen(now)?, problem);
        // Writing only when needed, because every write wakes the window.
        if store.activity(now)?.is_some() {
            store.set_activity("", now)?;
        }
        pause(&store)?;
    }
}

/// Wait for the next round, but not after the window or the command-line tool changed
/// something, so that a new task is looked at right away.
fn pause(store: &Store) -> Result<()> {
    let before = store.data_version()?;
    for _ in 0..TICK.as_secs() / 2 {
        std::thread::sleep(Duration::from_secs(2));
        if store.data_version()? != before {
            break;
        }
    }
    Ok(())
}

/// Looks for new versions and installs them when asked. On its own, because a click on Update
/// should not wait until Jira has been read.
fn updates() -> Result<()> {
    let store = Store::open_default()?;
    let config = Config::load()?;
    let mut next_update = notifier_core::now() + 120;
    loop {
        let now = notifier_core::now();
        let asked = store.state("update_now")?.unwrap_or_default();
        let look = store.state("auto_update")?.is_none_or(|s| s != "off") && update::supported() && now >= next_update;
        if !asked.is_empty() || look {
            next_update = now + UPDATE_EVERY;
            let install = asked == "install";
            store.set_activity(if install { "Installing the new version" } else { "Looking for a new version" }, now)?;
            match update_app(&store, &config, install) {
                Ok(true) => return restart(),
                Ok(false) => {}
                Err(e) => {
                    eprintln!("update: {e:#}");
                    // Being offline for an hour is not worth a word.
                    if !asked.is_empty() {
                        store.set_state("update_status", &format!("{e:#}"))?;
                    }
                    if install {
                        Popup::info("Notifier could not be updated", &format!("{e:#}")).show();
                    }
                }
            }
            if !asked.is_empty() {
                store.set_state("update_now", "")?;
            }
            store.set_activity("", now)?;
        }
        pause(&store)?;
    }
}

/// Look for a newer release and offer it. It is installed only when the user asked for that.
/// True when the program was replaced.
fn update_app(store: &Store, config: &Config, install: bool) -> Result<bool> {
    let Some(release) = update::find(&config.gh)? else {
        store.set_state("update_ready", "")?;
        store.set_state("update_status", "This is the newest version.")?;
        return Ok(false);
    };
    let version = release.version();
    if !install {
        store.set_state("update_ready", version)?;
        store.set_state("update_status", &format!("Version {version} is ready to install."))?;
        if store.state("update_told")?.as_deref() != Some(version) {
            store.set_state("update_told", version)?;
            Popup::update(version).show();
        }
        return Ok(false);
    }
    println!("updating to {version}");
    update::install(&config.gh, &release)?;
    // An open window runs from the old file. It sees this and starts again from the new one.
    store.set_state("update_installed", version)?;
    std::thread::sleep(Duration::from_secs(2));
    Ok(true)
}

/// Continue as the version that is now in place.
fn restart() -> Result<()> {
    let by_systemd = cfg!(target_os = "linux") && std::env::var_os("INVOCATION_ID").is_some() && autostart::enabled();
    if by_systemd && autostart::systemctl(&["restart", "--no-block", autostart::UNIT]).is_ok() {
        // systemd ends this process.
        std::thread::sleep(Duration::from_secs(60));
    }
    std::process::Command::new(autostart::program()?).arg("daemon").env(RESTARTED, "1").spawn()?;
    std::process::exit(0);
}

/// Health of one command-line tool.
struct Health {
    tool: Tool,
    failures: u32,
    /// Error that Claude has already been asked about.
    asked: String,
    /// What Claude said about it, when the user has to act.
    advice: Option<String>,
}

impl Health {
    fn new(tool: Tool) -> Health {
        Health { tool, failures: 0, asked: String::new(), advice: None }
    }

    /// Save the state of the tool, and tell the user about a new problem.
    fn update(&mut self, store: &mut Store, config: &Config, state: Access, error: &str) {
        self.failures = if state == Access::Unknown { self.failures + 1 } else { 0 };
        // Without a reason, the one that is known says more.
        if (state != Access::Unknown || !error.trim().is_empty()) && let Err(e) = store.set_tool_error(self.tool, if state == Access::Unknown { error } else { "" }) {
            eprintln!("{}: {e:#}", self.tool.name());
        }
        let claude_on = !store.tool_is_off(Tool::Claude).unwrap_or(false);
        let (state, problem) = match state {
            Access::Unknown => match self.advice(config, claude_on, error) {
                Some(advice) => (Access::Failing, Some(advice)),
                None => (state, None),
            },
            _ => {
                self.asked.clear();
                self.advice = None;
                (state, self.tool.problem(state))
            }
        };
        match store.set_tool(self.tool, state, problem, notifier_core::now()) {
            Ok(Some(text)) => {
                println!("{}: {text}", self.tool.name());
                // The setup page is on screen already.
                if store.state("onboarded").is_ok_and(|s| s.is_none()) {
                    return;
                }
                Popup::setup(&format!("{} needs your attention", self.tool.service()), &text).show();
            }
            Ok(None) => {}
            Err(e) => eprintln!("{}: {e:#}", self.tool.name()),
        }
    }

    /// Ask Claude about an error that keeps coming back, once per different error.
    fn advice(&mut self, config: &Config, claude_on: bool, error: &str) -> Option<String> {
        // Numbers such as times and ids differ each time.
        let same: String = error.chars().filter(|c| !c.is_ascii_digit()).collect();
        let ask = config.ai_errors
            && claude_on
            && self.tool != Tool::Claude
            && self.failures >= ASK_AFTER
            && !same.trim().is_empty();
        if !ask {
            return None;
        }
        if self.asked == same {
            // The card may have lost it, when the tool was switched off for a while.
            return self.advice.clone();
        }
        self.asked = same;
        self.advice = match ai::explain_error(config, self.tool.name(), error) {
            Ok(a) if a.user_must_act => Some(format!("{}. {} (suggested by Claude)", a.title.trim_end_matches('.'), a.fix)),
            Ok(a) => {
                println!("{}: {} (should pass by itself)", self.tool.name(), a.title);
                None
            }
            Err(e) => {
                eprintln!("could not ask Claude: {e:#}");
                None
            }
        };
        self.advice.clone()
    }
}

fn announce(outcome: Outcome, config: &Config) {
    let (wanted, other): (Vec<_>, Vec<_>) =
        outcome.fresh.into_iter().partition(|f| config.popups.iter().any(|p| p == f.kind.as_str()));
    if outcome.first || wanted.len() > MAX_POPUPS {
        let title = if outcome.first { "Notifier found your work" } else { "Several things need you" };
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
            Kind::Question => "A question about your task",
            Kind::Mention => "You were mentioned",
            Kind::ReviewRequested => "Your review is wanted",
            Kind::TeamReview => "Your team was asked for a review",
            Kind::Assigned => "Assigned to you",
            Kind::Incident => "Incident assigned to you",
            Kind::Alert => "Incident in a service you follow",
            Kind::BuildFailed => "Build failed on your PR",
            Kind::ChangesRequested => "Changes requested",
            Kind::Approved => "Approved",
            Kind::Comment | Kind::BotComment => "New comment",
            Kind::Outdated => "A ticket looks out of date",
            Kind::Moved => "Ticket moved",
            Kind::Blocked => "Merge blocked",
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
            Kind::Question => "question",
            Kind::Mention => "mention",
            Kind::ReviewRequested => "review request",
            Kind::TeamReview => "team review",
            Kind::Assigned => "assignment",
            Kind::Incident => "incident",
            Kind::Alert => "followed incident",
            Kind::BuildFailed => "failed build",
            Kind::Blocked => "blocked merge",
            Kind::ChangesRequested => "change request",
            Kind::Approved => "approval",
            Kind::Comment => "comment",
            Kind::BotComment => "bot comment",
            Kind::Outdated => "outdated ticket",
            Kind::Moved => "moved ticket",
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
