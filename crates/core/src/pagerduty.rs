//! PagerDuty, with the personal API key that everyone can make in their own profile. The key
//! is kept in the password store of the system.

use crate::done::{Answer, Choice, Comment, Form, Provider, Step};
use crate::config::Config;
use crate::github::Item;
use crate::model::{Event, Kind, Link};
use crate::store::Store;
use crate::tools::{Access, Tool};
use crate::{ai, secret, tools, web};
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

const KEY: &str = "pagerduty";
/// A key works in the region of its account, so both are tried.
const REGIONS: [&str; 2] = ["https://api.pagerduty.com", "https://api.eu.pagerduty.com"];
pub const LINK: &str = "incident";
/// The lists of colleagues and services are read again after this long.
const NAMES_AGE: i64 = 86400;

pub const STEPS: &str = "1. In PagerDuty, open your picture > My Profile > User Settings.\n\
2. Under API Access, choose Create API User Token, and copy the key.\n\
3. Paste it here. It can do what you can do in PagerDuty, and is kept in this computer's password store.";

/// The key is not accepted.
#[derive(Debug)]
struct Refused;

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("PagerDuty does not accept this key")
    }
}

impl std::error::Error for Refused {}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Me {
    id: String,
    email: String,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Names {
    read_at: i64,
    /// Id and name.
    all: Vec<(String, String)>,
}

pub struct Api {
    key: String,
    home: String,
    me: Me,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Incident {
    pub id: String,
    pub title: String,
    pub url: String,
    pub urgent: bool,
    /// Assigned to the user, not only in a service that they follow.
    pub mine: bool,
    pub service: String,
    pub service_name: String,
    pub changed: String,
    pub at: i64,
}

impl Api {
    /// None when it was never connected, or not any more.
    pub fn open(store: &Store) -> Result<Option<Api>> {
        let me = store.state("pagerduty_me")?.and_then(|m| serde_json::from_str(&m).ok());
        let home = store.state("pagerduty_home")?;
        let (Some(me), Some(home)) = (me, home) else { return Ok(None) };
        Ok(secret::get(KEY)?.map(|key| Api { key, home, me }))
    }

