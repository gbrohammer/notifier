//! PagerDuty, with the personal API key that everyone can make in their own profile. The key
//! is kept in the password store of the system.

use crate::done::{Answer, Choice, Comment, Form, Provider};
use crate::config::Config;
use crate::github::Item;
use crate::model::{Event, Kind, Link};
use crate::store::Store;
use crate::tools::{Access, Tool};
use crate::{ai, secret, web};
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

const KEY: &str = "pagerduty";
/// A key works in the region of its account, so both are tried.
const REGIONS: [&str; 2] = ["https://api.pagerduty.com", "https://api.eu.pagerduty.com"];
pub const LINK: &str = "incident";
/// The list of colleagues is read again after this long.
const PEOPLE_AGE: i64 = 86400;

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
struct People {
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

    /// What is assigned to the user and not resolved.
    pub fn incidents(&self) -> Result<Vec<Incident>> {
        let id = &self.me.id;
        // Without date_range, only the last month would come back.
        let path = format!("/incidents?date_range=all&statuses%5B%5D=triggered&statuses%5B%5D=acknowledged&user_ids%5B%5D={id}");
        Ok(self.list(&path, "incidents")?.iter().filter_map(incident).collect())
    }

    fn people(&self) -> Result<Vec<(String, String)>> {
        let text = |v: &Value| v.as_str().unwrap_or_default().to_string();
        let mut all: Vec<_> = self.list("/users", "users")?.iter().map(|u| (text(&u["id"]), text(&u["name"]))).collect();
        all.retain(|p| p.0 != self.me.id && !p.0.is_empty());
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

fn incident(v: &Value) -> Option<Incident> {
    let text = |v: &Value| v.as_str().unwrap_or_default().to_string();
    Some(Incident {
        id: v["id"].as_str()?.into(),
        title: text(&v["title"]),
        url: text(&v["html_url"]),
        urgent: v["urgency"] == "high",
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
        Event { key: format!("pd:{}:open", self.id), kind: Kind::Incident, text: format!("{level}, {}", self.service_name), url: self.url.clone(), at: self.at, handled: false }
    }
}

/// Read the names of colleagues now and then, so that the question about Done needs no wait.
pub fn learn_people(store: &Store, api: &Api, now: i64) -> Result<()> {
    if now - people(store)?.read_at > PEOPLE_AGE {
        store.set_state("pagerduty_people", &serde_json::to_string(&People { read_at: now, all: api.people()? })?)?;
    }
    Ok(())
}

fn people(store: &Store) -> Result<People> {
    Ok(store.state("pagerduty_people")?.and_then(|p| serde_json::from_str(&p).ok()).unwrap_or_default())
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
        let mut choices = vec![Choice { id: "resolve", label: "Resolve", comment: Comment::Optional, pick: None }];
        let people = people(store)?.all;
        if !people.is_empty() {
            choices.push(Choice { id: "reassign", label: "Reassign", comment: Comment::Optional, pick: Some(("Person", people)) });
        }
        Ok(Some(Form { title: "Finish this incident in PagerDuty".into(), choices }))
    }

    fn finish(&self, store: &Store, _: &Config, link: &Link, answer: &Answer) -> Result<()> {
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
        store.set_state("pagerduty_people", "")?;
        return store.set_state("pagerduty_me", &serde_json::to_string(&api.me)?);
    }
    Err(Refused.into())
}

pub fn disconnect(store: &Store) -> Result<()> {
    secret::remove(KEY)?;
    for name in ["pagerduty_me", "pagerduty_home", "pagerduty_people"] {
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
        let got = api.incidents().unwrap();
        assert_eq!(got.iter().map(|i| i.id.as_str()).collect::<Vec<_>>(), ["P1", "P2"]);
        assert_eq!(got[0].event().text, "High urgency, Shop");
        assert!(got[0].at > 1_700_000_000);
        let asked = work.join().unwrap();
        assert!(asked[0].starts_with("GET /incidents?date_range=all&") && asked[0].contains("user_ids%5B%5D=U1") && asked[0].contains("Authorization: Token token=K"));
        assert!(asked[1].contains("offset=100"));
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
