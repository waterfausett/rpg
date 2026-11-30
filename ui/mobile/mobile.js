// rpg for Android: the character sheet, access setup (steps, screen time, calls), and syncing.
const { invoke } = window.__TAURI__.core;
const $ = (id) => document.getElementById(id);
const fmt = (n) => Number(n).toLocaleString();
const GOAL = 10000;

let syncing = false;

function toast(msg) {
  const t = $("toast");
  t.textContent = msg;
  t.hidden = false;
  clearTimeout(toast.timer);
  toast.timer = setTimeout(() => (t.hidden = true), 5000);
}

function el(tag, cls, text) {
  const e = document.createElement(tag);
  if (cls) e.className = cls;
  if (text !== undefined) e.textContent = text;
  return e;
}

// ---- Character sheet ----

function renderSheet(s) {
  $("name").textContent = s.name || "you";
  $("level").textContent = s.level;
  $("xp").textContent = fmt(s.total_xp);
  $("to-next").textContent = fmt(s.level_need - s.level_xp);
  const pct = s.level_need ? (100 * s.level_xp) / s.level_need : 0;
  // An empty arc would still draw its round cap as a dot.
  $("ring").style.visibility = pct > 0 ? "visible" : "hidden";
  requestAnimationFrame(() => ($("ring").style.strokeDashoffset = String(100 - pct)));

  const list = $("achievements");
  list.replaceChildren();
  for (const a of s.achievements) {
    const li = el("li");
    const head = el("div", "ach-head");
    head.append(el("span", "ach-name", a.name));
    const next = a.tiers.find((t) => !t.unlocked && t.at != null);
    if (a.progress != null && next) head.append(el("span", "ach-count", `${fmt(a.progress)} / ${fmt(next.at)} ${a.unit}`));
    else if (a.progress != null) head.append(el("span", "ach-count", `${fmt(a.progress)} ${a.unit}`));
    li.append(head);
    if (a.hint) li.append(el("p", "ach-hint", a.hint));
    if (a.progress != null && next) {
      const bar = el("div", "bar");
      const fill = el("div", "bar-fill");
      fill.style.width = `${Math.min(100, (100 * a.progress) / next.at)}%`;
      bar.append(fill);
      li.append(bar);
    }
    const pips = el("div", "pips");
    for (const t of a.tiers) {
      const label = t.at != null ? `${t.tier} · ${fmt(t.at)}` : t.tier;
      pips.append(el("span", `pip t-${t.tier}${t.unlocked ? " on" : ""}`, label));
    }
    li.append(pips);
    list.append(li);
  }

  const recent = $("recent");
  recent.replaceChildren();
  if (!s.recent.length) recent.append(el("li", "empty", "Nothing yet. Go for a walk."));
  for (const u of s.recent) {
    const li = el("li");
    const name = el("span", `t-${u.tier}`, u.name);
    li.append(name, el("span", "when", new Date(u.ts).toLocaleDateString()));
    recent.append(li);
  }

  const errs = s.rule_errors.length ? ` · ${s.rule_errors.length} rule file(s) failed to load` : "";
  $("footer").textContent = `${fmt(s.days_recorded)} days recorded${errs}`;
}

async function refreshSheet() {
  try {
    renderSheet(await invoke("sheet"));
  } catch (e) {
    toast(`Couldn't load the character sheet: ${e}`);
  }
}

// ---- Unlock banners ----

const queue = [];
let showing = false;

function enqueue(item) {
  queue.push(item);
  if (!showing) next();
}

function next() {
  const b = $("banner");
  const item = queue.shift();
  if (!item) {
    showing = false;
    b.hidden = true;
    return;
  }
  showing = true;
  $("banner-tier").textContent = item.tier;
  $("banner-tier").className = `banner-tier t-${item.tierClass || "gold"}`;
  $("banner-title").textContent = item.title;
  $("banner-text").textContent = item.text || "";
  $("banner-xp").textContent = item.xp ? `+${fmt(item.xp)} exp` : "";
  b.hidden = false;
  // Re-trigger the drop-in animation.
  b.style.animation = "none";
  void b.offsetWidth;
  b.style.animation = "";
  clearTimeout(next.timer);
  next.timer = setTimeout(next, 4500);
}

