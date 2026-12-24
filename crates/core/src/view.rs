//! What the command-line tool and the window show about a task.

use crate::model::{Category, Kind, Link, Status, StoredEvent, Task, TicketState};
use crate::when;

/// Colour of the badge: the most urgent thing among the new events.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    Broken,
    NeedsYou,
    Quiet,
}

/// Number of new events and how urgent they are. None when nothing is new.
pub fn badge(events: &[StoredEvent]) -> Option<(usize, Tone)> {
    let new: Vec<Kind> = events.iter().filter(|e| !e.read && !e.resolved).map(|e| e.kind).collect();
    let tone = if new.contains(&Kind::BuildFailed) || new.contains(&Kind::Incident) {
        Tone::Broken
    } else if new.iter().any(|k| k.needs_you()) {
        Tone::NeedsYou
    } else {
        Tone::Quiet
    };
    (!new.is_empty()).then_some((new.len(), tone))
}

pub fn needs_you(task: &Task, events: &[StoredEvent]) -> bool {
    task.status != Status::Done && events.iter().any(StoredEvent::waits)
}

/// The user's choice, or else what the task asks for next.
pub fn category(task: &Task, events: &[StoredEvent]) -> Category {
    if let Some(c) = task.category {
        return c;
    }
    let open = |k: Kind| events.iter().any(|e| !e.resolved && e.kind == k);
    let over = task.status == Status::Done;
    if open(Kind::Mention) {
        Category::Reply
    } else if events.iter().any(|e| matches!(e.kind, Kind::Incident | Kind::Alert))
        || task.mine && !over && (open(Kind::BuildFailed) || open(Kind::Blocked) || open(Kind::ChangesRequested))
    {
        Category::Fix
    } else if task.mine && !over && task.ready {
        Category::Merge
    } else if let Some(t) = &task.ticket {
        t.stage.category()
    } else if task.mine {
        Category::Coding
    } else if events.iter().any(|e| matches!(e.kind, Kind::ReviewRequested | Kind::TeamReview)) {
        Category::Review
    } else if task.status == Status::InProgress {
        Category::Coding
    } else if events.iter().any(|e| e.kind == Kind::Assigned) {
        Category::Ticket
    } else if events.iter().any(|e| e.kind == Kind::Mention) {
        Category::Reply
    } else {
        Category::Task
    }
}

/// The most useful single line about a task.
pub fn line(task: &Task, events: &[StoredEvent]) -> Option<String> {
    if let Some(due) = task.due_at.filter(|_| task.status != Status::Done) {
        return Some(format!("Due {}", when::show(due)));
    }
    let open = |e: &&StoredEvent| !e.resolved;
    [Kind::Question, Kind::Mention, Kind::Incident, Kind::BuildFailed, Kind::Blocked, Kind::ChangesRequested, Kind::ReviewRequested, Kind::Assigned, Kind::Outdated, Kind::TeamReview]
        .into_iter()
        .find_map(|k| events.iter().filter(open).find(|e| e.kind == k))
        .map(|e| e.text.clone())
        .or_else(|| task.standing.clone())
        .or_else(|| task.ticket.as_ref().map(ticket_line))
        .or_else(|| events.iter().find(open).map(|e| e.text.clone()))
}

fn ticket_line(t: &TicketState) -> String {
    match t.sprint_end {
        Some(end) => format!("{}, {}. Sprint ends {}.", t.key, t.status, when::day(end)),
        None => format!("{}, {}", t.key, t.status),
    }
}

/// Where a task belongs in the list of finished and snoozed tasks, in the order shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Section {
    Snoozed,
    DoneToday,
    DoneThisWeek,
    DoneEarlier,
}

impl Section {
    pub fn label(self) -> &'static str {
        match self {
            Section::Snoozed => "Snoozed",
            Section::DoneToday => "Done today",
            Section::DoneThisWeek => "Done in the last 7 days",
            Section::DoneEarlier => "Done earlier",
        }
    }
}

/// None for a task that is open now.
pub fn section(task: &Task, now: i64) -> Option<Section> {
    if task.status == Status::Done {
        let days = when::days_ago(task.done_at.unwrap_or(0), now);
        Some(match days {
            ..=0 => Section::DoneToday,
            1..=7 => Section::DoneThisWeek,
            _ => Section::DoneEarlier,
        })
    } else {
        task.snoozed_until.is_some_and(|u| u > now).then_some(Section::Snoozed)
    }
}

