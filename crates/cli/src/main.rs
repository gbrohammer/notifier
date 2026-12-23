mod service;
mod show;

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use notifier_core::config::Config;
use notifier_core::model::Status;
use notifier_core::store::Store;
use notifier_core::{now, open_url, sync, tickets, when};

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
    /// Open the task's page in the browser
    Open { id: i64 },
    /// Link a ticket key or a web page
    Link { id: i64, target: String },
    /// Check GitHub now
    Sync,
    /// Run in the background at login
    Service {
        #[command(subcommand)]
        action: service::Action,
    },
}

fn main() -> Result<()> {
    let args = Args::parse();
    if let Some(Cmd::Service { action }) = args.command {
        return service::run(action);
    }
    let mut store = Store::open_default()?;
    match args.command.unwrap_or(Cmd::List { all: false }) {
        Cmd::List { all } => show::list(&store, all)?,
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
        Cmd::Start { id } => status(&mut store, id, Status::InProgress)?,
        Cmd::Wait { id } => status(&mut store, id, Status::Waiting)?,
        Cmd::Todo { id } => status(&mut store, id, Status::Todo)?,
        Cmd::Done { ids } => {
            for id in ids {
                status(&mut store, id, Status::Done)?;
            }
        }
        Cmd::Snooze { id, until } => {
            let text = if until.is_empty() { "3h".into() } else { until.join(" ") };
            let until = if text == "change" { when::UNTIL_CHANGE } else { when::parse_local(&text)? };
            let t = store.snooze(id, until)?;
            println!("{} is hidden until {}", t.title, when::show(until));
        }
        Cmd::Open { id } => {
            store.task(id)?;
            let link = store.links(id)?.into_iter().find(|l| !l.url.is_empty());
            open_url(&link.with_context(|| format!("task {id} has no page to open"))?.url)?;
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
        Cmd::Sync => {
            let outcome = sync::github(&mut store, &Config::load()?)?;
            println!("{} new", outcome.fresh.len());
            show::list(&store, false)?;
        }
        Cmd::Service { .. } => unreachable!("handled above"),
    }
    Ok(())
}

fn status(store: &mut Store, id: i64, to: Status) -> Result<()> {
    let t = store.set_status(id, to, now())?;
    println!("{}: {}", t.status.label(), t.title);
    Ok(())
}
