//! Localhost "character sheet": a JSON API plus the embedded vanilla page in `ui/site/`.
use axum::extract::{Path, Query, Request, State};
use axum::http::HeaderValue;
use axum::middleware::{self, Next};
use axum::http::{header, HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::body::Bytes;
use axum::routing::{get, post};
use axum::{Json, Router};
use rpg_core::config::Config;
use rpg_core::event::EventKind;
use chrono::Utc;
use rpg_core::counters;
use rpg_core::engine::DropFrom;
use rpg_core::loot::{self, actions::Target};
use rpg_core::rules::{Counter, Rule, Rules, Tier};
use rpg_core::store::{EventRow, Store, UnlockRow};
use rpg_core::xp;
use serde::de::DeserializeOwned;
use serde::Deserialize;
use serde_json::{json, Value};
use std::net::{Ipv4Addr, SocketAddr};
use crate::loot_cmd::{LootCmd, LootReply};
use crate::runtime::Runtime;
use crate::tray::Toggles;
use std::sync::atomic::Ordering;
use std::sync::{Arc, RwLock};

#[derive(Clone)]
pub struct SiteState {
    pub store: Arc<Store>,
    pub rules: Arc<RwLock<Rules>>,
    pub cfg: Arc<RwLock<Config>>,
    /// The tray's toggles, shared with the overlay; the sheet reads `quests`.
    pub toggles: Arc<Toggles>,
    /// The port the site listens on; the only port accepted in `Host`.
    pub port: u16,
    /// The runtime every loot route goes through; `None` makes those routes answer 503.
    pub runtime: Option<Runtime>,
    /// Per-launch secret the page sends as `X-Rpg-Token` on writes.
    pub token: Arc<str>,
}

#[derive(rust_embed::RustEmbed)]
#[folder = "../../ui/site/"]
struct Assets;

/// The site only ever listens on loopback.
pub const BIND_ADDR: Ipv4Addr = Ipv4Addr::LOCALHOST;
const DEFAULT_LIMIT: u32 = 50;
const MAX_LIMIT: u32 = 500;
const RECENT: u32 = 10;
const MASK: &str = "???";

type ApiError = (StatusCode, String);

fn internal(e: impl std::fmt::Display) -> ApiError {
    (StatusCode::INTERNAL_SERVER_ERROR, e.to_string())
}

pub fn router(state: SiteState) -> Router {
    guarded(
        Router::new()
            .route("/api/character", get(character))
            .route("/api/skills/{id}", get(skill_detail))
            .route("/api/achievements", get(achievements))
            .route("/api/events", get(events))
            .route("/api/quests", get(quests))
            .route("/api/inventory", get(inventory))
            .route("/api/loot/open", post(loot_open))
            .route("/api/loot/open-all", post(loot_open_all))
            .route("/api/loot/use", post(loot_use))
            .route("/api/loot/equip", post(loot_equip))
            .route("/api/loot/unequip", post(loot_unequip))
            .route("/api/loot/combine", post(loot_combine))
            .route("/api/loot/title", post(loot_title))
            .fallback(static_asset),
        state,
    )
}

fn guarded(routes: Router<SiteState>, state: SiteState) -> Router {
    routes.layer(middleware::from_fn_with_state(state.clone(), guard)).with_state(state)
}

/// 32 hex characters, minted once per launch.
pub fn mint_token() -> String {
    (0..2).map(|_| format!("{:016x}", fastrand::u64(..))).collect()
}

fn token_matches(given: &[u8], want: &[u8]) -> bool {
    given.len() == want.len() && given.iter().zip(want).fold(0u8, |acc, (a, b)| acc | (a ^ b)) == 0
}

/// Rejects requests whose `Host` is not our own loopback address (DNS-rebinding defense),
/// requires a matching `Origin` and `X-Rpg-Token` on every method but GET/HEAD, refuses `OPTIONS` (no CORS),
/// and marks every response `nosniff`.
async fn guard(State(st): State<SiteState>, req: Request, next: Next) -> Response {
    let host = req.headers().get(header::HOST).and_then(|h| h.to_str().ok()).unwrap_or("");
    let ok = host == format!("127.0.0.1:{}", st.port) || host == format!("localhost:{}", st.port);
    let ok = ok
        && match *req.method() {
            Method::OPTIONS => false,
            Method::GET | Method::HEAD => true,
            _ => write_allowed(&st, req.headers()),
        };
    let mut res = if ok { next.run(req).await } else { StatusCode::FORBIDDEN.into_response() };
    res.headers_mut().insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    res.headers_mut().insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    res
}

/// A write needs our own page's `Origin` and the launch token.
fn write_allowed(st: &SiteState, h: &HeaderMap) -> bool {
    let origin = h.get(header::ORIGIN).and_then(|v| v.to_str().ok()).unwrap_or("");
    let origin_ok = origin == format!("http://127.0.0.1:{}", st.port) || origin == format!("http://localhost:{}", st.port);
    let token_ok = h.get("x-rpg-token").is_some_and(|v| token_matches(v.as_bytes(), st.token.as_bytes()));
    origin_ok && token_ok
}

pub async fn bind(port: u16) -> std::io::Result<tokio::net::TcpListener> {
    tokio::net::TcpListener::bind(SocketAddr::from((BIND_ADDR, port))).await
}

pub async fn serve(mut state: SiteState, port: u16) -> std::io::Result<()> {
    state.port = port;
    axum::serve(bind(port).await?, router(state)).await
}

/// `xp` is the event's total; `base_xp`, `quest_xp` and each of `achievements` add up to it.
/// A quest event's ledger row with no achievement tier is the quest's reward (`quest_xp`),
/// never an achievement; quest and loot events also get a readable `label`.
fn event_json(r: &EventRow, rules: &Rules, store: &Store) -> Result<Value, ApiError> {
    let e = &r.event;
    let base = rpg_core::engine::base_label(e.kind);
    let is_quest = e.kind.is_quest();
    let (base_gains, rest): (Vec<_>, Vec<_>) = r.gains.iter().partition(|g| Some(g.reason.as_str()) == base);
    let (quest_gains, ach_gains): (Vec<_>, Vec<_>) = rest.into_iter().partition(|g| is_quest && g.tier.is_none());
    let achievements: Vec<Value> = ach_gains
        .iter()
        .map(|g| {
            let mut a = json!({ "name": g.reason, "xp": g.amount });
            if let Some(t) = &g.tier {
                a["tier"] = json!(t);
            }
            a
        })
        .collect();
    let mut v = json!({
        "id": e.id, "kind": e.kind.as_str(), "ts": e.ts, "repo": e.repo,
        "backfill": e.backfill, "xp": r.xp,
        "base_xp": base_gains.iter().map(|g| g.amount).sum::<u64>(),
        "achievements": achievements,
    });
    if is_quest {
        v["quest_xp"] = json!(quest_gains.iter().map(|g| g.amount).sum::<u64>());
        let qid = e.data["quest_id"].as_str().unwrap_or_default();
        let name = quest_gains
            .iter()
            .find_map(|g| g.reason.strip_prefix("Quest: ").map(str::to_string))
            .or_else(|| rules.quests.iter().find(|q| q.id == qid).map(|q| q.name.clone()))
            .unwrap_or_else(|| qid.to_string());
        let verb = if e.kind == EventKind::QuestCompleted { "complete" } else { "failed" };
        v["label"] = json!(format!("Quest {verb}: {name}"));
    }
    if let Some(label) = loot_label(e, rules, store).map_err(internal)? {
        v["label"] = json!(label);
    }
    Ok(v)
}

/// A loot event's label. Item names are their faces now (a disguised curse shows its disguise
/// until it is known), or "Unknown relic" for an item whose definition is gone.
fn loot_label(e: &rpg_core::event::Event, rules: &Rules, store: &Store) -> anyhow::Result<Option<String>> {
    let name = |v: &Value| -> anyhow::Result<String> {
        Ok(loot::view::face_of(store, &rules.items, v.as_str().unwrap_or_default(), loot::Category::Consumable)?.name)
    };
    let d = &e.data;
    let tier = d["box_tier"].as_str().unwrap_or_default();
    Ok(Some(match e.kind {
        EventKind::LootDropped => format!("{} box dropped", capitalized(tier)),
        EventKind::BoxOpened => {
            let items = d["items"].as_array().map(Vec::as_slice).unwrap_or_default();
            let names = items.iter().map(name).collect::<anyhow::Result<Vec<_>>>()?;
            format!("Opened a {tier} box: {}", names.join(", "))
        }
        EventKind::ItemUsed => format!("Used {}", name(&d["item_id"])?),
        EventKind::ItemIdentified => match d["achievement_id"].as_str() {
            Some(id) => {
                let rule = rules.list.iter().find(|r| r.id == id).map_or(id, |r| r.name.as_str());
                format!("Identified an achievement: {rule}")
            }
            None => format!("Identified {}", name(&d["item_id"])?),
        },
        EventKind::CurseRevealed => format!("Curse revealed: {}", name(&d["item_id"])?),
        EventKind::CharmCombined => format!("Combined 3 {} into {}", name(&d["from"])?, name(&d["to"])?),
        _ => return Ok(None),
    }))
}

fn capitalized(s: &str) -> String {
    let mut c = s.chars();
    c.next().map_or_else(String::new, |f| f.to_uppercase().chain(c).collect())
}

async fn character(State(st): State<SiteState>) -> Result<Json<Value>, ApiError> {
    let cfg = st.cfg.read().unwrap_or_else(|p| p.into_inner()).clone();
    let total = st.store.total_xp().map_err(internal)?;
    let (level, into_level, level_span) = xp::progress(total, &cfg.levels);
    let count = |k| st.store.count_live_events(k).map_err(internal);
    let rules = st.rules.read().unwrap_or_else(|p| p.into_inner()).clone();
    let recent = st.store.list_xp_events(RECENT).map_err(internal)?.iter().map(|r| event_json(r, &rules, &st.store)).collect::<Result<Vec<_>, _>>()?;
    let skills = skills_json(&st, &cfg)?;
    let title = loot::actions::worn_title(&st.store, &rules).map_err(internal)?;
    Ok(Json(json!({
        "name": cfg.profile.display_name(),
        "title": title,
        "level": level, "total_xp": total, "into_level": into_level, "level_span": level_span,
        "totals": {
            "commits": count(EventKind::Commit)?,
            "prs_opened": count(EventKind::PrOpened)?,
            "prs_merged": count(EventKind::PrMerged)?,
            "reviews": count(EventKind::ReviewSubmitted)?,
            "sessions": count(EventKind::ClaudeSessionEnd)?,
        },
        "recent": recent,
        "skills": skills,
    })))
}

/// Skills with any XP, biggest first. A skill's current name wins over the stored one;
/// skills whose file was removed keep showing under their last name.
fn skills_json(st: &SiteState, cfg: &Config) -> Result<Vec<Value>, ApiError> {
    let rules = st.rules.read().unwrap_or_else(|p| p.into_inner());
    let curve = cfg.skill_levels.curve();
    let rows = st.store.skill_totals().map_err(internal)?;
    Ok(rows
        .into_iter()
        .map(|t| {
            let name = rules.skills.iter().find(|s| s.id == t.skill_id).map_or(t.name, |s| s.name.clone());
            let (level, into_level, level_span) = xp::progress(t.xp, &curve);
            json!({
                "id": t.skill_id, "name": name, "xp": t.xp, "level": level,
                "into_level": into_level, "level_span": level_span, "last_at": t.last_at,
            })
        })
        .collect())
}

/// An unlock key belongs to a rule: the rule's own id, or one of its step ids (`id.…`).
fn owns(rule: &Rule, unlock_key: &str) -> bool {
    unlock_key == rule.id || unlock_key.strip_prefix(rule.id.as_str()).is_some_and(|rest| rest.starts_with('.'))
}

/// One achievements entry. `key` maps a step's tier to its unlock key; `name` and `hint` are
/// shown once any step is unlocked, or once the rule is `identified`. Ladders list their steps;
/// locked steps past the next one hide `at`.
fn achievement_json(
    r: &Rule,
    id: &str,
    key: impl Fn(Tier) -> String,
    name: &str,
    progress: Option<u64>,
    unlocks: &[UnlockRow],
    identified: bool,
) -> Value {
    let mut steps = Vec::new();
    let (mut count, mut tier, mut next_shown) = (0, r.steps[0].tier, false);
    for step in &r.steps {
        let k = key(step.tier);
        let rows: Vec<&UnlockRow> = unlocks.iter().filter(|u| u.rule_id == k).collect(); // newest first
        let unlocked = !rows.is_empty();
        count += rows.len();
        let at = if unlocked || !next_shown { json!(step.at) } else { json!(MASK) };
        if unlocked {
            tier = step.tier;
        } else {
            next_shown = true;
        }
        steps.push(json!({ "tier": step.tier.as_str(), "at": at, "unlocked": unlocked, "last_at": rows.first().map(|u| u.ts) }));
    }
    let keys: Vec<String> = r.steps.iter().map(|s| key(s.tier)).collect();
    let latest = unlocks.iter().find(|u| keys.contains(&u.rule_id));
    let unlocked = count > 0;
    let shown = unlocked || identified;
    let mut v = json!({
        "id": id,
        "name": if shown { name } else { MASK },
        "tier": tier.as_str(),
        "unlocked": unlocked,
        "count": count,
        "last_at": latest.map(|u| u.ts),
        "flavor_text_latest": latest.map(|u| u.flavor_text.clone().unwrap_or_else(|| r.fallback.clone())),
        "hint": if shown { r.hint.clone() } else { Some(r.hint.clone().unwrap_or_else(|| MASK.into())) },
        "ladder": r.ladder,
        "progress": progress,
        "enabled": r.enabled,
        "identified": identified,
    });
    if r.ladder {
        v["steps"] = Value::Array(steps);
    }
    v
}

/// A `skill_level` rule's entry for one skill (`s` is a `skills_json` row).
fn skill_ladder_json(r: &Rule, s: &Value, unlocks: &[UnlockRow], identified: bool) -> Value {
    let (sid, sname) = (s["id"].as_str().unwrap_or_default(), s["name"].as_str().unwrap_or_default());
    let key = |t: Tier| format!("{}.{}.{}", r.id, sid, t.as_str());
    let name = format!("{}: {}", r.name, sname);
    achievement_json(r, &format!("{}.{sid}", r.id), key, &name, s["level"].as_u64(), unlocks, identified)
}

/// Weeks of history in a skill's activity chart.
const SKILL_WEEKS: usize = 12;
/// Repos listed under a skill.
const SKILL_REPOS: u32 = 3;

/// One skill in detail: how it is earned (`earned` is null once its file is gone), XP per
/// 7-day week for the last `SKILL_WEEKS` weeks (oldest first, the last is the current
/// week), its top repos, and its entry in each `skill_level` achievement ladder.
async fn skill_detail(State(st): State<SiteState>, Path(id): Path<String>) -> Result<Json<Value>, ApiError> {
    let rules = st.rules.read().unwrap_or_else(|p| p.into_inner()).clone();
    let cfg = st.cfg.read().unwrap_or_else(|p| p.into_inner()).clone();
    let def = rules.skills.iter().find(|s| s.id == id);
    let mut v = match skills_json(&st, &cfg)?.into_iter().find(|s| s["id"] == id.as_str()) {
        Some(v) => v,
        None => {
            let Some(d) = def else { return Err((StatusCode::NOT_FOUND, format!("unknown skill: {id}"))) };
            let (level, into_level, level_span) = xp::progress(0, &cfg.skill_levels.curve());
            json!({ "id": d.id, "name": d.name, "xp": 0, "level": level, "into_level": into_level, "level_span": level_span, "last_at": null })
        }
    };
    v["earned"] = def.map_or(Value::Null, |d| {
        json!({
            "xp": d.xp, "events": d.events.iter().map(|k| k.as_str()).collect::<Vec<_>>(),
            "globs": d.glob_patterns, "repos": d.repo_patterns,
        })
    });
    let now = Utc::now();
    let week = chrono::Duration::days(7);
    let mut weekly = [0u64; SKILL_WEEKS];
    for (ts, amount) in st.store.skill_xp_since(&id, now - week * SKILL_WEEKS as i32).map_err(internal)? {
        let ago = ((now - ts).num_seconds().max(0) / week.num_seconds()) as usize;
        if ago < SKILL_WEEKS {
            weekly[SKILL_WEEKS - 1 - ago] += amount;
        }
    }
    v["weekly"] = json!(weekly);
    let repos = st.store.skill_top_repos(&id, SKILL_REPOS).map_err(internal)?;
    v["repos"] = Value::Array(repos.into_iter().map(|(repo, xp)| json!({ "repo": repo, "xp": xp })).collect());
    v["lines"] = match def {
        Some(d) => {
            let data = st.store.skill_commit_data(&id).map_err(internal)?;
            d.lines(&data).map_or(Value::Null, |(added, removed)| json!({ "added": added, "removed": removed }))
        }
        None => Value::Null,
    };
    let unlocks = st.store.list_unlocks().map_err(internal)?;
    let mut ladders = Vec::new();
    for r in rules.list.iter().filter(|r| matches!(r.counter, Counter::SkillLevel)) {
        // As in `/api/achievements`: a hidden rule stays out until unlocked or identified.
        let locked_hidden = r.hidden && !unlocks.iter().any(|u| owns(r, &u.rule_id));
        let identified = locked_hidden && st.store.is_known("rule", &r.id).map_err(internal)?;
        if !locked_hidden || identified {
            ladders.push(skill_ladder_json(r, &v, &unlocks, identified));
        }
    }
    v["ladders"] = Value::Array(ladders);
    Ok(Json(v))
}

async fn achievements(State(st): State<SiteState>) -> Result<Json<Value>, ApiError> {
    let rules = st.rules.read().unwrap_or_else(|p| p.into_inner()).clone();
    let cfg = st.cfg.read().unwrap_or_else(|p| p.into_inner()).clone();
    let tz = crate::runtime::local_offset(Utc::now());
    let unlocks = st.store.list_unlocks().map_err(internal)?; // newest first
    let skills = skills_json(&st, &cfg)?;
    let mut out = Vec::new();
    let mut hidden_remaining = 0;
    for r in &rules.list {
        // A hidden rule stays out until unlocked, unless an Identify revealed it (still locked).
        let locked_hidden = r.hidden && !unlocks.iter().any(|u| owns(r, &u.rule_id));
        let identified = locked_hidden && st.store.is_known("rule", &r.id).map_err(internal)?;
        if locked_hidden && !identified {
            hidden_remaining += 1;
            continue;
        }
        if matches!(r.counter, Counter::SkillLevel) && !skills.is_empty() {
            // One entry per skill with XP; its progress is the skill's level.
            for s in &skills {
                out.push(skill_ladder_json(r, s, &unlocks, identified));
            }
        } else {
            let progress = counters::progress(r, &st.store, tz).map_err(internal)?;
            out.push(achievement_json(r, &r.id, |t| r.step_id(t), &r.name, progress, &unlocks, identified));
        }
    }
    // Unlocks whose rule was since removed or renamed stay visible, using the stored row.
    let mut seen = std::collections::HashSet::new();
    for u in &unlocks {
        if rules.list.iter().any(|r| owns(r, &u.rule_id)) || !seen.insert(u.rule_id.as_str()) {
            continue;
        }
        let count = unlocks.iter().filter(|x| x.rule_id == u.rule_id).count();
        out.push(json!({
            "id": u.rule_id, "name": u.name, "tier": u.tier, "unlocked": true, "count": count,
            "last_at": u.ts, "flavor_text_latest": u.flavor_text, "hint": Value::Null,
            "ladder": false, "progress": Value::Null, "enabled": true,
        }));
    }
    Ok(Json(json!({ "achievements": out, "hidden_remaining": hidden_remaining })))
}

#[derive(Deserialize)]
struct EventsQuery {
    kind: Option<String>,
    limit: Option<u32>,
}

async fn events(State(st): State<SiteState>, Query(q): Query<EventsQuery>) -> Result<Json<Value>, ApiError> {
    let kind = match q.kind.as_deref().filter(|k| !k.is_empty() && *k != "all") {
        None => None,
        Some(k) => Some(
            serde_json::from_value::<EventKind>(Value::String(k.to_string()))
                .map_err(|_| (StatusCode::BAD_REQUEST, format!("unknown kind: {k}")))?,
        ),
    };
    let limit = q.limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT);
    let rows = st.store.list_events(kind, limit).map_err(internal)?;
    let rules = st.rules.read().unwrap_or_else(|p| p.into_inner()).clone();
    Ok(Json(Value::Array(rows.iter().map(|r| event_json(r, &rules, &st.store)).collect::<Result<_, _>>()?)))
}

