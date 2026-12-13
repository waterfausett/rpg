//! Using items: consumables' effects, curses revealing themselves, Identify and Transmute.
use super::db::{EffectRow, EffectStatus, ItemRow, ItemState};
use super::def::{Category, Effect, ItemDef};
use super::effects;
use super::record::record;
use crate::config::Config;
use crate::engine::{finish, in_tx, Outcome};
use crate::event::EventKind;
use crate::quests::state::{active_view, complete, summon_candidates, view, QuestStatus, QuestView};
use crate::rules::{Rule, Rules, Tier};
use crate::store::{QuestRow, Store};
use crate::xp::level_for;
use anyhow::{anyhow, bail, Result};
use chrono::{DateTime, Duration, FixedOffset, Utc};
use serde_json::json;

/// What an item is used on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    None,
    Achievement,
    Item(i64),
    Box(i64),
}

/// The moment an item is used in, as the app sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UseCtx {
    pub offer_showing: bool,
    /// The quest id of the showing offer, if one is showing.
    pub offer_quest: Option<String>,
    pub quests_on: bool,
    pub dnd: bool,
}

/// Work a use leaves to the runtime: summoning offers, rerolling the showing one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    Summon { n: u32 },
    Reroll,
    /// A curse's summon. Its `forced_summon` effect row is armed too (so it survives a
    /// restart): when the runtime fires the summon it must consume that row with
    /// `effects::consume_armed(store, "forced_summon", true)`, or it would fire again.
    ForcedSummon,
}

/// What an Identify revealed: a hidden achievement's rule id, or a bag item's true id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Identified {
    Rule(String),
    Item { item_id: String, cursed: bool },
}

#[derive(Debug, Clone)]
pub struct UseResult {
    pub item_id: String,
    pub cursed: bool,
    pub identified: Option<Identified>,
    /// The active quest after an Hourglass or Shortcut (completed, if the Shortcut finished it).
    pub quest: Option<QuestView>,
    pub side: Vec<Side>,
    pub outcome: Outcome,
}

pub const NOT_IN_BAG: &str = "Not in your bag.";
pub const UNKNOWN_RELIC: &str = "Unknown relic.";
pub const NOT_USED: &str = "Charms are equipped, not used.";
pub const NO_QUEST: &str = "No active quest.";
pub const NO_OFFER: &str = "No offer showing.";
pub const NO_SUMMON: &str = "No quest can be summoned right now.";
pub const ON_OFFER: &str = "A quest is already on offer.";
pub const NO_REROLL: &str = "No other quest can be offered.";
pub const NOTHING_TO_IDENTIFY: &str = "Nothing left to identify.";
pub const PICK_BOX: &str = "Pick an unopened box.";
pub const CELESTIAL: &str = "Already celestial.";
pub const QUESTS_OFF: &str = "Quests are off.";
pub const DND: &str = "Do not disturb is on.";

fn category_name(c: Category) -> &'static str {
    match c {
        Category::Consumable => "consumable",
        Category::Charm => "charm",
        Category::Title => "title",
    }
}

fn tier_above(t: Tier) -> Option<Tier> {
    Some(match t {
        Tier::Bronze => Tier::Silver,
        Tier::Silver => Tier::Gold,
        Tier::Gold => Tier::Platinum,
        Tier::Platinum => Tier::Legendary,
        Tier::Legendary => Tier::Celestial,
        Tier::Celestial => return None,
    })
}

pub(super) fn def_of<'a>(items: &'a [ItemDef], item_id: &str) -> Option<&'a ItemDef> {
    items.iter().find(|d| d.id == item_id)
}

/// Bag row `row`, or `None` if it is missing or not in the bag.
fn in_bag(store: &Store, row: i64) -> Result<Option<ItemRow>> {
    Ok(store.item_row(row)?.filter(|r| r.state == ItemState::Bag))
}

/// The definition an item shows as: its disguise while it is cursed and not yet known, else
/// its own. `None` when `item_id` has no definition.
pub fn shown_as<'a>(store: &Store, items: &'a [ItemDef], item_id: &str) -> Result<Option<&'a ItemDef>> {
    let Some(def) = def_of(items, item_id) else { return Ok(None) };
    if def.is_cursed() && !store.is_known("item", &def.id)? {
        if let Some(disguise) = def.looks_like.as_deref().and_then(|id| def_of(items, id)) {
            return Ok(Some(disguise));
        }
    }
    Ok(Some(def))
}

/// The active quest, unless its deadline has passed (it fails at the next expiry check).
fn live_quest(store: &Store, now: DateTime<Utc>) -> Result<Option<QuestRow>> {
    Ok(store.active_quest()?.filter(|q| q.deadline >= now))
}

/// Enabled hidden rules never unlocked and not yet identified: what an Identify on an
/// achievement can reveal.
fn unidentified<'a>(store: &Store, rules: &'a Rules) -> Result<Vec<&'a Rule>> {
    let mut out = Vec::new();
    for r in rules.list.iter().filter(|r| r.hidden && r.enabled) {
        if !store.rule_ever_unlocked(&r.id)? && !store.is_known("rule", &r.id)? {
            out.push(r);
        }
    }
    Ok(out)
}

/// Whether `target` is the kind of target `def`'s effects take: Identify an achievement or an
/// item, Transmute a box, anything else nothing.
fn target_fits(def: &ItemDef, target: &Target) -> bool {
    if def.effects.contains(&Effect::Identify) {
        matches!(target, Target::Achievement | Target::Item(_))
    } else if def.effects.contains(&Effect::Transmute) {
        matches!(target, Target::Box(_))
    } else {
        *target == Target::None
    }
}

/// Whether bag row `row` can be used on `target` now. The inner `Err` is the reason shown on
/// the sheet; the outer one a store failure or a target of the wrong kind. An unknown cursed
/// item is checked as its disguise, so it is refused exactly when the real item would be; a
/// known one for its own effects. A curse is never checked.
#[allow(clippy::too_many_arguments)]
pub fn can_use(
    store: &Store,
    rules: &Rules,
    cfg: &Config,
    row: i64,
    target: &Target,
    ctx: &UseCtx,
    now: DateTime<Utc>,
    tz: FixedOffset,
) -> Result<Result<(), String>> {
    let refuse = |reason: &str| Ok(Err(reason.to_string()));
    let Some(item) = in_bag(store, row)? else { return refuse(NOT_IN_BAG) };
    let Some(shown) = shown_as(store, &rules.items, &item.item_id)? else { return refuse(UNKNOWN_RELIC) };
    if matches!(shown.category, Category::Charm | Category::Title) {
        return refuse(NOT_USED);
    }
    if !target_fits(shown, target) {
        bail!("{} can't be used on {target:?}", shown.id);
    }
    for e in &shown.effects {
        match e {
            Effect::QuestTime { minutes } if *minutes > 0 => {
                if live_quest(store, now)?.is_none() {
                    return refuse(NO_QUEST);
                }
            }
            Effect::Shortcut => {
                if live_quest(store, now)?.is_none() {
                    return refuse(NO_QUEST);
                }
            }
            Effect::Reroll => {
                if !ctx.offer_showing {
                    return refuse(NO_OFFER);
                }
                if summon_candidates(store, &rules.quests, cfg, now, tz, ctx.offer_quest.as_deref())?.is_empty() {
                    return refuse(NO_REROLL);
                }
            }
            Effect::SummonQuest | Effect::SummonChoice { .. } => {
                if !ctx.quests_on {
                    return refuse(QUESTS_OFF);
                }
                if ctx.dnd {
                    return refuse(DND);
                }
                if ctx.offer_showing {
                    return refuse(ON_OFFER);
                }
                if summon_candidates(store, &rules.quests, cfg, now, tz, None)?.is_empty() {
                    return refuse(NO_SUMMON);
                }
            }
            Effect::Identify => match *target {
                Target::Achievement => {
                    if unidentified(store, rules)?.is_empty() {
                        return refuse(NOTHING_TO_IDENTIFY);
                    }
                }
                Target::Item(r) => {
                    let Some(other) = in_bag(store, r)?.filter(|o| o.id != row) else { return refuse(NOT_IN_BAG) };
                    if def_of(&rules.items, &other.item_id).is_none() {
                        return refuse(UNKNOWN_RELIC);
                    }
                }
                _ => {}
            },
            Effect::Transmute => {
                if let Target::Box(b) = *target {
                    let Some(bx) = store.box_row(b)?.filter(|bx| bx.opened_at.is_none()) else { return refuse(PICK_BOX) };
                    if bx.tier == Tier::Celestial {
                        return refuse(CELESTIAL);
                    }
                }
            }
            _ => {}
        }
    }
    Ok(Ok(()))
}

