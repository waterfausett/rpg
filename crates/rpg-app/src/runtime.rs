//! Background runtime: drains the event inbox through the engine, polls GitHub,
//! and hot-reloads rules, skills, quests and items. All `engine::process` calls happen on one thread.
use anyhow::Result;
use chrono::{DateTime, FixedOffset, Local, Offset, TimeZone, Utc};
use notify::{RecursiveMode, Watcher};
use rpg_core::config::Config;
use rpg_core::engine::{self, DropSource, Outcome};
use rpg_core::enrich::{self, FileAge};
use rpg_core::event::{Event, EventKind};
use rpg_core::config::LlmConfig;
use rpg_core::flavor::{ClaudeCli, TextGen};
use rpg_core::paths::Paths;
use rpg_core::rules::{self, Rules};
use rpg_core::{loot, quests};
use rpg_core::quests::state::{Offer, QuestStatus, QuestView};
use rpg_core::skills;
use rpg_core::store::Store;
use rpg_core::{github, inbox};
use std::io::Write;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Duration;
use tokio::sync::oneshot;
use crate::loot_cmd::{self, LootCmd, LootReply};

/// Fallback inbox scan interval, in case a filesystem notification is missed.
const TICK: Duration = Duration::from_secs(30);
/// Coalesce bursts of filesystem events (e.g. tmp write + rename) into one pass.
pub(crate) const DEBOUNCE: Duration = Duration::from_millis(250);
/// Max files per commit to look up ages for.
const FILE_AGE_CAP: usize = 50;
const BACKFILL_KEY: &str = "github_backfill_done";
const BACKFILL_PRS: u32 = 100;
const LIVE_PRS: u32 = 30;
/// Set once reviews have had their own backfill. Reviews used to come from GitHub's
/// contributions, which left many out (#74), so a backfill that already ran may lack them.
const REVIEWS_BACKFILL_KEY: &str = "github_reviews_backfill_done";
/// How long a quest past its deadline waits for the early GitHub poll.
const CHECK_CAP: chrono::Duration = chrono::Duration::seconds(30);
/// Grace beyond `offer_seconds` before a pending offer the overlay never answered is dropped
/// (its clock only starts once the banner is on screen).
const OFFER_GRACE_SECS: i64 = 300;
/// After a failed quest expiry, how long until it is tried again.
const EXPIRE_RETRY: chrono::Duration = chrono::Duration::seconds(60);

/// Shared app state. The presenter lives inside the overlay's `OutcomeSink` (Task 10).
#[derive(Clone)]
pub struct AppState {
    pub paths: Paths,
    pub store: Arc<Store>,
    pub rules: Arc<RwLock<Rules>>,
    pub cfg: Arc<RwLock<Config>>,
    /// Swapped live when the `llm` settings change; readers clone the inner `Arc` at use.
    pub gen: Arc<RwLock<Option<Arc<dyn TextGen>>>>,
}

/// Build the flavor generator for `llm`: `None` when disabled or `claude` is not installed.
pub fn make_gen(llm: &LlmConfig, paths: &Paths) -> Option<Arc<dyn TextGen>> {
    (llm.enabled && ClaudeCli::available())
        .then(|| Arc::new(ClaudeCli { model: llm.model.clone(), workdir: paths.data.join("llm-sandbox") }) as Arc<dyn TextGen>)
}

/// Receives processed batches. `away` is true for the startup batch (events
/// that arrived while the app was closed).
///
/// Sink methods may read `state.rules` themselves, so callers must not hold a rules guard
/// (clone with `read` or scope the guard) while calling one.
pub trait OutcomeSink: Send + Sync {
    fn present(&self, batch: Vec<(Event, Outcome)>, away: bool);
    /// Whether an offer could be shown right now (not in DND, quests on).
    fn offers_allowed(&self) -> bool;
    /// A new quest offer; answer it with `Runtime::answer_offer` or `Runtime::drop_offer`.
    fn quest_offer(&self, id: u64, offer: Offer);
    /// The active quest changed: accepted, progressed, checking GitHub, or resolved.
    fn quest_update(&self, view: QuestView);
    /// Offer `id` is no longer pending (quests turned off, or it went stale); stop showing it.
    fn quest_offer_withdrawn(&self, id: u64);
    /// Several summoned offers under one id, to pick from with `Runtime::pick_offer`. By
    /// default only the first is shown (answering `id` accepts it).
    fn quest_choice(&self, id: u64, offers: Vec<Offer>) {
        if let Some(first) = offers.into_iter().next() {
            self.quest_offer(id, first);
        }
    }
    /// Whether Do not disturb is on (a summon is refused under it).
    fn dnd(&self) -> bool {
        false
    }
    /// A loot command changed the bag: refresh what shows it (the pill's tools).
    fn inventory_changed(&self) {}
}

/// Append one line to `<data>/rpg.log`. Never fails.
pub fn log(paths: &Paths, msg: &str) {
    let _ = std::fs::create_dir_all(&paths.data);
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(paths.log()) {
        let _ = writeln!(f, "{} rpg-app: {}", Local::now().to_rfc3339(), msg.replace('\n', " "));
    }
}

pub(crate) fn read<T: Clone>(lock: &RwLock<T>) -> T {
    lock.read().unwrap_or_else(|p| p.into_inner()).clone()
}

/// Load achievement rules from `<config>/rules` and skills from `<config>/rules/skills`,
/// logging every bad file.
pub fn load_rules(paths: &Paths) -> Rules {
    let (mut rules, errors) = rules::load_dir(&paths.rules());
    for e in &errors {
        log(paths, &format!("rule {} skipped: {}", e.file.display(), e.message));
    }
    let (skills, errors) = skills::load_dir(&paths.skills());
    for e in &errors {
        log(paths, &format!("skill {} skipped: {}", e.file.display(), e.message));
    }
    rules.skills = skills;
    let (quests, errors) = quests::load_dir(&paths.quests());
    for e in &errors {
        log(paths, &format!("quest {} skipped: {}", e.file.display(), e.message));
    }
    rules.quests = quests;
    let (items, errors) = rpg_core::loot::load_dir(&paths.items(), &rules.skills);
    for e in &errors {
        log(paths, &format!("item {} skipped: {}", e.file.display(), e.message));
    }
    rules.items = items;
    rules
}

/// The local UTC offset in effect at `ts` (DST-aware per event).
pub fn local_offset(ts: chrono::DateTime<chrono::Utc>) -> FixedOffset {
    Local.from_utc_datetime(&ts.naive_utc()).offset().fix()
}

pub fn panic_message(p: &(dyn std::any::Any + Send)) -> String {
    p.downcast_ref::<&str>()
        .map(|s| s.to_string())
        .or_else(|| p.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "unknown panic".into())
}

type ProcessFn<'a> = &'a dyn Fn(&Store, &Rules, &Config, &Event, &[FileAge], FixedOffset) -> Result<Outcome>;

/// Drain the inbox in order, run each event through the engine, and delete each
/// processed file. A failing event is logged and moved to `bad/`; the rest still
/// run. Flavor text is rendered later, by the overlay, only for unlocks that get a banner.
pub fn process_inbox_once(state: &AppState) -> Result<Vec<(Event, Outcome)>> {
    process_inbox_with(state, &engine::process)
}

fn process_inbox_with(state: &AppState, process: ProcessFn) -> Result<Vec<(Event, Outcome)>> {
    let items = inbox::drain(&state.paths.inbox())?;
    if items.is_empty() {
        return Ok(vec![]);
    }
    // Snapshots, so a rules reload never waits on processing.
    let rules = read(&state.rules);
    let cfg = read(&state.cfg);
    let mut out = Vec::new();
    for (path, ev) in items {
        let tz = local_offset(ev.ts);
        let res = catch_unwind(AssertUnwindSafe(|| {
            let ages = file_ages(state, &ev);
            process(&state.store, &rules, &cfg, &ev, &ages, tz)
        }));
        let outcome = match res {
            Ok(Ok(o)) => o,
            Ok(Err(e)) => {
                log(&state.paths, &format!("event {} ({}) failed: {e:#}", ev.id, ev.kind.as_str()));
                quarantine(&state.paths, &path);
                continue;
            }
            Err(p) => {
                // The panic may have left the engine's transaction open.
                let _ = state.store.rollback_tx();
                log(&state.paths, &format!("event {} ({}) panicked: {}", ev.id, ev.kind.as_str(), panic_message(&*p)));
                quarantine(&state.paths, &path);
                continue;
            }
        };
        if let Err(e) = std::fs::remove_file(&path) {
            // Harmless if it lingers: the engine ignores already-recorded event ids.
            log(&state.paths, &format!("could not delete {}: {e}", path.display()));
        }
        out.push((ev, outcome));
    }
    Ok(out)
}

/// Move a failed inbox file to `bad/`. If even that fails, delete it so it is
/// not retried forever.
fn quarantine(paths: &Paths, file: &Path) {
    if let Err(e) = inbox::quarantine(&paths.inbox(), file) {
        log(paths, &format!("quarantine failed ({e:#}); deleting {}", file.display()));
        let _ = std::fs::remove_file(file);
    }
}

/// `(repo, hash, files)` for a commit event's file-age lookup.
fn commit_enrich_args(ev: &Event) -> Option<(PathBuf, String, Vec<String>)> {
    if ev.kind != EventKind::Commit {
        return None;
    }
    let repo = ev.data["repo_path"].as_str().or(ev.repo.as_deref())?;
    let hash = ev.data["hash"].as_str()?;
    let files = ev.data["files"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|f| f["path"].as_str().or(f.as_str()).map(String::from))
        .collect();
    Some((PathBuf::from(repo), hash.to_string(), files))
}

/// Enrichment is best-effort: on failure the event still counts, without ages.
fn file_ages(state: &AppState, ev: &Event) -> Vec<FileAge> {
    let Some((repo, hash, files)) = commit_enrich_args(ev) else { return vec![] };
    enrich::file_ages(&repo, &hash, &files, FILE_AGE_CAP).unwrap_or_else(|e| {
        log(&state.paths, &format!("file ages for {hash} in {} failed: {e:#}", repo.display()));
        vec![]
    })
}

