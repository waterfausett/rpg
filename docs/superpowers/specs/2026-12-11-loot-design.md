# Loot: boxes, items, charms and curses

## Intent

Today every reward is exp. Loot adds a second kind of reward, for three reasons, in the user's words and order:

1. **More reason to accept quests.** Passing an offer costs only chain progress. A chance at loot makes Accept
   worth more.
2. **More reason to chase achievements**, the hidden `???` ones especially.
3. **The appeal of loot itself**: the drop, the opening, the bag you look into.

Achievements and completed quests sometimes drop a **loot box** in their tier. You open boxes on the character
sheet, and they hold **items**: consumables you use when you choose (potions, scrolls), passive **charms** you
equip in a limited number of slots that grows with your level, and **titles**. Some items are **cursed**: they look
like a normal item until used or identified, and pair an upside with a downside.

## Goals

- **Drops.** A live achievement unlock or quest completion may drop a box of its tier. The drop gets its own
  banner in that tier's colors. Boxes collect unopened until you open them.
- **Opening** happens on the character sheet: one box at a time with a reveal, or "open all".
- **Inventory tab** on the sheet: unopened boxes, consumables (stacked, with Use), charm slots, the title slot, and
  the effects active now with what's left of each ("3 commits left", "12 min left").
- **Consumables** are used up when used. **Charms** are permanent and work only while equipped. **Titles** are
  cosmetic.
- **Equip slots** for charms: few at first, more unlocked at level milestones. Equipping and unequipping are free.
  The same charm can't be worn twice.
- **Duplicate charms combine**: 3 of a charm make its next-tier version, when the item defines one.
- **Effects come from a fixed set of effect types**, each with parameters set in TOML (below). New items can be
  written by the user; new kinds of effect need code.
- **Cursed items**, hand-written: an item's upside plus a `curse` of its own. A cursed item shows as the item it
  disguises itself as, with flavor text that hints something is off. Using it reveals the curse with a banner.
  Identify reveals it beforehand.
- **Items, curses and drop tables are TOML** in the rules folder: seeded, hot-reloaded and validated like quests.
- **Loot activity is events** that achievement rules can count (*Hoarder: 10 unopened boxes*), and it shows in the
  event history.
- `[loot] enabled = false` turns drops off.

## Non-goals (for now)

- Losing exp. No effect, curse or otherwise, ever takes away exp already earned. (Reducing exp *gained* is allowed;
  see `xp_boost`.)
