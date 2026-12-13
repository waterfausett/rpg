# Loot Overlays and Docs Implementation Plan (plan 3 of 3)

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Finish loot: a pick banner for the Crossroads Horn, a reveal card on the sheet for curses and Identify, enforced "can't pass", drop and curse banners with a `loot` sound, Reroll/Hourglass/Shortcut/Ward in the overlays, and the docs.

**Architecture:** The runtime (inbox thread) stays the one place state changes. The presenter (pure) decides which banners exist; `overlay.rs` turns them into payloads; `ui/overlay/overlay.js` draws them. Overlay buttons call back into the runtime through Tauri events, the same way `quest-answer` does. The sheet gets richer loot command replies and draws them as a modal.

**Tech Stack:** Rust (rpg-core, rpg-app/Tauri, axum), vanilla JS/CSS (no inline script or style; all text via `textContent`).

**Spec:** `docs/superpowers/specs/2026-12-11-loot-design.md` (sections Curses, Overlays, Using items in the moment, Summoning). Earlier plans: `2026-12-11-loot-core.md` (see its "Follow-ups" section), `2026-12-11-loot-sheet.md`.

## Global Constraints

- A cursed item that isn't known yet is shown only as its disguise (`view::shown_as`) everywhere that leaves the process: sheet replies, overlay payloads, tool names. Its true id/name may appear only in `rpg.log`.
- Sheet and overlay pages: CSP `default-src 'self'`; no inline script/style, no `innerHTML`; text via `textContent`.
- Honor `prefers-reduced-motion` for every new animation.
- Do not disturb: no drop banners (the box still drops); quest offers and choices are dropped (not passed) as today.
- `cargo test --workspace` and `cargo clippy --workspace --all-targets -- -D warnings` pass after every task.
- Commit messages end with `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`. Version stays `0.19.0`.
- Voice: short, snarky, plain (like the existing banners and item flavor).

## Review Focus

1. A pick or tool click that arrives after its offer was answered, withdrawn or timed out must do nothing: no accept, no item used. (Task 1 `pick_after_answer_is_ignored`; Task 5 `reroll_tool_without_offer_is_refused_and_keeps_item`.)
2. A disguised cursed item must not leak its true name through the new paths: the reveal reply's `was`, tool names on the pill and offer banner. (Task 2 `cursed_use_reply_has_was_and_true_face`; Task 5 `tools_use_the_shown_face`.)
3. Passing on a choice, or letting it run out, counts exactly one pass and uses up one armed `no_pass`. (Task 1 `pass_on_choice_counts_one_pass`.)
4. Do not disturb while a choice banner is queued or showing drops it without a pass. (Task 1 `choice_dropped_under_dnd`.)
5. Pill tool buttons must follow the bag: after opening a box with an Hourglass in it, or using the last one, the pill updates without a quest change. (Task 5 `loot_command_refreshes_tools`.)

---

### Task 1: Pick one of several summoned quests

**Files:**
- Modify: `crates/rpg-app/src/runtime.rs` (QuestRuntime, Msg, Runtime, summon, take_pending, answer; tests)
- Modify: `crates/rpg-app/src/presenter.rs` (BannerKind, Banner, `choice`, DND/backlog handling; tests)
- Modify: `crates/rpg-app/src/overlay.rs` (`quest_choice`, payload, `quest-pick` listener; tests)
- Modify: `ui/overlay/banner.html`, `ui/overlay/overlay.js`, `ui/overlay/overlay.css`

**Interfaces:**
- Produces: `Runtime::pick_offer(&self, id: u64, quest_id: String)`; `Msg::Pick(u64, String)`; `Presenter::choice(&mut self, id: u64, offers: Vec<Offer>)`; `BannerKind::QuestChoice`; `Banner.choices: Vec<Offer>` (empty unless a choice); payload field `choices: Vec<ChoicePayload>` with `ChoicePayload { quest_id, name, tier_label, goal, minutes, reward, text }`; page event `quest-pick { offer_id, quest_id }`.

