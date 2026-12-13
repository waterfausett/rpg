//! The overlay: a click-through corner window for "+N exp" toasts, a small window just for
//! the quest timer pill in the same corner, and a top-center window for the Gold Banner.
//! Drives the `Presenter` and resolves banner flavor text lazily.
use crate::presenter::{Banner, BannerKind, Presenter, Toast};
use crate::loot_cmd::LootReply;
use crate::runtime::{local_offset, log, panic_message, AppState, OutcomeSink, Runtime};
use crate::tray::Toggles;
use crate::{platform, sound};
use rpg_core::engine::{Outcome, Unlock};
use rpg_core::event::Event;
use rpg_core::flavor;
use rpg_core::loot::view::{self as loot_view, Tool, TOOL_EFFECTS};
use rpg_core::paths::Paths;
use rpg_core::quests::state::{Offer, QuestStatus, QuestView};
use rpg_core::rules::{Announce, Tier};
use serde::{Deserialize, Serialize};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, Listener, Manager, PhysicalPosition, WebviewUrl, WebviewWindow, WebviewWindowBuilder};

const TOAST: &str = "toast";
const BANNER: &str = "banner";
const PILL: &str = "pill";
const TOAST_SIZE: (f64, f64) = (360.0, 400.0);
/// The closed pill (270x34) plus `PILL_MARGIN` all round: the pill window's size until the
/// page reports the real one.
const PILL_SIZE: (f64, f64) = (286.0, 50.0);
/// The banner frame is 540 wide and grows with its text from 200 to 380 tall (CSS
/// `min-height` / `max-height`); the window fits the tallest frame plus BANNER_INSET on every
/// side so the tier glow (up to 32px, plus the flash) is not cut off at the window edge.
const BANNER_SIZE: (f64, f64) = (620.0, 460.0);
/// The frame before the page reports its real rect (`banner-rect`): the smallest one.
const BANNER_FRAME: Rect = Rect { x: BANNER_INSET, y: BANNER_INSET, w: 540.0, h: 200.0 };
/// Must match the `.ach-b` `inset` in `ui/overlay/overlay.css`.
const BANNER_INSET: f64 = 40.0;
// Room for the strongest glow (32px) on every side of the frame.
const _: () = assert!(BANNER_INSET >= 32.0);
/// Where the banner frame's top sits below the top of the work area.
const BANNER_TOP: f64 = 42.0;
/// While a banner shows, how often to check whether the cursor is over its frame. (The quest
/// pill needs no poll: it has its own window, which always catches the mouse.)
const CLICK_POLL: Duration = Duration::from_millis(40);
/// Margin from the screen edge, in logical pixels.
const MARGIN: f64 = 16.0;
/// Room around the quest pill in its window, for its glow and animations. Must match the
/// `.pillbox` `right` / `bottom` in `ui/overlay/overlay.css`.
const PILL_MARGIN: f64 = 8.0;
/// Hide the toast window this long after the last toast (pills fade over 3s).
const TOAST_HIDE_AFTER: Duration = Duration::from_millis(3600);
/// If the banner page never reports `banner-done` (it does after ~8s), move on anyway.
/// While the pointer rests on the banner the deadline keeps sliding forward.
const BANNER_WATCHDOG: Duration = Duration::from_secs(15);
const WATCHDOG_POLL: Duration = Duration::from_millis(250);
/// An offer's banner ends by its fuse (the offer's `offer_seconds`); the watchdog allows this much more.
const OFFER_WATCHDOG_SLACK: Duration = Duration::from_secs(5);
/// After Accept / Pass, the page's exit animation should end within this.
const ANSWERED_WATCHDOG: Duration = Duration::from_secs(2);

#[derive(Serialize, Clone)]
struct BannerPayload {
    id: u64,
    kind: &'static str,
    title: String,
    name: String,
    text: String,
    reward: String,
    tier: Option<&'static str>,
    quest: Option<QuestOfferPayload>,
    /// A quest choice: every quest to pick from (empty otherwise). `quest` describes the first.
    choices: Vec<ChoicePayload>,
}

/// One row of a quest choice banner.
#[derive(Serialize, Clone)]
struct ChoicePayload {
    quest_id: String,
    name: String,
    tier_label: &'static str,
    goal: String,
    minutes: u32,
    reward: u64,
    text: String,
    drop_chance: f64,
}

/// What the offer banner shows beyond the common fields. The page runs the fuse.
#[derive(Serialize, Clone)]
struct QuestOfferPayload {
    offer_id: u64,
    tier_label: &'static str,
    /// The step labels, in order.
    goal: String,
    minutes: u32,
    xp: u64,
    multiplier: f64,
    next_multiplier: f64,
    reward: u64,
    /// Passes (or ignored offers) left before the chain breaks, counting this one.
    passes_left: u32,
    offer_seconds: u64,
    /// False under a no_pass curse: the page hides Pass (running out still counts as one).
    can_pass: bool,
    drop_chance: f64,
    /// The shown name of a Reroll item in the bag (the page offers a Reroll button), else `None`.
    reroll: Option<String>,
    /// What that Reroll does, in plain words: the button's tooltip.
    reroll_does: Option<String>,
}

#[derive(Deserialize)]
struct ToolUsePayload {
    effect: String,
}

#[derive(Deserialize)]
struct PickPayload {
    offer_id: u64,
    quest_id: String,
}

#[derive(Deserialize)]
struct AnswerPayload {
    offer_id: u64,
    accept: bool,
}

#[derive(Serialize, Clone)]
struct ToastPayload {
    amount: u64,
    label: String,
    notice: bool,
    skill: bool,
    /// Tier label of an achievement toast ("Bronze"...).
    tier: Option<&'static str>,
}

/// The timer pill's state, sent to the toast page as `quest`. The page runs the countdown.
#[derive(Serialize, Clone)]
struct QuestPayload {
    /// Which quest: an `active` update for another row replaces the pill.
    row_id: i64,
    status: &'static str,
    name: String,
    tier_label: &'static str,
    deadline_ms: i64,
    steps: Vec<StepPayload>,
    reward: u64,
    multiplier: f64,
    /// The open card's tool buttons (Hourglass, Shortcut, Ward), in `TOOL_EFFECTS` order.
    tools: Vec<ToolPayload>,
}

/// One tool button on the pill card.
#[derive(Serialize, Clone, Debug, PartialEq)]
struct ToolPayload {
    effect: &'static str,
    name: String,
    count: u32,
    /// What it does, in plain words, shown before the player confirms the use.
    does: Vec<String>,
}

/// The effects the pill card has buttons for (a reroll goes on the offer banner instead).
const PILL_TOOLS: [&str; 3] = ["quest_time", "shortcut", "chain_ward"];

#[derive(Serialize, Clone)]
struct StepPayload {
    label: String,
    have: u32,
    need: u32,
}

/// Where a page drew the quest pill (`quest-pill-rect`) or the banner frame (`banner-rect`),
/// in CSS pixels from the window's top-left. The pill window uses only its size.
#[derive(Deserialize, Debug, Clone, Copy, PartialEq)]
struct Rect {
    x: f64,
    y: f64,
    w: f64,
    h: f64,
}

/// A size in CSS pixels.
#[derive(Deserialize, Debug, Clone, Copy, PartialEq)]
struct Size {
    w: f64,
    h: f64,
}

/// The pill page's `quest-pill-rect`: where the pill is now, and the most room it may want
/// (the open card's size), so the window can be made that big once.
#[derive(Deserialize, Debug, Clone, Copy, PartialEq)]
struct PillReport {
    #[serde(flatten)]
    rect: Rect,
    #[serde(default)]
    room: Option<Size>,
}

/// Sent to the pill page (`quest-pill-sized`) once its window fits a reported size, so it
/// can start an animation that needs the room.
#[derive(Serialize, Clone)]
struct PillSized {
    w: f64,
    h: f64,
}

#[derive(Deserialize)]
struct BannerRectPayload {
    id: u64,
    rect: Rect,
}

#[derive(Deserialize)]
struct CardPayload {
    open: bool,
}

#[derive(Deserialize)]
struct DonePayload {
    id: u64,
}

#[derive(Deserialize)]
struct HoverPayload {
    id: u64,
    hovering: bool,
}

#[derive(Deserialize)]
struct ReadyPayload {
    window: String,
}

