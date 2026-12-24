//! Reads Jira and Confluence through Atlassian's command-line tool. It only changes the user's
//! own notifications, and the status of a ticket when the user asks for that.

use crate::boards::{Move, Sprint, Status, Workflow};
use crate::derive::{excerpt, whole};
use crate::github::Item;
use crate::model::{Event, Kind, Reply, Said};
use crate::store::Store;
use crate::{tools, web};
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::time::Duration;

const TIME_LIMIT: Duration = Duration::from_secs(60);
/// How far back to look for mentions, in days.
const DAYS: i64 = crate::derive::MENTION_DAYS;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Ticket {
    pub key: String,
    pub url: String,
    pub summary: String,
    pub status: String,
    pub project: String,
    pub project_name: String,
    pub assignee: String,
    pub assignee_name: String,
    /// Holds other tickets, so it is not work by itself.
    pub is_epic: bool,
    pub updated: String,
}

/// What someone wrote under a ticket.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Remark {
    pub mine: bool,
    pub at: i64,
    pub text: String,
}

pub struct Atlassian;

impl Atlassian {
    /// One check takes dozens of calls, so a single lost connection should not spoil it.
    fn call(&self, args: &[&str]) -> Result<Value> {
        match self.call_once(args) {
            Err(e) if lost_connection(&format!("{e:#}")) && !args.contains(&"transition") => {
                std::thread::sleep(Duration::from_secs(2));
                self.call_once(args)
            }
            other => other,
        }
    }

    fn call_once(&self, args: &[&str]) -> Result<Value> {
        let mut cmd = tools::command(tools::Tool::Twg.name());
        cmd.args(args).args(["--output", "json"]).env("DO_NOT_TRACK", "1").env("NO_COLOR", "1");
        let out = tools::run(cmd, None, TIME_LIMIT)?;
        let mut v: Value = serde_json::from_slice(&out.stdout).unwrap_or_default();
        if out.status.success() && !v["data"].is_null() {
            return Ok(v["data"].take());
        }
        let said = v["error"]["message"].as_str().map(String::from);
        let err = String::from_utf8_lossy(&out.stderr);
        bail!("twg: {}", said.unwrap_or_else(|| err.lines().next().unwrap_or("no answer").trim().to_string()))
    }

    /// Account id of the signed-in user.
    pub fn me(&self) -> Result<String> {
        let id = text(&self.call(&["whoami"])?["accountId"]);
        if id.is_empty() {
            bail!("Atlassian did not say who is signed in");
        }
        Ok(id)
    }

    pub fn tickets(&self, jql: &str) -> Result<Vec<Ticket>> {
        let fields = "summary,status,issuetype,project,assignee,updated";
        let data = self.call(&["jira", "workitem", "query", "--jql", jql, "--limit", "100", "--fields", fields])?;
        Ok(items(&data["issues"]).filter_map(ticket).collect())
    }

    /// Statuses and moves of a project. A move is only visible on a ticket, so one is needed
    /// for each status.
    pub fn workflow(&self, project: &str, examples: &[&str]) -> Result<Workflow> {
        let data = self.call(&["jira", "space", "status", "query", "--id-or-key", project])?;
        let statuses = items(&data["statuses"])
            .map(|s| Status { id: text(&s["id"]), name: text(&s["name"]), group: text(&s["statusCategory"]["key"]) })
            .collect();
        let mut moves: Vec<Move> = vec![];
        for key in examples {
            let data = self.call(&["jira", "workitem", "transitions", "query", "--id", key])?;
            for t in items(&data["transitions"]) {
                let m = Move { name: text(&t["name"]), to: text(&t["toName"]) };
                if !moves.contains(&m) {
                    moves.push(m);
                }
            }
        }
        moves.sort_by(|a, b| (&a.name, &a.to).cmp(&(&b.name, &b.to)));
        Ok(Workflow { statuses, moves })
    }

