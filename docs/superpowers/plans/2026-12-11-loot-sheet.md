# Loot, plan 2 of 3: character sheet Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Loot is visible and playable from the character sheet: an Inventory tab where you open boxes, use and identify items, equip charms, combine duplicates and wear titles. All of it goes through protected POST endpoints and the runtime.

**Architecture:** Every loot read and write happens on the runtime's inbox thread, the only thread that touches the store's loot state. The sheet sends a `LootCmd` with a reply channel and awaits it. A read model (`loot::view::inventory`) builds everything the tab shows, already disguised, so the browser never learns a cursed item's true id. Writes need a same-origin `Origin` header and a per-launch token injected into the served page. After each action the runtime presents unlocks, rolls drop sources, updates the quest pill and raises summoned offers, the same way it does for events.

**Tech Stack:** Rust (axum 0.8, tokio `sync::oneshot`), vanilla JS/CSS in `ui/site/`, the existing `rpg_core::loot` API from plan 1.

**Spec:** `docs/superpowers/specs/2026-12-11-loot-design.md` (sections "Boxes and opening", "Items", "Character sheet", "Writing from the sheet"). Plan 1's "Follow-ups for plans 2 and 3" section at the end of `docs/superpowers/plans/2026-12-11-loot-core.md` lists the contracts this plan fulfils.

**Later (plan 3):** drop and curse banners, the Reroll button on the offer banner, Hourglass/Shortcut/Ward on the pill card, the multi-offer pick UI for `summon_choice`, enforcing `can_pass` in the overlay, the `loot` sound slot, `docs/loot.md`, `docs/rules.md` and the README.

## Global Constraints

- The browser never receives a cursed item's true id or name until it is known. Every name, tier and flavor the sheet shows comes from `loot::actions::shown_as`. That includes the inventory, the open-box reveal and the event log.
- POST endpoints require both:
  - an `Origin` header equal to `http://127.0.0.1:{port}` or `http://localhost:{port}`;
  - an `X-Rpg-Token` header equal to the token minted at launch.
- Anything else gets 403. `OPTIONS` gets 403. GET endpoints stay as they are.
- All loot store access, reads included, goes through the runtime (`Runtime::loot`). Site handlers never call `rpg_core::loot` functions on the web thread. Exceptions: `worn_title` and `shown_as`, which are pure reads, in `/api/character` and `event_json`.
- Refusal reasons are shown verbatim, and they are the `pub` constants in `loot/actions.rs`.
- `[loot] enabled = false` hides drop chances on the quest board but keeps the Inventory tab fully usable.
- Everything rendered in the page goes through `textContent` (existing rule, `ui/site/site.js:1`).
- No version bump: the PR is already at 0.19.0.

## Review Focus

1. **A cursed item shows its disguise everywhere until known:** the inventory stack, the open-box reveal, the event log line for `box_opened`, and stacks that look identical but don't merge. Tests in Tasks 2 and 5.
2. **A POST from another page:** a wrong or missing `Origin`, a missing or wrong token, or a preflight `OPTIONS`. Expect 403 and no state change. Test in Task 4.
3. **The runtime is busy or stopped:** a loot request gets 503 with a message within 5 s, never a hang. Test in Task 3.
4. **Two clicks on one Use (a double submit):** the second answers with the refusal reason ("Not in your bag."), never a 500. Test in Task 3.
5. **An item whose file was deleted:** it shows as "Unknown relic" with no Use or Equip, and the tab still renders. Test in Task 2.

---

### Task 1: Loot events in `Outcome`, public reasons

**Files:**
- Modify: `crates/rpg-core/src/engine.rs` (`Outcome`), `crates/rpg-core/src/loot/record.rs`, `crates/rpg-core/src/loot/actions.rs` (reason constants become `pub`)
- Test: `loot/record.rs` tests

