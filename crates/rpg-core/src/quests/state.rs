//! Quest state: offers, the active quest's steps, the chain, completion and expiry.
//!
//! An accepted quest is a `quests` row. Its `steps` column is a snapshot of the definition's
//! steps (`[{ "kind", "filter", "count", "label" }]`, `filter` being the step's filter table as
//! written), so editing or deleting the quest file never changes a quest in progress.
use super::def::{QuestDef, QuestStep, Same};
use crate::config::{Config, QuestsConfig};
use crate::engine::{apply_rules, in_tx, Outcome, XpGain};
use crate::event::{Event, EventKind, Source};
use crate::filters::{Filter, RawFilter};
use crate::github;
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

/// What a bound quest is about, in words, for the offer, the pill and the character sheet.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Target {
    /// `PR`, `repo` or `branch`: only this one counts.
    pub scope: String,
    /// e.g. `rpg #107`, `rpg` or `rpg \u{b7} feat/x`.
    pub name: String,
    /// The PR's title, when the trigger knew it.
    pub title: Option<String>,
}

/// A GitHub repo and branch that must not already have an open PR (`unless_open_pr`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BranchHead {
    pub repo: String,
    pub branch: String,
}

/// The trigger's GitHub repo and branch, when it knows both.
fn branch_head(ev: &Event) -> Option<BranchHead> {
    let repo = data_str(ev, "github_repo").filter(|g| !g.is_empty())?;
    Some(BranchHead { repo, branch: data_str(ev, "branch")? })
}

/// Whether the latest poll saw an open PR from `head`. No poll yet means no.
fn has_open_pr(store: &Store, head: &BranchHead) -> Result<bool> {
    let open = github::parse_open_heads(store.meta_get(github::OPEN_PRS_KEY)?.as_deref());
    Ok(open.iter().any(|h| h.is(&head.repo, &head.branch)))
}

/// What later events must share with the trigger (`same` in the quest file). An unset field
/// is no constraint.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Binding {
    pub repo: Option<String>,
    pub branch: Option<String>,
    pub pr_url: Option<String>,
    /// For display only; never matched on. Missing on quests accepted before 0.21.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<Target>,
    /// The trigger's branch, if the quest has `unless_open_pr`. Never matched on: a PR that was
    /// already open from it calls the quest off. Missing on quests accepted before 0.21.2.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unless_open: Option<BranchHead>,
    /// The trigger's time: steps count from here, so work done while the offer was up isn't
    /// lost. Quests accepted before 0.22 have none and count from accepting.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since: Option<DateTime<Utc>>,
}

/// The repo an event belongs to for `same`: its GitHub repo when it knows it (so clones and
/// GitHub events agree), else its own `repo`.
fn resolved_repo(ev: &Event) -> Option<String> {
    ev.data["github_repo"].as_str().filter(|g| !g.is_empty()).map(str::to_string).or_else(|| ev.repo.clone())
}

fn data_str(ev: &Event, key: &str) -> Option<String> {
    ev.data[key].as_str().map(str::to_string)
}

/// `app #3` from `https://github.com/o/app/pull/3`. PR events all carry the url, but reviews
/// have no number or title.
fn pr_name(url: &str) -> Option<String> {
    let mut parts = url.trim_end_matches('/').rsplit('/');
    let (number, pull, repo) = (parts.next()?, parts.next()?, parts.next()?);
    (pull == "pull" && !repo.is_empty() && number.parse::<u64>().is_ok()).then(|| format!("{repo} #{number}"))
}

fn target(same: Same, trigger: &Event) -> Option<Target> {
    let repo = || resolved_repo(trigger).and_then(|r| r.rsplit(['/', '\\']).find(|p| !p.is_empty()).map(str::to_string));
    let (scope, name, title) = match same {
        Same::Pr => ("PR", pr_name(&data_str(trigger, "url")?)?, data_str(trigger, "title")),
        Same::Repo => ("repo", repo()?, None),
        Same::Branch => ("branch", format!("{} \u{b7} {}", repo()?, data_str(trigger, "branch")?), None),
    };
    Some(Target { scope: scope.into(), name, title })
}

pub fn bind(same: Option<Same>, trigger: &Event) -> Binding {
    let binding = match same {
        None => Binding::default(),
        Some(Same::Repo) => Binding { repo: resolved_repo(trigger), ..Default::default() },
        Some(Same::Branch) => Binding { repo: resolved_repo(trigger), branch: data_str(trigger, "branch"), ..Default::default() },
        Some(Same::Pr) => Binding { pr_url: data_str(trigger, "url"), ..Default::default() },
    };
    Binding { target: same.and_then(|s| target(s, trigger)), ..binding }
}

