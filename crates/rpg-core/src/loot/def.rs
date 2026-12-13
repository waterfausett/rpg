//! Item files as data: TOML files describing a consumable, charm or title.
use crate::event::EventKind;
use crate::rules::{Flavor, RuleError, Tier};
use crate::skills::Skill;
use std::path::{Path, PathBuf};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Category {
    Consumable,
    Charm,
    Title,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Length {
    Events(u32),
    Minutes(u32),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Effect {
    /// `kinds` empty means every kind that earns base exp.
    XpBoost { kinds: Vec<EventKind>, mult: f64, len: Length },
    SkillBoost { skill: String, mult: f64, len: Length },
    FirstOfDay { kind: EventKind, bonus: u64 },
    QuestChance { add: f64, len: Option<Length> },
    OfferTime { seconds: u32 },
    PassForgiveness,
    ChainWard,
    QuestTime { minutes: i32 },
    QuestReward { mult: f64 },
    SummonQuest,
    SummonChoice { n: u32 },
    Reroll,
    Shortcut,
    Identify,
    LootLuck { add: f64 },
    Transmute,
    BonusRoll,
    Title { text: String },
    NoPass { offers: u32 },
    ForcedSummon,
}

impl Effect {
    pub fn type_name(&self) -> &'static str {
        match self {
            Effect::XpBoost { .. } => "xp_boost",
            Effect::SkillBoost { .. } => "skill_boost",
            Effect::FirstOfDay { .. } => "first_of_day",
            Effect::QuestChance { .. } => "quest_chance",
            Effect::OfferTime { .. } => "offer_time",
            Effect::PassForgiveness => "pass_forgiveness",
            Effect::ChainWard => "chain_ward",
            Effect::QuestTime { .. } => "quest_time",
            Effect::QuestReward { .. } => "quest_reward",
            Effect::SummonQuest => "summon_quest",
            Effect::SummonChoice { .. } => "summon_choice",
            Effect::Reroll => "reroll",
            Effect::Shortcut => "shortcut",
            Effect::Identify => "identify",
            Effect::LootLuck { .. } => "loot_luck",
            Effect::Transmute => "transmute",
            Effect::BonusRoll => "bonus_roll",
            Effect::Title { .. } => "title",
            Effect::NoPass { .. } => "no_pass",
            Effect::ForcedSummon => "forced_summon",
        }
    }

    /// Effects that run for a length: boosts, and a `quest_chance` with a length.
    pub fn is_lasting(&self) -> bool {
        matches!(
            self,
            Effect::XpBoost { .. } | Effect::SkillBoost { .. } | Effect::QuestChance { len: Some(_), .. }
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DropEntry {
    pub box_tier: Tier,
    pub weight: u32,
}

#[derive(Debug, Clone)]
pub struct ItemDef {
    pub id: String,
    pub name: String,
    pub category: Category,
    pub tier: Tier,
    pub flavor: String,
    pub drops: Vec<DropEntry>,
    pub effects: Vec<Effect>,
    pub curse: Vec<Effect>,
    pub curse_fallback: Option<String>,
    pub curse_flavor: Flavor,
    pub looks_like: Option<String>,
    pub upgrades_to: Option<String>,
    pub enabled: bool,
}

impl ItemDef {
    pub fn is_cursed(&self) -> bool {
        !self.curse.is_empty()
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawDrop {
    #[serde(rename = "box")]
    box_tier: Tier,
    weight: u32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawItem {
    id: String,
    name: String,
    category: Category,
    tier: Tier,
    flavor: String,
    #[serde(default)]
    drops: Vec<RawDrop>,
    #[serde(default)]
    effects: Vec<toml::Value>,
    #[serde(default)]
    curse: Vec<toml::Value>,
    curse_fallback: Option<String>,
    #[serde(default)]
    curse_flavor: Flavor,
    looks_like: Option<String>,
    upgrades_to: Option<String>,
    #[serde(default = "yes")]
    enabled: bool,
}

fn yes() -> bool {
    true
}

// One raw struct per effect type, so unknown fields are errors.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawXpBoost {
    #[serde(default)]
    kinds: Vec<EventKind>,
    mult: f64,
    events: Option<u32>,
    minutes: Option<u32>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawSkillBoost {
    skill: String,
    mult: f64,
    events: Option<u32>,
    minutes: Option<u32>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawFirstOfDay {
    kind: EventKind,
    bonus: u64,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawQuestChance {
    add: f64,
    events: Option<u32>,
    minutes: Option<u32>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawOfferTime {
    seconds: u32,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawQuestTime {
    minutes: i32,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawMult {
    mult: f64,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawSummonChoice {
    n: u32,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawAdd {
    add: f64,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawTitle {
    text: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawNoPass {
    offers: u32,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawNone {}

/// Where an effect list sits, which decides what is allowed and which bounds apply.
#[derive(Clone, Copy, PartialEq)]
enum Place {
    Consumable,
    Charm,
    Title,
    Curse,
}

fn length(events: Option<u32>, minutes: Option<u32>, required: bool) -> Result<Option<Length>, String> {
    match (events, minutes) {
        (Some(_), Some(_)) => Err("give exactly one of `events` or `minutes`, not both".into()),
        (None, None) if required => Err("needs exactly one of `events` or `minutes`".into()),
        (None, None) => Ok(None),
        (Some(e), None) if (1..=50).contains(&e) => Ok(Some(Length::Events(e))),
        (Some(_), None) => Err("`events` must be 1 to 50".into()),
        (None, Some(m)) if (1..=240).contains(&m) => Ok(Some(Length::Minutes(m))),
        (None, Some(_)) => Err("`minutes` must be 1 to 240".into()),
    }
}

fn range(name: &str, v: f64, lo: f64, hi: f64, lo_open: bool, hi_open: bool) -> Result<(), String> {
    let lo_ok = if lo_open { v > lo } else { v >= lo };
    let hi_ok = if hi_open { v < hi } else { v <= hi };
    if lo_ok && hi_ok {
        return Ok(());
    }
    let l = if lo_open { "above" } else { "at least" };
    let h = if hi_open { "below" } else { "at most" };
    Err(format!("`{name}` must be {l} {lo} and {h} {hi}"))
}

fn int_range(name: &str, v: i64, lo: i64, hi: i64) -> Result<(), String> {
    if (lo..=hi).contains(&v) {
        Ok(())
    } else {
        Err(format!("`{name}` must be {lo} to {hi}"))
    }
}

/// Builds a boost effect once its `mult` and `len` have been parsed and checked.
type BoostCtor = Box<dyn FnOnce(f64, Length) -> Effect>;

fn parse_effect(source: &toml::Value, place: Place) -> Result<Effect, String> {
    let mut table = source.as_table().ok_or("must be a table with a `type`")?.clone();
    let ty = match table.remove("type") {
        Some(toml::Value::String(s)) => s,
        _ => return Err("missing `type`".into()),
    };
    let rest = toml::Value::Table(table);
    fn de<T: serde::de::DeserializeOwned>(v: toml::Value) -> Result<T, String> {
        v.try_into().map_err(|e: toml::de::Error| e.to_string())
    }
    let curse = place == Place::Curse;
    let not_allowed = || format!("`{ty}` isn't allowed here");
    let effect = match ty.as_str() {
        "xp_boost" | "skill_boost" => {
            if !matches!(place, Place::Consumable | Place::Curse) {
                return Err(not_allowed());
            }
            let (mult, len, effect): (f64, Option<Length>, BoostCtor) = if ty == "xp_boost" {
                let r: RawXpBoost = de(rest)?;
                let kinds = r.kinds;
                if let Some(k) = kinds.iter().find(|k| k.is_internal()) {
                    return Err(format!("`kinds` can't include `{}`, it earns no base exp", k.as_str()));
                }
                (r.mult, length(r.events, r.minutes, true)?, Box::new(move |mult, len| Effect::XpBoost { kinds, mult, len }))
            } else {
                let r: RawSkillBoost = de(rest)?;
                if r.skill.trim().is_empty() {
                    return Err("`skill` is empty".into());
                }
                let skill = r.skill;
                (r.mult, length(r.events, r.minutes, true)?, Box::new(move |mult, len| Effect::SkillBoost { skill, mult, len }))
            };
            if curse {
                range(&format!("{ty}.mult"), mult, 0.1, 1.0, false, true)?;
            } else {
                range(&format!("{ty}.mult"), mult, 1.0, 3.0, true, false)?;
            }
            effect(mult, len.expect("length required"))
        }
        "first_of_day" => {
            if place != Place::Charm {
                return Err(not_allowed());
            }
            let r: RawFirstOfDay = de(rest)?;
            int_range("first_of_day.bonus", r.bonus.min(i64::MAX as u64) as i64, 1, 100)?;
            if r.kind.is_internal() {
                return Err(format!("`first_of_day.kind` `{}` earns no base exp", r.kind.as_str()));
            }
            Effect::FirstOfDay { kind: r.kind, bonus: r.bonus }
        }
        "quest_chance" => {
            let r: RawQuestChance = de(rest)?;
            let charm = place == Place::Charm;
            if place == Place::Title {
                return Err(not_allowed());
            }
            let len = length(r.events, r.minutes, !charm)
                .map_err(|e| format!("`quest_chance`: {e}"))?;
            if charm && len.is_some() {
                return Err("`quest_chance` on a charm takes no `events` or `minutes`".into());
            }
            match place {
                Place::Charm => range("quest_chance.add", r.add, 0.0, 0.05, true, false)?,
                Place::Consumable => range("quest_chance.add", r.add, 0.0, 0.2, true, false)?,
                _ => range("quest_chance.add", r.add, -0.2, 0.0, false, true)?,
            }
            Effect::QuestChance { add: r.add, len }
        }
        "offer_time" => {
            if place != Place::Charm {
                return Err(not_allowed());
            }
            let r: RawOfferTime = de(rest)?;
            int_range("offer_time.seconds", r.seconds as i64, 1, 120)?;
            Effect::OfferTime { seconds: r.seconds }
        }
        "pass_forgiveness" | "chain_ward" | "summon_quest" | "reroll" | "shortcut" | "identify" | "transmute"
        | "bonus_roll" | "forced_summon" => {
            let _: RawNone = de(rest)?;
            let ok = match ty.as_str() {
                "pass_forgiveness" => place == Place::Charm,
                "forced_summon" => curse,
                _ => place == Place::Consumable,
            };
            if !ok {
                return Err(not_allowed());
            }
            match ty.as_str() {
                "pass_forgiveness" => Effect::PassForgiveness,
                "forced_summon" => Effect::ForcedSummon,
                "chain_ward" => Effect::ChainWard,
                "summon_quest" => Effect::SummonQuest,
                "reroll" => Effect::Reroll,
                "shortcut" => Effect::Shortcut,
                "identify" => Effect::Identify,
                "transmute" => Effect::Transmute,
                _ => Effect::BonusRoll,
            }
        }
        "quest_time" => {
            if !matches!(place, Place::Consumable | Place::Curse) {
                return Err(not_allowed());
            }
            let r: RawQuestTime = de(rest)?;
            if curse {
                int_range("quest_time.minutes", r.minutes as i64, -30, -1)?;
            } else {
                int_range("quest_time.minutes", r.minutes as i64, 1, 60)?;
            }
            Effect::QuestTime { minutes: r.minutes }
        }
        "quest_reward" => {
            if place != Place::Consumable {
                return Err(not_allowed());
            }
            let r: RawMult = de(rest)?;
            range("quest_reward.mult", r.mult, 1.0, 3.0, true, false)?;
            Effect::QuestReward { mult: r.mult }
        }
        "summon_choice" => {
            if place != Place::Consumable {
                return Err(not_allowed());
            }
            let r: RawSummonChoice = de(rest)?;
            int_range("summon_choice.n", r.n as i64, 2, 3)?;
            Effect::SummonChoice { n: r.n }
        }
        "loot_luck" => {
            if place != Place::Charm {
                return Err(not_allowed());
            }
            let r: RawAdd = de(rest)?;
            range("loot_luck.add", r.add, 0.0, 0.1, true, false)?;
            Effect::LootLuck { add: r.add }
        }
        "title" => {
            if place != Place::Title {
                return Err(not_allowed());
            }
            let r: RawTitle = de(rest)?;
            int_range("title.text length", r.text.chars().count() as i64, 1, 40)?;
            Effect::Title { text: r.text }
        }
        "no_pass" => {
            if !curse {
                return Err(not_allowed());
            }
            let r: RawNoPass = de(rest)?;
            int_range("no_pass.offers", r.offers as i64, 1, 3)?;
            Effect::NoPass { offers: r.offers }
        }
        other => return Err(format!("unknown effect type `{other}`")),
    };
    Ok(effect)
}

fn parse_effects(field: &str, list: &[toml::Value], place: Place) -> Result<Vec<Effect>, String> {
    list.iter()
        .enumerate()
        .map(|(n, v)| parse_effect(v, place).map_err(|e| format!("`{field}[{n}]`: {e}")))
        .collect()
}

pub fn parse_item(text: &str) -> Result<ItemDef, String> {
    let r: RawItem = toml::from_str(text).map_err(|e| e.to_string())?;
    if r.id.is_empty() || !r.id.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-') {
        return Err(format!("bad `id` `{}`: use only letters, digits, `_` and `-`", r.id));
    }
    if r.drops.iter().any(|d| d.weight < 1) {
        return Err("`drops` weights must be at least 1".into());
    }
    let place = match r.category {
        Category::Consumable => Place::Consumable,
        Category::Charm => Place::Charm,
        Category::Title => Place::Title,
    };
    let effects = parse_effects("effects", &r.effects, place)?;
    if r.category == Category::Title && !(effects.len() == 1 && matches!(effects[0], Effect::Title { .. })) {
        return Err("`effects` of a title must be exactly one `title`".into());
    }
    if r.category != Category::Title && effects.is_empty() {
        return Err("`effects` is empty".into());
    }
    let curse = parse_effects("curse", &r.curse, Place::Curse)?;
    if !curse.is_empty() {
        if r.category == Category::Title {
            return Err("a title can't have a `curse`".into());
        }
        if r.looks_like.is_none() {
            return Err("`looks_like` is required when `curse` is set".into());
        }
        if r.curse_fallback.is_none() {
            return Err("`curse_fallback` is required when `curse` is set".into());
        }
        if r.category == Category::Charm {
            if let Some(e) = curse.iter().find(|e| !e.is_lasting()) {
                return Err(format!("`curse` on a charm can only hold lasting effects, not `{}`", e.type_name()));
            }
            // A worn charm's curse counting events only runs out on events it touches: only an
            // `xp_boost` over every kind is sure to; the rest must run on `minutes`.
            let counts_events = |e: &Effect| match e {
                Effect::XpBoost { kinds, len: Length::Events(_), .. } => !kinds.is_empty(),
                Effect::SkillBoost { len: Length::Events(_), .. } | Effect::QuestChance { len: Some(Length::Events(_)), .. } => true,
                _ => false,
            };
            if let Some(e) = curse.iter().find(|e| counts_events(e)) {
                return Err(format!(
                    "`curse` on a charm must use `minutes` for `{}` (only an `xp_boost` with no `kinds` may use `events`)",
                    e.type_name()
                ));
            }
        }
    }
    if r.upgrades_to.is_some() && r.category != Category::Charm {
        return Err("`upgrades_to` is only for a charm".into());
    }
    Ok(ItemDef {
        id: r.id,
        name: r.name,
        category: r.category,
        tier: r.tier,
        flavor: r.flavor,
        drops: r.drops.into_iter().map(|d| DropEntry { box_tier: d.box_tier, weight: d.weight }).collect(),
        effects,
        curse,
        curse_fallback: r.curse_fallback,
        curse_flavor: r.curse_flavor,
        looks_like: r.looks_like,
        upgrades_to: r.upgrades_to,
        enabled: r.enabled,
    })
}

/// Why an item's references don't resolve against the other loaded items and skills, if they don't.
fn dangling_ref(item: &ItemDef, items: &[ItemDef], skills: &[Skill]) -> Option<String> {
    if let Some(target) = &item.looks_like {
        match items.iter().find(|o| &o.id == target) {
            None => return Some(format!("`looks_like` names unknown item `{target}`")),
            Some(o) if o.is_cursed() => return Some(format!("`looks_like` names cursed item `{target}`")),
            Some(o) if o.category != item.category => {
                return Some(format!("`looks_like` names `{target}`, which is not in the same category"))
            }
            Some(o) if item.is_cursed() && o.name == item.name => {
                return Some(format!("`name` must differ from `{target}`'s, so revealing the curse shows its true name"))
            }
            Some(_) => {}
        }
    }
    if let Some(target) = &item.upgrades_to {
        if !items.iter().any(|o| &o.id == target) {
            return Some(format!("`upgrades_to` names unknown item `{target}`"));
        }
    }
    for e in item.effects.iter().chain(&item.curse) {
        if let Effect::SkillBoost { skill, .. } = e {
            if !skills.iter().any(|s| &s.id == skill) {
                return Some(format!("`skill_boost` names unknown skill `{skill}`"));
            }
        }
    }
    None
}

/// Load every `*.toml` in `dir` (sorted by filename). A missing dir means no items. Bad files are
/// skipped and reported; on duplicate ids the first wins. An item that refers to nothing loaded
/// (`looks_like`, `upgrades_to`, `skill_boost.skill`) is dropped too, and so is anything that
/// pointed at it. So is a cursed item named the same as the item it looks like.
pub fn load_dir(dir: &Path, skills: &[Skill]) -> (Vec<ItemDef>, Vec<RuleError>) {
    let mut items: Vec<ItemDef> = Vec::new();
    let mut files_of: Vec<PathBuf> = Vec::new();
    let mut errors = Vec::new();
    let mut files: Vec<PathBuf> = match std::fs::read_dir(dir) {
        Ok(rd) => rd
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.is_file() && p.extension().is_some_and(|x| x == "toml"))
            .collect(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return (items, errors),
        Err(e) => {
            errors.push(RuleError { file: dir.to_path_buf(), message: e.to_string() });
            return (items, errors);
        }
    };
    files.sort();
    for file in files {
        let parsed = std::fs::read_to_string(&file).map_err(|e| e.to_string()).and_then(|t| parse_item(&t));
        match parsed {
            Ok(i) if items.iter().any(|x| x.id == i.id) => {
                errors.push(RuleError { message: format!("duplicate id `{}`", i.id), file })
            }
            Ok(i) => {
                items.push(i);
                files_of.push(file);
            }
            Err(message) => errors.push(RuleError { file, message }),
        }
    }
    while let Some(n) = (0..items.len()).find(|&n| dangling_ref(&items[n], &items, skills).is_some()) {
        let message = dangling_ref(&items[n], &items, skills).expect("just found");
        items.remove(n);
        errors.push(RuleError { file: files_of.remove(n), message });
    }
    (items, errors)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::skills::Skill;

    const TONIC: &str = r#"
id = "tonic_of_focus"
name = "Tonic of Focus"
category = "consumable"        # consumable | charm | title
tier = "silver"                # drives its look
flavor = "Smells like cold brew and ambition."
drops = [ { box = "bronze", weight = 10 }, { box = "silver", weight = 6 } ]
effects = [ { type = "xp_boost", kinds = ["commit"], mult = 1.5, events = 5 } ]
"#;

    const HEX: &str = r#"
id = "hex_of_the_hasty_hand"
name = "Hex of the Hasty Hand"
category = "consumable"
tier = "silver"
looks_like = "tonic_of_focus"
flavor = "Smells like cold brew, ambition, and a decision you'll regret."
drops = [ { box = "silver", weight = 2 }, { box = "gold", weight = 2 } ]
effects = [ { type = "xp_boost", kinds = ["commit"], mult = 2, events = 10 } ]
curse = [ { type = "no_pass", offers = 1 } ]
curse_fallback = "Twice the exp. The next quest isn't optional. You drank it, champ."
"#;

    fn head(category: &str) -> String {
        format!("id = \"x\"\nname = \"X\"\ncategory = \"{category}\"\ntier = \"bronze\"\nflavor = \"f\"\n")
    }
    fn consumable(effect: &str) -> String {
        format!("{}effects = [ {effect} ]\n", head("consumable"))
    }
    fn charm(effect: &str) -> String {
        format!("{}effects = [ {effect} ]\n", head("charm"))
    }
    fn title(effect: &str) -> String {
        format!("{}effects = [ {effect} ]\n", head("title"))
    }
    fn cursed(effect: &str, curse: &str) -> String {
        format!(
            "{}effects = [ {effect} ]\nlooks_like = \"y\"\ncurse = [ {curse} ]\ncurse_fallback = \"oops\"\n",
            head("consumable")
        )
    }
    /// A consumable that is fine on its own, with the curse under test.
    fn curse_only(curse: &str) -> String {
        cursed("{ type = \"reroll\" }", curse)
    }

    #[test]
    fn parses_spec_examples() {
        let tonic = parse_item(TONIC).unwrap();
        assert_eq!(tonic.id, "tonic_of_focus");
        assert_eq!(tonic.category, Category::Consumable);
        assert_eq!(tonic.drops.len(), 2);
        assert_eq!(
            tonic.effects,
            vec![Effect::XpBoost { kinds: vec![EventKind::Commit], mult: 1.5, len: Length::Events(5) }]
        );
        assert!(!tonic.is_cursed());
        assert!(tonic.enabled);
        let hex = parse_item(HEX).unwrap();
        assert!(hex.is_cursed());
        assert_eq!(hex.looks_like.as_deref(), Some("tonic_of_focus"));
        assert_eq!(hex.curse, vec![Effect::NoPass { offers: 1 }]);
        assert!(hex.curse_fallback.is_some());
    }

    #[test]
    fn rejects_unknown_field() {
        let top = format!("{TONIC}colour = \"red\"\n");
        assert!(parse_item(&top).unwrap_err().contains("colour"));
        let inner = consumable("{ type = \"xp_boost\", mult = 1.5, events = 5, bogus = 1 }");
        assert!(parse_item(&inner).unwrap_err().contains("bogus"));
        let inner2 = consumable("{ type = \"reroll\", n = 1 }");
        assert!(parse_item(&inner2).is_err());
        let drop = TONIC.replace("weight = 6 }", "weight = 6, extra = 1 }");
        assert!(parse_item(&drop).is_err());
    }

    #[test]
    fn rejects_effect_in_wrong_category() {
        assert!(parse_item(&consumable("{ type = \"loot_luck\", add = 0.05 }")).is_err());
        assert!(parse_item(&charm("{ type = \"reroll\" }")).is_err());
        assert!(parse_item(&consumable("{ type = \"title\", text = \"Hi\" }")).is_err());
        assert!(parse_item(&title("{ type = \"reroll\" }")).is_err());
        assert!(parse_item(&consumable("{ type = \"no_pass\", offers = 1 }")).is_err());
        assert!(parse_item(&curse_only("{ type = \"reroll\" }")).is_err());
        assert!(parse_item(&consumable("{ type = \"nonsense\" }")).is_err());
        let two_titles = format!(
            "{}effects = [ {{ type = \"title\", text = \"A\" }}, {{ type = \"title\", text = \"B\" }} ]\n",
            head("title")
        );
        assert!(parse_item(&two_titles).is_err());
        assert!(parse_item(&format!("{}effects = []\n", head("title"))).is_err());
    }

    #[test]
    fn rejects_negative_outside_curse() {
        assert!(parse_item(&consumable("{ type = \"quest_time\", minutes = -5 }")).is_err());
        assert!(parse_item(&consumable("{ type = \"quest_chance\", add = -0.1, events = 5 }")).is_err());
        assert!(parse_item(&consumable("{ type = \"xp_boost\", mult = 0.5, events = 5 }")).is_err());
        assert!(parse_item(&charm("{ type = \"loot_luck\", add = -0.05 }")).is_err());
        assert!(parse_item(&charm("{ type = \"quest_chance\", add = -0.01 }")).is_err());
        // and the same values are fine in a curse
        assert!(parse_item(&curse_only("{ type = \"quest_time\", minutes = -5 }")).is_ok());
        assert!(parse_item(&curse_only("{ type = \"quest_chance\", add = -0.1, events = 5 }")).is_ok());
        assert!(parse_item(&curse_only("{ type = \"xp_boost\", mult = 0.5, events = 5 }")).is_ok());
    }

    #[test]
    fn lasting_needs_exactly_one_length() {
        assert!(parse_item(&consumable("{ type = \"xp_boost\", mult = 1.5 }")).is_err());
        assert!(parse_item(&consumable("{ type = \"xp_boost\", mult = 1.5, events = 5, minutes = 5 }")).is_err());
        assert!(parse_item(&consumable("{ type = \"xp_boost\", mult = 1.5, minutes = 5 }")).is_ok());
        assert!(parse_item(&consumable("{ type = \"skill_boost\", skill = \"rust\", mult = 1.5 }")).is_err());
        assert!(parse_item(&consumable("{ type = \"quest_chance\", add = 0.1 }")).is_err());
        assert!(parse_item(&curse_only("{ type = \"xp_boost\", mult = 0.5 }")).is_err());
        assert!(parse_item(&curse_only("{ type = \"quest_chance\", add = -0.1 }")).is_err());
        // a charm's quest_chance is never lasting
        assert!(parse_item(&charm("{ type = \"quest_chance\", add = 0.02, events = 5 }")).is_err());
        assert!(parse_item(&charm("{ type = \"quest_chance\", add = 0.02 }")).is_ok());
        // length on a non-lasting effect is an unknown field
        assert!(parse_item(&consumable("{ type = \"reroll\", events = 5 }")).is_err());
    }

    #[test]
    fn lasting_classification() {
        let d = parse_item(&consumable("{ type = \"quest_chance\", add = 0.1, events = 5 }")).unwrap();
        assert!(d.effects[0].is_lasting());
        assert_eq!(d.effects[0].type_name(), "quest_chance");
        let c = parse_item(&charm("{ type = \"quest_chance\", add = 0.02 }")).unwrap();
        assert!(!c.effects[0].is_lasting());
        let r = parse_item(&consumable("{ type = \"reroll\" }")).unwrap();
        assert!(!r.effects[0].is_lasting());
    }

    #[test]
    fn effect_json_round_trips() {
        let e = Effect::XpBoost { kinds: vec![EventKind::Push], mult: 2.0, len: Length::Minutes(30) };
        let back: Effect = serde_json::from_str(&serde_json::to_string(&e).unwrap()).unwrap();
        assert_eq!(e, back);
    }

    #[test]
    fn structural_rules() {
        assert!(parse_item(&TONIC.replace("tonic_of_focus", "bad id")).is_err());
        assert!(parse_item(&TONIC.replace("tonic_of_focus", "")).is_err());
        assert!(parse_item(&TONIC.replace("weight = 6", "weight = 0")).is_err());
        assert!(parse_item(&format!("{TONIC}upgrades_to = \"y\"\n")).is_err());
        let charm_up = format!("{}upgrades_to = \"y\"\neffects = [ {{ type = \"loot_luck\", add = 0.05 }} ]\n", head("charm"));
        assert!(parse_item(&charm_up).is_ok());
        // curse without fallback
        assert!(parse_item(&HEX.replace("curse_fallback = \"Twice the exp. The next quest isn't optional. You drank it, champ.\"\n", "")).is_err());
        // charm curse: lasting only
        let charm_curse = |c: &str| {
            format!("{}effects = [ {{ type = \"loot_luck\", add = 0.05 }} ]\nlooks_like = \"y\"\ncurse = [ {c} ]\ncurse_fallback = \"f\"\n", head("charm"))
        };
        assert!(parse_item(&charm_curse("{ type = \"xp_boost\", mult = 0.5, events = 5 }")).is_ok());
        assert!(parse_item(&charm_curse("{ type = \"no_pass\", offers = 1 }")).is_err());
        assert!(parse_item(&charm_curse("{ type = \"quest_time\", minutes = -5 }")).is_err());
        // enabled and curse_flavor
        let off = format!("{TONIC}enabled = false\n");
        assert!(!parse_item(&off).unwrap().enabled);
        let fl = format!("{HEX}\n[curse_flavor]\ntype = \"llm\"\nprompt = \"p\"\n");
        assert!(matches!(parse_item(&fl).unwrap().curse_flavor, Flavor::Llm { .. }));
    }

    #[test]
    fn charm_curse_events_only_for_plain_xp_boost() {
        let charm_curse = |c: &str| {
            format!("{}effects = [ {{ type = \"loot_luck\", add = 0.05 }} ]\nlooks_like = \"y\"\ncurse = [ {c} ]\ncurse_fallback = \"f\"\n", head("charm"))
        };
        let cases = [
            ("xp_boost events, no kinds", "{ type = \"xp_boost\", mult = 0.5, events = 5 }", true),
            ("xp_boost minutes", "{ type = \"xp_boost\", mult = 0.5, minutes = 5 }", true),
            ("xp_boost events with kinds", "{ type = \"xp_boost\", kinds = [\"commit\"], mult = 0.5, events = 5 }", false),
            ("xp_boost minutes with kinds", "{ type = \"xp_boost\", kinds = [\"commit\"], mult = 0.5, minutes = 5 }", true),
            ("skill_boost events", "{ type = \"skill_boost\", skill = \"rust\", mult = 0.5, events = 5 }", false),
            ("skill_boost minutes", "{ type = \"skill_boost\", skill = \"rust\", mult = 0.5, minutes = 5 }", true),
            ("quest_chance events", "{ type = \"quest_chance\", add = -0.1, events = 5 }", false),
            ("quest_chance minutes", "{ type = \"quest_chance\", add = -0.1, minutes = 5 }", true),
        ];
        for (label, curse, ok) in cases {
            let r = parse_item(&charm_curse(curse));
            assert_eq!(r.is_ok(), ok, "{label}: {r:?}");
        }
        // A consumable's curse may still count events.
        assert!(parse_item(&curse_only("{ type = \"skill_boost\", skill = \"rust\", mult = 0.5, events = 5 }")).is_ok());
    }

    #[test]
    fn bounds_are_checked() {
        let long = "x".repeat(40);
        let too_long = "x".repeat(41);
        let cases: Vec<(String, String, bool)> = vec![
            // lengths
            ("events 1".into(), consumable("{ type = \"xp_boost\", mult = 2, events = 1 }"), true),
            ("events 0".into(), consumable("{ type = \"xp_boost\", mult = 2, events = 0 }"), false),
            ("events 50".into(), consumable("{ type = \"xp_boost\", mult = 2, events = 50 }"), true),
            ("events 51".into(), consumable("{ type = \"xp_boost\", mult = 2, events = 51 }"), false),
            ("minutes 1".into(), consumable("{ type = \"xp_boost\", mult = 2, minutes = 1 }"), true),
            ("minutes 0".into(), consumable("{ type = \"xp_boost\", mult = 2, minutes = 0 }"), false),
            ("minutes 240".into(), consumable("{ type = \"xp_boost\", mult = 2, minutes = 240 }"), true),
            ("minutes 241".into(), consumable("{ type = \"xp_boost\", mult = 2, minutes = 241 }"), false),
            // xp_boost mult
            ("xp mult 1.01".into(), consumable("{ type = \"xp_boost\", mult = 1.01, events = 5 }"), true),
            ("xp mult 1".into(), consumable("{ type = \"xp_boost\", mult = 1, events = 5 }"), false),
            ("xp mult 3".into(), consumable("{ type = \"xp_boost\", mult = 3, events = 5 }"), true),
            ("xp mult 3.01".into(), consumable("{ type = \"xp_boost\", mult = 3.01, events = 5 }"), false),
            ("xp curse 0.1".into(), curse_only("{ type = \"xp_boost\", mult = 0.1, events = 5 }"), true),
            ("xp curse 0.09".into(), curse_only("{ type = \"xp_boost\", mult = 0.09, events = 5 }"), false),
            ("xp curse 0.99".into(), curse_only("{ type = \"xp_boost\", mult = 0.99, events = 5 }"), true),
            ("xp curse 1".into(), curse_only("{ type = \"xp_boost\", mult = 1, events = 5 }"), false),
            // skill_boost mult
            ("skill mult 1.01".into(), consumable("{ type = \"skill_boost\", skill = \"rust\", mult = 1.01, events = 5 }"), true),
            ("skill mult 1".into(), consumable("{ type = \"skill_boost\", skill = \"rust\", mult = 1, events = 5 }"), false),
            ("skill mult 3".into(), consumable("{ type = \"skill_boost\", skill = \"rust\", mult = 3, events = 5 }"), true),
            ("skill mult 3.01".into(), consumable("{ type = \"skill_boost\", skill = \"rust\", mult = 3.01, events = 5 }"), false),
            ("skill curse 0.1".into(), curse_only("{ type = \"skill_boost\", skill = \"rust\", mult = 0.1, events = 5 }"), true),
            ("skill curse 0.09".into(), curse_only("{ type = \"skill_boost\", skill = \"rust\", mult = 0.09, events = 5 }"), false),
            ("skill curse 0.99".into(), curse_only("{ type = \"skill_boost\", skill = \"rust\", mult = 0.99, events = 5 }"), true),
            ("skill curse 1".into(), curse_only("{ type = \"skill_boost\", skill = \"rust\", mult = 1, events = 5 }"), false),
            ("skill empty".into(), consumable("{ type = \"skill_boost\", skill = \"\", mult = 2, events = 5 }"), false),
            // quest_chance add
            ("qc charm 0.05".into(), charm("{ type = \"quest_chance\", add = 0.05 }"), true),
            ("qc charm 0.051".into(), charm("{ type = \"quest_chance\", add = 0.051 }"), false),
            ("qc charm 0".into(), charm("{ type = \"quest_chance\", add = 0 }"), false),
            ("qc consumable 0.2".into(), consumable("{ type = \"quest_chance\", add = 0.2, events = 5 }"), true),
            ("qc consumable 0.21".into(), consumable("{ type = \"quest_chance\", add = 0.21, events = 5 }"), false),
            ("qc consumable 0".into(), consumable("{ type = \"quest_chance\", add = 0, events = 5 }"), false),
            ("qc curse -0.2".into(), curse_only("{ type = \"quest_chance\", add = -0.2, events = 5 }"), true),
            ("qc curse -0.21".into(), curse_only("{ type = \"quest_chance\", add = -0.21, events = 5 }"), false),
            ("qc curse 0".into(), curse_only("{ type = \"quest_chance\", add = 0, events = 5 }"), false),
            // quest_time
            ("qt 1".into(), consumable("{ type = \"quest_time\", minutes = 1 }"), true),
            ("qt 0".into(), consumable("{ type = \"quest_time\", minutes = 0 }"), false),
            ("qt 60".into(), consumable("{ type = \"quest_time\", minutes = 60 }"), true),
            ("qt 61".into(), consumable("{ type = \"quest_time\", minutes = 61 }"), false),
            ("qt curse -30".into(), curse_only("{ type = \"quest_time\", minutes = -30 }"), true),
            ("qt curse -31".into(), curse_only("{ type = \"quest_time\", minutes = -31 }"), false),
            ("qt curse -1".into(), curse_only("{ type = \"quest_time\", minutes = -1 }"), true),
            ("qt curse 0".into(), curse_only("{ type = \"quest_time\", minutes = 0 }"), false),
            // quest_reward
            ("qr 1.01".into(), consumable("{ type = \"quest_reward\", mult = 1.01 }"), true),
            ("qr 1".into(), consumable("{ type = \"quest_reward\", mult = 1 }"), false),
            ("qr 3".into(), consumable("{ type = \"quest_reward\", mult = 3 }"), true),
            ("qr 3.01".into(), consumable("{ type = \"quest_reward\", mult = 3.01 }"), false),
            // loot_luck
            ("ll 0.1".into(), charm("{ type = \"loot_luck\", add = 0.1 }"), true),
            ("ll 0.11".into(), charm("{ type = \"loot_luck\", add = 0.11 }"), false),
            ("ll 0".into(), charm("{ type = \"loot_luck\", add = 0 }"), false),
            // first_of_day
            ("fod 1".into(), charm("{ type = \"first_of_day\", kind = \"commit\", bonus = 1 }"), true),
            ("fod 0".into(), charm("{ type = \"first_of_day\", kind = \"commit\", bonus = 0 }"), false),
            ("fod 100".into(), charm("{ type = \"first_of_day\", kind = \"commit\", bonus = 100 }"), true),
            ("fod 101".into(), charm("{ type = \"first_of_day\", kind = \"commit\", bonus = 101 }"), false),
            ("fod internal kind".into(), charm("{ type = \"first_of_day\", kind = \"quest_completed\", bonus = 10 }"), false),
            ("fod loot kind".into(), charm("{ type = \"first_of_day\", kind = \"box_opened\", bonus = 10 }"), false),
            // offer_time
            ("ot 1".into(), charm("{ type = \"offer_time\", seconds = 1 }"), true),
            ("ot 0".into(), charm("{ type = \"offer_time\", seconds = 0 }"), false),
            ("ot 120".into(), charm("{ type = \"offer_time\", seconds = 120 }"), true),
            ("ot 121".into(), charm("{ type = \"offer_time\", seconds = 121 }"), false),
            // no_pass
            ("np 1".into(), curse_only("{ type = \"no_pass\", offers = 1 }"), true),
            ("np 0".into(), curse_only("{ type = \"no_pass\", offers = 0 }"), false),
            ("np 3".into(), curse_only("{ type = \"no_pass\", offers = 3 }"), true),
            ("np 4".into(), curse_only("{ type = \"no_pass\", offers = 4 }"), false),
            // summon_choice
            ("sc 2".into(), consumable("{ type = \"summon_choice\", n = 2 }"), true),
            ("sc 1".into(), consumable("{ type = \"summon_choice\", n = 1 }"), false),
            ("sc 3".into(), consumable("{ type = \"summon_choice\", n = 3 }"), true),
            ("sc 4".into(), consumable("{ type = \"summon_choice\", n = 4 }"), false),
            // title text
            ("title 1".into(), title("{ type = \"title\", text = \"x\" }"), true),
            ("title 0".into(), title("{ type = \"title\", text = \"\" }"), false),
            ("title 40".into(), title(&format!("{{ type = \"title\", text = \"{long}\" }}")), true),
            ("title 41".into(), title(&format!("{{ type = \"title\", text = \"{too_long}\" }}")), false),
            // curse-only effects still validate
            ("forced_summon".into(), curse_only("{ type = \"forced_summon\" }"), true),
            ("weight 1".into(), TONIC.replace("weight = 6", "weight = 1"), true),
        ];
        for (label, toml, ok) in cases {
            let r = parse_item(&toml);
            assert_eq!(r.is_ok(), ok, "{label}: {r:?}\n{toml}");
        }
    }

    fn write(dir: &std::path::Path, name: &str, text: &str) {
        std::fs::write(dir.join(name), text).unwrap();
    }

    fn skills() -> Vec<Skill> {
        let (skills, errors) = crate::skills::load_dir(&std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/skills"));
        assert!(errors.is_empty());
        skills
    }

    fn plain(id: &str, extra: &str) -> String {
        format!(
            "id = \"{id}\"\nname = \"{id}\"\ncategory = \"consumable\"\ntier = \"bronze\"\nflavor = \"f\"\n{extra}\neffects = [ {{ type = \"reroll\" }} ]\n"
        )
    }

    #[test]
    fn load_dir_skips_bad_and_duplicates() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "a.toml", &plain("a", ""));
        write(dir.path(), "b_bad.toml", "id = ");
        write(dir.path(), "c_dup.toml", &plain("a", ""));
        write(dir.path(), "d.toml", &plain("d", ""));
        write(dir.path(), "notes.txt", "ignored");
        let (items, errors) = load_dir(dir.path(), &skills());
        assert_eq!(items.iter().map(|i| i.id.as_str()).collect::<Vec<_>>(), ["a", "d"]);
        assert_eq!(errors.len(), 2);
        assert!(errors.iter().any(|e| e.file.ends_with("b_bad.toml")));
        assert!(errors.iter().any(|e| e.file.ends_with("c_dup.toml") && e.message.contains("duplicate")));
        let (none, errs) = load_dir(&dir.path().join("missing"), &skills());
        assert!(none.is_empty() && errs.is_empty());
    }

    #[test]
    fn dangling_refs_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let fake = "curse = [ { type = \"forced_summon\" } ]\ncurse_fallback = \"f\"\n";
        write(dir.path(), "base.toml", &plain("base", ""));
        write(dir.path(), "fake.toml", &plain("fake", &format!("looks_like = \"base\"\n{fake}")));
        write(dir.path(), "good.toml", &plain("good", ""));
        write(dir.path(), "nope_look.toml", &plain("nope_look", &format!("looks_like = \"nope\"\n{fake}")));
        write(dir.path(), "cursed_look.toml", &plain("cursed_look", &format!("looks_like = \"fake\"\n{fake}")));
        let charm = |id: &str, extra: &str| {
            format!("id = \"{id}\"\nname = \"n\"\ncategory = \"charm\"\ntier = \"bronze\"\nflavor = \"f\"\n{extra}\neffects = [ {{ type = \"loot_luck\", add = 0.05 }} ]\n")
        };
        write(dir.path(), "up_nope.toml", &charm("up_nope", "upgrades_to = \"nope\""));
        write(dir.path(), "up_ok.toml", &charm("up_ok", "upgrades_to = \"up_target\""));
        write(dir.path(), "up_target.toml", &charm("up_target", ""));
        // looks_like must stay in the same category
        write(dir.path(), "wrong_cat.toml", &charm("wrong_cat", "looks_like = \"base\"\ncurse = [ { type = \"xp_boost\", mult = 0.5, events = 5 } ]\ncurse_fallback = \"f\"\n"));
        write(
            dir.path(),
            "boost_nope.toml",
            &plain("boost_nope", "").replace("{ type = \"reroll\" }", "{ type = \"skill_boost\", skill = \"nope\", mult = 2, events = 5 }"),
        );
        write(
            dir.path(),
            "boost_ok.toml",
            &plain("boost_ok", "").replace("{ type = \"reroll\" }", "{ type = \"skill_boost\", skill = \"rust\", mult = 2, events = 5 }"),
        );
        let (items, errors) = load_dir(dir.path(), &skills());
        let ids: Vec<&str> = items.iter().map(|i| i.id.as_str()).collect();
        assert_eq!(ids, ["base", "boost_ok", "fake", "good", "up_ok", "up_target"]);
        assert_eq!(errors.len(), 5, "{errors:?}");
        for f in ["nope_look", "cursed_look", "up_nope", "wrong_cat", "boost_nope"] {
            assert!(errors.iter().any(|e| e.file.ends_with(format!("{f}.toml"))), "{f}: {errors:?}");
        }
    }

    #[test]
    fn cursed_name_must_differ_from_disguise() {
        let dir = tempfile::tempdir().unwrap();
        let curse = "curse = [ { type = \"forced_summon\" } ]\ncurse_fallback = \"f\"\n";
        write(dir.path(), "base.toml", &plain("base", ""));
        // `plain` names an item after its id: this one takes the name of what it looks like.
        let same = plain("same", &format!("looks_like = \"base\"\n{curse}")).replace("name = \"same\"", "name = \"base\"");
        write(dir.path(), "same.toml", &same);
        write(dir.path(), "own.toml", &plain("own", &format!("looks_like = \"base\"\n{curse}")));
        let (items, errors) = load_dir(dir.path(), &skills());
        let ids: Vec<&str> = items.iter().map(|i| i.id.as_str()).collect();
        assert_eq!(ids, ["base", "own"]);
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert!(errors[0].file.ends_with("same.toml"));
        assert!(errors[0].message.contains("name"), "{}", errors[0].message);
    }

    #[test]
    fn title_cannot_be_cursed_and_curse_needs_looks_like() {
        let titled = format!(
            "{}looks_like = \"y\"\neffects = [ {{ type = \"title\", text = \"T\" }} ]\ncurse = [ {{ type = \"forced_summon\" }} ]\ncurse_fallback = \"f\"\n",
            head("title")
        );
        assert!(parse_item(&titled).unwrap_err().contains("title"));
        let no_look = format!("{}curse = [ {{ type = \"forced_summon\" }} ]\ncurse_fallback = \"f\"\n", plain("x", ""));
        assert!(parse_item(&no_look).unwrap_err().contains("looks_like"));
        assert!(parse_item(&format!("{no_look}looks_like = \"y\"\n")).is_ok());
    }
}
