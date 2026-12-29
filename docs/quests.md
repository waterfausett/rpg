# Quests

Quests are timed challenges. Something you just did (a commit, a PR) can raise an **offer**: a crimson banner with **Accept** and **Pass**. If you accept, a timer pill sits in the bottom-right corner while you race to finish the steps. Finishing pays exp times a chain multiplier and grows the chain. Failing breaks the chain and goes on your record. There is no exp loss.

Quest files are TOML, like rules. This page is the format reference. For the event kinds and filters, see [rules.md](rules.md).

## How a quest runs

- An offer comes only from a **live** event: not backfill, not part of the startup "while you were away" batch, and not older than 5 minutes (for a GitHub event, `poll_minutes` + 5 minutes, since the poll finds it late). Never while Do not disturb is on or quests are off.
- A quest with a GitHub step (`pr_opened`, `pr_merged`, `review_submitted`) is never offered while `[github] enabled = false`. With `same = "repo"` or `"branch"`, it is also not offered for a trigger in a repo with no GitHub remote, since its PR events could never match.
- A quest with `unless_open_pr = true` is not offered when the trigger's GitHub repo and branch already have an open PR of yours. The app polls GitHub right before showing such an offer, so it appears a second or two after the trigger; if the poll takes over 10 seconds or fails, the offer goes by the last one that worked. A poll sees your 30 most recently updated PRs. If a poll later finds a PR that was opened before the trigger, a waiting offer is withdrawn (not a pass), and an accepted quest whose `pr_opened` step is still open is called off: no failure, and the chain is kept. A trigger in a repo with no GitHub remote, or before the first poll, is never held back.
- At most one offer or active quest exists at a time.
- For one event, the quests whose `trigger` and `filter` match, whose own `cooldown_hours` and the global `min_gap_minutes` have passed, each roll their own `chance`, so file order doesn't matter. If more than one hits, one of those is picked at random and offered. Keep `chance` low on quests triggered by commits: every commit rolls.
- **Accept** starts the deadline at that moment and resets the pass count. **Pass**, or letting the offer run out (`offer_seconds`), counts as a pass. After `max_passes` passes in a row the chain resets.
- Steps are done in order. A step is credited by an event of its `kind` that matches its `filter`, with a time between the trigger and the deadline, and only after the previous step is complete. It needs `count` such events. Deadlines go by **event time**: a PR merged at 0:58 counts even if the poll finds it at 1:03.
- The clock starts at **Accept**, but what you did between the trigger and accepting counts too. If that was everything, accepting completes the quest on the spot.
- **Completed:** the reward is `floor(exp * multiplier)`, then the chain goes up one. A `quest_completed` event is recorded.
- **Failed:** the deadline passed with steps left. The chain resets and a `quest_failed` event is recorded. A GitHub event that shows up later does not revive it.
- If a step still open at the deadline needs a GitHub event (`pr_opened`, `pr_merged`, `review_submitted`) and GitHub is enabled, the app polls GitHub right away. The pill reads "checking GitHub..." until a poll that started after the deadline is processed (at most about 30 seconds; a poll already running then doesn't count, since it may have fetched too early), then the quest is resolved.
- Quests survive a restart. Hook events written while the app was closed are processed with their own timestamps, so they can still complete steps before the deadline. An offer that is showing when the app quits is dropped and is not a pass.
- Turning quests off (config or the tray **Quests** item) while one is active ends it quietly: no failure, no event, and the chain is kept.
- Do not disturb during an active quest: the pill and timer stay. It only stops new offers.

**Chain math:** the chain level `n` is the number of completions in a row (0 after a reset). The multiplier is `min(1 + chain_step * n, chain_max)`.

## Where quest files live

`<config>/rules/quests/`. Starter quests are seeded like starter rules: a starter added by a later version is copied in on upgrade, one you delete stays deleted (tracked in `<data>/seeded-quests.txt`), a copy you haven't edited is updated when its starter changes (`<data>/seeded-quests.hashes`), any other existing file is never overwritten, and a folder with no `*.toml` file is reseeded in full. The folder is reloaded when files change. Tray **Open rules folder** opens `rules/`, and `quests/` is inside it. As with rules: files load in filename order, unknown fields are errors, a bad file is skipped with a line in `rpg.log`, and on a duplicate `id` the first file wins.

## File format

```toml
id = "ship_it_speedrun"
name = "Ship It (Speedrun)"
tier = "gold"
trigger = ["commit"]
filter = { }                 # optional, rule filter syntax
chance = 0.04
cooldown_hours = 24
minutes = 15
same = "repo"
unless_open_pr = true
steps = [
  { kind = "push" },
  { kind = "pr_opened" },
]
hint = "Commit, push, PR. Go."
fallback = "You committed. Bold. Now finish the job before your nerve runs out."
```

| Field | Type | Required | Meaning |
| --- | --- | --- | --- |
| `id` | string | yes | Unique. Letters, digits, `_` and `-` only. |
| `name` | string | yes | Shown on the offer, the pill and the sheet. |
| `tier` | string | yes | `bronze`, `silver`, `gold`, `platinum`, `legendary` or `celestial`. Drives the default exp and the look of the banner. |
| `trigger` | list of kinds | yes | Event kinds that can raise the offer. Not empty, and never `quest_completed` or `quest_failed`. |
| `filter` | table | no | Which trigger events count. Same filters as rules; it must be able to match every `trigger` kind. |
| `chance` | number | yes | Probability that a matching live event raises the offer, rolled per event and per quest. Above 0, at most 1. |
| `cooldown_hours` | integer | no, default 0 | Minimum hours between offers of this quest. |
| `minutes` | integer | yes | Time limit after accepting. At least 1. |
| `same` | string | no | Ties the steps to the triggering event. See below. |
| `unless_open_pr` | bool | no, default `false` | Don't offer when the trigger's repo and branch already have an open PR (see above). Only for a `trigger` made of kinds with a branch: `commit`, `merge_conflict_resolved` and `push`. Ship It (Speedrun) sets it, since its PR step can't be done on a branch that already has one. |
| `steps` | list of tables | yes | The goal. At least one step. |
| `xp` | integer | no | Reward before the multiplier. Defaults to half the tier's achievement exp: 125 / 250 / 500 / 1,000 / 2,000 / 4,000. |
| `hint` | string | no | Shown on the character sheet's quest board. |
| `fallback` | string | yes | The offer text. |
| `flavor` | table | no | Same as rules: `{ type = "llm", prompt = "..." }`, with `{fallback}`, `{name}` and `{context}` substituted. The default is static. The offer clock starts once the text is resolved and shown. |
| `enabled` | bool | no, default `true` | `false` keeps the file but never offers it. |

### Steps

| Field | Type | Required | Meaning |
| --- | --- | --- | --- |
| `kind` | string | yes | Event kind to count. Any kind except `quest_completed` and `quest_failed`. The deprecated `claude_session_start` and `claude_session_end` count only Claude's agent sessions (see [rules](rules.md#event-kinds)). |
| `filter` | table | no | Which events of that kind count. It must be able to match `kind` (for example `message` is rejected on `push`). |
| `count` | integer | no, default 1 | How many matching events the step needs. At least 1. |
| `label` | string | no | Shown on the pill's card. Defaults by kind: Commit, Resolve a merge conflict, Push, Open a PR, Merge a PR, Review a PR, Start an agent session, Finish an agent session (Start a Claude session and Finish a Claude session for the deprecated kinds). When `count` is above 1, ` ×<count>` is appended. |

Unknown fields in a step are errors too.

### `same`

Binds the steps to the event that triggered the offer:

- `"repo"`: the step event must be in the same repo (the GitHub repo when both have one, compared ignoring case, otherwise the local repo path).
- `"branch"`: the same repo and the same branch. PR events have no `branch` (their `head_branch` is not used here), so a quest with a PR step (`pr_opened`, `pr_merged`, `review_submitted`) can't use it (use `"repo"`).
- `"pr"`: the same pull request, matched on the PR url. It needs a `trigger` made only of `pr_opened`, `pr_merged` and `review_submitted`.

The offer, the pill's card and the character sheet name the PR, repo or branch that counts.

A `"pr"` quest with a `pr_merged` step can't be won once that PR has merged, and GitHub events arrive up to `poll_minutes` late. So it is never offered for a PR known to have merged. A merge while the offer is up counts, like any other step. If that merge doesn't match the step's `filter`, a waiting offer is withdrawn (not a pass), and a quest you accepted before the poll found the merge is called off: no failure is recorded and the chain is kept.

## Examples

A plain count:

```toml
id = "hot_streak"
name = "Hot Streak"
tier = "bronze"
trigger = ["commit"]
chance = 0.05
cooldown_hours = 12
minutes = 30
steps = [{ kind = "commit", count = 4 }]
hint = "Four commits in half an hour."
fallback = "Momentum. Keep it going: four more commits in half an hour."
```

Tied to a PR, with a custom label:

```toml
id = "land_the_plane"
name = "Land the Plane"
tier = "gold"
trigger = ["pr_opened"]
chance = 0.10
cooldown_hours = 24
minutes = 120
same = "pr"
steps = [{ kind = "pr_merged", label = "Get it merged" }]
fallback = "A PR sits open, circling the airfield. Merge it within two hours."
```

The seven starters (in `crates/rpg-core/assets/quests/`) are Hot Streak (bronze), Mop-Up Duty (silver), Review Bounty (silver), Ship It (Speedrun) (gold), Land the Plane (gold), Trust Issues (gold) and Friday Gambit (legendary). Trust Issues is offered for a PR that changes code but no tests, using a `not` filter, and completes when that PR merges with tests in it.

## `[quests]` config

```toml
# Timed quests, offered after things you do. false turns them off (an active quest ends quietly).
[quests]
enabled = true
offer_seconds = 60       # how long an offer waits for Accept
max_passes = 3           # passes (or ignored offers) in a row that break the chain
chain_step = 0.5         # multiplier gained per completion: x1, x1.5, x2, ...
chain_max = 5.0          # multiplier cap
min_gap_minutes = 30     # min time between any two offers
```

The tray **Quests** check item and the Settings window's Quests section turn quests off or on and save the choice to `enabled`, like Mute and Do not disturb. The Quests section also edits the other values above (offer window ≥ 10 s, passes ≥ 1, chain bonus > 0, chain cap ≥ 1, minimum gap ≥ 0 min). Changes apply without a restart.

## Events and achievements

Resolving a quest records `quest_completed` (`quest_id`, `tier`, `chain`, `multiplier`, `xp`) or `quest_failed` (`quest_id`, `tier`, `chain_lost`), and rules run on them in the same transaction. They earn no base exp and never trigger quests. Rules can use the `chain = { min, max }` filter (`quest_completed`) and `quest = [globs]` (both). The starter achievements are Quest Giver's Pet (10 / 50 / 200 completions), Chain Gang (reaching a chain of 5, once per run) and Fumble (three failures in one day).

The character sheet has a Quests tab (with quests off it only says so): current and best chain, completions and failures, a log of resolved quests and a board of every loaded quest.
