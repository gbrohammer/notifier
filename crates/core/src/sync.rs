use crate::atlassian::{Atlassian, Ticket};
use crate::boards::{self, Board, Stage};
use crate::config::Config;
use crate::derive;
use crate::github::{GitHub, Item};
use crate::model::{Fresh, Kind};
use crate::pagerduty;
use crate::reviews::{self, Place};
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
    let place = Place::chosen(store)?;
    let config = &Config { review_max_people: reviews::max_people(store, config)?, ..config.clone() };
    let source = GitHub { config };
    let (me, found) = source.discover(&since.to_string())?;

    // After a change of rules, look at everything again.
    // The number changes when more is kept of each page.
    let choices = format!("{} 2", reviews::rules(place, config));
    let recheck = store.state("rules")?.as_deref() != Some(&choices);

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

    let mut items = source.details(&ids)?;
    let own = |i: &Item| i.is_pr && i.open && i.author.eq_ignore_ascii_case(&me);
    // Reading the page makes GitHub work out whether it can merge, which takes a moment.
    let unknown: Vec<String> = items.iter().filter(|i| own(i) && i.merge_state == "UNKNOWN").map(|i| i.node_id.clone()).collect();
    if !unknown.is_empty() {
        std::thread::sleep(std::time::Duration::from_secs(3));
        for again in source.details(&unknown)? {
            if let Some(i) = items.iter_mut().find(|i| i.node_id == again.node_id) {
                *i = again;
            }
        }
    }
    let mut rules: Vec<(String, Vec<String>)> = vec![];
    for i in items.iter_mut().filter(|i| own(i) && i.merge_state == "BLOCKED") {
        let repo = i.key.split('#').next().unwrap_or_default();
        let place = format!("{repo}#{}", i.base);
        if !rules.iter().any(|r| r.0 == place) {
            rules.push((place.clone(), source.branch_rules(repo, &i.base)));
        }
        i.rules = rules.iter().find(|r| r.0 == place).map(|r| r.1.clone()).unwrap_or_default();
    }

    let mut fresh = vec![];
    for item in items {
        let mut events = derive::events(&item, &me, config, now);
        if place == Place::Skip {
            events.retain(|e| e.kind != Kind::TeamReview);
        }
        let team = reviews::is_team(&events);
        let mine = item.is_pr && item.author.eq_ignore_ascii_case(&me);
        let keys = tickets::find_keys(&format!("{} {}", item.title, item.branch), &config.ticket_projects);
        // What comes back because of another choice is no news.
        let quiet = recheck && team;
        let news = store.apply(&item, mine, &events, &keys, first || quiet, now)?;
        if !quiet {
            fresh.extend(news);
        }
        if team && place == Place::Group {
            store.group_item(&item.node_id, reviews::GROUP, reviews::NAME, reviews::SUMMARY)?;
        } else {
            store.ungroup_item(&item.node_id, reviews::GROUP)?;
        }
    }
    store.set_state("rules", &choices)?;
    if first {
        store.set_state("github_first_sync", &now.to_string())?;
    }
    store.set_state("github_last_sync", &now.to_string())?;
    Ok(Outcome { first, fresh })
}

/// Read PagerDuty once and save what changed. None when the key is missing.
pub fn pagerduty(store: &mut Store) -> Result<Option<Outcome>> {
    let now = crate::now();
    let Some(api) = pagerduty::Api::open(store)? else { return Ok(None) };
    let services = pagerduty::followed(store)?;
    let found = api.incidents(&services)?;
    let first = store.state("pagerduty_first_sync")?.is_none();
    let mine: Vec<&str> = found.iter().filter(|i| i.mine).map(|i| i.id.as_str()).collect();
    store.set_state("pagerduty_mine", &mine.join(","))?;
    // What comes and goes because the user chose other services is no news.
    let choice = services.iter().map(|s| s.0.as_str()).collect::<Vec<_>>().join(",");
    let changed = store.state("pagerduty_read")?.unwrap_or_default() != choice;
    let mut fresh = take_incidents(store, &found, first || changed, now)?;
    if changed {
        fresh.retain(|f| f.kind.needs_you());
        store.set_state("pagerduty_read", &choice)?;
    }
    // Only needed to reassign, so a problem here is no reason to stop.
    if let Err(e) = pagerduty::learn_names(store, &api, now) {
        eprintln!("PagerDuty: reading names: {e:#}");
    }
    if first {
        store.set_state("pagerduty_first_sync", &now.to_string())?;
    }
    Ok(Some(Outcome { first, fresh }))
}

