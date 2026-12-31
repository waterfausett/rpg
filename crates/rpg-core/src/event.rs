use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EventKind {
    Commit,
    /// A commit that concluded a `git merge` which had stopped on conflicts.
    MergeConflictResolved,
    Push,
    PrOpened,
    PrMerged,
    ReviewSubmitted,
    /// A local coding agent's session started; `data.provider` names the agent (`claude`,
    /// `codex`, ...). Before 0.20 Claude Code sessions had their own kinds, still read here.
    #[serde(alias = "claude_session_start")]
    AgentSessionStart,
    #[serde(alias = "claude_session_end")]
    AgentSessionEnd,
    QuestCompleted,
    QuestFailed,
    /// One local day's step total from Health Connect (Android), sent once the day is over.
    StepsDaily,
    /// One local day of screen use from Android's usage stats, sent once the day is over.
    ScreenDaily,
    /// One local day of phone calls from the call log, sent once the day is over.
    CallsDaily,
    /// One night's sleep from Health Connect, dated the morning it ended.
    SleepDaily,
    /// Today's steps crossed a milestone (Android), sent when the phone sees it.
    StepsReached,
    /// One phone call that connected, sent after it ends.
    Call,
    /// A stretch with the screen off during waking hours, sent when the screen comes back on.
    PhoneBreak,
    /// The day's first pickup after 4 am, sent when it happens.
    Morning,
    /// One night of phone use (4 am to 4 am), sent at the 4 am that ends it.
    Night,
    /// One local day of photos taken with the phone's camera, sent once the day is over.
    PhotosDaily,
    /// One photo taken with the phone's camera, at the time it was taken.
    Photo,
    /// One workout (an exercise session from Health Connect), at the time it ended.
    Workout,
    /// One stretch a Bluetooth device the player tagged (car, headphones, ...) was connected,
    /// at the time it disconnected.
    DeviceSession,
    /// One stretch on a Wi-Fi network the player tagged as a place (home, work, ...), at the
    /// time it began (the arrival), sent once it's over.
    Visit,
    /// One local day of battery readings, sent once the day is over.
    BatteryDaily,
    /// One stretch of walking, running, cycling or driving the phone detected, at the time it ended.
    Move,
}

impl EventKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            EventKind::Commit => "commit",
            EventKind::MergeConflictResolved => "merge_conflict_resolved",
            EventKind::Push => "push",
            EventKind::PrOpened => "pr_opened",
            EventKind::PrMerged => "pr_merged",
            EventKind::ReviewSubmitted => "review_submitted",
            EventKind::AgentSessionStart => "agent_session_start",
            EventKind::AgentSessionEnd => "agent_session_end",
            EventKind::QuestCompleted => "quest_completed",
            EventKind::QuestFailed => "quest_failed",
            EventKind::StepsDaily => "steps_daily",
            EventKind::ScreenDaily => "screen_daily",
            EventKind::CallsDaily => "calls_daily",
            EventKind::SleepDaily => "sleep_daily",
            EventKind::StepsReached => "steps_reached",
            EventKind::Call => "call",
            EventKind::PhoneBreak => "phone_break",
            EventKind::Morning => "morning",
            EventKind::Night => "night",
            EventKind::PhotosDaily => "photos_daily",
            EventKind::Photo => "photo",
            EventKind::Workout => "workout",
            EventKind::DeviceSession => "device_session",
            EventKind::Visit => "visit",
            EventKind::BatteryDaily => "battery_daily",
            EventKind::Move => "move",
        }
    }

    /// Internal events the quest engine emits itself.
    pub fn is_quest(self) -> bool {
        matches!(self, EventKind::QuestCompleted | EventKind::QuestFailed)
    }

    pub fn is_session(self) -> bool {
        matches!(self, EventKind::AgentSessionStart | EventKind::AgentSessionEnd)
    }
}

/// The provider id Claude Code sessions are stored under.
pub const CLAUDE: &str = "claude";

/// The pre-0.20 names of Claude Code's session kinds, and the agent kind each now means.
pub const LEGACY_KINDS: [(&str, EventKind); 2] =
    [("claude_session_start", EventKind::AgentSessionStart), ("claude_session_end", EventKind::AgentSessionEnd)];

/// A kind as written in a rule, skill or quest file. The legacy names `claude_session_start`
/// and `claude_session_end` read as the agent kinds, limited to `provider = "claude"`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KindSpec {
    pub kind: EventKind,
    pub claude_only: bool,
}

impl<'de> Deserialize<'de> for KindSpec {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        use serde::de::IntoDeserializer;
        let s = String::deserialize(d)?;
        if let Some((_, kind)) = LEGACY_KINDS.iter().find(|(name, _)| *name == s) {
            return Ok(KindSpec { kind: *kind, claude_only: true });
        }
        let de: serde::de::value::StrDeserializer<D::Error> = s.as_str().into_deserializer();
        Ok(KindSpec { kind: EventKind::deserialize(de)?, claude_only: false })
    }
}

/// The distinct kinds of `specs`, in order, and those of them limited to Claude: named only
/// by a legacy alias. A kind also named plainly matches every provider.
pub fn resolve_kinds(specs: &[KindSpec]) -> (Vec<EventKind>, Vec<EventKind>) {
    let mut kinds: Vec<EventKind> = Vec::new();
    for s in specs {
        if !kinds.contains(&s.kind) {
            kinds.push(s.kind);
        }
    }
    let claude_only = kinds
        .iter()
        .copied()
        .filter(|k| specs.iter().filter(|s| s.kind == *k).all(|s| s.claude_only))
        .collect();
    (kinds, claude_only)
}