enum Msg {
    /// Something changed in the inbox (or a poll wrote events).
    Wake,
    /// Set a meta key on the processing thread, outside any engine transaction.
    SetMeta(&'static str, String),
    /// A GitHub poll finished (its events, if any, are already in the inbox). It started after
    /// quest poke number `.0`, so it fetched after that poke was sent.
    Polled(u64),
    /// The user answered offer `id`: accept (`true`) or pass.
    Answer(u64, bool),
    /// The user picked quest `.1` from the several offered under choice `.0`.
    Pick(u64, String),
    /// Offer `id` went away unanswered (not a pass).
    DropOffer(u64),
    /// Tray "Quests" toggle.
    SetQuests(bool),
    /// At startup and after every config reload: fit the equipped charms to the slots the
    /// config allows (`[loot] slot_levels` and the `[levels]` curve).
    ReconcileSlots,
    /// A character sheet loot command, answered on the oneshot.
    Loot(LootCmd, oneshot::Sender<LootReply>),
    /// An overlay tool button: use the oldest bag row doing this effect (one of
    /// `view::TOOL_EFFECTS`), answered on the oneshot.
    UseTool(&'static str, oneshot::Sender<LootReply>),
}

/// How long `Runtime::loot` waits for the inbox thread.
const LOOT_TIMEOUT: Duration = Duration::from_secs(5);
/// The reply when the inbox thread doesn't answer in time (or is gone).
const BUSY: &str = "The app is busy. Try again.";

/// Handle to the inbox thread, for the overlay and tray. Managed by the Tauri app.
#[derive(Clone)]
pub struct Runtime {
    tx: Sender<Msg>,
    poll_wake: Sender<()>,
}

impl Runtime {
    /// Accept or pass offer `id`. Ignored unless `id` is the pending offer.
    pub fn answer_offer(&self, id: u64, accept: bool) {
        let _ = self.tx.send(Msg::Answer(id, accept));
    }

    /// Accept `quest_id` from the several offered under choice `id`. Ignored unless `id` is
    /// pending and `quest_id` is one of its offers.
    pub fn pick_offer(&self, id: u64, quest_id: String) {
        let _ = self.tx.send(Msg::Pick(id, quest_id));
    }

    /// Forget offer `id` without counting a pass.
    pub fn drop_offer(&self, id: u64) {
        let _ = self.tx.send(Msg::DropOffer(id));
    }

    /// The GitHub poller's wake sender: send on it after the `github` settings change.
    pub fn poll_wake(&self) -> Sender<()> {
        self.poll_wake.clone()
    }

    /// Turn quests on or off. Off cancels the active quest and withdraws an offer.
    pub fn set_quests_enabled(&self, on: bool) {
        let _ = self.tx.send(Msg::SetQuests(on));
    }

    /// At startup and after every config reload: unequip charms beyond the slots the config now
    /// allows (`[loot] slot_levels` and the `[levels]` curve set the count).
    pub fn reconcile_slots(&self) {
        let _ = self.tx.send(Msg::ReconcileSlots);
    }

    /// Run a loot command on the inbox thread and wait for its reply: `Failed` if it takes
    /// longer than 5 seconds or the thread is gone.
    pub async fn loot(&self, cmd: LootCmd) -> LootReply {
        let (tx, rx) = oneshot::channel();
        if self.tx.send(Msg::Loot(cmd, tx)).is_err() {
            return LootReply::Failed(BUSY.into());
        }
        match tokio::time::timeout(LOOT_TIMEOUT, rx).await {
            Ok(Ok(reply)) => reply,
            _ => LootReply::Failed(BUSY.into()),
        }
    }

    /// Use the oldest bag item doing `effect` (one of `view::TOOL_EFFECTS`) and wait for the
    /// reply, blocking this thread: `Failed` if it takes longer than 5 seconds or the thread is
    /// gone. Call it off the UI thread.
    pub fn use_tool(&self, effect: &'static str) -> LootReply {
        let (tx, mut rx) = oneshot::channel();
        if self.tx.send(Msg::UseTool(effect, tx)).is_err() {
            return LootReply::Failed(BUSY.into());
        }
        let deadline = std::time::Instant::now() + LOOT_TIMEOUT;
        loop {
            match rx.try_recv() {
                Ok(reply) => return reply,
                Err(oneshot::error::TryRecvError::Closed) => return LootReply::Failed(BUSY.into()),
                Err(oneshot::error::TryRecvError::Empty) if std::time::Instant::now() >= deadline => {
                    return LootReply::Failed(BUSY.into())
                }
                Err(oneshot::error::TryRecvError::Empty) => std::thread::sleep(Duration::from_millis(10)),
            }
        }
    }

    /// A runtime whose inbox thread only answers loot commands, with `f`.
    #[cfg(test)]
    pub(crate) fn with_handler(f: impl Fn(LootCmd) -> LootReply + Send + 'static) -> Runtime {
        let (tx, rx) = mpsc::channel();
        let (poll_wake, _) = mpsc::channel();
        std::thread::spawn(move || {
            for msg in rx {
                if let Msg::Loot(cmd, reply) = msg {
                    let _ = reply.send(f(cmd));
                }
            }
        });
        Runtime { tx, poll_wake }
    }
}

/// Quest bookkeeping owned by the inbox thread.
pub(crate) struct QuestRuntime {
    /// Quests on (starts from `[quests] enabled`; kept in step with it by the tray and settings).
    enabled: bool,
    next_id: u64,
    /// The offer waiting for an answer: id, offer, when it was raised.
    pending: Option<(u64, Offer, DateTime<Utc>)>,
    /// The offers of a pending choice (summoned several at once); empty otherwise.
    choices: Vec<Offer>,
    /// Row id of the quest that already had its deadline GitHub check.
    checked: Option<i64>,
    /// When the running GitHub check started.
    checking_since: Option<DateTime<Utc>>,
    /// The poke that started the running check: only a poll that began after it counts.
    check_poke: u64,
    /// A poll that began after `check_poke` has finished.
    polled: bool,
    /// Wake the GitHub poller now. Returns this poke's number (they count up from 1).
    poke: Box<dyn Fn() -> u64 + Send>,
    /// Expiry failed (error or panic): don't try again before this. Logged once per streak.
    expire_retry_at: Option<DateTime<Utc>>,
}

impl QuestRuntime {
    pub(crate) fn new(enabled: bool, poke: Box<dyn Fn() -> u64 + Send>) -> QuestRuntime {
        QuestRuntime {
            enabled,
            next_id: 0,
            pending: None,
            choices: Vec::new(),
            checked: None,
            checking_since: None,
            check_poke: 0,
            polled: false,
            poke,
            expire_retry_at: None,
        }
    }
}

/// Start the background threads: inbox processing (the only thread that calls
/// the engine), the GitHub poller, and the rules watcher.
pub fn spawn(state: AppState, sink: Arc<dyn OutcomeSink>) -> Runtime {
    let (tx, rx) = mpsc::channel::<Msg>();
    // The GitHub poller's wake channel: settings changes and quest pokes.
    let (poll_wake, poll_rx) = mpsc::channel::<()>();
    let poke_tx = poll_wake.clone();
    // Quest pokes, counted, so a deadline check can tell a poll that started after its poke
    // from one already running (which may have fetched before the deadline).
    let pokes = Arc::new(AtomicU64::new(0));
    let poke_count = pokes.clone();
    let cfg = read(&state.cfg);

    let wake = tx.clone();
    let inbox_watcher = watch(&state.paths, &state.paths.inbox(), move || {
        let _ = wake.send(Msg::Wake);
    });
    let st = state.clone();
    let mut quest = QuestRuntime::new(
        cfg.quests.enabled,
        Box::new(move || {
            let n = poke_count.fetch_add(1, Ordering::SeqCst) + 1;
            let _ = poke_tx.send(());
            n
        }),
    );
    std::thread::Builder::new()
        .name("rpg-inbox".into())
        .spawn(move || {
            let _keep = inbox_watcher;
            process_loop(&st, &*sink, &rx, &mut quest);
        })
        .expect("spawning inbox thread");

    // `gh` has no timeout, so polling lives on its own thread.
    // Always spawned: it idles while `github.enabled` is off, so enabling needs no restart.
    let st = state.clone();
    let ptx = tx.clone();
    std::thread::Builder::new()
        .name("rpg-github".into())
        .spawn(move || poll_loop(&st, &ptx, &poll_rx, &pokes))
        .expect("spawning github thread");

    let (rtx, rrx) = mpsc::channel::<()>();
    let stx = rtx.clone();
    let rtx2 = rtx.clone();
    let rules_watcher = watch(&state.paths, &state.paths.rules(), move || {
        let _ = rtx.send(());
    });
    let skills_watcher = watch(&state.paths, &state.paths.skills(), move || {
        let _ = stx.send(());
    });
    let qtx = rtx2.clone();
    let quests_watcher = watch(&state.paths, &state.paths.quests(), move || {
        let _ = qtx.send(());
    });
    let itx = rtx2;
    let items_watcher = watch(&state.paths, &state.paths.items(), move || {
        let _ = itx.send(());
    });
    std::thread::Builder::new()
        .name("rpg-rules".into())
        .spawn(move || {
            let _keep = (rules_watcher, skills_watcher, quests_watcher, items_watcher);
            while rrx.recv().is_ok() {
                std::thread::sleep(DEBOUNCE);
                while rrx.try_recv().is_ok() {}
                let rules = load_rules(&state.paths);
                log(
                    &state.paths,
                    &format!(
                        "rules reloaded: {} achievements, {} skills, {} quests, {} items",
                        rules.list.len(),
                        rules.skills.len(),
                        rules.quests.len(),
                        rules.items.len()
                    ),
                );
                *state.rules.write().unwrap_or_else(|p| p.into_inner()) = rules;
            }
        })
        .expect("spawning rules thread");
    Runtime { tx, poll_wake }
}

/// Watch `dir` (non-recursively), calling `on_change` for every notification.
/// Returns the watcher, which must be kept alive; `None` (logged) on failure.
fn watch(paths: &Paths, dir: &Path, on_change: impl Fn() + Send + 'static) -> Option<notify::RecommendedWatcher> {
    let res = notify::recommended_watcher(move |r: notify::Result<notify::Event>| {
        if r.is_ok() {
            on_change();
        }
    })
    .and_then(|mut w| w.watch(dir, RecursiveMode::NonRecursive).map(|_| w));
    match res {
        Ok(w) => Some(w),
        Err(e) => {
            log(paths, &format!("cannot watch {}: {e}", dir.display()));
            None
        }
    }
}

/// Call into the sink; a presenter bug must not kill the inbox thread.
pub(crate) fn guarded(state: &AppState, what: &str, f: impl FnOnce()) {
    if let Err(p) = catch_unwind(AssertUnwindSafe(f)) {
        log(&state.paths, &format!("{what} panicked: {}", panic_message(&*p)));
    }
}

/// Run a store write that may run user rules. A panic rolls back an open transaction (as
/// `process_inbox_with` does) and becomes an error, so the inbox thread survives it.
pub(crate) fn store_call<T>(state: &AppState, f: impl FnOnce() -> Result<T>) -> Result<T> {
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(r) => r,
        Err(p) => {
            // Harmless if no transaction was open.
            let _ = state.store.rollback_tx();
            Err(anyhow::anyhow!("panicked: {}", panic_message(&*p)))
        }
    }
}

/// Watch the directory holding `file`, calling `on_change` only for events that
/// mention `file`. Returns the watcher, which must be kept alive.
pub fn watch_file(paths: &Paths, file: &Path, on_change: impl Fn() + Send + 'static) -> Option<notify::RecommendedWatcher> {
    let dir = file.parent()?;
    let _ = std::fs::create_dir_all(dir);
    let name = file.file_name()?.to_os_string();
    let res = notify::recommended_watcher(move |r: notify::Result<notify::Event>| {
        if let Ok(ev) = r {
            if ev.paths.iter().any(|p| p.file_name() == Some(name.as_os_str())) {
                on_change();
            }
        }
    })
    .and_then(|mut w| w.watch(dir, RecursiveMode::NonRecursive).map(|_| w));
    match res {
        Ok(w) => Some(w),
        Err(e) => {
            log(paths, &format!("cannot watch {}: {e}", file.display()));
            None
        }
    }
}

/// Process the inbox and present the batch, then forward quest progress and, for a live
/// batch, maybe raise an offer.
fn run_once(state: &AppState, sink: &dyn OutcomeSink, away: bool, quest: &mut QuestRuntime) {
    match process_inbox_once(state) {
        Ok(batch) if !batch.is_empty() => {
            let updates: Vec<QuestView> = batch.iter().filter_map(|(_, o)| o.quest.clone()).collect();
            let events: Vec<Event> = if away { vec![] } else { batch.iter().map(|(e, _)| e.clone()).collect() };
            // Only live events drop loot: not the startup batch, nor anything older than the freshness window.
            let now = Utc::now();
            let sources: Vec<DropSource> = if away {
                vec![]
            } else {
                let cfg = read(&state.cfg);
                batch.iter().filter(|(e, _)| quests::state::is_fresh(e, &cfg, now)).flat_map(|(_, o)| o.drop_sources.clone()).collect()
            };
            guarded(state, "presenting a batch", || sink.present(batch, away));
            for view in updates {
                guarded(state, "quest update", || sink.quest_update(view));
            }
            // Never from the startup batch: those events happened while the app was closed.
            if !away {
                maybe_offer(state, sink, quest, &events, now);
                drop_loot(state, sink, &sources, now);
            }
        }
        Ok(_) => {}
        Err(e) => log(&state.paths, &format!("inbox drain failed: {e:#}")),
    }
    try_forced_summon(state, sink, quest, Utc::now());
}

/// Roll loot box drops for `sources` and present any that drop.
pub(crate) fn drop_loot(state: &AppState, sink: &dyn OutcomeSink, sources: &[DropSource], now: DateTime<Utc>) {
    if sources.is_empty() {
        return;
    }
    let cfg = read(&state.cfg);
    let tz = local_offset(now);
    // The rules guard covers the roll only: the sink may read `state.rules` itself.
    let rolled = {
        let rules = state.rules.read().unwrap_or_else(|p| p.into_inner());
        store_call(state, || loot::drops::roll_drops(&state.store, &rules, &cfg, sources, now, tz, &mut || fastrand::f64()))
    };
    match rolled {
        Ok(drops) if !drops.is_empty() => guarded(state, "presenting drops", || sink.present(drops, false)),
        Ok(_) => {}
        Err(e) => log(&state.paths, &format!("loot drop failed: {e:#}")),
    }
}

/// Offer the first quest one of `events` (in order) triggers, if an offer may be shown now.
fn maybe_offer(state: &AppState, sink: &dyn OutcomeSink, quest: &mut QuestRuntime, events: &[Event], now: DateTime<Utc>) {
    if !quest.enabled || quest.pending.is_some() || events.is_empty() || !sink.offers_allowed() {
        return;
    }
    let mut cfg = read(&state.cfg);
    // The session toggle, not the file, decides (they start equal).
    cfg.quests.enabled = true;
    let tz = local_offset(now);
    // The rules guard is released before raising: the sink may read `state.rules` itself.
    let found = {
        let rules = state.rules.read().unwrap_or_else(|p| p.into_inner());
        let mut found = None;
        for ev in events {
            match store_call(state, || quests::state::offer_for(&state.store, &rules.quests, &rules.items, &cfg, ev, now, tz, &mut || fastrand::f64())) {
                Ok(Some(offer)) => {
                    found = Some(offer);
                    break;
                }
                Ok(None) => {}
                Err(e) => log(&state.paths, &format!("quest offer for {} failed: {e:#}", ev.id)),
            }
        }
        found
    };
    if let Some(offer) = found {
        raise(state, sink, quest, offer, now);
    }
}

/// The sheet's view of the moment: the pending offer, the session's quest toggle, DND.
pub(crate) fn use_ctx(quest: &QuestRuntime, sink: &dyn OutcomeSink) -> loot::actions::UseCtx {
    loot::actions::UseCtx {
        offer_showing: quest.pending.is_some(),
        offer_quest: quest.pending.as_ref().map(|(_, o, _)| o.quest_id.clone()),
        quests_on: quest.enabled,
        dnd: sink.dnd(),
    }
}

/// The config with the session's quest toggle applied (the tray and settings keep them in step,
/// but the toggle decides).
pub(crate) fn session_cfg(state: &AppState, quests_on: bool) -> Config {
    let mut cfg = read(&state.cfg);
    cfg.quests.enabled = quests_on;
    cfg
}

/// Make `offer` the pending offer under a new id and send it to the sink.
fn raise(state: &AppState, sink: &dyn OutcomeSink, quest: &mut QuestRuntime, offer: Offer, now: DateTime<Utc>) {
    quest.next_id += 1;
    let id = quest.next_id;
    quest.pending = Some((id, offer.clone(), now));
    quest.choices.clear();
    guarded(state, "quest offer", || sink.quest_offer(id, offer));
}

/// Up to `n` summoned offers (`summon_offers`, with the session's quest toggle), leaving out
/// quest `exclude`. Stamps what it offers, so call it inside `store_call`.
fn summoned(state: &AppState, quests_on: bool, n: u32, exclude: Option<&str>, now: DateTime<Utc>) -> Result<Vec<Offer>> {
    let rules = state.rules.read().unwrap_or_else(|p| p.into_inner());
    let cfg = session_cfg(state, quests_on);
    let tz = local_offset(now);
    quests::state::summon_offers(&state.store, &rules.quests, &rules.items, &cfg, now, tz, n as usize, exclude, &mut || fastrand::f64())
}

/// A summon item's side: one offer is raised like any other; several go to `quest_choice`
/// under one id, to pick from (answering `true` accepts the first).
pub(crate) fn summon(state: &AppState, sink: &dyn OutcomeSink, quest: &mut QuestRuntime, n: u32, now: DateTime<Utc>) {
    let mut offers = match store_call(state, || summoned(state, quest.enabled, n, None, now)) {
        Ok(o) => o,
        Err(e) => {
            log(&state.paths, &format!("quest summon failed: {e:#}"));
            return;
        }
    };
    match offers.len() {
        0 => log(&state.paths, "quest summon found no quest"),
        1 => raise(state, sink, quest, offers.remove(0), now),
        _ => {
            quest.next_id += 1;
            let id = quest.next_id;
            quest.pending = Some((id, offers[0].clone(), now));
            quest.choices = offers.clone();
            guarded(state, "quest choice", || sink.quest_choice(id, offers));
        }
    }
}

/// A Reroll's side: withdraw the pending offer (not a pass) and raise another quest under a new
/// id. If no other quest can be offered, the pending one stays.
pub(crate) fn reroll(state: &AppState, sink: &dyn OutcomeSink, quest: &mut QuestRuntime, now: DateTime<Utc>) {
    let Some(current) = quest.pending.as_ref().map(|(_, o, _)| o.quest_id.clone()) else {
        log(&state.paths, "reroll with no pending offer; ignored");
        return;
    };
    let offer = match store_call(state, || summoned(state, quest.enabled, 1, Some(&current), now)) {
        Ok(mut o) if !o.is_empty() => o.remove(0),
        Ok(_) => {
            log(&state.paths, "reroll found no other quest; the offer stays");
            return;
        }
        Err(e) => {
            log(&state.paths, &format!("reroll failed: {e:#}"));
            return;
        }
    };
    quest.choices.clear();
    if let Some((old, _, _)) = quest.pending.take() {
        guarded(state, "quest offer withdrawal", || sink.quest_offer_withdrawn(old));
    }
    raise(state, sink, quest, offer, now);
}

/// Fire an armed curse `forced_summon` once it can be: quests on, no offer pending, no quest
/// active and the sink allowing offers. The armed row is consumed only when an offer is made.
/// Runs after every `run_once`, after every loot command and at startup.
pub(crate) fn try_forced_summon(state: &AppState, sink: &dyn OutcomeSink, quest: &mut QuestRuntime, now: DateTime<Utc>) {
    if !quest.enabled || quest.pending.is_some() {
        return;
    }
    match loot::effects::armed(&state.store, "forced_summon", true) {
        Ok(Some(_)) => {}
        Ok(None) => return,
        Err(e) => {
            log(&state.paths, &format!("reading the forced summon failed: {e:#}"));
            return;
        }
    }
    match state.store.active_quest() {
        Ok(None) => {}
        Ok(Some(_)) => return,
        Err(e) => {
            log(&state.paths, &format!("reading the active quest failed: {e:#}"));
            return;
        }
    }
    if !sink.offers_allowed() {
        return;
    }
    let res = store_call(state, || {
        let mut offers = summoned(state, quest.enabled, 1, None, now)?;
        if offers.is_empty() {
            return Ok(None);
        }
        loot::effects::consume_armed(&state.store, "forced_summon", true)?;
        Ok(Some(offers.remove(0)))
    });
    match res {
        Ok(Some(offer)) => {
            log(&state.paths, &format!("forced summon: offering {}", offer.quest_id));
            raise(state, sink, quest, offer, now);
        }
        Ok(None) => {}
        Err(e) => log(&state.paths, &format!("forced summon failed: {e:#}")),
    }
}

fn handle(state: &AppState, sink: &dyn OutcomeSink, quest: &mut QuestRuntime, msg: Msg, now: DateTime<Utc>) {
    match msg {
        Msg::Wake => {}
        Msg::SetMeta(k, v) => {
            if let Err(e) = state.store.meta_set(k, &v) {
                log(&state.paths, &format!("meta_set {k} failed: {e:#}"));
            }
        }
        Msg::Polled(seen) => {
            if quest.checking_since.is_some() && seen >= quest.check_poke {
                quest.polled = true;
            }
        }
        Msg::Answer(id, yes) => answer(state, sink, quest, id, yes, now),
        Msg::Pick(id, quest_id) => pick(state, sink, quest, id, &quest_id, now),
        Msg::DropOffer(id) => {
            if take_pending(quest, id).is_some() {
                log(&state.paths, &format!("quest offer {id} dropped unanswered"));
            }
        }
        Msg::SetQuests(on) => set_quests(state, sink, quest, on, now),
        Msg::ReconcileSlots => {
            let cfg = read(&state.cfg);
            match store_call(state, || loot::actions::reconcile_slots(&state.store, &cfg, now)) {
                Ok(off) if !off.is_empty() => log(&state.paths, &format!("charm slots shrank: unequipped rows {off:?}")),
                Ok(_) => {}
                Err(e) => log(&state.paths, &format!("reconciling charm slots failed: {e:#}")),
            }
        }
        Msg::Loot(cmd, reply) => {
            // The sheet already told the player it was busy: running it now would surprise them.
            if reply.is_closed() {
                log(&state.paths, &format!("loot command {cmd:?} skipped: its request timed out"));
                return;
            }
            let r = loot_cmd::run(state, sink, quest, cmd, loot_cmd::Origin::Sheet, now);
            let _ = reply.send(r);
        }
        Msg::UseTool(effect, reply) => {
            if reply.is_closed() {
                log(&state.paths, &format!("tool {effect} skipped: its request timed out"));
                return;
            }
            let rules = read(&state.rules);
            let r = match store_call(state, || loot::view::tool_row(&state.store, &rules, effect)) {
                Ok(Some(row)) => loot_cmd::run(state, sink, quest, LootCmd::Use { row, target: loot::actions::Target::None }, loot_cmd::Origin::Overlay, now),
                Ok(None) => LootReply::Refused(NO_TOOL.into()),
                Err(e) => {
                    log(&state.paths, &format!("finding a {effect} tool failed: {e:#}"));
                    LootReply::Failed(loot_cmd::FAILED.into())
                }
            };
            let _ = reply.send(r);
        }
    }
}

/// The reply to a tool button when the bag has none left.
const NO_TOOL: &str = "You don't have one.";

/// Take the pending offer if it is `id`.
fn take_pending(quest: &mut QuestRuntime, id: u64) -> Option<Offer> {
    let taken = pending_if(quest, id);
    if taken.is_some() {
        quest.choices.clear();
    }
    taken
}

fn pending_if(quest: &mut QuestRuntime, id: u64) -> Option<Offer> {
    match &quest.pending {
        Some((p, _, _)) if *p == id => quest.pending.take().map(|(_, o, _)| o),
        _ => None,
    }
}

fn answer(state: &AppState, sink: &dyn OutcomeSink, quest: &mut QuestRuntime, id: u64, yes: bool, now: DateTime<Utc>) {
    let Some(offer) = take_pending(quest, id) else {
        log(&state.paths, &format!("quest offer {id} answered but not pending; ignored"));
        return;
    };
    if yes {
        accept(state, sink, quest, offer, now);
    } else {
        pass(state, offer);
    }
}

/// Take the chosen offer of pending choice `id`. A wrong id or quest leaves the choice pending.
fn pick(state: &AppState, sink: &dyn OutcomeSink, quest: &mut QuestRuntime, id: u64, quest_id: &str, now: DateTime<Utc>) {
    let chosen = match &quest.pending {
        Some((p, _, _)) if *p == id => quest.choices.iter().find(|o| o.quest_id == quest_id).cloned(),
        _ => None,
    };
    let Some(offer) = chosen else {
        log(&state.paths, &format!("quest pick {quest_id} of {id} is not pending; ignored"));
        return;
    };
    quest.pending = None;
    quest.choices.clear();
    accept(state, sink, quest, offer, now);
}

fn pass(state: &AppState, offer: Offer) {
    let cfg = read(&state.cfg);
    let rules = state.rules.read().unwrap_or_else(|p| p.into_inner());
    match store_call(state, || quests::state::pass(&state.store, &cfg.quests, &rules.items)) {
        Ok(true) => log(&state.paths, &format!("quest {} passed; chain broken", offer.quest_id)),
        Ok(false) => {}
        Err(e) => log(&state.paths, &format!("quest pass failed: {e:#}")),
    }
}

fn accept(state: &AppState, sink: &dyn OutcomeSink, quest: &mut QuestRuntime, offer: Offer, now: DateTime<Utc>) {
    let cfg = read(&state.cfg);
    match state.store.active_quest() {
        Ok(None) => {}
        Ok(Some(row)) => {
            log(&state.paths, &format!("quest {} accepted while {} is active; ignored", offer.quest_id, row.quest_id));
            return;
        }
        Err(e) => {
            log(&state.paths, &format!("quest accept failed: {e:#}"));
            return;
        }
    }
    match store_call(state, || quests::state::accept(&state.store, &offer, now)) {
        Ok(view) => {
            quest.checked = None;
            quest.checking_since = None;
            let github = view.has_github_step;
            guarded(state, "quest update", || sink.quest_update(view));
            if github && cfg.github.enabled {
                (quest.poke)();
            }
        }
        Err(e) => log(&state.paths, &format!("quest accept failed: {e:#}")),
    }
}

fn set_quests(state: &AppState, sink: &dyn OutcomeSink, quest: &mut QuestRuntime, on: bool, now: DateTime<Utc>) {
    quest.enabled = on;
    if on {
        return;
    }
    quest.choices.clear();
    if let Some((id, _, _)) = quest.pending.take() {
        guarded(state, "quest offer withdrawal", || sink.quest_offer_withdrawn(id));
    }
    quest.checking_since = None;
    match store_call(state, || quests::state::cancel(&state.store, now)) {
        Ok(Some(view)) => guarded(state, "quest update", || sink.quest_update(view)),
        Ok(None) => {}
        Err(e) => log(&state.paths, &format!("quest cancel failed: {e:#}")),
    }
}

/// Whether a step is left that a GitHub poll could fill. The view doesn't say which steps
/// are GitHub kinds, so any unfilled step of a quest that has one counts.
fn github_step_left(view: &QuestView) -> bool {
    view.has_github_step && view.steps.iter().any(|s| s.have < s.need)
}

/// How long a pending offer may wait for an answer: its own `offer_seconds` (which counts the
/// `offer_time` charms equipped when it was made), plus a grace period.
fn offer_ttl(offer: &Offer) -> chrono::Duration {
    chrono::Duration::seconds(offer.offer_seconds as i64 + OFFER_GRACE_SECS)
}

/// Drop a stale pending offer, and resolve the active quest once its deadline has passed:
/// first one early GitHub poll if a GitHub step is left (`Checking`), then `expire_quest`.
pub(crate) fn deadline_check(state: &AppState, sink: &dyn OutcomeSink, quest: &mut QuestRuntime, now: DateTime<Utc>) {
    deadline_check_with(state, sink, quest, now, &engine::expire_quest)
}

type ExpireFn<'a> = &'a dyn Fn(&Store, &Rules, &Config, DateTime<Utc>, FixedOffset) -> Result<Option<(Event, Outcome, QuestView)>>;

fn deadline_check_with(state: &AppState, sink: &dyn OutcomeSink, quest: &mut QuestRuntime, now: DateTime<Utc>, expire: ExpireFn) {
    let cfg = read(&state.cfg);
    if let Some((id, offer, at)) = &quest.pending {
        if now - *at > offer_ttl(offer) {
            let id = *id;
            quest.pending = None;
            quest.choices.clear();
            log(&state.paths, &format!("quest offer {id} went stale; dropped"));
            guarded(state, "quest offer withdrawal", || sink.quest_offer_withdrawn(id));
        }
    }
    let view = match quests::state::active_view(&state.store) {
        Ok(Some(v)) => v,
        Ok(None) => {
            quest.checking_since = None;
            quest.expire_retry_at = None;
            return;
        }
        Err(e) => {
            log(&state.paths, &format!("reading the active quest failed: {e:#}"));
            return;
        }
    };
    if view.deadline >= now || quest.expire_retry_at.is_some_and(|t| now < t) {
        return;
    }
    if let Some(since) = quest.checking_since {
        if !quest.polled && now - since < CHECK_CAP {
            return;
        }
    } else if cfg.github.enabled && quest.checked != Some(view.row_id) && github_step_left(&view) {
        quest.checked = Some(view.row_id);
        quest.checking_since = Some(now);
        quest.polled = false;
        let checking = QuestView { status: QuestStatus::Checking, ..view };
        guarded(state, "quest update", || sink.quest_update(checking));
        quest.check_poke = (quest.poke)();
        return;
    }
    quest.checking_since = None;
    let rules = state.rules.read().unwrap_or_else(|p| p.into_inner());
    let res = store_call(state, || expire(&state.store, &rules, &cfg, now, local_offset(now)));
    drop(rules);
    match res {
        Ok(resolved) => {
            if quest.expire_retry_at.take().is_some() {
                log(&state.paths, "quest expiry recovered");
            }
            if let Some((ev, out, view)) = resolved {
                // Expiry happens now, so its unlocks are live and drop loot like a live batch's.
                let sources = out.drop_sources.clone();
                guarded(state, "quest update", || sink.quest_update(view));
                guarded(state, "presenting a batch", || sink.present(vec![(ev, out)], false));
                drop_loot(state, sink, &sources, now);
            }
        }
        Err(e) => {
            if quest.expire_retry_at.is_none() {
                log(&state.paths, &format!("quest expiry failed; retrying every minute until it works: {e:#}"));
            }
            quest.expire_retry_at = Some(now + EXPIRE_RETRY);
        }
    }
}

/// How long the inbox thread may sleep: `TICK`, or less if an offer goes stale, a deadline
/// passes or a GitHub check runs out sooner. At least a second, so a failing expiry can't spin.
fn next_wait(state: &AppState, quest: &QuestRuntime, now: DateTime<Utc>) -> Duration {
    let mut wait = chrono::Duration::from_std(TICK).expect("TICK fits");
    if let Some((_, offer, at)) = &quest.pending {
        wait = wait.min(*at + offer_ttl(offer) - now);
    }
    if let Some(since) = quest.checking_since {
        wait = wait.min(since + CHECK_CAP - now);
    } else if let Some(retry) = quest.expire_retry_at {
        wait = wait.min(retry - now);
    } else if let Ok(Some(row)) = state.store.active_quest() {
        wait = wait.min(row.deadline - now);
    }
    wait.to_std().unwrap_or(Duration::ZERO).max(Duration::from_secs(1))
}

/// The startup pass: the away batch (never offers), quests off from config ends an active
/// quest, a quest that ran out while the app was closed is resolved, and the active quest's
/// view is sent again for the overlay.
fn startup(state: &AppState, sink: &dyn OutcomeSink, quest: &mut QuestRuntime, now: DateTime<Utc>) {
    run_once(state, sink, true, quest);
    if !quest.enabled {
        set_quests(state, sink, quest, false, now);
    }
    deadline_check(state, sink, quest, now);
    if quest.checking_since.is_none() {
        match quests::state::active_view(&state.store) {
            Ok(Some(view)) => guarded(state, "quest update", || sink.quest_update(view)),
            Ok(None) => {}
            Err(e) => log(&state.paths, &format!("reading the active quest failed: {e:#}")),
        }
    }
    try_forced_summon(state, sink, quest, now);
}

fn process_loop(state: &AppState, sink: &dyn OutcomeSink, rx: &Receiver<Msg>, quest: &mut QuestRuntime) {
    startup(state, sink, quest, Utc::now());
    loop {
        match rx.recv_timeout(next_wait(state, quest, Utc::now())) {
            Ok(m) => handle(state, sink, quest, m, Utc::now()),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
        std::thread::sleep(DEBOUNCE);
        // Fold queued wakes into this one pass.
        while let Ok(m) = rx.try_recv() {
            handle(state, sink, quest, m, Utc::now());
        }
        run_once(state, sink, false, quest);
        deadline_check(state, sink, quest, Utc::now());
    }
}

/// One GitHub poll: fetch, parse, and write events into the inbox (the single
/// path into the engine). Backfill runs once, until `github_backfill_done` is set; it holds
/// the RFC 3339 time backfill completed, and live events from before then count as backfill.
/// Reviews fetch a backfill-sized batch once more, until `github_reviews_backfill_done` is set;
/// the reviews from before the backfill completed count as backfill like everything else.
fn poll_github(state: &AppState, tx: &Sender<Msg>) -> Result<usize> {
    let done = state.store.meta_get(BACKFILL_KEY)?;
    let backfill = done.is_none();
    let reviews_backfill = state.store.meta_get(REVIEWS_BACKFILL_KEY)?.is_none();
    let prs = if backfill { BACKFILL_PRS } else { LIVE_PRS };
    let json = github::fetch(prs, if backfill || reviews_backfill { BACKFILL_PRS } else { LIVE_PRS })?;
    let mut events = github::parse(&json, backfill)?;
    if let Some(raw) = done {
        let cutoff = github::parse_backfill_done(&raw).unwrap_or_else(|| {
            // Not a timestamp (older build): treat everything up to now as history from here on.
            let now = chrono::Utc::now();
            let _ = tx.send(Msg::SetMeta(BACKFILL_KEY, now.to_rfc3339()));
            now
        });
        github::mark_pre_backfill(&mut events, cutoff);
    }
    for ev in &events {
        inbox::write_event(&state.paths.inbox(), ev)?;
    }
    // Stored PR events never change after their first poll, so which PRs are still open is
    // kept apart: this poll's list replaces the last one (quests with `unless_open_pr`).
    let open = serde_json::to_string(&github::open_heads(&events))?;
    let _ = tx.send(Msg::SetMeta(github::OPEN_PRS_KEY, open));
    if backfill {
        let _ = tx.send(Msg::SetMeta(BACKFILL_KEY, chrono::Utc::now().to_rfc3339()));
    }
    if reviews_backfill {
        let _ = tx.send(Msg::SetMeta(REVIEWS_BACKFILL_KEY, chrono::Utc::now().to_rfc3339()));
    }
    let _ = tx.send(Msg::Wake);
    Ok(events.len())
}

/// How long a disabled poller sleeps between checks of `github.enabled` if never woken.
const IDLE: Duration = Duration::from_secs(60);

/// Poll every `poll_minutes` while `github.enabled`; idle otherwise. A send on `wake`
/// (settings changed, or a quest poke: accepted with a GitHub step, or at its deadline)
/// re-reads the settings and, if enabled, polls right away. Errors (no `gh`, logged out,
/// API errors) are logged once per failure streak and the poll is skipped until the next
/// interval. Every poll attempt, failed or not, sends `Polled` to the inbox thread, carrying
/// the quest poke count read just before the attempt began.
fn poll_loop(state: &AppState, tx: &Sender<Msg>, wake: &Receiver<()>, pokes: &AtomicU64) {
    poll_loop_with(state, wake, pokes, || poll_github(state, tx), |seen| {
        let _ = tx.send(Msg::Polled(seen));
    });
}

fn poll_loop_with(
    state: &AppState,
    wake: &Receiver<()>,
    pokes: &AtomicU64,
    mut poll: impl FnMut() -> Result<usize>,
    mut polled: impl FnMut(u64),
) {
    let mut failing = false;
    loop {
        let (enabled, minutes) = {
            let cfg = read(&state.cfg);
            (cfg.github.enabled, cfg.github.poll_minutes.max(1))
        };
        let wait = if enabled {
            let seen = pokes.load(Ordering::SeqCst);
            match poll() {
                Ok(n) => {
                    if failing {
                        log(&state.paths, &format!("github poll recovered ({n} events)"));
                    }
                    failing = false;
                }
                Err(e) => {
                    if !failing {
                        log(&state.paths, &format!("github poll failed; skipping until it recovers: {e:#}"));
                    }
                    failing = true;
                }
            }
            polled(seen);
            Duration::from_secs(minutes.saturating_mul(60))
        } else {
            IDLE
        };
        match wake.recv_timeout(wait) {
            // Fold wakes that piled up during the poll into this one.
            Ok(()) => while wake.try_recv().is_ok() {},
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use anyhow::anyhow;
    use rpg_core::event::{EventKind, Source};
    use rpg_core::inbox;
    use std::path::Path;
    use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
    use std::sync::Mutex;

    pub(crate) struct Fixture {
        _tmp: tempfile::TempDir,
        pub(crate) state: AppState,
    }

    pub(crate) fn fixture(rules: Rules, gen: Option<Arc<dyn TextGen>>) -> Fixture {
        let tmp = tempfile::tempdir().unwrap();
        let paths = Paths::from_home(Some(tmp.path().to_path_buf())).unwrap();
        std::fs::create_dir_all(paths.inbox()).unwrap();
        let state = AppState {
            paths,
            store: Arc::new(Store::open_in_memory().unwrap()),
            rules: Arc::new(RwLock::new(rules)),
            cfg: Arc::new(RwLock::new(Config::default())),
            gen: Arc::new(RwLock::new(gen)),
        };
        Fixture { _tmp: tmp, state }
    }

    fn push(n: u32) -> Event {
        Event::new(EventKind::Push, Source::Git, Some("r".into()), serde_json::json!({ "n": n }))
    }

    fn inbox_json_files(dir: &Path) -> Vec<String> {
        std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| p.is_file())
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect()
    }

    fn bad_files(dir: &Path) -> usize {
        let bad = dir.join("bad");
        if !bad.exists() {
            return 0;
        }
        std::fs::read_dir(bad).unwrap().count()
    }

    #[test]
    fn process_inbox_once_processes_in_order_and_deletes() {
        let f = fixture(Rules::default(), None);
        let inbox_dir = f.state.paths.inbox();
        let evs = [push(1), push(2), push(3)];
        for e in &evs {
            inbox::write_event(&inbox_dir, e).unwrap();
        }
        let out = process_inbox_once(&f.state).unwrap();
        assert_eq!(out.len(), 3);
        let ids: Vec<&str> = out.iter().map(|(e, _)| e.id.as_str()).collect();
        assert_eq!(ids, evs.iter().map(|e| e.id.as_str()).collect::<Vec<_>>());
        let totals: Vec<u64> = out.iter().map(|(_, o)| o.total_xp).collect();
        assert_eq!(totals, vec![25, 50, 75]);
        assert!(inbox_json_files(&inbox_dir).is_empty(), "inbox emptied");
        assert_eq!(bad_files(&inbox_dir), 0);
    }

    #[test]
    fn bad_event_moves_to_bad_and_continues() {
        let f = fixture(Rules::default(), None);
        let inbox_dir = f.state.paths.inbox();
        let (a, b, c) = (push(1), push(2), push(3));
        inbox::write_event(&inbox_dir, &a).unwrap();
        inbox::write_event(&inbox_dir, &b).unwrap();
        inbox::write_event(&inbox_dir, &c).unwrap();
        std::fs::write(inbox_dir.join("0-garbage.json"), "{not json").unwrap();
        let fail_id = b.id.clone();
        let process = move |s: &Store, r: &Rules, cfg: &Config, ev: &Event, fa: &[FileAge], tz: FixedOffset| {
            if ev.id == fail_id {
                return Err(anyhow!("engine exploded"));
            }
            engine::process(s, r, cfg, ev, fa, tz)
        };
        let out = process_inbox_with(&f.state, &process).unwrap();
        let ids: Vec<&str> = out.iter().map(|(e, _)| e.id.as_str()).collect();
        assert_eq!(ids, vec![a.id.as_str(), c.id.as_str()]);
        assert!(inbox_json_files(&inbox_dir).is_empty(), "inbox emptied");
        assert_eq!(bad_files(&inbox_dir), 2, "garbage file and failed event quarantined");
        let log = std::fs::read_to_string(f.state.paths.log()).unwrap();
        assert!(log.contains("engine exploded"), "failure logged: {log}");
    }

    #[test]
    fn panicking_event_rolls_back_and_continues() {
        let f = fixture(Rules::default(), None);
        let inbox_dir = f.state.paths.inbox();
        let (a, b, c) = (push(1), push(2), push(3));
        for e in [&a, &b, &c] {
            inbox::write_event(&inbox_dir, e).unwrap();
        }
        let fail_id = b.id.clone();
        let process = move |s: &Store, r: &Rules, cfg: &Config, ev: &Event, fa: &[FileAge], tz: FixedOffset| {
            if ev.id == fail_id {
                s.begin_tx().unwrap();
                s.add_xp(&ev.id, 1000, "leaked", None, ev.ts).unwrap();
                panic!("engine panicked");
            }
            engine::process(s, r, cfg, ev, fa, tz)
        };
        let out = process_inbox_with(&f.state, &process).unwrap();
        assert_eq!(out.len(), 2);
        assert_eq!(out[1].0.id, c.id);
        assert_eq!(out[1].1.total_xp, 50, "the panicked event's writes were rolled back");
        assert_eq!(f.state.store.total_xp().unwrap(), 50);
        assert_eq!(bad_files(&inbox_dir), 1);
    }

    struct PanicSink;
    impl OutcomeSink for PanicSink {
        fn present(&self, _batch: Vec<(Event, Outcome)>, _away: bool) {
            panic!("presenter bug");
        }
        fn offers_allowed(&self) -> bool {
            false
        }
        fn quest_offer(&self, _id: u64, _offer: Offer) {}
        fn quest_update(&self, _view: QuestView) {}
        fn quest_offer_withdrawn(&self, _id: u64) {}
    }

    /// Records what the runtime sends; `blocked` closes the offer gate, `dnd` reports DND on.
    #[derive(Default)]
    pub(crate) struct RecSink {
        pub(crate) blocked: bool,
        pub(crate) dnd: bool,
        pub(crate) offers: Mutex<Vec<(u64, String)>>,
        /// `can_pass` of each offer, in the same order.
        pub(crate) can_pass: Mutex<Vec<bool>>,
        pub(crate) choices: Mutex<Vec<(u64, Vec<String>)>>,
        pub(crate) updates: Mutex<Vec<QuestStatus>>,
        pub(crate) withdrawn: Mutex<Vec<u64>>,
        pub(crate) presented: Mutex<Vec<(usize, bool)>>,
        /// The rule keys of every presented unlock.
        pub(crate) unlocked: Mutex<Vec<String>>,
        /// How many times the bag changed (`inventory_changed`).
        pub(crate) inv_changed: AtomicUsize,
        /// How many `curse_revealed` loot events were presented (each would be a CURSED banner).
        pub(crate) curse_banners: AtomicUsize,
    }
    impl OutcomeSink for RecSink {
        fn inventory_changed(&self) {
            self.inv_changed.fetch_add(1, SeqCst);
        }
        fn present(&self, batch: Vec<(Event, Outcome)>, away: bool) {
            self.presented.lock().unwrap().push((batch.len(), away));
            let curses = batch.iter().flat_map(|(_, o)| &o.loot_events).filter(|e| e.kind == EventKind::CurseRevealed).count();
            self.curse_banners.fetch_add(curses, SeqCst);
            let keys = batch.iter().flat_map(|(_, o)| o.unlocks.iter().map(|u| u.rule_id.clone()));
            self.unlocked.lock().unwrap().extend(keys);
        }
        fn dnd(&self) -> bool {
            self.dnd
        }
        fn quest_choice(&self, id: u64, offers: Vec<Offer>) {
            self.choices.lock().unwrap().push((id, offers.into_iter().map(|o| o.quest_id).collect()));
        }
        fn offers_allowed(&self) -> bool {
            !self.blocked
        }
        fn quest_offer(&self, id: u64, offer: Offer) {
            self.can_pass.lock().unwrap().push(offer.can_pass);
            self.offers.lock().unwrap().push((id, offer.quest_id));
        }
        fn quest_update(&self, view: QuestView) {
            self.updates.lock().unwrap().push(view.status);
        }
        fn quest_offer_withdrawn(&self, id: u64) {
            self.withdrawn.lock().unwrap().push(id);
        }
    }
    impl RecSink {
        pub(crate) fn offers(&self) -> Vec<(u64, String)> {
            self.offers.lock().unwrap().clone()
        }
        pub(crate) fn updates(&self) -> Vec<QuestStatus> {
            self.updates.lock().unwrap().clone()
        }
    }

    const QUEST: &str = r#"
id = "sure_thing"
name = "Sure Thing"
tier = "bronze"
trigger = ["commit"]
chance = 1.0
cooldown_hours = 0
minutes = 1
steps = [{ kind = "commit", count = 3 }]
fallback = "Commit more."
"#;
    const COMMIT_STEP: &str = r#"steps = [{ kind = "commit", count = 3 }]"#;

    /// A fixture with one quest (`chance = 1.0`, no cooldowns), its steps replaced by `steps`.
    pub(crate) fn quest_fixture_with(steps: &str) -> Fixture {
        let rules = Rules { quests: vec![rpg_core::quests::parse_quest(&QUEST.replace(COMMIT_STEP, steps)).unwrap()], ..Rules::default() };
        let f = fixture(rules, None);
        f.state.cfg.write().unwrap().quests.min_gap_minutes = 0;
        f
    }

    pub(crate) fn quest_fixture() -> Fixture {
        quest_fixture_with(COMMIT_STEP)
    }

    pub(crate) fn commit() -> Event {
        Event::new(EventKind::Commit, Source::Git, Some("C:/repo".into()), serde_json::json!({ "lines": 10 }))
    }

    pub(crate) fn quiet() -> QuestRuntime {
        QuestRuntime::new(true, Box::new(|| 0))
    }

    fn counting() -> (QuestRuntime, Arc<AtomicUsize>) {
        let pokes = Arc::new(AtomicUsize::new(0));
        let p = pokes.clone();
        let q = QuestRuntime::new(true, Box::new(move || p.fetch_add(1, SeqCst) as u64 + 1));
        (q, pokes)
    }

    /// Write a commit to the inbox and run one live pass.
    pub(crate) fn live_commit(f: &Fixture, sink: &RecSink, q: &mut QuestRuntime) {
        inbox::write_event(&f.state.paths.inbox(), &commit()).unwrap();
        run_once(&f.state, sink, false, q);
    }

    pub(crate) fn passes(f: &Fixture) -> u32 {
        quests::state::chain(&f.state.store).unwrap().passes
    }

    /// Add the item defined by `toml` to the fixture's rules.
    pub(crate) fn add_item(f: &Fixture, toml: &str) {
        f.state.rules.write().unwrap().items.push(loot::parse_item(toml).unwrap());
    }

    /// Add a copy of the fixture's quest under `id`.
    pub(crate) fn add_quest(f: &Fixture, id: &str) {
        let def = rpg_core::quests::parse_quest(&QUEST.replace("sure_thing", id)).unwrap();
        f.state.rules.write().unwrap().quests.push(def);
    }

    /// Store a commit from a minute ago through the engine, raising no offer: something to summon
    /// a quest for. (Summons look at events before `now`, so one stamped this millisecond can miss.)
    pub(crate) fn stored_commit(f: &Fixture) {
        let rules = read(&f.state.rules);
        let mut ev = commit();
        ev.ts = Utc::now() - chrono::Duration::minutes(1);
        engine::process(&f.state.store, &rules, &Config::default(), &ev, &[], local_offset(ev.ts)).unwrap();
    }

    /// Raise an offer with a live commit and accept it.
    pub(crate) fn start_quest(f: &Fixture, sink: &RecSink, q: &mut QuestRuntime) {
        live_commit(f, sink, q);
        let id = sink.offers().last().expect("an offer").0;
        handle(&f.state, sink, q, Msg::Answer(id, true), Utc::now());
        assert!(quests::state::active_view(&f.state.store).unwrap().is_some(), "quest accepted");
    }

    const HORN: &str = include_str!("../../rpg-core/assets/items/summoning_horn.toml");
    const CROSSROADS: &str = include_str!("../../rpg-core/assets/items/crossroads_horn.toml");
    const REROLL: &str = include_str!("../../rpg-core/assets/items/reroll_die.toml");
    const JINXED: &str = include_str!("../../rpg-core/assets/items/jinxed_horn.toml");

    fn use_row(f: &Fixture, sink: &RecSink, q: &mut QuestRuntime, row: i64) -> LootReply {
        loot_cmd::run(&f.state, sink, q, LootCmd::Use { row, target: loot::actions::Target::None }, loot_cmd::Origin::Sheet, Utc::now())
    }

    #[test]
    fn summon_raises_offer() {
        let f = quest_fixture();
        add_item(&f, HORN);
        stored_commit(&f);
        let sink = RecSink::default();
        let mut q = quiet();
        let row = f.state.store.insert_item("summoning_horn", Utc::now()).unwrap();
        let r = use_row(&f, &sink, &mut q, row);
        assert!(matches!(r, LootReply::Ok(_)), "{r:?}");
        let offers = sink.offers();
        assert_eq!(offers.len(), 1, "{offers:?}");
        assert_eq!(offers[0].1, "sure_thing");
        assert_eq!(q.pending.as_ref().map(|p| p.0), Some(offers[0].0));
        let again = f.state.store.insert_item("summoning_horn", Utc::now()).unwrap();
        assert_eq!(use_row(&f, &sink, &mut q, again), LootReply::Refused(loot::ON_OFFER.into()));
    }

    #[test]
    fn summon_choice_uses_quest_choice() {
        let f = quest_fixture();
        add_quest(&f, "second");
        add_quest(&f, "third");
        add_item(&f, CROSSROADS);
        stored_commit(&f);
        let sink = RecSink::default();
        let mut q = quiet();
        let row = f.state.store.insert_item("crossroads_horn", Utc::now()).unwrap();
        let r = use_row(&f, &sink, &mut q, row);
        assert!(matches!(r, LootReply::Ok(_)), "{r:?}");
        assert!(sink.offers().is_empty(), "not raised as a single offer");
        let choices = sink.choices.lock().unwrap().clone();
        assert_eq!(choices.len(), 1);
        let (id, ids) = &choices[0];
        let mut sorted = ids.clone();
        sorted.sort();
        assert_eq!(sorted, ["second", "sure_thing", "third"]);
        // Answering `true` still accepts the first.
        handle(&f.state, &sink, &mut q, Msg::Answer(*id, true), Utc::now());
        assert_eq!(sink.updates(), vec![QuestStatus::Active]);
        assert_eq!(f.state.store.active_quest().unwrap().unwrap().quest_id, ids[0]);
    }

    /// Summon three quests with a crossroads horn; returns the choice's id and quest ids.
    fn crossroads(f: &Fixture, sink: &RecSink, q: &mut QuestRuntime) -> (u64, Vec<String>) {
        add_quest(f, "second");
        add_quest(f, "third");
        add_item(f, CROSSROADS);
        stored_commit(f);
        let row = f.state.store.insert_item("crossroads_horn", Utc::now()).unwrap();
        let r = use_row(f, sink, q, row);
        assert!(matches!(r, LootReply::Ok(_)), "{r:?}");
        sink.choices.lock().unwrap()[0].clone()
    }

    #[test]
    fn pick_accepts_the_chosen_quest() {
        let f = quest_fixture();
        let sink = RecSink::default();
        let mut q = quiet();
        let (id, ids) = crossroads(&f, &sink, &mut q);
        assert_eq!(q.choices.len(), 3);
        handle(&f.state, &sink, &mut q, Msg::Pick(id, ids[2].clone()), Utc::now());
        assert_eq!(f.state.store.active_quest().unwrap().unwrap().quest_id, ids[2]);
        assert!(q.pending.is_none() && q.choices.is_empty());
    }

    #[test]
    fn pick_of_unknown_quest_is_ignored() {
        let f = quest_fixture();
        let sink = RecSink::default();
        let mut q = quiet();
        let (id, _) = crossroads(&f, &sink, &mut q);
        handle(&f.state, &sink, &mut q, Msg::Pick(id, "nope".into()), Utc::now());
        assert!(f.state.store.active_quest().unwrap().is_none());
        assert_eq!(q.pending.as_ref().map(|p| p.0), Some(id));
        assert_eq!(q.choices.len(), 3);
    }

    #[test]
    fn pick_after_answer_is_ignored() {
        let f = quest_fixture();
        let sink = RecSink::default();
        let mut q = quiet();
        let (id, ids) = crossroads(&f, &sink, &mut q);
        handle(&f.state, &sink, &mut q, Msg::Answer(id, false), Utc::now());
        handle(&f.state, &sink, &mut q, Msg::Pick(id, ids[1].clone()), Utc::now());
        assert!(f.state.store.active_quest().unwrap().is_none());
    }

    #[test]
    fn pass_on_choice_counts_one_pass() {
        let f = quest_fixture();
        let sink = RecSink::default();
        let mut q = quiet();
        add_item(&f, include_str!("../../rpg-core/assets/items/hex_of_the_hasty_hand.toml"));
        let hex = loot::parse_item(include_str!("../../rpg-core/assets/items/hex_of_the_hasty_hand.toml")).unwrap();
        let row = f.state.store.insert_item("hex_of_the_hasty_hand", Utc::now()).unwrap();
        for e in &hex.curse {
            loot::effects::start(&f.state.store, row, "hex_of_the_hasty_hand", e, true, Utc::now()).unwrap();
        }
        assert!(loot::effects::armed(&f.state.store, "no_pass", true).unwrap().is_some());
        let (id, _) = crossroads(&f, &sink, &mut q);
        let before = passes(&f);
        handle(&f.state, &sink, &mut q, Msg::Answer(id, false), Utc::now());
        assert_eq!(passes(&f), before + 1);
        assert!(loot::effects::armed(&f.state.store, "no_pass", true).unwrap().is_none());
        assert!(q.choices.is_empty());
    }

    #[test]
    fn reroll_replaces_pending_without_pass() {
        let f = quest_fixture();
        add_quest(&f, "other");
        add_item(&f, REROLL);
        stored_commit(&f);
        let sink = RecSink::default();
        let mut q = quiet();
        live_commit(&f, &sink, &mut q);
        let (old, old_quest) = sink.offers()[0].clone();
        let row = f.state.store.insert_item("reroll_die", Utc::now()).unwrap();
        let r = use_row(&f, &sink, &mut q, row);
        assert!(matches!(r, LootReply::Ok(_)), "{r:?}");
        assert_eq!(*sink.withdrawn.lock().unwrap(), vec![old]);
        let offers = sink.offers();
        assert_eq!(offers.len(), 2, "{offers:?}");
        let (new, new_quest) = &offers[1];
        assert_ne!(*new, old);
        assert_ne!(*new_quest, old_quest);
        assert_eq!(q.pending.as_ref().map(|p| p.0), Some(*new));
        assert_eq!(passes(&f), 0, "a reroll is not a pass");
    }

    #[test]
    fn jinxed_horn_offer_cannot_be_passed() {
        let f = quest_fixture();
        add_item(&f, JINXED);
        let sink = RecSink::default();
        let mut q = quiet();
        f.state.store.mark_known("item", "jinxed_horn", Utc::now()).unwrap();
        let row = f.state.store.insert_item("jinxed_horn", Utc::now()).unwrap();
        stored_commit(&f);
        let LootReply::Ok(_) = use_row(&f, &sink, &mut q, row) else { panic!("jinxed horn refused") };
        assert_eq!(sink.offers().len(), 1);
        assert_eq!(*sink.can_pass.lock().unwrap(), vec![false]);
    }

    #[test]
    fn forced_summon_fires_once_when_possible() {
        let f = quest_fixture();
        add_item(&f, HORN);
        add_item(&f, JINXED);
        let sink = RecSink::default();
        let mut q = quiet();
        start_quest(&f, &sink, &mut q);
        // Known, so it's checked as itself: an unknown one would be refused like a real horn
        // during a quest.
        f.state.store.mark_known("item", "jinxed_horn", Utc::now()).unwrap();
        let row = f.state.store.insert_item("jinxed_horn", Utc::now()).unwrap();
        let LootReply::Ok(v) = use_row(&f, &sink, &mut q, row) else { panic!("jinxed horn refused") };
        assert_eq!(v["curse"]["face"]["name"], "Jinxed Horn");
        assert!(loot::effects::armed(&f.state.store, "forced_summon", true).unwrap().is_some());
        try_forced_summon(&f.state, &sink, &mut q, Utc::now());
        assert_eq!(sink.offers().len(), 1, "a quest is active: nothing yet");
        let late = Utc::now() + chrono::Duration::minutes(2);
        deadline_check(&f.state, &sink, &mut q, late);
        assert_eq!(sink.updates().last(), Some(&QuestStatus::Failed));
        try_forced_summon(&f.state, &sink, &mut q, late);
        assert_eq!(sink.offers().len(), 2, "fired once the quest resolved");
        assert!(loot::effects::armed(&f.state.store, "forced_summon", true).unwrap().is_none(), "consumed");
        q.pending = None;
        try_forced_summon(&f.state, &sink, &mut q, late);
        assert_eq!(sink.offers().len(), 2, "fires only once");
    }

    const WARD: &str = include_str!("../../rpg-core/assets/items/ward_of_the_chain.toml");

    /// Send `Msg::UseTool(effect)` through `handle` and take its reply.
    fn use_tool_msg(f: &Fixture, sink: &RecSink, q: &mut QuestRuntime, effect: &'static str) -> LootReply {
        let (tx, mut rx) = oneshot::channel();
        handle(&f.state, sink, q, Msg::UseTool(effect, tx), Utc::now());
        rx.try_recv().expect("a reply")
    }

    fn in_bag(f: &Fixture, row: i64) -> bool {
        f.state.store.item_row(row).unwrap().unwrap().state == loot::ItemState::Bag
    }

    #[test]
    fn use_tool_uses_the_oldest_matching_row() {
        let f = quest_fixture();
        add_item(&f, WARD);
        let sink = RecSink::default();
        let mut q = quiet();
        let first = f.state.store.insert_item("ward_of_the_chain", Utc::now()).unwrap();
        let second = f.state.store.insert_item("ward_of_the_chain", Utc::now()).unwrap();
        let r = use_tool_msg(&f, &sink, &mut q, "chain_ward");
        assert!(matches!(r, LootReply::Ok(_)), "{r:?}");
        assert!(!in_bag(&f, first), "the oldest was used");
        assert!(in_bag(&f, second));
    }

    #[test]
    fn reroll_tool_without_offer_is_refused_and_keeps_item() {
        let f = quest_fixture();
        add_item(&f, REROLL);
        let sink = RecSink::default();
        let mut q = quiet();
        let row = f.state.store.insert_item("reroll_die", Utc::now()).unwrap();
        assert!(matches!(use_tool_msg(&f, &sink, &mut q, "reroll"), LootReply::Refused(_)));
        assert!(in_bag(&f, row));
    }

    #[test]
    fn use_tool_without_item_is_refused() {
        let f = quest_fixture();
        add_item(&f, WARD);
        let r = use_tool_msg(&f, &RecSink::default(), &mut quiet(), "chain_ward");
        assert_eq!(r, LootReply::Refused("You don't have one.".into()));
    }

    #[test]
    fn timed_out_tool_is_skipped() {
        let f = quest_fixture();
        add_item(&f, WARD);
        let row = f.state.store.insert_item("ward_of_the_chain", Utc::now()).unwrap();
        let (tx, rx) = oneshot::channel();
        drop(rx);
        handle(&f.state, &RecSink::default(), &mut quiet(), Msg::UseTool("chain_ward", tx), Utc::now());
        assert!(in_bag(&f, row), "nothing used");
    }

    #[test]
    fn use_tool_fails_when_runtime_gone() {
        let (tx, rx) = mpsc::channel();
        let (poll_wake, _poll_rx) = mpsc::channel();
        drop(rx);
        let rt = Runtime { tx, poll_wake };
        assert_eq!(rt.use_tool("reroll"), LootReply::Failed(BUSY.into()));
    }

    #[test]
    fn timed_out_loot_command_is_skipped() {
        let f = quest_fixture();
        add_item(&f, include_str!("../../rpg-core/assets/items/tonic_of_focus.toml"));
        let row = f.state.store.insert_item("tonic_of_focus", Utc::now()).unwrap();
        let (tx, rx) = oneshot::channel();
        drop(rx); // the sheet gave up waiting and said "busy"
        let cmd = LootCmd::Use { row, target: loot::actions::Target::None };
        handle(&f.state, &RecSink::default(), &mut quiet(), Msg::Loot(cmd, tx), Utc::now());
        assert_eq!(f.state.store.item_row(row).unwrap().unwrap().state, loot::ItemState::Bag, "nothing used");
        let log = std::fs::read_to_string(f.state.paths.log()).unwrap();
        assert!(log.contains("timed out"), "the skip is logged: {log}");
    }

    #[tokio::test]
    async fn loot_times_out_when_runtime_gone() {
        let (tx, rx) = mpsc::channel();
        let (poll_wake, _poll_rx) = mpsc::channel();
        drop(rx);
        let rt = Runtime { tx, poll_wake };
        let start = std::time::Instant::now();
        assert_eq!(rt.loot(LootCmd::Inventory).await, LootReply::Failed(BUSY.into()));
        assert!(start.elapsed() < Duration::from_secs(5));
    }

    #[tokio::test(start_paused = true)]
    async fn loot_times_out_when_runtime_never_answers() {
        let (tx, _rx) = mpsc::channel();
        let (poll_wake, _poll_rx) = mpsc::channel();
        let rt = Runtime { tx, poll_wake };
        let start = tokio::time::Instant::now();
        assert_eq!(rt.loot(LootCmd::Inventory).await, LootReply::Failed(BUSY.into()));
        assert!(start.elapsed() >= LOOT_TIMEOUT);
    }

    #[test]
    fn live_event_raises_one_offer() {
        let f = quest_fixture();
        let sink = RecSink::default();
        let mut q = quiet();
        live_commit(&f, &sink, &mut q);
        let offers = sink.offers();
        assert_eq!(offers.len(), 1, "{offers:?}");
        assert_eq!(offers[0].1, "sure_thing");
        live_commit(&f, &sink, &mut q);
        assert_eq!(sink.offers().len(), 1, "no second offer while one is pending");
    }

    #[test]
    fn away_batch_and_stale_events_drop_nothing() {
        let gold = rpg_core::rules::parse_rule(
            "id = \"g\"\nname = \"G\"\ntier = \"gold\"\nxp = 1\nfallback = \"f\"\nrepeatable = true\ntrigger = [\"commit\"]\n",
        )
        .unwrap();
        let f = fixture(Rules { list: vec![gold], ..Rules::default() }, None);
        f.state.cfg.write().unwrap().loot.achievement_drop.gold = 1.0;
        let sink = RecSink::default();
        let mut q = QuestRuntime::new(false, Box::new(|| 0));
        let boxes = || f.state.store.unopened_boxes().unwrap().len();
        let run = |ev: Event, away: bool, q: &mut QuestRuntime| {
            inbox::write_event(&f.state.paths.inbox(), &ev).unwrap();
            run_once(&f.state, &sink, away, q);
        };
        run(commit(), true, &mut q);
        assert_eq!(boxes(), 0, "the startup batch drops nothing");
        let mut backfill = commit();
        backfill.backfill = true;
        run(backfill, false, &mut q);
        assert_eq!(boxes(), 0, "backfill drops nothing");
        let mut stale = commit();
        stale.ts = Utc::now() - chrono::Duration::minutes(6);
        run(stale, false, &mut q);
        assert_eq!(boxes(), 0, "an event 6 minutes old drops nothing");
        let before = sink.presented.lock().unwrap().len();
        run(commit(), false, &mut q);
        assert_eq!(boxes(), 1, "a fresh event drops a box");
        assert_eq!(sink.presented.lock().unwrap().len(), before + 2, "the batch, then the drop");
        assert_eq!(sink.presented.lock().unwrap().last(), Some(&(1, false)));
    }

    #[test]
    fn away_batch_never_offers() {
        let f = quest_fixture();
        let sink = RecSink::default();
        let mut q = quiet();
        inbox::write_event(&f.state.paths.inbox(), &commit()).unwrap();
        run_once(&f.state, &sink, true, &mut q);
        assert_eq!(*sink.presented.lock().unwrap(), vec![(1, true)]);
        assert!(sink.offers().is_empty());
        assert!(q.pending.is_none());
    }

    #[test]
    fn offers_respect_sink_gate() {
        let f = quest_fixture();
        let sink = RecSink { blocked: true, ..RecSink::default() };
        let mut q = quiet();
        live_commit(&f, &sink, &mut q);
        assert!(sink.offers().is_empty());
        // Quests toggled off: no offer either.
        let sink = RecSink::default();
        let mut q = QuestRuntime::new(false, Box::new(|| 0));
        live_commit(&f, &sink, &mut q);
        assert!(sink.offers().is_empty());
    }

    #[test]
    fn config_reload_reconciles_charm_slots() {
        let f = fixture(Rules::default(), None);
        f.state.store.add_xp("e", 8000, "test", None, Utc::now()).unwrap();
        let t = Utc::now();
        let a = f.state.store.insert_item("a", t).unwrap();
        let b = f.state.store.insert_item("b", t).unwrap();
        f.state.store.set_item_state(a, loot::ItemState::Equipped, Some(1), t).unwrap();
        f.state.store.set_item_state(b, loot::ItemState::Equipped, Some(2), t + chrono::Duration::seconds(1)).unwrap();
        let sink = RecSink::default();
        let mut q = quiet();
        handle(&f.state, &sink, &mut q, Msg::ReconcileSlots, Utc::now());
        assert_eq!(f.state.store.items_in(loot::ItemState::Equipped).unwrap().len(), 2, "level 5 has two slots");
        f.state.cfg.write().unwrap().loot.slot_levels = vec![1, 10];
        handle(&f.state, &sink, &mut q, Msg::ReconcileSlots, Utc::now());
        let worn: Vec<i64> = f.state.store.items_in(loot::ItemState::Equipped).unwrap().iter().map(|r| r.id).collect();
        assert_eq!(worn, [a], "the newest one came off");
        let log = std::fs::read_to_string(f.state.paths.log()).unwrap();
        assert!(log.contains("charm slots shrank"), "{log}");
    }

    #[test]
    fn level_curve_edit_reconciles_charm_slots() {
        let f = fixture(Rules::default(), None);
        f.state.store.add_xp("e", 8000, "test", None, Utc::now()).unwrap();
        let t = Utc::now();
        let a = f.state.store.insert_item("a", t).unwrap();
        let b = f.state.store.insert_item("b", t).unwrap();
        f.state.store.set_item_state(a, loot::ItemState::Equipped, Some(1), t).unwrap();
        f.state.store.set_item_state(b, loot::ItemState::Equipped, Some(2), t + chrono::Duration::seconds(1)).unwrap();
        let sink = RecSink::default();
        let mut q = quiet();
        // A steeper curve: 8000 exp is now below level 5, so one slot.
        f.state.cfg.write().unwrap().levels.base = 2000.0;
        handle(&f.state, &sink, &mut q, Msg::ReconcileSlots, Utc::now());
        let worn: Vec<i64> = f.state.store.items_in(loot::ItemState::Equipped).unwrap().iter().map(|r| r.id).collect();
        assert_eq!(worn, [a], "the newest one came off");
    }

    #[test]
    fn accept_then_expire_reports_failed() {
        let f = quest_fixture();
        let sink = RecSink::default();
        let (mut q, pokes) = counting();
        live_commit(&f, &sink, &mut q);
        let id = sink.offers()[0].0;
        handle(&f.state, &sink, &mut q, Msg::Answer(id, true), Utc::now());
        assert_eq!(sink.updates(), vec![QuestStatus::Active]);
        assert_eq!(pokes.load(SeqCst), 0, "no GitHub step, no poll");
        deadline_check(&f.state, &sink, &mut q, Utc::now());
        assert_eq!(sink.updates(), vec![QuestStatus::Active], "not due yet");
        // Two minutes later the one-minute quest has run out.
        deadline_check(&f.state, &sink, &mut q, Utc::now() + chrono::Duration::minutes(2));
        assert_eq!(sink.updates(), vec![QuestStatus::Active, QuestStatus::Failed]);
        assert!(quests::state::active_view(&f.state.store).unwrap().is_none());
        assert_eq!(sink.presented.lock().unwrap().last(), Some(&(1, false)), "the quest_failed event is presented");
    }

    #[test]
    fn expiry_unlocks_drop_loot() {
        let f = quest_fixture();
        let flop = rpg_core::rules::parse_rule(
            "id = \"flop\"\nname = \"Flop\"\ntier = \"gold\"\nxp = 1\nfallback = \"f\"\ntrigger = [\"quest_failed\"]\n",
        )
        .unwrap();
        f.state.rules.write().unwrap().list.push(flop);
        f.state.cfg.write().unwrap().loot.achievement_drop.gold = 1.0;
        let sink = RecSink::default();
        let mut q = quiet();
        live_commit(&f, &sink, &mut q);
        let id = sink.offers()[0].0;
        handle(&f.state, &sink, &mut q, Msg::Answer(id, true), Utc::now());
        assert!(f.state.store.unopened_boxes().unwrap().is_empty());
        let before = sink.presented.lock().unwrap().len();
        deadline_check(&f.state, &sink, &mut q, Utc::now() + chrono::Duration::minutes(2));
        assert_eq!(sink.updates().last(), Some(&QuestStatus::Failed));
        let boxes = f.state.store.unopened_boxes().unwrap();
        assert_eq!(boxes.len(), 1, "the quest_failed unlock dropped a box");
        assert_eq!(boxes[0].source_id, "flop");
        assert_eq!(sink.presented.lock().unwrap().len(), before + 2, "the quest_failed event, then the drop");
    }

    #[test]
    fn github_step_checks_once_before_failing() {
        let f = quest_fixture_with(r#"steps = [{ kind = "pr_opened" }]"#);
        let sink = RecSink::default();
        let (mut q, pokes) = counting();
        live_commit(&f, &sink, &mut q);
        let id = sink.offers()[0].0;
        handle(&f.state, &sink, &mut q, Msg::Answer(id, true), Utc::now());
        assert_eq!(pokes.load(SeqCst), 1, "polled on accept");
        let late = Utc::now() + chrono::Duration::minutes(2);
        deadline_check(&f.state, &sink, &mut q, late);
        assert_eq!(sink.updates(), vec![QuestStatus::Active, QuestStatus::Checking]);
        assert_eq!(pokes.load(SeqCst), 2, "poked at the deadline");
        deadline_check(&f.state, &sink, &mut q, late);
        assert_eq!(sink.updates().len(), 2, "still waiting for the poll");
        handle(&f.state, &sink, &mut q, Msg::Polled(2), late);
        deadline_check(&f.state, &sink, &mut q, late);
        assert_eq!(sink.updates(), vec![QuestStatus::Active, QuestStatus::Checking, QuestStatus::Failed]);
        assert_eq!(pokes.load(SeqCst), 2, "only one check per quest");
    }

    #[test]
    fn a_poll_already_running_at_the_deadline_doesnt_end_the_check() {
        let f = quest_fixture_with(r#"steps = [{ kind = "pr_merged" }]"#);
        let sink = RecSink::default();
        let (mut q, _pokes) = counting();
        live_commit(&f, &sink, &mut q);
        let id = sink.offers()[0].0;
        handle(&f.state, &sink, &mut q, Msg::Answer(id, true), Utc::now());
        let late = Utc::now() + chrono::Duration::minutes(2);
        deadline_check(&f.state, &sink, &mut q, late);
        // This poll began after the accept poke (1) but before the deadline poke (2): it may
        // have fetched before a merge that landed in time.
        handle(&f.state, &sink, &mut q, Msg::Polled(1), late);
        deadline_check(&f.state, &sink, &mut q, late);
        assert_eq!(sink.updates(), vec![QuestStatus::Active, QuestStatus::Checking], "still waiting");
        handle(&f.state, &sink, &mut q, Msg::Polled(2), late);
        deadline_check(&f.state, &sink, &mut q, late);
        assert_eq!(sink.updates(), vec![QuestStatus::Active, QuestStatus::Checking, QuestStatus::Failed]);
    }

    #[test]
    fn github_check_gives_up_after_the_cap() {
        let f = quest_fixture_with(r#"steps = [{ kind = "pr_merged" }]"#);
        let sink = RecSink::default();
        let mut q = quiet();
        live_commit(&f, &sink, &mut q);
        let id = sink.offers()[0].0;
        handle(&f.state, &sink, &mut q, Msg::Answer(id, true), Utc::now());
        let late = Utc::now() + chrono::Duration::minutes(2);
        deadline_check(&f.state, &sink, &mut q, late);
        deadline_check(&f.state, &sink, &mut q, late + chrono::Duration::seconds(10));
        assert_eq!(sink.updates().len(), 2, "within the cap");
        deadline_check(&f.state, &sink, &mut q, late + chrono::Duration::seconds(31));
        assert_eq!(sink.updates(), vec![QuestStatus::Active, QuestStatus::Checking, QuestStatus::Failed]);
    }

    #[test]
    fn no_github_check_when_github_is_off() {
        let f = quest_fixture_with(r#"steps = [{ kind = "pr_opened" }]"#);
        let sink = RecSink::default();
        let (mut q, pokes) = counting();
        live_commit(&f, &sink, &mut q);
        let id = sink.offers()[0].0;
        handle(&f.state, &sink, &mut q, Msg::Answer(id, true), Utc::now());
        // GitHub turned off after accepting (a GitHub-step quest isn't offered while it's off).
        f.state.cfg.write().unwrap().github.enabled = false;
        assert_eq!(pokes.load(SeqCst), 1, "polled on accept, while GitHub was on");
        deadline_check(&f.state, &sink, &mut q, Utc::now() + chrono::Duration::minutes(2));
        assert_eq!(sink.updates(), vec![QuestStatus::Active, QuestStatus::Failed]);
        assert_eq!(pokes.load(SeqCst), 1, "no check at the deadline");
    }

    #[test]
    fn ignored_offer_is_a_pass_dropped_offer_is_not() {
        let f = quest_fixture();
        let sink = RecSink::default();
        let mut q = quiet();
        live_commit(&f, &sink, &mut q);
        let id = sink.offers()[0].0;
        handle(&f.state, &sink, &mut q, Msg::Answer(id, false), Utc::now());
        assert_eq!(passes(&f), 1);
        assert!(q.pending.is_none());
        // A second offer, dropped (e.g. the overlay never showed it): no pass.
        live_commit(&f, &sink, &mut q);
        let id2 = sink.offers()[1].0;
        assert_ne!(id, id2);
        handle(&f.state, &sink, &mut q, Msg::DropOffer(id2), Utc::now());
        assert!(q.pending.is_none());
        assert_eq!(passes(&f), 1);
        // Answering an offer that is no longer pending does nothing.
        handle(&f.state, &sink, &mut q, Msg::Answer(id2, false), Utc::now());
        assert_eq!(passes(&f), 1);
    }

    #[test]
    fn stale_pending_offer_is_dropped_without_a_pass() {
        let f = quest_fixture();
        let sink = RecSink::default();
        let mut q = quiet();
        live_commit(&f, &sink, &mut q);
        let id = sink.offers()[0].0;
        deadline_check(&f.state, &sink, &mut q, Utc::now() + chrono::Duration::seconds(60 + 250));
        assert!(q.pending.is_some(), "still within offer_seconds + 300 s");
        deadline_check(&f.state, &sink, &mut q, Utc::now() + chrono::Duration::seconds(60 + 301));
        assert!(q.pending.is_none());
        assert_eq!(*sink.withdrawn.lock().unwrap(), vec![id]);
        assert_eq!(passes(&f), 0);
    }

    #[test]
    fn stale_offer_uses_the_offers_own_window() {
        let f = quest_fixture();
        let patient = loot::parse_item(include_str!("../../rpg-core/assets/items/patient_hourglass_charm.toml")).unwrap();
        f.state.rules.write().unwrap().items.push(patient);
        let t = Utc::now();
        let row = f.state.store.insert_item("patient_hourglass_charm", t).unwrap();
        f.state.store.set_item_state(row, loot::ItemState::Equipped, Some(1), t).unwrap();
        let sink = RecSink::default();
        let mut q = quiet();
        live_commit(&f, &sink, &mut q);
        assert_eq!(q.pending.as_ref().map(|(_, o, _)| o.offer_seconds), Some(90));
        // Taking the charm off later doesn't shorten the offer already made.
        f.state.store.set_item_state(row, loot::ItemState::Bag, None, Utc::now()).unwrap();
        deadline_check(&f.state, &sink, &mut q, Utc::now() + chrono::Duration::seconds(90 + 280));
        assert!(q.pending.is_some(), "still within the offer's 90 s + 300 s");
        deadline_check(&f.state, &sink, &mut q, Utc::now() + chrono::Duration::seconds(90 + 301));
        assert!(q.pending.is_none());
    }

    #[test]
    fn disabling_cancels_active_quest() {
        let f = quest_fixture();
        let sink = RecSink::default();
        let mut q = quiet();
        live_commit(&f, &sink, &mut q);
        let id = sink.offers()[0].0;
        handle(&f.state, &sink, &mut q, Msg::Answer(id, true), Utc::now());
        live_commit(&f, &sink, &mut q);
        let n = quests::state::chain(&f.state.store).unwrap().n;
        handle(&f.state, &sink, &mut q, Msg::SetQuests(false), Utc::now());
        assert_eq!(sink.updates().last(), Some(&QuestStatus::Cancelled));
        assert_eq!(quests::state::chain(&f.state.store).unwrap().n, n);
        assert!(quests::state::active_view(&f.state.store).unwrap().is_none());
        let before = sink.offers().len();
        live_commit(&f, &sink, &mut q);
        assert_eq!(sink.offers().len(), before, "off: commits raise nothing");
    }

    #[test]
    fn disabling_withdraws_pending_offer() {
        let f = quest_fixture();
        let sink = RecSink::default();
        let mut q = quiet();
        live_commit(&f, &sink, &mut q);
        let id = sink.offers()[0].0;
        handle(&f.state, &sink, &mut q, Msg::SetQuests(false), Utc::now());
        assert_eq!(*sink.withdrawn.lock().unwrap(), vec![id]);
        assert!(q.pending.is_none());
        assert_eq!(passes(&f), 0);
    }

    #[test]
    fn quest_progress_from_a_batch_is_forwarded() {
        let f = quest_fixture();
        let sink = RecSink::default();
        let mut q = quiet();
        live_commit(&f, &sink, &mut q);
        let id = sink.offers()[0].0;
        handle(&f.state, &sink, &mut q, Msg::Answer(id, true), Utc::now());
        live_commit(&f, &sink, &mut q);
        assert_eq!(sink.updates(), vec![QuestStatus::Active, QuestStatus::Active], "step progress sent");
    }

    #[test]
    fn panicking_expiry_rolls_back_and_backs_off() {
        let f = quest_fixture();
        let sink = RecSink::default();
        let mut q = quiet();
        live_commit(&f, &sink, &mut q);
        let id = sink.offers()[0].0;
        handle(&f.state, &sink, &mut q, Msg::Answer(id, true), Utc::now());
        let calls = AtomicUsize::new(0);
        let boom = |s: &Store, _: &Rules, _: &Config, _: DateTime<Utc>, _: FixedOffset| -> Result<Option<(Event, Outcome, QuestView)>> {
            calls.fetch_add(1, SeqCst);
            s.begin_tx().unwrap();
            panic!("rule exploded");
        };
        let late = Utc::now() + chrono::Duration::minutes(2);
        deadline_check_with(&f.state, &sink, &mut q, late, &boom);
        assert_eq!(calls.load(SeqCst), 1);
        // Not left mid-transaction: a new one can start.
        f.state.store.begin_tx().expect("transaction was rolled back");
        f.state.store.rollback_tx().unwrap();
        assert!(quests::state::active_view(&f.state.store).unwrap().is_some(), "still active, to retry");
        // Backs off: no retry (or log line) on every pass.
        deadline_check_with(&f.state, &sink, &mut q, late + chrono::Duration::seconds(5), &boom);
        assert_eq!(calls.load(SeqCst), 1, "not retried within the back-off");
        deadline_check_with(&f.state, &sink, &mut q, late + chrono::Duration::seconds(61), &boom);
        assert_eq!(calls.load(SeqCst), 2, "retried after the back-off");
        let log = std::fs::read_to_string(f.state.paths.log()).unwrap();
        assert_eq!(log.matches("quest expiry failed").count(), 1, "logged once per streak: {log}");
        assert!(log.contains("panicked: rule exploded"), "{log}");
        // Once expiry works again, the quest resolves.
        deadline_check(&f.state, &sink, &mut q, late + chrono::Duration::seconds(122));
        assert_eq!(sink.updates(), vec![QuestStatus::Active, QuestStatus::Failed]);
        assert!(std::fs::read_to_string(f.state.paths.log()).unwrap().contains("quest expiry recovered"));
    }

    #[test]
    fn panicking_store_call_rolls_back() {
        let f = quest_fixture();
        let r: Result<()> = store_call(&f.state, || {
            f.state.store.begin_tx().unwrap();
            panic!("accept exploded");
        });
        assert!(format!("{:#}", r.unwrap_err()).contains("panicked: accept exploded"));
        f.state.store.begin_tx().expect("transaction was rolled back");
        f.state.store.rollback_tx().unwrap();
    }

    #[test]
    fn startup_resends_the_active_quest() {
        let f = quest_fixture();
        let sink = RecSink::default();
        let mut q = quiet();
        live_commit(&f, &sink, &mut q);
        let id = sink.offers()[0].0;
        handle(&f.state, &sink, &mut q, Msg::Answer(id, true), Utc::now());
        // A fresh runtime, as after a restart.
        let sink = RecSink::default();
        let mut q = quiet();
        startup(&f.state, &sink, &mut q, Utc::now());
        assert_eq!(sink.updates(), vec![QuestStatus::Active]);
        assert!(sink.offers().is_empty());
    }

    #[test]
    fn presenter_panic_is_logged_not_fatal() {
        let f = fixture(Rules::default(), None);
        inbox::write_event(&f.state.paths.inbox(), &push(1)).unwrap();
        run_once(&f.state, &PanicSink, false, &mut quiet());
        let log = std::fs::read_to_string(f.state.paths.log()).unwrap();
        assert!(log.contains("presenting a batch panicked: presenter bug"), "{log}");
    }

    #[test]
    fn commit_file_ages_input_from_event_data() {
        let ev = Event::new(
            EventKind::Commit,
            Source::Git,
            Some("C:/repo".into()),
            serde_json::json!({ "hash": "abc", "repo_path": "C:/top", "files": [{ "path": "a.rs" }, { "path": "b/c.rs" }] }),
        );
        let (repo, hash, files) = commit_enrich_args(&ev).unwrap();
        assert_eq!(repo, Path::new("C:/top"));
        assert_eq!(hash, "abc");
        assert_eq!(files, vec!["a.rs".to_string(), "b/c.rs".to_string()]);
        assert!(commit_enrich_args(&push(1)).is_none());
    }

    #[test]
    fn poller_idles_while_disabled_and_resumes_on_wake() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let f = fixture(Rules::default(), None);
        f.state.cfg.write().unwrap().github.enabled = false;
        let count = Arc::new(AtomicUsize::new(0));
        let (tx, rx) = mpsc::channel::<()>();
        let (st, c) = (f.state.clone(), count.clone());
        let h = std::thread::spawn(move || {
            poll_loop_with(
                &st,
                &rx,
                &AtomicU64::new(0),
                || {
                    c.fetch_add(1, Ordering::SeqCst);
                    Ok(0)
                },
                |_| {},
            )
        });
        tx.send(()).unwrap();
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(count.load(Ordering::SeqCst), 0, "disabled: no polling");
        f.state.cfg.write().unwrap().github.enabled = true;
        tx.send(()).unwrap();
        let start = std::time::Instant::now();
        while count.load(Ordering::SeqCst) < 1 && start.elapsed() < Duration::from_secs(2) {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(count.load(Ordering::SeqCst) >= 1, "polls once enabled");
        drop(tx);
        h.join().unwrap();
    }

    #[test]
    fn poller_reports_every_attempt_and_polls_on_a_poke() {
        let f = fixture(Rules::default(), None);
        f.state.cfg.write().unwrap().github.enabled = true;
        let attempts = Arc::new(AtomicUsize::new(0));
        let (tx, rx) = mpsc::channel::<()>();
        let (done_tx, done_rx) = mpsc::channel::<()>();
        let (st, a) = (f.state.clone(), attempts.clone());
        let h = std::thread::spawn(move || {
            poll_loop_with(
                &st,
                &rx,
                &AtomicU64::new(0),
                || {
                    // The first attempt fails, the rest work: `Polled` follows both.
                    if a.fetch_add(1, SeqCst) == 0 {
                        Err(anyhow!("gh missing"))
                    } else {
                        Ok(0)
                    }
                },
                |_| {
                    let _ = done_tx.send(());
                },
            )
        });
        let wait = Duration::from_secs(2);
        done_rx.recv_timeout(wait).expect("Polled after a failed attempt");
        // A quest poke on the same wake channel polls right away, not after `poll_minutes`.
        tx.send(()).unwrap();
        done_rx.recv_timeout(wait).expect("Polled after the poked attempt");
        assert_eq!(attempts.load(SeqCst), 2);
        drop(tx);
        h.join().unwrap();
    }

    #[test]
    fn a_poll_reports_the_pokes_sent_before_it_began() {
        let f = fixture(Rules::default(), None);
        f.state.cfg.write().unwrap().github.enabled = true;
        let pokes = Arc::new(AtomicU64::new(0));
        let (tx, rx) = mpsc::channel::<()>();
        let (started_tx, started_rx) = mpsc::channel::<()>();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let (done_tx, done_rx) = mpsc::channel::<u64>();
        let (st, p) = (f.state.clone(), pokes.clone());
        let h = std::thread::spawn(move || {
            poll_loop_with(
                &st,
                &rx,
                &p,
                || {
                    let _ = started_tx.send(());
                    let _ = release_rx.recv();
                    Ok(0)
                },
                |seen| {
                    let _ = done_tx.send(seen);
                },
            )
        });
        let wait = Duration::from_secs(2);
        started_rx.recv_timeout(wait).expect("first poll started");
        // A deadline poke lands while that poll is running.
        pokes.fetch_add(1, SeqCst);
        tx.send(()).unwrap();
        release_tx.send(()).unwrap();
        assert_eq!(done_rx.recv_timeout(wait).unwrap(), 0, "the running poll began before the poke");
        started_rx.recv_timeout(wait).expect("the poke starts another poll");
        release_tx.send(()).unwrap();
        assert_eq!(done_rx.recv_timeout(wait).unwrap(), 1, "the next poll began after it");
        drop(tx);
        drop(release_tx);
        h.join().unwrap();
    }
}
