use crate::config::Config;
use crate::tickets::find_keys;
use crate::tools;
use anyhow::{Result, bail, ensure};
use serde_json::{Value, json};
use std::time::Duration;

const DETAILS_PER_CALL: usize = 20;
const TIME_LIMIT: Duration = Duration::from_secs(60);

const DETAIL_QUERY: &str = "
query($ids: [ID!]!) { nodes(ids: $ids) {
  __typename id
  ... on Issue { number title url state body createdAt updatedAt
    author { login __typename } repository { nameWithOwner }
    assignees(first: 20) { nodes { login } }
    comments(last: 30) { nodes { ...C } } }
  ... on PullRequest { number title url state body createdAt updatedAt headRefName baseRefName mergeStateStatus reviewDecision isDraft mergedBy { login }
    reviewThreads(first: 100) { nodes { isResolved } }
    author { login __typename } repository { nameWithOwner }
    assignees(first: 20) { nodes { login } }
    comments(last: 30) { nodes { ...C } }
    reviewRequests(first: 30) { nodes { requestedReviewer { __typename ... on User { login } } } }
    timelineItems(last: 100, itemTypes: [REVIEW_REQUESTED_EVENT]) { nodes {
      ... on ReviewRequestedEvent { requestedReviewer { ... on User { login } } } } }
    reviews(last: 30) { nodes { id url state body submittedAt author { login __typename }
      comments(first: 20) { nodes { id url body createdAt author { login __typename } } } } }
    commits(last: 1) { nodes { commit { statusCheckRollup { contexts(first: 100) { nodes {
      __typename
      ... on CheckRun { name conclusion status detailsUrl }
      ... on StatusContext { context state targetUrl } } } } } } } }
} }
fragment C on IssueComment { id url body createdAt author { login __typename } }";

/// An open or tracked item, before its details are read.
#[derive(Debug, Clone)]
pub struct Found {
    pub node_id: String,
    pub updated_at: String,
    /// Checks change without touching `updated_at`, so the user's own PRs are always read.
    pub mine: bool,
}

#[derive(Debug, Clone, Default)]
pub struct Comment {
    pub id: String,
    pub url: String,
    pub body: String,
    pub author: String,
    pub is_bot: bool,
    pub at: i64,
}

#[derive(Debug, Clone, Default)]
pub struct Review {
    /// APPROVED, CHANGES_REQUESTED, COMMENTED, DISMISSED or PENDING.
    pub state: String,
    pub comment: Comment,
}

#[derive(Debug, Clone, Default)]
pub struct Item {
    pub node_id: String,
    /// `owner/repo#12`
    pub key: String,
    pub number: i64,
    pub is_pr: bool,
    pub title: String,
    pub url: String,
    pub open: bool,
    /// Kind of link to use, for items that are not from GitHub.
    pub link: Option<&'static str>,
    /// The task stays open although nothing is asked, because the work itself is the user's.
    pub keep: bool,
    pub merged: bool,
    pub merged_by: Option<String>,
    /// Nothing is in the way of a merge.
    pub ready: bool,
    pub draft: bool,
    /// The branch it goes into.
    pub base: String,
    /// GitHub's word: CLEAN, UNSTABLE, BEHIND, BLOCKED, DIRTY, DRAFT, HAS_HOOKS or UNKNOWN.
    pub merge_state: String,
    /// APPROVED, REVIEW_REQUIRED, CHANGES_REQUESTED, or empty when no review is needed.
    pub decision: String,
    /// Review comments that are not resolved.
    pub unresolved: usize,
    pub checks_running: bool,
    /// Rules of the base branch, only read when GitHub blocks the merge.
    pub rules: Vec<String>,
    pub body: String,
    pub author: String,
    pub author_is_bot: bool,
    pub created_at: i64,
    pub updated_at: String,
    pub branch: String,
    pub assignees: Vec<String>,
    pub reviewers: Vec<String>,
    pub team_review: bool,
    /// Everyone ever asked by name, so the number does not shrink as reviews come in.
    pub asked: Vec<String>,
    /// Issue comments and review line comments.
    pub comments: Vec<Comment>,
    pub reviews: Vec<Review>,
    /// Name and link of each failing check.
    pub failing: Vec<(String, String)>,
}

