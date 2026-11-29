use crate::event::{Event, EventKind, Source};
use crate::proc;
use anyhow::{anyhow, bail, Context, Result};
use chrono::{DateTime, Utc};
use serde_json::{json, Value};

const QUERY: &str = "query($n: Int!) { viewer { login pullRequests(first:$n, orderBy:{field:UPDATED_AT, direction:DESC}) { nodes { id number title url createdAt mergedAt additions deletions changedFiles files(first:100) { nodes { path additions deletions } } repository { nameWithOwner } } } } }";

/// Reviews come from search, not `contributionsCollection`: GitHub leaves many reviews out of
/// contributions (#74). Each found PR lists the viewer's own reviews on it.
const REVIEWS_QUERY: &str = "query($q: String!, $login: String!, $n: Int!) { search(query:$q, type:ISSUE, first:$n) { nodes { ... on PullRequest { url repository { nameWithOwner } reviews(author:$login, first:50) { nodes { id submittedAt } } } } } }";

/// PRs `login` reviewed but didn't open, most recently updated first.
fn review_search(login: &str) -> String {
    format!("is:pr reviewed-by:{login} -author:{login} sort:updated-desc")
}

/// Ask GitHub (via the user's `gh` login) for recent PRs and the reviews on the `limit_reviews`
/// most recently updated PRs the user reviewed (at most 100). The reviews land in
/// `data.reviewSearch`.
pub fn fetch(limit_prs: u32, limit_reviews: u32) -> Result<Value> {
    let mut json = graphql(QUERY, &[("-F", format!("n={limit_prs}"))])?;
    let login = json["data"]["viewer"]["login"].as_str().ok_or_else(|| anyhow!("response has no viewer login"))?.to_string();
    let reviews = graphql(
        REVIEWS_QUERY,
        &[("-f", format!("q={}", review_search(&login))), ("-f", format!("login={login}")), ("-F", format!("n={}", limit_reviews.min(100)))],
    )?;
    json["data"]["reviewSearch"] = reviews["data"]["search"].clone();
    Ok(json)
}

