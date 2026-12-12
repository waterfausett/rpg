//! Using items: consumables' effects, curses revealing themselves, Identify and Transmute.
use super::db::{ItemRow, ItemState};
use super::def::{Category, Effect, ItemDef};
use super::effects;
use super::record::record;
use crate::config::Config;
use crate::engine::{finish, in_tx, Outcome};
use crate::event::EventKind;
use crate::quests::state::{active_view, complete, summon_candidates, view, QuestStatus, QuestView};
use crate::rules::{Rule, Rules, Tier};
use crate::store::{QuestRow, Store};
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
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UseCtx {
    pub offer_showing: bool,
    pub quests_on: bool,
    pub dnd: bool,
}

/// Work a use leaves to the runtime: summoning offers, rerolling the showing one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    Summon { n: u32 },
    Reroll,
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

const NOT_IN_BAG: &str = "Not in your bag.";
const UNKNOWN_RELIC: &str = "Unknown relic.";
const NOT_USED: &str = "Charms are equipped, not used.";
const NO_QUEST: &str = "No active quest.";
const NO_OFFER: &str = "No offer showing.";
const NO_SUMMON: &str = "No quest can be summoned right now.";
const NOTHING_TO_IDENTIFY: &str = "Nothing left to identify.";
const PICK_BOX: &str = "Pick an unopened box.";
const CELESTIAL: &str = "Already celestial.";
const QUESTS_OFF: &str = "Quests are off.";
const DND: &str = "Do not disturb is on.";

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

fn def_of<'a>(items: &'a [ItemDef], item_id: &str) -> Option<&'a ItemDef> {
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
/// the sheet; the outer one a store failure or a target of the wrong kind. A cursed item is
/// checked for its visible effects only, never its curse.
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
    let Some(def) = def_of(&rules.items, &item.item_id) else { return refuse(UNKNOWN_RELIC) };
    if matches!(def.category, Category::Charm | Category::Title) {
        return refuse(NOT_USED);
    }
    if !target_fits(def, target) {
        bail!("{} can't be used on {target:?}", def.id);
    }
    for e in &def.effects {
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
            }
            Effect::SummonQuest | Effect::SummonChoice { .. } => {
                if !ctx.quests_on {
                    return refuse(QUESTS_OFF);
                }
                if ctx.dnd {
                    return refuse(DND);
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
/// consumed) unless [`can_use`] allows it. Runs the item's effects, and its curse too when it
/// is cursed, marks the row used and records `item_used`; a cursed item becomes known and
/// records `curse_revealed` (`how = "used"`). Effects the runtime must carry out are in `side`.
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
        let mut out = Outcome::default();
        let all = def.effects.iter().map(|e| (e, false)).chain(def.curse.iter().map(|e| (e, true)));
        for (e, curse) in all {
            apply(store, rules, cfg, row, def, e, curse, target, now, tz, roll, &mut res, &mut out)?;
        }
        store.set_item_state(row, ItemState::Used, None, now)?;
        let data = json!({ "item_id": def.id, "category": category_name(def.category), "cursed": cursed });
        record(store, rules, cfg, EventKind::ItemUsed, data, now, tz, &mut out)?;
        if cursed {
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
/// a bag item shows what it really is, revealing its curse if it has one.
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
            if cursed {
                store.mark_known("item", &def.id, now)?;
            }
            let data = json!({ "item_id": def.id, "cursed": cursed });
            record(store, rules, cfg, EventKind::ItemIdentified, data, now, tz, out)?;
            if cursed {
                let data = json!({ "item_id": def.id, "how": "identified" });
                record(store, rules, cfg, EventKind::CurseRevealed, data, now, tz, out)?;
            }
            Ok(Identified::Item { item_id: def.id.clone(), cursed })
        }
        _ => bail!("identify needs an achievement or an item"),
    }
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
        UseCtx { offer_showing: false, quests_on: true, dnd: false }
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
        assert_eq!(check(store, rules, row, target, ctx), Err(reason.to_string()));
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
    fn cursed_checks_only_its_upside() {
        let store = Store::open_in_memory().unwrap();
        let rules = rules_with(&[HORN, include_str!("../../assets/items/jinxed_horn.toml")]);
        // Looks like a Summoning Horn, but its upside is quest_reward: no summon needed, and
        // the forced_summon curse isn't checked (no quest could be summoned now).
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
}
