//! Opening loot boxes: weighted item picks into the bag, and the `box_opened` event.
use super::def::{Effect, ItemDef};
use super::effects::consume_armed;
use super::record::record;
use crate::config::Config;
use crate::engine::{finish, in_tx, Outcome};
use crate::event::EventKind;
use crate::rules::{Rules, Tier};
use crate::store::Store;
use anyhow::{anyhow, Result};
use chrono::{DateTime, FixedOffset, Utc};
use serde_json::json;

/// One opened box: its tier when opened and the items it gave, as (bag row, true item id).
#[derive(Debug, Clone)]
pub struct Opened {
    pub box_id: i64,
    pub tier: Tier,
    pub items: Vec<(i64, String)>,
}

fn rank(t: Tier) -> u8 {
    match t {
        Tier::Bronze => 0,
        Tier::Silver => 1,
        Tier::Gold => 2,
        Tier::Platinum => 3,
        Tier::Legendary => 4,
        Tier::Celestial => 5,
    }
}

fn tier_below(t: Tier) -> Option<Tier> {
    Some(match t {
        Tier::Bronze => return None,
        Tier::Silver => Tier::Bronze,
        Tier::Gold => Tier::Silver,
        Tier::Platinum => Tier::Gold,
        Tier::Legendary => Tier::Platinum,
        Tier::Celestial => Tier::Legendary,
    })
}

/// How many items a `tier` box holds. Silver and platinum use one roll: below 0.5 the lower
/// count. Other tiers do not roll.
pub fn item_count(tier: Tier, roll: &mut dyn FnMut() -> f64) -> u32 {
    match tier {
        Tier::Bronze => 1,
        Tier::Silver => if roll() < 0.5 { 1 } else { 2 },
        Tier::Gold => 2,
        Tier::Platinum => if roll() < 0.5 { 2 } else { 3 },
        Tier::Legendary | Tier::Celestial => 3,
    }
}

/// Enabled items listing `tier`, with their weight there (summed if listed twice).
fn pool_for(items: &[ItemDef], tier: Tier) -> Vec<(&ItemDef, u32)> {
    items
        .iter()
        .filter(|i| i.enabled)
        .filter_map(|i| {
            let w: u32 = i.drops.iter().filter(|d| d.box_tier == tier).map(|d| d.weight).sum();
            (w > 0).then_some((i, w))
        })
        .collect()
}

/// The pool for a `tier` box: its own tier, else the nearest lower tier that has any items.
fn pool_with_fallback(items: &[ItemDef], tier: Tier) -> Vec<(&ItemDef, u32)> {
    let mut t = Some(tier);
    while let Some(cur) = t {
        let pool = pool_for(items, cur);
        if !pool.is_empty() {
            return pool;
        }
        t = tier_below(cur);
    }
    Vec::new()
}

/// Items listing gold or better. Weight is the weight at `tier` if listed there, else the
/// item's heaviest gold-or-better entry.
fn gold_or_better_pool(items: &[ItemDef], tier: Tier) -> Vec<(&ItemDef, u32)> {
    items
        .iter()
        .filter(|i| i.enabled)
        .filter_map(|i| {
            let own: u32 = i.drops.iter().filter(|d| d.box_tier == tier).map(|d| d.weight).sum();
            let w = if own > 0 {
                own
            } else {
                i.drops.iter().filter(|d| rank(d.box_tier) >= rank(Tier::Gold)).map(|d| d.weight).max().unwrap_or(0)
            };
            (w > 0).then_some((i, w))
        })
        .collect()
}

fn pick<'a>(pool: &[(&'a ItemDef, u32)], roll: &mut dyn FnMut() -> f64) -> &'a ItemDef {
    let total: u32 = pool.iter().map(|(_, w)| *w).sum();
    let mut at = roll().clamp(0.0, 1.0) * total as f64;
    for (item, w) in pool {
        if at < *w as f64 {
            return item;
        }
        at -= *w as f64;
    }
    pool[pool.len() - 1].0
}

