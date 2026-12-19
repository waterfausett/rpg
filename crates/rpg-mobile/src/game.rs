//! The phone's game: rpg-core's store, rules and config under the app's data folder, fed one
//! `steps_daily`, `screen_daily`, `calls_daily`, `sleep_daily` and `photos_daily` event per
//! finished day (each when its access is granted), and live events as things happen. No Tauri here, so it is tested on any platform.
use anyhow::{Context, Result};
use chrono::{DateTime, Duration, FixedOffset, NaiveDate, NaiveTime, TimeZone, Utc};
use include_dir::{include_dir, Dir};
use rpg_core::config::Config;
use rpg_core::config_edit;
use rpg_core::engine;
use rpg_core::event::{Event, EventKind, Source};
use rpg_core::paths::Paths;
use rpg_core::rested;
use rpg_core::rules::{self, Counter, Rule, Rules};
use rpg_core::sound::{self, SoundKey};
use rpg_core::sound_slots::{self, Slot};
use rpg_core::store::Store;
use rpg_core::quests::state::QuestStatus;
use rpg_core::xp;
use serde::Serialize;
use std::collections::BTreeSet;
use std::path::Path;
use tauri_plugin_phone::{CallEnded, DailyData, DayCalls, DayPhotos, DayScreen, DaySleep, DaySteps, Morning, NightUse, PhoneBreak, PhotoTaken, WorkoutDone, DeviceSession, Visit, DayBattery, Move};

use crate::quests::{self, ActiveQuest, OfferView};
use crate::settings::{ScreenSummary, Settings};

/// The phone's daily records.
pub const DAILY_KINDS: [EventKind; 6] = [
    EventKind::StepsDaily,
    EventKind::ScreenDaily,
    EventKind::CallsDaily,
    EventKind::SleepDaily,
    EventKind::PhotosDaily,
    EventKind::BatteryDaily,
];
/// Everything the phone records: the daily records, and the ones sent as they happen.
pub const PHONE_KINDS: [EventKind; 16] = [
    EventKind::StepsDaily,
    EventKind::ScreenDaily,
    EventKind::CallsDaily,
    EventKind::SleepDaily,
    EventKind::PhotosDaily,
    EventKind::BatteryDaily,
    EventKind::StepsReached,
    EventKind::Call,
    EventKind::PhoneBreak,
    EventKind::Morning,
    EventKind::Night,
    EventKind::Photo,
    EventKind::Workout,
    EventKind::DeviceSession,
    EventKind::Visit,
    EventKind::Move,
];
/// Step milestones that send a `steps_reached` event, besides every full thousand (which is how
/// step exp accrues during the day).
pub const STEP_MILESTONES: [u64; 8] = [5_000, 7_500, 10_000, 12_500, 15_000, 20_000, 25_000, 30_000];

/// Photos taken within this long of the one before are one shot: a burst, a run of taps at the
/// same thing, or RAW and JPEG files saved together.
pub const SHOT_GAP_MS: i64 = 2_000;

/// Phone starter achievements. The desktop's git and GitHub rules are not seeded here.
static STARTER_RULES: Dir = include_dir!("$CARGO_MANIFEST_DIR/rules");
/// Phone starter quests, built on day records (see [`crate::quests`]).
static STARTER_QUESTS: Dir = include_dir!("$CARGO_MANIFEST_DIR/quests");

/// Sample steps for the week before today, yesterday first (debug "add test steps"): a
/// five-day 10k streak up to yesterday, a lazy day before it, and a 10k day before that.
pub const TEST_WEEK: [u64; 7] = [12_400, 10_300, 11_050, 10_000, 15_300, 4_200, 10_900];

pub struct Game {
    paths: Paths,
    store: Store,
    rules: Rules,
    cfg: Config,
    settings: Settings,
    rule_errors: Vec<String>,
}

#[derive(Debug, Serialize, Default)]
pub struct SyncReport {
    /// Finished days this sync recorded a daily record for.
    pub new_days: u32,
    pub xp: u64,
    pub unlocks: Vec<UnlockView>,
    pub level_ups: Vec<u32>,
    /// Today so far (not recorded until the day is over). Screen and call time are left out
    /// without their access.
    pub today_steps: u64,
    pub today_screen_minutes: Option<u64>,
    pub today_call_minutes: Option<u64>,
    /// Camera photos taken today, with photo access.
    pub today_photos: Option<u64>,
    /// Today's workouts so far, in minutes (none when there were none).
    pub today_workout_minutes: Option<u64>,
    /// Last night's sleep, once it's in.
    pub last_sleep_minutes: Option<u64>,
    /// Today's exp multiplier after a good night (see `rpg_core::rested`), and whether this
    /// sync is what found the good night.
    pub well_rested: Option<f64>,
    pub newly_rested: bool,
    /// A quest offered by this sync (from yesterday's record).
    pub offer: Option<OfferView>,
    /// Quests this sync finished.
    pub quests: Vec<QuestResult>,
    /// The level-up banner's sound file (absolute path), and the volume (0 to 1) every sound
    /// here plays at. No path when muted or no file fits.
    pub level_up_sound: Option<String>,
    pub volume: f32,
    /// The quest under way after this sync, for its ongoing notification.
    pub active: Option<ActiveQuest>,
}

#[derive(Debug, Serialize, Clone, PartialEq)]
pub struct QuestResult {
    pub name: String,
    pub tier: String,
    /// `completed` or `failed`.
    pub status: &'static str,
    pub xp: u64,
    /// A completed quest's banner sound (the default achievement sound).
    pub sound: Option<String>,
}

#[derive(Debug, Serialize, Clone)]
pub struct UnlockView {
    pub name: String,
    pub title: String,
    pub tier: String,
    pub xp: u64,
    pub text: String,
    /// The banner's sound file (absolute path); none when muted or no file fits.
    pub sound: Option<String>,
}

/// Settings → Sounds.
#[derive(Debug, Serialize, PartialEq)]
pub struct SoundsView {
    pub muted: bool,
    pub volume: f32,
    pub slots: Vec<SoundSlot>,
}

/// One sound row: the pinned file, if any, and what plays without one.
#[derive(Debug, Serialize, PartialEq)]
pub struct SoundSlot {
    /// `achievement`, `level_up` or `tier:<tier>`.
    pub id: String,
    pub label: String,
    pub pinned: Option<String>,
    /// The pinned file is there to play.
    pub exists: bool,
    /// Without a pin: `pool` (a random file from its folder), `default` (the achievement
    /// sound) or `none`.
    pub fallback: &'static str,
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
    /// Sound volume (0 to 1), for replaying a recent unlock's banner.
    pub volume: f32,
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
    /// Times any tier unlocked, and the last time.
    pub count: u32,
    pub last_at: Option<String>,
    /// The latest unlock's text when unlocked, else nothing (the hint shows instead).
    pub text: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct QuestsPage {
    pub enabled: bool,
    pub chain: u32,
    pub multiplier: f64,
    pub best_chain: u32,
    pub completed: u32,
    pub failed: u32,
    pub offer: Option<OfferView>,
    pub active: Option<ActiveQuest>,
    pub log: Vec<QuestLogRow>,
    pub board: Vec<BoardRow>,
}

#[derive(Debug, Serialize)]
pub struct QuestLogRow {
    pub name: String,
    pub tier: String,
    pub status: String,
    pub reward: Option<u64>,
    pub chain_lost: Option<u64>,
    pub ts: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct BoardRow {
    pub id: String,
    pub name: String,
    pub tier: String,
    pub hint: Option<String>,
    pub chance: f64,
    pub cooldown_hours: u64,
    pub xp: u64,
    pub completions: u32,
    pub enabled: bool,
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
    /// `name` without the ladder tier, as the unlock banner shows it.
    pub title: String,
    pub tier: String,
    pub xp: u64,
    pub ts: String,
    /// The banner's text: the stored flavor text, else the rule's fallback.
    pub text: String,
    /// The banner's sound file (absolute path), for replaying it from the list.
    pub sound: Option<String>,
}

impl Game {
    /// Open (creating on first run) the game under `home`: `home/data` and `home/config`.
    pub fn open(home: &Path) -> Result<Game> {
        let paths = Paths::from_home(Some(home.to_path_buf()))?;
        for d in [&paths.data, &paths.rules()] {
            std::fs::create_dir_all(d).with_context(|| format!("creating {}", d.display()))?;
        }
        std::fs::create_dir_all(paths.quests()).with_context(|| format!("creating {}", paths.quests().display()))?;
        seed(&paths, &STARTER_RULES, &paths.rules(), "")?;
        seed(&paths, &STARTER_QUESTS, &paths.quests(), "quests/")?;
        let cfg = Config::load(&paths.config_file())?;
        let (mut rules, errors) = rules::load_dir(&paths.rules());
        let (quest_defs, quest_errors) = rpg_core::quests::load_dir(&paths.quests());
        rules.quests = quest_defs;
        let store = Store::open(&paths.db())?;
        let mut rule_errors: Vec<String> =
            errors.iter().chain(&quest_errors).map(|e| format!("{}: {}", e.file.display(), e.message)).collect();
        let settings = Settings::load(&paths.config_file().with_file_name(crate::settings::FILE)).unwrap_or_else(|e| {
            rule_errors.push(format!("{e:#}"));
            Settings::builtin()
        });
        Ok(Game { paths, store, rules, cfg, settings, rule_errors })
    }

    /// Record each finished day in `data` that isn't recorded yet, oldest first (and on one
    /// day: steps, then screen, then calls); then maybe offer a quest from yesterday's records,
    /// and fail a quest whose time ran out. A "stay under" quest fails as soon as it's broken:
    /// by today's screen time or tonight's use so far, or by a record that lands over its limit.
    pub fn record(&self, data: &DailyData, now: DateTime<Utc>) -> Result<SyncReport> {
        self.record_with(data, now, &mut || fastrand::f64())
    }

