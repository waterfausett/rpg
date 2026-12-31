// rpg for Android: pages (Character, Achievements, Quests, Settings) behind a drawer, access
// setup, and syncing. Everything rendered goes through textContent.
const { invoke } = window.__TAURI__.core;
const $ = (id) => document.getElementById(id);
const fmt = (n) => Number(n).toLocaleString();
const GOAL = 10000;
const TIERS = ["bronze", "silver", "gold", "platinum", "legendary", "celestial"];
const tierClass = (t) => "t-" + (TIERS.includes(t) ? t : "gold");
const cap = (s) => (s ? s.charAt(0).toUpperCase() + s.slice(1) : "");

let syncing = false;
let lastSheet = null;

function toast(msg, ok) {
  const t = $("toast");
  t.textContent = msg;
  t.classList.toggle("ok", !!ok);
  t.hidden = false;
  clearTimeout(toast.timer);
  toast.timer = setTimeout(() => (t.hidden = true), 5000);
}

function el(tag, cls, text) {
  const e = document.createElement(tag);
  if (cls) e.className = cls;
  if (text !== undefined && text !== null) e.textContent = String(text);
  return e;
}

function ago(iso) {
  if (!iso) return "";
  const s = Math.max(0, (Date.now() - new Date(iso).getTime()) / 1000);
  if (s < 60) return "just now";
  if (s < 3600) return Math.floor(s / 60) + "m ago";
  if (s < 86400) return Math.floor(s / 3600) + "h ago";
  return Math.floor(s / 86400) + "d ago";
}

function duration(minutes) {
  const h = Math.floor(minutes / 60);
  const m = minutes % 60;
  return h ? `${h}h ${m}m` : `${m} min`;
}

// "◆ Gold": a gem, then the tier's name.
function tierLabel(tier, text) {
  const t = el("span", "tier-label " + tierClass(tier), text || tier);
  t.prepend(el("span", "gem"));
  return t;
}

// ---- Pages and drawer ----

const PAGES = { character: "Character", achievements: "Achievements", quests: "Quests", settings: "Settings" };
const loaders = {
  character: () => refreshSheet(),
  achievements: () => refreshSheet(),
  quests: () => refreshQuests(),
  settings: () => refreshSettings(),
};
let current = "character";

function pageFromHash() {
  const p = location.hash.replace("#", "");
  return PAGES[p] ? p : "character";
}

function show(page) {
  current = page;
  for (const p of Object.keys(PAGES)) $(`page-${p}`).hidden = p !== page;
  $("page-title").textContent = PAGES[page];
  for (const a of document.querySelectorAll(".drawer a")) a.classList.toggle("active", a.dataset.page === page);
  closeDrawer();
  window.scrollTo(0, 0);
  loaders[page]();
}

function openDrawer() {
  $("drawer").classList.add("open");
  $("drawer").setAttribute("aria-hidden", "false");
  $("menu-btn").setAttribute("aria-expanded", "true");
  $("scrim").hidden = false;
  document.body.classList.add("locked");
}

function closeDrawer() {
  $("drawer").classList.remove("open");
  $("drawer").setAttribute("aria-hidden", "true");
  $("menu-btn").setAttribute("aria-expanded", "false");
  $("scrim").hidden = true;
  document.body.classList.remove("locked");
}

$("menu-btn").addEventListener("click", () => ($("drawer").classList.contains("open") ? closeDrawer() : openDrawer()));
$("scrim").addEventListener("click", closeDrawer);
document.addEventListener("keydown", (e) => e.key === "Escape" && closeDrawer());
// The current page's link only closes the drawer (the hash doesn't change).
for (const a of document.querySelectorAll(".drawer a")) a.addEventListener("click", () => a.dataset.page === current && closeDrawer());
window.addEventListener("hashchange", () => show(pageFromHash()));

// ---- Character sheet ----

