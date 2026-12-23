use crate::config::Config;
use crate::derive;
use crate::github::GitHub;
use crate::model::Fresh;
use crate::store::Store;
use crate::tickets;
use anyhow::Result;

pub struct Outcome {
    /// The very first sync, which should not cause a popup for each item.
    pub first: bool,
    pub fresh: Vec<Fresh>,
}

/// Read GitHub once and save what changed.
pub fn github(store: &mut Store, config: &Config) -> Result<Outcome> {
    let now = crate::now();
    let first = store.state("github_first_sync")?.is_none();
    let since = jiff::Timestamp::from_second(now - derive::MENTION_DAYS * 86400)?;
    let source = GitHub { config };
    let (me, found) = source.discover(&since.to_string())?;

    // After a change of rules, look at everything again.
    let rules = config.rules();
    let recheck = store.state("rules")?.as_deref() != Some(&rules);

    let mut ids: Vec<String> = vec![];
    for f in &found {
        if f.mine || recheck || store.item_version(&f.node_id)?.as_deref() != Some(&f.updated_at) {
            ids.push(f.node_id.clone());
        }
    }
    // Merged, closed or reviewed items drop out of the search, so ask for them directly.
    for id in store.tracked_items()? {
        if !found.iter().any(|f| f.node_id == id) {
            ids.push(id);
        }
    }

    let mut fresh = vec![];
    for item in source.details(&ids)? {
        let events = derive::events(&item, &me, config, now);
        let mine = item.is_pr && item.author.eq_ignore_ascii_case(&me);
        let keys = tickets::find_keys(&format!("{} {}", item.title, item.branch), &config.ticket_projects);
        fresh.extend(store.apply(&item, mine, &events, &keys, first, now)?);
    }
    store.set_state("rules", &rules)?;
    if first {
        store.set_state("github_first_sync", &now.to_string())?;
    }
    store.set_state("github_last_sync", &now.to_string())?;
    Ok(Outcome { first, fresh })
}
