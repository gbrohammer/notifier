// On Windows, a console program would open a console window next to the app.
#![cfg_attr(windows, windows_subsystem = "windows")]

mod show;

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use notifier_core::config::Config;
use notifier_core::model::{Category, Status};
use notifier_core::tools::{Access, Tool};
use notifier_core::store::Store;
use notifier_core::{answered, autostart, check, done, groups, intake, notes, now, open_url, sync, tickets, tools, view, when};
use std::process::Command;

/// Your tasks, mentions and reviews in one list.
#[derive(Parser)]
#[command(version)]
struct Args {
    #[command(subcommand)]
    command: Option<Cmd>,
}

#[derive(Subcommand)]
enum Cmd {
    /// List open tasks
    List {
        /// Also show finished and snoozed tasks
        #[arg(long, short)]
        all: bool,
    },
    /// Show one task with its events and links
    Show { id: i64 },
    /// Add a task
    Add {
        #[arg(required = true)]
        title: Vec<String>,
        /// When it is due, such as 3h, 14:00, "tomorrow 14:00" or 2026-12-24
        #[arg(long, short)]
        due: Option<String>,
    },
    /// Mark as in progress
    Start { id: i64 },
    /// Mark as waiting for someone else
    Wait { id: i64 },
    /// Mark as to do
    Todo { id: i64 },
    /// Mark as done
    Done {
        #[arg(required = true)]
        ids: Vec<i64>,
    },
    /// Hide until later, such as 3h, tomorrow, "monday 9:30", or "change" for until something changes
    Snooze { id: i64, until: Vec<String> },
    /// Answer the question about a task, or add context to it
    Tell {
        id: i64,
        #[arg(required = true)]
        text: Vec<String>,
    },
    /// Let Claude look at the next task you typed, now
    Look,
    /// Say what kind of work a task is
    Type {
        id: i64,
        /// task, reply, review, coding, fix, merge, testing or ticket; "auto" to let it follow the task
        category: String,
    },
    /// Open the task's page in the browser
    Open { id: i64 },
    /// Link a ticket key or a web page
    Link { id: i64, target: String },
    /// Check whether gh, twg and claude are installed and signed in
    Tools,
    /// Let Claude group related tasks now
    Group,
    /// Let Claude write how done tasks ended and what snoozed ones wait for
    Notes,
    /// Check GitHub, Jira and Confluence now
    Sync,
    /// Show how your Jira boards work
    Boards,
    /// Run in the background at login
    Service {
        #[command(subcommand)]
        action: Action,
    },
    /// Watch in the background, with the tray icon
    Daemon,
    /// Open the task window
    Window {
        /// Open this task
        #[arg(long)]
        task: Option<i64>,
        /// Search in all tasks
        #[arg(long)]
        find: Option<String>,
        /// Open the settings
        #[arg(long)]
        setup: bool,
        /// Open the general settings
        #[arg(long)]
        general: bool,
        /// Open the settings of your Jira boards
        #[arg(long)]
        boards: bool,
    },
}

#[derive(Subcommand)]
enum Action {
    /// Start now and at every login
    Install,
    /// Stop, and no longer start at login
    Uninstall,
    /// Show whether it is running
    Status,
}

/// Was the app started from a desktop, not from a terminal or a script?
fn from_desktop() -> bool {
    #[cfg(windows)]
    {
        unsafe extern "system" {
            fn AttachConsole(process: u32) -> i32;
        }
        const PARENT: u32 = u32::MAX;
        // SAFETY: takes no pointers. Fails when the parent has no console.
        unsafe { AttachConsole(PARENT) == 0 }
    }
    #[cfg(not(windows))]
    {
        use std::io::IsTerminal;
        !(std::io::stdin().is_terminal() || std::io::stdout().is_terminal() || std::io::stderr().is_terminal())
    }
}

