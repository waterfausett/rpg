// Overlay pages: render toast / banner events from the app. Text is set with
// textContent only (flavor text may come from an LLM).
(function () {
  "use strict";
  const ev = window.__TAURI__.event;
  const mode = document.body.dataset.overlay;
  const BANNER_MS = 8000;
  const HOVER_GRACE_MS = 2000; // after the pointer leaves, linger this long
  // The two rarest tiers linger a little longer.
  const BANNER_MS_BY_TIER = { Legendary: 11000, Celestial: 11000 };
  const FADE_MS = 400;

  // Shrink a faded pill to nothing so the stack above eases down, then drop it.
  function collapse(pill) {
    pill.style.boxSizing = "border-box";
    pill.style.height = pill.offsetHeight + "px";
    void pill.offsetHeight; // commit the pinned height so the change below animates
    pill.classList.add("gone");
    pill.style.height = "0px";
    let done = false;
    const remove = () => { if (!done) { done = true; pill.remove(); } };
    pill.addEventListener("transitionend", (e) => { if (e.propertyName === "height") remove(); });
    setTimeout(remove, 400); // in case transitionend never fires
  }

  function addToast(t) {
    const pill = document.createElement("div");
    pill.className = t.skill ? "xp skill" : t.tier ? "xp ach" : "xp";
    if (t.tier) {
      pill.dataset.tier = t.tier;
      pill.textContent = "✦ " + (t.label || "") + "  +" + t.amount + " exp";
    } else if (t.notice) {
      pill.textContent = (t.skill ? "▲ " : "") + (t.label || "");
    } else {
      pill.textContent = "+" + t.amount + " exp";
      const label = document.createElement("small");
      label.textContent = t.label || "";
      pill.appendChild(label);
    }
    // Only the pill's own life ends it (a tier sweep on ::after also fires animationend).
    pill.addEventListener("animationend", (e) => { if (e.animationName === "xp-life") collapse(pill); });
    document.getElementById("toasts").appendChild(pill);
  }

  // ---- Quest timer pill (pill window) ----
  // The window is the pill plus 8px and always catches the mouse. The app sizes it from
  // `quest-pill-rect`, which is sent only when the pill is still: ahead of a change that grows
  // it (sized from an off-screen copy; the change waits for `quest-pill-sized`), and once a
  // change has settled, which is when a shrink lands.
  const HURRY_S = 120;        // pulse red in the last 2 minutes
  const PILL_END_MS = 3500;   // a completed / failed pill stays this long, then fades
  const PILL_OUT_MS = 500;    // the .bye fade
  const PILL_TICK_MS = 250;
  const GROW_WAIT_MS = 150;   // start anyway if the app's reply doesn't come
  const SETTLE_MS = 400;      // in case transitionend never fires (reduced motion: no transitions)
  const SETTLE_GAP_MS = 50;   // width and height end about together: wait for both

  // The pill on screen: { el, id, status, deadline, total, timer, timers, ro, ending,
  // open (wanted, may lead the class), settling, settleId, settleTimer }.
  let pill = null;
  let lastRect;               // last value sent as quest-pill-rect (undefined: none sent yet)
  let reported = null;        // its size: { w, h } (null: no pill)
  let sizedWaiter = null;     // a grow waiting for the app: { w, h, go }

  const fmtLeft = (ms) => {
    const s = Math.max(0, Math.ceil(ms / 1000));
    return Math.floor(s / 60) + ":" + String(s % 60).padStart(2, "0");
  };
  const isLive = (status) => status === "active" || status === "checking";

  // Where `el` is: CSS px from the window's top-left, ignoring transforms.
  function rectOf(el) {
    const c = el.offsetParent ? el.offsetParent.getBoundingClientRect() : { left: 0, top: 0 };
    return { x: c.left + el.offsetLeft, y: c.top + el.offsetTop, w: el.offsetWidth, h: el.offsetHeight };
  }

  function sendRect(r, force) {
    // The most room the pill may want: the app (on Windows) sizes the window for it once and
    // clips it to the pill, rather than resizing it on every open and close.
    if (r && pill) {
      const o = targetSize(true, pill.el.classList.contains("checking"));
      r.room = { w: Math.max(o.w, r.w), h: Math.max(o.h, r.h) };
    }
    const key = JSON.stringify(r);
    if (key === lastRect && !force) return;
    lastRect = key;
    reported = r && { w: r.w, h: r.h };
    ev.emit("quest-pill-rect", r);
  }

  // Tell the app where the pill is now, or null. Not while a change is settling.
  function reportRect(force) {
    if (pill && pill.settling) return;
    sendRect(pill && pill.el.isConnected ? rectOf(pill.el) : null, force);
  }

  // The pill's size once `open` / `checking` are set and it has finished animating.
  function targetSize(open, checking) {
    const c = pill.el.cloneNode(true);
    c.classList.toggle("open", open);
    c.classList.toggle("checking", checking);
    c.classList.add("measuring");
    $("pillbox").appendChild(c);
    const s = { w: c.offsetWidth, h: c.offsetHeight };
    c.remove();
    return s;
  }

  // Run `apply` (a class change that animates the pill's size), then hold the reports until it
  // has finished, and report where it ended up.
  function settle(p, apply) {
    const id = ++p.settleId;
    p.settling = true;
    apply();
    const end = () => {
      if (p.settleId !== id) return; // a later change took over
      clearTimeout(p.settleTimer);
      p.el.removeEventListener("transitionend", onEnd);
      p.settling = false;
      if (pill === p) reportRect();
    };
    const onEnd = (e) => {
      if (e.propertyName !== "width" && e.propertyName !== "grid-template-rows") return;
      clearTimeout(p.settleTimer);
      p.settleTimer = setTimeout(end, SETTLE_GAP_MS);
    };
    p.el.addEventListener("transitionend", onEnd);
    clearTimeout(p.settleTimer);
    p.settleTimer = setTimeout(end, SETTLE_MS);
  }

  // A change to `size`: if it needs more room than the window has, ask for it and wait for the
  // app's reply (or GROW_WAIT_MS) before `apply`.
  function growThen(size, apply) {
    const p = pill;
    const have = reported || { w: 0, h: 0 };
    if (size.w <= have.w && size.h <= have.h) {
      settle(p, apply);
      return;
    }
    const r = rectOf(p.el);
    r.w = Math.max(size.w, have.w);
    r.h = Math.max(size.h, have.h);
    let done = false;
    const go = () => {
      if (done) return;
      done = true;
      clearTimeout(t);
      if (sizedWaiter && sizedWaiter.go === go) sizedWaiter = null;
      if (pill === p) settle(p, apply);
    };
    const t = setTimeout(go, GROW_WAIT_MS);
    p.timers.push(t);
    sizedWaiter = { w: r.w, h: r.h, go: go };
    p.settling = true; // the size jumps ahead of the pill: hold the ResizeObserver until it settles
    sendRect(r);
  }

  function setOpen(open) {
    if (!pill || pill.open === open) return;
    const p = pill;
    p.open = open;
    growThen(targetSize(open, p.el.classList.contains("checking")), () => {
      if (p.el.classList.contains("open") === p.open) return;
      p.el.classList.toggle("open", p.open);
      ev.emit("quest-card-open", { open: p.open });
    });
  }

  function tickPill() {
    if (!pill || pill.ending || pill.status !== "active") return;
    const left = pill.deadline - Date.now();
    pill.el.querySelector(".tm").textContent = fmtLeft(left);
    pill.el.querySelector(".meter i").style.width = Math.max(0, Math.min(100, (100 * left) / pill.total)) + "%";
    pill.el.classList.toggle("hurry", left < HURRY_S * 1000);
  }

  function removePill() {
    if (!pill) return;
    const p = pill;
    pill = null;
    clearInterval(p.timer);
    p.timers.forEach(clearTimeout);
    p.settleId++;
    clearTimeout(p.settleTimer);
    sizedWaiter = null;
    p.ro.disconnect();
    if (p.el.classList.contains("open")) ev.emit("quest-card-open", { open: false });
    p.el.remove();
    reportRect();
  }

  function makePill(q) {
    const el = document.createElement("div");
    el.className = "qp";
    const span = (cls) => { const s = document.createElement("span"); s.className = cls; return s; };
    const bar = document.createElement("div");
    bar.className = "bar0";
    const gem = document.createElement("i");
    gem.className = "gem";
    bar.append(gem, span("nm"), span("tm"), span("dots"));
    const more = document.createElement("div");
    more.className = "more";
    const inner = document.createElement("div");
    const meter = document.createElement("div");
    meter.className = "meter";
    meter.appendChild(document.createElement("i"));
    const foot = document.createElement("div");
    foot.className = "foot";
    foot.append(span("rw"), span("ch"));
    const aim = document.createElement("div");
    aim.className = "aim";
    aim.append(span("what"), span("ttl"), span("only"));
    inner.append(document.createElement("ul"), aim, meter, foot);
    more.appendChild(inner);
    el.append(bar, more);
    el.addEventListener("click", () => { if (pill && pill.el === el && !pill.ending) setOpen(!pill.open); });
    $("pillbox").appendChild(el);
    const left = q.deadline_ms - Date.now();
    pill = {
      el: el, id: q.row_id, status: q.status, deadline: q.deadline_ms, total: Math.max(1, left), timer: 0, timers: [],
      ending: false, open: false, settling: false, settleId: 0, settleTimer: 0,
    };
    // Size changes outside `settle` (text, steps) land at once.
    pill.ro = new ResizeObserver(() => reportRect());
    pill.ro.observe(el);
    pill.timer = setInterval(tickPill, PILL_TICK_MS);
  }

  // Name, tier, steps (✓ done, ▸ next) and the stakes, from an update.
  function fillPill(q) {
    const el = pill.el;
    el.dataset.tier = q.tier_label || "";
    el.querySelector(".nm").textContent = q.name || "";
    const dots = el.querySelector(".dots");
    const ul = el.querySelector("ul");
    dots.textContent = "";
    ul.textContent = "";
    let next = true;
    (q.steps || []).forEach((s) => {
      const done = s.have >= s.need;
      const dot = document.createElement("i");
      const li = document.createElement("li");
      // A counted step's label ends in " ×N" (the offer's goal line); the card shows have/N instead.
      const suffix = " ×" + s.need;
      const base = s.need > 1 && s.label.endsWith(suffix) ? s.label.slice(0, -suffix.length) : s.label;
      li.textContent = s.need > 1 ? base + " " + Math.min(s.have, s.need) + "/" + s.need : base;
      if (done) { dot.className = "done"; li.className = "done"; }
      else if (next) { li.className = "next"; next = false; }
      dots.appendChild(dot);
      ul.appendChild(li);
    });
    // Which PR, repo or branch it is about: nothing else counts.
    const t = q.target;
    el.querySelector(".aim").hidden = !t;
    el.querySelector(".what").textContent = t ? t.name : "";
    el.querySelector(".ttl").textContent = (t && t.title) || "";
    el.querySelector(".only").textContent = t ? "Only this " + t.scope + " counts" : "";
    el.querySelector(".rw").textContent = num(q.reward) + " exp";
    el.querySelector(".ch").textContent = "chain " + mult(q.multiplier) + " at stake";
  }

  // Completed / failed / voided: hold the final look, then fade and go. Cancelled: just fade.
  function endPill(q) {
    const p = pill;
    p.ending = true;
    p.status = q.status;
    setOpen(false);
    p.el.classList.remove("hurry");
    const bye = () => {
      p.el.classList.add("bye");
      p.timers.push(setTimeout(() => { if (pill === p) removePill(); }, PILL_OUT_MS));
    };
    if (q.status === "completed") {
      p.el.classList.add("won");
      p.el.querySelector(".nm").textContent = "Quest complete!";
      p.el.querySelector(".tm").textContent = "+" + num(q.reward);
    } else if (q.status === "failed") {
      p.el.classList.add("lost");
      p.el.querySelector(".nm").textContent = "Quest failed · chain lost";
      p.el.querySelector(".tm").textContent = "0:00";
    } else if (q.status === "voided") {
      p.el.classList.add("void");
      p.el.querySelector(".nm").textContent = q.target && q.target.scope === "PR" ? "PR already merged" : "PR already open";
      p.el.querySelector(".tm").textContent = "called off";
    } else {
      bye();
      return;
    }
    p.timers.push(setTimeout(bye, PILL_END_MS));
  }

  function onQuest(q) {
    if (pill && pill.id !== q.row_id) {
      if (!isLive(q.status)) return; // a late ending for some other quest
      removePill();                  // a new quest replaces the old pill
    }
    if (pill && pill.ending) return;
    if (!pill) {
      if (q.status === "cancelled") { reportRect(true); return; } // the app waits for this null
      makePill(q);
    }
    fillPill(q);
    pill.deadline = q.deadline_ms;
    if (isLive(q.status)) {
      pill.status = q.status;
      const checking = q.status === "checking";
      if (pill.el.classList.contains("checking") !== checking) {
        // Checking widens the pill: make room first.
        const p = pill;
        growThen(targetSize(p.open, checking), () => p.el.classList.toggle("checking", checking));
      }
      if (q.status === "checking") {
        pill.el.classList.remove("hurry");
        pill.el.querySelector(".tm").textContent = "checking GitHub…";
      } else {
        tickPill();
      }
    } else {
      // Leaving "checking" narrows the pill: report the size once it has settled, not every frame.
      const p = pill;
      if (p.el.classList.contains("checking")) settle(p, () => p.el.classList.remove("checking"));
      endPill(q);
    }
    reportRect();
  }

  // Accept: the offer shrinks into the bottom-right corner (where the quest pill appears).
  const TAKE_MS = 550;
  const reducedMotion = window.matchMedia("(prefers-reduced-motion: reduce)");

  let current = null;
  let timers = [];
  // The quest offer on screen: { id, offerId, secs, start, last, raf, answered }.
  let offer = null;

  function clearTimers() {
    timers.forEach(clearTimeout);
    timers = [];
  }

  const $ = (id) => document.getElementById(id);
  // "broadcast" (the default) or "classic", from the banner on screen. The two styles share the
  // page but not a root class, so neither one's rules reach the other.
  let style = "broadcast";
  const bannerClass = (state) => (style === "classic" ? "ach-b" : "bc-b") + (offer ? " quest-b" : "") + (state ? " " + state : "");
  // Broadcast effects (typing, decoding, the exp stamp). Kept apart from `timers` so hovering,
  // which restarts the dismiss timer, doesn't stop the text halfway.
  let fxTimers = [];
  function clearFx() {
    fxTimers.forEach(clearTimeout);
    fxTimers = [];
  }

  function stopFuse() {
    if (offer && offer.raf) cancelAnimationFrame(offer.raf);
    $("banner").querySelectorAll(".smoke").forEach((s) => s.remove());
  }

  // The frame grows with its text: tell the app where it is (for click-through) and size the
  // glow layer to match. Offsets ignore the entry/exit transforms.
  function reportBanner() {
    if (current === null) return;
    const el = $("banner");
    $("pulse").style.setProperty("--bh", el.offsetHeight + "px");
    ev.emit("banner-rect", { id: current, rect: { x: el.offsetLeft, y: el.offsetTop, w: el.offsetWidth, h: el.offsetHeight } });
  }

  // Back to the empty, hidden banner.
  function reset() {
    stopFuse();
    clearFx();
    offer = null;
    $("banner").className = bannerClass();
    $("fx").replaceChildren();
    $("pulse").classList.remove("on");
    $("pulse").dataset.tier = "";
  }

  // `exit` is "out" (the normal fade) or "take" (an accepted offer).
  function dismiss(id, exit) {
    if (current !== id) return;
    current = null;
    clearTimers();
    clearFx();
    stopFuse();
    const el = $("banner");
    el.className = bannerClass(exit || "out");
    $("pulse").classList.remove("on");
    timers.push(setTimeout(() => {
      reset();
      ev.emit("banner-done", { id: id });
    }, exit === "take" && !reducedMotion.matches ? TAKE_MS : FADE_MS));
  }

  // Accept / Pass / the fuse burned out (accept = false).
  function answer(accept) {
    if (!offer || offer.answered || current !== offer.id) return;
    offer.answered = true;
    ev.emit("quest-answer", { offer_id: offer.offerId, accept: accept });
    dismiss(offer.id, accept ? "take" : "out");
  }

  const round2 = (m) => Math.round(m * 100) / 100;
  const mult = (m) => "×" + round2(m);
  const num = (n) => Number(n).toLocaleString("en-US");

  function stakesText(q) {
    const n = q.passes_left;
    const breaks = n > 1 ? n + " more passes breaks it" : "passing breaks it";
    return "Chain " + mult(q.multiplier) + " → " + mult(q.next_multiplier) + " on success · " + breaks;
  }

  // "<steps> (<PR, repo or branch>) · <b>15 min</b> · 400 exp × 1.5 = <b>600</b>", built without innerHTML.
  function setGoal(q) {
    const goal = $("goal");
    goal.textContent = "";
    const bold = (t) => { const b = document.createElement("b"); b.textContent = t; return b; };
    goal.append(
      q.goal || "", q.target ? " (" + q.target.name + ")" : "", q.goal ? " · " : "", bold(q.minutes + " min"),
      " · " + num(q.xp) + " exp × " + round2(q.multiplier) + " = ", bold(num(q.reward)),
    );
  }

  function puff(at) {
    const s = document.createElement("i");
    s.className = "smoke";
    s.style.left = at + "%";
    $("banner").appendChild(s);
    setTimeout(() => s.remove(), 900);
  }

  // The fuse burns from full to nothing over the offer window, from when it is shown.
  function tick(now) {
    if (!offer || offer.answered) return;
    const left = offer.secs - (now - offer.start) / 1000;
    const f = Math.max(0, left / offer.secs);
    const dt = (now - offer.last) / 1000;
    offer.last = now;
    $("fuse").style.transform = "scaleX(" + f + ")";
    const spark = $("spark");
    spark.style.left = f * 100 + "%";
    spark.style.display = f > 0 ? "" : "none";
    if (!reducedMotion.matches && f > 0 && Math.random() < dt * 8) puff(f * 100);
    if (left <= 0) {
      answer(false);
      return;
    }
    offer.raf = requestAnimationFrame(tick);
  }

  // ---- Broadcast ----
  const GLYPHS = "▚▞◆◇▲△░▒#%&*+=<>/";
  const noise = (s) => Array.from(s, (c) => (c === " " ? " " : GLYPHS[(Math.random() * GLYPHS.length) | 0])).join("");

  // The intro line arrives as noise and resolves left to right (Platinum and up).
  function decode(el, id) {
    const text = el.textContent;
    el.textContent = noise(text);
    fxTimers.push(setTimeout(() => {
      const start = performance.now();
      const step = (now) => {
        if (current !== id) { el.textContent = text; return; }
        const p = Math.min(1, (now - start) / 750);
        const n = Math.floor(p * text.length);
        el.textContent = p < 1 ? text.slice(0, n) + noise(text.slice(n)) : text;
        if (p < 1) requestAnimationFrame(step);
      };
      requestAnimationFrame(step);
    }, 200));
  }

  // The text types out at reading pace, with a beat after punctuation; then the exp stamps down.
  // Long text types several characters at a time, so it is all there well before the banner leaves.
  function typeOut(el, rew) {
    const chars = Array.from(el.textContent);
    el.textContent = "";
    const spans = chars.map((c) => {
      const s = document.createElement("span");
      s.textContent = c;
      el.appendChild(s);
      return s;
    });
    const perStep = Math.max(1, Math.ceil(spans.length / 200));
    let i = 0;
    const step = () => {
      if (i >= spans.length) { rew.classList.add("on"); return; }
      const shown = spans.slice(i, i + perStep);
      i += perStep;
      shown.forEach((s) => s.classList.add("on"));
      fxTimers.push(setTimeout(step, shown.some((s) => /[.,!?…;:]/.test(s.textContent)) ? 140 : 18));
    };
    fxTimers.push(setTimeout(step, 900));
  }

  // "Level 13" shows the old number first, then ticks over to the new one.
  function levelSwap(el, name) {
    const m = /^(.*?)(\d+)$/.exec(name);
    if (!m || Number(m[2]) < 2) return;
    const lv = document.createElement("span");
    lv.className = "lv";
    lv.textContent = String(Number(m[2]) - 1);
    el.replaceChildren(m[1], lv);
    fxTimers.push(setTimeout(() => { lv.textContent = m[2]; lv.classList.add("pop"); }, 1000));
  }

  // Rising embers (Legendary, Celestial) and stars (Celestial), placed the same way every time.
  function particles(tier) {
    const fx = $("fx");
    fx.replaceChildren();
    if (tier !== "Legendary" && tier !== "Celestial") return;
    let seed = 7;
    const rnd = () => (seed = (seed * 16807) % 2147483647) / 2147483647;
    const dot = (cls, css) => { const i = document.createElement("i"); i.className = cls; Object.assign(i.style, css); fx.appendChild(i); return i; };
    const n = tier === "Celestial" ? 14 : 18;
    for (let k = 0; k < n; k++) {
      const c = tier === "Celestial" ? (k % 3 ? "#7df3ff" : "#e8d0ff") : (k % 3 ? "#c77dff" : "#ffd75e");
      const size = (1.5 + rnd() * 2.5).toFixed(1) + "px";
      const e = dot("ember", { left: (8 + rnd() * 84).toFixed(1) + "%", width: size, height: size, background: c, boxShadow: "0 0 6px " + c,
        animationDuration: (2.6 + rnd() * 2.4).toFixed(2) + "s", animationDelay: (rnd() * 4).toFixed(2) + "s" });
      e.style.setProperty("--dx", Math.round(rnd() * 40 - 20) + "px");
    }
    if (tier === "Celestial") {
      for (let k = 0; k < 30; k++) {
        const size = (0.8 + rnd() * 1.8).toFixed(1) + "px";
        dot("star", { left: (rnd() * 100).toFixed(1) + "%", top: (rnd() * 100).toFixed(1) + "%", width: size, height: size,
          animationDelay: (rnd() * 3).toFixed(2) + "s" });
      }
    }
  }

  function broadcast(b) {
    const still = reducedMotion.matches;
    const rew = $("reward");
    particles(still ? "" : b.tier);
    if (b.kind === "level_up" && !still) levelSwap($("name"), b.name);
    if (!still && b.kind === "achievement" && ["Platinum", "Legendary", "Celestial"].includes(b.tier)) decode($("title"), b.id);
    if (still || b.kind === "notice" || !b.text) {
      fxTimers.push(setTimeout(() => rew.classList.add("on"), still ? 0 : 700));
    } else {
      typeOut($("text"), rew);
    }
  }

  function showBanner(b) {
    clearTimers();
    clearFx();
    stopFuse();
    current = b.id;
    style = b.style === "classic" ? "classic" : "broadcast";
    const q = b.quest;
    offer = q ? { id: b.id, offerId: q.offer_id, secs: Math.max(1, q.offer_seconds), answered: false } : null;
    const set = (id, v) => { $(id).textContent = v || ""; };
    set("title", style === "classic" ? b.title : b.intro || b.title);
    set("name", b.name);
    set("text", b.text);
    set("reward", b.reward); // the tier shows as the banner's color, not as text
    $("reward").classList.remove("on");
    if (q) {
      setGoal(q);
      set("stakes", stakesText(q));
      $("fuse").style.transform = "scaleX(1)";
      $("spark").style.left = "100%";
      $("spark").style.display = "";
    }
    const el = $("banner");
    el.dataset.tier = b.tier || "";
    el.dataset.kind = b.kind;
    el.className = bannerClass();
    void el.offsetWidth; // restart the animation
    el.className = bannerClass("in");
    if (style === "broadcast") broadcast(b);
    else $("fx").replaceChildren();
    reportBanner();
    const pulse = $("pulse"); // Classic's glow layer for the rarest tiers
    pulse.dataset.tier = b.tier || "";
    pulse.classList.toggle("on", style === "classic");
    if (offer) {
      offer.start = offer.last = performance.now();
      offer.raf = requestAnimationFrame(tick);
      // In case animation frames stop (e.g. the page is throttled), the clock still runs out.
      timers.push(setTimeout(() => answer(false), offer.secs * 1000 + 250));
    } else {
      timers.push(setTimeout(() => dismiss(b.id), BANNER_MS_BY_TIER[b.tier] || BANNER_MS));
    }
  }

  // The app took the banner away (Do Not Disturb, offer withdrawn): no exit, no banner-done.
  function cancelBanner(id) {
    if (current !== id) return;
    current = null;
    clearTimers();
    clearFx();
    reset();
  }

  async function init() {
    // These windows are notifications, not pages: no browser menu (Reload, Inspect, ...) on right-click.
    window.addEventListener("contextmenu", (e) => e.preventDefault());
    if (mode === "toast") {
      await ev.listen("toast", (e) => e.payload.forEach(addToast));
      // The pill's own window sits in this corner: start the stack above it.
      await ev.listen("quest-pill-height", (e) => {
        const h = e.payload;
        $("toasts").style.setProperty("--pill-h", h == null ? "0px" : h + 8 + "px");
      });
    } else if (mode === "pill") {
      await ev.listen("quest", (e) => onQuest(e.payload));
      await ev.listen("quest-pill-sized", (e) => {
        const s = e.payload;
        if (sizedWaiter && s.w === sizedWaiter.w && s.h === sizedWaiter.h) sizedWaiter.go();
      });
      // The card took focus when it opened; a click anywhere else takes it away.
      window.addEventListener("blur", () => setOpen(false));
    } else {
      const banner = $("banner");
      // An offer's body does nothing: only its buttons (and its fuse) end it.
      banner.addEventListener("click", () => { if (!offer) dismiss(current); });
      $("accept").addEventListener("click", (e) => { e.stopPropagation(); answer(true); });
      $("pass").addEventListener("click", (e) => { e.stopPropagation(); answer(false); });
      // Hovering holds the banner so it can be read; leaving starts a short grace.
      // Not for offers: the fuse decides.
      const hover = (hovering) => {
        if (current === null || offer) return;
        const id = current;
        clearTimers();
        if (!hovering) timers.push(setTimeout(() => dismiss(id), HOVER_GRACE_MS));
        ev.emit("banner-hover", { id: id, hovering: hovering });
      };
      new ResizeObserver(() => reportBanner()).observe(banner); // e.g. a late web font
      banner.addEventListener("mouseenter", () => hover(true));
      banner.addEventListener("mouseleave", () => hover(false));
      // Load the Broadcast fonts now, so the first banner doesn't change size as they arrive.
      ["700 40px Grenze", "400 16px 'Alegreya Sans'", "italic 400 16px 'Alegreya Sans'", "700 16px 'Alegreya Sans'"]
        .forEach((f) => document.fonts.load(f).catch(() => {}));
      await ev.listen("banner", (e) => showBanner(e.payload));
      await ev.listen("banner-cancel", (e) => cancelBanner(e.payload));
    }
    await ev.emit("overlay-ready", { window: mode });
  }

  init();
})();