Behavior:
- `QuestRuntime` gains `choices: Vec<Offer>`. `summon` with 2+ offers sets `pending = (id, offers[0])` as today and `choices = offers`. `take_pending` clears `choices`. Every other `raise` clears it.
- `Msg::Pick(id, quest_id)`: if `id` is pending and `quest_id` is one of `choices`, accept that offer (same path as `answer(.., true)`: factor the accept half of `answer` into `fn accept(state, sink, quest, offer, now)`). Otherwise log and ignore; a wrong `quest_id` leaves the offer pending.
- `Msg::Answer(id, false)` on a choice is one pass, as for any offer. `Answer(id, true)` still accepts the first (kept for safety; the page never sends it for a choice).
- `Presenter::choice` queues at the front like `offer`: `kind = QuestChoice`, `title = "◆ CHOOSE YOUR QUEST ◆"`, `name = "The Crossroads"`, `text = "Three roads, one horn. Pick fast."` (use the actual count: `"{n} roads, one horn. Pick fast."`), `text_ready = true`, `tier = Some(highest tier among offers)`, `sound_key = Silent`, `offer = Some((id, offers[0].clone()))`, `choices = offers`. Every place that treats `QuestOffer` specially (`set_dnd` retain, `confirm_show`, `collapse_backlog`, `offer_id`) treats `QuestChoice` the same.
- `OverlaySink::quest_choice` calls `presenter.choice` (DND: drop at once, as `quest_offer` does). Remove the "until plan 3" fallbacks in the trait default doc and overlay.
- Payload `kind = "quest_choice"`; `quest` is filled from the first offer (offer id, fuse seconds, passes left); `choices` lists every offer, `goal` = step labels joined by `" → "`, `text` = the offer's `fallback`.
- `quest-pick` listener: same freshness guard as `quest-answer` (current banner, this offer, shown, not answered), marks answered, calls `rt.pick_offer`.
- Page: for `quest_choice`, hide Accept and the single goal line, render `#choices` (a `<ul>`): one row per choice in its tier color with name, goal, `"{minutes} min · {reward} exp"`, its text, and a "Take it" button. Clicking one emits `quest-pick`, then plays the accept exit. Pass and the fuse work as for an offer. If three rows don't fit the banner window, raise `BANNER_SIZE` height (keep `banner_window_leaves_room_for_the_glow` passing).

- [ ] **Step 1: Write failing tests**

In `runtime.rs` tests (reuse `quest_fixture`, `add_quest`, `add_item(CROSSROADS)`, `stored_commit`, `RecSink`):
```rust
#[test] fn pick_accepts_the_chosen_quest() {
    // use a crossroads horn; take the (id, ids) from sink.choices; pick ids[2]
    handle(&f.state, &sink, &mut q, Msg::Pick(id, ids[2].clone()), Utc::now());
    assert_eq!(f.state.store.active_quest().unwrap().unwrap().quest_id, ids[2]);
    assert!(q.pending.is_none() && q.choices.is_empty());
}
#[test] fn pick_of_unknown_quest_is_ignored() {
    handle(.., Msg::Pick(id, "nope".into()), ..);
    assert!(f.state.store.active_quest().unwrap().is_none());
    assert_eq!(q.pending.as_ref().map(|p| p.0), Some(id));
}
#[test] fn pick_after_answer_is_ignored() {
    handle(.., Msg::Answer(id, false), ..);
    handle(.., Msg::Pick(id, ids[1].clone()), ..);
    assert!(f.state.store.active_quest().unwrap().is_none());
}
#[test] fn pass_on_choice_counts_one_pass() {
    // arm one no_pass first (insert an armed curse row the way quests/state.rs tests do, or use a known hex item)
    let before = passes(&f);
    handle(.., Msg::Answer(id, false), ..);
    assert_eq!(passes(&f), before + 1);
    assert!(loot::effects::armed(&f.state.store, "no_pass", true).unwrap().is_none());
}
```
Update `summon_choice_uses_quest_choice`: drop the "until plan 3" comment; keep the assertion that answering `true` accepts `ids[0]`.