    /// Give a ticket another status. The ways out of a status differ, so they are read first.
    pub fn move_ticket(&self, key: &str, to: &str) -> Result<()> {
        let data = self.call(&["jira", "workitem", "transitions", "query", "--id", key])?;
        let id = items(&data["transitions"]).find(|t| t["toName"] == to).map(|t| text(&t["id"]));
        let id = id.with_context(|| format!("Jira does not allow moving {key} to {to} from the status it has now"))?;
        let moved = self.call(&["jira", "workitem", "transition", "--id", key, "--transition-id", &id]);
        // The answer can be empty, so the ticket itself has the last word.
        let now = self.tickets(&format!("key = {key}"))?.into_iter().next().map(|t| t.status).unwrap_or_default();
        if now != to {
            moved?;
            bail!("{key} is still {now} in Jira");
        }
        Ok(())
    }

    /// Active sprints on the boards of a project. Teams have their own dates, and some have
    /// no sprints.
    pub fn sprints(&self, project: &str) -> Result<Vec<Sprint>> {
        let data = self.call(&["jira", "board", "query", "--project", project])?;
        let mut out: Vec<Sprint> = vec![];
        for b in items(&data["boards"]) {
            // Someone's own board over several projects says nothing about this team.
            if b["location"]["projectKey"] != project || b["type"] == "kanban" {
                continue;
            }
            let (id, board) = (b["id"].to_string(), b["id"].as_i64().unwrap_or_default());
            // A board without sprints answers with an error.
            let Ok(data) = self.call(&["jira", "board", "sprints", "query", "--board-id", &id, "--state", "active"]) else {
                continue;
            };
            for s in items(&data["sprints"]) {
                let id = s["id"].as_i64().unwrap_or_default();
                if !out.iter().any(|o| o.id == id) {
                    out.push(Sprint { id, board, name: text(&s["name"]), start: seconds(&s["startDate"]), end: seconds(&s["endDate"]) });
                }
            }
        }
        Ok(out)
    }

    /// Mentions of the user in the comments of a ticket.
    pub fn mentions(&self, t: &Ticket, me: &str, now: i64) -> Result<Vec<Event>> {
        Ok(mentions_in(&self.comments(&t.key, 50)?, t, me, now))
    }

    fn comments(&self, key: &str, most: usize) -> Result<Vec<Value>> {
        let most = most.to_string();
        let data = self.call(&["jira", "workitem", "comment", "query", "--issue-id", key, "--first", &most, "--order-by=-created"])?;
        let list = data.as_array().or_else(|| data.as_object()?.values().find_map(Value::as_array));
        Ok(list.cloned().unwrap_or_default())
    }

    /// The last comments on a ticket, the latest first.
    pub fn remarks(&self, key: &str, me: &str, most: usize) -> Result<Vec<Remark>> {
        let remark = |c: &Value| {
            let mut said = String::new();
            plain(&c["body"], &mut said);
            Remark { mine: text(&c["author"]["accountId"]) == me, at: seconds(&c["created"]), text: crate::ai::clean(&said, 300) }
        };
        Ok(self.comments(key, most)?.iter().map(remark).filter(|r| !r.text.is_empty()).collect())
    }

    /// Pages and comments in Confluence that mention the user, written by others.
    pub fn confluence(&self, now: i64) -> Result<Vec<(Item, Event)>> {
        let cql = format!(
            "mention = currentUser() AND creator != currentUser() AND type in (page, blogpost, comment) \
             AND lastmodified >= now(\"-{DAYS}d\") ORDER BY lastmodified DESC"
        );
        let data = self.call(&["confluence", "search", "query", "--cql", &cql, "--limit", "50", "--excerpt"])?;
        Ok(items(&data["results"]).filter_map(|r| confluence_mention(r, now)).collect())
    }
}

/// The tool cannot change notifications, so this goes to the service behind it.
const GRAPHQL: &str = "https://api.atlassian.com/graphql";
const TOKEN: &str = "TWG_OAUTH_ACCESS_TOKEN";
/// Pages of 50 notifications to look through.
const PAGES: usize = 10;

/// One notification in Atlassian's own inbox.
#[derive(Debug, Clone, PartialEq)]
pub struct Notice {
    pub id: String,
    pub at: i64,
    pub unread: bool,
    pub url: String,
}

/// The user's notifications on one site.
pub struct Account {
    token: String,
    /// Without it, the inbox looks empty.
    route: String,
}

