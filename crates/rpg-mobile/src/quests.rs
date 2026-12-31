//! Phone quests. The desktop offers a quest the moment a live event lands and gives a minute to
//! accept; phone events are whole days, recorded after midnight, often in the background. So:
//!
//! - The sync that records yesterday may offer a quest built on it (the quest file's `trigger`
//!   and `filter` match yesterday's day). The offer waits in the store for the rest of today.
//! - Accepting in the app starts it, due at the end of today (plus [`GRACE_HOURS`], so the
//!   records that arrive overnight still count). Today's record completes it.
//! - An offer left alone until tomorrow counts as passed, like an ignored offer on desktop.
use anyhow::{anyhow, Result};
use chrono::{DateTime, Duration, FixedOffset, NaiveDate, NaiveTime, TimeZone, Utc};
use rpg_core::config::Config;
use rpg_core::engine;
use rpg_core::event::{Event, EventKind, Source};
use rpg_core::quests::state::{self, Offer, QuestView, StepView};
use rpg_core::quests::QuestDef;
use rpg_core::rules::Rules;
use rpg_core::store::Store;
use serde::{Deserialize, Serialize};

/// The meta key holding the waiting offer (JSON), or empty.
const OFFER_KEY: &str = "phone_quest_offer";
/// The meta key holding today's step count so far, as of the last sync (JSON [`TodaySteps`]).
const TODAY_STEPS_KEY: &str = "phone_today_steps";

/// Today's steps so far: a "walk N steps" step only hears of milestones, so its progress comes
/// from here.
#[derive(Debug, Serialize, Deserialize, PartialEq)]
struct TodaySteps {
    date: String,
    offset_seconds: i32,
    steps: u64,
}

/// Saves today's step count so far (see [`active`]).
pub fn set_today_steps(store: &Store, date: &str, offset_seconds: i32, steps: u64) -> Result<()> {
    store.meta_set(TODAY_STEPS_KEY, &serde_json::to_string(&TodaySteps { date: date.into(), offset_seconds, steps })?)
}
/// Hours after midnight an accepted quest stays open, for today's records to arrive (the
/// night's comes at 4 am, and a sleeping phone may sync late).
pub const GRACE_HOURS: i64 = 9;

/// An offer waiting for Accept or Pass.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
struct Pending {
    quest_id: String,
    /// The day record that raised it.
    trigger_id: String,
    trigger_kind: EventKind,
    /// The day it's for (`YYYY-MM-DD`, local), and that day's UTC offset.
    date: String,
    offset_seconds: i32,
}

#[derive(Debug, Serialize, Clone, PartialEq)]
pub struct OfferView {
    pub quest_id: String,
    pub name: String,
    pub tier: String,
    pub hint: Option<String>,
    pub text: String,
    pub steps: Vec<String>,
    /// Exp for completing it at the current chain multiplier.
    pub reward: u64,
    pub multiplier: f64,
    /// The multiplier after completing it.
    pub next_multiplier: f64,
    /// Offers passed in a row so far, and how many break the chain.
    pub passes: u32,
    pub max_passes: u32,
    pub date: String,
}

#[derive(Debug, Serialize, Clone, PartialEq)]
pub struct ActiveQuest {
    pub quest_id: String,
    pub name: String,
    pub tier: String,
    pub hint: Option<String>,
    pub steps: Vec<StepRow>,
    pub reward: u64,
    pub deadline: String,
    /// Every step completes as it happens (a photo, a call, a step milestone), not with a whole
    /// day's or night's record.
    pub live: bool,
}

#[derive(Debug, Serialize, Clone, PartialEq)]
pub struct StepRow {
    pub label: String,
    pub have: u32,
    pub need: u32,
}

impl From<&StepView> for StepRow {
    fn from(s: &StepView) -> Self {
        StepRow { label: s.label.clone(), have: s.have, need: s.need }
    }
}

fn pending(store: &Store) -> Result<Option<Pending>> {
    Ok(store.meta_get(OFFER_KEY)?.filter(|s| !s.is_empty()).and_then(|s| serde_json::from_str(&s).ok()))
}

fn clear(store: &Store) -> Result<()> {
    store.meta_set(OFFER_KEY, "")
}

fn def<'a>(rules: &'a Rules, id: &str) -> Option<&'a QuestDef> {
    rules.quests.iter().find(|q| q.id == id)
}