- Random curses that attach to any item. Written curses only, but the format is shaped so a random pool can come
  later (see [Later](#later)).
- A shop, currency, selling, trading, or crafting beyond combining duplicate charms.
- `divine` (a partial hint for a hidden achievement): hidden achievements already show about that much.
- Banner themes and sound packs as items.
- `gamble` (double or nothing on a quest): a failed quest already pays nothing, so it is just `quest_reward`.

## Anti-goals

Any of these would make it a failure even if it works:

- **Level inflation.** Levels must keep meaning what they mean. Every exp effect is bounded: `xp_boost` and
  `skill_boost` touch only base event exp and last a set number of events or minutes, `quest_reward` pays out once,
  and `first_of_day` is a small flat bonus at most once a day per kind, added after boosts (never multiplied). There
  are no boosts to achievement exp and nothing that lowers an achievement's requirements.
- **Loot as noise.** Drops are occasional. If every bronze achievement paid out, drops would stop being exciting.
- **Unfair curses.** A curse never takes earned exp, and every curse ends (after a count or a time). A careful
  player can spot one.
- **A sheet that other web pages can drive.** The sheet gains its first state-changing endpoints. A web page open in
  the browser must not be able to open boxes, use items or equip anything.
- **Backfill showers.** First run, backfill and the startup "while you were away" batch unlock many achievements at
  once. They never drop boxes.

## Approaches

Considered for storing loot state:

1. **Inventory tables plus loot events (chosen).** SQLite tables hold current state (boxes, item stacks, equipped
   slots, active effects with what's left of each). Every drop, opening, use, identify and curse reveal is also
   recorded as an event. This mirrors quests (`quests` table plus `quest_completed` / `quest_failed` events), so it
   fits the code. History and achievement rules get loot for free. The cost is keeping tables and events in step,
   which the existing transaction pattern (`begin_tx` / `commit_tx`) covers.
2. **Events only**, inventory rebuilt from them. Fewer tables, but countdown state ("3 commits left"), equipped
   slots and stacks are awkward to rebuild, and it works unlike quests.
3. **A general modifier system** where any item can change any number with a formula. Flexible, but hard to
   validate, and it makes level inflation easy, which is an anti-goal.

Separately, effects are a **fixed set of effect types with TOML parameters** rather than free-form, the way quest
steps are a fixed set of kinds with filters.

The user picked approach 1.

## Drops

- **Sources:** a live achievement unlock (any rule, any tier, including repeatable ones) and a quest completion.
  "Live" is the same test quest offers use: not backfill, not part of the startup batch, and not older than
  5 minutes (for a GitHub event, `poll_minutes` + 5).
- **Chance**, per source, from `[loot]` in the config, plus any `loot_luck` charms. *Proposed defaults (my call,
  tune later):*

  | Source tier | bronze | silver | gold | platinum | legendary | celestial |
  | --- | --- | --- | --- | --- | --- | --- |
  | Achievement unlock | 10% | 20% | 35% | 55% | 80% | 100% |
  | Quest completion | 40% | 50% | 60% | 75% | 90% | 100% |

  Quests drop more readily than achievements of the same tier, since accepting quests is goal 1.
- **The box's tier is the source's tier.**
- One source drops at most one box. A completion of a quest whose offer showed "may drop loot" can still roll a
  miss. The quest board and the offer banner show the drop chance for that quest's tier.
- **No loops.** Achievements can trigger on loot events, and an achievement unlock can drop a box. A box dropped by
  an unlock that was itself triggered by a loot event does not raise further rule runs in the same processing pass.
  The builder can pick the mechanism; the constraint is that one event never leads to an unbounded chain of drops.

## Boxes and opening

- Boxes sit unopened in the inventory, grouped by tier, until opened on the sheet.
- **What's inside** comes from the items' own `drops` lists (see the item format): a box of tier T rolls among the
  items that list T, by weight. *Proposed item counts (my call):* bronze 1, silver 1–2, gold 2, platinum 2–3,
  legendary 3, celestial 3 with at least one item from a gold-or-better list.
- Opening shows a reveal: the box shakes and cracks, then the items show one by one in their tier colors. "Open all"
  opens every box and shows the combined haul. The look is the builder's, in the style of the existing tier styling.
- A cursed item revealed from a box shows **as its disguise** (see [Curses](#curses)).

## Items

Three categories:

- **Consumable:** stacks. **Use** runs its effects, then removes one from the stack. Some consumables need a target
  (Identify, Transmute) or a moment (Hourglass and Shortcut need an active quest, Reroll a showing offer). When that
  moment isn't there, Use is disabled with a reason, and nothing is consumed.
- **Charm:** permanent. Its effects apply only while it is equipped. Duplicates stack in the bag. When the item has
  `upgrades_to`, 3 of it can be combined into 1 of that item. Combining is a button on the inventory, not automatic.
- **Title:** permanent and cosmetic. One title is worn at a time, in its own title slot (not a charm slot). It shows
  next to your name on the sheet and in banners that name you.

### Using items in the moment

Some items only make sense while something is on screen. Besides Use on the sheet:

- When you hold a **Reroll**, the offer banner shows a Reroll button next to Accept and Pass.
- When you hold an **Hourglass**, **Shortcut** or **Ward**, the quest pill's expanded card shows a button for each.

*(My call: the sheet may not be open when the moment comes, and the quest design already keeps the pill and banner
as the place for quest actions.)*

### Charm slots

- *Proposed (my call):* slots unlock at levels **1, 5, 10, 20 and 35**, 5 slots at most, set by
  `[loot] slot_levels`. On the default curve (1000 × (level − 1)^1.5) that is 0, 8k, 27k, 87k and 198k exp.
- Unlocking a slot adds a line to that level-up's banner.
- Equip and unequip are free and instant on the sheet. The same item id can't be equipped twice. If a level
  threshold change ever leaves more charms equipped than there are slots, the last-equipped ones are unequipped.

## Effect types

Each item has a list of effects. Each effect is a `type` plus its parameters. Every number has validated limits
(the builder sets the exact bounds). Negative values are allowed only inside a `curse`.

**Lasting effects** run for a length: `events = N` (counted on the events they apply to) or `minutes = N`
(wall-clock). Exactly one of the two. Lasting effects queue by **type plus target** (`kinds` for `xp_boost`, `skill` for `skill_boost`): one runs at a
time per key and the next starts when it ends, so a commit tonic never waits behind a PR tonic. Positive effects and
curse effects queue separately, so a tonic and a curse on the same key run side by side and multiply; two curses on
the same key queue. *(My call.)*

| Type | Parameters | Where it can appear | What it does |
| --- | --- | --- | --- |
| `xp_boost` | `kinds` (optional list of event kinds; default all), `mult`, `events` or `minutes` | consumable, curse | Multiplies **base event exp only** (not achievement or quest exp). `mult` above 1 for tonics; below 1 only in a curse (an exp debuff). Rounds down. |
| `skill_boost` | `skill` (skill id), `mult`, `events` or `minutes` | consumable, curse | The same, for one skill's exp. |
| `first_of_day` | `kind`, `bonus` | charm | Flat exp bonus on your first event of `kind` each local day, recorded as base exp but added after `xp_boost` (not multiplied). |
| `quest_chance` | `add` | charm, consumable (lasting), curse | Added to each quest's `chance` when it rolls, clamped to 0..1. Negative in a curse. |
| `offer_time` | `seconds` | charm | Offers stay up longer. |
| `pass_forgiveness` | (none) | charm | Passing doesn't count toward `max_passes`. |
| `chain_ward` | (none) | consumable | Arms a ward: the next failed quest doesn't reset the chain. Used up by that failure. |
| `quest_time` | `minutes` | consumable, curse | Positive: adds time to the active quest (needs one). Negative, in a curse: takes time off the next accepted quest, never below 1 minute left. |
| `quest_reward` | `mult` | consumable | Arms a bonus: the next **completed** quest pays `floor(xp × chain multiplier × mult)`. Stays armed through failures. |
| `summon_quest` | (none) | consumable | Raises a quest offer now (see [Summoning](#summoning)). |
| `summon_choice` | `n` (2–3) | consumable | Like `summon_quest`, but shows `n` different quests to pick one from. |
| `reroll` | (none) | consumable | Replaces the showing offer with a different eligible quest. The new offer gets a fresh window. |
| `shortcut` | (none) | consumable | Completes the current step of the active quest. Should only appear in gold-or-better drop lists. |
| `identify` | (none) | consumable | Target: a hidden achievement (a random one of those still `???`; it shows in full from then on), or a specific unidentified item (reveals whether it's cursed, and its true name). |
| `loot_luck` | `add` | charm | Added to each drop chance, clamped to 0..1. |
| `transmute` | (none) | consumable | Target: an unopened box. Raises it one tier (not past celestial). |
| `bonus_roll` | (none) | consumable | Arms a bonus: the next box opened gives one extra item. |
| `title` | `text` | title | The worn title's text. |
| `no_pass` | `offers` | curse only | The next `offers` quest offers can't be Passed (the button is gone). Letting one run out still counts as a pass. |
| `forced_summon` | (none) | curse only | Summons a quest right away, as `summon_quest`. If no quest can be offered now, it waits and fires at the next moment one can. |

### Summoning

A summoned offer has no triggering event, but quests can be tied to one (`same = "repo"`, `"branch"`, `"pr"`), and
their `filter` describes it. So *(my call)*: for each quest, the summon looks for the **most recent event in the
last 24 hours** (live or not) that matches the quest's `trigger` and `filter` and uses it as the trigger. Quests with
no such event aren't candidates. Among the candidates, one is picked at random (no `chance` roll). A summon ignores
`chance` and `min_gap_minutes`, and still respects each quest's `cooldown_hours`, `unless_open_pr`, the GitHub-enabled
checks, Do not disturb, quests being off, and the one-offer-or-active-quest rule. If no quest can be summoned, Use is
disabled with the reason, and nothing is consumed.

## Curses

- A cursed item is its own item file with `cursed = true` (implied by having a `curse` table), its upside in
  `effects`, its downside in `curse` (a list of effects), and `looks_like`, the id of the item it disguises itself
  as. Until revealed, it shows that item's name and icon, but its own `flavor` text, which is written to hint that
  something is off. Every item has flavor text, so a hint can only be read, not spotted at a glance.
- Disguised items don't stack with the real item. They show as a separate stack, which is itself a small tell, and
  that's fine.
- **Using** a disguised item runs `effects` and `curse` together and shows a curse banner (crimson, with its own
  snark line, optionally LLM flavor as rules have) naming the true item.
- **Identify** on a disguised item reveals its true name and curse without using it. A real item identified says
  so ("It's exactly what it looks like.").
- **Known curses carry over.** Once a cursed item is revealed (used, identified or equipped), its item id is known
  for good: every copy you hold or find later shows under its true name. Revealing is remembered per item id, not per
  copy. A known cursed item is still usable; you just know what you're drinking.
- **Cursed charms stick.** Equipping a cursed charm reveals it, and it **can't be unequipped until its curse ends**.
  The curse's length counts only while it is worn (its `events` count on matching events, its `minutes` while
  equipped). When the curse ends, that copy is clean for good and keeps its upside. A charm's curse needs a length
  like any lasting curse, so a stuck charm always comes off eventually.
- Limits: a curse can't take earned exp, and every lasting curse effect has a length (`events` or `minutes`).
- *Example:* "Hex of the Hasty Hand" looks like Tonic of Focus. Effects: `xp_boost { mult = 2, events = 10,
  kinds = ["commit"] }`. Curse: `no_pass { offers = 1 }`.

## Item file format

`<config>/rules/items/*.toml`, one item per file. Seeded from `crates/rpg-core/assets/items/` with the same rules as
quests (a starter added later is copied in on upgrade, one you delete stays deleted via `<data>/seeded-items.txt`,
existing files are never overwritten, an empty folder reseeds). Loaded in filename order, hot-reloaded, unknown
fields are errors, a bad file is skipped with a line in `rpg.log`, the first file wins on a duplicate `id`.

```toml
id = "tonic_of_focus"
name = "Tonic of Focus"
category = "consumable"        # consumable | charm | title
tier = "silver"                # drives its look
flavor = "Smells like cold brew and ambition."
drops = [ { box = "bronze", weight = 10 }, { box = "silver", weight = 6 } ]
effects = [ { type = "xp_boost", kinds = ["commit"], mult = 1.5, events = 5 } ]
```

```toml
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
```

Other fields: `upgrades_to` (charm only: the item id 3 of these combine into), `enabled` (default `true`),
`curse_flavor` (optional LLM flavor table for the curse banner, like a rule's `flavor`). Validation checks that each
effect type is allowed for the item's category, that negative values appear only in a `curse`, that targets
(`skill`, `looks_like`, `upgrades_to`) exist (a missing one is a load warning and the item is skipped), and that
lasting effects have exactly one length.

**An item you own whose file is gone** shows as "Unknown relic" and can't be used or equipped. It comes back to
life if the file returns.

The builder writes a starter set: at least one item per effect type (cursed ones included), a couple of titles and
charm upgrade chains, spread across box tiers. It also writes the docs page, `docs/loot.md`, in the style of
`docs/quests.md`.

## Events

New event kinds, recorded with the action and shown in the history:

| Kind | Fields |
| --- | --- |
| `loot_dropped` | `box_tier`, `source` (`achievement` or `quest`), `source_id` |
| `box_opened` | `box_tier`, `items` (ids, true ids for cursed ones), `transmuted` |
| `item_used` | `item_id`, `category`, `cursed` |
| `item_identified` | `item_id`, `cursed` (or `achievement_id` when an achievement was identified) |
| `curse_revealed` | `item_id`, `how` (`used`, `identified` or `equipped`) |
| `charm_combined` | `from`, `to` |

They earn no base exp. Achievement rules can trigger on them and count them with the usual filters and counters.
Quests can't use them as `trigger` or as steps (like `quest_completed`). A starter achievement or two that use them
(*Hoarder: open 25 boxes*, *Read the Label*, for drinking a cursed item) are welcome. Counters count events in
history, so an achievement can't count what you hold right now ("10 unopened boxes"); no new counter type for that
*(my call)*.

## Character sheet

- A new **Inventory** tab. Sections: unopened boxes (by tier, Open and Open all), consumables (stacks, Use, with a
  disabled reason when they can't be used now), charm slots (equipped charms, locked slots showing the level that
  unlocks them, the bag of unequipped charms with Equip and Combine), the title slot, and **Active effects** with
  what's left of each.
- The character tab shows the worn title and a compact line of active effects.
- The quest board shows each quest's drop chance.

Rough layout:

```
INVENTORY
 Boxes      [Gold ×1] [Silver ×3] [Bronze ×2]           [Open all]
 Consumables                         Charms (3 of 5 slots; next at Lv 20)
  Tonic of Focus ×2        [Use]      ◆ Lucky Rabbit's Foot   [Unequip]
  Hourglass ×1   (no active quest)    ◆ Patient Hourglass     [Unequip]
  Scroll of Identify ×1    [Use]      ◇ empty
                                      🔒 Lv 20   🔒 Lv 35
 Title: "Merger of Branches" [Change]
 Active: Tonic of Focus · 3 commits left    Ward armed
```

### Writing from the sheet

The sheet is read-only today: GET endpoints on `127.0.0.1` behind a Host-header check. Loot adds POST endpoints
(open, open all, use, equip, unequip, combine, wear title). They must not be callable by other web pages:
**check `Origin`** against the sheet's own origin and require **a token minted at launch** that the served page
carries. The builder can pick the exact mechanism, as long as it holds against a page in another tab.

Sheet actions change state the event engine also changes (and some must update overlays: Summon shows an offer,
Hourglass updates the pill). So actions go through the runtime the same way events do, one at a time, not straight
to the store from the web handler.

## Overlays

- **Drop banner**: "A Gold Box drops!" in the tier's colors, with a sound. It follows the achievement or quest
  banner that caused it. In a batch, drops can be folded into one banner ("3 boxes drop!").
- **Curse banner**: on a curse reveal, crimson, with the item's `curse_fallback` (or LLM flavor).
- **Offer banner**: Reroll button when you hold one, plus the drop chance.
- **Quest pill card**: Hourglass, Shortcut and Ward buttons when you hold them.
- A new sound slot for drops (`loot`), next to the existing 8, configurable in Settings like the others.
- Do not disturb: no drop banners (the box still drops silently, and the sheet shows it).

## Config

```toml
[loot]
enabled = true
achievement_drop = { bronze = 0.10, silver = 0.20, gold = 0.35, platinum = 0.55, legendary = 0.80, celestial = 1.0 }
quest_drop      = { bronze = 0.40, silver = 0.50, gold = 0.60, platinum = 0.75, legendary = 0.90, celestial = 1.0 }
slot_levels = [1, 5, 10, 20, 35]
```

`enabled = false` stops drops and hides drop chances. What you own stays, and the inventory can still be used.

## What's left to the builder

- Table schema, how effect state is stored, and how loot events stay in one transaction with the table changes.
- Exact validation bounds per effect parameter.
- The no-loops mechanism for drops caused by loot-triggered unlocks.
- The opening animation and the inventory's look, within the existing tier styling.
- The POST protection mechanism, within the constraint above.
- The starter item set and its names and flavor, in the snarky voice of the rest of the app.
- Updates to `docs/rules.md` (new event kinds) and the README feature list.

## Later

- **Random curses:** a pool of curse tables that can attach to any item when it drops. Written curses keep working;
  a random curse is the same `curse` list, just picked at drop time.
- `divine`, banner themes, sound packs, if they earn their place.