impl Atlassian {
    pub fn account(&self, store: &Store, site: &str) -> Result<Account> {
        let token = token()?;
        let name = format!("atlassian_cloud:{site}");
        let cloud = match store.state(&name)? {
            Some(c) => c,
            None => {
                let query = "query NotifierSite($site: [String!]!) { tenantContexts(hostNames: $site) { cloudId } }";
                let data = graphql(&token, query, json!({ "site": [site] })).map_err(Refused::error)?;
                let id = data["tenantContexts"][0]["cloudId"].as_str().context("Atlassian does not know this site")?.to_string();
                store.set_state(&name, &id)?;
                id
            }
        };
        Ok(Account { token, route: format!("ari:cloud:platform::site/{cloud}") })
    }
}

impl Account {
    /// The notifications under "Direct", newest first.
    pub fn notices(&self) -> Result<Vec<Notice>> {
        let query = "query NotifierInbox($site: String, $after: String) { notifications {
            notificationFeed(first: 50, after: $after, flat: true, collabContextRoutingAri: $site, filter: { categoryFilter: direct }) {
              pageInfo { hasNextPage endCursor }
              nodes { headNotification { notificationId timestamp readState content { entity { url } } } } } } }";
        let (mut out, mut after) = (vec![], Value::Null);
        for _ in 0..PAGES {
            let data = graphql(&self.token, query, json!({ "site": self.route, "after": after })).map_err(Refused::error)?;
            let feed = &data["notifications"]["notificationFeed"];
            if !feed["nodes"].is_array() {
                bail!("Atlassian did not list the notifications");
            }
            out.extend(items(&feed["nodes"]).filter_map(notice));
            after = feed["pageInfo"]["endCursor"].clone();
            if feed["pageInfo"]["hasNextPage"] != true || after.is_null() {
                break;
            }
        }
        Ok(out)
    }

    /// Dismiss these notifications, or mark them as read.
    pub fn settle(&self, ids: &[String], dismiss: bool) -> Result<()> {
        for part in ids.chunks(50) {
            let change = |what: &str| {
                let query = format!(
                    "mutation NotifierDone($ids: [String!]!, $site: String) {{ notifications {{ {what}(ids: $ids, collabContextRoutingAri: $site) }} }}"
                );
                graphql(&self.token, &query, json!({ "ids": part, "site": self.route }))
            };
            let read = || change("markNotificationsByIdsAsRead").map_err(Refused::error);
            if !dismiss {
                read()?;
                continue;
            }
            match change("archiveNotifications") {
                Ok(_) => {}
                // Atlassian's own pages use this, but it is not documented and may go away.
                Err(Refused::Unknown(e)) => {
                    eprintln!("notifications can no longer be dismissed, marking as read instead: {e}");
                    read()?;
                }
                Err(e) => return Err(e.error()),
            }
        }
        Ok(())
    }
}

/// The sign-in of the tool, which renews it first when needed. It is not stored.
fn token() -> Result<String> {
    let mut cmd = tools::command(tools::Tool::Twg.name());
    cmd.args(["env", "--exec", "--"]).env("DO_NOT_TRACK", "1").env("NO_COLOR", "1");
    if cfg!(windows) {
        cmd.args(["cmd", "/d", "/c", "set", TOKEN]);
    } else {
        cmd.args(["printenv", TOKEN]);
    }
    let out = tools::run(cmd, None, TIME_LIMIT)?;
    // Never part of the message: what was printed may be secret.
    token_in(&String::from_utf8_lossy(&out.stdout)).filter(|_| out.status.success()).context("twg did not share its sign-in")
}

fn token_in(printed: &str) -> Option<String> {
    let line = printed.lines().rev().map(str::trim).find(|l| !l.is_empty())?;
    let token = line.strip_prefix(TOKEN).and_then(|l| l.strip_prefix('=')).unwrap_or(line);
    let plain = token.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.~+/=".contains(&b));
    (plain && !token.is_empty()).then(|| token.to_string())
}

#[derive(Debug)]
enum Refused {
    /// The service does not have what was asked for. Nothing was changed.
    Unknown(String),
    Other(anyhow::Error),
}

