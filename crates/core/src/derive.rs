//! Turns a GitHub item into events. Pure logic, so it is easy to test.

use crate::config::Config;
use crate::github::{Comment, Item};
use crate::model::{Event, Kind, Reply, Said};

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
        out.push(Event { key, kind, text, url: url.to_string(), at, handled, said: Said::default() })
    };

    if item.open {
        let small_group = config.review_max_people == 0 || item.asked.len() <= config.review_max_people;
        let asked_me = item.reviewers.iter().any(|r| is_me(r));
        let (who, key) = (name(&item.author), format!("review:{}", item.node_id));
        if asked_me && small_group {
            add(key, Kind::ReviewRequested, format!("{who} is waiting for your review"), &item.url, item.created_at, false);
        } else if asked_me {
            add(key, Kind::TeamReview, format!("{who} asked {} people for a review", item.asked.len()), &item.url, item.created_at, false);
        } else if config.team_reviews && item.team_review && !mine {
            add(key, Kind::TeamReview, format!("{who} asked your team for a review"), &item.url, item.created_at, false);
        }
        if item.assignees.iter().any(|a| is_me(a)) && !mine {
            add(format!("assigned:{}", item.node_id), Kind::Assigned, format!("{place} is assigned to you"), &item.url, item.created_at, false);
        }
        if mine {
            for (check, url) in &item.failing {
                let url = if url.is_empty() { &item.url } else { url };
                add(format!("build:{}:{check}", item.node_id), Kind::BuildFailed, format!("{check} failed"), url, now, false);
            }
            for (reason, text) in blockers(item) {
                add(format!("blocked:{}:{reason}", item.node_id), Kind::Blocked, text, &item.url, now, false);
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
    let written = || item.comments.iter().chain(item.reviews.iter().filter(|r| r.state != "PENDING").map(|r| &r.comment)).filter(|c| !is_bot(c));
    let mut in_full: Vec<(String, Said)> = vec![];
    for (c, state) in all {
        if is_me(&c.author) || c.at == 0 {
            continue;
        }
        let who = name(&c.author);
        let bot = is_bot(c);
        if !bot && c.at >= recent && mentions(&c.body, me) {
            let said = excerpt(&c.body);
            let replies = written().map(|r| Reply { who: name(&r.author).into(), at: r.at, text: whole(&r.body, 1000) });
            in_full.push((format!("mention:{}", c.id), Said { lead: who.into(), text: whole(&c.body, 2000), you: format!("@{me}"), ..Said::default() }.since(c.at, replies)));
            add(format!("mention:{}", c.id), Kind::Mention, format!("{who}: “{said}”"), &c.url, c.at, my_last > c.at);
            continue;
        }
        if !mine || state == "DESCRIPTION" {
            continue;
        }
        let lead = match state {
            "APPROVED" => format!("{who} approved {place}"),
            "CHANGES_REQUESTED" => format!("{who} asked for changes on {place}"),
            _ => who.into(),
        };
        if !c.body.trim().is_empty() {
            in_full.push((format!("event:{}", c.id), Said { lead, text: whole(&c.body, 2000), ..Said::default() }));
        }
        match state {
            "APPROVED" => add(format!("event:{}", c.id), Kind::Approved, format!("{who} approved {place}"), &c.url, c.at, false),
            "CHANGES_REQUESTED" => add(format!("event:{}", c.id), Kind::ChangesRequested, format!("{who} asked for changes on {place}"), &c.url, c.at, my_last > c.at),
            _ if c.body.trim().is_empty() => {}
            _ if bot => add(format!("event:{}", c.id), Kind::BotComment, format!("{who} commented on {place}"), &c.url, c.at, false),
            _ => add(format!("event:{}", c.id), Kind::Comment, format!("{who}: “{}”", excerpt(&c.body)), &c.url, c.at, false),
        }
    }
    for (key, said) in in_full {
        if let Some(e) = out.iter_mut().find(|e| e.key == key) {
            e.said = said;
        }
    }
    out
}

/// What keeps an open pull request from being merged, other than failing checks, requested
/// changes and a review that has yet to come, which are reported by themselves.
pub fn blockers(item: &Item) -> Vec<(&'static str, String)> {
    let base = &item.base;
    let mut out = vec![];
    match item.merge_state.as_str() {
        "DIRTY" => out.push(("conflict", format!("Has merge conflicts with {base}"))),
        "BEHIND" => out.push(("behind", format!("Must be updated with the latest {base} before it can merge"))),
        "BLOCKED" if !item.draft => {
            let has = |rule: &str| item.rules.iter().any(|r| r == rule);
            if has("update") {
                out.push(("locked", format!("Merge is blocked: a rule stops all changes to {base}")));
            }
            let explained = !item.failing.is_empty() || item.checks_running || matches!(item.decision.as_str(), "REVIEW_REQUIRED" | "CHANGES_REQUESTED");
            if out.is_empty() && !explained {
                out.push(match item.unresolved {
                    0 => ("other", format!("Merge is blocked by the rules of {base}")),
                    _ => ("comments", "Merge is blocked until the review comments are resolved".into()),
                });
            }
        }
        _ => {}
    }
    out
}

/// Where the user's own pull request stands, in one line.
pub fn standing(item: &Item) -> Option<String> {
    if !item.open || !item.is_pr {
        return None;
    }
    let comments = match item.unresolved {
        0 => String::new(),
        1 => ", 1 review comment is open".into(),
        n => format!(", {n} review comments are open"),
    };
    let first = if item.draft {
        "Draft".to_string()
    } else if let Some((_, text)) = blockers(item).into_iter().next() {
        text
    } else if !item.failing.is_empty() {
        "Checks failed".into()
    } else if item.checks_running {
        "Checks are running".into()
    } else if item.decision == "CHANGES_REQUESTED" {
        "Changes were requested".into()
    } else if item.decision == "REVIEW_REQUIRED" || (item.decision.is_empty() && !item.reviewers.is_empty()) {
        match item.reviewers.as_slice() {
            [] => "Waits for a review".into(),
            [one] => format!("Waits for a review by {one}"),
            many => format!("Waits for a review by {} people", many.len()),
        }
    } else if matches!(item.merge_state.as_str(), "CLEAN" | "HAS_HOOKS" | "UNSTABLE") {
        "Can be merged".into()
    } else {
        return None;
    };
    Some(first + &comments)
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

/// A comment to read in full, without what only a web page shows.
pub fn whole(body: &str, most: usize) -> String {
    let mut text = body.replace('\r', "");
    while let Some(start) = text.find("<!--") {
        let end = text[start..].find("-->").map_or(text.len(), |e| start + e + 3);
        text.replace_range(start..end, "");
    }
    let mut out = String::new();
    for line in text.lines().map(str::trim_end) {
        // One empty line is enough to set paragraphs apart.
        if line.is_empty() && (out.is_empty() || out.ends_with("\n\n")) {
            continue;
        }
        out.extend(line.chars().filter(|c| !c.is_control()));
        out.push('\n');
    }
    let out = out.trim();
    if out.chars().count() <= most {
        return out.into();
    }
    format!("{}…", out.chars().take(most - 1).collect::<String>().trim_end())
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

    #[test]
    fn says_why_a_merge_is_blocked() {
        let pr = |state: &str, decision: &str, rules: &[&str]| Item {
            is_pr: true, open: true, base: "main".into(), merge_state: state.into(), decision: decision.into(),
            author: "me".into(), node_id: "N".into(), rules: rules.iter().map(|r| r.to_string()).collect(), ..Item::default()
        };
        let why = |i: &Item| blockers(i).into_iter().map(|b| b.0).collect::<Vec<_>>();
        assert_eq!(why(&pr("BLOCKED", "APPROVED", &["deletion", "update"])), ["locked"]);
        assert_eq!(why(&pr("BLOCKED", "REVIEW_REQUIRED", &["update"])), ["locked"]);
        assert_eq!(why(&pr("BLOCKED", "APPROVED", &[])), ["other"]);
        assert_eq!(why(&Item { unresolved: 2, ..pr("BLOCKED", "APPROVED", &[]) }), ["comments"]);
        assert_eq!(why(&pr("DIRTY", "", &[])), ["conflict"]);
        assert_eq!(why(&pr("BEHIND", "APPROVED", &[])), ["behind"]);
        // Waiting for others, running checks and drafts are normal.
        assert!(why(&pr("BLOCKED", "REVIEW_REQUIRED", &[])).is_empty());
        assert!(why(&Item { checks_running: true, ..pr("BLOCKED", "APPROVED", &[]) }).is_empty());
        assert!(why(&Item { draft: true, ..pr("BLOCKED", "", &["update"]) }).is_empty());
        assert!(why(&pr("CLEAN", "APPROVED", &[])).is_empty());

        let e = events(&pr("DIRTY", "", &[]), "me", &Config::default(), 5);
        assert_eq!((e[0].kind, e[0].text.as_str()), (Kind::Blocked, "Has merge conflicts with main"));
        assert!(events(&pr("DIRTY", "", &[]), "ann", &Config::default(), 5).is_empty());
        assert_eq!(standing(&Item { unresolved: 3, ..pr("CLEAN", "", &[]) }).unwrap(), "Can be merged, 3 review comments are open");
        assert_eq!(standing(&pr("BLOCKED", "REVIEW_REQUIRED", &[])).unwrap(), "Waits for a review");
        assert_eq!(standing(&pr("UNKNOWN", "APPROVED", &[])), None);
    }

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
    fn team_wide_requests_are_told_apart() {
        let mut i = pr("ann");
        i.reviewers = vec!["me".into()];
        i.asked = vec!["bob".into(), "me".into()];
        assert_eq!(kinds(&i), [(Kind::ReviewRequested, false)]);
        i.asked.push("eve".into());
        assert_eq!(kinds(&i), [(Kind::TeamReview, false)]);
        let all = Config { review_max_people: 0, ..Default::default() };
        assert_eq!(events(&i, "me", &all, NOW)[0].kind, Kind::ReviewRequested);
        // A mention there still counts.
        i.comments = vec![said("1", "ann", "@me thoughts?", NOW - 5)];
        assert_eq!(kinds(&i), [(Kind::TeamReview, false), (Kind::Mention, false)]);
        // Asked through a team on GitHub only.
        i = Item { team_review: true, ..pr("ann") };
        assert!(kinds(&i).is_empty());
        let teams = Config { team_reviews: true, ..Default::default() };
        assert_eq!(events(&i, "me", &teams, NOW)[0].kind, Kind::TeamReview);
    }

    #[test]
    fn excerpt_is_one_clean_line() {
        assert_eq!(whole("<!-- a\nb -->Hi\r\n\n\n\n- one\n- two\u{1b}\n", 100), "Hi\n\n- one\n- two");
        assert_eq!(whole(&"é".repeat(300), 100).chars().count(), 100);
        assert_eq!(excerpt("> quote\n\n hello\u{1b}[31m there"), "hello[31m there");
        assert_eq!(excerpt(&"é".repeat(300)).chars().count(), 100);
    }
}
