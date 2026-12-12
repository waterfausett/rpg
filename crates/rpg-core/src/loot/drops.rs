//! Loot box drops from achievements and quest completions.
use super::def::{Effect, ItemDef};
use super::effects::equipped_effects;
use super::record::record;
use crate::config::Config;
use crate::engine::{finish, in_tx, DropFrom, DropSource, Outcome};
use crate::event::{Event, EventKind};
use crate::rules::{Rules, Tier};
use crate::store::Store;
use anyhow::Result;
use chrono::{DateTime, FixedOffset, Utc};
use serde_json::json;

/// The chance a `tier` source drops a box: the configured chance plus equipped `loot_luck`,
/// clamped to 0..=1.
pub fn chance(store: &Store, rules: &Rules, cfg: &Config, from: DropFrom, tier: Tier) -> Result<f64> {
    chance_with(store, &rules.items, cfg, from, tier)
}

/// [`chance`], with the item definitions given directly.
pub fn chance_with(store: &Store, items: &[ItemDef], cfg: &Config, from: DropFrom, tier: Tier) -> Result<f64> {
    let base = match from {
        DropFrom::Achievement => cfg.loot.achievement_drop.get(tier),
        DropFrom::Quest => cfg.loot.quest_drop.get(tier),
    };
    let luck: f64 = equipped_effects(store, items)?
        .iter()
        .map(|e| if let Effect::LootLuck { add } = e { *add } else { 0.0 })
        .sum();
    Ok((base + luck).clamp(0.0, 1.0))
}