In `presenter.rs` tests:
```rust
#[test] fn choice_jumps_queue_with_every_offer() {
    // queue an achievement banner, then p.choice(7, vec![o1, o2, o3])
    let b = p.next_banner().unwrap();
    assert_eq!(b.kind, BannerKind::QuestChoice);
    assert_eq!(b.choices.len(), 3);
    assert_eq!(b.offer.as_ref().unwrap().0, 7);
    assert_eq!(b.name, "The Crossroads");
}
#[test] fn choice_dropped_under_dnd() {
    p.choice(7, offers);
    assert_eq!(p.set_dnd(true), vec![7]);
    assert!(p.next_banner().is_none());
}
```
In `overlay.rs` tests: `choice_payload_lists_every_offer` builds a `Banner` via `Presenter::choice` and checks `payload(..)` has `kind == "quest_choice"`, `choices.len() == 3`, each `quest_id`, and `quest.offer_id == 7`.

- [ ] **Step 2:** `cargo test -p rpg-app pick_ choice_` → FAIL (missing `Msg::Pick`, `choice`, `choices`).
- [ ] **Step 3:** Implement as described above (Rust, then page).
- [ ] **Step 4:** `cargo test -p rpg-app` → PASS; `cargo clippy --workspace --all-targets -- -D warnings` clean; `node --check ui/overlay/overlay.js`.
- [ ] **Step 5:** Add to `docs/manual-checklist.md` under Inventory: "Crossroads Horn: a banner lists 3 quests; Take it starts that one; Pass counts one pass." Commit: `Overlay: pick one of several summoned quests`.

---

### Task 2: Reveal card on the sheet (curses and Identify)

**Files:**
- Modify: `crates/rpg-app/src/loot_cmd.rs` (`exec` Use/Equip replies, `curse_json`; tests)
- Modify: `ui/site/site.js` (replace `result`/`curseResult` with `revealCard`; factor the body of `inspect`), `ui/site/index.html` (remove `#invresult`), `ui/site/site.css`
- Modify: `docs/manual-checklist.md`

**Interfaces:**
- Consumes: `view::face_of(store, rules, item_id, category) -> Result<ItemFace>` (`ItemFace` has `name, tier, category, flavor, unknown, does: Vec<String>, curse: Vec<String>`).
- Produces (reply JSON):
  - `curse` (Use and Equip): `null` or `{ "was": ItemFace, "face": ItemFace, "text": String }` (`was` = the face before the action, `face` = after, `text` = `curse_fallback` or `""`).
  - `identified` (Use): `null`, `{ "kind": "item", "was": ItemFace, "face": ItemFace, "cursed": bool }`, or `{ "kind": "rule", "id": String, "name": String, "hint": String|null }`.

Behavior:
- In `exec`, read the used row's `item_id` (and an Identify target row's `item_id`) with `store.item_row` and take `face_of` **before** running the action; take `face_of` again after. Category comes from the def (or `Consumable` for a missing def, as now). An unknown relic never shows a raw id.
- Sheet: `revealCard(kind, data)` opens the modal (no `#mtitle`; the card has its own head):
  - Curse: crimson head "Cursed!"; the `was` face struck through, an arrow, then the true face; the `text` line in italics; then the true face's "does" and "Curse" lists (same markup as Inspect: factor `itemBody(face)` out of `inspect` and use it in both). Close button.
  - Identify item, cursed: head "Identified", same before → after layout as a curse (crimson Curse list). Not cursed: head "Identified", the face once, and "It's exactly what it looks like." then its `itemBody`.
  - Identify rule: head "Identified", the achievement name, its hint (or "No hint. You'll know it when you see it."), a "Show on Achievements" button that closes the modal and switches to the Achievements tab, and Close.
  - A flip-in animation from `was` to `face` (skip under reduced motion).
- Remove `#invresult`, `result`, `curseResult` and their CSS.