/// Use bag row `row` on `target`: one transaction. Refused (an error with the reason, nothing
/// consumed) unless [`can_use`] allows it, which checks an unknown curse as its disguise. Runs
/// the item's true effects, and its curse too when it
/// is cursed, marks the row used and records `item_used`; a cursed item whose id wasn't known
/// yet becomes known and records `curse_revealed` (`how = "used"`). Effects the runtime must
/// carry out are in `side`; for [`Side::ForcedSummon`] the runtime consumes the armed
/// `forced_summon` row (`effects::consume_armed(store, "forced_summon", true)`) when it fires the
/// summon, so it isn't fired twice.
#[allow(clippy::too_many_arguments)]
pub fn use_item(
    store: &Store,
    rules: &Rules,
    cfg: &Config,
    row: i64,
    target: &Target,
    ctx: &UseCtx,
    now: DateTime<Utc>,
    tz: FixedOffset,
    roll: &mut dyn FnMut() -> f64,
) -> Result<UseResult> {
    in_tx(store, || {
        if let Err(reason) = can_use(store, rules, cfg, row, target, ctx, now, tz)? {
            bail!(reason);
        }
        let item = in_bag(store, row)?.ok_or_else(|| anyhow!("item {row} is not in the bag"))?;
        let def = def_of(&rules.items, &item.item_id).ok_or_else(|| anyhow!("no definition for {}", item.item_id))?;
        let before = store.total_xp()?;
        let cursed = def.is_cursed();
        let mut res = UseResult {
            item_id: def.id.clone(),
            cursed,
            identified: None,
            quest: None,
            side: Vec::new(),
            outcome: Outcome::default(),
        };
        // Read before the effects run: an Identify on another copy could mark it known.
        let revealing = cursed && !store.is_known("item", &def.id)?;
        let mut out = Outcome::default();
        let all = def.effects.iter().map(|e| (e, false)).chain(def.curse.iter().map(|e| (e, true)));
        for (e, curse) in all {
            apply(store, rules, cfg, row, def, e, curse, target, now, tz, roll, &mut res, &mut out)?;
        }
        store.set_item_state(row, ItemState::Used, None, now)?;
        let data = json!({ "item_id": def.id, "category": category_name(def.category), "cursed": cursed });
        record(store, rules, cfg, EventKind::ItemUsed, data, now, tz, &mut out)?;
        if revealing {
            store.mark_known("item", &def.id, now)?;
            let data = json!({ "item_id": def.id, "how": "used" });
            record(store, rules, cfg, EventKind::CurseRevealed, data, now, tz, &mut out)?;
        }
        finish(store, cfg, before, &mut out)?;
        res.outcome = out;
        Ok(res)
    })
}

/// Run one effect of a use. Instant effects act here; lasting and armed ones are started.
#[allow(clippy::too_many_arguments)]
fn apply(
    store: &Store,
    rules: &Rules,
    cfg: &Config,
    row: i64,
    def: &ItemDef,
    e: &Effect,
    curse: bool,
    target: &Target,
    now: DateTime<Utc>,
    tz: FixedOffset,
    roll: &mut dyn FnMut() -> f64,
    res: &mut UseResult,
    out: &mut Outcome,
) -> Result<()> {
    match e {
        Effect::QuestTime { minutes } if *minutes > 0 => {
            let q = live_quest(store, now)?.ok_or_else(|| anyhow!("no active quest"))?;
            store.set_quest_deadline(q.id, q.deadline + Duration::minutes(i64::from(*minutes)))?;
            res.quest = active_view(store)?;
        }
        Effect::Shortcut => {
            let mut q = live_quest(store, now)?.ok_or_else(|| anyhow!("no active quest"))?;
            let needs: Vec<u32> = view(&q, QuestStatus::Active).steps.iter().map(|s| s.need).collect();
            q.progress.resize(needs.len(), 0);
            if let Some(i) = (0..needs.len()).find(|&i| q.progress[i] < needs[i]) {
                q.progress[i] = needs[i];
                store.set_quest_progress(q.id, &q.progress)?;
            }
            if q.progress.iter().zip(&needs).all(|(have, need)| have >= need) {
                complete(store, rules, cfg, &mut q, now, tz, out)?;
                res.quest = out.quest.clone();
            } else {
                res.quest = Some(view(&q, QuestStatus::Active));
            }
        }
        Effect::Identify => res.identified = Some(identify(store, rules, cfg, target, now, tz, roll, out)?),
        Effect::Transmute => {
            let Target::Box(b) = *target else { bail!("transmute needs a box") };
            let bx = store.box_row(b)?.ok_or_else(|| anyhow!("no such box {b}"))?;
            let up = tier_above(bx.tier).ok_or_else(|| anyhow!("box {b} is already celestial"))?;
            store.set_box_tier(b, up)?;
        }
        Effect::SummonQuest => res.side.push(Side::Summon { n: 1 }),
        Effect::SummonChoice { n } => res.side.push(Side::Summon { n: *n }),
        Effect::Reroll => res.side.push(Side::Reroll),
        Effect::ForcedSummon => {
            // Armed too, so a forced summon survives a restart until the runtime fires it.
            effects::start(store, row, &def.id, e, curse, now)?;
            res.side.push(Side::ForcedSummon);
        }
        other => effects::start(store, row, &def.id, other, curse, now)?,
    }
    Ok(())
}

/// Identify `target`: a random unidentified hidden achievement becomes known (not unlocked), or
/// a bag item shows what it really is, revealing its curse if it has one not known yet.
#[allow(clippy::too_many_arguments)]
fn identify(
    store: &Store,
    rules: &Rules,
    cfg: &Config,
    target: &Target,
    now: DateTime<Utc>,
    tz: FixedOffset,
    roll: &mut dyn FnMut() -> f64,
    out: &mut Outcome,
) -> Result<Identified> {
    match *target {
        Target::Achievement => {
            let left = unidentified(store, rules)?;
            if left.is_empty() {
                bail!(NOTHING_TO_IDENTIFY);
            }
            let i = ((roll().clamp(0.0, 1.0) * left.len() as f64) as usize).min(left.len() - 1);
            let id = left[i].id.clone();
            store.mark_known("rule", &id, now)?;
            record(store, rules, cfg, EventKind::ItemIdentified, json!({ "achievement_id": id }), now, tz, out)?;
            Ok(Identified::Rule(id))
        }
        Target::Item(r) => {
            let other = in_bag(store, r)?.ok_or_else(|| anyhow!("item {r} is not in the bag"))?;
            let def = def_of(&rules.items, &other.item_id).ok_or_else(|| anyhow!("no definition for {}", other.item_id))?;
            let cursed = def.is_cursed();
            let revealing = cursed && !store.is_known("item", &def.id)?;
            if revealing {
                store.mark_known("item", &def.id, now)?;
            }
            let data = json!({ "item_id": def.id, "cursed": cursed });
            record(store, rules, cfg, EventKind::ItemIdentified, data, now, tz, out)?;
            if revealing {
                let data = json!({ "item_id": def.id, "how": "identified" });
                record(store, rules, cfg, EventKind::CurseRevealed, data, now, tz, out)?;
            }
            Ok(Identified::Item { item_id: def.id.clone(), cursed })
        }
        _ => bail!("identify needs an achievement or an item"),
    }
}

pub const NOT_A_CHARM: &str = "Not a charm.";
pub const NO_FREE_SLOT: &str = "No free slot.";
pub const ALREADY_WEARING: &str = "Already wearing one.";
pub const NOT_EQUIPPED: &str = "Not equipped.";
pub const STUCK: &str = "Cursed. It won't come off.";
pub const NEEDS_THREE: &str = "Combining needs 3 copies.";
pub const NEEDS_CLEAN: &str = "Combining needs 3 clean copies.";
pub const NO_UPGRADE: &str = "This doesn't combine.";
pub const NOT_A_TITLE: &str = "Not a title.";
/// Meta key naming the bag row of the worn title.
const TITLE_KEY: &str = "loot_title";

/// Every refusal reason: the messages the sheet shows verbatim.
pub const REASONS: &[&str] = &[
    NOT_IN_BAG, UNKNOWN_RELIC, NOT_USED, NO_QUEST, NO_OFFER, NO_SUMMON, ON_OFFER, NO_REROLL, NOTHING_TO_IDENTIFY, PICK_BOX,
    CELESTIAL, QUESTS_OFF, DND, NOT_A_CHARM, NO_FREE_SLOT, ALREADY_WEARING, NOT_EQUIPPED, STUCK, NEEDS_THREE, NEEDS_CLEAN,
    NO_UPGRADE, NOT_A_TITLE,
];

/// Whether `msg` is one of the refusal [`REASONS`] (not a failure).
pub fn is_reason(msg: &str) -> bool {
    REASONS.contains(&msg)
}

/// Whether equipped row `row` has a curse effect that hasn't run out (it can't come off).
fn stuck(store: &Store, row: i64, now: DateTime<Utc>) -> Result<bool> {
    // Ends any curse whose minutes ran out first.
    effects::running(store, now)?;
    let open = store.effects_with(&[EffectStatus::Queued, EffectStatus::Active])?;
    Ok(curse_holds(&open, row, now))
}

/// Whether `effects` hold a curse on item row `row` that hasn't run out at `now`: one not
/// `Done`, and not an active one whose `ends_at` is at or before `now`. Reads nothing.
pub(super) fn curse_holds(effects: &[EffectRow], row: i64, now: DateTime<Utc>) -> bool {
    effects.iter().any(|e| {
        let ran_out = e.status == EffectStatus::Active && e.ends_at.is_some_and(|end| end <= now);
        e.item_row == row && e.curse && e.status != EffectStatus::Done && !ran_out
    })
}

