//! The phone's game: rpg-core's store, rules and config under the app's data folder, fed one
//! `steps_daily`, `screen_daily` and `calls_daily` event per finished day (each when its access
//! is granted). No Tauri here, so it is tested on any platform.
use anyhow::{Context, Result};
use chrono::{FixedOffset, NaiveDate, NaiveTime, TimeZone, Utc};
use include_dir::{include_dir, Dir};
use rpg_core::config::Config;
use rpg_core::engine;
use rpg_core::event::{Event, EventKind, Source};
use rpg_core::paths::Paths;
use rpg_core::rules::{self, Counter, Rule, Rules};
use rpg_core::store::Store;
use rpg_core::xp;
use serde::Serialize;
use std::collections::BTreeSet;
use std::path::Path;
use tauri_plugin_phone::{DailyData, DayCalls, DayScreen, DaySteps};

use crate::settings::{ScreenSummary, Settings};

/// The event kinds the phone records.
pub const PHONE_KINDS: [EventKind; 3] = [EventKind::StepsDaily, EventKind::ScreenDaily, EventKind::CallsDaily];

/// Phone starter achievements. The desktop's git and GitHub rules are not seeded here.
static STARTER_RULES: Dir = include_dir!("$CARGO_MANIFEST_DIR/rules");

/// Sample steps for the week before today, yesterday first (debug "add test steps"): a
/// five-day 10k streak up to yesterday, a lazy day before it, and a 10k day before that.
pub const TEST_WEEK: [u64; 7] = [12_400, 10_300, 11_050, 10_000, 15_300, 4_200, 10_900];

pub struct Game {
    store: Store,
    rules: Rules,
    cfg: Config,
    settings: Settings,
    rule_errors: Vec<String>,
}

#[derive(Debug, Serialize, Default)]
pub struct SyncReport {
    /// Finished days this sync recorded anything for.
    pub new_days: u32,
    pub xp: u64,
    pub unlocks: Vec<UnlockView>,
    pub level_ups: Vec<u32>,
    /// Today so far (not recorded until the day is over). Screen and call time are left out
    /// without their access.
    pub today_steps: u64,
    pub today_screen_minutes: Option<u64>,
    pub today_call_minutes: Option<u64>,
}

#[derive(Debug, Serialize, Clone)]
pub struct UnlockView {
    pub name: String,
    pub title: String,
    pub tier: String,
    pub xp: u64,
    pub text: String,
}

#[derive(Debug, Serialize)]
pub struct Sheet {
    pub name: String,
    pub level: u32,
    pub total_xp: u64,
    /// Exp into the current level, and the exp the level takes.
    pub level_xp: u64,
    pub level_need: u64,
    pub days_recorded: u32,
    pub achievements: Vec<AchievementView>,
    pub recent: Vec<RecentUnlock>,
    pub rule_errors: Vec<String>,
}

#[derive(Debug, Serialize)]
pub struct AchievementView {
    pub id: String,
    pub name: String,
    pub hint: Option<String>,
    pub tiers: Vec<TierView>,
    /// The counter's current value (days, steps or streak length), when it has one.
    pub progress: Option<u64>,
    pub unit: &'static str,
}

#[derive(Debug, Serialize)]
pub struct TierView {
    pub tier: String,
    pub at: Option<u64>,
    pub xp: u64,
    pub unlocked: bool,
}

#[derive(Debug, Serialize)]
pub struct RecentUnlock {
    pub name: String,
    pub tier: String,
    pub xp: u64,
    pub ts: String,
}

impl Game {
    /// Open (creating on first run) the game under `home`: `home/data` and `home/config`.
    pub fn open(home: &Path) -> Result<Game> {
        let paths = Paths::from_home(Some(home.to_path_buf()))?;
        for d in [&paths.data, &paths.rules()] {
            std::fs::create_dir_all(d).with_context(|| format!("creating {}", d.display()))?;
        }
        seed_rules(&paths)?;
        let cfg = Config::load(&paths.config_file())?;
        let (rules, errors) = rules::load_dir(&paths.rules());
        let store = Store::open(&paths.db())?;
        let mut rule_errors: Vec<String> = errors.iter().map(|e| format!("{}: {}", e.file.display(), e.message)).collect();
        let settings = Settings::load(&paths.config_file().with_file_name(crate::settings::FILE)).unwrap_or_else(|e| {
            rule_errors.push(format!("{e:#}"));
            Settings::builtin()
        });
        Ok(Game { store, rules, cfg, settings, rule_errors })
    }