fn take_incidents(store: &mut Store, found: &[pagerduty::Incident], first: bool, now: i64) -> Result<Vec<Fresh>> {
    let mut fresh = vec![];
    for i in found {
        let item = i.item();
        let known = store.item_version(&item.node_id)?.is_some();
        let mut news = store.apply(&item, false, &[i.event()], &[], first, now)?;
        // Handed to someone else, often by the user, while they still follow the service.
        news.retain(|f| !(known && f.kind == Kind::Alert));
        fresh.extend(news);
        if !i.service.is_empty() {
            let (name, summary) = pagerduty::group(&i.service_name);
            store.group_item(&item.node_id, &format!("pd:{}", i.service), &name, &summary)?;
        }
    }
    // Resolved, or given to someone else.
    for node_id in store.open_items("pd:")? {
        if !found.iter().any(|i| i.item().node_id == node_id) {
            let key = node_id.trim_start_matches("pd:").to_string();
            let gone = Item { node_id, key, link: Some(pagerduty::LINK), ..Item::default() };
            fresh.extend(store.apply(&gone, false, &[], &[], first, now)?);
        }
    }
    Ok(fresh)
}

/// Boards are read again after this long, or when a status turns up that is not known.
const BOARD_AGE: i64 = 86400;

/// Read Jira and Confluence once and save what changed. `claude` allows asking Claude what
/// the statuses of a board mean.
pub fn atlassian(store: &mut Store, config: &Config, claude: bool) -> Result<Outcome> {
    let now = crate::now();
    let first = store.state("atlassian_first_sync")?.is_none();
    let source = Atlassian;
    let me = source.me()?;
    let days = derive::MENTION_DAYS;
    let (mine, named, pages) = std::thread::scope(|s| {
        let mine = s.spawn(|| {
            // Jira's "done" can mean "accepted, not released", so look at recent ones as well.
            source.tickets(&format!("assignee = currentUser() AND (statusCategory != Done OR updated >= -{days}d) ORDER BY updated DESC"))
        });
        let named = s.spawn(|| source.tickets(&format!("comment ~ currentUser() AND updated >= -{days}d ORDER BY updated DESC")));
        let pages = s.spawn(|| source.confluence(now));
        let gone = || anyhow::anyhow!("the search stopped");
        (mine.join().map_err(|_| gone()), named.join().map_err(|_| gone()), pages.join().map_err(|_| gone()))
    });
    let (mut mine, named) = (mine??, named??);
    // Not everyone with Jira has Confluence.
    let pages = pages?.unwrap_or_else(|e| {
        eprintln!("Confluence: {e:#}");
        vec![]
    });

    // Tickets that left the list: given to someone else, or finished some time ago.
    let missing: Vec<String> = store.tracked_tickets()?.into_iter().filter(|k| !mine.iter().any(|t| t.key == *k)).collect();
    for key in missing {
        match source.tickets(&format!("key = {key}")) {
            Ok(found) => match found.into_iter().find(|t| t.assignee == me) {
                Some(t) => mine.push(t),
                None => store.drop_ticket(&key, now)?,
            },
            // Jira says the same for a ticket that is gone and one the user may not see.
            Err(e) if format!("{e:#}").contains("does not exist") => store.drop_ticket(&key, now)?,
            Err(e) => return Err(e),
        }
    }

    let boards = read_boards(store, config, &mine, claude, now)?;
    let mut in_sprint: Vec<(String, &boards::Sprint)> = vec![];
    for sprint in boards.iter().flat_map(|b| &b.sprints) {
        let tickets = source.tickets(&format!("assignee = currentUser() AND sprint = {}", sprint.id))?;
        in_sprint.extend(tickets.into_iter().map(|t| (t.key, sprint)));
    }

    let tracked = store.tracked_tickets()?;
    let mut fresh = vec![];
    let mut read: Vec<&str> = vec![];
    for t in &mine {
        let Some(board) = boards.iter().find(|b| b.project == t.project) else { continue };
        let Some(stage) = board.stage(&t.status) else { continue };
        let sprint = in_sprint.iter().find(|s| s.0 == t.key).map(|s| s.1);
        let sprint_end = sprint.map(|s| s.end);
        let known = tracked.contains(&t.key);
        if !known && !wanted(t, stage, board, sprint_end) {
            continue;
        }
        let mentions = if named.iter().any(|n| n.key == t.key) { new_mentions(store, t, &me, now)? } else { vec![] };
        let item = Item { keep: !stage.is_over(), ..page(t) };
        fresh.extend(store.apply(&item, false, &mentions, &[], first, now)?);
        fresh.extend(store.follow_ticket(t, stage, sprint_end, first, now)?);
        place_in_sprint(store, &item.node_id, stage, sprint)?;
        store.set_state(&format!("seen:{}", t.key), &t.updated)?;
        read.push(&t.key);
    }
    // Mentions on tickets that are not a task of the user.
    for t in &named {
        if read.contains(&t.key.as_str()) || comments_known(store, t)? {
            continue;
        }
        let mentions = source.mentions(t, &me, now)?;
        if !mentions.is_empty() {
            fresh.extend(store.apply(&page(t), false, &mentions, &[], first, now)?);
        }
        store.set_state(&format!("seen:{}", t.key), &t.updated)?;
    }
    for (item, event) in pages {
        // A page is changed often after it named someone, so only its first time counts.
        if store.item_version(&item.node_id)?.is_none() {
            fresh.extend(store.apply(&item, false, &[event], &[], first, now)?);
        }
    }
    if let Some(site) = mine.iter().chain(&named).find_map(|t| t.url.split_once("/browse/")) {
        store.address_tickets(site.0)?;
    }
    if first {
        store.set_state("atlassian_first_sync", &now.to_string())?;
    }
    store.set_state("comments_whole", "1")?;
    store.set_state("atlassian_last_sync", &now.to_string())?;
    Ok(Outcome { first, fresh })
}

