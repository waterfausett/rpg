# Quest Pill Window Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Give the quest pill its own always-clickable window, sized to the pill plus 8px, so the toast window is click-through for good and the `rpg-pill-clicks` poll goes away.

**Architecture:** A third overlay window, `pill`, shows only the pill (`ui/overlay/pill.html`, a `pill` mode in `overlay.js`). The page reports the pill's size through `quest-pill-rect` only at stable moments: before a change that grows the pill (it measures the target on an off-screen clone and waits for the app's `quest-pill-sized` reply), and after a change that shrinks it (on `transitionend`). Rust moves and sizes the window on the main thread, keeping its bottom-right corner on the toast window's, and forwards the pill height to the toast page so the exp toasts stack above it.

**Tech Stack:** Rust, Tauri 2, `windows-sys` 0.61, plain HTML/CSS/JS overlay pages.

**Spec:** `docs/superpowers/specs/2026-11-29-quest-pill-window-design.md`

## Global Constraints

- Pill window margin: **8px** on every side of the pill (`PILL_MARGIN = 8.0`), matching the pill's `right: 8px; bottom: 8px` in the page.
- Fitted glow: `.qp` resting `box-shadow: 0 0 6px color-mix(in srgb, var(--q) 55%, transparent)`; hurry peak and completed `0 0 7px 1px` (`var(--q)` / `var(--tier)`).
- Completed pop: `scale(1.03)` at 50% (was 1.08). Entry: no `translateY`; `from { opacity: 0; transform: scale(.96); }`.
- The pill window is never click-through. The toast window is click-through from creation and nothing changes it.
- Banners are untouched: `pass_clicks_outside_banner`, `PointerProbe` and `over_rect` stay.
- Window moves/resizes run on the main thread (`AppHandle::run_on_main_thread`); on Windows one `SetWindowPos` call sets position and size together.
- *Plan decision (spec said the toast page listens to `quest-pill-rect` itself):* Rust forwards the height to the toast page as `quest-pill-height`, so it can also re-send it when the toast page loads late.

## Review Focus

1. **Card clicked open and shut quickly** (twice within 250ms): the window must end at the closed size, not stuck at the card's size, and the card must never draw cut off. Manual check in Task 3.
2. **Quest ends or is replaced while the card is open:** `endPill` closes the card, then the pill fades and reports `null`; the window must hide even though a close transition was in flight. Manual check in Task 3.
3. **Restart mid-quest:** the pill page and the toast page can load after the startup quest update; the pill must appear and the exp toasts must start above it. Rust test in Task 2 (`toast_ready_resends_pill_height`), manual check in Task 3.
4. **No reply to the grow request** (dropped event): the page must still open the card after a 150ms timeout. Manual check in Task 3 (comment out the reply emit once).
5. **150% display scale:** window size and corner must use the monitor's scale. Rust test in Task 1 (`pill_bounds_on_150_percent`).

---

### Task 1: Window geometry and a single move-and-size call

**Files:**
- Modify: `crates/rpg-app/src/overlay.rs` (`place_windows`, new geometry fns, tests)
- Modify: `crates/rpg-app/src/platform.rs` (new `set_bounds`)

**Interfaces:**
- Produces: `struct Area { x: f64, y: f64, w: f64, h: f64 }` (physical work area); `fn toast_corner(area: Area, scale: f64) -> (f64, f64)` (physical bottom-right of the toast window); `fn pill_bounds(area: Area, scale: f64, rect: &Rect) -> (i32, i32, u32, u32)` (physical x, y, w, h of the pill window; uses only `rect.w`/`rect.h`); `const PILL_MARGIN: f64 = 8.0`; `platform::set_bounds(win: &tauri::WebviewWindow, x: i32, y: i32, w: u32, h: u32) -> anyhow::Result<()>`.

- [ ] **Step 1: Write the failing tests** in `overlay.rs` `mod tests`:

```rust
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
```

- [ ] **Step 2: Run them to see them fail**