- [ ] **Step 1: Write failing tests** in `loot_cmd.rs` (use the shipped `jinxed_horn`, `summoning_horn`, `scroll_of_identify` assets):
```rust
#[test] fn cursed_use_reply_has_was_and_true_face() {
    // bag an unknown jinxed_horn (with stored_commit so the summon can fire or not; either is fine)
    let v = ok(go(.., use_cmd(row)));
    assert_eq!(v["curse"]["was"]["name"], "Summoning Horn");
    assert_eq!(v["curse"]["face"]["name"], "Jinxed Horn");
    assert!(!v["curse"]["face"]["curse"].as_array().unwrap().is_empty());
    assert!(v["curse"]["text"].as_str().unwrap().len() > 0);
}
#[test] fn identify_item_reply_has_faces() {
    // identify an unknown jinxed_horn row with a scroll
    assert_eq!(v["identified"]["kind"], "item");
    assert_eq!(v["identified"]["was"]["name"], "Summoning Horn");
    assert_eq!(v["identified"]["face"]["name"], "Jinxed Horn");
    assert_eq!(v["identified"]["cursed"], true);
}
#[test] fn identify_rule_reply_has_hint() {
    // a hidden rule with hint = "Push it."; Target::Achievement
    assert_eq!(v["identified"]["kind"], "rule");
    assert_eq!(v["identified"]["hint"], "Push it.");
}
#[test] fn cursed_equip_reply_has_was_and_true_face() { /* unknown cursed_rabbits_foot: was "Rabbit's Foot" (check its name), face its true name */ }
```
Update any existing test that reads `curse["name"]` (e.g. `runtime.rs` `forced_summon_fires_once_when_possible` reads `v["curse"]["name"]`) to `["face"]["name"]`.
- [ ] **Step 2:** `cargo test -p rpg-app reply_has` → FAIL.
- [ ] **Step 3:** Implement the replies, then the sheet card.
- [ ] **Step 4:** `cargo test -p rpg-app` PASS, clippy clean, `node --check ui/site/site.js`.
- [ ] **Step 5:** Checklist lines: "Use an unknown cursed item: the card shows the disguise struck through, then the true item and its curse." / "Identify an item and an achievement: a card, not a line of text; Show on Achievements switches tabs." Commit: `Sheet: reveal card for curses and Identify`.

---

### Task 3: Can't pass, drop chance on offers, and a Jinxed Horn with teeth

**Files:**
- Modify: `crates/rpg-app/src/overlay.rs` (`QuestOfferPayload`; tests)
- Modify: `ui/overlay/overlay.js`, `ui/overlay/overlay.css`
- Modify: `crates/rpg-core/assets/items/jinxed_horn.toml`
- Modify: `crates/rpg-app/src/runtime.rs` tests

**Interfaces:**
- Produces: `QuestOfferPayload.can_pass: bool`, `QuestOfferPayload.drop_chance: f64` (from `Offer`).

Behavior:
- Page: when `can_pass` is false, Pass is hidden (offer and choice banners) and the stakes line reads `"No passing this one. Running out still counts."`. The fuse still answers `false` when it runs out (spec: letting it run out counts as a pass).
- When `drop_chance > 0`, the stakes line gains `" · may drop loot (N%)"` with `N = round(drop_chance * 100)`. Each choice row shows the same suffix after its reward.
- `jinxed_horn.toml`: `curse = [ { type = "forced_summon" }, { type = "no_pass", offers = 1 } ]`, `curse_fallback = "Double the reward, and the quest it calls can't be turned down. You blew the horn, champ."` Flavor unchanged.

- [ ] **Step 1: Failing tests**
  - `overlay.rs`: extend `offer_payload_carries_the_quest_fields` to assert `can_pass` and `drop_chance` round-trip (set `can_pass: false, drop_chance: 0.6` on the test offer).
  - `runtime.rs`: `jinxed_horn_offer_cannot_be_passed`: known `jinxed_horn` in the bag, `stored_commit`, use it; `sink.offers()` has one offer and its `can_pass` is false (record `can_pass` in `RecSink::quest_offer`, or read `q.pending`).
  - `rpg-core` `describe.rs` `every_shipped_item_has_a_line_per_effect_and_curse` covers the new curse line automatically; run it.