/// Yesterday's record `ev` may raise an offer for `today`: quests on, nothing active or waiting,
/// and the quest's own chance, cooldown and the global gap (counted in day-record time).
/// `available`: kinds the phone is reading now (see [`crate::game`]).
#[allow(clippy::too_many_arguments)]
pub fn maybe_offer(
    store: &Store,
    rules: &Rules,
    cfg: &Config,
    available: &[EventKind],
    ev: &Event,
    tz: FixedOffset,
    today: NaiveDate,
    roll: &mut dyn FnMut() -> f64,
) -> Result<Option<OfferView>> {
    let yesterday = today.pred_opt().map(|d| d.to_string());
    if ev.data["date"].as_str() != yesterday.as_deref() || pending(store)?.is_some() {
        return Ok(None);
    }
    // Only quests the phone can see done: each step's kind is being read now or has been
    // recorded before (so a workout quest waits for workout access, a walk quest for motion).
    let mut quests = Vec::new();
    for q in &rules.quests {
        let mut seen = true;
        for s in &q.steps {
            seen = seen && (available.contains(&s.kind) || store.count_live_events(s.kind)? > 0);
        }
        if seen {
            quests.push(q.clone());
        }
    }
    // `now` = the record's own time: it's "fresh", and cooldowns count in days of records.
    let Some(offer) = state::offer_for(store, &quests, cfg, ev, ev.ts, tz, roll)? else { return Ok(None) };
    let p = Pending {
        quest_id: offer.quest_id.clone(),
        trigger_id: ev.id.clone(),
        trigger_kind: ev.kind,
        date: today.to_string(),
        offset_seconds: tz.local_minus_utc(),
    };
    store.meta_set(OFFER_KEY, &serde_json::to_string(&p)?)?;
    offer_view(store, rules, cfg, &p)
}

/// The waiting offer, if it's for `today`. One for an earlier day was ignored: it counts as a
/// pass and is cleared. One whose quest file is gone is just cleared.
pub fn current_offer(store: &Store, rules: &Rules, cfg: &Config, today: NaiveDate) -> Result<Option<OfferView>> {
    let Some(p) = pending(store)? else { return Ok(None) };
    if p.date < today.to_string() {
        state::pass(store, &cfg.quests)?;
        clear(store)?;
        return Ok(None);
    }
    let view = offer_view(store, rules, cfg, &p)?;
    if view.is_none() {
        clear(store)?;
    }
    Ok(view)
}

fn offer_view(store: &Store, rules: &Rules, cfg: &Config, p: &Pending) -> Result<Option<OfferView>> {
    let Some(d) = def(rules, &p.quest_id) else { return Ok(None) };
    let ch = state::chain(store)?;
    let mult = state::multiplier(ch.n, &cfg.quests);
    Ok(Some(OfferView {
        quest_id: d.id.clone(),
        name: d.name.clone(),
        tier: d.tier.as_str().to_string(),
        hint: d.hint.clone(),
        text: d.fallback.clone(),
        steps: d.steps.iter().map(|s| s.label.clone()).collect(),
        reward: state::reward(d.xp, mult),
        multiplier: mult,
        next_multiplier: state::multiplier(ch.n + 1, &cfg.quests),
        passes: ch.passes,
        max_passes: cfg.quests.max_passes,
        date: p.date.clone(),
    }))
}

/// When a quest accepted for local day `date` closes: its end, plus [`GRACE_HOURS`].
fn due(date: &str, offset_seconds: i32) -> Result<DateTime<Utc>> {
    let tz = FixedOffset::east_opt(offset_seconds).ok_or_else(|| anyhow!("bad UTC offset"))?;
    let day = NaiveDate::parse_from_str(date, "%Y-%m-%d")?;
    let midnight = day.succ_opt().ok_or_else(|| anyhow!("date out of range"))?.and_time(NaiveTime::MIN);
    let end = tz.from_local_datetime(&midnight).single().ok_or_else(|| anyhow!("ambiguous local time"))?;
    Ok(end.with_timezone(&Utc) + Duration::hours(GRACE_HOURS))
}