/// Roll each source once: a hit stores an unopened box and a `loot_dropped` event, whose rules
/// run like any event's. One transaction. Nothing drops when loot is disabled.
pub fn roll_drops(
    store: &Store,
    rules: &Rules,
    cfg: &Config,
    sources: &[DropSource],
    now: DateTime<Utc>,
    tz: FixedOffset,
    roll: &mut dyn FnMut() -> f64,
) -> Result<Vec<(Event, Outcome)>> {
    if !cfg.loot.enabled || sources.is_empty() {
        return Ok(vec![]);
    }
    in_tx(store, || {
        let mut drops = Vec::new();
        for s in sources {
            if roll() >= chance(store, rules, cfg, s.from, s.tier)? {
                continue;
            }
            let source = match s.from {
                DropFrom::Achievement => "achievement",
                DropFrom::Quest => "quest",
            };
            store.insert_box(s.tier, source, &s.id, now)?;
            let before = store.total_xp()?;
            let mut out = Outcome::default();
            let data = json!({ "box_tier": s.tier.as_str(), "source": source, "source_id": s.id });
            let ev = record(store, rules, cfg, EventKind::LootDropped, data, now, tz, &mut out)?;
            finish(store, cfg, before, &mut out)?;
            drops.push((ev, out));
        }
        Ok(drops)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::process;
    use crate::event::Source;
    use crate::loot::{parse_item, ItemDef, ItemState};
    use crate::rules::parse_rule;

    fn tz() -> FixedOffset {
        FixedOffset::east_opt(0).unwrap()
    }

    fn now() -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2026-01-02T00:00:00Z").unwrap().with_timezone(&Utc)
    }

    fn magpie() -> ItemDef {
        parse_item(include_str!("../../assets/items/magpie_charm.toml")).unwrap()
    }

    fn rule(id: &str, tier: &str, trigger: &str) -> crate::rules::Rule {
        parse_rule(&format!(
            "id = \"{id}\"\nname = \"N {id}\"\ntier = \"{tier}\"\nxp = 5\nfallback = \"f\"\ntrigger = [\"{trigger}\"]\n"
        ))
        .unwrap()
    }

    fn gold_source(id: &str) -> DropSource {
        DropSource { from: DropFrom::Achievement, id: id.into(), tier: Tier::Gold }
    }

    fn roll_with(store: &Store, rules: &Rules, cfg: &Config, sources: &[DropSource], r: f64) -> Vec<(Event, Outcome)> {
        roll_drops(store, rules, cfg, sources, now(), tz(), &mut || r).unwrap()
    }

    #[test]
    fn achievement_unlock_reports_source() {
        let store = Store::open_in_memory().unwrap();
        let rules = Rules { list: vec![rule("g", "gold", "commit")], ..Default::default() };
        let mut ev = Event::new(EventKind::Commit, Source::Git, Some("r".into()), json!({}));
        ev.ts = now();
        let o = process(&store, &rules, &Config::default(), &ev, &[], tz()).unwrap();
        assert_eq!(o.drop_sources, vec![gold_source("g")]);
    }

    #[test]
    fn quest_event_unlock_reports_source() {
        let store = Store::open_in_memory().unwrap();
        let rules = Rules { list: vec![rule("g", "gold", "quest_completed")], ..Default::default() };
        let mut ev = Event::new(EventKind::QuestCompleted, Source::Quest, None, json!({}));
        ev.ts = now();
        let o = process(&store, &rules, &Config::default(), &ev, &[], tz()).unwrap();
        assert_eq!(o.unlocks.len(), 1, "the rule unlocked");
        assert_eq!(o.drop_sources, vec![gold_source("g")]);
    }

    #[test]
    fn loot_event_unlock_reports_no_source() {
        let store = Store::open_in_memory().unwrap();
        let rules = Rules { list: vec![rule("g", "gold", "loot_dropped")], ..Default::default() };
        let mut ev = Event::new(EventKind::LootDropped, Source::Loot, None, json!({}));
        ev.ts = now();
        let o = process(&store, &rules, &Config::default(), &ev, &[], tz()).unwrap();
        assert_eq!(o.unlocks.len(), 1, "the rule unlocked");
        assert!(o.drop_sources.is_empty());
        // Same through roll_drops: the dropped event's own unlocks chain into nothing.
        let drops = roll_with(&store, &rules, &Config::default(), &[gold_source("x")], 0.0);
        assert_eq!(drops.len(), 1);
        assert!(drops[0].1.drop_sources.is_empty());
    }

    #[test]
    fn roll_drops_uses_tier_chance() {
        let store = Store::open_in_memory().unwrap();
        let rules = Rules::default();
        let cfg = Config::default();
        assert_eq!(roll_with(&store, &rules, &cfg, &[gold_source("a")], 0.34).len(), 1);
        assert!(roll_with(&store, &rules, &cfg, &[gold_source("a")], 0.35).is_empty());
        let q = DropSource { from: DropFrom::Quest, id: "q".into(), tier: Tier::Gold };
        assert_eq!(roll_with(&store, &rules, &cfg, &[q], 0.59).len(), 1, "quest gold is 0.60");
    }

    #[test]
    fn loot_luck_adds_to_chance() {
        let store = Store::open_in_memory().unwrap();
        let rules = Rules { items: vec![magpie()], ..Default::default() };
        let cfg = Config::default();
        assert!(roll_with(&store, &rules, &cfg, &[gold_source("a")], 0.39).is_empty());
        let row = store.insert_item("magpie_charm", now()).unwrap();
        store.set_item_state(row, ItemState::Equipped, Some(1), now()).unwrap();
        assert_eq!(roll_with(&store, &rules, &cfg, &[gold_source("a")], 0.39).len(), 1);
        assert!(roll_with(&store, &rules, &cfg, &[gold_source("a")], 0.41).is_empty());
        // An equipped item with no definition adds nothing and does not fail.
        let ghost = store.insert_item("gone", now()).unwrap();
        store.set_item_state(ghost, ItemState::Equipped, Some(2), now()).unwrap();
        assert!((chance(&store, &rules, &cfg, DropFrom::Achievement, Tier::Gold).unwrap() - 0.40).abs() < 1e-9);
        assert_eq!(chance(&store, &rules, &cfg, DropFrom::Achievement, Tier::Celestial).unwrap(), 1.0);
    }

    #[test]
    fn drop_records_box_and_event() {
        let store = Store::open_in_memory().unwrap();
        let drops = roll_with(&store, &Rules::default(), &Config::default(), &[gold_source("rule_x")], 0.0);
        assert_eq!(drops.len(), 1);
        let ev = &drops[0].0;
        assert_eq!(ev.kind, EventKind::LootDropped);
        assert_eq!(ev.source, Source::Loot);
        assert_eq!(ev.data, json!({ "box_tier": "gold", "source": "achievement", "source_id": "rule_x" }));
        let boxes = store.unopened_boxes().unwrap();
        assert_eq!(boxes.len(), 1);
        assert_eq!((boxes[0].tier, boxes[0].source.as_str(), boxes[0].source_id.as_str()), (Tier::Gold, "achievement", "rule_x"));
    }

    #[test]
    fn disabled_loot_drops_nothing() {
        let store = Store::open_in_memory().unwrap();
        let mut cfg = Config::default();
        cfg.loot.enabled = false;
        assert!(roll_with(&store, &Rules::default(), &cfg, &[gold_source("a")], 0.0).is_empty());
        assert!(store.unopened_boxes().unwrap().is_empty());
    }
}
