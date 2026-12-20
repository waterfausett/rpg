//! Skills as data: TOML files that turn matching events into per-skill XP.
//!
//! A skill matches an event when its kind is in `events` (default: commits), its repo
//! matches one of `repos` (if given), and at least one of its files matches one of
//! `globs` (if given). Only commits carry files, so `globs` require commit-only `events`.
//! `provider` limits agent session events to one agent.
use crate::event::{resolve_kinds, Event, EventKind, KindSpec, CLAUDE};
use globset::{Glob, GlobBuilder, GlobSet, GlobSetBuilder};
use serde::Deserialize;
use std::path::{Path, PathBuf};

/// Skill XP per matching event when a skill file does not set `xp`.
pub const DEFAULT_SKILL_XP: u64 = 10;

/// Lockfiles: generated, so left out of a skill's lines written (they still earn XP).
const LOCKFILES: &[&str] = &[
    "Cargo.lock", "package-lock.json", "npm-shrinkwrap.json", "yarn.lock", "pnpm-lock.yaml", "bun.lock",
    "poetry.lock", "Pipfile.lock", "uv.lock", "Gemfile.lock", "composer.lock", "go.sum", "flake.lock",
    "packages.lock.json",
];

fn is_lockfile(path: &str) -> bool {
    let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
    LOCKFILES.iter().any(|l| l.eq_ignore_ascii_case(name))
}

#[derive(Debug, Clone)]
pub struct Skill {
    pub id: String,
    pub name: String,
    pub xp: u64,
    pub events: Vec<EventKind>,
    /// Only this agent's sessions count (`events` are then all session kinds).
    pub provider: Option<String>,
    /// Session kinds named by a legacy `claude_session_*` alias: only Claude's count.
    claude_only: Vec<EventKind>,
    /// The `globs` and `repos` patterns as written, for display.
    pub glob_patterns: Option<Vec<String>>,
    pub repo_patterns: Option<Vec<String>>,
    globs: Option<GlobSet>,
    repos: Option<GlobSet>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawSkill {
    id: String,
    name: String,
    xp: Option<u64>,
    events: Option<Vec<KindSpec>>,
    provider: Option<String>,
    globs: Option<Vec<String>>,
    repos: Option<Vec<String>>,
}

pub(crate) fn glob(pattern: &str) -> Result<Glob, globset::Error> {
    // `*` crosses `/`, so `*.ts` matches `src/app.ts`; case-insensitive for Windows paths.
    GlobBuilder::new(pattern).case_insensitive(true).build()
}

pub(crate) fn glob_set(field: &str, patterns: Option<Vec<String>>) -> Result<Option<GlobSet>, String> {
    let Some(patterns) = patterns else { return Ok(None) };
    if patterns.is_empty() {
        return Err(format!("`{field}` is empty (leave it out to match everything)"));
    }
    let mut b = GlobSetBuilder::new();
    for p in &patterns {
        b.add(glob(p).map_err(|e| format!("bad {field} pattern `{p}`: {e}"))?);
    }
    b.build().map(Some).map_err(|e| e.to_string())
}

pub fn parse_skill(text: &str) -> Result<Skill, String> {
    let r: RawSkill = toml::from_str(text).map_err(|e| e.to_string())?;
    let (events, claude_only) = match &r.events {
        Some(specs) => resolve_kinds(specs),
        None => (vec![EventKind::Commit], vec![]),
    };
    if events.is_empty() {
        return Err("`events` is empty".into());
    }
    if r.provider.is_some() && !events.iter().all(|k| k.is_session()) {
        return Err("`provider` only works with `events` made of agent_session_start and agent_session_end".into());
    }
    if r.globs.is_some() && events.iter().any(|k| *k != EventKind::Commit) {
        return Err("`globs` only work with `events = [\"commit\"]` (other events carry no files)".into());
    }
    Ok(Skill {
        xp: r.xp.unwrap_or(DEFAULT_SKILL_XP),
        globs: glob_set("globs", r.globs.clone())?,
        repos: glob_set("repos", r.repos.clone())?,
        glob_patterns: r.globs,
        repo_patterns: r.repos,
        id: r.id,
        name: r.name,
        events,
        provider: r.provider,
        claude_only,
    })
}

impl Skill {
    /// The one agent whose sessions this skill counts, if it is limited to one.
    pub fn session_provider(&self) -> Option<&str> {
        self.provider.as_deref().or((!self.claude_only.is_empty()).then_some(CLAUDE))
    }

