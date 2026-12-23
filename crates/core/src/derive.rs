//! Turns a GitHub item into events. Pure logic, so it is easy to test.

use crate::config::Config;
use crate::github::{Comment, Item};
use crate::model::{Event, Kind};

/// Older mentions are not worth raising when an item is first seen.
pub const MENTION_DAYS: i64 = 14;

pub fn events(item: &Item, me: &str, config: &Config, now: i64) -> Vec<Event> {
    let same = |a: &str, b: &str| a.eq_ignore_ascii_case(b);
    let is_me = |l: &str| same(l, me);
    let is_bot = |c: &Comment| c.is_bot || config.extra_bots.iter().any(|b| same(b, &c.author));
    let pr = if item.is_pr { "PR" } else { "Issue" };
    let place = format!("{pr} #{}", item.number);
    let mine = item.is_pr && is_me(&item.author);
    let mut out: Vec<Event> = vec![];
    let mut add = |key: String, kind, text: String, url: &str, at, handled| {
        out.push(Event { key, kind, text, url: url.to_string(), at, handled })
    };

    if item.open {
        let small_group = config.review_max_people == 0 || item.asked.len() <= config.review_max_people;
        if (small_group && item.reviewers.iter().any(|r| is_me(r))) || (config.team_reviews && item.team_review && !mine) {
            let who = name(&item.author);
            add(format!("review:{}", item.node_id), Kind::ReviewRequested, format!("{who} is waiting for your review"), &item.url, item.created_at, false);
        }
        if item.assignees.iter().any(|a| is_me(a)) && !mine {
            add(format!("assigned:{}", item.node_id), Kind::Assigned, format!("{place} is assigned to you"), &item.url, item.created_at, false);
        }
        if mine {
            for (check, url) in &item.failing {
                let url = if url.is_empty() { &item.url } else { url };
                add(format!("build:{}:{check}", item.node_id), Kind::BuildFailed, format!("{check} failed"), url, now, false);
            }
        }
    }

    let my_last = item
        .comments
        .iter()
        .chain(item.reviews.iter().map(|r| &r.comment))
        .filter(|c| is_me(&c.author))
        .map(|c| c.at)
        .max()
        .unwrap_or(0);
    let recent = now - MENTION_DAYS * 86400;

    let description = Comment {
        id: item.node_id.clone(),
        url: item.url.clone(),
        body: item.body.clone(),
        author: item.author.clone(),
        is_bot: item.author_is_bot,
        at: item.created_at,
    };
    let review_bodies = item.reviews.iter().filter(|r| r.state != "PENDING").map(|r| (&r.comment, r.state.as_str()));
    let all = std::iter::once((&description, "DESCRIPTION"))
        .chain(item.comments.iter().map(|c| (c, "")))
        .chain(review_bodies);
    for (c, state) in all {
        if is_me(&c.author) || c.at == 0 {
            continue;
        }
        let who = name(&c.author);
        let bot = is_bot(c);
        if !bot && c.at >= recent && mentions(&c.body, me) {
            let said = excerpt(&c.body);
            add(format!("mention:{}", c.id), Kind::Mention, format!("{who}: “{said}”"), &c.url, c.at, my_last > c.at);
            continue;
        }
        if !mine || state == "DESCRIPTION" {
            continue;
        }
        match state {
            "APPROVED" => add(format!("event:{}", c.id), Kind::Approved, format!("{who} approved {place}"), &c.url, c.at, false),
            "CHANGES_REQUESTED" => add(format!("event:{}", c.id), Kind::ChangesRequested, format!("{who} asked for changes on {place}"), &c.url, c.at, my_last > c.at),
            _ if c.body.trim().is_empty() => {}
            _ if bot => add(format!("event:{}", c.id), Kind::BotComment, format!("{who} commented on {place}"), &c.url, c.at, false),
            _ => add(format!("event:{}", c.id), Kind::Comment, format!("{who}: “{}”", excerpt(&c.body)), &c.url, c.at, false),
        }
    }
    out
}

fn name(login: &str) -> &str {
    if login.is_empty() { "Someone" } else { login }
}

/// Is `@login` in the text, outside quotes and code?
pub fn mentions(body: &str, login: &str) -> bool {
    let want = format!("@{}", login.to_ascii_lowercase());
    let mut fenced = false;
    body.lines().any(|line| {
        let t = line.trim_start();
        if t.starts_with("```") {
            fenced = !fenced;
            return false;
        }
        if fenced || t.starts_with('>') {
            return false;
        }
        // Odd pieces between backticks are inline code.
        line.split('`').step_by(2).any(|part| {
            let low = part.to_ascii_lowercase();
            low.match_indices(&want).any(|(i, _)| {
                let word = |c: char| c.is_ascii_alphanumeric() || c == '-' || c == '_';
                let before = low[..i].chars().next_back();
                let after = low[i + want.len()..].chars().next();
                !before.is_some_and(|c| word(c) || c == '.' || c == '/')
                    && !after.is_some_and(|c| word(c) || c == '/')
            })
        })
    })
}