    /// [`Game::record`] with the quest dice supplied.
    pub fn record_with(&self, data: &DailyData, now: DateTime<Utc>, roll: &mut dyn FnMut() -> f64) -> Result<SyncReport> {
        let today = data.today.as_str();
        let shots = shots(&data.photo_log);
        let today_date = NaiveDate::parse_from_str(today, "%Y-%m-%d").with_context(|| format!("bad date {today}"))?;
        // An offer from an earlier day that was never answered counts as passed.
        quests::current_offer(&self.store, &self.rules, &self.cfg, today_date)?;
        let mut report = SyncReport {
            today_steps: data.steps.iter().find(|d| d.date == today).map_or(0, |d| d.steps),
            today_screen_minutes: data.screen.iter().find(|d| d.date == today).map(|d| self.settings.summarize(d).screen_minutes),
            today_call_minutes: data.calls.iter().find(|d| d.date == today).map(|d| d.call_minutes),
            today_photos: data.photos.iter().any(|d| d.date == today).then(|| shots_on(&shots, today)),
            today_workout_minutes: Some(data.workouts.iter().filter(|w| w.date == today).map(|w| w.minutes).sum::<u64>()).filter(|&m| m > 0),
            last_sleep_minutes: data.sleep.iter().find(|d| d.date == today).map(|d| d.sleep_minutes),
            ..SyncReport::default()
        };
        // Today's screen time and tonight's use so far, stamped with the time their records will have.
        let mut so_far = Vec::new();
        if let Some(d) = data.screen.iter().find(|d| d.date == today) {
            so_far.push(screen_event(d, &self.settings.summarize(d))?);
        }
        if let Some(n) = &data.tonight {
            so_far.push(night_event(n, &self.settings)?);
        }
        for (ev, tz) in &so_far {
            self.break_quest(ev, now, *tz, &mut report)?;
        }
        if let Some(d) = data.steps.iter().find(|d| d.date == today) {
            quests::set_today_steps(&self.store, &d.date, d.offset_seconds, d.steps)?;
        }
        let available = available(data);
        let tz_today = local_offset(data);
        let rested_before = rested::multiplier(&self.store, &self.cfg, today_date, tz_today)?.is_some();
        let mut events = Vec::new();
        // Milestones first: today's as they're seen (now), a finished day's at its end, just
        // before its total.
        for d in &data.steps {
            let thousands = (1..=d.steps / 1000).map(|k| k * 1000);
            let marks: BTreeSet<u64> = thousands.chain(STEP_MILESTONES.iter().copied().filter(|&m| d.steps >= m)).collect();
            for m in marks {
                let ts = if d.date.as_str() == today { now } else { day_end(&d.date, d.offset_seconds)? };
                let data = object(serde_json::json!({ "steps": m }));
                events.push((d.date.clone(), live_event(EventKind::StepsReached, Source::Health, format!("reached-{}-{m}", d.date), &d.date, d.offset_seconds, ts, data)?));
            }
        }
        for d in data.steps.iter().filter(|d| d.date.as_str() < today) {
            events.push((d.date.clone(), steps_event(d)?));
        }
        for c in &data.call_log {
            events.push((c.date.clone(), call_event(c)?));
        }
        for p in &shots {
            events.push((p.date.clone(), photo_event(p)?));
        }
        for w in &data.workouts {
            events.push((w.date.clone(), workout_event(w)?));
        }
        for d in &data.devices {
            events.push((d.date.clone(), device_event(d)?));
        }
        for v in &data.visits {
            events.push((v.date.clone(), visit_event(v)?));
        }
        for m in &data.moves {
            events.push((m.date.clone(), move_event(m)?));
        }
        for d in data.battery.iter().filter(|d| d.date.as_str() < today) {
            events.push((d.date.clone(), battery_event(d)?));
        }
        for b in &data.breaks {
            events.push((b.date.clone(), break_event(b)?));
        }
        for m in &data.mornings {
            events.push((m.date.clone(), morning_event(m)?));
        }
        for n in &data.nights {
            events.push((n.date.clone(), night_event(n, &self.settings)?));
        }
        for d in data.screen.iter().filter(|d| d.date.as_str() < today) {
            events.push((d.date.clone(), screen_event(d, &self.settings.summarize(d))?));
        }
        for d in data.calls.iter().filter(|d| d.date.as_str() < today) {
            events.push((d.date.clone(), calls_event(d)?));
        }
        for d in data.photos.iter().filter(|d| d.date.as_str() < today) {
            events.push((d.date.clone(), photos_event(d, shots_on(&shots, &d.date))?));
        }
        // A night is over once it's in the data: last night's counts this morning.
        for d in data.sleep.iter().filter(|d| d.date.as_str() <= today) {
            events.push((d.date.clone(), sleep_event(d)?));
        }
        // By time; stable, so a day's records keep the order above. A night's sleep goes first
        // on its day (its record is stamped at the day's end), so the day's exp sees Well Rested.
        events.sort_by_key(|(_, (ev, _))| if ev.kind == EventKind::SleepDaily { ev.ts - Duration::seconds(86_399) } else { ev.ts });
        let mut new_dates = BTreeSet::new();
        for (date, (ev, tz)) in events {
            if self.store.event_data(&ev.id)?.is_some() {
                continue;
            }
            // Over a quest's limit: it fails first, so this record may offer the next one.
            self.break_quest(&ev, now, tz, &mut report)?;
            let out = engine::process(&self.store, &self.rules, &self.cfg, &ev, &[], tz)?;
            if DAILY_KINDS.contains(&ev.kind) {
                new_dates.insert(date);
            }
            if let Some(q) = out.quest.as_ref().filter(|q| q.status == QuestStatus::Completed) {
                report.quests.push(QuestResult {
                    name: q.name.clone(),
                    tier: q.tier.as_str().to_string(),
                    status: "completed",
                    xp: q.reward,
                    sound: self.sound(&SoundKey::Summary),
                });
            }
            if report.offer.is_none() && out.quest.is_none() {
                report.offer = quests::maybe_offer(&self.store, &self.rules, &self.cfg, &available, &ev, tz, today_date, roll)?;
            }
            report.xp += out.xp_gains.iter().map(|g| g.amount).sum::<u64>();
            report.level_ups.extend(out.level_ups);
            report.unlocks.extend(out.unlocks.iter().map(|u| self.unlock_view(u)));
        }
        report.new_days = new_dates.len() as u32;
        report.well_rested = rested::multiplier(&self.store, &self.cfg, today_date, tz_today)?;
        report.newly_rested = report.well_rested.is_some() && !rested_before;
        if let Some((_, out, view)) = engine::expire_quest(&self.store, &self.rules, &self.cfg, now, local_offset(data))? {
            self.failed(&mut report, out, view);
        }
        if !report.level_ups.is_empty() {
            report.level_up_sound = self.sound(&SoundKey::LevelUp);
        }
        report.volume = self.cfg.sound.volume.clamp(0.0, 1.0);
        report.active = self.active_quest()?;
        Ok(report)
    }

    /// An unlock's banner.
    fn unlock_view(&self, u: &engine::Unlock) -> UnlockView {
        UnlockView {
            name: u.name.clone(),
            title: u.title.clone(),
            tier: u.tier.as_str().to_string(),
            xp: u.xp,
            text: self.rules.list.iter().find(|r| r.id == u.base_rule_id).map_or_else(String::new, |r| r.fallback.clone()),
            sound: self.sound(&SoundKey::Achievement { rule_id: u.base_rule_id.clone(), tier: u.tier }),
        }
    }

    /// A failed quest's banner, and the exp and unlocks its `quest_failed` event earned.
    fn failed(&self, report: &mut SyncReport, out: engine::Outcome, view: rpg_core::quests::state::QuestView) {
        report.xp += out.xp_gains.iter().map(|g| g.amount).sum::<u64>();
        report.level_ups.extend(out.level_ups);
        report.unlocks.extend(out.unlocks.iter().map(|u| self.unlock_view(u)));
        report.quests.push(QuestResult { name: view.name, tier: view.tier.as_str().to_string(), status: "failed", xp: 0, sound: None });
    }

    /// Fail the active quest if `ev` puts it out of reach (see [`engine::break_quest`]).
    fn break_quest(&self, ev: &Event, now: DateTime<Utc>, tz: FixedOffset, report: &mut SyncReport) -> Result<()> {
        if let Some((_, out, view)) = engine::break_quest(&self.store, &self.rules, &self.cfg, ev, now, tz)? {
            self.failed(report, out, view);
        }
        Ok(())
    }

    pub fn quests_page(&self, today: NaiveDate) -> Result<QuestsPage> {
        let ch = rpg_core::quests::state::chain(&self.store)?;
        let counts = self.store.quest_counts()?;
        let (completed, failed) = counts.iter().fold((0, 0), |(c, f), (_, a, b)| (c + a, f + b));
        let mult = (rpg_core::quests::state::multiplier(ch.n, &self.cfg.quests) * 1000.0).round() / 1000.0;
        let log = self
            .store
            .list_quests(30)?
            .iter()
            .filter(|q| q.status == "completed" || q.status == "failed")
            .map(|q| {
                let done = q.status == "completed";
                let data = q.result_event_id.as_deref().and_then(|id| self.store.event_data(id).ok().flatten());
                QuestLogRow {
                    name: q.name.clone(),
                    tier: q.tier.clone(),
                    status: q.status.clone(),
                    reward: done.then(|| {
                        data.as_ref()
                            .and_then(|d| d["xp"].as_u64())
                            .unwrap_or_else(|| rpg_core::quests::state::reward(q.xp, q.multiplier))
                    }),
                    chain_lost: (!done)
                        .then(|| data.as_ref().and_then(|d| d["chain_lost"].as_u64()).unwrap_or(q.chain_at_start as u64)),
                    ts: q.resolved_at.map(|t| t.to_rfc3339()),
                }
            })
            .collect();
        let board = self
            .rules
            .quests
            .iter()
            .map(|q| BoardRow {
                id: q.id.clone(),
                name: q.name.clone(),
                tier: q.tier.as_str().to_string(),
                hint: q.hint.clone(),
                chance: q.chance,
                cooldown_hours: q.cooldown_hours,
                xp: q.xp,
                completions: counts.iter().find(|(id, _, _)| *id == q.id).map_or(0, |(_, c, _)| *c),
                enabled: q.enabled,
            })
            .collect();
        Ok(QuestsPage {
            enabled: self.cfg.quests.enabled,
            chain: ch.n,
            multiplier: mult,
            best_chain: ch.best,
            completed,
            failed,
            offer: quests::current_offer(&self.store, &self.rules, &self.cfg, today)?,
            active: quests::active(&self.store, &self.rules)?,
            log,
            board,
        })
    }

    pub fn accept_quest(&self, now: DateTime<Utc>) -> Result<()> {
        quests::accept(&self.store, &self.rules, &self.cfg, now).map(|_| ())
    }

    /// The quest under way, if any.
    pub fn active_quest(&self) -> Result<Option<ActiveQuest>> {
        quests::active(&self.store, &self.rules)
    }

    /// Returns whether passing broke the chain.
    pub fn pass_quest(&self) -> Result<bool> {
        quests::pass(&self.store, &self.cfg)
    }

    pub fn name(&self) -> &str {
        &self.cfg.profile.name
    }

    pub fn quests_enabled(&self) -> bool {
        self.cfg.quests.enabled
    }

    pub fn settings(&self) -> &Settings {
        &self.settings
    }

    /// Set one allow-listed `config.toml` key (`profile.name`, `quests.enabled`), keeping the
    /// file's comments, and use the new config from now on.
    pub fn set_config(&mut self, key: &str, value: serde_json::Value) -> Result<()> {
        let path = self.paths.config_file();
        let text = std::fs::read_to_string(&path).unwrap_or_default();
        let (text, cfg) = config_edit::apply_edit(&text, key, &value).map_err(|e| anyhow::anyhow!("{e}"))?;
        config_edit::write_atomic(&path, &text).with_context(|| format!("writing {}", path.display()))?;
        self.cfg = cfg;
        Ok(())
    }

    /// The file a banner plays (absolute path), from `config/sounds/` like on desktop. None when
    /// muted or nothing fits.
    pub fn sound(&self, key: &SoundKey) -> Option<String> {
        sound::pick(key, &self.cfg.sound, &self.paths.sounds()).map(|p| p.to_string_lossy().into_owned())
    }

    pub fn sounds_view(&self) -> SoundsView {
        let root = self.paths.sounds();
        let files = sound::files(&root);
        let cfg = &self.cfg.sound;
        let slots = Slot::all()
            .into_iter()
            .map(|slot| {
                let pinned = slot.pinned(cfg).cloned();
                SoundSlot {
                    id: slot.id(),
                    label: match slot {
                        Slot::Achievement => "Achievement".into(),
                        Slot::LevelUp => "Level up".into(),
                        Slot::Tier(t) => t.label().into(),
                    },
                    exists: pinned.as_deref().is_some_and(|n| sound_slots::pin_exists(slot, n, &root, &files)),
                    fallback: sound_slots::fallback(slot, cfg, &root, &files),
                    pinned,
                }
            })
            .collect();
        // f32 -> shown without float noise (0.8 stays 0.8).
        let volume = (cfg.volume * 100.0).round() / 100.0;
        SoundsView { muted: cfg.muted, volume, slots }
    }

    /// What the slot plays now, for ▶ (even when muted: the player asked).
    pub fn slot_sound(&self, slot: &str) -> Result<Option<String>> {
        let slot = Slot::parse(slot).ok_or_else(|| anyhow::anyhow!("unknown sound slot `{slot}`"))?;
        let root = self.paths.sounds();
        Ok(sound::resolve_sound(&slot.sound_key(), &self.cfg.sound, &root, &sound::files(&root)).map(|p| p.to_string_lossy().into_owned()))
    }

    /// Copy `src` into the slot's folder (never overwriting) and pin it.
    pub fn import_sound(&mut self, slot: &str, src: &Path) -> Result<()> {
        let slot = Slot::parse(slot).ok_or_else(|| anyhow::anyhow!("unknown sound slot `{slot}`"))?;
        let root = self.paths.sounds();
        let copied = sound_slots::copy_into(slot, src, &root).context("copying the sound")?;
        if let Err(e) = self.set_config(&slot.config_key(), serde_json::Value::String(copied.name.clone())) {
            // Don't leave a rejected copy behind to join the random pool.
            if copied.created {
                let _ = std::fs::remove_file(slot.folder(&root).join(&copied.name));
            }
            return Err(e);
        }
        Ok(())
    }

    /// Stop pinning a file for the slot (the file stays in `sounds/`).
    pub fn clear_sound(&mut self, slot: &str) -> Result<()> {
        let slot = Slot::parse(slot).ok_or_else(|| anyhow::anyhow!("unknown sound slot `{slot}`"))?;
        self.set_config(&slot.config_key(), serde_json::Value::Null)
    }