/// The banner taken from the presenter: resolving its text (`shown: None`) or on screen.
struct Current {
    id: u64,
    shown: Option<Banner>,
    /// A quest offer banner: the runtime's offer id.
    offer: Option<u64>,
    /// The offer was accepted or passed (the page is playing its exit).
    answered: bool,
}

/// Presenter plus window state. Every show/hide of an overlay window happens
/// while holding this lock, so the decision and the visibility change are atomic.
#[derive(Default)]
struct Flow {
    presenter: Presenter,
    toast_ready: bool,
    banner_ready: bool,
    pill_ready: bool,
    current: Option<Current>,
    next_id: u64,
    /// When the last toast batch showed; the window hides `TOAST_HIDE_AFTER` later.
    last_toast: Option<Instant>,
    /// The latest quest update, from the first one until the page reports its pill gone
    /// after an ending (completed / failed / cancelled). While set, the pill window stays up.
    quest: Option<QuestPayload>,
    /// The pill's last reported rect (`None`: no pill on the page).
    pill_rect: Option<Rect>,
    /// The pill window's size less its margin (CSS pixels), on Windows only ever grown: see
    /// `pill_room`. `None` until the first report.
    pill_room: Option<Size>,
    /// The pointer is on the current banner (it stays up while this is set).
    banner_hovered: bool,
    /// The current banner's frame, as its page last reported it (`None`: not yet).
    banner_rect: Option<Rect>,
}

impl Flow {
    fn current_id(&self) -> Option<u64> {
        self.current.as_ref().map(|c| c.id)
    }

    /// Whether the toast window may hide now: no recent toast.
    fn toasts_idle(&self, now: Instant) -> bool {
        self.last_toast.is_none_or(|t| should_hide_toasts(t, now))
    }

    /// End the current banner without requeueing it (it is off screen or about to be hidden).
    fn end_current(&mut self) -> Option<Current> {
        self.banner_hovered = false;
        let c = self.current.take()?;
        self.presenter.banner_done();
        Some(c)
    }
}

struct Inner {
    app: AppHandle,
    state: AppState,
    toggles: Arc<Toggles>,
    flow: Mutex<Flow>,
}

/// `OutcomeSink` that shows batches in the overlay windows.
pub struct OverlaySink(Arc<Inner>);

impl OverlaySink {
    /// Create the (hidden) toast and banner windows and wire up their events.
    pub fn new(app: &AppHandle, state: AppState, toggles: Arc<Toggles>) -> tauri::Result<OverlaySink> {
        let inner = Arc::new(Inner {
            app: app.clone(),
            state,
            toggles,
            flow: Mutex::new(Flow { presenter: Presenter::new(), ..Flow::default() }),
        });
        let i = inner.clone();
        app.listen_any("overlay-ready", move |e| {
            let Ok(p) = serde_json::from_str::<ReadyPayload>(e.payload()) else { return };
            {
                let mut f = i.flow();
                match p.window.as_str() {
                    TOAST => f.toast_ready = true,
                    BANNER => f.banner_ready = true,
                    PILL => f.pill_ready = true,
                    _ => return,
                }
            }
            log(&i.state.paths, &format!("overlay {} ready", p.window));
            {
                // What came before the page could listen (the startup re-show of a quest).
                let f = i.flow();
                match p.window.as_str() {
                    PILL => {
                        if let Some(q) = f.quest.clone() {
                            emit_quest(&i, q);
                        }
                    }
                    TOAST => emit_pill_height(&i, f.pill_rect),
                    _ => {}
                }
            }
            pump(&i);
        });
        let i = inner.clone();
        app.listen_any("banner-done", move |e| {
            if let Ok(p) = serde_json::from_str::<DonePayload>(e.payload()) {
                finish_banner(&i, p.id);
            }
        });

        let i = inner.clone();
        app.listen_any("banner-hover", move |e| {
            if let Ok(p) = serde_json::from_str::<HoverPayload>(e.payload()) {
                let mut f = i.flow();
                if f.current_id() == Some(p.id) {
                    f.banner_hovered = p.hovering;
                }
            }
        });

        // The banner frame grows with its text: the page reports where it ended up.
        let i = inner.clone();
        app.listen_any("banner-rect", move |e| {
            let Ok(p) = serde_json::from_str::<BannerRectPayload>(e.payload()) else { return };
            let mut f = i.flow();
            if f.current_id() == Some(p.id) {
                f.banner_rect = Some(p.rect);
            }
        });

        // Accept / Pass / the fuse ran out. The page then plays its exit and sends `banner-done`.
        let i = inner.clone();
        app.listen_any("quest-answer", move |e| {
            let Ok(p) = serde_json::from_str::<AnswerPayload>(e.payload()) else { return };
            let fresh = match i.flow().current.as_mut() {
                Some(c) if c.offer == Some(p.offer_id) && c.shown.is_some() && !c.answered => {
                    c.answered = true;
                    true
                }
                _ => false,
            };
            if fresh {
                if let Some(rt) = runtime(&i) {
                    rt.answer_offer(p.offer_id, p.accept);
                }
            }
        });

        // A quest choice's "Take it": the same freshness guard as an answer.
        let i = inner.clone();
        app.listen_any("quest-pick", move |e| {
            let Ok(p) = serde_json::from_str::<PickPayload>(e.payload()) else { return };
            let fresh = match i.flow().current.as_mut() {
                Some(c) if c.offer == Some(p.offer_id) && c.shown.is_some() && !c.answered => {
                    c.answered = true;
                    true
                }
                _ => false,
            };
            if fresh {
                if let Some(rt) = runtime(&i) {
                    rt.pick_offer(p.offer_id, p.quest_id);
                }
            }
        });

        // A tool button (the offer's Reroll or the pill card's). Used off the UI thread: it
        // waits on the inbox thread, which then sends the new offer, pill or curse banner.
        let i = inner.clone();
        app.listen_any("quest-tool", move |e| {
            let Ok(p) = serde_json::from_str::<ToolUsePayload>(e.payload()) else { return };
            let Some(effect) = TOOL_EFFECTS.into_iter().find(|t| *t == p.effect) else { return };
            let Some(rt) = runtime(&i) else { return };
            let inner = i.clone();
            let spawned = std::thread::Builder::new().name("rpg-tool".into()).spawn(move || {
                match rt.use_tool(effect) {
                    LootReply::Refused(t) | LootReply::Failed(t) => {
                        // The page disabled the button: send the pill again to bring it back.
                        refresh_pill_tools(&inner, true);
                        let offer = inner.flow().current.as_ref().and_then(|c| c.offer);
                        match refusal_route(effect, offer) {
                            RefusalRoute::Banner(offer_id) => {
                                let payload = serde_json::json!({ "offer_id": offer_id, "reason": t });
                                if let Err(e) = inner.app.emit_to(BANNER, "quest-reroll-refused", payload) {
                                    log(&inner.state.paths, &format!("reroll refusal event failed: {e}"));
                                }
                            }
                            RefusalRoute::Notice => {
                                inner.flow().presenter.notice(false, "Couldn't use it", &t);
                                pump(&inner);
                            }
                        }
                    }
                    LootReply::Ok(_) => {}
                }
            });
            if let Err(e) = spawned {
                log(&i.state.paths, &format!("tool thread failed: {e}"));
            }
        });

        // The pill page reports the pill's size when it settles, and ahead of a change that grows
        // it; `null` once it is gone. The pill window follows it; the exp toasts stack above it.
        let i = inner.clone();
        app.listen_any("quest-pill-rect", move |e| {
            let Ok(report) = serde_json::from_str::<Option<PillReport>>(e.payload()) else { return };
            let rect = report.map(|r| r.rect);
            let mut f = i.flow();
            f.pill_rect = rect;
            emit_pill_height(&i, rect);
            match report {
                Some(r) => {
                    let room = pill_room(cfg!(windows), f.pill_room, &r);
                    f.pill_room = Some(room);
                    fit_pill_window(&i, room, r.rect);
                }
                // Gone after its ending: the window hides. (Gone while the latest update is
                // live means a pill is being replaced; the new one reports in a moment.)
                None if f.quest.as_ref().is_some_and(|q| !is_live(q.status)) => {
                    f.quest = None;
                    if let Some(w) = i.window(PILL) {
                        let _ = w.hide();
                    }
                }
                None => {}
            }
        });

        // The card opened: take focus so that a click anywhere else blurs the page, which
        // collapses it. The window is non-activating otherwise, and goes back to that on close.
        let i = inner.clone();
        app.listen_any("quest-card-open", move |e| {
            let Ok(p) = serde_json::from_str::<CardPayload>(e.payload()) else { return };
            let Some(w) = i.window(PILL) else { return };
            let _ = w.set_focusable(p.open);
            if p.open {
                if let Err(e) = w.set_focus() {
                    log(&i.state.paths, &format!("focusing the quest card failed: {e}"));
                }
            }
        });

        // Only now create the pages: they report `overlay-ready` as soon as they load.
        let paths = &inner.state.paths;
        let toast = build_window(app, paths, TOAST, "overlay/toast.html", TOAST_SIZE)?;
        toast.set_ignore_cursor_events(true)?;
        build_window(app, paths, BANNER, "overlay/banner.html", BANNER_SIZE)?;
        // Never click-through: it is only ever as big as the pill and its margin.
        build_window(app, paths, PILL, "overlay/pill.html", PILL_SIZE)?;
        place_windows(app);
        Ok(OverlaySink(inner))
    }

