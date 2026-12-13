//! The inventory as the character sheet shows it: stacks, charm slots, titles and running
//! effects. Reads only. Every name, tier and flavor comes from [`shown_as`], so an unknown
//! curse never shows its true face.
use super::actions::{can_use, curse_holds, def_of, shown_as, worn_title_row, Target, UseCtx, PICK_BOX, UNKNOWN_RELIC};
use super::describe;
use super::db::{BoxRow, EffectRow, EffectStatus, ItemRow, ItemState};
use super::def::{Category, Effect, ItemDef, Length};
use crate::config::Config;
use crate::rules::{Rules, Tier};
use crate::skills::Skill;
use crate::store::Store;
use crate::xp::level_for;
use anyhow::Result;
use chrono::{DateTime, FixedOffset, Utc};
use serde::Serialize;

/// What an item shows as.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ItemFace {
    pub name: String,
    pub tier: Tier,
    pub category: Category,
    pub flavor: String,
    /// Its definition is gone: an "Unknown relic".
    pub unknown: bool,
    /// Plain-language lines for what it does: while equipped for a charm, when used otherwise.
    /// From the shown definition, so a disguised curse describes its disguise.
    pub does: Vec<String>,
    /// What its curse does, once the curse is known: empty otherwise.
    pub curse: Vec<String>,
}

/// What a stack's Use is pointed at.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TargetKind {
    None,
    Identify,
    Box,
}

