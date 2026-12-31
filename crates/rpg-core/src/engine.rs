//! The engine: one event in, XP gains / unlocks / level-ups out.
use crate::config::Config;
use crate::counters::{evaluate, EvalCtx};
use crate::enrich::FileAge;
use crate::event::{Event, EventKind, CLAUDE};
use crate::quests::{self, state::QuestView};
use crate::records::{self, RecordBroken};
use crate::rested;
use crate::rules::{Announce, Counter, Rule, Rules, Tier};
use crate::store::{NewUnlock, Store};
use crate::xp::level_for;
use anyhow::Result;
use chrono::{DateTime, Duration, FixedOffset, Utc};

#[derive(Debug, Clone, PartialEq)]
pub struct XpGain {
    pub amount: u64,
    pub label: String,
    /// `Some` for the exp an unlock paid: its tier and how it is announced. `None` for base event exp.
    pub achievement: Option<(Tier, Announce)>,
}

#[derive(Debug, Clone)]
pub struct Unlock {
    pub unlock_id: i64,
    /// The stored unlock key: the rule id, or `id.tier` for a ladder step.
    pub rule_id: String,
    /// The id of the rule that fired.
    pub base_rule_id: String,
    /// Stored and in history; a ladder step's includes the tier, e.g. "Committed (Silver)".
    pub name: String,
    /// `name` without the tier, for the banner and toast, which show the tier as color.
    pub title: String,
    pub tier: Tier,
    pub xp: u64,
    /// Banner or toast: the step's setting, else the rule's, else the config's for its tier.
    pub announce: Announce,
    pub findings: serde_json::Value,
    /// Includes this unlock.
    pub unlock_count: u32,
    pub last_unlocked_at: Option<DateTime<Utc>>,
}

/// Skill XP an event earned. Separate from character XP.
#[derive(Debug, Clone, PartialEq)]
pub struct SkillGain {
    pub skill_id: String,
    pub name: String,
    pub amount: u64,
    /// The skill's level after this gain.
    pub level: u32,
}

/// A skill reaching a new level.
#[derive(Debug, Clone, PartialEq)]
pub struct SkillLevelUp {
    pub skill_id: String,
    pub name: String,
    pub level: u32,
}

#[derive(Debug, Clone, Default)]
pub struct Outcome {
    pub xp_gains: Vec<XpGain>,
    pub unlocks: Vec<Unlock>,
    pub level_ups: Vec<u32>,
    pub total_xp: u64,
    pub level: u32,
    pub skill_gains: Vec<SkillGain>,
    pub skill_level_ups: Vec<SkillLevelUp>,
    /// Set when this event advanced or completed the active quest.
    pub quest: Option<QuestView>,
    /// Why the event was discarded before it was stored (an unmatched session end), for the log.
    pub dropped: Option<String>,
}

/// Process one event: record it, update records, award XP, evaluate rules.
///
/// Runs in a single SQLite transaction (rolled back on any error). Assumes
/// single-threaded processing; see `Store::begin_tx`.
pub fn process(
    store: &Store,
    rules: &Rules,
    cfg: &Config,
    ev: &Event,
    file_ages: &[FileAge],
    tz: FixedOffset,
) -> Result<Outcome> {
    in_tx(store, || process_inner(store, rules, cfg, ev, file_ages, tz))
}

/// Run `f` in one transaction: committed if it succeeds, rolled back if anything fails.
pub(crate) fn in_tx<T>(store: &Store, f: impl FnOnce() -> Result<T>) -> Result<T> {
    store.begin_tx()?;
    match f() {
        Ok(out) => {
            if let Err(e) = store.commit_tx() {
                let _ = store.rollback_tx();
                return Err(e);
            }
            Ok(out)
        }
        Err(e) => {
            let _ = store.rollback_tx();
            Err(e)
        }
    }
}

/// The ledger reason for an event's base XP. Any other reason on an event's ledger entries is
/// the name of an achievement it unlocked. Claude sessions keep the label they had as their
/// own kind, so ledger rows from before 0.20 still read as base XP.
pub fn base_label(ev: &Event) -> Option<&'static str> {
    match ev.kind {
        EventKind::Commit => Some("commit"),
        EventKind::MergeConflictResolved => Some("merge conflict"),
        EventKind::Push => Some("push"),
        EventKind::PrOpened => Some("PR opened"),
        EventKind::PrMerged => Some("PR merged"),
        EventKind::ReviewSubmitted => Some("review"),
        EventKind::AgentSessionStart => None,
        EventKind::AgentSessionEnd if ev.data["provider"].as_str() == Some(CLAUDE) => Some("Claude session"),
        EventKind::AgentSessionEnd => Some("Agent session"),
        EventKind::QuestCompleted | EventKind::QuestFailed => None,
        EventKind::StepsDaily | EventKind::StepsReached => Some("steps"),
        EventKind::Call => Some("call"),
        EventKind::Photo => Some("photo"),
        EventKind::Workout => Some("workout"),
        EventKind::ScreenDaily
        | EventKind::CallsDaily
        | EventKind::SleepDaily
        | EventKind::PhoneBreak
        | EventKind::Morning
        | EventKind::Night
        | EventKind::PhotosDaily
        | EventKind::DeviceSession
        | EventKind::Visit
        | EventKind::BatteryDaily
        | EventKind::Move => None,
    }
}

fn base_xp(store: &Store, cfg: &Config, ev: &Event) -> Result<Option<(u64, &'static str)>> {
    let amount = match ev.kind {
        EventKind::Commit => cfg.xp.commit,
        // The concluding commit already earned its XP; only the achievements pay out.
        EventKind::MergeConflictResolved => 0,
        EventKind::Push => cfg.xp.push,
        EventKind::PrOpened => cfg.xp.pr_opened,
        EventKind::PrMerged => cfg.xp.pr_merged,
        EventKind::ReviewSubmitted => cfg.xp.review,
        EventKind::StepsDaily => {
            // What the day's thousands (`steps_reached`) haven't paid already.
            let full = ev.data["steps"].as_u64().unwrap_or(0) / 1000 * cfg.xp.per_1000_steps;
            let mut paid = 0;
            if let Some(date) = ev.data["date"].as_str() {
                for r in store.events_with_field(&[EventKind::StepsReached], "date", date)? {
                    paid += store.event_xp(&r.id, "steps")?;
                }
            }
            full.saturating_sub(paid)
        }
        // Each thousand pays as it's reached, unless its day's total is already in (an older
        // day read again).
        EventKind::StepsReached => {
            let steps = ev.data["steps"].as_u64().unwrap_or(0);
            let day_in = match ev.data["date"].as_str() {
                Some(date) => !store.events_with_field(&[EventKind::StepsDaily], "date", date)?.is_empty(),
                None => true,
            };
            if steps == 0 || !steps.is_multiple_of(1000) || day_in {
                0
            } else {
                cfg.xp.per_1000_steps
            }
        }
        // A call under a minute (a pocket dial, a voicemail greeting) earns nothing.
        EventKind::Call if ev.data["call_minutes"].as_u64().unwrap_or(0) >= 1 => cfg.xp.per_call,
        EventKind::Call => 0,
        // A burst is already one `photo` (rpg-mobile groups them into shots).
        EventKind::Photo => cfg.xp.per_photo,
        // Per minute, so a long hike earns more than a quick stretch.
        EventKind::Workout => ev.data["workout_minutes"].as_u64().unwrap_or(0) * cfg.xp.per_workout_minute,
        EventKind::AgentSessionStart
        | EventKind::QuestCompleted
        | EventKind::QuestFailed
        | EventKind::ScreenDaily
        | EventKind::CallsDaily
        | EventKind::SleepDaily
        | EventKind::PhoneBreak
        | EventKind::Morning
        | EventKind::Night
        | EventKind::PhotosDaily
        | EventKind::DeviceSession
        | EventKind::Visit
        | EventKind::BatteryDaily
        | EventKind::Move => return Ok(None),
        // `derive` has already dropped ends without a start.
        EventKind::AgentSessionEnd => cfg.xp.session(ev.data["provider"].as_str().unwrap_or_default()),
    };
    Ok(base_label(ev).map(|label| (amount, label)))
}