/// A page found by a search.
#[derive(Debug, Clone, Default)]
pub struct Hit {
    pub node_id: String,
    pub key: String,
    pub url: String,
    pub is_pr: bool,
    pub title: String,
    pub state: String,
    pub author: String,
    pub mine: bool,
    /// The day of the last change.
    pub updated_at: String,
}

/// A pull request that names a ticket.
#[derive(Debug, Clone, Default)]
pub struct Pull {
    pub key: String,
    pub title: String,
    pub branch: String,
    /// OPEN, MERGED or CLOSED.
    pub state: String,
    pub draft: bool,
    pub merged_at: i64,
    /// The branch it goes into, and the main branch of its repository.
    pub base: String,
    pub main: String,
    pub decision: String,
    pub last_commit: i64,
    /// The tickets it names anywhere.
    pub names: Vec<String>,
}

impl Pull {
    /// Named in the title or the branch, so not only in passing.
    pub fn for_ticket(&self, key: &str) -> bool {
        let project = key.split('-').next().unwrap_or_default().to_string();
        find_keys(&format!("{} {}", self.title, self.branch), &[project]).iter().any(|k| k == key)
    }
}

/// A branch that is named after a ticket.
#[derive(Debug, Clone, Default)]
pub struct Branch {
    pub repo: String,
    pub name: String,
    pub last_commit: i64,
    pub names: Vec<String>,
}

/// Repositories to look for branches in, the most used ones first.
const BRANCH_REPOS: usize = 15;

const HIT: &str = "fragment H on Node { __typename
  ... on Issue { id number title url state updatedAt author { login } repository { nameWithOwner } }
  ... on PullRequest { id number title url state updatedAt author { login } repository { nameWithOwner } } }";

pub struct GitHub<'a> {
    pub config: &'a Config,
}