/// Quest log lines kept on the sheet.
const QUEST_LOG: u32 = 50;

/// Chain, counts, the newest resolved quests and the board of every loaded quest.
/// `enabled` is the config setting and the tray's per-session toggle together.
async fn quests(State(st): State<SiteState>) -> Result<Json<Value>, ApiError> {
    let rules = st.rules.read().unwrap_or_else(|p| p.into_inner()).clone();
    let cfg = st.cfg.read().unwrap_or_else(|p| p.into_inner()).clone();
    let ch = rpg_core::quests::state::chain(&st.store).map_err(internal)?;
    let counts = st.store.quest_counts().map_err(internal)?;
    let (completed, failed) = counts.iter().fold((0, 0), |(c, f), (_, a, b)| (c + a, f + b));
    let mult = (rpg_core::quests::state::multiplier(ch.n, &cfg.quests) * 1000.0).round() / 1000.0;
    let log: Vec<Value> = st
        .store
        .list_quests(QUEST_LOG)
        .map_err(internal)?
        .iter()
        .map(|q| {
            let done = q.status == "completed";
            let data = q.result_event_id.as_deref().and_then(|id| st.store.event_data(id).ok().flatten());
            let reward = done.then(|| {
                data.as_ref().and_then(|d| d["xp"].as_u64()).unwrap_or_else(|| rpg_core::quests::state::reward(q.xp, q.multiplier))
            });
            let lost = (!done).then(|| data.as_ref().and_then(|d| d["chain_lost"].as_u64()).unwrap_or(q.chain_at_start as u64));
            json!({
                "quest_id": q.quest_id, "name": q.name, "tier": q.tier, "status": q.status,
                "reward": reward, "chain_lost": lost, "ts": q.resolved_at,
            })
        })
        .collect();
    let board: Vec<Value> = rules
        .quests
        .iter()
        .map(|q| {
            let completions = counts.iter().find(|(id, _, _)| *id == q.id).map_or(0, |(_, c, _)| *c);
            // Hidden while loot is off; the Inventory tab still works.
            let drop_chance = if cfg.loot.enabled {
                Some(loot::drops::chance_with(&st.store, &rules.items, &cfg, DropFrom::Quest, q.tier).map_err(internal)?)
            } else {
                None
            };
            Ok(json!({
                "id": q.id, "name": q.name, "tier": q.tier.as_str(), "hint": q.hint, "chance": q.chance,
                "minutes": q.minutes, "completions": completions, "enabled": q.enabled, "drop_chance": drop_chance,
            }))
        })
        .collect::<Result<_, ApiError>>()?;
    Ok(Json(json!({
        "enabled": cfg.quests.enabled && st.toggles.quests.load(Ordering::Relaxed), "chain": ch.n, "multiplier": mult, "best_chain": ch.best,
        "completed": completed, "failed": failed, "log": log, "board": board,
    })))
}