/// Bag copies of one item.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct StackView {
    /// The lowest row id.
    pub key: i64,
    pub rows: Vec<i64>,
    pub count: u32,
    pub face: ItemFace,
    pub target: TargetKind,
    /// Why Use is refused now, or `None` if it would go through.
    pub blocked: Option<String>,
    pub can_combine: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct EquippedView {
    pub row: i64,
    pub slot: u32,
    pub face: ItemFace,
    /// A curse holds it on.
    pub stuck: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CharmsView {
    pub slots: u32,
    pub max_slots: u32,
    /// Levels the next locked slots open at.
    pub locked_levels: Vec<u32>,
    pub equipped: Vec<EquippedView>,
    pub bag: Vec<StackView>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct BoxView {
    pub id: i64,
    pub tier: Tier,
    pub source: String,
    pub dropped_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct EffectView {
    pub name: String,
    pub curse: bool,
    pub summary: String,
    pub queued: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct InventoryView {
    pub boxes: Vec<BoxView>,
    pub consumables: Vec<StackView>,
    pub charms: CharmsView,
    pub titles: Vec<StackView>,
    /// The worn title's bag row.
    pub worn_title: Option<i64>,
    pub active: Vec<EffectView>,
    pub level: u32,
}

/// What the sheet's Inventory tab shows at `now`. Reads only: effects whose time ran out are
/// left out here, not ended (that is `effects::running`'s job, on the runtime).
pub fn inventory(store: &Store, rules: &Rules, cfg: &Config, ctx: &UseCtx, now: DateTime<Utc>, tz: FixedOffset) -> Result<InventoryView> {
    let env = Env { store, rules, cfg, ctx, now, tz };
    let level = level_for(store.total_xp()?, &cfg.levels);
    let slots = cfg.loot.slots_for_level(level);
    let boxes = store.unopened_boxes()?;
    let bag = store.items_in(ItemState::Bag)?;

    let mut consumables = Vec::new();
    let mut charm_bag = Vec::new();
    let mut titles = Vec::new();
    for s in stacks(&env, &bag, &boxes)? {
        match s.face.category {
            Category::Consumable => consumables.push(s),
            Category::Charm => charm_bag.push(s),
            Category::Title => titles.push(s),
        }
    }

    let open = store.effects_with(&[EffectStatus::Queued, EffectStatus::Active])?;
    let mut equipped = Vec::new();
    for r in store.items_in(ItemState::Equipped)? {
        let face = face_of(store, rules, &r.item_id, Category::Charm)?;
        equipped.push(EquippedView { row: r.id, slot: r.slot.unwrap_or(0), face, stuck: curse_holds(&open, r.id, now) });
    }
    equipped.sort_by_key(|e| (e.slot, e.row));
    let locked_levels =
        cfg.loot.slot_levels.iter().copied().filter(|&l| l > level).take(MAX_SLOTS.saturating_sub(slots) as usize).collect();
    let max_slots = (cfg.loot.slot_levels.len() as u32).min(MAX_SLOTS);

    let worn_title = worn_title_row(store)?.filter(|r| def_of(&rules.items, &r.item_id).is_some()).map(|r| r.id);

    let running = open.iter().filter(|e| e.status == EffectStatus::Active && !e.ends_at.is_some_and(|end| end <= now));
    let queued = open.iter().filter(|e| e.status == EffectStatus::Queued);
    let mut active = Vec::new();
    for e in running.chain(queued) {
        active.push(effect_view(store, rules, e, now)?);
    }

    Ok(InventoryView {
        boxes: boxes.iter().map(|b| BoxView { id: b.id, tier: b.tier, source: b.source.clone(), dropped_at: b.dropped_at }).collect(),
        consumables,
        charms: CharmsView { slots, max_slots, locked_levels, equipped, bag: charm_bag },
        titles,
        worn_title,
        active,
        level,
    })
}

/// The effects the overlay offers a one-click Use for, in the order it lists them.
pub const TOOL_EFFECTS: [&str; 4] = ["reroll", "quest_time", "shortcut", "chain_ward"];

/// Bag consumables that do one of [`TOOL_EFFECTS`], as the overlay shows them.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Tool {
    pub effect: &'static str,
    /// The shown name of the oldest copy.
    pub name: String,
    pub count: u32,
    /// What the oldest copy does, in plain words, as it shows (a disguise's lines, not a curse).
    pub does: Vec<String>,
}

/// Whether `def` does `effect` (one of [`TOOL_EFFECTS`]); an Hourglass only with time to give.
fn does_tool(def: &ItemDef, effect: &str) -> bool {
    def.effects.iter().any(|e| match e {
        Effect::QuestTime { minutes } => effect == "quest_time" && *minutes > 0,
        other => other.type_name() == effect,
    })
}

/// The bag's tools, in [`TOOL_EFFECTS`] order, each as its shown face so an unknown curse
/// stays disguised. Reads only.
pub fn tools(store: &Store, rules: &Rules) -> Result<Vec<Tool>> {
    let shown = shown_consumables(store, rules)?;
    let mut out = Vec::new();
    for effect in TOOL_EFFECTS {
        let mut matching = shown.iter().filter(|(_, d)| does_tool(d, effect));
        if let Some((_, first)) = matching.next() {
            out.push(Tool {
                effect,
                name: first.name.clone(),
                count: 1 + matching.count() as u32,
                does: describe::does(first, &rules.skills),
            });
        }
    }
    Ok(out)
}

/// The oldest bag row whose shown face does `effect`: what a tool button uses. Reads only.
pub fn tool_row(store: &Store, rules: &Rules, effect: &str) -> Result<Option<i64>> {
    Ok(shown_consumables(store, rules)?.into_iter().find(|(_, d)| does_tool(d, effect)).map(|(row, _)| row))
}

/// Bag consumables by row id, lowest first, each with the definition it shows as.
fn shown_consumables<'a>(store: &Store, rules: &'a Rules) -> Result<Vec<(i64, &'a ItemDef)>> {
    let mut bag = store.items_in(ItemState::Bag)?;
    bag.sort_by_key(|r| r.id);
    let mut out = Vec::with_capacity(bag.len());
    for r in &bag {
        if let Some(def) = shown_as(store, &rules.items, &r.item_id)?.filter(|d| d.category == Category::Consumable) {
            out.push((r.id, def));
        }
    }
    Ok(out)
}

/// Charm slots there can be at most (`slots_for_level` caps at this).
const MAX_SLOTS: u32 = 5;
const UNKNOWN_NAME: &str = "Unknown relic";

/// What `can_use` needs, held once.
struct Env<'a> {
    store: &'a Store,
    rules: &'a Rules,
    cfg: &'a Config,
    ctx: &'a UseCtx,
    now: DateTime<Utc>,
    tz: FixedOffset,
}

impl Env<'_> {
    /// The reason bag row `row` can't be used on `target` now, or `None` if it can.
    fn refusal(&self, row: i64, target: Target) -> Result<Option<String>> {
        Ok(can_use(self.store, self.rules, self.cfg, row, &target, self.ctx, self.now, self.tz)?.err())
    }
}

fn face(def: &ItemDef, skills: &[Skill]) -> ItemFace {
    ItemFace {
        name: def.name.clone(),
        tier: def.tier,
        category: def.category,
        flavor: def.flavor.clone(),
        unknown: false,
        does: describe::does(def, skills),
        curse: describe::curse_does(def, skills),
    }
}

fn unknown_face(category: Category) -> ItemFace {
    ItemFace { name: UNKNOWN_NAME.into(), tier: Tier::Bronze, category, flavor: String::new(), unknown: true, does: Vec::new(), curse: Vec::new() }
}