    /// Record each finished day in `data` that isn't recorded yet, oldest first (and on one
    /// day: steps, then screen, then calls).
    pub fn record(&self, data: &DailyData) -> Result<SyncReport> {
        let today = data.today.as_str();
        let mut report = SyncReport {
            today_steps: data.steps.iter().find(|d| d.date == today).map_or(0, |d| d.steps),
            today_screen_minutes: data.screen.iter().find(|d| d.date == today).map(|d| self.settings.summarize(d).screen_minutes),
            today_call_minutes: data.calls.iter().find(|d| d.date == today).map(|d| d.call_minutes),
            ..SyncReport::default()
        };
        let mut events = Vec::new();
        for d in data.steps.iter().filter(|d| d.date.as_str() < today) {
            events.push((d.date.clone(), steps_event(d)?));
        }
        for d in data.screen.iter().filter(|d| d.date.as_str() < today) {
            events.push((d.date.clone(), screen_event(d, &self.settings.summarize(d))?));
        }
        for d in data.calls.iter().filter(|d| d.date.as_str() < today) {
            events.push((d.date.clone(), calls_event(d)?));
        }
        // Stable: same-day events keep the order above.
        events.sort_by(|a, b| a.0.cmp(&b.0));
        let mut new_dates = BTreeSet::new();
        for (date, (ev, tz)) in events {
            if self.store.event_data(&ev.id)?.is_some() {
                continue;
            }
            let out = engine::process(&self.store, &self.rules, &self.cfg, &ev, &[], tz)?;
            new_dates.insert(date);
            report.xp += out.xp_gains.iter().map(|g| g.amount).sum::<u64>();
            report.level_ups.extend(out.level_ups);
            report.unlocks.extend(out.unlocks.iter().map(|u| UnlockView {
                name: u.name.clone(),
                title: u.title.clone(),
                tier: u.tier.as_str().to_string(),
                xp: u.xp,
                text: self.rules.list.iter().find(|r| r.id == u.base_rule_id).map_or_else(String::new, |r| r.fallback.clone()),
            }));
        }
        report.new_days = new_dates.len() as u32;
        Ok(report)
    }

    pub fn sheet(&self) -> Result<Sheet> {
        let total = self.store.total_xp()?;
        let (level, level_xp, level_need) = xp::progress(total, &self.cfg.levels);
        let days = self.store.events_of(&PHONE_KINDS, None)?;
        let mut achievements = Vec::new();
        for rule in self.rules.list.iter().filter(|r| r.enabled) {
            let tiers = rule
                .steps
                .iter()
                .map(|s| {
                    Ok(TierView {
                        tier: s.tier.as_str().to_string(),
                        at: s.at,
                        xp: s.xp,
                        unlocked: self.store.unlock_count(&rule.step_id(s.tier))? > 0,
                    })
                })
                .collect::<Result<Vec<_>>>()?;
            if rule.hidden && !tiers.iter().any(|t| t.unlocked) {
                continue;
            }
            let (progress, unit) = progress(rule, &days);
            achievements.push(AchievementView { id: rule.id.clone(), name: rule.name.clone(), hint: rule.hint.clone(), tiers, progress, unit });
        }
        let recent = self
            .store
            .list_unlocks()?
            .into_iter()
            .take(10)
            .map(|u| RecentUnlock { name: u.name, tier: u.tier, xp: u.xp, ts: u.ts.to_rfc3339() })
            .collect();
        Ok(Sheet {
            name: self.cfg.profile.name.clone(),
            level,
            total_xp: total,
            level_xp,
            level_need,
            days_recorded: days.iter().filter_map(|e| e.data["date"].as_str()).collect::<BTreeSet<_>>().len() as u32,
            achievements,
            recent,
            rule_errors: self.rule_errors.clone(),
        })
    }
}

/// Write each starter rule not seeded before. A rule the player deleted stays deleted, because
/// the manifest remembers it was seeded.
fn seed_rules(paths: &Paths) -> Result<()> {
    let manifest = paths.data.join("seeded-phone-rules.txt");
    let mut seeded: BTreeSet<String> = std::fs::read_to_string(&manifest)
        .unwrap_or_default()
        .lines()
        .map(str::to_string)
        .collect();
    let before = seeded.len();
    for file in STARTER_RULES.files() {
        let name = file.path().to_string_lossy().to_string();
        if seeded.contains(&name) {
            continue;
        }
        let dest = paths.rules().join(&name);
        if !dest.exists() {
            std::fs::write(&dest, file.contents()).with_context(|| format!("writing {}", dest.display()))?;
        }
        seeded.insert(name);
    }
    if seeded.len() != before {
        let text: String = seeded.iter().map(|s| format!("{s}\n")).collect();
        std::fs::write(&manifest, text).with_context(|| format!("writing {}", manifest.display()))?;
    }
    Ok(())
}

