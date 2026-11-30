//! Per-event cost with a large stored history. Ignored by default; run with
//! `cargo test -p rpg-core --release --test perf -- --ignored --nocapture`.

use chrono::{DateTime, Duration, FixedOffset, Utc};
use rpg_core::config::Config;
use rpg_core::counters;
use rpg_core::engine;
use rpg_core::event::{Event, EventKind, Source};
use rpg_core::rules::{self, Rules};
use rpg_core::store::Store;
use serde_json::json;
use std::path::Path;
use std::time::Instant;

/// Stored commits before the timed events.
const HISTORY: usize = 20_000;
/// Timed events.
const TIMED: usize = 50;
/// The acceptance bound for the mean per-event time (release build).
const BUDGET_MS: f64 = 50.0;

fn starter() -> Rules {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/rules");
    let (rules, errors) = rules::load_dir(&dir);
    assert!(errors.is_empty(), "starter rules failed to load: {errors:?}");
    rules
}

/// A commit `i` minutes-ish into the history. Weekdays only, so `on_a_roll` stays below its top
/// step; 30 repos, so `frequent_flyer` does too; few lines removed, so `lumberjack` does too.
/// `tagged` commits match the filtered ladders (tests, ticket, typo), so they recompute.
fn commit(i: usize, start: DateTime<Utc>, tagged: bool) -> Event {
    // About 15 commits per weekday.
    let day = i / 15;
    let week = day / 5;
    let ts = start + Duration::days((week * 7 + day % 5) as i64) + Duration::minutes(((i % 15) * 30) as i64);
    let repo = format!("/src/repo{}", i % 30);
    let (message, files) = if tagged {
        ("fix typo in #12 wip", json!([{ "path": "tests/a_test.rs" }]))
    } else {
        ("refactor the widget", json!([{ "path": "src/widget.rs" }]))
    };
    let mut e = Event::new(
        EventKind::Commit,
        Source::Git,
        Some(repo),
        json!({
            "hash": format!("{i:040x}"),
            "message": message,
            "branch": format!("feature-{}", i % 400),
            "files": files,
            "lines_added": 3,
            "lines_removed": 1,
            "github_repo": format!("me/repo{}", i % 30),
        }),
    );
    e.ts = ts;
    e
}

#[test]
#[ignore = "benchmark: run with --release -- --ignored"]
fn per_event_cost_is_flat_at_20k_commits() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("rpg.db")).unwrap();
    let rules = starter();
    let cfg = Config::default();
    let tz = FixedOffset::east_opt(0).unwrap();
    let start = DateTime::parse_from_rfc3339("2020-01-06T09:00:00Z").unwrap().with_timezone(&Utc);

    // Stored directly: rules see the history but nothing is unlocked yet.
    store.begin_tx().unwrap();
    for i in 0..HISTORY {
        store.insert_event(&commit(i, start, false)).unwrap();
    }
    store.commit_tx().unwrap();

    // The first event catches up on everything the history earned (and fills any caches).
    let t = Instant::now();
    engine::process(&store, &rules, &cfg, &commit(HISTORY, start, true), &[], tz).unwrap();
    println!("first event: {:.1} ms", t.elapsed().as_secs_f64() * 1e3);

    let t = Instant::now();
    for i in 1..=TIMED {
        engine::process(&store, &rules, &cfg, &commit(HISTORY + i, start, i % 2 == 0), &[], tz).unwrap();
    }
    let per_event = t.elapsed().as_secs_f64() * 1e3 / TIMED as f64;
    println!("per event at {HISTORY} commits: {per_event:.1} ms");

    // What `/api/achievements` does on each poll. The first poll may build tallies for rules the
    // engine hasn't evaluated yet; later polls only read what was stored since.
    let sweep = || {
        let t = Instant::now();
        for r in &rules.list {
            counters::progress(r, &store, tz).unwrap();
        }
        t.elapsed().as_secs_f64() * 1e3
    };
    println!("progress for every rule, first poll: {:.1} ms", sweep());
    engine::process(&store, &rules, &cfg, &commit(HISTORY + TIMED + 1, start, true), &[], tz).unwrap();
    let all_progress = sweep();
    println!("progress for every rule, next poll: {all_progress:.1} ms");

    assert!(per_event < BUDGET_MS, "per-event cost {per_event:.1} ms is over {BUDGET_MS} ms");
    assert!(all_progress < BUDGET_MS, "progress for every rule took {all_progress:.1} ms, over {BUDGET_MS} ms");
}
