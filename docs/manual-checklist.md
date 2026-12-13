# Manual checklist (needs a real, unlocked desktop)

The automated and scripted checks cannot see these. Do them once on your machine. Note: `install-hooks` always changes your real global git config and `~/.claude/settings.json`, even with `RPG_HOME` set. If you use a scratch `RPG_HOME`, run `rpg uninstall-hooks` (with the same `RPG_HOME`) before deleting it, or git silently stops running hooks in every repo.

## Overlay
- [ ] Focus stays in the terminal: type in a terminal, commit, and keep typing while the pop-up and banner appear. No keystroke is lost and the terminal title bar stays active.
- [ ] XP pop-up shows bottom-right on the primary display for about 3s and stacks upward on rapid commits.
- [ ] Banner (gold, style B) shows top-center for about 8s, and **clicking it dismisses it** early.
- [ ] While a banner shows, clicking in the glow around it (outside the banner's border) reaches the window underneath; clicking the banner itself still dismisses it.
- [ ] Clicking in the pop-up area passes through to the window underneath.
- [ ] Real transparency: only the pill and banner are visible, with no white or black rectangle around them.
- [ ] No taskbar button and no Alt+Tab entry for the overlay windows. No console window flashes on commit.
- [ ] A commit that takes a skill to a new level shows a teal `▲ <Skill> Lv N` pop-up after the exp pop-up, with no banner or sound.
- [ ] An unlock announced as a toast (a bronze achievement by default) shows a pill `✦ <name>  +N exp` with a tier-colored border and glow, and plays no sound.
- [ ] Each tier's banner (try `[announce] all = "banner"`) has its own border, heading, name glow, reward line and background tint, and still looks like the same gold-banner frame:
  - [ ] Bronze: copper (`#cd7f32`), soft glow, normal pop.
  - [ ] Silver: grey (`#c0c8d0`), slightly stronger glow, normal pop. Easy to tell apart from platinum.
  - [ ] Gold: gold (`#ffc83d`), strong glow, a bigger pop and one border flash as it lands.
  - [ ] Platinum: pale blue (`#cfe8ff`) with a blue-tinted background, the strongest glow and the bigger pop, then the border flash and one light sweep across the banner at the same time.
  - [ ] No banner or glow is cut off at the window edge, even during the bigger pop and the flash. The banner still sits top-center where it used to.
- [ ] The "While you were away" summary banner keeps the plain gold look.
- [ ] Two banners in a row each replay their entrance (and flash or sweep).
- [ ] With Windows **Animation effects** off (macOS: Reduce motion), a banner only fades in and out: no pop, flash or sweep.
- [ ] A ladder step (e.g. `merge_conflict_of_interest` silver) shows the plain name on its banner and toast, with no `(Silver)` and no `· Silver` after the exp: the color tells the tier. History still lists it as `Merge Conflict of Interest (Silver)`.
- [ ] Each tier's toast pill color matches its banner color.
- [ ] A platinum toast pill runs one light sweep after it slides in (not with reduced motion).
- [ ] A banner plays a sound (drop a file in `sounds/` first); **Mute sounds** silences it.
- [ ] With files in `sounds/achievements/` and `sounds/levels/`, an achievement banner plays only from `achievements/` plus the `sounds/` root, and a level-up only from `levels/` plus the root. A file in `achievements/<tier>/` or `achievements/<rule id>/` wins for that tier or rule, unless a `by_rule` pin beats it.
- [ ] With a different file in each `sounds/achievements/<tier>/` folder (or a `[sound] by_tier` pin per tier), each tier's banner plays its own sound.

## Tray
- [ ] Tray icon is visible (check the overflow area) and left click opens the menu.
- [ ] Open character sheet opens `http://127.0.0.1:47474` with your level, XP and achievements, and a Skills list (biggest first) once you have committed something.
- [ ] Mute sounds toggles (check mark) and takes effect on the next banner.
- [ ] Do not disturb: turn on, commit, and see no pop-up and no banner. Turn off and the queued banners appear (at most 3 plus a summary if many).
- [ ] Quests (check item) turns quests off and on, and the choice is saved to `[quests] enabled` (it survives a restart, and the Settings window agrees).
- [ ] Start at login: check it, sign out and back in, and the tray icon is back with no second instance. Task Manager > Startup apps lists rpg as Enabled; disable it there and the menu shows it unchecked after the app restarts. Uncheck it in the menu and the entry is gone.
- [ ] Open rules folder opens `rules/` in Explorer; `quests/` is inside it.
- [ ] Install hooks, Uninstall hooks and Quit all work (see below).

## Settings window
- [ ] Tray **Settings…** (below Open character sheet) opens the window. A second click focuses the same window.
- [ ] Each change applies without a restart: a tier set to Pop-up, the volume, GitHub off then on (a poll appears in `rpg.log`), and Claude flavor off.
- [ ] The tray Mute and Do not disturb check marks and the window agree both ways, and both survive a restart.
- [ ] A hand edit of `config.toml` while the window is open shows up in the window.
- [ ] Breaking `config.toml` shows the error panel. The tray Mute still works and shows the "Couldn't save" pop-up. Fixing the file and pressing **Check again** restores the sections.
- [ ] **Choose…** with a file with spaces in its name: it lands in the right folder and plays on the next matching banner. ▶ previews it even while muted. ✕ unpins it, and the file stays in `sounds/`.
- [ ] Repos: **Add folder…** adds a path. A bad pattern shows an error and isn't saved.
- [ ] Quests section: the Quests switch and the tray Quests check mark agree both ways and survive a restart. Turning it off there withdraws a pending offer and cancels an active quest, exactly like the tray.
- [ ] Quests section: Offer window 9, Passes 0, Chain bonus 0 and Chain cap 0.5 each show an error and revert; valid values save to `[quests]` in `config.toml` (comments kept). A new Offer window applies to the next offer, and Minimum time 0 lets offers come back to back, with no restart.

## Character sheet
- [ ] Achievements tab: a ladder card (e.g. a `lifetime` rule with `tiers`) shows its current tier and a progress bar toward the next step, labelled like `Silver · 412 / 1,000`; hovering the bar lists the steps, with `???` past the next one.
- [ ] Before its first catch-up event, a ladder card may show progress past its next step (e.g. `Bronze · 151 / 100`, for a rule added or turned on with history already behind it); the next matching event unlocks the step and the card moves on.
- [ ] With a `hidden = true` rule not yet earned, the tab shows no card for it and a line `1 hidden achievement remains` (plural for more) below the grid; the line is gone when none remain.
- [ ] An unlocked card's border, glow, name glow, tier label and ladder bar take its tier color (bronze, silver, gold, pale-blue platinum, purple legendary, cyan celestial; platinum and up glow stronger, and legendary and celestial get a ★ and a slow light sweep); a ladder card uses its highest unlocked step. Locked cards are dashed and dimmed, with no tier color.
- [ ] The header shows the level in a gold crest, with `N / M exp to level L+1` and the total beside the XP bar. A three-digit level stays inside the crest.
- [ ] Event rows (Recent and Event log) with an achievement have a left edge and a badge in its tier color. A row with mixed tiers uses the highest; older rows without a tier are gold.
- [ ] The Event log chips filter in one click, and the active chip survives the 5-second refresh.
- [ ] At about 400px wide, all three tabs fit with no sideways scroll, and long skill, achievement and repo names truncate or wrap.

## Quests
Use a quest file with `chance = 1.0` (and `cooldown_hours = 0`, `min_gap_minutes = 0`) to see offers on demand.

### Offer banner
- [ ] One offer per tier (bronze to celestial) has a crimson border and dark crimson radial background, warmed slightly by the tier. The header `◆ GOLD QUEST OFFERED ◆` is in the tier color and the glow grows with the tier.
- [ ] Gold and up: bigger pop and a flash. Platinum and up: light sweep. Legendary and up: pulsing glow behind the banner. Celestial: star field and aurora name.
- [ ] The name, the text, the goal line (`<steps> · 15 min · 400 exp × 1.5 = 600`), the Accept (filled) and Pass (outline) buttons and the stakes line all fit with nothing cut off. The frame is 540 wide and grows from 200 to 320 tall with the text (up to 5 lines, then "…"). Try a long name, a long LLM text and a 3-step goal; clicks just below a short frame reach the window underneath, and the legendary pulse matches the frame's height.
- [ ] Stakes copy at passes 0, 1 and 2: "3 more passes breaks it", "2 more passes breaks it", "passing breaks it".
- [ ] The fuse along the bottom edge shrinks right to left over `offer_seconds` (set about 10 to check), with a flickering spark at the tip and smoke puffs.
- [ ] Ignore: the fuse running out exits normally and counts as a pass.
- [ ] Pass: normal exit, counts as a pass.
- [ ] With a no_pass curse armed (Jinxed Horn) the offer has no Pass button and the stakes line reads "No passing this one. Running out still counts."; a quest with a drop chance adds " · may drop loot (N%)" to the stakes line and to each choice row.
- [ ] Accept: the banner shrinks and fades toward the bottom-right, stays inside the window, and the quest starts.
- [ ] Holding a Reroll: the offer banner has Reroll; it swaps the quest.
- [ ] Holding an Hourglass/Shortcut/Ward: the open pill card has a button for each. A click opens a panel with what it does and Use / Cancel (nothing used yet); Cancel or closing the card clears it; Use works and the counts update. The panel stays open while the timer ticks.
- [ ] The offer banner's **Reroll quest** button uses the die in one click; its tooltip names the item and what it does.
- [ ] Clicking the banner body does nothing (no title bar or border flashes on Windows, and the window you were in keeps focus), and hovering doesn't stop the fuse. Clicks on the transparent glow margin reach the window underneath, and the buttons are clickable.
- [ ] An offer raised while an achievement banner shows comes next, ahead of other queued achievements.
- [ ] Achievement, level-up, summary and notice banners look and behave as before (no goal, buttons or fuse; clicking dismisses).
- [ ] With reduced motion, the banner fades in and out with no scale, flash or sweep; the fuse still shrinks, with no spark flicker or smoke.

### Timer pill and card
- [ ] After Accept, the pill slides in bottom-right with the tier gem in the tier color, the name, the `m:ss` countdown and one dot per step.
- [ ] Exp toasts stack above the pill and fade while the pill stays put. Clicks pass through everywhere except the pill and about 8px around it, including the exp pills and the empty space above the pill.
- [ ] Clicking the pill widens it into the card (steps ✓ and ▸, a draining bar, the exp and "chain ×M at stake"). Clicking it again closes it.
- [ ] Opening the card: it never draws cut off, and the exp toasts move up with it. Closing: they ease back down once it has closed.
- [ ] With the card open, an exp toast or a banner appearing leaves it open (the new window doesn't take focus).
- [ ] Click the pill open and shut twice quickly: it ends closed, and clicks just above it pass through again.
- [ ] The first time the card opens, the pill's bottom-right corner stays put (no one-frame jump up or left).
- [ ] Windows: open and close the card several times: no flicker either way (the pill never blinks out or jumps for a frame), and clicks just above the closed pill still reach the window underneath.
- [ ] A quest that ends or is replaced with the card open: the card closes, the pill fades, and nothing catches clicks afterwards.
- [ ] On a 150% display: the pill sits 16px from the work area's corner and nothing is cut off.
- [ ] Clicking anywhere else (the desktop or another app) collapses the card, and the terminal gets keyboard focus back after you click into it.
- [ ] The pill window never appears in the taskbar or Alt-Tab while the card is open.
- [ ] Completing a step fills its dot and moves ▸ to the next step. A counted step shows its progress in the card (`Commit 1/2`).
- [ ] Under 2 minutes left, the pill pulses red.
- [ ] A GitHub step still open at the deadline shows "checking GitHub…" instead of the time (the pill widens and drops its dots so the name stays readable), then the quest resolves.
- [ ] When a "checking GitHub…" pill resolves, it narrows smoothly and the space it gave up passes clicks through again.
- [ ] Complete a quest (ideally at gold, platinum and legendary): the pill takes the tier's color, border and glow (a sweep from platinum, a gradient border from legendary) and reads "Quest complete! +N". It fades after about 3.5 s, then clicks pass through everywhere. Any level-up or achievement it caused announces as usual.
- [ ] Let one expire: the pill turns grey with a struck-through `0:00`, shakes, reads "Quest failed · chain lost" and fades.
- [ ] With reduced motion: no pop or shake, the hurry state is a steady red glow, and pills fade out.

### State
- [ ] Do not disturb turned on during an active quest: the pill and timer stay. With it on, no new offer appears, and one that is showing disappears at once without counting as a pass. Achievements queued behind it show after DND is turned off.
- [ ] Quests turned off in the tray while an offer shows: the offer disappears. While a quest is active: the pill fades quietly, no failure is recorded and the chain is kept.
- [ ] Restart the app mid-quest: the pill comes back with the right time left. A commit made while the app was closed still counts if it falls before the deadline.
- [ ] An old commit (over 5 minutes) and a "While you were away" batch raise no offer.

### Character sheet
- [ ] With quests enabled, the character sheet's Quests tab shows the chain and multiplier, the best chain, completions and failures, a log of resolved quests tinted by tier, and a board of every quest (disabled ones with an "off" badge). With quests off, the tab shows only a note saying quests are off; turning them on fills it in within a few seconds.
- [ ] The quest's exp shows in the exp column of its log row. In the event log, a completed quest's row shows its reward as "+N exp" in the exp column, with no base exp.
- [ ] `[quests] enabled = false`, or Quests turned off in the tray (then reload the sheet), hides the section. It still looks right at about 400px wide and with reduced motion.

## Inventory
There is no dev-only route for loot. Seed it one of two ways (undo both when you're done):

- **Drops from a rule.** In `config.toml`, set the `bronze` value in `[loot] achievement_drop` to `1.0`. Then put a temporary rule in the rules folder, e.g. `rules/zz_loot_seed.toml`:
  ```toml
  id = "zz_loot_seed"
  name = "Loot Seed"
  tier = "bronze"
  trigger = ["commit"]
  repeatable = true
  fallback = "A box for testing."
  ```
  Every commit then unlocks it and drops a bronze box.
- **Straight into the database.** Quit the app, then open its database with the `sqlite3` CLI: `%APPDATA%\rpg\data\rpg.db` on Windows, `~/Library/Application Support/rpg/rpg.db` on macOS, or `<RPG_HOME>/data/rpg.db` with `RPG_HOME` set. Boxes go in `loot_boxes`, items in `loot_items` (item ids are the file names in `rules/items/`):
  ```sql
  INSERT INTO loot_boxes(tier, source, source_id, dropped_at) VALUES('gold', 'quest', 'seed', '2026-12-12T10:00:00.000Z');
  INSERT INTO loot_boxes(tier, source, source_id, dropped_at) VALUES('silver', 'achievement', 'seed', '2026-12-12T10:01:00.000Z');
  INSERT INTO loot_items(item_id, acquired_at, state) VALUES('tonic_of_focus', '2026-12-12T10:00:00.000Z', 'bag');
  INSERT INTO loot_items(item_id, acquired_at, state) VALUES('hourglass', '2026-12-12T10:00:00.000Z', 'bag');
  INSERT INTO loot_items(item_id, acquired_at, state) VALUES('scroll_of_identify', '2026-12-12T10:00:00.000Z', 'bag');
  INSERT INTO loot_items(item_id, acquired_at, state) VALUES('hex_of_the_hasty_hand', '2026-12-12T10:00:00.000Z', 'bag');
  INSERT INTO loot_items(item_id, acquired_at, state) VALUES('cursed_rabbits_foot', '2026-12-12T10:00:00.000Z', 'bag');
  INSERT INTO loot_items(item_id, acquired_at, state) VALUES('rabbits_foot', '2026-12-12T10:00:00.000Z', 'bag');
  INSERT INTO loot_items(item_id, acquired_at, state) VALUES('rabbits_foot', '2026-12-12T10:00:00.000Z', 'bag');
  INSERT INTO loot_items(item_id, acquired_at, state) VALUES('rabbits_foot', '2026-12-12T10:00:00.000Z', 'bag');
  INSERT INTO loot_items(item_id, acquired_at, state) VALUES('title_merger_of_branches', '2026-12-12T10:00:00.000Z', 'bag');
  ```

With that seeded, open the character sheet's **Inventory** tab (after Quests):
- [ ] Boxes shows one chip per tier, highest first, with a count (`Gold ×1`, `Silver ×1`) in the tier's color, and **Open all**. With no boxes it says so.
- [ ] Click a chip: a modal opens, the box shakes for about half a second, cracks, then its items fade in one at a time in their tier colors. **Close**, Esc or a click outside closes it, and the box is gone from the chips. **Open all** shows every box's items together in one reveal.
- [ ] With reduced motion on, the reveal shows the cracked box and all the items at once, with no shake or fade.
- [ ] Active effects sit at the top of the tab, above Boxes.
- [ ] Click any item's name (a consumable, a charm in the bag or a slot, the worn title): an Inspect view shows its name, tier and category, its flavor, and a plain list under **When used** / **While equipped** / **When worn**. The Magpie Charm reads `Loot boxes are 5% more likely to drop.` A disguised curse reads exactly like what it's disguised as; once identified, a crimson **Curse** list says what the curse does. **Close** returns to the tab.
- [ ] In a box reveal (titled `Gold box opened`, or `3 boxes opened` for Open all), click an item: its Inspect view opens, and **Back** returns to the reveal.
- [ ] Consumables list each stack with its name in its tier color, `×count`, and its flavor on a second line (and as the tooltip). The Hex shows as a second **Tonic of Focus** stack, with its own (slightly off) flavor.
- [ ] **Use** on the real Tonic of Focus: it leaves the list and Active effects shows `Tonic of Focus ×1.5 exp on commit · 5 left`.
- [ ] With no active quest, the Hourglass's **Use** is disabled and reads `No active quest.` beside it. Accept a quest and, within 5 seconds, it turns on.
- [ ] Crossroads Horn: a banner lists 3 quests; Take it starts that one; Pass counts one pass.
- [ ] Scroll of Identify: **Use** opens a picker with "A hidden achievement" and your other bag stacks. Pick the Hex's Tonic of Focus: a crimson "Identified" card shows Tonic of Focus struck through, then Hex of the Hasty Hand and its curse, and the stack now shows its true name. Identify the real tonic instead: the card reads `It's exactly what it looks like.` With a hidden achievement left, "A hidden achievement" names it on the card, with its hint, and **Show on Achievements** switches tabs.
- [ ] Use the disguised Hex (before identifying it): a crimson "Cursed!" card shows the disguise struck through, then the true item and its curse text, and Active effects lists the curse line in crimson.
- [ ] A box drop shows a banner in its tier colors with the loot sound; none under DND (the box still lands in the inventory).
- [ ] A curse revealed on the sheet shows only the Cursed! card (no overlay banner); one revealed by an overlay button (the disguised Hourglass on the quest pill) shows a crimson CURSED overlay banner.
- [ ] Inspect a known cursed item: the card is crimson and its subtitle reads "Cursed <tier> <category>".
- [ ] Settings lists a Loot drop sound.
- [ ] A refused action (e.g. **Use** something whose reason only just appeared, or **Equip** with every slot full) shows the reason in crimson next to the button for about 4 seconds.
- [ ] Charms heading reads `Charms (0 of 1 slots; next at Lv 5)` at level 1 (the "next at" part is gone at level 35). Empty slots show `◇ empty` and locked ones `🔒 Lv N`.
- [ ] **Equip** a Rabbit's Foot: it moves into a slot with **Unequip**; **Unequip** puts it back in the bag.
- [ ] **Equip** the Cursed Rabbit's Foot (it shows as Rabbit's Foot): a crimson "Cursed!" card shows the disguise and the true item, its slot reads `Cursed. It won't come off.` with no button, and Active effects lists its curse in crimson.
- [ ] With three plain Rabbit's Feet in the bag, **Combine** shows on that stack; clicking it leaves one Golden Rabbit's Foot. With fewer than three, **Combine** is gone.
- [ ] Title shows `None worn.` and **Change**. Pick Merger of Branches: the slot shows `“Merger of Branches”` and the header line reads `Crawler · Merger of Branches`. **Change** → None takes it off again.
- [ ] The Character tab shows a line of active effect summaries joined with ` · ` (curses in crimson) above the stats, and no line when nothing is running.
- [ ] The Quests tab's board cards end with ` · N% loot`. With `[loot] enabled = false` the loot part is gone, and the Inventory tab still works.
- [ ] Leave a picker or a reveal open for over 5 seconds: it stays put (the auto-refresh skips the tab), and the tab refreshes when it closes.
- [ ] Quit and relaunch the app, then click a button on the sheet without reloading: `The sheet is out of date. Reload the page.` shows next to it. After a reload it works.
- [ ] At about 400px wide, the two columns stack and nothing is cut off, and the modal fits.

## Real install
- [ ] First note `git config --global --get core.hooksPath` (probably unset) and keep a copy of `~/.claude/settings.json`.
- [ ] Tray **Install hooks** (a "Hooks installed" pop-up appears; or `rpg install-hooks` from a terminal). Check that `git config --global core.hooksPath` points at `...\rpg\data\git-hooks` and that `~/.claude/settings.json` has the rpg `SessionStart`/`SessionEnd` entries with your other settings intact.
- [ ] Make a real commit in a real repo: the pop-up appears. A repo with its own pre-commit hook still runs it, and a failing one still blocks the commit.
- [ ] End a real Claude Code session: `+15 exp · Claude session` appears.
- [ ] Open a real PR and wait up to `poll_minutes`: `+50 exp · PR opened`. The backfilled PRs showed 0 XP and you started at level 1.
- [ ] Quit the app, commit a few times in new repos, relaunch: one collapsed toast, at most 3 banners and a "While you were away" summary.
- [ ] **Uninstall hooks**: `core.hooksPath` is back to what it was (or unset) and the rpg entries are gone from `settings.json`, with the rest untouched.

## macOS
Do the sections above on a Mac too (taskbar and Alt+Tab mean the Dock and Cmd-Tab; Explorer means Finder; Task Manager means **System Settings → General → Login Items**). Then:
- [ ] Install from the `.dmg` per the README (quarantine cleared, app in **Applications**). It launches, a menu bar icon appears, and there's no Dock icon and no Cmd-Tab entry.
- [ ] The menu bar icon is legible in both light and dark menu bars.
- [ ] **Install hooks**, then `cat "$(git config --global core.hooksPath)/post-commit"`: `RPG_BIN` points inside `/Applications/rpg.app/Contents/MacOS/`, not at an `/AppTranslocation/` path.
- [ ] A commit in a work repo with its own `.git/hooks/*` (and in one that uses husky or a local `core.hooksPath`) behaves exactly as without rpg, apart from the pop-up.
- [ ] With `gh` signed in to the work account, a poll shows up in `rpg.log` and PRs and reviews from the work org count.
- [ ] Overlays show on every Space, over a full-screen app, and stay put in Mission Control; Cmd-` never lands on them.
- [ ] Clicking a banner or toast leaves the terminal focused (#64). The log has no "could not make non-activating" line.
- [ ] Quest pill: opening its card focuses it (you can type in it), a toast or banner showing while it's open doesn't close it, and clicking elsewhere closes it.
- [ ] **Check for updates** against a newer release installs it in place and relaunches, with hooks still working.
