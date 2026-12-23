//! What the command-line tool and the window show about a task.

use crate::model::{Kind, Status, StoredEvent, Task};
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
    let tone = if new.iter().any(|k| matches!(k, Kind::BuildFailed | Kind::SignIn)) {
        Tone::Broken
    } else if new.iter().any(|k| k.needs_you()) {
        Tone::NeedsYou
    } else {
        Tone::Quiet
    };
    (!new.is_empty()).then_some((new.len(), tone))
}

pub fn needs_you(task: &Task, events: &[StoredEvent]) -> bool {
    task.status != Status::Done && events.iter().any(|e| !e.resolved && e.kind.needs_you())
}

/// The most useful single line about a task.
pub fn line(task: &Task, events: &[StoredEvent]) -> Option<String> {
    if let Some(due) = task.due_at.filter(|_| task.status != Status::Done) {
        return Some(format!("Due {}", when::show(due)));
    }
    let open = |e: &&StoredEvent| !e.resolved;
    [Kind::SignIn, Kind::Mention, Kind::BuildFailed, Kind::ChangesRequested, Kind::ReviewRequested, Kind::Assigned]
        .into_iter()
        .find_map(|k| events.iter().filter(open).find(|e| e.kind == k))
        .or_else(|| events.iter().find(open))
        .map(|e| e.text.clone())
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
    for e in events {
        let group = if e.kind.needs_you() && !e.resolved { &mut needs } else { &mut updates };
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

    fn event(kind: Kind, text: &str, read: bool, resolved: bool) -> StoredEvent {
        StoredEvent { kind, text: text.into(), url: String::new(), at: 0, read, resolved }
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