    /// Change how one app counts toward screen time (see [`Settings::set_app`]).
    pub fn set_app(&mut self, id: &str, category: Option<&str>, ignored: bool) -> Result<()> {
        let path = self.paths.config_file().with_file_name(crate::settings::FILE);
        self.settings = Settings::set_app(&path, id, category, ignored)?;
        Ok(())
    }

    pub fn sheet(&self) -> Result<Sheet> {
        let total = self.store.total_xp()?;
        let (level, level_xp, level_need) = xp::progress(total, &self.cfg.levels);
        let days = self.store.events_of(&PHONE_KINDS, None)?;
        let unlocks = self.store.list_unlocks()?;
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
            let mine: Vec<_> = unlocks.iter().filter(|u| u.rule_id.split('.').next() == Some(rule.id.as_str())).collect();
            achievements.push(AchievementView {
                id: rule.id.clone(),
                name: rule.name.clone(),
                hint: rule.hint.clone(),
                tiers,
                progress,
                unit,
                count: mine.len() as u32,
                last_at: mine.first().map(|u| u.ts.to_rfc3339()),
                text: mine.first().map(|u| u.flavor_text.clone().unwrap_or_else(|| rule.fallback.clone())),
            });
        }
        let recent = unlocks
            .into_iter()
            .take(10)
            .map(|u| {
                let base = u.rule_id.split('.').next().unwrap_or_default();
                let rule = self.rules.list.iter().find(|r| r.id == base);
                let tier: Option<rules::Tier> = serde_json::from_value(serde_json::Value::String(u.tier.clone())).ok();
                let title = tier
                    .and_then(|t| u.name.strip_suffix(&format!(" ({})", t.label())))
                    .unwrap_or(&u.name)
                    .to_string();
                RecentUnlock {
                    title,
                    text: u.flavor_text.clone().or_else(|| rule.map(|r| r.fallback.clone())).unwrap_or_default(),
                    sound: tier.and_then(|t| self.sound(&SoundKey::Achievement { rule_id: base.to_string(), tier: t })),
                    name: u.name,
                    tier: u.tier,
                    xp: u.xp,
                    ts: u.ts.to_rfc3339(),
                }
            })
            .collect();
        Ok(Sheet {
            name: self.cfg.profile.name.clone(),
            level,
            total_xp: total,
            level_xp,
            level_need,
            days_recorded: days
                .iter()
                .filter(|e| DAILY_KINDS.contains(&e.kind))
                .filter_map(|e| e.data["date"].as_str())
                .collect::<BTreeSet<_>>()
                .len() as u32,
            achievements,
            recent,
            volume: self.cfg.sound.volume.clamp(0.0, 1.0),
            rule_errors: self.rule_errors.clone(),
        })
    }
}

/// The manifest of seeded starter files: one line per file, `name` or `name<TAB>fingerprint`
/// (of the content last written), in `data/`.
const MANIFEST: &str = "seeded-phone-rules.txt";

/// FNV-1a, 64-bit: a fingerprint that stays the same across Rust versions, unlike `std`'s hasher.
fn fingerprint(bytes: &[u8]) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in bytes {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    format!("{h:016x}")
}

/// Bring each starter file in `files` into `dest`:
///
/// - Never seeded: write it (unless a file of that name is already there).
/// - Seeded, and the copy still matches what was written last time: replace it with this
///   version, so changes to the starter files reach existing installs.
/// - Seeded, but the copy was edited (or predates fingerprints and doesn't match this version):
///   leave it. A deleted one stays deleted.
fn seed(paths: &Paths, files: &Dir, dest: &Path, prefix: &str) -> Result<()> {
    let manifest = paths.data.join(MANIFEST);
    let text = std::fs::read_to_string(&manifest).unwrap_or_default();
    let mut seeded: std::collections::BTreeMap<String, Option<String>> = text
        .lines()
        .filter(|l| !l.is_empty())
        .map(|l| match l.split_once('\t') {
            Some((name, fp)) => (name.to_string(), Some(fp.to_string())),
            None => (l.to_string(), None),
        })
        .collect();
    let before = seeded.clone();
    for file in files.files() {
        let name = file.path().to_string_lossy().to_string();
        let key = format!("{prefix}{name}");
        let path = dest.join(&name);
        let new = fingerprint(file.contents());
        let current = std::fs::read(&path).ok().map(|b| fingerprint(&b));
        let write = |path: &Path| std::fs::write(path, file.contents()).with_context(|| format!("writing {}", path.display()));
        match (seeded.get(&key), current) {
            // First time: write it, unless the player already has a file by that name.
            (None, None) => {
                write(&path)?;
                seeded.insert(key, Some(new));
            }
            (None, Some(cur)) => {
                seeded.insert(key, (cur == new).then_some(new));
            }
            // Deleted by the player: stays deleted.
            (Some(_), None) => {}
            (Some(_), Some(cur)) if cur == new => {
                seeded.insert(key, Some(new));
            }
            // Untouched since rpg wrote it: update it.
            (Some(Some(last)), Some(cur)) if *last == cur => {
                write(&path)?;
                seeded.insert(key, Some(new));
            }
            // Edited (or from before fingerprints): the player's version stays.
            (Some(_), Some(_)) => {}
        }
    }
    // A starter no longer shipped (retired or renamed) goes too, if the player never edited it.
    let shipped: BTreeSet<String> = files.files().map(|f| format!("{prefix}{}", f.path().to_string_lossy())).collect();
    // This folder's own entries: rules (no prefix) don't reach into `quests/`.
    let ours = |k: &str| k.strip_prefix(prefix).is_some_and(|rest| !rest.contains('/'));
    let retired: Vec<String> = seeded.keys().filter(|k| ours(k) && !shipped.contains(*k)).cloned().collect();
    for key in retired {
        let path = dest.join(&key[prefix.len()..]);
        match std::fs::read(&path).ok().map(|b| fingerprint(&b)) {
            Some(cur) if seeded[&key].as_deref() == Some(cur.as_str()) => {
                std::fs::remove_file(&path).with_context(|| format!("removing {}", path.display()))?;
                seeded.remove(&key);
            }
            // Already gone: forget it.
            None => {
                seeded.remove(&key);
            }
            // Edited: the player's version stays (and stays theirs).
            Some(_) => {}
        }
    }
    if seeded != before {
        let text: String = seeded
            .iter()
            .map(|(k, fp)| match fp {
                Some(fp) => format!("{k}\t{fp}\n"),
                None => format!("{k}\n"),
            })
            .collect();
        std::fs::write(&manifest, text).with_context(|| format!("writing {}", manifest.display()))?;
    }
    Ok(())
}

/// Kinds `data` shows the phone reading. Day lists come with their access (days without calls
/// or photos included); live lists only when something happened.
fn available(data: &DailyData) -> Vec<EventKind> {
    use EventKind::*;
    let lists: [(bool, &[EventKind]); 10] = [
        (!data.steps.is_empty(), &[StepsDaily, StepsReached]),
        (!data.screen.is_empty(), &[ScreenDaily, PhoneBreak, Morning, Night]),
        (!data.calls.is_empty(), &[CallsDaily, Call]),
        (!data.sleep.is_empty(), &[SleepDaily]),
        (!data.photos.is_empty(), &[PhotosDaily, Photo]),
        (!data.workouts.is_empty(), &[Workout]),
        (!data.devices.is_empty(), &[DeviceSession]),
        (!data.visits.is_empty(), &[Visit]),
        (!data.battery.is_empty(), &[BatteryDaily]),
        (!data.moves.is_empty(), &[Move]),
    ];
    lists.into_iter().filter(|(on, _)| *on).flat_map(|(_, k)| k.iter().copied()).collect()
}

/// The phone's UTC offset, from the newest day in `data` (UTC when it has none).
fn local_offset(data: &DailyData) -> FixedOffset {
    let newest = [
        data.steps.last().map(|d| (&d.date, d.offset_seconds)),
        data.screen.last().map(|d| (&d.date, d.offset_seconds)),
        data.calls.last().map(|d| (&d.date, d.offset_seconds)),
        data.photos.last().map(|d| (&d.date, d.offset_seconds)),
        data.sleep.last().map(|d| (&d.date, d.offset_seconds)),
        data.battery.last().map(|d| (&d.date, d.offset_seconds)),
    ]
    .into_iter()
    .flatten()
    .max_by(|a, b| a.0.cmp(b.0));
    newest.and_then(|(_, s)| FixedOffset::east_opt(s)).unwrap_or_else(|| FixedOffset::east_opt(0).expect("zero offset"))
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
    // Megabytes, when Android reports them; the total only with both.
    const MB: u64 = 1_000_000;
    if let Some(m) = d.mobile_bytes {
        data.insert("mobile_mb".into(), (m / MB).into());
        if let Some(w) = d.wifi_bytes {
            data.insert("data_mb".into(), ((m + w) / MB).into());
        }
    }
    for (k, v) in [("first_use", s.first_use), ("last_use", s.last_use)] {
        if let Some(v) = v {
            data.insert(k.into(), v.into());
        }
    }
    day_event(EventKind::ScreenDaily, Source::Phone, "screen", &d.date, d.offset_seconds, data)
}

/// A failed quest into the report (its rules may still pay exp).
/// The last second of local day `date`.
fn day_end(date: &str, offset_seconds: i32) -> Result<DateTime<Utc>> {
    let tz = FixedOffset::east_opt(offset_seconds).context("bad UTC offset")?;
    let day = NaiveDate::parse_from_str(date, "%Y-%m-%d").with_context(|| format!("bad date {date}"))?;
    let last = day.and_time(NaiveTime::from_hms_opt(23, 59, 59).expect("valid time"));
    Ok(tz.from_local_datetime(&last).single().context("ambiguous local time")?.with_timezone(&Utc))
}

/// An event sent as it happens: at `ts`, with a stable `id`. `data` gets `date` and `utc_offset`.
fn live_event(
    kind: EventKind,
    source: Source,
    id: String,
    date: &str,
    offset_seconds: i32,
    ts: DateTime<Utc>,
    mut data: serde_json::Map<String, serde_json::Value>,
) -> Result<(Event, FixedOffset)> {
    let tz = FixedOffset::east_opt(offset_seconds).context("bad UTC offset")?;
    data.insert("date".into(), date.into());
    data.insert("utc_offset".into(), offset_seconds.into());
    let mut ev = Event::new(kind, source, None, serde_json::Value::Object(data));
    ev.id = id;
    ev.ts = ts;
    Ok((ev, tz))
}

fn millis(ms: i64) -> Result<DateTime<Utc>> {
    DateTime::from_timestamp_millis(ms).context("time out of range")
}

fn call_event(c: &CallEnded) -> Result<(Event, FixedOffset)> {
    let data = object(serde_json::json!({ "call_minutes": (c.seconds + 30) / 60, "call_seconds": c.seconds, "direction": c.direction }));
    live_event(EventKind::Call, Source::Phone, format!("call-{}", c.id), &c.date, c.offset_seconds, millis(c.end_millis)?, data)
}

/// The photo log as shots, oldest first: each the first photo of a run in which every photo was
/// taken within [`SHOT_GAP_MS`] of the one before. So holding the shutter is one shot however
/// long it lasts, and a shot keeps its first photo's id.
fn shots(log: &[PhotoTaken]) -> Vec<&PhotoTaken> {
    let mut log: Vec<&PhotoTaken> = log.iter().collect();
    log.sort_by_key(|p| p.taken_millis);
    let mut out = Vec::new();
    let mut last = None;
    for p in log {
        if last.is_none_or(|l| p.taken_millis - l > SHOT_GAP_MS) {
            out.push(p);
        }
        last = Some(p.taken_millis);
    }
    out
}

fn shots_on(shots: &[&PhotoTaken], date: &str) -> u64 {
    shots.iter().filter(|p| p.date == date).count() as u64
}

/// When it was taken, nothing else.
fn photo_event(p: &PhotoTaken) -> Result<(Event, FixedOffset)> {
    live_event(EventKind::Photo, Source::Phone, format!("photo-{}", p.id), &p.date, p.offset_seconds, millis(p.taken_millis)?, serde_json::Map::new())
}

/// Type, length and distance (when recorded), at the time it ended.
fn workout_event(w: &WorkoutDone) -> Result<(Event, FixedOffset)> {
    let mut data = object(serde_json::json!({ "workout": w.workout, "workout_minutes": w.minutes }));
    if let Some(m) = w.distance_meters {
        data.insert("distance_km".into(), ((m as f64 / 10.0).round() / 100.0).into());
    }
    live_event(EventKind::Workout, Source::Health, format!("workout-{}", w.id), &w.date, w.offset_seconds, millis(w.end_millis)?, data)
}

/// The tag and how long, at the time it disconnected.
fn device_event(d: &DeviceSession) -> Result<(Event, FixedOffset)> {
    let data = object(serde_json::json!({ "device": d.device, "device_minutes": d.minutes }));
    live_event(EventKind::DeviceSession, Source::Phone, format!("device-{}", d.id), &d.date, d.offset_seconds, millis(d.end_millis)?, data)
}

/// The tag and how long, at the time it began (so `hours` filters read the arrival).
fn visit_event(v: &Visit) -> Result<(Event, FixedOffset)> {
    let data = object(serde_json::json!({ "place": v.place, "visit_minutes": v.minutes }));
    live_event(EventKind::Visit, Source::Phone, format!("visit-{}", v.id), &v.date, v.offset_seconds, millis(v.start_millis)?, data)
}

/// The kind and how long, at the time it ended.
fn move_event(m: &Move) -> Result<(Event, FixedOffset)> {
    let data = object(serde_json::json!({ "motion": m.motion, "move_minutes": m.minutes }));
    live_event(EventKind::Move, Source::Phone, format!("move-{}", m.id), &m.date, m.offset_seconds, millis(m.end_millis)?, data)
}

/// Samples that span this much of a day count as the whole day.
const BATTERY_FULL_DAY_HOURS: f64 = 12.0;

/// A day's lowest charge and its charges. Samples only see part of a day, so each is kept only
/// when it means what a filter reads into it: over a full day, always; otherwise only a low
/// charge (it got at least that low) and charges seen (at least that many).
fn battery_event(d: &DayBattery) -> Result<(Event, FixedOffset)> {
    let full = d.hours >= BATTERY_FULL_DAY_HOURS;
    let mut data = serde_json::Map::new();
    if full || d.min <= 20 {
        data.insert("battery_min".into(), d.min.into());
    }
    if full || d.charges > 0 {
        data.insert("charges".into(), d.charges.into());
    }
    day_event(EventKind::BatteryDaily, Source::Phone, "battery", &d.date, d.offset_seconds, data)
}

fn photos_event(d: &DayPhotos, shots: u64) -> Result<(Event, FixedOffset)> {
    let data = object(serde_json::json!({ "photos": shots }));
    day_event(EventKind::PhotosDaily, Source::Phone, "photos", &d.date, d.offset_seconds, data)
}

fn break_event(b: &PhoneBreak) -> Result<(Event, FixedOffset)> {
    let data = object(serde_json::json!({ "break_minutes": b.minutes }));
    let id = format!("break-{}", b.start_millis);
    live_event(EventKind::PhoneBreak, Source::Phone, id, &b.date, b.offset_seconds, millis(b.end_millis)?, data)
}

fn morning_event(m: &Morning) -> Result<(Event, FixedOffset)> {
    let data = object(serde_json::json!({ "first_pickup": m.first_pickup }));
    live_event(EventKind::Morning, Source::Phone, format!("morning-{}", m.date), &m.date, m.offset_seconds, millis(m.at_millis)?, data)
}

/// Totals only, after the ignore list; `last_use` only when there was any use.
fn night_event(n: &NightUse, settings: &Settings) -> Result<(Event, FixedOffset)> {
    let (late, last) = settings.summarize_night(n);
    let mut data = object(serde_json::json!({ "late_minutes": late }));
    if let Some(l) = last {
        data.insert("last_use".into(), l.into());
    }
    live_event(EventKind::Night, Source::Phone, format!("night-{}", n.date), &n.date, n.offset_seconds, millis(n.at_millis)?, data)
}

/// Stage totals only when the source records stages.
fn sleep_event(d: &DaySleep) -> Result<(Event, FixedOffset)> {
    let mut data = object(serde_json::json!({ "sleep_minutes": d.sleep_minutes, "bedtime": d.bedtime, "wake": d.wake }));
    for (k, v) in [("deep_minutes", d.deep_minutes), ("rem_minutes", d.rem_minutes)] {
        if let Some(v) = v {
            data.insert(k.into(), v.into());
        }
    }
    day_event(EventKind::SleepDaily, Source::Health, "sleep", &d.date, d.offset_seconds, data)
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
        Counter::Lifetime { sum: None, distinct: None } => {
            // Counting live records (calls, photos) counts those, not days.
            let unit = match rule.trigger.as_slice() {
                [EventKind::Photo] => "photos",
                [EventKind::Call] => "calls",
                [EventKind::Workout] => "workouts",
                [EventKind::DeviceSession] => "sessions",
                [EventKind::Visit] => "visits",
                [EventKind::Move] => "times",
                _ => "days",
            };
            (Some(matching.len() as u64), unit)
        }
        Counter::Lifetime { sum: None, distinct: Some(field) } => {
            let kinds: BTreeSet<&str> = matching.iter().filter_map(|e| e.data[field.as_str()].as_str()).collect();
            (Some(kinds.len() as u64), if field == "place" { "places" } else { "kinds" })
        }
        Counter::StreakDays => {
            let date = |e: &Event| e.data["date"].as_str().and_then(|d| NaiveDate::parse_from_str(d, "%Y-%m-%d").ok());
            let hit: BTreeSet<NaiveDate> = matching.iter().filter_map(|e| date(e)).collect();
            let Some(mut d) = days.iter().copied().filter_map(date).max() else { return (Some(0), "days") };
            // A day still in progress (live records) doesn't break the streak until it's over.
            if !hit.contains(&d) && rule.trigger.iter().any(|k| !DAILY_KINDS.contains(k)) {
                d = d.pred_opt().expect("date in range");
            }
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

    fn at(ts: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(ts).unwrap().with_timezone(&Utc)
    }

    fn day(date: &str) -> NaiveDate {
        NaiveDate::parse_from_str(date, "%Y-%m-%d").unwrap()
    }

    impl Game {
        /// A sync at noon (UTC) on `data.today` whose dice never offer a quest.
        fn record_at(&self, data: &DailyData) -> Result<SyncReport> {
            self.record_with(data, at(&format!("{}T12:00:00Z", data.today)), &mut || 1.0)
        }
    }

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
            ..DayScreen::default()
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
        assert!(game.rules.list.iter().all(|r| r.trigger.iter().all(|k| PHONE_KINDS.contains(k) || k.is_quest())));
    }

    #[test]
    fn finished_days_are_recorded_once_and_today_waits() {
        let home = tempfile::tempdir().unwrap();
        let game = Game::open(home.path()).unwrap();
        let s = steps("2026-11-30", &[("2026-11-28", 12_000), ("2026-11-29", 10_500), ("2026-11-30", 3_000)]);
        let r = game.record_at(&s).unwrap();
        assert_eq!((r.new_days, r.today_steps), (2, 3_000));
        assert!(r.xp >= 12 + 10, "base exp for both days, plus any unlocks: {}", r.xp);
        let names: Vec<&str> = r.unlocks.iter().map(|u| u.name.as_str()).collect();
        assert!(names.iter().any(|n| n.starts_with("Ten Thousand Club")), "{names:?}");
        assert!(r.unlocks.iter().all(|u| !u.text.is_empty()));

        let again = game.record_at(&s).unwrap();
        assert_eq!((again.new_days, again.xp, again.unlocks.len()), (0, 0, 0));

        let sheet = game.sheet().unwrap();
        assert_eq!(sheet.days_recorded, 2);
        assert_eq!(ach(&sheet, "ten_thousand_club").progress, Some(2));
        assert_eq!(ach(&sheet, "forced_march").progress, Some(2));
        assert_eq!(ach(&sheet, "odometer").progress, Some(22_500));
        assert!(ach(&sheet, "ten_thousand_club").tiers[0].unlocked);
        let ten = sheet.recent.iter().find(|u| u.name.starts_with("Ten Thousand Club")).unwrap();
        assert_eq!(ten.title, "Ten Thousand Club", "a banner title drops the ladder tier");
        assert!(!ten.text.is_empty());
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
        game.record_at(&steps("2026-11-30", &[("2026-11-27", 11_000), ("2026-11-28", 2_000), ("2026-11-29", 10_000)])).unwrap();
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
            call_log: vec![call("1", "2026-11-28T18:00:00Z", 35 * 60), call("2", "2026-11-29T18:00:00Z", 30 * 60)],
            ..DailyData::default()
        };
        let r = game.record_at(&data).unwrap();
        assert_eq!((r.new_days, r.today_screen_minutes, r.today_call_minutes), (3, Some(600), Some(90)));
        assert_eq!(r.xp, r.unlocks.iter().map(|u| u.xp).sum::<u64>() + 2 * 15, "screen and call days earn no base exp; each call earns 15");
        let names: Vec<&str> = r.unlocks.iter().map(|u| u.name.as_str()).collect();
        assert!(names.iter().any(|n| n.starts_with("Touch Grass")), "three days under two hours: {names:?}");
        assert!(!names.iter().any(|n| n.starts_with("Eye Strain")), "today's 10 hours isn't recorded yet: {names:?}");

        let again = game.record_at(&data).unwrap();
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
        game.record_at(&DailyData { today: "2026-11-30".into(), screen: vec![day], ..DailyData::default() }).unwrap();
        assert_eq!(ach(&game.sheet().unwrap(), "steady_hands").progress, Some(0));
    }