    pub fn matches(&self, ev: &Event) -> bool {
        if !self.events.contains(&ev.kind) {
            return false;
        }
        let provider = ev.data["provider"].as_str();
        if self.provider.as_deref().is_some_and(|p| provider != Some(p))
            || self.claude_only.contains(&ev.kind) && provider != Some(CLAUDE)
        {
            return false;
        }
        if let Some(repos) = &self.repos {
            if !ev.repo.as_deref().is_some_and(|r| repos.is_match(r)) {
                return false;
            }
        }
        match &self.globs {
            None => true,
            Some(globs) => ev.data["files"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|f| f["path"].as_str().or(f.as_str()))
                .any(|p| globs.is_match(p)),
        }
    }
}

impl Skill {
    /// Lines (added, removed) in this skill's files across commit events' `data`, lockfiles
    /// left out. None for a skill without `globs`: it has no files of its own to count.
    pub fn lines<'a>(&self, commits: impl IntoIterator<Item = &'a serde_json::Value>) -> Option<(u64, u64)> {
        let globs = self.globs.as_ref()?;
        let mut total = (0, 0);
        for f in commits.into_iter().flat_map(|d| d["files"].as_array().into_iter().flatten()) {
            let Some(path) = f["path"].as_str() else { continue };
            if globs.is_match(path) && !is_lockfile(path) {
                total.0 += f["added"].as_u64().unwrap_or(0);
                total.1 += f["removed"].as_u64().unwrap_or(0);
            }
        }
        Some(total)
    }
}

#[derive(Debug, Clone)]
pub struct SkillError {
    pub file: PathBuf,
    pub message: String,
}

