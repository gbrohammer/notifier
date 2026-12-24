//! What "Done" and "Start" mean to the service behind a task. Each service decides for itself: it can do
//! something quietly afterwards, or ask the user first. The window shows any question that is
//! described here, so a new service needs no window code of its own.

use crate::config::Config;
use crate::inbox::{AtlassianInbox, GitHubInbox};
use crate::pagerduty::Incidents;
use crate::model::{Link, Status, Task};
use crate::store::Store;
use anyhow::{Context, Result, ensure};

/// What the user is about to do with a task.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    Start,
    Done,
}

/// Asked before a task is started or marked as done.
#[derive(Debug, Clone, PartialEq)]
pub struct Form {
    pub step: Step,
    pub title: String,
    pub choices: Vec<Choice>,
}

/// One way to finish, such as "Resolve" or "Reassign".
#[derive(Debug, Clone, PartialEq)]
pub struct Choice {
    pub id: String,
    pub label: String,
    /// What it will do, when the label does not say it all.
    pub note: String,
    pub comment: Comment,
    /// Something to choose as well, such as a colleague: its name, and the id and label of each.
    pub pick: Option<(&'static str, Vec<(String, String)>)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Comment {
    None,
    Optional,
    Required,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Answer {
    pub choice: String,
    pub comment: String,
    /// The id of what was picked.
    pub pick: String,
}

impl Form {
    /// Is the answer complete, and one of those that were offered?
    pub fn check(&self, a: &Answer) -> Result<()> {
        let choice = self.choices.iter().find(|c| c.id == a.choice).context("choose what to do first")?;
        ensure!(choice.comment != Comment::Required || !a.comment.trim().is_empty(), "write a comment first");
        if let Some((name, options)) = &choice.pick {
            ensure!(options.iter().any(|o| o.0 == a.pick), "choose: {}", name.to_lowercase());
        }
        Ok(())
    }
}

/// A service that tasks come from. Everything is optional.
pub trait Provider: Sync {
    /// Does this link lead to something of this service?
    fn owns(&self, link: &Link) -> bool;

    /// What to ask before the task is done. None marks it as done right away.
    fn form(&self, _store: &Store, _config: &Config, _link: &Link) -> Result<Option<Form>> {
        Ok(None)
    }

    /// Carry out the answer. The task stays open when this fails.
    fn finish(&self, _store: &Store, _config: &Config, _link: &Link, _answer: &Answer) -> Result<()> {
        Ok(())
    }

    /// What to ask before the task is started. None only starts it here. Has to answer at once,
    /// so from what is known already.
    fn start_form(&self, _store: &Store, _task: i64, _link: &Link) -> Result<Option<Form>> {
        Ok(None)
    }

    /// Carry out the answer. The task is not started when this fails.
    fn start(&self, _store: &mut Store, _task: i64, _link: &Link, _answer: &Answer, _now: i64) -> Result<()> {
        Ok(())
    }

    /// Runs in the background once the task is done, and again later if it fails.
    fn after(&self, _store: &Store, _config: &Config, _task: i64, _link: &Link) -> Result<()> {
        Ok(())
    }
}

pub const PROVIDERS: &[&dyn Provider] = &[
    &GitHubInbox,
    &AtlassianInbox,
    &Incidents,
    #[cfg(debug_assertions)]
    &Demo,
];

/// To try the window without a real service: `notifier link 1 https://demo.invalid`.
#[cfg(debug_assertions)]
struct Demo;

#[cfg(debug_assertions)]
impl Provider for Demo {
    fn owns(&self, link: &Link) -> bool {
        link.url == "https://demo.invalid"
    }

    fn form(&self, _: &Store, _: &Config, _: &Link) -> Result<Option<Form>> {
        let people = [("1", "Robin Example"), ("2", "Sam Example")].map(|(a, b)| (a.to_string(), b.to_string())).to_vec();
        Ok(Some(Form {
            step: Step::Done,
            title: "Finish this incident".into(),
            choices: vec![
                Choice { id: "resolve".into(), label: "Resolve".into(), note: String::new(), comment: Comment::Optional, pick: None },
                Choice { id: "reassign".into(), label: "Reassign".into(), note: String::new(), comment: Comment::Required, pick: Some(("Person", people)) },
            ],
        }))
    }

    fn finish(&self, _: &Store, _: &Config, _: &Link, a: &Answer) -> Result<()> {
        ensure!(a.comment != "fail", "the demo failed, as asked");
        Ok(())
    }
}

/// The first question that a service has about this task.
pub fn form(providers: &[&dyn Provider], store: &Store, config: &Config, task: i64) -> Result<Option<Form>> {
    for link in store.links(task)? {
        for p in providers.iter().filter(|p| p.owns(&link)) {
            if let Some(form) = p.form(store, config, &link)? {
                return Ok(Some(form));
            }
        }
    }
    Ok(None)
}

/// Carry out the answer at the service that asked, then mark the task as done.
pub fn finish(providers: &[&dyn Provider], store: &mut Store, config: &Config, task: i64, answer: &Answer, now: i64) -> Result<Task> {
    'asked: for link in store.links(task)? {
        for p in providers.iter().filter(|p| p.owns(&link)) {
            if let Some(form) = p.form(store, config, &link)? {
                form.check(answer)?;
                p.finish(store, config, &link, answer)?;
                break 'asked;
            }
        }
    }
    store.set_status(task, Status::Done, now)
}

/// The first question that a service has before this task is started.
pub fn start_form(providers: &[&dyn Provider], store: &Store, task: i64) -> Result<Option<Form>> {
    for link in store.links(task)? {
        for p in providers.iter().filter(|p| p.owns(&link)) {
            if let Some(form) = p.start_form(store, task, &link)? {
                return Ok(Some(form));
            }
        }
    }
    Ok(None)
}

/// Carry out the answer at the service that asked, then start the task.
pub fn start(providers: &[&dyn Provider], store: &mut Store, task: i64, answer: &Answer, now: i64) -> Result<Task> {
    'asked: for link in store.links(task)? {
        for p in providers.iter().filter(|p| p.owns(&link)) {
            if let Some(form) = p.start_form(store, task, &link)? {
                form.check(answer)?;
                p.start(store, task, &link, answer, now)?;
                break 'asked;
            }
        }
    }
    store.set_status(task, Status::InProgress, now)
}