/// First words of a comment, on one line.
pub fn excerpt(body: &str) -> String {
    let line = body
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty() && !l.starts_with('>') && !l.starts_with("```") && !l.starts_with("<!--"))
        .unwrap_or("");
    // Control characters could disturb the terminal.
    let clean: String = line.chars().filter(|c| !c.is_control()).collect();
    if clean.chars().count() <= 100 {
        return clean;
    }
    let cut: String = clean.chars().take(99).collect();
    format!("{}…", cut.trim_end())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::github::Review;

    const NOW: i64 = 2_000_000_000;

    fn said(id: &str, author: &str, body: &str, at: i64) -> Comment {
        Comment { id: id.into(), author: author.into(), body: body.into(), at, ..Default::default() }
    }

    fn pr(author: &str) -> Item {
        Item { node_id: "N".into(), number: 1, is_pr: true, open: true, author: author.into(), created_at: NOW - 100, ..Default::default() }
    }

    fn kinds(item: &Item) -> Vec<(Kind, bool)> {
        events(item, "me", &Config::default(), NOW).into_iter().map(|e| (e.kind, e.handled)).collect()
    }

    #[test]
    fn finds_real_mentions_only() {
        for yes in ["@me hi", "hi @Me, look", "cc (@me)", "a\n@me."] {
            assert!(mentions(yes, "me"), "{yes}");
        }
        for no in ["@me-too", "@men", "a@me.com x@me", "> @me said", "`@me`", "```\n@me\n```", "@me/team", "me"] {
            assert!(!mentions(no, "me"), "{no}");
        }
    }

    #[test]
    fn replying_handles_a_mention() {
        let mut i = pr("ann");
        i.comments = vec![said("1", "ann", "@me ok?", NOW - 50)];
        assert_eq!(kinds(&i), [(Kind::Mention, false)]);
        i.comments.push(said("2", "me", "yes", NOW - 40));
        assert_eq!(kinds(&i), [(Kind::Mention, true)]);
        i.comments.push(said("3", "ann", "@me and this?", NOW - 30));
        assert_eq!(kinds(&i), [(Kind::Mention, true), (Kind::Mention, false)]);
    }

    #[test]
    fn old_mentions_are_skipped() {
        let mut i = pr("ann");
        i.comments = vec![said("1", "ann", "@me ok?", NOW - 30 * 86400)];
        assert!(kinds(&i).is_empty());
    }

    #[test]
    fn own_pr_collects_everything() {
        let mut i = pr("me");
        i.assignees = vec!["me".into()];
        i.failing = vec![("unit".into(), String::new())];
        let mut bot = said("1", "helper", "lint", NOW - 9);
        bot.is_bot = true;
        i.comments = vec![bot, said("2", "ann", "nice", NOW - 8)];
        i.reviews = vec![
            Review { state: "COMMENTED".into(), comment: said("3", "ann", "", NOW - 7) },
            Review { state: "CHANGES_REQUESTED".into(), comment: said("4", "ann", "", NOW - 6) },
        ];
        let got: Vec<Kind> = kinds(&i).into_iter().map(|k| k.0).collect();
        assert_eq!(got, [Kind::BuildFailed, Kind::BotComment, Kind::Comment, Kind::ChangesRequested]);
    }

    #[test]
    fn other_peoples_prs_stay_quiet() {
        let mut i = pr("ann");
        i.failing = vec![("unit".into(), String::new())];
        i.comments = vec![said("2", "bob", "nice", NOW - 8)];
        assert!(kinds(&i).is_empty());
        i.reviewers = vec!["ME".into()];
        assert_eq!(kinds(&i), [(Kind::ReviewRequested, false)]);
        i.open = false;
        assert!(kinds(&i).is_empty());
    }

    #[test]
    fn team_wide_requests_are_left_out() {
        let mut i = pr("ann");
        i.reviewers = vec!["me".into()];
        i.asked = vec!["bob".into(), "me".into()];
        assert_eq!(kinds(&i), [(Kind::ReviewRequested, false)]);
        i.asked.push("eve".into());
        assert!(kinds(&i).is_empty());
        let all = Config { review_max_people: 0, ..Default::default() };
        assert_eq!(events(&i, "me", &all, NOW).len(), 1);
        // A mention there still counts.
        i.comments = vec![said("1", "ann", "@me thoughts?", NOW - 5)];
        assert_eq!(kinds(&i), [(Kind::Mention, false)]);
    }

    #[test]
    fn excerpt_is_one_clean_line() {
        assert_eq!(excerpt("> quote\n\n hello\u{1b}[31m there"), "hello[31m there");
        assert_eq!(excerpt(&"é".repeat(300)).chars().count(), 100);
    }
}