/// `item_id`'s face, or an Unknown relic of `category` when it has no definition.
pub fn face_of(store: &Store, rules: &Rules, item_id: &str, category: Category) -> Result<ItemFace> {
    Ok(shown_as(store, &rules.items, item_id)?.map_or_else(|| unknown_face(category), |d| face(d, &rules.skills)))
}

/// The bag grouped by true item id, highest tier first, then by name.
fn stacks(env: &Env, bag: &[ItemRow], boxes: &[BoxRow]) -> Result<Vec<StackView>> {
    let mut groups: Vec<(&str, Vec<&ItemRow>)> = Vec::new();
    for r in bag {
        match groups.iter_mut().find(|(id, _)| *id == r.item_id) {
            Some((_, rows)) => rows.push(r),
            None => groups.push((&r.item_id, vec![r])),
        }
    }
    let mut out = Vec::new();
    for (item_id, copies) in groups {
        out.push(stack(env, item_id, &copies, bag, boxes)?);
    }
    out.sort_by(|a, b| {
        b.face.tier.rank().cmp(&a.face.tier.rank()).then_with(|| a.face.name.cmp(&b.face.name)).then(a.key.cmp(&b.key))
    });
    Ok(out)
}

fn stack(env: &Env, item_id: &str, copies: &[&ItemRow], bag: &[ItemRow], boxes: &[BoxRow]) -> Result<StackView> {
    let mut rows: Vec<i64> = copies.iter().map(|r| r.id).collect();
    rows.sort_unstable();
    let key = rows[0];
    let count = rows.len() as u32;
    let Some(def) = def_of(&env.rules.items, item_id) else {
        let face = unknown_face(Category::Consumable);
        return Ok(StackView { key, rows, count, face, target: TargetKind::None, blocked: Some(UNKNOWN_RELIC.into()), can_combine: false });
    };
    let face = face_of(env.store, env.rules, item_id, def.category)?;
    // What `can_use` checks it as: the disguise while it is unknown, so nothing gives it away.
    let checked = shown_as(env.store, &env.rules.items, item_id)?.unwrap_or(def);
    let target = if checked.effects.contains(&Effect::Identify) {
        TargetKind::Identify
    } else if checked.effects.contains(&Effect::Transmute) {
        TargetKind::Box
    } else {
        TargetKind::None
    };
    let blocked = match target {
        TargetKind::None => env.refusal(key, Target::None)?,
        TargetKind::Identify => {
            let on_achievement = env.refusal(key, Target::Achievement)?;
            if on_achievement.is_none() || any_ok(env, key, bag.iter().filter(|r| r.id != key).map(|r| Target::Item(r.id)))? {
                None
            } else {
                on_achievement
            }
        }
        TargetKind::Box => match boxes.first() {
            None => Some(PICK_BOX.into()),
            Some(_) if any_ok(env, key, boxes.iter().map(|b| Target::Box(b.id)))? => None,
            Some(oldest) => env.refusal(key, Target::Box(oldest.id))?,
        },
    };
    let clean = copies.iter().filter(|r| !def.is_cursed() || r.clean).count();
    let can_combine = def.upgrades_to.is_some() && clean >= 3;
    Ok(StackView { key, rows, count, face, target, blocked, can_combine })
}

/// Whether bag row `row` can be used on any of `targets`.
fn any_ok(env: &Env, row: i64, targets: impl Iterator<Item = Target>) -> Result<bool> {
    for t in targets {
        if env.refusal(row, t)?.is_none() {
            return Ok(true);
        }
    }
    Ok(false)
}

fn effect_view(store: &Store, rules: &Rules, e: &EffectRow, now: DateTime<Utc>) -> Result<EffectView> {
    let name = shown_as(store, &rules.items, &e.item_id)?.map_or_else(|| UNKNOWN_NAME.to_string(), |d| d.name.clone());
    let queued = e.status == EffectStatus::Queued;
    let summary = if queued {
        format!("{} (queued)", effect_summary(&e.effect, None, None, now, &rules.skills))
    } else {
        effect_summary(&e.effect, e.left, e.ends_at, now, &rules.skills)
    };
    Ok(EffectView { name, curse: e.curse, summary, queued })
}

/// `x` with no trailing zeros: 1.5, 2, 0.25.
pub(super) fn num(x: f64) -> String {
    let s = format!("{x:.4}");
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if s == "-0" { "0".into() } else { s.to_string() }
}