$("banner").addEventListener("click", next);

// ---- Health Connect ----

function duration(minutes) {
  const h = Math.floor(minutes / 60);
  const m = minutes % 60;
  return h ? `${h}h ${m}m` : `${m} min`;
}

function renderToday(r) {
  $("today-steps").textContent = fmt(r.today_steps);
  $("today-bar").style.width = `${Math.min(100, (100 * r.today_steps) / GOAL)}%`;
  const more = [];
  if (r.today_screen_minutes != null) more.push(`${duration(r.today_screen_minutes)} on screen`);
  if (r.today_call_minutes != null) more.push(`${duration(r.today_call_minutes)} on calls`);
  $("today-more").textContent = more.join(" · ");
  $("today-more").hidden = !more.length;
}

async function checkHealth() {
  let st;
  try {
    st = await invoke("health_status");
  } catch (e) {
    toast(`Health Connect: ${e}`);
    return false;
  }
  const card = $("connect");
  if (!st.available) {
    card.hidden = false;
    $("connect-text").textContent =
      st.sdkStatus === "update_required"
        ? "Health Connect needs to be installed or updated from the Play Store first."
        : "Health Connect isn't available on this device.";
    $("connect-btn").hidden = true;
    return false;
  }
  $("connect-btn").hidden = false;
  if (st.granted && !st.backgroundGranted) {
    // Syncing works while the app is open; background sync needs one more Health Connect toggle.
    card.hidden = false;
    $("connect-text").textContent =
      "To sync while rpg is closed, Health Connect also needs to let it read data in the background.";
    $("connect-btn").textContent = "Allow background access";
  } else {
    card.hidden = st.granted;
  }
  return st.granted;
}

// ---- Usage access and the call log ----

async function refreshAccess() {
  let st;
  try {
    st = await invoke("access_status");
  } catch (e) {
    return false; // Desktop dev build: nothing to show.
  }
  $("habits").hidden = false;
  const set = (id, ok, yes, no) => {
    $(`${id}-state`).textContent = ok ? yes : no;
    $(`${id}-state`).classList.toggle("ok", ok);
    $(`${id}-btn`).hidden = ok;
  };
  set("usage", st.usage, "Allowed. Screen time, unlocks and app categories.", "Off. Android lists it under Settings › Usage access: pick rpg.");
  set("calls", st.callLog, "Allowed. Call counts and minutes.", "Off. Only counts and durations are read.");
  return st.usage || st.callLog;
}

/** Refresh every access card, and sync when anything can be read. */
async function checkAndSync() {
  const health = await checkHealth();
  const other = await refreshAccess();
  if (health || other) await sync();
  return health || other;
}

$("usage-btn").addEventListener("click", async () => {
  try {
    const r = await invoke("request_usage");
    await refreshAccess();
    if (r.granted) await sync();
  } catch (e) {
    toast(`Couldn't open the setting: ${e}`);
  }
});

$("calls-btn").addEventListener("click", async () => {
  try {
    const r = await invoke("request_call_log");
    await refreshAccess();
    if (r.granted) await sync();
    else toast("Call log access wasn't granted.");
  } catch (e) {
    toast(`Call log: ${e}`);
  }
});

// ---- Unlock banner settings ----