    /// Tray "Do not disturb": hold banners and drop toasts while on. A banner
    /// on screen is hidden and goes back to the head of the queue; one still
    /// resolving its text is requeued by its worker (`Presenter::confirm_show`).
    /// Quest offers, queued or on screen, are dropped instead (no pass).
    pub fn set_dnd(&self, on: bool) {
        let dropped = {
            let mut f = self.0.flow();
            let mut dropped = f.presenter.set_dnd(on);
            if on && f.current.as_ref().is_some_and(|c| c.shown.is_some()) {
                if f.current.as_ref().is_some_and(|c| c.offer.is_some()) {
                    let c = f.end_current().expect("checked above");
                    cancel_on_page(&self.0, c.id);
                    dropped.extend(c.offer.filter(|_| !c.answered));
                } else {
                    let shown = f.current.take().and_then(|c| c.shown).expect("checked above");
                    f.presenter.requeue_front(shown);
                }
                if let Some(w) = self.0.window(BANNER) {
                    let _ = w.hide();
                }
            }
            dropped
        };
        for id in dropped {
            drop_offer(&self.0, id);
        }
        // Even under DND a failure notice may be next.
        pump(&self.0);
    }
}

impl OverlaySink {
    /// Show the result of a user action (see `Presenter::notice`).
    pub fn notice(&self, ok: bool, title: &str, detail: &str) {
        self.0.flow().presenter.notice(ok, title, detail);
        pump(&self.0);
    }

    /// Show a sample achievement (see `Presenter::test_achievement`).
    pub fn test_achievement(&self, tier: Tier, announce: Announce) {
        self.0.flow().presenter.test_achievement(tier, announce);
        pump(&self.0);
    }
}

impl OutcomeSink for OverlaySink {
    fn present(&self, batch: Vec<(Event, Outcome)>, away: bool) {
        // Cloned before taking the flow lock: the rules lock is never held across it. Callers
        // must not hold the rules lock either (a queued writer would block this read).
        let items = self.0.state.rules.read().unwrap_or_else(|p| p.into_inner()).items.clone();
        self.0.flow().presenter.push(&batch, away, &items);
        pump(&self.0);
    }

    fn offers_allowed(&self) -> bool {
        let t = &self.0.toggles;
        !t.dnd.load(Ordering::Relaxed) && t.quests.load(Ordering::Relaxed)
    }

    /// Jumps the banner queue. Under DND (it raced the toggle) it is dropped at once.
    fn quest_offer(&self, id: u64, offer: Offer) {
        let queued = {
            let mut f = self.0.flow();
            let dnd = self.0.toggles.dnd.load(Ordering::Relaxed);
            if !dnd {
                f.presenter.offer(id, offer);
            }
            !dnd
        };
        if queued {
            pump(&self.0);
        } else {
            drop_offer(&self.0, id);
        }
    }

    /// Jumps the banner queue like an offer; under DND it is dropped at once.
    fn quest_choice(&self, id: u64, offers: Vec<Offer>) {
        let queued = {
            let mut f = self.0.flow();
            let dnd = self.0.toggles.dnd.load(Ordering::Relaxed);
            if !dnd {
                f.presenter.choice(id, offers);
            }
            !dnd
        };
        if queued {
            pump(&self.0);
        } else {
            drop_offer(&self.0, id);
        }
    }

    fn dnd(&self) -> bool {
        self.0.toggles.dnd.load(Ordering::Relaxed)
    }

    /// Show the timer pill (any status). Not held by Do not disturb: it only drops toasts.
    fn quest_update(&self, view: QuestView) {
        log(&self.0.state.paths, &format!("quest {} is {:?}", view.quest_id, view.status));
        let q = quest_payload(&view, &current_tools(&self.0.state));
        let mut f = self.0.flow();
        f.quest = Some(q.clone());
        if f.pill_ready {
            emit_quest(&self.0, q);
        }
    }

    /// The bag changed: refresh a live pill's tool buttons.
    fn inventory_changed(&self) {
        refresh_pill_tools(&self.0, false);
    }

    /// The runtime no longer wants an answer: unqueue or hide it, without calling back.
    fn quest_offer_withdrawn(&self, id: u64) {
        {
            let mut f = self.0.flow();
            if f.presenter.withdraw_offer(id) || f.current.as_ref().and_then(|c| c.offer) != Some(id) {
                return;
            }
            // Still resolving its text: its worker sees it is no longer current and stops.
            let c = f.end_current().expect("checked above");
            if c.shown.is_some() {
                cancel_on_page(&self.0, c.id);
                if let Some(w) = self.0.window(BANNER) {
                    let _ = w.hide();
                }
            }
        }
        pump(&self.0);
    }
}

impl Inner {
    fn flow(&self) -> MutexGuard<'_, Flow> {
        self.flow.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn window(&self, label: &str) -> Option<WebviewWindow> {
        self.app.get_webview_window(label)
    }
}

fn build_window(
    app: &AppHandle,
    paths: &Paths,
    label: &str,
    page: &str,
    (w, h): (f64, f64),
) -> tauri::Result<WebviewWindow> {
    let builder = WebviewWindowBuilder::new(app, label, WebviewUrl::App(page.into()))
        .title("rpg")
        .inner_size(w, h)
        .resizable(false)
        .decorations(false)
        .always_on_top(true)
        .skip_taskbar(true)
        .focused(false)
        .focusable(false)
        .shadow(false)
        .visible(false)
        // On macOS this needs `app.macOSPrivateApi` and tauri's `macos-private-api` feature.
        .transparent(true);
    let win = builder.build()?;
    if let Err(e) = platform::make_non_activating(&win) {
        log(paths, &format!("{label}: could not make non-activating: {e:#}"));
    }
    Ok(win)
}

/// A monitor's work area, in physical desktop pixels.
#[derive(Debug, Clone, Copy)]
struct Area {
    x: f64,
    y: f64,
    w: f64,
    h: f64,
}

/// The primary monitor's work area and scale factor.
fn primary_area(app: &AppHandle) -> Option<(Area, f64)> {
    let mon = app.primary_monitor().ok()??;
    let a = mon.work_area();
    let area = Area { x: a.position.x as f64, y: a.position.y as f64, w: a.size.width as f64, h: a.size.height as f64 };
    Some((area, mon.scale_factor()))
}

/// The toast window's bottom-right corner (physical pixels): `MARGIN` in from the work area's.
/// The pill window shares it.
fn toast_corner(area: Area, scale: f64) -> (f64, f64) {
    (area.x + area.w - MARGIN * scale, area.y + area.h - MARGIN * scale)
}

/// The pill window's physical x, y, width and height for a pill of `rect`'s size (CSS pixels):
/// the pill plus `PILL_MARGIN` on every side, its bottom-right corner on the toast window's.
fn pill_bounds(area: Area, scale: f64, rect: &Rect) -> (i32, i32, u32, u32) {
    let (cx, cy) = toast_corner(area, scale);
    let (cx, cy) = (cx.round() as i32, cy.round() as i32);
    let w = ((rect.w + 2.0 * PILL_MARGIN) * scale).round() as u32;
    let h = ((rect.h + 2.0 * PILL_MARGIN) * scale).round() as u32;
    (cx - w as i32, cy - h as i32, w, h)
}

