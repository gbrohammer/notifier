//! What happens to the notifications of GitHub and Atlassian themselves when the user marks a
//! task as done.

use crate::atlassian::{Atlassian, Notice};
use crate::config::Config;
use crate::done::{Answer, Choice, Comment, Form, Provider, Step};
use crate::github::GitHub;
use crate::model::{Link, Status, TicketState};
use crate::store::Store;
use crate::tools::Tool;
use anyhow::Result;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Inbox {
    /// Out of the inbox. New activity brings it back.
    Remove,
    Read,
    Leave,
}

impl Inbox {
    pub const ALL: [(Inbox, &str, &str); 3] =
        [(Inbox::Remove, "remove", "Remove it"), (Inbox::Read, "read", "Mark as read"), (Inbox::Leave, "leave", "Leave it")];

    pub fn github(store: &Store) -> Result<Inbox> {
        Inbox::chosen(store, "done_inbox", Inbox::Read)
    }

    pub fn atlassian(store: &Store) -> Result<Inbox> {
        Inbox::chosen(store, "done_atlassian", Inbox::Remove)
    }

    fn chosen(store: &Store, name: &str, otherwise: Inbox) -> Result<Inbox> {
        let set = store.state(name)?;
        Ok(Inbox::ALL.iter().find(|c| set.as_deref() == Some(c.1)).map_or(otherwise, |c| c.0))
    }
}

pub struct GitHubInbox;

impl Provider for GitHubInbox {
    fn owns(&self, link: &Link) -> bool {
        link.kind == "pr" || link.kind == "issue"
    }

    fn after(&self, store: &Store, config: &Config, task: i64, link: &Link) -> Result<()> {
        let wanted = Inbox::github(store)?;
        match link.reference.split_once('#') {
            Some((repo, _)) if wanted != Inbox::Leave && !store.tool_is_off(Tool::Gh)? => {
                let done = store.task(task)?.done_at.unwrap_or(0);
                GitHub { config }.settle(repo, &link.url, wanted == Inbox::Remove, done)
            }
            _ => Ok(()),
        }
    }
}

pub struct AtlassianInbox;

impl Provider for AtlassianInbox {
    fn owns(&self, link: &Link) -> bool {
        link.kind == "ticket" || link.kind == "page"
    }

    fn start_form(&self, store: &Store, task: i64, link: &Link) -> Result<Option<Form>> {
        let Some(t) = own_ticket(store, task, link)? else { return Ok(None) };
        let board = store.boards()?.into_iter().find(|b| t.key.rsplit_once('-').is_some_and(|k| k.0 == b.project));
        let Some(board) = board.filter(|_| t.stage.task_status() != Status::InProgress) else { return Ok(None) };
        // Teams can have more than one such status, so the one this user has most comes first.
        let used: Vec<String> = store.tasks()?.into_iter().filter_map(|t| t.ticket).filter(|o| o.key.starts_with(&format!("{}-", board.project))).map(|o| o.status).collect();
        let mut targets = board.starts();
        targets.sort_by_key(|s| std::cmp::Reverse(used.iter().filter(|u| *u == s).count()));
        if targets.is_empty() {
            return Ok(None);
        }
        let choice = |id: &str, label: String, note: String| Choice { id: id.into(), label, note, comment: Comment::None, pick: None };
        let mut choices: Vec<Choice> = targets
            .iter()
            .map(|s| choice(s, format!("Move to {s}"), format!("This moves {} from {} to {s} in Jira, where your team can see it.", t.key, t.status)))
            .collect();
        choices.push(choice(ONLY_HERE, "Only start it here".into(), format!("{} stays {} in Jira.", t.key, t.status)));
        Ok(Some(Form { step: Step::Start, title: format!("Start {}", t.key), choices }))
    }

    fn start(&self, store: &mut Store, task: i64, link: &Link, answer: &Answer, now: i64) -> Result<()> {
        if answer.choice == ONLY_HERE {
            return Ok(());
        }
        Atlassian.move_ticket(&link.reference, &answer.choice)?;
        store.moved_ticket(task, &answer.choice, now)
    }

    fn after(&self, store: &Store, _: &Config, task: i64, link: &Link) -> Result<()> {
        let wanted = Inbox::atlassian(store)?;
        if wanted == Inbox::Leave || store.tool_is_off(Tool::Twg)? {
            return Ok(());
        }
        let (Some(about), Some(site)) = (About::of(link), site(&link.url)) else { return Ok(()) };
        // A pull request names its ticket as well, but finishing a review says nothing about
        // the ticket.
        if !store.is_item_of(&about.node_id(), task)? {
            return Ok(());
        }
        let known_until = store.known_until(task)?;
        let account = Atlassian.account(store, site)?;
        let ids: Vec<String> = account
            .notices()?
            .into_iter()
            .filter(|n| n.at <= known_until && about.matches(site, n) && (wanted == Inbox::Remove || n.unread))
            .map(|n| n.id)
            .collect();
        account.settle(&ids, wanted == Inbox::Remove)
    }
}

