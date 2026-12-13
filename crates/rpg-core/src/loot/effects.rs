//! Running item effects: lasting boosts that queue per key, armed one-shots, and the passive
//! effects of equipped charms.
use super::db::{EffectRow, EffectStatus, ItemState, NewEffect};
use super::def::{Effect, ItemDef, Length};
use crate::event::EventKind;
use crate::store::Store;
use anyhow::{bail, Result};
use chrono::{DateTime, Duration, Utc};

/// The queue an effect runs in: `xp_boost:<sorted kinds or *>`, `skill_boost:<skill>`,
/// `quest_chance`, or the type name for armed one-shots.
pub fn queue_key(e: &Effect) -> String {
    match e {
        Effect::XpBoost { kinds, .. } if kinds.is_empty() => "xp_boost:*".to_string(),
        Effect::XpBoost { kinds, .. } => {
            let mut names: Vec<&str> = kinds.iter().map(|k| k.as_str()).collect();
            names.sort_unstable();
            names.dedup();
            format!("xp_boost:{}", names.join(","))
        }
        Effect::SkillBoost { skill, .. } => format!("skill_boost:{skill}"),
        other => other.type_name().to_string(),
    }
}

fn length(e: &Effect) -> Option<Length> {
    match e {
        Effect::XpBoost { len, .. } | Effect::SkillBoost { len, .. } => Some(*len),
        Effect::QuestChance { len, .. } => *len,
        _ => None,
    }
}

/// Charges of an armed one-shot, or `None` if `e` is not one.
fn charges(e: &Effect, curse: bool) -> Option<u32> {
    match e {
        Effect::ChainWard | Effect::QuestReward { .. } | Effect::BonusRoll | Effect::ForcedSummon => Some(1),
        Effect::QuestTime { .. } if curse => Some(1),
        Effect::NoPass { offers } => Some(*offers),
        _ => None,
    }
}

/// Start an effect from item row `item_row`. Lasting effects queue per `(key, curse)` and run
/// when nothing ahead of them is active; armed one-shots are active at once. Anything else
/// (charm passives, instant effects) is an error.
pub fn start(store: &Store, item_row: i64, item_id: &str, e: &Effect, curse: bool, now: DateTime<Utc>) -> Result<()> {
    let key = queue_key(e);
    let mut row = NewEffect {
        item_row,
        item_id: item_id.to_string(),
        effect: e.clone(),
        key: key.clone(),
        curse,
        left: None,
        ends_at: None,
        status: EffectStatus::Queued,
        created_at: now,
    };
    if e.is_lasting() {
        if let Some(Length::Events(n)) = length(e) {
            row.left = Some(n);
        }
        store.insert_effect(&row)?;
        // Expire first, so a queue whose head has run out starts this one now.
        running(store, now)?;
        let busy = store.effects_with(&[EffectStatus::Active])?.iter().any(|r| r.key == key && r.curse == curse);
        if !busy {
            promote(store, &key, curse, now)?;
        }
    } else if let Some(n) = charges(e, curse) {
        row.left = Some(n);
        row.status = EffectStatus::Active;
        store.insert_effect(&row)?;
    } else {
        bail!("{} is not an effect that can be started", e.type_name());
    }
    Ok(())
}

/// Make the oldest queued `(key, curse)` effect active from `from` (or its creation, if later).
fn promote(store: &Store, key: &str, curse: bool, from: DateTime<Utc>) -> Result<()> {
    let queued = store.effects_with(&[EffectStatus::Queued])?;
    let Some(next) = queued.into_iter().find(|r| r.key == key && r.curse == curse) else { return Ok(()) };
    let ends_at = match length(&next.effect) {
        Some(Length::Minutes(m)) => Some(from.max(next.created_at) + Duration::minutes(i64::from(m))),
        _ => None,
    };
    store.update_effect(next.id, next.left, ends_at, EffectStatus::Active)
}