    fn call(&self, method: &str, path: &str, body: Option<Value>) -> Result<Value> {
        let key = format!("Token token={}", self.key);
        let mut headers = vec![("Authorization", key.as_str()), ("Accept", "application/json"), ("Content-Type", "application/json")];
        if !self.me.email.is_empty() {
            headers.push(("From", &self.me.email));
        }
        let r = web::send(method, &format!("{}{path}", self.home), &headers, body.map(|b| b.to_string()).as_deref())?;
        let answer: Value = serde_json::from_str(&r.body).unwrap_or_default();
        match r.status {
            200..=299 => Ok(answer),
            401 => Err(Refused.into()),
            429 => bail!("PagerDuty asks to slow down; try again in a minute"),
            status => {
                let e = &answer["error"];
                let more: Vec<&str> = e["errors"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
                bail!("PagerDuty: {} {} ({status})", e["message"].as_str().unwrap_or("error"), more.join(", "))
            }
        }
    }

    /// All pages of a list.
    fn list(&self, path: &str, name: &str) -> Result<Vec<Value>> {
        let mut all = vec![];
        // PagerDuty serves no more than 10,000 records of a list.
        for page in 0..100 {
            let sign = if path.contains('?') { '&' } else { '?' };
            let mut r = self.call("GET", &format!("{path}{sign}limit=100&offset={}", page * 100), None)?;
            match r[name].take() {
                Value::Array(some) => all.extend(some),
                _ => bail!("unexpected answer from PagerDuty"),
            }
            if r["more"] != true {
                break;
            }
        }
        Ok(all)
    }

    /// What is not resolved, and assigned to the user or in one of these services.
    pub fn incidents(&self, services: &[(String, String)]) -> Result<Vec<Incident>> {
        // Without date_range, only the last month would come back.
        let open = "/incidents?date_range=all&statuses%5B%5D=triggered&statuses%5B%5D=acknowledged";
        let own = self.list(&format!("{open}&user_ids%5B%5D={}", self.me.id), "incidents")?;
        let mut all: Vec<Incident> = own.iter().filter_map(|v| incident(v, true)).collect();
        // Some at a time, because an address has a limited length.
        for some in services.chunks(40) {
            let ids: String = some.iter().map(|s| format!("&service_ids%5B%5D={}", s.0)).collect();
            for v in self.list(&format!("{open}{ids}"), "incidents")? {
                all.extend(incident(&v, false).filter(|i| !all.iter().any(|a| a.id == i.id)));
            }
        }
        Ok(all)
    }

    fn names(&self, list: &str) -> Result<Vec<(String, String)>> {
        let text = |v: &Value| v.as_str().unwrap_or_default().to_string();
        let mut all: Vec<_> = self.list(&format!("/{list}"), list)?.iter().map(|u| (text(&u["id"]), text(&u["name"]))).collect();
        all.retain(|p| p.0 != self.me.id && place(&p.0).is_ok());
        all.sort_by_key(|p| p.1.to_lowercase());
        Ok(all)
    }

    fn change(&self, id: &str, mut fields: Value) -> Result<()> {
        fields["type"] = "incident_reference".into();
        self.call("PUT", &place(id)?, Some(json!({ "incident": fields }))).map(drop)
    }

    fn finish(&self, id: &str, a: &Answer) -> Result<()> {
        if a.choice == "reassign" {
            self.change(id, json!({ "assignments": [{ "assignee": { "id": a.pick, "type": "user_reference" } }] }))?;
            if !a.comment.is_empty() {
                // A second try would assign it again, which changes nothing.
                self.call("POST", &format!("{}/notes", place(id)?), Some(json!({ "note": { "content": a.comment } })))
                    .context("it was reassigned, but the comment was not saved")?;
            }
            return Ok(());
        }
        let mut fields = json!({ "status": "resolved" });
        if !a.comment.is_empty() {
            fields["resolution"] = a.comment.as_str().into();
        }
        let Err(e) = self.change(id, fields) else { return Ok(()) };
        // Someone else, or the monitoring itself, may have been first.
        if self.call("GET", &place(id)?, None).is_ok_and(|i| i["incident"]["status"] == "resolved") {
            return Ok(());
        }
        Err(e)
    }
}

fn place(id: &str) -> Result<String> {
    ensure!(!id.is_empty() && id.bytes().all(|b| b.is_ascii_alphanumeric()), "not an incident");
    Ok(format!("/incidents/{id}"))
}

fn incident(v: &Value, mine: bool) -> Option<Incident> {
    let text = |v: &Value| v.as_str().unwrap_or_default().to_string();
    Some(Incident {
        id: v["id"].as_str()?.into(),
        title: text(&v["title"]),
        url: text(&v["html_url"]),
        urgent: v["urgency"] == "high",
        mine,
        service: text(&v["service"]["id"]),
        service_name: text(&v["service"]["summary"]),
        changed: text(&v["last_status_change_at"]),
        at: v["created_at"].as_str().and_then(|t| t.parse::<jiff::Timestamp>().ok()).map_or(0, |t| t.as_second()),
    })
}

impl Incident {
    pub fn item(&self) -> Item {
        Item {
            node_id: format!("pd:{}", self.id),
            key: self.id.clone(),
            title: self.title.clone(),
            url: self.url.clone(),
            open: true,
            keep: true,
            updated_at: self.changed.clone(),
            link: Some(LINK),
            ..Item::default()
        }
    }