    #[test]
    fn scroll_apps_count_toward_doomscroll_resistance() {
        let home = tempfile::tempdir().unwrap();
        let game = Game::open(home.path()).unwrap();
        let days: Vec<DayScreen> = (20..27).map(|d| screen(&format!("2026-11-{d}"), 60, 20, 21.0, 25)).collect();
        game.record_at(&DailyData { today: "2026-11-30".into(), screen: days, ..DailyData::default() }).unwrap();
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

    /// Pretend `name` was seeded at an older version, `old`: the file holds it and the
    /// manifest has its fingerprint (`with_fp`) or no fingerprint at all.
    fn seeded_at(home: &Path, name: &str, old: &str, with_fp: bool) {
        std::fs::write(home.join("config/rules").join(name), old).unwrap();
        let manifest = home.join("data").join(MANIFEST);
        let text = std::fs::read_to_string(&manifest).unwrap();
        let line = if with_fp { format!("{name}\t{}", fingerprint(old.as_bytes())) } else { name.to_string() };
        let text: String = text.lines().map(|l| if l.split('\t').next() == Some(name) { line.clone() } else { l.to_string() } + "\n").collect();
        std::fs::write(manifest, text).unwrap();
    }

    #[test]
    fn retired_starter_rules_go_unless_edited() {
        let home = tempfile::tempdir().unwrap();
        drop(Game::open(home.path()).unwrap());
        let rules = home.path().join("config/rules");
        let manifest = home.path().join("data").join(MANIFEST);
        let fp = |s: &str| fingerprint(s.as_bytes());
        let old = "id = \"old_one\"
";
        let edited_old = "id = \"kept_one\"
";
        std::fs::write(rules.join("old_one.toml"), old).unwrap();
        std::fs::write(rules.join("kept_one.toml"), "id = \"kept_one\" # mine
").unwrap();
        let mut text = std::fs::read_to_string(&manifest).unwrap();
        text.push_str(&format!("old_one.toml	{}
kept_one.toml	{}
", fp(old), fp(edited_old)));
        std::fs::write(&manifest, text).unwrap();
        drop(Game::open(home.path()).unwrap());
        assert!(rules.join("quests").read_dir().unwrap().count() > 0, "quests untouched");
        assert!(!rules.join("old_one.toml").exists(), "untouched and retired: removed");
        assert!(rules.join("kept_one.toml").exists(), "edited: the player's now");
        let text = std::fs::read_to_string(&manifest).unwrap();
        assert!(!text.contains("old_one.toml") && text.contains("kept_one.toml"));
    }

    #[test]
    fn untouched_starter_rules_update_and_edited_ones_stay() {
        let home = tempfile::tempdir().unwrap();
        drop(Game::open(home.path()).unwrap());
        let shipped = std::fs::read_to_string(home.path().join("config/rules/odometer.toml")).unwrap();
        let old = shipped.replace("Odometer", "Old Odometer");

        // Written by an older rpg and never touched: updated.
        seeded_at(home.path(), "odometer.toml", &old, true);
        drop(Game::open(home.path()).unwrap());
        assert_eq!(std::fs::read_to_string(home.path().join("config/rules/odometer.toml")).unwrap(), shipped);

        // Edited by the player after rpg wrote it: kept.
        seeded_at(home.path(), "odometer.toml", &old, true);
        let edited = old.replace("at = 100000", "at = 50000");
        std::fs::write(home.path().join("config/rules/odometer.toml"), &edited).unwrap();
        drop(Game::open(home.path()).unwrap());
        assert_eq!(std::fs::read_to_string(home.path().join("config/rules/odometer.toml")).unwrap(), edited);

        // Seeded before fingerprints and different now: can't tell, so kept.
        seeded_at(home.path(), "odometer.toml", &old, false);
        drop(Game::open(home.path()).unwrap());
        assert_eq!(std::fs::read_to_string(home.path().join("config/rules/odometer.toml")).unwrap(), old);

        // Quests update the same way.
        let quest = home.path().join("config/rules/quests/long_haul.toml");
        let shipped_quest = std::fs::read_to_string(&quest).unwrap();
        std::fs::write(&quest, "old").unwrap();
        let manifest = home.path().join("data").join(MANIFEST);
        let text = std::fs::read_to_string(&manifest).unwrap().replace(
            &format!("quests/long_haul.toml\t{}", fingerprint(shipped_quest.as_bytes())),
            &format!("quests/long_haul.toml\t{}", fingerprint(b"old")),
        );
        std::fs::write(&manifest, text).unwrap();
        drop(Game::open(home.path()).unwrap());
        assert_eq!(std::fs::read_to_string(&quest).unwrap(), shipped_quest);
    }

    #[test]
    fn banners_carry_their_sounds_unless_muted() {
        let home = tempfile::tempdir().unwrap();
        let mut game = Game::open(home.path()).unwrap();
        let sounds = home.path().join("config/sounds");
        std::fs::create_dir_all(sounds.join("achievements")).unwrap();
        std::fs::create_dir_all(sounds.join("levels")).unwrap();
        std::fs::write(sounds.join("achievements/ding.mp3"), b"a").unwrap();
        std::fs::write(sounds.join("levels/boom.mp3"), b"l").unwrap();
        let week: Vec<(String, u64)> = (1..=7).map(|d| (format!("2026-11-{:02}", 20 + d), 25_000)).collect();
        let week: Vec<(&str, u64)> = week.iter().map(|(d, s)| (d.as_str(), *s)).collect();
        let r = game.record_at(&steps("2026-11-30", &week[..3])).unwrap();
        assert!(!r.unlocks.is_empty());
        assert!(r.unlocks.iter().all(|u| u.sound.as_deref().is_some_and(|p| p.ends_with("ding.mp3"))));
        assert_eq!(r.level_up_sound.is_some(), !r.level_ups.is_empty(), "a level-up sound only with a level-up");
        assert!(game.sound(&SoundKey::LevelUp).unwrap().ends_with("boom.mp3"));
        assert_eq!(r.volume, 0.8);

        // A pin from Settings: copied in and played; ▶ finds it too.
        let src = tempfile::tempdir().unwrap();
        std::fs::write(src.path().join("gong.ogg"), b"g").unwrap();
        game.import_sound("tier:bronze", &src.path().join("gong.ogg")).unwrap();
        assert!(sounds.join("achievements/bronze/gong.ogg").exists());
        let view = game.sounds_view();
        let bronze = view.slots.iter().find(|s| s.id == "tier:bronze").unwrap();
        assert_eq!((bronze.pinned.as_deref(), bronze.exists), (Some("gong.ogg"), true));
        assert!(game.slot_sound("tier:bronze").unwrap().unwrap().ends_with("gong.ogg"));
        game.clear_sound("tier:bronze").unwrap();
        assert_eq!(game.sounds_view().slots.iter().find(|s| s.id == "tier:bronze").unwrap().pinned, None);

        game.set_config("sound.muted", serde_json::Value::Bool(true)).unwrap();
        let r = game.record_at(&steps("2026-11-30", &week[..6])).unwrap();
        assert!(!r.unlocks.is_empty());
        assert!(r.unlocks.iter().all(|u| u.sound.is_none()));
        assert!(game.slot_sound("achievement").unwrap().is_some(), "▶ plays even when muted");
    }

    #[test]
    fn test_week_has_a_five_day_streak() {
        assert!(TEST_WEEK[..5].iter().all(|&s| s >= 10_000));
        assert!(TEST_WEEK[5] < 10_000);
    }

    /// Dice that always hit, and pick the first of several hits (`long_haul` sorts before
    /// `second_wind`).
    fn lucky() -> impl FnMut() -> f64 {
        || 0.0
    }

    #[test]
    fn yesterday_offers_a_quest_that_today_completes() {
        let home = tempfile::tempdir().unwrap();
        let game = Game::open(home.path()).unwrap();
        // The first sync of Nov 30 (local 01:00) records the 29th and offers a quest for the 30th.
        let r = game.record_with(&steps("2026-11-30", &[("2026-11-29", 12_000)]), at("2026-11-30T09:00:00Z"), &mut lucky()).unwrap();
        let offer = r.offer.expect("offered");
        assert_eq!((offer.quest_id.as_str(), offer.date.as_str(), offer.reward), ("long_haul", "2026-11-30", 300));
        let page = game.quests_page(day("2026-11-30")).unwrap();
        assert_eq!(page.offer.as_ref().map(|o| o.quest_id.as_str()), Some("long_haul"));

        // Mid-minute, as a real tap is: the deadline lands seconds off the end of the day.
        game.accept_quest(at("2026-11-30T16:00:20.5Z")).unwrap();
        let page = game.quests_page(day("2026-11-30")).unwrap();
        assert!(page.offer.is_none());
        let active = page.active.expect("under way");
        assert_eq!((active.steps[0].have, active.steps[0].need), (0, 15_000), "counted in steps, not milestones");
        assert!(active.live, "a step milestone completes it as it happens");
        assert!(active.deadline.starts_with("2026-12-01T17:00:"), "end of the 30th (UTC-8) plus nine hours: {}", active.deadline);

        // A sync during the 30th: the step shows today's count so far.
        let r = game.record_at(&steps("2026-11-30", &[("2026-11-29", 12_000), ("2026-11-30", 6_400)])).unwrap();
        let a = r.active.expect("still under way");
        assert_eq!((a.steps[0].have, a.steps[0].need), (6_400, 15_000));
        assert_eq!(game.quests_page(day("2026-11-30")).unwrap().active.unwrap().steps[0].have, 6_400);

        // The first sync of Dec 1 records the 30th: 16k steps completes it.
        let r = game.record_at(&steps("2026-12-01", &[("2026-11-29", 12_000), ("2026-11-30", 16_000)])).unwrap();
        assert_eq!(r.quests, vec![QuestResult { name: "The Long Haul".into(), tier: "gold".into(), status: "completed", xp: 300, sound: None }]);
        assert!(r.xp >= 16 + 300, "steps plus the quest reward: {}", r.xp);
        let page = game.quests_page(day("2026-12-01")).unwrap();
        assert_eq!((page.chain, page.completed, page.failed), (1, 1, 0));
        assert!(page.active.is_none());
        assert_eq!(page.log[0].reward, Some(300));
        assert_eq!(page.board.iter().find(|b| b.id == "long_haul").unwrap().completions, 1);
    }

    #[test]
    fn only_yesterday_offers_and_one_offer_waits_at_a_time() {
        let home = tempfile::tempdir().unwrap();
        let game = Game::open(home.path()).unwrap();
        let r = game.record_with(&steps("2026-11-30", &[("2026-11-27", 12_000)]), at("2026-11-30T09:00:00Z"), &mut lucky()).unwrap();
        assert!(r.offer.is_none(), "an older day (a backfill) never offers");
        let r = game.record_with(&steps("2026-11-30", &[("2026-11-29", 12_000)]), at("2026-11-30T09:00:00Z"), &mut lucky()).unwrap();
        assert!(r.offer.is_some());
        let mut screen_day = screen("2026-11-29", 300, 40, 23.5, 60);
        screen_day.offset_seconds = OFFSET;
        let data = DailyData { today: "2026-11-30".into(), screen: vec![screen_day], ..DailyData::default() };
        let r = game.record_with(&data, at("2026-11-30T10:00:00Z"), &mut lucky()).unwrap();
        assert!(r.offer.is_none(), "one is already waiting");
    }

    #[test]
    fn passing_and_ignoring_offers_count_as_passes() {
        let home = tempfile::tempdir().unwrap();
        let game = Game::open(home.path()).unwrap();
        game.record_with(&steps("2026-11-30", &[("2026-11-29", 12_000)]), at("2026-11-30T09:00:00Z"), &mut lucky()).unwrap();
        assert!(!game.pass_quest().unwrap());
        assert!(game.quests_page(day("2026-11-30")).unwrap().offer.is_none());
        assert!(game.pass_quest().is_err(), "nothing waiting");
        assert_eq!(rpg_core::quests::state::chain(&game.store).unwrap().passes, 1);

        // Offered on Dec 1 (the 30th's record), never answered: Dec 2's sync passes it.
        let days = [("2026-11-29", 12_000), ("2026-11-30", 12_000)];
        let r = game.record_with(&steps("2026-12-01", &days), at("2026-12-04T09:00:00Z"), &mut lucky()).unwrap();
        assert!(r.offer.is_some(), "cooldowns count in record time, and the 29th's offer was days earlier");
        game.record_at(&steps("2026-12-02", &days)).unwrap();
        assert!(game.quests_page(day("2026-12-02")).unwrap().offer.is_none());
        assert_eq!(rpg_core::quests::state::chain(&game.store).unwrap().passes, 2);
    }

    #[test]
    fn a_quest_whose_day_falls_short_fails_after_the_grace_period() {
        let home = tempfile::tempdir().unwrap();
        let game = Game::open(home.path()).unwrap();
        game.record_with(&steps("2026-11-30", &[("2026-11-29", 12_000)]), at("2026-11-30T09:00:00Z"), &mut lucky()).unwrap();
        game.accept_quest(at("2026-11-30T16:00:00Z")).unwrap();
        // The 30th falls short; the quest stays open until 17:00 UTC on Dec 1.
        let data = steps("2026-12-01", &[("2026-11-30", 9_000)]);
        let r = game.record_with(&data, at("2026-12-01T10:00:00Z"), &mut || 1.0).unwrap();
        assert!(r.quests.is_empty());
        let r = game.record_with(&data, at("2026-12-01T18:00:00Z"), &mut || 1.0).unwrap();
        assert_eq!(r.quests.len(), 1);
        assert_eq!(r.quests[0].status, "failed");
        let page = game.quests_page(day("2026-12-01")).unwrap();
        assert_eq!((page.completed, page.failed, page.active.is_none()), (0, 1, true));
    }

    fn call(id: &str, end: &str, seconds: u64) -> CallEnded {
        let end = at(end);
        let date = end.with_timezone(&FixedOffset::east_opt(OFFSET).unwrap()).date_naive().to_string();
        CallEnded { id: id.into(), date, offset_seconds: OFFSET, end_millis: end.timestamp_millis(), seconds, direction: "outgoing".into() }
    }

    #[test]
    fn todays_milestones_count_the_moment_theyre_seen() {
        let home = tempfile::tempdir().unwrap();
        let game = Game::open(home.path()).unwrap();
        // Mid-afternoon: 10.2k so far today.
        let now = at("2026-11-30T23:00:00Z");
        let r = game.record_with(&steps("2026-11-30", &[("2026-11-30", 10_200)]), now, &mut || 1.0).unwrap();
        let names: Vec<&str> = r.unlocks.iter().map(|u| u.name.as_str()).collect();
        assert!(names.iter().any(|n| n.starts_with("Ten Thousand Club")), "{names:?}");
        assert_eq!(r.new_days, 0, "milestones aren't days");
        let ev = game.store.events_of(&[EventKind::StepsReached], None).unwrap();
        let mut got: Vec<u64> = ev.iter().map(|e| e.data["steps"].as_u64().unwrap()).collect();
        got.sort();
        assert_eq!(got, vec![1_000, 2_000, 3_000, 4_000, 5_000, 6_000, 7_000, 7_500, 8_000, 9_000, 10_000]);
        assert!(ev.iter().all(|e| e.ts == now));
        let step_xp = || {
            let ev = game.store.events_of(&[EventKind::StepsReached, EventKind::StepsDaily], None).unwrap();
            ev.iter().map(|e| game.store.event_xp(&e.id, "steps").unwrap()).sum::<u64>()
        };
        assert_eq!(step_xp(), 100, "10 a thousand, as they're walked");
        // Later the same day, and after midnight: nothing twice, and the day's total still lands.
        let r = game.record_with(&steps("2026-11-30", &[("2026-11-30", 12_600)]), now, &mut || 1.0).unwrap();
        assert!(r.unlocks.iter().all(|u| !u.name.starts_with("Ten Thousand Club")));
        game.record_at(&steps("2026-12-01", &[("2026-11-30", 13_000)])).unwrap();
        assert_eq!(step_xp(), 130, "12k paid during the day, the 13th once read after midnight");
        let milestones = game.store.events_of(&[EventKind::StepsReached], None).unwrap();
        assert_eq!(milestones.iter().filter(|e| !e.data["steps"].as_u64().unwrap().is_multiple_of(1000)).count(), 2, "7.5k, 12.5k");
        assert_eq!(milestones.len(), 15, "13 thousands, 7.5k and 12.5k");
        let sheet = game.sheet().unwrap();
        assert_eq!(ach(&sheet, "ten_thousand_club").progress, Some(1));
        assert_eq!(ach(&sheet, "forced_march").progress, Some(1));
        assert_eq!(ach(&sheet, "odometer").progress, Some(13_000));
    }

    #[test]
    fn a_streak_on_milestones_survives_the_day_in_progress() {
        let home = tempfile::tempdir().unwrap();
        let game = Game::open(home.path()).unwrap();
        game.record_at(&steps("2026-11-30", &[("2026-11-28", 10_500), ("2026-11-29", 11_000), ("2026-11-30", 6_000)])).unwrap();
        assert_eq!(ach(&game.sheet().unwrap(), "forced_march").progress, Some(2), "today's 6k isn't a miss yet");
    }

    #[test]
    fn calls_breaks_and_mornings_land_when_they_happen() {
        let home = tempfile::tempdir().unwrap();
        let game = Game::open(home.path()).unwrap();
        let data = DailyData {
            today: "2026-11-30".into(),
            call_log: vec![call("7", "2026-11-30T20:00:00Z", 75 * 60)],
            breaks: vec![PhoneBreak {
                date: "2026-11-30".into(),
                offset_seconds: OFFSET,
                start_millis: at("2026-11-30T17:00:00Z").timestamp_millis(),
                end_millis: at("2026-11-30T20:30:00Z").timestamp_millis(),
                minutes: 210,
            }],
            mornings: vec![Morning {
                date: "2026-11-30".into(),
                offset_seconds: OFFSET,
                at_millis: at("2026-11-30T17:30:00Z").timestamp_millis(),
                first_pickup: 9.5,
            }],
            ..DailyData::default()
        };
        let r = game.record_at(&data).unwrap();
        let names: Vec<&str> = r.unlocks.iter().map(|u| u.name.as_str()).collect();
        for want in ["Marathon Call", "Off the Grid", "Chatterbox"] {
            assert!(names.iter().any(|n| n.starts_with(want)), "{want}: {names:?}");
        }
        let sheet = game.sheet().unwrap();
        assert_eq!(ach(&sheet, "slow_mornings").progress, Some(1));
        assert_eq!(ach(&sheet, "chatterbox").progress, Some(75));
        assert_eq!(sheet.days_recorded, 0);
        let again = game.record_at(&data).unwrap();
        assert!(again.unlocks.is_empty());
    }

    fn night(date: &str, at: &str, apps: Vec<(&str, u64, f64)>) -> NightUse {
        NightUse {
            date: date.into(),
            offset_seconds: OFFSET,
            at_millis: self::at(at).timestamp_millis(),
            apps: apps
                .into_iter()
                .map(|(id, late, last)| tauri_plugin_phone::NightApp { id: id.into(), late_millis: late * 60_000, last_use: last })
                .collect(),
        }
    }

    #[test]
    fn lights_out_is_decided_over_the_night() {
        let home = tempfile::tempdir().unwrap();
        let game = Game::open(home.path()).unwrap();
        let data = DailyData {
            today: "2026-11-30".into(),
            nights: vec![
                // Down at 22:58, back at 00:05: the calendar day would have passed; the night doesn't.
                night("2026-11-27", "2026-11-28T12:00:00Z", vec![("com.chess", 5, 24.2)]),
                // Only Pixel Stand overnight, which is ignored by default.
                night("2026-11-28", "2026-11-29T12:00:00Z", vec![("com.google.android.apps.dreamliner", 300, 27.0), ("com.chess", 0, 22.5)]),
                // Nothing at all.
                night("2026-11-29", "2026-11-30T12:00:00Z", vec![]),
            ],
            ..DailyData::default()
        };
        game.record_at(&data).unwrap();
        assert_eq!(ach(&game.sheet().unwrap(), "lights_out").progress, Some(2));
        let ev = game.store.event_data("night-2026-11-28").unwrap().unwrap();
        assert_eq!((ev["late_minutes"].as_u64(), ev["last_use"].as_f64()), (Some(0), Some(22.5)));
        assert!(game.store.event_data("night-2026-11-29").unwrap().unwrap().get("last_use").is_none());
    }

    fn failed_quest(name: &str, tier: &str) -> Vec<QuestResult> {
        vec![QuestResult { name: name.into(), tier: tier.into(), status: "failed", xp: 0, sound: None }]
    }

    #[test]
    fn early_night_fails_as_soon_as_the_phone_is_used_late_and_frees_the_next_offer() {
        let home = tempfile::tempdir().unwrap();
        let game = Game::open(home.path()).unwrap();
        let late = |today: &str| DailyData {
            today: today.into(),
            nights: vec![night("2026-11-29", "2026-11-30T12:00:00Z", vec![("com.chess", 30, 24.5)])],
            ..DailyData::default()
        };
        let offer = game.record_with(&late("2026-11-30"), at("2026-11-30T12:30:00Z"), &mut lucky()).unwrap().offer.expect("offered");
        assert_eq!(offer.quest_id, "early_night");
        game.accept_quest(at("2026-11-30T16:00:00Z")).unwrap();

        let tonight = |last: f64| DailyData { tonight: Some(night("2026-11-30", "2026-12-01T12:00:00Z", vec![("com.chess", 0, last)])), ..late("2026-11-30") };
        // 22:00: used until 21:30, still on track.
        let r = game.record_with(&tonight(21.5), at("2026-12-01T06:00:00Z"), &mut || 1.0).unwrap();
        assert!(r.quests.is_empty());
        assert_eq!(r.active.as_ref().map(|a| a.name.as_str()), Some("Early Night"), "the sync reports it for its notification");
        assert!(!game.quests_page(day("2026-11-30")).unwrap().active.expect("under way").live, "the night's record");
        // 23:00: used until 22:54, past 22:30. It fails now, not at 9 am.
        let r = game.record_with(&tonight(22.9), at("2026-12-01T07:00:00Z"), &mut || 1.0).unwrap();
        assert_eq!(r.quests, failed_quest("Early Night", "silver"));
        assert!(r.active.is_none(), "a failed quest's notification goes");
        let page = game.quests_page(day("2026-11-30")).unwrap();
        assert_eq!((page.failed, page.active.is_none()), (1, true));
        assert_eq!(page.log[0].ts.as_deref(), Some("2026-12-01T07:00:00+00:00"));

        // So the first sync of Dec 1 can offer the next quest.
        let r = game.record_with(&steps("2026-12-01", &[("2026-11-30", 16_000)]), at("2026-12-01T08:10:00Z"), &mut lucky()).unwrap();
        assert!(r.offer.is_some());
    }

    #[test]
    fn screen_quests_fail_when_today_goes_over_or_a_day_lands_over() {
        let home = tempfile::tempdir().unwrap();
        let game = Game::open(home.path()).unwrap();
        let busy = DailyData { today: "2026-11-30".into(), screen: vec![screen("2026-11-29", 300, 40, 23.5, 60)], ..DailyData::default() };
        let offer = game.record_with(&busy, at("2026-11-30T09:00:00Z"), &mut lucky()).unwrap().offer.expect("offered");
        assert_eq!(offer.quest_id, "scroll_detox");
        game.accept_quest(at("2026-11-30T16:00:00Z")).unwrap();
        let today = |reddit: u64| DailyData { screen: vec![screen("2026-11-29", 300, 40, 23.5, 60), screen("2026-11-30", 60, 10, 12.0, reddit)], ..busy.clone() };
        assert!(game.record_with(&today(15), at("2026-11-30T20:00:00Z"), &mut || 1.0).unwrap().quests.is_empty());
        let r = game.record_with(&today(25), at("2026-11-30T22:00:00Z"), &mut || 1.0).unwrap();
        assert_eq!(r.quests, failed_quest("Scroll Detox", "silver"));
        assert!(!r.unlocks.iter().any(|u| u.name == "Hold My Beer"), "six hours in isn't a blunder");

        // Unplugged, never seen over during the day: the day's record fails it when it lands,
        // and the same record may offer the next quest.
        let home = tempfile::tempdir().unwrap();
        let game = Game::open(home.path()).unwrap();
        let busy = DailyData { today: "2026-11-30".into(), screen: vec![screen("2026-11-29", 300, 40, 23.5, 10)], ..DailyData::default() };
        let offer = game.record_with(&busy, at("2026-11-30T09:00:00Z"), &mut lucky()).unwrap().offer.expect("offered");
        assert_eq!(offer.quest_id, "unplugged");
        game.accept_quest(at("2026-11-30T16:00:00Z")).unwrap();
        let next = DailyData { today: "2026-12-01".into(), screen: vec![screen("2026-11-30", 200, 30, 23.0, 50)], ..DailyData::default() };
        let r = game.record_with(&next, at("2026-12-01T08:30:00Z"), &mut lucky()).unwrap();
        assert_eq!(r.quests, failed_quest("Unplugged", "gold"));
        assert_eq!(game.quests_page(day("2026-12-01")).unwrap().log[0].ts.as_deref(), Some("2026-12-01T07:59:59+00:00"), "at the day's end");
        assert_eq!(r.offer.map(|o| o.quest_id).as_deref(), Some("scroll_detox"));
    }

    #[test]
    fn failing_a_quest_within_the_hour_is_hold_my_beer() {
        let home = tempfile::tempdir().unwrap();
        let game = Game::open(home.path()).unwrap();
        let busy = DailyData { today: "2026-11-30".into(), screen: vec![screen("2026-11-29", 300, 40, 23.5, 60)], ..DailyData::default() };
        assert_eq!(game.record_with(&busy, at("2026-11-30T09:00:00Z"), &mut lucky()).unwrap().offer.expect("offered").quest_id, "scroll_detox");
        game.accept_quest(at("2026-11-30T16:00:00Z")).unwrap();
        // Already over the scrolling limit at the first sync after accepting.
        let over = DailyData { screen: vec![screen("2026-11-29", 300, 40, 23.5, 60), screen("2026-11-30", 60, 10, 12.0, 25)], ..busy };
        let r = game.record_with(&over, at("2026-11-30T16:30:00Z"), &mut || 1.0).unwrap();
        assert_eq!(r.quests, failed_quest("Scroll Detox", "silver"));
        assert!(r.unlocks.iter().any(|u| u.name == "Hold My Beer"), "{:?}", r.unlocks);
    }

    #[test]
    fn a_ring_someone_quest_completes_right_after_the_call() {
        let home = tempfile::tempdir().unwrap();
        let game = Game::open(home.path()).unwrap();
        let quiet = DailyData { today: "2026-11-30".into(), calls: vec![calls("2026-11-29", 0, 0)], ..DailyData::default() };
        let offer = game.record_with(&quiet, at("2026-11-30T09:00:00Z"), &mut || 0.0).unwrap().offer.expect("offered");
        assert_eq!(offer.quest_id, "ring_someone");
        game.accept_quest(at("2026-11-30T16:00:00Z")).unwrap();
        let data = DailyData { call_log: vec![call("9", "2026-11-30T19:00:00Z", 300)], ..quiet };
        let r = game.record_with(&data, at("2026-11-30T19:05:00Z"), &mut || 1.0).unwrap();
        assert_eq!(r.quests.len(), 1);
        assert_eq!(r.quests[0].status, "completed");
    }

    fn photo(taken: &str) -> PhotoTaken {
        let t = at(taken);
        let date = t.with_timezone(&FixedOffset::east_opt(OFFSET).unwrap()).date_naive().to_string();
        PhotoTaken { id: t.timestamp_millis().to_string(), date, offset_seconds: OFFSET, taken_millis: t.timestamp_millis() }
    }

    fn photo_days(dates: &[&str]) -> Vec<DayPhotos> {
        dates.iter().map(|&date| DayPhotos { date: date.into(), offset_seconds: OFFSET }).collect()
    }

    #[test]
    fn a_burst_is_one_shot() {
        let log: Vec<PhotoTaken> = [
            "2026-11-27T22:00:00.000Z",
            "2026-11-27T22:00:00.000Z", // RAW + JPEG
            "2026-11-27T22:00:01.500Z",
            "2026-11-27T22:00:03.400Z", // held: each within 2 s of the last, 3.4 s from the first
            "2026-11-27T22:00:05.500Z", // 2.1 s later: a new shot
            "2026-11-27T22:10:00.000Z",
        ]
        .map(photo)
        .into();
        let s: Vec<i64> = shots(&log).iter().map(|p| p.taken_millis).collect();
        assert_eq!(s, [log[0].taken_millis, log[4].taken_millis, log[5].taken_millis]);
    }

    #[test]
    fn photos_earn_exp_per_shot_and_count_toward_achievements() {
        let home = tempfile::tempdir().unwrap();
        let game = Game::open(home.path()).unwrap();
        // A 25-frame burst and 24 separate shots one afternoon, 3 the next day, 1 the day after, 2 today.
        let mut log: Vec<PhotoTaken> = (0..25).map(|i| photo(&format!("2026-11-27T21:00:00.{:03}Z", i * 40))).collect();
        log.extend((0..24).map(|i| photo(&format!("2026-11-27T22:{i:02}:00Z"))));
        log.extend(["2026-11-28T20:00:00Z", "2026-11-28T21:00:00Z", "2026-11-28T22:00:00Z", "2026-11-29T20:00:00Z"].map(photo));
        log.extend(["2026-11-30T18:00:00Z", "2026-11-30T19:00:00Z"].map(photo));
        let data = DailyData {
            today: "2026-11-30".into(),
            photos: photo_days(&["2026-11-27", "2026-11-28", "2026-11-29", "2026-11-30"]),
            photo_log: log,
            ..DailyData::default()
        };
        let r = game.record_at(&data).unwrap();
        assert_eq!(r.today_photos, Some(2));
        assert_eq!(r.new_days, 3, "today's photo day isn't over");
        let paid = (25 + 3 + 1 + 2) * 5;
        assert_eq!(r.xp, r.unlocks.iter().map(|u| u.xp).sum::<u64>() + paid, "the burst pays once");
        let names: Vec<&str> = r.unlocks.iter().map(|u| u.name.as_str()).collect();
        assert!(names.iter().any(|n| n.starts_with("Shutterbug")), "31 shots: {names:?}");
        assert!(names.iter().any(|n| n.starts_with("Picture a Day")), "three days running: {names:?}");
        let sheet = game.sheet().unwrap();
        assert_eq!((ach(&sheet, "shutterbug").progress, ach(&sheet, "shutterbug").unit), (Some(31), "photos"));
        assert_eq!(ach(&sheet, "picture_a_day").progress, Some(3));
        // Read again: nothing is recorded or paid twice.
        assert_eq!(game.record_at(&data).unwrap().xp, 0);
    }

    #[test]
    fn the_joke_achievements_unlock() {
        let home = tempfile::tempdir().unwrap();
        let game = Game::open(home.path()).unwrap();
        // UTC-8: 03:30 local is 11:30Z, 23:59:30 local is 07:59:30Z the next day.
        let mut shots: Vec<PhotoTaken> = ["2026-11-28T11:30:00Z", "2026-11-29T07:59:30Z"].map(photo).into();
        shots.extend((0..50).map(|i| photo(&format!("2026-11-29T{:02}:{:02}:00Z", 18 + i / 20, (i % 20) * 3))));
        let mut missed = calls("2026-11-28", 1, 0);
        missed.missed = 5;
        let data = DailyData {
            today: "2026-11-30".into(),
            steps: vec![DaySteps { date: "2026-11-28".into(), offset_seconds: OFFSET, steps: 1_337 }, DaySteps { date: "2026-11-29".into(), offset_seconds: OFFSET, steps: 10_000 }],
            calls: vec![missed],
            call_log: vec![call("1", "2026-11-28T18:00:00Z", 6)],
            photos: photo_days(&["2026-11-28", "2026-11-29", "2026-11-30"]),
            photo_log: shots,
            ..DailyData::default()
        };
        let r = game.record_at(&data).unwrap();
        let names: Vec<&str> = r.unlocks.iter().map(|u| u.name.as_str()).collect();
        for want in ["Pocket Dial", "1337 Steps", "Exactly Ten Thousand", "Witching Hour", "Photo Finish", "Paparazzi", "Bueller?"] {
            assert!(names.iter().any(|n| n.starts_with(want)), "{want}: {names:?}");
        }
        // A ten-minute call isn't a pocket dial.
        let longer = DailyData { call_log: vec![call("2", "2026-11-30T18:00:00Z", 600)], ..DailyData { today: "2026-11-30".into(), ..DailyData::default() } };
        assert!(!game.record_at(&longer).unwrap().unlocks.iter().any(|u| u.name.starts_with("Pocket Dial")));
    }

    fn workout(id: &str, end: &str, minutes: u64, kind: &str, meters: Option<u64>) -> WorkoutDone {
        let end = at(end);
        let local = end.with_timezone(&FixedOffset::east_opt(OFFSET).unwrap());
        WorkoutDone {
            id: id.into(),
            date: local.date_naive().to_string(),
            offset_seconds: OFFSET,
            start_millis: end.timestamp_millis() - minutes as i64 * 60_000,
            end_millis: end.timestamp_millis(),
            minutes,
            workout: kind.into(),
            distance_meters: meters,
        }
    }

    #[test]
    fn workouts_earn_exp_per_minute_and_unlock_their_achievements() {
        let home = tempfile::tempdir().unwrap();
        let game = Game::open(home.path()).unwrap();
        // UTC-8: a 5.2 km run ending 06:30 local, a ride, then yoga today, and a 3-minute "workout".
        let data = DailyData {
            today: "2026-11-30".into(),
            workouts: vec![
                workout("a", "2026-11-28T14:30:00Z", 30, "running", Some(5_210)),
                workout("b", "2026-11-29T20:00:00Z", 45, "cycling", Some(18_000)),
                workout("c", "2026-11-30T18:00:00Z", 20, "yoga", None),
                workout("d", "2026-11-30T19:00:00Z", 3, "other", None),
            ],
            ..DailyData::default()
        };
        let r = game.record_at(&data).unwrap();
        assert_eq!(r.today_workout_minutes, Some(23));
        let paid = (30 + 45 + 20 + 3) * 2;
        assert_eq!(r.xp, r.unlocks.iter().map(|u| u.xp).sum::<u64>() + paid);
        let names: Vec<&str> = r.unlocks.iter().map(|u| u.name.as_str()).collect();
        for want in ["Break a Sweat", "Five K", "Dawn Patrol", "Habit Forming", "Cross Training", "Technically Exercise"] {
            assert!(names.iter().any(|n| n.starts_with(want)), "{want}: {names:?}");
        }
        assert!(!names.iter().any(|n| n.starts_with("Century Ride") || n.starts_with("Marathoner")), "{names:?}");
        let sheet = game.sheet().unwrap();
        assert_eq!((ach(&sheet, "break_a_sweat").progress, ach(&sheet, "break_a_sweat").unit), (Some(4), "workouts"));
        assert_eq!((ach(&sheet, "cross_training").progress, ach(&sheet, "cross_training").unit), (Some(3), "kinds"));
        assert_eq!(ach(&sheet, "iron_will").progress, Some(98));
        assert_eq!(ach(&sheet, "habit_forming").progress, Some(3));
        assert_eq!(game.record_at(&data).unwrap().xp, 0, "nothing is recorded twice");
    }

    #[test]
    fn a_quiet_day_offers_a_workout_quest() {
        let home = tempfile::tempdir().unwrap();
        let game = Game::open(home.path()).unwrap();
        let quiet = steps("2026-11-30", &[("2026-11-29", 2_000)]);
        // Without workouts ever recorded (no access), it isn't offered.
        let other = tempfile::tempdir().unwrap();
        let offer = Game::open(other.path()).unwrap().record_with(&quiet, at("2026-11-30T09:00:00Z"), &mut lucky()).unwrap().offer;
        assert_ne!(offer.map(|o| o.quest_id), Some("get_the_blood_pumping".into()));
        // Every quest after a quiet day hits; the first (by id) is offered.
        let earlier = DailyData { workouts: vec![workout("old", "2026-11-20T17:00:00Z", 30, "running", None)], ..quiet.clone() };
        let offer = game.record_with(&earlier, at("2026-11-30T09:00:00Z"), &mut lucky()).unwrap().offer.expect("offered");
        assert_eq!(offer.quest_id, "get_the_blood_pumping");
        let g = &game;
        g.accept_quest(at("2026-11-30T16:00:00Z")).unwrap();
        let short = DailyData { workouts: vec![workout("x", "2026-11-30T17:00:00Z", 10, "running", None)], ..quiet.clone() };
        assert!(g.record_with(&short, at("2026-11-30T17:05:00Z"), &mut || 1.0).unwrap().quests.is_empty(), "10 minutes is short");
        let real = DailyData { workouts: vec![workout("y", "2026-11-30T19:00:00Z", 25, "running", None)], ..quiet };
        let r = g.record_with(&real, at("2026-11-30T19:05:00Z"), &mut || 1.0).unwrap();
        assert_eq!(r.quests.first().map(|q| q.name.as_str()), Some("Get the Blood Pumping"));
    }

    fn session(device: &str, end: &str, minutes: u64) -> DeviceSession {
        let end = at(end);
        let start = end.timestamp_millis() - minutes as i64 * 60_000;
        DeviceSession {
            id: format!("{device}-{start}"),
            date: end.with_timezone(&FixedOffset::east_opt(OFFSET).unwrap()).date_naive().to_string(),
            offset_seconds: OFFSET,
            start_millis: start,
            end_millis: end.timestamp_millis(),
            minutes,
            device: device.into(),
        }
    }

    #[test]
    fn tagged_device_sessions_unlock_their_achievements() {
        let home = tempfile::tempdir().unwrap();
        let game = Game::open(home.path()).unwrap();
        let data = DailyData {
            today: "2026-11-30".into(),
            devices: vec![
                session("car", "2026-11-28T20:00:00Z", 150),
                session("car", "2026-11-29T18:00:00Z", 2),
                session("headphones", "2026-11-30T01:00:00Z", 200),
                session("watch", "2026-11-30T02:00:00Z", 600),
            ],
            ..DailyData::default()
        };
        let r = game.record_at(&data).unwrap();
        assert_eq!(r.xp, r.unlocks.iter().map(|u| u.xp).sum::<u64>(), "devices earn no base exp");
        let names: Vec<&str> = r.unlocks.iter().map(|u| u.name.as_str()).collect();
        for want in ["Road Trip", "Could Have Walked", "In the Zone"] {
            assert!(names.iter().any(|n| n.starts_with(want)), "{want}: {names:?}");
        }
        let sheet = game.sheet().unwrap();
        assert_eq!((ach(&sheet, "behind_the_wheel").progress, ach(&sheet, "behind_the_wheel").unit), (Some(152), "min"));
        assert_eq!(ach(&sheet, "soundtrack").progress, Some(200), "the watch isn't music");
        assert!(game.record_at(&data).unwrap().unlocks.is_empty(), "nothing is recorded twice");
    }

    fn visit(place: &str, start: &str, minutes: u64) -> Visit {
        let start = at(start);
        let s = start.timestamp_millis();
        Visit {
            id: format!("{place}-{s}"),
            date: start.with_timezone(&FixedOffset::east_opt(OFFSET).unwrap()).date_naive().to_string(),
            offset_seconds: OFFSET,
            start_millis: s,
            end_millis: s + minutes as i64 * 60_000,
            minutes,
            place: place.into(),
        }
    }

    #[test]
    fn visits_to_tagged_places_unlock_their_achievements() {
        let home = tempfile::tempdir().unwrap();
        let game = Game::open(home.path()).unwrap();
        let data = DailyData {
            today: "2026-11-30".into(),
            visits: vec![
                // 06:30 local (UTC-8), for eleven hours.
                visit("work", "2026-11-27T14:30:00Z", 660),
                visit("gym", "2026-11-28T02:00:00Z", 6),
                visit("gym", "2026-11-28T16:00:00Z", 45),
                // 02:00 local.
                visit("home", "2026-11-29T10:00:00Z", 3000),
            ],
            ..DailyData::default()
        };
        let r = game.record_at(&data).unwrap();
        assert_eq!(r.xp, r.unlocks.iter().map(|u| u.xp).sum::<u64>(), "visits earn no base exp");
        let names: Vec<&str> = r.unlocks.iter().map(|u| u.name.as_str()).collect();
        for want in ["Overtime", "First One In", "Just Here for the Wi-Fi", "Gym Rat", "Homebody", "Out Late", "Out and About"] {
            assert!(names.iter().any(|n| n.starts_with(want)), "{want}: {names:?}");
        }
        let sheet = game.sheet().unwrap();
        assert_eq!(ach(&sheet, "gym_rat").progress, Some(1), "a six-minute visit isn't a gym session");
        assert_eq!((ach(&sheet, "out_and_about").progress, ach(&sheet, "out_and_about").unit), (Some(3), "places"));
        assert!(game.record_at(&data).unwrap().unlocks.is_empty(), "nothing is recorded twice");
    }

    fn moved(motion: &str, end: &str, minutes: u64) -> Move {
        let end = at(end);
        let start = end.timestamp_millis() - minutes as i64 * 60_000;
        Move {
            id: format!("{motion}-{start}"),
            date: end.with_timezone(&FixedOffset::east_opt(OFFSET).unwrap()).date_naive().to_string(),
            offset_seconds: OFFSET,
            start_millis: start,
            end_millis: end.timestamp_millis(),
            minutes,
            motion: motion.into(),
        }
    }

    #[test]
    fn walks_rides_and_drives_unlock_their_achievements() {
        let home = tempfile::tempdir().unwrap();
        let game = Game::open(home.path()).unwrap();
        let data = DailyData {
            today: "2026-11-30".into(),
            moves: vec![
                // 19:00 local (UTC-8) the 26th, then a walk a day for three days.
                moved("walking", "2026-11-27T03:30:00Z", 30),
                moved("walking", "2026-11-28T03:30:00Z", 75),
                moved("walking", "2026-11-29T03:30:00Z", 25),
                moved("running", "2026-11-29T16:00:00Z", 2),
                moved("cycling", "2026-11-29T18:00:00Z", 40),
                moved("driving", "2026-11-29T20:00:00Z", 50),
            ],
            ..DailyData::default()
        };
        let r = game.record_at(&data).unwrap();
        assert_eq!(r.xp, r.unlocks.iter().map(|u| u.xp).sum::<u64>(), "moving earns no base exp");
        let names: Vec<&str> = r.unlocks.iter().map(|u| u.name.as_str()).collect();
        for want in ["Walkies", "Daily Constitutional", "The Long Way Round", "Evening Stroll", "Pedal Power", "Late for the Bus", "Mover and Shaker"] {
            assert!(names.iter().any(|n| n.starts_with(want)), "{want}: {names:?}");
        }
        let sheet = game.sheet().unwrap();
        assert_eq!(ach(&sheet, "walkies").progress, Some(3));
        assert_eq!((ach(&sheet, "road_warrior").progress, ach(&sheet, "road_warrior").unit), (Some(50), "min"));
        assert!(game.record_at(&data).unwrap().unlocks.is_empty(), "nothing is recorded twice");
    }

    #[test]
    fn a_screen_heavy_day_offers_a_walk_once_walks_are_tracked() {
        let heavy = |moves: Vec<Move>| DailyData {
            today: "2026-11-30".into(),
            screen: vec![screen("2026-11-29", 360, 40, 22.0, 0)],
            moves,
            ..DailyData::default()
        };
        let offered = |data: &DailyData| {
            let home = tempfile::tempdir().unwrap();
            let game = Game::open(home.path()).unwrap();
            game.record_with(data, at("2026-11-30T09:00:00Z"), &mut lucky()).unwrap().offer.map(|o| o.quest_id)
        };
        assert_ne!(offered(&heavy(vec![])).as_deref(), Some("fresh_air"), "no motion access, no walk quest");
        assert_eq!(offered(&heavy(vec![moved("walking", "2026-11-20T03:30:00Z", 30)])).as_deref(), Some("fresh_air"));
    }

    fn battery(date: &str, min: u32, charges: u32, hours: f64) -> DayBattery {
        DayBattery { date: date.into(), offset_seconds: OFFSET, min, max: 100, charges, hours }
    }

    #[test]
    fn battery_days_count_only_what_the_samples_saw() {
        let home = tempfile::tempdir().unwrap();
        let game = Game::open(home.path()).unwrap();
        let data = DailyData {
            today: "2026-11-30".into(),
            battery: vec![
                // Half a day sampled at 95% or more: not proof it stayed up, nor that it never charged.
                battery("2026-11-25", 95, 0, 6.0),
                battery("2026-11-26", 4, 6, 5.0),
                battery("2026-11-27", 92, 1, 20.0),
                battery("2026-11-28", 35, 0, 18.0),
                // Today is still under way.
                battery("2026-11-30", 3, 0, 10.0),
            ],
            ..DailyData::default()
        };
        let r = game.record_at(&data).unwrap();
        assert_eq!(r.new_days, 4);
        let names: Vec<&str> = r.unlocks.iter().map(|u| u.name.as_str()).collect();
        for want in ["Living on the Edge", "Running on Fumes", "Snack Charging", "Tethered", "Cut the Cord"] {
            assert_eq!(names.iter().filter(|n| n.starts_with(want)).count(), 1, "{want}: {names:?}");
        }
    }

    #[test]
    fn data_use_lands_on_the_screen_day() {
        let home = tempfile::tempdir().unwrap();
        let game = Game::open(home.path()).unwrap();
        let mut hog = screen("2026-11-28", 60, 20, 22.0, 0);
        (hog.mobile_bytes, hog.wifi_bytes) = (Some(6_200_000_000), Some(1_000_000_000));
        let mut quiet = screen("2026-11-29", 60, 20, 22.0, 0);
        (quiet.mobile_bytes, quiet.wifi_bytes) = (Some(20_000_000), Some(60_000_000));
        let unknown = screen("2026-11-27", 60, 20, 22.0, 0);
        let data = DailyData { today: "2026-11-30".into(), screen: vec![unknown, hog, quiet], ..DailyData::default() };
        let r = game.record_at(&data).unwrap();
        let names: Vec<&str> = r.unlocks.iter().map(|u| u.name.as_str()).collect();
        assert!(names.contains(&"Data Hog") && names.contains(&"Analog Day"), "{names:?}");
        assert_eq!(names.iter().filter(|n| **n == "Analog Day").count(), 1, "a day without data stats isn't analog");
    }

    #[test]
    fn a_snapshot_quest_completes_with_todays_first_photo() {
        let home = tempfile::tempdir().unwrap();
        let game = Game::open(home.path()).unwrap();
        let quiet = DailyData { today: "2026-11-30".into(), photos: photo_days(&["2026-11-29"]), ..DailyData::default() };
        let offer = game.record_with(&quiet, at("2026-11-30T09:00:00Z"), &mut || 0.0).unwrap().offer.expect("offered");
        assert_eq!(offer.quest_id, "snapshot");
        game.accept_quest(at("2026-11-30T16:00:00Z")).unwrap();
        let data = DailyData { photo_log: vec![photo("2026-11-30T19:00:00Z")], ..quiet };
        let r = game.record_with(&data, at("2026-11-30T19:05:00Z"), &mut || 1.0).unwrap();
        assert_eq!(r.quests.len(), 1);
        assert_eq!((r.quests[0].name.as_str(), r.quests[0].status), ("Snapshot", "completed"));
    }

    fn sleep_night(date: &str, minutes: u64, bedtime: f64) -> DaySleep {
        DaySleep { date: date.into(), offset_seconds: OFFSET, sleep_minutes: minutes, bedtime, wake: 7.0, deep_minutes: Some(60), rem_minutes: None }
    }

    #[test]
    fn last_nights_sleep_counts_this_morning() {
        let home = tempfile::tempdir().unwrap();
        let game = Game::open(home.path()).unwrap();
        let data = DailyData {
            today: "2026-11-30".into(),
            sleep: (24..=30).map(|d| sleep_night(&format!("2026-11-{d}"), 450, 23.0)).collect(),
            ..DailyData::default()
        };
        let r = game.record_at(&data).unwrap();
        assert_eq!((r.new_days, r.last_sleep_minutes), (7, Some(450)), "this morning's night is in");
        let names: Vec<&str> = r.unlocks.iter().map(|u| u.name.as_str()).collect();
        assert!(names.iter().any(|n| n.starts_with("Well Rested")), "{names:?}");
        let ev = game.store.event_data("sleep-2026-11-30").unwrap().unwrap();
        assert_eq!((ev["deep_minutes"].as_u64(), ev.get("rem_minutes")), (Some(60), None));
        assert_eq!(ach(&game.sheet().unwrap(), "well_rested").progress, Some(7));
        assert_eq!(ach(&game.sheet().unwrap(), "early_to_bed").progress, Some(7));
    }

    #[test]
    fn a_good_night_makes_today_well_rested_from_the_first_sync() {
        let home = tempfile::tempdir().unwrap();
        let game = Game::open(home.path()).unwrap();
        let data = DailyData {
            today: "2026-11-30".into(),
            steps: vec![DaySteps { date: "2026-11-30".into(), offset_seconds: OFFSET, steps: 10_500 }],
            sleep: vec![sleep_night("2026-11-30", 450, 23.0)],
            ..DailyData::default()
        };
        let r = game.record_at(&data).unwrap();
        assert_eq!((r.well_rested, r.newly_rested), (Some(1.25), true));
        // Today's milestones came after the sleep, so their exp has the bonus on top.
        let paid: u64 = r.unlocks.iter().map(|u| u.xp).sum();
        assert!(paid > 0 && r.xp > paid, "{} vs {paid}", r.xp);
        let again = game.record_at(&data).unwrap();
        assert_eq!((again.well_rested, again.newly_rested), (Some(1.25), false), "only the first sync announces it");
    }

    #[test]
    fn a_two_am_night_is_a_night_owl() {
        let home = tempfile::tempdir().unwrap();
        let game = Game::open(home.path()).unwrap();
        let data = DailyData { today: "2026-11-30".into(), sleep: vec![sleep_night("2026-11-30", 300, 26.5)], ..DailyData::default() };
        let names: Vec<String> = game.record_at(&data).unwrap().unlocks.into_iter().map(|u| u.name).collect();
        assert!(names.iter().any(|n| n.starts_with("Night Owl")), "{names:?}");
        assert!(!names.iter().any(|n| n.starts_with("Well Rested")));
    }

    #[test]
    fn starter_quests_all_load() {
        let home = tempfile::tempdir().unwrap();
        let game = Game::open(home.path()).unwrap();
        assert!(game.rule_errors.is_empty(), "{:?}", game.rule_errors);
        assert_eq!(game.rules.quests.len(), STARTER_QUESTS.files().count());
        for q in &game.rules.quests {
            assert!(q.trigger.iter().chain(q.steps.iter().map(|s| &s.kind)).all(|k| PHONE_KINDS.contains(k)), "{}", q.id);
        }
    }

    #[test]
    fn settings_edits_persist() {
        let home = tempfile::tempdir().unwrap();
        let mut game = Game::open(home.path()).unwrap();
        game.set_config("profile.name", serde_json::json!("Adventurer")).unwrap();
        game.set_config("quests.enabled", serde_json::json!(false)).unwrap();
        game.set_app("com.chess", Some("scroll"), false).unwrap();
        let game = Game::open(home.path()).unwrap();
        assert_eq!((game.name(), game.quests_enabled()), ("Adventurer", false));
        assert_eq!(game.settings().categories["com.chess"], "scroll");
        let r = game.record_with(&steps("2026-11-30", &[("2026-11-29", 12_000)]), at("2026-11-30T09:00:00Z"), &mut lucky()).unwrap();
        assert!(r.offer.is_none(), "quests off");
    }
}