/// Start the waiting offer's quest at `now`.
pub fn accept(store: &Store, rules: &Rules, cfg: &Config, now: DateTime<Utc>) -> Result<QuestView> {
    let p = pending(store)?.ok_or_else(|| anyhow!("no quest offer is waiting"))?;
    let d = def(rules, &p.quest_id).ok_or_else(|| anyhow!("quest `{}` no longer exists", p.quest_id))?;
    if state::active_view(store)?.is_some() {
        return Err(anyhow!("a quest is already under way"));
    }
    let deadline = due(&p.date, p.offset_seconds)?;
    if deadline <= now {
        clear(store)?;
        return Err(anyhow!("this offer has expired"));
    }
    let trigger = Event {
        id: p.trigger_id.clone(),
        kind: p.trigger_kind,
        ts: now,
        source: Source::Phone,
        repo: None,
        backfill: false,
        data: serde_json::json!({}),
    };
    let ch = state::chain(store)?;
    let mult = state::multiplier(ch.n, &cfg.quests);
    let offer = Offer {
        quest_id: d.id.clone(),
        name: d.name.clone(),
        tier: d.tier,
        fallback: d.fallback.clone(),
        flavor: d.flavor.clone(),
        minutes: ((deadline - now).num_seconds() as f64 / 60.0).ceil() as u32,
        step_labels: d.steps.iter().map(|s| s.label.clone()).collect(),
        xp: d.xp,
        multiplier: mult,
        next_multiplier: state::multiplier(ch.n + 1, &cfg.quests),
        reward: state::reward(d.xp, mult),
        passes: ch.passes,
        max_passes: cfg.quests.max_passes,
        has_github_step: false,
        binding: state::bind(d.same, &trigger),
        trigger,
        steps: d.steps.clone(),
    };
    let tz = FixedOffset::east_opt(p.offset_seconds).ok_or_else(|| anyhow!("bad UTC offset"))?;
    // The binding has no `since`, so only what's done from now on counts, not work since the trigger.
    let (view, _) = engine::accept_quest(store, rules, cfg, &offer, now, tz)?;
    clear(store)?;
    Ok(view)
}

/// Turn the waiting offer down. Returns whether that broke the chain.
pub fn pass(store: &Store, cfg: &Config) -> Result<bool> {
    if pending(store)?.is_none() {
        return Err(anyhow!("no quest offer is waiting"));
    }
    let broke = state::pass(store, &cfg.quests)?;
    clear(store)?;
    Ok(broke)
}

/// A step's `filter = { steps = { min = N } }`, as written.
fn steps_target(q: &rpg_core::quests::QuestStep) -> Option<u32> {
    let min = q.source.get("filter")?.get("steps")?.get("min")?;
    min.as_integer().map(|n| n as f64).or_else(|| min.as_float()).map(|n| n.ceil() as u32)
}

pub fn active(store: &Store, rules: &Rules) -> Result<Option<ActiveQuest>> {
    let Some(v) = state::active_view(store)? else { return Ok(None) };
    let d = def(rules, &v.quest_id);
    // Today's steps, when they're for the quest's day: the one whose deadline they'd give. An
    // accepted quest's deadline counts whole minutes from accepting, so it can be up to a minute off.
    let steps_today = store
        .meta_get(TODAY_STEPS_KEY)?
        .and_then(|s| serde_json::from_str::<TodaySteps>(&s).ok())
        .filter(|t| due(&t.date, t.offset_seconds).is_ok_and(|due| (due - v.deadline).num_seconds().abs() < 120))
        .map(|t| t.steps);
    let steps = v
        .steps
        .iter()
        .enumerate()
        .map(|(i, s)| {
            let row = StepRow::from(s);
            // "Walk N steps": count steps toward N rather than the one milestone event it waits for.
            let target = d
                .and_then(|d| d.steps.get(i))
                .filter(|q| q.kind == EventKind::StepsReached && q.label == s.label)
                .and_then(steps_target);
            match (target, steps_today) {
                (Some(need), _) if row.have >= row.need => StepRow { have: need, need, ..row },
                // Short of done until the engine sees the milestone, even if the count got there.
                (Some(need), have) => StepRow { have: have.unwrap_or(0).min(u64::from(need.saturating_sub(1))) as u32, need, ..row },
                (None, _) => row,
            }
        })
        .collect();
    Ok(Some(ActiveQuest {
        hint: d.and_then(|d| d.hint.clone()),
        live: d.is_some_and(|d| d.steps.iter().all(|s| !crate::game::DAILY_KINDS.contains(&s.kind) && s.kind != EventKind::Night)),
        quest_id: v.quest_id,
        name: v.name,
        tier: v.tier.as_str().to_string(),
        steps,
        reward: v.reward,
        deadline: v.deadline.to_rfc3339(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn due_is_the_end_of_the_day_plus_grace() {
        let d = due("2026-11-30", -6 * 3600).unwrap();
        assert_eq!(d.to_rfc3339(), "2026-12-01T15:00:00+00:00", "midnight CST is 06:00 UTC, plus nine hours");
    }
}