    pub fn event(&self) -> Event {
        let level = if self.urgent { "High urgency" } else { "Low urgency" };
        let (key, kind) = if self.mine { ("open", Kind::Incident) } else { ("follow", Kind::Alert) };
        Event { key: format!("pd:{}:{key}", self.id), kind, text: format!("{level}, {}", self.service_name), url: self.url.clone(), at: self.at, handled: false, said: Default::default() }
    }
}

/// Read the names of colleagues and services now and then, so that choosing one needs no wait.
pub fn learn_names(store: &Store, api: &Api, now: i64) -> Result<()> {
    for list in ["users", "services"] {
        if now - names(store, list)?.read_at > NAMES_AGE {
            store.set_state(&format!("pagerduty_{list}"), &serde_json::to_string(&Names { read_at: now, all: api.names(list)? })?)?;
        }
    }
    Ok(())
}

fn names(store: &Store, list: &str) -> Result<Names> {
    Ok(store.state(&format!("pagerduty_{list}"))?.and_then(|p| serde_json::from_str(&p).ok()).unwrap_or_default())
}

/// All services of the account, by name.
pub fn services(store: &Store) -> Result<Vec<(String, String)>> {
    Ok(names(store, "services")?.all)
}

/// Services of which the user wants to see every incident.
pub fn followed(store: &Store) -> Result<Vec<(String, String)>> {
    Ok(store.state("pagerduty_follow")?.and_then(|p| serde_json::from_str(&p).ok()).unwrap_or_default())
}

pub fn follow(store: &Store, id: &str, on: bool) -> Result<()> {
    let mut all = followed(store)?;
    all.retain(|s| s.0 != id);
    if on {
        all.extend(services(store)?.into_iter().find(|s| s.0 == id));
        all.sort_by_key(|s| s.1.to_lowercase());
    }
    store.set_state("pagerduty_follow", &serde_json::to_string(&all)?)?;
    tools::changed(store, Some(Tool::PagerDuty))
}

/// Done resolves an incident or hands it to someone else.
pub struct Incidents;

impl Provider for Incidents {
    fn owns(&self, link: &Link) -> bool {
        link.kind == LINK
    }

    fn form(&self, store: &Store, _: &Config, link: &Link) -> Result<Option<Form>> {
        // Gone from the user's list: there is nothing left to do in PagerDuty.
        if store.tool_is_off(Tool::PagerDuty)? || !store.open_items("pd:")?.contains(&format!("pd:{}", link.reference)) {
            return Ok(None);
        }
        let mut choices = vec![Choice { id: "resolve".into(), label: "Resolve".into(), note: String::new(), comment: Comment::Optional, pick: None }];
        let people = names(store, "users")?.all;
        if !people.is_empty() {
            choices.push(Choice { id: "reassign".into(), label: "Reassign".into(), note: String::new(), comment: Comment::Optional, pick: Some(("Person", people)) });
        }
        // The safe choice comes first when the incident is someone else's.
        let mine = store.state("pagerduty_mine")?.unwrap_or_default().split(',').any(|id| id == link.reference);
        choices.insert(if mine { choices.len() } else { 0 }, Choice { id: "hide".into(), label: "Only hide it here".into(), note: String::new(), comment: Comment::None, pick: None });
        Ok(Some(Form { step: Step::Done, title: "Finish this incident in PagerDuty".into(), choices }))
    }