/// End `row`: the next in its queue starts at `from`, and a charm whose last curse effect this
/// was is clean.
fn finish(store: &Store, row: &EffectRow, left: Option<u32>, from: DateTime<Utc>) -> Result<()> {
    store.update_effect(row.id, left, row.ends_at, EffectStatus::Done)?;
    if row.effect.is_lasting() {
        promote(store, &row.key, row.curse, from)?;
    }
    if row.curse {
        let open = store.effects_with(&[EffectStatus::Queued, EffectStatus::Active])?;
        if !open.iter().any(|r| r.item_row == row.item_row && r.curse) {
            if let Some(item) = store.item_row(row.item_row)? {
                if item.state == ItemState::Equipped && !item.clean {
                    store.set_item_clean(item.id)?;
                }
            }
        }
    }
    Ok(())
}

/// Count one event on a running effect: an `events` length goes down by one and ends at 0.
fn count(store: &Store, row: &EffectRow, at: DateTime<Utc>) -> Result<()> {
    let Some(Length::Events(_)) = length(&row.effect) else { return Ok(()) };
    let left = row.left.unwrap_or(0).saturating_sub(1);
    if left == 0 {
        finish(store, row, Some(0), at)
    } else {
        store.update_effect(row.id, Some(left), row.ends_at, row.status)
    }
}

/// `base` times the multiplier of every running effect `mult_of` matches, rounded down. Each
/// match counts one event. Nothing counts when `base` is 0.
fn boosted(store: &Store, base: u64, at: DateTime<Utc>, mult_of: impl Fn(&Effect) -> Option<f64>) -> Result<u64> {
    if base == 0 {
        return Ok(0);
    }
    let mut product = 1.0;
    for row in running(store, at)? {
        if let Some(m) = mult_of(&row.effect) {
            product *= m;
            count(store, &row, at)?;
        }
    }
    // The epsilon keeps e.g. 100 x 1.15 (114.999...) from rounding down a whole point.
    Ok((base as f64 * product + 1e-9).floor().max(0.0) as u64)
}

/// `base` event exp for `kind` after the running `xp_boost`s (positive and curse multiply).
/// Counts one event on each matching boost when `base > 0`.
pub fn xp_after_boosts(store: &Store, kind: EventKind, base: u64, at: DateTime<Utc>) -> Result<u64> {
    boosted(store, base, at, |e| match e {
        Effect::XpBoost { kinds, mult, .. } if kinds.is_empty() || kinds.contains(&kind) => Some(*mult),
        _ => None,
    })
}

/// `base` skill exp for `skill_id` after the running `skill_boost`s, as [`xp_after_boosts`].
pub fn skill_after_boosts(store: &Store, skill_id: &str, base: u64, at: DateTime<Utc>) -> Result<u64> {
    boosted(store, base, at, |e| match e {
        Effect::SkillBoost { skill, mult, .. } if skill == skill_id => Some(*mult),
        _ => None,
    })
}

/// The sum of the running `quest_chance` effects (not charms'). Counts one event on each.
pub fn tick_quest_chance(store: &Store, at: DateTime<Utc>) -> Result<f64> {
    let mut sum = 0.0;
    for row in running(store, at)? {
        if let Effect::QuestChance { add, .. } = row.effect {
            sum += add;
            count(store, &row, at)?;
        }
    }
    Ok(sum)
}

/// Use up one charge of the oldest armed `type_name` effect, returning it as updated.
pub fn consume_armed(store: &Store, type_name: &str, curse: bool) -> Result<Option<EffectRow>> {
    let Some(mut row) = armed(store, type_name, curse)? else { return Ok(None) };
    let left = row.left.unwrap_or(1).saturating_sub(1);
    if left == 0 {
        finish(store, &row, Some(0), row.created_at)?;
        row.status = EffectStatus::Done;
    } else {
        store.update_effect(row.id, Some(left), row.ends_at, row.status)?;
    }
    row.left = Some(left);
    Ok(Some(row))
}