/// Unequip the most recently equipped charms beyond the slot count, skipping stuck cursed ones,
/// and move what stays into slots that exist. The caller holds the transaction.
fn reconcile(store: &Store, cfg: &Config, now: DateTime<Utc>) -> Result<Vec<i64>> {
    let slots = cfg.loot.slots_for_level(level_for(store.total_xp()?, &cfg.levels)) as usize;
    let mut worn = store.items_in(ItemState::Equipped)?;
    worn.sort_by(|a, b| b.equipped_at.cmp(&a.equipped_at).then(b.id.cmp(&a.id)));
    let mut off = Vec::new();
    let mut left = worn.len();
    for r in &worn {
        if left <= slots {
            break;
        }
        if !stuck(store, r.id, now)? {
            store.set_item_state(r.id, ItemState::Bag, None, now)?;
            off.push(r.id);
            left -= 1;
        }
    }
    let kept: Vec<&ItemRow> = worn.iter().filter(|r| !off.contains(&r.id)).collect();
    let mut taken: Vec<u32> = kept.iter().filter_map(|r| r.slot).filter(|&s| s >= 1 && s as usize <= slots).collect();
    for r in kept.iter().rev() {
        if r.slot.is_some_and(|s| s >= 1 && s as usize <= slots) {
            continue;
        }
        if let Some(free) = (1..=slots as u32).find(|s| !taken.contains(s)) {
            taken.push(free);
            // Keep `equipped_at`, so the order of who goes first doesn't change.
            store.set_item_state(r.id, ItemState::Equipped, Some(free), r.equipped_at.unwrap_or(now))?;
        }
    }
    Ok(off)
}

/// Fit the equipped charms to the slots the current level has (only fewer when `slot_levels`
/// or the `[levels]` curve was edited): one transaction. Returns the rows unequipped.
pub fn reconcile_slots(store: &Store, cfg: &Config, now: DateTime<Utc>) -> Result<Vec<i64>> {
    in_tx(store, || reconcile(store, cfg, now))
}

/// Equip bag charm `row` in the lowest free slot: one transaction. A cursed copy that isn't
/// clean starts its curse; if its id wasn't known yet it becomes known and records
/// `curse_revealed` (`how = "equipped"`).
pub fn equip(store: &Store, rules: &Rules, cfg: &Config, row: i64, now: DateTime<Utc>, tz: FixedOffset) -> Result<Outcome> {
    in_tx(store, || {
        reconcile(store, cfg, now)?;
        let item = in_bag(store, row)?.ok_or_else(|| anyhow!(NOT_IN_BAG))?;
        let def = def_of(&rules.items, &item.item_id).ok_or_else(|| anyhow!(UNKNOWN_RELIC))?;
        if def.category != Category::Charm {
            bail!(NOT_A_CHARM);
        }
        let worn = store.items_in(ItemState::Equipped)?;
        if worn.iter().any(|r| r.item_id == item.item_id) {
            bail!(ALREADY_WEARING);
        }
        let slots = cfg.loot.slots_for_level(level_for(store.total_xp()?, &cfg.levels));
        let free = (1..=slots).find(|s| !worn.iter().any(|r| r.slot == Some(*s)));
        let Some(slot) = free.filter(|_| worn.len() < slots as usize) else { bail!(NO_FREE_SLOT) };
        let before = store.total_xp()?;
        let mut out = Outcome::default();
        store.set_item_state(row, ItemState::Equipped, Some(slot), now)?;
        if def.is_cursed() && !item.clean {
            for e in &def.curse {
                effects::start(store, row, &def.id, e, true, now)?;
            }
            if !store.is_known("item", &def.id)? {
                store.mark_known("item", &def.id, now)?;
                let data = json!({ "item_id": def.id, "how": "equipped" });
                record(store, rules, cfg, EventKind::CurseRevealed, data, now, tz, &mut out)?;
            }
        }
        finish(store, cfg, before, &mut out)?;
        Ok(out)
    })
}

/// Put equipped `row` back in the bag: one transaction. Refused while its curse runs.
pub fn unequip(store: &Store, row: i64, now: DateTime<Utc>) -> Result<()> {
    in_tx(store, || {
        store.item_row(row)?.filter(|r| r.state == ItemState::Equipped).ok_or_else(|| anyhow!(NOT_EQUIPPED))?;
        if stuck(store, row, now)? {
            bail!(STUCK);
        }
        store.set_item_state(row, ItemState::Bag, None, now)
    })
}

/// Combine 3 known-clean bag copies of `item_id` into one of the charm it upgrades to: one
/// transaction. The copies are used up and `charm_combined` (`from`, `to`) is recorded.
/// Returns the new bag row.
pub fn combine(store: &Store, rules: &Rules, cfg: &Config, item_id: &str, now: DateTime<Utc>, tz: FixedOffset) -> Result<(i64, Outcome)> {
    in_tx(store, || {
        let def = def_of(&rules.items, item_id).ok_or_else(|| anyhow!(UNKNOWN_RELIC))?;
        let to = def.upgrades_to.as_deref().ok_or_else(|| anyhow!(NO_UPGRADE))?;
        let up = def_of(&rules.items, to).ok_or_else(|| anyhow!(UNKNOWN_RELIC))?;
        let copies: Vec<ItemRow> = store.items_in(ItemState::Bag)?.into_iter().filter(|r| r.item_id == item_id).collect();
        if copies.len() < 3 {
            bail!(NEEDS_THREE);
        }
        let clean: Vec<&ItemRow> = copies.iter().filter(|r| !def.is_cursed() || r.clean).take(3).collect();
        if clean.len() < 3 {
            bail!(NEEDS_CLEAN);
        }
        let before = store.total_xp()?;
        let mut out = Outcome::default();
        for r in clean {
            store.set_item_state(r.id, ItemState::Used, None, now)?;
        }
        let new_row = store.insert_item(&up.id, now)?;
        let data = json!({ "from": def.id, "to": up.id });
        record(store, rules, cfg, EventKind::CharmCombined, data, now, tz, &mut out)?;
        finish(store, cfg, before, &mut out)?;
        Ok((new_row, out))
    })
}

/// Wear bag title `row`, or take the worn one off with `None`: one transaction. A worn title
/// stays in the bag; the meta key names it.
pub fn wear_title(store: &Store, rules: &Rules, row: Option<i64>) -> Result<()> {
    in_tx(store, || {
        let Some(row) = row else { return store.meta_set(TITLE_KEY, "") };
        let item = in_bag(store, row)?.ok_or_else(|| anyhow!(NOT_IN_BAG))?;
        let def = def_of(&rules.items, &item.item_id).ok_or_else(|| anyhow!(UNKNOWN_RELIC))?;
        if def.category != Category::Title {
            bail!(NOT_A_TITLE);
        }
        store.meta_set(TITLE_KEY, &row.to_string())
    })
}

/// The worn title's text, or `None` if none is worn, its row has left the bag, or its
/// definition is gone.
pub fn worn_title(store: &Store, rules: &Rules) -> Result<Option<String>> {
    let Some(item) = worn_title_row(store)? else { return Ok(None) };
    let Some(def) = def_of(&rules.items, &item.item_id) else { return Ok(None) };
    Ok(def.effects.iter().find_map(|e| match e {
        Effect::Title { text } => Some(text.clone()),
        _ => None,
    }))
}