    fn finish(&self, store: &Store, _: &Config, link: &Link, answer: &Answer) -> Result<()> {
        if answer.choice == "hide" {
            return Ok(());
        }
        Api::open(store)?.context("PagerDuty is not connected; see Settings > Tools")?.finish(&link.reference, answer)
    }
}

/// What is missing on this computer, if anything.
pub fn missing() -> Option<String> {
    if !web::ready() {
        return Some("PagerDuty needs the program “curl”, which was not found on this computer.".into());
    }
    secret::ready().err().map(|e| format!("The key cannot be kept safely: {e:#}"))
}

/// Try the key, and keep it when it works.
pub fn connect(store: &Store, key: &str) -> Result<()> {
    let key = key.trim();
    ensure!(!key.is_empty() && key.bytes().all(|b| b.is_ascii_graphic()), "this is not an API key");
    if let Some(m) = missing() {
        bail!(m);
    }
    for home in REGIONS {
        let mut api = Api { key: key.into(), home: home.into(), me: Me { id: String::new(), email: String::new() } };
        let answer = match api.call("GET", "/users/me", None) {
            Err(e) if e.is::<Refused>() => continue,
            // Keys of a whole account belong to nobody.
            Err(e) if format!("{e:#}").contains("(400)") => bail!("this key belongs to the whole account; make one under My Profile > User Settings"),
            other => other?,
        };
        api.me = serde_json::from_value(answer["user"].clone()).context("unexpected answer from PagerDuty")?;
        secret::set(KEY, key)?;
        store.set_state("pagerduty_home", home)?;
        for list in ["users", "services"] {
            store.set_state(&format!("pagerduty_{list}"), "")?;
        }
        return store.set_state("pagerduty_me", &serde_json::to_string(&api.me)?);
    }
    Err(Refused.into())
}

pub fn disconnect(store: &Store) -> Result<()> {
    secret::remove(KEY)?;
    for name in ["pagerduty_me", "pagerduty_home", "pagerduty_users", "pagerduty_services", "pagerduty_follow", "pagerduty_mine"] {
        store.set_state(name, "")?;
    }
    Ok(())
}

/// Someone who never connected does not use it, so nothing is asked of them.
pub fn check() -> (Access, String) {
    let state = || -> Result<Access> {
        let store = Store::open_default()?;
        if store.state("pagerduty_me")?.is_none_or(|t| t.is_empty()) {
            return Ok(Access::Missing);
        }
        let Some(api) = Api::open(&store)? else { return Ok(Access::SignedOut) };
        match api.call("GET", "/users/me", None) {
            Err(e) if e.is::<Refused>() => Ok(Access::SignedOut),
            other => other.map(|_| Access::Ok),
        }
    };
    state().map_or_else(|e| (Access::Unknown, format!("{e:#}")), |a| (a, String::new()))
}

/// Name and line for the incidents of one service.
pub fn group(name: &str) -> (String, String) {
    (ai::clean(name, 60), "Incidents of this service.".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::web::tests::serve_one;
    use std::net::TcpListener;

    fn api(answers: Vec<(u16, &'static str)>) -> (Api, std::thread::JoinHandle<Vec<String>>) {
        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        let home = format!("http://127.0.0.1:{}", server.local_addr().unwrap().port());
        let work = std::thread::spawn(move || answers.into_iter().map(|(status, body)| serve_one(&server, status, "", body)).collect());
        (Api { key: "K".into(), home, me: Me { id: "U1".into(), email: "me@example.com".into() } }, work)
    }

    fn answer(choice: &str, pick: &str, comment: &str) -> Answer {
        Answer { choice: choice.into(), pick: pick.into(), comment: comment.into() }
    }

    #[test]
    fn reads_all_pages() {
        let (api, work) = api(vec![
            (200, r#"{"more":true,"incidents":[{"id":"P1","title":"Disk full","html_url":"https://x/P1","urgency":"high","service":{"id":"S1","summary":"Shop"},"created_at":"2026-01-02T03:04:05Z"}]}"#),
            (200, r#"{"more":false,"incidents":[{"id":"P2"}]}"#),
        ]);
        let got = api.incidents(&[]).unwrap();
        assert_eq!(got.iter().map(|i| i.id.as_str()).collect::<Vec<_>>(), ["P1", "P2"]);
        assert_eq!(got[0].event().text, "High urgency, Shop");
        assert!(got[0].at > 1_700_000_000);
        let asked = work.join().unwrap();
        assert!(asked[0].starts_with("GET /incidents?date_range=all&") && asked[0].contains("user_ids%5B%5D=U1") && asked[0].contains("Authorization: Token token=K"));
        assert!(asked[1].contains("offset=100"));
    }

    #[test]
    fn followed_services_add_what_is_not_mine() {
        let (api, work) = api(vec![
            (200, r#"{"incidents":[{"id":"P1"}]}"#),
            (200, r#"{"incidents":[{"id":"P1"},{"id":"P2"}]}"#),
        ]);
        let got = api.incidents(&[("S1".into(), "Shop".into()), ("S2".into(), "Mail".into())]).unwrap();
        assert_eq!(got.iter().map(|i| (i.id.as_str(), i.mine, i.event().kind)).collect::<Vec<_>>(), [("P1", true, Kind::Incident), ("P2", false, Kind::Alert)]);
        let asked = work.join().unwrap();
        assert!(asked[1].contains("&service_ids%5B%5D=S1&service_ids%5B%5D=S2") && !asked[1].contains("user_ids"));
    }

    #[test]
    fn hiding_changes_nothing_in_pagerduty() {
        let mut store = Store::in_memory().unwrap();
        let link = |id: &str| Link { kind: LINK.into(), reference: id.into(), url: String::new() };
        let config = Config::default();
        for id in ["P1", "P2"] {
            let i = incident(&json!({ "id": id, "title": "x" }), true).unwrap();
            store.apply(&i.item(), false, &[i.event()], &[], false, 5).unwrap();
        }
        store.set_state("pagerduty_mine", "P1").unwrap();
        let first = |id| Incidents.form(&store, &config, &link(id)).unwrap().unwrap().choices[0].id.clone();
        assert_eq!((first("P1"), first("P2")), ("resolve".to_string(), "hide".to_string()));
        // Not connected, so anything that needs PagerDuty would fail.
        assert!(Incidents.finish(&store, &config, &link("P2"), &answer("hide", "", "")).is_ok());
        assert!(Incidents.finish(&store, &config, &link("P2"), &answer("resolve", "", "")).is_err());
    }

    #[test]
    fn resolves_and_reassigns() {
        let (a, work) = api(vec![(200, "{}"), (200, "{}"), (201, "{}")]);
        a.finish("P1", &answer("resolve", "", "cleaned \"up\"\nnow")).unwrap();
        a.finish("P1", &answer("reassign", "U2", "yours")).unwrap();
        let asked = work.join().unwrap();
        let body = |i: usize| serde_json::from_str::<Value>(asked[i].split_once("\r\n\r\n").unwrap().1).unwrap();
        assert!(asked[0].starts_with("PUT /incidents/P1 ") && asked[0].contains("From: me@example.com"));
        assert_eq!(body(0), json!({"incident": {"type": "incident_reference", "status": "resolved", "resolution": "cleaned \"up\"\nnow"}}));
        assert_eq!(body(1)["incident"]["assignments"][0]["assignee"], json!({"id": "U2", "type": "user_reference"}));
        assert!(asked[2].starts_with("POST /incidents/P1/notes "));
        assert_eq!(body(2), json!({"note": {"content": "yours"}}));
        assert!(a.finish("../users", &answer("resolve", "", "")).is_err());
    }

    #[test]
    fn an_incident_that_is_resolved_already_is_fine() {
        let error = r#"{"error":{"message":"Invalid Input Provided","errors":["Incident Already Resolved"]}}"#;
        let (a, _) = api(vec![(400, error), (200, r#"{"incident":{"status":"resolved"}}"#), (400, error), (200, r#"{"incident":{"status":"triggered"}}"#), (401, "")]);
        a.finish("P1", &answer("resolve", "", "")).unwrap();
        let e = a.finish("P1", &answer("resolve", "", "")).unwrap_err();
        assert!(format!("{e:#}").contains("Incident Already Resolved"));
        assert!(a.call("GET", "/users/me", None).unwrap_err().is::<Refused>());
    }
}