fn process_inner(
    store: &Store,
    rules: &Rules,
    cfg: &Config,
    ev: &Event,
    file_ages: &[FileAge],
    tz: FixedOffset,
) -> Result<Outcome> {
    let mut out = Outcome::default();
    let before = store.total_xp()?;
    out.total_xp = before;
    out.level = level_for(before, &cfg.levels);

    // Excluded repos (`[paths]` in config) are dropped entirely: not stored, so they feed no
    // XP, records, skills or achievements, and don't show on the character sheet.
    if !cfg.paths.allows(ev.repo.as_deref()) {
        return Ok(out);
    }
    // Derived fields (session length, concurrency) are persisted with the event so later
    // history scans and this event's own rules can filter on them.
    let mut derived = ev.clone();
    if let Some(why) = crate::derive::derive(store, &mut derived)? {
        out.dropped = Some(why);
        return Ok(out);
    }
    let ev = &derived;
    if !store.insert_event(ev)? {
        return Ok(out);
    }
    let broken = records::update(store, ev, tz)?;
    if ev.backfill {
        return Ok(out);
    }

    // Skills only count events that count toward the character (not session starts or
    // session ends with no start).
    if let Some((amount, label)) = base_xp(store, cfg, ev)? {
        if amount > 0 {
            store.add_xp(&ev.id, amount, label, None, ev.ts)?;
            out.xp_gains.push(XpGain { amount, label: label.to_string(), achievement: None });
        }
        award_skills(store, rules, cfg, ev, &mut out)?;
    }

    apply_rules(store, rules, cfg, ev, file_ages, tz, &broken, &mut out)?;
    if !ev.kind.is_quest() {
        quests::state::advance(store, rules, cfg, ev, tz, &mut out)?;
    }
    well_rested(store, cfg, ev, tz, &mut out)?;

    finish(store, cfg, before, &mut out)?;
    Ok(out)
}

/// On a well-rested day (see [`rested`]), the extra exp on top of what `ev` earned.
fn well_rested(store: &Store, cfg: &Config, ev: &Event, tz: FixedOffset, out: &mut Outcome) -> Result<()> {
    let earned: u64 = out.xp_gains.iter().map(|g| g.amount).sum();
    if earned == 0 {
        return Ok(());
    }
    let Some(m) = rested::multiplier(store, cfg, ev.ts.with_timezone(&tz).date_naive(), tz)? else {
        return Ok(());
    };
    let bonus = rested::bonus(earned, m);
    if bonus > 0 {
        store.add_xp(&ev.id, bonus, rested::LABEL, None, ev.ts)?;
        out.xp_gains.push(XpGain { amount: bonus, label: rested::LABEL.to_string(), achievement: None });
    }
    Ok(())
}

/// Accept `offer` at `now`. If the work done since its trigger already completes the quest, also
/// returns the `quest_completed` event and its outcome. One transaction.
pub fn accept_quest(
    store: &Store,
    rules: &Rules,
    cfg: &Config,
    offer: &quests::state::Offer,
    now: DateTime<Utc>,
    tz: FixedOffset,
) -> Result<(QuestView, Option<(Event, Outcome)>)> {
    in_tx(store, || {
        let mut out = Outcome::default();
        let before = store.total_xp()?;
        let (view, completed) = quests::state::accept(store, rules, cfg, offer, now, tz, &mut out)?;
        if let Some(ev) = &completed {
            well_rested(store, cfg, ev, tz, &mut out)?;
        }
        finish(store, cfg, before, &mut out)?;
        Ok((view, completed.map(|ev| (ev, out))))
    })
}

/// Fail the active quest if its deadline is before `now`: mark it failed, reset the chain and
/// record a `quest_failed` event (at the deadline) whose rules run like any event's. One transaction.
pub fn expire_quest(
    store: &Store,
    rules: &Rules,
    cfg: &Config,
    now: DateTime<Utc>,
    tz: FixedOffset,
) -> Result<Option<(Event, Outcome, QuestView)>> {
    in_tx(store, || {
        let Some(row) = store.active_quest()? else { return Ok(None) };
        if row.deadline >= now {
            return Ok(None);
        }
        let mut out = Outcome::default();
        let before = store.total_xp()?;
        let (ev, view) = quests::state::fail(store, rules, cfg, &row, row.deadline, tz, &mut out)?;
        finish(store, cfg, before, &mut out)?;
        Ok(Some((ev, out, view)))
    })
}

/// Fail the active quest now if `ev` puts it out of reach: a record of a "stay under" step's
/// kind, in the quest's time, already over its limit. `ev` may be a record still being added to
/// (today's screen time so far), stamped with the time it will have; it isn't stored. The
/// failure is at `ev`'s time or `now`, whichever is earlier. One transaction.
pub fn break_quest(
    store: &Store,
    rules: &Rules,
    cfg: &Config,
    ev: &Event,
    now: DateTime<Utc>,
    tz: FixedOffset,
) -> Result<Option<(Event, Outcome, QuestView)>> {
    in_tx(store, || {
        let Some(row) = store.active_quest()? else { return Ok(None) };
        if !quests::state::out_of_reach(&row, ev) {
            return Ok(None);
        }
        let mut out = Outcome::default();
        let before = store.total_xp()?;
        let (qev, view) = quests::state::fail(store, rules, cfg, &row, ev.ts.min(now), tz, &mut out)?;
        finish(store, cfg, before, &mut out)?;
        Ok(Some((qev, out, view)))
    })
}

/// Fill in the totals and the level-ups since `before` (total exp before the event).
fn finish(store: &Store, cfg: &Config, before: u64, out: &mut Outcome) -> Result<()> {
    out.total_xp = store.total_xp()?;
    out.level = level_for(out.total_xp, &cfg.levels);
    out.level_ups = (level_for(before, &cfg.levels) + 1..=out.level).collect();
    Ok(())
}