function renderSheet(s) {
  lastSheet = s;
  const name = s.name || "you";
  $("name").textContent = name;
  $("drawer-name").textContent = name;
  $("level").textContent = s.level;
  $("lvchip").textContent = `Lv ${s.level}`;
  $("drawer-sub").textContent = `Level ${s.level} · ${fmt(s.total_xp)} exp`;
  $("xp").textContent = fmt(s.total_xp);
  $("to-next").textContent = fmt(s.level_need - s.level_xp);
  const pct = s.level_need ? (100 * s.level_xp) / s.level_need : 0;
  // An empty arc would still draw its round cap as a dot.
  $("ring").style.visibility = pct > 0 ? "visible" : "hidden";
  requestAnimationFrame(() => ($("ring").style.strokeDashoffset = String(100 - pct)));

  const tiers = s.achievements.flatMap((a) => a.tiers);
  $("ach-pill").textContent = `${tiers.filter((t) => t.unlocked).length}/${tiers.length}`;

  const recent = $("recent");
  recent.replaceChildren();
  if (!s.recent.length) recent.append(el("li", "empty", "Nothing yet. Go for a walk."));
  for (const u of s.recent) {
    const li = el("li");
    li.tabIndex = 0;
    li.setAttribute("role", "button");
    li.append(el("span", "tc " + tierClass(u.tier), u.name), el("span", "when", ago(u.ts)));
    // Replay the unlock's banner, sound and all.
    const show = () => enqueue({ tier: u.tier, title: u.title, text: u.text, xp: u.xp, sound: u.sound, volume: s.volume });
    li.addEventListener("click", show);
    li.addEventListener("keydown", (e) => (e.key === "Enter" || e.key === " ") && (e.preventDefault(), show()));
    recent.append(li);
  }
  const errs = s.rule_errors.length ? ` · ${s.rule_errors.length} file(s) failed to load` : "";
  $("footer").textContent = `${fmt(s.days_recorded)} days recorded${errs}`;
  if (s.rule_errors.length) console.warn(s.rule_errors);
  renderAchievements(s);
}

async function refreshSheet() {
  try {
    renderSheet(await invoke("sheet"));
  } catch (e) {
    toast(`Couldn't load the character sheet: ${e}`);
  }
}

// ---- Achievements ----

function renderAchievements(s) {
  const list = s.achievements;
  const tiers = list.flatMap((a) => a.tiers);
  const got = tiers.filter((t) => t.unlocked).length;
  const tally = $("tally");
  tally.replaceChildren();
  const sum = el("span", "tsum");
  sum.append(el("b", null, fmt(got)), document.createTextNode(` of ${fmt(tiers.length)} tiers unlocked`));
  tally.append(sum);
  for (const t of TIERS) {
    const all = tiers.filter((x) => x.tier === t);
    if (!all.length) continue;
    const n = all.filter((x) => x.unlocked).length;
    const item = el("span", "tt " + tierClass(t) + (n ? "" : " none"));
    item.append(el("span", "gem"), el("b", null, n), document.createTextNode(" " + t));
    tally.append(item);
  }

  const grid = $("achievements");
  grid.replaceChildren();
  if (!list.length) grid.append(el("p", "quiet", "No achievement rules loaded."));
  for (const a of list) {
    const reached = a.tiers.filter((t) => t.unlocked).pop();
    const next = a.tiers.find((t) => !t.unlocked);
    const card = el("div", "ach " + (reached ? "unlocked " + tierClass(reached.tier) : "locked"));
    card.append(tierLabel(reached ? reached.tier : (next || a.tiers[0] || {}).tier || "bronze", reached ? reached.tier : "locked"));
    card.append(el("div", "name", a.name));
    const desc = reached && a.text ? a.text : a.hint;
    if (desc) card.append(el("div", "desc", desc));
    if (a.progress != null && a.tiers.length > 1) {
      const wrap = el("div", "aprog");
      const bar = el("div", "bar");
      const fill = el("div", "bar-fill");
      fill.style.width = next && next.at ? `${Math.min(100, (100 * a.progress) / next.at)}%` : "100%";
      bar.append(fill);
      wrap.append(bar);
      wrap.append(el("div", "atext", next && next.at != null
        ? `${cap(next.tier)} · ${fmt(a.progress)} / ${fmt(next.at)} ${a.unit}`
        : `Complete · ${fmt(a.progress)} ${a.unit}`));
      card.append(wrap);
    }
    if (a.tiers.length > 1) {
      const pips = el("div", "pips");
      for (const t of a.tiers) {
        pips.append(el("span", `pip ${tierClass(t.tier)}${t.unlocked ? " on" : ""}`, t.at != null ? `${t.tier} · ${fmt(t.at)}` : t.tier));
      }
      card.append(pips);
    }
    if (a.count) card.append(el("div", "meta", `Unlocked ${a.count}× · last ${ago(a.last_at)}`));
    grid.append(card);
  }
}

// ---- Quests ----