impl Refused {
    fn error(self) -> anyhow::Error {
        match self {
            Refused::Unknown(e) => anyhow::anyhow!("Atlassian: {e}"),
            Refused::Other(e) => e,
        }
    }
}

fn graphql(token: &str, query: &str, vars: Value) -> Result<Value, Refused> {
    let bearer = format!("Bearer {token}");
    let headers =
        [("Authorization", bearer.as_str()), ("Content-Type", "application/json"), ("Accept", "application/json"), ("X-ExperimentalApi", "opt-in")];
    let body = json!({ "query": query, "variables": vars }).to_string();
    let reply = web::send("POST", GRAPHQL, &headers, Some(&body)).map_err(Refused::Other)?;
    answer(reply.status, &reply.body)
}

fn answer(status: u16, body: &str) -> Result<Value, Refused> {
    let mut v: Value = serde_json::from_str(body).unwrap_or_default();
    if let Some(e) = items(&v["errors"]).next() {
        let said = text(&e["message"]);
        return Err(match e["extensions"]["classification"].as_str() {
            Some("ValidationError") => Refused::Unknown(said),
            _ => Refused::Other(anyhow::anyhow!("Atlassian: {said}")),
        });
    }
    if status != 200 || !v["data"].is_object() {
        return Err(Refused::Other(anyhow::anyhow!("Atlassian answered with status {status}")));
    }
    Ok(v["data"].take())
}

fn notice(n: &Value) -> Option<Notice> {
    let n = &n["headNotification"];
    Some(Notice {
        id: n["notificationId"].as_str()?.to_string(),
        // Without a time, it cannot be said to be old enough.
        at: Some(seconds(&n["timestamp"])).filter(|t| *t > 0)?,
        unread: n["readState"] != "read",
        url: text(&n["content"]["entity"]["url"]),
    })
}

pub fn text(v: &Value) -> String {
    v.as_str().unwrap_or_default().to_string()
}

fn items(v: &Value) -> impl Iterator<Item = &Value> {
    v.as_array().into_iter().flatten()
}

/// Jira writes `+0100` where the standard wants `+01:00`.
fn seconds(v: &Value) -> i64 {
    let s = v.as_str().unwrap_or_default();
    let fixed = match s.len().checked_sub(5).and_then(|i| s.split_at_checked(i)) {
        Some((day, zone)) if zone.starts_with(['+', '-']) && zone[1..].bytes().all(|b| b.is_ascii_digit()) && day.contains('T') => {
            format!("{day}{}:{}", &zone[..3], &zone[3..])
        }
        _ => s.to_string(),
    };
    fixed.parse::<jiff::Timestamp>().map_or(0, |t| t.as_second())
}

fn ticket(i: &Value) -> Option<Ticket> {
    let kind = if i["issuetype"].is_object() { &i["issuetype"] } else { &i["issueType"] };
    Some(Ticket {
        key: i["key"].as_str()?.to_string(),
        url: text(&i["url"]),
        summary: text(&i["summary"]),
        status: text(&i["status"]["name"]),
        project: text(&i["project"]["key"]),
        project_name: text(&i["project"]["name"]),
        assignee: text(&i["assignee"]["accountId"]),
        assignee_name: text(&i["assignee"]["displayName"]),
        is_epic: kind["hierarchyLevel"].as_i64().unwrap_or(0) > 0,
        updated: text(&i["updated"]),
    })
}

fn mentions_in(comments: &[Value], t: &Ticket, me: &str, now: i64) -> Vec<Event> {
    let by = |c: &Value| text(&c["author"]["accountId"]);
    let in_full = |c: &Value, most| {
        let mut said = String::new();
        plain(&c["body"], &mut said);
        whole(&said, most)
    };
    let who = |c: &Value| text(&c["author"]["displayName"]);
    let my_last = comments.iter().filter(|c| by(c) == me).map(|c| seconds(&c["created"])).max().unwrap_or(0);
    comments
        .iter()
        .filter(|c| by(c) != me && names(&c["body"], me))
        .filter_map(|c| {
            let at = seconds(&c["created"]);
            (at >= now - DAYS * 86400).then(|| {
                let id = text(&c["id"]);
                let said = in_full(c, 2000);
                let replies = comments.iter().map(|r| Reply { who: who(r), at: seconds(&r["created"]), text: in_full(r, 1000) });
                Event {
                    key: format!("mention:jira:{id}"),
                    kind: Kind::Mention,
                    text: format!("{}: “{}”", who(c), excerpt(&said.split_whitespace().collect::<Vec<_>>().join(" "))),
                    url: format!("{}?focusedCommentId={id}", t.url),
                    at,
                    handled: my_last > at,
                    said: Said { lead: who(c), text: said, you: called(&c["body"], me).unwrap_or_default(), ..Said::default() }.since(at, replies),
                }
            })
        })
        .collect()
}

