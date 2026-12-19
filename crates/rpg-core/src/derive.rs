//! Fields derived from stored history, attached to an event before it is stored.

use crate::event::{Event, EventKind};
use crate::store::Store;
use anyhow::Result;
use chrono::Duration;

/// A session start older than this with no end is considered abandoned, not concurrent.
pub const STALE_SESSION_HOURS: i64 = 12;

fn session_id(ev: &Event) -> Option<&str> {
    ev.data.get("session_id").and_then(|v| v.as_str())
}

/// Return false to discard an unmatched or duplicate agent end before it can affect rules.
pub fn derive(store: &Store, ev: &mut Event) -> Result<bool> {
    match ev.kind {
        EventKind::ClaudeSessionEnd | EventKind::AgentSessionEnd => {
            let agent = ev.kind == EventKind::AgentSessionEnd;
            let Some(sid) = session_id(ev) else { return Ok(!agent) };
            let starts = if agent {
                let Some(provider) = ev.data["provider"].as_str() else { return Ok(false) };
                store.agent_starts(provider, sid, ev.ts)?
            } else {
                store.session_starts(sid)?.into_iter().filter(|s| s.ts <= ev.ts).collect()
            };
            if starts.is_empty() {
                return Ok(!agent);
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
        EventKind::ClaudeSessionStart => {
            let since = ev.ts - Duration::hours(STALE_SESSION_HOURS);
            let events = store.events_of(
                &[EventKind::ClaudeSessionStart, EventKind::ClaudeSessionEnd],
                Some(since),
            )?;
            let ended: std::collections::HashSet<&str> = events
                .iter()
                .filter(|e| e.kind == EventKind::ClaudeSessionEnd && e.id != ev.id)
                .filter_map(session_id)
                .collect();
            // A resumed session has several starts under one id: count it once, and not at all
            // when it is the session this event starts.
            let this = session_id(ev);
            let mut seen = std::collections::HashSet::new();
            let open = events
                .iter()
                .filter(|e| e.kind == EventKind::ClaudeSessionStart && e.id != ev.id && e.ts <= ev.ts)
                .filter(|e| match session_id(e) {
                    None => true,
                    Some(s) => Some(s) != this && !ended.contains(s) && seen.insert(s),
                })
                .count() as u64
                + 1;
            if let Some(obj) = ev.data.as_object_mut() {
                obj.insert("open_sessions".into(), serde_json::json!(open));
            }
        }
        _ => {}
    }
    Ok(true)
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
            source: Source::Claude,
            repo: None,
            backfill: false,
            data: serde_json::json!({"session_id": sid}),
        }
    }
    use EventKind::{ClaudeSessionEnd as End, ClaudeSessionStart as Start};

    #[test]
    fn end_gets_minutes() {
        let s = Store::open_in_memory().unwrap();
        s.insert_event(&mk("a", Start, 10, 0, "x")).unwrap();
        let mut e = mk("b", End, 13, 30, "x");
        derive(&s, &mut e).unwrap();
        assert_eq!(e.data["session_minutes"].as_f64(), Some(210.0));
    }

    #[test]
    fn end_without_start_has_no_minutes() {
        let s = Store::open_in_memory().unwrap();
        let mut e = mk("b", End, 13, 30, "x");
        derive(&s, &mut e).unwrap();
        assert!(e.data.get("session_minutes").is_none());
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