/// Groups of tickets in the current sprint that nobody has started. Each board has its own.
pub const SPRINT: &str = "sprint:";

fn place_in_sprint(store: &mut Store, node_id: &str, stage: Stage, sprint: Option<&boards::Sprint>) -> Result<()> {
    let sprint = sprint.filter(|_| stage.task_status() == crate::model::Status::Todo);
    // The board stays while its sprints follow each other.
    let key = sprint.map(|s| format!("{SPRINT}{}", s.board));
    store.leave_fixed(node_id, SPRINT, key.as_deref())?;
    if let (Some(s), Some(key)) = (sprint, key) {
        store.group_item(node_id, &key, &format!("To do in {}", s.name), "Tickets of this sprint that are not started.")?;
    }
    Ok(())
}

fn page(t: &Ticket) -> Item {
    Item {
        node_id: format!("jira:{}", t.key),
        key: t.key.clone(),
        title: t.summary.clone(),
        url: t.url.clone(),
        open: true,
        updated_at: t.updated.clone(),
        link: Some("ticket"),
        ..Item::default()
    }
}

/// All mentions on a ticket that has a task. Without a change there is nothing to read, but
/// then nothing is passed on either, which would close no mention.
/// Nothing changed on the ticket since its comments were read. Those that an older version read
/// are read once more, because it kept only their first words.
fn comments_known(store: &Store, t: &crate::atlassian::Ticket) -> Result<bool> {
    let whole = store.state("comments_whole")?.is_some();
    Ok(whole && store.state(&format!("seen:{}", t.key))?.as_deref() == Some(&t.updated))
}

fn new_mentions(store: &Store, t: &Ticket, me: &str, now: i64) -> Result<Vec<crate::model::Event>> {
    if comments_known(store, t)? {
        return Ok(vec![]);
    }
    Atlassian.mentions(t, me, now)
}