/// Did the call never get an answer, as opposed to a refusal?
fn lost_connection(error: &str) -> bool {
    ["Connection failed", "ETIMEDOUT", "ECONNRESET", "ENOTFOUND", "EAI_AGAIN"].iter().any(|s| error.contains(s))
}

/// Is this account mentioned anywhere in the document?
fn names(doc: &Value, me: &str) -> bool {
    doc["type"] == "mention" && doc["attrs"]["id"] == me || items(&doc["content"]).any(|n| names(n, me))
}

/// The name that a comment uses for this account.
fn called(doc: &Value, me: &str) -> Option<String> {
    if doc["type"] == "mention" && doc["attrs"]["id"] == me {
        return Some(text(&doc["attrs"]["text"]));
    }
    items(&doc["content"]).find_map(|n| called(n, me))
}

fn plain(doc: &Value, out: &mut String) {
    match doc["type"].as_str() {
        Some("text") => *out += doc["text"].as_str().unwrap_or_default(),
        Some("mention" | "emoji") => *out += doc["attrs"]["text"].as_str().unwrap_or_default(),
        Some("hardBreak") => out.push('\n'),
        Some("inlineCard") => *out += doc["attrs"]["url"].as_str().unwrap_or_default(),
        Some("listItem") => *out += "- ",
        // Someone else's words.
        Some("blockquote") => return,
        _ => {}
    }
    items(&doc["content"]).for_each(|n| plain(n, out));
    if matches!(doc["type"].as_str(), Some("paragraph" | "heading" | "codeBlock")) {
        out.push('\n');
    }
}