async function refreshBanners() {
  let st;
  try {
    st = await invoke("banner_status");
  } catch (e) {
    return; // Desktop dev build: nothing to show.
  }
  $("banners").hidden = false;
  const set = (id, ok, yes, no) => {
    $(`${id}-state`).textContent = ok ? yes : no;
    $(`${id}-state`).classList.toggle("ok", ok);
    $(`${id}-btn`).hidden = ok;
  };
  set("overlay", st.overlay, "Allowed. Banners draw over other apps.", "Off. Unlocks arrive as notifications instead.");
  set("notify", st.notifications, "Allowed.", st.overlay ? "Off. Only needed if banners are turned off." : "Off. Background unlocks can't be shown.");
  for (const b of document.querySelectorAll(".seg button")) b.setAttribute("aria-checked", String(b.dataset.mode === st.mode));
  $("mode-note").textContent =
    st.mode === "service"
      ? "Banners appear the moment you unlock. Shows a permanent notification."
      : "Banners can take a few minutes after you unlock. No permanent notification.";
}

$("overlay-btn").addEventListener("click", async () => {
  try {
    await invoke("request_overlay");
  } catch (e) {
    toast(`Couldn't open the setting: ${e}`);
  }
  await refreshBanners();
});

$("notify-btn").addEventListener("click", async () => {
  try {
    await invoke("request_notifications");
  } catch (e) {
    toast(`Notifications: ${e}`);
  }
  await refreshBanners();
});

for (const b of document.querySelectorAll(".seg button")) {
  b.addEventListener("click", async () => {
    try {
      // The always-on service's notification needs notification access on Android 13+.
      if (b.dataset.mode === "service") await invoke("request_notifications");
      await invoke("set_background_mode", { mode: b.dataset.mode });
    } catch (e) {
      toast(`Background sync: ${e}`);
    }
    await refreshBanners();
  });
}

$("test-banner").addEventListener("click", async () => {
  try {
    await invoke("test_banner", { delaySeconds: 5 });
    toast("Switch to another app: the banner shows in 5 seconds.");
  } catch (e) {
    toast(`Test banner: ${e}`);
  }
});

async function sync() {
  if (syncing) return;
  syncing = true;
  $("sync").disabled = true;
  try {
    const r = await invoke("sync");
    renderToday(r);
    // A first sync can unlock a pile at once: show the first few, then sum up the rest.
    const shown = r.unlocks.slice(0, 4);
    for (const u of shown) enqueue({ tier: u.tier, tierClass: u.tier, title: u.title, text: u.text, xp: u.xp });
    const rest = r.unlocks.length - shown.length;
    if (rest > 0) enqueue({ tier: "and more", title: `+${rest} more unlocks`, text: "See the list below." });
    for (const lvl of r.level_ups.slice(-1)) enqueue({ tier: "level up", title: `Level ${lvl}`, text: "" });
    if (r.new_days) $("today-note").textContent = `Recorded ${r.new_days} new day${r.new_days === 1 ? "" : "s"}, +${fmt(r.xp)} exp.`;
    await refreshSheet();
  } catch (e) {
    toast(`Sync failed: ${e}`);
  } finally {
    syncing = false;
    $("sync").disabled = false;
  }
}

$("sync").addEventListener("click", async () => {
  if (!(await checkAndSync())) toast("Allow step, usage or call log access first.");
});

$("connect-btn").addEventListener("click", async () => {
  try {
    const r = await invoke("connect_health");
    if (r.granted) {
      $("connect").hidden = true;
      await sync();
    } else {
      toast("Step access wasn't granted.");
    }
  } catch (e) {
    toast(`Health Connect: ${e}`);
  }
});

$("seed").addEventListener("click", async () => {
  $("seed").disabled = true;
  try {
    await invoke("add_test_steps");
    await sync();
  } catch (e) {
    toast(`Couldn't add test steps: ${e}`);
  } finally {
    $("seed").disabled = false;
  }
});

// Sync when the app comes back to the foreground.
document.addEventListener("visibilitychange", async () => {
  if (document.visibilityState !== "visible") return;
  // Back from a system settings screen, maybe.
  await refreshBanners();
  await checkAndSync();
});

(async function start() {
  await refreshSheet();
  await refreshBanners();
  if (await invoke("is_debug")) $("debug").hidden = false;
  await checkAndSync();
})();
