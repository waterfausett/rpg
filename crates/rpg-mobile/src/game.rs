//! The phone's game: rpg-core's store, rules and config under the app's data folder, fed one
//! `steps_daily` event per finished day. No Tauri here, so it is tested on any platform.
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
use tauri_plugin_health::{DailySteps, DaySteps};

/// Phone starter achievements. The desktop's git and GitHub rules are not seeded here.
static STARTER_RULES: Dir = include_dir!("$CARGO_MANIFEST_DIR/rules");

/// Sample steps for the week before today, yesterday first (debug "add test steps"): a
/// five-day 10k streak up to yesterday, a lazy day before it, and a 10k day before that.
pub const TEST_WEEK: [u64; 7] = [12_400, 10_300, 11_050, 10_000, 15_300, 4_200, 10_900];

pub struct Game {
    store: Store,
    rules: Rules,
    cfg: Config,
    rule_errors: Vec<String>,
}

#[derive(Debug, Serialize, Default)]
pub struct SyncReport {
    /// Finished days recorded by this sync.
    pub new_days: u32,
    pub xp: u64,
    pub unlocks: Vec<UnlockView>,
    pub level_ups: Vec<u32>,
    /// Today's steps so far (not recorded until the day is over).
    pub today_steps: u64,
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
        let rule_errors = errors.iter().map(|e| format!("{}: {}", e.file.display(), e.message)).collect();
        Ok(Game { store, rules, cfg, rule_errors })
    }

    /// Record each finished day in `steps` that isn't recorded yet, oldest first.
    pub fn record_days(&self, steps: &DailySteps) -> Result<SyncReport> {
        let mut report = SyncReport {
            today_steps: steps.days.iter().find(|d| d.date == steps.today).map_or(0, |d| d.steps),
            ..SyncReport::default()
        };
        let mut days: Vec<&DaySteps> = steps.days.iter().filter(|d| d.date < steps.today).collect();
        days.sort_by(|a, b| a.date.cmp(&b.date));
        for day in days {
            let (ev, tz) = day_event(day)?;
            if self.store.event_data(&ev.id)?.is_some() {
                continue;
            }
            let out = engine::process(&self.store, &self.rules, &self.cfg, &ev, &[], tz)?;
            report.new_days += 1;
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
        Ok(report)
    }

    pub fn sheet(&self) -> Result<Sheet> {
        let total = self.store.total_xp()?;
        let (level, level_xp, level_need) = xp::progress(total, &self.cfg.levels);
        let days = self.store.events_of(&[EventKind::StepsDaily], None)?;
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
            days_recorded: days.len() as u32,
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

/// The `steps_daily` event for a finished day, at that day's last second (local), with a
/// stable id so a day is only ever recorded once.
fn day_event(day: &DaySteps) -> Result<(Event, FixedOffset)> {
    let tz = FixedOffset::east_opt(day.offset_seconds).context("bad UTC offset")?;
    let date = NaiveDate::parse_from_str(&day.date, "%Y-%m-%d").with_context(|| format!("bad date {}", day.date))?;
    let last_second = date.and_time(NaiveTime::from_hms_opt(23, 59, 59).expect("valid time"));
    let ts = tz.from_local_datetime(&last_second).single().context("ambiguous local time")?.with_timezone(&Utc);
    let mut ev = Event::new(
        EventKind::StepsDaily,
        Source::Health,
        None,
        serde_json::json!({ "date": day.date, "steps": day.steps, "utc_offset": day.offset_seconds }),
    );
    ev.id = format!("steps-{}", day.date);
    ev.ts = ts;
    Ok((ev, tz))
}

fn offset_of(ev: &Event) -> FixedOffset {
    ev.data["utc_offset"]
        .as_i64()
        .and_then(|s| FixedOffset::east_opt(s as i32))
        .unwrap_or_else(|| FixedOffset::east_opt(0).expect("zero offset"))
}

/// The counter's value for the character sheet: matching days, summed steps, or the streak
/// running up to the last recorded day.
fn progress(rule: &Rule, days: &[Event]) -> (Option<u64>, &'static str) {
    let matching: Vec<&Event> = days
        .iter()
        .filter(|e| rule.trigger.contains(&e.kind) && rule.filter.matches(e, offset_of(e)))
        .collect();
    match &rule.counter {
        Counter::Lifetime { sum: Some(field), .. } => {
            (Some(matching.iter().map(|e| e.data[field.as_str()].as_u64().unwrap_or(0)).sum()), "steps")
        }
        Counter::Lifetime { sum: None, distinct: None } => (Some(matching.len() as u64), "days"),
        Counter::StreakDays => {
            let date = |e: &Event| e.data["date"].as_str().and_then(|d| NaiveDate::parse_from_str(d, "%Y-%m-%d").ok());
            let hit: BTreeSet<NaiveDate> = matching.iter().filter_map(|e| date(e)).collect();
            let Some(mut d) = days.iter().filter_map(date).max() else { return (Some(0), "days") };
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

    fn steps(today: &str, days: &[(&str, u64)]) -> DailySteps {
        DailySteps {
            today: today.into(),
            days: days.iter().map(|(d, s)| DaySteps { date: d.to_string(), steps: *s, offset_seconds: -8 * 3600 }).collect(),
        }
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
        assert!(game.rules.list.iter().all(|r| r.trigger == [EventKind::StepsDaily]));
    }

    #[test]
    fn finished_days_are_recorded_once_and_today_waits() {
        let home = tempfile::tempdir().unwrap();
        let game = Game::open(home.path()).unwrap();
        let s = steps("2026-11-30", &[("2026-11-28", 12_000), ("2026-11-29", 10_500), ("2026-11-30", 3_000)]);
        let r = game.record_days(&s).unwrap();
        assert_eq!((r.new_days, r.today_steps), (2, 3_000));
        assert!(r.xp >= 12 + 10, "base exp for both days, plus any unlocks: {}", r.xp);
        let names: Vec<&str> = r.unlocks.iter().map(|u| u.name.as_str()).collect();
        assert!(names.iter().any(|n| n.starts_with("Ten Thousand Club")), "{names:?}");
        assert!(r.unlocks.iter().all(|u| !u.text.is_empty()));

        let again = game.record_days(&s).unwrap();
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
        let (ev, tz) = day_event(&DaySteps { date: "2026-11-29".into(), steps: 1, offset_seconds: -8 * 3600 }).unwrap();
        assert_eq!(ev.id, "steps-2026-11-29");
        assert_eq!(ev.ts.with_timezone(&tz).to_rfc3339(), "2026-11-29T23:59:59-08:00");
    }

    #[test]
    fn a_short_day_breaks_the_streak() {
        let home = tempfile::tempdir().unwrap();
        let game = Game::open(home.path()).unwrap();
        game.record_days(&steps("2026-11-30", &[("2026-11-27", 11_000), ("2026-11-28", 2_000), ("2026-11-29", 10_000)])).unwrap();
        assert_eq!(ach(&game.sheet().unwrap(), "forced_march").progress, Some(1));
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
