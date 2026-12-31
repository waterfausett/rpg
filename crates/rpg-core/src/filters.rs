//! Event filters: typed conditions on one event, all of which must match.
use crate::event::{Event, EventKind};
use crate::skills::glob_set;
use chrono::{DateTime, Datelike, FixedOffset, Timelike, Weekday};
use globset::GlobSet;
use regex::{Regex, RegexBuilder};
use serde::Deserialize;
use std::collections::{BTreeMap, HashSet};

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct RawLines {
    pub min: Option<u64>,
    pub max: Option<u64>,
    pub min_delete_ratio: Option<f64>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RawHours {
    pub start: u32,
    pub end: u32,
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct RawRange {
    pub min: Option<f64>,
    pub max: Option<f64>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RawMin {
    pub min: u64,
}

#[derive(Debug, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct RawFilter {
    pub message: Option<String>,
    pub title: Option<String>,
    pub hash: Option<String>,
    pub branch: Option<Vec<String>>,
    pub repo: Option<Vec<String>>,
    pub files_any: Option<Vec<String>>,
    pub files_only: Option<Vec<String>>,
    pub min_files: Option<u64>,
    pub max_files: Option<u64>,
    pub min_extensions: Option<u32>,
    pub lines: Option<RawLines>,
    pub hash_palindrome: Option<usize>,
    pub weekdays: Option<Vec<String>>,
    pub hours: Option<RawHours>,
    pub time: Option<String>,
    pub dates: Option<Vec<String>>,
    pub pr_open_minutes: Option<RawRange>,
    pub provider: Option<String>,
    pub session_minutes: Option<RawRange>,
    pub steps: Option<RawRange>,
    pub screen_minutes: Option<RawRange>,
    pub unlocks: Option<RawRange>,
    pub first_use: Option<RawRange>,
    pub last_use: Option<RawRange>,
    pub category_minutes: Option<BTreeMap<String, RawRange>>,
    pub calls: Option<RawRange>,
    pub call_minutes: Option<RawRange>,
    pub call_seconds: Option<RawRange>,
    pub missed: Option<RawRange>,
    pub sleep_minutes: Option<RawRange>,
    pub bedtime: Option<RawRange>,
    pub wake: Option<RawRange>,
    pub break_minutes: Option<RawRange>,
    pub first_pickup: Option<RawRange>,
    pub late_minutes: Option<RawRange>,
    pub photos: Option<RawRange>,
    pub workout_minutes: Option<RawRange>,
    pub data_mb: Option<RawRange>,
    pub mobile_mb: Option<RawRange>,
    pub distance_km: Option<RawRange>,
    /// Workout types (`running`, `cycling`, ...), globs.
    pub workout: Option<Vec<String>>,
    pub device_minutes: Option<RawRange>,
    /// Device tags (`car`, `headphones`, ...), globs.
    pub device: Option<Vec<String>>,
    pub visit_minutes: Option<RawRange>,
    /// Place tags (`home`, `work`, ...), globs.
    pub place: Option<Vec<String>>,
    pub battery_min: Option<RawRange>,
    pub charges: Option<RawRange>,
    pub move_minutes: Option<RawRange>,
    /// Ways of moving (`walking`, `running`, `cycling`, `driving`), globs.
    pub motion: Option<Vec<String>>,
    pub resumed: Option<bool>,
    pub message_length: Option<RawRange>,
    pub open_sessions: Option<RawMin>,
    pub chain: Option<RawRange>,
    /// Minutes from accepting a quest to finishing or failing it.
    pub quest_minutes: Option<RawRange>,
    pub quest: Option<Vec<String>>,
    /// Matches when this inner filter does not (see `Filter::not`).
    pub not: Option<Box<RawFilter>>,
}

/// Compiled filter. The default matches everything.
#[derive(Debug, Clone, Default)]
pub struct Filter {
    message: Option<Regex>,
    title: Option<Regex>,
    hash: Option<Regex>,
    branch: Option<Branches>,
    repo: Option<GlobSet>,
    files_any: Option<GlobSet>,
    files_only: Option<GlobSet>,
    min_files: Option<u64>,
    max_files: Option<u64>,
    min_extensions: Option<u32>,
    lines: Option<RawLines>,
    hash_palindrome: Option<usize>,
    weekdays: Option<Vec<Weekday>>,
    hours: Option<(u32, u32)>,
    time: Option<(u32, u32)>,
    dates: Option<Vec<(u32, u32)>>,
    pr_open_minutes: Option<RawRange>,
    provider: Option<String>,
    session_minutes: Option<RawRange>,
    steps: Option<RawRange>,
    /// Phone-day number fields (`screen_minutes`, `calls`, ...): `(data key, range)`.
    phone: Vec<(&'static str, RawRange)>,
    category_minutes: Option<BTreeMap<String, RawRange>>,
    resumed: Option<bool>,
    message_length: Option<RawRange>,
    open_sessions: Option<u64>,
    chain: Option<RawRange>,
    quest: Option<GlobSet>,
    workout: Option<GlobSet>,
    device: Option<GlobSet>,
    place: Option<GlobSet>,
    motion: Option<GlobSet>,
    /// Matches when the inner filter doesn't. Like every other condition it needs the fields it
    /// reads: an event without them matches neither the filter nor its `not`.
    not: Option<Box<Filter>>,
    /// Session kinds that only match Claude's sessions: set by [`Filter::claude_only`] for kinds
    /// named by a legacy `claude_session_*` alias, never written in a filter.
    claude_only: Vec<EventKind>,
}

/// `branch` globs. A `!` prefix excludes: a branch matches when it matches no exclusion and
/// either one of the other globs or, with only exclusions, anything.
#[derive(Debug, Clone)]
struct Branches {
    include: Option<GlobSet>,
    exclude: Option<GlobSet>,
}

impl Branches {
    fn new(patterns: Option<Vec<String>>) -> Result<Option<Branches>, String> {
        let Some(patterns) = patterns else { return Ok(None) };
        if patterns.is_empty() {
            return Err("`branch` is empty (leave it out to match everything)".into());
        }
        let (mut include, mut exclude) = (Vec::new(), Vec::new());
        for p in patterns {
            match p.strip_prefix('!') {
                Some("") => return Err("bad branch pattern `!`: nothing after `!`".into()),
                Some(rest) => exclude.push(rest.to_string()),
                None => include.push(p),
            }
        }
        let some = |v: Vec<String>| (!v.is_empty()).then_some(v);
        Ok(Some(Branches { include: glob_set("branch", some(include))?, exclude: glob_set("branch", some(exclude))? }))
    }

    fn is_match(&self, b: &str) -> bool {
        self.include.as_ref().is_none_or(|g| g.is_match(b)) && !self.exclude.as_ref().is_some_and(|g| g.is_match(b))
    }
}

fn regex(field: &str, p: Option<String>) -> Result<Option<Regex>, String> {
    let Some(p) = p else { return Ok(None) };
    RegexBuilder::new(&p)
        .case_insensitive(true)
        .build()
        .map(Some)
        .map_err(|e| format!("bad {field} regex `{p}`: {e}"))
}

fn weekday(s: &str) -> Result<Weekday, String> {
    Ok(match s.to_ascii_lowercase().as_str() {
        "mon" => Weekday::Mon,
        "tue" => Weekday::Tue,
        "wed" => Weekday::Wed,
        "thu" => Weekday::Thu,
        "fri" => Weekday::Fri,
        "sat" => Weekday::Sat,
        "sun" => Weekday::Sun,
        _ => return Err(format!("bad weekdays entry `{s}` (use mon..sun)")),
    })
}

/// Parse `A<sep>B` as two numbers with `A <= a_max` and `B <= b_max`.
fn pair(field: &str, s: &str, sep: char, a_max: u32, b_max: u32) -> Result<(u32, u32), String> {
    let bad = || format!("bad {field} value `{s}`");
    let (a, b) = s.split_once(sep).ok_or_else(bad)?;
    let (a, b): (u32, u32) = (a.parse().map_err(|_| bad())?, b.parse().map_err(|_| bad())?);
    if a > a_max || b > b_max {
        return Err(bad());
    }
    Ok((a, b))
}

impl TryFrom<RawFilter> for Filter {
    type Error = String;

    fn try_from(r: RawFilter) -> Result<Filter, String> {
        let weekdays = match r.weekdays {
            None => None,
            Some(v) if v.is_empty() => return Err("`weekdays` is empty".into()),
            Some(v) => Some(v.iter().map(|s| weekday(s)).collect::<Result<Vec<_>, _>>()?),
        };
        if let Some(h) = &r.hours {
            if h.start > 24 || h.end > 24 {
                return Err(format!("bad hours {}..{} (must be 0..=24)", h.start, h.end));
            }
        }
        let dates = match r.dates {
            None => None,
            Some(v) if v.is_empty() => return Err("`dates` is empty".into()),
            Some(v) => Some(
                v.iter()
                    .map(|s| {
                        let (m, d) = pair("dates", s, '-', 12, 31)?;
                        // 2024 is a leap year, so 02-29 is accepted.
                        if chrono::NaiveDate::from_ymd_opt(2024, m, d).is_none() {
                            return Err(format!("bad dates value `{s}`"));
                        }
                        Ok((m, d))
                    })
                    .collect::<Result<Vec<_>, String>>()?,
            ),
        };
        let not = match r.not {
            None => None,
            Some(inner) => {
                let inner = Filter::try_from(*inner).map_err(|e| format!("`not`: {e}"))?;
                if inner.is_empty() {
                    return Err("`not` is empty (it would never match)".into());
                }
                Some(Box::new(inner))
            }
        };
        Ok(Filter {
            message: regex("message", r.message)?,
            title: regex("title", r.title)?,
            hash: regex("hash", r.hash)?,
            branch: Branches::new(r.branch)?,
            repo: glob_set("repo", r.repo)?,
            files_any: glob_set("files_any", r.files_any)?,
            files_only: glob_set("files_only", r.files_only)?,
            min_files: r.min_files,
            max_files: r.max_files,
            min_extensions: r.min_extensions,
            lines: r.lines,
            hash_palindrome: r.hash_palindrome,
            weekdays,
            hours: r.hours.map(|h| (h.start, h.end)),
            time: r.time.map(|s| pair("time", &s, ':', 23, 59)).transpose()?,
            dates,
            pr_open_minutes: r.pr_open_minutes,
            provider: r.provider,
            session_minutes: r.session_minutes,
            steps: r.steps,
            phone: [
                ("screen_minutes", r.screen_minutes),
                ("unlocks", r.unlocks),
                ("first_use", r.first_use),
                ("last_use", r.last_use),
                ("calls", r.calls),
                ("call_minutes", r.call_minutes),
                ("call_seconds", r.call_seconds),
                ("missed", r.missed),
                ("sleep_minutes", r.sleep_minutes),
                ("bedtime", r.bedtime),
                ("wake", r.wake),
                ("break_minutes", r.break_minutes),
                ("first_pickup", r.first_pickup),
                ("late_minutes", r.late_minutes),
                ("photos", r.photos),
                ("workout_minutes", r.workout_minutes),
                ("distance_km", r.distance_km),
                ("device_minutes", r.device_minutes),
                ("data_mb", r.data_mb),
                ("mobile_mb", r.mobile_mb),
                ("visit_minutes", r.visit_minutes),
                ("battery_min", r.battery_min),
                ("charges", r.charges),
                ("move_minutes", r.move_minutes),
                ("quest_minutes", r.quest_minutes),
            ]
            .into_iter()
            .filter_map(|(k, r)| Some((k, r?)))
            .collect(),
            category_minutes: match r.category_minutes {
                Some(m) if m.is_empty() => return Err("`category_minutes` is empty (leave it out to match everything)".into()),
                m => m,
            },
            resumed: r.resumed,
            message_length: r.message_length,
            open_sessions: r.open_sessions.map(|o| o.min),
            chain: r.chain,
            quest: glob_set("quest", r.quest)?,
            workout: glob_set("workout", r.workout)?,
            device: glob_set("device", r.device)?,
            place: glob_set("place", r.place)?,
            motion: glob_set("motion", r.motion)?,
            not,
            claude_only: Vec::new(),
        })
    }
}

fn in_range(r: &RawRange, v: f64) -> bool {
    r.min.is_none_or(|m| v >= m) && r.max.is_none_or(|m| v <= m)
}

fn file_paths(ev: &Event) -> Vec<&str> {
    ev.data["files"]
        .as_array()
        .map(|a| a.iter().filter_map(|f| f["path"].as_str()).collect())
        .unwrap_or_default()
}

fn extension(path: &str) -> Option<String> {
    let name = path.rsplit(['/', '\\']).next()?;
    let (stem, ext) = name.rsplit_once('.')?;
    (!stem.is_empty() && !ext.is_empty()).then(|| ext.to_lowercase())
}

fn data_time(ev: &Event, key: &str) -> Option<DateTime<FixedOffset>> {
    DateTime::parse_from_rfc3339(ev.data[key].as_str()?).ok()
}

impl Filter {
    /// True for the default filter, which matches everything.
    fn is_empty(&self) -> bool {
        let Filter {
            message,
            title,
            hash,
            branch,
            repo,
            files_any,
            files_only,
            min_files,
            max_files,
            min_extensions,
            lines,
            hash_palindrome,
            weekdays,
            hours,
            time,
            dates,
            pr_open_minutes,
            provider,
            session_minutes,
            steps,
            phone,
            category_minutes,
            resumed,
            message_length,
            open_sessions,
            chain,
            quest,
            workout,
            device,
            place,
            motion,
            not,
            claude_only,
        } = self;
        message.is_none()
            && title.is_none()
            && hash.is_none()
            && branch.is_none()
            && repo.is_none()
            && files_any.is_none()
            && files_only.is_none()
            && min_files.is_none()
            && max_files.is_none()
            && min_extensions.is_none()
            && lines.is_none()
            && hash_palindrome.is_none()
            && weekdays.is_none()
            && hours.is_none()
            && time.is_none()
            && dates.is_none()
            && pr_open_minutes.is_none()
            && provider.is_none()
            && session_minutes.is_none()
            && steps.is_none()
            && phone.is_empty()
            && category_minutes.is_none()
            && resumed.is_none()
            && message_length.is_none()
            && open_sessions.is_none()
            && chain.is_none()
            && quest.is_none()
            && workout.is_none()
            && device.is_none()
            && place.is_none()
            && motion.is_none()
            && not.is_none()
            && claude_only.is_empty()
    }

    /// Limit events of `kinds` to Claude's sessions (see [`crate::event::resolve_kinds`]).
    pub fn claude_only(mut self, kinds: Vec<EventKind>) -> Filter {
        self.claude_only = kinds;
        self
    }

    fn wants_files(&self) -> bool {
        self.files_any.is_some()
            || self.files_only.is_some()
            || self.min_files.is_some()
            || self.max_files.is_some()
            || self.min_extensions.is_some()
    }

    /// Whether `ev` has every field this filter reads, so a non-match is a real "no" and not
    /// missing data. Time conditions read `ts` and always apply.
    fn has_fields(&self, ev: &Event) -> bool {
        let data = &ev.data;
        let text = |k: &str| data[k].is_string();
        let num = |k: &str| data[k].is_number();
        let lines_keys = match ev.kind {
            EventKind::Commit => Some(("lines_added", "lines_removed")),
            EventKind::PrOpened | EventKind::PrMerged => Some(("additions", "deletions")),
            _ => None,
        };
        let branch_kind = matches!(ev.kind, EventKind::Commit | EventKind::MergeConflictResolved | EventKind::Push);
        (self.message.is_none() && self.message_length.is_none() || text("message"))
            && (self.title.is_none() || text("title"))
            && (self.hash.is_none() && self.hash_palindrome.is_none() || text("hash"))
            && (self.branch.is_none() || branch_kind && text("branch"))
            && (self.repo.is_none() || ev.repo.is_some())
            && (!self.wants_files() || data["files"].is_array())
            && (self.lines.is_none() || lines_keys.is_some_and(|(a, r)| num(a) && num(r)))
            && (self.provider.is_none() || text("provider"))
            && (self.session_minutes.is_none() || num("session_minutes"))
            && (self.steps.is_none() || num("steps"))
            && self.phone.iter().all(|(k, _)| num(k))
            && (self.category_minutes.is_none() || data["categories"].is_object())
            && (self.resumed.is_none() || data["resumed"].is_boolean())
            && (self.chain.is_none() || num("chain"))
            && (self.quest.is_none() || text("quest_id"))
            && (self.workout.is_none() || text("workout"))
            && (self.device.is_none() || text("device"))
            && (self.place.is_none() || text("place"))
            && (self.motion.is_none() || text("motion"))
            && (self.open_sessions.is_none() || num("open_sessions"))
            && (self.pr_open_minutes.is_none()
                || data_time(ev, "created_at").is_some() && data_time(ev, "merged_at").is_some())
            && self.not.as_ref().is_none_or(|n| n.has_fields(ev))
    }

    /// Whether a total in `data` is already above one of this filter's `max`es (`steps`, the
    /// phone-day numbers, `category_minutes`). For a record still being added to, whose
    /// numbers only grow: once over, it can't match any more.
    pub fn over_max(&self, data: &serde_json::Value) -> bool {
        let over = |r: &RawRange, v: Option<f64>| r.max.zip(v).is_some_and(|(m, v)| v > m);
        self.steps.as_ref().is_some_and(|r| over(r, data["steps"].as_f64()))
            || self.phone.iter().any(|(k, r)| over(r, data[*k].as_f64()))
            || self.category_minutes.as_ref().is_some_and(|cats| {
                cats.iter().any(|(c, r)| over(r, data["categories"].get(c).and_then(|v| v.as_f64())))
            })
    }

    pub fn matches(&self, ev: &Event, tz: FixedOffset) -> bool {
        let data = &ev.data;
        let text = |k: &str| data[k].as_str();

        for (re, key) in [(&self.message, "message"), (&self.title, "title"), (&self.hash, "hash")] {
            if let Some(re) = re {
                if !text(key).is_some_and(|m| re.is_match(m)) {
                    return false;
                }
            }
        }
        if let Some(g) = &self.branch {
            let ok = matches!(ev.kind, EventKind::Commit | EventKind::MergeConflictResolved | EventKind::Push) && text("branch").is_some_and(|b| g.is_match(b));
            if !ok {
                return false;
            }
        }
        if let Some(g) = &self.repo {
            if !ev.repo.as_deref().is_some_and(|r| g.is_match(r)) {
                return false;
            }
        }
        if self.wants_files() {
            if !data["files"].is_array() {
                return false;
            }
            let paths = file_paths(ev);
            if let Some(g) = &self.files_any {
                if !paths.iter().any(|p| g.is_match(p)) {
                    return false;
                }
            }
            if let Some(g) = &self.files_only {
                if paths.is_empty() || !paths.iter().all(|p| g.is_match(p)) {
                    return false;
                }
            }
            let n = paths.len() as u64;
            if self.min_files.is_some_and(|m| n < m) || self.max_files.is_some_and(|m| n > m) {
                return false;
            }
            if let Some(m) = self.min_extensions {
                let exts: HashSet<String> = paths.iter().filter_map(|p| extension(p)).collect();
                if (exts.len() as u32) < m {
                    return false;
                }
            }
        }
        if let Some(l) = &self.lines {
            let (a_key, r_key) = match ev.kind {
                EventKind::Commit => ("lines_added", "lines_removed"),
                EventKind::PrOpened | EventKind::PrMerged => ("additions", "deletions"),
                _ => return false,
            };
            let (Some(added), Some(removed)) = (data[a_key].as_u64(), data[r_key].as_u64()) else {
                return false;
            };
            let total = added + removed;
            let ok = l.min.is_none_or(|m| total >= m)
                && l.max.is_none_or(|m| total <= m)
                && l.min_delete_ratio.is_none_or(|m| total > 0 && removed as f64 / total as f64 >= m);
            if !ok {
                return false;
            }
        }
        if let Some(n) = self.hash_palindrome {
            let ok = n > 0 && text("hash").and_then(|h| h.get(..n)).is_some_and(|p| p.chars().eq(p.chars().rev()));
            if !ok {
                return false;
            }
        }
        if let Some(r) = &self.message_length {
            if !text("message").is_some_and(|m| in_range(r, m.chars().count() as f64)) {
                return false;
            }
        }
        if let Some(provider) = &self.provider {
            if data["provider"].as_str() != Some(provider.as_str()) {
                return false;
            }
        }
        if self.claude_only.contains(&ev.kind) && data["provider"].as_str() != Some(crate::event::CLAUDE) {
            return false;
        }
        if let Some(r) = &self.session_minutes {
            if !data["session_minutes"].as_f64().is_some_and(|v| in_range(r, v)) {
                return false;
            }
        }
        if let Some(r) = &self.steps {
            if !data["steps"].as_f64().is_some_and(|v| in_range(r, v)) {
                return false;
            }
        }
        for (k, r) in &self.phone {
            if !data[*k].as_f64().is_some_and(|v| in_range(r, v)) {
                return false;
            }
        }
        if let Some(cats) = &self.category_minutes {
            // A category with no use that day is 0 minutes, as long as the day has categories at all.
            let Some(have) = data["categories"].as_object() else { return false };
            if !cats.iter().all(|(c, r)| in_range(r, have.get(c).and_then(|v| v.as_f64()).unwrap_or(0.0))) {
                return false;
            }
        }
        if let Some(want) = self.resumed {
            if data["resumed"].as_bool() != Some(want) {
                return false;
            }
        }
        if let Some(r) = &self.chain {
            if !data["chain"].as_f64().is_some_and(|v| in_range(r, v)) {
                return false;
            }
        }
        if let Some(g) = &self.quest {
            if !text("quest_id").is_some_and(|q| g.is_match(q)) {
                return false;
            }
        }
        if let Some(g) = &self.workout {
            if !text("workout").is_some_and(|w| g.is_match(w)) {
                return false;
            }
        }
        if let Some(g) = &self.device {
            if !text("device").is_some_and(|d| g.is_match(d)) {
                return false;
            }
        }
        if let Some(g) = &self.place {
            if !text("place").is_some_and(|p| g.is_match(p)) {
                return false;
            }
        }
        if let Some(g) = &self.motion {
            if !text("motion").is_some_and(|m| g.is_match(m)) {
                return false;
            }
        }
        if let Some(min) = self.open_sessions {
            if data["open_sessions"].as_u64().is_none_or(|v| v < min) {
                return false;
            }
        }
        if let Some(r) = &self.pr_open_minutes {
            let ok = match (data_time(ev, "created_at"), data_time(ev, "merged_at")) {
                (Some(c), Some(m)) => in_range(r, (m - c).num_seconds() as f64 / 60.0),
                _ => false,
            };
            if !ok {
                return false;
            }
        }

        let local = ev.ts.with_timezone(&tz);
        if let Some(w) = &self.weekdays {
            if !w.contains(&local.weekday()) {
                return false;
            }
        }
        if let Some((start, end)) = self.hours {
            let h = local.hour();
            let inside = if start <= end { h >= start && h < end } else { h >= start || h < end };
            if !inside {
                return false;
            }
        }
        if let Some(t) = self.time {
            if (local.hour(), local.minute()) != t {
                return false;
            }
        }
        if let Some(d) = &self.dates {
            if !d.contains(&(local.month(), local.day())) {
                return false;
            }
        }
        if let Some(n) = &self.not {
            if !n.has_fields(ev) || n.matches(ev, tz) {
                return false;
            }
        }
        true
    }

    /// Reject filters that can never match one of the rule's trigger kinds.
    pub fn kinds_ok(&self, kinds: &[EventKind]) -> Result<(), String> {
        use EventKind::*;
        let commit_only =
            self.message.is_some() || self.hash.is_some() || self.hash_palindrome.is_some() || self.message_length.is_some();
        let has = |k: &str| self.phone.iter().any(|(p, _)| *p == k);
        let screen = has("screen_minutes") || has("unlocks") || has("first_use") || has("data_mb") || has("mobile_mb") || self.category_minutes.is_some();
        let sleep = has("sleep_minutes") || has("bedtime") || has("wake");
        let checks: [(&str, bool, &[EventKind]); 28] = [
            ("message/hash/message_length", commit_only, &[Commit]),
            ("files_any/files_only/min_files/max_files/min_extensions", self.wants_files(), &[Commit, PrOpened, PrMerged]),
            ("title", self.title.is_some(), &[PrOpened, PrMerged]),
            ("pr_open_minutes", self.pr_open_minutes.is_some(), &[PrMerged]),
            ("provider", self.provider.is_some(), &[AgentSessionStart, AgentSessionEnd]),
            ("session_minutes", self.session_minutes.is_some(), &[AgentSessionEnd]),
            ("resumed", self.resumed.is_some(), &[AgentSessionEnd]),
            ("open_sessions", self.open_sessions.is_some(), &[AgentSessionStart]),
            ("steps", self.steps.is_some(), &[StepsDaily, StepsReached]),
            ("screen_minutes/unlocks/first_use/data_mb/mobile_mb/category_minutes", screen, &[ScreenDaily]),
            ("last_use", has("last_use"), &[ScreenDaily, Night]),
            ("late_minutes", has("late_minutes"), &[Night]),
            ("calls", has("calls"), &[CallsDaily]),
            ("call_minutes", has("call_minutes"), &[CallsDaily, Call]),
            ("call_seconds", has("call_seconds"), &[Call]),
            ("missed", has("missed"), &[CallsDaily]),
            ("break_minutes", has("break_minutes"), &[PhoneBreak]),
            ("first_pickup", has("first_pickup"), &[Morning]),
            ("photos", has("photos"), &[PhotosDaily]),
            ("device/device_minutes", self.device.is_some() || has("device_minutes"), &[DeviceSession]),
            ("place/visit_minutes", self.place.is_some() || has("visit_minutes"), &[Visit]),
            ("battery_min/charges", has("battery_min") || has("charges"), &[BatteryDaily]),
            ("motion/move_minutes", self.motion.is_some() || has("move_minutes"), &[Move]),
            ("workout/workout_minutes/distance_km", self.workout.is_some() || has("workout_minutes") || has("distance_km"), &[Workout]),
            ("sleep_minutes/bedtime/wake", sleep, &[SleepDaily]),
            ("chain", self.chain.is_some(), &[QuestCompleted]),
            ("quest", self.quest.is_some(), &[QuestCompleted, QuestFailed]),
            ("quest_minutes", has("quest_minutes"), &[QuestCompleted, QuestFailed]),
        ];
        for (name, used, ok) in checks {
            if used {
                if let Some(k) = kinds.iter().find(|k| !ok.contains(k)) {
                    return Err(format!("filter `{name}` does not apply to `{}` events", k.as_str()));
                }
            }
        }
        if let Some(n) = &self.not {
            n.kinds_ok(kinds).map_err(|e| format!("`not`: {e}"))?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::Source;
    use chrono::{DateTime, FixedOffset, Utc};
    use serde_json::{json, Value};

    fn filt(toml_src: &str) -> Filter {
        let raw: RawFilter = toml::from_str(toml_src).unwrap();
        Filter::try_from(raw).unwrap()
    }

    fn utc() -> FixedOffset {
        FixedOffset::east_opt(0).unwrap()
    }

    fn ev(kind: EventKind, ts: &str, data: Value) -> Event {
        let mut e = Event::new(kind, Source::Git, Some("octo/w".into()), data);
        e.ts = DateTime::parse_from_rfc3339(ts).unwrap().with_timezone(&Utc);
        e
    }

    fn commit(data: Value) -> Event {
        ev(EventKind::Commit, "2026-01-05T12:00:00Z", data)
    }

    #[test]
    fn message_regex_case_insensitive() {
        let f = filt(r"message = '\bwip\b'");
        assert!(f.matches(&commit(json!({"message": "WIP: stuff"})), utc()));
        assert!(!f.matches(&commit(json!({"message": "wiper"})), utc()));
    }

    #[test]
    fn files_only_needs_all() {
        let f = filt("files_only = ['*.md']");
        let files = |ps: &[&str]| commit(json!({"files": ps.iter().map(|p| json!({"path": p, "added": 1, "removed": 0})).collect::<Vec<_>>()}));
        assert!(f.matches(&files(&["README.md", "docs/a.md"]), utc()));
        assert!(!f.matches(&files(&["README.md", "a.rs"]), utc()));
        assert!(!f.matches(&files(&[]), utc()));
    }

    #[test]
    fn min_extensions_counts_distinct() {
        let files = |ps: &[&str]| commit(json!({"files": ps.iter().map(|p| json!({"path": p})).collect::<Vec<_>>()}));
        let e = files(&["a.rs", "b.rs", "c.ts", "d.md", "e.toml", "Makefile"]);
        assert!(filt("min_extensions = 4").matches(&e, utc()));
        assert!(!filt("min_extensions = 5").matches(&e, utc()));
    }

    #[test]
    fn hash_palindrome() {
        let f = filt("hash_palindrome = 6");
        assert!(f.matches(&commit(json!({"hash": "abccbaxyz"})), utc()));
        assert!(!f.matches(&commit(json!({"hash": "abcdefxyz"})), utc()));
    }

    #[test]
    fn time_exact() {
        let f = filt("time = '13:37'");
        assert!(f.matches(&ev(EventKind::Commit, "2026-01-05T13:37:59Z", json!({})), utc()));
        assert!(!f.matches(&ev(EventKind::Commit, "2026-01-05T13:38:00Z", json!({})), utc()));
    }

    #[test]
    fn weekdays_local() {
        // 2026-01-04 is a Sunday; 04:30 UTC is Saturday 23:30 at UTC-5.
        let e = ev(EventKind::Commit, "2026-01-04T04:30:00Z", json!({}));
        let f = filt("weekdays = ['sat']");
        assert!(f.matches(&e, FixedOffset::west_opt(5 * 3600).unwrap()));
        assert!(!f.matches(&e, utc()));
    }

    #[test]
    fn dates_mm_dd() {
        let f = filt("dates = ['02-29']");
        assert!(f.matches(&ev(EventKind::Commit, "2028-02-29T10:00:00Z", json!({})), utc()));
        assert!(!f.matches(&ev(EventKind::Commit, "2028-03-01T10:00:00Z", json!({})), utc()));
    }

    #[test]
    fn pr_open_minutes_range() {
        let e = ev(
            EventKind::PrMerged,
            "2026-01-05T10:09:00Z",
            json!({"created_at": "2026-01-05T10:00:00Z", "merged_at": "2026-01-05T10:09:00Z"}),
        );
        assert!(filt("pr_open_minutes = {max = 10}").matches(&e, utc()));
        assert!(!filt("pr_open_minutes = {min = 10}").matches(&e, utc()));
    }

    #[test]
    fn provider_selects_one_agent_for_session_rules() {
        let f = filt("provider = 'codex'\nsession_minutes = {min = 2}");
        assert!(f.kinds_ok(&[EventKind::AgentSessionEnd]).is_ok());
        assert!(f.kinds_ok(&[EventKind::AgentSessionStart]).is_err());
        let end = |id: &str| ev(EventKind::AgentSessionEnd, "2026-01-05T10:00:00Z",
            json!({"provider": id, "session_minutes": 3}));
        assert!(f.matches(&end("codex"), utc()));
        assert!(!f.matches(&end("other"), utc()));
    }

    #[test]
    fn claude_only_limits_just_its_kinds() {
        let f = Filter::default().claude_only(vec![EventKind::AgentSessionEnd]);
        let end = |p: &str| ev(EventKind::AgentSessionEnd, "2026-01-05T10:00:00Z", json!({"provider": p}));
        assert!(f.matches(&end("claude"), utc()));
        assert!(!f.matches(&end("codex"), utc()));
        assert!(!f.matches(&ev(EventKind::AgentSessionEnd, "2026-01-05T10:00:00Z", json!({})), utc()));
        let start = ev(EventKind::AgentSessionStart, "2026-01-05T10:00:00Z", json!({"provider": "codex"}));
        assert!(f.matches(&start, utc()), "other kinds are unaffected");
        assert!(f.matches(&commit(json!({})), utc()));
    }

    #[test]
    fn resumed_flag() {
        let e = |v: Value| ev(EventKind::AgentSessionEnd, "2026-01-05T10:00:00Z", v);
        assert!(filt("resumed = false").matches(&e(json!({"resumed": false})), utc()));
        assert!(!filt("resumed = false").matches(&e(json!({"resumed": true})), utc()));
        assert!(filt("resumed = true").matches(&e(json!({"resumed": true})), utc()));
        assert!(!filt("resumed = false").matches(&e(json!({})), utc()));
        assert!(filt("resumed = true").kinds_ok(&[EventKind::AgentSessionStart]).is_err());
    }

    #[test]
    fn missing_field_never_matches() {
        assert!(!filt("message = '.'").matches(&commit(json!({})), utc()));
        let e = ev(EventKind::AgentSessionEnd, "2026-01-05T10:00:00Z", json!({}));
        assert!(!filt("session_minutes = {min = 0}").matches(&e, utc()));
    }

    #[test]
    fn lines_branch_repo_and_length() {
        let e = commit(json!({"lines_added": 10, "lines_removed": 90, "branch": "feat/x", "message": "héllo"}));
        assert!(filt("lines = {min = 100, min_delete_ratio = 0.8}").matches(&e, utc()));
        assert!(!filt("lines = {max = 50}").matches(&e, utc()));
        assert!(filt("branch = ['feat/*']").matches(&e, utc()));
        assert!(!filt("branch = ['main']").matches(&e, utc()));
        assert!(filt("repo = ['octo/*']").matches(&e, utc()));
        assert!(filt("message_length = {min = 5, max = 5}").matches(&e, utc()));
    }

    #[test]
    fn branch_exclusions() {
        let on = |b: &str| commit(json!({"branch": b}));
        let not_default = filt("branch = ['!main', '!master']");
        assert!(not_default.matches(&on("feat/x"), utc()));
        assert!(!not_default.matches(&on("main"), utc()));
        assert!(!not_default.matches(&on("MASTER"), utc()));
        // No branch field: still no match, exclusions or not.
        assert!(!not_default.matches(&commit(json!({})), utc()));
        // Mixed: inside `feat/*`, but not `feat/old-*`.
        let mixed = filt("branch = ['feat/*', '!feat/old-*']");
        assert!(mixed.matches(&on("feat/new"), utc()));
        assert!(!mixed.matches(&on("feat/old-x"), utc()));
        assert!(!mixed.matches(&on("fix/y"), utc()));
        let bare: RawFilter = toml::from_str("branch = ['!']").unwrap();
        assert!(Filter::try_from(bare).unwrap_err().contains("`!`"));
    }

    #[test]
    fn files_conditions_need_files_field() {
        let none = commit(json!({}));
        for src in ["max_files = 5", "min_files = 0", "min_extensions = 0"] {
            assert!(!filt(src).matches(&none, utc()), "{src}");
        }
        assert!(filt("max_files = 5").matches(&commit(json!({"files": []})), utc()));
    }

    #[test]
    fn lines_needs_count_fields() {
        let f = filt("lines = {max = 100}");
        assert!(!f.matches(&commit(json!({})), utc()));
        assert!(!f.matches(&commit(json!({"lines_added": 3})), utc()));
        assert!(!f.matches(&ev(EventKind::PrOpened, "2026-01-05T12:00:00Z", json!({"lines_added": 3, "lines_removed": 1})), utc()));
        assert!(f.matches(&ev(EventKind::PrOpened, "2026-01-05T12:00:00Z", json!({"additions": 3, "deletions": 1})), utc()));
    }

    #[test]
    fn hours_wrap_and_open_sessions() {
        let night = ev(EventKind::AgentSessionStart, "2026-01-05T23:00:00Z", json!({"open_sessions": 3}));
        assert!(filt("hours = {start = 22, end = 4}").matches(&night, utc()));
        assert!(filt("open_sessions = {min = 3}").matches(&night, utc()));
        assert!(!filt("open_sessions = {min = 4}").matches(&night, utc()));
    }

    #[test]
    fn malformed_values_are_errors() {
        for src in [
            "message = '('",
            "time = '25:00'",
            "dates = ['13-40']",
            "weekdays = ['funday']",
            "hours = {start = 1, end = 25}",
            "files_any = ['[']",
        ] {
            let raw: RawFilter = toml::from_str(src).unwrap();
            assert!(Filter::try_from(raw).is_err(), "{src}");
        }
    }

    #[test]
    fn kinds_ok_rejects_message_on_review() {
        let f = filt("message = 'x'");
        assert!(f.kinds_ok(&[EventKind::Commit]).is_ok());
        assert!(f.kinds_ok(&[EventKind::Commit, EventKind::ReviewSubmitted]).is_err());
        assert!(filt("pr_open_minutes = {max = 5}").kinds_ok(&[EventKind::PrOpened]).is_err());
        assert!(filt("title = 'x'").kinds_ok(&[EventKind::PrOpened, EventKind::PrMerged]).is_ok());
        assert!(Filter::default().kinds_ok(&[EventKind::ReviewSubmitted]).is_ok());
    }

    fn with_files(kind: EventKind, ps: &[&str]) -> Event {
        ev(kind, "2026-01-05T12:00:00Z", json!({"files": ps.iter().map(|p| json!({"path": p})).collect::<Vec<_>>()}))
    }

    const UNTESTED: &str = "files_any = ['src/**']
not = { files_any = ['tests/**', '*.test.*'] }";

    #[test]
    fn not_inverts_the_inner_filter() {
        let f = filt(UNTESTED);
        assert!(f.matches(&with_files(EventKind::Commit, &["src/a.rs"]), utc()));
        assert!(!f.matches(&with_files(EventKind::Commit, &["src/a.rs", "tests/a.rs"]), utc()));
        assert!(!f.matches(&with_files(EventKind::Commit, &["src/a.rs", "web/b.test.ts"]), utc()));
        assert!(!f.matches(&with_files(EventKind::Commit, &["docs/a.md"]), utc()));
        assert!(f.matches(&with_files(EventKind::PrOpened, &["src/a.rs"]), utc()));
        assert!(!f.matches(&with_files(EventKind::PrMerged, &["src/a.rs", "tests/a.rs"]), utc()));
        let pr = |title: &str| ev(EventKind::PrOpened, "2026-01-05T12:00:00Z", json!({"title": title}));
        let not_wip = filt("not = { title = '^wip' }");
        assert!(not_wip.matches(&pr("Add x"), utc()));
        assert!(!not_wip.matches(&pr("WIP x"), utc()));
        // 2026-01-05 is a Monday.
        assert!(!filt("not = { weekdays = ['mon'] }").matches(&commit(json!({})), utc()));
        assert!(filt("not = { weekdays = ['tue'] }").matches(&commit(json!({})), utc()));
    }

    #[test]
    fn not_never_matches_missing_fields() {
        let f = filt("not = { files_any = ['tests/**'] }");
        assert!(!f.matches(&commit(json!({})), utc()));
        assert!(f.matches(&commit(json!({"files": []})), utc()));
        assert!(!filt("not = { title = 'x' }").matches(&commit(json!({})), utc()));
        let push = ev(EventKind::Push, "2026-01-05T12:00:00Z", json!({}));
        assert!(!filt("not = { lines = { min = 10 } }").matches(&push, utc()));
        assert!(!filt("not = { branch = ['main'] }").matches(&push, utc()));
        // `not not` is the filter again, and still needs its fields.
        let twice = filt("not = { not = { title = 'x' } }");
        let pr = |data: Value| ev(EventKind::PrOpened, "2026-01-05T12:00:00Z", data);
        assert!(twice.matches(&pr(json!({"title": "x"})), utc()));
        assert!(!twice.matches(&pr(json!({"title": "y"})), utc()));
        assert!(!twice.matches(&pr(json!({})), utc()));
    }

    #[test]
    fn not_is_validated() {
        let err = |src: &str| Filter::try_from(toml::from_str::<RawFilter>(src).unwrap()).unwrap_err();
        assert!(err("not = {}").contains("`not` is empty"));
        assert!(err("not = { not = {} }").starts_with("`not`: `not` is empty"));
        assert!(err("not = { files_any = ['['] }").starts_with("`not`: bad"));
        assert!(toml::from_str::<RawFilter>("not = { bogus = 1 }").is_err());
        let kinds = filt("not = { message = 'x' }").kinds_ok(&[EventKind::PrOpened]).unwrap_err();
        assert!(kinds.starts_with("`not`: filter `message"), "{kinds}");
        assert!(filt(UNTESTED).kinds_ok(&[EventKind::Commit, EventKind::PrOpened, EventKind::PrMerged]).is_ok());
        assert!(filt(UNTESTED).kinds_ok(&[EventKind::Push]).is_err());
    }

    #[test]
    fn steps_range() {
        let day = |steps| ev(EventKind::StepsDaily, "2026-01-05T23:59:59Z", json!({"date": "2026-01-05", "steps": steps}));
        let f = filt("steps = { min = 10000 }");
        assert!(f.matches(&day(10000), utc()));
        assert!(!f.matches(&day(9999), utc()));
        assert!(!f.matches(&ev(EventKind::StepsDaily, "2026-01-05T23:59:59Z", json!({})), utc()));
        assert!(f.kinds_ok(&[EventKind::StepsDaily]).is_ok());
        assert!(f.kinds_ok(&[EventKind::Commit]).is_err());
    }

    #[test]
    fn phone_day_ranges() {
        let day = |d: Value| ev(EventKind::ScreenDaily, "2026-01-05T23:59:59Z", d);
        let f = filt("screen_minutes = { max = 120 }\nlast_use = { max = 23 }");
        assert!(f.matches(&day(json!({"screen_minutes": 95, "last_use": 22.5})), utc()));
        assert!(!f.matches(&day(json!({"screen_minutes": 95, "last_use": 23.25})), utc()));
        assert!(!f.matches(&day(json!({"screen_minutes": 121, "last_use": 20.0})), utc()));
        assert!(!f.matches(&day(json!({"screen_minutes": 0})), utc()), "no use: no last_use, never matches");
        assert!(f.kinds_ok(&[EventKind::ScreenDaily]).is_ok());
        assert!(f.kinds_ok(&[EventKind::CallsDaily]).is_err());

        let calls = filt("call_minutes = { min = 30 }");
        let c = |m| ev(EventKind::CallsDaily, "2026-01-05T23:59:59Z", json!({"calls": 2, "call_minutes": m}));
        assert!(calls.matches(&c(45), utc()));
        assert!(!calls.matches(&c(10), utc()));
        assert!(calls.kinds_ok(&[EventKind::CallsDaily]).is_ok());
        assert!(calls.kinds_ok(&[EventKind::ScreenDaily]).is_err());
    }

    #[test]
    fn live_phone_kinds() {
        let reached = filt("steps = { min = 10000, max = 10000 }");
        let r = |s| ev(EventKind::StepsReached, "2026-01-05T15:00:00Z", json!({"date": "2026-01-05", "steps": s}));
        assert!(reached.matches(&r(10000), utc()) && !reached.matches(&r(12500), utc()));
        assert!(reached.kinds_ok(&[EventKind::StepsDaily, EventKind::StepsReached]).is_ok());
        let long = filt("call_minutes = { min = 60 }");
        assert!(long.kinds_ok(&[EventKind::Call]).is_ok() && long.kinds_ok(&[EventKind::CallsDaily]).is_ok());
        assert!(filt("calls = { min = 1 }").kinds_ok(&[EventKind::Call]).is_err(), "a call has no `calls`");
        assert!(filt("break_minutes = { min = 180 }").kinds_ok(&[EventKind::PhoneBreak]).is_ok());
        let morning = filt("first_pickup = { min = 7 }");
        assert!(morning.matches(&ev(EventKind::Morning, "2026-01-05T15:00:00Z", json!({"first_pickup": 7.25})), utc()));
        assert!(morning.kinds_ok(&[EventKind::ScreenDaily]).is_err());
        let night = filt("late_minutes = { max = 0 }");
        let n = |m| ev(EventKind::Night, "2026-01-06T10:00:00Z", json!({"late_minutes": m}));
        assert!(night.matches(&n(0), utc()) && !night.matches(&n(1), utc()));
        assert!(night.kinds_ok(&[EventKind::Night]).is_ok() && night.kinds_ok(&[EventKind::ScreenDaily]).is_err());
        assert!(filt("last_use = { max = 22.5 }").kinds_ok(&[EventKind::Night, EventKind::ScreenDaily]).is_ok());
        let photos = filt("photos = { min = 1 }");
        let p = |n| ev(EventKind::PhotosDaily, "2026-01-05T23:59:59Z", json!({"photos": n}));
        assert!(photos.matches(&p(3), utc()) && !photos.matches(&p(0), utc()));
        assert!(photos.kinds_ok(&[EventKind::PhotosDaily]).is_ok() && photos.kinds_ok(&[EventKind::Photo]).is_err());
    }

    #[test]
    fn sleep_ranges() {
        let night = |m, bed| ev(EventKind::SleepDaily, "2026-01-05T23:59:59Z", json!({"sleep_minutes": m, "bedtime": bed, "wake": 7.0}));
        let f = filt("sleep_minutes = { min = 420 }\nbedtime = { max = 23.5 }");
        assert!(f.matches(&night(450, 23.0), utc()));
        assert!(!f.matches(&night(450, 24.5), utc()), "00:30 is 24.5");
        assert!(!f.matches(&night(400, 22.0), utc()));
        assert!(f.kinds_ok(&[EventKind::SleepDaily]).is_ok());
        assert!(f.kinds_ok(&[EventKind::StepsDaily]).is_err());
    }

    #[test]
    fn category_minutes_treats_unused_categories_as_zero() {
        let day = |d: Value| ev(EventKind::ScreenDaily, "2026-01-05T23:59:59Z", d);
        let over = |f: &str, data: Value| filt(f).over_max(&data);
        assert!(over("screen_minutes = { max = 150 }", json!({ "screen_minutes": 151 })));
        assert!(!over("screen_minutes = { max = 150 }", json!({ "screen_minutes": 150 })));
        assert!(!over("screen_minutes = { min = 150 }", json!({ "screen_minutes": 500 })), "only maxes");
        assert!(!over("last_use = { max = 22.5 }", json!({})), "nothing yet");
        assert!(over("last_use = { max = 22.5 }", json!({ "last_use": 23.0 })));
        assert!(over("category_minutes = { scroll = { max = 20 } }", json!({ "categories": { "scroll": 21 } })));
        assert!(!over("category_minutes = { scroll = { max = 20 } }", json!({ "categories": { "game": 90 } })));
        assert!(over("steps = { max = 3000 }", json!({ "steps": 3001 })));

        let f = filt("category_minutes = { social = { max = 30 }, game = { min = 1 } }");
        assert!(f.matches(&day(json!({"categories": {"social": 12, "game": 40}})), utc()));
        assert!(!f.matches(&day(json!({"categories": {"social": 31, "game": 40}})), utc()));
        assert!(!f.matches(&day(json!({"categories": {"social": 5}})), utc()), "no games is 0 minutes");
        assert!(!f.matches(&day(json!({"screen_minutes": 3})), utc()), "no categories at all");
        let raw: RawFilter = toml::from_str("category_minutes = {}").unwrap();
        assert!(Filter::try_from(raw).is_err());
    }

    #[test]
    fn chain_and_quest_filters() {
        let f = filt("chain = { min = 5 }
quest = [\"ship_*\"]");
        let done = |chain, id| ev(EventKind::QuestCompleted, "2026-01-05T12:00:00Z", json!({"chain": chain, "quest_id": id}));
        assert!(f.matches(&done(5, "ship_it_speedrun"), utc()));
        assert!(!f.matches(&done(4, "ship_it_speedrun"), utc()));
        assert!(!f.matches(&done(9, "hot_streak"), utc()));
        assert!(filt("quest = [\"*\"]").kinds_ok(&[EventKind::QuestFailed]).is_ok());
        assert!(filt("chain = { min = 2 }").kinds_ok(&[EventKind::QuestFailed]).is_err());
        assert!(filt("chain = { min = 2 }").kinds_ok(&[EventKind::Commit]).is_err());
    }
}
