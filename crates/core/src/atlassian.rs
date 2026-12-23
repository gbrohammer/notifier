//! Reads Jira and Confluence through Atlassian's command-line tool. Only reads.

use crate::boards::{Move, Sprint, Status, Workflow};
use crate::derive::excerpt;
use crate::github::Item;
use crate::model::{Event, Kind};
use crate::tools;
use anyhow::{Result, bail};
use serde_json::Value;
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

pub struct Atlassian;

impl Atlassian {
    fn call(&self, args: &[&str]) -> Result<Value> {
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
            let id = b["id"].to_string();
            // A board without sprints answers with an error.
            let Ok(data) = self.call(&["jira", "board", "sprints", "query", "--board-id", &id, "--state", "active"]) else {
                continue;
            };
            for s in items(&data["sprints"]) {
                let id = s["id"].as_i64().unwrap_or_default();
                if !out.iter().any(|o| o.id == id) {
                    out.push(Sprint { id, name: text(&s["name"]), start: seconds(&s["startDate"]), end: seconds(&s["endDate"]) });
                }
            }
        }
        Ok(out)
    }

    /// Mentions of the user in the comments of a ticket.
    pub fn mentions(&self, t: &Ticket, me: &str, now: i64) -> Result<Vec<Event>> {
        let args = ["jira", "workitem", "comment", "query", "--issue-id", &t.key, "--first", "50", "--order-by=-created"];
        let data = self.call(&args)?;
        let list = data.as_array().or_else(|| data.as_object()?.values().find_map(Value::as_array));
        Ok(mentions_in(list.map_or(&[], Vec::as_slice), t, me, now))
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
    let my_last = comments.iter().filter(|c| by(c) == me).map(|c| seconds(&c["created"])).max().unwrap_or(0);
    comments
        .iter()
        .filter(|c| by(c) != me && names(&c["body"], me))
        .filter_map(|c| {
            let at = seconds(&c["created"]);
            (at >= now - DAYS * 86400).then(|| {
                let id = text(&c["id"]);
                let mut said = String::new();
                plain(&c["body"], &mut said);
                Event {
                    key: format!("mention:jira:{id}"),
                    kind: Kind::Mention,
                    text: format!("{}: “{}”", text(&c["author"]["displayName"]), excerpt(&said)),
                    url: format!("{}?focusedCommentId={id}", t.url),
                    at,
                    handled: my_last > at,
                }
            })
        })
        .collect()
}

/// Is this account mentioned anywhere in the document?
fn names(doc: &Value, me: &str) -> bool {
    doc["type"] == "mention" && doc["attrs"]["id"] == me || items(&doc["content"]).any(|n| names(n, me))
}

fn plain(doc: &Value, out: &mut String) {
    match doc["type"].as_str() {
        Some("text") => *out += doc["text"].as_str().unwrap_or_default(),
        Some("mention" | "emoji") => *out += doc["attrs"]["text"].as_str().unwrap_or_default(),
        Some("hardBreak") => out.push(' '),
        // Someone else's words.
        Some("blockquote") => return,
        _ => {}
    }
    items(&doc["content"]).for_each(|n| plain(n, out));
    if matches!(doc["type"].as_str(), Some("paragraph" | "heading")) {
        out.push(' ');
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
    let said = excerpt(&text(&r["excerpt"]).split_whitespace().collect::<Vec<_>>().join(" "));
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
    };
    Some((item, event))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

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
