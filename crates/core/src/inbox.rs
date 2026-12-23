//! What happens to GitHub's own notifications when the user marks a task as done.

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

    pub fn wanted(store: &Store) -> Result<Inbox> {
        let set = store.state("done_inbox")?;
        Ok(Inbox::ALL.iter().find(|c| set.as_deref() == Some(c.1)).map_or(Inbox::Read, |c| c.0))
    }
}

pub struct GitHubInbox;

impl Provider for GitHubInbox {
    fn owns(&self, link: &Link) -> bool {
        link.kind == "pr" || link.kind == "issue"
    }

    fn after(&self, store: &Store, config: &Config, link: &Link) -> Result<()> {
        let wanted = Inbox::wanted(store)?;
        match link.reference.split_once('#') {
            Some((repo, _)) if wanted != Inbox::Leave && !store.tool_is_off(Tool::Gh)? => {
                GitHub { config }.settle(repo, &link.url, wanted == Inbox::Remove)
            }
            _ => Ok(()),
        }
    }
}