- [ ] **Step 2:** run → FAIL.
- [ ] **Step 3:** implement.
- [ ] **Step 4:** `cargo test --workspace` PASS, clippy clean, `node --check`.
- [ ] **Step 5:** Checklist: "With a no_pass curse armed the offer has no Pass button." Commit: `Overlay: enforce can't-pass, show drop chance; Jinxed Horn can't be passed`.

Note in the commit body: dev installs keep their seeded `rules/items/jinxed_horn.toml`; delete it to get the new one.

---

### Task 4: Drop and curse banners, and the `loot` sound slot

**Files:**
- Modify: `crates/rpg-core/src/config.rs` (`SoundConfig.loot: Option<String>`, default `None`), `crates/rpg-core/src/config_edit.rs` (`"sound.loot"` is a `Kind::FileName` like `sound.level_up`)
- Modify: `crates/rpg-app/src/presenter.rs`, `crates/rpg-app/src/sound.rs`, `crates/rpg-app/src/sound_slots.rs`, `crates/rpg-app/src/settings.rs` (label), `crates/rpg-app/src/overlay.rs`
- Modify: `ui/overlay/overlay.css` (curse look; drop uses tier colors)

**Interfaces:**
- Produces: `SoundKey::Loot`; `Slot::Loot` (`id "loot"`, `config_key "sound.loot"`, folder `<sounds>/loot`, label `"Loot drop"`), `Slot::all()` = Achievement, LevelUp, Loot, then the 6 tiers (9 slots); `BannerKind::{Drop, Curse}`; `Presenter::push(&mut self, batch: &[(Event, Outcome)], away: bool, items: &[ItemDef])`.

Behavior:
- `resolve_sound(SoundKey::Loot)`: `pin(cfg.loot, [LOOT, ROOT])` then `random([LOOT, ROOT])`, `LOOT = "loot"` (same shape as LevelUp). `Slot::Loot` pin/pool dirs: its folder then root.
- `Presenter::push` scans every outcome's `loot_events`, after the existing achievement and level-up banners:
  - `EventKind::LootDropped` (field `box_tier`): if any and not DND, **one** banner: `kind Drop`, `title "✦ LOOT ✦"`, `name` = `"A {Tier} Box drops!"` for one (tier label, e.g. "Gold") or `"{n} boxes drop!"`, `text "It's in your inventory. Open it on the character sheet."`, `tier` = highest, `sound_key Loot`, `text_ready true`. Under DND nothing is queued.
  - `EventKind::CurseRevealed` (field `item_id`): one banner each: `kind Curse`, `title "✦ CURSED ✦"`, `name` = the def's `name` from `items` (`"Unknown relic"` if missing), `text` = `curse_fallback` or `""`, `tier None`, `sound_key Silent`, `text_ready true`. Queued like an achievement (waits out DND). LLM `curse_flavor` is not used (ruling: fallback only; noted in docs).
- `set_dnd(true)` also removes queued `Drop` banners. `collapse_backlog` keeps `Drop` and `Curse` banners, in order, after notices.
- `OverlaySink::present` reads `state.rules` items (clone the Vec, before taking the flow lock) and passes them in. Payload kinds `"drop"` and `"curse"`. CSS: `[data-kind="curse"]` crimson frame; drop uses the tier colors like achievements.
- `test_achievement` and other `push` callers pass `&[]` where no items are needed.

- [ ] **Step 1: Failing tests**
  - presenter: `drops_fold_into_one_banner_after_achievements` (batch: one unlock + two `loot_dropped` events gold/silver → banners `[Achievement, Drop]`, drop `name == "2 boxes drop!"`, `tier == Some(Gold)`); `one_drop_names_its_box` (`"A Silver Box drops!"`); `no_drop_banner_under_dnd` (`set_dnd(true)`, push a drop → `drain` empty; then `set_dnd(false)` → still empty); `curse_banner_names_true_item` (a `curse_revealed` for `jinxed_horn` with its def → name `"Jinxed Horn"`, text = its `curse_fallback`).
  - sound: `loot_uses_pin_then_pool` (pin in `loot/` wins; else a random file from `loot/` or root; `Silent` still `None`).
  - sound_slots: `loot_slot_round_trips` (`Slot::parse("loot") == Some(Slot::Loot)`, `config_key == "sound.loot"`); settings test expects 9 slots.
  - config_edit: setting `sound.loot` to a file name works like `sound.level_up` (copy its existing test).
