# Loot

Achievements and quests sometimes drop a **loot box**. You open boxes on the character sheet, and they hold **items**: potions and scrolls you use when you like, charms you wear, and titles. A few items are cursed. They look like something nice and are not.

Items are TOML files, like rules and quests. This page is the format reference. For the event kinds and filters, see [rules.md](rules.md). For quests, see [quests.md](quests.md).

## How drops happen

- A **live** achievement unlock (any rule, any tier, repeatable ones too) or a **quest completion** rolls once for a box. "Live" is the same test quest offers use: not backfill, not part of the startup "while you were away" batch, and not older than 5 minutes (for a GitHub event, `poll_minutes` + 5 minutes). Backfill and the away batch never drop boxes.
- One source drops at most one box, and the box has the tier of its source.
- An unlock caused by a loot event (say, one that counts boxes opened) drops no box. One event never leads to a chain of drops.
- Boxes wait unopened until you open them. Under Do not disturb the box still drops, with no banner and no sound. The sheet shows it.
- A drop gets its own banner in the tier's colors with the `loot` sound. Several drops from one batch fold into one banner ("3 boxes drop!").

The default chances:

| Source | bronze | silver | gold | platinum | legendary | celestial |
| --- | --- | --- | --- | --- | --- | --- |
| Achievement unlock | 10% | 20% | 35% | 55% | 80% | 100% |
| Quest completion | 40% | 50% | 60% | 75% | 90% | 100% |

Equipped `loot_luck` charms add to each chance, up to 100%. The quest board on the sheet, the offer banner and the choice rows show a quest's drop chance.

## `[loot]` config

```toml
[loot]
enabled = true
achievement_drop = { bronze = 0.10, silver = 0.20, gold = 0.35, platinum = 0.55, legendary = 0.80, celestial = 1.0 }
quest_drop      = { bronze = 0.40, silver = 0.50, gold = 0.60, platinum = 0.75, legendary = 0.90, celestial = 1.0 }
slot_levels = [1, 5, 10, 20, 35]   # the level at which each charm slot opens
```

`enabled = false` stops drops and hides drop chances. What you own stays, and you can still use it. A tier you leave out of a chance table keeps its default. Every chance must be between 0 and 1. `slot_levels` must start at 1 and strictly increase, and only the first 5 count. A bad `[loot]` section is a config error, like any other.

## Boxes and opening

- On the **Inventory** tab, boxes show as one chip per tier with a count. Click a chip to open one box. **Open all** opens every box in one reveal.
- A box shakes, cracks, then shows its items one at a time in their tier colors. With reduced motion you see the cracked box and all the items at once. Click any item in the reveal to inspect it, and **Back** returns to the reveal.
- What's inside comes from the items' `drops` lists. A box of tier T picks by weight among the enabled items that list T. If no item lists T, the box uses the nearest lower tier that has any. If nothing at all can drop, the box stays closed.
- How many items:

| Box | Items |
| --- | --- |
| bronze | 1 |
| silver | 1 or 2 (even odds) |
| gold | 2 |
| platinum | 2 or 3 (even odds) |
| legendary | 3 |
| celestial | 3, the first from the items that list gold or better |

- A cursed item that comes out of a box shows as its disguise.
- Opening a box records a `box_opened` event.

## The three categories

- **Consumable.** Stacks. **Use** runs its effects, then removes one from the stack. Some need a target (Identify, Transmute) or a moment (Hourglass and Shortcut need an active quest, Reroll a showing offer). When the moment isn't there, Use is disabled with the reason beside it, and nothing is consumed.
- **Charm.** Permanent, and it works only while equipped. Duplicates stack in the bag. When the item has `upgrades_to`, **Combine** turns 3 clean copies into 1 of that item. It is a button, never automatic.
- **Title.** Permanent and cosmetic. One is worn at a time, in its own slot (not a charm slot). It shows next to your name on the sheet.

### Charm slots

You start with 1 slot. More open at levels 5, 10, 20 and 35 (`slot_levels`), 5 at most. Equip and unequip are free and instant on the sheet. You can't wear the same charm twice. If an edit to `slot_levels` or the level curve leaves more charms worn than there are slots, the most recently equipped ones come off (a stuck cursed charm stays).