/// Toast and pill bottom-right, banner top-center of the primary monitor's work area.
fn place_windows(app: &AppHandle) {
    let Some((area, s)) = primary_area(app) else { return };
    let at = |x: f64, y: f64| PhysicalPosition::new(x.round() as i32, y.round() as i32);
    if let Some(w) = app.get_webview_window(TOAST) {
        let (cx, cy) = toast_corner(area, s);
        let _ = w.set_position(at(cx - TOAST_SIZE.0 * s, cy - TOAST_SIZE.1 * s));
    }
    if let Some(w) = app.get_webview_window(PILL) {
        let closed = Rect { x: PILL_MARGIN, y: PILL_MARGIN, w: PILL_SIZE.0 - 2.0 * PILL_MARGIN, h: PILL_SIZE.1 - 2.0 * PILL_MARGIN };
        let (x, y, _, _) = pill_bounds(area, s, &closed);
        let _ = w.set_position(PhysicalPosition::new(x, y));
    }
    if let Some(w) = app.get_webview_window(BANNER) {
        let x = area.x + (area.w - BANNER_SIZE.0 * s) / 2.0;
        let y = area.y + (BANNER_TOP - BANNER_INSET) * s;
        let _ = w.set_position(at(x, y));
    }
}

/// Show whatever the presenter has ready.
fn pump(inner: &Arc<Inner>) {
    let mut f = inner.flow();
    if f.toast_ready {
        let toasts = f.presenter.next_toasts();
        if !toasts.is_empty() {
            show_toasts(inner, &mut f, toasts);
        }
    }
    if !f.banner_ready {
        return;
    }
    let Some(b) = f.presenter.next_banner() else { return };
    f.next_id += 1;
    let id = f.next_id;
    let offer = b.offer.as_ref().map(|(oid, _)| *oid);
    f.current = Some(Current { id, shown: None, offer, answered: false });
    drop(f);

    let i = inner.clone();
    let spawned = std::thread::Builder::new().name("rpg-banner".into()).spawn(move || {
        if let Err(p) = catch_unwind(AssertUnwindSafe(|| show_banner(&i, id, b))) {
            log(&i.state.paths, &format!("banner {id} panicked: {}", panic_message(&*p)));
            finish_banner(&i, id);
        }
    });
    if let Err(e) = spawned {
        log(&inner.state.paths, &format!("banner thread failed: {e}"));
        finish_banner(inner, id);
    }
}

/// Called with the flow lock held.
fn show_toasts(inner: &Arc<Inner>, f: &mut Flow, toasts: Vec<Toast>) {
    let Some(win) = inner.window(TOAST) else { return };
    let _ = win.show();
    let payload: Vec<ToastPayload> = toasts.into_iter().map(|t| ToastPayload { amount: t.amount, label: t.label, notice: t.notice, skill: t.skill, tier: t.tier.map(|t| t.label()) }).collect();
    if let Err(e) = inner.app.emit_to(TOAST, "toast", payload) {
        log(&inner.state.paths, &format!("emitting toast failed: {e}"));
    }
    f.last_toast = Some(Instant::now());
    let i = inner.clone();
    let _ = std::thread::Builder::new().name("rpg-toast".into()).spawn(move || {
        std::thread::sleep(TOAST_HIDE_AFTER);
        let f = i.flow();
        // A later batch has its own timer.
        if f.toasts_idle(Instant::now()) {
            if let Some(w) = i.window(TOAST) {
                let _ = w.hide();
            }
        }
    });
}

/// Whether the toast window should hide at `now`, given the last toast batch at
/// `last_toast`: once the toasts have faded.
fn should_hide_toasts(last_toast: Instant, now: Instant) -> bool {
    now.saturating_duration_since(last_toast) >= TOAST_HIDE_AFTER
}

fn is_live(status: &str) -> bool {
    matches!(status, "active" | "checking")
}

/// The bag's tools now (see `view::tools`); none, logged, if the store can't be read.
/// Takes the rules and store locks: never call it with the flow lock held.
fn current_tools(state: &AppState) -> Vec<Tool> {
    let rules = state.rules.read().unwrap_or_else(|p| p.into_inner());
    loot_view::tools(&state.store, &rules).unwrap_or_else(|e| {
        log(&state.paths, &format!("listing tools failed: {e:#}"));
        Vec::new()
    })
}

/// Where a refused tool use is reported.
#[derive(Debug, PartialEq)]
enum RefusalRoute {
    /// To the offer banner (it hides its Reroll and says why), for the offer with this id.
    Banner(u64),
    /// As a "Couldn't use it" notice.
    Notice,
}

/// A refused Reroll goes to the banner showing offer `offer`; any other refusal is a notice.
fn refusal_route(effect: &str, offer: Option<u64>) -> RefusalRoute {
    match (effect, offer) {
        ("reroll", Some(id)) => RefusalRoute::Banner(id),
        _ => RefusalRoute::Notice,
    }
}

/// Recompute the bag's tools and, while the pill is live, store them on it and send it to the
/// page: only when they changed, unless `force`.
fn refresh_pill_tools(inner: &Inner, force: bool) {
    let tools = pill_tools(&current_tools(&inner.state));
    let mut f = inner.flow();
    let ready = f.pill_ready;
    let Some(q) = f.quest.as_mut().filter(|q| is_live(q.status)) else { return };
    if q.tools == tools && !force {
        return;
    }
    q.tools = tools;
    let q = q.clone();
    if ready {
        emit_quest(inner, q);
    }
}

/// The tools the pill card shows.
fn pill_tools(tools: &[Tool]) -> Vec<ToolPayload> {
    tools
        .iter()
        .filter(|t| PILL_TOOLS.contains(&t.effect))
        .map(|t| ToolPayload { effect: t.effect, name: t.name.clone(), count: t.count, does: t.does.clone() })
        .collect()
}

fn quest_payload(v: &QuestView, tools: &[Tool]) -> QuestPayload {
    QuestPayload {
        row_id: v.row_id,
        status: match v.status {
            QuestStatus::Active => "active",
            QuestStatus::Checking => "checking",
            QuestStatus::Completed => "completed",
            QuestStatus::Failed => "failed",
            QuestStatus::Cancelled => "cancelled",
        },
        name: v.name.clone(),
        tier_label: v.tier.label(),
        deadline_ms: v.deadline.timestamp_millis(),
        steps: v.steps.iter().map(|s| StepPayload { label: s.label.clone(), have: s.have, need: s.need }).collect(),
        reward: v.reward,
        multiplier: v.multiplier,
        tools: pill_tools(tools),
    }
}

/// Show the pill window and send it the pill's state. Call with the flow lock held.
fn emit_quest(inner: &Inner, q: QuestPayload) {
    if let Some(w) = inner.window(PILL) {
        let _ = w.show();
    }
    if let Err(e) = inner.app.emit_to(PILL, "quest", q) {
        log(&inner.state.paths, &format!("emitting quest failed: {e}"));
    }
}

/// How far the exp toasts must clear the pill: its CSS height, `None` with no pill.
fn pill_height(rect: Option<Rect>) -> Option<f64> {
    rect.map(|r| r.h)
}

/// Tell the toast page the pill's height (`quest-pill-height`), so its stack starts above it.
fn emit_pill_height(inner: &Inner, rect: Option<Rect>) {
    if let Err(e) = inner.app.emit_to(TOAST, "quest-pill-height", pill_height(rect)) {
        log(&inner.state.paths, &format!("emitting quest-pill-height failed: {e}"));
    }
}

/// How big the pill window should be (less its margin) for `report`, after `prev`.
///
/// Resizing a WebView2 window shows its old frame, anchored top-left, for a frame or two
/// before the page redraws at the new size, and the pill is anchored bottom-right: so every
/// resize made the pill jump (growing) or vanish (shrinking) for a moment. With `clip` (Windows)
/// the window instead grows once to the most room the pill wants and never shrinks; a window
/// region trims it to the pill (see `fit_pill_window`), and changing that redraws nothing.
/// Without it the window follows the pill exactly, as there is no region to keep clicks on the
/// empty part from being caught.
fn pill_room(clip: bool, prev: Option<Size>, report: &PillReport) -> Size {
    let now = Size { w: report.rect.w, h: report.rect.h };
    if !clip {
        return now;
    }
    [prev, report.room].into_iter().flatten().fold(now, |a, b| Size { w: a.w.max(b.w), h: a.h.max(b.h) })
}

