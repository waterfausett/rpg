# Achievement rule format

Each achievement is one TOML file in the rules folder (tray menu, **Open rules folder**). Files load in filename order. A file that fails to parse or validate is skipped and reported; the others still load. If two files use the same `id`, the first one wins and the second is reported as a duplicate.

Timed quests use a similar format and are described in [quests.md](quests.md).

A rule says which events count (`trigger` and `filter`), what to do with them (`counter`), and what it unlocks (`tier`, or `tiers` for a series).

```toml
id = "test_pilot"
name = "Test Pilot"
trigger = ["commit"]
filter = { files_any = ["tests/**", "*_test.*", "*.test.*", "*.spec.*"] }
counter = { type = "lifetime" }
tiers = [
  { tier = "bronze", at = 10 },
  { tier = "silver", at = 100 },
  { tier = "gold", at = 500 },
]
hint = "Trust, but verify. Mostly verify."
fallback = "Another commit that touches the tests."
```

## Rule fields

Unknown fields are a load error, so a typo is reported rather than silently ignored.

| Field | Type | Required | Meaning |
| --- | --- | --- | --- |
| `id` | string | yes | Unique id: letters, digits, `_` and `-` only (no `.`, which separates ladder steps; see [Step ids](#step-ids)). Anything else is a load error. It is the stored unlock key, so don't rename it after unlocking. |
| `name` | string | yes | Shown in banners, toasts and on the character sheet. |
| `fallback` | string | yes | The announcement text. Used as is, or as the base of the LLM text when `flavor` is `llm`. |
| `trigger` | list of event kinds | yes | Which events the rule looks at (see [Event kinds](#event-kinds)). |
| `tier` | `"bronze"` / `"silver"` / `"gold"` / `"platinum"` / `"legendary"` / `"celestial"` | one of `tier`, `tiers` | A single achievement. |
| `tiers` | list of steps | one of `tier`, `tiers` | A series (ladder). Threshold counters only. See [Tiers](#tiers). |
| `at` | integer | threshold counters with `tier` | The threshold for a single threshold achievement. Not allowed with moment counters or with `tiers`. |
| `xp` | integer | no | XP for a single achievement. Defaults to the tier's XP. Not allowed with `tiers` (set `xp` per step). |
| `hint` | string | no | Shown for locked achievements on the character sheet. |
| `filter` | table | no | Conditions on the event; all of them must match. Absent means every triggering event matches. See [Filters](#filters). |
| `counter` | table | no | What to do with matching events. Defaults to `{ type = "each" }`. See [Counters](#counters). |
| `repeatable` | bool | no, default `false` | A single moment achievement can unlock again. Ignored by threshold counters, not allowed with `tiers`. |
| `cooldown_hours` | integer | no | With `repeatable`: the minimum hours between unlocks. Ignored by threshold counters, not allowed with `tiers`. |
| `flavor` | table | no, default `{ type = "static" }` | `{ type = "static" }` shows `fallback`. `{ type = "llm", prompt = "..." }` asks the configured LLM to rewrite it; `{fallback}`, `{name}` and `{context}` in the prompt are replaced. Any LLM failure falls back to `fallback`. |
| `announce` | `"banner"` / `"toast"` | no | How the unlock is announced. Overrides the tier default. A step in `tiers` may set its own. Without one, the `[announce]` section of the config decides by tier (bronze `toast`, silver, gold, platinum, legendary and celestial `banner` by default). The first time an achievement unlocks (for a ladder, its first step), it is a banner whatever this says: that's when it's news. Later unlocks use this setting. `[announce] first_banner = false` in the config turns that off. `[announce] all` in the config, if set, overrides this rule's `announce`, every step's and tier's setting, and the first-time banner. Achievements unlocked before the first-time banner existed already count as unlocked, so they don't get one. |
| `hidden` | bool | no, default `false` | Not listed on the character sheet until earned (no "???" row). |
| `share_text` | bool | no, default `false` | Allows the commit message or PR title into the LLM flavor context. Otherwise they stay in the local database only. |
| `enabled` | bool | no, default `true` | `enabled = false` turns a rule off without deleting its file. The rule still loads and is validated, and the site lists it with an "off" badge, but the engine never evaluates it (meta and skill-level rules included). Turn it back on and a threshold ladder catches up on the next matching event. |

## Event kinds

| Kind | From | Useful data |
| --- | --- | --- |
| `commit` | git hook | `message`, `hash`, `branch`, `files` (`path`, `added`, `removed`), `lines_added`, `lines_removed`, `github_repo` |
| `merge_conflict_resolved` | git hook | `hash`, `branch`, `files` (`path`), `file_count`, `github_repo` |
| `push` | git hook | `branch`, `remote`, `github_repo` |
| `pr_opened` | GitHub | `number`, `title`, `url`, `additions`, `deletions`, `created_at`, `head_branch`, `head_repo` (the repo the branch lives in, a fork's for a PR from a fork), `state` (`OPEN`, `MERGED` or `CLOSED` when the app first saw the event; events from before 0.18.5 have none of these three), `files` (`path`, `added`, `removed`; left out when the PR changes more than 100 files) |
| `pr_merged` | GitHub | as `pr_opened`, plus `merged_at` |
| `review_submitted` | GitHub | `url` (of the PR) |
| `agent_session_start` | Claude Code or another local agent's hook | `provider` (`claude`, `codex`, ...), `session_id`, `source` (`startup`, `resume`, `clear` or `compact`, when supplied), `open_sessions` |
| `agent_session_end` | Claude Code or another local agent's hook | `provider`, `session_id`, `reason` (when supplied), `session_minutes` and `resumed` |
| `quest_completed` | quest (internal) | `quest_id`, `tier`, `chain` (level reached after this completion), `multiplier`, `xp`, `quest_minutes` (from accepting it to finishing it) |
| `quest_failed` | quest (internal) | `quest_id`, `tier`, `chain_lost` (the chain level that was lost), `quest_minutes` (from accepting it to failing it) |
| `steps_daily` | Health Connect (Android app) | `date` (`YYYY-MM-DD`, local), `steps`. One event per finished day; `ts` is the last second of that day |
| `screen_daily` | usage access (Android app) | `date`, `screen_minutes` (an app in the foreground, the home screen not counted), `categories` (minutes per app category: the one each app declares, `social`, `game`, `video`, `audio`, `image`, `news`, `maps`, `productivity`, `accessibility` or `other`, unless the phone settings override it. The defaults put feeds like Reddit and YouTube in `scroll` and chat apps in `messaging`), and when known `unlocks`, `first_use` and `last_use` (hours after local midnight: `7.5` is 07:30), `mobile_mb` (mobile data sent and received, in MB) and `data_mb` (mobile and Wi-Fi together). One per finished day, like `steps_daily`, for days the usage history fully covers |
| `sleep_daily` | Health Connect (Android app) | `date` (the morning the night ended, local), `sleep_minutes` (time asleep: awake stages left out), `bedtime` (when it began, in hours after the previous midnight, so 23:30 is `23.5` and 00:30 is `24.5`), `wake` (hours after midnight), and with sleep stages `deep_minutes`, `rem_minutes`. The night's main sleep (its longest session), recorded once it has ended |
| `steps_reached` | Health Connect (Android app) | `date`, `steps` (the milestone: every full thousand, plus 7500 and 12500). Each full thousand earns `[xp] per_1000_steps`, and the day's `steps_daily` pays only the rest. Sent as soon as the phone sees the day's steps pass it, so step rules can unlock mid-walk. A day that's only recorded afterwards gets its milestones at its last second |
| `call` | call log (Android app) | `date`, `call_minutes` (rounded), `call_seconds`, `direction` (`incoming` or `outgoing`). One per call that connected, timed when it ended |
| `phone_break` | usage access (Android app) | `date`, `break_minutes`: a stretch between locking the phone and next unlocking it, at least 60 minutes, counting only one day's waking hours (07:00 to 23:00): a stretch that runs overnight counts its longest daytime part. Sent at the unlock that ends it. A stretch with the phone switched off (or out of battery) isn't a break |
| `morning` | usage access (Android app) | `date`, `first_pickup` (hours after midnight): the day's first unlock after 4 am, sent when it happens. An alarm or a glance at the lock screen isn't an unlock. Not sent when the phone was off that morning |
| `night` | usage access (Android app) | `date` (the evening it began), `late_minutes` (app use from 23:00 to 04:00), and when there was any use `last_use` (when the night's last app use ended, in hours after the evening's midnight: 00:30 is `24.5`). One per night, 04:00 to 04:00, sent at the 04:00 that ends it. Not sent when the phone was off overnight |
| `photo` | photos (Android app) | `date`. One per shot taken with the camera (saved by a camera app, or under `DCIM/`), timed when it was taken: photos within 2 seconds of the one before are one shot (a burst). Each earns `[xp] per_photo` |
| `workout` | Health Connect (Android app) | `date`, `workout` (`running`, `cycling`, `walking`, `hiking`, `swimming`, `strength`, `yoga`, `pilates`, `stretching`, `dancing`, `rowing`, `elliptical`, `hiit`, `stairs`, `climbing`, `skiing`, `snowboarding`, `martial_arts`, `racket`, `team_sport`, `golf` or `other`), `workout_minutes`, `distance_km` (only with distance access, when the session recorded some). One per exercise session, timed when it ended. Each earns `[xp] per_workout_minute` a minute |
| `device_session` | Bluetooth (Android app) | `date`, `device` (the player's tag: `car`, `headphones`, `speaker`, `watch` or `other`), `device_minutes`. One per connection of a tagged device, timed when it disconnected. No base exp |
| `visit` | Wi-Fi (Android app) | `date` (the day it began), `place` (the player's tag: `home`, `work`, `gym`, `school` or `other`), `visit_minutes`. One per stay on a tagged Wi-Fi network, timed when it began (so `hours` reads the arrival) and sent once it's over. Back on the same place within 10 minutes is one visit. No base exp |
| `battery_daily` | the battery (Android app) | `date`, `battery_min` (the lowest charge seen, in percent), `charges` (times plugged in). Sampled, not continuous: over a day the samples span 12 hours or more both are always there; otherwise `battery_min` only when 20 or less and `charges` only when 1 or more, so a filter never reads more into a partial day than it saw. One per finished day. No base exp |
| `move` | activity recognition (Android app) | `date`, `motion` (`walking`, `running`, `cycling` or `driving`, any vehicle), `move_minutes`. One per stretch the phone detected, timed when it ended. The same again within 3 minutes is one stretch. No base exp |
| `photos_daily` | photos (Android app) | `date`, `photos` (camera shots that day, bursts counted once). One per finished day, days without photos included |
| `calls_daily` | call log (Android app) | `date`, `calls` (calls that connected, either way), `call_minutes`, `missed`. One per finished day, days without calls included |

Older events may lack newer fields. A filter on a missing field never matches.

**Deprecated kinds.** Before 0.20 Claude Code sessions had their own kinds, `claude_session_start` and `claude_session_end`. They are now agent sessions with `provider = "claude"`, and those names still work anywhere a kind is named (a rule's `trigger`, a skill's `events`, a quest's `trigger` and step `kind`): they match only Claude's sessions, as `agent_session_end` with `filter = { provider = "claude" }` would. Name `agent_session_end` instead to count every agent. A list that names both counts every agent. Stored Claude sessions were rewritten as agent sessions on upgrade; nothing earned changes.

Every session end needs a start: an end with no start since the session's last end (or none at all) is dropped before rules see it, with a line in `rpg.log`.

`merge_conflict_resolved` fires alongside the `commit` event, on the commit that concludes a `git merge` (or a `git pull` that merges) which stopped on conflicts. `files` lists the paths git reported as conflicted. It earns no base exp of its own: the commit already did. It doesn't fire for a clean merge, an aborted merge, a fast-forward or `git pull --rebase`, or conflicts during a rebase, cherry-pick, revert or `git stash pop`. A conflict git's `rerere` resolved from a recorded resolution still counts.

## Filters

All filters are optional, and every one given must match. Times are local. Regexes are case-insensitive. Globs use the same syntax as skills.

A filter that can never match one of the rule's `trigger` kinds is a load error (for example `message` on `review_submitted`). Two filters are exempt: `branch` and `lines` load with any trigger kinds and simply never match the kinds they don't apply to. The "Kinds" column lists where each filter can match; "any" means every kind.

| Filter | Type | Kinds | Matches when |
| --- | --- | --- | --- |
| `message` | regex | `commit` | the commit message matches |
| `title` | regex | `pr_opened`, `pr_merged` | the PR title matches |
| `hash` | regex | `commit` | the full commit hash matches |
| `hash_palindrome` | integer N | `commit` | the first N hash characters read the same backwards |
| `branch` | list of globs | `commit`, `merge_conflict_resolved`, `push` (never matches other kinds) | the branch matches one glob. A glob starting with `!` excludes instead: the branch must match none of those and, if there are any plain globs, one of them (`["!main", "!master"]` is any other branch) |
| `repo` | list of globs | any | the repo matches one glob (local path with `/` separators for git events, `owner/name` for GitHub events) |
| `files_any` | list of globs | `commit`, `pr_opened`, `pr_merged` | at least one changed file matches |
| `files_only` | list of globs | `commit`, `pr_opened`, `pr_merged` | there is at least one file and every one matches |
| `min_files` / `max_files` | integer | `commit`, `pr_opened`, `pr_merged` | the number of changed files is within the bound |
| `min_extensions` | integer | `commit`, `pr_opened`, `pr_merged` | the changed files have at least this many distinct extensions |
| `lines` | `{ min, max, min_delete_ratio }` | `commit`, `pr_opened`, `pr_merged` (never matches other kinds) | lines added plus removed is within `min`..`max`, and removed / total is at least `min_delete_ratio` (needs at least one line). Events without line counts never match. |
| `message_length` | `{ min, max }` | `commit` | the message's character count is within the range |
| `weekdays` | list of `"mon"`..`"sun"` | any | the local weekday is listed |
| `hours` | `{ start, end }` (0 to 24) | any | the local hour is in `start`..`end`, end exclusive. It may wrap midnight (`{ start = 22, end = 4 }`). |
| `time` | `"HH:MM"` | any | the local time is exactly that minute |
| `dates` | list of `"MM-DD"` | any | the local date is listed (`"02-29"` is allowed) |
| `pr_open_minutes` | `{ min, max }` | `pr_merged` | merged minus created, in minutes, is within the range |
| `provider` | string | `agent_session_start`, `agent_session_end` | exact provider id, e.g. `"codex"` |
| `session_minutes` | `{ min, max }` | `agent_session_end` | the session length is within the range (only for sessions with a known start). A resumed session is timed from its latest resume; compacting doesn't restart the clock |
| `resumed` | `true` or `false` | `agent_session_end` | the session was resumed at some point (`claude --resume`, or an app restoring it) or not (only for sessions with a known start) |
| `open_sessions` | `{ min }` | `agent_session_start` | at least this many agent sessions are open, of any provider, this one included (a start older than 12 hours with no end doesn't count) |
| `steps` | `{ min, max }` | `steps_daily`, `steps_reached` | the day's step total (or the milestone reached) is within the range |
| `screen_minutes`, `unlocks`, `first_use`, `data_mb`, `mobile_mb` | `{ min, max }` | `screen_daily` | that field is within the range. `first_use` is hours after midnight. A day without use has none, so it never matches it; nor does a day Android reported no data use for |
| `last_use` | `{ min, max }` | `screen_daily`, `night` | that field is within the range: hours after midnight (a `night`'s counts past 24 after midnight). A day or night without use has none, so it never matches |
| `category_minutes` | table of `{ min, max }` by category | `screen_daily` | every listed category's minutes are within its range; a category with no use that day is 0 (`category_minutes = { social = { max = 30 } }`) |
| `calls` | `{ min, max }` | `calls_daily` | that field is within the range |
| `call_minutes` | `{ min, max }` | `calls_daily`, `call` | the day's call time, or one call's length, is within the range |
| `call_seconds` | `{ min, max }` | `call` | the call's length in seconds is within the range (`{ max = 9 }` is a pocket dial) |
| `missed` | `{ min, max }` | `calls_daily` | the day's missed calls are within the range |
| `break_minutes` | `{ min, max }` | `phone_break` | that field is within the range |
| `first_pickup` | `{ min, max }` | `morning` | that field is within the range (`{ min = 9 }` is "no unlock before 9 am") |
| `photos` | `{ min, max }` | `photos_daily` | that field is within the range |
| `workout_minutes`, `distance_km` | `{ min, max }` | `workout` | that field is within the range. A workout without a recorded distance never matches `distance_km` |
| `device_minutes` | `{ min, max }` | `device_session` | how long the device was connected is within the range |
| `device` | list of globs | `device_session` | the device's tag matches one of the globs (`device = ["car"]`) |
| `visit_minutes` | `{ min, max }` | `visit` | how long the visit lasted is within the range |
| `place` | list of globs | `visit` | the place's tag matches one of the globs (`place = ["work"]`) |
| `move_minutes` | `{ min, max }` | `move` | how long the stretch lasted is within the range |
| `motion` | list of globs | `move` | the way of moving matches one of the globs (`motion = ["walking"]`) |
| `battery_min`, `charges` | `{ min, max }` | `battery_daily` | that field is within the range (a field the day doesn't have never matches; see `battery_daily`) |
| `workout` | list of globs | `workout` | the workout type matches one of the globs (`workout = ["running"]`) |
| `late_minutes` | `{ min, max }` | `night` | that field is within the range (`{ max = 0 }` is "no use after 11 pm") |
| `sleep_minutes`, `bedtime`, `wake` | `{ min, max }` | `sleep_daily` | that field is within the range (`bedtime = { max = 23 }` is "asleep by 11 pm") |
| `chain` | `{ min, max }` | `quest_completed` | the chain level reached is within the range |
| `quest` | list of globs | `quest_completed`, `quest_failed` | the quest id matches one of the globs |
| `quest_minutes` | `{ min, max }` | `quest_completed`, `quest_failed` | the minutes from accepting the quest to finishing or failing it are within the range (`{ max = 59 }` on `quest_failed` is a quest blown within the hour) |
| `not` | a filter table | as its inner filters | the inner filter does **not** match. It takes the same fields as `filter` (`not = { files_any = ["tests/*"] }` is "touches no tests") and is checked against the trigger kinds the same way. An event missing a field the inner filter reads matches neither: "touches no tests" never matches an event without a file list. |

The `files` filters (`files_any`, `files_only`, `min_files`, `max_files`, `min_extensions`) never match an event that has no file list. PR events only have one when GitHub returned every file (100 or fewer), and the list is what the PR held when the app first saw it: at the first poll after it opened for `pr_opened`, and after it merged for `pr_merged`.

## Counters

`counter = { type = "...", ... }`. There are two families.

**Moment counters** look at the current event (and its history) and unlock a single achievement. They take `tier`, not `tiers`, and never `at` at the top level. `repeatable` and `cooldown_hours` apply to them.

**Threshold counters** compute a running value and unlock each step whose `at` it has reached and that isn't unlocked yet. They take `tier` plus `at`, or `tiers`. They count all stored events of the rule's `trigger` kinds that match its filter, imported history (backfill) included. A step that is already reached when the rule is added unlocks on the next matching event. Each step unlocks once; `repeatable` and `cooldown_hours` don't apply.

### Moment counters

| Type | Parameters | Fires when |
| --- | --- | --- |
| `each` | | any matching event (the default) |
| `per_day` | `at` | the number of matching events today reaches exactly `at` (once per day) |
| `per_key` | `key`, `at` | the number of matching events in this repo with this event's `data[key]` reaches exactly `at` (once per key). `key` is one top-level string field, like `"branch"`; an event without it never fires. The repo is the GitHub repo when the event has one, so worktrees count together. |
| `run` | `at` | the last `at` events of this kind in this repo all matched, and the one before them didn't (once per run) |
| `combo` | `kinds`, `within_minutes` | events of each kind in `kinds` happened in order within the window, in the same GitHub repo, ending with this event. The last kind must be one of the `trigger` kinds. |
| `gap_days` | `min`, `scope` (`"ever"` / `"repo"`) | a matching event at least `min` days after the previous matching event (in this repo, or anywhere). The very first one doesn't count. Worktrees and clones of one GitHub repo are the same repo |
| `first` | `scope` (`"ever"` / `"repo"` / `"year"`) | the first event of this kind ever, in this repo, or in this calendar year. Worktrees and clones of one GitHub repo are the same repo |
| `personal_record` | `metric` (`"prs_merged_per_day"` / `"commits_per_day"` / `"pr_deletions"` / `"conflict_files"`) | this event beats the stored record. The first value only seeds the record. `conflict_files` is the number of conflicted files in one `merge_conflict_resolved`. |
| `file_age` | `min_years` | the commit touches a file last changed at least `min_years` ago |
| `month_every_day` | | the first matching event on the last day of a month in which every day had a matching event |

```toml
# each
id = "night_shift"
name = "Night Shift"
tier = "bronze"
trigger = ["commit"]
filter = { hours = { start = 0, end = 4 } }
repeatable = true
cooldown_hours = 168
fallback = "A commit between midnight and four in the morning."
```

```toml
# per_day
id = "hat_trick"
name = "Hat Trick"
tier = "bronze"
trigger = ["pr_merged"]
counter = { type = "per_day", at = 3 }
repeatable = true
fallback = "Three pull requests merged in one day."
```

```toml
# per_key
id = "recurring_nightmare"
name = "Recurring Nightmare"
tier = "silver"
trigger = ["merge_conflict_resolved"]
filter = { branch = ["!main", "!master", "!HEAD"] }
counter = { type = "per_key", key = "branch", at = 3 }
repeatable = true
fallback = "Three merge conflicts resolved on the same branch."
```

```toml
# run
id = "wip_wip_wip"
name = "WIP WIP WIP"
tier = "bronze"
trigger = ["commit"]
filter = { message = '\bwip\b' }
counter = { type = "run", at = 5 }
fallback = "Five work-in-progress commits in a row."
```

```toml
# combo
id = "ship_it"
name = "Ship It"
tier = "silver"
trigger = ["pr_opened"]
counter = { type = "combo", kinds = ["commit", "push", "pr_opened"], within_minutes = 15 }
fallback = "Commit, push and pull request in fifteen minutes."
```

```toml
# gap_days
id = "the_return"
name = "The Return"
tier = "bronze"
trigger = ["commit"]
counter = { type = "gap_days", min = 30, scope = "repo" }
fallback = "Back in a repo after a month away."
```

```toml
# first
id = "new_year"
name = "New Year, New Commits"
tier = "bronze"
trigger = ["commit"]
counter = { type = "first", scope = "year" }
repeatable = true
fallback = "The first commit of the year."
```

```toml
# personal_record
id = "personal_best"
name = "Personal Best"
tier = "gold"
trigger = ["pr_merged"]
counter = { type = "personal_record", metric = "prs_merged_per_day" }
repeatable = true
fallback = "A new record for pull requests merged in one day."
```

```toml
# file_age
id = "archaeologist"
name = "Archaeologist"
tier = "bronze"
xp = 500
trigger = ["commit"]
counter = { type = "file_age", min_years = 5 }
fallback = "You modified a file nobody has touched in over five years."
```

```toml
# month_every_day
id = "full_calendar"
name = "Full Calendar"
tier = "gold"
trigger = ["commit"]
counter = { type = "month_every_day" }
repeatable = true
fallback = "A commit on every day of the month."
```

### Threshold counters

| Type | Parameters | Value |
| --- | --- | --- |
| `lifetime` | optional `sum = "<data field>"` or `distinct = "repo"` / `"workout"` / `"place"` / `"motion"` (not both) | the number of matching events; with `sum`, the total of that numeric data field (missing counts as 0, rounded down); with `distinct = "repo"`, the number of distinct repos (an event's `github_repo` when it has one, so clones and worktrees of one GitHub repo count once; otherwise its local path); with `distinct = "workout"`, `"place"` or `"motion"`, the number of different workout types, place tags or ways of moving |
| `streak_days` | | consecutive local days with a matching event, ending today |
| `meta` | `of = "distinct_unlocks"` / `"same_unlock"` | counts of your own unlocks, leaving out this rule's own. `distinct_unlocks`: the number of different achievements unlocked, where a ladder (or a skill ladder) counts once whatever its steps. `same_unlock`: the most times any one single (non-ladder) achievement was unlocked. Meta rules run after the other rules for the same event, so they count that event's unlocks. |
| `skill_level` | | per skill: on every triggering event, each skill's current level is worked out from its stored skill exp (on the `[skill_levels]` curve), and every step with `at` at or below that level that isn't unlocked yet unlocks for that skill. So a skill already past a step (say, levelled while the rule was off) catches up on the next triggering event, whether or not that event levels anything. Each skill gets its own steps (see [Step ids](#step-ids)), named e.g. "Skill Master: Rust (Bronze)". A new skill file gets its steps automatically. It has no single progress value. |

```toml
# lifetime, with sum
id = "demolition_crew"
name = "Demolition Crew"
trigger = ["commit"]
counter = { type = "lifetime", sum = "lines_removed" }
tiers = [
  { tier = "bronze", at = 1000 },
  { tier = "silver", at = 10000 },
  { tier = "gold", at = 100000 },
]
fallback = "A lot of code, removed."
```

```toml
# streak_days, single tier
id = "week_streak"
name = "Seven Days"
tier = "silver"
at = 7
trigger = ["commit"]
counter = { type = "streak_days" }
fallback = "Seven days in a row with a commit."
```

```toml
# meta
id = "achievement_hunter"
name = "Achievement Hunter"
trigger = ["commit", "merge_conflict_resolved", "push", "pr_opened", "pr_merged", "review_submitted", "agent_session_end"]
counter = { type = "meta", of = "distinct_unlocks" }
tiers = [
  { tier = "silver", at = 25 },
  { tier = "gold", at = 50 },
]
fallback = "Many achievements, collected."
```

```toml
# skill_level
id = "skill_master"
name = "Skill Master"
trigger = ["commit", "pr_merged", "review_submitted", "agent_session_end"]
counter = { type = "skill_level" }
tiers = [
  { tier = "bronze", at = 5 },
  { tier = "silver", at = 10 },
  { tier = "gold", at = 20 },
]
fallback = "A skill, levelled."
```

A threshold rule only runs on its `trigger` kinds, so a `meta` rule should list every kind that can unlock achievements, and a `skill_level` rule every kind a skill earns exp on (the starter skills earn on `commit`, `pr_merged`, `review_submitted` and `agent_session_end`).

## Tiers

| Tier | Default XP |
| --- | --- |
| `bronze` | 250 |
| `silver` | 500 |
| `gold` | 1,000 |
| `platinum` | 2,000 |
| `legendary` | 4,000 |
| `celestial` | 8,000 |

A single achievement sets `tier` (and `xp` to override the default). A series sets `tiers`, a list of steps:

| Step field | Type | Required | Meaning |
| --- | --- | --- | --- |
| `tier` | tier | yes | Each tier at most once per ladder, so a ladder has at most four steps. |
| `at` | integer | yes | The threshold. Must be strictly increasing from step to step. |
| `xp` | integer | no | Defaults to the tier's XP. |
| `announce` | `"banner"` / `"toast"` | no | Overrides the rule's `announce` for this step. The ladder's first unlocked step is a banner anyway, unless `[announce] first_banner = false` (see `announce` above). |

Each step is its own unlock, shown as e.g. "Committed (Silver)". One event can cross more than one step; each crossed step unlocks.

### Step ids

The stored unlock key is:

- `<id>` for a single achievement,
- `<id>.<tier>` for a ladder step (e.g. `committed.silver`),
- `<id>.<skill_id>.<tier>` for a `skill_level` step (e.g. `skill_master.rust.bronze`), with or without `tiers`.

**Warning:** because the key comes from the tier, changing a step's tier makes it a new step, which unlocks again (and gives its XP again). Changing a step's `at` or `xp` is safe. Renaming a rule's `id` likewise makes all of its achievements new.