/// The reply when the site was started without a runtime.
const LOOT_UNAVAILABLE: &str = "Loot isn't available right now.";

/// Run `cmd` on the runtime: `Ok` is 200 with its JSON, `Refused` 409 and `Failed` 503, each
/// with an `error` shown as is.
async fn loot_reply(st: &SiteState, cmd: LootCmd) -> Response {
    let Some(rt) = &st.runtime else { return loot_error(StatusCode::SERVICE_UNAVAILABLE, LOOT_UNAVAILABLE) };
    match rt.loot(cmd).await {
        LootReply::Ok(v) => Json(v).into_response(),
        LootReply::Refused(reason) => loot_error(StatusCode::CONFLICT, &reason),
        LootReply::Failed(msg) => loot_error(StatusCode::SERVICE_UNAVAILABLE, &msg),
    }
}

fn loot_error(status: StatusCode, msg: &str) -> Response {
    (status, Json(json!({ "error": msg }))).into_response()
}

/// A loot route's body: a JSON object of the route's shape (whatever the `Content-Type`).
/// serde would otherwise take a struct from an array too.
fn loot_body<T: DeserializeOwned>(body: &Bytes) -> Result<T, String> {
    let v: Value = serde_json::from_slice(body).map_err(|e| e.to_string())?;
    if !v.is_object() {
        return Err("expected a JSON object".into());
    }
    serde_json::from_value(v).map_err(|e| e.to_string())
}

/// Parse the body, then send the command built from it. A bad body is a 400.
async fn loot_with<T: DeserializeOwned>(st: SiteState, body: Bytes, cmd: impl FnOnce(T) -> LootCmd) -> Response {
    match loot_body(&body) {
        Ok(b) => loot_reply(&st, cmd(b)).await,
        Err(e) => loot_error(StatusCode::BAD_REQUEST, &format!("bad request body: {e}")),
    }
}

#[derive(Deserialize)]
struct BoxBody {
    #[serde(rename = "box")]
    id: i64,
}

#[derive(Deserialize)]
struct RowBody {
    row: i64,
}

#[derive(Deserialize)]
struct NoBody {}