/// Finished and snoozed tasks: what wakes first, then what ended last.
pub fn put_away(tasks: Vec<Task>, now: i64) -> Vec<(Section, Task)> {
    let mut out: Vec<_> = tasks.into_iter().filter_map(|t| section(&t, now).map(|s| (s, t))).collect();
    out.sort_by_key(|(s, t)| (*s, if *s == Section::Snoozed { t.snoozed_until.unwrap_or(0) } else { -t.done_at.unwrap_or(0) }));
    out
}

/// The line under such a task: how it ended, or until when it waits and for what.
pub fn away_line(task: &Task, events: &[StoredEvent]) -> String {
    let note = task.note.clone().filter(|n| !n.is_empty());
    if task.status == Status::Done {
        return note.or_else(|| task.ticket.as_ref().map(|t| format!("{} is {}.", t.key, t.status))).unwrap_or_else(|| {
            match task.done_by_user {
                Some(true) => "You marked it as done.",
                Some(false) => "Closed by itself, nothing was asked of you any more.",
                None => "Done.",
            }
            .into()
        });
    }
    let until = format!("Waits until {}.", when::show(task.snoozed_until.unwrap_or(0)));
    match note.or_else(|| line(task, events)) {
        Some(why) => format!("{until} {why}"),
        None => until,
    }
}

/// The page to open for a task: the newest comment that waits for the user, or else its own page.
pub fn page(events: &[StoredEvent], links: &[Link]) -> Option<String> {
    let comment = |e: &&StoredEvent| !e.resolved && matches!(e.kind, Kind::Mention | Kind::ChangesRequested) && !e.url.is_empty();
    let own = || links.iter().map(|l| &l.url).find(|u| !u.is_empty());
    events.iter().filter(comment).max_by_key(|e| e.at).map(|e| &e.url).or_else(own).cloned()
}

/// What was written after a comment, in one line.
pub fn since(e: &StoredEvent, now: i64) -> String {
    let said = &e.said;
    let done = if e.answered && !e.resolved { ". Looks answered." } else { "" };
    let ago = when::ago(said.last_at, now);
    match said.total {
        0 => String::new(),
        1 => format!("1 comment since, by {}, {ago}{done}", said.last_by),
        n => format!("{n} comments since, last by {}, {ago}{done}", said.last_by),
    }
}

/// Repeats of the same thing, shown as one row.
pub struct Row<'a> {
    pub event: &'a StoredEvent,
    pub times: usize,
    pub new: bool,
}

/// Events split into those that need the user and the rest, with repeats merged.
pub fn rows(events: &[StoredEvent]) -> (Vec<Row<'_>>, Vec<Row<'_>>) {
    let mut needs: Vec<Row> = vec![];
    let mut updates: Vec<Row> = vec![];
    // These have a place of their own.
    for e in events.iter().filter(|e| !matches!(e.kind, Kind::Question | Kind::Outdated)) {
        let group = if e.waits() { &mut needs } else { &mut updates };
        let same = |r: &&mut Row| r.event.kind == e.kind && r.event.text == e.text && r.event.resolved == e.resolved;
        match group.iter_mut().find(same) {
            Some(r) => {
                r.times += 1;
                r.new |= !e.read;
            }
            None => group.push(Row { event: e, times: 1, new: !e.read }),
        }
    }
    (needs, updates)
}

/// Text for the pointer on the tray icon.
pub fn tray_text(needs: usize, unseen: usize) -> String {
    match unseen {
        0 => headline(needs),
        1 => format!("{}. 1 has news.", headline(needs)),
        n => format!("{}. {n} have news.", headline(needs)),
    }
}

