//! Plain-language lines saying what an item does, for the sheet's Inspect view.
use super::def::{Effect, ItemDef, Length};
use super::view::num;
use crate::engine::base_label;
use crate::event::EventKind;
use crate::skills::Skill;

/// What `def`'s effects do, one sentence each. For a charm they apply while it's equipped;
/// for a consumable, when it's used. Describe the def the player is shown, never a disguised
/// curse's true one.
pub fn does(def: &ItemDef, skills: &[Skill]) -> Vec<String> {
    def.effects.iter().map(|e| sentence(e, skills)).collect()
}

/// What `def`'s curse does, one sentence each: empty for a clean item.
pub fn curse_does(def: &ItemDef, skills: &[Skill]) -> Vec<String> {
    def.curse.iter().map(|e| sentence(e, skills)).collect()
}

fn kinds_text(kinds: &[EventKind]) -> String {
    let names: Vec<&str> = kinds.iter().filter_map(|k| base_label(*k)).collect();
    match names.as_slice() {
        [] => "events".into(),
        [one] => format!("{one} events"),
        [rest @ .., last] => format!("{} and {last} events", rest.join(", ")),
    }
}

/// "your next 5 commit events" or "commit events for 30 minutes".
fn over(len: &Length, what: &str) -> String {
    match len {
        Length::Events(1) => format!("your next {}", what.trim_end_matches('s')),
        Length::Events(n) => format!("your next {n} {what}"),
        Length::Minutes(m) => format!("{what} for {}", minutes(*m)),
    }
}

fn minutes(m: u32) -> String {
    if m == 1 { "1 minute".into() } else { format!("{m} minutes") }
}

fn pct(x: f64) -> String {
    format!("{}%", num(x.abs() * 100.0))
}

fn sentence(e: &Effect, skills: &[Skill]) -> String {
    match e {
        Effect::XpBoost { kinds, mult, len } => {
            format!("×{} base exp on {}.", num(*mult), over(len, &kinds_text(kinds)))
        }
        Effect::SkillBoost { skill, mult, len } => {
            let name = skills.iter().find(|s| &s.id == skill).map_or(skill.as_str(), |s| s.name.as_str());
            format!("×{} {name} skill exp on {}.", num(*mult), over(len, &format!("{name} events")))
        }
        Effect::FirstOfDay { kind, bonus } => {
            format!("Your first {} each day earns +{bonus} exp.", base_label(*kind).unwrap_or(kind.as_str()))
        }
        Effect::QuestChance { add, len } => {
            let more = if *add < 0.0 { "less" } else { "more" };
            let base = format!("Quests are {} {more} likely to be offered", pct(*add));
            match len {
                None => format!("{base}."),
                Some(Length::Events(n)) => format!("{base} for your next {n} events."),
                Some(Length::Minutes(m)) => format!("{base} for {}.", minutes(*m)),
            }
        }
        Effect::OfferTime { seconds } => format!("Quest offers stay up {seconds} seconds longer."),
        Effect::PassForgiveness => "Passing on a quest offer doesn't count against your pass limit.".into(),
        Effect::ChainWard => "Protects your quest chain: the next failed quest won't reset it.".into(),
        Effect::QuestTime { minutes: m } if *m < 0 => {
            format!("Your next accepted quest gets {} less.", minutes(m.unsigned_abs()))
        }
        Effect::QuestTime { minutes: m } => format!("Adds {} to your active quest.", minutes(m.unsigned_abs())),
        Effect::QuestReward { mult } => format!("Your next completed quest pays ×{} exp.", num(*mult)),
        Effect::SummonQuest => "Summons a quest offer right now.".into(),
        Effect::SummonChoice { n } => format!("Summons {n} different quests to choose one from."),
        Effect::Reroll => "Swaps the quest on offer for a different one.".into(),
        Effect::Shortcut => "Completes the current step of your active quest.".into(),
        Effect::Identify => {
            "Reveals a hidden achievement, or shows whether an item is cursed and what it really is.".into()
        }
        Effect::LootLuck { add } if *add < 0.0 => format!("Loot boxes are {} less likely to drop.", pct(*add)),
        Effect::LootLuck { add } => format!("Loot boxes are {} more likely to drop.", pct(*add)),
        Effect::Transmute => "Upgrades an unopened box by one tier.".into(),
        Effect::BonusRoll => "The next box you open gives one extra item.".into(),
        Effect::Title { text } => format!("Wear it to show “{text}” as your title."),
        Effect::NoPass { offers: 1 } => "You can't pass on the next quest offer.".into(),
        Effect::NoPass { offers } => format!("You can't pass on the next {offers} quest offers."),
        Effect::ForcedSummon => "Summons a quest whether you want one or not.".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::loot::parse_item;

    fn item(src: &str) -> ItemDef {
        parse_item(src).unwrap()
    }

    #[test]
    fn shipped_items_read_plainly() {
        let cases = [
            (include_str!("../../assets/items/magpie_charm.toml"), "Loot boxes are 5% more likely to drop."),
            (include_str!("../../assets/items/early_bird_charm.toml"), "Your first commit each day earns +25 exp."),
            (include_str!("../../assets/items/tonic_of_focus.toml"), "×1.5 base exp on your next 5 commit events."),
            (include_str!("../../assets/items/elixir_of_momentum.toml"), "×1.25 base exp on events for 30 minutes."),
            (include_str!("../../assets/items/extra_pocket.toml"), "The next box you open gives one extra item."),
            (include_str!("../../assets/items/patient_hourglass_charm.toml"), "Quest offers stay up 30 seconds longer."),
        ];
        for (src, want) in cases {
            assert_eq!(does(&item(src), &[]), vec![want.to_string()], "{src}");
        }
    }

    #[test]
    fn skill_boost_uses_the_skill_name() {
        let def = item(include_str!("../../assets/items/draught_of_rust.toml"));
        let rust: Skill = crate::skills::parse_skill("id = \"rust\"\nname = \"Rust\"\nglobs = [\"*.rs\"]\n").unwrap();
        assert_eq!(does(&def, &[rust]), vec!["×2 Rust skill exp on your next 5 Rust events.".to_string()]);
    }

    #[test]
    fn every_shipped_item_has_a_line_per_effect_and_curse() {
        static ITEMS: include_dir::Dir = include_dir::include_dir!("$CARGO_MANIFEST_DIR/assets/items");
        for f in ITEMS.files() {
            let def = item(f.contents_utf8().unwrap());
            assert_eq!(does(&def, &[]).len(), def.effects.len(), "{}", def.id);
            assert_eq!(curse_does(&def, &[]).len(), def.curse.len(), "{}", def.id);
            assert!(does(&def, &[]).iter().chain(curse_does(&def, &[]).iter()).all(|l| l.ends_with('.')), "{}", def.id);
        }
    }
}
