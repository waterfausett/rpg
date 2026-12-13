//! Loot commands from the character sheet, run on the inbox thread (`Runtime::loot`). After a
//! command succeeds the thread presents its unlocks, rolls its drop sources, updates the quest
//! pill and raises what it summoned.
use crate::runtime::{self, log, AppState, OutcomeSink, QuestRuntime};
use anyhow::{anyhow, Result};
use chrono::{DateTime, FixedOffset, Utc};
use rpg_core::config::Config;
use rpg_core::engine::Outcome;
use rpg_core::event::EventKind;
use rpg_core::loot::actions::{self, Identified, Side, Target, UseCtx};
use rpg_core::loot::{self, boxes, view, Category, ItemState};
use rpg_core::quests::state::QuestView;
use rpg_core::rules::Rules;
use serde_json::{json, Value};

/// A character sheet loot command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LootCmd {
    Inventory,
    OpenBox(i64),
    OpenAll,
    Use { row: i64, target: Target },
    Equip(i64),
    Unequip(i64),
    /// Any bag row of the stack to combine.
    Combine(i64),
    WearTitle(Option<i64>),
}

/// The answer to a [`LootCmd`]: its reply JSON, a refusal reason shown verbatim, or a failure.
#[derive(Debug, Clone, PartialEq)]
pub enum LootReply {
    Ok(Value),
    Refused(String),
    Failed(String),
}

/// The text of every `Failed` reply from a command. The real error is logged: core errors can
/// name a cursed item's true id, which the browser must not see before it is known.
pub(crate) const FAILED: &str = "Something went wrong. Details are in the log.";

/// Where a command came from. A curse revealed from the sheet shows on the sheet's reveal
/// card, so it gets no CURSED banner too; one revealed from an overlay button does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Origin {
    Sheet,
    Overlay,
}

/// What a command did: its reply, and what the runtime still has to carry out.
#[derive(Default)]
struct Done {
    reply: Value,
    outcome: Option<Outcome>,
    quest: Option<QuestView>,
    side: Vec<Side>,
}

impl Done {
    fn reply(reply: Value) -> Done {
        Done { reply, ..Done::default() }
    }
}

/// Run `cmd`, then carry out what it leaves to the runtime. An error whose message is a
/// refusal reason is `Refused`; any other is logged and answered with the generic [`FAILED`].
pub(crate) fn run(state: &AppState, sink: &dyn OutcomeSink, quest: &mut QuestRuntime, cmd: LootCmd, origin: Origin, now: DateTime<Utc>) -> LootReply {
    let rules = runtime::read(&state.rules);
    let ctx = runtime::use_ctx(quest, sink);
    let cfg = runtime::session_cfg(state, ctx.quests_on);
    let tz = runtime::local_offset(now);
    let reply = match runtime::store_call(state, || exec(state, &rules, &cfg, &ctx, cmd, now, tz)) {
        Ok(done) => {
            after(state, sink, quest, done.outcome, done.quest, &done.side, origin, now);
            // Inventory only reads; every other command may have changed the bag.
            if cmd != LootCmd::Inventory {
                runtime::guarded(state, "inventory changed", || sink.inventory_changed());
            }
            LootReply::Ok(done.reply)
        }
        Err(e) => {
            let msg = e.to_string();
            if loot::is_reason(&msg) {
                LootReply::Refused(msg)
            } else {
                log(&state.paths, &format!("loot command {cmd:?} failed: {e:#}"));
                LootReply::Failed(FAILED.into())
            }
        }
    };
    runtime::try_forced_summon(state, sink, quest, now);
    reply
}

