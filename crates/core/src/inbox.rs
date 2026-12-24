//! What happens to the notifications of GitHub and Atlassian themselves when the user marks a
//! task as done.

use crate::atlassian::{Atlassian, Notice};
use crate::config::Config;
use crate::done::Provider;
use crate::github::GitHub;
use crate::model::Link;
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
