use anyhow::Result;
use notifier_core::model::{Kind, Status, StoredEvent, Task};
use notifier_core::store::Store;
use notifier_core::{now, when};
use std::io::{IsTerminal, Write};

const RED: &str = "1;31";
const BLUE: &str = "1;34";
const GREY: &str = "2";
const BOLD: &str = "1";

fn paint(code: &str, text: &str) -> String {
    let color = std::io::stdout().is_terminal() && std::env::var_os("NO_COLOR").is_none();
    if color { format!("\x1b[{code}m{text}\x1b[0m") } else { text.to_string() }
}

/// Print, and treat a closed pipe (`notifier list | head`) as a normal end.
fn print(text: &str) -> Result<()> {
    match std::io::stdout().write_all(text.as_bytes()) {
        Err(e) if e.kind() == std::io::ErrorKind::BrokenPipe => Ok(()),
        r => Ok(r?),
    }
}

/// One badge: how many new events, coloured by the most urgent.
fn badge(events: &[StoredEvent]) -> String {
    let new: Vec<&StoredEvent> = events.iter().filter(|e| !e.read && !e.resolved).collect();
    if new.is_empty() {
        return String::new();
    }
    let (color, note) = if new.iter().any(|e| e.kind == Kind::BuildFailed) {
        (RED, " build failed")
    } else if new.iter().any(|e| e.kind.needs_you()) {
        (BLUE, "")
    } else {
        (GREY, "")
    };
    paint(color, &format!("({} new{note})", new.len()))
}

/// The most useful single line about a task.
fn line(task: &Task, events: &[StoredEvent]) -> Option<String> {
    if let Some(due) = task.due_at.filter(|_| task.status != Status::Done) {
        return Some(format!("Due {}", when::show(due)));
    }
    let open = |e: &&StoredEvent| !e.resolved;
    let urgent = |k: Kind| events.iter().filter(open).find(|e| e.kind == k);
    [Kind::SignIn, Kind::Mention, Kind::BuildFailed, Kind::ChangesRequested, Kind::ReviewRequested, Kind::Assigned]
        .into_iter()
        .find_map(urgent)
        .or_else(|| events.iter().find(open))
        .map(|e| e.text.clone())
}

pub fn list(store: &Store, all: bool) -> Result<()> {
    let now = now();
    let mut out = String::new();
    let (mut needs, mut hidden) = (0, 0);
    for t in store.tasks()? {
        let snoozed = t.snoozed_until.is_some_and(|u| u > now);
        if !all && (t.status == Status::Done || snoozed) {
            hidden += i32::from(snoozed && t.status != Status::Done);
            continue;
        }
        let events = store.events(t.id)?;
        needs += i32::from(t.status != Status::Done && events.iter().any(|e| !e.resolved && e.kind.needs_you()));
        out += &format!("{:>4}  {}  {}\n", t.id, paint(BOLD, &t.title), badge(&events));
        let mut second = t.status.label().to_string();
        if snoozed {
            second += &format!(", snoozed until {}", when::show(t.snoozed_until.unwrap_or(now)));
        }
        if let Some(l) = line(&t, &events) {
            second += &format!(" · {l}");
        }
        out += &format!("      {}\n", paint(GREY, &second));
    }
    let head = match needs {
        0 => "Nothing needs you right now".to_string(),
        1 => "1 task needs you".to_string(),
        n => format!("{n} tasks need you"),
    };
    out = format!("{}\n\n{out}", paint(BOLD, &head));
    if hidden > 0 {
        out += &format!("\n{hidden} snoozed, shown with --all\n");
    }
    match store.state("github_last_sync")?.and_then(|s| s.parse::<i64>().ok()) {
        None => out += "\nGitHub has not been checked yet. Run: notifier sync\n",
        Some(at) if now - at > 1800 => {
            out += &format!("\nGitHub was last checked {} ago. Is the service running? notifier service status\n", when::ago(at, now));
        }
        _ => {}
    }
    print(&out)
}

pub fn one(store: &Store, id: i64) -> Result<()> {
    let now = now();
    let t = store.task(id)?;
    let events = store.events(id)?;
    let mut out = format!("{}\n{}", paint(BOLD, &t.title), t.status.label());
    if let Some(d) = t.due_at {
        out += &format!(", due {}", when::show(d));
    }
    if let Some(u) = t.snoozed_until.filter(|u| *u > now) {
        out += &format!(", snoozed until {}", when::show(u));
    }
    out += "\n";

    let (needs, updates): (Vec<_>, Vec<_>) = events.iter().partition(|e| e.kind.needs_you() && !e.resolved);
    for (name, group) in [("Needs you", needs), ("Updates", updates)] {
        if group.is_empty() {
            continue;
        }
        out += &format!("\n{}\n", paint(BOLD, name));
        // Repeats of the same thing share a line.
        let mut rows: Vec<(&StoredEvent, usize, bool)> = vec![];
        for e in group {
            match rows.iter_mut().find(|r| r.0.text == e.text && r.0.kind == e.kind && r.0.resolved == e.resolved) {
                Some(r) => {
                    r.1 += 1;
                    r.2 |= !e.read;
                }
                None => rows.push((e, 1, !e.read)),
            }
        }
        for (e, n, new) in rows {
            let mark = if new { "*" } else { " " };
            let times = if n > 1 { format!(" ({n} times)") } else { String::new() };
            let over = if e.resolved { ", handled" } else { "" };
            out += &format!("{mark} {:<9} {}{times}  {}\n", e.kind.label(), e.text, paint(GREY, &format!("{}{over}", when::ago(e.at, now))));
            if !e.url.is_empty() {
                out += &format!("            {}\n", paint(GREY, &e.url));
            }
        }
    }
    let links = store.links(id)?;
    if !links.is_empty() {
        out += &format!("\n{}\n", paint(BOLD, "Links"));
        for l in links {
            let name = if l.url == l.reference { "" } else { &l.reference };
            out += &format!("  {name}  {}\n", l.url).replace("    ", "  ");
        }
    }
    print(&out)
}