#[allow(clippy::too_many_arguments)]
fn exec(state: &AppState, rules: &Rules, cfg: &Config, ctx: &UseCtx, cmd: LootCmd, now: DateTime<Utc>, tz: FixedOffset) -> Result<Done> {
    let store = &*state.store;
    let roll = &mut || fastrand::f64();
    match cmd {
        LootCmd::Inventory => Ok(Done::reply(serde_json::to_value(view::inventory(store, rules, cfg, ctx, now, tz)?)?)),
        LootCmd::OpenBox(id) => {
            let (opened, out) = boxes::open_box(store, rules, cfg, id, now, tz, roll)?;
            let reply = json!({ "opened": [opened_json(state, rules, &opened)?] });
            Ok(Done { reply, outcome: Some(out), ..Done::default() })
        }
        LootCmd::OpenAll => {
            let (all, out) = boxes::open_all(store, rules, cfg, now, tz, roll)?;
            let opened = all.iter().map(|o| opened_json(state, rules, o)).collect::<Result<Vec<_>>>()?;
            Ok(Done { reply: json!({ "opened": opened }), outcome: Some(out), ..Done::default() })
        }
        LootCmd::Use { row, target } => {
            // Faces before the action: what the used item and an Identify target looked like.
            let was_used = face_before(store, rules, row)?;
            let was_target = match target {
                Target::Item(t) => face_before(store, rules, t)?,
                _ => None,
            };
            let r = actions::use_item(store, rules, cfg, row, &target, ctx, now, tz, roll)?;
            let used = view::face_of(store, rules, &r.item_id, Category::Consumable)?;
            let curse = match (r.cursed, was_used) {
                (true, Some(was)) => curse_json(store, rules, was, &r.item_id, Category::Consumable)?,
                _ => Value::Null,
            };
            let identified = match &r.identified {
                None => Value::Null,
                Some(Identified::Rule(id)) => {
                    let rule = rules.list.iter().find(|x| &x.id == id);
                    let name = rule.map_or(id.as_str(), |x| x.name.as_str());
                    json!({ "kind": "rule", "id": id, "name": name, "hint": rule.and_then(|x| x.hint.clone()) })
                }
                Some(Identified::Item { item_id, cursed }) => {
                    // An item with no definition shows as an Unknown relic, never its raw id.
                    let category = was_target.as_ref().map_or(Category::Consumable, |w| w.category);
                    let face = view::face_of(store, rules, item_id, category)?;
                    let was = was_target.unwrap_or_else(|| face.clone());
                    json!({ "kind": "item", "was": was, "face": face, "cursed": cursed })
                }
            };
            let reply = json!({ "used": used, "curse": curse, "identified": identified });
            Ok(Done { reply, outcome: Some(r.outcome), quest: r.quest, side: r.side })
        }
        LootCmd::Equip(row) => {
            // A cursed copy that isn't clean starts its curse when it goes on.
            let item = store.item_row(row)?.filter(|r| r.state == ItemState::Bag);
            let def = item.as_ref().and_then(|i| rules.items.iter().find(|d| d.id == i.item_id).map(|d| (i, d)));
            let cursing = def.is_some_and(|(i, d)| d.is_cursed() && !i.clean);
            let was = match def {
                Some((i, d)) if cursing => Some((view::face_of(store, rules, &i.item_id, d.category)?, d.id.clone(), d.category)),
                _ => None,
            };
            let out = actions::equip(store, rules, cfg, row, now, tz)?;
            let curse = match was {
                Some((was, id, category)) => curse_json(store, rules, was, &id, category)?,
                None => Value::Null,
            };
            Ok(Done { reply: json!({ "curse": curse }), outcome: Some(out), ..Done::default() })
        }
        LootCmd::Unequip(row) => {
            actions::unequip(store, row, now)?;
            Ok(Done::reply(json!({})))
        }
        LootCmd::Combine(row) => {
            let item = store.item_row(row)?.filter(|r| r.state == ItemState::Bag).ok_or_else(|| anyhow!(loot::NOT_IN_BAG))?;
            let (_, out) = actions::combine(store, rules, cfg, &item.item_id, now, tz)?;
            Ok(Done { reply: json!({}), outcome: Some(out), ..Done::default() })
        }
        LootCmd::WearTitle(row) => {
            actions::wear_title(store, rules, row)?;
            Ok(Done::reply(json!({})))
        }
    }
}

/// One opened box for the reply; its items' faces come from `shown_as` now.
fn opened_json(state: &AppState, rules: &Rules, o: &boxes::Opened) -> Result<Value> {
    let mut items = Vec::new();
    for (_, item_id) in &o.items {
        items.push(view::face_of(&state.store, rules, item_id, Category::Consumable)?);
    }
    Ok(json!({ "box_id": o.box_id, "tier": o.tier, "items": items }))
}

/// What bag row `row` shows as now (its disguise while unknown), or `None` if it's gone.
fn face_before(store: &rpg_core::store::Store, rules: &Rules, row: i64) -> Result<Option<view::ItemFace>> {
    match store.item_row(row)? {
        Some(r) => Ok(Some(view::face_of(store, rules, &r.item_id, Category::Consumable)?)),
        None => Ok(None),
    }
}