#[allow(clippy::too_many_arguments)]
/// Open one box inside the caller's transaction, adding its events to `out`.
fn open_in(
    store: &Store,
    rules: &Rules,
    cfg: &Config,
    box_id: i64,
    now: DateTime<Utc>,
    tz: FixedOffset,
    roll: &mut dyn FnMut() -> f64,
    out: &mut Outcome,
) -> Result<Opened> {
    let row = store.box_row(box_id)?.ok_or_else(|| anyhow!("no such box {box_id}"))?;
    if row.opened_at.is_some() {
        return Err(anyhow!("box {box_id} is already open"));
    }
    let tier = row.tier;
    let pool = pool_with_fallback(&rules.items, tier);
    if pool.is_empty() {
        return Err(anyhow!("no items can drop from a {} box", tier.as_str()));
    }
    let mut count = item_count(tier, roll);
    if consume_armed(store, Effect::BonusRoll.type_name(), false)?.is_some() {
        count += 1;
    }
    let mut chosen: Vec<&ItemDef> = Vec::new();
    for n in 0..count {
        let first_of_celestial = tier == Tier::Celestial && n == 0;
        let gold = if first_of_celestial { gold_or_better_pool(&rules.items, tier) } else { Vec::new() };
        let from = if gold.is_empty() { &pool } else { &gold };
        chosen.push(pick(from, roll));
    }
    store.open_box_row(box_id, now)?;
    let mut items = Vec::new();
    for def in &chosen {
        items.push((store.insert_item(&def.id, now)?, def.id.clone()));
    }
    let ids: Vec<&str> = chosen.iter().map(|d| d.id.as_str()).collect();
    let data = json!({ "box_tier": tier.as_str(), "items": ids, "transmuted": row.transmuted });
    record(store, rules, cfg, EventKind::BoxOpened, data, now, tz, out)?;
    Ok(Opened { box_id, tier, items })
}

/// Open one box: one transaction. Errors, changing nothing, if the box is missing, already open,
/// or no item can drop.
pub fn open_box(
    store: &Store,
    rules: &Rules,
    cfg: &Config,
    box_id: i64,
    now: DateTime<Utc>,
    tz: FixedOffset,
    roll: &mut dyn FnMut() -> f64,
) -> Result<(Opened, Outcome)> {
    in_tx(store, || {
        let before = store.total_xp()?;
        let mut out = Outcome::default();
        let opened = open_in(store, rules, cfg, box_id, now, tz, roll, &mut out)?;
        finish(store, cfg, before, &mut out)?;
        Ok((opened, out))
    })
}