/// The oldest armed `type_name` effect, without using it.
pub fn armed(store: &Store, type_name: &str, curse: bool) -> Result<Option<EffectRow>> {
    Ok(store
        .effects_with(&[EffectStatus::Active])?
        .into_iter()
        .find(|r| r.key == type_name && r.curse == curse && !r.effect.is_lasting()))
}

/// The effects of the equipped charms. Items with no definition in `items` are skipped.
pub fn equipped_effects(store: &Store, items: &[ItemDef]) -> Result<Vec<Effect>> {
    let mut out = Vec::new();
    for row in store.items_in(ItemState::Equipped)? {
        if let Some(def) = items.iter().find(|d| d.id == row.item_id) {
            out.extend(def.effects.iter().cloned());
        }
    }
    Ok(out)
}

/// Extra seconds an offer stays up: the sum of the equipped `offer_time` charms.
pub fn offer_bonus_seconds(store: &Store, items: &[ItemDef]) -> Result<u64> {
    Ok(equipped_effects(store, items)?
        .iter()
        .map(|e| if let Effect::OfferTime { seconds } = e { u64::from(*seconds) } else { 0 })
        .sum())
}

/// The active effects at `at`, after ending those whose `ends_at` is not after `at` and
/// starting what queued behind them (from the moment the one ahead ended).
pub fn running(store: &Store, at: DateTime<Utc>) -> Result<Vec<EffectRow>> {
    loop {
        let active = store.effects_with(&[EffectStatus::Active])?;
        let Some(expired) = active.iter().find(|r| r.ends_at.is_some_and(|end| end <= at)) else {
            return Ok(active);
        };
        let end = expired.ends_at.unwrap_or(at);
        finish(store, expired, expired.left, end)?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use crate::engine::{process, Outcome};
    use crate::event::{Event, Source};
    use crate::loot::parse_item;
    use crate::rules::{parse_rule, Rules};
    use chrono::FixedOffset;
    use serde_json::json;

    fn utc() -> FixedOffset {
        FixedOffset::east_opt(0).unwrap()
    }

    fn t0() -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2026-01-02T10:00:00Z").unwrap().with_timezone(&Utc)
    }

    fn boost(kinds: &[EventKind], mult: f64, len: Length) -> Effect {
        Effect::XpBoost { kinds: kinds.to_vec(), mult, len }
    }

    /// Start `e` from a fresh bag item at `t0`.
    fn use_effect(store: &Store, e: &Effect, curse: bool) -> i64 {
        let row = store.insert_item("thing", t0()).unwrap();
        start(store, row, "thing", e, curse, t0()).unwrap();
        row
    }

    fn event_at(store: &Store, rules: &Rules, kind: EventKind, ts: DateTime<Utc>, tz: FixedOffset) -> Outcome {
        let mut ev = Event::new(kind, Source::Git, Some("r".into()), json!({}));
        ev.ts = ts;
        process(store, rules, &Config::default(), &ev, &[], tz).unwrap()
    }

    fn base_gain(o: &Outcome) -> u64 {
        o.xp_gains.iter().filter(|g| g.achievement.is_none()).map(|g| g.amount).sum()
    }

    /// Base exp of a commit `mins` minutes after `t0`.
    fn commit(store: &Store, rules: &Rules, mins: i64) -> u64 {
        base_gain(&event_at(store, rules, EventKind::Commit, t0() + Duration::minutes(mins), utc()))
    }

    #[test]
    fn queue_keys() {
        assert_eq!(queue_key(&boost(&[], 1.5, Length::Events(1))), "xp_boost:*");
        assert_eq!(queue_key(&boost(&[EventKind::Push, EventKind::Commit], 1.5, Length::Events(1))), "xp_boost:commit,push");
        let skill = Effect::SkillBoost { skill: "rust".into(), mult: 2.0, len: Length::Events(1) };
        assert_eq!(queue_key(&skill), "skill_boost:rust");
        assert_eq!(queue_key(&Effect::QuestChance { add: 0.1, len: Some(Length::Events(3)) }), "quest_chance");
        assert_eq!(queue_key(&Effect::NoPass { offers: 2 }), "no_pass");
    }

    #[test]
    fn tonic_multiplies_commit_base_only() {
        let store = Store::open_in_memory().unwrap();
        let rule = parse_rule("id = \"a\"\nname = \"A\"\ntier = \"bronze\"\nxp = 30\nfallback = \"f\"\ntrigger = [\"commit\"]\n").unwrap();
        let rules = Rules { list: vec![rule], ..Default::default() };
        use_effect(&store, &boost(&[EventKind::Commit], 1.5, Length::Events(5)), false);
        let o = event_at(&store, &rules, EventKind::Commit, t0(), utc());
        let amounts: Vec<(u64, bool)> = o.xp_gains.iter().map(|g| (g.amount, g.achievement.is_some())).collect();
        assert_eq!(amounts, [(15, false), (30, true)], "the achievement pays its full tier exp");
        // A push is not a commit.
        assert_eq!(base_gain(&event_at(&store, &rules, EventKind::Push, t0(), utc())), 25);
    }

    #[test]
    fn tonic_runs_out_after_n_events() {
        let store = Store::open_in_memory().unwrap();
        let rules = Rules::default();
        let row = use_effect(&store, &boost(&[EventKind::Commit], 1.5, Length::Events(5)), false);
        for i in 0..5 {
            assert_eq!(commit(&store, &rules, i), 15, "commit {i}");
        }
        assert_eq!(commit(&store, &rules, 5), 10);
        let done = store.effects_with(&[EffectStatus::Done]).unwrap();
        assert_eq!((done.len(), done[0].item_row, done[0].left), (1, row, Some(0)));
        assert!(running(&store, t0()).unwrap().is_empty());
    }

    #[test]
    fn minutes_boost_expires_by_event_time() {
        let store = Store::open_in_memory().unwrap();
        let rules = Rules::default();
        use_effect(&store, &boost(&[EventKind::Commit], 2.0, Length::Minutes(30)), false);
        let active = running(&store, t0()).unwrap();
        assert_eq!(active[0].ends_at, Some(t0() + Duration::minutes(30)));
        assert_eq!(commit(&store, &rules, 1), 20);
        assert_eq!(commit(&store, &rules, 29), 20);
        assert_eq!(commit(&store, &rules, 30), 10, "ends_at is compared to the event's ts");
        assert_eq!(store.effects_with(&[EffectStatus::Done]).unwrap().len(), 1);
    }

    #[test]
    fn same_key_queues_different_key_runs() {
        let store = Store::open_in_memory().unwrap();
        let rules = Rules::default();
        use_effect(&store, &boost(&[EventKind::Commit], 1.5, Length::Events(2)), false);
        use_effect(&store, &boost(&[EventKind::Commit], 2.0, Length::Events(2)), false);
        use_effect(&store, &boost(&[EventKind::PrOpened], 2.0, Length::Events(5)), false);
        let keys: Vec<String> = running(&store, t0()).unwrap().into_iter().map(|r| r.key).collect();
        assert_eq!(keys, ["xp_boost:commit", "xp_boost:pr_opened"]);
        assert_eq!(store.effects_with(&[EffectStatus::Queued]).unwrap().len(), 1);
        assert_eq!(commit(&store, &rules, 0), 15);
        assert_eq!(base_gain(&event_at(&store, &rules, EventKind::PrOpened, t0(), utc())), 100, "runs alongside");
        assert_eq!(commit(&store, &rules, 1), 15);
        assert_eq!(commit(&store, &rules, 2), 20, "the second starts after the first ends");
        assert_eq!(commit(&store, &rules, 3), 20);
        assert_eq!(commit(&store, &rules, 4), 10);
    }

    #[test]
    fn queued_minutes_boost_starts_when_the_one_ahead_ends() {
        let store = Store::open_in_memory().unwrap();
        let rules = Rules::default();
        use_effect(&store, &boost(&[], 2.0, Length::Minutes(30)), false);
        use_effect(&store, &boost(&[], 3.0, Length::Minutes(30)), false);
        assert_eq!(commit(&store, &rules, 45), 30, "the second runs from minute 30");
        assert_eq!(running(&store, t0() + Duration::minutes(45)).unwrap()[0].ends_at, Some(t0() + Duration::minutes(60)));
        assert_eq!(commit(&store, &rules, 60), 10);
    }

    #[test]
    fn tonic_and_curse_multiply() {
        let store = Store::open_in_memory().unwrap();
        let rules = Rules::default();
        use_effect(&store, &boost(&[EventKind::Commit], 1.5, Length::Events(5)), false);
        use_effect(&store, &boost(&[], 0.5, Length::Events(5)), true);
        assert_eq!(running(&store, t0()).unwrap().len(), 2, "a tonic and a curse run side by side");
        assert_eq!(commit(&store, &rules, 0), 7, "floor(10 x 1.5 x 0.5)");
    }

    #[test]
    fn two_curses_same_key_queue() {
        let store = Store::open_in_memory().unwrap();
        let rules = Rules::default();
        use_effect(&store, &boost(&[], 0.5, Length::Events(1)), true);
        use_effect(&store, &boost(&[], 0.5, Length::Events(1)), true);
        assert_eq!(commit(&store, &rules, 0), 5, "not 0.25");
        assert_eq!(commit(&store, &rules, 1), 5);
        assert_eq!(commit(&store, &rules, 2), 10);
    }

    #[test]
    fn zero_base_counts_no_event() {
        let store = Store::open_in_memory().unwrap();
        use_effect(&store, &boost(&[], 2.0, Length::Events(1)), false);
        assert_eq!(xp_after_boosts(&store, EventKind::Commit, 0, t0()).unwrap(), 0);
        assert_eq!(xp_after_boosts(&store, EventKind::Commit, 10, t0()).unwrap(), 20);
        assert_eq!(xp_after_boosts(&store, EventKind::Commit, 10, t0()).unwrap(), 10);
    }

    #[test]
    fn skill_boost_only_that_skill() {
        let store = Store::open_in_memory().unwrap();
        let skill = |id: &str| crate::skills::parse_skill(&format!("id = \"{id}\"\nname = \"{id}\"\nevents = [\"commit\"]\nxp = 10\n")).unwrap();
        let rules = Rules { skills: vec![skill("rust"), skill("docs")], ..Default::default() };
        use_effect(&store, &Effect::SkillBoost { skill: "rust".into(), mult: 2.0, len: Length::Events(1) }, false);
        let o = event_at(&store, &rules, EventKind::Commit, t0(), utc());
        let gains: Vec<(&str, u64)> = o.skill_gains.iter().map(|g| (g.skill_id.as_str(), g.amount)).collect();
        assert_eq!(gains, [("rust", 20), ("docs", 10)]);
        assert_eq!(base_gain(&o), 10, "character exp is untouched");
        let o = event_at(&store, &rules, EventKind::Commit, t0() + Duration::minutes(1), utc());
        assert_eq!(o.skill_gains[0].amount, 10, "used up");
    }

    #[test]
    fn first_of_day_once_per_local_day() {
        let store = Store::open_in_memory().unwrap();
        let rules = Rules { items: vec![parse_item(include_str!("../../assets/items/early_bird_charm.toml")).unwrap()], ..Default::default() };
        let row = store.insert_item("early_bird_charm", t0()).unwrap();
        store.set_item_state(row, ItemState::Equipped, Some(1), t0()).unwrap();
        let tz = FixedOffset::west_opt(5 * 3600).unwrap();
        let at = |s: &str| DateTime::parse_from_rfc3339(s).unwrap().with_timezone(&Utc);
        // 22:00 local on Jan 1.
        let o = event_at(&store, &rules, EventKind::Commit, at("2026-01-02T03:00:00Z"), tz);
        let gains: Vec<(u64, &str)> = o.xp_gains.iter().map(|g| (g.amount, g.label.as_str())).collect();
        assert_eq!(gains, [(35, "commit")], "one entry, label unchanged");
        assert_eq!(base_gain(&event_at(&store, &rules, EventKind::Commit, at("2026-01-02T04:00:00Z"), tz)), 10);
        assert_eq!(base_gain(&event_at(&store, &rules, EventKind::Push, at("2026-01-02T04:30:00Z"), tz)), 25, "only its kind");
        // 01:00 local on Jan 2: a new local day.
        assert_eq!(base_gain(&event_at(&store, &rules, EventKind::Commit, at("2026-01-02T06:00:00Z"), tz)), 35);
    }

    #[test]
    fn first_of_day_is_added_after_boosts() {
        let store = Store::open_in_memory().unwrap();
        let rules = Rules { items: vec![parse_item(include_str!("../../assets/items/early_bird_charm.toml")).unwrap()], ..Default::default() };
        let row = store.insert_item("early_bird_charm", t0()).unwrap();
        store.set_item_state(row, ItemState::Equipped, Some(1), t0()).unwrap();
        use_effect(&store, &boost(&[EventKind::Commit], 2.0, Length::Events(1)), false);
        assert_eq!(commit(&store, &rules, 0), 45, "10 x 2 + 25");
    }

    #[test]
    fn armed_is_consumed_once() {
        let store = Store::open_in_memory().unwrap();
        use_effect(&store, &Effect::ChainWard, false);
        assert!(armed(&store, "chain_ward", true).unwrap().is_none(), "curse armed effects are separate");
        let peek = armed(&store, "chain_ward", false).unwrap().unwrap();
        assert_eq!((peek.left, peek.status), (Some(1), EffectStatus::Active));
        assert!(armed(&store, "chain_ward", false).unwrap().is_some(), "peeking uses nothing");
        let used = consume_armed(&store, "chain_ward", false).unwrap().unwrap();
        assert_eq!((used.id, used.left, used.status), (peek.id, Some(0), EffectStatus::Done));
        assert!(consume_armed(&store, "chain_ward", false).unwrap().is_none());
        assert!(armed(&store, "chain_ward", false).unwrap().is_none());

        use_effect(&store, &Effect::NoPass { offers: 2 }, true);
        assert_eq!(consume_armed(&store, "no_pass", true).unwrap().unwrap().left, Some(1));
        assert_eq!(consume_armed(&store, "no_pass", true).unwrap().unwrap().status, EffectStatus::Done);
        assert!(armed(&store, "no_pass", true).unwrap().is_none());
    }

    #[test]
    fn start_rejects_passives() {
        let store = Store::open_in_memory().unwrap();
        let row = store.insert_item("thing", t0()).unwrap();
        assert!(start(&store, row, "thing", &Effect::LootLuck { add: 0.1 }, false, t0()).is_err());
        assert!(start(&store, row, "thing", &Effect::QuestChance { add: 0.1, len: None }, false, t0()).is_err());
        assert!(start(&store, row, "thing", &Effect::QuestTime { minutes: 5 }, false, t0()).is_err(), "positive quest_time is not armed");
        assert!(store.effects_with(&[EffectStatus::Queued, EffectStatus::Active]).unwrap().is_empty());
    }

    #[test]
    fn quest_chance_ticks_per_event() {
        let store = Store::open_in_memory().unwrap();
        use_effect(&store, &Effect::QuestChance { add: 0.1, len: Some(Length::Events(2)) }, false);
        use_effect(&store, &Effect::QuestChance { add: -0.05, len: Some(Length::Minutes(60)) }, true);
        assert!((tick_quest_chance(&store, t0()).unwrap() - 0.05).abs() < 1e-9);
        assert!((tick_quest_chance(&store, t0()).unwrap() - 0.05).abs() < 1e-9);
        assert!((tick_quest_chance(&store, t0()).unwrap() + 0.05).abs() < 1e-9, "the positive one ran out");
        assert_eq!(tick_quest_chance(&store, t0() + Duration::minutes(60)).unwrap(), 0.0);
    }

    #[test]
    fn equipped_effects_reads_charms() {
        let store = Store::open_in_memory().unwrap();
        let items = vec![parse_item(include_str!("../../assets/items/early_bird_charm.toml")).unwrap()];
        assert!(equipped_effects(&store, &items).unwrap().is_empty());
        let bag = store.insert_item("early_bird_charm", t0()).unwrap();
        assert!(equipped_effects(&store, &items).unwrap().is_empty(), "in the bag");
        store.set_item_state(bag, ItemState::Equipped, Some(1), t0()).unwrap();
        let ghost = store.insert_item("gone", t0()).unwrap();
        store.set_item_state(ghost, ItemState::Equipped, Some(2), t0()).unwrap();
        assert_eq!(equipped_effects(&store, &items).unwrap(), [Effect::FirstOfDay { kind: EventKind::Commit, bonus: 25 }]);
    }

    #[test]
    fn offer_bonus_sums_equipped_offer_time() {
        let store = Store::open_in_memory().unwrap();
        let items = vec![parse_item(include_str!("../../assets/items/patient_hourglass_charm.toml")).unwrap()];
        assert_eq!(offer_bonus_seconds(&store, &items).unwrap(), 0);
        let bag = store.insert_item("patient_hourglass_charm", t0()).unwrap();
        assert_eq!(offer_bonus_seconds(&store, &items).unwrap(), 0, "in the bag");
        store.set_item_state(bag, ItemState::Equipped, Some(1), t0()).unwrap();
        assert_eq!(offer_bonus_seconds(&store, &items).unwrap(), 30);
    }

    #[test]
    fn curse_end_cleans_equipped_charm() {
        let store = Store::open_in_memory().unwrap();
        let foot = parse_item(include_str!("../../assets/items/cursed_rabbits_foot.toml")).unwrap();
        let rules = Rules { items: vec![foot.clone()], ..Default::default() };
        let row = store.insert_item("cursed_rabbits_foot", t0()).unwrap();
        store.set_item_state(row, ItemState::Equipped, Some(1), t0()).unwrap();
        for e in &foot.curse {
            start(&store, row, &foot.id, e, true, t0()).unwrap();
        }
        // A bag item whose curse ends is not cleaned.
        let bag = store.insert_item("cursed_rabbits_foot", t0()).unwrap();
        start(&store, bag, &foot.id, &Effect::NoPass { offers: 1 }, true, t0()).unwrap();
        consume_armed(&store, "no_pass", true).unwrap();
        assert!(!store.item_row(bag).unwrap().unwrap().clean);

        for i in 0..19 {
            assert_eq!(commit(&store, &rules, i), 5);
        }
        assert!(!store.item_row(row).unwrap().unwrap().clean);
        assert_eq!(commit(&store, &rules, 19), 5);
        assert!(store.item_row(row).unwrap().unwrap().clean, "the curse ended");
        assert_eq!(commit(&store, &rules, 20), 10);
    }

    #[test]
    fn timed_curse_end_cleans_equipped_charm() {
        let store = Store::open_in_memory().unwrap();
        let row = store.insert_item("charm", t0()).unwrap();
        store.set_item_state(row, ItemState::Equipped, Some(1), t0()).unwrap();
        start(&store, row, "charm", &boost(&[], 0.5, Length::Minutes(10)), true, t0()).unwrap();
        running(&store, t0() + Duration::minutes(9)).unwrap();
        assert!(!store.item_row(row).unwrap().unwrap().clean);
        running(&store, t0() + Duration::minutes(10)).unwrap();
        assert!(store.item_row(row).unwrap().unwrap().clean);
    }
}