pub fn headline(needs: usize) -> String {
    match needs {
        0 => "Nothing needs you right now".into(),
        1 => "1 task needs you".into(),
        n => format!("{n} tasks need you"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn category_follows_a_pull_request() {
        let e = |kind, resolved| StoredEvent { id: 0, kind, text: String::new(), url: String::new(), at: 0, read: true, resolved, said: Default::default(), answered: false };
        let mut t = Task { status: Status::InProgress, mine: true, ..Task::default() };
        assert_eq!(category(&t, &[]), Category::Coding);
        assert_eq!(category(&t, &[e(Kind::BuildFailed, false)]), Category::Fix);
        assert_eq!(category(&t, &[e(Kind::BuildFailed, true)]), Category::Coding);
        t.ready = true;
        assert_eq!(category(&t, &[e(Kind::BuildFailed, true), e(Kind::Approved, false)]), Category::Merge);
        assert_eq!(category(&t, &[e(Kind::Mention, false)]), Category::Reply);
        t.status = Status::Done;
        assert_eq!(category(&t, &[]), Category::Coding);
        t = Task { mine: false, ready: false, status: Status::Todo, ..t };
        assert_eq!(category(&t, &[]), Category::Task);
        assert_eq!(category(&t, &[e(Kind::ReviewRequested, true)]), Category::Review);
        assert_eq!(category(&t, &[e(Kind::Assigned, false)]), Category::Ticket);
        t.category = Some(Category::Testing);
        assert_eq!(category(&t, &[e(Kind::Mention, false)]), Category::Testing);
    }

    #[test]
    fn put_away_tasks_are_in_order() {
        let now = crate::now();
        let done = |id, at, by| Task { id, status: Status::Done, done_at: Some(at), done_by_user: by, ..Task::default() };
        let snoozed = |id, until| Task { id, snoozed_until: Some(until), ..Task::default() };
        let all = vec![
            done(1, now - 40 * 86400, None),
            done(2, now, Some(true)),
            snoozed(3, when::UNTIL_CHANGE),
            snoozed(4, now + 60),
            snoozed(5, now - 60),
            done(6, now - 3 * 86400, Some(false)),
        ];
        let out: Vec<_> = put_away(all.clone(), now).iter().map(|(s, t)| (*s, t.id)).collect();
        use Section::*;
        assert_eq!(out, [(Snoozed, 4), (Snoozed, 3), (DoneToday, 2), (DoneThisWeek, 6), (DoneEarlier, 1)]);
        assert_eq!(away_line(&all[2], &[]), "Waits until something changes.");
        assert_eq!(away_line(&all[1], &[]), "You marked it as done.");
        let noted = Task { note: Some("Ann merged it.".into()), ..all[1].clone() };
        assert_eq!(away_line(&noted, &[]), "Ann merged it.");
    }

    #[test]
    fn opens_the_comment_that_waits_for_the_user() {
        let e = |kind, at, resolved| StoredEvent { at, url: format!("https://x/{at}"), ..event(kind, "t", true, resolved) };
        let links = [Link { kind: "ticket".into(), reference: "AB-1".into(), url: "https://x/ticket".into() }];
        let all = [e(Kind::BuildFailed, 9, false), e(Kind::Mention, 7, true), e(Kind::Mention, 5, false), e(Kind::Mention, 3, false)];
        assert_eq!(page(&all, &links).unwrap(), "https://x/5");
        assert_eq!(page(&all[..2], &links).unwrap(), "https://x/ticket");
        assert_eq!(page(&[], &[]), None);
    }

    #[test]
    fn an_answered_mention_no_longer_needs_the_user() {
        let open = event(Kind::Mention, "t", true, false);
        let answered = StoredEvent { answered: true, ..open.clone() };
        assert!(needs_you(&Task::default(), &[open]) && !needs_you(&Task::default(), std::slice::from_ref(&answered)));
        let all = [answered];
        assert_eq!((rows(&all).0.len(), rows(&all).1.len()), (0, 1));
    }

    fn event(kind: Kind, text: &str, read: bool, resolved: bool) -> StoredEvent {
        StoredEvent { id: 0, kind, text: text.into(), url: String::new(), at: 0, read, resolved, said: Default::default(), answered: false }
    }

    #[test]
    fn badge_shows_the_most_urgent() {
        let bot = event(Kind::BotComment, "b", false, false);
        let ask = event(Kind::Mention, "m", false, false);
        let build = event(Kind::BuildFailed, "x", false, false);
        assert_eq!(badge(std::slice::from_ref(&bot)), Some((1, Tone::Quiet)));
        assert_eq!(badge(&[bot.clone(), ask.clone()]), Some((2, Tone::NeedsYou)));
        assert_eq!(badge(&[bot, ask, build]), Some((3, Tone::Broken)));
        assert_eq!(badge(&[event(Kind::Mention, "m", true, false)]), None);
    }

    #[test]
    fn repeats_share_a_row() {
        let e = [
            event(Kind::BotComment, "b", true, false),
            event(Kind::BotComment, "b", false, false),
            event(Kind::Mention, "m", true, true),
            event(Kind::Mention, "m", true, false),
        ];
        let (needs, updates) = rows(&e);
        assert_eq!((needs.len(), updates.len()), (1, 2));
        assert!(updates[0].times == 2 && updates[0].new);
    }
}