impl GitHub<'_> {
    fn call(&self, args: &[&str], input: Option<&Value>) -> Result<Value> {
        let mut cmd = crate::tools::command(&self.config.gh);
        cmd.arg("api").args(args).env("GH_PROMPT_DISABLED", "1");
        let out = tools::run(cmd, input.map(serde_json::to_vec).transpose()?, TIME_LIMIT)?;
        // GraphQL can fail for one organisation and still answer for the rest. gh then exits
        // with an error, but the usable data is on stdout.
        if let Ok(v) = serde_json::from_slice::<Value>(&out.stdout)
            && (out.status.success() || v["data"].is_object())
        {
            return Ok(v);
        }
        let err = String::from_utf8_lossy(&out.stderr);
        bail!("gh: {}", err.lines().next().unwrap_or("no answer").trim())
    }

    fn graphql(&self, query: &str, vars: Value) -> Result<Value> {
        let body = json!({ "query": query, "variables": vars });
        let mut v = self.call(&["graphql", "--input", "-"], Some(&body))?;
        let data = v["data"].take();
        if !data.is_object() {
            bail!("GitHub: {}", v["errors"][0]["message"].as_str().unwrap_or("empty answer"));
        }
        Ok(data)
    }

    /// Everything that may involve the user, and their login.
    pub fn discover(&self, since: &str) -> Result<(String, Vec<Found>)> {
        let review = if self.config.team_reviews { "review-requested" } else { "user-review-requested" };
        let data = self.graphql(
            "query($rev: String!, $asg: String!, $men: String!) {
               viewer { login pullRequests(first: 50, states: OPEN, orderBy: {field: UPDATED_AT, direction: DESC}) { nodes { id updatedAt url } } }
               rev: search(query: $rev, type: ISSUE, first: 100) { nodes { ...F } }
               asg: search(query: $asg, type: ISSUE, first: 50) { nodes { ...F } }
               men: search(query: $men, type: ISSUE, first: 50) { nodes { ...F } }
             }
             fragment F on Node { ... on Issue { id updatedAt url } ... on PullRequest { id updatedAt url } }",
            json!({
                "rev": format!("is:open is:pr {review}:@me archived:false"),
                "asg": "is:open assignee:@me archived:false",
                "men": format!("mentions:@me updated:>={}", &since[..10]),
            }),
        )?;
        let login = text(&data["viewer"]["login"]);
        if login.is_empty() {
            bail!("GitHub did not say who is signed in");
        }
        let mut found: Vec<Found> = vec![];
        let mut urls: Vec<String> = vec![];
        let own = &data["viewer"]["pullRequests"]["nodes"];
        for (list, mine) in [
            (own, true),
            (&data["rev"]["nodes"], false),
            (&data["asg"]["nodes"], false),
            (&data["men"]["nodes"], false),
        ] {
            for n in items(list) {
                let id = text(&n["id"]);
                if !id.is_empty() && !found.iter().any(|f| f.node_id == id) {
                    urls.push(text(&n["url"]));
                    found.push(Found { node_id: id, updated_at: text(&n["updatedAt"]), mine });
                }
            }
        }
        // Search can miss mentions inside review threads. The notification feed has them.
        let path = format!("notifications?all=true&participating=true&per_page=50&since={since}");
        let feed = self.call(&[&path], None)?;
        let extra: Vec<String> = items(&feed)
            .filter(|n| matches!(n["reason"].as_str(), Some("mention" | "team_mention")))
            .filter_map(|n| web_url(n["subject"]["url"].as_str()?))
            .filter(|u| !urls.contains(u))
            .collect();
        found.extend(self.resolve(&extra)?);
        Ok((login, found))
    }

    fn resolve(&self, urls: &[String]) -> Result<Vec<Found>> {
        if urls.is_empty() {
            return Ok(vec![]);
        }
        let mut params = String::new();
        let mut fields = String::new();
        let mut vars = json!({});
        for (i, u) in urls.iter().enumerate() {
            params += &format!("$u{i}: URI! ");
            fields += &format!(
                "r{i}: resource(url: $u{i}) {{ ... on Issue {{ id updatedAt }} ... on PullRequest {{ id updatedAt }} }} "
            );
            vars[format!("u{i}")] = json!(u);
        }
        let data = self.graphql(&format!("query({params}) {{ {fields} }}"), vars)?;
        Ok((0..urls.len())
            .map(|i| &data[format!("r{i}")])
            .filter(|n| n["id"].is_string())
            .map(|n| Found { node_id: text(&n["id"]), updated_at: text(&n["updatedAt"]), mine: false })
            .collect())
    }

    /// Name of the signed-in user.
    pub fn login(&self) -> Result<String> {
        Ok(text(&self.graphql("query { viewer { login } }", json!({}))?["viewer"]["login"]))
    }

    /// Run searches at once. Results keep the order of the searches, without repeats.
    pub fn search(&self, queries: &[String]) -> Result<Vec<Hit>> {
        let (mut params, mut fields, mut vars) = (String::new(), String::new(), json!({}));
        for (i, q) in queries.iter().enumerate() {
            params += &format!("$q{i}: String! ");
            fields += &format!("r{i}: search(query: $q{i}, type: ISSUE, first: 8) {{ nodes {{ ...H }} }} ");
            vars[format!("q{i}")] = json!(q);
        }
        self.hits(queries.len(), &params, &fields, vars, |v| items(&v["nodes"]).collect())
    }

    /// Pages by repository and number. Those that do not exist are left out.
    pub fn named(&self, pages: &[(String, i64)]) -> Result<Vec<Hit>> {
        let (mut params, mut fields, mut vars) = (String::new(), String::new(), json!({}));
        for (i, (repo, number)) in pages.iter().enumerate() {
            let (owner, name) = repo.split_once('/').unwrap_or_default();
            params += &format!("$o{i}: String! $n{i}: String! ");
            fields += &format!(
                "r{i}: repository(owner: $o{i}, name: $n{i}) {{ issueOrPullRequest(number: {number}) {{ ...H }} }} "
            );
            vars[format!("o{i}")] = json!(owner);
            vars[format!("n{i}")] = json!(name);
        }
        self.hits(pages.len(), &params, &fields, vars, |v| items_one(&v["issueOrPullRequest"]))
    }

    fn hits(&self, n: usize, params: &str, fields: &str, vars: Value, nodes: impl Fn(&Value) -> Vec<&Value>) -> Result<Vec<Hit>> {
        let mut out: Vec<Hit> = vec![];
        if n == 0 {
            return Ok(out);
        }
        let data = self.graphql(&format!("query({params}) {{ viewer {{ login }} {fields} }} {HIT}"), vars)?;
        for i in 0..n {
            for v in nodes(&data[format!("r{i}")]) {
                let id = text(&v["id"]);
                if id.is_empty() || out.iter().any(|h| h.node_id == id) {
                    continue;
                }
                out.push(Hit {
                    node_id: id,
                    key: format!("{}#{}", text(&v["repository"]["nameWithOwner"]), v["number"]),
                    url: text(&v["url"]),
                    is_pr: v["__typename"] == "PullRequest",
                    title: text(&v["title"]),
                    state: text(&v["state"]).to_lowercase(),
                    author: text(&v["author"]["login"]),
                    mine: v["author"]["login"] == data["viewer"]["login"],
                    updated_at: text(&v["updatedAt"]).chars().take(10).collect(),
                });
            }
        }
        Ok(out)
    }

    /// Read full details. Items the user can no longer see are left out.
    /// Pull requests that name these tickets, from the owners of these repositories, and the
    /// linked ones by repository and number.
    pub fn pulls(&self, tickets: &[String], repos: &[String], linked: &[(String, i64)]) -> Result<Vec<Pull>> {
        let mut owners: Vec<&str> = repos.iter().filter_map(|r| r.split_once('/')).map(|r| r.0).collect();
        owners.sort();
        owners.dedup();
        let scope = owners.iter().take(10).map(|o| format!("user:{o}")).collect::<Vec<_>>().join(" ");
        let (mut params, mut fields, mut vars) = (String::new(), String::new(), json!({}));
        for (i, t) in tickets.iter().enumerate().filter(|_| !scope.is_empty()) {
            params += &format!("$q{i}: String! ");
            fields += &format!("s{i}: search(query: $q{i}, type: ISSUE, first: 10) {{ nodes {{ ...P }} }} ");
            vars[format!("q{i}")] = json!(format!("\"{t}\" is:pr {scope} sort:updated-desc"));
        }
        for (i, (repo, number)) in linked.iter().enumerate() {
            let (owner, name) = repo.split_once('/').unwrap_or_default();
            params += &format!("$o{i}: String! $n{i}: String! ");
            fields += &format!("l{i}: repository(owner: $o{i}, name: $n{i}) {{ pullRequest(number: {number}) {{ ...P }} }} ");
            vars[format!("o{i}")] = json!(owner);
            vars[format!("n{i}")] = json!(name);
        }
        if fields.is_empty() {
            return Ok(vec![]);
        }
        let data = self.graphql(
            &format!(
                "query({params}) {{ {fields} }} fragment P on PullRequest {{ number title body state isDraft mergedAt headRefName \
                 baseRefName reviewDecision repository {{ nameWithOwner defaultBranchRef {{ name }} }} \
                 commits(last: 1) {{ nodes {{ commit {{ committedDate }} }} }} }}"
            ),
            vars,
        )?;
        let projects = projects(tickets);
        let mut out: Vec<Pull> = vec![];
        for v in data.as_object().into_iter().flat_map(|d| d.values()).flat_map(|v| items(&v["nodes"]).chain(items_one(&v["pullRequest"]))) {
            let p = pull(v, &projects);
            if !out.iter().any(|o| o.key == p.key) {
                out.push(p);
            }
        }
        // The same facts have to look the same every time.
        out.sort_by(|a, b| a.key.cmp(&b.key));
        Ok(out)
    }

    /// Branches on GitHub that are named after these tickets.
    pub fn branches(&self, tickets: &[String], repos: &[String]) -> Result<Vec<Branch>> {
        if tickets.is_empty() || repos.is_empty() {
            return Ok(vec![]);
        }
        let (mut params, mut fields, mut vars) = (String::new(), String::new(), json!({}));
        let mut refs = String::new();
        for (i, t) in tickets.iter().enumerate() {
            params += &format!("$t{i}: String! ");
            refs += &format!("b{i}: refs(refPrefix: \"refs/heads/\", query: $t{i}, first: 5) {{ nodes {{ name target {{ ... on Commit {{ committedDate }} }} }} }} ");
            vars[format!("t{i}")] = json!(t);
        }
        for (i, repo) in repos.iter().take(BRANCH_REPOS).enumerate() {
            let (owner, name) = repo.split_once('/').unwrap_or_default();
            params += &format!("$o{i}: String! $n{i}: String! ");
            fields += &format!("r{i}: repository(owner: $o{i}, name: $n{i}) {{ nameWithOwner {refs} }} ");
            vars[format!("o{i}")] = json!(owner);
            vars[format!("n{i}")] = json!(name);
        }
        let data = self.graphql(&format!("query({params}) {{ {fields} }}"), vars)?;
        let projects = projects(tickets);
        let mut out: Vec<Branch> = vec![];
        for r in data.as_object().into_iter().flat_map(|d| d.values()) {
            let repo = text(&r["nameWithOwner"]);
            for b in (0..tickets.len()).flat_map(|i| items(&r[format!("b{i}")]["nodes"])) {
                let name = text(&b["name"]);
                let names: Vec<String> = find_keys(&name, &projects).into_iter().filter(|k| tickets.contains(k)).collect();
                if !names.is_empty() && !out.iter().any(|o| o.repo == repo && o.name == name) {
                    out.push(Branch { repo: repo.clone(), name, last_commit: seconds(&b["target"]["committedDate"]), names });
                }
            }
        }
        out.sort_by(|a, b| (&a.repo, &a.name).cmp(&(&b.repo, &b.name)));
        Ok(out)
    }

    pub fn details(&self, ids: &[String]) -> Result<Vec<Item>> {
        let mut out = vec![];
        for part in ids.chunks(DETAILS_PER_CALL) {
            let data = self.graphql(DETAIL_QUERY, json!({ "ids": part }))?;
            out.extend(items(&data["nodes"]).filter_map(parse_item));
        }
        Ok(out)
    }

    /// Mark the notifications about one page as read, or take them out of the inbox. Those with
    /// news from after `until` stay.
    pub fn settle(&self, repo: &str, url: &str, remove: bool, until: i64) -> Result<()> {
        ensure!(repo.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_./".contains(&b)) && !repo.contains(".."), "not a repository");
        for page in 1..=4 {
            let list = self.call(&[&format!("repos/{repo}/notifications?all={remove}&per_page=50&page={page}")], None)?;
            for id in threads(&list, url, until) {
                let mut cmd = crate::tools::command(&self.config.gh);
                cmd.args(["api", "--silent", "--method", if remove { "DELETE" } else { "PATCH" }]);
                cmd.arg(format!("notifications/threads/{id}")).env("GH_PROMPT_DISABLED", "1");
                let out = tools::run(cmd, None, TIME_LIMIT)?;
                ensure!(out.status.success(), "gh: {}", String::from_utf8_lossy(&out.stderr).trim());
            }
            if items(&list).count() < 50 {
                break;
            }
        }
        Ok(())
    }

    /// Names of the rules on a branch, such as `update` when nobody may change it. Not
    /// everyone may read them.
    pub fn branch_rules(&self, repo: &str, branch: &str) -> Vec<String> {
        // Slashes belong to the path here, but other signs could change the address.
        let safe = |s: &str| s.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_./".contains(&b)) && !s.contains("..");
        if !safe(repo) || !safe(branch) {
            return vec![];
        }
        let path = format!("repos/{repo}/rules/branches/{}", branch.replace('/', "%2F"));
        self.call(&[&path], None).map(|v| items(&v).map(|r| text(&r["type"])).collect()).unwrap_or_default()
    }
}