- [ ] **Step 2:** run → FAIL.
- [ ] **Step 3:** implement.
- [ ] **Step 4:** `cargo test --workspace` PASS; clippy clean.
- [ ] **Step 5:** Checklist: "A box drop shows a banner in its tier colors with the loot sound; none under DND." / "Using an unknown cursed item shows a crimson CURSED banner." / "Settings lists a Loot drop sound." Commit: `Overlay: drop and curse banners; loot sound slot`.

---

### Task 5: Reroll on the offer banner; Hourglass, Shortcut and Ward on the pill

**Files:**
- Modify: `crates/rpg-core/src/loot/view.rs` (`Tool`, `tools`; tests)
- Modify: `crates/rpg-app/src/runtime.rs` (`Msg::UseTool`, `Runtime::use_tool`, `OutcomeSink::inventory_changed`; tests), `crates/rpg-app/src/loot_cmd.rs` (call `inventory_changed` after a successful command)
- Modify: `crates/rpg-app/src/overlay.rs` (offer payload `reroll`, `QuestPayload.tools`, `quest-tool` listener; tests)
- Modify: `ui/overlay/banner.html`, `ui/overlay/overlay.js`, `ui/overlay/overlay.css`

**Interfaces:**
- Produces:
  - `pub struct Tool { pub effect: &'static str, pub name: String, pub count: u32 }` (Serialize) and `pub fn tools(store: &Store, rules: &Rules) -> Result<Vec<Tool>>` in `loot/view.rs`. Read-only (no `effects::running`).
  - `pub const TOOL_EFFECTS: [&str; 4] = ["reroll", "quest_time", "shortcut", "chain_ward"];`
  - `Runtime::use_tool(&self, effect: &'static str) -> LootReply` (blocks up to the loot timeout, like `Runtime::loot`); `Msg::UseTool(&'static str, oneshot::Sender<LootReply>)`.
  - `OutcomeSink::inventory_changed(&self) {}` (default no-op).
  - `QuestOfferPayload.reroll: Option<String>` (the shown name of the Reroll item held, else `None`); `QuestPayload.tools: Vec<ToolPayload { effect, name, count }>` (only `quest_time`, `shortcut`, `chain_ward`).
  - Page event `quest-tool { effect }`.

Behavior:
- `tools`: for each effect in `TOOL_EFFECTS` order, the bag consumables whose **shown** def (`shown_as`) has an effect of that type (`quest_time` only with positive minutes). `count` = how many such rows; `name` = the shown name of the oldest (lowest row id). Omit effects with none.
- `Msg::UseTool(effect, reply)`: on the inbox thread pick the oldest bag row whose shown def has that effect and run `loot_cmd::run(.., LootCmd::Use { row, target: Target::None }, now)`. No such row → `Refused("You don't have one.")`. Skip if the reply is closed (as `Msg::Loot`).
- After any successful loot command (sheet or tool), `loot_cmd::run` calls `sink.inventory_changed()`.
- `OverlaySink::inventory_changed`: recompute `tools` and, if `f.quest` is live, store them on it and emit it to the pill. `quest_update` fills `tools` too. Store reads happen before taking the flow lock.
- Offer banner: `show_banner` fills `reroll` (read `tools` off the UI thread; it already runs on its own thread). Choice banners get `None`.
- `quest-tool` listener: map the string to the matching `&'static str` in `TOOL_EFFECTS` (ignore anything else), then on a new thread call `rt.use_tool(effect)`; on `Refused(t)` or `Failed(t)` show `notice(false, "Couldn't use it", &t)`. Success needs nothing more: the runtime already sends the pill update, the new offer (Reroll) or the curse banner.
- Page, offer banner: a "Reroll" button between Accept and Pass when `quest.reroll` is set (`title` = the item name); a click disables it and emits `quest-tool { effect: "reroll" }`.
- Page, pill card: inside the open card, a row of buttons, one per tool, labeled `"{name} ×{count}"` (`×` only when count > 1); `click` calls `stopPropagation` (the card toggles on click), disables the button and emits `quest-tool`. Shown only while the quest is `active`. The card measures itself (`targetSize`), so the row must be inside `.more`.

