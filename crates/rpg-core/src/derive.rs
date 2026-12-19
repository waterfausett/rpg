//! Fields derived from stored history, attached to an event before it is stored.

use crate::event::{Event, EventKind};
use crate::store::Store;
use anyhow::Result;
use chrono::Duration;
use std::collections::HashMap;

/// A session start older than this with no end is considered abandoned, not concurrent.
pub const STALE_SESSION_HOURS: i64 = 12;

fn session_id(ev: &Event) -> Option<&str> {
    ev.data.get("session_id").and_then(|v| v.as_str())
}

fn provider(ev: &Event) -> Option<&str> {
    ev.data.get("provider").and_then(|v| v.as_str())
}

/// Attach derived fields to `ev`. `Ok(Some(reason))` means discard it before it is stored or
/// can affect rules: a session end with no start in the current launch, or a duplicate end.
pub fn derive(store: &Store, ev: &mut Event) -> Result<Option<String>> {
    match ev.kind {
        EventKind::AgentSessionEnd => {
            let (Some(provider), Some(sid)) = (provider(ev), session_id(ev)) else {
                return Ok(Some("session end without a provider or session id".into()));
            };
            let starts = store.agent_starts(provider, sid, ev.ts)?;
            if starts.is_empty() {
                return Ok(Some(format!("{provider} session {sid} ended with no start since its last end")));
            }
            let source = |s: &Event| s.data.get("source").and_then(|v| v.as_str()).map(str::to_string);
            // The clock runs from the latest launch: a resume restarts it, a compaction doesn't.
            let clock = starts
                .iter()
                .rev()
                .find(|s| source(s).as_deref() != Some("compact"))
                .unwrap_or(&starts[0]);
            let minutes = (ev.ts - clock.ts).num_milliseconds() as f64 / 60_000.0;
            // Starts stored before `source` was recorded can't say why they fired; more than
            // one of them is taken as a resume.
            let resumed = starts.iter().any(|s| source(s).as_deref() == Some("resume"))
                || starts.len() > 1 && starts.iter().any(|s| source(s).is_none());
            if let Some(obj) = ev.data.as_object_mut() {
                obj.insert("session_minutes".into(), serde_json::json!(minutes));
                obj.insert("resumed".into(), serde_json::json!(resumed));
            }
        }
        EventKind::AgentSessionStart => {
            let since = ev.ts - Duration::hours(STALE_SESSION_HOURS);
            let events = store.events_of(&[EventKind::AgentSessionStart, EventKind::AgentSessionEnd], Some(since))?;
            // Each other session's state after its latest event up to this one. A resumed
            // session has several starts under one id and counts once; this event's own
            // session doesn't count as another. A start without an id is its own session.
            let this = session_id(ev).map(|s| (provider(ev).unwrap_or_default(), s));
            let mut open: HashMap<(&str, &str), bool> = HashMap::new();
            let mut anonymous = 0u64;
            for e in events.iter().filter(|e| e.id != ev.id && e.ts <= ev.ts) {
                match session_id(e) {
                    None => anonymous += u64::from(e.kind == EventKind::AgentSessionStart),
                    Some(s) => {
                        let key = (provider(e).unwrap_or_default(), s);
                        if Some(key) != this {
                            open.insert(key, e.kind == EventKind::AgentSessionStart);
                        }
                    }
                }
            }
            let n = open.values().filter(|o| **o).count() as u64 + anonymous + 1;
            if let Some(obj) = ev.data.as_object_mut() {
                obj.insert("open_sessions".into(), serde_json::json!(n));
            }
        }
        _ => {}
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::Source;
    use chrono::{TimeZone, Utc};

    fn mk(id: &str, kind: EventKind, h: u32, m: u32, sid: &str) -> Event {
        Event {
            id: id.into(),
            kind,
            ts: Utc.with_ymd_and_hms(2026, 3, 2, h, m, 0).unwrap(),
            source: Source::Agent,
            repo: None,
            backfill: false,
            data: serde_json::json!({"provider": "claude", "session_id": sid}),
        }
    }
    use EventKind::{AgentSessionEnd as End, AgentSessionStart as Start};

    #[test]
    fn end_gets_minutes() {
        let s = Store::open_in_memory().unwrap();
        s.insert_event(&mk("a", Start, 10, 0, "x")).unwrap();
        let mut e = mk("b", End, 13, 30, "x");
        derive(&s, &mut e).unwrap();
        assert_eq!(e.data["session_minutes"].as_f64(), Some(210.0));
    }

    #[test]
    fn end_without_start_is_dropped_with_a_reason() {
        let s = Store::open_in_memory().unwrap();
        let mut e = mk("b", End, 13, 30, "x");
        let why = derive(&s, &mut e).unwrap().expect("dropped");
        assert!(why.contains("claude session x"), "{why}");
        let mut bare = mk("c", End, 13, 30, "x");
        bare.data = serde_json::json!({"provider": "claude"});
        assert!(derive(&s, &mut bare).unwrap().is_some());
    }

    fn codex(mut e: Event) -> Event {
        e.data["provider"] = serde_json::json!("codex");
        e
    }

    #[test]
    fn providers_pair_separately() {
        let s = Store::open_in_memory().unwrap();
        s.insert_event(&codex(mk("a", Start, 10, 0, "x"))).unwrap();
        let mut claude_end = mk("b", End, 11, 0, "x");
        assert!(derive(&s, &mut claude_end).unwrap().is_some(), "a Codex start doesn't open a Claude session");
        let mut codex_end = codex(mk("c", End, 11, 0, "x"));
        assert_eq!(derive(&s, &mut codex_end).unwrap(), None);
        assert_eq!(codex_end.data["session_minutes"].as_f64(), Some(60.0));
    }

    #[test]
    fn an_end_needs_a_start_in_the_current_launch() {
        let s = Store::open_in_memory().unwrap();
        s.insert_event(&mk("a", Start, 10, 0, "x")).unwrap();
        s.insert_event(&mk("b", End, 11, 0, "x")).unwrap();
        let mut again = mk("c", End, 12, 0, "x");
        assert!(derive(&s, &mut again).unwrap().is_some(), "a duplicate end");
        s.insert_event(&with_source(mk("r", Start, 13, 0, "x"), "resume")).unwrap();
        let mut resumed = mk("d", End, 13, 15, "x");
        assert_eq!(derive(&s, &mut resumed).unwrap(), None);
        assert_eq!(resumed.data["session_minutes"].as_f64(), Some(15.0));
        assert_eq!(resumed.data["resumed"], true);
    }

    #[test]
    fn open_sessions_counts_every_provider() {
        let s = Store::open_in_memory().unwrap();
        s.insert_event(&mk("a", Start, 9, 0, "a")).unwrap();
        s.insert_event(&codex(mk("b", Start, 9, 10, "a"))).unwrap();
        let mut c = codex(mk("c", Start, 9, 20, "c"));
        derive(&s, &mut c).unwrap();
        assert_eq!(c.data["open_sessions"].as_u64(), Some(3), "same id, different providers");
        // A session that ended and was resumed is open again.
        s.insert_event(&mk("ea", End, 9, 30, "a")).unwrap();
        s.insert_event(&with_source(mk("ra", Start, 9, 35, "a"), "resume")).unwrap();
        let mut d = mk("d", Start, 9, 40, "d");
        derive(&s, &mut d).unwrap();
        assert_eq!(d.data["open_sessions"].as_u64(), Some(3));
    }

    #[test]
    fn open_sessions_counts_concurrent() {
        let s = Store::open_in_memory().unwrap();
        s.insert_event(&mk("a", Start, 9, 0, "a")).unwrap();
        s.insert_event(&mk("b", Start, 9, 10, "b")).unwrap();
        let mut c = mk("c", Start, 9, 20, "c");
        derive(&s, &mut c).unwrap();
        assert_eq!(c.data["open_sessions"].as_u64(), Some(3));
        s.insert_event(&c).unwrap();
        s.insert_event(&mk("ea", End, 9, 30, "a")).unwrap();
        let mut d = mk("d", Start, 9, 40, "d");
        derive(&s, &mut d).unwrap();
        assert_eq!(d.data["open_sessions"].as_u64(), Some(3));
    }

    fn with_source(mut e: Event, source: &str) -> Event {
        e.data["source"] = serde_json::json!(source);
        e
    }

    #[test]
    fn fresh_session_is_not_resumed() {
        let s = Store::open_in_memory().unwrap();
        s.insert_event(&with_source(mk("a", Start, 10, 0, "x"), "startup")).unwrap();
        s.insert_event(&with_source(mk("c", Start, 11, 0, "x"), "compact")).unwrap();
        let mut e = mk("b", End, 12, 0, "x");
        derive(&s, &mut e).unwrap();
        assert_eq!(e.data["session_minutes"].as_f64(), Some(120.0), "compaction doesn't restart the clock");
        assert_eq!(e.data["resumed"], false);
    }

    #[test]
    fn resume_restarts_clock_and_marks_resumed() {
        let s = Store::open_in_memory().unwrap();
        s.insert_event(&with_source(mk("a", Start, 1, 0, "x"), "startup")).unwrap();
        s.insert_event(&with_source(mk("r", Start, 13, 0, "x"), "resume")).unwrap();
        s.insert_event(&with_source(mk("c", Start, 13, 20, "x"), "compact")).unwrap();
        let mut e = mk("b", End, 13, 30, "x");
        derive(&s, &mut e).unwrap();
        assert_eq!(e.data["session_minutes"].as_f64(), Some(30.0));
        assert_eq!(e.data["resumed"], true);
    }

    #[test]
    fn legacy_repeated_starts_count_as_resumed() {
        let s = Store::open_in_memory().unwrap();
        s.insert_event(&mk("a", Start, 1, 0, "x")).unwrap();
        s.insert_event(&mk("r", Start, 13, 0, "x")).unwrap();
        let mut e = mk("b", End, 13, 0, "x");
        derive(&s, &mut e).unwrap();
        assert_eq!(e.data["session_minutes"].as_f64(), Some(0.0));
        assert_eq!(e.data["resumed"], true);
        // A single legacy start is a plain session.
        let s = Store::open_in_memory().unwrap();
        s.insert_event(&mk("a", Start, 13, 0, "x")).unwrap();
        let mut e = mk("b", End, 13, 0, "x");
        derive(&s, &mut e).unwrap();
        assert_eq!(e.data["resumed"], false);
    }

    #[test]
    fn resumed_session_counts_once_as_open() {
        let s = Store::open_in_memory().unwrap();
        s.insert_event(&mk("a1", Start, 9, 0, "a")).unwrap();
        s.insert_event(&mk("a2", Start, 9, 10, "a")).unwrap();
        let mut b = mk("b", Start, 9, 20, "b");
        derive(&s, &mut b).unwrap();
        assert_eq!(b.data["open_sessions"].as_u64(), Some(2));
        // Resuming `a` again doesn't count `a`'s earlier starts as other sessions.
        let mut a3 = mk("a3", Start, 9, 30, "a");
        derive(&s, &mut a3).unwrap();
        assert_eq!(a3.data["open_sessions"].as_u64(), Some(1));
    }

    #[test]
    fn stale_start_not_open() {
        let s = Store::open_in_memory().unwrap();
        s.insert_event(&mk("a", Start, 1, 0, "a")).unwrap();
        let mut b = mk("b", Start, 14, 0, "b");
        derive(&s, &mut b).unwrap();
        assert_eq!(b.data["open_sessions"].as_u64(), Some(1));
    }
}
