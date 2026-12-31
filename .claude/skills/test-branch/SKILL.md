---
name: test-branch
description: Use when the user wants to try this branch's build of rpg by hand (run, start or relaunch "the test version", check the character sheet, click through a feature), or to seed data for that. Runs the worktree's rpg-app against a copy of the real data so the real database is never touched. Windows.
---

# Test a branch build of rpg

A branch can migrate the database past what the installed release reads, so never point a branch build at the real data (`%APPDATA%\rpg`). Run it against a per-branch copy, `%LOCALAPPDATA%\rpg-test-<branch>`, via `RPG_HOME`.

## Run it

From the worktree, run `.claude/skills/test-branch/test-branch.ps1` through the PowerShell tool:

| Want | Command |
|---|---|
| Start, or restart after a reboot | `test-branch.ps1` |
| Start over from the real data | `test-branch.ps1 -Fresh` |
| Seed test data | `test-branch.ps1 -Seed <file.sql>` |
| Stop the test app | `test-branch.ps1 -Stop` |
| Skip the build | add `-NoBuild` |

The script:
- builds `rpg-app`;
- stops every running `rpg-app`, because the installed one shares the sheet's port;
- copies config and `rpg.db` on first use only, so test state survives restarts;
- launches with `RPG_HOME`, waits for the sheet, and opens it.

## Seeding

Write the SQL to the scratchpad, then pass it with `-Seed`. The script launches once so the branch's migrations run, stops the app, runs the SQL with `sqlite3`, and relaunches. Never write to the database while the app is running.

- Read the branch's schema (`*/db.rs`, migrations) and asset ids (`crates/rpg-core/assets/`) for table names and ids. Don't guess them.
- After launching, check what you seeded through the sheet's GET API (e.g. `Invoke-WebRequest http://127.0.0.1:47474/api/...`).
- Feature-specific seeding notes may be in `docs/manual-checklist.md`.

## Tell the user

- It is a copy: their real progress is untouched, and nothing done here carries back.
- Their git and Claude hooks still feed the **real** data dir. New commits show up in the installed app later, not in the test copy.
- Don't tick **Start at login** in the test app's tray. That would point login autostart at the branch build.
- When they're done: quit the test app from the tray (or `-Stop`) and start their normal app. The test home can be deleted.

Never run `install-hooks` or `uninstall-hooks` with `RPG_HOME` set to the test home: hooks are global and would be re-pointed at the copy.