/// Open every unopened box, oldest first, in one transaction. If any fails nothing is opened.
pub fn open_all(
    store: &Store,
    rules: &Rules,
    cfg: &Config,
    now: DateTime<Utc>,
    tz: FixedOffset,
    roll: &mut dyn FnMut() -> f64,
) -> Result<(Vec<Opened>, Outcome)> {
    in_tx(store, || {
        let before = store.total_xp()?;
        let mut out = Outcome::default();
        let mut all = Vec::new();
        for b in store.unopened_boxes()? {
            all.push(open_in(store, rules, cfg, b.id, now, tz, roll, &mut out)?);
        }
        finish(store, cfg, before, &mut out)?;
        Ok((all, out))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::loot::{effects, parse_item, ItemState};
    use crate::rules::parse_rule;

    fn tz() -> FixedOffset {
        FixedOffset::east_opt(0).unwrap()
    }

    fn now() -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2026-01-02T00:00:00Z").unwrap().with_timezone(&Utc)
    }

    /// A consumable listing the given (box, weight) drops.
    fn item(id: &str, drops: &[(&str, u32)]) -> ItemDef {
        let d: Vec<String> = drops.iter().map(|(b, w)| format!("{{ box = \"{b}\", weight = {w} }}")).collect();
        parse_item(&format!(
            "id = \"{id}\"\nname = \"{id}\"\ncategory = \"consumable\"\ntier = \"bronze\"\nflavor = \"f\"\ndrops = [ {} ]\neffects = [ {{ type = \"reroll\" }} ]\n",
            d.join(", ")
        ))
        .unwrap()
    }

    fn rules_of(items: Vec<ItemDef>) -> Rules {
        Rules { items, ..Default::default() }
    }

    fn scripted(rolls: &[f64]) -> impl FnMut() -> f64 + '_ {
        let mut i = 0;
        move || {
            let r = rolls[i % rolls.len()];
            i += 1;
            r
        }
    }

    fn open(store: &Store, rules: &Rules, id: i64, rolls: &[f64]) -> Result<(Opened, Outcome)> {
        open_box(store, rules, &Config::default(), id, now(), tz(), &mut scripted(rolls))
    }

    fn ids(o: &Opened) -> Vec<&str> {
        o.items.iter().map(|(_, id)| id.as_str()).collect()
    }

    #[test]
    fn item_counts_per_tier() {
        let mut lo = || 0.49;
        let mut hi = || 0.5;
        assert_eq!(item_count(Tier::Bronze, &mut lo), 1);
        assert_eq!(item_count(Tier::Silver, &mut lo), 1);
        assert_eq!(item_count(Tier::Silver, &mut hi), 2);
        assert_eq!(item_count(Tier::Gold, &mut lo), 2);
        assert_eq!(item_count(Tier::Platinum, &mut lo), 2);
        assert_eq!(item_count(Tier::Platinum, &mut hi), 3);
        assert_eq!(item_count(Tier::Legendary, &mut lo), 3);
        assert_eq!(item_count(Tier::Celestial, &mut hi), 3);
    }

    #[test]
    fn weighted_pick_respects_weights() {
        let store = Store::open_in_memory().unwrap();
        let rules = rules_of(vec![item("a", &[("bronze", 1)]), item("b", &[("bronze", 3)])]);
        let b1 = store.insert_box(Tier::Bronze, "quest", "q", now()).unwrap();
        let b2 = store.insert_box(Tier::Bronze, "quest", "q", now()).unwrap();
        let b3 = store.insert_box(Tier::Bronze, "quest", "q", now()).unwrap();
        // total weight 4: [0, .25) is a, [.25, 1) is b
        assert_eq!(ids(&open(&store, &rules, b1, &[0.24]).unwrap().0), ["a"]);
        assert_eq!(ids(&open(&store, &rules, b2, &[0.25]).unwrap().0), ["b"]);
        assert_eq!(ids(&open(&store, &rules, b3, &[0.999]).unwrap().0), ["b"]);
    }

    #[test]
    fn empty_tier_falls_back_lower() {
        let store = Store::open_in_memory().unwrap();
        let rules = rules_of(vec![item("low", &[("bronze", 1)])]);
        let b = store.insert_box(Tier::Gold, "quest", "q", now()).unwrap();
        let (o, _) = open(&store, &rules, b, &[0.0]).unwrap();
        assert_eq!(ids(&o), ["low", "low"], "gold box: two items from the bronze pool");
        // Nearest lower tier that has any: silver beats bronze.
        let rules = rules_of(vec![item("low", &[("bronze", 1)]), item("mid", &[("silver", 1)])]);
        let b = store.insert_box(Tier::Gold, "quest", "q", now()).unwrap();
        assert_eq!(ids(&open(&store, &rules, b, &[0.0]).unwrap().0), ["mid", "mid"]);
    }

    #[test]
    fn no_items_at_all_errors_and_box_stays() {
        let store = Store::open_in_memory().unwrap();
        let b = store.insert_box(Tier::Silver, "quest", "q", now()).unwrap();
        // Items exist but none can drop: a disabled one, and one listing only a higher tier.
        let mut off = item("off", &[("bronze", 1)]);
        off.enabled = false;
        let rules = rules_of(vec![off, item("up", &[("gold", 1)])]);
        assert!(open(&store, &rules, b, &[0.0]).is_err());
        assert!(store.box_row(b).unwrap().unwrap().opened_at.is_none());
        assert!(store.items_in(ItemState::Bag).unwrap().is_empty());
        assert!(open_all(&store, &rules, &Config::default(), now(), tz(), &mut || 0.0).is_err());
        assert_eq!(store.unopened_boxes().unwrap().len(), 1);
    }

    #[test]
    fn celestial_has_gold_or_better() {
        let store = Store::open_in_memory().unwrap();
        let rules = rules_of(vec![item("heavy", &[("celestial", 100)]), item("gem", &[("platinum", 1)])]);
        let b = store.insert_box(Tier::Celestial, "quest", "q", now()).unwrap();
        // The first pick draws from every gold-or-better item (so gem can come up though it does
        // not list celestial); the other two from the celestial pool, which is only heavy.
        let (o, _) = open(&store, &rules, b, &[0.999]).unwrap();
        assert_eq!(ids(&o), ["gem", "heavy", "heavy"]);
        // With nothing gold-or-better the normal (fallback) pool serves.
        let rules = rules_of(vec![item("junk", &[("silver", 1)])]);
        let b = store.insert_box(Tier::Celestial, "quest", "q", now()).unwrap();
        assert_eq!(ids(&open(&store, &rules, b, &[0.0]).unwrap().0), ["junk", "junk", "junk"]);
    }

    #[test]
    fn bonus_roll_adds_one_and_is_consumed() {
        let store = Store::open_in_memory().unwrap();
        let rules = rules_of(vec![item("a", &[("bronze", 1)])]);
        let src = store.insert_item("bonus", now()).unwrap();
        effects::start(&store, src, "bonus", &Effect::BonusRoll, false, now()).unwrap();
        let b1 = store.insert_box(Tier::Bronze, "quest", "q", now()).unwrap();
        let b2 = store.insert_box(Tier::Bronze, "quest", "q", now()).unwrap();
        assert_eq!(open(&store, &rules, b1, &[0.0]).unwrap().0.items.len(), 2);
        assert!(effects::armed(&store, "bonus_roll", false).unwrap().is_none());
        assert_eq!(open(&store, &rules, b2, &[0.0]).unwrap().0.items.len(), 1);
    }

    #[test]
    fn opened_box_records_event_and_items_land_in_bag() {
        let store = Store::open_in_memory().unwrap();
        let unlock = parse_rule(
            "id = \"opener\"\nname = \"Opener\"\ntier = \"bronze\"\nxp = 5\nfallback = \"f\"\ntrigger = [\"box_opened\"]\n",
        )
        .unwrap();
        let mut rules = rules_of(vec![item("a", &[("silver", 1)])]);
        rules.list.push(unlock);
        let b = store.insert_box(Tier::Silver, "achievement", "x", now()).unwrap();
        store.set_box_tier(b, Tier::Silver).unwrap(); // marks transmuted
        let (o, out) = open(&store, &rules, b, &[0.9]).unwrap();
        assert_eq!(o.tier, Tier::Silver);
        assert_eq!(ids(&o), ["a", "a"]);
        let bag = store.items_in(ItemState::Bag).unwrap();
        assert_eq!(bag.len(), 2);
        assert_eq!(bag[0].id, o.items[0].0);
        assert_eq!(bag[0].item_id, "a");
        let row = store.box_row(b).unwrap().unwrap();
        assert!(row.opened_at.is_some());
        let evs = store.events_of(&[EventKind::BoxOpened], None).unwrap();
        assert_eq!(evs.len(), 1);
        assert_eq!(evs[0].data["box_tier"], "silver");
        assert_eq!(evs[0].data["items"], json!(["a", "a"]));
        assert_eq!(evs[0].data["transmuted"], true);
        assert_eq!(out.unlocks.len(), 1, "box_opened triggered its rule");
        assert_eq!(out.total_xp, store.total_xp().unwrap());
    }

    #[test]
    fn opening_twice_errors() {
        let store = Store::open_in_memory().unwrap();
        let rules = rules_of(vec![item("a", &[("bronze", 1)])]);
        let b = store.insert_box(Tier::Bronze, "quest", "q", now()).unwrap();
        open(&store, &rules, b, &[0.0]).unwrap();
        assert!(open(&store, &rules, b, &[0.0]).is_err());
        assert!(open(&store, &rules, 999, &[0.0]).is_err());
        assert_eq!(store.items_in(ItemState::Bag).unwrap().len(), 1);
    }

    #[test]
    fn open_all_opens_every_box_oldest_first() {
        let store = Store::open_in_memory().unwrap();
        let rules = rules_of(vec![item("a", &[("bronze", 1)])]);
        let first = store.insert_box(Tier::Bronze, "quest", "1", now()).unwrap();
        let second = store.insert_box(Tier::Bronze, "quest", "2", now() + chrono::Duration::minutes(1)).unwrap();
        let (all, _) = open_all(&store, &rules, &Config::default(), now(), tz(), &mut || 0.0).unwrap();
        assert_eq!(all.iter().map(|o| o.box_id).collect::<Vec<_>>(), [first, second]);
        assert!(store.unopened_boxes().unwrap().is_empty());
    }

    #[test]
    fn open_all_rolls_back_every_box_when_a_later_one_fails() {
        let store = Store::open_in_memory().unwrap();
        // Only silver boxes have items (a lower tier has nothing to fall back to).
        let rules = rules_of(vec![item("s", &[("silver", 1)])]);
        let src = store.insert_item("bonus", now()).unwrap();
        effects::start(&store, src, "bonus", &Effect::BonusRoll, false, now()).unwrap();
        let a = store.insert_box(Tier::Silver, "quest", "1", now()).unwrap();
        let b = store.insert_box(Tier::Silver, "quest", "2", now() + chrono::Duration::minutes(1)).unwrap();
        let c = store.insert_box(Tier::Bronze, "quest", "3", now() + chrono::Duration::minutes(2)).unwrap();
        assert!(open_all(&store, &rules, &Config::default(), now(), tz(), &mut || 0.0).is_err());
        assert!(!store.in_tx(), "the transaction was closed");
        let unopened: Vec<i64> = store.unopened_boxes().unwrap().iter().map(|r| r.id).collect();
        assert_eq!(unopened, [a, b, c], "the two that opened were rolled back");
        assert_eq!(store.items_in(ItemState::Bag).unwrap().iter().filter(|r| r.item_id == "s").count(), 0);
        assert!(store.events_of(&[EventKind::BoxOpened], None).unwrap().is_empty());
        assert!(effects::armed(&store, "bonus_roll", false).unwrap().is_some(), "the bonus roll wasn't used up");
    }
}