/// Run one GraphQL query through `gh api graphql`. `vars` are `-f` (string) or `-F` (typed) fields.
fn graphql(query: &str, vars: &[(&str, String)]) -> Result<Value> {
    let mut cmd = proc::command("gh");
    cmd.args(["api", "graphql", "-f"]).arg(format!("query={query}"));
    for (flag, field) in vars {
        cmd.arg(flag).arg(field);
    }
    let out = cmd.output().context("failed to run `gh` (is it installed and on PATH?)")?;
    let stdout = String::from_utf8_lossy(&out.stdout);
    // gh may print GraphQL errors as JSON on stdout even when exiting non-zero.
    let parsed: Option<Value> = serde_json::from_str(&stdout).ok();
    if let Some(v) = &parsed {
        if let Some(errs) = v.get("errors") {
            bail!("github graphql errors: {errs}");
        }
    }
    if !out.status.success() {
        bail!(
            "gh api graphql failed ({}): {} (not logged in? try `gh auth login`)",
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    parsed.ok_or_else(|| anyhow!("gh returned non-JSON output"))
}

fn ts(v: &Value, key: &str) -> Result<DateTime<Utc>> {
    let s = v[key].as_str().ok_or_else(|| anyhow!("missing {key}"))?;
    Ok(DateTime::parse_from_rfc3339(s)?.with_timezone(&Utc))
}

/// The PR's changed files in the commit event's shape (`path`, `added`, `removed`). `None` when
/// GitHub returned only part of the list (over 100 files), so file filters, and `not` on them,
/// don't judge a PR on files they can't see.
fn pr_files(pr: &Value) -> Option<Value> {
    let nodes = pr["files"]["nodes"].as_array()?;
    if pr["changedFiles"].as_u64() != Some(nodes.len() as u64) {
        return None;
    }
    let files = nodes.iter().map(|f| json!({ "path": f["path"], "added": f["additions"], "removed": f["deletions"] }));
    Some(Value::Array(files.collect()))
}

fn gh_event(id: String, kind: EventKind, ts: DateTime<Utc>, repo: Option<String>, backfill: bool, data: Value) -> Event {
    Event { id, kind, ts, source: Source::Github, repo, backfill, data }
}

/// Turn a `fetch` response into events with deterministic ids, sorted by `ts` ascending.
pub fn parse(json: &Value, backfill: bool) -> Result<Vec<Event>> {
    if let Some(errs) = json.get("errors") {
        bail!("github graphql errors: {errs}");
    }
    let viewer = &json["data"]["viewer"];
    if viewer.is_null() {
        bail!("response has no data.viewer");
    }
    let mut events = Vec::new();
    for pr in viewer["pullRequests"]["nodes"].as_array().into_iter().flatten() {
        let id = pr["id"].as_str().ok_or_else(|| anyhow!("PR without id"))?;
        let repo = pr["repository"]["nameWithOwner"].as_str().map(String::from);
        let mut data = json!({
            "number": pr["number"], "title": pr["title"], "url": pr["url"],
            "additions": pr["additions"], "deletions": pr["deletions"],
            "created_at": pr["createdAt"], "merged_at": pr["mergedAt"],
        });
        if let Some(files) = pr_files(pr) {
            data["files"] = files;
        }
        events.push(gh_event(format!("gh:pr_opened:{id}"), EventKind::PrOpened, ts(pr, "createdAt")?, repo.clone(), backfill, data.clone()));
        if pr["mergedAt"].is_string() {
            events.push(gh_event(format!("gh:pr_merged:{id}"), EventKind::PrMerged, ts(pr, "mergedAt")?, repo, backfill, data));
        }
    }
    for pr in json["data"]["reviewSearch"]["nodes"].as_array().into_iter().flatten() {
        let repo = pr["repository"]["nameWithOwner"].as_str().map(String::from);
        for r in pr["reviews"]["nodes"].as_array().into_iter().flatten() {
            // A pending (unsubmitted) review has no `submittedAt`.
            let (Some(id), false) = (r["id"].as_str(), r["submittedAt"].is_null()) else { continue };
            events.push(gh_event(format!("gh:review:{id}"), EventKind::ReviewSubmitted, ts(r, "submittedAt")?, repo.clone(), backfill, json!({"url": pr["url"]})));
        }
    }
    events.sort_by_key(|e| e.ts);
    Ok(events)
}

/// When the one-time backfill completed, from its stored meta value. `None` when the value is
/// not an RFC 3339 timestamp (e.g. written by an older build); the caller replaces it.
pub fn parse_backfill_done(raw: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(raw.trim()).ok().map(|t| t.with_timezone(&Utc))
}

/// Backfill only sees the most recently updated PRs, so a live poll can bring in older
/// history it missed (an old PR updated later). Anything that happened before the backfill
/// completed is history: mark it backfill so it seeds records only and grants nothing.
pub fn mark_pre_backfill(events: &mut [Event], done: DateTime<Utc>) {
    for e in events.iter_mut().filter(|e| e.ts < done) {
        e.backfill = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::{EventKind, Source};

    const FIXTURE: &str = include_str!("../tests/fixtures/github_viewer.json");

    #[test]
    fn parse_fixture() {
        let v: Value = serde_json::from_str(FIXTURE).unwrap();
        let evs = parse(&v, true).unwrap();
        let got: Vec<(&str, EventKind, String)> = evs
            .iter()
            .map(|e| (e.id.as_str(), e.kind, e.ts.to_rfc3339()))
            .collect();
        assert_eq!(
            got,
            vec![
                ("gh:pr_opened:PR_aaa", EventKind::PrOpened, "2026-11-20T10:00:00+00:00".to_string()),
                ("gh:pr_merged:PR_aaa", EventKind::PrMerged, "2026-11-21T09:30:00+00:00".to_string()),
                ("gh:review:PRR_ccc", EventKind::ReviewSubmitted, "2026-11-21T15:00:00+00:00".to_string()),
                ("gh:pr_opened:PR_bbb", EventKind::PrOpened, "2026-11-22T08:00:00+00:00".to_string()),
            ]
        );
        assert!(evs.iter().all(|e| e.backfill && e.source == Source::Github));
        assert_eq!(evs[0].repo.as_deref(), Some("octo/widgets"));
        assert_eq!(evs[0].data["additions"], 120);
        assert_eq!(evs[0].data["deletions"], 15);
        assert_eq!(evs[0].data["number"], 12);
        for i in [0, 1] {
            assert_eq!(evs[i].data["created_at"], "2026-11-20T10:00:00Z");
            assert_eq!(evs[i].data["merged_at"], "2026-11-21T09:30:00Z");
        }
        assert_eq!(evs[3].data["created_at"], "2026-11-22T08:00:00Z");
        assert!(evs[3].data["merged_at"].is_null());
        assert_eq!(evs[2].repo.as_deref(), Some("other/thing"));
        assert_eq!(evs[2].data["url"], "https://github.com/other/thing/pull/7");
        assert!(!parse(&v, false).unwrap()[0].backfill);
        assert_eq!(evs[0].data["files"], serde_json::json!([
            {"path": "src/widget.rs", "added": 100, "removed": 15},
            {"path": "tests/widget.rs", "added": 20, "removed": 0},
        ]));
        assert_eq!(evs[1].data["files"], evs[0].data["files"]);
        // PR_bbb changed 2 files but GitHub sent 1: no partial list.
        assert!(evs[3].data.get("files").is_none());
    }

    #[test]
    fn live_events_older_than_backfill_are_marked_backfill() {
        let v: Value = serde_json::from_str(FIXTURE).unwrap();
        let mut evs = parse(&v, false).unwrap();
        let done = parse_backfill_done("2026-11-21T12:00:00+00:00").unwrap();
        mark_pre_backfill(&mut evs, done);
        let flags: Vec<(&str, bool)> = evs.iter().map(|e| (e.id.as_str(), e.backfill)).collect();
        assert_eq!(
            flags,
            vec![
                ("gh:pr_opened:PR_aaa", true),
                ("gh:pr_merged:PR_aaa", true),
                ("gh:review:PRR_ccc", false),
                ("gh:pr_opened:PR_bbb", false),
            ]
        );
        // Already-backfill events stay backfill.
        let mut all = parse(&v, true).unwrap();
        mark_pre_backfill(&mut all, done);
        assert!(all.iter().all(|e| e.backfill));
    }

    #[test]
    fn backfill_done_parses_only_timestamps() {
        let t = parse_backfill_done("2026-11-21T12:00:00.123456+00:00").unwrap();
        assert_eq!(t.to_rfc3339(), "2026-11-21T12:00:00.123456+00:00");
        assert_eq!(parse_backfill_done(" 2026-11-21T12:00:00Z\n").map(|t| t.timestamp()), Some(t.timestamp()));
        assert_eq!(parse_backfill_done("1"), None);
        assert_eq!(parse_backfill_done(""), None);
    }

    #[test]
    fn reviews_are_searched_on_others_prs() {
        assert_eq!(review_search("octo"), "is:pr reviewed-by:octo -author:octo sort:updated-desc");
    }

    #[test]
    fn graphql_errors_are_surfaced() {
        let v: Value = serde_json::json!({"errors":[{"message":"bad"}]});
        assert!(parse(&v, false).is_err());
    }

    #[test]
    #[ignore]
    fn gh_fetch_smoke() {
        let v = fetch(5, 5).unwrap();
        assert!(v["data"]["viewer"]["login"].is_string());
        assert!(v["data"]["reviewSearch"]["nodes"].is_array(), "no review search in {v}");
        let evs = parse(&v, true).unwrap();
        let reviews = evs.iter().filter(|e| e.kind == EventKind::ReviewSubmitted).count();
        eprintln!("{} events, {reviews} reviews", evs.len());
    }
}
