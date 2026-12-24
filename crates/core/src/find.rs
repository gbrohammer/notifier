//! Search, filters and order of the list. They cover open, snoozed and done tasks alike.

use crate::groups;
use crate::model::{Category, Link, Status, StoredEvent, Task};
use crate::store::Store;
use crate::tools::Tool;
use crate::view::{self, Section};
use anyhow::Result;

/// Where a task comes from, as the filter shows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    GitHub,
    Atlassian,
    PagerDuty,
    /// The user added it.
    Own,
}

impl Source {
    pub const ALL: [(Source, &str); 4] =
        [(Source::GitHub, "GitHub"), (Source::Atlassian, "Jira and Confluence"), (Source::PagerDuty, "PagerDuty"), (Source::Own, "Added by you")];

    fn of(links: &[Link]) -> Source {
        // A page that the user linked is named after its address, one from Confluence is not.
        let page = |l: &Link| l.kind == "page" && l.reference != l.url;
        match groups::source(links) {
            Some(Tool::Gh) => Source::GitHub,
            Some(Tool::PagerDuty) => Source::PagerDuty,
            Some(_) => Source::Atlassian,
            None if links.iter().any(page) => Source::Atlassian,
            None => Source::Own,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Sort {
    /// What needs the user first, and the latest first among those that are done.
    #[default]
    Urgent,
    Newest,
    Oldest,
}

impl Sort {
    pub const ALL: [(Sort, &str, &str); 3] =
        [(Sort::Urgent, "urgent", "Most urgent"), (Sort::Newest, "newest", "Newest"), (Sort::Oldest, "oldest", "Oldest")];

    pub fn chosen(store: &Store) -> Result<Sort> {
        let set = store.state("list_sort")?;
        Ok(Sort::ALL.iter().find(|s| set.as_deref() == Some(s.1)).map_or(Sort::Urgent, |s| s.0))
    }
}

/// What the user looks for. Within one kind of filter any choice will do, but all kinds have
/// to match.
#[derive(Debug, Clone, Default)]
pub struct Find {
    pub text: String,
    pub sources: Vec<Source>,
    pub categories: Vec<Category>,
    pub statuses: Vec<Status>,
}

/// A task with what the list needs to know about it.
pub struct Entry {
    pub task: Task,
    pub events: Vec<StoredEvent>,
    pub links: Vec<Link>,
    /// None while it is open.
    pub section: Option<Section>,
    pub source: Source,
    pub category: Category,
}

impl Entry {
    /// When something last happened.
    fn at(&self) -> i64 {
        let last = self.events.iter().map(|e| e.at).max().unwrap_or(0);
        self.task.done_at.unwrap_or(last.max(self.task.created_at))
    }
}

impl Find {
    pub fn is_active(&self) -> bool {
        !self.text.trim().is_empty() || !self.sources.is_empty() || !self.categories.is_empty() || !self.statuses.is_empty()
    }

    fn matches(&self, e: &Entry, group: &str) -> bool {
        (self.sources.is_empty() || self.sources.contains(&e.source))
            && (self.categories.is_empty() || self.categories.contains(&e.category))
            && (self.statuses.is_empty() || self.statuses.contains(&e.task.status))
            && self.has_words(e, group)
    }

    /// Every word has to be somewhere, in any order.
    fn has_words(&self, e: &Entry, group: &str) -> bool {
        let text = self.text.to_lowercase();
        let mut words = text.split_whitespace().peekable();
        if words.peek().is_none() {
            return true;
        }
        let t = &e.task;
        let mut all: Vec<&str> = vec![&t.title, group, e.category.label()];
        all.extend([&t.said, &t.note, &t.standing].into_iter().flatten().map(String::as_str));
        all.extend(t.ticket.iter().flat_map(|k| [k.key.as_str(), k.status.as_str()]));
        all.extend(e.links.iter().flat_map(|l| [l.reference.as_str(), l.url.as_str()]));
        all.extend(e.events.iter().map(|e| e.text.as_str()));
        let all = all.join("\n").to_lowercase();
        words.all(|w| all.contains(w))
    }
}

/// Everything there is, in the order of the store.
pub fn entries(store: &Store, now: i64) -> Result<Vec<Entry>> {
    let mut out = vec![];
    for task in store.current_tasks(now)? {
        let (events, links) = (store.events(task.id)?, store.links(task.id)?);
        let (section, category) = (view::section(&task, now), view::category(&task, &events));
        out.push(Entry { section, source: Source::of(&links), category, task, events, links });
    }
    Ok(out)
}

/// The rows to show. Without a filter that is either what is open or what is put away; with one
/// it is every match, first the open ones.
pub fn pick(all: Vec<Entry>, find: &Find, sort: Sort, away: bool, groups: &[crate::groups::Group]) -> Vec<Entry> {
    let name = |e: &Entry| e.task.group_id.and_then(|id| groups.iter().find(|g| g.id == id)).map_or("", |g| g.name.as_str());
    let active = find.is_active();
    let mut out: Vec<Entry> =
        all.into_iter().filter(|e| if active { find.matches(e, name(e)) } else { e.section.is_some() == away }).collect();
    out.sort_by_key(|e| {
        let order = match (sort, e.section) {
            // The store has put these in order.
            (Sort::Urgent, None) => 0,
            (Sort::Urgent, Some(Section::Snoozed)) => e.task.snoozed_until.unwrap_or(0),
            (Sort::Oldest, _) => e.at(),
            _ => -e.at(),
        };
        (e.section, order)
    });
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 2_000_000_000;

    fn store() -> Store {
        let mut s = Store::in_memory().unwrap();
        for (n, (title, kind, reference)) in [
            ("Review “Retry the upload”", "pr", "o/shop#7"),
            ("Price sync", "ticket", "AB-12"),
            ("Disk full", crate::pagerduty::LINK, "P1"),
            ("Call Tom", "page", "https://x.net/retry"),
            ("Plan", "page", "Plan (5)"),
        ]
        .into_iter()
        .enumerate()
        {
            let id = s.add_task(title, None, NOW + n as i64).unwrap();
            let url = if reference.starts_with("https") { reference } else { "https://y.net" };
            s.link(id, kind, reference, url).unwrap();
        }
        s
    }

    fn ids(s: &Store, find: &Find, sort: Sort, away: bool) -> Vec<i64> {
        pick(entries(s, NOW + 10).unwrap(), find, sort, away, &s.groups().unwrap()).iter().map(|e| e.task.id).collect()
    }

    fn text(t: &str) -> Find {
        Find { text: t.into(), ..Find::default() }
    }

    #[test]
    fn finds_words_anywhere() {
        let s = store();
        for (words, found) in [("RETRY", vec![4, 1]), ("upload retry", vec![1]), ("ab-12", vec![2]), ("shop#7", vec![1]), ("nothing", vec![])] {
            assert_eq!(ids(&s, &text(words), Sort::Newest, false), found, "{words}");
        }
        assert!(!text("  ").is_active());
    }

    #[test]
    fn filters_combine() {
        let mut s = store();
        s.set_category(1, Some(Category::Review)).unwrap();
        s.set_category(2, Some(Category::Review)).unwrap();
        let from = |sources: &[Source]| Find { sources: sources.to_vec(), ..Find::default() };
        assert_eq!(ids(&s, &from(&[Source::Atlassian]), Sort::Oldest, false), [2, 5]);
        assert_eq!(ids(&s, &from(&[Source::GitHub, Source::PagerDuty]), Sort::Oldest, false), [1, 3]);
        assert_eq!(ids(&s, &from(&[Source::Own]), Sort::Oldest, false), [4]);
        let reviews = Find { categories: vec![Category::Review], ..from(&[Source::Atlassian]) };
        assert_eq!(ids(&s, &reviews, Sort::Urgent, false), [2]);
        s.group_item("none", "k", "Uploads", "s").unwrap();
        assert_eq!(ids(&s, &Find { text: "price".into(), ..from(&[Source::GitHub]) }, Sort::Urgent, false), [0i64; 0]);
    }

    #[test]
    fn finds_what_is_in_progress() {
        let mut s = store();
        s.set_status(2, Status::InProgress, NOW).unwrap();
        s.set_status(3, Status::InProgress, NOW).unwrap();
        s.set_status(4, Status::Waiting, NOW).unwrap();
        s.snooze(3, NOW + 1000).unwrap();
        let going = Find { statuses: vec![Status::InProgress], ..Find::default() };
        assert!(going.is_active());
        assert_eq!(ids(&s, &going, Sort::Oldest, false), [2, 3]);
        assert_eq!(ids(&s, &Find { sources: vec![Source::Atlassian], ..going }, Sort::Oldest, false), [2]);
    }

    #[test]
    fn a_filter_covers_snoozed_and_done_tasks() {
        let mut s = store();
        s.set_status(1, Status::Done, NOW).unwrap();
        s.snooze(4, NOW + 1000).unwrap();
        assert_eq!(ids(&s, &Find::default(), Sort::Oldest, false), [2, 3, 5]);
        assert_eq!(ids(&s, &Find::default(), Sort::Oldest, true), [4, 1]);
        s.add_task("Retry it", None, NOW).unwrap();
        for away in [false, true] {
            assert_eq!(ids(&s, &text("retry"), Sort::Urgent, away), [6, 4, 1]);
        }
    }
}
