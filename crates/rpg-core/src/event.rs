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
    ClaudeSessionStart,
    ClaudeSessionEnd,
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
            EventKind::ClaudeSessionStart => "claude_session_start",
            EventKind::ClaudeSessionEnd => "claude_session_end",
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
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    Git,
    Github,
    Claude,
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
    pub fn normalize(&mut self) {
        if let Some(r) = &self.repo {
            self.repo = Some(normalize_repo(r));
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
        let mut e = Event::new(EventKind::Commit, Source::Claude, Some(r"d:\w\x".into()), serde_json::json!({}));
        e.normalize();
        assert_eq!(e.repo.as_deref(), Some("D:/w/x"));
        let mut e = Event::new(EventKind::Commit, Source::Claude, None, serde_json::json!({}));
        e.normalize();
        assert_eq!(e.repo, None);
    }
}
