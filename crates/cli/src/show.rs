use anyhow::Result;
use notifier_core::model::{Status, StoredEvent};
use notifier_core::config::Config;
use notifier_core::store::Store;
use notifier_core::tools::Tool;
use notifier_core::view::{self, Tone};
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

fn badge(events: &[StoredEvent]) -> String {
    match view::badge(events) {
        None => String::new(),
        Some((n, Tone::Broken)) => paint(RED, &format!("({n} new)")),
        Some((n, Tone::NeedsYou)) => paint(BLUE, &format!("({n} new)")),
        Some((n, Tone::Quiet)) => paint(GREY, &format!("({n} new)")),
    }
}

pub fn list(store: &Store, config: &Config, all: bool) -> Result<()> {
    let now = now();
    let mut out = String::new();
    let (mut needs, mut hidden) = (0, 0);
    for t in store.tasks()? {
        if all && view::section(&t, now).is_some() {
            continue;
        }
        let snoozed = t.snoozed_until.is_some_and(|u| u > now);
        if !all && (t.status == Status::Done || snoozed) {
            hidden += i32::from(snoozed && t.status != Status::Done);
            continue;
        }
        let events = store.events(t.id)?;
        needs += usize::from(view::needs_you(&t, &events));
        out += &format!("{:>4}  {}  {}\n", t.id, paint(BOLD, &t.title), badge(&events));
        let mut second = t.status.label().to_string();
        if let Some(l) = view::line(&t, &events) {
            second += &format!(" · {l}");
        }
        out += &format!("      {}\n", paint(GREY, &second));
    }
    let problems: String =
        store.tools()?.into_iter().filter_map(|t| t.problem).map(|p| format!("{}\n", paint(RED, &format!("{p}. See: notifier tools")))).collect();
    out = format!("{problems}{}\n\n{out}", paint(BOLD, &view::headline(needs)));
    if hidden > 0 {
        out += &format!("\n{hidden} snoozed, shown with --all\n");
    }
    if all {
        out += &away_text(store)?;
    }
    match store.state("github_last_sync")?.and_then(|s| s.parse::<i64>().ok()) {
        None => out += "\nGitHub has not been checked yet. Run: notifier sync\n",
        Some(at) if now - at > 1800.max(2 * store.check_every(config)?) => {
            out += &format!("\nGitHub was last checked {} ago. Is the service running? notifier service status\n", when::ago(at, now));
        }
        _ => {}
    }
    print(&out)
}

fn away_text(store: &Store) -> Result<String> {
    let mut out = String::new();
    let mut last = None;
    for (section, t) in view::put_away(store.current_tasks(now())?, now()) {
        if last.replace(section) != Some(section) {
            out += &format!("\n{}\n", paint(BOLD, section.label()));
        }
        out += &format!("{:>4}  {}\n      {}\n", t.id, t.title, paint(GREY, &view::away_line(&t, &store.events(t.id)?)));
    }
    Ok(out)
}

pub fn away(store: &Store) -> Result<()> {
    print(&away_text(store)?)
}

pub fn one(store: &Store, id: i64) -> Result<()> {
    let now = now();
    let t = store.task(id)?;
    let events = store.events(id)?;
    let kind = view::category(&t, &events).label();
    let mut out = format!("{}\n{kind}, {}", paint(BOLD, &t.title), t.status.label().to_lowercase());
    if let Some(d) = t.due_at {
        out += &format!(", due {}", when::show(d));
    }
    if let Some(u) = t.snoozed_until.filter(|u| *u > now) {
        out += &format!(", snoozed until {}", when::show(u));
    }
    out += "\n";
    if view::section(&t, now).is_some() {
        out += &format!("{}\n", view::away_line(&t, &events));
    }

    if let Some(said) = &t.said {
        out += &format!("“{said}”\n");
    }
    for line in store.talk(id)? {
        out += &format!("{} {}\n", if line.kind == "question" { "Claude:" } else { "You:   " }, line.text);
    }
    if let Some(flag) = store.flag(id)? {
        out += &format!("{}\n", paint(BOLD, &flag));
    }
    if t.looking {
        out += "Claude is looking into it.\n";
    }

    let (needs, updates) = view::rows(&events);
    for (name, group) in [("Needs you", needs), ("Updates", updates)] {
        if group.is_empty() {
            continue;
        }
        out += &format!("\n{}\n", paint(BOLD, name));
        for view::Row { event: e, times: n, new } in group {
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

pub fn tools(store: &mut Store, config: &Config) -> Result<()> {
    let mut out = String::new();
    for tool in Tool::ALL {
        let (access, _) = tool.check(config.program(tool));
        store.set_tool(tool, access, tool.problem(access), now())?;
        out += &format!("{:<20} {:<14} {}\n", tool.service(), if store.tool_is_off(tool)? { "Off" } else if tool == Tool::PagerDuty && access == notifier_core::tools::Access::Missing { "Not set up" } else { access.label() }, paint(GREY, tool.purpose()));
        if let Some(command) = tool.command(access).filter(|_| !store.tool_is_off(tool).unwrap_or(false)) {
            out += &format!("{:<20} Run: {command}\n", "");
        }
    }
    print(&out)
}

pub fn groups(store: &Store) -> Result<()> {
    let tasks = store.tasks()?;
    let mut out = String::new();
    for g in store.groups()? {
        out += &format!("{}\n{}\n", paint(BOLD, &g.name), g.summary);
        for t in tasks.iter().filter(|t| t.group_id == Some(g.id)) {
            out += &format!("{:>4}  {}\n", t.id, t.title);
        }
        out += "\n";
    }
    print(if out.is_empty() { "No tasks belong together.\n" } else { &out })
}

pub fn boards(store: &Store) -> Result<()> {
    let mut out = String::new();
    for b in store.boards()? {
        out += &format!("{} ({})\n", paint(BOLD, &b.name), b.project);
        for s in &b.sprints {
            out += &format!("{}, {} to {}\n", s.name, when::day(s.start + 1), when::day(s.end));
        }
        for s in &b.flow.statuses {
            let Some(m) = b.meaning(&s.name) else { continue };
            out += &format!("  {:<28} {}{}\n", s.name, m.stage.label(), if m.sure { "" } else { " (not sure)" });
        }
        out += "\n";
    }
    print(if out.is_empty() { "No boards yet. Sign in to Jira and run: notifier sync\n" } else { &out })
}