- [ ] **Step 1: Failing tests**
  - core `view.rs`: `tools_use_the_shown_face` (bag an unknown `sand_in_the_glass`, which looks like an Hourglass; `tools` lists `quest_time` with the **disguise's** name and never the true name); `tools_count_and_order` (2 hourglasses + 1 reroll → `[reroll ×1, quest_time ×2]`).
  - runtime: `use_tool_uses_the_oldest_matching_row` (two wards; after `UseTool("chain_ward")` the lower row id is gone); `reroll_tool_without_offer_is_refused_and_keeps_item` (reply is `Refused`, the row is still in the bag); `use_tool_without_item_is_refused` (`Refused("You don't have one.")`).
  - loot_cmd: `loot_command_refreshes_tools` (RecSink counts `inventory_changed`; after a successful `OpenBox` it is 1; after a refused Use it is 0).
  - overlay: `quest_payload_carries_tools`; `offer_payload_carries_reroll`.
- [ ] **Step 2:** run → FAIL.
- [ ] **Step 3:** implement.
- [ ] **Step 4:** `cargo test --workspace` PASS; clippy clean; `node --check ui/overlay/overlay.js`.
- [ ] **Step 5:** Checklist: "Holding a Reroll: the offer banner has Reroll; it swaps the quest." / "Holding an Hourglass/Shortcut/Ward: the open pill card has a button for each; they work and the counts update." Commit: `Overlay: Reroll on offers; Hourglass, Shortcut and Ward on the pill`.

---

### Task 6: Docs

**Files:**
- Create: `docs/loot.md`
- Modify: `docs/rules.md` (event kinds table), `README.md` (feature list, Sounds, Where things live, Quests paragraph mention of drops), `docs/quests.md` (no_pass, summon, Reroll/Hourglass/Shortcut/Ward one-liners), `docs/manual-checklist.md` (tidy)

Content:
- `docs/loot.md`, in the style of `docs/quests.md`: how drops happen (sources, chances table and `[loot]` config, no drops from backfill/away), boxes and opening, the three categories, charm slots, every effect type (table from the spec, with the real bounds from `loot/def.rs`), curses (disguise, reveal by use/identify/equip, known for good, sticky charms), using items in the moment (sheet and overlays), the item file format with a plain and a cursed example (use shipped files), seeding (`rules/items/`, `seeded-items.txt`), events, the `loot` sound slot, and that `curse_flavor` LLM text isn't used yet.
- `docs/rules.md`: add `loot_dropped`, `box_opened`, `item_used`, `item_identified`, `curse_revealed`, `charm_combined` with their fields (spec "Events" table); they earn no base exp; quests can't use them.
- `README.md`: a **Loot** bullet under "What you get"; `sounds/loot/` in Sounds; `rules/items/` in Where things live; a short Loot section linking `docs/loot.md`; mention the Inventory tab in the character sheet bullet.

- [ ] **Step 1:** Write the docs. Check every number, field and file name against the code (`grep` the bounds in `loot/def.rs`, the defaults in `config.rs`).
- [ ] **Step 2:** `cargo test --workspace` still passes (docs only).
- [ ] **Step 3:** Commit: `Docs: loot guide, loot events, README`.

---

## Out of scope (recorded)

- The core plan's "deferred polish" items (effects on late GitHub events, `first_of_day` twice for out-of-order events, overlapping `xp_boost` keys, the in-`equip` reconcile).
- LLM `curse_flavor` on the curse banner.
- Showing cursed items as cursed before they're revealed (kept disguised, per the spec).
- Reworking the open-box reveal (the user is happy with it after the Inspect change).