**Interfaces:**
- Produces: `Outcome.loot_events: Vec<Event>`. `record()` pushes each event it records, in order. The reason constants in `actions.rs` (`NOT_IN_BAG`, `UNKNOWN_RELIC`, `NO_ACTIVE_QUEST`, and the rest, including the ones added in plan 1's fix wave) become `pub` and are re-exported from `loot`.

- [ ] **Step 1: Failing test**: `record_appends_loot_events` (two `record` calls give `out.loot_events` of length 2 in call order, with matching ids). `use_item_outcome_lists_its_events` (using a cursed starter fills `loot_events` with `item_used` then `curse_revealed`, in recording order).
- [ ] **Step 2: Run**: `cargo test -p rpg-core -- record_appends use_item_outcome_lists`. Expected: FAIL (compile).
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** `cargo test --workspace`. Expected: PASS.
- [ ] **Step 5: Commit**: `"Loot: outcomes carry their loot events; public refusal reasons"`

---

### Task 2: Inventory read model

**Files:**
- Create: `crates/rpg-core/src/loot/view.rs`
- Test: same file

**Interfaces:**
- Consumes: plan 1 `loot::{actions::{shown_as, can_use, worn_title, UseCtx, Target}, db::*, effects::effects_with}`, `cfg.loot.slots_for_level`, `xp::level_for`.
- Produces (all `Serialize`, snake_case JSON):
  ```rust
  pub struct ItemFace { pub name: String, pub tier: Tier, pub category: Category, pub flavor: String, pub unknown: bool }
  pub enum TargetKind { None, Identify, Box }   // serialized "none" | "identify" | "box"
  pub struct StackView { pub key: i64 /* lowest row id */, pub rows: Vec<i64>, pub count: u32, pub face: ItemFace,
      pub target: TargetKind, pub blocked: Option<String>,
      pub can_combine: bool }
  pub struct EquippedView { pub row: i64, pub slot: u32, pub face: ItemFace, pub stuck: bool }
  pub struct CharmsView { pub slots: u32, pub max_slots: u32, pub locked_levels: Vec<u32>, pub equipped: Vec<EquippedView>, pub bag: Vec<StackView> }
  pub struct BoxView { pub id: i64, pub tier: Tier, pub source: String, pub dropped_at: DateTime<Utc> }
  pub struct EffectView { pub name: String, pub curse: bool, pub summary: String, pub queued: bool }
  pub struct InventoryView { pub boxes: Vec<BoxView>, pub consumables: Vec<StackView>, pub charms: CharmsView,
      pub titles: Vec<StackView>, pub worn_title: Option<i64>, pub active: Vec<EffectView>, pub level: u32 }
  pub fn inventory(store: &Store, rules: &Rules, cfg: &Config, ctx: &UseCtx, now: DateTime<Utc>, tz: FixedOffset) -> Result<InventoryView>
  pub fn effect_summary(e: &Effect, left: Option<u32>, ends_at: Option<DateTime<Utc>>, now: DateTime<Utc>, skills: &[Skill]) -> String
  ```
  - **`blocked`:**
    - For `TargetKind::None`, it is the `can_use` reason with `Target::None`.
    - For `Identify`, it is `None` if `can_use` passes for `Target::Achievement` or for any other bag row. Otherwise it is the `Target::Achievement` reason.
    - For `Box`, it is `None` if any unopened box passes. Otherwise it is the reason for the oldest box, or `"Pick an unopened box."` when there are none.
  - **Stacks:** grouped by **true** item id. Only `face` leaves this module, so a disguised stack and a real stack of the same disguise are separate, with identical faces.
  - **Unknown relics:** a row whose def is missing has face `{ name: "Unknown relic", tier: bronze, flavor: "", unknown: true }`, `blocked: Some(UNKNOWN_RELIC)`, and `can_combine: false`.
  - **Order:**
    - Stacks by tier rank, highest first, then name.
    - Boxes oldest first.
    - `active`: running effects (`Active`) first, then `Queued`, both in `created_at` order. It reads `effects_with` only and never `running`.
    - An `Active` effect whose `ends_at` is at or before `now` is left out.
  - **Charm fields:**
    - `can_combine`: the def has `upgrades_to` and at least 3 clean or known-clean `Bag` copies.
    - `stuck`: a curse effect for that row that isn't `Done`.
    - `locked_levels`: the `slot_levels` entries above the current level, at most `5 − slots` of them.
  - **`effect_summary` formats** (exact copy). `{n}` is `left`, `{m}` is minutes left rounded up, and `mult` / `add` print with no trailing zeros:

    | Effect | Text |
    | --- | --- |
    | `xp_boost` (no kinds) | `×{mult} exp` |
    | `xp_boost` (kinds) | `×{mult} exp on {kinds joined ", "}` (each kind's `as_str` with `_` → space) |
    | `skill_boost` | `×{mult} {skill name} exp` (the skill's name from `rules.skills`, else its id) |
    | `quest_chance` | `+{add×100}% quest chance` or `−{|add|×100}% quest chance` |
    | `chain_ward` | `Ward armed` |
    | `quest_reward` | `Next quest pays ×{mult}` |
    | `bonus_roll` | `Next box: +1 item` |
    | `no_pass` | `Can't pass the next offer` (n = 1) or `Can't pass the next {n} offers` |
    | `quest_time` (curse) | `Next quest: {|minutes|} min shorter` |
    | `forced_summon` | `A quest is coming whether you like it or not` |

    Lasting effects get a suffix: ` · {n} left` for `events`, ` · {m} min left` for `minutes`. Queued effects get ` (queued)` instead of the suffix.

- [ ] **Step 1: Failing tests**:
  - `disguised_and_real_stacks_stay_apart` (one Hex and one real Tonic of Focus give two consumable stacks, both named "Tonic of Focus", and the JSON contains no "Hex": Review Focus 1).
  - `known_curse_shows_true_name`.
  - `unknown_relic_face_and_blocked` (Review Focus 5).
  - `blocked_reasons` (an Hourglass with no active quest gives `Some("No active quest.")`, and a tonic gives `None`).
  - `identify_and_transmute_targets` (an Identify scroll gives `target = Identify`, a Transmuter gives `Box`, and both are blocked when no target could work: no hidden rules and no other bag items, or no unopened boxes).
  - `charm_slots_and_locks` (level 6 with the default `slot_levels` gives 2 slots and `locked_levels == [10, 20, 35]`).
  - `stuck_and_combine_flags`.
  - `active_effects_order_and_summary` (a running commit tonic with 3 left reads `×1.5 exp on commit · 3 left`, and a queued second one reads `×1.5 exp on commit (queued)`).
  - `effect_summary_table` (one assertion per table row).
  - `inventory_view_does_not_write` (the `effects` table is the same before and after a call that includes an expired effect).
- [ ] **Step 2: Run** `cargo test -p rpg-core loot::view`. Expected: FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** `cargo test -p rpg-core loot::view`. Expected: PASS.
- [ ] **Step 5: Commit**: `"Loot: inventory read model"`

---

### Task 3: Runtime loot commands and side effects

**Files:**
- Create: `crates/rpg-app/src/loot_cmd.rs` (`LootCmd`, `LootReply`, the handler run on the inbox thread)
- Modify: `crates/rpg-app/src/runtime.rs` (`Msg::Loot`, `Runtime::loot`, shared pending-offer state, the forced-summon check, `OutcomeSink::quest_choice` with a default body), `crates/rpg-app/src/main.rs` (module), `crates/rpg-app/src/overlay.rs` (`quest_choice` shows the first offer until plan 3)
- Test: `loot_cmd.rs` tests and `runtime.rs` tests (existing `fixture` / `RecSink`)

**Interfaces:**
- Consumes: Tasks 1–2, plan 1's actions, `quests::state::summon_offers(store, quests, items, cfg, now, tz, n, exclude, roll)`, `loot::drops::roll_drops`, `loot::effects::{armed, consume_armed}`.
- Produces:
  ```rust
  pub enum LootCmd { Inventory, OpenBox(i64), OpenAll, Use { row: i64, target: Target }, Equip(i64), Unequip(i64), Combine(i64 /*any row of the stack*/), WearTitle(Option<i64>) }
  pub enum LootReply { Ok(serde_json::Value), Refused(String), Failed(String) }
  impl Runtime { pub async fn loot(&self, cmd: LootCmd) -> LootReply }   // 5 s timeout → Failed("The app is busy. Try again.")
  pub trait OutcomeSink { /* existing */ fn quest_choice(&self, id: u64, offers: Vec<Offer>) { /* default: self.quest_offer(id, offers[0]) */ } }
  ```
  - **Reply JSON:**
    - `Inventory`: the `InventoryView`.
    - `OpenBox` / `OpenAll`: `{ "opened": [{ "box_id", "tier", "items": [ItemFace…] }] }`. Faces come from `shown_as` at reply time.
    - `Use`: `{ "used": ItemFace, "curse": null | { "name": true name, "text": curse_fallback }, "identified": null | { "kind": "rule", "name" } | { "kind": "item", "name", "cursed" } }`.
    - `Equip`: `{ "curse": null | { "name", "text" } }`.
    - The rest: `{}`.
  - **Mapping:** an error whose message equals one of the `pub` reason constants is `Refused(msg)`. Any other error is `Failed(msg)`, and it's logged.
  - **`UseCtx`:**
    - `offer_showing` / `offer_quest` come from the runtime's pending offer.
    - `quests_on` is `cfg.quests.enabled` with the session toggle applied, as `maybe_offer` does.
    - `dnd` comes from a new `OutcomeSink::dnd(&self) -> bool` (default `false`). `OverlaySink` returns its `toggles.dnd`.
  - **After each successful command, on the inbox thread:**
    1. If `outcome.loot_events` or `outcome.unlocks` is non-empty, `sink.present(vec![(last loot event, outcome)], false)`.
    2. Roll `outcome.drop_sources` with `roll_drops` and present the result. This covers a Shortcut completing a quest.
    3. If `UseResult.quest` is `Some`, `sink.quest_update(view)`.
    4. Handle sides:
       - **`Summon { n }`:** `summon_offers(.., n, None)`. With 1 offer, raise it as `maybe_offer` does. With more, `sink.quest_choice(id, offers)`, and remember them so `Runtime::answer_offer(id, ..)` accepts the first until plan 3 adds a pick.
       - **`Reroll`:** replace the pending offer: withdraw it (`sink.quest_offer_withdrawn(old)`, not a pass), then raise `summon_offers(.., 1, Some(old quest))` under a new id.
       - **`ForcedSummon`:** handled by the check below.
  - **Forced summon check:** `try_forced_summon` runs after every `run_once`, after every loot command and at startup. When `armed(store, "forced_summon", true)` is set, no offer is pending, no quest is active and the sink allows offers, it calls `summon_offers(.., 1, None)`. If that gives an offer, it raises it and calls `consume_armed(store, "forced_summon", true)` in the same `store_call`.

- [ ] **Step 1: Failing tests** (with `RecSink`):
  - `inventory_cmd_replies_view`.
  - `use_refusal_maps_to_refused` (Hourglass with no quest gives `Refused("No active quest.")`).
  - `double_use_second_is_refused` (Review Focus 4).
  - `open_box_presents_unlocks` (a rule on `box_opened` unlocks, and `present` receives it).
  - `shortcut_completion_rolls_drop` (with a forced roll, a box appears).
  - `summon_raises_offer` and `summon_choice_uses_quest_choice`.
  - `reroll_replaces_pending_without_pass` (the pass count is unchanged, the old id is withdrawn, the new offer has a different quest).
  - `forced_summon_fires_once_when_possible` (armed while a quest is active: nothing happens. After the quest resolves, one offer, and the armed row is consumed. A second check does nothing).
  - `loot_times_out_when_runtime_gone` (with the receiver dropped, `Runtime::loot` returns `Failed` within 5 s: Review Focus 3. Use tokio's paused time if it fits, otherwise a real 5 s test marked to stay under 6 s).
- [ ] **Step 2: Run** `cargo test -p rpg-app -- loot`. Expected: FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** `cargo test --workspace`. Expected: PASS.
- [ ] **Step 5: Commit**: `"Loot: runtime commands for the sheet"`

---

### Task 4: Protected writes (token and Origin)

**Files:**
- Modify: `crates/rpg-app/src/site.rs` (`SiteState { runtime: Option<Runtime>, token: Arc<str> }`, `guard`, `static_asset` token injection), `crates/rpg-app/src/main.rs` (mint the token, build the site after `runtime::spawn`, pass `rt.clone()`), `ui/site/index.html` (`<meta name="rpg-token" content="__RPG_TOKEN__">` in `<head>`)
- Test: `site.rs` tests

**Interfaces:**
- Produces:
  - `pub fn mint_token() -> String`: 32 hex characters from `fastrand`.
  - `guard` rules for `POST`: the `Origin` must be exactly `http://127.0.0.1:{port}` or `http://localhost:{port}`, and `X-Rpg-Token` must equal `st.token`. Anything else, and every `OPTIONS` request, gets 403 with an empty body.
  - `static_asset` replaces `__RPG_TOKEN__` in `index.html` with the token. `index.html` responses also get `Cache-Control: no-store`.
  - `SiteState.runtime: None` (tests, or no runtime) makes every loot route answer 503 `"Loot isn't available right now."`.

- [ ] **Step 1: Failing tests** (Review Focus 2):
  - `post_without_token_forbidden`.
  - `post_wrong_origin_forbidden` (`http://evil.example`, `null`, and missing).
  - `post_wrong_token_forbidden`.
  - `options_forbidden`.
  - `post_with_origin_and_token_passes_guard` (it reaches the handler and gets 503 with no runtime).
  - `index_has_token_and_no_store`.
  - `get_routes_unaffected`.
- [ ] **Step 2: Run** `cargo test -p rpg-app site::`. Expected: FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** `cargo test --workspace`. Expected: PASS.
- [ ] **Step 5: Commit**: `"Sheet: token and origin check for writes"`

---

### Task 5: Sheet API

**Files:**
- Modify: `crates/rpg-app/src/site.rs` (routes, `event_json`, `character`, `achievements`, `quests`)
- Test: `site.rs` tests

**Interfaces:**
- Consumes: Task 3's `Runtime::loot` / `LootCmd` / `LootReply`, Task 4's guard.
- Produces routes:
  - `GET /api/inventory` sends `LootCmd::Inventory`.
  - `POST /api/loot/open {"box": i64}`, `POST /api/loot/open-all {}`.
  - `POST /api/loot/use {"row": i64, "target": null | {"kind":"achievement"} | {"kind":"item","row":i64} | {"kind":"box","id":i64}}`.
  - `POST /api/loot/equip {"row"}`, `POST /api/loot/unequip {"row"}`, `POST /api/loot/combine {"row"}`.
  - `POST /api/loot/title {"row": i64 | null}`.

  `LootReply` maps to HTTP: `Ok` gives 200 with the JSON. `Refused` gives 409 `{"error": reason}`. `Failed` gives 503 `{"error": msg}`. A bad body gives 400.
- Changes to existing endpoints:
  - **`/api/character`** gains `"title": worn_title(..)` (string or null).
  - **`/api/achievements`:** a hidden, locked rule that `is_known("rule", id)` is listed in full (name, description and hint unmasked), still locked, with `"identified": true`, and it isn't counted in `hidden_remaining`.
  - **`/api/quests`:** each board item gains `"drop_chance"`, from `loot::drops::chance_with(store, &rules.items, cfg, DropFrom::Quest, tier)`, or `null` when `cfg.loot.enabled` is false.
  - **`event_json` labels for loot kinds** (exact copy). Names come from `shown_as` at render time, or "Unknown relic". The tier is capitalized.

    | Kind | Label |
    | --- | --- |
    | `loot_dropped` | `{Tier} box dropped` |
    | `box_opened` | `Opened a {tier} box: {names joined ", "}` |
    | `item_used` | `Used {name}` |
    | `item_identified` | `Identified {name}`, or `Identified an achievement: {rule name}` |
    | `curse_revealed` | `Curse revealed: {name}` |
    | `charm_combined` | `Combined 3 {from name} into {to name}` |

- [ ] **Step 1: Failing tests**:
  - `inventory_route_needs_runtime` (503 with none).
  - `loot_routes_reject_bad_body` (400).
  - `refused_maps_to_409` (with a stub runtime: give `SiteState` a `Runtime` built from a test channel whose loop answers `Refused`. Add a `#[cfg(test)]` constructor `Runtime::with_handler(f)` in Task 3's module if needed).
  - `character_shows_title`.
  - `identified_hidden_achievement_listed_unmasked`.
  - `quest_board_drop_chance_and_hidden_when_off`.
  - `loot_event_labels` (one per kind, and a `box_opened` with an unknown Hex shows "Tonic of Focus": Review Focus 1).
- [ ] **Step 2: Run** `cargo test -p rpg-app site::`. Expected: FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** `cargo test --workspace`. Expected: PASS.
- [ ] **Step 5: Commit**: `"Sheet: inventory and loot endpoints"`

---

### Task 6: Inventory tab UI

**Files:**
- Modify: `ui/site/index.html` (an Inventory tab button after Quests, `<section id="tab-inventory">`, a title slot in the header), `ui/site/site.js` (a `post()` helper with the token, `loadInventory`, the actions, the open-box reveal), `ui/site/site.css`, `docs/manual-checklist.md` (an Inventory section)
- Test: `crates/rpg-app/src/site.rs` (`index_has_inventory_tab`); the manual checklist

**Interfaces:**
- Consumes: Task 5's routes and JSON.
- The UI, as the spec's "Character sheet" section lays it out:
  - **Boxes:** chips by tier with a count, e.g. `[Gold ×1]`. Clicking one opens the oldest box of that tier, and `Open all` opens every box. The reveal is a modal: the box shakes for about 600 ms, cracks, then the items fade in one at a time (about 250 ms apart) in their tier colors. Open all shows the combined haul. Respect `prefers-reduced-motion`: no shake or fade.
  - **Consumables:** each stack shows its face (name, tier color, flavor as the tooltip and a second line) and `×count`. `Use` is disabled with `blocked` as its visible reason.
    - Target `Identify`: a picker with "A hidden achievement" plus your other bag stacks, by face.
    - Target `Box`: a picker of unopened boxes.
  - **Charms:** "Charms ({equipped} of {slots} slots; next at Lv {locked_levels[0]})", with the "next at" part left out when nothing is locked.
    - Equipped rows have `Unequip`. A stuck one shows "Cursed. It won't come off." and no button.
    - Empty slots are `◇ empty`, and locked slots `🔒 Lv {n}`.
    - The charm bag lists stacks with `Equip` and `Combine` (shown when `can_combine`).
  - **Title:** the worn title with `Change`, which opens a picker of titles plus "None".
  - **Active effects:** the `summary` lines, with curse lines in crimson.
  - **Feedback:** a 409 shows its `error` inline next to the button for 4 s. After a use with `curse` set, show an inline crimson card: "{curse.name}: {curse.text}" (the overlay banner is plan 3). After Identify, show "It's exactly what it looks like." for a non-cursed item, or the true name for a cursed one or a rule.
  - **Character tab:** the title under the name (`.cls` line becomes `Crawler · {title}`), and a compact line of active effect summaries joined with " | ", from `/api/inventory`, loaded when the Character tab refreshes.
  - **Quest board:** the meta line gains ` · {pct(drop_chance)} loot` when `drop_chance` isn't null.
  - The 5 s auto-refresh skips the Inventory tab while a picker or the reveal is open.

- [ ] **Step 1: Failing test**: `index_has_inventory_tab` (served `index.html` contains `data-tab="inventory"`, `id="tab-inventory"` and the token meta, and the token isn't the placeholder).
- [ ] **Step 2: Run** `cargo test -p rpg-app index_has_inventory_tab`. Expected: FAIL.
- [ ] **Step 3: Implement** the markup, script and styles, reusing `el`, `tierVar`, `TIERS` and the existing card styles.
- [ ] **Step 4: Run** `cargo test --workspace`, then build and run the app (`cd crates/rpg-app && cargo tauri dev`, or the project's `run` skill), and walk the new `docs/manual-checklist.md` Inventory section: open a box, use a tonic, try an Hourglass with no quest (shows the reason), identify a disguised Hex, equip and unequip a charm, see a stuck cursed charm, combine three Rabbit's Feet, wear a title. The checklist explains how to seed loot without a dev-only route: a temporary rule file whose unlock drops a box (set `[loot] achievement_drop.bronze = 1.0`), or `sqlite3` inserts into the dev database's `loot_boxes` table. Expected: every item on the checklist behaves as written.
- [ ] **Step 5: Commit**: `"Sheet: inventory tab"`