/// Whether the PR at `url` is known to have merged. A PR merges once, so a quest that still
/// needs that merge can't be won.
fn has_merged(store: &Store, url: &str) -> Result<bool> {
    Ok(!store.events_with_field(&[EventKind::PrMerged], "url", url)?.is_empty())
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
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuestStatus {
    Active,
    Checking,
    Completed,
    Failed,
    Cancelled,
    /// Called off: when it was accepted, its PR had already merged, or the branch it wanted a
    /// PR from already had one open.
    /// Stored as `cancelled`.
    Voided,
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
    /// The one PR, repo or branch that counts, if the quest is tied to one.
    pub target: Option<Target>,
}

pub fn offer_for(
    store: &Store,
    quests: &[QuestDef],
    cfg: &Config,
    ev: &Event,
    now: DateTime<Utc>,
    tz: FixedOffset,
    roll: &mut dyn FnMut() -> f64,
) -> Result<Option<Offer>> {
    if !cfg.quests.enabled || !cfg.paths.allows(ev.repo.as_deref()) || ev.kind.is_quest() || ev.backfill {
        return Ok(None);
    }
    let fresh = match ev.source {
        Source::Github => FRESH_MINUTES + cfg.github.poll_minutes as i64,
        _ => FRESH_MINUTES,
    };
    if now - ev.ts > Duration::minutes(fresh) || store.active_quest()?.is_some() {
        return Ok(None);
    }
    if let Some(last) = meta_time(store, QUEST_LAST_OFFER)? {
        if now < last + Duration::minutes(cfg.quests.min_gap_minutes as i64) {
            return Ok(None);
        }
    }
    // A GitHub step needs GitHub on, and when it is bound to the trigger's repo or branch, a
    // trigger that knows its GitHub repo (a GitHub event's own repo is one).
    let knows_github_repo = ev.source == Source::Github || ev.data["github_repo"].as_str().is_some_and(|g| !g.is_empty());
    let completable = |q: &QuestDef| {
        !q.has_github_step() || (cfg.github.enabled && (!matches!(q.same, Some(Same::Repo | Same::Branch)) || knows_github_repo))
    };
    // `unless_open_pr`: the trigger's GitHub repo and branch already have an open PR, as the
    // latest poll saw it. A trigger without both blocks nothing.
    let head = branch_head(ev);
    let branch_has_pr = head.as_ref().map_or(Ok(false), |h| has_open_pr(store, h))?;
    // Every candidate rolls its own `chance`, so file order doesn't matter; when several hit,
    // one more roll picks among them.
    let mut hits = Vec::new();
    for def in quests.iter().filter(|q| q.enabled && q.trigger.contains(&ev.kind) && q.filter.matches(ev, tz) && completable(q)) {
        if let Some(last) = meta_time(store, &last_offer_key(&def.id))? {
            if now < last + Duration::hours(def.cooldown_hours as i64) {
                continue;
            }
        }
        if def.unless_open_pr && branch_has_pr {
            continue;
        }
        // The trigger's PR may have been opened and merged between two polls.
        if def.same == Some(Same::Pr) && needs_merge(&def.steps) {
            if let Some(url) = ev.data["url"].as_str() {
                if has_merged(store, url)? {
                    continue;
                }
            }
        }
        if roll() < def.chance {
            hits.push(def);
        }
    }
    let def = match hits.len() {
        0 => return Ok(None),
        1 => hits[0],
        n => hits[((roll() * n as f64) as usize).min(n - 1)],
    };
    let stamp = now.to_rfc3339();
    store.meta_set(QUEST_LAST_OFFER, &stamp)?;
    store.meta_set(&last_offer_key(&def.id), &stamp)?;
    let ch = chain(store)?;
    let mult = multiplier(ch.n, &cfg.quests);
    Ok(Some(Offer {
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
        binding: Binding { unless_open: head.filter(|_| def.unless_open_pr), since: Some(ev.ts), ..bind(def.same, ev) },
        steps: def.steps.clone(),
    }))
}

/// Whether the latest poll saw an open PR on the branch `offer` wants without one.
pub fn branch_has_open_pr(store: &Store, offer: &Offer) -> Result<bool> {
    offer.binding.unless_open.as_ref().map_or(Ok(false), |h| has_open_pr(store, h))
}

/// Whether `offer`, already shown, can't be won if accepted now. A PR opened or merged since the
/// trigger counts toward its step, so only one that can't fill the step makes the offer moot.
pub fn is_moot(store: &Store, offer: &Offer, now: DateTime<Utc>, tz: FixedOffset) -> Result<bool> {
    if let Some(head) = offer.binding.unless_open.as_ref() {
        if has_open_pr(store, head)? {
            let opened = store.events_with_field(&[EventKind::PrOpened], "head_branch", &head.branch)?;
            let last = opened.iter().rfind(|e| github::pr_head(e).is_some_and(|h| h.is(&head.repo, &head.branch)));
            if last.is_some_and(|e| e.ts < offer.trigger.ts) {
                return Ok(true);
            }
        }
    }
    let mut track = Track {
        steps: snap_steps(&snapshot(&offer.steps)),
        progress: vec![0; offer.steps.len()],
        binding: offer.binding.clone(),
        trigger_id: offer.trigger.id.clone(),
        accepted_at: now,
        deadline: now + Duration::minutes(offer.minutes as i64),
    };
    Ok(matches!(track.replay(store, tz)?, (Credit::Settled, _)))
}

/// Take back an offer that was never shown, so it uses up no cooldown. Both had passed when it
/// was raised, so clearing them restores that.
pub fn retract(store: &Store, offer: &Offer) -> Result<()> {
    store.meta_set(QUEST_LAST_OFFER, "")?;
    store.meta_set(&last_offer_key(&offer.quest_id), "")
}

fn needs_merge(steps: &[QuestStep]) -> bool {
    steps.iter().any(|s| s.kind == EventKind::PrMerged)
}

/// Start `offer`'s quest now: passes reset to 0 and the deadline is `minutes` from `now`. What
/// was done since the trigger is credited at once, which may complete the quest (the
/// `quest_completed` event is returned, its exp and unlocks are in `out`) or call it off. The
/// caller holds the transaction.
pub(crate) fn accept(
    store: &Store,
    rules: &Rules,
    cfg: &Config,
    offer: &Offer,
    now: DateTime<Utc>,
    tz: FixedOffset,
    out: &mut Outcome,
) -> Result<(QuestView, Option<Event>)> {
    set_meta_u32(store, QUEST_PASSES, 0)?;
    let id = store.insert_quest(&NewQuest {
        quest_id: offer.quest_id.clone(),
        name: offer.name.clone(),
        tier: offer.tier.as_str().to_string(),
        trigger_event_id: offer.trigger.id.clone(),
        binding: serde_json::to_value(&offer.binding)?,
        steps: snapshot(&offer.steps),
        accepted_at: now,
        deadline: now + Duration::minutes(offer.minutes as i64),
        chain_at_start: chain(store)?.n,
        multiplier: offer.multiplier,
        xp: offer.xp,
    })?;
    let mut row = store.active_quest()?.filter(|r| r.id == id).ok_or_else(|| anyhow::anyhow!("quest {id} not stored"))?;
    let mut track = Track::of(&row);
    let (credit, last) = track.replay(store, tz)?;
    row.progress = track.progress;
    settle(store, rules, cfg, &row, credit, last.unwrap_or(now), tz, out)
}

/// An offer passed or ignored. Returns whether that broke the chain (`max_passes` in a row).
pub fn pass(store: &Store, cfg: &QuestsConfig) -> Result<bool> {
    in_tx(store, || {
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
        target: serde_json::from_value::<Binding>(row.binding.clone()).ok().and_then(|b| b.target),
    }
}

pub fn active_view(store: &Store) -> Result<Option<QuestView>> {
    Ok(store.active_quest()?.map(|r| view(&r, QuestStatus::Active)))
}

/// How a quest's steps stand, and what may still count toward them.
struct Track {
    steps: Vec<SnapStep>,
    progress: Vec<u32>,
    binding: Binding,
    trigger_id: String,
    accepted_at: DateTime<Utc>,
    deadline: DateTime<Utc>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Credit {
    /// The event has nothing to do with the quest's current step.
    None,
    Advanced,
    /// It filled the last step.
    Completed,
    /// It shows the quest can't be won: see [`Track::settled_early`].
    Settled,
}

impl Track {
    fn of(row: &QuestRow) -> Track {
        let steps = snap_steps(&row.steps);
        let mut progress = row.progress.clone();
        progress.resize(steps.len(), 0);
        Track {
            steps,
            progress,
            binding: serde_json::from_value(row.binding.clone()).unwrap_or_default(),
            trigger_id: row.trigger_event_id.clone(),
            accepted_at: row.accepted_at,
            deadline: row.deadline,
        }
    }

    fn since(&self) -> DateTime<Utc> {
        self.binding.since.unwrap_or(self.accepted_at)
    }

    /// Credit `ev` to the current step, if it counts.
    fn take(&mut self, ev: &Event, tz: FixedOffset) -> Credit {
        if ev.id == self.trigger_id {
            return Credit::None;
        }
        let current = (0..self.steps.len()).find(|&i| self.progress[i] < self.steps[i].need);
        if let Some(i) = current.filter(|&i| self.steps[i].matches(ev, tz)) {
            if (self.since()..=self.deadline).contains(&ev.ts) && self.binding.matches(ev) {
                self.progress[i] += 1;
                let done = self.progress.iter().zip(&self.steps).all(|(have, s)| *have >= s.need);
                return if done { Credit::Completed } else { Credit::Advanced };
            }
        }
        if self.settled_early(ev) {
            Credit::Settled
        } else {
            Credit::None
        }
    }

    /// Take the stored events since the trigger, up to the one that completes or settles the
    /// quest. Returns what they amount to and the time of the last one that counted.
    fn replay(&mut self, store: &Store, tz: FixedOffset) -> Result<(Credit, Option<DateTime<Utc>>)> {
        let kinds: Vec<EventKind> = self.steps.iter().filter_map(|s| s.kind).collect();
        let (mut credit, mut last) = (Credit::None, None);
        for ev in store.events_of(&kinds, Some(self.since()))?.iter().filter(|e| !e.backfill) {
            match self.take(ev, tz) {
                Credit::None => continue,
                c => (credit, last) = (c, Some(ev.ts)),
            }
            if credit != Credit::Advanced {
                break;
            }
        }
        Ok((credit, last))
    }

    /// Whether `ev`, which didn't count, shows that the quest can't be won (GitHub events arrive
    /// late): before it was accepted, its own PR had merged, or its branch already had an open
    /// PR. Only while the step that PR would have filled is still open.
    fn settled_early(&self, ev: &Event) -> bool {
        if ev.ts >= self.accepted_at {
            return false;
        }
        let settled = match ev.kind {
            EventKind::PrMerged => self.binding.pr_url.is_some() && self.binding.matches(ev),
            EventKind::PrOpened => {
                let from_branch = self.binding.unless_open.as_ref().zip(github::pr_head(ev)).is_some_and(|(want, pr)| pr.is(&want.repo, &want.branch));
                from_branch && open_at(ev, self.accepted_at)
            }
            _ => false,
        };
        settled && self.steps.iter().zip(&self.progress).any(|(s, have)| s.kind == Some(ev.kind) && *have < s.need)
    }
}

/// Whether the PR in `ev` (`pr_opened`, from before `t`) was still open at `t`. GitHub's closing
/// time isn't fetched, so a PR closed without merging counts as closed all along.
fn open_at(ev: &Event, t: DateTime<Utc>) -> bool {
    let merged = ev.data["merged_at"].as_str().and_then(|m| DateTime::parse_from_rfc3339(m).ok());
    ev.data["state"] != "CLOSED" && merged.is_none_or(|m| m >= t)
}

/// Credit `ev` (a live, newly stored, non-quest event) to the active quest's current step, and
/// complete the quest when that fills the last one. Runs inside `process`'s transaction.
pub(crate) fn advance(store: &Store, rules: &Rules, cfg: &Config, ev: &Event, tz: FixedOffset, out: &mut Outcome) -> Result<()> {
    let Some(mut row) = store.active_quest()? else { return Ok(()) };
    let mut track = Track::of(&row);
    let credit = track.take(ev, tz);
    if credit != Credit::None {
        row.progress = track.progress;
        out.quest = Some(settle(store, rules, cfg, &row, credit, ev.ts, tz, out)?.0);
    }
    Ok(())
}

/// Store what `credit` did to `row` (its `progress` already updated): the new progress, a
/// quest called off, or a completed one, which pays the reward, raises the chain and lets rules
/// see its `quest_completed` event (returned). `at` is when the last step was done; work from
/// before accepting completes the quest when it is accepted.
#[allow(clippy::too_many_arguments)]
fn settle(
    store: &Store,
    rules: &Rules,
    cfg: &Config,
    row: &QuestRow,
    credit: Credit,
    at: DateTime<Utc>,
    tz: FixedOffset,
    out: &mut Outcome,
) -> Result<(QuestView, Option<Event>)> {
    if credit == Credit::Settled {
        store.resolve_quest(row.id, "cancelled", None, row.accepted_at)?;
        return Ok((view(row, QuestStatus::Voided), None));
    }
    if credit != Credit::None {
        store.set_quest_progress(row.id, &row.progress)?;
    }
    if credit != Credit::Completed {
        return Ok((view(row, QuestStatus::Active), None));
    }
    let ch = chain(store)?;
    let n = ch.n + 1;
    set_meta_u32(store, QUEST_CHAIN, n)?;
    set_meta_u32(store, QUEST_BEST_CHAIN, ch.best.max(n))?;
    let xp = reward(row.xp, row.multiplier);
    let data = json!({
        "quest_id": row.quest_id,
        "tier": row.tier,
        "chain": n,
        "multiplier": row.multiplier,
        "xp": xp,
        "quest_minutes": quest_minutes(row, at),
    });
    let mut qev = Event::new(EventKind::QuestCompleted, Source::Quest, None, data);
    qev.ts = at.max(row.accepted_at);
    store.insert_event(&qev)?;
    let broken = records::update(store, &qev, tz)?;
    store.resolve_quest(row.id, "completed", Some(&qev.id), qev.ts)?;
    if xp > 0 {
        let label = format!("Quest: {}", row.name);
        store.add_xp(&qev.id, xp, &label, None, qev.ts)?;
        out.xp_gains.push(XpGain { amount: xp, label, achievement: None });
    }
    apply_rules(store, rules, cfg, &qev, &[], tz, &broken, out)?;
    Ok((view(row, QuestStatus::Completed), Some(qev)))
}

/// Whether `ev` (a record, maybe still being added to) already puts one of the active quest's
/// unfinished steps out of reach: the step's kind, within the quest's time, and over a `max`.
pub(crate) fn out_of_reach(row: &QuestRow, ev: &Event) -> bool {
    if ev.ts < row.accepted_at || ev.ts > row.deadline || ev.id == row.trigger_event_id {
        return false;
    }
    let binding: Binding = serde_json::from_value(row.binding.clone()).unwrap_or_default();
    let mut progress = row.progress.clone();
    let steps = snap_steps(&row.steps);
    progress.resize(steps.len(), 0);
    binding.matches(ev)
        && steps.iter().zip(&progress).any(|(s, have)| {
            *have < s.need && s.kind == Some(ev.kind) && s.filter.as_ref().is_some_and(|f| f.over_max(&ev.data))
        })
}

/// Whole minutes from accepting `row` to `at`, when it ended.
fn quest_minutes(row: &QuestRow, at: DateTime<Utc>) -> i64 {
    (at - row.accepted_at).num_minutes().max(0)
}

/// Fail `row` (the active quest) at `at`: reset the chain, record `quest_failed` then and run
/// its rules into `out`. The caller holds the transaction.
pub(crate) fn fail(store: &Store, rules: &Rules, cfg: &Config, row: &QuestRow, at: DateTime<Utc>, tz: FixedOffset, out: &mut Outcome) -> Result<(Event, QuestView)> {
    let lost = chain(store)?.n;
    set_meta_u32(store, QUEST_CHAIN, 0)?;
    let data = json!({ "quest_id": row.quest_id, "tier": row.tier, "chain_lost": lost, "quest_minutes": quest_minutes(row, at) });
    let mut qev = Event::new(EventKind::QuestFailed, Source::Quest, None, data);
    qev.ts = at;
    store.insert_event(&qev)?;
    let broken = records::update(store, &qev, tz)?;
    store.resolve_quest(row.id, "failed", Some(&qev.id), at)?;
    apply_rules(store, rules, cfg, &qev, &[], tz, &broken, out)?;
    Ok((qev, view(row, QuestStatus::Failed)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::{accept_quest, expire_quest, process};
    use crate::event::{EventKind, Source};
    use crate::quests::parse_quest;
    use crate::rules::parse_rule;
    use chrono::Duration;
    use serde_json::{json, Value};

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
        let offer = offer_for(store, std::slice::from_ref(def), &Config::default(), trigger, t0(), tz(), &mut zero())
            .unwrap()
            .expect("offer");
        take_on(store, &offer, t0())
    }

    fn take_on(store: &Store, offer: &Offer, now: DateTime<Utc>) -> QuestView {
        accept_quest(store, &Rules::default(), &Config::default(), offer, now, tz()).unwrap().0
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
        let offer = |e: &Event, roll: f64| offer_for(&store, &quests, &cfg, e, t0(), tz(), &mut || roll).unwrap();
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
        assert!(offer_for(&store, &half, &cfg, &e, t0(), tz(), &mut || 0.7).unwrap().is_none(), "roll misses");
        assert!(offer_for(&store, &half, &cfg, &e, t0(), tz(), &mut || 0.3).unwrap().is_some(), "a miss starts no gap");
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
            offer_for(&store, &quests, &cfg, &e, t0(), tz(), &mut || it.next().expect("one roll too many")).unwrap().map(|o| o.quest_id)
        };
        // A sure thing earlier in the order does not stop a later quest from rolling.
        assert_eq!(pick(&[0.0, 0.2, 0.75]).as_deref(), Some("second"), "both hit; the pick roll chooses the second");
        assert_eq!(pick(&[0.0, 0.2, 0.25]).as_deref(), Some("first"), "both hit; the pick roll chooses the first");
        assert_eq!(pick(&[0.0, 0.9]).as_deref(), Some("first"), "only one hit: no pick roll");
        let halves = [named("a", 0.5), named("b", 0.5)];
        let store = Store::open_in_memory().unwrap();
        let mut it = [0.6, 0.7].into_iter();
        assert!(offer_for(&store, &halves, &cfg, &e, t0(), tz(), &mut || it.next().unwrap()).unwrap().is_none(), "every roll misses");
    }

    #[test]
    fn offer_respects_per_quest_cooldown() {
        let store = Store::open_in_memory().unwrap();
        let quests = [q(SHIP_IT)];
        let cfg = no_gap();
        let at = |m: i64| {
            let e = ev(EventKind::Commit, "r", mins(m), json!({"github_repo": "r"}));
            offer_for(&store, &quests, &cfg, &e, mins(m), tz(), &mut zero()).unwrap()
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
        let o = offer_for(&store, &quests, &cfg, &e, t0(), tz(), &mut zero()).unwrap().unwrap();
        take_on(&store, &o, t0());
        assert!(offer_for(&store, &quests, &cfg, &e, t0(), tz(), &mut zero()).unwrap().is_none());
        cancel(&store, t0()).unwrap();
        assert!(offer_for(&store, &quests, &cfg, &e, t0(), tz(), &mut zero()).unwrap().is_some());
    }

    #[test]
    fn quest_events_never_offer() {
        let store = Store::open_in_memory().unwrap();
        let mut def = easy(1.0);
        def.trigger.push(EventKind::QuestCompleted);
        let mut e = Event::new(EventKind::QuestCompleted, Source::Quest, None, json!({}));
        e.ts = t0();
        assert!(offer_for(&store, &[def], &Config::default(), &e, t0(), tz(), &mut zero()).unwrap().is_none());
    }

    #[test]
    fn excluded_repo_never_offers() {
        let store = Store::open_in_memory().unwrap();
        let cfg: Config = toml::from_str("[paths]\nexclude = ['C:/Temp']\n").unwrap();
        let e = ev(EventKind::Commit, "C:/Temp/scratch", t0(), json!({}));
        assert!(offer_for(&store, &[easy(1.0)], &cfg, &e, t0(), tz(), &mut zero()).unwrap().is_none());
        let e = ev(EventKind::Commit, "C:/work/app", t0(), json!({}));
        assert!(offer_for(&store, &[easy(1.0)], &cfg, &e, t0(), tz(), &mut zero()).unwrap().is_some());
    }

    #[test]
    fn disabled_quests_never_offer() {
        let store = Store::open_in_memory().unwrap();
        let cfg: Config = toml::from_str("[quests]\nenabled = false\n").unwrap();
        let e = ev(EventKind::Commit, "r", t0(), json!({}));
        assert!(offer_for(&store, &[easy(1.0)], &cfg, &e, t0(), tz(), &mut zero()).unwrap().is_none());
        let mut off = easy(1.0);
        off.enabled = false;
        assert!(offer_for(&store, &[off], &Config::default(), &e, t0(), tz(), &mut zero()).unwrap().is_none());
    }

    #[test]
    fn github_quests_need_github() {
        let quests = [q(SHIP_IT)];
        let linked = ev(EventKind::Commit, "C:/w", mins(0), json!({"github_repo": "o/w"}));
        let off: Config = toml::from_str("[github]
enabled = false
").unwrap();
        let store = Store::open_in_memory().unwrap();
        assert!(offer_for(&store, &quests, &off, &linked, t0(), tz(), &mut zero()).unwrap().is_none(), "github off");
        let store = Store::open_in_memory().unwrap();
        let local = ev(EventKind::Commit, "C:/w", mins(0), json!({}));
        assert!(offer_for(&store, &quests, &Config::default(), &local, t0(), tz(), &mut zero()).unwrap().is_none(), "no github remote");
        let store = Store::open_in_memory().unwrap();
        assert!(offer_for(&store, &quests, &Config::default(), &linked, t0(), tz(), &mut zero()).unwrap().is_some());
        // Quests without a GitHub step still offer with GitHub off.
        let store = Store::open_in_memory().unwrap();
        assert!(offer_for(&store, &[q(HOT_STREAK)], &off, &local, t0(), tz(), &mut zero()).unwrap().is_some());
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
        offer_for(store, std::slice::from_ref(def), &Config::default(), e, t0(), tz(), &mut zero()).unwrap().is_some()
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
        assert!(offer_for(&store, &quests, &cfg, &pr, t0(), tz(), &mut zero()).unwrap().is_some(), "12 min old PR");
        let store = Store::open_in_memory().unwrap();
        let late = ev(EventKind::PrOpened, "o/w", mins(-16), json!({"url": "u"}));
        assert!(offer_for(&store, &quests, &cfg, &late, t0(), tz(), &mut zero()).unwrap().is_none(), "past poll + 5");
        let store = Store::open_in_memory().unwrap();
        let commit = ev(EventKind::Commit, "r", mins(-6), json!({}));
        assert!(offer_for(&store, &[easy(1.0)], &cfg, &commit, t0(), tz(), &mut zero()).unwrap().is_none(), "6 min old commit");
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
    fn events_before_the_trigger_or_after_the_deadline_dont_count() {
        let store = Store::open_in_memory().unwrap();
        let rules = Rules::default();
        let trigger = ev(EventKind::Commit, "r", mins(-1), json!({}));
        start(&store, &q(HOT_STREAK), &trigger);
        assert!(run(&store, &rules, &trigger).quest.is_none(), "the trigger itself");
        let early = ev(EventKind::Commit, "r", mins(-1) - Duration::seconds(1), json!({}));
        assert!(run(&store, &rules, &early).quest.is_none(), "before the trigger");
        assert!(run(&store, &rules, &ev(EventKind::Commit, "r", mins(31), json!({}))).quest.is_none(), "after deadline");
        assert_eq!(progress(&store), vec![0]);
        assert!(run(&store, &rules, &ev(EventKind::Commit, "r", mins(30), json!({}))).quest.is_some(), "at the deadline");
    }

    fn offer_ship_it(store: &Store) -> Offer {
        let trigger = ev(EventKind::Commit, "C:/w", mins(-3), json!({"github_repo": "octo/widget", "branch": "feat/x"}));
        run(store, &Rules::default(), &trigger);
        offer_for(store, &[q(SHIP_IT)], &Config::default(), &trigger, mins(-2), tz(), &mut zero()).unwrap().expect("offer")
    }

    fn push_at(ts: DateTime<Utc>) -> Event {
        ev(EventKind::Push, "C:/w", ts, json!({"github_repo": "octo/widget", "branch": "feat/x"}))
    }

    #[test]
    fn work_done_while_the_offer_was_up_counts() {
        // Pushed before accepting; the PR comes after.
        let store = Store::open_in_memory().unwrap();
        let rules = Rules::default();
        let offer = offer_ship_it(&store);
        run(&store, &rules, &push_at(mins(-1)));
        let v = take_on(&store, &offer, t0());
        assert_eq!((v.status, v.deadline), (QuestStatus::Active, mins(15)), "the clock starts at accepting");
        assert_eq!(progress(&store), vec![1, 0]);
        let o = run(&store, &rules, &opened_from("feat/x", mins(1), "OPEN", None));
        assert_eq!(o.quest.unwrap().status, QuestStatus::Completed);

        // Both came before accepting, but the poll finds the PR only after.
        let store = Store::open_in_memory().unwrap();
        let offer = offer_ship_it(&store);
        run(&store, &rules, &push_at(mins(-2)));
        take_on(&store, &offer, t0());
        let o = run(&store, &rules, &opened_from("feat/x", mins(-1), "OPEN", None));
        assert_eq!(o.quest.unwrap().status, QuestStatus::Completed);
        let done = &store.events_of(&[EventKind::QuestCompleted], None).unwrap()[0];
        assert_eq!(done.ts, t0(), "never completed before it was accepted");
    }

    #[test]
    fn accepting_a_quest_already_done_completes_it_once() {
        let store = Store::open_in_memory().unwrap();
        store.meta_set(QUEST_CHAIN, "1").unwrap();
        let offer = offer_ship_it(&store);
        let rules = Rules::default();
        run(&store, &rules, &push_at(mins(-2)));
        let pr = opened_from("feat/x", mins(-1), "OPEN", None);
        run(&store, &rules, &pr);
        let before = store.total_xp().unwrap();
        let (v, done) = accept_quest(&store, &rules, &Config::default(), &offer, t0(), tz()).unwrap();
        let (qev, out) = done.expect("completed");
        assert_eq!((v.status, qev.kind, qev.ts), (QuestStatus::Completed, EventKind::QuestCompleted, t0()));
        assert_eq!((out.xp_gains.len(), out.total_xp, store.total_xp().unwrap()), (1, before + 750, before + 750));
        assert_eq!(chain(&store).unwrap().n, 2);
        assert!(store.active_quest().unwrap().is_none());
        assert!(run(&store, &rules, &pr).quest.is_none());
        assert_eq!(store.events_of(&[EventKind::QuestCompleted], None).unwrap().len(), 1);
    }

    /// A quest accepted by an older build stores no `since`: it counts from accepting, as then.
    #[test]
    fn quests_from_older_builds_count_from_accepting() {
        let store = Store::open_in_memory().unwrap();
        let mut offer = offer_ship_it(&store);
        offer.binding.since = None;
        take_on(&store, &offer, t0());
        assert!(run(&store, &Rules::default(), &push_at(mins(-1))).quest.is_none());
        assert!(run(&store, &Rules::default(), &push_at(mins(1))).quest.is_some());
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
        assert_eq!(
            row.binding,
            json!({ "repo": "r", "branch": null, "pr_url": null, "target": { "scope": "repo", "name": "r", "title": null }, "since": "2026-01-05T09:59:00Z" })
        );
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
        assert!(!pass(&store, &cfg).unwrap());
        assert!(!pass(&store, &cfg).unwrap());
        assert_eq!(chain(&store).unwrap().passes, 2);
        assert!(pass(&store, &cfg).unwrap());
        assert_eq!((chain(&store).unwrap().n, chain(&store).unwrap().passes), (0, 0));
        pass(&store, &cfg).unwrap();
        assert_eq!(chain(&store).unwrap().passes, 1);
        start(&store, &q(HOT_STREAK), &ev(EventKind::Commit, "r", mins(-1), json!({})));
        assert_eq!(chain(&store).unwrap().passes, 0, "accept resets passes");
    }

    fn pr(kind: EventKind, n: u32, ts: DateTime<Utc>) -> Event {
        ev(kind, "o/app", ts, json!({"url": format!("https://github.com/o/app/pull/{n}"), "title": "Fix it"}))
    }

    #[test]
    fn a_merge_from_before_accepting_counts() {
        let store = Store::open_in_memory().unwrap();
        start(&store, &q(LAND), &pr(EventKind::PrOpened, 3, mins(-10)));
        // Another PR's old merge says nothing about this one.
        assert!(run(&store, &Rules::default(), &pr(EventKind::PrMerged, 2, mins(-5))).quest.is_none());
        let v = run(&store, &Rules::default(), &pr(EventKind::PrMerged, 3, mins(-4))).quest.expect("completed");
        assert_eq!(v.status, QuestStatus::Completed);
    }

    #[test]
    fn a_merge_from_before_accepting_that_cant_count_voids_the_quest() {
        let picky = q(&LAND.replace("{ kind = \"pr_merged\"", "{ kind = \"pr_merged\", filter = { files_any = [\"tests/*\"] }"));
        let store = Store::open_in_memory().unwrap();
        store.meta_set(QUEST_CHAIN, "2").unwrap();
        start(&store, &picky, &pr(EventKind::PrOpened, 3, mins(-10)));
        // #3 merged without tests before the quest was accepted; the poll finds out after.
        let v = run(&store, &Rules::default(), &pr(EventKind::PrMerged, 3, mins(-4))).quest.expect("voided");
        assert_eq!(v.status, QuestStatus::Voided);
        assert!(store.active_quest().unwrap().is_none());
        assert_eq!(chain(&store).unwrap().n, 2, "the chain is kept");
        assert!(store.events_of(&[EventKind::QuestCompleted, EventKind::QuestFailed], None).unwrap().is_empty());
        assert!(store.list_quests(9).unwrap().is_empty(), "not on the record");
    }

    #[test]
    fn a_merged_pr_is_not_offered_but_a_waiting_offer_stays_winnable() {
        let store = Store::open_in_memory().unwrap();
        let opened = pr(EventKind::PrOpened, 3, mins(-2));
        run(&store, &Rules::default(), &opened);
        let offer = |store: &Store| offer_for(store, &[q(LAND)], &no_gap(), &opened, t0(), tz(), &mut zero()).unwrap();
        let o = offer(&store).expect("still open");
        run(&store, &Rules::default(), &pr(EventKind::PrMerged, 3, mins(-1)));
        assert!(!is_moot(&store, &o, t0(), tz()).unwrap(), "the merge counts");
        assert_eq!(take_on(&store, &o, t0()).status, QuestStatus::Completed);

        // A merge that can't fill the step does make it moot.
        let picky = q(&LAND.replace("{ kind = \"pr_merged\"", "{ kind = \"pr_merged\", filter = { files_any = [\"tests/*\"] }"));
        let store = Store::open_in_memory().unwrap();
        run(&store, &Rules::default(), &opened);
        let o = offer_for(&store, &[picky], &no_gap(), &opened, t0(), tz(), &mut zero()).unwrap().expect("still open");
        run(&store, &Rules::default(), &pr(EventKind::PrMerged, 2, mins(-1)));
        assert!(!is_moot(&store, &o, t0(), tz()).unwrap(), "another PR merged");
        run(&store, &Rules::default(), &pr(EventKind::PrMerged, 3, mins(-1)));
        assert!(is_moot(&store, &o, t0(), tz()).unwrap());

        // Opened and merged between two polls: both are stored before anything is offered.
        let store = Store::open_in_memory().unwrap();
        run(&store, &Rules::default(), &opened);
        run(&store, &Rules::default(), &pr(EventKind::PrMerged, 3, mins(-1)));
        assert!(offer(&store).is_none());
        assert!(store.meta_get(QUEST_LAST_OFFER).unwrap().is_none(), "no cooldown used up");
    }

    /// A PR from `head` in octo/widget, as the poll reports it.
    fn opened_from(head: &str, ts: DateTime<Utc>, state: &str, merged_at: Option<DateTime<Utc>>) -> Event {
        let data = json!({"url": "https://github.com/octo/widget/pull/17", "head_branch": head, "head_repo": "octo/widget",
            "state": state, "merged_at": merged_at.map(|t| t.to_rfc3339())});
        ev(EventKind::PrOpened, "octo/widget", ts, data)
    }

    /// The PR was opened just before the commit that raised the offer, too recently for the
    /// last poll to know. The poll after accepting finds it.
    #[test]
    fn a_pr_already_open_when_accepting_voids_ship_it() {
        let after_accepting = |e: Event| {
            let store = Store::open_in_memory().unwrap();
            store.meta_set(QUEST_CHAIN, "2").unwrap();
            start(&store, &q(SHIP_IT), &commit_on("feat/x"));
            let status = run(&store, &Rules::default(), &e).quest.map(|v| v.status);
            assert_eq!(chain(&store).unwrap().n, 2, "the chain is kept");
            assert_eq!(store.active_quest().unwrap().is_none(), status.is_some());
            status
        };
        assert_eq!(after_accepting(opened_from("feat/x", mins(-1), "OPEN", None)), Some(QuestStatus::Voided));
        assert_eq!(after_accepting(opened_from("feat/x", mins(-1), "MERGED", Some(mins(1)))), Some(QuestStatus::Voided), "merged after accepting");
        // These leave the branch free for a new PR, or say nothing about it.
        assert_eq!(after_accepting(opened_from("feat/y", mins(-1), "OPEN", None)), None, "another branch");
        assert_eq!(after_accepting(opened_from("feat/x", mins(-2), "MERGED", Some(mins(-1)))), None, "merged before accepting");
        assert_eq!(after_accepting(opened_from("feat/x", mins(-1), "CLOSED", None)), None, "closed");
        assert_eq!(after_accepting(opened_from("feat/x", mins(1), "OPEN", None)), None, "opened after accepting");
    }

    #[test]
    fn a_poll_that_finds_the_branch_has_an_open_pr_makes_ship_it_moot() {
        let store = Store::open_in_memory().unwrap();
        let offer = |store: &Store| offer_for(store, &[q(SHIP_IT)], &Config::default(), &commit_on("feat/x"), t0(), tz(), &mut zero()).unwrap();
        let o = offer(&store).expect("no poll yet");
        let polled = |branch: &str| store.meta_set(github::OPEN_PRS_KEY, &json!([{"repo": "octo/widget", "branch": branch}]).to_string()).unwrap();
        polled("feat/y");
        let moot = || is_moot(&store, &o, mins(3), tz()).unwrap();
        assert!(!branch_has_open_pr(&store, &o).unwrap() && !moot());
        polled("feat/x");
        assert!(branch_has_open_pr(&store, &o).unwrap());
        run(&store, &Rules::default(), &opened_from("feat/x", mins(-1), "OPEN", None));
        assert!(moot(), "opened before the trigger");
        run(&store, &Rules::default(), &push_at(mins(1)));
        run(&store, &Rules::default(), &opened_from("feat/x", mins(2), "OPEN", None));
        assert!(!moot(), "opened since the trigger: it counts");
        polled("feat/y");
        assert!(offer(&store).is_none(), "cooling down");
        retract(&store, &o).unwrap();
        assert!(offer(&store).is_some(), "a retracted offer used up no cooldown");
    }

    #[test]
    fn a_bound_quest_names_its_target() {
        let store = Store::open_in_memory().unwrap();
        let v = start(&store, &q(LAND), &pr(EventKind::PrOpened, 3, mins(-1)));
        let want = Target { scope: "PR".into(), name: "app #3".into(), title: Some("Fix it".into()) };
        assert_eq!(v.target, Some(want.clone()));
        assert_eq!(active_view(&store).unwrap().unwrap().target, Some(want), "stored with the quest");

        let commit = ev(EventKind::Commit, "C:/work/app", t0(), json!({"branch": "feat/x"}));
        let name = |same| bind(same, &commit).target.map(|t| (t.scope, t.name));
        assert_eq!(name(Some(Same::Repo)), Some(("repo".into(), "app".into())));
        assert_eq!(name(Some(Same::Branch)), Some(("branch".into(), "app \u{b7} feat/x".into())));
        assert_eq!(name(None), None);
        // Quests accepted by an older build have no target.
        let old: Binding = serde_json::from_value(json!({"repo": null, "branch": null, "pr_url": "u/1"})).unwrap();
        assert_eq!((old.pr_url.as_deref(), old.target), (Some("u/1"), None));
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
        let offer = offer_for(&store, &[q(HOT_STREAK)], &Config::default(), &trigger, t0(), tz(), &mut zero()).unwrap().unwrap();
        let mut unlocked = vec![];
        for i in 0..3 {
            take_on(&store, &offer, mins(i * 120));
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
}
