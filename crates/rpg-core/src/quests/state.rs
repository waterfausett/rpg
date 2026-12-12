//! Quest state: offers, the active quest's steps, the chain, completion and expiry.
//!
//! An accepted quest is a `quests` row. Its `steps` column is a snapshot of the definition's
//! steps (`[{ "kind", "filter", "count", "label" }]`, `filter` being the step's filter table as
//! written), so editing or deleting the quest file never changes a quest in progress.
use super::def::{QuestDef, QuestStep, Same};
use crate::config::{Config, QuestsConfig};
use crate::engine::{apply_rules, in_tx, DropFrom, DropSource, Outcome, XpGain};
use crate::event::{Event, EventKind, Source};
use crate::filters::{Filter, RawFilter};
use crate::github;
use crate::loot::{drops, effects, Effect, ItemDef};
use crate::records;
use crate::rules::{Flavor, Rules, Tier};
use crate::store::{NewQuest, QuestRow, Store};
use anyhow::Result;
use chrono::{DateTime, Duration, FixedOffset, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

pub const QUEST_CHAIN: &str = "quest_chain";
pub const QUEST_BEST_CHAIN: &str = "quest_best_chain";
pub const QUEST_PASSES: &str = "quest_passes";
pub const QUEST_LAST_OFFER: &str = "quest_last_offer";

/// Only events this recent can raise an offer. GitHub events also get the poll interval, since
/// they arrive up to `poll_minutes` late.
const FRESH_MINUTES: i64 = 5;

/// The meta key holding when quest `id` was last offered.
pub fn last_offer_key(id: &str) -> String {
    format!("{QUEST_LAST_OFFER}:{id}")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Chain {
    /// Completions in a row (0 after a reset).
    pub n: u32,
    pub best: u32,
    /// Offers passed (or ignored) in a row.
    pub passes: u32,
}

fn meta_u32(store: &Store, key: &str) -> Result<u32> {
    Ok(store.meta_get(key)?.and_then(|v| v.parse().ok()).unwrap_or(0))
}

fn set_meta_u32(store: &Store, key: &str, v: u32) -> Result<()> {
    store.meta_set(key, &v.to_string())
}

fn meta_time(store: &Store, key: &str) -> Result<Option<DateTime<Utc>>> {
    Ok(store
        .meta_get(key)?
        .and_then(|v| DateTime::parse_from_rfc3339(&v).ok())
        .map(|t| t.with_timezone(&Utc)))
}

pub fn chain(store: &Store) -> Result<Chain> {
    Ok(Chain {
        n: meta_u32(store, QUEST_CHAIN)?,
        best: meta_u32(store, QUEST_BEST_CHAIN)?,
        passes: meta_u32(store, QUEST_PASSES)?,
    })
}

/// `min(1 + chain_step × n, chain_max)`.
pub fn multiplier(n: u32, cfg: &QuestsConfig) -> f64 {
    (1.0 + cfg.chain_step * n as f64).min(cfg.chain_max)
}

/// `floor(xp × mult)`, with a little slack so float error never drops a whole point.
pub fn reward(xp: u64, mult: f64) -> u64 {
    (xp as f64 * mult + 1e-9).floor().max(0.0) as u64
}

/// What later events must share with the trigger (`same` in the quest file). An unset field
/// is no constraint.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Binding {
    pub repo: Option<String>,
    pub branch: Option<String>,
    pub pr_url: Option<String>,
}

/// The repo an event belongs to for `same`: its GitHub repo when it knows it (so clones and
/// GitHub events agree), else its own `repo`.
fn resolved_repo(ev: &Event) -> Option<String> {
    ev.data["github_repo"].as_str().filter(|g| !g.is_empty()).map(str::to_string).or_else(|| ev.repo.clone())
}

fn data_str(ev: &Event, key: &str) -> Option<String> {
    ev.data[key].as_str().map(str::to_string)
}

pub fn bind(same: Option<Same>, trigger: &Event) -> Binding {
    match same {
        None => Binding::default(),
        Some(Same::Repo) => Binding { repo: resolved_repo(trigger), ..Default::default() },
        Some(Same::Branch) => Binding { repo: resolved_repo(trigger), branch: data_str(trigger, "branch"), pr_url: None },
        Some(Same::Pr) => Binding { pr_url: data_str(trigger, "url"), ..Default::default() },
    }
}

impl Binding {
    fn matches(&self, ev: &Event) -> bool {
        let same = |want: &Option<String>, got: Option<String>| want.as_ref().is_none_or(|w| got.as_ref() == Some(w));
        // GitHub owner/name is case-insensitive (as the combo counter treats it).
        let same_repo = self.repo.as_ref().is_none_or(|w| resolved_repo(ev).is_some_and(|g| g.eq_ignore_ascii_case(w)));
        same_repo && same(&self.branch, data_str(ev, "branch")) && same(&self.pr_url, data_str(ev, "url"))
    }
}

/// A step rebuilt from a row's snapshot. `filter` is `None` when the snapshot can't be read:
/// such a step matches nothing.
struct SnapStep {
    kind: Option<EventKind>,
    filter: Option<Filter>,
    need: u32,
    label: String,
}

impl SnapStep {
    fn matches(&self, ev: &Event, tz: FixedOffset) -> bool {
        self.kind == Some(ev.kind) && self.filter.as_ref().is_some_and(|f| f.matches(ev, tz))
    }
}

fn snapshot(steps: &[QuestStep]) -> Value {
    Value::Array(
        steps
            .iter()
            .map(|s| {
                let filter = s.source.get("filter").and_then(|f| serde_json::to_value(f).ok()).unwrap_or_else(|| json!({}));
                json!({ "kind": s.kind, "filter": filter, "count": s.count, "label": s.label })
            })
            .collect(),
    )
}

fn snap_steps(steps: &Value) -> Vec<SnapStep> {
    let Some(items) = steps.as_array() else { return vec![] };
    items
        .iter()
        .map(|s| {
            let kind: Option<EventKind> = serde_json::from_value(s["kind"].clone()).ok();
            let raw = if s["filter"].is_null() { Some(RawFilter::default()) } else { serde_json::from_value(s["filter"].clone()).ok() };
            let filter = raw.and_then(|r| Filter::try_from(r).ok());
            let need = s["count"].as_u64().map_or(1, |c| c.clamp(1, u32::MAX as u64) as u32);
            let label = s["label"].as_str().map(str::to_string).unwrap_or_else(|| kind.map_or("?", |k| k.as_str()).to_string());
            SnapStep { kind, filter, need, label }
        })
        .collect()
}

fn is_github_kind(k: EventKind) -> bool {
    matches!(k, EventKind::PrOpened | EventKind::PrMerged | EventKind::ReviewSubmitted)
}

fn parse_tier(s: &str) -> Tier {
    serde_json::from_value(Value::String(s.to_string())).unwrap_or(Tier::Bronze)
}

#[derive(Debug, Clone)]
pub struct Offer {
    pub quest_id: String,
    pub name: String,
    pub tier: Tier,
    pub fallback: String,
    pub flavor: Flavor,
    pub minutes: u32,
    pub step_labels: Vec<String>,
    pub xp: u64,
    pub multiplier: f64,
    pub next_multiplier: f64,
    pub reward: u64,
    pub passes: u32,
    pub max_passes: u32,
    pub has_github_step: bool,
    pub trigger: Event,
    pub binding: Binding,
    pub steps: Vec<QuestStep>,
    /// False while a `no_pass` curse is armed: the offer can't be Passed (letting it run out
    /// still counts as a pass).
    pub can_pass: bool,
    /// The chance completing this quest drops a box (0 when loot is off).
    pub drop_chance: f64,
    /// How long the offer shows before it runs out: `offer_seconds` plus equipped `offer_time`
    /// charms, fixed when the offer is made.
    pub offer_seconds: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuestStatus {
    Active,
    Checking,
    Completed,
    Failed,
    Cancelled,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StepView {
    pub label: String,
    pub have: u32,
    pub need: u32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct QuestView {
    pub row_id: i64,
    pub quest_id: String,
    pub name: String,
    pub tier: Tier,
    pub deadline: DateTime<Utc>,
    pub steps: Vec<StepView>,
    pub reward: u64,
    pub multiplier: f64,
    pub status: QuestStatus,
    pub has_github_step: bool,
}

/// Whether `ev` is recent enough to count as live: within 5 minutes of `now`, and GitHub events
/// also get the poll interval, since they arrive up to `poll_minutes` late.
pub fn is_fresh(ev: &Event, cfg: &Config, now: DateTime<Utc>) -> bool {
    let fresh = match ev.source {
        Source::Github => FRESH_MINUTES + cfg.github.poll_minutes as i64,
        _ => FRESH_MINUTES,
    };
    now - ev.ts <= Duration::minutes(fresh)
}

/// The latest poll's open PRs for `unless_open_pr`, read at most once per call.
struct OpenPrs(Option<Vec<github::OpenHead>>);

impl OpenPrs {
    /// Whether `ev`'s GitHub repo and branch already have an open PR, as the latest poll saw
    /// it. A trigger without both, or no poll yet, has none.
    fn on(&mut self, store: &Store, ev: &Event) -> Result<bool> {
        let (Some(repo), Some(branch)) = (ev.data["github_repo"].as_str().filter(|g| !g.is_empty()), ev.data["branch"].as_str()) else {
            return Ok(false);
        };
        if self.0.is_none() {
            self.0 = Some(github::parse_open_heads(store.meta_get(github::OPEN_PRS_KEY)?.as_deref()));
        }
        Ok(self.0.iter().flatten().any(|h| h.is(repo, branch)))
    }
}

/// Whether `def` may be offered for `ev` at `now`, apart from `chance`, `min_gap_minutes` and
/// the event's freshness: it is enabled, `ev` matches its `trigger` and `filter`, it can be
/// completed (see below), its cooldown has passed and `unless_open_pr` doesn't hold it back.
fn eligible(store: &Store, cfg: &Config, def: &QuestDef, ev: &Event, now: DateTime<Utc>, tz: FixedOffset, prs: &mut OpenPrs) -> Result<bool> {
    if !def.enabled || !def.trigger.contains(&ev.kind) || !def.filter.matches(ev, tz) {
        return Ok(false);
    }
    // A GitHub step needs GitHub on, and when it is bound to the trigger's repo or branch, a
    // trigger that knows its GitHub repo (a GitHub event's own repo is one).
    let knows_github_repo = ev.source == Source::Github || ev.data["github_repo"].as_str().is_some_and(|g| !g.is_empty());
    let completable =
        !def.has_github_step() || (cfg.github.enabled && (!matches!(def.same, Some(Same::Repo | Same::Branch)) || knows_github_repo));
    if !completable {
        return Ok(false);
    }
    if let Some(last) = meta_time(store, &last_offer_key(&def.id))? {
        if now < last + Duration::hours(def.cooldown_hours as i64) {
            return Ok(false);
        }
    }
    Ok(!(def.unless_open_pr && prs.on(store, ev)?))
}

/// The offer of `def` for trigger `ev`, at the current chain.
fn make_offer(store: &Store, items: &[ItemDef], cfg: &Config, def: &QuestDef, ev: &Event) -> Result<Offer> {
    let ch = chain(store)?;
    let mult = multiplier(ch.n, &cfg.quests);
    let drop_chance = if cfg.loot.enabled { drops::chance_with(store, items, cfg, DropFrom::Quest, def.tier)? } else { 0.0 };
    Ok(Offer {
        quest_id: def.id.clone(),
        name: def.name.clone(),
        tier: def.tier,
        fallback: def.fallback.clone(),
        flavor: def.flavor.clone(),
        minutes: def.minutes,
        step_labels: def.steps.iter().map(|s| s.label.clone()).collect(),
        xp: def.xp,
        multiplier: mult,
        next_multiplier: multiplier(ch.n + 1, &cfg.quests),
        reward: reward(def.xp, mult),
        passes: ch.passes,
        max_passes: cfg.quests.max_passes,
        has_github_step: def.has_github_step(),
        trigger: ev.clone(),
        binding: bind(def.same, ev),
        steps: def.steps.clone(),
        can_pass: effects::armed(store, "no_pass", true)?.is_none(),
        drop_chance,
        offer_seconds: cfg.quests.offer_seconds + effects::offer_bonus_seconds(store, items)?,
    })
}

/// Record that `ids` were offered at `now` (the global gap and each quest's cooldown).
fn stamp_offered<'a>(store: &Store, ids: impl IntoIterator<Item = &'a str>, now: DateTime<Utc>) -> Result<()> {
    let stamp = now.to_rfc3339();
    store.meta_set(QUEST_LAST_OFFER, &stamp)?;
    for id in ids {
        store.meta_set(&last_offer_key(id), &stamp)?;
    }
    Ok(())
}

/// The offer `ev` raises, if any. Its writes (the `quest_chance` tick, the gap and cooldown
/// stamps) are one transaction, so the caller must not hold one.
#[allow(clippy::too_many_arguments)]
pub fn offer_for(
    store: &Store,
    quests: &[QuestDef],
    items: &[ItemDef],
    cfg: &Config,
    ev: &Event,
    now: DateTime<Utc>,
    tz: FixedOffset,
    roll: &mut dyn FnMut() -> f64,
) -> Result<Option<Offer>> {
    if !cfg.quests.enabled || !cfg.paths.allows(ev.repo.as_deref()) || ev.kind.is_internal() || ev.backfill {
        return Ok(None);
    }
    if !is_fresh(ev, cfg, now) || store.active_quest()?.is_some() {
        return Ok(None);
    }
    if let Some(last) = meta_time(store, QUEST_LAST_OFFER)? {
        if now < last + Duration::minutes(cfg.quests.min_gap_minutes as i64) {
            return Ok(None);
        }
    }
    let mut prs = OpenPrs(None);
    let mut candidates = Vec::new();
    for def in quests {
        if eligible(store, cfg, def, ev, now, tz, &mut prs)? {
            candidates.push(def);
        }
    }
    if candidates.is_empty() {
        return Ok(None);
    }
    // The tick, the stamps and the offer commit or roll back together.
    in_tx(store, || roll_offer(store, items, cfg, candidates, ev, now, roll))
}

/// Roll `candidates` for trigger `ev`, ticking running `quest_chance` effects, and make the
/// offer that hits. The caller holds the transaction.
fn roll_offer(
    store: &Store,
    items: &[ItemDef],
    cfg: &Config,
    candidates: Vec<&QuestDef>,
    ev: &Event,
    now: DateTime<Utc>,
    roll: &mut dyn FnMut() -> f64,
) -> Result<Option<Offer>> {
    // Equipped `quest_chance` charms, plus running ones (which count this event, once).
    let charms: f64 = effects::equipped_effects(store, items)?
        .iter()
        .map(|e| match e {
            Effect::QuestChance { add, len: None } => *add,
            _ => 0.0,
        })
        .sum();
    let bonus = charms + effects::tick_quest_chance(store, now)?;
    // Every candidate rolls its own `chance`, so file order doesn't matter; when several hit,
    // one more roll picks among them.
    let hits: Vec<&QuestDef> = candidates.into_iter().filter(|def| roll() < (def.chance + bonus).clamp(0.0, 1.0)).collect();
    let def = match hits.len() {
        0 => return Ok(None),
        1 => hits[0],
        n => hits[((roll() * n as f64) as usize).min(n - 1)],
    };
    stamp_offered(store, [def.id.as_str()], now)?;
    make_offer(store, items, cfg, def, ev).map(Some)
}

/// The quests a summon could offer at `now`, each with its trigger: the most recent event in
/// the 24 hours before `now` (live or not) that it is [`eligible`] for. Ignores `chance`,
/// `min_gap_minutes` and freshness. Nothing while quests are off or a quest is active.
/// `exclude` leaves out one quest id (a reroll's current offer).
pub fn summon_candidates<'a>(
    store: &Store,
    quests: &'a [QuestDef],
    cfg: &Config,
    now: DateTime<Utc>,
    tz: FixedOffset,
    exclude: Option<&str>,
) -> Result<Vec<(&'a QuestDef, Event)>> {
    if !cfg.quests.enabled || store.active_quest()?.is_some() {
        return Ok(vec![]);
    }
    let mut prs = OpenPrs(None);
    let mut out = Vec::new();
    for def in quests.iter().filter(|q| q.enabled && Some(q.id.as_str()) != exclude) {
        let recent = store.events_between(&def.trigger, now - Duration::hours(24), now)?;
        for ev in recent.into_iter().rev() {
            if !cfg.paths.allows(ev.repo.as_deref()) || ev.kind.is_internal() {
                continue;
            }
            if eligible(store, cfg, def, &ev, now, tz, &mut prs)? {
                out.push((def, ev));
                break;
            }
        }
    }
    Ok(out)
}

/// Offers for up to `n` different [`summon_candidates`], picked at random, stamping the global
/// gap and each offered quest's cooldown: the writes are one transaction, so the caller must not
/// hold one.
#[allow(clippy::too_many_arguments)]
pub fn summon_offers(
    store: &Store,
    quests: &[QuestDef],
    items: &[ItemDef],
    cfg: &Config,
    now: DateTime<Utc>,
    tz: FixedOffset,
    n: usize,
    exclude: Option<&str>,
    roll: &mut dyn FnMut() -> f64,
) -> Result<Vec<Offer>> {
    let mut left = summon_candidates(store, quests, cfg, now, tz, exclude)?;
    let mut picked = Vec::new();
    while picked.len() < n && !left.is_empty() {
        let i = ((roll() * left.len() as f64) as usize).min(left.len() - 1);
        picked.push(left.swap_remove(i));
    }
    if picked.is_empty() {
        return Ok(vec![]);
    }
    // The stamps and the offers commit or roll back together.
    in_tx(store, || {
        stamp_offered(store, picked.iter().map(|(d, _)| d.id.as_str()), now)?;
        picked.iter().map(|(def, ev)| make_offer(store, items, cfg, def, ev)).collect()
    })
}

/// Start `offer`'s quest now: passes reset to 0 and the deadline is `minutes` from `now`. An
/// armed curse `quest_time` takes its minutes off (never below 1 minute) and is used up, and
/// answering the offer uses up one armed `no_pass`.
pub fn accept(store: &Store, offer: &Offer, now: DateTime<Utc>) -> Result<QuestView> {
    in_tx(store, || {
        set_meta_u32(store, QUEST_PASSES, 0)?;
        effects::consume_armed(store, "no_pass", true)?;
        let mut deadline = now + Duration::minutes(offer.minutes as i64);
        if let Some(curse) = effects::consume_armed(store, "quest_time", true)? {
            if let Effect::QuestTime { minutes } = curse.effect {
                deadline = (deadline + Duration::minutes(i64::from(minutes))).max(now + Duration::minutes(1));
            }
        }
        let id = store.insert_quest(&NewQuest {
            quest_id: offer.quest_id.clone(),
            name: offer.name.clone(),
            tier: offer.tier.as_str().to_string(),
            trigger_event_id: offer.trigger.id.clone(),
            binding: serde_json::to_value(&offer.binding)?,
            steps: snapshot(&offer.steps),
            accepted_at: now,
            deadline,
            chain_at_start: chain(store)?.n,
            multiplier: offer.multiplier,
            xp: offer.xp,
        })?;
        let row = store.active_quest()?.filter(|r| r.id == id).ok_or_else(|| anyhow::anyhow!("quest {id} not stored"))?;
        Ok(view(&row, QuestStatus::Active))
    })
}

/// An offer passed or ignored. Returns whether that broke the chain (`max_passes` in a row).
/// With a `pass_forgiveness` charm equipped the pass isn't counted. Uses up one armed `no_pass`.
pub fn pass(store: &Store, cfg: &QuestsConfig, items: &[ItemDef]) -> Result<bool> {
    in_tx(store, || {
        effects::consume_armed(store, "no_pass", true)?;
        if effects::equipped_effects(store, items)?.contains(&Effect::PassForgiveness) {
            return Ok(false);
        }
        let passes = meta_u32(store, QUEST_PASSES)? + 1;
        if passes >= cfg.max_passes {
            set_meta_u32(store, QUEST_CHAIN, 0)?;
            set_meta_u32(store, QUEST_PASSES, 0)?;
            Ok(true)
        } else {
            set_meta_u32(store, QUEST_PASSES, passes)?;
            Ok(false)
        }
    })
}

/// End the active quest quietly (quests turned off): no event, chain and passes kept.
pub fn cancel(store: &Store, now: DateTime<Utc>) -> Result<Option<QuestView>> {
    let Some(row) = store.active_quest()? else { return Ok(None) };
    store.resolve_quest(row.id, "cancelled", None, now)?;
    Ok(Some(view(&row, QuestStatus::Cancelled)))
}

pub fn view(row: &QuestRow, status: QuestStatus) -> QuestView {
    let steps = snap_steps(&row.steps);
    QuestView {
        row_id: row.id,
        quest_id: row.quest_id.clone(),
        name: row.name.clone(),
        tier: parse_tier(&row.tier),
        deadline: row.deadline,
        has_github_step: steps.iter().any(|s| s.kind.is_some_and(is_github_kind)),
        steps: steps
            .iter()
            .enumerate()
            .map(|(i, s)| StepView { label: s.label.clone(), have: row.progress.get(i).copied().unwrap_or(0).min(s.need), need: s.need })
            .collect(),
        reward: reward(row.xp, row.multiplier),
        multiplier: row.multiplier,
        status,
    }
}

pub fn active_view(store: &Store) -> Result<Option<QuestView>> {
    Ok(store.active_quest()?.map(|r| view(&r, QuestStatus::Active)))
}

/// Credit `ev` (a live, newly stored, non-quest event) to the active quest's current step, and
/// complete the quest when that fills the last one. Runs inside `process`'s transaction.
pub(crate) fn advance(store: &Store, rules: &Rules, cfg: &Config, ev: &Event, tz: FixedOffset, out: &mut Outcome) -> Result<()> {
    let Some(mut row) = store.active_quest()? else { return Ok(()) };
    if ev.ts < row.accepted_at || ev.ts > row.deadline || ev.id == row.trigger_event_id {
        return Ok(());
    }
    let steps = snap_steps(&row.steps);
    if steps.is_empty() {
        return Ok(());
    }
    row.progress.resize(steps.len(), 0);
    let Some(i) = (0..steps.len()).find(|&i| row.progress[i] < steps[i].need) else { return Ok(()) };
    let binding: Binding = serde_json::from_value(row.binding.clone()).unwrap_or_default();
    if !steps[i].matches(ev, tz) || !binding.matches(ev) {
        return Ok(());
    }
    row.progress[i] += 1;
    store.set_quest_progress(row.id, &row.progress)?;
    if row.progress.iter().zip(&steps).any(|(have, s)| *have < s.need) {
        out.quest = Some(view(&row, QuestStatus::Active));
        return Ok(());
    }
    complete(store, rules, cfg, &mut row, ev.ts, tz, out)
}

/// Complete `row` (the active quest) at `at`: its steps are filled, the reward paid (times an
/// armed `quest_reward`, which is used up) and the chain raised, then rules see the
/// `quest_completed` event. The caller holds the transaction.
pub(crate) fn complete(
    store: &Store,
    rules: &Rules,
    cfg: &Config,
    row: &mut QuestRow,
    at: DateTime<Utc>,
    tz: FixedOffset,
    out: &mut Outcome,
) -> Result<()> {
    let steps = snap_steps(&row.steps);
    row.progress.resize(steps.len(), 0);
    if row.progress.iter().zip(&steps).any(|(have, s)| *have < s.need) {
        for (have, s) in row.progress.iter_mut().zip(&steps) {
            *have = (*have).max(s.need);
        }
        store.set_quest_progress(row.id, &row.progress)?;
    }
    let ch = chain(store)?;
    let n = ch.n + 1;
    set_meta_u32(store, QUEST_CHAIN, n)?;
    set_meta_u32(store, QUEST_BEST_CHAIN, ch.best.max(n))?;
    let mut xp = reward(row.xp, row.multiplier);
    if let Some(bonus) = effects::consume_armed(store, "quest_reward", false)? {
        if let Effect::QuestReward { mult } = bonus.effect {
            xp = reward(xp, mult);
        }
    }
    let data = json!({ "quest_id": row.quest_id, "tier": row.tier, "chain": n, "multiplier": row.multiplier, "xp": xp });
    let mut qev = Event::new(EventKind::QuestCompleted, Source::Quest, None, data);
    qev.ts = at;
    store.insert_event(&qev)?;
    let broken = records::update(store, &qev, tz)?;
    store.resolve_quest(row.id, "completed", Some(&qev.id), at)?;
    if xp > 0 {
        let label = format!("Quest: {}", row.name);
        store.add_xp(&qev.id, xp, &label, None, qev.ts)?;
        out.xp_gains.push(XpGain { amount: xp, label, achievement: None });
    }
    apply_rules(store, rules, cfg, &qev, &[], tz, &broken, out)?;
    out.drop_sources.push(DropSource { from: DropFrom::Quest, id: row.quest_id.clone(), tier: parse_tier(&row.tier) });
    out.quest = Some(view(row, QuestStatus::Completed));
    Ok(())
}

/// Fail `row` (the active quest, past its deadline): reset the chain (unless an armed
/// `chain_ward` is used up instead), record `quest_failed` at the deadline and run its rules
/// into `out`. The caller holds the transaction.
pub(crate) fn fail(store: &Store, rules: &Rules, cfg: &Config, row: &QuestRow, tz: FixedOffset, out: &mut Outcome) -> Result<(Event, QuestView)> {
    let data = if effects::consume_armed(store, "chain_ward", false)?.is_some() {
        json!({ "quest_id": row.quest_id, "tier": row.tier, "chain_lost": 0, "warded": true })
    } else {
        let lost = chain(store)?.n;
        set_meta_u32(store, QUEST_CHAIN, 0)?;
        json!({ "quest_id": row.quest_id, "tier": row.tier, "chain_lost": lost })
    };
    let mut qev = Event::new(EventKind::QuestFailed, Source::Quest, None, data);
    qev.ts = row.deadline;
    store.insert_event(&qev)?;
    let broken = records::update(store, &qev, tz)?;
    store.resolve_quest(row.id, "failed", Some(&qev.id), row.deadline)?;
    apply_rules(store, rules, cfg, &qev, &[], tz, &broken, out)?;
    Ok((qev, view(row, QuestStatus::Failed)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::{expire_quest, process};
    use crate::event::{EventKind, Source};
    use crate::quests::parse_quest;
    use crate::rules::parse_rule;
    use chrono::Duration;
    use serde_json::{json, Value};
    use crate::loot::{effects, Effect, ItemDef, ItemState, Length};

    const SHIP_IT: &str = include_str!("../../assets/quests/ship_it_speedrun.toml");
    const HOT_STREAK: &str = include_str!("../../assets/quests/hot_streak.toml");
    const LAND: &str = include_str!("../../assets/quests/land_the_plane.toml");

    fn tz() -> FixedOffset {
        FixedOffset::east_opt(0).unwrap()
    }

    fn t0() -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2026-01-05T10:00:00Z").unwrap().with_timezone(&Utc)
    }

    fn mins(m: i64) -> DateTime<Utc> {
        t0() + Duration::minutes(m)
    }

    /// Commits default to a feature branch (Ship It, the sample quest, skips the default branch).
    fn ev(kind: EventKind, repo: &str, ts: DateTime<Utc>, mut data: Value) -> Event {
        if kind == EventKind::Commit && data["branch"].is_null() {
            data["branch"] = json!("feat/x");
        }
        let source = if matches!(kind, EventKind::Commit | EventKind::Push) { Source::Git } else { Source::Github };
        let mut e = Event::new(kind, source, Some(repo.into()), data);
        e.ts = ts;
        e
    }

    fn q(text: &str) -> QuestDef {
        parse_quest(text).unwrap()
    }

    /// A quest with no cooldown that fires on commits with probability `chance`.
    fn easy(chance: f64) -> QuestDef {
        q(&format!(
            "id = \"easy\"\nname = \"Easy\"\ntier = \"bronze\"\ntrigger = [\"commit\"]\nchance = {chance}\nminutes = 30\nsteps = [{{ kind = \"push\" }}]\nfallback = \"f\"\n"
        ))
    }

    fn no_gap() -> Config {
        toml::from_str("[quests]\nmin_gap_minutes = 0\n").unwrap()
    }

    fn zero() -> impl FnMut() -> f64 {
        || 0.0
    }

    fn run(store: &Store, rules: &Rules, e: &Event) -> Outcome {
        process(store, rules, &Config::default(), e, &[], tz()).unwrap()
    }

    /// Process `trigger`, offer `def` for it and accept at T (`t0`).
    fn start(store: &Store, def: &QuestDef, trigger: &Event) -> QuestView {
        run(store, &Rules::default(), trigger);
        let offer = offer_for(store, std::slice::from_ref(def), &[], &Config::default(), trigger, t0(), tz(), &mut zero())
            .unwrap()
            .expect("offer");
        accept(store, &offer, t0()).unwrap()
    }

    fn progress(store: &Store) -> Vec<u32> {
        store.active_quest().unwrap().expect("active").progress
    }

    #[test]
    fn multiplier_steps_and_caps() {
        let cfg = QuestsConfig::default();
        assert_eq!(multiplier(0, &cfg), 1.0);
        assert_eq!(multiplier(1, &cfg), 1.5);
        assert_eq!(multiplier(8, &cfg), 5.0);
        assert_eq!(multiplier(20, &cfg), 5.0);
        assert_eq!(reward(500, 1.5), 750);
        assert_eq!(reward(125, 1.5), 187);
    }

    #[test]
    fn offer_requires_live_fresh_event() {
        let store = Store::open_in_memory().unwrap();
        let cfg = Config::default();
        let quests = [easy(1.0)];
        let offer = |e: &Event, roll: f64| offer_for(&store, &quests, &[], &cfg, e, t0(), tz(), &mut || roll).unwrap();
        let mut old = ev(EventKind::Commit, "r", mins(-1), json!({}));
        old.backfill = true;
        assert!(offer(&old, 0.0).is_none(), "backfill");
        assert!(offer(&ev(EventKind::Commit, "r", mins(-6), json!({})), 0.0).is_none(), "6 min old");
        let o = offer(&ev(EventKind::Commit, "r", mins(-4), json!({})), 0.0).expect("4 min old offers");
        assert_eq!((o.quest_id.as_str(), o.reward, o.multiplier, o.next_multiplier), ("easy", 125, 1.0, 1.5));
        assert_eq!(o.step_labels, vec!["Push".to_string()]);
        assert!(offer(&ev(EventKind::Commit, "r", mins(0), json!({})), 0.0).is_none(), "min gap");

        let store = Store::open_in_memory().unwrap();
        let half = [easy(0.5)];
        let e = ev(EventKind::Commit, "r", mins(0), json!({}));
        assert!(offer_for(&store, &half, &[], &cfg, &e, t0(), tz(), &mut || 0.7).unwrap().is_none(), "roll misses");
        assert!(offer_for(&store, &half, &[], &cfg, &e, t0(), tz(), &mut || 0.3).unwrap().is_some(), "a miss starts no gap");
    }

    /// Each candidate rolls its own `chance`; when several hit, one more roll picks among them.
    #[test]
    fn offer_rolls_are_independent_of_file_order() {
        let named = |id: &str, chance: f64| {
            let mut d = easy(chance);
            d.id = id.into();
            d
        };
        let quests = [named("first", 1.0), named("second", 0.5)];
        let cfg = no_gap();
        let e = ev(EventKind::Commit, "r", mins(0), json!({}));
        let pick = |rolls: &[f64]| {
            let store = Store::open_in_memory().unwrap();
            let mut it = rolls.iter().copied();
            offer_for(&store, &quests, &[], &cfg, &e, t0(), tz(), &mut || it.next().expect("one roll too many")).unwrap().map(|o| o.quest_id)
        };
        // A sure thing earlier in the order does not stop a later quest from rolling.
        assert_eq!(pick(&[0.0, 0.2, 0.75]).as_deref(), Some("second"), "both hit; the pick roll chooses the second");
        assert_eq!(pick(&[0.0, 0.2, 0.25]).as_deref(), Some("first"), "both hit; the pick roll chooses the first");
        assert_eq!(pick(&[0.0, 0.9]).as_deref(), Some("first"), "only one hit: no pick roll");
        let halves = [named("a", 0.5), named("b", 0.5)];
        let store = Store::open_in_memory().unwrap();
        let mut it = [0.6, 0.7].into_iter();
        assert!(offer_for(&store, &halves, &[], &cfg, &e, t0(), tz(), &mut || it.next().unwrap()).unwrap().is_none(), "every roll misses");
    }

    #[test]
    fn offer_respects_per_quest_cooldown() {
        let store = Store::open_in_memory().unwrap();
        let quests = [q(SHIP_IT)];
        let cfg = no_gap();
        let at = |m: i64| {
            let e = ev(EventKind::Commit, "r", mins(m), json!({"github_repo": "r"}));
            offer_for(&store, &quests, &[], &cfg, &e, mins(m), tz(), &mut zero()).unwrap()
        };
        assert!(at(0).is_some());
        assert!(at(60).is_none(), "24 h cooldown");
        assert!(at(24 * 60).is_some());
    }

    #[test]
    fn offer_blocked_while_quest_active() {
        let store = Store::open_in_memory().unwrap();
        let cfg = no_gap();
        let quests = [easy(1.0)];
        let e = ev(EventKind::Commit, "r", mins(0), json!({}));
        let o = offer_for(&store, &quests, &[], &cfg, &e, t0(), tz(), &mut zero()).unwrap().unwrap();
        accept(&store, &o, t0()).unwrap();
        assert!(offer_for(&store, &quests, &[], &cfg, &e, t0(), tz(), &mut zero()).unwrap().is_none());
        cancel(&store, t0()).unwrap();
        assert!(offer_for(&store, &quests, &[], &cfg, &e, t0(), tz(), &mut zero()).unwrap().is_some());
    }

    #[test]
    fn quest_events_never_offer() {
        let store = Store::open_in_memory().unwrap();
        let mut def = easy(1.0);
        def.trigger.push(EventKind::QuestCompleted);
        let mut e = Event::new(EventKind::QuestCompleted, Source::Quest, None, json!({}));
        e.ts = t0();
        assert!(offer_for(&store, &[def], &[], &Config::default(), &e, t0(), tz(), &mut zero()).unwrap().is_none());
    }

    #[test]
    fn excluded_repo_never_offers() {
        let store = Store::open_in_memory().unwrap();
        let cfg: Config = toml::from_str("[paths]\nexclude = ['C:/Temp']\n").unwrap();
        let e = ev(EventKind::Commit, "C:/Temp/scratch", t0(), json!({}));
        assert!(offer_for(&store, &[easy(1.0)], &[], &cfg, &e, t0(), tz(), &mut zero()).unwrap().is_none());
        let e = ev(EventKind::Commit, "C:/work/app", t0(), json!({}));
        assert!(offer_for(&store, &[easy(1.0)], &[], &cfg, &e, t0(), tz(), &mut zero()).unwrap().is_some());
    }

    #[test]
    fn disabled_quests_never_offer() {
        let store = Store::open_in_memory().unwrap();
        let cfg: Config = toml::from_str("[quests]\nenabled = false\n").unwrap();
        let e = ev(EventKind::Commit, "r", t0(), json!({}));
        assert!(offer_for(&store, &[easy(1.0)], &[], &cfg, &e, t0(), tz(), &mut zero()).unwrap().is_none());
        let mut off = easy(1.0);
        off.enabled = false;
        assert!(offer_for(&store, &[off], &[], &Config::default(), &e, t0(), tz(), &mut zero()).unwrap().is_none());
    }

    #[test]
    fn github_quests_need_github() {
        let quests = [q(SHIP_IT)];
        let linked = ev(EventKind::Commit, "C:/w", mins(0), json!({"github_repo": "o/w"}));
        let off: Config = toml::from_str("[github]
enabled = false
").unwrap();
        let store = Store::open_in_memory().unwrap();
        assert!(offer_for(&store, &quests, &[], &off, &linked, t0(), tz(), &mut zero()).unwrap().is_none(), "github off");
        let store = Store::open_in_memory().unwrap();
        let local = ev(EventKind::Commit, "C:/w", mins(0), json!({}));
        assert!(offer_for(&store, &quests, &[], &Config::default(), &local, t0(), tz(), &mut zero()).unwrap().is_none(), "no github remote");
        let store = Store::open_in_memory().unwrap();
        assert!(offer_for(&store, &quests, &[], &Config::default(), &linked, t0(), tz(), &mut zero()).unwrap().is_some());
        // Quests without a GitHub step still offer with GitHub off.
        let store = Store::open_in_memory().unwrap();
        assert!(offer_for(&store, &[q(HOT_STREAK)], &[], &off, &local, t0(), tz(), &mut zero()).unwrap().is_some());
    }

    /// A store whose latest poll saw open PRs with these heads (`[]` writes an empty list).
    fn store_with_open_prs(heads: Value) -> Store {
        let store = Store::open_in_memory().unwrap();
        store.meta_set(github::OPEN_PRS_KEY, &heads.to_string()).unwrap();
        store
    }

    fn commit_on(branch: &str) -> Event {
        ev(EventKind::Commit, "C:/w", mins(0), json!({"github_repo": "Octo/Widget", "branch": branch}))
    }

    fn offers(store: &Store, def: &QuestDef, e: &Event) -> bool {
        offer_for(store, std::slice::from_ref(def), &[], &Config::default(), e, t0(), tz(), &mut zero()).unwrap().is_some()
    }

    #[test]
    fn ship_it_skips_a_branch_with_an_open_pr() {
        let ship = q(SHIP_IT);
        assert!(ship.unless_open_pr);
        let open = json!([{"repo": "octo/widget", "branch": "feat/x"}]);
        assert!(!offers(&store_with_open_prs(open.clone()), &ship, &commit_on("feat/x")), "open PR on this branch");
        // A fork's PR: the branch lives in the clone's repo, the PR in upstream.
        let fork = json!([{"repo": "upstream/widget", "head_repo": "octo/widget", "branch": "feat/x"}]);
        assert!(!offers(&store_with_open_prs(fork), &ship, &commit_on("feat/x")), "open PR from this fork");
        // Other branches and repos are unaffected.
        assert!(offers(&store_with_open_prs(open.clone()), &ship, &commit_on("feat/y")));
        let other = ev(EventKind::Commit, "C:/o", mins(0), json!({"github_repo": "octo/other", "branch": "feat/x"}));
        assert!(offers(&store_with_open_prs(open.clone()), &ship, &other));
        // Quests without the field ignore open PRs.
        let mut plain = q(SHIP_IT);
        plain.unless_open_pr = false;
        assert!(offers(&store_with_open_prs(open), &plain, &commit_on("feat/x")));
    }

    #[test]
    fn ship_it_still_offers_without_an_open_pr() {
        let ship = q(SHIP_IT);
        // No PR at all, and no poll yet.
        assert!(offers(&store_with_open_prs(json!([])), &ship, &commit_on("feat/x")));
        assert!(offers(&Store::open_in_memory().unwrap(), &ship, &commit_on("feat/x")));
        // Merged or closed PRs on the branch are left out of the poll's open list (see
        // `github::open_heads`), so the stored list holds only other branches' PRs.
        let v: Value = serde_json::from_str(include_str!("../../tests/fixtures/github_viewer.json")).unwrap();
        let heads = github::open_heads(&github::parse(&v, false).unwrap());
        let store = store_with_open_prs(serde_json::to_value(&heads).unwrap());
        let merged = ev(EventKind::Commit, "C:/w", mins(0), json!({"github_repo": "octo/widgets", "branch": "feat/widget"}));
        assert!(offers(&store, &ship, &merged), "only a merged PR on this branch");
        let open = ev(EventKind::Commit, "C:/g", mins(0), json!({"github_repo": "octo/gadgets", "branch": "wip/gadget"}));
        assert!(!offers(&store_with_open_prs(serde_json::to_value(&heads).unwrap()), &ship, &open), "fixture's open PR");
    }

    #[test]
    fn old_or_bad_open_pr_data_blocks_nothing() {
        let ship = q(SHIP_IT);
        // Unreadable meta (an older or broken value) is treated as no open PRs.
        let store = Store::open_in_memory().unwrap();
        store.meta_set(github::OPEN_PRS_KEY, "garbage").unwrap();
        assert!(offers(&store, &ship, &commit_on("feat/x")));
        // Stored PR events from older builds carry no head branch or state: they don't block,
        // and they still credit the quest's PR step.
        let store = Store::open_in_memory().unwrap();
        let rules = Rules::default();
        run(&store, &rules, &ev(EventKind::PrOpened, "octo/widget", mins(-3), json!({"url": "old"})));
        let v = start(&store, &ship, &commit_on("feat/x"));
        assert_eq!(v.status, QuestStatus::Active);
        run(&store, &rules, &ev(EventKind::Push, "C:/w", mins(1), json!({"github_repo": "Octo/Widget"})));
        let o = run(&store, &rules, &ev(EventKind::PrOpened, "octo/widget", mins(2), json!({"url": "new"})));
        assert_eq!(o.quest.expect("credited").status, QuestStatus::Completed);
    }

    #[test]
    fn github_triggers_get_the_poll_delay() {
        let quests = [q(include_str!("../../assets/quests/review_bounty.toml"))];
        let cfg = Config::default();
        assert_eq!(cfg.github.poll_minutes, 10);
        let store = Store::open_in_memory().unwrap();
        let pr = ev(EventKind::PrOpened, "o/w", mins(-12), json!({"url": "u"}));
        assert!(offer_for(&store, &quests, &[], &cfg, &pr, t0(), tz(), &mut zero()).unwrap().is_some(), "12 min old PR");
        let store = Store::open_in_memory().unwrap();
        let late = ev(EventKind::PrOpened, "o/w", mins(-16), json!({"url": "u"}));
        assert!(offer_for(&store, &quests, &[], &cfg, &late, t0(), tz(), &mut zero()).unwrap().is_none(), "past poll + 5");
        let store = Store::open_in_memory().unwrap();
        let commit = ev(EventKind::Commit, "r", mins(-6), json!({}));
        assert!(offer_for(&store, &[easy(1.0)], &[], &cfg, &commit, t0(), tz(), &mut zero()).unwrap().is_none(), "6 min old commit");
    }

    #[test]
    fn repo_binding_ignores_case() {
        let store = Store::open_in_memory().unwrap();
        let rules = Rules::default();
        start(&store, &q(SHIP_IT), &ev(EventKind::Commit, "C:/w", mins(-1), json!({"github_repo": "Octo/Widget"})));
        assert!(run(&store, &rules, &ev(EventKind::Push, "C:/w", mins(1), json!({"github_repo": "Octo/Widget"}))).quest.is_some());
        let o = run(&store, &rules, &ev(EventKind::PrOpened, "octo/widget", mins(2), json!({"url": "u"})));
        assert_eq!(o.quest.expect("credited").status, QuestStatus::Completed);
    }

    #[test]
    fn steps_complete_in_order_within_window() {
        let store = Store::open_in_memory().unwrap();
        let rules = Rules::default();
        let v = start(&store, &q(SHIP_IT), &ev(EventKind::Commit, "r", mins(-1), json!({"github_repo": "r"})));
        assert_eq!((v.status, v.reward, v.deadline), (QuestStatus::Active, 500, mins(15)));
        assert!(v.has_github_step);
        let o = run(&store, &rules, &ev(EventKind::PrOpened, "r", mins(1), json!({"url": "u1"})));
        assert!(o.quest.is_none(), "push comes first");
        let o = run(&store, &rules, &ev(EventKind::Push, "r", mins(2), json!({})));
        let qv = o.quest.expect("advanced");
        assert_eq!(qv.status, QuestStatus::Active);
        assert_eq!(qv.steps.iter().map(|s| (s.have, s.need)).collect::<Vec<_>>(), vec![(1, 1), (0, 1)]);
        let o = run(&store, &rules, &ev(EventKind::PrOpened, "r", mins(3), json!({"url": "u2"})));
        assert_eq!(o.quest.as_ref().unwrap().status, QuestStatus::Completed);
        let gain = o.xp_gains.iter().find(|g| g.label == "Quest: Ship It (Speedrun)").expect("quest gain");
        assert_eq!((gain.amount, gain.achievement), (500, None));
        assert_eq!(o.total_xp, store.total_xp().unwrap());
        assert_eq!(chain(&store).unwrap(), Chain { n: 1, best: 1, passes: 0 });
        assert!(store.active_quest().unwrap().is_none());
        let done = store.events_of(&[EventKind::QuestCompleted], None).unwrap();
        assert_eq!(done.len(), 1);
        assert_eq!((done[0].data["chain"].as_u64(), done[0].data["xp"].as_u64()), (Some(1), Some(500)));
        assert_eq!((done[0].ts, done[0].source, done[0].repo.as_deref()), (mins(3), Source::Quest, None));
        let row = &store.list_quests(1).unwrap()[0];
        assert_eq!((row.status.as_str(), row.result_event_id.as_deref()), ("completed", Some(done[0].id.as_str())));
        // The ledger row is against the quest_completed event.
        let listed = store.list_events(Some(EventKind::QuestCompleted), 1).unwrap();
        let gains: Vec<(&str, u64)> = listed[0].gains.iter().map(|g| (g.reason.as_str(), g.amount)).collect();
        assert_eq!(gains, vec![("Quest: Ship It (Speedrun)", 500)]);
    }

    #[test]
    fn completion_pays_the_chain_multiplier() {
        let store = Store::open_in_memory().unwrap();
        store.meta_set(QUEST_CHAIN, "1").unwrap();
        let v = start(&store, &q(HOT_STREAK), &ev(EventKind::Commit, "r", mins(-1), json!({})));
        assert_eq!((v.multiplier, v.reward), (1.5, 187));
        for m in 1..=4 {
            run(&store, &Rules::default(), &ev(EventKind::Commit, "r", mins(m), json!({})));
        }
        assert_eq!(store.total_xp().unwrap(), 5 * 10 + 187);
        assert_eq!(chain(&store).unwrap().n, 2);
    }

    #[test]
    fn events_before_accept_or_after_deadline_dont_count() {
        let store = Store::open_in_memory().unwrap();
        let rules = Rules::default();
        let trigger = ev(EventKind::Commit, "r", mins(-1), json!({}));
        start(&store, &q(HOT_STREAK), &trigger);
        assert!(run(&store, &rules, &trigger).quest.is_none(), "the trigger itself");
        let early = ev(EventKind::Commit, "r", t0() - Duration::seconds(1), json!({}));
        assert!(run(&store, &rules, &early).quest.is_none(), "before accept");
        assert!(run(&store, &rules, &ev(EventKind::Commit, "r", mins(31), json!({}))).quest.is_none(), "after deadline");
        assert_eq!(progress(&store), vec![0]);
        assert!(run(&store, &rules, &ev(EventKind::Commit, "r", mins(30), json!({}))).quest.is_some(), "at the deadline");
    }

    #[test]
    fn binding_scopes_steps() {
        let store = Store::open_in_memory().unwrap();
        let rules = Rules::default();
        start(&store, &q(SHIP_IT), &ev(EventKind::Commit, "C:/a", mins(-1), json!({"github_repo": "o/a"})));
        assert!(run(&store, &rules, &ev(EventKind::Push, "C:/b", mins(1), json!({"github_repo": "o/b"}))).quest.is_none());
        // Another clone of the same GitHub repo counts, and so does the PR event (repo `owner/name`).
        assert!(run(&store, &rules, &ev(EventKind::Push, "C:/a2", mins(2), json!({"github_repo": "o/a"}))).quest.is_some());
        assert!(run(&store, &rules, &ev(EventKind::PrOpened, "o/b", mins(3), json!({}))).quest.is_none());
        let o = run(&store, &rules, &ev(EventKind::PrOpened, "o/a", mins(4), json!({})));
        assert_eq!(o.quest.unwrap().status, QuestStatus::Completed);

        let store = Store::open_in_memory().unwrap();
        start(&store, &q(LAND), &ev(EventKind::PrOpened, "o/a", mins(-1), json!({"url": "u1"})));
        assert!(run(&store, &rules, &ev(EventKind::PrMerged, "o/a", mins(1), json!({"url": "u2"}))).quest.is_none());
        let o = run(&store, &rules, &ev(EventKind::PrMerged, "o/a", mins(2), json!({"url": "u1"})));
        assert_eq!(o.quest.unwrap().status, QuestStatus::Completed);
    }

    #[test]
    fn branch_binding_needs_same_repo_and_branch() {
        let store = Store::open_in_memory().unwrap();
        let rules = Rules::default();
        let def = q(&SHIP_IT.replace("same = \"repo\"", "same = \"branch\"").replace(", { kind = \"pr_opened\" }", ""));
        start(&store, &def, &ev(EventKind::Commit, "r", mins(-1), json!({"branch": "feat"})));
        assert!(run(&store, &rules, &ev(EventKind::Push, "r", mins(1), json!({"branch": "main"}))).quest.is_none());
        assert!(run(&store, &rules, &ev(EventKind::Push, "r2", mins(2), json!({"branch": "feat"}))).quest.is_none());
        assert!(run(&store, &rules, &ev(EventKind::Push, "r", mins(3), json!({"branch": "feat"}))).quest.is_some());
    }

    #[test]
    fn duplicate_event_counts_once() {
        let store = Store::open_in_memory().unwrap();
        let rules = Rules::default();
        start(&store, &q(SHIP_IT), &ev(EventKind::Commit, "r", mins(-1), json!({"github_repo": "r"})));
        let push = ev(EventKind::Push, "r", mins(1), json!({}));
        assert!(run(&store, &rules, &push).quest.is_some());
        assert!(run(&store, &rules, &push).quest.is_none());
        assert_eq!(progress(&store), vec![1, 0]);
    }

    #[test]
    fn active_quest_survives_definition_removal() {
        let store = Store::open_in_memory().unwrap();
        start(&store, &q(SHIP_IT), &ev(EventKind::Commit, "r", mins(-1), json!({"github_repo": "r"})));
        let rules = Rules { quests: vec![], ..Default::default() };
        run(&store, &rules, &ev(EventKind::Push, "r", mins(1), json!({})));
        let o = run(&store, &rules, &ev(EventKind::PrOpened, "r", mins(2), json!({})));
        assert_eq!(o.quest.unwrap().status, QuestStatus::Completed);
    }

    #[test]
    fn step_filters_come_from_the_snapshot() {
        let store = Store::open_in_memory().unwrap();
        let def = q(include_str!("../../assets/quests/mop_up_duty.toml"));
        start(&store, &def, &ev(EventKind::Commit, "r", mins(-1), json!({"lines_added": 400, "lines_removed": 0})));
        let row = store.active_quest().unwrap().unwrap();
        assert_eq!(
            row.steps,
            json!([{ "kind": "commit", "filter": { "lines": { "min_delete_ratio": 0.5 } }, "count": 1, "label": "Commit a mostly-deleting cleanup" }])
        );
        assert_eq!(row.binding, json!({ "repo": "r", "branch": null, "pr_url": null }));
        let rules = Rules::default();
        let mixed = ev(EventKind::Commit, "r", mins(1), json!({"lines_added": 60, "lines_removed": 40}));
        assert!(run(&store, &rules, &mixed).quest.is_none());
        let o = run(&store, &rules, &ev(EventKind::Commit, "r", mins(2), json!({"lines_added": 10, "lines_removed": 90})));
        assert_eq!(o.quest.unwrap().status, QuestStatus::Completed);
    }

    #[test]
    fn unreadable_snapshot_step_matches_nothing() {
        let store = Store::open_in_memory().unwrap();
        store
            .insert_quest(&crate::store::NewQuest {
                quest_id: "x".into(),
                name: "X".into(),
                tier: "bronze".into(),
                trigger_event_id: "t".into(),
                binding: json!({}),
                steps: json!([{ "kind": "push", "filter": { "bogus": 1 }, "count": 1, "label": "Push" }]),
                accepted_at: t0(),
                deadline: mins(30),
                chain_at_start: 0,
                multiplier: 1.0,
                xp: 100,
            })
            .unwrap();
        assert!(run(&store, &Rules::default(), &ev(EventKind::Push, "r", mins(1), json!({}))).quest.is_none());
        let v = active_view(&store).unwrap().unwrap();
        assert_eq!(v.steps, vec![StepView { label: "Push".into(), have: 0, need: 1 }]);
    }

    #[test]
    fn expire_fails_and_resets_chain() {
        let store = Store::open_in_memory().unwrap();
        store.meta_set(QUEST_CHAIN, "3").unwrap();
        store.meta_set(QUEST_BEST_CHAIN, "3").unwrap();
        start(&store, &q(HOT_STREAK), &ev(EventKind::Commit, "r", mins(-1), json!({})));
        let cfg = Config::default();
        assert!(expire_quest(&store, &Rules::default(), &cfg, mins(29), tz()).unwrap().is_none());
        let (e, out, v) = expire_quest(&store, &Rules::default(), &cfg, mins(31), tz()).unwrap().expect("expired");
        assert_eq!(v.status, QuestStatus::Failed);
        assert_eq!((e.kind, e.ts, e.data["chain_lost"].as_u64()), (EventKind::QuestFailed, mins(30), Some(3)));
        assert!(out.xp_gains.is_empty());
        assert_eq!(store.events_of(&[EventKind::QuestFailed], None).unwrap().len(), 1);
        assert_eq!(chain(&store).unwrap(), Chain { n: 0, best: 3, passes: 0 });
        assert!(store.active_quest().unwrap().is_none());
        assert_eq!(store.list_quests(1).unwrap()[0].status, "failed");
        assert!(expire_quest(&store, &Rules::default(), &cfg, mins(60), tz()).unwrap().is_none());
    }

    #[test]
    fn passes_break_chain() {
        let store = Store::open_in_memory().unwrap();
        let cfg = QuestsConfig::default();
        store.meta_set(QUEST_CHAIN, "2").unwrap();
        assert!(!pass(&store, &cfg, &[]).unwrap());
        assert!(!pass(&store, &cfg, &[]).unwrap());
        assert_eq!(chain(&store).unwrap().passes, 2);
        assert!(pass(&store, &cfg, &[]).unwrap());
        assert_eq!((chain(&store).unwrap().n, chain(&store).unwrap().passes), (0, 0));
        pass(&store, &cfg, &[]).unwrap();
        assert_eq!(chain(&store).unwrap().passes, 1);
        start(&store, &q(HOT_STREAK), &ev(EventKind::Commit, "r", mins(-1), json!({})));
        assert_eq!(chain(&store).unwrap().passes, 0, "accept resets passes");
    }

    #[test]
    fn cancel_keeps_chain() {
        let store = Store::open_in_memory().unwrap();
        store.meta_set(QUEST_CHAIN, "2").unwrap();
        assert!(cancel(&store, t0()).unwrap().is_none(), "nothing active");
        start(&store, &q(HOT_STREAK), &ev(EventKind::Commit, "r", mins(-1), json!({})));
        let v = cancel(&store, mins(1)).unwrap().expect("cancelled");
        assert_eq!(v.status, QuestStatus::Cancelled);
        assert!(store.active_quest().unwrap().is_none());
        assert_eq!(chain(&store).unwrap().n, 2);
        assert!(store.events_of(&[EventKind::QuestCompleted, EventKind::QuestFailed], None).unwrap().is_empty());
    }

    #[test]
    fn quest_event_unlocks_rules() {
        let store = Store::open_in_memory().unwrap();
        let fumble = parse_rule(
            "id = \"fumble\"\nname = \"Fumble\"\ntier = \"bronze\"\nxp = 5\nfallback = \"f\"\ntrigger = [\"quest_failed\"]\ncounter = { type = \"run\", at = 3 }\n",
        )
        .unwrap();
        let rules = Rules { list: vec![fumble], ..Default::default() };
        let trigger = ev(EventKind::Commit, "r", mins(-1), json!({}));
        run(&store, &rules, &trigger);
        let offer = offer_for(&store, &[q(HOT_STREAK)], &[], &Config::default(), &trigger, t0(), tz(), &mut zero()).unwrap().unwrap();
        let mut unlocked = vec![];
        for i in 0..3 {
            accept(&store, &offer, mins(i * 120)).unwrap();
            let (_, out, _) = expire_quest(&store, &rules, &Config::default(), mins(i * 120 + 31), tz()).unwrap().unwrap();
            unlocked.push(out.unlocks.iter().map(|u| u.rule_id.clone()).collect::<Vec<_>>());
        }
        assert_eq!(unlocked, vec![vec![], vec![], vec!["fumble".to_string()]]);
        assert_eq!(store.total_xp().unwrap(), 10 + 5);
    }

    #[test]
    fn quest_completed_rules_see_the_new_chain() {
        let store = Store::open_in_memory().unwrap();
        let gang = parse_rule(
            "id = \"gang\"\nname = \"Gang\"\ntier = \"bronze\"\nxp = 7\nfallback = \"f\"\ntrigger = [\"quest_completed\"]\nfilter = { chain = { min = 2 } }\n",
        )
        .unwrap();
        let rules = Rules { list: vec![gang], ..Default::default() };
        store.meta_set(QUEST_CHAIN, "1").unwrap();
        start(&store, &q(SHIP_IT), &ev(EventKind::Commit, "r", mins(-1), json!({"github_repo": "r"})));
        run(&store, &rules, &ev(EventKind::Push, "r", mins(1), json!({})));
        let o = run(&store, &rules, &ev(EventKind::PrOpened, "r", mins(2), json!({})));
        assert_eq!(o.unlocks.iter().map(|u| u.rule_id.as_str()).collect::<Vec<_>>(), vec!["gang"]);
        assert!(o.xp_gains.iter().any(|g| g.label == "Quest: Ship It (Speedrun)" && g.amount == 750));
    }

    #[test]
    fn quest_completion_reports_source() {
        let store = Store::open_in_memory().unwrap();
        let gang = parse_rule(
            "id = \"gang\"\nname = \"Gang\"\ntier = \"gold\"\nxp = 7\nfallback = \"f\"\ntrigger = [\"quest_completed\"]\n",
        )
        .unwrap();
        let rules = Rules { list: vec![gang], ..Default::default() };
        let def = q(SHIP_IT);
        start(&store, &def, &ev(EventKind::Commit, "r", mins(-1), json!({"github_repo": "r"})));
        run(&store, &rules, &ev(EventKind::Push, "r", mins(1), json!({})));
        let o = run(&store, &rules, &ev(EventKind::PrOpened, "r", mins(2), json!({})));
        assert_eq!(o.unlocks.len(), 1, "the quest_completed rule unlocked");
        // The quest drops, and so does the achievement its completion unlocked.
        let quest = DropSource { from: DropFrom::Quest, id: def.id.clone(), tier: def.tier };
        let gang = DropSource { from: DropFrom::Achievement, id: "gang".into(), tier: Tier::Gold };
        assert_eq!(o.drop_sources.len(), 2, "{:?}", o.drop_sources);
        assert!(o.drop_sources.contains(&quest) && o.drop_sources.contains(&gang), "{:?}", o.drop_sources);
    }

    const MOP: &str = include_str!("../../assets/quests/mop_up_duty.toml");

    fn item(text: &str) -> ItemDef {
        crate::loot::parse_item(text).unwrap()
    }

    /// Put a bag copy of `id` in charm slot `slot`.
    fn equip(store: &Store, id: &str, slot: u32) {
        let row = store.insert_item(id, t0()).unwrap();
        store.set_item_state(row, ItemState::Equipped, Some(slot), t0()).unwrap();
    }

    /// Start (or arm) `e` from a fresh bag item.
    fn arm(store: &Store, e: Effect, curse: bool) {
        let row = store.insert_item("thing", t0()).unwrap();
        effects::start(store, row, "thing", &e, curse, t0()).unwrap();
    }

    fn named(id: &str) -> QuestDef {
        let mut d = easy(1.0);
        d.id = id.into();
        d
    }

    #[test]
    fn quest_chance_charm_raises_roll() {
        let quests = [easy(0.04)];
        let items = [item(include_str!("../../assets/items/rabbits_foot.toml"))];
        let cfg = no_gap();
        let e = ev(EventKind::Commit, "r", t0(), json!({}));
        let store = Store::open_in_memory().unwrap();
        assert!(offer_for(&store, &quests, &items, &cfg, &e, t0(), tz(), &mut || 0.05).unwrap().is_none(), "0.05 misses 0.04");
        equip(&store, "rabbits_foot", 1);
        assert!(offer_for(&store, &quests, &items, &cfg, &e, t0(), tz(), &mut || 0.05).unwrap().is_some(), "0.04 + 0.02 charm");

        // A running quest_chance ticks once per event that has a candidate.
        let store = Store::open_in_memory().unwrap();
        arm(&store, Effect::QuestChance { add: 0.02, len: Some(Length::Events(1)) }, false);
        let push = ev(EventKind::Push, "r", t0(), json!({}));
        assert!(offer_for(&store, &quests, &[], &cfg, &push, t0(), tz(), &mut || 0.05).unwrap().is_none());
        assert_eq!(effects::running(&store, t0()).unwrap().len(), 1, "no candidate, no tick");
        assert!(offer_for(&store, &quests, &[], &cfg, &e, t0(), tz(), &mut || 0.05).unwrap().is_some(), "0.04 + 0.02 tonic");
        assert!(effects::running(&store, t0()).unwrap().is_empty(), "the one event was counted");
    }

    #[test]
    fn pass_forgiveness_keeps_pass_count() {
        let store = Store::open_in_memory().unwrap();
        let cfg = QuestsConfig::default();
        let items = [item(include_str!("../../assets/items/forgiving_pendant.toml"))];
        store.meta_set(QUEST_CHAIN, "2").unwrap();
        assert!(!pass(&store, &cfg, &items).unwrap());
        assert_eq!(chain(&store).unwrap().passes, 1);
        equip(&store, "forgiving_pendant", 1);
        for _ in 0..5 {
            assert!(!pass(&store, &cfg, &items).unwrap());
        }
        assert_eq!(chain(&store).unwrap(), Chain { n: 2, best: 0, passes: 1 });
    }

    #[test]
    fn ward_saves_chain_once() {
        let store = Store::open_in_memory().unwrap();
        let rules = Rules::default();
        let cfg = Config::default();
        store.meta_set(QUEST_CHAIN, "3").unwrap();
        arm(&store, Effect::ChainWard, false);
        let trigger = ev(EventKind::Commit, "r", mins(-1), json!({}));
        run(&store, &rules, &trigger);
        let offer = offer_for(&store, &[q(HOT_STREAK)], &[], &cfg, &trigger, t0(), tz(), &mut zero()).unwrap().unwrap();
        accept(&store, &offer, t0()).unwrap();
        let (e, _, _) = expire_quest(&store, &rules, &cfg, mins(31), tz()).unwrap().unwrap();
        assert_eq!((e.data["warded"].as_bool(), e.data["chain_lost"].as_u64()), (Some(true), Some(0)));
        assert_eq!(chain(&store).unwrap().n, 3, "the ward kept the chain");
        assert!(effects::armed(&store, "chain_ward", false).unwrap().is_none(), "used up");

        accept(&store, &offer, mins(120)).unwrap();
        let (e, _, _) = expire_quest(&store, &rules, &cfg, mins(151), tz()).unwrap().unwrap();
        assert_eq!((e.data.get("warded"), e.data["chain_lost"].as_u64()), (None, Some(3)));
        assert_eq!(chain(&store).unwrap().n, 0);
    }

    #[test]
    fn quest_reward_multiplies_completion_once() {
        let store = Store::open_in_memory().unwrap();
        let rules = Rules::default();
        arm(&store, Effect::QuestReward { mult: 2.0 }, false);
        let trigger = ev(EventKind::Commit, "r", mins(-1), json!({}));
        run(&store, &rules, &trigger);
        let offer = offer_for(&store, &[q(HOT_STREAK)], &[], &Config::default(), &trigger, t0(), tz(), &mut zero()).unwrap().unwrap();
        let quest_gain = |o: &Outcome| o.xp_gains.iter().find(|g| g.label == "Quest: Hot Streak").map(|g| g.amount);
        let finish = |at: i64| {
            accept(&store, &offer, mins(at)).unwrap();
            let mut last = Outcome::default();
            for m in 1..=4 {
                last = run(&store, &rules, &ev(EventKind::Commit, "r", mins(at + m), json!({})));
            }
            assert_eq!(last.quest.as_ref().map(|v| v.status), Some(QuestStatus::Completed));
            last
        };
        let o = finish(0);
        assert_eq!(quest_gain(&o), Some(250), "125 x 1.0 x 2");
        let done = store.events_of(&[EventKind::QuestCompleted], None).unwrap();
        assert_eq!(done[0].data["xp"].as_u64(), Some(250));
        assert!(effects::armed(&store, "quest_reward", false).unwrap().is_none(), "used up");
        let o = finish(120);
        assert_eq!(quest_gain(&o), Some(125), "the same offer again, no bonus");
    }

    #[test]
    fn curse_quest_time_shortens_next_accept_floor_one_minute() {
        let store = Store::open_in_memory().unwrap();
        let offer = offer_for(&store, &[easy(1.0)], &[], &no_gap(), &ev(EventKind::Commit, "r", t0(), json!({})), t0(), tz(), &mut zero())
            .unwrap()
            .unwrap();
        assert_eq!(offer.minutes, 30);
        arm(&store, Effect::QuestTime { minutes: -20 }, true);
        assert_eq!(accept(&store, &offer, t0()).unwrap().deadline, mins(10));
        assert!(effects::armed(&store, "quest_time", true).unwrap().is_none(), "used up");
        cancel(&store, t0()).unwrap();
        arm(&store, Effect::QuestTime { minutes: -30 }, true);
        assert_eq!(accept(&store, &offer, mins(60)).unwrap().deadline, mins(61), "never below a minute");
        cancel(&store, mins(60)).unwrap();
        assert_eq!(accept(&store, &offer, mins(120)).unwrap().deadline, mins(150), "only the next accept");
    }

    #[test]
    fn no_pass_offer_flag_and_consumption() {
        let store = Store::open_in_memory().unwrap();
        let cfg = no_gap();
        let quests = [easy(1.0)];
        let e = ev(EventKind::Commit, "r", t0(), json!({}));
        let offer = |store: &Store| offer_for(store, &quests, &[], &cfg, &e, t0(), tz(), &mut zero()).unwrap().unwrap();
        assert!(offer(&store).can_pass);
        arm(&store, Effect::NoPass { offers: 2 }, true);
        assert!(!offer(&store).can_pass);
        pass(&store, &cfg.quests, &[]).unwrap();
        assert_eq!(effects::armed(&store, "no_pass", true).unwrap().unwrap().left, Some(1), "a pass answers one");
        let o = offer(&store);
        assert!(!o.can_pass);
        accept(&store, &o, t0()).unwrap();
        assert!(effects::armed(&store, "no_pass", true).unwrap().is_none(), "an accept answers one");
        cancel(&store, t0()).unwrap();
        assert!(offer(&store).can_pass);
    }

    #[test]
    fn summon_uses_recent_matching_event_and_respects_cooldown() {
        let store = Store::open_in_memory().unwrap();
        let rules = Rules::default();
        let big = json!({"lines_added": 400, "lines_removed": 0});
        run(&store, &rules, &ev(EventKind::Commit, "old", mins(-25 * 60), big.clone()));
        run(&store, &rules, &ev(EventKind::Commit, "a", mins(-120), big.clone()));
        run(&store, &rules, &ev(EventKind::Commit, "b", mins(-60), big.clone()));
        run(&store, &rules, &ev(EventKind::Commit, "small", mins(-30), json!({"lines_added": 10, "lines_removed": 0})));
        // min_gap_minutes is ignored: an offer was just shown.
        store.meta_set(QUEST_LAST_OFFER, &t0().to_rfc3339()).unwrap();
        let quests = [q(MOP)];
        let cfg = Config::default();
        let found = summon_candidates(&store, &quests, &cfg, t0(), tz(), None).unwrap();
        let picked: Vec<(&str, Option<&str>)> = found.iter().map(|(d, e)| (d.id.as_str(), e.repo.as_deref())).collect();
        assert_eq!(picked, [("mop_up_duty", Some("b"))], "the most recent matching event in 24 h");

        let later = mins(5);
        let offers = summon_offers(&store, &quests, &[], &cfg, later, tz(), 1, None, &mut zero()).unwrap();
        assert_eq!(offers.len(), 1);
        assert_eq!((offers[0].trigger.repo.as_deref(), offers[0].binding.repo.as_deref()), (Some("b"), Some("b")));
        let stamp = later.to_rfc3339();
        assert_eq!(store.meta_get(QUEST_LAST_OFFER).unwrap(), Some(stamp.clone()));
        assert_eq!(store.meta_get(&last_offer_key("mop_up_duty")).unwrap(), Some(stamp));
        assert!(summon_candidates(&store, &quests, &cfg, mins(60), tz(), None).unwrap().is_empty(), "24 h cooldown");
    }

    #[test]
    fn summon_none_when_active_quest() {
        let store = Store::open_in_memory().unwrap();
        let trigger = ev(EventKind::Commit, "r", mins(-10), json!({}));
        run(&store, &Rules::default(), &trigger);
        let quests = [easy(1.0)];
        let cfg = Config::default();
        assert_eq!(summon_candidates(&store, &quests, &cfg, t0(), tz(), None).unwrap().len(), 1);
        let off: Config = toml::from_str("[quests]\nenabled = false\n").unwrap();
        assert!(summon_candidates(&store, &quests, &off, t0(), tz(), None).unwrap().is_empty(), "quests off");
        let offer = summon_offers(&store, &quests, &[], &cfg, t0(), tz(), 1, None, &mut zero()).unwrap().remove(0);
        accept(&store, &offer, t0()).unwrap();
        assert!(summon_candidates(&store, &quests, &cfg, t0(), tz(), None).unwrap().is_empty());
        assert!(summon_offers(&store, &quests, &[], &cfg, t0(), tz(), 1, None, &mut zero()).unwrap().is_empty());
    }

    #[test]
    fn summon_choice_distinct() {
        let quests = [named("a"), named("b"), named("c")];
        let cfg = Config::default();
        let ids = |n: usize, roll: f64| {
            let store = Store::open_in_memory().unwrap();
            run(&store, &Rules::default(), &ev(EventKind::Commit, "r", mins(-10), json!({})));
            let mut ids: Vec<String> =
                summon_offers(&store, &quests, &[], &cfg, t0(), tz(), n, None, &mut || roll).unwrap().into_iter().map(|o| o.quest_id).collect();
            ids.sort();
            ids
        };
        for roll in [0.0, 0.5, 0.99] {
            let two = ids(2, roll);
            assert_eq!(two.len(), 2, "roll {roll}");
            assert_ne!(two[0], two[1]);
        }
        assert_eq!(ids(5, 0.0), ["a", "b", "c"], "no more than there are candidates");
    }

    #[test]
    fn reroll_excludes_current() {
        let quests = [named("a"), named("b")];
        let cfg = Config::default();
        let store = Store::open_in_memory().unwrap();
        run(&store, &Rules::default(), &ev(EventKind::Commit, "r", mins(-10), json!({})));
        let found = summon_candidates(&store, &quests, &cfg, t0(), tz(), Some("a")).unwrap();
        assert_eq!(found.iter().map(|(d, _)| d.id.as_str()).collect::<Vec<_>>(), ["b"]);
        for roll in [0.0, 0.99] {
            let o = summon_offers(&store, &quests, &[], &cfg, t0(), tz(), 1, Some("a"), &mut || roll).unwrap();
            assert_eq!(o.iter().map(|o| o.quest_id.as_str()).collect::<Vec<_>>(), ["b"]);
        }
    }

    #[test]
    fn offer_shows_drop_chance() {
        let e = ev(EventKind::Commit, "r", t0(), json!({}));
        let store = Store::open_in_memory().unwrap();
        let o = offer_for(&store, &[easy(1.0)], &[], &no_gap(), &e, t0(), tz(), &mut zero()).unwrap().unwrap();
        assert!((o.drop_chance - 0.40).abs() < 1e-9, "bronze quest default");
        // Equipped loot_luck counts.
        let magpie = item(include_str!("../../assets/items/magpie_charm.toml"));
        let luck = match magpie.effects[0] {
            Effect::LootLuck { add } => add,
            ref other => panic!("magpie is {other:?}"),
        };
        equip(&store, &magpie.id, 1);
        let o = offer_for(&store, &[easy(1.0)], std::slice::from_ref(&magpie), &no_gap(), &e, t0(), tz(), &mut zero()).unwrap().unwrap();
        assert!((o.drop_chance - (0.40 + luck)).abs() < 1e-9);
        let summoned = summon_offers(&store, &[easy(1.0)], std::slice::from_ref(&magpie), &Config::default(), t0(), tz(), 1, None, &mut zero())
            .unwrap();
        assert!(summoned.is_empty(), "the trigger was never stored");
        run(&store, &Rules::default(), &e);
        let summoned = summon_offers(&store, &[easy(1.0)], std::slice::from_ref(&magpie), &Config::default(), mins(1), tz(), 1, None, &mut zero())
            .unwrap();
        assert!((summoned[0].drop_chance - (0.40 + luck)).abs() < 1e-9);
        let mut off: Config = toml::from_str("[loot]\nenabled = false\n[quests]\nmin_gap_minutes = 0\n").unwrap();
        off.quests.min_gap_minutes = 0;
        let o = offer_for(&Store::open_in_memory().unwrap(), &[easy(1.0)], &[], &off, &e, t0(), tz(), &mut zero()).unwrap().unwrap();
        assert_eq!(o.drop_chance, 0.0, "loot off");
    }

    #[test]
    fn offer_carries_its_window() {
        let e = ev(EventKind::Commit, "r", t0(), json!({}));
        let store = Store::open_in_memory().unwrap();
        let mut cfg = no_gap();
        cfg.quests.offer_seconds = 45;
        let o = offer_for(&store, &[easy(1.0)], &[], &cfg, &e, t0(), tz(), &mut zero()).unwrap().unwrap();
        assert_eq!(o.offer_seconds, 45);
        // Equipped offer_time charms add their seconds.
        let patient = item(include_str!("../../assets/items/patient_hourglass_charm.toml"));
        equip(&store, &patient.id, 1);
        let o = offer_for(&store, &[easy(1.0)], std::slice::from_ref(&patient), &cfg, &e, t0(), tz(), &mut zero()).unwrap().unwrap();
        assert_eq!(o.offer_seconds, 75);
        run(&store, &Rules::default(), &e);
        let summoned = summon_offers(&store, &[easy(1.0)], std::slice::from_ref(&patient), &cfg, mins(1), tz(), 1, None, &mut zero()).unwrap();
        assert_eq!(summoned[0].offer_seconds, 75, "summoned offers too");
    }

    /// Make writing meta key `key` fail.
    fn fail_meta(store: &Store, key: &str) {
        store
            .exec_raw(&format!(
                "CREATE TRIGGER fail_meta BEFORE INSERT ON meta WHEN NEW.key = '{key}' BEGIN SELECT RAISE(ABORT, 'boom'); END;"
            ))
            .unwrap();
    }

    #[test]
    fn failed_offer_rolls_back_its_writes() {
        let store = Store::open_in_memory().unwrap();
        arm(&store, Effect::QuestChance { add: 0.02, len: Some(Length::Events(1)) }, false);
        fail_meta(&store, &last_offer_key("easy"));
        let e = ev(EventKind::Commit, "r", t0(), json!({}));
        assert!(offer_for(&store, &[easy(1.0)], &[], &no_gap(), &e, t0(), tz(), &mut zero()).is_err());
        assert!(!store.in_tx(), "the transaction was closed");
        assert_eq!(effects::running(&store, t0()).unwrap().len(), 1, "the quest_chance tick was rolled back");
        assert_eq!(store.meta_get(QUEST_LAST_OFFER).unwrap(), None, "the gap stamp was rolled back");
    }

    #[test]
    fn failed_summon_rolls_back_its_writes() {
        let store = Store::open_in_memory().unwrap();
        run(&store, &Rules::default(), &ev(EventKind::Commit, "r", mins(-10), json!({})));
        let quests = [named("a"), named("b")];
        fail_meta(&store, &last_offer_key("b"));
        assert!(summon_offers(&store, &quests, &[], &Config::default(), t0(), tz(), 2, None, &mut zero()).is_err());
        assert!(!store.in_tx(), "the transaction was closed");
        assert_eq!(store.meta_get(QUEST_LAST_OFFER).unwrap(), None, "the gap stamp was rolled back");
        assert_eq!(store.meta_get(&last_offer_key("a")).unwrap(), None, "a's cooldown stamp was rolled back");
    }
}