/// Should this ticket become a task? Those in the sprint, and those that are going on. Without
/// sprints, everything that is ready.
fn wanted(t: &Ticket, stage: Stage, board: &Board, sprint_end: Option<i64>) -> bool {
    if t.is_epic || stage.is_over() {
        return false;
    }
    let going_on = matches!(stage, Stage::Working | Stage::Review | Stage::Testing | Stage::Waiting);
    sprint_end.is_some() || going_on || (board.sprints.is_empty() && stage == Stage::Ready)
}

/// Boards of all projects in which the user has tickets.
fn read_boards(store: &Store, config: &Config, tickets: &[Ticket], claude: bool, now: i64) -> Result<Vec<Board>> {
    let mut known = store.boards()?;
    let mut projects: Vec<&str> = tickets.iter().map(|t| t.project.as_str()).collect();
    projects.sort();
    projects.dedup();
    for project in projects {
        let own: Vec<&Ticket> = tickets.iter().filter(|t| t.project == project).collect();
        let at = known.iter().position(|b| b.project == project);
        if let Some(b) = at.map(|i| &known[i]) {
            let complete = own.iter().all(|t| b.stage(&t.status).is_some());
            let sprint_over = b.sprints.iter().any(|s| s.end < now);
            let retry = claude && !b.read_by_claude || b.sprints.iter().any(|s| s.board == 0);
            if complete && !sprint_over && !retry && now - b.read_at < BOARD_AGE {
                continue;
            }
        }
        let mut examples: Vec<&Ticket> = vec![];
        for t in &own {
            if !examples.iter().any(|e| e.status == t.status) {
                examples.push(t);
            }
        }
        let keys: Vec<&str> = examples.iter().take(10).map(|t| t.key.as_str()).collect();
        let flow = Atlassian.workflow(project, &keys)?;
        let mut board = at.map(|i| known.remove(i)).unwrap_or_default();
        board.project = project.into();
        board.name = own[0].project_name.clone();
        board.sprints = Atlassian.sprints(project)?;
        board.read_at = now;
        let same = |a: &boards::Workflow| a.statuses == flow.statuses;
        if !same(&board.flow) || (claude && !board.read_by_claude) {
            let read = if claude { boards::read(config, &flow) } else { Ok(boards::complete(&flow, vec![])) };
            // Without an answer, guess for now and ask again next time.
            board.read_by_claude = claude && read.is_ok();
            board.meanings = read.unwrap_or_else(|e| {
                eprintln!("reading the board {project}: {e:#}");
                boards::complete(&flow, vec![])
            });
        }
        board.flow = flow;
        store.save_board(&board)?;
        known.push(board);
    }
    Ok(known)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::boards::Sprint;

    #[test]
    fn incidents_come_go_and_come_back() {
        use crate::groups::Proposal;
        use crate::model::Status;
        let incident = |id: &str, service: &str| pagerduty::Incident { id: id.into(), title: format!("Alarm {id}"), url: "https://x".into(), urgent: true, mine: true, service: service.into(), service_name: format!("Service {service}"), changed: String::new(), at: 5 };
        let (a, b, c) = (incident("P1", "S1"), incident("P2", "S1"), incident("P3", "S2"));
        let mut s = Store::in_memory().unwrap();
        let fresh = take_incidents(&mut s, &[a.clone(), b.clone(), c.clone()], false, 10).unwrap();
        assert_eq!(fresh.iter().map(|f| f.kind).collect::<Vec<_>>(), [Kind::Incident; 3]);
        let group = |s: &Store, id| s.task(id).unwrap().group_id;
        assert!(group(&s, 1).is_some() && group(&s, 1) == group(&s, 2) && group(&s, 1) != group(&s, 3));
        // Claude's groups leave them alone.
        let typed: Vec<i64> = ["x", "y"].iter().map(|t| s.add_task(t, None, 10).unwrap()).collect();
        s.set_groups(&[Proposal { group: 0, name: "Mine".into(), summary: "s".into(), tasks: typed }]).unwrap();
        s.set_groups(&[]).unwrap();
        assert_eq!(s.groups().unwrap().iter().map(|g| g.name.as_str()).collect::<Vec<_>>(), ["Service S1", "Service S2"]);
        assert!(group(&s, 1).is_some());
        // Ticked off here, and still in PagerDuty's list for a moment.
        s.set_status(1, Status::Done, 11).unwrap();
        assert!(take_incidents(&mut s, &[a.clone(), b.clone(), c.clone()], false, 12).unwrap().is_empty());
        // One is gone from the list, and closes; another was ticked off, which is no news.
        let fresh = take_incidents(&mut s, std::slice::from_ref(&c), false, 13).unwrap();
        assert_eq!(fresh.iter().map(|f| (f.task_id, f.kind)).collect::<Vec<_>>(), [(2, Kind::Closed)]);
        // Triggered again.
        let fresh = take_incidents(&mut s, &[a, c], false, 14).unwrap();
        assert_eq!(fresh.iter().map(|f| (f.task_id, f.kind)).collect::<Vec<_>>(), [(1, Kind::Incident)]);
        assert_eq!(s.task(1).unwrap().status, Status::Todo);
        // One in a followed service is a task that does not call for the user, until it is theirs.
        let mut d = incident("P4", "S2");
        d.mine = false;
        let c = incident("P3", "S2");
        let kinds = |fresh: Vec<Fresh>| fresh.iter().map(|f| f.kind).collect::<Vec<_>>();
        assert_eq!(kinds(take_incidents(&mut s, &[c.clone(), d.clone()], false, 15).unwrap()), [Kind::Alert, Kind::Closed]);
        d.mine = true;
        assert_eq!(kinds(take_incidents(&mut s, &[c.clone(), d.clone()], false, 16).unwrap()), [Kind::Incident]);
        d.mine = false;
        assert!(take_incidents(&mut s, &[c, d], false, 17).unwrap().is_empty());
    }

    #[test]
    fn every_board_has_a_group_for_its_sprint() {
        let mut s = Store::in_memory().unwrap();
        let sprint = |board, name: &str| boards::Sprint { id: board * 10, board, name: name.into(), start: 0, end: 9 };
        for n in 1..=3 {
            let t = Ticket { key: format!("AB-{n}"), status: "To Do".into(), ..Ticket::default() };
            s.apply(&Item { keep: true, ..page(&t) }, false, &[], &[], false, 1).unwrap();
        }
        let place = |s: &mut Store, n: i64, stage, sprint: Option<&boards::Sprint>| {
            place_in_sprint(s, &format!("jira:AB-{n}"), stage, sprint).unwrap();
            s.task(n).unwrap().group_id
        };
        let (a, b) = (sprint(1, "Blue 7"), sprint(2, "Red 3"));
        let first = place(&mut s, 1, Stage::Ready, Some(&a));
        assert!(first.is_some() && first == place(&mut s, 2, Stage::Backlog, Some(&a)));
        let other = place(&mut s, 3, Stage::Ready, Some(&b));
        assert!(other.is_some() && other != first);
        // The next sprint of the same board.
        assert_eq!(place(&mut s, 1, Stage::Ready, Some(&sprint(1, "Blue 8"))), first);
        assert!(s.groups().unwrap().iter().any(|g| g.name == "To do in Blue 8"));
        // Moved to another board, started, and taken out of the sprint.
        assert_eq!(place(&mut s, 1, Stage::Ready, Some(&b)), other);
        assert_eq!(place(&mut s, 2, Stage::Working, Some(&a)), None);
        assert_eq!(place(&mut s, 3, Stage::Ready, None), None);
    }

    #[test]
    fn only_current_tickets_become_tasks() {
        let t = Ticket::default();
        let flow = Board::default();
        let sprints = Board { sprints: vec![Sprint { id: 1, board: 1, name: "S".into(), start: 0, end: 9 }], ..Board::default() };
        assert!(wanted(&t, Stage::Ready, &sprints, Some(9)));
        assert!(!wanted(&t, Stage::Ready, &sprints, None));
        assert!(wanted(&t, Stage::Ready, &flow, None));
        assert!(wanted(&t, Stage::Testing, &sprints, None));
        assert!(!wanted(&t, Stage::Backlog, &flow, None));
        assert!(!wanted(&t, Stage::Release, &sprints, Some(9)));
        assert!(!wanted(&Ticket { is_epic: true, ..t }, Stage::Working, &sprints, Some(9)));
    }
}
