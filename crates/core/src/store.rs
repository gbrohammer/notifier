use crate::answered::Mention;
use crate::derive::excerpt;
use crate::github::Item;
use crate::model::*;
use crate::atlassian::Ticket;
use crate::boards::{Board, Stage};
use crate::check::Flag;
use crate::github::Hit;
use crate::groups::{Group, Proposal};
use crate::tools::{Access, Tool, ToolState};
use crate::when::UNTIL_CHANGE;
use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OptionalExtension, Row, Transaction, params};
use std::path::Path;
use std::time::Duration;

const KEEP_ITEMS_DAYS: i64 = 90;
/// Days that done tasks are kept, unless the user chose something else.
const KEEP_DONE_DAYS: i64 = 90;

const SCHEMA_1: &str = "
CREATE TABLE tasks (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  title TEXT NOT NULL,
  status TEXT NOT NULL DEFAULT 'todo',
  auto INTEGER NOT NULL DEFAULT 0,
  priority INTEGER NOT NULL DEFAULT 0,
  due_at INTEGER,
  due_shown INTEGER NOT NULL DEFAULT 0,
  snoozed_until INTEGER,
  reminded_at INTEGER,
  folder TEXT,
  summary_line TEXT,
  summary TEXT,
  progress INTEGER,
  created_at INTEGER NOT NULL,
  updated_at INTEGER NOT NULL
);
CREATE TABLE links (
  id INTEGER PRIMARY KEY,
  task_id INTEGER NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
  kind TEXT NOT NULL,
  ref TEXT NOT NULL,
  url TEXT NOT NULL DEFAULT '',
  UNIQUE (task_id, kind, ref)
);
CREATE INDEX links_ref ON links(kind, ref);
CREATE TABLE events (
  id INTEGER PRIMARY KEY,
  key TEXT NOT NULL UNIQUE,
  task_id INTEGER NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
  item TEXT NOT NULL,
  kind TEXT NOT NULL,
  text TEXT NOT NULL,
  url TEXT NOT NULL,
  at INTEGER NOT NULL,
  seen_at INTEGER NOT NULL,
  read INTEGER NOT NULL DEFAULT 0,
  resolved INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX events_task ON events(task_id);
CREATE TABLE items (
  node_id TEXT PRIMARY KEY,
  updated_at TEXT NOT NULL,
  task_id INTEGER REFERENCES tasks(id) ON DELETE SET NULL,
  seen_at INTEGER NOT NULL
);
CREATE TABLE rules (
  id INTEGER PRIMARY KEY,
  project TEXT NOT NULL,
  trigger TEXT NOT NULL,
  target TEXT NOT NULL,
  automatic INTEGER NOT NULL DEFAULT 0,
  UNIQUE (project, trigger)
);
CREATE TABLE sync_state (name TEXT PRIMARY KEY, value TEXT NOT NULL);
";

/// Tools have their own page. Before, a signed-out tool was a task.
const SCHEMA_2: &str = "
CREATE TABLE tools (
  name TEXT PRIMARY KEY,
  state TEXT NOT NULL,
  problem TEXT,
  enabled INTEGER,
  checked_at INTEGER NOT NULL
);
DELETE FROM tasks WHERE id IN (SELECT task_id FROM events WHERE kind = 'sign_in');
";

const SCHEMA_3: &str = "
ALTER TABLE tasks ADD COLUMN category TEXT;
ALTER TABLE tasks ADD COLUMN mine INTEGER NOT NULL DEFAULT 0;
ALTER TABLE tasks ADD COLUMN ready INTEGER NOT NULL DEFAULT 0;
ALTER TABLE items ADD COLUMN open INTEGER;
CREATE TABLE groups (id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT NOT NULL, summary TEXT NOT NULL);
ALTER TABLE tasks ADD COLUMN group_id INTEGER REFERENCES groups(id) ON DELETE SET NULL;
ALTER TABLE tasks ADD COLUMN group_fixed INTEGER NOT NULL DEFAULT 0;
";

const SCHEMA_4: &str = "
ALTER TABLE tasks ADD COLUMN done_at INTEGER;
ALTER TABLE tasks ADD COLUMN done_by_user INTEGER;
ALTER TABLE tasks ADD COLUMN note TEXT;
ALTER TABLE tasks ADD COLUMN note_for TEXT;
UPDATE tasks SET done_at = updated_at WHERE status = 'done';
";

const SCHEMA_5: &str = "
ALTER TABLE tasks ADD COLUMN typed TEXT;
ALTER TABLE tasks ADD COLUMN said TEXT;
ALTER TABLE tasks ADD COLUMN looking INTEGER NOT NULL DEFAULT 0;
CREATE TABLE talk (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  task_id INTEGER NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
  kind TEXT NOT NULL,
  text TEXT NOT NULL,
  at INTEGER NOT NULL
);
CREATE INDEX talk_task ON talk(task_id);
";

const SCHEMA_6: &str = "
CREATE TABLE boards (project TEXT PRIMARY KEY, data TEXT NOT NULL);
ALTER TABLE tasks ADD COLUMN ticket_key TEXT;
ALTER TABLE tasks ADD COLUMN ticket_status TEXT;
ALTER TABLE tasks ADD COLUMN ticket_stage TEXT;
ALTER TABLE tasks ADD COLUMN sprint_end INTEGER;
ALTER TABLE tasks ADD COLUMN standing TEXT;
";

/// Tasks that the user finished before their notifications were handled. What they knew then is
/// at least what the check before that had found.
/// The comment in full and what came after it, as JSON.
const SCHEMA_8: &str = "
ALTER TABLE events ADD COLUMN said TEXT;
ALTER TABLE events ADD COLUMN answered INTEGER NOT NULL DEFAULT 0;
ALTER TABLE events ADD COLUMN answered_for TEXT;
";

const SCHEMA_7: &str = "
INSERT OR IGNORE INTO sync_state
SELECT 'ticked:' || id, max(
  done_at - 60 * coalesce((SELECT CAST(value AS INTEGER) FROM sync_state WHERE name = 'check_minutes'), 15),
  coalesce((SELECT max(at) FROM events WHERE task_id = tasks.id AND kind = 'mention'), 0))
FROM tasks WHERE status = 'done' AND done_by_user = 1 AND done_at IS NOT NULL;
";

/// Numbers of the groups that belong to a service.
const FIXED: &str = "SELECT CAST(value AS INTEGER) FROM sync_state WHERE name LIKE 'group:%'";

/// One line of the conversation about a task: a question, an answer or added context.
#[derive(Debug, Clone)]
pub struct Talk {
    pub id: i64,
    pub kind: String,
    pub text: String,
    pub at: i64,
}

/// What came out of looking at a typed task.
#[derive(Debug, Default)]
pub struct Took {
    pub heading: String,
    pub said: String,
    pub tickets: Vec<String>,
    pub links: Vec<Hit>,
    pub question: Option<String>,
    /// The last line of the conversation that was taken into account.
    pub seen: i64,
}

pub struct Store {
    db: Connection,
}

fn unflag(tx: &Transaction, task: i64) -> rusqlite::Result<usize> {
    tx.execute("DELETE FROM events WHERE task_id = ?1 AND kind = 'outdated' AND resolved = 0", [task])
}

fn read_task(r: &Row) -> rusqlite::Result<Task> {
    Ok(Task {
        id: r.get("id")?,
        title: r.get("title")?,
        status: Status::parse(&r.get::<_, String>("status")?),
        due_at: r.get("due_at")?,
        created_at: r.get("created_at")?,
        snoozed_until: r.get("snoozed_until")?,
        category: r.get::<_, Option<String>>("category")?.and_then(|c| Category::parse(&c)),
        mine: r.get("mine")?,
        ready: r.get("ready")?,
        group_id: r.get("group_id")?,
        group_fixed: r.get("group_fixed")?,
        done_at: r.get("done_at")?,
        done_by_user: r.get("done_by_user")?,
        note: r.get("note")?,
        note_for: r.get("note_for")?,
        said: r.get("said")?,
        looking: r.get("looking")?,
        standing: r.get("standing")?,
        ticket: match (r.get("ticket_key")?, r.get("ticket_status")?, r.get::<_, Option<String>>("ticket_stage")?) {
            (Some(key), Some(status), Some(stage)) => Stage::parse(&stage)
                .map(|stage| Ok::<_, rusqlite::Error>(TicketState { key, status, stage, sprint_end: r.get("sprint_end")? }))
                .transpose()?,
            _ => None,
        },
    })
}

impl Store {
    pub fn open_default() -> Result<Store> {
        let dir = crate::config::data_dir()?;
        std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
        private(&dir, 0o700)?;
        let file = dir.join("notifier.db");
        // Create the file with tight permissions before SQLite writes to it. The write-ahead
        // log copies them.
        std::fs::OpenOptions::new().create(true).append(true).open(&file)?;
        private(&file, 0o600)?;
        Store::setup(Connection::open(&file)?).with_context(|| format!("opening {}", file.display()))
    }

    pub fn in_memory() -> Result<Store> {
        Store::setup(Connection::open_in_memory()?)
    }

    fn setup(mut db: Connection) -> Result<Store> {
        db.busy_timeout(Duration::from_secs(5))?;
        db.pragma_update(None, "journal_mode", "WAL")?;
        db.pragma_update(None, "synchronous", "NORMAL")?;
        db.pragma_update(None, "foreign_keys", true)?;
        db.pragma_update(None, "cache_size", -512)?;
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let version: i64 = tx.pragma_query_value(None, "user_version", |r| r.get(0))?;
        ensure!(version <= 8, "the database was made by a newer version of notifier");
        if version < 1 {
            tx.execute_batch(SCHEMA_1)?;
        }
        if version < 2 {
            tx.execute_batch(SCHEMA_2)?;
        }
        if version < 3 {
            tx.execute_batch(SCHEMA_3)?;
        }
        if version < 4 {
            tx.execute_batch(SCHEMA_4)?;
        }
        if version < 5 {
            tx.execute_batch(SCHEMA_5)?;
        }
        if version < 6 {
            tx.execute_batch(SCHEMA_6)?;
        }
        if version < 7 {
            tx.execute_batch(SCHEMA_7)?;
        }
        if version < 8 {
            tx.execute_batch(SCHEMA_8)?;
            tx.pragma_update(None, "user_version", 8)?;
        }
        tx.commit()?;
        Ok(Store { db })
    }

    // --- sync state

    pub fn state(&self, name: &str) -> Result<Option<String>> {
        Ok(self
            .db
            .query_row("SELECT value FROM sync_state WHERE name = ?1", [name], |r| r.get(0))
            .optional()?)
    }

    pub fn set_state(&self, name: &str, value: &str) -> Result<()> {
        self.db.execute(
            "INSERT INTO sync_state VALUES (?1, ?2) ON CONFLICT (name) DO UPDATE SET value = ?2",
            [name, value],
        )?;
        Ok(())
    }

    /// Last seen version of an item.
    pub fn item_version(&self, node_id: &str) -> Result<Option<String>> {
        Ok(self
            .db
            .query_row("SELECT updated_at FROM items WHERE node_id = ?1", [node_id], |r| r.get(0))
            .optional()?)
    }

    /// Items behind tasks that are still open.
    pub fn tracked_items(&self) -> Result<Vec<String>> {
        let mut q = self.db.prepare(
            "SELECT node_id FROM items JOIN tasks ON tasks.id = task_id
             WHERE status <> 'done' AND instr(node_id, ':') = 0",
        )?;
        Ok(q.query_map([], |r| r.get(0))?.collect::<Result<_, _>>()?)
    }

    /// Save what a sync found on one item. Returns events that are new to the user.
    /// `baseline` marks the first sync, when updates that need no action start as read.
    pub fn apply(
        &mut self,
        item: &Item,
        mine: bool,
        events: &[Event],
        tickets: &[String],
        baseline: bool,
        now: i64,
    ) -> Result<Vec<Fresh>> {
        let tx = self.db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let link_kind = item.link.unwrap_or(if item.is_pr { "pr" } else { "issue" });
        // Tasks for pull requests link to tickets as well, so a ticket is only found by its id.
        let existing: Option<i64> = tx
            .query_row(
                "SELECT task_id FROM items WHERE node_id = ?1 AND task_id IS NOT NULL
                 UNION ALL SELECT * FROM (SELECT task_id FROM links WHERE kind = ?2 AND ref = ?3 AND kind <> 'ticket'
                                          ORDER BY task_id DESC LIMIT 1) LIMIT 1",
                [&item.node_id, link_kind, &item.key],
                |r| r.get(0),
            )
            .optional()?;
        let own_open = (mine || item.keep) && item.open;
        let wanted = own_open
            || events.iter().any(|e| {
                !e.handled && matches!(e.kind, Kind::Mention | Kind::ReviewRequested | Kind::TeamReview | Kind::Assigned)
            });
        let task_id = match existing {
            Some(id) => Some(id),
            None if wanted => {
                let status = if mine && item.open { Status::InProgress } else { Status::Todo };
                tx.execute(
                    "INSERT INTO tasks (title, status, auto, created_at, updated_at) VALUES (?1, ?2, 1, ?3, ?3)",
                    params![title_for(item, mine, events), status.as_str(), now],
                )?;
                Some(tx.last_insert_rowid())
            }
            None => None,
        };
        let was_open: Option<bool> = tx
            .query_row("SELECT open FROM items WHERE node_id = ?1", [&item.node_id], |r| r.get(0))
            .optional()?
            .flatten();
        tx.execute(
            "INSERT INTO items (node_id, updated_at, task_id, seen_at, open) VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT (node_id) DO UPDATE SET updated_at = ?2, task_id = ?3, seen_at = ?4, open = ?5",
            params![item.node_id, item.updated_at, task_id, now, item.open],
        )?;
        let Some(task_id) = task_id else {
            tx.commit()?;
            return Ok(vec![]);
        };
        add_link(&tx, task_id, link_kind, &item.key, &item.url)?;
        // Titles used to be saved in a shorter form.
        let short = worded(&excerpt(&item.title), item, mine, events);
        let full = title_for(item, mine, events);
        if short != full {
            tx.execute("UPDATE tasks SET title = ?2 WHERE id = ?1 AND title = ?3", params![task_id, full, short])?;
        }
        tx.execute(
            "UPDATE tasks SET mine = ?2, ready = ?3 WHERE id = ?1 AND (mine <> ?2 OR ready <> ?3)",
            params![task_id, mine, mine && item.ready],
        )?;
        // GitHub works out in the background whether a merge is possible. Until then the last
        // answer stands.
        let unknown = item.open && item.merge_state == "UNKNOWN";
        if link_kind == "pr" && !unknown {
            let standing = crate::derive::standing(item).filter(|_| mine);
            tx.execute("UPDATE tasks SET standing = ?2 WHERE id = ?1 AND standing IS NOT ?2", params![task_id, standing])?;
        }
        for t in tickets {
            add_link(&tx, task_id, "ticket", t, "")?;
        }

        let mut fresh = vec![];
        let news = |kind, text: &str, url: &str| Fresh {
            task_id,
            task_title: String::new(),
            kind,
            text: text.into(),
            url: url.into(),
        };
        // A team review is not urgent, but its task has to be there while it is wanted.
        let mut wanted_again = false;
        for e in events {
            // The same request can become one for the whole team, or the other way round.
            tx.execute("UPDATE events SET kind = ?2, text = ?3 WHERE key = ?1 AND kind <> ?2", [&e.key, e.kind.as_str(), &e.text])?;
            let old: Option<bool> = tx
                .query_row("SELECT resolved FROM events WHERE key = ?1", [&e.key], |r| r.get(0))
                .optional()?;
            let is_new = match old {
                None => {
                    let old_news = !e.kind.needs_you() && (baseline || e.at < now - 86400);
                    tx.execute(
                        "INSERT INTO events (key, task_id, item, kind, text, url, at, seen_at, read, resolved)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                        params![e.key, task_id, item.node_id, e.kind.as_str(), e.text, e.url, e.at, now, e.handled || old_news, e.handled],
                    )?;
                    !e.handled && !old_news
                }
                // A state that had cleared is back, such as a check failing again.
                Some(true) if e.kind.is_state() => {
                    let quiet = baseline && !e.kind.needs_you();
                    tx.execute(
                        "UPDATE events SET resolved = 0, read = ?4, at = ?2, seen_at = ?2, url = ?3 WHERE key = ?1",
                        params![e.key, now, e.url, quiet],
                    )?;
                    wanted_again |= e.kind == Kind::TeamReview;
                    !quiet
                }
                Some(false) if e.handled => {
                    tx.execute("UPDATE events SET resolved = 1, read = 1 WHERE key = ?1", [&e.key])?;
                    false
                }
                _ => false,
            };
            if !e.said.text.is_empty() {
                let said = serde_json::to_string(&e.said)?;
                tx.execute("UPDATE events SET said = ?2 WHERE key = ?1 AND said IS NOT ?2", [&e.key, &said])?;
            }
            if is_new {
                fresh.push(news(e.kind, &e.text, &e.url));
            }
        }

        if existing.is_none() && fresh.is_empty() {
            fresh.push(news(Kind::Created, "New task", &item.url));
        }

        // States that no longer hold are over.
        let open_states: Vec<(String, String)> = tx
            .prepare("SELECT key, kind FROM events WHERE item = ?1 AND resolved = 0")?
            .query_map([&item.node_id], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<Result<_, _>>()?;
        for (key, kind) in open_states {
            let state = Kind::parse(&kind).is_some_and(Kind::is_state);
            if state && !events.iter().any(|e| e.key == key) && !(unknown && kind == Kind::Blocked.as_str()) {
                tx.execute("UPDATE events SET resolved = 1, read = 1 WHERE key = ?1", [&key])?;
            }
        }

        let status: String =
            tx.query_row("SELECT status FROM tasks WHERE id = ?1", [task_id], |r| r.get(0))?;
        let done = status == "done";
        let waiting: i64 = tx.query_row(
            "SELECT count(*) FROM events WHERE task_id = ?1 AND resolved = 0
             AND kind IN ('mention', 'review_requested', 'team_review', 'assigned')",
            [task_id],
            |r| r.get(0),
        )?;
        // Work the user ticked off comes back when it asks for them again, or when their closed
        // pull request is reopened.
        let reopened = own_open && was_open == Some(false);
        if done && reopened && fresh.is_empty() {
            fresh.push(news(Kind::Created, "Reopened", &item.url));
        }
        if done && (reopened || wanted_again || fresh.iter().any(|f| f.kind.needs_you())) {
            let back = if mine && item.open { Status::InProgress } else { Status::Todo };
            set_status(&tx, task_id, back, false, now)?;
        } else if !done && waiting == 0 && !own_open {
            // Only tasks made from GitHub close by themselves, and only when nothing else on
            // them is open.
            let auto: bool = tx.query_row("SELECT auto FROM tasks WHERE id = ?1", [task_id], |r| r.get(0))?;
            if auto {
                set_status(&tx, task_id, Status::Done, false, now)?;
                fresh.push(news(Kind::Closed, "Finished", &item.url));
            }
        }
        if !fresh.is_empty() {
            tx.execute(
                "UPDATE tasks SET snoozed_until = NULL WHERE id = ?1 AND snoozed_until = ?2",
                [task_id, UNTIL_CHANGE],
            )?;
        }
        let title: String =
            tx.query_row("SELECT title FROM tasks WHERE id = ?1", [task_id], |r| r.get(0))?;
        tx.commit()?;
        for f in &mut fresh {
            f.task_title = title.clone();
        }
        Ok(fresh)
    }

    /// Last known states, in a fixed order. Tools never checked are left out.
    pub fn tools(&self) -> Result<Vec<ToolState>> {
        let mut out = vec![];
        for tool in Tool::ALL {
            let row = self
                .db
                .query_row("SELECT state, problem, enabled FROM tools WHERE name = ?1", [tool.name()], |r| {
                    let access = Access::parse(&r.get::<_, String>(0)?);
                    Ok(ToolState { tool, access, problem: r.get(1)?, enabled: r.get(2)? })
                })
                .optional()?;
            out.extend(row);
        }
        Ok(out)
    }

    /// Has the user switched this tool off?
    pub fn tool_is_off(&self, tool: Tool) -> Result<bool> {
        Ok(self.tools()?.iter().any(|t| t.tool == tool && t.enabled == Some(false)))
    }

    pub fn enable_tool(&self, tool: Tool, on: bool, now: i64) -> Result<()> {
        self.db.execute(
            "INSERT INTO tools (name, state, enabled, checked_at) VALUES (?1, 'unknown', ?2, ?3)
             ON CONFLICT (name) DO UPDATE SET enabled = ?2, problem = CASE WHEN ?2 THEN problem END,
                 state = CASE WHEN state = 'failing' THEN 'unknown' ELSE state END",
            params![tool.name(), on, now],
        )?;
        Ok(())
    }

    /// What went wrong at the last check of a tool. Empty when it went well.
    pub fn set_tool_error(&self, tool: Tool, error: &str) -> Result<()> {
        let name = format!("error:{}", tool.name());
        let line = crate::ai::clean(error, 300);
        if self.state(&name)?.unwrap_or_default() != line {
            self.set_state(&name, &line)?;
        }
        Ok(())
    }

    pub fn tool_error(&self, tool: Tool) -> Result<Option<String>> {
        Ok(self.state(&format!("error:{}", tool.name()))?.filter(|e| !e.is_empty()))
    }

    /// Save the state of a tool. Returns the problem if there was none before. A tool is
    /// switched on when it is first found. An unknown state does not replace what is known.
    pub fn set_tool(&mut self, tool: Tool, access: Access, problem: Option<String>, now: i64) -> Result<Option<String>> {
        let tx = self.db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let old: Option<(bool, Option<bool>)> = tx
            .query_row("SELECT problem IS NOT NULL, enabled FROM tools WHERE name = ?1", [tool.name()], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .optional()?;
        if access == Access::Unknown && old.is_some() {
            return Ok(None);
        }
        let (had_problem, enabled) = old.unwrap_or_default();
        let found = matches!(access, Access::Ok | Access::SignedOut | Access::Failing);
        let enabled = enabled.or(found.then_some(true));
        let problem = problem.filter(|_| enabled != Some(false));
        tx.execute(
            "INSERT INTO tools (name, state, problem, enabled, checked_at) VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT (name) DO UPDATE SET state = ?2, problem = ?3, enabled = ?4, checked_at = ?5",
            params![tool.name(), access.as_str(), problem, enabled, now],
        )?;
        tx.commit()?;
        Ok(problem.filter(|_| !had_problem))
    }

    // --- tasks

    pub fn add_task(&self, title: &str, due_at: Option<i64>, now: i64) -> Result<i64> {
        let title = title.trim();
        ensure!(!title.is_empty(), "a task needs a title");
        self.db.execute(
            "INSERT INTO tasks (title, typed, looking, due_at, created_at, updated_at) VALUES (?1, ?1, 1, ?2, ?3, ?3)",
            params![title, due_at, now],
        )?;
        Ok(self.db.last_insert_rowid())
    }

    pub fn task(&self, id: i64) -> Result<Task> {
        self.db
            .query_row("SELECT * FROM tasks WHERE id = ?1", [id], read_task)
            .optional()?
            .with_context(|| format!("there is no task {id}"))
    }

    /// All tasks, those that need the user first.
    pub fn tasks(&self) -> Result<Vec<Task>> {
        let mut q = self.db.prepare(
            "SELECT t.*, (SELECT max(CASE kind WHEN 'question' THEN 3 WHEN 'mention' THEN 3 WHEN 'build_failed' THEN 2 ELSE 1 END)
                          FROM events e WHERE e.task_id = t.id AND resolved = 0 AND answered = 0
                          AND kind IN ('question', 'mention', 'review_requested', 'assigned', 'build_failed', 'blocked', 'changes_requested')) AS rank
             FROM tasks t ORDER BY coalesce(rank, 0) DESC, due_at IS NULL, due_at, created_at DESC, id",
        )?;
        Ok(q.query_map([], read_task)?.collect::<Result<_, _>>()?)
    }

    /// Tasks with news that was not looked at, leaving out done and snoozed ones.
    pub fn count_unseen(&self, now: i64) -> Result<usize> {
        let sql = "SELECT count(*) FROM tasks t WHERE status <> 'done' AND coalesce(snoozed_until, 0) <= ?1
                   AND EXISTS (SELECT 1 FROM events e WHERE e.task_id = t.id AND read = 0 AND resolved = 0)";
        let n: i64 = self.db.query_row(sql, [now], |r| r.get(0))?;
        Ok(n as usize)
    }

    /// Seconds between checks: the choice in the window, or else the settings file.
    pub fn check_every(&self, config: &crate::config::Config) -> Result<i64> {
        let chosen = self.state("check_minutes")?.and_then(|m| m.parse::<u64>().ok());
        Ok(chosen.unwrap_or(config.check_minutes).max(crate::config::MIN_CHECK_MINUTES) as i64 * 60)
    }

    /// Open tasks with something that needs the user, leaving out snoozed ones.
    pub fn count_needing_you(&self, now: i64) -> Result<usize> {
        let mut n = 0;
        for t in self.tasks()? {
            let snoozed = t.snoozed_until.is_some_and(|u| u > now);
            n += usize::from(!snoozed && crate::view::needs_you(&t, &self.events(t.id)?));
        }
        Ok(n)
    }

    /// Events of a task, newest first.
    pub fn events(&self, task_id: i64) -> Result<Vec<StoredEvent>> {
        let mut q = self.db.prepare(
            "SELECT kind, text, url, at, read, resolved, id, said, answered FROM events WHERE task_id = ?1 ORDER BY at DESC, id DESC",
        )?;
        let rows = q.query_map([task_id], |r| {
            Ok(StoredEvent {
                kind: Kind::parse(&r.get::<_, String>(0)?).unwrap_or(Kind::Comment),
                text: r.get(1)?,
                url: r.get(2)?,
                at: r.get(3)?,
                read: r.get(4)?,
                resolved: r.get(5)?,
                id: r.get(6)?,
                said: r.get::<_, Option<String>>(7)?.and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default(),
                answered: r.get(8)?,
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Open mentions with comments after them that were not judged yet.
    pub fn unread_replies(&self) -> Result<Vec<Mention>> {
        let mut q = self.db.prepare(
            "SELECT e.id, e.said, e.answered_for FROM events e JOIN tasks t ON t.id = e.task_id
             WHERE e.kind = 'mention' AND e.resolved = 0 AND e.said IS NOT NULL AND t.status <> 'done' ORDER BY e.at DESC",
        )?;
        let rows = q.query_map([], |r| Ok((r.get(0)?, r.get::<_, String>(1)?, r.get::<_, Option<String>>(2)?)))?;
        let mut out = vec![];
        for row in rows {
            let (event, said, known) = row?;
            let said: Said = serde_json::from_str(&said).unwrap_or_default();
            if said.total > 0 && known.as_deref() != Some(&Mention::print(&said)) {
                out.push(Mention { event, said });
            }
        }
        Ok(out)
    }

    /// An answered mention loses its badge. It gets it back when a later comment needs the user.
    pub fn set_answered(&self, event: i64, answered: bool, print: &str) -> Result<()> {
        self.db.execute(
            "UPDATE events SET read = CASE WHEN ?2 THEN 1 WHEN answered THEN 0 ELSE read END, answered = ?2, answered_for = ?3 WHERE id = ?1",
            params![event, answered, print],
        )?;
        Ok(())
    }

    pub fn links(&self, task_id: i64) -> Result<Vec<Link>> {
        let mut q = self.db.prepare("SELECT kind, ref, url FROM links WHERE task_id = ?1 ORDER BY id")?;
        let rows = q.query_map([task_id], |r| {
            Ok(Link { kind: r.get(0)?, reference: r.get(1)?, url: r.get(2)? })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    pub fn link(&mut self, task_id: i64, kind: &str, reference: &str, url: &str) -> Result<()> {
        self.task(task_id)?;
        let tx = self.db.transaction()?;
        add_link(&tx, task_id, kind, reference, url)?;
        Ok(tx.commit()?)
    }

    pub fn set_status(&mut self, id: i64, status: Status, now: i64) -> Result<Task> {
        self.task(id)?;
        let tx = self.db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        set_status(&tx, id, status, true, now)?;
        if status == Status::Done {
            tx.execute("UPDATE events SET read = 1 WHERE task_id = ?1", [id])?;
            // Mentions and requested changes are dealt with. States clear when GitHub says so.
            tx.execute(
                "UPDATE events SET resolved = 1 WHERE task_id = ?1 AND kind IN ('question', 'mention', 'changes_requested', 'outdated')",
                [id],
            )?;
            // With the time up to which the user could know what happened in Atlassian.
            tx.execute(
                "INSERT OR REPLACE INTO sync_state VALUES ('ticked:' || ?1, max(
                   coalesce((SELECT CAST(value AS INTEGER) FROM sync_state WHERE name = 'atlassian_last_sync'), 0),
                   coalesce((SELECT max(at) FROM events WHERE task_id = ?1 AND kind = 'mention'), 0)))",
                [id],
            )?;
        }
        tx.commit()?;
        self.task(id)
    }

    /// Tasks that the user marked as done, whose notifications are still to be handled.
    pub fn ticked_off(&self) -> Result<Vec<i64>> {
        let mut q = self.db.prepare(
            "SELECT id FROM tasks JOIN sync_state ON name = 'ticked:' || id WHERE status = 'done' ORDER BY id",
        )?;
        Ok(q.query_map([], |r| r.get(0))?.collect::<Result<_, _>>()?)
    }

    /// What happened in Atlassian after this time was not in Notifier yet when the user marked
    /// the task as done.
    pub fn known_until(&self, id: i64) -> Result<i64> {
        Ok(self.state(&format!("ticked:{id}"))?.and_then(|v| v.parse().ok()).unwrap_or(0))
    }

    /// Is the task about this item, rather than only naming it?
    pub fn is_item_of(&self, node_id: &str, task: i64) -> Result<bool> {
        let sql = "SELECT EXISTS (SELECT 1 FROM items WHERE node_id = ?1 AND task_id = ?2)";
        Ok(self.db.query_row(sql, params![node_id, task], |r| r.get(0))?)
    }

    pub fn tidied(&self, id: i64) -> Result<()> {
        self.db.execute("DELETE FROM sync_state WHERE name = 'ticked:' || ?1", [id])?;
        Ok(())
    }

    // --- tickets

    pub fn boards(&self) -> Result<Vec<Board>> {
        let mut q = self.db.prepare("SELECT data FROM boards ORDER BY project")?;
        let rows: Vec<String> = q.query_map([], |r| r.get(0))?.collect::<Result<_, _>>()?;
        Ok(rows.iter().filter_map(|d| serde_json::from_str(d).ok()).collect())
    }

    pub fn save_board(&self, board: &Board) -> Result<()> {
        self.db.execute(
            "INSERT INTO boards VALUES (?1, ?2) ON CONFLICT (project) DO UPDATE SET data = ?2",
            [&board.project, &serde_json::to_string(board)?],
        )?;
        Ok(())
    }

    /// Set what a status means, by hand. Tasks follow at once.
    pub fn fix_board(&mut self, project: &str, status: &str, stage: Stage, now: i64) -> Result<()> {
        let mut board = self.boards()?.into_iter().find(|b| b.project == project).context("there is no such board")?;
        board.fix(status, stage);
        self.save_board(&board)?;
        let tasks: Vec<i64> = self
            .db
            .prepare("SELECT id FROM tasks WHERE ticket_status = ?1 AND ticket_key LIKE ?2 || '-%' AND ticket_stage <> ?3")?
            .query_map([status, project, stage.as_str()], |r| r.get(0))?
            .collect::<Result<_, _>>()?;
        let tx = self.db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        for id in tasks {
            tx.execute("UPDATE tasks SET ticket_stage = ?2 WHERE id = ?1", params![id, stage.as_str()])?;
            set_status(&tx, id, stage.task_status(), false, now)?;
        }
        Ok(tx.commit()?)
    }

    /// Keys of tickets behind open tasks.
    pub fn tracked_tickets(&self) -> Result<Vec<String>> {
        let mut q = self.db.prepare("SELECT ticket_key FROM tasks WHERE ticket_key IS NOT NULL AND status <> 'done' ORDER BY id")?;
        Ok(q.query_map([], |r| r.get(0))?.collect::<Result<_, _>>()?)
    }

    /// Bring the task of a ticket up to date, after [`Store::apply`] made it. The task's status
    /// follows only when the ticket moves, so what the user sets in between is kept.
    pub fn follow_ticket(&mut self, t: &Ticket, stage: Stage, sprint_end: Option<i64>, baseline: bool, now: i64) -> Result<Vec<Fresh>> {
        let tx = self.db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let mut fresh = vec![];
        // Other tasks that mention this ticket can now open it.
        tx.execute("UPDATE links SET url = ?2 WHERE kind = 'ticket' AND ref = ?1 AND url = ''", [&t.key, &t.url])?;
        let task: Option<i64> = tx
            .query_row("SELECT task_id FROM items WHERE node_id = ?1", [format!("jira:{}", t.key)], |r| r.get(0))
            .optional()?
            .flatten();
        let Some(id) = task else { return Ok(fresh) };
        let old = tx.query_row("SELECT * FROM tasks WHERE id = ?1", [id], read_task)?;
        tx.execute(
            "UPDATE tasks SET ticket_key = ?2, ticket_status = ?3, ticket_stage = ?4, sprint_end = ?5, title = ?6 WHERE id = ?1",
            params![id, t.key, t.status, stage.as_str(), sprint_end, if old.ticket.is_some() || baseline { crate::derive::excerpt(&t.summary) } else { old.title.clone() }],
        )?;
        let moved = old.ticket.as_ref().is_some_and(|o| o.status != t.status);
        if old.ticket.as_ref().is_none_or(|o| o.stage != stage) && old.status != stage.task_status() {
            set_status(&tx, id, stage.task_status(), false, now)?;
        }
        if moved {
            let text = format!("{} moved to {}", t.key, t.status);
            tx.execute(
                "INSERT INTO events (key, task_id, item, kind, text, url, at, seen_at) VALUES (?1, ?2, ?3, 'moved', ?4, ?5, ?6, ?6)
                 ON CONFLICT DO NOTHING",
                params![format!("moved:{}:{}:{}", t.key, t.status, t.updated), id, format!("jira:{}", t.key), text, t.url, now],
            )?;
            // What was wrong with the old status says nothing about the new one.
            unflag(&tx, id)?;
            tx.execute("UPDATE tasks SET snoozed_until = NULL WHERE id = ?1 AND snoozed_until = ?2", params![id, UNTIL_CHANGE])?;
            fresh.push(Fresh { task_id: id, task_title: old.title, kind: Kind::Moved, text, url: t.url.clone() });
        }
        tx.commit()?;
        Ok(fresh)
    }

    /// The user moved the ticket of a task from here, so it is no news later.
    pub fn moved_ticket(&mut self, task: i64, status: &str, now: i64) -> Result<()> {
        let key = self.task(task)?.ticket.context("the task has no ticket")?.key;
        let board = self.boards()?.into_iter().find(|b| key.rsplit_once('-').is_some_and(|k| k.0 == b.project));
        let stage = board.and_then(|b| b.stage(status)).unwrap_or(Stage::Working);
        let tx = self.db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        tx.execute("UPDATE tasks SET ticket_status = ?2, ticket_stage = ?3 WHERE id = ?1", params![task, status, stage.as_str()])?;
        unflag(&tx, task)?;
        set_status(&tx, task, stage.task_status(), true, now)?;
        tx.commit()?;
        self.leave_fixed(&format!("jira:{key}"), crate::sync::SPRINT, None)
    }

    /// Tickets named in a pull request get their address, when they are from a known project.
    pub fn address_tickets(&self, site: &str) -> Result<()> {
        self.db.execute(
            "UPDATE links SET url = ?1 || '/browse/' || ref WHERE kind = 'ticket' AND url = ''
             AND substr(ref, 1, instr(ref, '-') - 1) IN (SELECT project FROM boards)",
            [site],
        )?;
        Ok(())
    }

    /// The ticket went to someone else, or the user cannot see it any more.
    pub fn drop_ticket(&mut self, key: &str, now: i64) -> Result<()> {
        let tx = self.db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let id: Option<i64> = tx
            .query_row("SELECT id FROM tasks WHERE ticket_key = ?1 AND status <> 'done'", [key], |r| r.get(0))
            .optional()?;
        if let Some(id) = id {
            unflag(&tx, id)?;
            tx.execute("UPDATE tasks SET ticket_key = NULL, ticket_status = NULL, ticket_stage = NULL, sprint_end = NULL WHERE id = ?1", [id])?;
            let asked: bool = tx.query_row(
                "SELECT EXISTS (SELECT 1 FROM events WHERE task_id = ?1 AND kind = 'mention' AND resolved = 0)",
                [id],
                |r| r.get(0),
            )?;
            if !asked {
                set_status(&tx, id, Status::Done, false, now)?;
            }
        }
        Ok(tx.commit()?)
    }

    // --- tickets with a status that looks wrong, see [`crate::check`]

    /// Open tasks for tickets.
    pub fn ticket_tasks(&self, now: i64) -> Result<Vec<Task>> {
        let open = |t: &Task| t.ticket.is_some() && t.status != Status::Done && t.snoozed_until.is_none_or(|u| u <= now);
        Ok(self.tasks()?.into_iter().filter(open).collect())
    }

    /// What is wrong, unless the user dismissed it.
    pub fn flag(&self, task: i64) -> Result<Option<String>> {
        let sql = "SELECT text FROM events WHERE task_id = ?1 AND kind = 'outdated' AND resolved = 0 ORDER BY id DESC LIMIT 1";
        Ok(self.db.query_row(sql, [task], |r| r.get(0)).optional()?)
    }

    /// Save the outcome of a check. `seen` is the last thing the user had said by then; false
    /// if there is more now, so that it has to be checked again. The same problem is not
    /// brought up again after the user dismissed it.
    pub fn set_flag(&mut self, task: i64, flag: Option<&Flag>, seen: i64, now: i64) -> Result<bool> {
        let tx = self.db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let last: i64 = tx.query_row("SELECT coalesce(max(id), 0) FROM talk WHERE task_id = ?1", [task], |r| r.get(0))?;
        if last != seen {
            return Ok(false);
        }
        let key = flag.map(|f| format!("outdated:{}:{}:{}", f.ticket, f.status, f.better)).unwrap_or_default();
        tx.execute("DELETE FROM events WHERE task_id = ?1 AND kind = 'outdated' AND resolved = 0 AND key <> ?2", params![task, key])?;
        if let Some(f) = flag {
            tx.execute(
                "INSERT INTO events (key, task_id, item, kind, text, url, at, seen_at)
                 SELECT ?1, id, '', 'outdated', ?3, '', ?4, ?4 FROM tasks WHERE id = ?2 AND status <> 'done'
                 ON CONFLICT (key) DO UPDATE SET text = ?3 WHERE resolved = 0",
                params![key, task, f.text(), now],
            )?;
        }
        tx.execute("UPDATE tasks SET looking = 0 WHERE id = ?1 AND looking = 1", [task])?;
        tx.commit()?;
        Ok(true)
    }

    /// The user says that the status is right.
    pub fn dismiss_flag(&self, task: i64) -> Result<()> {
        self.db.execute("UPDATE events SET resolved = 1, read = 1 WHERE task_id = ?1 AND kind = 'outdated'", [task])?;
        self.stop_looking(task)
    }

    /// Did the user say something about a status that looks wrong?
    pub fn check_again(&self) -> Result<bool> {
        let sql = "SELECT EXISTS (SELECT 1 FROM tasks JOIN events ON task_id = tasks.id
                   WHERE looking = 1 AND status <> 'done' AND kind = 'outdated' AND resolved = 0)";
        Ok(self.db.query_row(sql, [], |r| r.get(0))?)
    }

    /// Nothing changed, so what was found before still holds.
    pub fn stop_checking(&self, task: i64) -> Result<()> {
        if self.flag(task)?.is_some() { self.stop_looking(task) } else { Ok(()) }
    }

    /// Forget what was found, but not what the user dismissed.
    pub fn forget_checks(&mut self) -> Result<()> {
        let tx = self.db.transaction()?;
        tx.execute("UPDATE tasks SET looking = 0 WHERE id IN (SELECT task_id FROM events WHERE kind = 'outdated' AND resolved = 0)", [])?;
        tx.execute("DELETE FROM events WHERE kind = 'outdated' AND resolved = 0", [])?;
        tx.execute("DELETE FROM sync_state WHERE name LIKE 'checked:%' OR name LIKE 'remarks:%'", [])?;
        Ok(tx.commit()?)
    }

    // --- tasks that the user typed

    /// The oldest task to look at, with what was typed. Not from more than a day ago, for
    /// example when Claude was switched off.
    pub fn next_intake(&self, now: i64) -> Result<Option<(i64, String)>> {
        Ok(self
            .db
            .query_row(
                "SELECT id, coalesce(typed, title) FROM tasks
                 WHERE looking = 1 AND status <> 'done' AND updated_at > ?1
                 AND NOT EXISTS (SELECT 1 FROM events WHERE task_id = tasks.id AND kind = 'outdated' AND resolved = 0) ORDER BY updated_at LIMIT 1",
                [now - 86400],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?)
    }

    pub fn stop_looking(&self, id: i64) -> Result<()> {
        self.db.execute("UPDATE tasks SET looking = 0 WHERE id = ?1", [id])?;
        Ok(())
    }

    pub fn talk(&self, task: i64) -> Result<Vec<Talk>> {
        let mut q = self.db.prepare("SELECT id, kind, text, at FROM talk WHERE task_id = ?1 ORDER BY id")?;
        let row = |r: &Row| Ok(Talk { id: r.get(0)?, kind: r.get(1)?, text: r.get(2)?, at: r.get(3)? });
        Ok(q.query_map([task], row)?.collect::<Result<_, _>>()?)
    }

    /// The question that is still open.
    pub fn question(&self, task: i64) -> Result<Option<String>> {
        let sql = "SELECT text FROM events WHERE task_id = ?1 AND kind = 'question' AND resolved = 0 ORDER BY id DESC LIMIT 1";
        Ok(self.db.query_row(sql, [task], |r| r.get(0)).optional()?)
    }

    /// Answer the open question, or add context when there is none. Claude looks again.
    pub fn tell(&mut self, id: i64, text: &str, now: i64) -> Result<()> {
        let text = text.trim();
        ensure!(!text.is_empty(), "write something first");
        self.task(id)?;
        let kind = if self.question(id)?.is_some() { "answer" } else { "context" };
        let tx = self.db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        tx.execute("INSERT INTO talk (task_id, kind, text, at) VALUES (?1, ?2, ?3, ?4)", params![id, kind, text, now])?;
        tx.execute("UPDATE events SET resolved = 1, read = 1 WHERE task_id = ?1 AND kind = 'question'", [id])?;
        tx.execute("UPDATE tasks SET looking = 1, updated_at = ?2 WHERE id = ?1", [id, now])?;
        Ok(tx.commit()?)
    }

    /// Close the question without an answer.
    pub fn skip_question(&self, id: i64) -> Result<()> {
        self.db.execute("UPDATE events SET resolved = 1, read = 1 WHERE task_id = ?1 AND kind = 'question'", [id])?;
        self.stop_looking(id)
    }

    /// Save what was found. False if the user added something meanwhile, so that it has to be
    /// looked at again.
    pub fn finish_intake(&mut self, id: i64, took: &Took, now: i64) -> Result<bool> {
        let tx = self.db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let last: i64 = tx.query_row("SELECT coalesce(max(id), 0) FROM talk WHERE task_id = ?1", [id], |r| r.get(0))?;
        let open: bool = tx
            .query_row("SELECT status <> 'done' FROM tasks WHERE id = ?1", [id], |r| r.get(0))
            .optional()?
            .unwrap_or(false);
        if last != took.seen || !open {
            return Ok(false);
        }
        // The heading is set once, and never for a task that came from GitHub.
        tx.execute("UPDATE tasks SET title = ?2 WHERE id = ?1 AND typed IS NOT NULL AND said IS NULL", params![id, took.heading])?;
        tx.execute("UPDATE tasks SET said = ?2 WHERE id = ?1 AND typed IS NOT NULL AND said IS NULL", params![id, took.said])?;
        tx.execute("UPDATE tasks SET looking = 0 WHERE id = ?1", [id])?;
        for key in &took.tickets {
            add_link(&tx, id, "ticket", key, "")?;
        }
        for h in &took.links {
            let kind = if h.is_pr { "pr" } else { "issue" };
            let elsewhere: bool = tx.query_row(
                "SELECT EXISTS (SELECT 1 FROM links WHERE kind = ?1 AND ref = ?2 AND task_id <> ?3)",
                params![kind, h.key, id],
                |r| r.get(0),
            )?;
            // Updates of a page go to one task. If it has one already, only point to the page.
            add_link(&tx, id, if elsewhere { "see" } else { kind }, &h.key, &h.url)?;
            if !elsewhere {
                // An empty version makes the next sync read it.
                tx.execute(
                    "INSERT INTO items (node_id, updated_at, task_id, seen_at) VALUES (?1, '', ?2, ?3)
                     ON CONFLICT (node_id) DO UPDATE SET task_id = ?2, updated_at = ''",
                    params![h.node_id, id, now],
                )?;
            }
        }
        if let Some(q) = &took.question {
            tx.execute("INSERT INTO talk (task_id, kind, text, at) VALUES (?1, 'question', ?2, ?3)", params![id, q, now])?;
            let key = format!("question:{}", tx.last_insert_rowid());
            tx.execute(
                "INSERT INTO events (key, task_id, item, kind, text, url, at, seen_at) VALUES (?1, ?2, '', 'question', ?3, '', ?4, ?4)",
                params![key, id, q, now],
            )?;
        }
        tx.commit()?;
        Ok(true)
    }

    /// Repositories of the pages that tasks link to, the most used first.
    pub fn own_repos(&self) -> Result<Vec<String>> {
        let mut q = self.db.prepare(
            "SELECT substr(ref, 1, instr(ref, '#') - 1) AS repo FROM links WHERE kind IN ('pr', 'issue') AND instr(ref, '#') > 1
             GROUP BY repo ORDER BY count(*) DESC, repo",
        )?;
        Ok(q.query_map([], |r| r.get(0))?.collect::<Result<_, _>>()?)
    }

    /// Tell the window what the background program is doing. Empty when it is idle.
    pub fn set_activity(&self, what: &str, now: i64) -> Result<()> {
        self.set_state("activity", &if what.is_empty() { String::new() } else { format!("{now} {what}") })
    }

    /// What is going on now. Old entries are from a program that was stopped halfway.
    pub fn activity(&self, now: i64) -> Result<Option<String>> {
        let entry = self.state("activity")?.unwrap_or_default();
        let Some((at, what)) = entry.split_once(' ') else { return Ok(None) };
        Ok(at.parse().is_ok_and(|at: i64| now - at < 180).then(|| what.to_string()))
    }

    /// Changes whenever another program writes to the database.
    pub fn data_version(&self) -> Result<i64> {
        Ok(self.db.query_row("PRAGMA data_version", [], |r| r.get(0))?)
    }

    // --- notes

    /// Pages on GitHub that belong to a task.
    pub fn items_of(&self, task: i64) -> Result<Vec<String>> {
        let mut q = self.db.prepare("SELECT node_id FROM items WHERE task_id = ?1 AND instr(node_id, ':') = 0 ORDER BY node_id")?;
        Ok(q.query_map([task], |r| r.get(0))?.collect::<Result<_, _>>()?)
    }

    /// Changes when one of those pages does.
    pub fn items_version(&self, task: i64) -> Result<String> {
        let sql = "SELECT coalesce(max(updated_at), '') FROM items WHERE task_id = ?1";
        Ok(self.db.query_row(sql, [task], |r| r.get(0))?)
    }

    pub fn set_note(&self, id: i64, note: &str, about: &str) -> Result<()> {
        self.db.execute("UPDATE tasks SET note = ?2, note_for = ?3 WHERE id = ?1", [&id.to_string(), note, about])?;
        Ok(())
    }

    // --- groups

    pub fn groups(&self) -> Result<Vec<Group>> {
        let mut q = self.db.prepare("SELECT id, name, summary FROM groups ORDER BY id")?;
        let row = |r: &Row| Ok(Group { id: r.get(0)?, name: r.get(1)?, summary: r.get(2)? });
        Ok(q.query_map([], row)?.collect::<Result<_, _>>()?)
    }

    /// Replace the groups. Those that continue keep their number, and tasks that the user
    /// took out of a group stay out.
    pub fn set_groups(&mut self, groups: &[Proposal]) -> Result<()> {
        let tx = self.db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        // Groups that come from a service are not Claude's to change.
        tx.execute(&format!("UPDATE tasks SET group_id = NULL WHERE status <> 'done' AND group_id NOT IN ({FIXED})"), [])?;
        let mut kept = vec![];
        for g in groups {
            let sql = format!("UPDATE groups SET name = ?2, summary = ?3 WHERE id = ?1 AND id NOT IN ({FIXED})");
            let known = tx.execute(&sql, params![g.group, g.name, g.summary])?;
            let id = if known == 1 {
                g.group
            } else {
                tx.execute("INSERT INTO groups (name, summary) VALUES (?1, ?2)", [&g.name, &g.summary])?;
                tx.last_insert_rowid()
            };
            for t in &g.tasks {
                tx.execute("UPDATE tasks SET group_id = ?2 WHERE id = ?1 AND group_fixed = 0", [*t, id])?;
            }
            kept.push(id.to_string());
        }
        tx.execute(&format!("DELETE FROM groups WHERE id NOT IN ({}) AND id NOT IN ({FIXED})", kept.join(",")), [])?;
        tx.commit()?;
        Ok(())
    }

    /// Groups that belong to a service, see [`Store::group_item`].
    pub fn fixed_groups(&self) -> Result<Vec<i64>> {
        Ok(self.db.prepare(FIXED)?.query_map([], |r| r.get(0))?.collect::<Result<_, _>>()?)
    }

    pub fn fixed_groups_like(&self, prefix: &str) -> Result<Vec<i64>> {
        let mut q = self.db.prepare(
            "SELECT CAST(value AS INTEGER) FROM sync_state WHERE substr(name, 1, length('group:' || ?1)) = 'group:' || ?1",
        )?;
        Ok(q.query_map([prefix], |r| r.get(0))?.collect::<Result<_, _>>()?)
    }

    pub fn fixed_group(&self, key: &str) -> Result<Option<i64>> {
        Ok(self.state(&format!("group:{key}"))?.and_then(|v| v.parse().ok()))
    }

    /// Take the task of an item out of such a group, when it is in there.
    pub fn ungroup_item(&self, node_id: &str, key: &str) -> Result<()> {
        self.db.execute(
            "UPDATE tasks SET group_id = NULL WHERE id = (SELECT task_id FROM items WHERE node_id = ?1)
             AND group_id = (SELECT CAST(value AS INTEGER) FROM sync_state WHERE name = 'group:' || ?2)",
            [node_id, key],
        )?;
        Ok(())
    }

    /// Take the task of an item out of the groups whose key starts like this, except one.
    pub fn leave_fixed(&self, node_id: &str, prefix: &str, except: Option<&str>) -> Result<()> {
        self.db.execute(
            "UPDATE tasks SET group_id = NULL WHERE id = (SELECT task_id FROM items WHERE node_id = ?1)
             AND group_id IN (SELECT CAST(value AS INTEGER) FROM sync_state
                              WHERE substr(name, 1, length('group:' || ?2)) = 'group:' || ?2 AND name <> 'group:' || ?3)",
            [node_id, prefix, except.unwrap_or_default()],
        )?;
        Ok(())
    }

    /// Put the task of an item in a group that belongs to a service, such as `pd:P123`.
    pub fn group_item(&mut self, node_id: &str, key: &str, name: &str, summary: &str) -> Result<()> {
        let tx = self.db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let key = format!("group:{key}");
        let known: Option<i64> = tx
            .query_row("SELECT groups.id FROM groups JOIN sync_state ON groups.id = CAST(value AS INTEGER) WHERE sync_state.name = ?1", [&key], |r| r.get(0))
            .optional()?;
        let id = match known {
            Some(id) => id,
            None => {
                tx.execute("INSERT INTO groups (name, summary) VALUES (?1, ?2)", [name, summary])?;
                let id = tx.last_insert_rowid();
                tx.execute("INSERT OR REPLACE INTO sync_state VALUES (?1, ?2)", params![key, id.to_string()])?;
                id
            }
        };
        tx.execute("UPDATE groups SET name = ?2 WHERE id = ?1 AND name <> ?2", params![id, name])?;
        tx.execute(
            "UPDATE tasks SET group_id = ?2 WHERE id = (SELECT task_id FROM items WHERE node_id = ?1) AND group_fixed = 0 AND group_id IS NOT ?2",
            params![node_id, id],
        )?;
        Ok(tx.commit()?)
    }

    /// Items of one service that were open the last time.
    pub fn open_items(&self, prefix: &str) -> Result<Vec<String>> {
        let mut q = self.db.prepare("SELECT node_id FROM items WHERE open = 1 AND substr(node_id, 1, length(?1)) = ?1")?;
        Ok(q.query_map([prefix], |r| r.get(0))?.collect::<Result<_, _>>()?)
    }

    pub fn leave_group(&self, id: i64) -> Result<()> {
        self.db.execute("UPDATE tasks SET group_id = NULL, group_fixed = 1 WHERE id = ?1", [id])?;
        Ok(())
    }

    pub fn dissolve_group(&self, group: i64) -> Result<()> {
        self.db.execute("UPDATE tasks SET group_id = NULL, group_fixed = 1 WHERE group_id = ?1", [group])?;
        self.db.execute("DELETE FROM groups WHERE id = ?1", [group])?;
        self.db.execute("DELETE FROM sync_state WHERE name LIKE 'group:%' AND value = ?1", [group.to_string()])?;
        Ok(())
    }

    pub fn snooze_group(&self, group: i64, until: i64) -> Result<()> {
        self.db.execute("UPDATE tasks SET snoozed_until = ?2 WHERE group_id = ?1 AND status <> 'done'", [group, until])?;
        Ok(())
    }

    /// Set the kind of work by hand, or let it follow the task again.
    pub fn set_category(&self, id: i64, category: Option<Category>) -> Result<Task> {
        self.task(id)?;
        self.db.execute("UPDATE tasks SET category = ?2 WHERE id = ?1", params![id, category.map(Category::as_str)])?;
        self.task(id)
    }

    pub fn snooze(&self, id: i64, until: i64) -> Result<Task> {
        self.task(id)?;
        self.db.execute("UPDATE tasks SET snoozed_until = ?2 WHERE id = ?1", [id, until])?;
        self.task(id)
    }

    pub fn mark_read(&self, id: i64) -> Result<()> {
        self.db.execute("UPDATE events SET read = 1 WHERE task_id = ?1", [id])?;
        Ok(())
    }

    // --- timers

    /// Tasks whose snooze has just ended.
    pub fn wake_snoozed(&self, now: i64) -> Result<Vec<Task>> {
        self.timer("snoozed_until <= ?1", "snoozed_until = NULL, reminded_at = ?1", now)
    }

    /// Tasks that have just become due.
    pub fn take_due(&self, now: i64) -> Result<Vec<Task>> {
        // Becoming due counts as a change.
        self.timer(
            &format!("due_shown = 0 AND due_at <= ?1 AND (snoozed_until IS NULL OR snoozed_until = {UNTIL_CHANGE})"),
            "due_shown = 1, snoozed_until = NULL",
            now,
        )
    }

    /// Tasks with something unread that needs the user, not shown for `hours`.
    pub fn take_reminders(&self, hours: i64, now: i64) -> Result<Vec<Task>> {
        if hours <= 0 {
            return Ok(vec![]);
        }
        let limit = now - hours * 3600;
        self.timer(
            &format!(
                "snoozed_until IS NULL AND coalesce(reminded_at, 0) <= {limit} AND ?1 AND id IN (
                   SELECT task_id FROM events WHERE read = 0 AND resolved = 0 AND seen_at <= {limit}
                   AND kind IN ('question', 'mention', 'review_requested', 'assigned', 'build_failed', 'blocked', 'changes_requested'))"
            ),
            "reminded_at = ?1",
            now,
        )
    }

    fn timer(&self, condition: &str, change: &str, now: i64) -> Result<Vec<Task>> {
        let mut q = self.db.prepare(&format!("SELECT * FROM tasks WHERE status <> 'done' AND {condition} ORDER BY id"))?;
        let tasks: Vec<Task> = q.query_map([now], read_task)?.collect::<Result<_, _>>()?;
        for t in &tasks {
            // Both parameters are always used, so the statement shape stays the same.
            self.db.execute(&format!("UPDATE tasks SET {change} WHERE id = ?2 AND ?1"), [now, t.id])?;
        }
        Ok(tasks)
    }

    /// Days that done tasks are kept. 0 keeps them for good.
    pub fn keep_done(&self) -> Result<i64> {
        let chosen = self.state("keep_done")?.and_then(|d| d.parse().ok());
        Ok(chosen.filter(|d| *d >= 0).unwrap_or(KEEP_DONE_DAYS))
    }

    /// All tasks, without those that were done too long ago.
    pub fn current_tasks(&self, now: i64) -> Result<Vec<Task>> {
        let days = self.keep_done()?;
        let old = |t: &Task| days > 0 && t.status == Status::Done && t.done_at.is_some_and(|at| at < now - days * 86400);
        Ok(self.tasks()?.into_iter().filter(|t| !old(t)).collect())
    }

    /// Drop tasks that were done too long ago, and items nobody has looked at for long.
    pub fn clean(&self, now: i64) -> Result<()> {
        let days = self.keep_done()?;
        if days > 0 {
            // What is still going on would come back as a new task, so that one is only hidden:
            // GitHub and PagerDuty say what is open, and Jira tickets are read at each check for
            // as long as they matter.
            self.db.execute(
                "DELETE FROM tasks WHERE status = 'done' AND done_at < ?1
                 AND NOT EXISTS (SELECT 1 FROM sync_state WHERE name = 'ticked:' || tasks.id)
                 AND NOT EXISTS (SELECT 1 FROM items WHERE task_id = tasks.id AND CASE
                   WHEN node_id LIKE 'confluence:%' THEN 0
                   WHEN node_id LIKE 'jira:%' THEN seen_at > ?2 - 7 * 86400
                   ELSE open IS NOT 0 END)",
                [now - days * 86400, self.state("atlassian_last_sync")?.and_then(|s| s.parse().ok()).unwrap_or(0)],
            )?;
        }
        // A page in Confluence counts only the first time, so it has to be remembered.
        self.db.execute(
            "DELETE FROM items WHERE seen_at < ?1 AND task_id IS NULL AND node_id NOT LIKE 'confluence:%'",
            [now - KEEP_ITEMS_DAYS * 86400],
        )?;
        Ok(())
    }
}

fn private(path: &Path, mode: u32) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))?;
    }
    #[cfg(not(unix))]
    let _ = (path, mode);
    Ok(())
}

fn add_link(tx: &Transaction, task_id: i64, kind: &str, reference: &str, url: &str) -> Result<()> {
    tx.execute(
        "INSERT INTO links (task_id, kind, ref, url) VALUES (?1, ?2, ?3, ?4) ON CONFLICT DO NOTHING",
        params![task_id, kind, reference, url],
    )?;
    Ok(())
}

fn set_status(tx: &Transaction, id: i64, status: Status, by_user: bool, now: i64) -> Result<()> {
    let done = status == Status::Done;
    tx.execute(
        "UPDATE tasks SET status = ?2, updated_at = ?3, snoozed_until = NULL, done_at = ?4, done_by_user = ?5, note = NULL
         WHERE id = ?1",
        params![id, status.as_str(), now, done.then_some(now), done.then_some(by_user)],
    )?;
    Ok(())
}

fn title_for(item: &Item, mine: bool, events: &[Event]) -> String {
    worded(&crate::ai::clean(&item.title, 300), item, mine, events)
}

fn worded(title: &str, item: &Item, mine: bool, events: &[Event]) -> String {
    let mine = mine || item.keep;
    let has = |k| events.iter().any(|e| e.kind == k && !e.handled);
    if mine {
        title.into()
    } else if has(Kind::ReviewRequested) || has(Kind::TeamReview) {
        format!("Review “{title}”")
    } else if has(Kind::Mention) {
        format!("Reply on “{title}”")
    } else {
        title.into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 2_000_000_000;

    fn item(n: i64) -> Item {
        Item { node_id: format!("N{n}"), key: format!("o/r#{n}"), number: n, is_pr: true, title: "Fix it".into(), open: true, updated_at: "1".into(), ..Default::default() }
    }

    fn event(key: &str, kind: Kind) -> Event {
        Event { key: key.into(), kind, text: "t".into(), url: "https://x".into(), at: NOW, handled: false, said: Default::default() }
    }

    fn status(s: &Store) -> Status {
        s.tasks().unwrap()[0].status
    }

    #[test]
    fn a_wrong_status_is_flagged_until_dismissed_or_moved() {
        let mut s = Store::in_memory().unwrap();
        let mut t = Ticket { key: "AB-1".into(), status: "To Do".into(), summary: "Sync".into(), ..Ticket::default() };
        let item = Item { node_id: "jira:AB-1".into(), key: "AB-1".into(), title: "Sync".into(), open: true, keep: true, link: Some("ticket"), ..Item::default() };
        s.apply(&item, false, &[], &[], false, 1).unwrap();
        s.follow_ticket(&t, Stage::Ready, None, false, 1).unwrap();
        let flag = |better: &str| Flag { ticket: "AB-1".into(), status: "To Do".into(), better: better.into(), reason: "It was merged.".into() };
        let (a, b) = (flag("In Test"), flag("In Progress"));
        assert!(s.set_flag(1, Some(&a), 0, 2).unwrap());
        assert_eq!(s.count_needing_you(3).unwrap(), 1);
        // A round of Jira does not close it, and another finding replaces it.
        s.apply(&item, false, &[], &[], false, 3).unwrap();
        assert!(s.flag(1).unwrap().unwrap().contains("In Test"));
        s.set_flag(1, Some(&b), 0, 4).unwrap();
        assert!(s.flag(1).unwrap().unwrap().contains("In Progress"));
        // What the user says goes to the check, not to the search for links.
        s.tell(1, "Only a part of it", 5).unwrap();
        assert!(s.check_again().unwrap() && s.next_intake(6).unwrap().is_none());
        assert!(!s.set_flag(1, None, 0, 6).unwrap());
        let seen = s.talk(1).unwrap().last().unwrap().id;
        assert!(s.set_flag(1, None, seen, 6).unwrap());
        assert!(s.flag(1).unwrap().is_none() && !s.check_again().unwrap() && !s.task(1).unwrap().looking);
        // Dismissed once, it stays away, but something else may come up.
        s.set_flag(1, Some(&a), seen, 7).unwrap();
        s.dismiss_flag(1).unwrap();
        s.set_flag(1, Some(&a), seen, 8).unwrap();
        assert_eq!(s.flag(1).unwrap(), None);
        s.set_flag(1, Some(&b), seen, 9).unwrap();
        assert!(s.flag(1).unwrap().is_some());
        t.status = "In Progress".into();
        s.follow_ticket(&t, Stage::Working, None, false, 10).unwrap();
        assert_eq!(s.flag(1).unwrap(), None);
        s.set_flag(1, Some(&a), seen, 11).unwrap();
        s.forget_checks().unwrap();
        s.set_flag(1, Some(&a), seen, 12).unwrap();
        assert_eq!(s.flag(1).unwrap(), None);
    }

    #[test]
    fn review_opens_once_and_closes_itself() {
        let mut s = Store::in_memory().unwrap();
        let e = [event("r", Kind::ReviewRequested)];
        assert_eq!(s.apply(&item(1), false, &e, &["ABC-1".into()], false, NOW).unwrap().len(), 1);
        assert_eq!(s.apply(&item(1), false, &e, &["ABC-1".into()], false, NOW).unwrap().len(), 0);
        assert_eq!(s.tasks().unwrap()[0].title, "Review “Fix it”");
        assert_eq!(s.links(1).unwrap().len(), 2);
        let closed = s.apply(&item(1), false, &[], &[], false, NOW).unwrap();
        assert_eq!(closed.iter().map(|f| f.kind).collect::<Vec<_>>(), [Kind::Closed]);
        assert_eq!(status(&s), Status::Done);
        // Asked again: the same task comes back.
        assert_eq!(s.apply(&item(1), false, &e, &[], false, NOW).unwrap().len(), 1);
        assert_eq!((status(&s), s.tasks().unwrap().len()), (Status::Todo, 1));
    }

    #[test]
    fn mention_stays_until_ticked_off() {
        let mut s = Store::in_memory().unwrap();
        let e = [event("m", Kind::Mention)];
        s.apply(&item(1), false, &e, &[], false, NOW).unwrap();
        let mut closed = item(1);
        closed.open = false;
        // The comment may also fall out of the last thirty; that must not close it.
        s.apply(&closed, false, &[], &[], false, NOW).unwrap();
        assert_eq!(status(&s), Status::Todo);
        s.set_status(1, Status::Done, NOW).unwrap();
        assert!(s.apply(&item(1), false, &e, &[], false, NOW).unwrap().is_empty());
        assert_eq!(status(&s), Status::Done);
        s.apply(&item(1), false, &[event("m2", Kind::Mention)], &[], false, NOW).unwrap();
        assert_eq!(status(&s), Status::Todo);
    }

    #[test]
    fn done_by_hand_stays_done_while_the_request_is_open() {
        let mut s = Store::in_memory().unwrap();
        let e = [event("r", Kind::ReviewRequested)];
        s.apply(&item(1), false, &e, &[], false, NOW).unwrap();
        s.set_status(1, Status::Done, NOW).unwrap();
        assert!(s.apply(&item(1), false, &e, &[], false, NOW).unwrap().is_empty());
        assert_eq!(status(&s), Status::Done);
    }

    #[test]
    fn own_pr_tracks_builds_and_closes_on_merge() {
        let mut s = Store::in_memory().unwrap();
        let fail = [event("b", Kind::BuildFailed)];
        assert_eq!(s.apply(&item(1), true, &fail, &[], false, NOW).unwrap().len(), 1);
        assert_eq!(status(&s), Status::InProgress);
        s.apply(&item(1), true, &[], &[], false, NOW).unwrap();
        assert!(s.events(1).unwrap()[0].resolved);
        assert_eq!(s.apply(&item(1), true, &fail, &[], false, NOW).unwrap().len(), 1);
        let mut merged = item(1);
        (merged.open, merged.merged) = (false, true);
        s.apply(&merged, true, &[], &[], false, NOW).unwrap();
        assert_eq!(status(&s), Status::Done);
    }

    #[test]
    fn first_sync_keeps_updates_quiet() {
        let mut s = Store::in_memory().unwrap();
        let e = [event("b", Kind::BotComment), event("c", Kind::ChangesRequested)];
        let fresh = s.apply(&item(1), true, &e, &[], true, NOW).unwrap();
        assert_eq!(fresh.iter().map(|f| f.kind).collect::<Vec<_>>(), [Kind::ChangesRequested]);
    }

    #[test]
    fn a_new_own_pr_is_news_once() {
        let mut s = Store::in_memory().unwrap();
        let fresh = s.apply(&item(1), true, &[], &[], false, NOW).unwrap();
        assert_eq!(fresh.iter().map(|f| f.kind).collect::<Vec<_>>(), [Kind::Created]);
        assert!(s.apply(&item(1), true, &[], &[], false, NOW).unwrap().is_empty());
    }

    #[test]
    fn irrelevant_items_make_no_task() {
        let mut s = Store::in_memory().unwrap();
        s.apply(&item(1), false, &[], &[], false, NOW).unwrap();
        assert!(s.tasks().unwrap().is_empty());
        assert_eq!(s.item_version("N1").unwrap().as_deref(), Some("1"));
    }

    #[test]
    fn timers_fire_once() {
        let mut s = Store::in_memory().unwrap();
        let id = s.add_task("Call", Some(NOW + 10), NOW).unwrap();
        assert!(s.take_due(NOW).unwrap().is_empty());
        assert_eq!(s.take_due(NOW + 10).unwrap().len(), 1);
        assert!(s.take_due(NOW + 11).unwrap().is_empty());
        s.snooze(id, NOW + 50).unwrap();
        assert!(s.wake_snoozed(NOW + 49).unwrap().is_empty());
        assert_eq!(s.wake_snoozed(NOW + 50).unwrap().len(), 1);
        assert!(s.wake_snoozed(NOW + 51).unwrap().is_empty());

        s.apply(&item(1), false, &[event("m", Kind::Mention)], &[], false, NOW).unwrap();
        assert!(s.take_reminders(4, NOW + 3 * 3600).unwrap().is_empty());
        assert_eq!(s.take_reminders(4, NOW + 4 * 3600).unwrap().len(), 1);
        assert!(s.take_reminders(4, NOW + 5 * 3600).unwrap().is_empty());
        assert_eq!(s.take_reminders(4, NOW + 8 * 3600).unwrap().len(), 1);
        s.mark_read(2).unwrap();
        assert!(s.take_reminders(4, NOW + 20 * 3600).unwrap().is_empty());
    }

    #[test]
    fn tool_problems_are_news_once() {
        let mut s = Store::in_memory().unwrap();
        let bad = || Some("Signed out of GitHub".to_string());
        assert!(s.tools().unwrap().is_empty());
        assert!(s.set_tool(Tool::Gh, Access::SignedOut, bad(), NOW).unwrap().is_some());
        assert!(s.set_tool(Tool::Gh, Access::SignedOut, bad(), NOW).unwrap().is_none());
        // Being offline changes nothing.
        s.set_tool(Tool::Gh, Access::Unknown, None, NOW).unwrap();
        assert_eq!(s.tools().unwrap()[0], ToolState { tool: Tool::Gh, access: Access::SignedOut, problem: bad(), enabled: Some(true) });
        s.set_tool(Tool::Gh, Access::Ok, None, NOW).unwrap();
        assert_eq!(s.tools().unwrap()[0].problem, None);
        assert!(s.set_tool(Tool::Gh, Access::SignedOut, bad(), NOW).unwrap().is_some());
        assert!(s.tasks().unwrap().is_empty());
    }

    #[test]
    fn a_mention_that_others_answered_loses_its_badge() {
        use crate::model::Reply;
        let mut s = Store::in_memory().unwrap();
        let reply = |at| Reply { who: "Sam".into(), at, text: "Yes".into() };
        let said = |n: i64| Said { lead: "Ann".into(), text: "@me is it done?".into(), ..Said::default() }.since(0, (1..=n).map(reply));
        let mention = |n| Event { said: said(n), ..event("m", Kind::Mention) };
        let unseen = |s: &Store| (s.count_unseen(NOW).unwrap(), s.count_needing_you(NOW).unwrap());
        s.apply(&item(1), false, &[mention(0)], &[], false, NOW).unwrap();
        assert!(s.unread_replies().unwrap().is_empty());
        s.apply(&item(1), false, &[mention(7)], &[], false, NOW).unwrap();
        let m = s.unread_replies().unwrap().remove(0);
        assert_eq!((m.said.total, m.said.replies.len(), m.said.last_at), (7, Said::REPLIES, 7));
        assert_eq!(unseen(&s), (1, 1));
        s.set_answered(m.event, true, &Mention::print(&m.said)).unwrap();
        // The task stays, and nothing is asked twice.
        assert_eq!((unseen(&s), status(&s)), ((0, 0), Status::Todo));
        assert!(s.unread_replies().unwrap().is_empty());
        s.apply(&item(1), false, &[mention(8)], &[], false, NOW).unwrap();
        let m = s.unread_replies().unwrap().remove(0);
        s.set_answered(m.event, false, &Mention::print(&m.said)).unwrap();
        assert_eq!(unseen(&s), (1, 1));
    }

    #[test]
    fn switching_a_failing_tool_on_again_gives_it_a_new_start() {
        let mut s = Store::in_memory().unwrap();
        s.set_tool(Tool::Twg, Access::Failing, Some("No permission".into()), NOW).unwrap();
        s.set_tool_error(Tool::Twg, "twg: no\n permission").unwrap();
        s.enable_tool(Tool::Twg, false, NOW).unwrap();
        s.enable_tool(Tool::Twg, true, NOW).unwrap();
        let t = s.tools().unwrap().remove(0);
        // Not "failing" without a word about why.
        assert_eq!((t.access, t.problem), (Access::Unknown, None));
        assert_eq!(s.tool_error(Tool::Twg).unwrap().as_deref(), Some("twg: no permission"));
        assert!(s.set_tool(Tool::Twg, Access::Failing, Some("No permission".into()), NOW).unwrap().is_some());
        s.set_tool_error(Tool::Twg, "").unwrap();
        assert_eq!(s.tool_error(Tool::Twg).unwrap(), None);
    }

    #[test]
    fn tools_switch_on_when_found_and_stay_off_when_told() {
        let mut s = Store::in_memory().unwrap();
        let enabled = |s: &Store| s.tools().unwrap()[0].enabled;
        s.set_tool(Tool::Twg, Access::Missing, None, NOW).unwrap();
        assert_eq!(enabled(&s), None);
        s.set_tool(Tool::Twg, Access::Ok, None, NOW).unwrap();
        assert_eq!(enabled(&s), Some(true));
        s.enable_tool(Tool::Twg, false, NOW).unwrap();
        assert!(s.set_tool(Tool::Twg, Access::SignedOut, Some("x".into()), NOW).unwrap().is_none());
        assert_eq!((enabled(&s), s.tools().unwrap()[0].problem.clone()), (Some(false), None));
        assert!(s.tool_is_off(Tool::Twg).unwrap() && !s.tool_is_off(Tool::Gh).unwrap());
        s.enable_tool(Tool::Twg, true, NOW).unwrap();
        assert!(s.set_tool(Tool::Twg, Access::SignedOut, Some("x".into()), NOW).unwrap().is_some());
    }

    #[test]
    fn upgrade_removes_only_sign_in_tasks() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(SCHEMA_1).unwrap();
        db.execute_batch(
            "PRAGMA user_version = 1;
             INSERT INTO tasks (id, title, created_at, updated_at) VALUES (1, 'Sign in to GitHub', 0, 0), (2, 'Mine', 0, 0);
             INSERT INTO events (key, task_id, item, kind, text, url, at, seen_at) VALUES
               ('tool:gh', 1, '', 'sign_in', '', '', 0, 0), ('m', 2, '', 'mention', '', '', 0, 0);",
        )
        .unwrap();
        let s = Store::setup(db).unwrap();
        assert_eq!(s.tasks().unwrap().iter().map(|t| t.id).collect::<Vec<_>>(), [2]);
        assert_eq!(s.events(2).unwrap().len(), 1);
    }

    #[test]
    fn titles_are_kept_whole_and_old_short_ones_are_completed() {
        let mut s = Store::in_memory().unwrap();
        let long = "word ".repeat(40).trim().to_string();
        let i = Item { title: long.clone(), keep: true, ..item(1) };
        s.apply(&i, false, &[], &[], false, NOW).unwrap();
        assert_eq!(s.task(1).unwrap().title, long);
        let name = |s: &Store, t: &str| s.db.execute("UPDATE tasks SET title = ?1", [t]).unwrap();
        name(&s, &excerpt(&long));
        s.apply(&i, false, &[], &[], false, NOW).unwrap();
        assert_eq!(s.task(1).unwrap().title, long);
        name(&s, "My own words");
        s.apply(&i, false, &[], &[], false, NOW).unwrap();
        assert_eq!(s.task(1).unwrap().title, "My own words");
    }

    #[test]
    fn groups_continue_and_respect_the_user() {
        let mut s = Store::in_memory().unwrap();
        for i in 1..=5 {
            s.add_task(&format!("T{i}"), None, NOW).unwrap();
        }
        let p = |group, name: &str, tasks: &[i64]| Proposal { group, name: name.into(), summary: "s".into(), tasks: tasks.into() };
        let of = |s: &Store, id| s.task(id).unwrap().group_id;
        s.set_groups(&[p(0, "A", &[1, 2, 3])]).unwrap();
        let a = of(&s, 1).unwrap();
        s.leave_group(3).unwrap();
        s.set_groups(&[p(a, "A2", &[1, 2, 3]), p(0, "B", &[4, 5])]).unwrap();
        assert_eq!((of(&s, 1), of(&s, 3)), (Some(a), None));
        assert_eq!(s.groups().unwrap().iter().map(|g| g.name.as_str()).collect::<Vec<_>>(), ["A2", "B"]);
        s.dissolve_group(a).unwrap();
        s.set_groups(&[p(a, "Again", &[1, 2])]).unwrap();
        assert_eq!((of(&s, 1), of(&s, 4)), (None, None));
        s.set_groups(&[]).unwrap();
        assert!(s.groups().unwrap().is_empty());
    }

    #[test]
    fn notes_are_asked_for_once_per_state() {
        use crate::notes::wanted;
        let mut s = Store::in_memory().unwrap();
        s.apply(&item(1), true, &[], &[], false, NOW).unwrap();
        s.add_task("Without a page", None, NOW).unwrap();
        assert!(wanted(&s, NOW).unwrap().is_empty());
        s.set_status(1, Status::Done, NOW).unwrap();
        s.set_status(2, Status::Done, NOW).unwrap();
        let w = wanted(&s, NOW).unwrap();
        assert_eq!((w.len(), w[0].0.id, w[0].0.done_by_user), (1, 1, Some(true)));
        s.set_note(1, "Merged.", &w[0].1).unwrap();
        assert!(wanted(&s, NOW).unwrap().is_empty());
        // Opened again and snoozed: another question, and one more when the page changes.
        s.set_status(1, Status::Todo, NOW).unwrap();
        assert_eq!(s.task(1).unwrap().note, None);
        s.snooze(1, UNTIL_CHANGE).unwrap();
        let w = wanted(&s, NOW).unwrap();
        s.set_note(1, "Waits for Ann.", &w[0].1).unwrap();
        assert!(wanted(&s, NOW).unwrap().is_empty());
        s.apply(&Item { updated_at: "2".into(), ..item(1) }, true, &[], &[], false, NOW).unwrap();
        assert_eq!(wanted(&s, NOW).unwrap().len(), 1);
    }

    #[test]
    fn typed_tasks_are_looked_at() {
        let mut s = Store::in_memory().unwrap();
        s.apply(&item(1), true, &[], &[], false, NOW).unwrap();
        assert!(s.next_intake(NOW).unwrap().is_none());
        let id = s.add_task("chek the PR", None, NOW).unwrap();
        assert_eq!(s.next_intake(NOW).unwrap().unwrap(), (id, "chek the PR".into()));
        assert!(s.next_intake(NOW + 2 * 86400).unwrap().is_none());
        let hit = |n: i64| Hit { node_id: format!("N{n}"), key: format!("o/r#{n}"), url: "https://x".into(), is_pr: true, ..Hit::default() };
        let took = Took {
            heading: "Check the PR".into(),
            said: "Check the PR.".into(),
            links: vec![hit(1), hit(2)],
            question: Some("Which one?".into()),
            ..Took::default()
        };
        assert!(s.finish_intake(id, &took, NOW).unwrap());
        let t = s.task(id).unwrap();
        assert_eq!((t.title.as_str(), t.said.as_deref(), t.looking), ("Check the PR", Some("Check the PR."), false));
        assert_eq!(s.links(id).unwrap().iter().map(|l| l.kind.as_str()).collect::<Vec<_>>(), ["see", "pr"]);
        assert_eq!(s.question(id).unwrap().as_deref(), Some("Which one?"));
        assert_eq!((s.count_needing_you(NOW).unwrap(), s.count_unseen(NOW).unwrap()), (1, 1));
        s.mark_read(id).unwrap();
        assert_eq!((s.count_needing_you(NOW).unwrap(), s.count_unseen(NOW).unwrap()), (1, 0));
        // The linked page brings its news to this task, and never closes it.
        s.apply(&Item { open: false, ..item(2) }, false, &[], &[], false, NOW).unwrap();
        assert_eq!(s.task(id).unwrap().status, Status::Todo);
        // An answer starts another look; one that came too early does not count.
        s.tell(id, " the second ", NOW).unwrap();
        assert_eq!((s.question(id).unwrap(), s.task(id).unwrap().looking), (None, true));
        assert!(!s.finish_intake(id, &took, NOW).unwrap());
        let talk = s.talk(id).unwrap();
        assert_eq!(talk.iter().map(|t| t.kind.as_str()).collect::<Vec<_>>(), ["question", "answer"]);
        let again = Took { heading: "Other".into(), seen: talk[1].id, ..Took::default() };
        assert!(s.finish_intake(id, &again, NOW).unwrap());
        assert_eq!(s.task(id).unwrap().title, "Check the PR");
        assert_eq!(s.count_needing_you(NOW).unwrap(), 0);
    }

    #[test]
    fn activity_ends() {
        let s = Store::in_memory().unwrap();
        assert_eq!(s.activity(NOW).unwrap(), None);
        s.set_activity("Checking GitHub", NOW).unwrap();
        assert_eq!(s.activity(NOW + 5).unwrap().as_deref(), Some("Checking GitHub"));
        assert_eq!(s.activity(NOW + 500).unwrap(), None);
        s.set_activity("", NOW).unwrap();
        assert_eq!(s.activity(NOW).unwrap(), None);
    }

    #[test]
    fn checks_are_never_too_frequent() {
        let s = Store::in_memory().unwrap();
        let config = crate::config::Config::default();
        assert_eq!(s.check_every(&config).unwrap(), 900);
        for (minutes, seconds) in [("1", 900), ("45", 2700), ("x", 900)] {
            s.set_state("check_minutes", minutes).unwrap();
            assert_eq!(s.check_every(&config).unwrap(), seconds);
        }
    }

    #[test]
    fn a_ticket_task_follows_its_ticket() {
        let mut s = Store::in_memory().unwrap();
        let ticket = |status: &str| Ticket { key: "AB-1".into(), url: "https://j/AB-1".into(), summary: "Do it".into(), status: status.into(), updated: status.into(), ..Ticket::default() };
        let page = |open| Item { node_id: "jira:AB-1".into(), key: "AB-1".into(), title: "Do it".into(), url: "https://j/AB-1".into(), open, link: Some("ticket"), keep: open, ..Item::default() };
        // A pull request that names the ticket is another task, but gets the link.
        s.apply(&item(1), true, &[], &["AB-1".into()], false, NOW).unwrap();
        assert_eq!(s.apply(&page(true), false, &[], &[], false, NOW).unwrap().len(), 1);
        s.follow_ticket(&ticket("To Do"), Stage::Ready, Some(NOW + 86400), false, NOW).unwrap();
        assert_eq!(s.links(1).unwrap()[1].url, "https://j/AB-1");
        let t = s.task(2).unwrap();
        assert_eq!((t.status, t.ticket.unwrap().stage), (Status::Todo, Stage::Ready));
        assert_eq!(s.tracked_tickets().unwrap(), ["AB-1"]);
        assert_eq!(s.tracked_items().unwrap(), ["N1"]);
        // The user's own status stays until the ticket moves.
        s.set_status(2, Status::Waiting, NOW).unwrap();
        s.apply(&page(true), false, &[], &[], false, NOW).unwrap();
        assert!(s.follow_ticket(&ticket("To Do"), Stage::Ready, None, false, NOW).unwrap().is_empty());
        assert_eq!(s.task(2).unwrap().status, Status::Waiting);
        assert_eq!(s.follow_ticket(&ticket("Cooking"), Stage::Working, None, false, NOW).unwrap().len(), 1);
        assert_eq!(s.task(2).unwrap().status, Status::InProgress);
        // Another meaning for the status counts at once.
        s.save_board(&Board { project: "AB".into(), ..Board::default() }).unwrap();
        s.fix_board("AB", "Cooking", Stage::Waiting, NOW).unwrap();
        assert_eq!(s.task(2).unwrap().status, Status::Waiting);
        assert_eq!(s.boards().unwrap()[0].stage("Cooking"), Some(Stage::Waiting));
        s.follow_ticket(&ticket("Out"), Stage::Release, None, false, NOW).unwrap();
        let t = s.task(2).unwrap();
        assert_eq!((t.status, t.done_by_user), (Status::Done, Some(false)));
        // Sent back, and then given to someone else.
        s.apply(&page(true), false, &[], &[], false, NOW).unwrap();
        s.follow_ticket(&ticket("To Do"), Stage::Ready, None, false, NOW).unwrap();
        assert_eq!(s.task(2).unwrap().status, Status::Todo);
        s.drop_ticket("AB-1", NOW).unwrap();
        assert_eq!(s.task(2).unwrap().status, Status::Done);
    }

    #[test]
    fn only_the_user_ticks_off() {
        let mut s = Store::in_memory().unwrap();
        s.apply(&item(1), true, &[], &[], false, NOW).unwrap();
        s.apply(&item(2), true, &[], &[], false, NOW).unwrap();
        s.apply(&Item { open: false, ..item(1) }, true, &[], &[], false, NOW).unwrap();
        assert_eq!(s.task(1).unwrap().status, Status::Done);
        assert!(s.ticked_off().unwrap().is_empty());
        s.set_status(2, Status::Done, NOW).unwrap();
        assert_eq!(s.ticked_off().unwrap(), [2]);
        // Changed their mind.
        s.set_status(2, Status::Todo, NOW).unwrap();
        assert!(s.ticked_off().unwrap().is_empty());
        s.set_status(2, Status::Done, NOW).unwrap();
        s.tidied(2).unwrap();
        assert!(s.ticked_off().unwrap().is_empty());
    }

    #[test]
    fn remembers_what_the_user_could_know() {
        let mut s = Store::in_memory().unwrap();
        s.apply(&item(1), true, &[event("m", Kind::Mention)], &[], false, NOW).unwrap();
        let at = s.events(1).unwrap()[0].at;
        s.set_status(1, Status::Done, NOW).unwrap();
        assert_eq!(s.known_until(1).unwrap(), at);
        s.set_state("atlassian_last_sync", &(at + 50).to_string()).unwrap();
        s.set_status(1, Status::Done, NOW + 900).unwrap();
        // A later check does not change what was known then.
        s.set_state("atlassian_last_sync", &(at + 999).to_string()).unwrap();
        assert_eq!(s.known_until(1).unwrap(), at + 50);
        assert_eq!(s.known_until(9).unwrap(), 0);
    }

    #[test]
    fn team_reviews_come_back_unless_ticked_off() {
        let mut s = Store::in_memory().unwrap();
        for n in [1, 2] {
            s.apply(&item(n), false, &[event(&format!("r{n}"), Kind::ReviewRequested)], &[], false, NOW).unwrap();
        }
        // The first closed by itself, the second by the user.
        s.apply(&item(1), false, &[], &[], false, NOW).unwrap();
        s.set_status(2, Status::Done, NOW).unwrap();
        for n in [1, 2] {
            let team = event(&format!("r{n}"), Kind::TeamReview);
            assert!(s.apply(&item(n), false, &[team], &[], true, NOW + 1).unwrap().is_empty());
            s.group_item(&format!("N{n}"), "reviews:team", "Team reviews", "s").unwrap();
        }
        assert_eq!([1, 2].map(|n| s.task(n).unwrap().status), [Status::Todo, Status::Done]);
        let e = &s.events(1).unwrap()[0];
        assert_eq!((e.kind, e.read, e.resolved), (Kind::TeamReview, true, false));
        assert_eq!((s.count_needing_you(NOW).unwrap(), s.count_unseen(NOW).unwrap()), (0, 0));

        // Claude cannot rename the group or add to it.
        let other = s.add_task("Other", None, NOW).unwrap();
        let team = s.task(1).unwrap().group_id.unwrap();
        assert_eq!(s.fixed_groups().unwrap(), [team]);
        s.set_groups(&[Proposal { group: team, name: "Mine".into(), summary: "s".into(), tasks: vec![other] }]).unwrap();
        assert_ne!(s.task(other).unwrap().group_id, Some(team));
        assert_eq!(s.groups().unwrap()[0].name, "Team reviews");

        s.ungroup_item("N1", "reviews:team").unwrap();
        assert_eq!(s.task(1).unwrap().group_id, None);
        // Nobody asks any more.
        s.apply(&item(1), false, &[], &[], false, NOW + 2).unwrap();
        assert_eq!(s.task(1).unwrap().status, Status::Done);
    }

    #[test]
    fn done_tasks_come_back() {
        let mut s = Store::in_memory().unwrap();
        let done = |s: &mut Store| {
            s.set_status(1, Status::Done, NOW).unwrap();
        };
        // A new mention.
        let first = event("m1", Kind::Mention);
        s.apply(&item(1), false, std::slice::from_ref(&first), &[], false, NOW).unwrap();
        done(&mut s);
        s.apply(&item(1), false, std::slice::from_ref(&first), &[], false, NOW).unwrap();
        assert_eq!(status(&s), Status::Done);
        s.apply(&item(1), false, &[first.clone(), event("m2", Kind::Mention)], &[], false, NOW).unwrap();
        assert_eq!(status(&s), Status::Todo);
        // A review, then the same review asked for again.
        let review = event("r", Kind::ReviewRequested);
        s.apply(&item(1), false, std::slice::from_ref(&review), &[], false, NOW).unwrap();
        done(&mut s);
        s.apply(&item(1), false, &[], &[], false, NOW).unwrap();
        assert_eq!(status(&s), Status::Done);
        s.apply(&item(1), false, &[review], &[], false, NOW).unwrap();
        assert_eq!(status(&s), Status::Todo);

        // An own pull request: changes requested, a build that fails anew, and reopening.
        let mut s = Store::in_memory().unwrap();
        let (open, closed) = (item(1), Item { open: false, ..item(1) });
        s.apply(&open, true, &[], &[], false, NOW).unwrap();
        for kind in [Kind::ChangesRequested, Kind::BuildFailed] {
            done(&mut s);
            s.apply(&open, true, &[], &[], false, NOW).unwrap();
            assert_eq!(status(&s), Status::Done);
            s.apply(&open, true, &[event(kind.as_str(), kind)], &[], false, NOW).unwrap();
            assert_eq!(status(&s), Status::InProgress);
        }
        s.apply(&closed, true, &[], &[], false, NOW).unwrap();
        assert_eq!(status(&s), Status::Done);
        let news = s.apply(&open, true, &[], &[], false, NOW).unwrap();
        assert_eq!((status(&s), news.len()), (Status::InProgress, 1));
    }

    #[test]
    fn snoozing_until_a_change() {
        let mut s = Store::in_memory().unwrap();
        let e = [event("r", Kind::ReviewRequested)];
        s.apply(&item(1), false, &e, &[], false, NOW).unwrap();
        s.snooze(1, UNTIL_CHANGE).unwrap();
        s.apply(&item(1), false, &e, &[], false, NOW).unwrap();
        assert!(s.wake_snoozed(NOW + 9_999_999).unwrap().is_empty());
        assert!(s.take_reminders(4, NOW + 9_999_999).unwrap().is_empty());
        assert_eq!(s.count_needing_you(NOW).unwrap(), 0);
        s.apply(&item(1), false, &[e[0].clone(), event("m", Kind::Mention)], &[], false, NOW).unwrap();
        assert_eq!(s.task(1).unwrap().snoozed_until, None);
        // A timed snooze is kept.
        s.snooze(1, NOW + 500).unwrap();
        s.apply(&item(1), false, &[e[0].clone(), event("m2", Kind::Mention)], &[], false, NOW).unwrap();
        assert_eq!(s.task(1).unwrap().snoozed_until, Some(NOW + 500));

        let id = s.add_task("Call", Some(NOW + 10), NOW).unwrap();
        s.snooze(id, UNTIL_CHANGE).unwrap();
        assert_eq!(s.take_due(NOW + 10).unwrap().len(), 1);
        assert_eq!(s.task(id).unwrap().snoozed_until, None);
    }

    #[test]
    fn cleaning_keeps_open_work() {
        let mut s = Store::in_memory().unwrap();
        let later = NOW + 100 * 86400;
        let named = |n: i64, open| (Item { open, ..item(n) }, [event(&format!("m{n}"), Kind::Mention)]);
        for (n, open) in [(1, false), (2, false), (3, true)] {
            let (i, e) = named(n, open);
            s.apply(&i, false, &e, &[], false, NOW).unwrap();
        }
        s.add_task("Call Tom", None, NOW).unwrap();
        for id in [2, 3, 4] {
            s.set_status(id, Status::Done, NOW).unwrap();
            s.tidied(id).unwrap();
        }
        let ids = |tasks: Vec<Task>| tasks.iter().map(|t| t.id).collect::<Vec<_>>();
        s.clean(NOW + 89 * 86400).unwrap();
        assert_eq!(ids(s.current_tasks(NOW + 89 * 86400).unwrap()).len(), 4);
        s.set_state("keep_done", "0").unwrap();
        s.clean(later).unwrap();
        assert_eq!(ids(s.current_tasks(later).unwrap()).len(), 4);

        s.set_state("keep_done", "90").unwrap();
        s.clean(later).unwrap();
        let mut left = ids(s.tasks().unwrap());
        left.sort();
        assert_eq!(left, [1, 3]);
        assert_eq!(ids(s.current_tasks(later).unwrap()), [1]);
        // Its page is still open, and what the user ticked off does not come back.
        let (i, e) = named(3, true);
        assert!(s.apply(&i, false, &e, &[], false, later).unwrap().is_empty());
        assert_eq!(s.task(3).unwrap().status, Status::Done);
        s.apply(&named(3, false).0, false, &e, &[], false, later).unwrap();
        s.clean(later).unwrap();
        assert_eq!(ids(s.tasks().unwrap()), [1]);
    }

    #[test]
    fn cleaning_follows_jira_and_confluence() {
        let mut s = Store::in_memory().unwrap();
        let later = NOW + 100 * 86400;
        for (n, id) in [(1, "jira:AB-1"), (2, "jira:AB-2"), (3, "confluence:7")] {
            let i = Item { node_id: id.into(), key: id.into(), link: Some("page"), ..item(n) };
            s.apply(&i, false, &[event(id, Kind::Mention)], &[], false, NOW).unwrap();
            s.set_status(n, Status::Done, NOW).unwrap();
            s.tidied(n).unwrap();
        }
        // Still read at every check.
        let i = Item { node_id: "jira:AB-2".into(), key: "jira:AB-2".into(), link: Some("page"), ..item(2) };
        s.apply(&i, false, &[], &[], false, later).unwrap();
        s.set_state("atlassian_last_sync", &later.to_string()).unwrap();
        s.clean(later).unwrap();
        assert_eq!(s.tasks().unwrap().iter().map(|t| t.id).collect::<Vec<_>>(), [2]);
        assert!(s.item_version("confluence:7").unwrap().is_some());
        assert!(s.item_version("jira:AB-1").unwrap().is_none());
    }

    #[test]
    fn unfinished_clean_up_comes_first() {
        let mut s = Store::in_memory().unwrap();
        s.add_task("Call Tom", None, NOW).unwrap();
        s.set_status(1, Status::Done, NOW).unwrap();
        s.clean(NOW + 400 * 86400).unwrap();
        assert_eq!(s.ticked_off().unwrap(), [1]);
        s.tidied(1).unwrap();
        s.clean(NOW + 400 * 86400).unwrap();
        assert!(s.tasks().unwrap().is_empty());
    }

    #[test]
    fn upgrade_tidies_what_the_user_finished_before() {
        let mut s = Store::in_memory().unwrap();
        for (n, by) in [(1, Some(true)), (2, Some(false)), (3, None), (4, Some(true)), (5, Some(true))] {
            s.add_task("Old", None, NOW).unwrap();
            s.db.execute("UPDATE tasks SET status = 'done', done_at = ?2, done_by_user = ?3 WHERE id = ?1", params![n, NOW, by]).unwrap();
        }
        s.apply(&item(9), false, &[Event { at: NOW - 60, ..event("m", Kind::Mention) }], &[], false, NOW).unwrap();
        s.db.execute("UPDATE events SET task_id = 4", []).unwrap();
        // Already waiting, with a time of its own.
        s.set_state("ticked:5", "7").unwrap();
        s.db.execute_batch("ALTER TABLE events DROP COLUMN said; ALTER TABLE events DROP COLUMN answered; ALTER TABLE events DROP COLUMN answered_for;").unwrap();
        s.db.pragma_update(None, "user_version", 6).unwrap();
        let s = Store::setup(s.db).unwrap();
        assert_eq!(s.ticked_off().unwrap(), [1, 4, 5]);
        assert_eq!([1, 4, 5].map(|n| s.known_until(n).unwrap()), [NOW - 900, NOW - 60, 7]);
        // Only once.
        s.tidied(1).unwrap();
        assert_eq!(Store::setup(s.db).unwrap().ticked_off().unwrap(), [4, 5]);
    }
}