fn confluence_mention(r: &Value, now: i64) -> Option<(Item, Event)> {
    let id = r["content"]["id"].as_str()?;
    let at = seconds(&r["lastModified"]);
    let path = r["url"].as_str()?;
    let site = r["content"]["_links"]["self"].as_str()?.split("/rest/").next()?;
    let url = format!("{site}{path}");
    let title = text(&r["title"]);
    let title = title.strip_prefix("Re: ").unwrap_or(&title).to_string();
    let comment = r["content"]["type"] == "comment";
    let all = text(&r["excerpt"]).split_whitespace().collect::<Vec<_>>().join(" ");
    let said = excerpt(&all);
    let place = if comment { "a comment on" } else { "the page" };
    let item = Item {
        node_id: format!("confluence:{id}"),
        key: format!("{title} ({id})"),
        title: title.clone(),
        url: url.clone(),
        open: true,
        updated_at: text(&r["lastModified"]),
        link: Some("page"),
        ..Item::default()
    };
    let event = Event {
        key: format!("mention:confluence:{id}"),
        kind: Kind::Mention,
        text: format!("Mentioned in {place} “{title}”: “{said}”"),
        url,
        at: if at > 0 { at } else { now },
        handled: false,
        said: Said { lead: format!("Mentioned in {place} “{title}”"), text: whole(&all, 2000), ..Said::default() },
    };
    Some((item, event))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_sign_in_on_every_system() {
        assert_eq!(token_in("abc.d-e_f\n").as_deref(), Some("abc.d-e_f"));
        assert_eq!(token_in("TWG_OAUTH_ACCESS_TOKEN=abc=\r\n").as_deref(), Some("abc="));
        assert_eq!(token_in("Environment variable not defined"), None);
        assert_eq!(token_in("\n"), None);
    }

    #[test]
    fn tries_again_only_without_an_answer() {
        assert!(lost_connection("twg: Connection failed: ETIMEDOUT: Unable to connect."));
        for refused in ["twg: Authentication required", "twg: HTTP 403", "twg did not answer within 60 s"] {
            assert!(!lost_connection(refused), "{refused}");
        }
    }

    #[test]
    fn tells_a_missing_call_from_a_failed_one() {
        let gone = r#"{"errors":[{"message":"undefined","extensions":{"classification":"ValidationError"}}]}"#;
        assert!(matches!(answer(200, gone), Err(Refused::Unknown(_))));
        assert!(matches!(answer(400, gone), Err(Refused::Unknown(_))));
        let failed = r#"{"errors":[{"message":"oops","extensions":{"classification":"DataFetchingException"}}],"data":{"notifications":null}}"#;
        assert!(matches!(answer(200, failed), Err(Refused::Other(_))));
        assert!(matches!(answer(502, "<html>"), Err(Refused::Other(_))));
        assert_eq!(answer(200, r#"{"data":{"a":1}}"#).unwrap(), json!({ "a": 1 }));
    }

    #[test]
    fn reads_a_notification() {
        let n = |at: &str| {
            json!({ "headNotification": { "notificationId": "x=", "timestamp": at, "readState": "unread",
                    "content": { "entity": { "url": "https://x.net/browse/AB-1" } } } })
        };
        let got = notice(&n("2026-12-16T10:32:31.074Z")).unwrap();
        assert_eq!(got, Notice { id: "x=".into(), at: 1797417151, unread: true, url: "https://x.net/browse/AB-1".into() });
        assert_eq!(notice(&n("")), None);
    }

    #[test]
    fn reads_both_ways_to_write_a_time() {
        assert_eq!(seconds(&json!("2026-12-14T20:26:25.628+0100")), seconds(&json!("2026-12-14T19:26:25.628Z")));
        assert!(seconds(&json!("2026-12-14T20:26:25.628-0530")) > 0);
        assert_eq!(seconds(&json!("")), 0);
        assert_eq!(seconds(&json!("é+0100")), 0);
    }

    #[test]
    fn finds_only_real_mentions() {
        let now = seconds(&json!("2026-12-20T00:00:00Z"));
        let comment = |id: &str, by: &str, day: &str, body: Value| {
            json!({ "id": id, "author": { "accountId": by, "displayName": by }, "created": format!("2026-12-{day}T10:00:00.000+0100"),
                    "body": { "type": "doc", "content": [{ "type": "paragraph", "content": body }] } })
        };
        let at = |id: &str| json!([{ "type": "text", "text": "Hi " }, { "type": "mention", "attrs": { "id": id, "text": "@X" } }, { "type": "text", "text": " look" }]);
        let t = Ticket { url: "https://j/AB-1".into(), ..Ticket::default() };
        let all = [
            comment("1", "ann", "10", at("me")),
            comment("2", "me", "12", at("me")),
            comment("3", "ann", "13", at("me")),
            comment("4", "ann", "14", at("bob")),
            comment("5", "ann", "01", at("me")),
            comment("6", "ann", "15", json!([{ "type": "text", "text": "@me" }])),
        ];
        let out = mentions_in(&all, &t, "me", now);
        assert_eq!(out.iter().map(|e| (e.key.as_str(), e.handled)).collect::<Vec<_>>(), [("mention:jira:1", true), ("mention:jira:3", false)]);
        assert_eq!(out[1].text, "ann: “Hi @X look”");
        assert_eq!(out[1].url, "https://j/AB-1?focusedCommentId=3");
    }

    #[test]
    fn reads_a_confluence_result() {
        let r = json!({ "content": { "id": "7", "type": "comment", "_links": { "self": "https://x.net/wiki/rest/api/content/7" } },
            "title": "Re: Plan", "excerpt": "Bob\u{a0}please check", "url": "/spaces/A/pages/1", "lastModified": "2026-12-16T16:22:01.000Z" });
        let (item, event) = confluence_mention(&r, 0).unwrap();
        assert_eq!((item.title.as_str(), item.url.as_str()), ("Plan", "https://x.net/wiki/spaces/A/pages/1"));
        assert_eq!(event.text, "Mentioned in a comment on “Plan”: “Bob please check”");
    }
}