/// Handle the tasks that were marked as done since the last time. One that fails is tried again
/// later, and does not hold up the others.
pub fn after(providers: &[&dyn Provider], store: &Store, config: &Config) -> Result<()> {
    let mut result = Ok(());
    for task in store.ticked_off()? {
        let mut failed = false;
        for link in store.links(task)? {
            for p in providers.iter().filter(|p| p.owns(&link)) {
                if let Err(e) = p.after(store, config, task, &link) {
                    failed = true;
                    result = Err(e);
                }
            }
        }
        if !failed {
            store.tidied(task)?;
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    /// Asks for a comment, and fails when the comment says so.
    #[derive(Default)]
    struct Pager(Mutex<Vec<String>>);

    impl Provider for Pager {
        fn owns(&self, link: &Link) -> bool {
            link.kind == "incident"
        }
        fn form(&self, _: &Store, _: &Config, _: &Link) -> Result<Option<Form>> {
            let people = vec![("U1".to_string(), "Sam".to_string())];
            Ok(Some(Form {
                step: Step::Done,
                title: "Finish the incident".into(),
                choices: vec![
                    Choice { id: "resolve".into(), label: "Resolve".into(), note: String::new(), comment: Comment::Required, pick: None },
                    Choice { id: "reassign".into(), label: "Reassign".into(), note: String::new(), comment: Comment::Optional, pick: Some(("Person", people)) },
                ],
            }))
        }
        fn finish(&self, _: &Store, _: &Config, link: &Link, a: &Answer) -> Result<()> {
            ensure!(a.comment != "fail", "no connection");
            self.0.lock().unwrap().push(format!("{} {} {} {}", link.reference, a.choice, a.pick, a.comment));
            Ok(())
        }
        fn after(&self, _: &Store, _: &Config, _: i64, link: &Link) -> Result<()> {
            ensure!(link.reference != "P1", "no connection");
            Ok(())
        }
    }

    fn answer(choice: &str, comment: &str, pick: &str) -> Answer {
        Answer { choice: choice.into(), comment: comment.into(), pick: pick.into() }
    }

    #[test]
    fn a_failure_does_not_hold_up_other_tasks() {
        let mut s = Store::in_memory().unwrap();
        for name in ["P1", "P2"] {
            let id = s.add_task(name, None, 1).unwrap();
            s.link(id, "incident", name, "").unwrap();
            s.set_status(id, Status::Done, 2).unwrap();
        }
        assert!(after(&[&Pager::default()], &s, &Config::default()).is_err());
        assert_eq!(s.ticked_off().unwrap(), [1]);
    }

    #[test]
    fn a_service_can_ask_first() {
        let (pager, config) = (Pager::default(), Config::default());
        let all: &[&dyn Provider] = &[&pager];
        let mut s = Store::in_memory().unwrap();
        let id = s.add_task("Disk full", None, 1).unwrap();
        assert_eq!(form(all, &s, &config, id).unwrap(), None);
        s.link(id, "incident", "P1", "").unwrap();
        assert_eq!(form(all, &s, &config, id).unwrap().unwrap().choices.len(), 2);
        for wrong in [answer("", "x", ""), answer("resolve", " ", ""), answer("reassign", "", "U9"), answer("resolve", "fail", "")] {
            assert!(finish(all, &mut s, &config, id, &wrong, 2).is_err());
            assert_ne!(s.task(id).unwrap().status, Status::Done);
        }
        finish(all, &mut s, &config, id, &answer("reassign", "over to you", "U1"), 2).unwrap();
        assert_eq!(s.task(id).unwrap().status, Status::Done);
        assert_eq!(*pager.0.lock().unwrap(), ["P1 reassign U1 over to you"]);
    }
}