/// Run the rules `ev`'s kind triggers, recording their unlocks and exp and adding them to `out`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn apply_rules(
    store: &Store,
    rules: &Rules,
    cfg: &Config,
    ev: &Event,
    file_ages: &[FileAge],
    tz: FixedOffset,
    broken: &[RecordBroken],
    out: &mut Outcome,
) -> Result<()> {
    // Meta rules run last so their counts include this event's unlocks.
    let is_meta = |r: &&Rule| matches!(r.counter, Counter::Meta { .. });
    let ordered = rules.for_kind(ev.kind).filter(|r| !is_meta(r)).chain(rules.for_kind(ev.kind).filter(is_meta));
    for rule in ordered {
        if !rule.filter.matches(ev, tz) {
            continue;
        }
        // Threshold rules unlock each step once (checked in `evaluate`); other single rules
        // keep repeatable/cooldown.
        if !rule.ladder && !rule.counter.is_threshold() {
            if !rule.repeatable && store.unlock_count(&rule.id)? > 0 {
                continue;
            }
            if let (Some(hours), Some(last)) = (rule.cooldown_hours, store.last_unlock_at(&rule.id)?) {
                if ev.ts < last + Duration::hours(hours as i64) {
                    continue;
                }
            }
        }
        let ctx = EvalCtx { ev, store, broken, file_ages, tz, skill_curve: cfg.skill_levels.curve() };
        for f in evaluate(rule, &ctx)? {
            let count = store.unlock_count(&f.unlock_key)?;
            let last = store.last_unlock_at(&f.unlock_key)?;
            // The first unlock of the achievement (for a ladder, of any of its steps) is news.
            let first = cfg.announce.first_banner && !store.rule_ever_unlocked(&rule.id)?;
            let unlock_id = store.insert_unlock(&NewUnlock {
                rule_id: f.unlock_key.clone(),
                name: f.name.clone(),
                tier: f.step.tier.as_str().to_string(),
                xp: f.step.xp,
                context: f.findings.clone(),
                ts: ev.ts,
            })?;
            let announce = match cfg.announce.all {
                Some(all) => all,
                None if first => Announce::Banner,
                None => f.step.announce.or(rule.announce).unwrap_or(cfg.announce.for_tier(f.step.tier)),
            };
            if f.step.xp > 0 {
                store.add_xp(&ev.id, f.step.xp, &f.name, Some(unlock_id), ev.ts)?;
                out.xp_gains.push(XpGain { amount: f.step.xp, label: f.title.clone(), achievement: Some((f.step.tier, announce)) });
            }
            out.unlocks.push(Unlock {
                unlock_id,
                rule_id: f.unlock_key,
                base_rule_id: rule.id.clone(),
                name: f.name,
                title: f.title,
                tier: f.step.tier,
                xp: f.step.xp,
                announce,
                findings: f.findings,
                unlock_count: count + 1,
                last_unlocked_at: last,
            });
        }
    }
    Ok(())
}