function stepList(ul, steps) {
  ul.replaceChildren();
  for (const s of steps) {
    const li = el("li");
    if (typeof s === "string") {
      li.append(el("span", null, s));
    } else {
      const done = s.have >= s.need;
      li.append(el("span", done ? "done" : null, s.label), el("span", "have" + (done ? " done" : ""), done ? "done" : `${fmt(s.have)} / ${fmt(s.need)}`));
    }
    ul.append(li);
  }
}

function setTier(node, tier) {
  for (const t of TIERS) node.classList.remove("t-" + t);
  node.classList.add(tierClass(tier));
}

let questOffer = null;

/** When a quest under way stays open until, e.g. "Sat 9:00 AM". */
function questUntil(a) {
  return new Date(a.deadline).toLocaleString([], { weekday: "short", hour: "numeric", minute: "2-digit" });
}

function renderQuestIndicators(q) {
  questOffer = q && q.enabled ? q.offer : null;
  $("quest-pill").hidden = !questOffer;
  $("menu-dot").hidden = !questOffer;
  $("offer-link").hidden = !questOffer;
  if (questOffer) {
    $("offer-link-tier").replaceChildren(tierLabel(questOffer.tier, `${questOffer.tier} quest`));
    $("offer-link-name").textContent = questOffer.name;
  }

  // The quest under way, with its progress, on the character screen.
  const a = q && q.active;
  const link = $("quest-link");
  link.hidden = !a;
  if (a) {
    setTier(link, a.tier);
    $("quest-link-tier").replaceChildren(tierLabel(a.tier, "Quest under way"));
    $("quest-link-name").textContent = a.name;
    stepList($("quest-link-steps"), a.steps);
    // One counted step: a bar too, like today's steps.
    const one = a.steps.length === 1 && a.steps[0].need > 1 ? a.steps[0] : null;
    $("quest-link-bar").hidden = !one;
    if (one) {
      const pct = Math.min(100, (100 * one.have) / one.need);
      requestAnimationFrame(() => ($("quest-link-fill").style.width = `${pct}%`));
    }
    $("quest-link-meta").textContent = `${a.reward ? `+${fmt(a.reward)} exp · ` : ""}open until ${questUntil(a)}`;
  }
}

function renderQuests(q) {
  renderQuestIndicators(q);
  $("quests-off").hidden = q.enabled;
  $("quests-body").hidden = !q.enabled;

  const offer = $("offer");
  offer.hidden = !q.offer;
  if (q.offer) {
    const o = q.offer;
    setTier(offer, o.tier);
    $("offer-tier").replaceChildren(tierLabel(o.tier, `${o.tier} quest offered`));
    $("offer-name").textContent = o.name;
    $("offer-text").textContent = o.text;
    stepList($("offer-steps"), o.steps);
    let meta = `+${fmt(o.reward)} exp at ×${o.multiplier}. Completing it makes your chain ×${o.next_multiplier}. Answer today or it counts as a pass.`;
    if (o.passes + 1 >= o.max_passes && q.chain > 0) meta += ` Passing now breaks your chain of ${q.chain}.`;
    $("offer-meta").textContent = meta;
  }

  const active = $("active");
  active.hidden = !q.active;
  if (q.active) {
    const a = q.active;
    setTier(active, a.tier);
    $("active-tier").replaceChildren(tierLabel(a.tier, "Quest under way"));
    $("active-name").textContent = a.name;
    $("active-hint").textContent = a.hint || "";
    stepList($("active-steps"), a.steps);
    const until = questUntil(a);
    $("active-meta").textContent = a.live
      ? `+${fmt(a.reward)} exp. Completes as soon as a sync sees it (open until ${until}).`
      : `+${fmt(a.reward)} exp. Today's record completes it once the day is over and synced (open until ${until}).`;
  }
  $("no-quest").hidden = !!(q.offer || q.active);

  const stats = $("quest-stats");
  stats.replaceChildren();
  for (const [v, label] of [[q.chain, "Chain"], ["×" + q.multiplier, "Multiplier"], [q.best_chain, "Best"], [q.completed, "Done"], [q.failed, "Failed"]]) {
    const s = el("div", "stat");
    s.append(el("b", null, v), el("span", null, label));
    stats.append(s);
  }

  const log = $("quest-log");
  log.replaceChildren();
  if (!q.log.length) log.append(el("li", "empty", "No quests finished yet."));
  for (const r of q.log) {
    const done = r.status === "completed";
    const li = el("li", done ? "done" : "lost");
    li.append(el("span", "qres", done ? "Completed" : "Failed"), el("span", "qname tc " + tierClass(r.tier), r.name), el("span", "when", ago(r.ts)));
    li.append(el("span", "qdetail", done ? `+${fmt(r.reward)} exp` : `chain lost: ${fmt(r.chain_lost)}`));
    log.append(li);
  }

  const board = $("quest-board");
  board.replaceChildren();
  for (const b of q.board) {
    const card = el("div", "ach " + (b.completions ? "unlocked " + tierClass(b.tier) : "locked " + tierClass(b.tier)));
    card.append(tierLabel(b.tier));
    card.append(el("div", "name", b.name));
    if (!b.enabled) card.append(el("span", "off", "off"));
    if (b.hint) card.append(el("div", "desc", b.hint));
    const every = b.cooldown_hours >= 24 ? `at most every ${Math.round(b.cooldown_hours / 24)} days` : `at most every ${b.cooldown_hours}h`;
    card.append(el("div", "meta", `${Math.round(b.chance * 100)}% chance · ${every} · +${fmt(b.xp)} exp · done ${b.completions}×`));
    board.append(card);
  }
}