/// A provider id as shown to the player: `Claude`, `Codex`, else the id itself.
pub fn provider_name(provider: &str) -> &str {
    match provider {
        CLAUDE => "Claude",
        "codex" => "Codex",
        other => other,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    Git,
    Github,
    /// Local agent hooks. Claude Code sessions stored before 0.20 said `claude`.
    #[serde(alias = "claude")]
    Agent,
    Quest,
    Health,
    /// The phone itself: usage stats, the call log, photos, Bluetooth, Wi-Fi, the battery and motion.
    Phone,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Event {
    pub id: String,
    pub kind: EventKind,
    pub ts: DateTime<Utc>,
    pub source: Source,
    pub repo: Option<String>,
    #[serde(default)]
    pub backfill: bool,
    pub data: serde_json::Value,
}

impl Event {
    /// New event with a fresh ULID id and the current time.
    pub fn new(kind: EventKind, source: Source, repo: Option<String>, data: serde_json::Value) -> Event {
        Event {
            id: ulid::Ulid::new().to_string(),
            kind,
            ts: Utc::now(),
            source,
            repo,
            backfill: false,
            data,
        }
    }

    /// Put `repo` in canonical form (see [`normalize_repo`]) so events from different
    /// sources agree on what "the same repo" is.
    ///
    /// Also upgrades a session event written before 0.20 (as `claude_session_*`, read as the
    /// agent kind): one without a `provider` was Claude Code's.
    pub fn normalize(&mut self) {
        if let Some(r) = &self.repo {
            self.repo = Some(normalize_repo(r));
        }
        if self.kind.is_session() && self.data.get("provider").is_none() {
            if let Some(obj) = self.data.as_object_mut() {
                obj.insert("provider".into(), serde_json::json!(CLAUDE));
            }
        }
    }
}

/// Canonical form of a repo key. Windows paths (`C:\x`, `c:/x`, `\\server\share`) get forward
/// slashes, an upper-case drive letter and no trailing slash, so git (`C:/x`) and Claude Code
/// (`C:\x`) name the same folder the same way. Anything else (`owner/name`, POSIX paths) only
/// loses a trailing slash.
pub fn normalize_repo(repo: &str) -> String {
    let b = repo.as_bytes();
    let drive = b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':';
    let mut s = if drive || repo.starts_with("\\\\") { repo.replace('\\', "/") } else { repo.to_string() };
    if drive {
        s[..1].make_ascii_uppercase();
    }
    let keep = if drive { 3 } else { 1 }; // `C:/` and `/` are roots.
    while s.len() > keep && s.ends_with('/') {
        s.pop();
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_paths_from_git_and_claude_agree() {
        let git = normalize_repo("C:/Users/me/rpg");
        assert_eq!(git, "C:/Users/me/rpg");
        assert_eq!(normalize_repo(r"C:\Users\me\rpg"), git);
        assert_eq!(normalize_repo(r"c:\Users\me\rpg\"), git);
        assert_eq!(normalize_repo("c:/Users/me/rpg/"), git);
    }

    #[test]
    fn roots_unc_and_non_paths() {
        assert_eq!(normalize_repo(r"c:\"), "C:/");
        assert_eq!(normalize_repo(r"\\server\share\repo"), "//server/share/repo");
        assert_eq!(normalize_repo("octo/widgets"), "octo/widgets");
        assert_eq!(normalize_repo("/home/me/rpg/"), "/home/me/rpg");
        assert_eq!(normalize_repo("/"), "/");
        assert_eq!(normalize_repo(""), "");
    }

    #[test]
    fn normalize_event() {
        let mut e = Event::new(EventKind::Commit, Source::Agent, Some(r"d:\w\x".into()), serde_json::json!({}));
        e.normalize();
        assert_eq!(e.repo.as_deref(), Some("D:/w/x"));
        let mut e = Event::new(EventKind::Commit, Source::Agent, None, serde_json::json!({}));
        e.normalize();
        assert_eq!(e.repo, None);
    }

    #[test]
    fn legacy_claude_event_reads_as_an_agent_session() {
        let raw = r#"{"id":"x","kind":"claude_session_end","ts":"2026-01-01T00:00:00Z","source":"claude",
            "repo":null,"data":{"session_id":"s"}}"#;
        let mut e: Event = serde_json::from_str(raw).unwrap();
        assert_eq!((e.kind, e.source), (EventKind::AgentSessionEnd, Source::Agent));
        e.normalize();
        assert_eq!(e.data["provider"], CLAUDE);
        let mut codex = e.clone();
        codex.data["provider"] = serde_json::json!("codex");
        codex.normalize();
        assert_eq!(codex.data["provider"], "codex", "a provider is kept");
        assert_eq!(serde_json::to_value(&e).unwrap()["kind"], "agent_session_end");
    }

    #[test]
    fn legacy_kind_names_resolve_to_claude_only() {
        let specs: Vec<KindSpec> = serde_json::from_str(r#"["commit","claude_session_end","agent_session_start"]"#).unwrap();
        let (kinds, claude) = resolve_kinds(&specs);
        assert_eq!(kinds, vec![EventKind::Commit, EventKind::AgentSessionEnd, EventKind::AgentSessionStart]);
        assert_eq!(claude, vec![EventKind::AgentSessionEnd]);
        let both: Vec<KindSpec> = serde_json::from_str(r#"["claude_session_end","agent_session_end"]"#).unwrap();
        assert_eq!(resolve_kinds(&both), (vec![EventKind::AgentSessionEnd], vec![]), "a plain name wins");
        assert!(serde_json::from_str::<KindSpec>(r#""bogus""#).is_err());
    }
}
