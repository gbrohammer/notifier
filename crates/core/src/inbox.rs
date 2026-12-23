//! What happens to GitHub's own notifications when the user marks a task as done.

use crate::config::Config;
use crate::github::GitHub;
use crate::store::Store;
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

/// Handle the tasks that were marked as done since the last time.
pub fn tidy(store: &Store, config: &Config) -> Result<()> {
    let wanted = Inbox::wanted(store)?;
    for task in store.ticked_off()? {
        let pages: Vec<(String, String)> = store
            .links(task)?
            .into_iter()
            .filter(|l| l.kind == "pr" || l.kind == "issue")
            .filter_map(|l| Some((l.reference.split_once('#')?.0.to_string(), l.url)))
            .collect();
        if wanted != Inbox::Leave {
            for (repo, url) in pages {
                GitHub { config }.settle(&repo, &url, wanted == Inbox::Remove)?;
            }
        }
        store.tidied(task)?;
    }
    Ok(())
}
