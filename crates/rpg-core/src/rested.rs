//! Well Rested: a good night's sleep multiplies the next day's exp.
//!
//! A day is well rested when its sleep record (`sleep_daily`, dated the morning the sleep ended)
//! has at least `[xp] well_rested_sleep_minutes` asleep. Without a sleep tracker (no sleep record
//! in the fortnight before), the night before counts instead: a `night` record with no phone use
//! from 11 pm to 4 am. Each event on that local day then earns `[xp] well_rested_multiplier`
//! times its exp, the extra as its own ledger line.

use anyhow::Result;
use chrono::{DateTime, Duration, FixedOffset, NaiveDate, TimeZone, Utc};

use crate::config::Config;
use crate::event::EventKind;
use crate::store::Store;

/// The ledger reason (and exp gain label) for the bonus.
pub const LABEL: &str = "Well Rested";

/// How far back a sleep record means there's a tracker, so the phone-down night doesn't count.
const TRACKER_DAYS: i64 = 14;

fn day_start(day: NaiveDate, tz: FixedOffset) -> DateTime<Utc> {
    let midnight = day.and_hms_opt(0, 0, 0).expect("midnight");
    tz.from_local_datetime(&midnight).single().expect("a fixed offset is unambiguous").with_timezone(&Utc)
}

/// Whether `day` (local, at `tz`) is well rested.
pub fn rested(store: &Store, cfg: &Config, day: NaiveDate, tz: FixedOffset) -> Result<bool> {
    let from = day_start(day, tz);
    let to = from + Duration::days(1);
    if let Some(sleep) = store.events_between(&[EventKind::SleepDaily], from, to)?.first() {
        return Ok(sleep.data["sleep_minutes"].as_u64().unwrap_or(0) >= cfg.xp.well_rested_sleep_minutes);
    }
    if !store.events_between(&[EventKind::SleepDaily], from - Duration::days(TRACKER_DAYS), from)?.is_empty() {
        // A tracker that hasn't sent last night yet.
        return Ok(false);
    }
    // The night ending at 4 am this day.
    Ok(store.events_between(&[EventKind::Night], from, to)?.iter().any(|n| n.data["late_minutes"].as_u64() == Some(0)))
}

/// The day's exp multiplier when it's well rested (and the multiplier is on).
pub fn multiplier(store: &Store, cfg: &Config, day: NaiveDate, tz: FixedOffset) -> Result<Option<f64>> {
    let m = cfg.xp.well_rested_multiplier;
    // NaN counts as off too.
    if m.is_nan() || m <= 1.0 || !rested(store, cfg, day, tz)? {
        return Ok(None);
    }
    Ok(Some(m))
}

/// The bonus for `earned` exp at multiplier `m`.
pub fn bonus(earned: u64, m: f64) -> u64 {
    (earned as f64 * (m - 1.0)).round() as u64
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::{Event, Source};

    fn tz() -> FixedOffset {
        FixedOffset::west_opt(8 * 3600).unwrap()
    }

    fn at(day: &str, h: u32, m: u32, s: u32) -> DateTime<Utc> {
        let d = NaiveDate::parse_from_str(day, "%Y-%m-%d").unwrap();
        tz().from_local_datetime(&d.and_hms_opt(h, m, s).unwrap()).unwrap().with_timezone(&Utc)
    }

    fn put(store: &Store, kind: EventKind, id: &str, ts: DateTime<Utc>, data: serde_json::Value) {
        let mut ev = Event::new(kind, Source::Phone, None, data);
        ev.id = id.into();
        ev.ts = ts;
        assert!(store.insert_event(&ev).unwrap());
    }

    fn day(s: &str) -> NaiveDate {
        NaiveDate::parse_from_str(s, "%Y-%m-%d").unwrap()
    }

    #[test]
    fn enough_sleep_rests_the_day_it_ended() {
        let store = Store::open_in_memory().unwrap();
        let cfg = Config::default();
        put(&store, EventKind::SleepDaily, "sleep-2026-12-02", at("2026-12-02", 23, 59, 59), serde_json::json!({ "sleep_minutes": 430 }));
        put(&store, EventKind::SleepDaily, "sleep-2026-12-03", at("2026-12-03", 23, 59, 59), serde_json::json!({ "sleep_minutes": 360 }));
        assert_eq!(multiplier(&store, &cfg, day("2026-12-02"), tz()).unwrap(), Some(1.25));
        assert_eq!(multiplier(&store, &cfg, day("2026-12-03"), tz()).unwrap(), None, "6h isn't enough");
        // A tracker that hasn't sent the night yet: a phone-down night doesn't stand in.
        put(&store, EventKind::Night, "night-2026-12-03", at("2026-12-04", 4, 0, 0), serde_json::json!({ "late_minutes": 0 }));
        assert_eq!(multiplier(&store, &cfg, day("2026-12-04"), tz()).unwrap(), None);
    }

    #[test]
    fn without_a_tracker_a_phone_down_night_rests_the_next_day() {
        let store = Store::open_in_memory().unwrap();
        let cfg = Config::default();
        put(&store, EventKind::Night, "night-2026-12-01", at("2026-12-02", 4, 0, 0), serde_json::json!({ "late_minutes": 0 }));
        put(&store, EventKind::Night, "night-2026-12-02", at("2026-12-03", 4, 0, 0), serde_json::json!({ "late_minutes": 12, "last_use": 23.4 }));
        assert!(rested(&store, &cfg, day("2026-12-02"), tz()).unwrap());
        assert!(!rested(&store, &cfg, day("2026-12-03"), tz()).unwrap(), "used the phone late");
        assert!(!rested(&store, &cfg, day("2026-12-01"), tz()).unwrap(), "no night recorded");
        let off = Config::parse("[xp]\nwell_rested_multiplier = 1.0\n").unwrap();
        assert_eq!(multiplier(&store, &off, day("2026-12-02"), tz()).unwrap(), None, "1.0 turns it off");
    }

    #[test]
    fn bonus_rounds() {
        assert_eq!(bonus(100, 1.25), 25);
        assert_eq!(bonus(10, 1.25), 3);
        assert_eq!(bonus(1, 1.25), 0);
    }
}