## Using items in the moment

Besides **Use** on the sheet:

- **Reroll quest** shows as a button on the offer banner, next to Accept and Pass. One click swaps the offer for a different quest and starts a fresh window (the offer is on a timer, so there's no confirm step). Hover it to see the item and what it does.
- **Hourglass**, **Shortcut** and **Ward** show as buttons in the open quest pill card. Each needs one in your bag. Clicking one doesn't use it yet: a panel opens with what the item does and **Use** / **Cancel**. Closing the card cancels too. A disguised cursed item shows its disguise's lines, as on the sheet.
- **Crossroads Horn** (`summon_choice`) shows a banner with 2 or 3 quests to pick from. Take one to start it. Pass counts as one pass.
- An armed `no_pass` curse removes Pass from the next offers. Letting an offer run out still counts as a pass.

## Effect types

Each item has a list of `effects`. Each effect is a `type` plus its parameters, and every number has validated limits. A file that breaks them is skipped with a line in `rpg.log`. Negative values and multipliers below 1 are allowed only inside a `curse`.

A **lasting** effect runs for `events = N` (1 to 50, counted on the events it applies to) or `minutes = N` (1 to 240, wall clock), exactly one of the two. Lasting effects queue by type plus target (`kinds` for `xp_boost`, `skill` for `skill_boost`): one runs at a time per key, and the next starts when it ends. A commit tonic never waits behind a PR tonic. Good effects and curse effects queue separately, so a tonic and a curse on the same key run side by side and multiply.

| Type | Parameters | Allowed in | What it does |
| --- | --- | --- | --- |
| `xp_boost` | `kinds` (optional list of event kinds that earn base exp; default all), `mult`, `events` or `minutes` | consumable, curse | Multiplies **base event exp only**, never achievement or quest exp. `mult` above 1 up to 3 in a consumable. 0.1 up to (not including) 1 in a curse. Rounds down. |
| `skill_boost` | `skill` (a skill id that exists), `mult`, `events` or `minutes` | consumable, curse | The same, for one skill's exp. |
| `first_of_day` | `kind`, `bonus` (1 to 100) | charm | A flat exp bonus on your first event of `kind` each local day, added after boosts and never multiplied. |
| `quest_chance` | `add` (charm: above 0 up to 0.05; consumable: above 0 up to 0.2, with `events` or `minutes`; curse: -0.2 up to below 0, with `events` or `minutes`) | charm, consumable, curse | Added to each quest's `chance` when it rolls. A charm's takes no length. |
| `offer_time` | `seconds` (1 to 120) | charm | Offers stay up longer. |
| `pass_forgiveness` | none | charm | Passing doesn't count toward `max_passes`. |
| `chain_ward` | none | consumable | Arms a ward. The next failed quest doesn't reset the chain, and the ward is used up. |
| `quest_time` | `minutes` (consumable: 1 to 60; curse: -30 to -1) | consumable, curse | Positive: adds time to the active quest (needs one). Negative: takes time off the next accepted quest, never below 1 minute left. |
| `quest_reward` | `mult` (above 1 up to 3) | consumable | Arms a bonus. The next **completed** quest pays `floor(exp × chain multiplier × mult)`. It stays armed through failures. |
| `summon_quest` | none | consumable | Raises a quest offer now (see below). |
| `summon_choice` | `n` (2 or 3) | consumable | Like `summon_quest`, but shows `n` different quests to pick from. |
| `reroll` | none | consumable | Swaps the showing offer for a different eligible quest, with a fresh window. |
| `shortcut` | none | consumable | Completes the current step of the active quest. |
| `identify` | none | consumable | Target: a hidden achievement (a random one still `???`, shown in full from then on, not unlocked), or an item in your bag (shows what it really is). |
| `loot_luck` | `add` (above 0 up to 0.1) | charm | Added to each drop chance, up to 100%. |
| `transmute` | none | consumable | Target: an unopened box. Raises it one tier. Not past celestial. |
| `bonus_roll` | none | consumable | Arms a bonus. The next box you open gives one extra item. |
| `title` | `text` (1 to 40 characters) | title | The worn title's text. A title item has exactly this one effect. |
| `no_pass` | `offers` (1 to 3) | curse only | The next `offers` quest offers can't be passed. |
| `forced_summon` | none | curse only | Summons a quest right away, as `summon_quest`. |

No effect ever takes exp you already earned. Reducing exp you gain (a curse's `xp_boost`) is the only way an item costs you exp.

### Summoning

A summoned offer has no triggering event, but quests can be tied to one (`same = "repo"`, `"branch"`, `"pr"`) and their `filter` describes it. So for each quest, a summon looks for the most recent event in the last 24 hours (live or not) that matches the quest's `trigger` and `filter`, and uses it. Quests with no such event aren't candidates. One candidate is picked at random, with no `chance` roll.

A summon ignores `chance` and `min_gap_minutes`. It still respects each quest's `cooldown_hours`, `unless_open_pr`, the GitHub-enabled check, Do not disturb, quests being off, and the one-offer-or-active-quest rule. If no quest can be summoned, Use is disabled with the reason, and nothing is consumed.

## Curses

A cursed item is its own file with a `curse` list. Its upside is in `effects` and its downside is in `curse`. Its `looks_like` names the item it disguises itself as.

- **Disguise.** Until revealed, the item shows as the item it `looks_like`: that name, tier and icon, but its own `flavor`, which is written to hint that something is off. Everywhere the app shows it (sheet, banners), it is the disguise. A disguised item doesn't stack with the real one. It is its own stack, which is a small tell.
- **Reveal by use.** Using a disguised item runs `effects` and `curse` together. On the sheet, a crimson card shows the disguise struck through, then the true item, its `curse_fallback` and its curse. Used from an overlay button (Reroll, or a tool on the quest pill), it shows a crimson **CURSED** banner with the `curse_fallback` instead. A `curse_revealed` event is recorded (`how = "used"`).
- **Reveal by Identify.** A Scroll of Identify on a disguised item shows its true name and curse on a card, without using it (`how = "identified"`). On a real item it says so: it's exactly what it looks like.
- **Reveal by equip.** Equipping a cursed charm reveals it on a card (`how = "equipped"`).
- **Known for good.** Once a cursed item is revealed, its item id is known: every copy you hold or find later shows under its true name. It is remembered per item id, not per copy. A known cursed item is still usable. You just know what you're drinking.
- **Sticky charms.** A cursed charm **can't be unequipped until its curse ends**. When it ends, that copy is clean for good and keeps its upside. The curse's length counts while the charm is worn, so a stuck charm always comes off in the end.
- A curse never takes exp you already earned, and every lasting curse effect has a length.

The `curse_flavor` field (LLM text for the curse banner) loads and validates, but nothing uses it yet. Curse banners show `curse_fallback`.

## Item files

Items live in `rules/items/`, one per file, any filename ending in `.toml`. They are loaded in filename order and hot-reloaded. Unknown fields are errors. A bad file is skipped with a line in `rpg.log`, and the first file wins on a duplicate `id`.

| Field | Type | Required | What it does |
| --- | --- | --- | --- |
| `id` | string | yes | Unique. Letters, digits, `_` and `-` only. |
| `name` | string | yes | Shown on the sheet. |
| `category` | string | yes | `consumable`, `charm` or `title`. |
| `tier` | string | yes | `bronze` to `celestial`. Drives its look. |
| `flavor` | string | yes | One line of text under its name. |
| `drops` | list | no | `{ box = "<tier>", weight = N }` entries (`weight` at least 1). Which boxes can hold it, and how often. |
| `effects` | list | yes | The effects, each a `type` plus parameters. A title has exactly one, a `title`. |
| `curse` | list | no | Effects that make it cursed. Not for a title. |
| `looks_like` | string | with `curse` | The id of the item it disguises itself as. That item must exist, not be cursed, be in the same category and have a different `name`. |
| `curse_fallback` | string | with `curse` | The curse banner text. |
| `curse_flavor` | table | no | LLM flavor for the curse banner, like a rule's `flavor`. Not used yet. |
| `upgrades_to` | string | no | Charm only. The item id 3 of these combine into. It must exist. |
| `enabled` | bool | no, default `true` | `false` keeps the item out of new boxes. |

A plain item, `rules/items/tonic_of_focus.toml`:

```toml
id = "tonic_of_focus"
name = "Tonic of Focus"
category = "consumable"
tier = "silver"
flavor = "Smells like cold brew and ambition."
drops = [ { box = "bronze", weight = 10 }, { box = "silver", weight = 6 } ]
effects = [ { type = "xp_boost", kinds = ["commit"], mult = 1.5, events = 5 } ]
```

A cursed one that looks like it, `rules/items/hex_of_the_hasty_hand.toml`:

```toml
id = "hex_of_the_hasty_hand"
name = "Hex of the Hasty Hand"
category = "consumable"
tier = "silver"
flavor = "Smells like cold brew, ambition, and a decision you'll regret."
drops = [ { box = "silver", weight = 2 }, { box = "gold", weight = 2 } ]
effects = [ { type = "xp_boost", kinds = ["commit"], mult = 2, events = 10 } ]
looks_like = "tonic_of_focus"
curse = [ { type = "no_pass", offers = 1 } ]
curse_fallback = "Twice the exp. The next quest isn't optional. You drank it, champ."
```

Validation checks that each effect type is allowed for the item's category (the table above), that negative values and low multipliers appear only in a `curse`, that targets (`skill`, `looks_like`, `upgrades_to`) exist, and that lasting effects have exactly one length. An item whose target is missing is skipped with a line in `rpg.log`, and so is anything that pointed at it. A cursed charm's curse can only hold lasting effects, and they must use `minutes`. The one exception is an `xp_boost` with no `kinds`, which may use `events`, since every event counts toward it.

An item you own whose file is gone shows as "Unknown relic" and can't be used or equipped. It comes back to life if the file returns.

### Seeding

The starter items are copied from `crates/rpg-core/assets/items/` into `rules/items/` on first run. Starters added by later versions are copied on upgrade, one you delete stays deleted (the app remembers it in `seeded-items.txt` in the data folder), and existing files are never overwritten. An empty `rules/items/` folder is reseeded in full on the next start.

## The Inventory tab

The character sheet's **Inventory** tab shows, top to bottom:

- **Active effects**, with what's left of each (`· 3 left`, `· 12 min left`) and the armed ones (a ward, a bonus). Curse lines are crimson.
- **Boxes**, with **Open** and **Open all**.
- **Consumables**, each stack with its tier color, `×count`, its flavor and **Use**. A disabled Use has its reason beside it.
- **Charms**: the slots (equipped charms with **Unequip**, empty slots, locked slots with the level that opens them) and the bag of unequipped charms with **Equip** and **Combine**.
- **Title**, with **Change**.

Click any item's name to **Inspect** it: name, tier, category, flavor, and a plain list of what it does. A disguised cursed item inspects as its disguise. A known cursed item inspects in crimson, with its curse listed. Identify and curse reveals show a card, not a line of text.

The Character tab shows the worn title and a short line of active effects. A refused action shows its reason in crimson next to the button.

The sheet can change things now, so it isn't a plain read-only page any more. Its actions only work from the sheet itself, with a token minted each time the app starts. A web page open in another tab can't open a box or use an item. After a restart, reload the sheet.

## Events

Loot activity is recorded as events and shows in the history:

| Kind | Fields |
| --- | --- |
| `loot_dropped` | `box_tier`, `source` (`achievement` or `quest`), `source_id` |
| `box_opened` | `box_tier`, `items`, `transmuted` |
| `item_used` | `item_id`, `category`, `cursed` |
| `item_identified` | `item_id`, `cursed` (or `achievement_id` when an achievement was identified) |
| `curse_revealed` | `item_id`, `how` (`used`, `identified` or `equipped`) |
| `charm_combined` | `from`, `to` |

They earn no base exp. Achievement rules can trigger on them and count them with the usual filters and counters. Quests can't use them as a `trigger` or a step. The starter achievements don't use them yet. Counters count events in history, so a rule can count boxes opened but not boxes you hold right now.

## Sound

The `loot` sound slot plays on drop banners. It is pinned with `[sound] loot = "file.mp3"`, or else a random file from `sounds/loot/` plus the `sounds/` root. The Settings window lists it as **Loot drop**. Curse banners are silent.