/// Fit the pill window to `room` and clip it to a pill of `rect`'s size, keeping its
/// bottom-right corner, then tell the page (`quest-pill-sized`). On the main thread: moving a
/// window belongs there, and the reply then goes out only once the window has its new size.
fn fit_pill_window(inner: &Arc<Inner>, room: Size, rect: Rect) {
    let i = inner.clone();
    let posted = inner.app.run_on_main_thread(move || {
        let (Some(win), Some((area, scale))) = (i.window(PILL), primary_area(&i.app)) else { return };
        let (x, y, w, h) = pill_bounds(area, scale, &Rect { x: 0.0, y: 0.0, w: room.w, h: room.h });
        if let Err(e) = platform::set_bounds(&win, x, y, w, h) {
            log(&i.state.paths, &format!("sizing the pill window failed: {e:#}"));
        }
        let (_, _, vw, vh) = pill_bounds(area, scale, &rect);
        if let Err(e) = platform::clip_to_bottom_right(&win, vw, vh) {
            log(&i.state.paths, &format!("clipping the pill window failed: {e:#}"));
        }
        if let Err(e) = i.app.emit_to(PILL, "quest-pill-sized", PillSized { w: rect.w, h: rect.h }) {
            log(&i.state.paths, &format!("emitting quest-pill-sized failed: {e}"));
        }
    });
    if let Err(e) = posted {
        log(&inner.state.paths, &format!("posting the pill resize failed: {e}"));
    }
}

/// Whether `cursor` is over `rect` (CSS pixels: the banner frame) in a window at `win`
/// (cursor and window in physical desktop pixels) on a display with `scale`.
fn over_rect(cursor: (f64, f64), win: (f64, f64), scale: f64, rect: &Rect) -> bool {
    let (x, y) = ((cursor.0 - win.0) / scale, (cursor.1 - win.1) / scale);
    (rect.x..rect.x + rect.w).contains(&x) && (rect.y..rect.y + rect.h).contains(&y)
}

/// Runs on its own thread: resolve the text (may wait on the LLM), then, if
/// DND did not come on meanwhile, play the sound and show the window. A
/// watchdog ends the banner if the page never reports `banner-done`.
fn show_banner(inner: &Arc<Inner>, id: u64, mut b: Banner) {
    if !b.text_ready {
        if let Some(src) = &b.flavor {
            b.text = resolve_flavor(&inner.state, &src.unlock, &src.event);
        } else if let Some((_, offer)) = &b.offer {
            b.text = resolve_offer_flavor(&inner.state, offer);
        }
        b.text_ready = true;
    }
    let sound_cfg = inner.state.cfg.read().unwrap_or_else(|p| p.into_inner()).sound.clone();
    let offer_id = b.offer.as_ref().map(|(oid, _)| *oid);
    // The offer's own window: `offer_seconds` plus its `offer_time` charms, fixed when it was made.
    let offer_seconds = b.offer.as_ref().map_or(0, |(_, o)| o.offer_seconds);
    // For an offer's Reroll button; read here, before the flow lock.
    let tools = if b.kind == BannerKind::QuestOffer { current_tools(&inner.state) } else { Vec::new() };
    {
        let mut f = inner.flow();
        if f.current_id() != Some(id) {
            return;
        }
        let Some(b) = f.presenter.confirm_show(b) else {
            // DND came on while resolving: requeued (with its text) for later,
            // except an offer, which is dropped.
            f.current = None;
            drop(f);
            if let Some(oid) = offer_id {
                drop_offer(inner, oid);
                pump(inner);
            }
            return;
        };
        let Some(win) = inner.window(BANNER) else {
            drop(f);
            finish_banner(inner, id);
            return;
        };
        let muted = inner.toggles.muted.load(Ordering::Relaxed);
        let paths = inner.state.paths.clone();
        sound::play(&b.sound_key, &sound_cfg, &paths.sounds(), muted, move |msg| log(&paths, &msg));
        let _ = win.show();
        if let Err(e) = inner.app.emit_to(BANNER, "banner", payload(id, &b, &tools)) {
            log(&inner.state.paths, &format!("emitting banner failed: {e}"));
        }
        f.banner_hovered = false;
        f.banner_rect = None;
        f.current = Some(Current { id, shown: Some(b), offer: offer_id, answered: false });
    }
    let i = inner.clone();
    let _ = std::thread::Builder::new().name("rpg-banner-clicks".into()).spawn(move || pass_clicks_outside_banner(&i, id));
    // An offer ends by its fuse (or an answer), not by time on screen or hover.
    let limit = if offer_id.is_some() { Duration::from_secs(offer_seconds) + OFFER_WATCHDOG_SLACK } else { BANNER_WATCHDOG };
    let mut deadline = Instant::now() + limit;
    let mut answered = false;
    while Instant::now() < deadline {
        std::thread::sleep(WATCHDOG_POLL);
        let f = inner.flow();
        let Some(c) = f.current.as_ref().filter(|c| c.id == id) else { return };
        if c.answered && !answered {
            answered = true;
            deadline = deadline.min(Instant::now() + ANSWERED_WATCHDOG);
        }
        if f.banner_hovered && offer_id.is_none() {
            deadline = Instant::now() + BANNER_WATCHDOG;
        }
    }
    let unanswered = inner.flow().current.as_ref().is_some_and(|c| c.id == id && !c.answered);
    if let Some(oid) = offer_id.filter(|_| unanswered) {
        // The page never answered (its fuse should have): not the user's pass.
        log(&inner.state.paths, &format!("offer {oid} banner timed out unanswered"));
        drop_offer(inner, oid);
    }
    finish_banner(inner, id);
}


/// While banner `id` shows, let clicks on its transparent glow margin through to the
/// window underneath and keep the frame itself clickable. A window only ignores the
/// mouse as a whole, so this follows the cursor and switches as it crosses the frame.
fn pass_clicks_outside_banner(inner: &Arc<Inner>, id: u64) {
    let Some(win) = inner.window(BANNER) else { return };
    let Some(probe) = platform::PointerProbe::new(&win) else { return };
    let mut ignoring = None;
    while inner.flow().current_id() == Some(id) {
        let frame = inner.flow().banner_rect.unwrap_or(BANNER_FRAME);
        let over = match probe.read() {
            Some(p) => over_rect(p.cursor, p.window, p.scale, &frame),
            None => true, // can't tell: keep the banner clickable
        };
        if ignoring != Some(!over) {
            let _ = win.set_ignore_cursor_events(!over);
            ignoring = Some(!over);
        }
        std::thread::sleep(CLICK_POLL);
    }
}

/// Banner `id`'s page payload. `tools` are the bag's (only an offer looks at them: its Reroll).
fn payload(id: u64, b: &Banner, tools: &[Tool]) -> BannerPayload {
    let reroll = match b.kind {
        BannerKind::QuestOffer => tools.iter().find(|t| t.effect == "reroll"),
        _ => None,
    };
    BannerPayload {
        id,
        kind: match b.kind {
            BannerKind::Achievement | BannerKind::TestAchievement => "achievement",
            BannerKind::LevelUp => "level_up",
            BannerKind::Drop => "drop",
            BannerKind::Curse => "curse",
            BannerKind::AwaySummary => "summary",
            BannerKind::Notice => "notice",
            BannerKind::QuestOffer => "quest_offer",
            BannerKind::QuestChoice => "quest_choice",
        },
        title: b.title.clone(),
        name: b.name.clone(),
        text: b.text.clone(),
        reward: b.reward.clone(),
        tier: b.tier.map(Tier::label),
        quest: b.offer.as_ref().map(|(offer_id, o)| QuestOfferPayload {
            offer_id: *offer_id,
            tier_label: o.tier.label(),
            goal: o.step_labels.join(" → "),
            minutes: o.minutes,
            xp: o.xp,
            multiplier: o.multiplier,
            next_multiplier: o.next_multiplier,
            reward: o.reward,
            passes_left: o.max_passes.saturating_sub(o.passes),
            offer_seconds: o.offer_seconds,
            can_pass: o.can_pass,
            drop_chance: o.drop_chance,
            reroll: reroll.map(|t| t.name.clone()),
            reroll_does: reroll.map(|t| t.does.join(" ")),
        }),
        choices: b
            .choices
            .iter()
            .map(|o| ChoicePayload {
                quest_id: o.quest_id.clone(),
                name: o.name.clone(),
                tier_label: o.tier.label(),
                goal: o.step_labels.join(" → "),
                minutes: o.minutes,
                reward: o.reward,
                text: o.fallback.clone(),
                drop_chance: o.drop_chance,
            })
            .collect(),
    }
}