/// One line saying what a started effect does. `left` and `ends_at` add how long a lasting one
/// has to go (` · 3 left`, ` · 4 min left`, minutes rounded up); leave them out for none.
pub fn effect_summary(e: &Effect, left: Option<u32>, ends_at: Option<DateTime<Utc>>, now: DateTime<Utc>, skills: &[Skill]) -> String {
    let text = match e {
        Effect::XpBoost { kinds, mult, .. } if kinds.is_empty() => format!("×{} exp", num(*mult)),
        Effect::XpBoost { kinds, mult, .. } => {
            let names: Vec<String> = kinds.iter().map(|k| k.as_str().replace('_', " ")).collect();
            format!("×{} exp on {}", num(*mult), names.join(", "))
        }
        Effect::SkillBoost { skill, mult, .. } => {
            let name = skills.iter().find(|s| &s.id == skill).map_or(skill.as_str(), |s| s.name.as_str());
            format!("×{} {name} exp", num(*mult))
        }
        Effect::QuestChance { add, .. } if *add < 0.0 => format!("−{}% quest chance", num(-add * 100.0)),
        Effect::QuestChance { add, .. } => format!("+{}% quest chance", num(add * 100.0)),
        Effect::ChainWard => "Ward armed".into(),
        Effect::QuestReward { mult } => format!("Next quest pays ×{}", num(*mult)),
        Effect::BonusRoll => "Next box: +1 item".into(),
        Effect::NoPass { offers } => match left.unwrap_or(*offers) {
            1 => "Can't pass the next offer".into(),
            n => format!("Can't pass the next {n} offers"),
        },
        Effect::QuestTime { minutes } => format!("Next quest: {} min shorter", minutes.unsigned_abs()),
        Effect::ForcedSummon => "A quest is coming whether you like it or not".into(),
        other => other.type_name().replace('_', " "),
    };
    let len = match e {
        Effect::XpBoost { len, .. } | Effect::SkillBoost { len, .. } => Some(*len),
        Effect::QuestChance { len, .. } => *len,
        _ => None,
    };
    match (len, left, ends_at) {
        (Some(Length::Events(_)), Some(n), _) => format!("{text} · {n} left"),
        (Some(Length::Minutes(_)), _, Some(end)) => {
            // Rounded up from the milliseconds left, so anything left reads at least 1 min.
            let ms = (end - now).num_milliseconds().max(0);
            format!("{text} · {} min left", (ms + 59_999) / 60_000)
        }
        _ => text,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::EventKind;
    use crate::loot::actions::{equip, use_item, NOTHING_TO_IDENTIFY, NO_QUEST, NO_SUMMON};
    use crate::loot::{effects, parse_item};
    use crate::rules::parse_rule;
    use crate::skills::parse_skill;
    use chrono::Duration;

    const TONIC: &str = include_str!("../../assets/items/tonic_of_focus.toml");
    const HEX: &str = include_str!("../../assets/items/hex_of_the_hasty_hand.toml");
    const HOURGLASS: &str = include_str!("../../assets/items/hourglass.toml");
    const IDENTIFY: &str = include_str!("../../assets/items/scroll_of_identify.toml");
    const TRANSMUTER: &str = include_str!("../../assets/items/transmuter.toml");
    const RABBIT: &str = include_str!("../../assets/items/rabbits_foot.toml");
    const GOLDEN: &str = include_str!("../../assets/items/golden_rabbits_foot.toml");
    const CURSED_FOOT: &str = include_str!("../../assets/items/cursed_rabbits_foot.toml");
    const TITLE: &str = include_str!("../../assets/items/title_merger_of_branches.toml");
    const HORN: &str = include_str!("../../assets/items/summoning_horn.toml");
    const JINXED: &str = include_str!("../../assets/items/jinxed_horn.toml");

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

    fn inv_at(store: &Store, rules: &Rules, cfg: &Config, now: DateTime<Utc>) -> InventoryView {
        inventory(store, rules, cfg, &ctx(), now, tz()).unwrap()
    }

    fn inv(store: &Store, rules: &Rules) -> InventoryView {
        inv_at(store, rules, &Config::default(), t0())
    }

    /// Exp enough for `level` on the default curve (1000 x (level - 1)^1.5).
    fn reach(store: &Store, level: u32) {
        let need = (1000.0 * f64::from(level - 1).powf(1.5)).ceil() as u64;
        store.add_xp("test", need.saturating_sub(store.total_xp().unwrap()), "test", None, t0()).unwrap();
        assert_eq!(level_for(store.total_xp().unwrap(), &Config::default().levels), level);
    }

    fn names(stacks: &[StackView]) -> Vec<&str> {
        stacks.iter().map(|s| s.face.name.as_str()).collect()
    }

    #[test]
    fn disguised_and_real_stacks_stay_apart() {
        let store = Store::open_in_memory().unwrap();
        let rules = rules_with(&[TONIC, HEX]);
        let hex = bag(&store, "hex_of_the_hasty_hand");
        let tonic = bag(&store, "tonic_of_focus");
        let v = inv(&store, &rules);
        assert_eq!(names(&v.consumables), ["Tonic of Focus", "Tonic of Focus"]);
        assert_eq!(v.consumables[0].face, v.consumables[1].face, "identical faces");
        let mut rows: Vec<Vec<i64>> = v.consumables.iter().map(|s| s.rows.clone()).collect();
        rows.sort();
        assert_eq!(rows, [vec![hex], vec![tonic]]);
        assert!(v.consumables.iter().all(|s| s.count == 1 && s.key == s.rows[0]));
        let json = serde_json::to_string(&v).unwrap();
        assert!(!json.contains("Hex") && !json.contains("hex_of") && !json.contains("regret"), "{json}");
    }

    #[test]
    fn known_curse_shows_true_name() {
        let store = Store::open_in_memory().unwrap();
        let rules = rules_with(&[TONIC, HEX]);
        store.mark_known("item", "hex_of_the_hasty_hand", t0()).unwrap();
        let a = bag(&store, "hex_of_the_hasty_hand");
        let b = bag(&store, "hex_of_the_hasty_hand");
        let v = inv(&store, &rules);
        assert_eq!(names(&v.consumables), ["Hex of the Hasty Hand"]);
        assert_eq!((v.consumables[0].key, v.consumables[0].rows.clone(), v.consumables[0].count), (a, vec![a, b], 2));
        assert!(!v.consumables[0].face.curse.is_empty(), "a known curse says what it does");
    }

    #[test]
    fn disguised_curse_describes_only_its_disguise() {
        let store = Store::open_in_memory().unwrap();
        let rules = rules_with(&[TONIC, HEX]);
        bag(&store, "hex_of_the_hasty_hand");
        let v = inv(&store, &rules);
        let face = &v.consumables[0].face;
        assert_eq!(face.does, ["×1.5 base exp on your next 5 commit events."]);
        assert!(face.curse.is_empty(), "an unknown curse stays hidden");
    }

    #[test]
    fn unknown_relic_face_and_blocked() {
        let store = Store::open_in_memory().unwrap();
        let rules = rules_with(&[TONIC]);
        bag(&store, "deleted_thing");
        bag(&store, "tonic_of_focus");
        let v = inv(&store, &rules);
        assert_eq!(v.consumables.len(), 2, "the tab still renders");
        let relic = v.consumables.iter().find(|s| s.face.unknown).expect("relic stack");
        let face = ItemFace { name: "Unknown relic".into(), tier: Tier::Bronze, category: Category::Consumable, flavor: String::new(), unknown: true, does: Vec::new(), curse: Vec::new() };
        assert_eq!(relic.face, face);
        assert_eq!(relic.blocked.as_deref(), Some(UNKNOWN_RELIC));
        assert!(!relic.can_combine);
        assert_eq!(relic.target, TargetKind::None);
        let json = serde_json::to_string(&v).unwrap();
        assert!(!json.contains("deleted_thing"), "{json}");
    }

    #[test]
    fn blocked_reasons() {
        let store = Store::open_in_memory().unwrap();
        let rules = rules_with(&[HOURGLASS, TONIC]);
        bag(&store, "hourglass");
        bag(&store, "tonic_of_focus");
        let v = inv(&store, &rules);
        assert_eq!(names(&v.consumables), ["Tonic of Focus", "Hourglass"], "silver before bronze");
        assert_eq!(v.consumables[0].blocked, None);
        assert_eq!(v.consumables[1].blocked.as_deref(), Some(NO_QUEST));
        assert_eq!(NO_QUEST, "No active quest.");
        assert!(v.consumables.iter().all(|s| s.target == TargetKind::None));
    }

    #[test]
    fn unknown_cursed_is_blocked_like_its_disguise() {
        let store = Store::open_in_memory().unwrap();
        let rules = rules_with(&[HORN, JINXED]);
        let quest = crate::store::NewQuest {
            quest_id: "q".into(),
            name: "Q".into(),
            tier: "bronze".into(),
            trigger_event_id: "e".into(),
            binding: serde_json::json!({}),
            steps: serde_json::json!([]),
            accepted_at: t0(),
            deadline: mins(30),
            chain_at_start: 0,
            multiplier: 1.0,
            xp: 10,
        };
        store.insert_quest(&quest).unwrap();
        bag(&store, "jinxed_horn");
        bag(&store, "summoning_horn");
        let v = inv(&store, &rules);
        assert_eq!(names(&v.consumables), ["Summoning Horn", "Summoning Horn"]);
        assert_eq!(v.consumables[0].face, v.consumables[1].face);
        let got: Vec<_> = v.consumables.iter().map(|s| (s.target, s.blocked.as_deref())).collect();
        assert_eq!(got, [(TargetKind::None, Some(NO_SUMMON)), (TargetKind::None, Some(NO_SUMMON))], "no tell at a glance");
    }

    #[test]
    fn identify_and_transmute_targets() {
        let store = Store::open_in_memory().unwrap();
        let rules = rules_with(&[IDENTIFY, TRANSMUTER, TONIC]);
        let scroll = bag(&store, "scroll_of_identify");
        let v = inv(&store, &rules);
        assert_eq!(v.consumables[0].target, TargetKind::Identify);
        assert_eq!(v.consumables[0].blocked.as_deref(), Some(NOTHING_TO_IDENTIFY), "no hidden rules, nothing else in the bag");

        // A hidden rule to identify.
        let mut hidden = rules.clone();
        let rule = "id = \"h\"\nname = \"H\"\ntier = \"bronze\"\nxp = 5\nfallback = \"f\"\ntrigger = [\"commit\"]\nhidden = true\n";
        hidden.list = vec![parse_rule(rule).unwrap()];
        assert_eq!(inv_at(&store, &hidden, &Config::default(), t0()).consumables[0].blocked, None);

        // Another bag item to identify.
        bag(&store, "tonic_of_focus");
        let v = inv(&store, &rules);
        let s = v.consumables.iter().find(|s| s.key == scroll).unwrap();
        assert_eq!((s.target, s.blocked.clone()), (TargetKind::Identify, None));

        let store = Store::open_in_memory().unwrap();
        bag(&store, "transmuter");
        let v = inv(&store, &rules);
        assert_eq!(v.consumables[0].target, TargetKind::Box);
        assert_eq!(v.consumables[0].blocked.as_deref(), Some(PICK_BOX), "no unopened boxes");
        let top = store.insert_box(Tier::Celestial, "achievement", "a", t0()).unwrap();
        let v = inv(&store, &rules);
        assert_eq!(v.consumables[0].blocked.as_deref(), Some("Already celestial."), "the oldest box's reason");
        store.insert_box(Tier::Bronze, "quest", "q", mins(1)).unwrap();
        let v = inv(&store, &rules);
        assert_eq!(v.consumables[0].blocked, None, "a later box works");
        assert_eq!(v.boxes.iter().map(|b| (b.id, b.tier)).collect::<Vec<_>>()[0], (top, Tier::Celestial), "oldest first");
        assert_eq!(v.boxes.len(), 2);
    }

    #[test]
    fn charm_slots_and_locks() {
        let store = Store::open_in_memory().unwrap();
        let rules = rules_with(&[RABBIT]);
        let c = inv(&store, &rules).charms;
        assert_eq!((c.slots, c.max_slots, c.locked_levels), (1, 5, vec![5, 10, 20, 35]));
        reach(&store, 6);
        let v = inv(&store, &rules);
        assert_eq!(v.level, 6);
        assert_eq!((v.charms.slots, v.charms.max_slots, v.charms.locked_levels), (2, 5, vec![10, 20, 35]));
    }

    #[test]
    fn stuck_and_combine_flags() {
        let store = Store::open_in_memory().unwrap();
        let rules = rules_with(&[RABBIT, GOLDEN, CURSED_FOOT]);
        let cfg = Config::default();
        reach(&store, 5);
        let cursed = bag(&store, "cursed_rabbits_foot");
        let foot = bag(&store, "rabbits_foot");
        let feet: Vec<i64> = (0..3).map(|_| bag(&store, "rabbits_foot")).collect();
        for _ in 0..3 {
            bag(&store, "cursed_rabbits_foot");
        }
        bag(&store, "golden_rabbits_foot");
        equip(&store, &rules, &cfg, cursed, t0(), tz()).unwrap();
        equip(&store, &rules, &cfg, foot, t0(), tz()).unwrap();

        let c = inv(&store, &rules).charms;
        let worn: Vec<(i64, u32, &str, bool)> = c.equipped.iter().map(|e| (e.row, e.slot, e.face.name.as_str(), e.stuck)).collect();
        assert_eq!(worn, [(cursed, 1, "Cursed Rabbit's Foot", true), (foot, 2, "Rabbit's Foot", false)]);
        let flags: Vec<(&str, u32, bool)> = c.bag.iter().map(|s| (s.face.name.as_str(), s.count, s.can_combine)).collect();
        assert_eq!(flags, [("Golden Rabbit's Foot", 1, false), ("Cursed Rabbit's Foot", 3, false), ("Rabbit's Foot", 3, true)]);
        assert_eq!(c.bag[2].rows, feet);

        // Two plain copies left: no longer combinable.
        store.set_item_state(feet[0], ItemState::Used, None, t0()).unwrap();
        let c = inv(&store, &rules).charms;
        assert!(!c.bag.iter().any(|s| s.can_combine));
    }

    #[test]
    fn titles_and_worn_title() {
        let store = Store::open_in_memory().unwrap();
        let rules = rules_with(&[TITLE]);
        let row = bag(&store, &rules.items[0].id);
        let v = inv(&store, &rules);
        assert_eq!((v.titles.len(), v.worn_title), (1, None));
        crate::loot::actions::wear_title(&store, &rules, Some(row)).unwrap();
        let v = inv(&store, &rules);
        assert_eq!((v.titles[0].key, v.worn_title), (row, Some(row)));
        assert!(v.consumables.is_empty() && v.charms.bag.is_empty());
    }

    #[test]
    fn active_effects_order_and_summary() {
        let store = Store::open_in_memory().unwrap();
        let rules = rules_with(&[TONIC]);
        let cfg = Config::default();
        for _ in 0..2 {
            let row = bag(&store, "tonic_of_focus");
            use_item(&store, &rules, &cfg, row, &Target::None, &ctx(), t0(), tz(), &mut || 0.0).unwrap();
        }
        let head = store.effects_with(&[EffectStatus::Active]).unwrap().remove(0);
        store.update_effect(head.id, Some(3), None, EffectStatus::Active).unwrap();
        // Armed later than the queued tonic was created: still listed before it.
        let ward = store.insert_item("tonic_of_focus", t0()).unwrap();
        effects::start(&store, ward, "tonic_of_focus", &Effect::ChainWard, false, mins(1)).unwrap();

        let active = inv_at(&store, &rules, &cfg, mins(2)).active;
        let got: Vec<(&str, bool, &str, bool)> = active.iter().map(|e| (e.name.as_str(), e.curse, e.summary.as_str(), e.queued)).collect();
        assert_eq!(
            got,
            [
                ("Tonic of Focus", false, "×1.5 exp on commit · 3 left", false),
                ("Tonic of Focus", false, "Ward armed", false),
                ("Tonic of Focus", false, "×1.5 exp on commit (queued)", true),
            ]
        );
    }

    #[test]
    fn effect_summary_table() {
        let skills = vec![parse_skill("id = \"rust\"\nname = \"Rust\"\nglobs = [\"*.rs\"]\n").unwrap()];
        let now = t0();
        let s = |e: Effect| effect_summary(&e, None, None, now, &skills);
        let ev = Length::Events(5);
        assert_eq!(s(Effect::XpBoost { kinds: vec![], mult: 2.0, len: ev }), "×2 exp");
        assert_eq!(s(Effect::XpBoost { kinds: vec![EventKind::Commit, EventKind::PrMerged], mult: 1.5, len: ev }), "×1.5 exp on commit, pr merged");
        assert_eq!(s(Effect::SkillBoost { skill: "rust".into(), mult: 1.25, len: ev }), "×1.25 Rust exp");
        assert_eq!(s(Effect::SkillBoost { skill: "go".into(), mult: 3.0, len: ev }), "×3 go exp");
        assert_eq!(s(Effect::QuestChance { add: 0.1, len: None }), "+10% quest chance");
        assert_eq!(s(Effect::QuestChance { add: -0.07, len: None }), "−7% quest chance");
        assert_eq!(s(Effect::ChainWard), "Ward armed");
        assert_eq!(s(Effect::QuestReward { mult: 2.0 }), "Next quest pays ×2");
        assert_eq!(s(Effect::BonusRoll), "Next box: +1 item");
        assert_eq!(effect_summary(&Effect::NoPass { offers: 1 }, Some(1), None, now, &skills), "Can't pass the next offer");
        assert_eq!(effect_summary(&Effect::NoPass { offers: 3 }, Some(2), None, now, &skills), "Can't pass the next 2 offers");
        assert_eq!(s(Effect::QuestTime { minutes: -10 }), "Next quest: 10 min shorter");
        assert_eq!(s(Effect::ForcedSummon), "A quest is coming whether you like it or not");
        // Lasting suffixes.
        let tonic = Effect::XpBoost { kinds: vec![EventKind::Commit], mult: 1.5, len: ev };
        assert_eq!(effect_summary(&tonic, Some(3), None, now, &skills), "×1.5 exp on commit · 3 left");
        let timed = Effect::QuestChance { add: 0.05, len: Some(Length::Minutes(10)) };
        let ends = now + Duration::seconds(61);
        assert_eq!(effect_summary(&timed, None, Some(ends), now, &skills), "+5% quest chance · 2 min left", "rounded up");
        let left = |ms: i64| effect_summary(&timed, None, Some(now + Duration::milliseconds(ms)), now, &skills);
        assert_eq!(left(60_500), "+5% quest chance · 2 min left", "sub-second part counts");
        assert_eq!(left(60_000), "+5% quest chance · 1 min left");
        assert_eq!(left(500), "+5% quest chance · 1 min left", "at least 1 while any remains");
    }

    #[test]
    fn inventory_view_does_not_write() {
        let store = Store::open_in_memory().unwrap();
        let rules = rules_with(&[TONIC]);
        let row = bag(&store, "tonic_of_focus");
        let short = Effect::XpBoost { kinds: vec![], mult: 2.0, len: Length::Minutes(10) };
        effects::start(&store, row, "tonic_of_focus", &short, false, t0()).unwrap();
        effects::start(&store, row, "tonic_of_focus", &short, false, t0()).unwrap();
        let all = [EffectStatus::Queued, EffectStatus::Active, EffectStatus::Done];
        let before = format!("{:?}", store.effects_with(&all).unwrap());

        let v = inv_at(&store, &rules, &Config::default(), mins(30));
        assert_eq!(format!("{:?}", store.effects_with(&all).unwrap()), before, "the effects table is unchanged");
        let got: Vec<(&str, bool)> = v.active.iter().map(|e| (e.summary.as_str(), e.queued)).collect();
        assert_eq!(got, [("×2 exp (queued)", true)], "the expired one is left out");
    }

    const SAND: &str = include_str!("../../assets/items/sand_in_the_glass.toml");
    const REROLL: &str = include_str!("../../assets/items/reroll_die.toml");

    fn tool_list(store: &Store, rules: &Rules) -> Vec<(&'static str, String, u32)> {
        tools(store, rules).unwrap().into_iter().map(|t| (t.effect, t.name, t.count)).collect()
    }

    #[test]
    fn tools_use_the_shown_face() {
        let store = Store::open_in_memory().unwrap();
        let rules = rules_with(&[HOURGLASS, SAND]);
        bag(&store, "sand_in_the_glass");
        assert_eq!(tool_list(&store, &rules), [("quest_time", "Hourglass".to_string(), 1)]);
        let json = serde_json::to_string(&tools(&store, &rules).unwrap()).unwrap();
        assert!(!json.contains("Sand") && !json.contains("sand_in"), "{json}");
    }

    #[test]
    fn tools_say_what_they_do_as_shown() {
        let store = Store::open_in_memory().unwrap();
        let rules = rules_with(&[HOURGLASS, SAND]);
        bag(&store, "sand_in_the_glass");
        let t = &tools(&store, &rules).unwrap()[0];
        let hourglass = rules.items.iter().find(|d| d.id == "hourglass").unwrap();
        assert_eq!(t.does, describe::does(hourglass, &rules.skills), "the disguise's lines, never the curse");
        assert!(t.does[0].starts_with("Adds "), "{:?}", t.does);
    }

    #[test]
    fn tools_count_and_order() {
        let store = Store::open_in_memory().unwrap();
        let rules = rules_with(&[HOURGLASS, REROLL, TONIC]);
        bag(&store, "hourglass");
        bag(&store, "tonic_of_focus");
        bag(&store, "hourglass");
        bag(&store, "reroll_die");
        assert_eq!(
            tool_list(&store, &rules),
            [("reroll", "Reroll Die".to_string(), 1), ("quest_time", "Hourglass".to_string(), 2)]
        );
        assert_eq!(TOOL_EFFECTS, ["reroll", "quest_time", "shortcut", "chain_ward"]);
    }
}