/// A finished day's event, at that day's last second (local), with a stable id
/// (`{prefix}-YYYY-MM-DD`) so a day is only ever recorded once. `data` gets `date` and
/// `utc_offset` added.
fn day_event(
    kind: EventKind,
    source: Source,
    prefix: &str,
    date: &str,
    offset_seconds: i32,
    mut data: serde_json::Map<String, serde_json::Value>,
) -> Result<(Event, FixedOffset)> {
    let tz = FixedOffset::east_opt(offset_seconds).context("bad UTC offset")?;
    let day = NaiveDate::parse_from_str(date, "%Y-%m-%d").with_context(|| format!("bad date {date}"))?;
    let last_second = day.and_time(NaiveTime::from_hms_opt(23, 59, 59).expect("valid time"));
    let ts = tz.from_local_datetime(&last_second).single().context("ambiguous local time")?.with_timezone(&Utc);
    data.insert("date".into(), date.into());
    data.insert("utc_offset".into(), offset_seconds.into());
    let mut ev = Event::new(kind, source, None, serde_json::Value::Object(data));
    ev.id = format!("{prefix}-{date}");
    ev.ts = ts;
    Ok((ev, tz))
}

fn object(v: serde_json::Value) -> serde_json::Map<String, serde_json::Value> {
    match v {
        serde_json::Value::Object(m) => m,
        _ => unreachable!("built from an object literal"),
    }
}

fn steps_event(d: &DaySteps) -> Result<(Event, FixedOffset)> {
    let data = object(serde_json::json!({ "steps": d.steps }));
    day_event(EventKind::StepsDaily, Source::Health, "steps", &d.date, d.offset_seconds, data)
}

/// The day's totals only (no app ids). `unlocks`, `first_use` and `last_use` only when known,
/// so filters on them skip the day.
fn screen_event(d: &DayScreen, s: &ScreenSummary) -> Result<(Event, FixedOffset)> {
    let mut data = object(serde_json::json!({ "screen_minutes": s.screen_minutes, "categories": s.categories }));
    if let Some(u) = d.unlocks {
        data.insert("unlocks".into(), u.into());
    }
    for (k, v) in [("first_use", s.first_use), ("last_use", s.last_use)] {
        if let Some(v) = v {
            data.insert(k.into(), v.into());
        }
    }
    day_event(EventKind::ScreenDaily, Source::Phone, "screen", &d.date, d.offset_seconds, data)
}

fn calls_event(d: &DayCalls) -> Result<(Event, FixedOffset)> {
    let data = object(serde_json::json!({ "calls": d.calls, "call_minutes": d.call_minutes, "missed": d.missed }));
    day_event(EventKind::CallsDaily, Source::Phone, "calls", &d.date, d.offset_seconds, data)
}

fn offset_of(ev: &Event) -> FixedOffset {
    ev.data["utc_offset"]
        .as_i64()
        .and_then(|s| FixedOffset::east_opt(s as i32))
        .unwrap_or_else(|| FixedOffset::east_opt(0).expect("zero offset"))
}