/// Tell the page banner `id` is gone (DND, withdrawn): reset, with no exit and no `banner-done`.
fn cancel_on_page(inner: &Inner, id: u64) {
    if let Err(e) = inner.app.emit_to(BANNER, "banner-cancel", id) {
        log(&inner.state.paths, &format!("emitting banner-cancel failed: {e}"));
    }
}

/// The runtime, looked up when needed (it is managed after the overlay is built).
fn runtime(inner: &Inner) -> Option<Runtime> {
    let rt = inner.app.try_state::<Runtime>().map(|s| s.inner().clone());
    if rt.is_none() {
        log(&inner.state.paths, "quest offer: runtime not available");
    }
    rt
}

/// Forget offer `id` without counting a pass.
fn drop_offer(inner: &Inner, id: u64) {
    if let Some(rt) = runtime(inner) {
        rt.drop_offer(id);
    }
}

/// A quest offer's text: LLM text when its `flavor` opts in (waits up to
/// `llm.timeout_secs`), else its fallback. Not stored. Call off the UI thread.
fn resolve_offer_flavor(state: &AppState, offer: &Offer) -> String {
    let llm = state.cfg.read().unwrap_or_else(|p| p.into_inner()).llm.clone();
    let tz = local_offset(offer.trigger.ts);
    // Cloned out of the lock, so a live LLM swap never waits on this call.
    let gen = state.gen.read().unwrap_or_else(|p| p.into_inner()).clone();
    catch_unwind(AssertUnwindSafe(|| {
        flavor::render_offer(&offer.name, &offer.fallback, &offer.flavor, &offer.trigger, &llm, gen.as_deref(), tz)
    }))
    .unwrap_or_else(|p| {
        log(&state.paths, &format!("flavor for quest {} panicked: {}", offer.quest_id, panic_message(&*p)));
        offer.fallback.clone()
    })
}

/// End banner `id` (no-op if it already ended or was requeued) and show what's next.
fn finish_banner(inner: &Arc<Inner>, id: u64) {
    {
        let mut f = inner.flow();
        if f.current_id() != Some(id) {
            return;
        }
        f.current = None;
        f.banner_hovered = false;
        f.presenter.banner_done();
        if let Some(w) = inner.window(BANNER) {
            let _ = w.hide();
        }
    }
    pump(inner);
}