/// Empty is never the name of a status.
const ONLY_HERE: &str = "";

/// The ticket that the task is for. A pull request only names one.
fn own_ticket(store: &Store, task: i64, link: &Link) -> Result<Option<TicketState>> {
    if link.kind != "ticket" || store.tool_is_off(Tool::Twg)? || !store.is_item_of(&format!("jira:{}", link.reference), task)? {
        return Ok(None);
    }
    Ok(store.task(task)?.ticket.filter(|t| t.key == link.reference))
}

/// What a task from Atlassian is about.
#[derive(Debug, PartialEq)]
enum About<'a> {
    Ticket(&'a str),
    Comment(&'a str),
    Page(&'a str),
}

impl About<'_> {
    fn of(link: &Link) -> Option<About<'_>> {
        if link.kind == "ticket" {
            return Some(About::Ticket(&link.reference));
        }
        // "Title (id)". A page that the user linked has no id here, and is not a task's own.
        let id = link.reference.strip_suffix(')')?.rsplit_once('(')?.1;
        Some(if comment(&link.url).is_some() { About::Comment(id) } else { About::Page(id) })
    }

    fn node_id(&self) -> String {
        match self {
            About::Ticket(key) => format!("jira:{key}"),
            About::Comment(id) | About::Page(id) => format!("confluence:{id}"),
        }
    }

    fn matches(&self, host: &str, n: &Notice) -> bool {
        let part = |name: &str| n.url.split_once(name).and_then(|(_, rest)| rest.split(['/', '?', '#']).next());
        site(&n.url) == Some(host)
            && match self {
                About::Ticket(key) => part("/browse/") == Some(key),
                About::Comment(id) => comment(&n.url) == Some(id),
                About::Page(id) => part("/pages/") == Some(id) && comment(&n.url).is_none(),
            }
    }
}

/// The comment that an address leads to.
fn comment(url: &str) -> Option<&str> {
    let query = url.split_once('?')?.1.split('#').next()?;
    query.split('&').find_map(|p| p.strip_prefix("focusedCommentId="))
}