/// A revealed curse: the face it had (`was`), the true face now, and the curse text.
fn curse_json(store: &rpg_core::store::Store, rules: &Rules, was: view::ItemFace, item_id: &str, category: Category) -> Result<Value> {
    let text = rules.items.iter().find(|d| d.id == item_id).and_then(|d| d.curse_fallback.clone()).unwrap_or_default();
    let face = view::face_of(store, rules, item_id, category)?;
    Ok(json!({ "was": was, "face": face, "text": text }))
}

/// After a successful command: present its unlocks, roll its drop sources, send the quest
/// pill, then raise what it summoned (a forced summon is left to `try_forced_summon`).
#[allow(clippy::too_many_arguments)]
fn after(
    state: &AppState,
    sink: &dyn OutcomeSink,
    quest: &mut QuestRuntime,
    outcome: Option<Outcome>,
    view: Option<QuestView>,
    side: &[Side],
    origin: Origin,
    now: DateTime<Utc>,
) {
    if let Some(mut out) = outcome {
        let sources = out.drop_sources.clone();
        if !out.loot_events.is_empty() || !out.unlocks.is_empty() {
            let last = out.loot_events.last().cloned();
            if origin == Origin::Sheet {
                out.loot_events.retain(|e| e.kind != EventKind::CurseRevealed);
            }
            match last {
                Some(ev) => runtime::guarded(state, "presenting a loot command", || sink.present(vec![(ev, out)], false)),
                None => log(&state.paths, "loot command unlocked with no loot event; not presented"),
            }
        }
        runtime::drop_loot(state, sink, &sources, now);
    }
    if let Some(v) = view {
        runtime::guarded(state, "quest update", || sink.quest_update(v));
    }
    for s in side {
        match *s {
            Side::Summon { n } => runtime::summon(state, sink, quest, n, now),
            Side::Reroll => runtime::reroll(state, sink, quest, now),
            Side::ForcedSummon => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::tests::{add_item, fixture, quest_fixture, quiet, start_quest, Fixture, RecSink};
    use rpg_core::loot;
    use rpg_core::quests::state::QuestStatus;
    use rpg_core::rules::{Rules, Tier};

    const HOURGLASS: &str = include_str!("../../rpg-core/assets/items/hourglass.toml");
    const SHORTCUT: &str = include_str!("../../rpg-core/assets/items/shortcut_scroll.toml");

    fn go(f: &Fixture, sink: &RecSink, q: &mut QuestRuntime, cmd: LootCmd) -> LootReply {
        run(&f.state, sink, q, cmd, Origin::Sheet, Utc::now())
    }

    fn ok(r: LootReply) -> serde_json::Value {
        match r {
            LootReply::Ok(v) => v,
            other => panic!("expected Ok, got {other:?}"),
        }
    }

    fn use_cmd(row: i64) -> LootCmd {
        LootCmd::Use { row, target: Target::None }
    }

    #[test]
    fn inventory_cmd_replies_view() {
        let f = fixture(Rules::default(), None);
        add_item(&f, HOURGLASS);
        let row = f.state.store.insert_item("hourglass", Utc::now()).unwrap();
        let v = ok(go(&f, &RecSink::default(), &mut quiet(), LootCmd::Inventory));
        let stack = &v["consumables"][0];
        assert_eq!(stack["key"], row);
        assert_eq!(stack["face"]["name"], "Hourglass");
        assert_eq!(stack["blocked"], loot::NO_QUEST);
    }

    #[test]
    fn use_refusal_maps_to_refused() {
        let f = fixture(Rules::default(), None);
        add_item(&f, HOURGLASS);
        let row = f.state.store.insert_item("hourglass", Utc::now()).unwrap();
        let sink = RecSink::default();
        assert_eq!(go(&f, &sink, &mut quiet(), use_cmd(row)), LootReply::Refused("No active quest.".into()));
        assert_eq!(f.state.store.item_row(row).unwrap().unwrap().state, loot::ItemState::Bag);
        assert!(sink.presented.lock().unwrap().is_empty());
    }

    #[test]
    fn other_errors_are_failures_and_logged() {
        let f = fixture(Rules::default(), None);
        add_item(&f, HOURGLASS);
        let row = f.state.store.insert_item("hourglass", Utc::now()).unwrap();
        // An hourglass takes no target: a bug in the caller, not a refusal.
        let r = go(&f, &RecSink::default(), &mut quiet(), LootCmd::Use { row, target: Target::Box(1) });
        assert!(matches!(r, LootReply::Failed(_)), "{r:?}");
        let log = std::fs::read_to_string(f.state.paths.log()).unwrap();
        assert!(log.contains("can't be used"), "{log}");
    }

    #[test]
    fn failed_reply_is_generic() {
        let f = fixture(Rules::default(), None);
        add_item(&f, include_str!("../../rpg-core/assets/items/scroll_of_identify.toml"));
        let scroll = f.state.store.insert_item("scroll_of_identify", Utc::now()).unwrap();
        // A target an Identify can't take: an error outside the reason set, naming the true def.
        let r = go(&f, &RecSink::default(), &mut quiet(), LootCmd::Use { row: scroll, target: Target::Box(1) });
        assert_eq!(r, LootReply::Failed("Something went wrong. Details are in the log.".into()));
        let log = std::fs::read_to_string(f.state.paths.log()).unwrap();
        assert!(log.contains("scroll_of_identify can't be used"), "the detail is logged: {log}");
    }

    #[test]
    fn double_use_second_is_refused() {
        let f = quest_fixture();
        add_item(&f, HOURGLASS);
        let sink = RecSink::default();
        let mut q = quiet();
        start_quest(&f, &sink, &mut q);
        let row = f.state.store.insert_item("hourglass", Utc::now()).unwrap();
        let v = ok(go(&f, &sink, &mut q, use_cmd(row)));
        assert_eq!(v["used"]["name"], "Hourglass");
        assert!(v["curse"].is_null() && v["identified"].is_null(), "{v}");
        assert_eq!(sink.updates(), vec![QuestStatus::Active, QuestStatus::Active], "the pill moved its deadline");
        assert_eq!(go(&f, &sink, &mut q, use_cmd(row)), LootReply::Refused(loot::NOT_IN_BAG.into()));
        assert_eq!(sink.updates().len(), 2, "a refused use sends nothing");
    }

    #[test]
    fn open_box_presents_unlocks() {
        let opener = rpg_core::rules::parse_rule(
            "id = \"opener\"\nname = \"Opener\"\ntier = \"bronze\"\nxp = 5\nfallback = \"f\"\ntrigger = [\"box_opened\"]\n",
        )
        .unwrap();
        let f = fixture(Rules { list: vec![opener], ..Rules::default() }, None);
        add_item(&f, HOURGLASS);
        let id = f.state.store.insert_box(Tier::Bronze, "achievement", "x", Utc::now()).unwrap();
        let sink = RecSink::default();
        let v = ok(go(&f, &sink, &mut quiet(), LootCmd::OpenBox(id)));
        let opened = &v["opened"][0];
        assert_eq!(opened["box_id"], id);
        assert_eq!(opened["tier"], "bronze");
        assert_eq!(opened["items"][0]["name"], "Hourglass");
        assert_eq!(*sink.unlocked.lock().unwrap(), ["opener"]);
        assert_eq!(*sink.presented.lock().unwrap(), [(1, false)]);
        // Nothing left: Open all opens nothing.
        let v = ok(go(&f, &sink, &mut quiet(), LootCmd::OpenAll));
        assert_eq!(v["opened"], serde_json::json!([]));
    }

    #[test]
    fn loot_command_refreshes_tools() {
        let f = fixture(Rules::default(), None);
        add_item(&f, HOURGLASS);
        let sink = RecSink::default();
        let row = f.state.store.insert_item("hourglass", Utc::now()).unwrap();
        assert!(matches!(go(&f, &sink, &mut quiet(), use_cmd(row)), LootReply::Refused(_)));
        assert_eq!(sink.inv_changed.load(std::sync::atomic::Ordering::SeqCst), 0, "a refused use changes nothing");
        let id = f.state.store.insert_box(Tier::Bronze, "achievement", "x", Utc::now()).unwrap();
        ok(go(&f, &sink, &mut quiet(), LootCmd::OpenBox(id)));
        assert_eq!(sink.inv_changed.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    #[test]
    fn shortcut_completion_rolls_drop() {
        let f = quest_fixture();
        add_item(&f, SHORTCUT);
        // A forced roll: every quest completion drops.
        f.state.cfg.write().unwrap().loot.quest_drop.bronze = 1.0;
        let sink = RecSink::default();
        let mut q = quiet();
        start_quest(&f, &sink, &mut q);
        let row = f.state.store.insert_item("shortcut_scroll", Utc::now()).unwrap();
        ok(go(&f, &sink, &mut q, use_cmd(row)));
        assert_eq!(sink.updates().last(), Some(&QuestStatus::Completed));
        let boxes = f.state.store.unopened_boxes().unwrap();
        assert_eq!(boxes.len(), 1, "the completion dropped a box");
        assert_eq!(boxes[0].source_id, "sure_thing");
    }

    const FOOT: &str = include_str!("../../rpg-core/assets/items/rabbits_foot.toml");
    const CURSED_FOOT: &str = include_str!("../../rpg-core/assets/items/cursed_rabbits_foot.toml");
    const GOLDEN_FOOT: &str = include_str!("../../rpg-core/assets/items/golden_rabbits_foot.toml");
    const TITLE: &str = include_str!("../../rpg-core/assets/items/title_merger_of_branches.toml");

    #[test]
    fn equip_replies_the_curse_it_starts() {
        let f = fixture(Rules::default(), None);
        add_item(&f, FOOT);
        add_item(&f, CURSED_FOOT);
        let sink = RecSink::default();
        let mut q = quiet();
        let clean = f.state.store.insert_item("rabbits_foot", Utc::now()).unwrap();
        assert_eq!(ok(go(&f, &sink, &mut q, LootCmd::Equip(clean))), serde_json::json!({ "curse": null }));
        assert_eq!(ok(go(&f, &sink, &mut q, LootCmd::Unequip(clean))), serde_json::json!({}));
        let cursed = f.state.store.insert_item("cursed_rabbits_foot", Utc::now()).unwrap();
        let v = ok(go(&f, &sink, &mut q, LootCmd::Equip(cursed)));
        assert_eq!(v["curse"]["face"]["name"], "Cursed Rabbit's Foot");
        assert!(v["curse"]["text"].as_str().unwrap().starts_with("More quests, sure."), "{v}");
        assert_eq!(*sink.presented.lock().unwrap(), [(1, false)], "the curse_revealed event");
        assert_eq!(go(&f, &sink, &mut q, LootCmd::Unequip(cursed)), LootReply::Refused(loot::STUCK.into()));
    }

    #[test]
    fn combine_and_wear_title() {
        let f = fixture(Rules::default(), None);
        for t in [FOOT, GOLDEN_FOOT, TITLE] {
            add_item(&f, t);
        }
        let sink = RecSink::default();
        let mut q = quiet();
        let feet: Vec<i64> = (0..2).map(|_| f.state.store.insert_item("rabbits_foot", Utc::now()).unwrap()).collect();
        assert_eq!(go(&f, &sink, &mut q, LootCmd::Combine(feet[1])), LootReply::Refused(loot::NEEDS_THREE.into()));
        f.state.store.insert_item("rabbits_foot", Utc::now()).unwrap();
        assert_eq!(ok(go(&f, &sink, &mut q, LootCmd::Combine(feet[1]))), serde_json::json!({}));
        let bag: Vec<String> = f.state.store.items_in(ItemState::Bag).unwrap().into_iter().map(|r| r.item_id).collect();
        assert_eq!(bag, ["golden_rabbits_foot"]);
        assert_eq!(go(&f, &sink, &mut q, LootCmd::Combine(999)), LootReply::Refused(loot::NOT_IN_BAG.into()));

        let title = f.state.store.insert_item("title_merger_of_branches", Utc::now()).unwrap();
        assert_eq!(ok(go(&f, &sink, &mut q, LootCmd::WearTitle(Some(title)))), serde_json::json!({}));
        let rules = f.state.rules.read().unwrap().clone();
        assert_eq!(actions::worn_title(&f.state.store, &rules).unwrap().as_deref(), Some("Merger of Branches"));
        assert_eq!(ok(go(&f, &sink, &mut q, LootCmd::WearTitle(None))), serde_json::json!({}));
        assert_eq!(actions::worn_title(&f.state.store, &rules).unwrap(), None);
    }

    const JINXED: &str = include_str!("../../rpg-core/assets/items/jinxed_horn.toml");
    const HORN: &str = include_str!("../../rpg-core/assets/items/summoning_horn.toml");
    const IDENTIFY: &str = include_str!("../../rpg-core/assets/items/scroll_of_identify.toml");

    #[test]
    fn cursed_use_reply_has_was_and_true_face() {
        let f = quest_fixture();
        add_item(&f, HORN);
        add_item(&f, JINXED);
        crate::runtime::tests::stored_commit(&f);
        let row = f.state.store.insert_item("jinxed_horn", Utc::now()).unwrap();
        let v = ok(go(&f, &RecSink::default(), &mut quiet(), use_cmd(row)));
        assert_eq!(v["curse"]["was"]["name"], "Summoning Horn");
        assert_eq!(v["curse"]["face"]["name"], "Jinxed Horn");
        assert!(!v["curse"]["face"]["curse"].as_array().unwrap().is_empty(), "{v}");
        assert!(!v["curse"]["text"].as_str().unwrap().is_empty());
    }

    #[test]
    fn sheet_reveal_has_its_card_not_a_banner() {
        let f = quest_fixture();
        add_item(&f, HORN);
        add_item(&f, JINXED);
        crate::runtime::tests::stored_commit(&f);
        let sink = RecSink::default();
        let row = f.state.store.insert_item("jinxed_horn", Utc::now()).unwrap();
        ok(run(&f.state, &sink, &mut quiet(), use_cmd(row), Origin::Sheet, Utc::now()));
        assert_eq!(sink.curse_banners.load(std::sync::atomic::Ordering::SeqCst), 0, "the sheet's card says it");
        assert_eq!(f.state.store.events_of(&[rpg_core::event::EventKind::CurseRevealed], None).unwrap().len(), 1, "still recorded");
    }

    #[test]
    fn overlay_reveal_gets_a_banner() {
        let f = quest_fixture();
        add_item(&f, HORN);
        add_item(&f, JINXED);
        crate::runtime::tests::stored_commit(&f);
        let sink = RecSink::default();
        let row = f.state.store.insert_item("jinxed_horn", Utc::now()).unwrap();
        ok(run(&f.state, &sink, &mut quiet(), use_cmd(row), Origin::Overlay, Utc::now()));
        assert_eq!(sink.curse_banners.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    #[test]
    fn cursed_equip_reply_has_was_and_true_face() {
        let f = fixture(Rules::default(), None);
        add_item(&f, FOOT);
        add_item(&f, CURSED_FOOT);
        let row = f.state.store.insert_item("cursed_rabbits_foot", Utc::now()).unwrap();
        let v = ok(go(&f, &RecSink::default(), &mut quiet(), LootCmd::Equip(row)));
        assert_eq!(v["curse"]["was"]["name"], "Rabbit's Foot");
        assert_eq!(v["curse"]["face"]["name"], "Cursed Rabbit's Foot");
        assert!(!v["curse"]["face"]["curse"].as_array().unwrap().is_empty(), "{v}");
    }

    #[test]
    fn identify_item_reply_has_faces() {
        let f = quest_fixture();
        for t in [HORN, JINXED, IDENTIFY] {
            add_item(&f, t);
        }
        let horn = f.state.store.insert_item("jinxed_horn", Utc::now()).unwrap();
        let scroll = f.state.store.insert_item("scroll_of_identify", Utc::now()).unwrap();
        let v = ok(go(&f, &RecSink::default(), &mut quiet(), LootCmd::Use { row: scroll, target: Target::Item(horn) }));
        assert_eq!(v["identified"]["kind"], "item");
        assert_eq!(v["identified"]["was"]["name"], "Summoning Horn");
        assert_eq!(v["identified"]["face"]["name"], "Jinxed Horn");
        assert_eq!(v["identified"]["cursed"], true);
    }

    #[test]
    fn identify_rule_reply_has_hint() {
        let hidden = rpg_core::rules::parse_rule(
            "id = \"secret\"\nname = \"Secret\"\ntier = \"bronze\"\nxp = 5\nfallback = \"f\"\ntrigger = [\"pr_merged\"]\nhidden = true\nhint = \"Push it.\"\n",
        )
        .unwrap();
        let f = fixture(Rules { list: vec![hidden], ..Rules::default() }, None);
        add_item(&f, IDENTIFY);
        let scroll = f.state.store.insert_item("scroll_of_identify", Utc::now()).unwrap();
        let v = ok(go(&f, &RecSink::default(), &mut quiet(), LootCmd::Use { row: scroll, target: Target::Achievement }));
        assert_eq!(v["identified"]["kind"], "rule");
        assert_eq!(v["identified"]["id"], "secret");
        assert_eq!(v["identified"]["hint"], "Push it.");
    }
}
