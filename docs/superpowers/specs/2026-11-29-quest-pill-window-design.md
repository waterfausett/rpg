# Quest pill window (#66)

## Intent

Windows hit-tests an overlay window as a whole: it is either click-through everywhere or catches the mouse everywhere,
and the page can't hand a click on to the window below after it has caught it. The toast window holds both the exp
toasts (must stay click-through) and the quest pill (must catch clicks), so `pass_clicks_outside_pill` polls the cursor
every 40 ms for the whole quest and flips `set_ignore_cursor_events` as it crosses the pill. Each flip makes tao rewrite
the window style.

The fix removes the mixed window instead of replacing the poll: the pill gets its own small window that always catches
the mouse, and the toast window is always click-through. This is a cleanup. #58 already fixed the crashes around quest
completion.

## Goals

- A new `pill` overlay window, never click-through, sized to the pill plus an **8px margin**, bottom-right.
- `pass_clicks_outside_pill`, its thread and `Flow::pill_polling` are gone. The toast window is click-through for good.
- Exp toasts still stack above the pill and move up when the card opens, as today.
- The pill, the card, focus and blur-to-close behave as today.

## Non-goals

- **Banners keep their poll** (`pass_clicks_outside_banner`). It runs for seconds, and the frame-sized window would
  cost the banner most of its glow and clip the Accept "take" animation. `PointerProbe` and `over_rect` stay for it.
  If it's ever worth removing: normal banners always click-through, offers always clickable (a separate issue).
- No new handling of DPI or monitor changes beyond what the overlays do today.
- No global mouse hook (`WH_MOUSE_LL`).

## Anti-goals

- A block of empty screen that catches clicks for the whole quest.
- The pill's corner jumping or wobbling when the window resizes.
- A card or pill visibly cut off at the window edge, during animations too.

## Approaches

- **A. Resize at the edges of the card animation (picked).** The window fits the reported rect. It grows to the open
  card's size *before* the open animation starts and shrinks *after* the close animation ends. Other changes (checking,
  steps, a new quest) resize at once.
- B. One fixed window as big as the open card. No resize logic, but about 300×150 of empty area above the closed pill
  catches clicks and sits over the exp toasts for the whole quest.
- C. Resize on every rect report. Simplest, but the 0.25s card animation reports every frame: a burst of main-thread
  resize calls, and the content and window edge wobble against each other.
- Ruled out earlier: a window region (`SetWindowRgn`) on the shared toast window. It stops the exp toasts outside
  the region from painting.

## Decisions

- **Glow fitted to 8px** (picked from the mockup): the pill keeps its colors, but its glow reaches about 7px
  (`0 0 6px` resting, `0 0 7px 1px` for hurry and completed) so it fades out inside the margin. The 8px margin catches
  clicks, which is accepted.
- **Animations stay inside the margin:** the completed pop goes from `scale(1.08)` to about `1.03`. The entry drops
  its 14px slide for a fade and a small scale-up from slightly below 1. The failed shake (5px) already fits.
- **Placement:** the pill window's bottom-right corner sits on the toast window's bottom-right corner. The pill is drawn
  8px in from that corner today and will be again, so it lands on the same screen spot.
- **Window size from the rect:** physical size = (rect w/h + 2 × 8) × scale. The bottom-right corner stays fixed, so
  every resize moves and sizes together.

## Calls I made (correct me)

- **Page:** `ui/overlay/pill.html`, a third mode (`data-overlay="pill"`) in the existing `overlay.js`. The pill code
  moves out of the toast mode. The pill is fixed 8px from the page's bottom-right.
- **Who decides when to resize:** the page. It reports `quest-pill-rect` only at stable moments, never mid-animation.
  To open, it reports the open card's size, waits for the app's `quest-pill-sized` reply, then starts the animation. To
  close, it animates first and reports the closed size on `transitionend`, with a timeout fallback like `collapse()`.
  Rust applies whatever comes in.
- **One move-and-size call on Windows:** a `platform.rs` helper calls `SetWindowPos` with the new position and size
  at once, so the corner doesn't jump for a frame. Elsewhere it calls Tauri's `set_size` then `set_position`.
- **Position from the monitor on every resize:** the primary monitor's work area and scale, as in `place_windows`, so a
  scale change is picked up at the next resize.
- **Exp toast offset:** the toast page listens to `quest-pill-rect` itself (events are global) and sets the bottom
  of `.toasts` to sit 8px above the pill (8px when there is none), with a short transition.
- **Showing and hiding:** `emit_quest` shows the pill window. A `null` rect after an ending hides it. The toast
  window's hide timer no longer waits on the quest: `toasts_idle` depends only on the last toast.
- **Focus:** `quest-card-open` focus handling moves from the toast window to the pill window. The pill window is built
  like the others (non-activating, tool window) and is only focusable while the card is open.
- **Startup:** a quest re-shown before the pill page is ready is sent on its `overlay-ready`, as the toast page's is
  today.

## Left to the builder

- Measuring the open card's size before it opens (e.g. bar height + `.more > div` `scrollHeight`, width from `--w`).
- Unit tests for the bounds math (rect + scale + work area → physical position and size) and for the new CSS limits
  (glow reach ≤ margin, pop scale) in the style of the existing `include_str!` CSS tests. Drop `cursor_over_pill`
  (the banner test still covers `over_rect`).
- Updating `docs/manual-checklist.md` "Timer pill and card": clicks pass through everywhere except the pill and its
  8px margin, the card opens without being cut off, and exp toasts move up and down with the card.