Run: `cargo test -p rpg-app pill_` — Expected: compile error, `Area` / `pill_bounds` not found.

- [ ] **Step 3: Implement `Area`, `toast_corner`, `pill_bounds`, `PILL_MARGIN`** in `overlay.rs`. `toast_corner` = `(x + w − MARGIN·s, y + h − MARGIN·s)`. `pill_bounds`: size = `round((rect.w + 2·PILL_MARGIN)·s)` × `round((rect.h + 2·PILL_MARGIN)·s)`, position = corner − size, rounding the corner first. Rewrite `place_windows`' toast branch to position at `toast_corner − TOAST_SIZE·s`, building the `Area` from `mon.work_area()`.

- [ ] **Step 4: Implement `platform::set_bounds`.** Windows: `SetWindowPos(hwnd, null, x, y, w, h, SWP_NOZORDER | SWP_NOACTIVATE)` (`Win32_UI_WindowsAndMessaging`, already enabled), bail on 0. Doc comment: call on the main thread; one call so the bottom-right corner doesn't jump. Elsewhere: `set_size(PhysicalSize)` then `set_position(PhysicalPosition)`.

- [ ] **Step 5: Run the tests**

Run: `cargo test -p rpg-app` — Expected: all pass (the existing overlay tests too).

- [ ] **Step 6: Commit** — `git commit -m "Overlay: pill window geometry and a single move-and-size call (#66)"`

---

### Task 2: The `pill` window in Rust; drop the pill poll

**Files:**
- Modify: `crates/rpg-app/src/overlay.rs`
- Modify: `crates/rpg-app/capabilities/overlay.json` (`"windows": ["toast", "banner", "pill"]`)