async function refreshQuests() {
  try {
    const q = await invoke("quests");
    if (current === "quests") renderQuests(q);
    else renderQuestIndicators(q);
  } catch (e) {
    toast(`Quests: ${e}`);
  }
}

$("accept-btn").addEventListener("click", async () => {
  try {
    await invoke("accept_quest");
    toast("Quest accepted. Today's record decides it.", true);
  } catch (e) {
    toast(`Couldn't accept: ${e}`);
  }
  await refreshQuests();
});

$("pass-btn").addEventListener("click", async () => {
  try {
    const broke = await invoke("pass_quest");
    toast(broke ? "Passed. That broke your quest chain." : "Passed.", !broke);
  } catch (e) {
    toast(`Couldn't pass: ${e}`);
  }
  await refreshQuests();
});

// ---- In-app banners ----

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
  invoke("play_sound", { path: item.sound || null, volume: item.volume ?? 0.8 }).catch(() => {});
  setTier(b, item.tier);
  $("banner-tier").textContent = item.label || item.tier;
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

// ---- Access: steps, screen time, calls, photos ----

const access = { health: false, usage: false, calls: false, photos: false, bluetooth: false, places: false, motion: false };

function setRow(id, ok, yes, no, button) {
  $(`${id}-state`).textContent = ok ? yes : no;
  $(`${id}-state`).classList.toggle("ok", ok);
  const btn = $(`${id}-btn`);
  btn.hidden = ok && !button;
  if (button) btn.textContent = button;
}

async function checkHealth() {
  let st;
  try {
    st = await invoke("health_status");
  } catch (e) {
    return false;
  }
  if (!st.available) {
    setRow("health", false, "", st.sdkStatus === "update_required"
      ? "Health Connect needs installing or updating from the Play Store."
      : "Health Connect isn't available on this phone.");
    $("health-btn").hidden = true;
  } else if (st.granted && !st.backgroundGranted) {
    setRow("health", false, "", "Allowed while rpg is open. Allow background access so it syncs while closed.", "Allow background");
  } else if (st.granted && (!st.sleepGranted || !st.exerciseGranted)) {
    const missing = [!st.sleepGranted && "sleep", !st.exerciseGranted && "workouts"].filter(Boolean).join(" and ");
    setRow("health", false, "", `Steps allowed. Allow ${missing} too for their achievements.`, `Allow ${missing}`);
  } else {
    setRow("health", st.granted, "Allowed. Steps, sleep and workouts from Health Connect.", "Off. Reads steps, sleep and workouts from Health Connect.", st.granted ? null : "Allow");
  }
  const any = st.granted || st.sleepGranted || st.exerciseGranted;
  access.health = any;
  return any;
}