/// The announcement line for an unlock that is about to get a banner: LLM text
/// for `flavor = llm` rules (waits up to `llm.timeout_secs`), else the rule's
/// fallback. Stored with the unlock so it never changes. Call off the UI thread.
pub fn resolve_flavor(state: &AppState, unlock: &Unlock, ev: &Event) -> String {
    let rule = state
        .rules
        .read()
        .unwrap_or_else(|p| p.into_inner())
        .list
        .iter()
        .find(|r| r.id == unlock.base_rule_id) // `rule_id` is `id.tier` for ladder steps
        .cloned();
    // The rule was removed since the unlock: nothing to say beyond its name.
    let Some(rule) = rule else { return String::new() };
    let llm = state.cfg.read().unwrap_or_else(|p| p.into_inner()).llm.clone();
    let gen = state.gen.read().unwrap_or_else(|p| p.into_inner()).clone();
    let tz = local_offset(ev.ts);
    let text = catch_unwind(AssertUnwindSafe(|| flavor::render(&rule, unlock, ev, &llm, gen.as_deref(), tz)))
        .unwrap_or_else(|p| {
            log(&state.paths, &format!("flavor for {} panicked: {}", rule.id, panic_message(&*p)));
            rule.fallback.clone()
        });
    if let Err(e) = state.store.set_unlock_flavor(unlock.unlock_id, &text) {
        log(&state.paths, &format!("storing flavor for unlock {} failed: {e:#}", unlock.unlock_id));
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reroll_refusals_go_to_the_banner_others_to_a_notice() {
        assert_eq!(refusal_route("reroll", Some(7)), RefusalRoute::Banner(7));
        assert_eq!(refusal_route("reroll", None), RefusalRoute::Notice, "no offer showing");
        assert_eq!(refusal_route("quest_time", Some(7)), RefusalRoute::Notice);
        assert_eq!(refusal_route("chain_ward", None), RefusalRoute::Notice);
    }
    use anyhow::Result;
    use rpg_core::config::Config;
    use rpg_core::engine;
    use rpg_core::event::{EventKind, Source};
    use rpg_core::flavor::TextGen;
    use rpg_core::rules::{parse_rule, Rules};
    use rpg_core::store::Store;
    use std::sync::RwLock;

    struct FakeGen;
    impl TextGen for FakeGen {
        fn generate(&self, _prompt: &str, _t: Duration) -> Result<String> {
            Ok("FAKE FLAVOR".into())
        }
    }

    fn state(flavor: &str, gen: Option<Arc<dyn TextGen>>) -> (tempfile::TempDir, AppState) {
        let rule = parse_rule(&format!(
            r#"
id = "first_push"
name = "First Push"
tier = "bronze"
trigger = ["push"]
counter = {{ type = "first", scope = "ever" }}
repeatable = false
fallback = "STATIC"
flavor = {flavor}
"#
        ))
        .unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let paths = Paths::from_home(Some(tmp.path().to_path_buf())).unwrap();
        let st = AppState {
            paths,
            store: Arc::new(Store::open_in_memory().unwrap()),
            rules: Arc::new(RwLock::new(Rules { list: vec![rule], ..Default::default() })),
            cfg: Arc::new(RwLock::new(Config::default())),
            gen: Arc::new(RwLock::new(gen)),
        };
        (tmp, st)
    }

    /// Run one push through the engine; return its event and unlock.
    fn unlock_once(st: &AppState) -> (Event, Unlock) {
        let ev = Event::new(EventKind::Push, Source::Git, Some("r".into()), serde_json::json!({}));
        let rules = st.rules.read().unwrap().clone();
        let cfg = st.cfg.read().unwrap().clone();
        let out = engine::process(&st.store, &rules, &cfg, &ev, &[], local_offset(ev.ts)).unwrap();
        let u = out.unlocks.into_iter().next().expect("unlocked");
        (ev, u)
    }

    #[test]
    fn llm_flavor_resolved_and_stored_for_banner() {
        let (_t, st) = state(r#"{ type = "llm", prompt = "Rewrite {fallback} {context}" }"#, Some(Arc::new(FakeGen)));
        let (ev, u) = unlock_once(&st);
        assert_eq!(st.store.list_unlocks().unwrap()[0].flavor_text, None, "not rendered at processing time");
        assert_eq!(resolve_flavor(&st, &u, &ev), "FAKE FLAVOR");
        assert_eq!(st.store.list_unlocks().unwrap()[0].flavor_text.as_deref(), Some("FAKE FLAVOR"));
    }

    #[test]
    fn static_flavor_uses_fallback() {
        let (_t, st) = state(r#"{ type = "static" }"#, Some(Arc::new(FakeGen)));
        let (ev, u) = unlock_once(&st);
        assert_eq!(resolve_flavor(&st, &u, &ev), "STATIC");
        assert_eq!(st.store.list_unlocks().unwrap()[0].flavor_text.as_deref(), Some("STATIC"));
    }

    #[test]
    fn ladder_step_flavor_finds_its_rule() {
        let (_t, st) = state(r#"{ type = "static" }"#, None);
        let ladder = parse_rule(
            r#"
id = "pusher"
name = "Pusher"
trigger = ["push"]
counter = { type = "lifetime" }
tiers = [{ tier = "bronze", at = 1 }, { tier = "silver", at = 5 }]
fallback = "LADDER"
"#,
        )
        .unwrap();
        st.rules.write().unwrap().list = vec![ladder];
        let (ev, u) = unlock_once(&st);
        assert_eq!(u.rule_id, "pusher.bronze", "unlock key is the step id");
        assert_eq!(resolve_flavor(&st, &u, &ev), "LADDER");
        assert_eq!(st.store.list_unlocks().unwrap()[0].flavor_text.as_deref(), Some("LADDER"));
    }

    fn test_offer(quest_id: &str, name: &str) -> Offer {
        let ev = Event::new(EventKind::Commit, Source::Git, Some("r".into()), serde_json::json!({}));
        Offer {
            quest_id: quest_id.into(),
            name: name.into(),
            tier: Tier::Gold,
            fallback: "Go.".into(),
            flavor: rpg_core::rules::Flavor::Static,
            minutes: 15,
            step_labels: vec!["push".into(), "pr_opened".into()],
            xp: 400,
            multiplier: 1.5,
            next_multiplier: 2.0,
            reward: 600,
            passes: 1,
            max_passes: 3,
            has_github_step: true,
            trigger: ev,
            binding: Default::default(),
            steps: vec![],
            can_pass: false,
            drop_chance: 0.6,
            offer_seconds: 90,
        }
    }

    #[test]
    fn choice_payload_lists_every_offer() {
        let mut p = Presenter::new();
        p.choice(7, vec![test_offer("a", "A"), test_offer("b", "B"), test_offer("c", "C")]);
        let b = p.next_banner().unwrap();
        let v = serde_json::to_value(payload(3, &b, &[])).unwrap();
        assert_eq!(v["kind"], "quest_choice");
        assert_eq!(v["quest"]["offer_id"], 7);
        let ids: Vec<_> = v["choices"].as_array().unwrap().iter().map(|c| c["quest_id"].as_str().unwrap()).collect();
        assert_eq!(ids, ["a", "b", "c"]);
        assert_eq!(v["choices"][1]["goal"], "push → pr_opened");
        assert_eq!(v["choices"][1]["text"], "Go.");
        assert_eq!(v["choices"][1]["tier_label"], "Gold");
        assert_eq!((v["choices"][1]["minutes"].as_u64(), v["choices"][1]["reward"].as_u64()), (Some(15), Some(600)));
        assert_eq!(v["choices"][1]["drop_chance"], 0.6);
    }

    #[test]
    fn offer_payload_carries_the_quest_fields() {
        let offer = test_offer("ship_it", "Ship It");
        let mut p = Presenter::new();
        p.offer(9, offer);
        let b = p.next_banner().unwrap();
        let v = serde_json::to_value(payload(3, &b, &[])).unwrap();
        assert_eq!(v["kind"], "quest_offer");
        assert_eq!(v["tier"], "Gold");
        assert_eq!(
            v["quest"],
            serde_json::json!({
                "offer_id": 9, "tier_label": "Gold", "goal": "push → pr_opened", "minutes": 15, "xp": 400,
                "multiplier": 1.5, "next_multiplier": 2.0, "reward": 600, "passes_left": 2, "offer_seconds": 90,
                "can_pass": false, "drop_chance": 0.6, "reroll": null, "reroll_does": null
            })
        );
        let mut p = Presenter::new();
        p.notice(false, "x", "y");
        let v = serde_json::to_value(payload(4, &p.next_banner().unwrap(), &[])).unwrap();
        assert!(v["quest"].is_null(), "other banners carry no quest");
        assert!(v["choices"].as_array().unwrap().is_empty());
    }

    #[test]
    fn banner_window_leaves_room_for_the_glow() {
        let css = include_str!("../../../ui/overlay/overlay.css");
        assert!(css.contains(&format!("inset: {BANNER_INSET}px")), "overlay.css .ach-b inset != BANNER_INSET");
        assert!(css.contains("min-height: 200px") && css.contains("max-height: 380px"), "overlay.css .ach-b height range");
        // The frame is 540 wide and at most 380 tall, with room for the strongest glow (32px) around it.
        assert_eq!((BANNER_SIZE.0 - 2.0 * BANNER_INSET, BANNER_SIZE.1 - 2.0 * BANNER_INSET), (540.0, 380.0));
        assert_eq!((BANNER_FRAME.x, BANNER_FRAME.y, BANNER_FRAME.w, BANNER_FRAME.h), (BANNER_INSET, BANNER_INSET, 540.0, 200.0));
    }

    #[test]
    fn cursor_is_over_banner_only_inside_its_frame() {
        // Window at (100, 50) on a 150% display; a frame grown to 260 tall spans x 160..970, y 110..500.
        let frame = Rect { h: 260.0, ..BANNER_FRAME };
        let over = |x, y| over_rect((x, y), (100.0, 50.0), 1.5, &frame);
        assert!(over(160.0, 110.0) && over(969.0, 499.0) && over(500.0, 450.0));
        assert!(!over(159.0, 200.0), "left glow margin");
        assert!(!over(500.0, 105.0), "top glow margin");
        assert!(!over(970.0, 200.0), "right glow margin");
        assert!(!over(500.0, 500.0), "below the frame");
    }

    #[test]
    fn banner_rect_payload_parses() {
        let p = serde_json::from_str::<BannerRectPayload>(r#"{"id":3,"rect":{"x":40,"y":40,"w":540,"h":251.5}}"#).unwrap();
        assert_eq!((p.id, p.rect), (3, Rect { x: 40.0, y: 40.0, w: 540.0, h: 251.5 }));
    }

    #[test]
    fn toast_window_hides_on_its_own_timer() {
        // The pill no longer lives in the toast window, so a quest doesn't hold it up.
        let t0 = Instant::now();
        assert!(!should_hide_toasts(t0, t0 + TOAST_HIDE_AFTER - Duration::from_millis(1)));
        assert!(should_hide_toasts(t0, t0 + TOAST_HIDE_AFTER));
        assert!(should_hide_toasts(t0, t0 + Duration::from_secs(60)));
        assert!(!should_hide_toasts(t0 + Duration::from_secs(1), t0), "a toast newer than now never hides");
    }

    #[test]
    fn every_overlay_window_has_the_overlay_capability() {
        let cap = include_str!("../capabilities/overlay.json");
        for w in [TOAST, BANNER, PILL] {
            assert!(cap.contains(&format!("\"{w}\"")), "{w} missing from capabilities/overlay.json");
        }
    }

    #[test]
    fn pill_size_fits_the_closed_pill() {
        assert_eq!(PILL_SIZE, (270.0 + 2.0 * PILL_MARGIN, 34.0 + 2.0 * PILL_MARGIN));
    }

    #[test]
    fn toast_ready_resends_pill_height() {
        assert_eq!(pill_height(Some(Rect { x: 8.0, y: 8.0, w: 270.0, h: 34.0 })), Some(34.0));
        assert_eq!(pill_height(None), None);
    }

    #[test]
    fn quest_payload_carries_the_view() {
        use rpg_core::quests::state::{QuestStatus, StepView};
        let deadline = chrono::DateTime::from_timestamp_millis(1_800_000_000_123).unwrap();
        let view = QuestView {
            row_id: 7,
            quest_id: "ship_it".into(),
            name: "Ship It".into(),
            tier: Tier::Platinum,
            deadline,
            steps: vec![StepView { label: "Push".into(), have: 1, need: 1 }, StepView { label: "Open a PR".into(), have: 0, need: 1 }],
            reward: 1200,
            multiplier: 1.5,
            status: QuestStatus::Checking,
            has_github_step: true,
        };
        let v = serde_json::to_value(quest_payload(&view, &[])).unwrap();
        assert_eq!(
            v,
            serde_json::json!({
                "row_id": 7, "status": "checking", "name": "Ship It", "tier_label": "Platinum",
                "deadline_ms": 1_800_000_000_123_i64, "reward": 1200, "multiplier": 1.5, "tools": [],
                "steps": [{ "label": "Push", "have": 1, "need": 1 }, { "label": "Open a PR", "have": 0, "need": 1 }]
            })
        );
        for (s, want) in [
            (QuestStatus::Active, "active"),
            (QuestStatus::Completed, "completed"),
            (QuestStatus::Failed, "failed"),
            (QuestStatus::Cancelled, "cancelled"),
        ] {
            assert_eq!(quest_payload(&QuestView { status: s, ..view.clone() }, &[]).status, want);
        }
    }

    fn tool(effect: &'static str, name: &str, count: u32) -> Tool {
        Tool { effect, name: name.into(), count, does: vec![format!("{name} does a thing.")] }
    }

    #[test]
    fn quest_payload_carries_tools() {
        use rpg_core::quests::state::{QuestStatus, StepView};
        let view = QuestView {
            row_id: 1,
            quest_id: "q".into(),
            name: "Q".into(),
            tier: Tier::Bronze,
            deadline: chrono::DateTime::from_timestamp_millis(0).unwrap(),
            steps: vec![StepView { label: "Push".into(), have: 0, need: 1 }],
            reward: 10,
            multiplier: 1.0,
            status: QuestStatus::Active,
            has_github_step: false,
        };
        let tools = [tool("reroll", "Reroll Die", 1), tool("quest_time", "Hourglass", 2), tool("chain_ward", "Ward of the Chain", 1)];
        let v = serde_json::to_value(quest_payload(&view, &tools)).unwrap();
        assert_eq!(
            v["tools"],
            serde_json::json!([
                { "effect": "quest_time", "name": "Hourglass", "count": 2, "does": ["Hourglass does a thing."] },
                { "effect": "chain_ward", "name": "Ward of the Chain", "count": 1, "does": ["Ward of the Chain does a thing."] }
            ]),
            "the pill has no use for a reroll"
        );
    }

    #[test]
    fn offer_payload_carries_reroll() {
        let tools = [tool("reroll", "Reroll Die", 2), tool("quest_time", "Hourglass", 1)];
        let mut p = Presenter::new();
        p.offer(9, test_offer("ship_it", "Ship It"));
        let v = serde_json::to_value(payload(3, &p.next_banner().unwrap(), &tools)).unwrap();
        assert_eq!(v["quest"]["reroll"], "Reroll Die");
        assert_eq!(v["quest"]["reroll_does"], "Reroll Die does a thing.", "the button's tooltip");
        let mut p = Presenter::new();
        p.offer(9, test_offer("ship_it", "Ship It"));
        let v = serde_json::to_value(payload(3, &p.next_banner().unwrap(), &tools[1..])).unwrap();
        assert!(v["quest"]["reroll"].is_null(), "no die, no button");
        let mut p = Presenter::new();
        p.choice(7, vec![test_offer("a", "A"), test_offer("b", "B")]);
        let v = serde_json::to_value(payload(3, &p.next_banner().unwrap(), &tools)).unwrap();
        assert!(v["quest"]["reroll"].is_null(), "a choice has no reroll");
    }

    #[test]
    fn reduced_motion_stops_the_completed_pill_sweep() {
        // The override must match the base rule's specificity (`:is()` counts its argument).
        let css = include_str!("../../../ui/overlay/overlay.css");
        let reduced = &css[css.find("prefers-reduced-motion").unwrap()..];
        let sel = r#".qp.won:is([data-tier="Platinum"], [data-tier="Legendary"], [data-tier="Celestial"])::after"#;
        assert!(css[..css.len() - reduced.len()].contains(sel), "base sweep rule moved");
        assert!(reduced.contains(&format!("{sel} {{ animation: none; }}")), "reduced motion leaves the completed pill sweeping");
    }

    #[test]
    fn pill_bounds_on_150_percent() {
        let area = Area { x: 0.0, y: 0.0, w: 1920.0, h: 1040.0 };
        let rect = Rect { x: 8.0, y: 8.0, w: 270.0, h: 34.0 };
        // (270 + 16) × 1.5 = 429, (34 + 16) × 1.5 = 75; corner = (1920 − 24, 1040 − 24).
        assert_eq!(pill_bounds(area, 1.5, &rect), (1467, 941, 429, 75));
    }

    #[test]
    fn pill_bounds_on_a_secondary_origin() {
        let area = Area { x: -1280.0, y: 200.0, w: 1280.0, h: 984.0 };
        let rect = Rect { x: 8.0, y: 8.0, w: 300.0, h: 150.0 };
        // Right edge 0, bottom 1184; corner (−16, 1168); size 316 × 166.
        assert_eq!(pill_bounds(area, 1.0, &rect), (-332, 1002, 316, 166));
    }

    #[test]
    fn pill_window_shares_the_toast_corner() {
        let area = Area { x: 0.0, y: 0.0, w: 2560.0, h: 1400.0 };
        let (cx, cy) = toast_corner(area, 1.25);
        let (x, y, w, h) = pill_bounds(area, 1.25, &Rect { x: 0.0, y: 0.0, w: 270.0, h: 34.0 });
        assert_eq!(((x + w as i32) as f64, (y + h as i32) as f64), (cx.round(), cy.round()));
    }

    #[test]
    fn pill_stays_inside_its_window_margin() {
        let css = include_str!("../../../ui/overlay/overlay.css");
        assert!(css.contains(&format!(".pillbox {{ position: fixed; right: {PILL_MARGIN}px; bottom: {PILL_MARGIN}px; }}")));
        assert!(css.contains("box-shadow: 0 0 6px color-mix(in srgb, var(--q) 55%, transparent)"), "resting glow");
        assert!(css.contains("@keyframes qp-hurry { 50% { box-shadow: 0 0 7px 1px var(--q);"), "hurry glow");
        assert!(css.contains(".qp.won { box-shadow: 0 0 7px 1px var(--tier); }"), "completed glow (split out of the shared .xp.ach rule)");
        assert!(css.contains("@keyframes qp-pop { 50% { transform: scale(1.03); } }"));
        assert!(css.contains("@keyframes qp-in { from { opacity: 0; transform: scale(.96); }"));
        assert!(!css.contains("calc(var(--glow) * .7)"), "the old glow reach is gone");
    }

    #[test]
    fn pill_size_changes_settle_before_reporting() {
        // Every class change that animates the pill's width goes through `settle` (or `growThen`),
        // so the window resizes once at the end, not on every frame of the transition.
        let js = include_str!("../../../ui/overlay/overlay.js");
        let bare = js.lines().filter(|l| l.contains("classList.remove(\"checking\")") && !l.contains("settle(")).count();
        assert_eq!(bare, 0, "a `checking` removal outside settle() resizes the pill window every frame");
    }

    #[test]
    fn pill_rect_report_may_be_null() {
        assert_eq!(serde_json::from_str::<Option<PillReport>>("null").unwrap(), None);
        let r = serde_json::from_str::<Option<PillReport>>(r#"{"x":1,"y":2.5,"w":3,"h":4}"#).unwrap();
        assert_eq!(r, Some(PillReport { rect: Rect { x: 1.0, y: 2.5, w: 3.0, h: 4.0 }, room: None }));
        let r = serde_json::from_str::<PillReport>(r#"{"x":1,"y":2,"w":3,"h":4,"room":{"w":5,"h":6}}"#).unwrap();
        assert_eq!(r.room, Some(Size { w: 5.0, h: 6.0 }));
    }

    #[test]
    fn pill_window_grows_once_and_never_shrinks_when_clipped() {
        let closed = PillReport { rect: Rect { x: 8.0, y: 8.0, w: 270.0, h: 34.0 }, room: Some(Size { w: 300.0, h: 140.0 }) };
        let room = pill_room(true, None, &closed);
        assert_eq!(room, Size { w: 300.0, h: 140.0 }, "sized for the open card from the first report");
        // Opening and closing again fit inside: no resize, only the region changes.
        let open = PillReport { rect: Rect { x: 8.0, y: 8.0, w: 300.0, h: 140.0 }, room: Some(Size { w: 300.0, h: 140.0 }) };
        assert_eq!(pill_room(true, Some(room), &open), room);
        assert_eq!(pill_room(true, Some(room), &PillReport { room: None, ..closed }), room);
        // A taller card (another step) grows it.
        let taller = PillReport { rect: Rect { x: 8.0, y: 8.0, w: 300.0, h: 160.0 }, room: None };
        assert_eq!(pill_room(true, Some(room), &taller), Size { w: 300.0, h: 160.0 });
    }

    #[test]
    fn pill_window_follows_the_pill_without_a_region() {
        let closed = PillReport { rect: Rect { x: 8.0, y: 8.0, w: 270.0, h: 34.0 }, room: Some(Size { w: 300.0, h: 140.0 }) };
        assert_eq!(pill_room(false, Some(Size { w: 300.0, h: 140.0 }), &closed), Size { w: 270.0, h: 34.0 });
    }
}