**Interfaces:**
- Consumes: `pill_bounds`, `Area`, `platform::set_bounds` (Task 1).
- Produces (events the pages in Task 3 rely on):
  - page → app `quest-pill-rect`: `Rect | null` (unchanged shape; now sent by the pill page).
  - app → pill `quest-pill-sized`: `{ w: f64, h: f64 }`, the rect's `w`/`h`, sent after every resize.
  - app → toast `quest-pill-height`: `f64 | null` (the pill's CSS height, `null` with no pill).
  - page → app `overlay-ready` with `window: "pill"`; app → pill `quest` (unchanged payload); page → app `quest-card-open` (now applies to the pill window).
- Produces (Rust): `const PILL: &str = "pill"`, `const PILL_SIZE: (f64, f64) = (286.0, 50.0)` (closed pill + margin, before the first report), `Flow::pill_ready: bool`, `fn should_hide_toasts(last_toast: Instant, now: Instant) -> bool`, `fn fit_pill_window(inner: &Arc<Inner>, rect: Rect)`.

- [ ] **Step 1: Write the failing tests**

```rust
#[test]
fn every_overlay_window_has_the_overlay_capability() {
    let cap = include_str!("../capabilities/overlay.json");
    for w in [TOAST, BANNER, PILL] {
        assert!(cap.contains(&format!("\"{w}\"")), "{w} missing from capabilities/overlay.json");
    }
}

#[test]
fn toast_window_hides_on_its_own_timer() {
    // Replaces `toast_window_stays_up_while_quest_active`: the pill no longer lives there.
    let t0 = Instant::now();
    assert!(!should_hide_toasts(t0, t0 + TOAST_HIDE_AFTER - Duration::from_millis(1)));
    assert!(should_hide_toasts(t0, t0 + TOAST_HIDE_AFTER));
    assert!(!should_hide_toasts(t0 + Duration::from_secs(1), t0), "a toast newer than now never hides");
}

#[test]
fn pill_size_fits_the_closed_pill() {
    assert_eq!(PILL_SIZE, (270.0 + 2.0 * PILL_MARGIN, 34.0 + 2.0 * PILL_MARGIN));
}
```

Also add `toast_ready_resends_pill_height`: extract `fn pill_height(rect: Option<Rect>) -> Option<f64>` (`rect.map(|r| r.h)`) and assert `pill_height(Some(Rect { x: 8.0, y: 8.0, w: 270.0, h: 34.0 })) == Some(34.0)` and `pill_height(None) == None`; the `overlay-ready` toast branch must emit `quest-pill-height` with `pill_height(f.pill_rect)`.

Delete `toast_window_stays_up_while_quest_active` and `cursor_over_pill`.

- [ ] **Step 2: Run them to see them fail**

Run: `cargo test -p rpg-app` — Expected: compile errors (`PILL`, `PILL_SIZE`, new `should_hide_toasts` signature).

- [ ] **Step 3: Build and wire the pill window.**
  - `OverlaySink::new`: `build_window(app, paths, PILL, "overlay/pill.html", PILL_SIZE)`; position it with `pill_bounds` from the primary monitor and a `Rect` of the closed pill (`w: 270, h: 34`) inside `place_windows`.
  - `overlay-ready`: `PILL => f.pill_ready = true` and re-emit the current quest there (move the existing toast branch's `emit_quest`). `TOAST` branch: emit `quest-pill-height` with `pill_height(f.pill_rect)`.
  - `emit_quest`: show and emit to `PILL` (guarded by `pill_ready` in `quest_update`, replacing `toast_ready`).
  - `quest-pill-rect`: store `f.pill_rect`; forward `quest-pill-height` to `TOAST`; on `Some(r)` call `fit_pill_window`; on `None` after a non-live ending, clear `f.quest` and hide `PILL` (not `TOAST`).
  - `fit_pill_window`: `run_on_main_thread` → read `primary_monitor()` work area and scale → `platform::set_bounds(pill_bounds(...))` (log errors) → `emit_to(PILL, "quest-pill-sized", { w, h })`. Do not hold the flow lock while posting.
  - `quest-card-open`: target `PILL`.
- [ ] **Step 4: Remove the poll.** Delete `pass_clicks_outside_pill`, `Flow::pill_polling` and its spawn in `quest_update`. `toasts_idle` becomes `self.last_toast.is_none_or(|t| should_hide_toasts(t, now))`. Update the `CLICK_POLL` doc to say banners only, and the module doc to name three windows.

- [ ] **Step 5: Run the tests**

Run: `cargo test -p rpg-app` — Expected: all pass. Run `cargo build -p rpg-app` — Expected: no warnings about unused items.

- [ ] **Step 6: Commit** — `git commit -m "Overlay: the quest pill gets its own window; drop the pill click poll (#66)"`

The app is not usable between this task and Task 3 (the pill page doesn't exist yet).

---

### Task 3: Pill page, toast offset, fitted glow; manual checks

**Files:**
- Create: `ui/overlay/pill.html` (like `toast.html`: `<body data-overlay="pill">`, `<div class="pillbox" id="pillbox"></div>`)
- Modify: `ui/overlay/overlay.js`, `ui/overlay/overlay.css`
- Modify: `crates/rpg-app/src/overlay.rs` (CSS tests)
- Modify: `docs/manual-checklist.md` ("Timer pill and card")

**Interfaces:**
- Consumes: the events listed in Task 2.
- Produces: CSS `.pillbox { position: fixed; right: 8px; bottom: 8px; }`; `.qp.measuring` (with `.qp.measuring *`: `transition: none !important; animation: none !important;`, plus `position: absolute; right: 0; bottom: 0; visibility: hidden;`); `.toasts` `bottom: calc(8px + var(--pill-h, 0px)); transition: bottom .25s ease;`.

- [ ] **Step 1: Write the failing CSS tests** in `overlay.rs` `mod tests`, in the style of `reduced_motion_stops_the_completed_pill_sweep`:

```rust
#[test]
fn pill_stays_inside_its_window_margin() {
    let css = include_str!("../../../ui/overlay/overlay.css");
    assert!(css.contains(&format!(".pillbox {{ position: fixed; right: {PILL_MARGIN}px; bottom: {PILL_MARGIN}px; }}")));
    assert!(css.contains("box-shadow: 0 0 6px color-mix(in srgb, var(--q) 55%, transparent)"), "resting glow");
    assert!(css.contains("@keyframes qp-hurry { 50% { box-shadow: 0 0 7px 1px var(--q);"), "hurry glow");
    assert!(css.contains("@keyframes qp-pop { 50% { transform: scale(1.03); } }"));
    assert!(css.contains("@keyframes qp-in { from { opacity: 0; transform: scale(.96); }"));
    assert!(css.contains(".qp.won { box-shadow: 0 0 7px 1px var(--tier); }"), "completed glow (split out of the shared .xp.ach rule)");
    assert!(!css.contains("calc(var(--glow) * .7)"), "the old glow reach is gone");
}
```

- [ ] **Step 2: Run it to see it fail**

Run: `cargo test -p rpg-app pill_stays_inside` — Expected: FAIL on the `.pillbox` assertion.

- [ ] **Step 3: CSS.** Apply the Global Constraints values; add `.pillbox`, `.qp.measuring`, the `.toasts` offset. Keep the reduced-motion block working (it sets `animation: none` on the pill). Update the `.qp` comment: the pill now lives alone in the pill window.

- [ ] **Step 4: `overlay.js` pill mode.** Move the pill code to run for `mode === "pill"` and insert into `#pillbox` instead of `#toasts`. Changes to the pill logic:
  - `reportRect()` is suppressed while `pill.settling` is set.
  - `targetSize(open, checking)`: clone `pill.el`, set the `open` / `checking` classes, add `measuring`, append to `#pillbox`, read `offsetWidth/offsetHeight`, remove.
  - `growThen(size, apply)`: if `size` exceeds the last reported `w` or `h`, emit `quest-pill-rect` with the larger of each, wait for `quest-pill-sized` with matching `w`/`h` or 150ms, then `apply()`; else `apply()` at once.
  - After `apply()`, set `pill.settling` until a `transitionend` for `width` or `grid-template-rows` (on the pill or its `.more`), or 400ms, then clear it and `reportRect()`, which reports the smaller size after a close.
  - `setOpen(open)` and the `checking` toggle in `onQuest` go through `growThen(targetSize(...), ...)`. `setOpen` emits `quest-card-open` when it applies the class, as today.
  - `removePill()` clears `settling` and its timer before its `null` report.
- [ ] **Step 5: Toast mode** listens to `quest-pill-height` and sets `--pill-h` on `#toasts` to `(h + 8) + "px"`, or `"0px"` for `null`. Drop the quest listener and the `blur` handler from toast mode; the pill mode gets the `blur` → `setOpen(false)` handler.

- [ ] **Step 6: Run the tests**

Run: `cargo test -p rpg-app` — Expected: all pass.

- [ ] **Step 7: Update `docs/manual-checklist.md` "Timer pill and card"**, replacing line 81's second sentence and adding after line 82:
  - `Clicks pass through everywhere except the pill and about 8px around it, including the exp pills and the empty space above the pill.`
  - `Opening the card: it never draws cut off, and the exp toasts move up with it; closing: they ease back down once it has closed.`
  - `Click the pill open and shut twice quickly: it ends closed, and clicks just above it pass through again.`
  - `A quest that ends or is replaced with the card open: the card closes, the pill fades, and nothing catches clicks afterwards.`
  - `On a 150% display: the pill sits 16px from the work area's corner and nothing is cut off.`

- [ ] **Step 8: Run the app and walk the checklist section** with a quest file using `chance = 1.0`, `cooldown_hours = 0`, `min_gap_minutes = 0` (as the Quests section of the checklist says). Also check Review Focus 3 (restart mid-quest) and 4 (comment out the `quest-pill-sized` emit once: the card still opens). Report what passed and what didn't.

- [ ] **Step 9: Commit** — `git commit -m "Overlay: pill page, exp toasts stack above the pill window, fitted glow (#66)"`