async function refreshAccess() {
  let st;
  try {
    st = await invoke("access_status");
  } catch (e) {
    return false; // Desktop dev build.
  }
  setRow("usage", st.usage, "Allowed. Screen time, unlocks and app categories.", "Off. Android lists it under Settings › Usage access: pick rpg.");
  setRow("calls", st.callLog, "Allowed. Call counts and minutes.", "Off. Only counts and durations are read.");
  if (st.photosPartial) setRow("photos", false, "", "Only some photos are allowed, so most go uncounted. Allow all photos.", "Allow all");
  else setRow("photos", st.photos, "Allowed. When camera photos are taken.", "Off. Only when each photo was taken is read, never the photo.", st.photos ? null : "Allow");
  setRow("bluetooth", st.bluetooth, "Allowed. Tag devices below to track them.", "Off. Lists paired devices so you can tag your car, headphones and so on.");
  access.usage = st.usage;
  access.calls = st.callLog;
  access.photos = st.photos;
  if (st.location && !st.backgroundLocation) {
    setRow("places", false, "", "Allowed while rpg is open. Pick “Allow all the time” so visits count while it's closed.", "Allow all the time");
  } else if (st.location && !st.locationOn) {
    setRow("places", false, "", "Location is switched off, which hides Wi-Fi names. Turn it on in quick settings.", null);
    $("places-btn").hidden = true;
  } else {
    setRow("places", st.location, "Allowed. Tag networks below to track them.", "Off. Tag your home, work or gym Wi-Fi to track time at each. Android calls this location access (rpg reads only the Wi-Fi name) and asks twice: pick “While using the app”, then “Allow all the time”.", st.location ? null : "Allow");
  }
  access.bluetooth = st.bluetooth;
  setRow("motion", st.motion, "Allowed. Walks, runs, bike rides and drives as the phone detects them.", "Off. Detects walks, runs, bike rides and drives from the phone's motion, never where you go.");
  access.places = st.location;
  access.motion = st.motion;
  return st.usage || st.callLog || st.photos;
}

function renderSetup() {
  const none = !access.health && !access.usage && !access.calls && !access.photos;
  $("setup").hidden = !none;
}

/** Refresh access, and sync when anything can be read. */
async function checkAndSync() {
  const health = await checkHealth();
  const other = await refreshAccess();
  renderSetup();
  // The battery needs no access, so there's always something to sync.
  await sync();
  return health || other;
}

$("health-btn").addEventListener("click", async () => {
  try {
    const r = await invoke("connect_health");
    if (r.granted) await sync();
    else toast("Step access wasn't granted.");
  } catch (e) {
    toast(`Health Connect: ${e}`);
  }
  await checkHealth();
});