/// Notifications about one page, without news from after `until`.
fn threads(list: &Value, url: &str, until: i64) -> Vec<String> {
    items(list)
        .filter(|n| n["subject"]["url"].as_str().and_then(web_url).is_some_and(|u| u.eq_ignore_ascii_case(url)))
        .filter(|n| n["updated_at"].as_str().and_then(|t| t.parse::<jiff::Timestamp>().ok()).is_some_and(|t| t.as_second() <= until))
        .map(|n| text(&n["id"]))
        .filter(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()))
        .collect()
}

fn text(v: &Value) -> String {
    v.as_str().unwrap_or_default().to_string()
}

fn items(v: &Value) -> impl Iterator<Item = &Value> + Clone {
    v.as_array().into_iter().flatten().filter(|n| !n.is_null())
}

/// So that ticket keys in lower case are found as well.
fn projects(tickets: &[String]) -> Vec<String> {
    let mut out: Vec<String> = tickets.iter().filter_map(|t| t.rsplit_once('-')).map(|t| t.0.to_string()).collect();
    out.sort();
    out.dedup();
    out
}

fn pull(v: &Value, projects: &[String]) -> Pull {
    let (title, branch) = (text(&v["title"]), text(&v["headRefName"]));
    Pull {
        key: format!("{}#{}", text(&v["repository"]["nameWithOwner"]), v["number"]),
        names: find_keys(&format!("{title} {branch} {}", text(&v["body"])), projects),
        title,
        branch,
        state: text(&v["state"]),
        draft: v["isDraft"] == true,
        merged_at: seconds(&v["mergedAt"]),
        base: text(&v["baseRefName"]),
        main: text(&v["repository"]["defaultBranchRef"]["name"]),
        decision: text(&v["reviewDecision"]),
        last_commit: seconds(&v["commits"]["nodes"][0]["commit"]["committedDate"]),
    }
}