/// Load every `*.toml` in `dir` (sorted by filename). A missing dir means no skills.
/// Bad files are skipped and reported; on duplicate ids the first wins.
pub fn load_dir(dir: &Path) -> (Vec<Skill>, Vec<SkillError>) {
    let mut skills: Vec<Skill> = Vec::new();
    let mut errors = Vec::new();
    let mut files: Vec<PathBuf> = match std::fs::read_dir(dir) {
        Ok(rd) => rd
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.is_file() && p.extension().is_some_and(|x| x == "toml"))
            .collect(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return (skills, errors),
        Err(e) => {
            errors.push(SkillError { file: dir.to_path_buf(), message: e.to_string() });
            return (skills, errors);
        }
    };
    files.sort();
    for file in files {
        let parsed = std::fs::read_to_string(&file).map_err(|e| e.to_string()).and_then(|t| parse_skill(&t));
        match parsed {
            Ok(s) if skills.iter().any(|x| x.id == s.id) => {
                errors.push(SkillError { message: format!("duplicate id `{}`", s.id), file })
            }
            Ok(s) => skills.push(s),
            Err(message) => errors.push(SkillError { file, message }),
        }
    }
    (skills, errors)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::Source;
    use serde_json::json;

    fn commit(repo: &str, paths: &[&str]) -> Event {
        let files: Vec<_> = paths.iter().map(|p| json!({ "path": p, "added": 1, "removed": 0 })).collect();
        Event::new(EventKind::Commit, Source::Git, Some(repo.into()), json!({ "files": files }))
    }

    const TS: &str = r#"
id = "typescript"
name = "TypeScript"
globs = ["*.ts", "*.tsx"]
"#;

    #[test]
    fn globs_match_any_file_in_any_folder() {
        let s = parse_skill(TS).unwrap();
        assert_eq!((s.xp, s.events.clone()), (DEFAULT_SKILL_XP, vec![EventKind::Commit]));
        assert_eq!((s.glob_patterns.clone(), s.repo_patterns.clone()), (Some(vec!["*.ts".into(), "*.tsx".into()]), None));
        assert!(s.matches(&commit("C:/w/app", &["README.md", "src/ui/App.TSX"])));
        assert!(!s.matches(&commit("C:/w/app", &["README.md", "src/main.rs"])));
        assert!(!s.matches(&commit("C:/w/app", &[])));
        let push = Event::new(EventKind::Push, Source::Git, Some("C:/w/app".into()), json!({}));
        assert!(!s.matches(&push));
    }

    fn session_end(provider: &str) -> Event {
        Event::new(EventKind::AgentSessionEnd, Source::Agent, None, json!({ "provider": provider }))
    }

    #[test]
    fn provider_and_legacy_names_pick_the_agent() {
        let claude = parse_skill("id = \"c\"\nname = \"C\"\nevents = [\"agent_session_end\"]\nprovider = \"claude\"").unwrap();
        assert!(claude.matches(&session_end("claude")));
        assert!(!claude.matches(&session_end("codex")));
        let legacy = parse_skill("id = \"c\"\nname = \"C\"\nevents = [\"claude_session_end\"]").unwrap();
        assert_eq!(legacy.events, vec![EventKind::AgentSessionEnd]);
        assert!(legacy.matches(&session_end("claude")));
        assert!(!legacy.matches(&session_end("codex")));
        let any = parse_skill("id = \"a\"\nname = \"A\"\nevents = [\"agent_session_end\"]").unwrap();
        assert!(any.matches(&session_end("codex")));
        let err = parse_skill("id = \"a\"\nname = \"A\"\nprovider = \"codex\"").unwrap_err();
        assert!(err.contains("provider"), "{err}");
    }

    #[test]
    fn lines_count_matching_files_without_lockfiles() {
        let cfg = parse_skill("id = \"config\"
name = \"Config\"
globs = [\"*.json\", \"*.toml\"]
").unwrap();
        let f = |p: &str, a: u64, r: u64| json!({ "path": p, "added": a, "removed": r });
        let a = json!({ "files": [f("Cargo.toml", 3, 1), f("web/package-lock.json", 900, 400), f("src/main.rs", 50, 5)] });
        let b = json!({ "files": [f("C:\\w\\PACKAGE-LOCK.JSON", 7, 7), f("app.json", 10, 0), { "path": "bin.json" }] });
        assert_eq!(cfg.lines([&a, &b]), Some((13, 1)), "lockfiles skipped, missing counts are 0");
        assert_eq!(cfg.lines([]), Some((0, 0)));
        let review = parse_skill("id = \"review\"
name = \"Review\"
events = [\"review_submitted\"]
").unwrap();
        assert_eq!(review.lines([&a]), None, "no globs, no lines");
    }

    #[test]
    fn event_only_and_repo_skills() {
        let review = parse_skill("id = \"review\"\nname = \"Code Review\"\nevents = [\"review_submitted\"]\nxp = 25\n").unwrap();
        let ev = Event::new(EventKind::ReviewSubmitted, Source::Github, Some("octo/widgets".into()), json!({}));
        assert!(review.matches(&ev));
        assert_eq!(review.xp, 25);
        assert!(!review.matches(&commit("octo/widgets", &["a.ts"])));

        let repo = parse_skill("id = \"rpg\"\nname = \"RPG Dev\"\nrepos = [\"**/rpg\"]\n").unwrap();
        assert!(repo.matches(&commit("C:/Users/me/rpg", &["x"])));
        assert!(!repo.matches(&commit("C:/Users/me/other", &["x"])));
    }

    #[test]
    fn invalid_skills_are_rejected() {
        for bad in [
            "id = \"a\"\nname = \"A\"\nglobs = [\"*.ts\"]\nevents = [\"pr_merged\"]\n",
            "id = \"a\"\nname = \"A\"\nglobs = []\n",
            "id = \"a\"\nname = \"A\"\nevents = []\n",
            "id = \"a\"\nname = \"A\"\nglobs = [\"[\"]\n",
            "id = \"a\"\nname = \"A\"\nglob = [\"*.ts\"]\n", // typo'd field
            "name = \"A\"\n",
        ] {
            assert!(parse_skill(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn load_dir_skips_bad_and_duplicates() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("a.toml"), TS).unwrap();
        std::fs::write(tmp.path().join("b.toml"), TS).unwrap();
        std::fs::write(tmp.path().join("c.toml"), "nope").unwrap();
        std::fs::write(tmp.path().join("d.txt"), TS).unwrap();
        let (skills, errors) = load_dir(tmp.path());
        assert_eq!(skills.len(), 1);
        assert_eq!(errors.len(), 2);
        let (none, errs) = load_dir(&tmp.path().join("missing"));
        assert!(none.is_empty() && errs.is_empty());
    }

    #[test]
    fn starter_skills_parse() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/skills");
        let (skills, errors) = load_dir(&dir);
        assert!(errors.is_empty(), "{errors:?}");
        assert!(skills.len() >= 10, "{}", skills.len());
    }
}
