//! Loot events: stored like any event, with the rules they trigger run into the caller's outcome.
use crate::config::Config;
use crate::engine::{apply_rules, Outcome};
use crate::event::{Event, EventKind, Source};
use crate::records;
use crate::rules::Rules;
use crate::store::Store;
use anyhow::Result;
use chrono::{DateTime, FixedOffset, Utc};
use serde_json::Value;

/// Insert a loot event at `at`, update records and run its rules into `out`. Its unlocks add no
/// drop sources (loot events are internal). The caller holds the transaction.
#[allow(clippy::too_many_arguments)]
pub(crate) fn record(
    store: &Store,
    rules: &Rules,
    cfg: &Config,
    kind: EventKind,
    data: Value,
    at: DateTime<Utc>,
    tz: FixedOffset,
    out: &mut Outcome,
) -> Result<Event> {
    let mut ev = Event::new(kind, Source::Loot, None, data);
    ev.ts = at;
    store.insert_event(&ev)?;
    let broken = records::update(store, &ev, tz)?;
    apply_rules(store, rules, cfg, &ev, &[], tz, &broken, out)?;
    out.loot_events.push(ev.clone());
    Ok(ev)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn record_appends_loot_events() {
        let store = Store::open_in_memory().unwrap();
        let tz = FixedOffset::east_opt(0).unwrap();
        let at = Utc::now();
        let mut out = Outcome::default();
        let rules = Rules::default();
        let cfg = Config::default();
        let a = record(&store, &rules, &cfg, EventKind::ItemUsed, json!({ "item_id": "x" }), at, tz, &mut out).unwrap();
        let b = record(&store, &rules, &cfg, EventKind::CurseRevealed, json!({ "item_id": "x" }), at, tz, &mut out).unwrap();
        let ids: Vec<_> = out.loot_events.iter().map(|e| e.id.clone()).collect();
        assert_eq!(ids, [a.id, b.id]);
    }
}