/// The bag row the worn-title meta key names, if it is still in the bag.
pub(super) fn worn_title_row(store: &Store) -> Result<Option<ItemRow>> {
    let Some(row) = store.meta_get(TITLE_KEY)?.and_then(|v| v.parse::<i64>().ok()) else { return Ok(None) };
    in_bag(store, row)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::process;
    use crate::event::{Event, EventKind, Source};
    use crate::loot::{effects, parse_item, EffectStatus, ItemState};
    use crate::quests::state::{accept, offer_for, QuestStatus};
    use crate::quests::{parse_quest, QuestDef};
    use crate::rules::{parse_rule, Tier};
    use chrono::Duration;
    use serde_json::json;

    const TONIC: &str = include_str!("../../assets/items/tonic_of_focus.toml");
    const HEX: &str = include_str!("../../assets/items/hex_of_the_hasty_hand.toml");
    const HOURGLASS: &str = include_str!("../../assets/items/hourglass.toml");
    const SHORTCUT: &str = include_str!("../../assets/items/shortcut_scroll.toml");
    const IDENTIFY: &str = include_str!("../../assets/items/scroll_of_identify.toml");
    const TRANSMUTER: &str = include_str!("../../assets/items/transmuter.toml");
    const HORN: &str = include_str!("../../assets/items/summoning_horn.toml");
    const JINXED: &str = include_str!("../../assets/items/jinxed_horn.toml");
    const CROSSROADS: &str = include_str!("../../assets/items/crossroads_horn.toml");
    const REROLL: &str = include_str!("../../assets/items/reroll_die.toml");
    const RABBIT: &str = include_str!("../../assets/items/rabbits_foot.toml");
    const TITLE: &str = include_str!("../../assets/items/title_merger_of_branches.toml");

    fn tz() -> FixedOffset {
        FixedOffset::east_opt(0).unwrap()
    }

    fn t0() -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2026-01-05T10:00:00Z").unwrap().with_timezone(&Utc)
    }

    fn mins(m: i64) -> DateTime<Utc> {
        t0() + Duration::minutes(m)
    }

    fn rules_with(items: &[&str]) -> Rules {
        Rules { items: items.iter().map(|t| parse_item(t).unwrap()).collect(), ..Default::default() }
    }

    fn ctx() -> UseCtx {
        UseCtx { offer_showing: false, offer_quest: None, quests_on: true, dnd: false }
    }

    fn bag(store: &Store, id: &str) -> i64 {
        store.insert_item(id, t0()).unwrap()
    }

    fn state(store: &Store, row: i64) -> ItemState {
        store.item_row(row).unwrap().unwrap().state
    }

    fn check(store: &Store, rules: &Rules, row: i64, target: Target, ctx: UseCtx) -> Result<(), String> {
        can_use(store, rules, &Config::default(), row, &target, &ctx, t0(), tz()).unwrap()
    }

    fn use_with(store: &Store, rules: &Rules, row: i64, target: Target, ctx: UseCtx, roll: f64) -> Result<UseResult> {
        use_item(store, rules, &Config::default(), row, &target, &ctx, t0(), tz(), &mut || roll)
    }

    fn use_on(store: &Store, rules: &Rules, row: i64, target: Target) -> Result<UseResult> {
        use_with(store, rules, row, target, ctx(), 0.0)
    }

    /// `can_use` and `use_item` both refuse with `reason`.
    fn refusal(store: &Store, rules: &Rules, row: i64, target: Target, ctx: UseCtx, reason: &str) {
        assert_eq!(check(store, rules, row, target, ctx.clone()), Err(reason.to_string()));
        let err = use_with(store, rules, row, target, ctx, 0.0).unwrap_err();
        assert_eq!(err.to_string(), reason);
    }

    /// `use_item` refuses with `reason`, and the bag row stays in the bag.
    fn refused(store: &Store, rules: &Rules, row: i64, target: Target, ctx: UseCtx, reason: &str) {
        refusal(store, rules, row, target, ctx, reason);
        assert_eq!(state(store, row), ItemState::Bag, "nothing consumed");
    }

    fn events(store: &Store, kind: EventKind) -> Vec<Event> {
        store.events_of(&[kind], None).unwrap()
    }

    /// Base exp of a commit at `at`.
    fn commit(store: &Store, rules: &Rules, at: DateTime<Utc>) -> u64 {
        let mut ev = Event::new(EventKind::Commit, Source::Git, Some("r".into()), json!({ "branch": "feat/x" }));
        ev.ts = at;
        let o = process(store, rules, &Config::default(), &ev, &[], tz()).unwrap();
        o.xp_gains.iter().filter(|g| g.achievement.is_none()).map(|g| g.amount).sum()
    }

    /// A quest triggered by a commit, with `steps`.
    fn quest(steps: &str) -> QuestDef {
        parse_quest(&format!(
            "id = \"easy\"\nname = \"Easy\"\ntier = \"bronze\"\ntrigger = [\"commit\"]\nchance = 1.0\nminutes = 30\nsteps = {steps}\nfallback = \"f\"\n"
        ))
        .unwrap()
    }

    /// Store a commit a minute ago, offer `def` for it and accept at `t0`: deadline `mins(30)`.
    fn start_quest(store: &Store, def: &QuestDef) -> QuestView {
        let mut ev = Event::new(EventKind::Commit, Source::Git, Some("r".into()), json!({ "branch": "feat/x" }));
        ev.ts = mins(-1);
        process(store, &Rules::default(), &Config::default(), &ev, &[], tz()).unwrap();
        let offer = offer_for(store, std::slice::from_ref(def), &[], &Config::default(), &ev, t0(), tz(), &mut || 0.0)
            .unwrap()
            .expect("offer");
        accept(store, &offer, t0()).unwrap()
    }

    #[test]
    fn use_tonic_starts_effect_and_consumes() {
        let store = Store::open_in_memory().unwrap();
        let rules = rules_with(&[TONIC]);
        let row = bag(&store, "tonic_of_focus");
        assert!(use_on(&store, &rules, row, Target::Box(1)).is_err(), "a tonic takes no target");
        assert_eq!(state(&store, row), ItemState::Bag);

        let r = use_on(&store, &rules, row, Target::None).unwrap();
        assert_eq!((r.item_id.as_str(), r.cursed), ("tonic_of_focus", false));
        assert!(r.side.is_empty() && r.identified.is_none() && r.quest.is_none());
        assert_eq!(state(&store, row), ItemState::Used);
        let running = effects::running(&store, t0()).unwrap();
        assert_eq!(running.len(), 1);
        assert_eq!((running[0].item_row, running[0].curse), (row, false));
        let used = events(&store, EventKind::ItemUsed);
        assert_eq!(used.len(), 1);
        assert_eq!(used[0].data, json!({ "item_id": "tonic_of_focus", "category": "consumable", "cursed": false }));
        assert!(events(&store, EventKind::CurseRevealed).is_empty());
        assert_eq!(commit(&store, &rules, mins(1)), 15, "10 x 1.5");

        refusal(&store, &rules, row, Target::None, ctx(), "Not in your bag.");
        refusal(&store, &rules, 999, Target::None, ctx(), "Not in your bag.");
        assert_eq!(events(&store, EventKind::ItemUsed).len(), 1, "a refused use records nothing");
    }

    #[test]
    fn charms_and_titles_are_not_used() {
        let store = Store::open_in_memory().unwrap();
        let rules = rules_with(&[RABBIT, TITLE]);
        let foot = bag(&store, "rabbits_foot");
        refused(&store, &rules, foot, Target::None, ctx(), "Charms are equipped, not used.");
        let title = bag(&store, &rules.items[1].id);
        refused(&store, &rules, title, Target::None, ctx(), "Charms are equipped, not used.");
    }

    #[test]
    fn cursed_use_runs_both_and_reveals() {
        let store = Store::open_in_memory().unwrap();
        let rules = rules_with(&[TONIC, HEX]);
        let row = bag(&store, "hex_of_the_hasty_hand");
        let r = use_on(&store, &rules, row, Target::None).unwrap();
        assert_eq!((r.item_id.as_str(), r.cursed), ("hex_of_the_hasty_hand", true));
        assert_eq!(state(&store, row), ItemState::Used);
        let active = store.effects_with(&[EffectStatus::Active]).unwrap();
        assert_eq!(active.iter().map(|e| (e.key.as_str(), e.curse)).collect::<Vec<_>>(), [("xp_boost:commit", false), ("no_pass", true)]);
        assert!(effects::armed(&store, "no_pass", true).unwrap().is_some());
        assert!(store.is_known("item", "hex_of_the_hasty_hand").unwrap());
        let used = events(&store, EventKind::ItemUsed);
        assert_eq!(used[0].data["cursed"], true);
        let revealed = events(&store, EventKind::CurseRevealed);
        assert_eq!(revealed.len(), 1);
        assert_eq!(revealed[0].data, json!({ "item_id": "hex_of_the_hasty_hand", "how": "used" }));
        assert_eq!(commit(&store, &rules, mins(1)), 20, "the upside runs: 10 x 2");
    }

    #[test]
    fn use_item_outcome_lists_its_events() {
        let store = Store::open_in_memory().unwrap();
        let rules = rules_with(&[TONIC, HEX]);
        let row = bag(&store, "hex_of_the_hasty_hand");
        let r = use_on(&store, &rules, row, Target::None).unwrap();
        let kinds: Vec<EventKind> = r.outcome.loot_events.iter().map(|e| e.kind).collect();
        assert_eq!(kinds, [EventKind::ItemUsed, EventKind::CurseRevealed]);
        assert_eq!(r.outcome.loot_events[0].id, events(&store, EventKind::ItemUsed)[0].id);
    }

    #[test]
    fn known_cursed_checks_its_true_upside() {
        let store = Store::open_in_memory().unwrap();
        let rules = rules_with(&[HORN, JINXED]);
        // Known, so its true def is checked: the upside is quest_reward, no summon needed, and
        // the forced_summon curse isn't checked (no quest could be summoned now).
        store.mark_known("item", "jinxed_horn", t0()).unwrap();
        let row = bag(&store, "jinxed_horn");
        assert_eq!(check(&store, &rules, row, Target::None, UseCtx { quests_on: false, dnd: true, ..ctx() }), Ok(()));
        let r = use_on(&store, &rules, row, Target::None).unwrap();
        assert!(r.cursed);
        assert_eq!(r.side, [Side::ForcedSummon]);
        assert!(effects::armed(&store, "quest_reward", false).unwrap().is_some());
        let forced = effects::armed(&store, "forced_summon", true).unwrap().expect("forced summon armed");
        assert_eq!((forced.item_row, forced.left), (row, Some(1)));
        assert!(store.is_known("item", "jinxed_horn").unwrap());
    }

    #[test]
    fn unknown_cursed_is_checked_as_its_disguise() {
        let mut rules = rules_with(&[HORN, JINXED]);
        rules.quests = vec![quest("[{ kind = \"push\" }]")];

        // During an active quest a real horn can't summon, so neither can the disguised one,
        // and nothing is consumed or revealed.
        let store = Store::open_in_memory().unwrap();
        start_quest(&store, &rules.quests[0]);
        let real = bag(&store, "summoning_horn");
        let jinxed = bag(&store, "jinxed_horn");
        refused(&store, &rules, real, Target::None, ctx(), NO_SUMMON);
        refused(&store, &rules, jinxed, Target::None, ctx(), NO_SUMMON);
        assert!(!store.is_known("item", "jinxed_horn").unwrap());
        assert!(events(&store, EventKind::ItemUsed).is_empty());
        // The disguise's reasons come in its order.
        for (c, reason) in [
            (UseCtx { quests_on: false, dnd: true, ..ctx() }, QUESTS_OFF),
            (UseCtx { dnd: true, offer_showing: true, ..ctx() }, DND),
            (UseCtx { offer_showing: true, ..ctx() }, ON_OFFER),
        ] {
            refused(&store, &rules, jinxed, Target::None, c, reason);
        }

        // When a real horn could summon, the disguised one runs its true effects and curse.
        let store = Store::open_in_memory().unwrap();
        commit(&store, &rules, mins(-10));
        let jinxed = bag(&store, "jinxed_horn");
        let r = use_on(&store, &rules, jinxed, Target::None).unwrap();
        assert_eq!(r.side, [Side::ForcedSummon], "no summon of its own");
        assert!(effects::armed(&store, "quest_reward", false).unwrap().is_some());
        assert!(store.is_known("item", "jinxed_horn").unwrap());
    }

    #[test]
    fn unknown_curse_shows_disguise() {
        let store = Store::open_in_memory().unwrap();
        let rules = rules_with(&[TONIC, HEX]);
        let shown = shown_as(&store, &rules.items, "hex_of_the_hasty_hand").unwrap().unwrap();
        assert_eq!((shown.id.as_str(), shown.name.as_str()), ("tonic_of_focus", "Tonic of Focus"));
        assert_eq!(shown_as(&store, &rules.items, "tonic_of_focus").unwrap().unwrap().id, "tonic_of_focus");
        assert!(shown_as(&store, &rules.items, "nope").unwrap().is_none());
    }

    #[test]
    fn known_curse_shows_true_name_for_all_copies() {
        let store = Store::open_in_memory().unwrap();
        let rules = rules_with(&[TONIC, HEX]);
        let first = bag(&store, "hex_of_the_hasty_hand");
        let held = bag(&store, "hex_of_the_hasty_hand");
        use_on(&store, &rules, first, Target::None).unwrap();
        let _found_later = bag(&store, "hex_of_the_hasty_hand");
        let shown = shown_as(&store, &rules.items, "hex_of_the_hasty_hand").unwrap().unwrap();
        assert_eq!(shown.name, "Hex of the Hasty Hand");
        // A known curse is still usable.
        assert!(use_on(&store, &rules, held, Target::None).unwrap().cursed);
    }

    #[test]
    fn known_curse_reveals_once() {
        let store = Store::open_in_memory().unwrap();
        let rules = rules_with(&[TONIC, HEX, IDENTIFY]);
        let first = bag(&store, "hex_of_the_hasty_hand");
        let second = bag(&store, "hex_of_the_hasty_hand");
        let third = bag(&store, "hex_of_the_hasty_hand");
        use_on(&store, &rules, first, Target::None).unwrap();
        assert_eq!(events(&store, EventKind::CurseRevealed).len(), 1);
        // Using another copy of a known curse reveals nothing new.
        use_with(&store, &rules, second, Target::None, ctx(), 0.0).unwrap();
        assert_eq!(events(&store, EventKind::CurseRevealed).len(), 1, "no second reveal on use");
        assert_eq!(events(&store, EventKind::ItemUsed).len(), 2);
        // Identifying a known curse still records the identify, but no reveal.
        let scroll = bag(&store, "scroll_of_identify");
        let r = use_on(&store, &rules, scroll, Target::Item(third)).unwrap();
        assert_eq!(r.identified, Some(Identified::Item { item_id: "hex_of_the_hasty_hand".into(), cursed: true }));
        assert_eq!(events(&store, EventKind::ItemIdentified).len(), 1);
        assert_eq!(events(&store, EventKind::CurseRevealed).len(), 1, "no second reveal on identify");
    }

    #[test]
    fn identify_item_reveals_without_using() {
        let store = Store::open_in_memory().unwrap();
        let rules = rules_with(&[TONIC, HEX, IDENTIFY]);
        let hex = bag(&store, "hex_of_the_hasty_hand");
        let tonic = bag(&store, "tonic_of_focus");
        let scroll = bag(&store, "scroll_of_identify");
        assert!(use_on(&store, &rules, scroll, Target::None).is_err(), "identify needs a target");
        assert!(use_on(&store, &rules, scroll, Target::Box(1)).is_err());
        refused(&store, &rules, scroll, Target::Item(scroll), ctx(), "Not in your bag.");
        refused(&store, &rules, scroll, Target::Item(999), ctx(), "Not in your bag.");
        let gone = bag(&store, "tonic_of_focus");
        store.set_item_state(gone, ItemState::Used, None, t0()).unwrap();
        refused(&store, &rules, scroll, Target::Item(gone), ctx(), "Not in your bag.");

        let r = use_on(&store, &rules, scroll, Target::Item(hex)).unwrap();
        assert_eq!(r.identified, Some(Identified::Item { item_id: "hex_of_the_hasty_hand".into(), cursed: true }));
        assert!(!r.cursed);
        assert_eq!(state(&store, hex), ItemState::Bag, "identified, not used");
        assert_eq!(state(&store, scroll), ItemState::Used);
        assert!(store.effects_with(&[EffectStatus::Active, EffectStatus::Queued]).unwrap().is_empty());
        assert!(store.is_known("item", "hex_of_the_hasty_hand").unwrap());
        assert_eq!(shown_as(&store, &rules.items, "hex_of_the_hasty_hand").unwrap().unwrap().name, "Hex of the Hasty Hand");
        let ident = events(&store, EventKind::ItemIdentified);
        assert_eq!(ident[0].data, json!({ "item_id": "hex_of_the_hasty_hand", "cursed": true }));
        let revealed = events(&store, EventKind::CurseRevealed);
        assert_eq!(revealed[0].data, json!({ "item_id": "hex_of_the_hasty_hand", "how": "identified" }));

        let scroll = bag(&store, "scroll_of_identify");
        let r = use_on(&store, &rules, scroll, Target::Item(tonic)).unwrap();
        assert_eq!(r.identified, Some(Identified::Item { item_id: "tonic_of_focus".into(), cursed: false }));
        assert!(!store.is_known("item", "tonic_of_focus").unwrap());
        assert_eq!(events(&store, EventKind::ItemIdentified)[1].data, json!({ "item_id": "tonic_of_focus", "cursed": false }));
        assert_eq!(events(&store, EventKind::CurseRevealed).len(), 1);
        assert_eq!(state(&store, tonic), ItemState::Bag);
    }

    fn hidden_rule(id: &str, trigger: &str) -> crate::rules::Rule {
        parse_rule(&format!(
            "id = \"{id}\"\nname = \"{id}\"\ntier = \"bronze\"\nxp = 5\nfallback = \"f\"\ntrigger = [\"{trigger}\"]\nhidden = true\n"
        ))
        .unwrap()
    }

    #[test]
    fn identify_achievement_picks_hidden_unlocked_never() {
        let store = Store::open_in_memory().unwrap();
        let mut rules = rules_with(&[IDENTIFY]);
        rules.list = vec![
            parse_rule("id = \"plain\"\nname = \"Plain\"\ntier = \"bronze\"\nxp = 5\nfallback = \"f\"\ntrigger = [\"pr_merged\"]\n").unwrap(),
            hidden_rule("unlocked", "push"),
            hidden_rule("known", "pr_merged"),
            hidden_rule("a", "pr_merged"),
            hidden_rule("b", "pr_merged"),
        ];
        let mut push = Event::new(EventKind::Push, Source::Git, Some("r".into()), json!({}));
        push.ts = mins(-5);
        process(&store, &rules, &Config::default(), &push, &[], tz()).unwrap();
        assert!(store.rule_ever_unlocked("unlocked").unwrap());
        store.mark_known("rule", "known", t0()).unwrap();

        let first = bag(&store, "scroll_of_identify");
        let r = use_with(&store, &rules, first, Target::Achievement, ctx(), 0.99).unwrap();
        assert_eq!(r.identified, Some(Identified::Rule("b".into())));
        assert!(store.is_known("rule", "b").unwrap());
        assert!(!store.rule_ever_unlocked("b").unwrap(), "identifying doesn't unlock");
        assert_eq!(events(&store, EventKind::ItemIdentified)[0].data, json!({ "achievement_id": "b" }));

        let second = bag(&store, "scroll_of_identify");
        let r = use_with(&store, &rules, second, Target::Achievement, ctx(), 0.99).unwrap();
        assert_eq!(r.identified, Some(Identified::Rule("a".into())), "the only one left");

        let third = bag(&store, "scroll_of_identify");
        refused(&store, &rules, third, Target::Achievement, ctx(), "Nothing left to identify.");
    }

    #[test]
    fn identify_skips_disabled_rules() {
        let store = Store::open_in_memory().unwrap();
        let mut rules = rules_with(&[IDENTIFY]);
        let mut off = hidden_rule("off", "pr_merged");
        off.enabled = false;
        rules.list = vec![off, hidden_rule("on", "pr_merged")];
        let first = bag(&store, "scroll_of_identify");
        assert_eq!(check(&store, &rules, first, Target::Achievement, ctx()), Ok(()));
        // Roll 0.0 would pick the first rule, `off`, if disabled rules counted.
        let r = use_with(&store, &rules, first, Target::Achievement, ctx(), 0.0).unwrap();
        assert_eq!(r.identified, Some(Identified::Rule("on".into())));
        assert!(!store.is_known("rule", "off").unwrap());
        let second = bag(&store, "scroll_of_identify");
        refused(&store, &rules, second, Target::Achievement, ctx(), "Nothing left to identify.");
    }

    #[test]
    fn nothing_left_to_identify() {
        let store = Store::open_in_memory().unwrap();
        let mut rules = rules_with(&[IDENTIFY]);
        rules.list = vec![parse_rule("id = \"plain\"\nname = \"Plain\"\ntier = \"bronze\"\nxp = 5\nfallback = \"f\"\ntrigger = [\"push\"]\n").unwrap()];
        let scroll = bag(&store, "scroll_of_identify");
        refused(&store, &rules, scroll, Target::Achievement, ctx(), "Nothing left to identify.");
        assert!(events(&store, EventKind::ItemIdentified).is_empty());
    }

    #[test]
    fn transmute_raises_box() {
        let store = Store::open_in_memory().unwrap();
        let rules = rules_with(&[TRANSMUTER]);
        let b = store.insert_box(Tier::Bronze, "quest", "q", t0()).unwrap();
        let row = bag(&store, "transmuter");
        assert!(use_on(&store, &rules, row, Target::None).is_err(), "transmute needs a box");
        assert!(use_on(&store, &rules, row, Target::Achievement).is_err());
        refused(&store, &rules, row, Target::Box(999), ctx(), "Pick an unopened box.");
        let opened = store.insert_box(Tier::Bronze, "quest", "q", t0()).unwrap();
        store.open_box_row(opened, t0()).unwrap();
        refused(&store, &rules, row, Target::Box(opened), ctx(), "Pick an unopened box.");

        use_on(&store, &rules, row, Target::Box(b)).unwrap();
        let after = store.box_row(b).unwrap().unwrap();
        assert_eq!((after.tier, after.transmuted), (Tier::Silver, true));
        assert_eq!(state(&store, row), ItemState::Used);
        let row = bag(&store, "transmuter");
        use_on(&store, &rules, row, Target::Box(b)).unwrap();
        assert_eq!(store.box_row(b).unwrap().unwrap().tier, Tier::Gold);
    }

    #[test]
    fn transmute_celestial_refused() {
        let store = Store::open_in_memory().unwrap();
        let rules = rules_with(&[TRANSMUTER]);
        let b = store.insert_box(Tier::Celestial, "quest", "q", t0()).unwrap();
        let row = bag(&store, "transmuter");
        refused(&store, &rules, row, Target::Box(b), ctx(), "Already celestial.");
        assert!(!store.box_row(b).unwrap().unwrap().transmuted);
    }

    #[test]
    fn hourglass_needs_active_quest() {
        let store = Store::open_in_memory().unwrap();
        let rules = rules_with(&[HOURGLASS, SHORTCUT]);
        let glass = bag(&store, "hourglass");
        refused(&store, &rules, glass, Target::None, ctx(), "No active quest.");
        let scroll = bag(&store, "shortcut_scroll");
        refused(&store, &rules, scroll, Target::None, ctx(), "No active quest.");
    }

    #[test]
    fn expired_quest_is_not_active() {
        let store = Store::open_in_memory().unwrap();
        let rules = rules_with(&[HOURGLASS, SHORTCUT]);
        start_quest(&store, &quest("[{ kind = \"push\" }]"));
        let glass = bag(&store, "hourglass");
        let scroll = bag(&store, "shortcut_scroll");
        let late = mins(31);
        for row in [glass, scroll] {
            let cfg = Config::default();
            let reason = can_use(&store, &rules, &cfg, row, &Target::None, &ctx(), late, tz()).unwrap();
            assert_eq!(reason, Err("No active quest.".to_string()));
            let err = use_item(&store, &rules, &cfg, row, &Target::None, &ctx(), late, tz(), &mut || 0.0).unwrap_err();
            assert_eq!(err.to_string(), "No active quest.");
            assert_eq!(state(&store, row), ItemState::Bag, "nothing consumed");
        }
        let q = store.active_quest().unwrap().unwrap();
        assert_eq!((q.deadline, q.progress.clone()), (mins(30), vec![0]), "the quest is untouched");
        // At the deadline itself the quest is still live.
        let at = mins(30);
        assert_eq!(can_use(&store, &rules, &Config::default(), glass, &Target::None, &ctx(), at, tz()).unwrap(), Ok(()));
    }

    #[test]
    fn hourglass_extends_deadline() {
        let store = Store::open_in_memory().unwrap();
        let rules = rules_with(&[HOURGLASS]);
        let started = start_quest(&store, &quest("[{ kind = \"push\" }]"));
        assert_eq!(started.deadline, mins(30));
        let glass = bag(&store, "hourglass");
        let r = use_on(&store, &rules, glass, Target::None).unwrap();
        assert_eq!(r.quest.as_ref().map(|q| q.deadline), Some(mins(45)));
        assert_eq!(store.active_quest().unwrap().unwrap().deadline, mins(45));
        assert!(store.effects_with(&[EffectStatus::Active, EffectStatus::Queued]).unwrap().is_empty(), "applied, not started");
        assert_eq!(state(&store, glass), ItemState::Used);
    }

    #[test]
    fn shortcut_completes_step_and_quest() {
        let store = Store::open_in_memory().unwrap();
        let rules = rules_with(&[SHORTCUT]);
        start_quest(&store, &quest("[{ kind = \"push\" }, { kind = \"commit\", count = 2 }]"));
        let first = bag(&store, "shortcut_scroll");
        let r = use_on(&store, &rules, first, Target::None).unwrap();
        let q = r.quest.expect("quest view");
        assert_eq!(q.status, QuestStatus::Active);
        assert_eq!(q.steps.iter().map(|s| (s.have, s.need)).collect::<Vec<_>>(), [(1, 1), (0, 2)]);
        assert_eq!(store.active_quest().unwrap().unwrap().progress, [1, 0]);
        assert!(r.outcome.xp_gains.is_empty());

        let second = bag(&store, "shortcut_scroll");
        let r = use_on(&store, &rules, second, Target::None).unwrap();
        let q = r.quest.expect("quest view");
        assert_eq!(q.status, QuestStatus::Completed);
        assert!(q.steps.iter().all(|s| s.have == s.need));
        assert!(store.active_quest().unwrap().is_none());
        assert_eq!(events(&store, EventKind::QuestCompleted).len(), 1);
        assert!(r.outcome.xp_gains.iter().any(|g| g.label == "Quest: Easy"));
        assert_eq!(r.outcome.drop_sources.len(), 1);
        assert_eq!(r.outcome.total_xp, store.total_xp().unwrap());
    }

    #[test]
    fn summon_returns_side_and_refuses_when_none() {
        let store = Store::open_in_memory().unwrap();
        let mut rules = rules_with(&[HORN, CROSSROADS, REROLL]);
        rules.quests = vec![quest("[{ kind = \"push\" }]")];
        let horn = bag(&store, "summoning_horn");
        refused(&store, &rules, horn, Target::None, ctx(), "No quest can be summoned right now.");
        // With no candidates too, quests being off is the reason given.
        refused(&store, &rules, horn, Target::None, UseCtx { quests_on: false, ..ctx() }, "Quests are off.");
        refused(&store, &rules, horn, Target::None, UseCtx { quests_on: false, dnd: true, ..ctx() }, "Quests are off.");
        refused(&store, &rules, horn, Target::None, UseCtx { dnd: true, ..ctx() }, "Do not disturb is on.");
        commit(&store, &rules, mins(-10));
        refused(&store, &rules, horn, Target::None, UseCtx { quests_on: false, ..ctx() }, "Quests are off.");
        refused(&store, &rules, horn, Target::None, UseCtx { dnd: true, ..ctx() }, "Do not disturb is on.");

        let r = use_on(&store, &rules, horn, Target::None).unwrap();
        assert_eq!(r.side, [Side::Summon { n: 1 }]);
        assert_eq!(state(&store, horn), ItemState::Used);
        assert!(store.effects_with(&[EffectStatus::Active, EffectStatus::Queued]).unwrap().is_empty());
        let cross = bag(&store, "crossroads_horn");
        assert_eq!(use_on(&store, &rules, cross, Target::None).unwrap().side, [Side::Summon { n: 3 }]);

        let die = bag(&store, "reroll_die");
        refused(&store, &rules, die, Target::None, ctx(), "No offer showing.");
        let r = use_with(&store, &rules, die, Target::None, UseCtx { offer_showing: true, ..ctx() }, 0.0).unwrap();
        assert_eq!(r.side, [Side::Reroll]);
    }

    #[test]
    fn summon_refused_while_offer_showing() {
        let store = Store::open_in_memory().unwrap();
        let mut rules = rules_with(&[HORN, CROSSROADS]);
        rules.quests = vec![quest("[{ kind = \"push\" }]")];
        commit(&store, &rules, mins(-10));
        let showing = UseCtx { offer_showing: true, offer_quest: Some("other".into()), ..ctx() };
        for id in ["summoning_horn", "crossroads_horn"] {
            let row = bag(&store, id);
            refused(&store, &rules, row, Target::None, showing.clone(), "A quest is already on offer.");
            // Quests off and do not disturb still come first.
            refused(&store, &rules, row, Target::None, UseCtx { quests_on: false, ..showing.clone() }, "Quests are off.");
            refused(&store, &rules, row, Target::None, UseCtx { dnd: true, ..showing.clone() }, "Do not disturb is on.");
        }
        assert!(events(&store, EventKind::ItemUsed).is_empty());
    }

    #[test]
    fn reroll_refused_when_no_other_quest() {
        let store = Store::open_in_memory().unwrap();
        let mut rules = rules_with(&[REROLL]);
        rules.quests = vec![quest("[{ kind = \"push\" }]")];
        commit(&store, &rules, mins(-10));
        let die = bag(&store, "reroll_die");
        let on_offer = |id: &str| UseCtx { offer_showing: true, offer_quest: Some(id.into()), ..ctx() };
        // The only candidate is the one showing.
        refused(&store, &rules, die, Target::None, on_offer("easy"), "No other quest can be offered.");
        refused(&store, &rules, die, Target::None, UseCtx { offer_showing: false, ..on_offer("easy") }, "No offer showing.");
        assert!(events(&store, EventKind::ItemUsed).is_empty());
        // Another quest showing leaves `easy` to reroll into.
        let r = use_with(&store, &rules, die, Target::None, on_offer("other"), 0.0).unwrap();
        assert_eq!(r.side, [Side::Reroll]);
    }

    #[test]
    fn missing_def_is_unknown_relic() {
        let store = Store::open_in_memory().unwrap();
        let rules = rules_with(&[TONIC]);
        let used = bag(&store, "tonic_of_focus");
        use_on(&store, &rules, used, Target::None).unwrap();
        let kept = bag(&store, "tonic_of_focus");
        let gone = Rules::default();
        refused(&store, &gone, kept, Target::None, ctx(), "Unknown relic.");
        assert!(shown_as(&store, &gone.items, "tonic_of_focus").unwrap().is_none());
        assert_eq!(commit(&store, &gone, mins(1)), 15, "the running tonic keeps its snapshot");
    }

    const CURSED_FOOT: &str = include_str!("../../assets/items/cursed_rabbits_foot.toml");
    const GOLDEN: &str = include_str!("../../assets/items/golden_rabbits_foot.toml");
    const MAGPIE: &str = include_str!("../../assets/items/magpie_charm.toml");
    const EARLY: &str = include_str!("../../assets/items/early_bird_charm.toml");
    const TITLE2: &str = include_str!("../../assets/items/title_reviewer_of_record.toml");

    fn charms() -> Rules {
        rules_with(&[RABBIT, GOLDEN, CURSED_FOOT, MAGPIE, EARLY, TONIC])
    }

    fn equip_at(store: &Store, rules: &Rules, cfg: &Config, row: i64, at: DateTime<Utc>) -> Result<Outcome> {
        equip(store, rules, cfg, row, at, tz())
    }

    fn put_on(store: &Store, rules: &Rules, row: i64, at: DateTime<Utc>) -> Result<Outcome> {
        equip_at(store, rules, &Config::default(), row, at)
    }

    fn err(r: Result<impl std::fmt::Debug>) -> String {
        r.unwrap_err().to_string()
    }

    fn slot(store: &Store, row: i64) -> Option<u32> {
        store.item_row(row).unwrap().unwrap().slot
    }

    /// Exp enough for `level` on the default curve (1000 x (level - 1)^1.5).
    fn reach(store: &Store, level: u32) {
        let need = (1000.0 * f64::from(level - 1).powf(1.5)).ceil() as u64;
        store.add_xp("test", need.saturating_sub(store.total_xp().unwrap()), "test", None, t0()).unwrap();
        assert_eq!(crate::xp::level_for(store.total_xp().unwrap(), &Config::default().levels), level);
    }

    fn open_curses(store: &Store, row: i64) -> usize {
        let open = store.effects_with(&[EffectStatus::Queued, EffectStatus::Active]).unwrap();
        open.iter().filter(|e| e.item_row == row && e.curse).count()
    }

    #[test]
    fn equip_respects_slot_count() {
        let store = Store::open_in_memory().unwrap();
        let rules = charms();
        let foot = bag(&store, "rabbits_foot");
        let magpie = bag(&store, "magpie_charm");
        let tonic = bag(&store, "tonic_of_focus");
        assert_eq!(err(put_on(&store, &rules, tonic, t0())), "Not a charm.");
        assert_eq!(err(put_on(&store, &rules, 999, t0())), "Not in your bag.");
        let o = put_on(&store, &rules, foot, t0()).unwrap();
        assert_eq!((o.level, o.total_xp), (1, 0));
        assert_eq!((state(&store, foot), slot(&store, foot)), (ItemState::Equipped, Some(1)));
        assert_eq!(err(put_on(&store, &rules, foot, mins(1))), "Not in your bag.", "already equipped");
        assert_eq!(err(put_on(&store, &rules, magpie, mins(1))), "No free slot.");
        assert_eq!(state(&store, magpie), ItemState::Bag);
        // Upsides are read live from equipped rows, never started.
        assert!(store.effects_with(&[EffectStatus::Queued, EffectStatus::Active]).unwrap().is_empty());
        assert!(events(&store, EventKind::CurseRevealed).is_empty());
    }

    #[test]
    fn level_up_opens_slot() {
        let store = Store::open_in_memory().unwrap();
        let rules = charms();
        let foot = bag(&store, "rabbits_foot");
        let magpie = bag(&store, "magpie_charm");
        let early = bag(&store, "early_bird_charm");
        put_on(&store, &rules, foot, t0()).unwrap();
        reach(&store, 5);
        put_on(&store, &rules, magpie, mins(1)).unwrap();
        assert_eq!(slot(&store, magpie), Some(2));
        assert_eq!(err(put_on(&store, &rules, early, mins(2))), "No free slot.");
        // A freed slot is the lowest one.
        unequip(&store, foot, mins(3)).unwrap();
        assert_eq!((state(&store, foot), slot(&store, foot)), (ItemState::Bag, None));
        put_on(&store, &rules, early, mins(4)).unwrap();
        assert_eq!(slot(&store, early), Some(1));
    }

    #[test]
    fn same_charm_twice_refused() {
        let store = Store::open_in_memory().unwrap();
        let rules = charms();
        reach(&store, 5);
        let a = bag(&store, "rabbits_foot");
        let b = bag(&store, "rabbits_foot");
        put_on(&store, &rules, a, t0()).unwrap();
        assert_eq!(err(put_on(&store, &rules, b, mins(1))), "Already wearing one.");
        assert_eq!(state(&store, b), ItemState::Bag);
        // The disguised cursed foot is another item id.
        let cursed = bag(&store, "cursed_rabbits_foot");
        put_on(&store, &rules, cursed, mins(2)).unwrap();
    }

    #[test]
    fn cursed_charm_reveals_on_equip_and_sticks() {
        let store = Store::open_in_memory().unwrap();
        let rules = charms();
        let row = bag(&store, "cursed_rabbits_foot");
        assert_eq!(shown_as(&store, &rules.items, "cursed_rabbits_foot").unwrap().unwrap().id, "rabbits_foot");
        put_on(&store, &rules, row, t0()).unwrap();
        assert!(store.is_known("item", "cursed_rabbits_foot").unwrap());
        let active = store.effects_with(&[EffectStatus::Active]).unwrap();
        assert_eq!(active.len(), 1);
        assert_eq!((active[0].item_row, active[0].curse, active[0].key.as_str()), (row, true, "xp_boost:*"));
        let revealed = events(&store, EventKind::CurseRevealed);
        assert_eq!(revealed.len(), 1);
        assert_eq!(revealed[0].data, json!({ "item_id": "cursed_rabbits_foot", "how": "equipped" }));
        assert_eq!(err(unequip(&store, row, mins(1))), "Cursed. It won't come off.");
        assert_eq!(state(&store, row), ItemState::Equipped);
        assert_eq!(commit(&store, &rules, mins(2)), 5, "10 x 0.5");
    }

    #[test]
    fn curse_runs_out_then_unequip_ok_and_clean() {
        let store = Store::open_in_memory().unwrap();
        let rules = charms();
        let row = bag(&store, "cursed_rabbits_foot");
        put_on(&store, &rules, row, t0()).unwrap();
        for i in 1..=19 {
            commit(&store, &rules, mins(i));
        }
        assert_eq!(err(unequip(&store, row, mins(20))), "Cursed. It won't come off.");
        assert!(!store.item_row(row).unwrap().unwrap().clean);
        assert_eq!(commit(&store, &rules, mins(20)), 5, "the 20th and last cursed commit");
        assert!(store.item_row(row).unwrap().unwrap().clean);
        unequip(&store, row, mins(21)).unwrap();
        assert_eq!((state(&store, row), slot(&store, row)), (ItemState::Bag, None));
        assert_eq!(err(unequip(&store, row, mins(21))), "Not equipped.");

        // The clean copy goes back on with no curse.
        put_on(&store, &rules, row, mins(22)).unwrap();
        assert_eq!(open_curses(&store, row), 0);
        assert_eq!(events(&store, EventKind::CurseRevealed).len(), 1);
        assert_eq!(commit(&store, &rules, mins(23)), 10);
        unequip(&store, row, mins(24)).unwrap();
    }

    #[test]
    fn identified_cursed_charm_equips_without_second_reveal() {
        let store = Store::open_in_memory().unwrap();
        let mut rules = charms();
        rules.items.push(parse_item(IDENTIFY).unwrap());
        let row = bag(&store, "cursed_rabbits_foot");
        let scroll = bag(&store, "scroll_of_identify");
        use_on(&store, &rules, scroll, Target::Item(row)).unwrap();
        assert_eq!(events(&store, EventKind::CurseRevealed).len(), 1);
        put_on(&store, &rules, row, t0()).unwrap();
        assert_eq!(open_curses(&store, row), 1, "the curse still starts");
        let revealed = events(&store, EventKind::CurseRevealed);
        assert_eq!(revealed.len(), 1, "no second reveal");
        assert_eq!(revealed[0].data["how"], "identified");
        assert_eq!(err(unequip(&store, row, mins(1))), "Cursed. It won't come off.");
    }

    #[test]
    fn minutes_curse_runs_out_then_unequip_ok_and_clean() {
        let store = Store::open_in_memory().unwrap();
        let mut rules = charms();
        rules.items.push(
            parse_item(
                &CURSED_FOOT
                    .replace("id = \"cursed_rabbits_foot\"", "id = \"timed_foot\"")
                    .replace("mult = 0.5, events = 20", "mult = 0.5, minutes = 30"),
            )
            .unwrap(),
        );
        let row = bag(&store, "timed_foot");
        put_on(&store, &rules, row, t0()).unwrap();
        assert_eq!(open_curses(&store, row), 1);
        assert_eq!(err(unequip(&store, row, mins(29))), "Cursed. It won't come off.");
        assert!(!store.item_row(row).unwrap().unwrap().clean);
        unequip(&store, row, mins(31)).unwrap();
        let after = store.item_row(row).unwrap().unwrap();
        assert_eq!((after.state, after.slot, after.clean), (ItemState::Bag, None, true));
        put_on(&store, &rules, row, mins(32)).unwrap();
        assert_eq!(open_curses(&store, row), 0, "a clean copy starts no curse");
    }

    #[test]
    fn combine_three_makes_upgrade() {
        let store = Store::open_in_memory().unwrap();
        let rules = charms();
        let worn = bag(&store, "rabbits_foot");
        put_on(&store, &rules, worn, t0()).unwrap();
        let a = bag(&store, "rabbits_foot");
        let b = bag(&store, "rabbits_foot");
        let cfg = Config::default();
        assert_eq!(err(combine(&store, &rules, &cfg, "rabbits_foot", mins(1), tz())), "Combining needs 3 copies.", "a worn one doesn't count");
        let c = bag(&store, "rabbits_foot");
        let (up, o) = combine(&store, &rules, &cfg, "rabbits_foot", mins(2), tz()).unwrap();
        assert_eq!(o.total_xp, 0);
        let row = store.item_row(up).unwrap().unwrap();
        assert_eq!((row.item_id.as_str(), row.state), ("golden_rabbits_foot", ItemState::Bag));
        for r in [a, b, c] {
            assert_eq!(state(&store, r), ItemState::Used);
        }
        assert_eq!(state(&store, worn), ItemState::Equipped);
        let combined = events(&store, EventKind::CharmCombined);
        assert_eq!(combined.len(), 1);
        assert_eq!(combined[0].data, json!({ "from": "rabbits_foot", "to": "golden_rabbits_foot" }));

        for _ in 0..3 {
            bag(&store, "golden_rabbits_foot");
        }
        assert_eq!(err(combine(&store, &rules, &cfg, "golden_rabbits_foot", mins(3), tz())), "This doesn't combine.");
        assert_eq!(err(combine(&store, &rules, &cfg, "nope", mins(3), tz())), "Unknown relic.");
    }

    #[test]
    fn combine_refuses_unknown_cursed() {
        let store = Store::open_in_memory().unwrap();
        let mut rules = charms();
        rules.items.push(
            parse_item(&CURSED_FOOT.replace("id = \"cursed_rabbits_foot\"", "id = \"sly_foot\"\nupgrades_to = \"golden_rabbits_foot\""))
                .unwrap(),
        );
        let rows: Vec<i64> = (0..3).map(|_| bag(&store, "sly_foot")).collect();
        let cfg = Config::default();
        let refused = |at| err(combine(&store, &rules, &cfg, "sly_foot", at, tz()));
        assert_eq!(refused(mins(1)), "Combining needs 3 clean copies.");
        store.mark_known("item", "sly_foot", t0()).unwrap();
        assert_eq!(refused(mins(1)), "Combining needs 3 clean copies.", "known isn't clean");
        store.set_item_clean(rows[0]).unwrap();
        store.set_item_clean(rows[1]).unwrap();
        assert_eq!(refused(mins(1)), "Combining needs 3 clean copies.");
        assert!(rows.iter().all(|&r| state(&store, r) == ItemState::Bag));
        assert!(events(&store, EventKind::CharmCombined).is_empty());
        store.set_item_clean(rows[2]).unwrap();
        let (up, _) = combine(&store, &rules, &cfg, "sly_foot", mins(2), tz()).unwrap();
        assert_eq!(store.item_row(up).unwrap().unwrap().item_id, "golden_rabbits_foot");
    }

    #[test]
    fn title_wear_and_swap() {
        let store = Store::open_in_memory().unwrap();
        let rules = rules_with(&[TITLE, TITLE2, TONIC]);
        assert_eq!(worn_title(&store, &rules).unwrap(), None);
        let merger = bag(&store, "title_merger_of_branches");
        let reviewer = bag(&store, "title_reviewer_of_record");
        let tonic = bag(&store, "tonic_of_focus");
        assert_eq!(err(wear_title(&store, &rules, Some(tonic))), "Not a title.");
        assert_eq!(err(wear_title(&store, &rules, Some(999))), "Not in your bag.");
        wear_title(&store, &rules, Some(merger)).unwrap();
        assert_eq!(worn_title(&store, &rules).unwrap().as_deref(), Some("Merger of Branches"));
        assert_eq!(state(&store, merger), ItemState::Bag, "a worn title stays in the bag");
        wear_title(&store, &rules, Some(merger)).unwrap();
        wear_title(&store, &rules, Some(reviewer)).unwrap();
        assert_eq!(worn_title(&store, &rules).unwrap().as_deref(), Some("Reviewer of Record"));
        assert_eq!(worn_title(&store, &Rules::default()).unwrap(), None, "its def is gone");
        wear_title(&store, &rules, None).unwrap();
        assert_eq!(worn_title(&store, &rules).unwrap(), None);

        wear_title(&store, &rules, Some(merger)).unwrap();
        store.set_item_state(merger, ItemState::Used, None, t0()).unwrap();
        assert_eq!(worn_title(&store, &rules).unwrap(), None, "the row is gone");
        assert_eq!(err(wear_title(&store, &rules, Some(merger))), "Not in your bag.");
    }

    #[test]
    fn reconcile_unequips_newest_but_not_stuck() {
        let store = Store::open_in_memory().unwrap();
        let rules = charms();
        reach(&store, 10);
        let foot = bag(&store, "rabbits_foot");
        let magpie = bag(&store, "magpie_charm");
        let cursed = bag(&store, "cursed_rabbits_foot");
        put_on(&store, &rules, foot, t0()).unwrap();
        put_on(&store, &rules, magpie, mins(1)).unwrap();
        put_on(&store, &rules, cursed, mins(2)).unwrap();
        assert_eq!(slot(&store, cursed), Some(3));
        assert!(reconcile_slots(&store, &Config::default(), mins(3)).unwrap().is_empty());

        // Slot 2 now opens at level 50: two slots at level 10.
        let mut cfg = Config::default();
        cfg.loot.slot_levels = vec![1, 5, 50];
        let before = store.item_row(cursed).unwrap().unwrap().equipped_at;
        assert_eq!(reconcile_slots(&store, &cfg, mins(3)).unwrap(), [magpie], "the cursed one is newest but stuck");
        assert_eq!((state(&store, magpie), slot(&store, magpie)), (ItemState::Bag, None));
        assert_eq!(state(&store, foot), ItemState::Equipped);
        let kept = store.item_row(cursed).unwrap().unwrap();
        assert_eq!((kept.state, kept.slot), (ItemState::Equipped, Some(2)), "moved into a slot that exists");
        assert_eq!(kept.equipped_at, before, "still as recent as it was");
        assert!(reconcile_slots(&store, &cfg, mins(4)).unwrap().is_empty());

        // One slot: the foot goes; the stuck cursed one stays even over the count.
        cfg.loot.slot_levels = vec![1, 50, 60];
        assert_eq!(reconcile_slots(&store, &cfg, mins(5)).unwrap(), [foot]);
        assert_eq!(state(&store, cursed), ItemState::Equipped);
        assert_eq!(err(equip_at(&store, &rules, &cfg, magpie, mins(6))), "No free slot.");
    }

    #[test]
    fn equip_missing_def_errors() {
        let store = Store::open_in_memory().unwrap();
        let rules = charms();
        let row = bag(&store, "rabbits_foot");
        let gone = Rules::default();
        assert_eq!(err(put_on(&store, &gone, row, t0())), "Unknown relic.");
        assert_eq!(state(&store, row), ItemState::Bag);
        assert_eq!(err(combine(&store, &gone, &Config::default(), "rabbits_foot", t0(), tz())), "Unknown relic.");
        // An equipped charm whose def is gone still takes its slot.
        put_on(&store, &rules, row, t0()).unwrap();
        let magpie = bag(&store, "magpie_charm");
        let only_magpie = rules_with(&[MAGPIE]);
        assert_eq!(err(put_on(&store, &only_magpie, magpie, mins(1))), "No free slot.");
        unequip(&store, row, mins(2)).unwrap();
        put_on(&store, &only_magpie, magpie, mins(3)).unwrap();
    }

    #[test]
    fn reasons_are_refusals_other_messages_are_not() {
        assert!(is_reason(NO_QUEST) && is_reason(NOT_A_TITLE) && is_reason(STUCK));
        assert!(!is_reason("no active quest"), "an internal error is not a reason");
        assert!(!is_reason("database is locked"));
    }
}