/// The counter's value for the character sheet: matching days, a summed field, or the streak
/// running up to the last day recorded for the rule's triggers.
fn progress(rule: &Rule, days: &[Event]) -> (Option<u64>, &'static str) {
    let days: Vec<&Event> = days.iter().filter(|e| rule.trigger.contains(&e.kind)).collect();
    let matching: Vec<&Event> = days.iter().copied().filter(|e| rule.filter.matches(e, offset_of(e))).collect();
    match &rule.counter {
        Counter::Lifetime { sum: Some(field), .. } => {
            let unit = if field.ends_with("minutes") { "min" } else if field == "steps" { "steps" } else { "" };
            (Some(matching.iter().map(|e| e.data[field.as_str()].as_u64().unwrap_or(0)).sum()), unit)
        }
        Counter::Lifetime { sum: None, distinct: None } => (Some(matching.len() as u64), "days"),
        Counter::StreakDays => {
            let date = |e: &Event| e.data["date"].as_str().and_then(|d| NaiveDate::parse_from_str(d, "%Y-%m-%d").ok());
            let hit: BTreeSet<NaiveDate> = matching.iter().filter_map(|e| date(e)).collect();
            let Some(mut d) = days.iter().copied().filter_map(date).max() else { return (Some(0), "days") };
            let mut n = 0;
            while hit.contains(&d) {
                n += 1;
                d = d.pred_opt().expect("date in range");
            }
            (Some(n), "days")
        }
        _ => (None, ""),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tauri_plugin_phone::AppUse;

    const OFFSET: i32 = -8 * 3600;

    fn steps(today: &str, days: &[(&str, u64)]) -> DailyData {
        DailyData {
            today: today.into(),
            steps: days.iter().map(|(d, s)| DaySteps { date: d.to_string(), steps: *s, offset_seconds: OFFSET }).collect(),
            ..DailyData::default()
        }
    }

    fn app(id: &str, category: &str, minutes: u64, first_use: f64, last_use: f64) -> AppUse {
        AppUse { id: id.into(), category: category.into(), millis: minutes * 60_000, first_use, last_use }
    }

    /// `minutes` of use: `reddit` of them in Reddit (a `scroll` app by default), the rest in a
    /// game, ending at `last_use`.
    fn screen(date: &str, minutes: u64, unlocks: u64, last_use: f64, reddit: u64) -> DayScreen {
        DayScreen {
            date: date.into(),
            offset_seconds: OFFSET,
            unlocks: Some(unlocks),
            apps: vec![
                app("com.reddit.frontpage", "news", reddit, 8.0, 12.0),
                app("com.chess", "game", minutes - reddit, 9.0, last_use),
            ],
        }
    }

    fn calls(date: &str, calls: u64, minutes: u64) -> DayCalls {
        DayCalls { date: date.into(), offset_seconds: OFFSET, calls, call_minutes: minutes, missed: 0 }
    }

    fn ach<'a>(sheet: &'a Sheet, id: &str) -> &'a AchievementView {
        sheet.achievements.iter().find(|a| a.id == id).unwrap_or_else(|| panic!("no achievement {id}"))
    }

    #[test]
    fn starter_rules_all_load() {
        let home = tempfile::tempdir().unwrap();
        let game = Game::open(home.path()).unwrap();
        assert!(game.rule_errors.is_empty(), "{:?}", game.rule_errors);
        assert_eq!(game.rules.list.len(), STARTER_RULES.files().count());
        assert!(game.rules.list.iter().all(|r| r.trigger.iter().all(|k| PHONE_KINDS.contains(k))));
    }

    #[test]
    fn finished_days_are_recorded_once_and_today_waits() {
        let home = tempfile::tempdir().unwrap();
        let game = Game::open(home.path()).unwrap();
        let s = steps("2026-11-30", &[("2026-11-28", 12_000), ("2026-11-29", 10_500), ("2026-11-30", 3_000)]);
        let r = game.record(&s).unwrap();
        assert_eq!((r.new_days, r.today_steps), (2, 3_000));
        assert!(r.xp >= 12 + 10, "base exp for both days, plus any unlocks: {}", r.xp);
        let names: Vec<&str> = r.unlocks.iter().map(|u| u.name.as_str()).collect();
        assert!(names.iter().any(|n| n.starts_with("Ten Thousand Club")), "{names:?}");
        assert!(r.unlocks.iter().all(|u| !u.text.is_empty()));

        let again = game.record(&s).unwrap();
        assert_eq!((again.new_days, again.xp, again.unlocks.len()), (0, 0, 0));

        let sheet = game.sheet().unwrap();
        assert_eq!(sheet.days_recorded, 2);
        assert_eq!(ach(&sheet, "ten_thousand_club").progress, Some(2));
        assert_eq!(ach(&sheet, "forced_march").progress, Some(2));
        assert_eq!(ach(&sheet, "odometer").progress, Some(22_500));
        assert!(ach(&sheet, "ten_thousand_club").tiers[0].unlocked);
    }

    #[test]
    fn day_events_land_on_the_local_day() {
        let (ev, tz) = steps_event(&DaySteps { date: "2026-11-29".into(), steps: 1, offset_seconds: OFFSET }).unwrap();
        assert_eq!(ev.id, "steps-2026-11-29");
        assert_eq!(ev.ts.with_timezone(&tz).to_rfc3339(), "2026-11-29T23:59:59-08:00");
    }

    #[test]
    fn a_short_day_breaks_the_streak() {
        let home = tempfile::tempdir().unwrap();
        let game = Game::open(home.path()).unwrap();
        game.record(&steps("2026-11-30", &[("2026-11-27", 11_000), ("2026-11-28", 2_000), ("2026-11-29", 10_000)])).unwrap();
        assert_eq!(ach(&game.sheet().unwrap(), "forced_march").progress, Some(1));
    }

    #[test]
    fn screen_and_call_days_are_recorded_once_and_today_waits() {
        let home = tempfile::tempdir().unwrap();
        let game = Game::open(home.path()).unwrap();
        let data = DailyData {
            today: "2026-11-30".into(),
            screen: vec![
                screen("2026-11-27", 90, 40, 22.0, 10),
                screen("2026-11-28", 100, 45, 21.5, 20),
                screen("2026-11-29", 110, 30, 22.75, 25),
                screen("2026-11-30", 600, 99, 23.9, 300),
            ],
            calls: vec![calls("2026-11-28", 2, 35), calls("2026-11-29", 1, 30), calls("2026-11-30", 4, 90)],
            ..DailyData::default()
        };
        let r = game.record(&data).unwrap();
        assert_eq!((r.new_days, r.today_screen_minutes, r.today_call_minutes), (3, Some(600), Some(90)));
        assert_eq!(r.xp, r.unlocks.iter().map(|u| u.xp).sum::<u64>(), "screen and call days earn no base exp");
        let names: Vec<&str> = r.unlocks.iter().map(|u| u.name.as_str()).collect();
        assert!(names.iter().any(|n| n.starts_with("Touch Grass")), "three days under two hours: {names:?}");
        assert!(!names.iter().any(|n| n.starts_with("Eye Strain")), "today's 10 hours isn't recorded yet: {names:?}");

        let again = game.record(&data).unwrap();
        assert_eq!((again.new_days, again.unlocks.len()), (0, 0));

        let sheet = game.sheet().unwrap();
        assert_eq!(sheet.days_recorded, 3);
        assert_eq!(ach(&sheet, "touch_grass").progress, Some(3));
        let chat = ach(&sheet, "chatterbox");
        assert_eq!((chat.progress, chat.unit), (Some(65), "min"));
    }

    #[test]
    fn screen_days_without_unlocks_skip_unlock_rules() {
        let home = tempfile::tempdir().unwrap();
        let game = Game::open(home.path()).unwrap();
        let mut day = screen("2026-11-29", 30, 0, 20.0, 0);
        day.unlocks = None;
        let (ev, _) = screen_event(&day, &Settings::default().summarize(&day)).unwrap();
        assert!(ev.data.get("unlocks").is_none());
        game.record(&DailyData { today: "2026-11-30".into(), screen: vec![day], ..DailyData::default() }).unwrap();
        assert_eq!(ach(&game.sheet().unwrap(), "steady_hands").progress, Some(0));
    }

    #[test]
    fn scroll_apps_count_toward_doomscroll_resistance() {
        let home = tempfile::tempdir().unwrap();
        let game = Game::open(home.path()).unwrap();
        let days: Vec<DayScreen> = (20..27).map(|d| screen(&format!("2026-11-{d}"), 60, 20, 21.0, 25)).collect();
        game.record(&DailyData { today: "2026-11-30".into(), screen: days, ..DailyData::default() }).unwrap();
        assert_eq!(ach(&game.sheet().unwrap(), "doomscroll_resistance").progress, Some(7));
        let ev = game.store.event_data("screen-2026-11-20").unwrap().unwrap();
        assert_eq!(ev["categories"], serde_json::json!({"scroll": 25, "game": 35}));
        assert!(!ev.to_string().contains("reddit"), "no app ids stored: {ev}");
    }

    #[test]
    fn a_deleted_starter_rule_stays_deleted() {
        let home = tempfile::tempdir().unwrap();
        drop(Game::open(home.path()).unwrap());
        let file = home.path().join("config/rules/odometer.toml");
        std::fs::remove_file(&file).unwrap();
        drop(Game::open(home.path()).unwrap());
        assert!(!file.exists());
    }

    #[test]
    fn test_week_has_a_five_day_streak() {
        assert!(TEST_WEEK[..5].iter().all(|&s| s >= 10_000));
        assert!(TEST_WEEK[5] < 10_000);
    }
}