/// Host name in an address.
fn site(url: &str) -> Option<&str> {
    url.strip_prefix("https://")?.split(['/', '?', '#']).next().filter(|h| !h.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn notice(url: &str) -> Notice {
        Notice { id: "1".into(), at: 1, unread: true, url: url.into() }
    }

    fn link(kind: &str, reference: &str, url: &str) -> Link {
        Link { kind: kind.into(), reference: reference.into(), url: url.into() }
    }

    #[test]
    fn each_service_has_its_own_choice() {
        let s = Store::in_memory().unwrap();
        assert_eq!((Inbox::github(&s).unwrap(), Inbox::atlassian(&s).unwrap()), (Inbox::Read, Inbox::Remove));
        s.set_state("done_atlassian", "leave").unwrap();
        assert_eq!((Inbox::github(&s).unwrap(), Inbox::atlassian(&s).unwrap()), (Inbox::Read, Inbox::Leave));
    }

    #[test]
    fn finds_the_notifications_of_a_ticket() {
        let l = link("ticket", "AB-1", "https://x.net/browse/AB-1");
        let about = About::of(&l).unwrap();
        assert_eq!(about.node_id(), "jira:AB-1");
        let hit = |url: &str| about.matches("x.net", &notice(url));
        assert!(hit("https://x.net/browse/AB-1"));
        assert!(hit("https://x.net/browse/AB-1?focusedCommentId=7&sourceType=mention#comment-7"));
        for other in ["https://x.net/browse/AB-12", "https://x.net/browse/CAB-1", "https://y.net/browse/AB-1", "https://x.net/wiki/AB-1", ""] {
            assert!(!hit(other), "{other}");
        }
    }

    #[test]
    fn tells_a_page_from_its_comments() {
        let (page, one) = ("https://x.net/wiki/spaces/A/pages/5/Plan", "https://x.net/wiki/spaces/A/pages/5/Plan?focusedCommentId=7");
        let (l, c) = (link("page", "Plan (v2) (5)", page), link("page", "Plan (7)", one));
        let (l, c) = (About::of(&l).unwrap(), About::of(&c).unwrap());
        assert_eq!((&l, &c), (&About::Page("5"), &About::Comment("7")));
        assert!(l.matches("x.net", &notice(page)) && !l.matches("x.net", &notice(one)));
        assert!(c.matches("x.net", &notice(one)) && !c.matches("x.net", &notice(page)));
        assert!(!c.matches("x.net", &notice("https://x.net/wiki/spaces/A/pages/5/Plan?focusedCommentId=71")));
        assert_eq!(About::of(&link("page", page, page)), None);
    }

    #[test]
    fn a_review_leaves_the_notifications_of_its_ticket() {
        let mut s = Store::in_memory().unwrap();
        let id = s.add_task("Review it", None, 1).unwrap();
        s.link(id, "ticket", "AB-1", "https://x.net/browse/AB-1").unwrap();
        // Would fail or go online if it went any further.
        AtlassianInbox.after(&s, &Config::default(), id, &s.links(id).unwrap()[0]).unwrap();
        assert!(!s.is_item_of("jira:AB-1", id).unwrap());
    }

    #[test]
    fn starting_a_ticket_says_what_it_does() {
        use crate::boards::{Board, Meaning, Move, Stage, Workflow};
        use crate::done::{PROVIDERS, start, start_form};
        let mut s = Store::in_memory().unwrap();
        let meaning = |status: &str, stage| Meaning { status: status.into(), stage, sure: true };
        let to = |to: &str| Move { name: format!("Go {to}"), to: to.into() };
        let mut ticket = |n: i64, status: &str, stage| {
            let t = crate::atlassian::Ticket { key: format!("AB-{n}"), url: format!("https://x.net/browse/AB-{n}"), status: status.into(), ..Default::default() };
            let item = crate::github::Item { node_id: format!("jira:AB-{n}"), key: t.key.clone(), title: "T".into(), url: t.url.clone(), open: true, keep: true, link: Some("ticket"), ..Default::default() };
            s.apply(&item, false, &[], &[], false, 1).unwrap();
            s.follow_ticket(&t, stage, None, false, 1).unwrap();
        };
        ticket(1, "To Do", Stage::Ready);
        ticket(2, "In Progress", Stage::Working);
        assert_eq!(start_form(PROVIDERS, &s, 1).unwrap(), None);
        s.save_board(&Board {
            project: "AB".into(),
            meanings: vec![meaning("To Do", Stage::Ready), meaning("In Dev", Stage::Working), meaning("In Progress", Stage::Working), meaning("Stuck", Stage::Working)],
            flow: Workflow { statuses: vec![], moves: vec![to("In Dev"), to("In Progress"), to("In Progress"), to("To Do")] },
            ..Board::default()
        })
        .unwrap();
        let form = start_form(PROVIDERS, &s, 1).unwrap().unwrap();
        assert_eq!(form.choices.iter().map(|c| c.label.as_str()).collect::<Vec<_>>(), ["Move to In Progress", "Move to In Dev", "Only start it here"]);
        assert_eq!(form.choices[0].note, "This moves AB-1 from To Do to In Progress in Jira, where your team can see it.");
        // Going on already, and a review that only names the ticket.
        assert_eq!(start_form(PROVIDERS, &s, 2).unwrap(), None);
        let review = s.add_task("Review it", None, 1).unwrap();
        s.link(review, "ticket", "AB-1", "https://x.net/browse/AB-1").unwrap();
        assert_eq!(start_form(PROVIDERS, &s, review).unwrap(), None);
        let answer = |choice: &str| Answer { choice: choice.into(), ..Answer::default() };
        assert!(start(PROVIDERS, &mut s, 1, &answer("Stuck"), 2).is_err());
        assert_eq!(s.task(1).unwrap().status, Status::Todo);
        start(PROVIDERS, &mut s, 1, &answer(ONLY_HERE), 2).unwrap();
        let t = s.task(1).unwrap();
        assert_eq!((t.status, t.ticket.unwrap().status.as_str()), (Status::InProgress, "To Do"));
        // After a move, the next check has no news.
        s.moved_ticket(1, "In Progress", 3).unwrap();
        let moved = crate::atlassian::Ticket { key: "AB-1".into(), status: "In Progress".into(), ..Default::default() };
        assert!(s.follow_ticket(&moved, Stage::Working, None, false, 4).unwrap().is_empty());
    }

    /// Changes nothing: it lists what would go for the tasks in the database, and tries the
    /// calls with a notification that does not exist.
    #[test]
    #[ignore = "reads the user's notifications"]
    fn live_finds_notifications() {
        let s = Store::open_default().unwrap();
        for t in s.tasks().unwrap() {
            for l in s.links(t.id).unwrap().iter().filter(|l| AtlassianInbox.owns(l)) {
                let (Some(about), Some(host)) = (About::of(l), site(&l.url)) else { continue };
                if !s.is_item_of(&about.node_id(), t.id).unwrap() {
                    continue;
                }
                let account = Atlassian.account(&s, host).unwrap();
                let hits: Vec<Notice> = account.notices().unwrap().into_iter().filter(|n| about.matches(host, n)).collect();
                let until = s.known_until(t.id).unwrap();
                println!("{} {:?} {about:?}: {} found, {} would go", t.id, t.status, hits.len(), hits.iter().filter(|n| n.at <= until).count());
                for dismiss in [true, false] {
                    println!("  {:#}", account.settle(&["bm9uZQ==".into()], dismiss).unwrap_err());
                }
            }
        }
    }
}