fn items_one(v: &Value) -> Vec<&Value> {
    if v.is_null() { vec![] } else { vec![v] }
}

fn seconds(v: &Value) -> i64 {
    v.as_str()
        .and_then(|s| s.parse::<jiff::Timestamp>().ok())
        .map_or(0, |t| t.as_second())
}

/// `https://api.github.com/repos/o/r/pulls/1` to `https://github.com/o/r/pull/1`
fn web_url(api: &str) -> Option<String> {
    let rest = api.strip_prefix("https://api.github.com/repos/")?;
    (rest.contains("/pulls/") || rest.contains("/issues/"))
        .then(|| format!("https://github.com/{}", rest.replace("/pulls/", "/pull/")))
}

fn parse_comment(n: &Value, time: &str) -> Comment {
    Comment {
        id: text(&n["id"]),
        url: text(&n["url"]),
        body: text(&n["body"]),
        author: text(&n["author"]["login"]),
        is_bot: n["author"]["__typename"] == "Bot",
        at: seconds(&n[time]),
    }
}

pub fn parse_item(n: &Value) -> Option<Item> {
    let is_pr = match n["__typename"].as_str()? {
        "PullRequest" => true,
        "Issue" => false,
        _ => return None,
    };
    let number = n["number"].as_i64()?;
    let mut comments: Vec<Comment> =
        items(&n["comments"]["nodes"]).map(|c| parse_comment(c, "createdAt")).collect();
    let mut reviews = vec![];
    for r in items(&n["reviews"]["nodes"]) {
        comments.extend(items(&r["comments"]["nodes"]).map(|c| parse_comment(c, "createdAt")));
        reviews.push(Review { state: text(&r["state"]), comment: parse_comment(r, "submittedAt") });
    }
    let reviewers = items(&n["reviewRequests"]["nodes"]).map(|r| &r["requestedReviewer"]);
    let mut asked: Vec<String> = reviewers
        .clone()
        .chain(items(&n["timelineItems"]["nodes"]).map(|e| &e["requestedReviewer"]))
        .map(|r| text(&r["login"]))
        .filter(|l| !l.is_empty())
        .collect();
    asked.sort();
    asked.dedup();
    let unresolved = items(&n["reviewThreads"]["nodes"]).filter(|t| t["isResolved"] == false).count();
    let checks = &n["commits"]["nodes"][0]["commit"]["statusCheckRollup"]["contexts"]["nodes"];
    Some(Item {
        node_id: text(&n["id"]),
        key: format!("{}#{number}", n["repository"]["nameWithOwner"].as_str()?),
        number,
        is_pr,
        title: text(&n["title"]),
        url: text(&n["url"]),
        open: n["state"] == "OPEN",
        link: None,
        keep: false,
        merged: n["state"] == "MERGED",
        merged_by: n["mergedBy"]["login"].as_str().map(Into::into),
        ready: n["state"] == "OPEN"
            && matches!(n["mergeStateStatus"].as_str(), Some("CLEAN" | "HAS_HOOKS"))
            && (n["reviewDecision"] == "APPROVED" || (n["reviewDecision"].is_null() && unresolved == 0 && reviewers.clone().count() == 0)),
        draft: n["isDraft"] == true,
        base: text(&n["baseRefName"]),
        merge_state: text(&n["mergeStateStatus"]),
        decision: text(&n["reviewDecision"]),
        unresolved,
        checks_running: items(checks).any(|c| {
            c["state"] == "PENDING" || c["state"] == "EXPECTED" || (c["__typename"] == "CheckRun" && c["status"] != "COMPLETED")
        }),
        rules: vec![],
        body: text(&n["body"]),
        author: text(&n["author"]["login"]),
        author_is_bot: n["author"]["__typename"] == "Bot",
        created_at: seconds(&n["createdAt"]),
        updated_at: text(&n["updatedAt"]),
        branch: text(&n["headRefName"]),
        assignees: items(&n["assignees"]["nodes"]).map(|a| text(&a["login"])).collect(),
        reviewers: reviewers.clone().map(|r| text(&r["login"])).filter(|l| !l.is_empty()).collect(),
        team_review: reviewers.clone().any(|r| r["__typename"] == "Team"),
        asked,
        comments,
        reviews,
        failing: items(checks).filter_map(failing_check).collect(),
    })
}