fn main() -> Result<()> {
    if let Some(path) = tools::search_path() {
        // SAFETY: no other thread is running yet.
        unsafe { std::env::set_var("PATH", path) };
    }
    let desktop = from_desktop();
    let args = Args::parse();
    let command = args.command.unwrap_or(if desktop { Cmd::Daemon } else { Cmd::List { all: false } });
    match command {
        Cmd::Service { action } => return service(action),
        Cmd::Daemon => return notifier_daemon::run(),
        Cmd::Window { task, find, setup, general, boards } => {
            let mut args = vec![];
            args.extend(find.map(|text| vec!["--find".to_string(), text]).unwrap_or_default());
            args.extend(task.map(|id| vec!["--task".to_string(), id.to_string()]).unwrap_or_default());
            args.extend(setup.then(|| "--setup".to_string()));
            args.extend(general.then(|| "--general".to_string()));
            args.extend(boards.then(|| "--boards".to_string()));
            return notifier_ui::run(&args);
        }
        _ => {}
    }
    let mut store = Store::open_default()?;
    match command {
        Cmd::List { all } => show::list(&store, &Config::load()?, all)?,
        Cmd::Show { id } => {
            show::one(&store, id)?;
            store.mark_read(id)?;
        }
        Cmd::Add { title, due } => {
            let due = due.map(|d| when::parse_local(&d)).transpose()?;
            let id = store.add_task(&title.join(" "), due, now())?;
            let due = due.map(|d| format!(", due {}", when::show(d))).unwrap_or_default();
            println!("Added task {id}{due}");
        }
        Cmd::Start { id } => {
            if done::start_form(done::PROVIDERS, &store, id)?.is_some() {
                store.set_state("ask_start", &id.to_string())?;
                println!("Task {id} has a question first; see the window.");
                drop(store);
                return notifier_ui::run(&[]);
            }
            status(&mut store, id, Status::InProgress)?;
        }
        Cmd::Wait { id } => status(&mut store, id, Status::Waiting)?,
        Cmd::Todo { id } => status(&mut store, id, Status::Todo)?,
        Cmd::Done { ids } => {
            for id in ids {
                if done::form(done::PROVIDERS, &store, &Config::load()?, id)?.is_some() {
                    store.set_state("ask_done", &id.to_string())?;
                    println!("Task {id} has a question first; see the window.");
                    drop(store);
                    return notifier_ui::run(&[]);
                }
                status(&mut store, id, Status::Done)?;
            }
        }
        Cmd::Snooze { id, until } => {
            let text = if until.is_empty() { "3h".into() } else { until.join(" ") };
            let until = if text == "change" { when::UNTIL_CHANGE } else { when::parse_local(&text)? };
            let t = store.snooze(id, until)?;
            println!("{} is hidden until {}", t.title, when::show(until));
        }
        Cmd::Tell { id, text } => store.tell(id, &text.join(" "), now())?,
        Cmd::Look => match intake::next(&mut store, &Config::load()?, true, now())? {
            Some(a) => println!("{}: {}", a.heading, a.question),
            None => println!("No questions."),
        },
        Cmd::Type { id, category } => {
            let chosen = Category::parse(&category.to_lowercase());
            if chosen.is_none() && category != "auto" {
                bail!("\"{category}\" is not a type; see: notifier type --help");
            }
            let t = store.set_category(id, chosen)?;
            println!("{}: {}", view::category(&t, &store.events(id)?).label(), t.title);
        }
        Cmd::Open { id } => {
            store.task(id)?;
            let page = view::page(&store.events(id)?, &store.links(id)?);
            open_url(&page.with_context(|| format!("task {id} has no page to open"))?)?;
            store.mark_read(id)?;
        }
        Cmd::Link { id, target } => {
            if target.starts_with("https://") || target.starts_with("http://") {
                store.link(id, "page", &target, &target)?;
            } else {
                let found = tickets::find_keys(&target.to_uppercase(), &[]);
                match found.as_slice() {
                    [key] if key.eq_ignore_ascii_case(&target) => store.link(id, "ticket", key, "")?,
                    _ => bail!("\"{target}\" is neither a ticket key like ABC-123 nor a web address"),
                }
            }
            println!("Linked {target} to task {id}");
        }
        Cmd::Tools => show::tools(&mut store, &Config::load()?)?,
        Cmd::Notes => {
            notes::update(&mut store, &Config::load()?, now())?;
            show::away(&store)?;
        }
        Cmd::Group => {
            groups::update(&mut store, &Config::load()?)?;
            show::groups(&store)?;
        }
        Cmd::Boards => show::boards(&store)?,
        Cmd::Sync => {
            let config = Config::load()?;
            let ready = |tool: Tool| -> Result<bool> { Ok(store.tools()?.iter().any(|t| t.tool == tool && t.access == Access::Ok && t.enabled != Some(false))) };
            let (jira, claude, pagerduty) = (ready(Tool::Twg)?, ready(Tool::Claude)?, ready(Tool::PagerDuty)?);
            let mut new = sync::github(&mut store, &config)?.fresh.len();
            if pagerduty {
                new += sync::pagerduty(&mut store)?.map_or(0, |o| o.fresh.len());
            }
            if jira {
                new += sync::atlassian(&mut store, &config, claude)?.fresh.len();
                if claude && check::enabled(&store)? {
                    check::update(&mut store, &config, true, now())?;
                }
            }
            if claude {
                answered::update(&store, &config)?;
            }
            println!("{new} new");
            show::list(&store, &Config::load()?, false)?;
        }
        Cmd::Service { .. } | Cmd::Daemon | Cmd::Window { .. } => unreachable!("handled above"),
    }
    Ok(())
}

fn service(action: Action) -> Result<()> {
    let linux = cfg!(target_os = "linux");
    match action {
        Action::Install => {
            autostart::set(true)?;
            if linux {
                autostart::systemctl(&["restart", autostart::UNIT])?;
            } else {
                Command::new(autostart::program()?).arg("daemon").spawn()?;
            }
            println!("Running, and will start at login.");
        }
        Action::Uninstall => {
            if linux {
                autostart::systemctl(&["stop", autostart::UNIT])?;
            }
            autostart::set(false)?;
            println!("No longer starts at login. Your tasks are kept.");
        }
        Action::Status if linux => {
            // systemctl reports a stopped service through its exit code; the text is enough.
            Command::new("systemctl").args(["--user", "--no-pager", "status", autostart::UNIT]).status()?;
        }
        Action::Status => println!("Starts at login: {}", if autostart::enabled() { "yes" } else { "no" }),
    }
    Ok(())
}

fn status(store: &mut Store, id: i64, to: Status) -> Result<()> {
    let t = store.set_status(id, to, now())?;
    println!("{}: {}", t.status.label(), t.title);
    Ok(())
}
