use crate::event::{Event, EventKind, Source, CLAUDE};
use crate::proc;
use anyhow::{anyhow, bail, Context, Result};
use serde_json::json;
use std::path::Path;

fn git(repo: &Path, args: &[&str]) -> Result<String> {
    let out = proc::command("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .output()
        .context("running git")?;
    if !out.status.success() {
        bail!("git {} failed: {}", args.join(" "), String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim_end().to_string())
}

/// Resolve a numstat rename entry to the new path: `a => b` or `dir/{a => b}/f`.
fn new_path(p: &str) -> String {
    if let (Some(open), Some(close)) = (p.find('{'), p.find('}')) {
        if let Some((_, new)) = p[open + 1..close].split_once(" => ") {
            let joined = format!("{}{}{}", &p[..open], new, &p[close + 1..]);
            return joined.replace("//", "/");
        }
    }
    match p.split_once(" => ") {
        Some((_, new)) => new.to_string(),
        None => p.to_string(),
    }
}

/// Extract `owner/name` from a GitHub remote URL (https or scp-style ssh); None for other hosts.
pub fn github_repo_from_url(url: &str) -> Option<String> {
    let url = url.trim();
    let rest = ["https://github.com/", "http://github.com/", "git@github.com:", "ssh://git@github.com/"]
        .iter()
        .find_map(|p| url.strip_prefix(p))?;
    let rest = rest.trim_end_matches('/');
    let rest = rest.strip_suffix(".git").unwrap_or(rest);
    let (owner, name) = rest.split_once('/')?;
    (!owner.is_empty() && !name.is_empty() && !name.contains('/')).then(|| format!("{owner}/{name}"))
}

/// The GitHub `owner/name` of `origin`; None when there is no origin or it is not GitHub.
fn github_repo(repo: &Path) -> Option<String> {
    git(repo, &["remote", "get-url", "origin"]).ok().and_then(|u| github_repo_from_url(&u))
}

fn toplevel(repo: &Path) -> Result<String> {
    git(repo, &["rev-parse", "--show-toplevel"])
}

/// Build a Commit event from `git show --numstat`. Binary files count as 0.
pub fn commit_event(repo: &Path, hash: &str) -> Result<Event> {
    let top = toplevel(repo)?;
    let branch = git(repo, &["rev-parse", "--abbrev-ref", "HEAD"])?;
    let stat = git(repo, &["-c", "core.quotepath=false", "show", "--numstat", "--format=", hash])?;
    let message = git(repo, &["show", "-s", "--format=%B", hash])?;
    let (mut added, mut removed) = (0u64, 0u64);
    let mut files = Vec::new();
    for line in stat.lines().filter(|l| !l.trim().is_empty()) {
        let mut it = line.splitn(3, '\t');
        let (a, r, path) = match (it.next(), it.next(), it.next()) {
            (Some(a), Some(r), Some(p)) => (a, r, p),
            _ => continue,
        };
        let a = a.parse::<u64>().unwrap_or(0);
        let r = r.parse::<u64>().unwrap_or(0);
        added += a;
        removed += r;
        files.push(json!({ "path": new_path(path), "added": a, "removed": r }));
    }
    Ok(Event::new(
        EventKind::Commit,
        Source::Git,
        Some(top.clone()),
        json!({
            "hash": hash, "branch": branch, "repo_path": top,
            "files": files, "lines_added": added, "lines_removed": removed,
            "message": message, "github_repo": github_repo(repo),
        }),
    ))
}

/// The shim's conflict marker: line 1 is the `MERGE_HEAD` the conflicts belong to, every
/// further non-empty line a conflicted path. None when it has no hash or no paths.
pub fn parse_conflict_marker(text: &str) -> Option<(String, Vec<String>)> {
    let mut lines = text.lines();
    let merge_head = lines.next()?.trim();
    let files: Vec<String> = lines.filter(|l| !l.is_empty()).map(str::to_string).collect();
    (!merge_head.is_empty() && !files.is_empty()).then(|| (merge_head.to_string(), files))
}

/// Build a MergeConflictResolved event for commit `hash` from the marker the shim wrote in
/// `prepare-commit-msg` (and renamed in `post-commit`). The marker is deleted whatever happens.
/// Ok(None) when the marker is stale: it names a merge other than `hash`'s second parent, as
/// after a conflicted merge whose commit failed and a later, unrelated commit.
pub fn conflict_event(repo: &Path, hash: &str, marker: &Path) -> Result<Option<Event>> {
    let text = std::fs::read_to_string(marker);
    let _ = std::fs::remove_file(marker);
    let text = text.with_context(|| format!("reading {}", marker.display()))?;
    let Some((merge_head, paths)) = parse_conflict_marker(&text) else { return Ok(None) };
    let second = git(repo, &["rev-parse", "-q", "--verify", &format!("{hash}^2")]).ok();
    if second.as_deref() != Some(merge_head.as_str()) {
        return Ok(None);
    }
    let top = toplevel(repo)?;
    let branch = git(repo, &["rev-parse", "--abbrev-ref", "HEAD"])?;
    let files: Vec<_> = paths.iter().map(|p| json!({ "path": p })).collect();
    Ok(Some(Event::new(
        EventKind::MergeConflictResolved,
        Source::Git,
        Some(top.clone()),
        json!({
            "hash": hash, "branch": branch, "repo_path": top,
            "files": files, "file_count": paths.len(), "github_repo": github_repo(repo),
        }),
    )))
}

pub fn push_event(repo: &Path, remote: &str) -> Result<Event> {
    let top = toplevel(repo)?;
    let branch = git(repo, &["rev-parse", "--abbrev-ref", "HEAD"])?;
    Ok(Event::new(
        EventKind::Push,
        Source::Git,
        Some(top.clone()),
        json!({ "remote": remote, "branch": branch, "repo_path": top, "github_repo": github_repo(repo) }),
    ))
}

/// A Claude Code session event from the hook's stdin JSON, for the hooks `rpg emit
/// claude-session-start` and `claude-session-end` installed before 0.20: an agent session with
/// provider `claude`. The subcommand says which hook fired.
pub fn claude_event(start: bool, stdin_json: &str) -> Result<Event> {
    let v = serde_json::from_str(stdin_json).context("parsing hook stdin")?;
    let kind = if start { EventKind::AgentSessionStart } else { EventKind::AgentSessionEnd };
    session_event(kind, CLAUDE, &v)
}

/// One adapter for local agents that use the same lifecycle hook envelope as Codex.
pub fn agent_event(provider: &str, stdin_json: &str) -> Result<Event> {
    if provider.is_empty() || provider.len() > 48
        || !provider.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
    {
        bail!("expected a short lowercase provider id");
    }
    let v: serde_json::Value = serde_json::from_str(stdin_json).context("parsing hook stdin")?;
    let kind = match v["hook_event_name"].as_str() {
        Some("SessionStart") => EventKind::AgentSessionStart,
        Some("SessionEnd") => EventKind::AgentSessionEnd,
        _ => bail!("expected SessionStart or SessionEnd"),
    };
    session_event(kind, provider, &v)
}

// Allowlist the fields we store. Hook payloads can also contain prompts and transcript paths.
fn session_event(kind: EventKind, provider: &str, v: &serde_json::Value) -> Result<Event> {
    let get = |k: &str| v.get(k).and_then(|x| x.as_str()).map(str::to_string);
    let session_id = get("session_id").ok_or_else(|| anyhow!("missing session_id"))?;
    if session_id.trim().is_empty() {
        bail!("empty session_id");
    }
    let cwd = get("cwd").unwrap_or_default();
    let repo = (!cwd.is_empty()).then(|| cwd.clone());
    let mut data = json!({ "provider": provider, "session_id": session_id, "cwd": cwd });
    // SessionStart says why it fired (startup, resume, clear, compact); SessionEnd says why the
    // session ended (clear, logout, prompt_input_exit, other).
    let extra = if kind == EventKind::AgentSessionStart { "source" } else { "reason" };
    if let Some(v) = get(extra) {
        data[extra] = json!(v);
    }
    Ok(Event::new(kind, Source::Agent, repo, data))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claude_event_keeps_why_the_hook_fired() {
        let s = claude_event(true, r#"{"session_id":"s","cwd":"/x","source":"resume"}"#).unwrap();
        assert_eq!((s.kind, s.source), (EventKind::AgentSessionStart, Source::Agent));
        assert_eq!(s.data["provider"], "claude");
        assert_eq!(s.data["source"], "resume");
        let e = claude_event(false, r#"{"session_id":"s","cwd":"/x","reason":"clear"}"#).unwrap();
        assert_eq!(e.kind, EventKind::AgentSessionEnd);
        assert_eq!(e.data["reason"], "clear");
        assert!(e.data.get("source").is_none());
        let bare = claude_event(true, r#"{"session_id":"s"}"#).unwrap();
        assert!(bare.data.get("source").is_none());
        assert!(claude_event(true, r#"{"session_id":" "}"#).is_err());
    }

    #[test]
    fn claude_and_codex_payloads_store_alike() {
        let payload = r#"{"hook_event_name":"SessionEnd","session_id":"s","cwd":"/x","reason":"other","prompt":"secret"}"#;
        let a = claude_event(false, payload).unwrap();
        let b = agent_event("claude", payload).unwrap();
        assert_eq!((a.kind, a.source, a.repo.clone(), a.data.clone()), (b.kind, b.source, b.repo, b.data));
        assert!(a.data.get("prompt").is_none());
    }
}