fn failing_check(c: &Value) -> Option<(String, String)> {
    let (name, state, url) = if c["__typename"] == "CheckRun" {
        (&c["name"], &c["conclusion"], &c["detailsUrl"])
    } else {
        (&c["context"], &c["state"], &c["targetUrl"])
    };
    matches!(state.as_str(), Some("FAILURE" | "ERROR" | "TIMED_OUT" | "STARTUP_FAILURE" | "ACTION_REQUIRED"))
        .then(|| (text(name), text(url)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_notifications_of_a_page() {
        let n = |id: &str, url: Value| json!({ "id": id, "updated_at": "2026-12-16T10:32:31Z", "subject": { "url": url } });
        let list = json!([n("1", json!("https://api.github.com/repos/O/r/pulls/7")), n("2", json!("https://api.github.com/repos/o/r/pulls/70")), n("3", Value::Null), n("../4", json!("https://api.github.com/repos/o/r/pulls/7"))]);
        assert_eq!(threads(&list, "https://github.com/o/r/pull/7", 1797417151), ["1"]);
        // News from after the task was done.
        assert!(threads(&list, "https://github.com/o/r/pull/7", 1797417150).is_empty());
    }

    #[test]
    fn converts_api_urls() {
        assert_eq!(
            web_url("https://api.github.com/repos/o/r/pulls/1").unwrap(),
            "https://github.com/o/r/pull/1"
        );
        assert!(web_url("https://api.github.com/repos/o/r/releases/1").is_none());
    }

    #[test]
    fn reads_a_pull_request() {
        let item = parse_item(&json!({
            "__typename": "PullRequest", "id": "PR_1", "number": 7, "title": "T", "url": "https://github.com/o/r/pull/7",
            "state": "OPEN", "body": null, "createdAt": "2026-12-01T00:00:00Z", "updatedAt": "u", "headRefName": "b",
            "author": null, "repository": {"nameWithOwner": "o/r"},
            "assignees": {"nodes": [{"login": "me"}]},
            "comments": {"nodes": [{"id": "c1", "url": "x", "body": "hi", "createdAt": "2026-12-02T00:00:00Z", "author": {"login": "ci", "__typename": "Bot"}}]},
            "reviewRequests": {"nodes": [{"requestedReviewer": {"__typename": "User", "login": "me"}}, {"requestedReviewer": null}]},
            "timelineItems": {"nodes": [{"requestedReviewer": {"login": "me"}}, {"requestedReviewer": {"login": "bob"}}, {"requestedReviewer": {}}]},
            "reviews": {"nodes": [{"id": "r1", "url": "y", "state": "COMMENTED", "body": "", "submittedAt": "2026-12-03T00:00:00Z", "author": {"login": "ann", "__typename": "User"},
                "comments": {"nodes": [{"id": "l1", "url": "z", "body": "line", "createdAt": "2026-12-03T00:00:00Z", "author": {"login": "ann", "__typename": "User"}}]}}]},
            "commits": {"nodes": [{"commit": {"statusCheckRollup": {"contexts": {"nodes": [
                {"__typename": "CheckRun", "name": "unit", "conclusion": "FAILURE", "detailsUrl": "d"},
                {"__typename": "CheckRun", "name": "lint", "conclusion": null, "status": "IN_PROGRESS", "detailsUrl": "d"},
                {"__typename": "StatusContext", "context": "old-ci", "state": "ERROR", "targetUrl": null}]}}}}]}
        })).unwrap();
        assert_eq!(item.key, "o/r#7");
        assert_eq!(item.reviewers, ["me"]);
        assert_eq!(item.asked, ["bob", "me"]);
        assert_eq!(item.comments.len(), 2);
        assert!(item.comments[0].is_bot && !item.comments[1].is_bot);
        assert_eq!(item.failing.iter().map(|f| f.0.as_str()).collect::<Vec<_>>(), ["unit", "old-ci"]);
    }
}