fn award_skills(store: &Store, rules: &Rules, cfg: &Config, ev: &Event, out: &mut Outcome) -> Result<()> {
    let curve = cfg.skill_levels.curve();
    for skill in rules.skills.iter().filter(|s| s.xp > 0 && s.matches(ev)) {
        let before = store.skill_xp(&skill.id)?;
        store.add_skill_xp(&ev.id, &skill.id, &skill.name, skill.xp, ev.ts)?;
        let (from, to) = (level_for(before, &curve), level_for(before + skill.xp, &curve));
        out.skill_gains.push(SkillGain { skill_id: skill.id.clone(), name: skill.name.clone(), amount: skill.xp, level: to });
        out.skill_level_ups.extend((from + 1..=to).map(|level| SkillLevelUp {
            skill_id: skill.id.clone(),
            name: skill.name.clone(),
            level,
        }));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::Source;
    use crate::rules::{parse_rule, Announce, Rule};

    fn tz() -> FixedOffset {
        FixedOffset::east_opt(0).unwrap()
    }

    fn at(s: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(s).unwrap().with_timezone(&Utc)
    }

    fn mk(kind: EventKind, ts: &str, data: serde_json::Value) -> Event {
        let mut e = Event::new(kind, Source::Git, Some("r".into()), data);
        e.ts = at(ts);
        e
    }

    /// A bronze rule; `extra` holds the counter/filter (and any other) TOML lines.
    fn rule(id: &str, kind: EventKind, extra: &str, xp: u64) -> Rule {
        let kind = kind.as_str();
        parse_rule(&format!(
            r#"
id = "{id}"
name = "Name {id}"
tier = "bronze"
xp = {xp}
fallback = "f"
trigger = ["{kind}"]
{extra}
"#
        ))
        .unwrap()
    }

    fn run(store: &Store, rules: &Rules, ev: &Event) -> Outcome {
        process(store, rules, &Config::default(), ev, &[], tz()).unwrap()
    }

    #[test]
    fn excluded_repo_counts_for_nothing() {
        let store = Store::open_in_memory().unwrap();
        let rules = Rules {
            list: vec![rule("fb", EventKind::Commit, "counter = { type = \"first\", scope = \"ever\" }", 5)],
            ..Default::default()
        };
        let cfg: Config = toml::from_str("[paths]\nexclude = ['C:/Temp']\n").unwrap();
        let mut e = mk(EventKind::Commit, "2026-01-01T10:00:00Z", serde_json::json!({}));
        e.repo = Some("C:/Temp/scratch".into());
        let o = process(&store, &rules, &cfg, &e, &[], tz()).unwrap();
        assert!(o.xp_gains.is_empty() && o.unlocks.is_empty());
        assert_eq!(store.total_xp().unwrap(), 0);
        // Not stored either, so it can still count if the filter is later removed.
        e.repo = Some("C:/work/app".into());
        let o = process(&store, &rules, &cfg, &e, &[], tz()).unwrap();
        assert_eq!(o.unlocks.len(), 1);
        assert_eq!(store.total_xp().unwrap(), 15);
    }

    #[test]
    fn duplicate_event_yields_nothing() {
        let store = Store::open_in_memory().unwrap();
        let rules = Rules::default();
        let e = mk(EventKind::Commit, "2026-01-01T10:00:00Z", serde_json::json!({}));
        let first = run(&store, &rules, &e);
        assert_eq!(first.total_xp, 10);
        let again = run(&store, &rules, &e);
        assert!(again.xp_gains.is_empty() && again.unlocks.is_empty() && again.level_ups.is_empty());
        assert_eq!(store.total_xp().unwrap(), 10);
    }

    #[test]
    fn backfill_seeds_records_without_xp_or_unlocks() {
        let store = Store::open_in_memory().unwrap();
        let rules = Rules {
            list: vec![rule("pb", EventKind::PrMerged, "counter = { type = \"personal_record\", metric = \"prs_merged_per_day\" }", 7)],
            ..Default::default()
        };
        for i in 0..2 {
            let mut e = mk(EventKind::PrMerged, &format!("2026-01-01T10:0{i}:00Z"), serde_json::json!({}));
            e.backfill = true;
            let o = run(&store, &rules, &e);
            assert!(o.xp_gains.is_empty() && o.unlocks.is_empty());
        }
        assert_eq!(store.total_xp().unwrap(), 0);
        let mut last = Outcome::default();
        for i in 0..3 {
            let e = mk(EventKind::PrMerged, &format!("2026-01-02T10:0{i}:00Z"), serde_json::json!({}));
            last = run(&store, &rules, &e);
        }
        assert_eq!(last.unlocks.len(), 1);
        let u = &last.unlocks[0];
        assert_eq!(u.rule_id, "pb");
        assert_eq!(u.findings["old"], 2.0);
        assert_eq!(u.unlock_count, 1);
        assert_eq!(u.tier, Tier::Bronze);
        // 3 live merges at 100 plus the 7 XP unlock; backfill gave nothing.
        assert_eq!(store.total_xp().unwrap(), 307);
    }

    #[test]
    fn non_repeatable_unlocks_once() {
        let store = Store::open_in_memory().unwrap();
        let rules = Rules { list: vec![rule("any", EventKind::Commit, "", 5)], ..Default::default() };
        let a = run(&store, &rules, &mk(EventKind::Commit, "2026-01-01T10:00:00Z", serde_json::json!({})));
        let b = run(&store, &rules, &mk(EventKind::Commit, "2026-01-01T11:00:00Z", serde_json::json!({})));
        assert_eq!(a.unlocks.len(), 1);
        assert!(b.unlocks.is_empty());
        assert_eq!(store.unlock_count("any").unwrap(), 1);
    }

    #[test]
    fn cooldown_respected() {
        let store = Store::open_in_memory().unwrap();
        let mut r = rule("rep", EventKind::Commit, "", 5);
        r.repeatable = true;
        r.cooldown_hours = Some(2);
        let rules = Rules { list: vec![r], ..Default::default() };
        let t0 = at("2026-01-01T10:00:00Z");
        let at_off = |m: i64| {
            let mut e = Event::new(EventKind::Commit, Source::Git, Some("r".into()), serde_json::json!({}));
            e.ts = t0 + Duration::minutes(m);
            e
        };
        assert_eq!(run(&store, &rules, &at_off(0)).unlocks.len(), 1);
        assert_eq!(run(&store, &rules, &at_off(60)).unlocks.len(), 0);
        let third = run(&store, &rules, &at_off(121));
        assert_eq!(third.unlocks.len(), 1);
        assert_eq!(third.unlocks[0].unlock_count, 2);
        assert!(third.unlocks[0].last_unlocked_at.is_some());
    }

    #[test]
    fn level_up_reported() {
        let store = Store::open_in_memory().unwrap();
        let rules = Rules::default();
        let mut ups = vec![];
        let mut last = Outcome::default();
        for i in 0..10 {
            let e = mk(EventKind::PrMerged, &format!("2026-01-01T10:{i:02}:00Z"), serde_json::json!({}));
            last = run(&store, &rules, &e);
            ups.extend(last.level_ups.clone());
        }
        assert_eq!(ups, vec![2], "level 2 at exactly 1000 exp");
        assert_eq!((last.total_xp, last.level), (1000, 2));
        assert_eq!(last.xp_gains[0], XpGain { amount: 100, label: "PR merged".into(), achievement: None });
    }

    fn claude(kind: EventKind, ts: &str, sid: &str) -> Event {
        let mut e = mk(kind, ts, serde_json::json!({"provider": "claude", "session_id": sid}));
        e.source = Source::Agent;
        e
    }

    #[test]
    fn claude_session_end_without_start_is_dropped() {
        let store = Store::open_in_memory().unwrap();
        let rules = Rules::default();
        let o = run(&store, &rules, &claude(EventKind::AgentSessionEnd, "2026-01-01T10:00:00Z", "s1"));
        assert!(o.xp_gains.is_empty());
        assert!(o.dropped.as_deref().is_some_and(|d| d.contains("s1")), "{:?}", o.dropped);
        assert!(store.events_of(&[EventKind::AgentSessionEnd], None).unwrap().is_empty(), "not stored");

        let start = claude(EventKind::AgentSessionStart, "2026-01-01T11:00:00Z", "s2");
        assert!(run(&store, &rules, &start).xp_gains.is_empty());
        let o = run(&store, &rules, &claude(EventKind::AgentSessionEnd, "2026-01-01T12:00:00Z", "s2"));
        assert_eq!(o.dropped, None);
        assert_eq!(o.xp_gains, vec![XpGain { amount: 15, label: "Claude session".into(), achievement: None }]);
    }

    #[test]
    fn user_rules_on_legacy_claude_kinds_fire_on_claude_sessions_only() {
        let store = Store::open_in_memory().unwrap();
        let only = parse_rule(r#"id = "mine"
name = "Mine"
tier = "bronze"
fallback = "f"
trigger = ["claude_session_end"]
filter = { session_minutes = { min = 1 } }
counter = { type = "each" }
repeatable = true"#)
        .unwrap();
        let mixed = parse_rule(r#"id = "mixed"
name = "Mixed"
tier = "bronze"
fallback = "f"
trigger = ["commit", "claude_session_end"]
repeatable = true"#)
        .unwrap();
        let rules = Rules { list: vec![only, mixed], ..Default::default() };
        let fired = |provider: &str, sid: &str, h: u32| {
            let mut start = claude(EventKind::AgentSessionStart, &format!("2026-01-01T{h:02}:00:00Z"), sid);
            start.data["provider"] = serde_json::json!(provider);
            let mut end = start.clone();
            (end.id, end.kind, end.ts) = (format!("{sid}-end"), EventKind::AgentSessionEnd, start.ts + Duration::minutes(5));
            run(&store, &rules, &start);
            let mut ids: Vec<String> = run(&store, &rules, &end).unlocks.into_iter().map(|u| u.rule_id).collect();
            ids.sort();
            ids
        };
        assert_eq!(fired("claude", "a", 10), ["mine", "mixed"]);
        assert!(fired("codex", "b", 11).is_empty());
        let commit = mk(EventKind::Commit, "2026-01-01T12:00:00Z", serde_json::json!({}));
        assert_eq!(run(&store, &rules, &commit).unlocks.iter().map(|u| u.rule_id.as_str()).collect::<Vec<_>>(), ["mixed"]);
    }

    #[test]
    fn claude_session_xp_key_still_applies_to_claude_only() {
        let store = Store::open_in_memory().unwrap();
        let cfg: Config = toml::from_str("[xp]\nclaude_session = 40\nagent_session = 15").unwrap();
        let rules = Rules::default();
        let codex = |kind, ts| {
            let mut e = claude(kind, ts, "c");
            e.data["provider"] = serde_json::json!("codex");
            process(&store, &rules, &cfg, &e, &[], tz()).unwrap()
        };
        codex(EventKind::AgentSessionStart, "2026-01-01T10:00:00Z");
        assert_eq!(codex(EventKind::AgentSessionEnd, "2026-01-01T10:05:00Z").xp_gains[0].amount, 15);
        process(&store, &rules, &cfg, &claude(EventKind::AgentSessionStart, "2026-01-01T11:00:00Z", "s"), &[], tz()).unwrap();
        let o = process(&store, &rules, &cfg, &claude(EventKind::AgentSessionEnd, "2026-01-01T11:05:00Z", "s"), &[], tz()).unwrap();
        assert_eq!(o.xp_gains, vec![XpGain { amount: 40, label: "Claude session".into(), achievement: None }]);
    }

    #[test]
    fn migrated_claude_start_pairs_with_a_new_end() {
        // A session started before the upgrade (stored as claude_session_start) and ending after it.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rpg.db");
        Store::open(&path)
            .unwrap()
            .exec_raw(
                "INSERT INTO events VALUES('s', 'claude_session_start', '2026-01-01T10:00:00.000Z', 'claude', NULL, 0,
                    '{\"session_id\":\"old\",\"source\":\"startup\"}');
                 UPDATE meta SET value='5' WHERE key='schema_version';",
            )
            .unwrap();
        let store = Store::open(&path).unwrap();
        let o = run(&store, &Rules::default(), &claude(EventKind::AgentSessionEnd, "2026-01-01T13:00:00Z", "old"));
        assert_eq!(o.xp_gains[0].amount, 15);
        let end = &store.events_of(&[EventKind::AgentSessionEnd], None).unwrap()[0];
        assert_eq!(end.data["session_minutes"], 180.0);
    }

    #[test]
    fn agent_ends_match_one_open_launch_per_provider() {
        use EventKind::{AgentSessionEnd as End, AgentSessionStart as Start};
        let store = Store::open_in_memory().unwrap();
        let cfg: Config = toml::from_str("[xp]\nagent_session = 23").unwrap();
        let rules = skills(&[r#"id = "agent"
name = "Agent"
events = ["agent_session_end"]"#]);
        let send = |kind, minute: u32, provider: &str, source: &str| {
            let mut e = mk(kind, &format!("2026-01-01T10:{minute:02}:00Z"), serde_json::json!({
                "session_id": "shared", "provider": provider, "source": source
            }));
            e.source = Source::Agent;
            process(&store, &rules, &cfg, &e, &[], tz()).unwrap()
        };
        assert_eq!(send(Start, 0, "codex", "startup").total_xp, 0);
        assert_eq!(send(End, 1, "other", "").total_xp, 0);
        send(Start, 2, "codex", "compact");
        assert_eq!(send(End, 5, "codex", "").total_xp, 23);
        assert_eq!(send(End, 6, "codex", "").total_xp, 23);
        send(Start, 10, "codex", "resume");
        assert_eq!(send(End, 12, "codex", "").total_xp, 46);
        assert_eq!(store.skill_xp("agent").unwrap(), 20);
        let ends = store.events_of(&[End], None).unwrap();
        assert_eq!(ends.len(), 2);
        assert_eq!(ends[0].data["session_minutes"], 5.0);
        assert_eq!(ends[1].data["session_minutes"], 2.0);
        assert_eq!(ends[1].data["resumed"], true);
    }

    #[test]
    fn failing_step_leaves_no_event_row() {
        let store = Store::open_in_memory().unwrap();
        store.exec_raw("DROP TABLE xp_ledger").unwrap();
        let e = mk(EventKind::Commit, "2026-01-01T10:00:00Z", serde_json::json!({}));
        assert!(process(&store, &Rules::default(), &Config::default(), &e, &[], tz()).is_err());
        assert!(!store.has_prior_event(EventKind::Commit, None, "none").unwrap());
        // The connection is usable again (transaction was closed).
        store.begin_tx().unwrap();
        store.rollback_tx().unwrap();
    }

    fn skills(texts: &[&str]) -> Rules {
        Rules { skills: texts.iter().map(|t| crate::skills::parse_skill(t).unwrap()).collect(), ..Default::default() }
    }

    fn commit_with(ts: &str, paths: &[&str]) -> Event {
        let files: Vec<_> = paths.iter().map(|p| serde_json::json!({ "path": p })).collect();
        mk(EventKind::Commit, ts, serde_json::json!({ "files": files }))
    }

    #[test]
    fn skills_earn_their_own_xp_and_level_up() {
        let store = Store::open_in_memory().unwrap();
        let rules = skills(&[
            "id = \"rust\"
name = \"Rust\"
globs = [\"*.rs\"]
xp = 60
",
            "id = \"docs\"
name = \"Scribe\"
globs = [\"*.md\"]
",
        ]);
        let a = run(&store, &rules, &commit_with("2026-01-01T10:00:00Z", &["src/a.rs", "src/b.rs"]));
        assert_eq!(a.skill_gains, vec![SkillGain { skill_id: "rust".into(), name: "Rust".into(), amount: 60, level: 1 }]);
        assert!(a.skill_level_ups.is_empty());
        assert_eq!(a.total_xp, 10, "skill xp does not add to character xp");

        // Skill level 2 at 100 skill xp (default skill curve).
        let b = run(&store, &rules, &commit_with("2026-01-01T11:00:00Z", &["x.rs", "README.md"]));
        assert_eq!(b.skill_gains.len(), 2);
        assert_eq!(b.skill_level_ups, vec![SkillLevelUp { skill_id: "rust".into(), name: "Rust".into(), level: 2 }]);
        assert_eq!(store.skill_xp("rust").unwrap(), 120);
        assert_eq!(store.skill_xp("docs").unwrap(), 10);
    }

    #[test]
    fn skills_skip_backfill_duplicates_and_unmatched_session_ends() {
        let store = Store::open_in_memory().unwrap();
        let rules = skills(&[
            "id = \"rust\"
name = \"Rust\"
globs = [\"*.rs\"]
",
            "id = \"claude\"
name = \"Claude\"
events = [\"claude_session_start\", \"claude_session_end\"]
",
        ]);
        let mut old = commit_with("2026-01-01T10:00:00Z", &["a.rs"]);
        old.backfill = true;
        assert!(run(&store, &rules, &old).skill_gains.is_empty());
        let e = commit_with("2026-01-01T11:00:00Z", &["a.rs"]);
        assert_eq!(run(&store, &rules, &e).skill_gains.len(), 1);
        assert!(run(&store, &rules, &e).skill_gains.is_empty(), "duplicate event");
        let start = claude(EventKind::AgentSessionStart, "2026-01-01T12:00:00Z", "s");
        assert!(run(&store, &rules, &start).skill_gains.is_empty(), "session starts earn nothing");
        let orphan = claude(EventKind::AgentSessionEnd, "2026-01-01T13:00:00Z", "x");
        assert!(run(&store, &rules, &orphan).skill_gains.is_empty());
        let mut codex_start = claude(EventKind::AgentSessionStart, "2026-01-01T13:30:00Z", "k");
        codex_start.data["provider"] = serde_json::json!("codex");
        let mut codex_end = codex_start.clone();
        (codex_end.id, codex_end.kind, codex_end.ts) = ("ck".into(), EventKind::AgentSessionEnd, at("2026-01-01T13:40:00Z"));
        run(&store, &rules, &codex_start);
        assert!(run(&store, &rules, &codex_end).skill_gains.is_empty(), "the legacy names are Claude only");
        let end = claude(EventKind::AgentSessionEnd, "2026-01-01T14:00:00Z", "s");
        assert_eq!(run(&store, &rules, &end).skill_gains.len(), 1);
    }

    #[test]
    fn count_rule_uses_per_day_counter() {
        let store = Store::open_in_memory().unwrap();
        let rules = Rules { list: vec![rule("c2", EventKind::Commit, "counter = { type = \"per_day\", at = 2 }", 0)], ..Default::default() };
        let a = run(&store, &rules, &mk(EventKind::Commit, "2026-01-01T10:00:00Z", serde_json::json!({})));
        let b = run(&store, &rules, &mk(EventKind::Commit, "2026-01-01T11:00:00Z", serde_json::json!({})));
        assert!(a.unlocks.is_empty());
        assert_eq!(b.unlocks.len(), 1);
    }

    #[test]
    fn filter_gates_rules() {
        let store = Store::open_in_memory().unwrap();
        let mut r = rule("night", EventKind::Commit, "filter = { hours = { start = 0, end = 4 } }", 5);
        r.repeatable = true;
        let rules = Rules { list: vec![r], ..Default::default() };
        assert!(run(&store, &rules, &mk(EventKind::Commit, "2026-01-01T10:00:00Z", serde_json::json!({}))).unlocks.is_empty());
        let o = run(&store, &rules, &mk(EventKind::Commit, "2026-01-01T03:00:00Z", serde_json::json!({})));
        assert_eq!(o.unlocks.len(), 1);
        assert_eq!((o.unlocks[0].tier, o.unlocks[0].xp), (Tier::Bronze, 5));
    }

    /// `n` commits stored directly (no rule evaluation), one minute apart from `start`.
    fn store_commits(store: &Store, n: usize, start: DateTime<Utc>, data: serde_json::Value, backfill: bool) {
        for i in 0..n {
            let mut e = Event::new(EventKind::Commit, Source::Git, Some("r".into()), data.clone());
            e.ts = start + Duration::minutes(i as i64);
            e.backfill = backfill;
            store.insert_event(&e).unwrap();
        }
    }

    fn committed_ladder() -> Rules {
        let r = parse_rule(
            "id=\"committed\"
name=\"Committed\"
fallback=\"f\"
trigger=[\"commit\"]
counter={type=\"lifetime\"}
tiers=[{tier=\"bronze\",at=100,xp=5},{tier=\"silver\",at=1000,xp=50}]",
        )
        .unwrap();
        Rules { list: vec![r], ..Default::default() }
    }

    fn keys(o: &Outcome) -> Vec<&str> {
        o.unlocks.iter().map(|u| u.rule_id.as_str()).collect()
    }

    #[test]
    fn lifetime_counts_filtered_history_including_backfill() {
        let store = Store::open_in_memory().unwrap();
        let rules = Rules {
            list: vec![rule("forty_one", EventKind::Commit, "filter = { message = 'fix' }
at = 41
counter = { type = \"lifetime\" }", 9)],
            ..Default::default()
        };
        let fix = serde_json::json!({ "message": "fix bug" });
        store_commits(&store, 10, at("2026-01-01T00:00:00Z"), fix.clone(), true);
        store_commits(&store, 30, at("2026-01-02T00:00:00Z"), fix.clone(), false);
        // Non-matching commits don't count.
        store_commits(&store, 5, at("2026-01-03T00:00:00Z"), serde_json::json!({ "message": "wip" }), false);
        let wip = mk(EventKind::Commit, "2026-01-04T00:00:00Z", serde_json::json!({ "message": "wip" }));
        assert!(run(&store, &rules, &wip).unlocks.is_empty());
        let e = mk(EventKind::Commit, "2026-01-04T01:00:00Z", fix.clone());
        let o = run(&store, &rules, &e);
        assert_eq!(keys(&o), vec!["forty_one"]);
        assert_eq!(o.unlocks[0].findings, serde_json::json!({ "progress": 41, "at": 41 }));
        // Already unlocked: the next matching commit unlocks nothing.
        let e = mk(EventKind::Commit, "2026-01-04T02:00:00Z", fix);
        assert!(run(&store, &rules, &e).unlocks.is_empty());
    }

    #[test]
    fn threshold_ignores_repeatable_and_cooldown() {
        let store = Store::open_in_memory().unwrap();
        let rules = Rules {
            list: vec![rule("two", EventKind::Commit, "repeatable = true
cooldown_hours = 1
at = 2
counter = { type = \"lifetime\" }", 1)],
            ..Default::default()
        };
        let mut fired = vec![];
        for h in 0..5 {
            let o = run(&store, &rules, &mk(EventKind::Commit, &format!("2026-01-01T0{h}:00:00Z"), serde_json::json!({})));
            fired.push(o.unlocks.len());
        }
        assert_eq!(fired, vec![0, 1, 0, 0, 0]);
    }

    #[test]
    fn ladder_catches_up_on_next_event() {
        let store = Store::open_in_memory().unwrap();
        let rules = committed_ladder();
        store_commits(&store, 150, at("2026-01-01T00:00:00Z"), serde_json::json!({}), false);
        let o = run(&store, &rules, &mk(EventKind::Commit, "2026-01-02T00:00:00Z", serde_json::json!({})));
        assert_eq!(keys(&o), vec!["committed.bronze"]);
        let u = &o.unlocks[0];
        assert_eq!((u.base_rule_id.as_str(), u.name.as_str(), u.tier, u.xp), ("committed", "Committed (Bronze)", Tier::Bronze, 5));
        // The tier shows as color on the banner and toast, so their text leaves it out.
        assert_eq!(u.title, "Committed");
        assert!(o.xp_gains.iter().any(|g| g.achievement.is_some() && g.label == "Committed"), "{:?}", o.xp_gains);
        assert_eq!(u.findings, serde_json::json!({ "progress": 151, "at": 100 }));
    }

    #[test]
    fn disabled_rule_loads_but_never_fires() {
        let store = Store::open_in_memory().unwrap();
        let rules = Rules {
            list: vec![
                rule("off", EventKind::Commit, "enabled = false", 5),
                rule("m", EventKind::Commit, "enabled = false
at = 1
counter = { type = \"meta\", of = \"distinct_unlocks\" }", 5),
                rule("on", EventKind::Commit, "", 1),
            ],
            ..Default::default()
        };
        assert_eq!(rules.list.len(), 3, "a disabled rule stays in the list");
        assert!(!rules.list[0].enabled && rules.list[2].enabled);
        let o = run(&store, &rules, &mk(EventKind::Commit, "2026-01-01T10:00:00Z", serde_json::json!({})));
        assert_eq!(keys(&o), vec!["on"]);
    }

    #[test]
    fn reenabled_ladder_catches_up() {
        let store = Store::open_in_memory().unwrap();
        let mut rules = committed_ladder();
        rules.list[0].enabled = false;
        store_commits(&store, 150, at("2026-01-01T00:00:00Z"), serde_json::json!({}), false);
        let o = run(&store, &rules, &mk(EventKind::Commit, "2026-01-02T00:00:00Z", serde_json::json!({})));
        assert!(o.unlocks.is_empty());
        rules.list[0].enabled = true;
        let o = run(&store, &rules, &mk(EventKind::Commit, "2026-01-02T01:00:00Z", serde_json::json!({})));
        assert_eq!(keys(&o), vec!["committed.bronze"]);
    }

    #[test]
    fn meta_sees_same_event_unlocks() {
        let store = Store::open_in_memory().unwrap();
        // The meta rule is listed first; it still runs after the others.
        let meta = rule("hunter", EventKind::Commit, "at = 2
counter = { type = \"meta\", of = \"distinct_unlocks\" }", 3);
        let rules = Rules {
            list: vec![meta, rule("a", EventKind::Commit, "", 1), rule("b", EventKind::Commit, "", 1)],
            ..Default::default()
        };
        let o = run(&store, &rules, &mk(EventKind::Commit, "2026-01-01T10:00:00Z", serde_json::json!({})));
        assert_eq!(keys(&o), vec!["a", "b", "hunter"]);
        assert_eq!(o.unlocks[2].findings, serde_json::json!({ "progress": 2, "at": 2 }));
        assert_eq!(store.total_xp().unwrap(), 10 + 1 + 1 + 3);
    }

    #[test]
    fn skill_level_rule_reads_this_events_level_ups() {
        let store = Store::open_in_memory().unwrap();
        let mut rules = skills(&["id = \"rust\"
name = \"Rust\"
globs = [\"*.rs\"]
xp = 100
"]);
        rules.list.push(rule("sm", EventKind::Commit, "at = 2
counter = { type = \"skill_level\" }", 4));
        // 100 skill xp reaches level 2 (default skill curve).
        let o = run(&store, &rules, &commit_with("2026-01-01T10:00:00Z", &["a.rs"]));
        assert_eq!(keys(&o), vec!["sm.rust.bronze"]);
        assert_eq!((o.unlocks[0].base_rule_id.as_str(), o.unlocks[0].name.as_str()), ("sm", "Name sm: Rust (Bronze)"));
        assert!(run(&store, &rules, &commit_with("2026-01-01T11:00:00Z", &["b.rs"])).unlocks.is_empty());
    }

    #[test]
    fn announce_resolution_order() {
        let ladder = parse_rule(
            "id=\"lad\"
name=\"Lad\"
fallback=\"f\"
trigger=[\"commit\"]
announce=\"banner\"
counter={type=\"lifetime\"}
tiers=[{tier=\"bronze\",at=100,xp=5},{tier=\"silver\",at=1000,xp=50,announce=\"toast\"}]",
        )
        .unwrap();
        let plain = rule("plain", EventKind::Commit, "", 7);
        let rules = Rules { list: vec![ladder, plain], ..Default::default() };
        let go = |cfg: &Config| {
            let store = Store::open_in_memory().unwrap();
            store_commits(&store, 1200, at("2026-01-01T00:00:00Z"), serde_json::json!({}), false);
            let ev = mk(EventKind::Commit, "2026-01-02T00:00:00Z", serde_json::json!({}));
            let o = process(&store, &rules, cfg, &ev, &[], tz()).unwrap();
            let unlocks: Vec<(String, Announce)> = o.unlocks.iter().map(|u| (u.rule_id.clone(), u.announce)).collect();
            let gains: Vec<Option<(Tier, Announce)>> = o.xp_gains.iter().map(|g| g.achievement).collect();
            (unlocks, gains)
        };
        // Step over rule over config: the rule's banner beats the config, the silver step's toast beats the rule.
        // These are all first unlocks, so `first_banner` is off to see the usual order.
        let (unlocks, gains) = go(&toml::from_str("[announce]\nfirst_banner = false\n").unwrap());
        assert_eq!(
            unlocks,
            vec![
                ("lad.bronze".to_string(), Announce::Banner),
                ("lad.silver".to_string(), Announce::Toast),
                ("plain".to_string(), Announce::Toast),
            ]
        );
        assert_eq!(
            gains,
            vec![
                None,
                Some((Tier::Bronze, Announce::Banner)),
                Some((Tier::Silver, Announce::Toast)),
                Some((Tier::Bronze, Announce::Toast)),
            ]
        );
        // With neither set, the config decides by tier.
        let cfg: Config = toml::from_str("[announce]\nfirst_banner = false\nbronze = \"banner\"\n").unwrap();
        assert_eq!(go(&cfg).0[2], ("plain".to_string(), Announce::Banner));
    }

    #[test]
    fn announce_all_overrides_step_rule_and_tier() {
        let ladder = parse_rule(
            "id=\"lad\"
name=\"Lad\"
fallback=\"f\"
trigger=[\"commit\"]
announce=\"toast\"
counter={type=\"lifetime\"}
tiers=[{tier=\"bronze\",at=100,xp=5},{tier=\"silver\",at=1000,xp=50,announce=\"toast\"}]",
        )
        .unwrap();
        let gold = parse_rule("id=\"g\"\nname=\"G\"\ntier=\"gold\"\nfallback=\"f\"\ntrigger=[\"commit\"]\nannounce=\"banner\"").unwrap();
        let plat = parse_rule("id=\"p\"\nname=\"P\"\ntier=\"platinum\"\nfallback=\"f\"\ntrigger=[\"commit\"]").unwrap();
        let rules = Rules { list: vec![ladder, gold, plat], ..Default::default() };
        let go = |toml_text: &str| {
            let cfg: Config = toml::from_str(toml_text).unwrap();
            let store = Store::open_in_memory().unwrap();
            store_commits(&store, 1200, at("2026-01-01T00:00:00Z"), serde_json::json!({}), false);
            let ev = mk(EventKind::Commit, "2026-01-02T00:00:00Z", serde_json::json!({}));
            let o = process(&store, &rules, &cfg, &ev, &[], tz()).unwrap();
            let gains: Vec<Announce> = o.xp_gains.iter().filter_map(|g| g.achievement.map(|(_, a)| a)).collect();
            let unlocks: Vec<(String, Announce)> = o.unlocks.into_iter().map(|u| (u.rule_id, u.announce)).collect();
            (unlocks, gains)
        };
        let ids = ["lad.bronze", "lad.silver", "g", "p"];
        for want in [Announce::Banner, Announce::Toast] {
            let name = if want == Announce::Banner { "banner" } else { "toast" };
            let (unlocks, gains) = go(&format!("[announce]\nall = \"{name}\"\n"));
            assert_eq!(unlocks, ids.iter().map(|id| (id.to_string(), want)).collect::<Vec<_>>(), "all = {name}");
            assert_eq!(gains, vec![want; 4], "all = {name}");
        }
        // Unset: the step, rule and tier settings decide as usual (first unlocks aside).
        let (unlocks, _) = go("[announce]\nfirst_banner = false\n");
        let got: Vec<Announce> = unlocks.into_iter().map(|(_, a)| a).collect();
        assert_eq!(got, vec![Announce::Toast, Announce::Toast, Announce::Banner, Announce::Banner]);
    }

    #[test]
    fn first_unlock_is_a_banner_then_the_usual_setting() {
        let rules = Rules { list: vec![rule("poly", EventKind::Commit, "repeatable = true\nannounce = \"toast\"", 5)], ..Default::default() };
        let go = |toml_text: &str| {
            let cfg: Config = toml::from_str(toml_text).unwrap();
            let store = Store::open_in_memory().unwrap();
            ["2026-01-01T10:00:00Z", "2026-01-01T11:00:00Z"]
                .iter()
                .map(|ts| {
                    let o = process(&store, &rules, &cfg, &mk(EventKind::Commit, ts, serde_json::json!({})), &[], tz()).unwrap();
                    let gain = o.xp_gains.iter().find_map(|g| g.achievement.map(|(_, a)| a));
                    assert_eq!(gain, Some(o.unlocks[0].announce), "the exp toast agrees with the unlock");
                    o.unlocks[0].announce
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(go(""), vec![Announce::Banner, Announce::Toast]);
        assert_eq!(go("[announce]\nfirst_banner = false\n"), vec![Announce::Toast, Announce::Toast]);
        // An explicit `all` wins over the first-time banner.
        assert_eq!(go("[announce]\nall = \"toast\"\n"), vec![Announce::Toast, Announce::Toast]);
    }

    #[test]
    fn only_a_ladders_first_step_gets_the_first_time_banner() {
        let ladder = parse_rule(
            "id=\"lad\"
name=\"Lad\"
fallback=\"f\"
trigger=[\"commit\"]
announce=\"toast\"
counter={type=\"lifetime\"}
tiers=[{tier=\"bronze\",at=100,xp=5},{tier=\"silver\",at=1000,xp=50},{tier=\"gold\",at=1202,xp=50}]",
        )
        .unwrap();
        let rules = Rules { list: vec![ladder], ..Default::default() };
        let store = Store::open_in_memory().unwrap();
        store_commits(&store, 1200, at("2026-01-01T00:00:00Z"), serde_json::json!({}), false);
        let o = run(&store, &rules, &mk(EventKind::Commit, "2026-01-02T00:00:00Z", serde_json::json!({})));
        let got: Vec<(String, Announce)> = o.unlocks.into_iter().map(|u| (u.rule_id, u.announce)).collect();
        assert_eq!(got, vec![("lad.bronze".to_string(), Announce::Banner), ("lad.silver".to_string(), Announce::Toast)]);
        let o = run(&store, &rules, &mk(EventKind::Commit, "2026-01-02T00:01:00Z", serde_json::json!({})));
        assert_eq!((o.unlocks[0].rule_id.as_str(), o.unlocks[0].announce), ("lad.gold", Announce::Toast));
    }

    #[test]
    fn one_event_unlocks_all_crossed_steps_once() {
        let store = Store::open_in_memory().unwrap();
        let rules = committed_ladder();
        store_commits(&store, 1200, at("2026-01-01T00:00:00Z"), serde_json::json!({}), false);
        let o = run(&store, &rules, &mk(EventKind::Commit, "2026-01-02T00:00:00Z", serde_json::json!({})));
        assert_eq!(keys(&o), vec!["committed.bronze", "committed.silver"]);
        assert_eq!(store.total_xp().unwrap(), 10 + 5 + 50);
        let o = run(&store, &rules, &mk(EventKind::Commit, "2026-01-02T00:01:00Z", serde_json::json!({})));
        assert!(o.unlocks.is_empty());
        assert_eq!(store.unlock_count("committed.bronze").unwrap(), 1);
        assert_eq!(store.unlock_count("committed.silver").unwrap(), 1);
    }

    #[test]
    fn steps_earn_xp_per_full_thousand_and_unlock_a_streak() {
        let store = Store::open_in_memory().unwrap();
        let rules = Rules {
            list: vec![rule("ten_k_streak", EventKind::StepsDaily, "filter = { steps = { min = 10000 } }
counter = { type = \"streak_days\" }
at = 2", 50)],
            ..Rules::default()
        };
        let day = |d: &str, steps: u64| mk(EventKind::StepsDaily, &format!("{d}T23:59:59Z"), serde_json::json!({"date": d, "steps": steps}));
        let o = run(&store, &rules, &day("2026-01-01", 12_345));
        assert_eq!(o.xp_gains[0].amount, 120, "10 per full 1000");
        assert_eq!(o.xp_gains[0].label, "steps");
        assert!(o.unlocks.is_empty());
        let o = run(&store, &rules, &day("2026-01-02", 10_000));
        assert_eq!(o.unlocks.len(), 1, "two 10k days in a row");
        assert_eq!(o.unlocks[0].rule_id, "ten_k_streak");
        assert_eq!(base_label(&mk(EventKind::StepsDaily, "2026-01-02T00:00:00Z", serde_json::json!({}))), Some("steps"));
    }

    #[test]
    fn steps_pay_as_each_thousand_is_reached() {
        let store = Store::open_in_memory().unwrap();
        let rules = Rules::default();
        let reached = |d: &str, steps: u64| {
            let mut ev = mk(EventKind::StepsReached, &format!("{d}T15:00:00Z"), serde_json::json!({ "date": d, "steps": steps }));
            ev.id = format!("reached-{d}-{steps}");
            ev
        };
        let total = |d: &str, steps: u64| {
            let mut ev = mk(EventKind::StepsDaily, &format!("{d}T23:59:59Z"), serde_json::json!({ "date": d, "steps": steps }));
            ev.id = format!("steps-{d}");
            ev
        };
        assert_eq!(run(&store, &rules, &reached("2026-01-02", 1_000)).xp_gains[0].amount, 10);
        assert!(run(&store, &rules, &reached("2026-01-02", 7_500)).xp_gains.is_empty(), "not a thousand");
        run(&store, &rules, &reached("2026-01-02", 2_000));
        // The day's total pays only the rest: 3,400 steps is 30, 20 of it paid.
        assert_eq!(run(&store, &rules, &total("2026-01-02", 3_400)).xp_gains[0].amount, 10);
        assert_eq!(store.total_xp().unwrap(), 30);
        // A day already totalled, read again, doesn't pay twice.
        assert!(run(&store, &rules, &reached("2026-01-02", 3_000)).xp_gains.is_empty());
        assert_eq!(base_label(&mk(EventKind::StepsReached, "2026-01-02T00:00:00Z", serde_json::json!({}))), Some("steps"));
    }

    #[test]
    fn calls_of_a_minute_or_more_earn_xp() {
        let store = Store::open_in_memory().unwrap();
        let rules = Rules::default();
        let call = |id: &str, minutes: u64| {
            let mut ev = mk(EventKind::Call, "2026-01-02T18:00:00Z", serde_json::json!({ "call_minutes": minutes }));
            ev.id = id.into();
            ev
        };
        let o = run(&store, &rules, &call("call-1", 4));
        assert_eq!(o.xp_gains, vec![XpGain { amount: 15, label: "call".into(), achievement: None }]);
        assert!(run(&store, &rules, &call("call-2", 0)).xp_gains.is_empty(), "under half a minute");
    }

    #[test]
    fn a_well_rested_day_multiplies_its_exp() {
        let store = Store::open_in_memory().unwrap();
        let rules = Rules {
            list: vec![rule("walker", EventKind::StepsDaily, "filter = { steps = { min = 10000 } }", 100)],
            ..Rules::default()
        };
        let mut night = mk(EventKind::Night, "2026-01-02T04:00:00Z", serde_json::json!({ "late_minutes": 0 }));
        night.id = "night-2026-01-01".into();
        assert!(run(&store, &rules, &night).xp_gains.is_empty(), "nothing to multiply");
        let day = |d: &str| {
            let mut ev = mk(EventKind::StepsDaily, &format!("{d}T23:59:59Z"), serde_json::json!({ "date": d, "steps": 12_000 }));
            ev.id = format!("steps-{d}");
            ev
        };
        // 120 for the steps and 100 for the achievement, then a quarter of that again.
        let o = run(&store, &rules, &day("2026-01-02"));
        assert_eq!(o.xp_gains.last().unwrap(), &XpGain { amount: 55, label: "Well Rested".into(), achievement: None });
        assert_eq!(o.total_xp, 275);
        // The next day had no good night: no bonus.
        let o = run(&store, &rules, &day("2026-01-03"));
        assert!(o.xp_gains.iter().all(|g| g.label != "Well Rested"));
    }

    #[test]
    fn quest_kinds_earn_no_base_xp() {
        let store = Store::open_in_memory().unwrap();
        let rules = Rules::default();
        let o = run(&store, &rules, &mk(EventKind::QuestCompleted, "2026-01-02T00:00:00Z", serde_json::json!({})));
        assert!(o.xp_gains.is_empty());
        assert_eq!(base_label(&mk(EventKind::QuestFailed, "2026-01-02T00:00:00Z", serde_json::json!({}))), None);
    }
}