$("usage-btn").addEventListener("click", async () => {
  try {
    const r = await invoke("request_usage");
    await refreshAccess();
    if (r.granted) {
      await sync();
      await refreshApps();
    }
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

$("photos-btn").addEventListener("click", async () => {
  try {
    const r = await invoke("request_photos");
    await refreshAccess();
    if (r.granted) await sync();
    else toast("Photo access wasn't granted (all photos are needed).");
  } catch (e) {
    toast(`Photos: ${e}`);
  }
});

$("bluetooth-btn").addEventListener("click", async () => {
  try {
    const r = await invoke("request_bluetooth");
    await refreshAccess();
    if (r.granted) await refreshDevices();
    else toast("Nearby devices access wasn't granted.");
  } catch (e) {
    toast(`Bluetooth: ${e}`);
  }
});

$("motion-btn").addEventListener("click", async () => {
  try {
    const r = await invoke("request_motion");
    await refreshAccess();
    if (!r.granted) toast("Physical activity access wasn't granted.");
  } catch (e) {
    toast(`Motion: ${e}`);
  }
});

$("places-btn").addEventListener("click", async () => {
  try {
    const r = await invoke("request_location");
    await refreshAccess();
    if (!r.granted) toast("Location access wasn't granted.");
    else if (!r.background) toast("Visits only count while rpg is open until location is set to “Allow all the time”.");
    await refreshPlaces();
  } catch (e) {
    toast(`Location: ${e}`);
  }
});

// ---- Settings: places ----

const PLACE_TAGS = [["", "Not tracked"], ["home", "Home"], ["work", "Work"], ["gym", "Gym"], ["school", "School"], ["other", "Other"]];

function placeRow(ssid, tag, connected) {
  const li = el("li", tag ? "" : "ignored");
  const head = el("div", "app-head");
  head.append(el("span", "app-name", ssid));
  if (connected) head.append(el("span", "app-min", "connected now"));
  li.append(head);
  const ctl = el("div", "app-ctl");
  const select = el("select");
  select.setAttribute("aria-label", `Place for ${ssid}`);
  for (const [v, label] of PLACE_TAGS) {
    const o = el("option", null, label);
    o.value = v;
    select.append(o);
  }
  select.value = tag || "";
  select.addEventListener("change", async () => {
    try {
      await invoke("set_place_tag", { ssid, tag: select.value || null });
      li.classList.toggle("ignored", !select.value);
    } catch (e) {
      toast(`Couldn't save: ${e}`);
    }
  });
  const wrap = el("span", "selwrap");
  wrap.append(select);
  ctl.append(wrap);
  li.append(ctl);
  return li;
}

async function refreshPlaces() {
  $("places-card").hidden = !access.places;
  if (!access.places) return;
  let v;
  try {
    v = await invoke("places");
  } catch (e) {
    return;
  }
  const list = $("places");
  list.replaceChildren();
  // The connected network first (to tag it), then every tagged one.
  const tagged = new Map(v.places.map((p) => [p.ssid, p.tag]));
  if (v.current) list.append(placeRow(v.current, tagged.get(v.current), true));
  for (const p of v.places) if (p.ssid !== v.current) list.append(placeRow(p.ssid, p.tag, false));
  if (!v.current) list.append(el("li", "empty", "Not on Wi-Fi now. Connect to a place's network to tag it."));
}

// ---- Settings: devices ----

const DEVICE_TAGS = [["", "Not tracked"], ["car", "Car"], ["headphones", "Headphones"], ["speaker", "Speaker"], ["watch", "Watch"], ["other", "Other"]];

function deviceRow(d) {
  const li = el("li", d.tag ? "" : "ignored");
  const head = el("div", "app-head");
  head.append(el("span", "app-name", d.name));
  li.append(head);
  const ctl = el("div", "app-ctl");
  const select = el("select");
  select.setAttribute("aria-label", `Tag for ${d.name}`);
  for (const [v, label] of DEVICE_TAGS) {
    const o = el("option", null, label);
    o.value = v;
    select.append(o);
  }
  select.value = d.tag || "";
  select.addEventListener("change", async () => {
    try {
      await invoke("set_device_tag", { address: d.address, tag: select.value || null });
      li.classList.toggle("ignored", !select.value);
    } catch (e) {
      toast(`Couldn't save: ${e}`);
    }
  });
  const wrap = el("span", "selwrap");
  wrap.append(select);
  ctl.append(wrap);
  li.append(ctl);
  return li;
}

async function refreshDevices() {
  $("devices-card").hidden = !access.bluetooth;
  if (!access.bluetooth) return;
  let devices = [];
  try {
    devices = await invoke("paired_devices");
  } catch (e) {
    return;
  }
  const list = $("devices");
  list.replaceChildren();
  if (!devices.length) list.append(el("li", "empty", "No paired devices. Pair one in Android's Bluetooth settings first."));
  for (const d of devices) list.append(deviceRow(d));
}

// ---- Settings: profile, quests, apps ----

const CATEGORIES = ["scroll", "messaging", "social", "video", "game", "audio", "image", "news", "maps", "productivity", "accessibility", "other"];

function appRow(a) {
  const li = el("li", a.ignored ? "ignored" : "");
  const head = el("div", "app-head");
  const name = el("span", "app-name", a.label);
  name.title = a.id;
  head.append(name, el("span", "app-min", `${duration(a.minutes)} this week`));
  li.append(head);

  const ctl = el("div", "app-ctl");
  const select = el("select");
  select.setAttribute("aria-label", `Category for ${a.label}`);
  const own = el("option", null, `${a.declared} (its own)`);
  own.value = "";
  select.append(own);
  for (const c of CATEGORIES.includes(a.category) ? CATEGORIES : [...CATEGORIES, a.category]) {
    if (c === a.declared) continue;
    const o = el("option", null, c);
    o.value = c;
    select.append(o);
  }
  select.value = a.overridden ? a.category : "";

  const sw = el("label", "switch-label");
  const box = el("span", "switch");
  const input = el("input");
  input.type = "checkbox";
  input.checked = a.ignored;
  input.setAttribute("aria-label", `Leave ${a.label} out of screen time`);
  box.append(input, el("span"));
  sw.append(box, document.createTextNode("Leave out"));

  const save = async () => {
    try {
      await invoke("set_app", { id: a.id, category: select.value || null, ignored: input.checked });
      li.classList.toggle("ignored", input.checked);
    } catch (e) {
      toast(`Couldn't save: ${e}`);
    }
  };
  select.addEventListener("change", save);
  input.addEventListener("change", save);
  const wrap = el("span", "selwrap");
  wrap.append(select);
  ctl.append(wrap, sw);
  li.append(ctl);
  return li;
}

async function refreshApps() {
  let v;
  try {
    v = await invoke("settings_view");
  } catch (e) {
    toast(`Settings: ${e}`);
    return;
  }
  if (document.activeElement !== $("name-input")) $("name-input").value = v.name;
  $("quests-toggle").checked = v.quests_enabled;
  $("quests-state").textContent = v.quests_enabled
    ? "On. The first sync after midnight may offer a quest."
    : "Off. No quest offers.";
  $("apps-card").hidden = !access.usage;
  const list = $("apps");
  list.replaceChildren();
  if (!v.apps.length) list.append(el("li", "empty", "No app use in the last week yet."));
  for (const a of v.apps) list.append(appRow(a));
  const n = v.apps.length;
  $("apps-summary").textContent = n ? `${n} app${n === 1 ? "" : "s"} this week` : "No apps yet";
  list.append(el("li", "empty", "Changes count from the next recorded day. Days already recorded keep their totals."));
}

async function refreshSettings() {
  await Promise.all([checkHealth(), refreshAccess(), refreshBanners(), refreshSounds()]);
  renderSetup();
  await refreshDevices();
  await refreshPlaces();
  await refreshApps();
}

$("name-save").addEventListener("click", async () => {
  try {
    await invoke("set_name", { name: $("name-input").value.trim() });
    toast("Saved.", true);
    await refreshSheet();
  } catch (e) {
    toast(`Couldn't save the name: ${e}`);
  }
});

$("quests-toggle").addEventListener("change", async (e) => {
  try {
    await invoke("set_quests_enabled", { enabled: e.target.checked });
  } catch (err) {
    toast(`Couldn't change quests: ${err}`);
  }
  await refreshApps();
  await refreshQuests();
});

// ---- Sounds ----

const FALLBACK = {
  pool: "A random file from its folder",
  default: "Same as Achievement",
  none: "Nothing yet",
};

function renderSounds(v) {
  $("sound-toggle").checked = !v.muted;
  $("sound-state").textContent = v.muted ? "Muted." : "On.";
  $("volume").value = Math.round(v.volume * 100);
  $("volume-value").textContent = `${Math.round(v.volume * 100)}%`;
  const box = $("sound-slots");
  box.textContent = "";
  v.slots.forEach((s, i) => {
    if (i === 2) {
      const h = document.createElement("p");
      h.className = "slot-group";
      h.textContent = "By tier";
      box.append(h);
    }
    const row = document.createElement("div");
    row.className = "row";
    const info = document.createElement("div");
    const name = document.createElement("strong");
    name.textContent = s.label;
    const state = document.createElement("span");
    state.className = "state file";
    state.textContent = s.pinned ? (s.exists ? s.pinned : `${s.pinned} (missing)`) : FALLBACK[s.fallback];
    info.append(name, state);
    const ctl = document.createElement("div");
    ctl.className = "slot-ctl";
    const button = (label, title, fn) => {
      const b = document.createElement("button");
      b.type = "button";
      b.className = "ghost small";
      b.textContent = label;
      b.title = title;
      b.setAttribute("aria-label", `${title}: ${s.label}`);
      b.addEventListener("click", fn);
      ctl.append(b);
    };
    if (s.exists || (!s.pinned && s.fallback !== "none")) button("▶", "Play", () => soundAction("preview_sound", s.id));
    button("Choose", "Choose a file", () => soundAction("choose_sound", s.id));
    if (s.pinned) button("✕", "Stop using this file", () => soundAction("clear_sound", s.id));
    row.append(info, ctl);
    box.append(row);
  });
}

async function refreshSounds() {
  try {
    renderSounds(await invoke("sounds"));
  } catch (e) {
    toast(`Sounds: ${e}`);
  }
}

async function soundAction(cmd, slot) {
  try {
    const v = await invoke(cmd, { slot });
    if (v) renderSounds(v);
  } catch (e) {
    toast(`${e}`);
  }
}

$("sound-toggle").addEventListener("change", async (e) => {
  try {
    renderSounds(await invoke("set_sound_muted", { muted: !e.target.checked }));
  } catch (err) {
    toast(`Couldn't change sounds: ${err}`);
    await refreshSounds();
  }
});

$("volume").addEventListener("input", (e) => {
  $("volume-value").textContent = `${e.target.value}%`;
});

$("volume").addEventListener("change", async (e) => {
  try {
    renderSounds(await invoke("set_sound_volume", { volume: Number(e.target.value) / 100 }));
    // A taste of the new level.
    await invoke("preview_sound", { slot: "achievement" }).catch(() => {});
  } catch (err) {
    toast(`Couldn't change the volume: ${err}`);
    await refreshSounds();
  }
});

// ---- Unlock banner settings ----

async function refreshBanners() {
  let st;
  try {
    st = await invoke("banner_status");
  } catch (e) {
    $("banners").hidden = true; // Desktop dev build.
    return;
  }
  setRow("overlay", st.overlay, "Allowed. Banners draw over other apps.", "Off. Unlocks arrive as notifications instead.");
  setRow("notify", st.notifications, "Allowed.", st.overlay ? "Off. Only needed if banners are turned off." : "Off. Background unlocks can't be shown.");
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
    toast("Switch to another app: the banner shows in 5 seconds.", true);
  } catch (e) {
    toast(`Test banner: ${e}`);
  }
});

// ---- Sync ----

function renderToday(r) {
  $("today-steps").textContent = fmt(r.today_steps);
  $("today-bar").style.width = `${Math.min(100, (100 * r.today_steps) / GOAL)}%`;
  const more = [];
  if (r.today_screen_minutes != null) more.push(`${duration(r.today_screen_minutes)} on screen`);
  if (r.today_call_minutes != null) more.push(`${duration(r.today_call_minutes)} on calls`);
  if (r.today_workout_minutes != null) more.push(`${r.today_workout_minutes} min workout`);
  if (r.today_photos != null) more.push(`${r.today_photos} photo${r.today_photos === 1 ? "" : "s"}`);
  if (r.last_sleep_minutes != null) more.push(`${duration(r.last_sleep_minutes)} asleep last night`);
  if (r.well_rested) more.push(`Well Rested: ×${r.well_rested} exp today`);
  $("today-more").textContent = more.join(" · ");
  $("today-more").hidden = !more.length;
}

async function sync() {
  if (syncing) return;
  syncing = true;
  $("sync").disabled = true;
  try {
    const r = await invoke("sync");
    renderToday(r);
    const volume = r.volume;
    for (const q of r.quests.filter((q) => q.status === "completed")) {
      enqueue({ tier: q.tier, label: "quest complete", title: q.name, xp: q.xp, sound: q.sound, volume });
    }
    // A first sync can unlock a pile at once: show the first few, then sum up the rest.
    const shown = r.unlocks.slice(0, 4);
    for (const u of shown) enqueue({ tier: u.tier, title: u.title, text: u.text, xp: u.xp, sound: u.sound, volume });
    const rest = r.unlocks.length - shown.length;
    if (rest > 0) enqueue({ tier: "gold", label: "and more", title: `+${rest} more unlocks`, text: "See Achievements." });
    for (const lvl of r.level_ups.slice(-1)) enqueue({ tier: "gold", label: "level up", title: `Level ${lvl}`, sound: r.level_up_sound, volume });
    if (r.newly_rested) enqueue({ tier: "gold", label: "buff", title: "Well Rested", text: `A good night: ×${r.well_rested} exp today.` });
    if (r.offer) enqueue({ tier: r.offer.tier, label: "quest offered", title: r.offer.name, text: r.offer.hint || r.offer.text });
    if (r.new_days) $("today-note").textContent = `Recorded ${r.new_days} new day${r.new_days === 1 ? "" : "s"}, +${fmt(r.xp)} exp.`;
    await refreshSheet();
    await refreshQuests();
  } catch (e) {
    toast(`Sync failed: ${e}`);
  } finally {
    syncing = false;
    $("sync").disabled = false;
  }
}

$("sync").addEventListener("click", async () => {
  if (!(await checkAndSync())) toast("Turn on steps, screen time, calls or photos in Settings first.");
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

// Back from a system settings screen, or the app returning to the foreground: refresh and sync.
document.addEventListener("visibilitychange", async () => {
  if (document.visibilityState !== "visible") return;
  await refreshBanners();
  await checkAndSync();
  if (current === "settings") await refreshApps();
});

(async function start() {
  show(pageFromHash());
  await refreshSheet();
  await refreshBanners();
  if (await invoke("debug_tools")) $("debug").hidden = false;
  await checkAndSync();
  await refreshQuests();
})();
