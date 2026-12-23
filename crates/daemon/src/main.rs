//! Background service: polls GitHub, shows popups, and reminds.

mod popup;

use anyhow::{Context, Result};
use notifier_core::config::{self, Config};
use notifier_core::model::Kind;
use notifier_core::store::Store;
use notifier_core::sync::{self, Outcome};
use popup::Popup;
use std::time::Duration;

const TICK: Duration = Duration::from_secs(15);
const MAX_WAIT: i64 = 15 * 60;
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

    let normal = config.poll_seconds as i64;
    let mut wait = normal;
    let mut failures = 0;
    let mut next_sync = 0;
    let mut next_clean = 0;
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
                    announce(outcome, &config);
                }
                Err(e) => {
                    failures += 1;
                    eprintln!("GitHub check failed: {e:#}");
                    wait = (wait * 2).min(MAX_WAIT);
                    // Silence would look the same as "nothing new".
                    if failures == 5 {
                        Popup::info("Notifier cannot reach GitHub", &format!("{e:#}. It keeps trying.")).show();
                    }
                }
            }
            next_sync = notifier_core::now() + wait;
        }
        if let Err(e) = timers(&store, &config, now) {
            eprintln!("timers: {e:#}");
        }
        if now >= next_clean {
            store.clean(now).context("cleaning up")?;
            next_clean = now + 86400;
        }
        std::thread::sleep(TICK);
    }
}

fn announce(outcome: Outcome, config: &Config) {
    let wanted: Vec<_> = outcome
        .fresh
        .into_iter()
        .filter(|f| config.popups.iter().any(|p| p == f.kind.as_str()))
        .collect();
    if wanted.is_empty() {
        return;
    }
    if outcome.first || wanted.len() > MAX_POPUPS {
        let title = if outcome.first { "Notifier is set up" } else { "Several things need you" };
        Popup::info(title, &format!("{}. Run “notifier list” to see them.", counts(wanted.iter().map(|f| f.kind)))).show();
        return;
    }
    for f in wanted {
        let title = match f.kind {
            Kind::Mention => "You were mentioned",
            Kind::ReviewRequested => "Your review is wanted",
            Kind::Assigned => "Assigned to you",
            Kind::BuildFailed => "Build failed on your PR",
            Kind::ChangesRequested => "Changes requested",
            Kind::Approved => "Approved",
            Kind::Comment | Kind::BotComment => "New comment",
        };
        Popup::task(f.task_id, title, &format!("{}\n{}", f.text, f.task_title), &f.url).show();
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