#[derive(Deserialize)]
struct TitleBody {
    row: Option<i64>,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
enum TargetBody {
    Achievement,
    Item { row: i64 },
    Box { id: i64 },
}

#[derive(Deserialize)]
struct UseBody {
    row: i64,
    #[serde(default)]
    target: Option<TargetBody>,
}

async fn inventory(State(st): State<SiteState>) -> Response {
    loot_reply(&st, LootCmd::Inventory).await
}

async fn loot_open(State(st): State<SiteState>, body: Bytes) -> Response {
    loot_with(st, body, |b: BoxBody| LootCmd::OpenBox(b.id)).await
}

async fn loot_open_all(State(st): State<SiteState>, body: Bytes) -> Response {
    loot_with(st, body, |_: NoBody| LootCmd::OpenAll).await
}

async fn loot_use(State(st): State<SiteState>, body: Bytes) -> Response {
    loot_with(st, body, |b: UseBody| {
        let target = match b.target {
            None => Target::None,
            Some(TargetBody::Achievement) => Target::Achievement,
            Some(TargetBody::Item { row }) => Target::Item(row),
            Some(TargetBody::Box { id }) => Target::Box(id),
        };
        LootCmd::Use { row: b.row, target }
    })
    .await
}

async fn loot_equip(State(st): State<SiteState>, body: Bytes) -> Response {
    loot_with(st, body, |b: RowBody| LootCmd::Equip(b.row)).await
}

async fn loot_unequip(State(st): State<SiteState>, body: Bytes) -> Response {
    loot_with(st, body, |b: RowBody| LootCmd::Unequip(b.row)).await
}

async fn loot_combine(State(st): State<SiteState>, body: Bytes) -> Response {
    loot_with(st, body, |b: RowBody| LootCmd::Combine(b.row)).await
}

async fn loot_title(State(st): State<SiteState>, body: Bytes) -> Response {
    loot_with(st, body, |b: TitleBody| LootCmd::WearTitle(b.row)).await
}

async fn static_asset(State(st): State<SiteState>, uri: Uri) -> Response {
    let path = uri.path().trim_start_matches('/');
    let path = if path.is_empty() { "index.html" } else { path };
    let Some(f) = Assets::get(path) else { return StatusCode::NOT_FOUND.into_response() };
    let mime = f.metadata.mimetype().to_string();
    let is_index = path == "index.html";
    let body = if is_index { String::from_utf8_lossy(&f.data).replace("__RPG_TOKEN__", &st.token).into_bytes() } else { f.data.into_owned() };
    let mut res = ([(header::CONTENT_TYPE, mime.as_str())], body).into_response();
    if is_index {
        res.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    }
    if mime.starts_with("text/html") {
        res.headers_mut().insert(header::CONTENT_SECURITY_POLICY, HeaderValue::from_static("default-src 'self'; frame-ancestors 'none'"));
    }
    res
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::Request;
    use chrono::Utc;
    use http_body_util::BodyExt;
    use rpg_core::engine;
    use rpg_core::event::{Event, Source};
    use rpg_core::rules::parse_rule;
    use tower::ServiceExt;

    const TEST_HOST: &str = "127.0.0.1:47474";
    const TEST_TOKEN: &str = "0123456789abcdef0123456789abcdef";

    fn state_with(rules: Rules) -> SiteState {
        SiteState {
            store: Arc::new(Store::open_in_memory().unwrap()),
            rules: Arc::new(RwLock::new(rules)),
            cfg: Arc::new(RwLock::new(Config::default())),
            toggles: Arc::new(Toggles::from_config(&Config::default())),
            port: 47474,
            runtime: None,
            token: Arc::from(TEST_TOKEN),
        }
    }

    async fn get_json(state: &SiteState, uri: &str) -> Value {
        let res = router(state.clone()).oneshot(Request::get(uri).header(header::HOST, TEST_HOST).body(Body::empty()).unwrap()).await.unwrap();
        assert_eq!(res.status(), StatusCode::OK, "{uri}");
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        serde_json::from_slice(&bytes).unwrap()
    }

    fn ev(id: &str, kind: EventKind) -> Event {
        Event {
            id: id.into(),
            kind,
            ts: Utc::now(),
            source: Source::Github,
            repo: Some("r".into()),
            backfill: false,
            data: json!({}),
        }
    }

    fn process(st: &SiteState, e: &Event) {
        let cfg = st.cfg.read().unwrap().clone();
        let rules = st.rules.read().unwrap().clone();
        engine::process(&st.store, &rules, &cfg, e, &[], chrono::FixedOffset::east_opt(0).unwrap()).unwrap();
    }

    const RULE: &str = r#"
id = "first-merge"
name = "Merge Maestro"
tier = "bronze"
fallback = "You merged."
hint = "Merge something."
trigger = ["pr_merged"]
counter = { type = "first", scope = "ever" }
"#;

    #[tokio::test]
    async fn character_lists_skills_biggest_first() {
        let rules = Rules {
            skills: vec![
            rpg_core::skills::parse_skill("id = \"rust\"
name = \"Rust\"
globs = [\"*.rs\"]
xp = 150
").unwrap(),
            rpg_core::skills::parse_skill("id = \"docs\"
name = \"Scribe\"
globs = [\"*.md\"]
").unwrap(),
            ],
            ..Default::default()
        };
        let st = state_with(rules);
        let mut c = ev("c1", EventKind::Commit);
        c.data = json!({ "files": [{ "path": "src/main.rs" }, { "path": "README.md" }] });
        process(&st, &c);
        st.store.add_skill_xp("old", "gone", "Old Skill", 5, Utc::now()).unwrap();
        let v = get_json(&st, "/api/character").await;
        let s = v["skills"].as_array().unwrap();
        let names: Vec<&str> = s.iter().map(|x| x["name"].as_str().unwrap()).collect();
        assert_eq!(names, vec!["Rust", "Scribe", "Old Skill"]);
        assert_eq!((s[0]["xp"].as_u64(), s[0]["level"].as_u64()), (Some(150), Some(2)));
        assert_eq!((s[0]["into_level"].as_u64(), s[0]["level_span"].as_u64()), (Some(50), Some(183)));
        assert_eq!(v["total_xp"], 10, "skills do not add to character exp");
    }

    #[tokio::test]
    async fn character_endpoint_shape() {
        let st = state_with(Rules::default());
        process(&st, &ev("m1", EventKind::PrMerged));
        let v = get_json(&st, "/api/character").await;
        assert_eq!(v["name"], Value::Null, "no name set");
        assert_eq!(v["level"], 1, "100 exp is still level 1 (level 2 at 1000)");
        assert_eq!(v["total_xp"], 100);
        assert_eq!(v["into_level"], 100);
        assert_eq!(v["level_span"], 1000);
        assert_eq!(v["totals"]["prs_merged"], 1);
        assert_eq!(v["totals"]["commits"], 0);
        assert_eq!(v["recent"].as_array().unwrap().len(), 1);
        assert_eq!(v["recent"][0]["xp"], 100);
        assert_eq!(v["recent"][0]["kind"], "pr_merged");
        assert_eq!(v["recent"][0]["base_xp"], 100);
        assert_eq!(v["recent"][0]["achievements"], json!([]));
    }

    #[tokio::test]
    async fn character_shows_profile_name() {
        let st = state_with(Rules::default());
        st.cfg.write().unwrap().profile.name = "Ada".into();
        assert_eq!(get_json(&st, "/api/character").await["name"], "Ada");
    }

    #[tokio::test]
    async fn event_xp_split_into_base_and_achievements() {
        let st = state_with(Rules { list: vec![parse_rule(RULE).unwrap()], ..Default::default() });
        process(&st, &ev("m1", EventKind::PrMerged));
        let v = get_json(&st, "/api/events").await;
        assert_eq!(v[0]["xp"], 350, "100 base + 250 bronze");
        assert_eq!(v[0]["base_xp"], 100);
        assert_eq!(v[0]["achievements"], json!([{ "name": "Merge Maestro", "xp": 250, "tier": "bronze" }]));
    }

    #[tokio::test]
    async fn backfill_events_do_not_inflate_totals() {
        let st = state_with(Rules::default());
        let mut old = ev("old", EventKind::PrMerged);
        old.backfill = true;
        st.store.insert_event(&old).unwrap();
        let v = get_json(&st, "/api/character").await;
        assert_eq!(v["totals"]["prs_merged"], 0);
        assert_eq!(v["level"], 1);
    }

    #[tokio::test]
    async fn locked_achievements_masked() {
        let st = state_with(Rules { list: vec![parse_rule(RULE).unwrap()], ..Default::default() });
        let v = get_json(&st, "/api/achievements").await;
        assert_eq!(v["hidden_remaining"], 0);
        let a = &v["achievements"].as_array().unwrap()[0];
        assert_eq!(a["id"], "first-merge");
        assert_eq!(a["name"], "???");
        assert_eq!(a["unlocked"], false);
        assert_eq!(a["count"], 0);
        assert_eq!(a["hint"], "Merge something.");
        assert!(a["flavor_text_latest"].is_null());
        assert_eq!((a["ladder"].clone(), a["enabled"].clone()), (json!(false), json!(true)));
        assert!(a["progress"].is_null(), "moment counters have no progress");
        assert!(a.get("steps").is_none(), "steps are for ladders only");
    }

    #[tokio::test]
    async fn unlocked_achievement_shows_name_and_flavor_or_fallback() {
        let st = state_with(Rules { list: vec![parse_rule(RULE).unwrap()], ..Default::default() });
        process(&st, &ev("m1", EventKind::PrMerged));
        let v = get_json(&st, "/api/achievements").await;
        let a = &v["achievements"][0];
        assert_eq!(a["name"], "Merge Maestro");
        assert_eq!(a["unlocked"], true);
        assert_eq!(a["count"], 1);
        assert!(a["last_at"].is_string());
        assert_eq!(a["flavor_text_latest"], "You merged.", "falls back to the rule's fallback");
        let id = st.store.list_unlocks().unwrap()[0].id;
        st.store.set_unlock_flavor(id, "LLM words").unwrap();
        assert_eq!(get_json(&st, "/api/achievements").await["achievements"][0]["flavor_text_latest"], "LLM words");
    }

    #[tokio::test]
    async fn unlock_for_removed_rule_still_listed() {
        let st = state_with(Rules::default());
        st.store
            .insert_unlock(&rpg_core::store::NewUnlock {
                rule_id: "gone".into(),
                name: "Old Glory".into(),
                tier: "gold".into(),
                xp: 1000,
                context: json!({}),
                ts: Utc::now(),
            })
            .unwrap();
        let v = get_json(&st, "/api/achievements").await;
        let v = &v["achievements"];
        assert_eq!(v.as_array().unwrap().len(), 1);
        assert_eq!(v[0]["name"], "Old Glory");
        assert_eq!(v[0]["tier"], "gold");
        assert_eq!(v[0]["unlocked"], true);
    }

    const LADDER: &str = r#"
id = "committed"
name = "Committed"
trigger = ["commit"]
counter = { type = "lifetime" }
tiers = [
  { tier = "bronze", at = 1 },
  { tier = "silver", at = 3 },
  { tier = "gold", at = 10 },
  { tier = "platinum", at = 100 },
]
fallback = "You commit."
"#;

    fn unlock(st: &SiteState, rule_id: &str, tier: &str) {
        st.store
            .insert_unlock(&rpg_core::store::NewUnlock {
                rule_id: rule_id.into(),
                name: rule_id.into(),
                tier: tier.into(),
                xp: 0,
                context: json!({}),
                ts: Utc::now(),
            })
            .unwrap();
    }

    fn ids(v: &Value) -> Vec<String> {
        v["achievements"].as_array().unwrap().iter().map(|a| a["id"].as_str().unwrap().to_string()).collect()
    }

    #[tokio::test]
    async fn ladder_entry_has_steps_and_progress() {
        let st = state_with(Rules { list: vec![parse_rule(LADDER).unwrap()], ..Default::default() });
        let v = get_json(&st, "/api/achievements").await;
        let a = &v["achievements"][0];
        assert_eq!((a["name"].clone(), a["unlocked"].clone(), a["progress"].clone()), (json!("???"), json!(false), json!(0)));
        assert_eq!(a["tier"], "bronze", "nothing unlocked: the first step");
        assert_eq!(a["steps"][0]["at"], 1);
        assert_eq!(a["steps"][1]["at"], "???");
        process(&st, &ev("c1", EventKind::Commit));
        process(&st, &ev("c2", EventKind::Commit));
        let v = get_json(&st, "/api/achievements").await;
        let a = &v["achievements"][0];
        assert_eq!(a["id"], "committed");
        assert_eq!(a["name"], "Committed");
        assert_eq!(a["ladder"], true);
        assert_eq!(a["enabled"], true);
        assert_eq!(a["unlocked"], true);
        assert_eq!(a["tier"], "bronze", "the highest unlocked step");
        assert_eq!(a["count"], 1);
        assert_eq!(a["progress"], 2);
        assert!(a["last_at"].is_string());
        assert_eq!(a["flavor_text_latest"], "You commit.");
        let steps = a["steps"].as_array().unwrap();
        let tiers: Vec<&str> = steps.iter().map(|s| s["tier"].as_str().unwrap()).collect();
        assert_eq!(tiers, vec!["bronze", "silver", "gold", "platinum"]);
        let ats: Vec<Value> = steps.iter().map(|s| s["at"].clone()).collect();
        assert_eq!(ats, vec![json!(1), json!(3), json!("???"), json!("???")], "only the next locked step shows its threshold");
        let unlocked: Vec<bool> = steps.iter().map(|s| s["unlocked"].as_bool().unwrap()).collect();
        assert_eq!(unlocked, vec![true, false, false, false]);
        assert!(steps[0]["last_at"].is_string());
        assert!(steps[1]["last_at"].is_null());
    }

    #[tokio::test]
    async fn step_unlocks_are_not_orphans() {
        let st = state_with(Rules { list: vec![parse_rule(LADDER).unwrap()], ..Default::default() });
        process(&st, &ev("c1", EventKind::Commit));
        unlock(&st, "committed.silver", "silver");
        unlock(&st, "committedx", "gold");
        let v = get_json(&st, "/api/achievements").await;
        assert_eq!(ids(&v), vec!["committed", "committedx"], "a shared prefix without the dot is still an orphan");
        assert_eq!(v["achievements"][0]["tier"], "silver");
        assert_eq!(v["achievements"][0]["count"], 2);
    }

    #[tokio::test]
    async fn disabled_rule_shown_off() {
        let off = format!("{RULE}enabled = false
");
        let st = state_with(Rules { list: vec![parse_rule(&off).unwrap()], ..Default::default() });
        let v = get_json(&st, "/api/achievements").await;
        let a = &v["achievements"].as_array().unwrap()[0];
        assert_eq!((a["id"].clone(), a["enabled"].clone()), (json!("first-merge"), json!(false)));
    }

    #[tokio::test]
    async fn hidden_locked_rule_omitted_and_counted() {
        let hidden = RULE.replace(r#"id = "first-merge""#, "id = \"secret\"\nhidden = true");
        let st = state_with(Rules {
            list: vec![parse_rule(RULE).unwrap(), parse_rule(&hidden).unwrap(), parse_rule(&format!("{LADDER}hidden = true\n")).unwrap()],
            ..Default::default()
        });
        let v = get_json(&st, "/api/achievements").await;
        assert_eq!(ids(&v), vec!["first-merge"]);
        assert_eq!(v["hidden_remaining"], 2);
        process(&st, &ev("m1", EventKind::PrMerged));
        process(&st, &ev("c1", EventKind::Commit));
        let v = get_json(&st, "/api/achievements").await;
        assert_eq!(ids(&v), vec!["first-merge", "secret", "committed"]);
        assert_eq!(v["hidden_remaining"], 0);
        assert_eq!(v["achievements"][1]["name"], "Merge Maestro");
    }

    #[tokio::test]
    async fn skill_ladder_one_entry_per_skill() {
        let rule = parse_rule(
            r#"
id = "skill_master"
name = "Skill Master"
trigger = ["commit"]
counter = { type = "skill_level" }
tiers = [
  { tier = "bronze", at = 2 },
  { tier = "silver", at = 5 },
  { tier = "gold", at = 9 },
]
fallback = "A skill, levelled."
"#,
        )
        .unwrap();
        let skill = |s: &str| rpg_core::skills::parse_skill(s).unwrap();
        let rules = Rules {
            list: vec![rule],
            skills: vec![
                skill("id = \"rust\"\nname = \"Rust\"\nglobs = [\"*.rs\"]\nxp = 150\n"),
                skill("id = \"docs\"\nname = \"Scribe\"\nglobs = [\"*.md\"]\n"),
                skill("id = \"idle\"\nname = \"Idle\"\nglobs = [\"*.zz\"]\n"),
            ],
            ..Default::default()
        };
        let st = state_with(rules);
        let mut c = ev("c1", EventKind::Commit);
        c.data = json!({ "files": [{ "path": "src/main.rs" }, { "path": "README.md" }] });
        process(&st, &c);
        let v = get_json(&st, "/api/achievements").await;
        assert_eq!(ids(&v), vec!["skill_master.rust", "skill_master.docs"], "skills with xp, biggest first; no orphans");
        let (rust, docs) = (&v["achievements"][0], &v["achievements"][1]);
        assert_eq!(rust["name"], "Skill Master: Rust");
        assert_eq!((rust["progress"].clone(), rust["unlocked"].clone(), rust["tier"].clone()), (json!(2), json!(true), json!("bronze")));
        assert_eq!((rust["ladder"].clone(), rust["count"].clone()), (json!(true), json!(1)));
        let steps = rust["steps"].as_array().unwrap();
        assert_eq!(steps[0]["unlocked"], true);
        assert_eq!((steps[1]["at"].clone(), steps[2]["at"].clone()), (json!(5), json!("???")));
        assert_eq!(docs["name"], "???");
        assert_eq!((docs["progress"].clone(), docs["unlocked"].clone(), docs["count"].clone()), (json!(1), json!(false), json!(0)));
        assert_eq!(docs["steps"][0]["at"], 2);
    }

    #[tokio::test]
    async fn skill_detail_shape() {
        let rule = parse_rule(
            "id = \"skill_master\"\nname = \"Skill Master\"\ntrigger = [\"commit\"]\ncounter = { type = \"skill_level\" }\n\
             tiers = [{ tier = \"bronze\", at = 2 }, { tier = \"silver\", at = 5 }]\nfallback = \"x\"\n",
        )
        .unwrap();
        let skill = |s: &str| rpg_core::skills::parse_skill(s).unwrap();
        let rules = Rules {
            list: vec![rule],
            skills: vec![
                skill("id = \"rust\"\nname = \"Rust\"\nglobs = [\"*.rs\"]\nrepos = [\"**/rpg\"]\nxp = 150\n"),
                skill("id = \"idle\"\nname = \"Idle\"\nevents = [\"pr_merged\"]\n"),
            ],
            ..Default::default()
        };
        let st = state_with(rules);
        for (id, days) in [("c1", 0), ("c2", 8), ("c3", 200)] {
            let mut c = ev(id, EventKind::Commit);
            c.repo = Some("C:/w/rpg".into());
            c.ts = Utc::now() - chrono::Duration::days(days);
            c.data = json!({ "files": [{ "path": "src/main.rs", "added": 20, "removed": 2 }, { "path": "README.md", "added": 9, "removed": 9 }] });
            process(&st, &c);
        }
        st.store.add_skill_xp("old", "gone", "Old Skill", 5, Utc::now()).unwrap();

        let v = get_json(&st, "/api/skills/rust").await;
        assert_eq!((v["name"].clone(), v["xp"].clone()), (json!("Rust"), json!(450)));
        assert_eq!(v["earned"], json!({ "xp": 150, "events": ["commit"], "globs": ["*.rs"], "repos": ["**/rpg"] }));
        let weekly = v["weekly"].as_array().unwrap();
        assert_eq!(weekly.len(), SKILL_WEEKS);
        assert_eq!((weekly[SKILL_WEEKS - 1].clone(), weekly[SKILL_WEEKS - 2].clone()), (json!(150), json!(150)), "this week, last week");
        assert_eq!(weekly.iter().filter_map(Value::as_u64).sum::<u64>(), 300, "older than 12 weeks is left out");
        assert_eq!(v["repos"], json!([{ "repo": "C:/w/rpg", "xp": 450 }]));
        assert_eq!(v["lines"], json!({ "added": 60, "removed": 6 }), "3 commits x (20 added, 2 removed)");
        let ladders = v["ladders"].as_array().unwrap();
        assert_eq!(ladders.len(), 1);
        assert_eq!((ladders[0]["id"].clone(), ladders[0]["tier"].clone()), (json!("skill_master.rust"), json!("bronze")));

        let idle = get_json(&st, "/api/skills/idle").await;
        assert_eq!((idle["xp"].clone(), idle["level"].clone()), (json!(0), json!(1)), "a defined skill with no xp yet");
        assert_eq!((idle["earned"]["globs"].clone(), idle["lines"].clone()), (Value::Null, Value::Null), "no globs: no lines");
        let gone = get_json(&st, "/api/skills/gone").await;
        assert_eq!((gone["name"].clone(), gone["earned"].clone()), (json!("Old Skill"), Value::Null), "removed skill keeps its history");
        assert_eq!(gone["lines"], Value::Null, "no patterns left to count with");

        let res = router(st).oneshot(Request::get("/api/skills/nope").header(header::HOST, TEST_HOST).body(Body::empty()).unwrap()).await.unwrap();
        assert_eq!(res.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn events_limit_capped_at_500() {
        let st = state_with(Rules::default());
        for i in 0..510 {
            st.store.insert_event(&ev(&format!("e{i:04}"), EventKind::Commit)).unwrap();
        }
        let v = get_json(&st, "/api/events?limit=100000").await;
        assert_eq!(v.as_array().unwrap().len(), 500);
        let v = get_json(&st, "/api/events?kind=push").await;
        assert_eq!(v.as_array().unwrap().len(), 0);
        let v = get_json(&st, "/api/events?kind=commit&limit=3").await;
        assert_eq!(v.as_array().unwrap().len(), 3);
    }

    #[tokio::test]
    async fn events_rejects_unknown_kind() {
        let st = state_with(Rules::default());
        let res = router(st).oneshot(Request::get("/api/events?kind=bogus").header(header::HOST, TEST_HOST).body(Body::empty()).unwrap()).await.unwrap();
        assert_eq!(res.status(), StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn serves_embedded_page_and_assets() {
        let st = state_with(Rules::default());
        for (uri, ct) in [("/", "text/html"), ("/site.css", "text/css"), ("/site.js", "javascript")] {
            let res = router(st.clone()).oneshot(Request::get(uri).header(header::HOST, TEST_HOST).body(Body::empty()).unwrap()).await.unwrap();
            assert_eq!(res.status(), StatusCode::OK, "{uri}");
            let got = res.headers()[header::CONTENT_TYPE].to_str().unwrap().to_string();
            assert!(got.contains(ct), "{uri}: {got}");
        }
        let res = router(st).oneshot(Request::get("/nope.txt").header(header::HOST, TEST_HOST).body(Body::empty()).unwrap()).await.unwrap();
        assert_eq!(res.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn binds_localhost_only() {
        let l = bind(0).await.unwrap();
        assert_eq!(l.local_addr().unwrap().ip(), std::net::IpAddr::V4(Ipv4Addr::LOCALHOST));
    }

    async fn status_with_host(st: &SiteState, host: Option<&str>) -> (StatusCode, axum::http::HeaderMap) {
        let mut b = Request::get("/api/character");
        if let Some(h) = host {
            b = b.header(header::HOST, h);
        }
        let res = router(st.clone()).oneshot(b.body(Body::empty()).unwrap()).await.unwrap();
        (res.status(), res.headers().clone())
    }

    /// A stand-in for a loot route: answers like one does with no runtime.
    async fn unavailable() -> (StatusCode, &'static str) {
        (StatusCode::SERVICE_UNAVAILABLE, "Loot isn't available right now.")
    }

    fn write_router(st: &SiteState) -> Router {
        guarded(Router::new().route("/api/test/write", axum::routing::post(unavailable)), st.clone())
    }

    async fn post_status(origin: Option<&str>, token: Option<&str>) -> StatusCode {
        let st = state_with(Rules::default());
        let mut b = Request::post("/api/test/write").header(header::HOST, TEST_HOST);
        if let Some(o) = origin {
            b = b.header(header::ORIGIN, o);
        }
        if let Some(t) = token {
            b = b.header("x-rpg-token", t);
        }
        write_router(&st).oneshot(b.body(Body::empty()).unwrap()).await.unwrap().status()
    }

    const GOOD_ORIGIN: &str = "http://127.0.0.1:47474";

    #[tokio::test]
    async fn post_without_token_forbidden() {
        assert_eq!(post_status(Some(GOOD_ORIGIN), None).await, StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn post_wrong_origin_forbidden() {
        for o in [Some("http://evil.example"), Some("null"), Some("http://127.0.0.1:1"), None] {
            assert_eq!(post_status(o, Some(TEST_TOKEN)).await, StatusCode::FORBIDDEN, "{o:?}");
        }
    }

    #[tokio::test]
    async fn post_wrong_token_forbidden() {
        for t in ["nope", "", "0123456789abcdef0123456789abcdeX"] {
            assert_eq!(post_status(Some(GOOD_ORIGIN), Some(t)).await, StatusCode::FORBIDDEN, "{t}");
        }
    }

    #[tokio::test]
    async fn options_forbidden() {
        let st = state_with(Rules::default());
        for uri in ["/api/test/write", "/api/character"] {
            let req = Request::options(uri).header(header::HOST, TEST_HOST).header(header::ORIGIN, GOOD_ORIGIN).body(Body::empty()).unwrap();
            let res = write_router(&st).oneshot(req).await.unwrap();
            assert_eq!(res.status(), StatusCode::FORBIDDEN, "{uri}");
            assert!(res.into_body().collect().await.unwrap().to_bytes().is_empty());
        }
    }

    #[tokio::test]
    async fn post_with_origin_and_token_passes_guard() {
        for o in [GOOD_ORIGIN, "http://localhost:47474"] {
            assert_eq!(post_status(Some(o), Some(TEST_TOKEN)).await, StatusCode::SERVICE_UNAVAILABLE, "{o}");
        }
    }

    #[tokio::test]
    async fn index_has_token_and_no_store() {
        let st = state_with(Rules::default());
        let res = router(st).oneshot(Request::get("/").header(header::HOST, TEST_HOST).body(Body::empty()).unwrap()).await.unwrap();
        assert_eq!(res.headers()[header::CACHE_CONTROL], "no-store");
        let html = String::from_utf8(res.into_body().collect().await.unwrap().to_bytes().to_vec()).unwrap();
        assert!(html.contains(&format!(r#"<meta name="rpg-token" content="{TEST_TOKEN}">"#)), "{html}");
        assert!(!html.contains("__RPG_TOKEN__"));
    }

    #[tokio::test]
    async fn index_has_inventory_tab() {
        let st = state_with(Rules::default());
        let res = router(st).oneshot(Request::get("/").header(header::HOST, TEST_HOST).body(Body::empty()).unwrap()).await.unwrap();
        let html = String::from_utf8(res.into_body().collect().await.unwrap().to_bytes().to_vec()).unwrap();
        assert!(html.contains(r#"data-tab="inventory""#), "the tab button");
        assert!(html.contains(r#"id="tab-inventory""#), "the tab panel");
        assert!(html.contains(&format!(r#"<meta name="rpg-token" content="{TEST_TOKEN}">"#)), "the token meta");
        assert!(!html.contains("__RPG_TOKEN__"), "the placeholder is replaced");
    }

    #[tokio::test]
    async fn get_routes_unaffected() {
        let st = state_with(Rules::default());
        assert!(get_json(&st, "/api/character").await["level"].is_number());
        let res = router(st).oneshot(Request::get("/site.css").header(header::HOST, TEST_HOST).body(Body::empty()).unwrap()).await.unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        assert!(res.headers().get(header::CACHE_CONTROL).is_none());
    }

    #[test]
    fn minted_tokens_are_32_hex_and_distinct() {
        let (a, b) = (mint_token(), mint_token());
        assert_eq!(a.len(), 32);
        assert!(a.chars().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(a, b);
    }

    #[tokio::test]
    async fn host_header_is_validated() {
        let st = state_with(Rules::default());
        for ok in ["127.0.0.1:47474", "localhost:47474"] {
            assert_eq!(status_with_host(&st, Some(ok)).await.0, StatusCode::OK, "{ok}");
        }
        for bad in ["evil.example:47474", "127.0.0.1:1", "127.0.0.1", "localhost.evil.example:47474"] {
            assert_eq!(status_with_host(&st, Some(bad)).await.0, StatusCode::FORBIDDEN, "{bad}");
        }
        assert_eq!(status_with_host(&st, None).await.0, StatusCode::FORBIDDEN, "missing Host");
    }

    #[tokio::test]
    async fn security_headers_set() {
        let st = state_with(Rules::default());
        let (_, h) = status_with_host(&st, Some(TEST_HOST)).await;
        assert_eq!(h[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
        let (_, h) = status_with_host(&st, Some("evil.example:47474")).await;
        assert_eq!(h[header::X_CONTENT_TYPE_OPTIONS], "nosniff", "also on 403");
        let res = router(st).oneshot(Request::get("/").header(header::HOST, TEST_HOST).body(Body::empty()).unwrap()).await.unwrap();
        assert_eq!(res.headers()[header::CONTENT_SECURITY_POLICY], CSP);
    }

    const CSP: &str = "default-src 'self'; frame-ancestors 'none'";

    #[tokio::test]
    async fn responses_forbid_framing() {
        let st = state_with(Rules::default());
        let res = router(st.clone()).oneshot(Request::get("/").header(header::HOST, TEST_HOST).body(Body::empty()).unwrap()).await.unwrap();
        assert_eq!(res.headers()[header::CONTENT_SECURITY_POLICY], CSP);
        assert_eq!(res.headers()[header::X_FRAME_OPTIONS], "DENY");
        let (_, h) = status_with_host(&st, Some(TEST_HOST)).await;
        assert_eq!(h[header::X_FRAME_OPTIONS], "DENY");
    }

    #[tokio::test]
    async fn put_and_delete_need_token() {
        let st = state_with(Rules::default());
        for m in [Method::PUT, Method::DELETE, Method::PATCH] {
            let req = Request::builder().method(m.clone()).uri("/api/test/write").header(header::HOST, TEST_HOST).body(Body::empty()).unwrap();
            assert_eq!(write_router(&st).oneshot(req).await.unwrap().status(), StatusCode::FORBIDDEN, "{m}");
        }
    }

    /// A guarded request to `uri` with our Origin and token, and its status and JSON body.
    async fn send(st: &SiteState, method: Method, uri: &str, body: &str) -> (StatusCode, Value) {
        let req = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::HOST, TEST_HOST)
            .header(header::ORIGIN, GOOD_ORIGIN)
            .header("x-rpg-token", TEST_TOKEN)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        let res = router(st.clone()).oneshot(req).await.unwrap();
        let status = res.status();
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }

    async fn post(st: &SiteState, uri: &str, body: &str) -> (StatusCode, Value) {
        send(st, Method::POST, uri, body).await
    }

    const UNAVAILABLE: &str = "Loot isn't available right now.";

    #[tokio::test]
    async fn inventory_route_needs_runtime() {
        let st = state_with(Rules::default());
        let (status, v) = send(&st, Method::GET, "/api/inventory", "").await;
        assert_eq!((status, v), (StatusCode::SERVICE_UNAVAILABLE, json!({ "error": UNAVAILABLE })));
        let (status, v) = post(&st, "/api/loot/open-all", "{}").await;
        assert_eq!((status, v), (StatusCode::SERVICE_UNAVAILABLE, json!({ "error": UNAVAILABLE })), "a POST through router()");
    }

    #[tokio::test]
    async fn loot_routes_reject_bad_body() {
        let st = state_with(Rules::default());
        for (uri, body) in [
            ("/api/loot/open", "nope"),
            ("/api/loot/open", "{}"),
            ("/api/loot/open", r#"{"box":"x"}"#),
            ("/api/loot/open-all", ""),
            ("/api/loot/use", r#"{"target":null}"#),
            ("/api/loot/use", r#"{"row":1,"target":{"kind":"bogus"}}"#),
            ("/api/loot/use", r#"{"row":1,"target":{"kind":"item"}}"#),
            ("/api/loot/use", r#"{"row":1,"target":{"kind":"box","row":2}}"#),
            ("/api/loot/equip", "{}"),
            ("/api/loot/unequip", r#"{"row":null}"#),
            ("/api/loot/combine", "[1]"),
            ("/api/loot/title", r#"{"row":"x"}"#),
        ] {
            assert_eq!(post(&st, uri, body).await.0, StatusCode::BAD_REQUEST, "{uri} {body}");
        }
    }

    fn with_runtime(f: impl Fn(LootCmd) -> LootReply + Send + 'static) -> SiteState {
        SiteState { runtime: Some(Runtime::with_handler(f)), ..state_with(Rules::default()) }
    }

    #[tokio::test]
    async fn refused_maps_to_409() {
        let st = with_runtime(|_| LootReply::Refused(rpg_core::loot::NOT_IN_BAG.into()));
        let (status, v) = post(&st, "/api/loot/use", r#"{"row":1,"target":null}"#).await;
        assert_eq!((status, v), (StatusCode::CONFLICT, json!({ "error": "Not in your bag." })));
        let st = with_runtime(|_| LootReply::Failed(crate::loot_cmd::FAILED.into()));
        let (status, v) = post(&st, "/api/loot/equip", r#"{"row":1}"#).await;
        assert_eq!((status, v), (StatusCode::SERVICE_UNAVAILABLE, json!({ "error": crate::loot_cmd::FAILED })));
    }

    #[tokio::test]
    async fn loot_routes_send_their_commands() {
        let st = with_runtime(|cmd| LootReply::Ok(json!(format!("{cmd:?}"))));
        let (status, v) = send(&st, Method::GET, "/api/inventory", "").await;
        assert_eq!((status, v), (StatusCode::OK, json!("Inventory")));
        for (uri, body, want) in [
            ("/api/loot/open", r#"{"box":7}"#, "OpenBox(7)"),
            ("/api/loot/open-all", "{}", "OpenAll"),
            ("/api/loot/use", r#"{"row":1,"target":null}"#, "Use { row: 1, target: None }"),
            ("/api/loot/use", r#"{"row":1}"#, "Use { row: 1, target: None }"),
            ("/api/loot/use", r#"{"row":1,"target":{"kind":"achievement"}}"#, "Use { row: 1, target: Achievement }"),
            ("/api/loot/use", r#"{"row":1,"target":{"kind":"item","row":4}}"#, "Use { row: 1, target: Item(4) }"),
            ("/api/loot/use", r#"{"row":1,"target":{"kind":"box","id":9}}"#, "Use { row: 1, target: Box(9) }"),
            ("/api/loot/equip", r#"{"row":2}"#, "Equip(2)"),
            ("/api/loot/unequip", r#"{"row":3}"#, "Unequip(3)"),
            ("/api/loot/combine", r#"{"row":5}"#, "Combine(5)"),
            ("/api/loot/title", r#"{"row":6}"#, "WearTitle(Some(6))"),
            ("/api/loot/title", r#"{"row":null}"#, "WearTitle(None)"),
        ] {
            assert_eq!(post(&st, uri, body).await, (StatusCode::OK, json!(want)), "{uri} {body}");
        }
    }

    const TITLE_ITEM: &str = include_str!("../../rpg-core/assets/items/title_merger_of_branches.toml");

    #[tokio::test]
    async fn character_shows_title() {
        let rules = Rules { items: vec![rpg_core::loot::parse_item(TITLE_ITEM).unwrap()], ..Default::default() };
        let st = state_with(rules.clone());
        assert_eq!(get_json(&st, "/api/character").await["title"], Value::Null);
        let row = st.store.insert_item("title_merger_of_branches", Utc::now()).unwrap();
        rpg_core::loot::actions::wear_title(&st.store, &rules, Some(row)).unwrap();
        assert_eq!(get_json(&st, "/api/character").await["title"], "Merger of Branches");
    }

    #[tokio::test]
    async fn identified_hidden_achievement_listed_unmasked() {
        let known = RULE.replace(r#"id = "first-merge""#, "id = \"known\"\nhidden = true");
        let secret = RULE.replace(r#"id = "first-merge""#, "id = \"secret\"\nhidden = true");
        let st = state_with(Rules { list: vec![parse_rule(&known).unwrap(), parse_rule(&secret).unwrap()], ..Default::default() });
        st.store.mark_known("rule", "known", Utc::now()).unwrap();
        let v = get_json(&st, "/api/achievements").await;
        assert_eq!(ids(&v), vec!["known"]);
        assert_eq!(v["hidden_remaining"], 1, "only the unidentified one");
        let a = &v["achievements"][0];
        assert_eq!((a["name"].clone(), a["hint"].clone()), (json!("Merge Maestro"), json!("Merge something.")));
        assert_eq!((a["unlocked"].clone(), a["identified"].clone(), a["count"].clone()), (json!(false), json!(true), json!(0)));
    }

    #[tokio::test]
    async fn skill_detail_unmasks_identified_hidden_ladder() {
        let ladder = |id: &str| {
            parse_rule(&format!(
                "id = \"{id}\"\nname = \"Ladder {id}\"\nhint = \"Level up.\"\nhidden = true\ntrigger = [\"commit\"]\n\
                 counter = {{ type = \"skill_level\" }}\ntiers = [{{ tier = \"bronze\", at = 2 }}]\nfallback = \"x\"\n"
            ))
            .unwrap()
        };
        let skill = rpg_core::skills::parse_skill("id = \"rust\"\nname = \"Rust\"\nglobs = [\"*.rs\"]\n").unwrap();
        let st = state_with(Rules { list: vec![ladder("known"), ladder("secret")], skills: vec![skill], ..Default::default() });
        st.store.add_skill_xp("e", "rust", "Rust", 5, Utc::now()).unwrap();
        st.store.mark_known("rule", "known", Utc::now()).unwrap();
        let v = get_json(&st, "/api/skills/rust").await;
        let ladders = v["ladders"].as_array().unwrap();
        assert_eq!(ladders.len(), 1, "the unidentified one stays out: {v}");
        let l = &ladders[0];
        assert_eq!((l["id"].clone(), l["name"].clone(), l["hint"].clone()), (json!("known.rust"), json!("Ladder known: Rust"), json!("Level up.")));
        assert_eq!((l["unlocked"].clone(), l["identified"].clone()), (json!(false), json!(true)));
    }

    #[tokio::test]
    async fn quest_board_drop_chance_and_hidden_when_off() {
        let st = state_with(quest_rules(""));
        st.cfg.write().unwrap().loot.quest_drop.gold = 0.3;
        let v = get_json(&st, "/api/quests").await;
        assert_eq!(v["board"][0]["drop_chance"], 0.3);
        st.cfg.write().unwrap().loot.enabled = false;
        let v = get_json(&st, "/api/quests").await;
        assert!(v["board"][0].get("drop_chance").is_some_and(Value::is_null), "{v}");
    }

    const LOOT_ITEMS: [&str; 5] = [
        include_str!("../../rpg-core/assets/items/tonic_of_focus.toml"),
        include_str!("../../rpg-core/assets/items/hex_of_the_hasty_hand.toml"),
        include_str!("../../rpg-core/assets/items/hourglass.toml"),
        include_str!("../../rpg-core/assets/items/rabbits_foot.toml"),
        include_str!("../../rpg-core/assets/items/golden_rabbits_foot.toml"),
    ];

    #[tokio::test]
    async fn loot_event_labels() {
        let hidden = RULE.replace(r#"id = "first-merge""#, "id = \"secret\"\nhidden = true");
        let items = LOOT_ITEMS.iter().map(|t| rpg_core::loot::parse_item(t).unwrap()).collect();
        let st = state_with(Rules { list: vec![parse_rule(&hidden).unwrap()], items, ..Default::default() });
        let cases = [
            (EventKind::LootDropped, json!({ "box_tier": "gold", "source": "quest", "source_id": "q" }), "Gold box dropped"),
            (EventKind::BoxOpened, json!({ "box_tier": "silver", "items": ["hourglass", "gone_item"], "transmuted": false }), "Opened a silver box: Hourglass, Unknown relic"),
            (EventKind::BoxOpened, json!({ "box_tier": "bronze", "items": ["hex_of_the_hasty_hand"], "transmuted": false }), "Opened a bronze box: Tonic of Focus"),
            (EventKind::ItemUsed, json!({ "item_id": "hourglass", "category": "consumable", "cursed": false }), "Used Hourglass"),
            (EventKind::ItemIdentified, json!({ "item_id": "tonic_of_focus", "cursed": false }), "Identified Tonic of Focus"),
            (EventKind::ItemIdentified, json!({ "achievement_id": "secret" }), "Identified an achievement: Merge Maestro"),
            (EventKind::CurseRevealed, json!({ "item_id": "gone_item", "how": "used" }), "Curse revealed: Unknown relic"),
            (EventKind::CharmCombined, json!({ "from": "rabbits_foot", "to": "golden_rabbits_foot" }), "Combined 3 Rabbit's Foot into Golden Rabbit's Foot"),
        ];
        let mut want = std::collections::HashMap::new();
        for (kind, data, label) in cases {
            let e = Event::new(kind, Source::Loot, None, data);
            st.store.insert_event(&e).unwrap();
            want.insert(e.id, label);
        }
        let v = get_json(&st, "/api/events").await;
        let got: std::collections::HashMap<String, &str> =
            v.as_array().unwrap().iter().map(|e| (e["id"].as_str().unwrap().to_string(), e["label"].as_str().unwrap_or("<none>"))).collect();
        assert_eq!(got.len(), want.len());
        for (id, label) in &want {
            assert_eq!(got[id], *label);
        }
    }

    #[tokio::test]
    async fn event_json_omits_raw_data() {
        let st = state_with(Rules::default());
        let mut e = ev("x", EventKind::Commit);
        e.data = json!({ "secret": "diff text" });
        st.store.insert_event(&e).unwrap();
        let v = get_json(&st, "/api/events").await;
        assert!(v[0].get("data").is_none());
        assert!(v[0].get("source").is_none());
        assert_eq!(v[0]["id"], "x");
    }

    const QUEST_A: &str = r#"
id = "ship_it"
name = "Ship It"
tier = "gold"
trigger = ["commit"]
chance = 0.25
minutes = 15
steps = [{ kind = "push" }]
hint = "Push it."
fallback = "Shipped."
"#;

    fn quest_rules(extra: &str) -> Rules {
        let b = QUEST_A.replace("id = \"ship_it\"", "id = \"lazy\"").replace("Ship It", "Lazy One").replace("Push it.", "Rest.");
        Rules { quests: vec![rpg_core::quests::parse_quest(QUEST_A).unwrap(), rpg_core::quests::parse_quest(&format!("{b}{extra}")).unwrap()], ..Default::default() }
    }

    /// Store one resolved attempt the way the engine does: row plus its result event.
    fn resolved_quest(st: &SiteState, quest_id: &str, name: &str, ok: bool, at: &str) -> String {
        let ts: chrono::DateTime<Utc> = at.parse().unwrap();
        let id = st
            .store
            .insert_quest(&rpg_core::store::NewQuest {
                quest_id: quest_id.into(),
                name: name.into(),
                tier: "gold".into(),
                trigger_event_id: "t".into(),
                binding: json!({}),
                steps: json!([{ "kind": "push", "need": 1 }]),
                accepted_at: ts,
                deadline: ts,
                chain_at_start: 2,
                multiplier: 1.5,
                xp: 500,
            })
            .unwrap();
        let (kind, data) = if ok {
            (EventKind::QuestCompleted, json!({ "quest_id": quest_id, "tier": "gold", "chain": 3, "multiplier": 1.5, "xp": 750 }))
        } else {
            (EventKind::QuestFailed, json!({ "quest_id": quest_id, "tier": "gold", "chain_lost": 2 }))
        };
        let mut e = Event::new(kind, Source::Quest, None, data);
        e.ts = ts;
        st.store.insert_event(&e).unwrap();
        st.store.resolve_quest(id, if ok { "completed" } else { "failed" }, Some(&e.id), ts).unwrap();
        if ok {
            st.store.add_xp(&e.id, 750, &format!("Quest: {name}"), None, ts).unwrap();
        }
        e.id
    }

    #[tokio::test]
    async fn quests_endpoint_shape() {
        let st = state_with(quest_rules(""));
        resolved_quest(&st, "ship_it", "Ship It", true, "2026-01-01T10:00:00Z");
        resolved_quest(&st, "ship_it", "Ship It", false, "2026-01-02T10:00:00Z");
        st.store.meta_set(rpg_core::quests::state::QUEST_CHAIN, "3").unwrap();
        st.store.meta_set(rpg_core::quests::state::QUEST_BEST_CHAIN, "5").unwrap();
        let v = get_json(&st, "/api/quests").await;
        assert_eq!(v["enabled"], true);
        assert_eq!((v["chain"].clone(), v["best_chain"].clone()), (json!(3), json!(5)));
        assert_eq!((v["completed"].clone(), v["failed"].clone()), (json!(1), json!(1)));
        assert_eq!(v["multiplier"], 2.5, "default chain_step 0.5: 1 + 0.5 x 3");
        let log = v["log"].as_array().unwrap();
        assert_eq!(log.len(), 2);
        assert_eq!((log[0]["status"].clone(), log[1]["status"].clone()), (json!("failed"), json!("completed")), "newest first");
        assert_eq!((log[0]["chain_lost"].clone(), log[0]["reward"].clone()), (json!(2), Value::Null));
        assert_eq!((log[1]["reward"].clone(), log[1]["chain_lost"].clone()), (json!(750), Value::Null));
        assert_eq!((log[1]["quest_id"].clone(), log[1]["name"].clone(), log[1]["tier"].clone()), (json!("ship_it"), json!("Ship It"), json!("gold")));
        assert!(log[0]["ts"].is_string());
        let board = v["board"].as_array().unwrap();
        assert_eq!(board.len(), 2, "every loaded quest");
        assert_eq!(board[0]["id"], "ship_it");
        assert_eq!((board[0]["completions"].clone(), board[1]["completions"].clone()), (json!(1), json!(0)));
        assert_eq!((board[0]["name"].clone(), board[0]["tier"].clone(), board[0]["hint"].clone()), (json!("Ship It"), json!("gold"), json!("Push it.")));
        assert_eq!((board[0]["chance"].clone(), board[0]["minutes"].clone(), board[0]["enabled"].clone()), (json!(0.25), json!(15), json!(true)));
    }

    #[tokio::test]
    async fn quests_toggled_off_in_tray_reports_off() {
        let st = state_with(quest_rules(""));
        st.toggles.quests.store(false, Ordering::Relaxed);
        assert_eq!(get_json(&st, "/api/quests").await["enabled"], false);
        st.toggles.quests.store(true, Ordering::Relaxed);
        assert_eq!(get_json(&st, "/api/quests").await["enabled"], true);
    }

    #[tokio::test]
    async fn quests_disabled_in_config_reports_off() {
        let st = state_with(quest_rules(""));
        st.cfg.write().unwrap().quests.enabled = false;
        assert_eq!(get_json(&st, "/api/quests").await["enabled"], false);
    }

    #[tokio::test]
    async fn quest_log_falls_back_to_row_without_result_event() {
        let st = state_with(quest_rules(""));
        let ts: chrono::DateTime<Utc> = "2026-01-01T10:00:00Z".parse().unwrap();
        for (ok, qid) in [(true, "a"), (false, "b")] {
            let id = st
                .store
                .insert_quest(&rpg_core::store::NewQuest {
                    quest_id: qid.into(), name: qid.into(), tier: "gold".into(), trigger_event_id: "t".into(), binding: json!({}),
                    steps: json!([]), accepted_at: ts, deadline: ts, chain_at_start: 2, multiplier: 1.5, xp: 501,
                })
                .unwrap();
            st.store.resolve_quest(id, if ok { "completed" } else { "failed" }, None, ts + chrono::Duration::minutes(ok as i64)).unwrap();
        }
        let v = get_json(&st, "/api/quests").await;
        assert_eq!((v["log"][0]["reward"].clone(), v["log"][0]["chain_lost"].clone()), (json!(751), Value::Null), "xp x multiplier, floored");
        assert_eq!((v["log"][1]["reward"].clone(), v["log"][1]["chain_lost"].clone()), (Value::Null, json!(2)), "chain_at_start");
    }

    #[tokio::test]
    async fn quest_reward_not_an_achievement_in_history() {
        let st = state_with(quest_rules(""));
        resolved_quest(&st, "ship_it", "Ship It", true, "2026-01-01T10:00:00Z");
        resolved_quest(&st, "ship_it", "Ship It", false, "2026-01-02T10:00:00Z");
        let v = get_json(&st, "/api/events").await;
        let (failed, done) = (&v[0], &v[1]);
        assert_eq!(done["kind"], "quest_completed");
        assert_eq!(done["quest_xp"], 750);
        assert_eq!(done["base_xp"], 0);
        assert_eq!(done["achievements"], json!([]));
        assert_eq!(done["xp"], 750);
        assert_eq!(done["label"], "Quest complete: Ship It");
        assert_eq!(failed["label"], "Quest failed: Ship It");
        assert_eq!(failed["quest_xp"], 0);
        let plain = get_json(&st, "/api/character").await;
        assert_eq!(plain["total_xp"], 750);
    }

    #[tokio::test]
    async fn achievement_on_quest_event_stays_an_achievement() {
        let rule = parse_rule(&RULE.replace("pr_merged", "quest_completed").replace("first-merge", "quest-ach")).unwrap();
        let st = state_with(Rules { list: vec![rule], ..quest_rules("") });
        let eid = resolved_quest(&st, "ship_it", "Ship It", true, "2026-01-01T10:00:00Z");
        let u = st
            .store
            .insert_unlock(&rpg_core::store::NewUnlock { rule_id: "quest-ach".into(), name: "Quester".into(), tier: "bronze".into(), xp: 250, context: json!({}), ts: Utc::now() })
            .unwrap();
        st.store.add_xp(&eid, 250, "Quester", Some(u), Utc::now()).unwrap();
        let v = get_json(&st, "/api/events").await;
        assert_eq!(v[0]["quest_xp"], 750);
        assert_eq!(v[0]["achievements"], json!([{ "name": "Quester", "xp": 250, "tier": "bronze" }]));
    }

    #[tokio::test]
    async fn disabled_quest_shown_off() {
        let st = state_with(quest_rules("enabled = false
"));
        let v = get_json(&st, "/api/quests").await;
        assert_eq!((v["board"][0]["enabled"].clone(), v["board"][1]["enabled"].clone()), (json!(true), json!(false)));
    }

    #[test]
    fn quests_tab_hidden_when_off_and_styled_per_tier() {
        let html = include_str!("../../../ui/site/index.html");
        assert!(html.contains("id=\"tab-quests\""), "index.html lacks the Quests panel");
        assert!(html.contains("id=\"questsoff\"") && html.contains("id=\"questbody\""), "Quests panel lacks its off note or body");
        let js = include_str!("../../../ui/site/site.js");
        assert!(js.contains("/api/quests") && js.contains("enabled"), "site.js doesn't load quests");
        assert!(SITE_CSS.contains(".qlog"), "site.css lacks quest log styles");
    }

    const OVERLAY_CSS: &str = include_str!("../../../ui/overlay/overlay.css");
    const SITE_CSS: &str = include_str!("../../../ui/site/site.css");
    const SETTINGS_CSS: &str = include_str!("../../../ui/settings/settings.css");

    /// The value of the first `--<name>:` declaration in `css`.
    fn css_var<'a>(css: &'a str, name: &str) -> Option<&'a str> {
        let pat = format!("--{name}:");
        let rest = &css[css.find(&pat)? + pat.len()..];
        Some(rest[..rest.find(';')?].trim())
    }

    #[test]
    fn sheet_has_crest_header_and_no_inline_styles() {
        let html = include_str!("../../../ui/site/index.html");
        for needle in ["class=\"crest\"", "id=\"xptotal\"", "class=\"pill\""] {
            assert!(html.contains(needle), "index.html lacks {needle}");
        }
        assert!(!html.contains("style="), "inline style attributes are blocked by the CSP");
    }

    #[test]
    fn event_log_uses_chips_for_every_kind() {
        let html = include_str!("../../../ui/site/index.html");
        assert!(!html.contains("<select"), "the kind dropdown should be chips now");
        for kind in ["", "commit", "merge_conflict_resolved", "push", "pr_opened", "pr_merged", "review_submitted", "claude_session_start", "claude_session_end"] {
            assert!(html.contains(&format!("data-kind=\"{kind}\"")), "no chip for {kind:?}");
        }
    }

    #[test]
    fn effect_line_and_reveal_copy() {
        let js = include_str!("../../../ui/site/site.js");
        // Summaries carry their own " · n left", so the line between them can't be " · ".
        assert!(js.contains("line.appendChild(document.createTextNode(\" | \"))"), "effects aren't joined with \" | \"");
        assert!(js.contains("el(\"span\", \"psub\", cap(f.category))"), "the reveal's category isn't capitalized");
    }

    #[test]
    fn event_rows_fit_large_exp() {
        // "+12,345 exp" must be formatted and must widen the exp column for every row, not spill.
        let js = include_str!("../../../ui/site/site.js");
        assert!(js.contains("\"+\" + num(base) + \" exp\""), "base exp is not formatted");
        assert!(js.contains("\" +\" + num(a.xp)"), "achievement exp is not formatted");
        assert!(SITE_CSS.contains("grid-template-columns: subgrid"), "event rows don't share column widths");
    }

    #[test]
    fn settings_page_has_five_sections_and_invokes_known_commands() {
        let html = include_str!("../../../ui/settings/index.html");
        for section in ["notifications", "sounds", "integrations", "quests", "repos"] {
            assert!(html.contains(&format!("data-section=\"{section}\"")), "no section {section:?}");
        }
        let js = include_str!("../../../ui/settings/settings.js");
        for name in [
            "settings_get", "settings_set", "settings_choose_sound", "settings_add_folder",
            "settings_preview_sound", "settings_test_achievement", "settings_open_sounds_folder", "settings_open_config_file", "settings-changed",
        ] {
            assert!(js.contains(name), "settings.js never uses {name}");
        }
        // Every key the section saves is one config_edit accepts (its tests cover validation).
        for (key, value) in [
            ("quests.enabled", serde_json::json!(false)),
            ("quests.offer_seconds", serde_json::json!(10)),
            ("quests.max_passes", serde_json::json!(1)),
            ("quests.chain_step", serde_json::json!(0.5)),
            ("quests.chain_max", serde_json::json!(1)),
            ("quests.min_gap_minutes", serde_json::json!(0)),
        ] {
            assert!(js.contains(&format!("\"{key}\"")), "settings.js never saves {key}");
            assert!(rpg_core::config_edit::apply_edit("", key, &value).is_ok(), "{key} is not a settable key");
        }
    }

    #[test]
    fn tier_palette_matches_between_overlay_and_site() {
        for tier in ["bronze", "silver", "gold", "platinum", "legendary", "celestial"] {
            let (o, s) = (css_var(OVERLAY_CSS, tier), css_var(SITE_CSS, tier));
            assert!(o.is_some() && s.is_some(), "--{tier} missing: overlay {o:?}, site {s:?}");
            assert_eq!(o, s, "--{tier} differs between overlay.css and site.css");
            assert_eq!(css_var(SETTINGS_CSS, tier), s, "--{tier} differs between settings.css and site.css");
        }
        assert_eq!(css_var(OVERLAY_CSS, "silver"), Some("#c0c8d0"));
    }

    #[test]
    fn banner_styles_every_tier_and_reduced_motion() {
        for tier in ["Bronze", "Silver", "Gold", "Platinum", "Legendary", "Celestial"] {
            let sel = format!(".ach-b[data-tier=\"{tier}\"]");
            assert!(OVERLAY_CSS.contains(&sel), "overlay.css has no {sel} rule");
        }
        assert!(OVERLAY_CSS.contains("prefers-reduced-motion"), "banner ignores prefers-reduced-motion");
    }

    #[test]
    fn unlocked_cards_style_every_tier() {
        for tier in ["bronze", "silver", "gold", "platinum", "legendary", "celestial"] {
            let sel = format!(".ach.t-{tier}");
            assert!(SITE_CSS.contains(&sel), "site.css has no {sel} rule");
        }
        assert!(include_str!("../../../ui/site/site.js").contains("\"unlocked t-\" + a.tier"), "site.js doesn't tag unlocked cards with their tier");
    }

    /// The `<name> <timing>` animation entry in `css` after `anchor`, e.g. `tier-flash 1s ease-in-out .45s`.
    fn anim_after<'a>(css: &'a str, anchor: &str, name: &str) -> Option<&'a str> {
        let rule = &css[css.find(anchor)?..];
        let rule = &rule[..rule.find('}')?];
        let at = rule.find(&format!("{name} "))? + name.len() + 1;
        let rest = &rule[at..];
        Some(rest[..rest.find([',', ';']).unwrap_or(rest.len())].trim())
    }

    #[test]
    fn platinum_and_up_banner_flash_and_shimmer_run_together() {
        let flash = anim_after(OVERLAY_CSS, ".ach-b.in:is([data-tier=\"Platinum\"], [data-tier=\"Legendary\"], [data-tier=\"Celestial\"])", "tier-flash");
        let sweep = anim_after(OVERLAY_CSS, ".ach-b:is([data-tier=\"Platinum\"], [data-tier=\"Legendary\"], [data-tier=\"Celestial\"]).in::after", "shimmer");
        assert!(flash.is_some(), "no Platinum-and-up tier-flash");
        assert_eq!(flash, sweep, "flash and shimmer timings differ");
    }

    #[test]
    fn platinum_and_up_toast_pill_shimmers() {
        let sweep = anim_after(OVERLAY_CSS, ".xp.ach:is([data-tier=\"Platinum\"], [data-tier=\"Legendary\"], [data-tier=\"Celestial\"])::after", "shimmer");
        assert!(sweep.is_some(), "Platinum-and-up toast pill has no shimmer");
    }

    #[test]
    fn top_tiers_have_their_extra_flourishes() {
        for needle in [".ach-b.in[data-tier=\"Legendary\"]", ".ach-b.in[data-tier=\"Celestial\"]", "tier-pulse", ".ach-pulse", "tier-bloom", "name-drift", "twinkle"] {
            assert!(OVERLAY_CSS.contains(needle), "overlay.css lacks {needle}");
        }
        assert!(SITE_CSS.contains("card-sweep"), "site.css lacks the card sweep");
        let reduced = &OVERLAY_CSS[OVERLAY_CSS.find("prefers-reduced-motion").unwrap()..];
        assert!(reduced.contains("[data-tier=\"Celestial\"]::before { animation: none; }"), "reduced motion leaves the stars twinkling");
        assert!(SITE_CSS.contains("prefers-reduced-motion"), "site.css ignores reduced motion");
    }

    #[test]
    fn banner_reward_line_leaves_the_tier_to_its_color() {
        let js = include_str!("../../../ui/overlay/overlay.js");
        assert!(js.contains("set(\"reward\", b.reward)"), "overlay.js should show the reward without the tier name");
    }
}
