// Everything rendered goes through textContent: event data and LLM text are untrusted.
(function () {
  "use strict";
  const $ = (id) => document.getElementById(id);

  function el(tag, cls, text) {
    const e = document.createElement(tag);
    if (cls) e.className = cls;
    if (text !== undefined && text !== null) e.textContent = String(text);
    return e;
  }

  async function api(path) {
    const r = await fetch(path);
    if (!r.ok) throw new Error(path + ": " + r.status);
    return r.json();
  }

  // Writes carry the launch token from the page; the browser adds Origin. A refusal (409) or a
  // failure (503) arrives as { error }, shown as is.
  const TOKEN = (document.querySelector('meta[name="rpg-token"]') || {}).content || "";

  async function post(path, body) {
    const r = await fetch(path, {
      method: "POST",
      headers: { "Content-Type": "application/json", "X-Rpg-Token": TOKEN },
      body: JSON.stringify(body || {}),
    });
    let data = null;
    try { data = await r.json(); } catch (e) { data = null; }
    if (r.ok) return data;
    // A 403 has no body: the app restarted with a new token since this page loaded.
    if (r.status === 403) throw new Error("The sheet is out of date. Reload the page.");
    throw new Error(data && data.error ? data.error : path + ": " + r.status);
  }

  function ago(iso) {
    if (!iso) return "";
    const s = Math.max(0, (Date.now() - new Date(iso).getTime()) / 1000);
    if (s < 60) return "just now";
    if (s < 3600) return Math.floor(s / 60) + "m ago";
    if (s < 86400) return Math.floor(s / 3600) + "h ago";
    return Math.floor(s / 86400) + "d ago";
  }

  const num = (n) => (typeof n === "number" ? n.toLocaleString() : String(n));

  // Last path segment: "C:/Users/me/rpg" and "octo/rpg" both show as "rpg".
  function repoName(repo) {
    const parts = (repo || "").split(/[\\/]+/).filter(Boolean);
    return parts.length ? parts[parts.length - 1] : (repo || "");
  }

  // Rank order, lowest first. Tier strings come from the server; only these ever reach CSS.
  const TIERS = ["bronze", "silver", "gold", "platinum", "legendary", "celestial"];
  const tierVar = (t) => (TIERS.includes(t) ? "var(--" + t + ")" : "var(--gold)");

  // The highest known tier among an event's achievements; gold when none is known, null for none.
  function rowTier(achs) {
    if (!achs.length) return null;
    const ranks = achs.map((a) => TIERS.indexOf(a.tier)).filter((i) => i >= 0);
    return ranks.length ? TIERS[Math.max(...ranks)] : "gold";
  }

  // Plain names for event kinds that arrive without a label of their own.
  const KIND_LABELS = {
    commit: "Commit", push: "Push", pr_opened: "Opened a PR", pr_merged: "Merged a PR", review_submitted: "Review",
    merge_conflict_resolved: "Resolved a merge conflict", claude_session_start: "Claude session started",
    claude_session_end: "Claude session ended",
  };

  function eventRow(ev) {
    const li = el("li");
    const achs = ev.achievements || [];
    const top = rowTier(achs);
    if (top) {
      li.classList.add("has-ach");
      li.style.setProperty("--tier", tierVar(top));
    }
    // Base exp here; achievement exp rides on its own badge, so the row adds up to ev.xp.
    // A quest event's reward is its own exp (quest_xp), shown in this column.
    const base = (ev.base_xp !== undefined ? ev.base_xp : ev.xp) + (ev.quest_xp || 0);
    const xp = el("span", "xp" + (base ? "" : " zero"), base ? "+" + num(base) + " exp" : achs.length ? "" : "no exp");
    xp.title = "Total: " + num(ev.xp) + " exp";
    li.appendChild(xp);
    const kind = el("span", "kind", (ev.label || KIND_LABELS[ev.kind] || ev.kind) + (ev.backfill ? " (history)" : ""));
    achs.forEach((a) => {
      const b = el("span", "achbadge", "★ " + a.name + " +" + num(a.xp));
      b.style.setProperty("--tier", tierVar(a.tier));
      b.title = "Achievement: " + a.name + " (+" + num(a.xp) + " exp)";
      kind.appendChild(b);
    });
    li.appendChild(kind);
    const repo = el("span", "repo", repoName(ev.repo));
    if (ev.repo) repo.title = ev.repo;
    li.appendChild(repo);
    const when = el("span", "when", ago(ev.ts));
    when.title = ev.ts;
    li.appendChild(when);
    return li;
  }

  function fill(list, rows, emptyText) {
    list.replaceChildren();
    if (!rows.length) {
      list.appendChild(el("li", "empty", emptyText));
      return;
    }
    rows.forEach((r) => list.appendChild(eventRow(r)));
  }

  const TOTAL_LABELS = [
    ["commits", "Commits"], ["prs_opened", "PRs opened"], ["prs_merged", "PRs merged"],
    ["reviews", "Reviews"], ["sessions", "Claude sessions"],
  ];

  async function loadCharacter() {
    const c = await api("/api/character");
    $("name").textContent = c.name || "you";
    $("cls").textContent = "Crawler" + (c.title ? " · " + c.title : "");
    document.title = "rpg: " + (c.name ? c.name + "'s " : "") + "Character Sheet";
    $("level").textContent = c.level;
    $("crest").classList.toggle("wide", String(c.level).length >= 3);
    const pct = c.level_span ? Math.min(100, (c.into_level / c.level_span) * 100) : 0;
    $("ringfill").style.strokeDashoffset = String(100 - pct);
    $("xptext").textContent = c.into_level.toLocaleString() + " / " + c.level_span.toLocaleString() +
      " exp to level " + (c.level + 1);
    $("xptotal").textContent = c.total_xp.toLocaleString() + " total";
    const totals = $("totals");
    totals.replaceChildren();
    TOTAL_LABELS.forEach(([k, label]) => {
      const s = el("div", "stat");
      s.appendChild(el("b", null, c.totals[k]));
      s.appendChild(el("span", null, label));
      totals.appendChild(s);
    });
    fill($("recent"), c.recent, "Nothing yet. Go commit something.");
    renderSkills(c.skills || []);
  }

  // One skill row can be open at a time; its detail is cached so the 5s refresh doesn't flicker.
  let openSkill = null;
  const skillCache = {};

  function renderSkills(skills) {
    const list = $("skills");
    const focused = document.activeElement && document.activeElement.dataset ? document.activeElement.dataset.skill : null;
    list.replaceChildren();
    if (!skills.length) {
      list.appendChild(el("li", "empty", "No skills yet. They grow from what you commit, review and ship."));
      return;
    }
    if (openSkill && !skills.some((s) => s.id === openSkill)) openSkill = null;
    skills.forEach((s) => {
      const open = s.id === openSkill;
      const li = el("li", "srow" + (open ? " open" : ""));
      li.dataset.skill = s.id;
      li.tabIndex = 0;
      li.setAttribute("role", "button");
      li.setAttribute("aria-expanded", String(open));
      li.appendChild(el("span", "sname", s.name));
      li.appendChild(el("span", "slvl", "Lv " + s.level));
      const bar = el("div", "sbar");
      bar.setAttribute("role", "progressbar");
      bar.setAttribute("aria-label", s.name);
      const fillEl = el("div", "sfill");
      fillEl.style.width = (s.level_span ? Math.min(100, (s.into_level / s.level_span) * 100) : 0) + "%";
      bar.appendChild(fillEl);
      li.appendChild(bar);
      const xp = el("span", "sxp", s.xp.toLocaleString() + " exp");
      xp.title = s.into_level + " / " + s.level_span + " to Lv " + (s.level + 1) + (s.last_at ? " · last " + ago(s.last_at) : "");
      li.appendChild(xp);
      const toggle = () => {
        openSkill = open ? null : s.id;
        renderSkills(skills);
      };
      li.addEventListener("click", toggle);
      li.addEventListener("keydown", (e) => {
        if (e.key === "Enter" || e.key === " ") { e.preventDefault(); toggle(); }
      });
      list.appendChild(li);
      if (open) {
        const detail = el("li", "sdetail");
        list.appendChild(detail);
        if (skillCache[s.id]) skillDetail(detail, skillCache[s.id]);
        else detail.appendChild(el("span", "empty", "Loading…"));
        api("/api/skills/" + encodeURIComponent(s.id)).then((d) => {
          skillCache[s.id] = d;
          if (detail.isConnected) skillDetail(detail, d);
        }).catch((e) => console.error(e));
      }
      if (focused === s.id) li.focus();
    });
  }

  const EVENT_PHRASES = {
    commit: "commit", push: "push", pr_opened: "opened PR", pr_merged: "merged PR", review_submitted: "review",
    merge_conflict_resolved: "resolved merge conflict", claude_session_start: "Claude session start", claude_session_end: "Claude session",
  };

  // "+10 exp per commit touching *.rs in repos matching **/rpg", patterns as code.
  function earnedLine(earned) {
    const p = el("p", "searned");
    if (!earned) {
      p.textContent = "This skill's file was removed. Its history stays.";
      return p;
    }
    const patterns = (lead, list) => {
      p.appendChild(document.createTextNode(lead));
      list.forEach((g, i) => {
        if (i) p.appendChild(document.createTextNode(", "));
        p.appendChild(el("code", null, g));
      });
    };
    p.appendChild(el("b", null, "+" + num(earned.xp) + " exp"));
    p.appendChild(document.createTextNode(" per " + earned.events.map((k) => EVENT_PHRASES[k] || k).join(" or ")));
    if (earned.globs) patterns(" touching ", earned.globs);
    if (earned.repos) patterns(" in repos matching ", earned.repos);
    return p;
  }

  function section(title) {
    const sec = el("div", "ssec");
    sec.appendChild(el("h4", null, title));
    return sec;
  }

  // XP per week, oldest first; the last bar is the current week.
  function activity(weekly) {
    const sec = section("Last " + weekly.length + " weeks");
    const max = Math.max(...weekly, 0);
    const bars = el("div", "sweeks");
    weekly.forEach((xp, i) => {
      const ago = weekly.length - 1 - i;
      const b = el("span", "sweek" + (xp ? "" : " none"));
      b.style.height = (max ? Math.max(6, (xp / max) * 100) : 6) + "%";
      b.title = (ago === 0 ? "This week" : ago === 1 ? "Last week" : ago + " weeks ago") + ": " + num(xp) + " exp";
      bars.appendChild(b);
    });
    sec.appendChild(bars);
    const total = weekly.reduce((a, b) => a + b, 0);
    sec.appendChild(el("div", "snote", total ? num(total) + " exp in this stretch" : "Quiet lately."));
    return sec;
  }

  function topRepos(repos) {
    const sec = section("Trained in");
    if (!repos.length) {
      sec.appendChild(el("div", "snote", "No repos yet."));
      return sec;
    }
    const ul = el("ul", "srepos");
    repos.forEach((r) => {
      const li = el("li");
      const name = el("span", "srepo", repoName(r.repo));
      name.title = r.repo;
      li.appendChild(name);
      li.appendChild(el("span", "sxp", num(r.xp) + " exp"));
      ul.appendChild(li);
    });
    sec.appendChild(ul);
    return sec;
  }

  // A skill_level ladder: the tier reached, and the next step's level.
  function ladderLine(a, level) {
    const steps = a.steps || [];
    const reached = steps.filter((s) => s.unlocked).pop();
    const next = steps.find((s) => !s.unlocked);
    const name = a.name.indexOf(":") > 0 ? a.name.slice(0, a.name.indexOf(":")) : "Skill ladder";
    const row = el("div", "sladder");
    const t = reached ? reached.tier : next ? next.tier : a.tier;
    row.style.setProperty("--tier", tierVar(t));
    row.appendChild(el("span", "stier" + (reached ? "" : " locked"), reached ? cap(reached.tier) : "Unranked"));
    let text;
    if (!next) text = name + " complete";
    else if (typeof next.at === "number") {
      const left = Math.max(0, next.at - level);
      text = cap(next.tier) + " at Lv " + next.at + " · " + left + (left === 1 ? " level" : " levels") + " to go";
    } else text = cap(next.tier) + " next";
    const label = el("span", "snote", text);
    label.title = a.name;
    row.appendChild(label);
    return row;
  }

  function skillDetail(box, d) {
    box.replaceChildren();
    box.appendChild(earnedLine(d.earned));
    if (d.lines) {
      // Lines in this skill's files across the commits that trained it (lockfiles left out).
      const p = el("p", "slines");
      p.appendChild(el("b", "add", "+" + num(d.lines.added)));
      p.appendChild(document.createTextNode(" lines written · "));
      p.appendChild(el("b", "del", "−" + num(d.lines.removed)));
      p.appendChild(document.createTextNode(" removed"));
      p.title = "Lines in files this skill matches, across the commits that trained it. Lockfiles are left out.";
      box.appendChild(p);
    }
    const grid = el("div", "sgrid");
    grid.appendChild(activity(d.weekly || []));
    grid.appendChild(topRepos(d.repos || []));
    if ((d.ladders || []).length) {
      const sec = section("Rank");
      d.ladders.forEach((a) => sec.appendChild(ladderLine(a, d.level)));
      grid.appendChild(sec);
    }
    box.appendChild(grid);
  }

  const cap = (s) => (s ? s.charAt(0).toUpperCase() + s.slice(1) : "");

  // A ladder's bar runs toward its next locked step: "Silver · 412 / 1,000".
  function ladderProgress(a) {
    const steps = a.steps || [];
    const next = steps.find((s) => !s.unlocked);
    const have = typeof a.progress === "number" ? a.progress : null;
    const wrap = el("div", "aprog");
    const bar = el("div", "abar");
    bar.setAttribute("role", "progressbar");
    bar.setAttribute("aria-label", a.name);
    const fillEl = el("div", "afill");
    let label;
    if (!next) {
      fillEl.style.width = "100%";
      label = cap(a.tier) + " · complete";
    } else {
      const at = typeof next.at === "number" ? next.at : null;
      fillEl.style.width = (at && have !== null ? Math.min(100, (have / at) * 100) : 0) + "%";
      label = cap(next.tier) + " · " + (have !== null ? num(have) : "?") + " / " + num(next.at);
    }
    bar.appendChild(fillEl);
    bar.title = steps.map((s) => cap(s.tier) + " " + num(s.at) + (s.unlocked ? " ✓" : "")).join(" · ");
    wrap.appendChild(bar);
    wrap.appendChild(el("div", "atext", label));
    return wrap;
  }

  // "◆ Gold": a gem, then the tier's name.
  function tierLabel(tier) {
    const t = el("div", "tier " + tier, tier);
    t.prepend(el("span", "gem"));
    return t;
  }

  // "14 of 52 unlocked", then one gem per tier with how many of that tier are unlocked.
  function tally(list, got, total) {
    const box = $("tally");
    box.replaceChildren();
    const sum = el("span", "tsum");
    sum.appendChild(el("b", null, num(got)));
    sum.appendChild(document.createTextNode(" of " + num(total) + " unlocked"));
    box.appendChild(sum);
    TIERS.forEach((t) => {
      const n = list.filter((a) => a.unlocked && a.tier === t).length;
      const all = list.filter((a) => a.tier === t).length;
      if (!all) return;
      const item = el("span", "tt" + (n ? "" : " none"));
      item.style.setProperty("--tier", tierVar(t));
      const gem = el("span", "gem");
      gem.style.setProperty("--tier", tierVar(t));
      item.appendChild(gem);
      item.appendChild(el("b", null, num(n)));
      item.appendChild(document.createTextNode(" " + t));
      box.appendChild(item);
    });
  }

  async function loadAchievements() {
    const data = await api("/api/achievements");
    const list = data.achievements || [];
    const hidden = data.hidden_remaining || 0;
    const got = list.filter((a) => a.unlocked).length;
    $("achcount").textContent = got + "/" + (list.length + hidden);
    const grid = $("achievements");
    grid.replaceChildren();
    if (!list.length && !hidden) grid.appendChild(el("p", "empty", "No achievement rules loaded."));
    tally(list, got, list.length + hidden);
    list.forEach((a) => {
      const card = el("div", "ach " + (a.unlocked ? "unlocked t-" + a.tier : "locked") + (a.ladder ? " ladder" : ""));
      card.appendChild(tierLabel(a.tier));
      card.appendChild(el("div", "name", a.name));
      if (a.enabled === false) card.appendChild(el("span", "off", "off"));
      const text = a.unlocked ? a.flavor_text_latest : a.hint;
      if (text) card.appendChild(el("div", "desc", text));
      if (a.ladder) card.appendChild(ladderProgress(a));
      if (a.unlocked) {
        card.appendChild(el("div", "meta", "Unlocked " + a.count + "x" + (a.last_at ? " · last " + ago(a.last_at) : "")));
      }
      grid.appendChild(card);
    });
    const left = $("hiddenleft");
    left.hidden = hidden <= 0;
    left.textContent = hidden === 1 ? "1 hidden achievement remains" : hidden + " hidden achievements remain";
  }

  const pct = (x) => Math.round(x * 1000) / 10 + "%";

  // When quests are switched off, the Quests tab shows only a note saying so.
  async function loadQuests() {
    const q = await api("/api/quests");
    $("questsoff").hidden = q.enabled;
    $("questbody").hidden = !q.enabled;
    if (!q.enabled) return;
    const totals = $("questtotals");
    totals.replaceChildren();
    [[q.chain, "Chain"], ["×" + q.multiplier, "Multiplier"], [q.best_chain, "Best chain"],
     [q.completed, "Completed"], [q.failed, "Failed"]].forEach(([v, label]) => {
      const s = el("div", "stat");
      s.appendChild(el("b", null, v));
      s.appendChild(el("span", null, label));
      totals.appendChild(s);
    });
    const log = $("questlog");
    log.replaceChildren();
    if (!q.log.length) log.appendChild(el("li", "empty", "No quests resolved yet."));
    q.log.forEach((r) => {
      const done = r.status === "completed";
      const li = el("li", "qrow " + (done ? "done" : "lost"));
      li.style.setProperty("--tier", tierVar(r.tier));
      li.appendChild(el("span", "qres", done ? "Completed" : "Failed"));
      li.appendChild(el("span", "qname", r.name));
      li.appendChild(el("span", "qdetail", done ? "+" + num(r.reward) + " exp" : "chain lost: " + num(r.chain_lost)));
      const when = el("span", "when", ago(r.ts));
      when.title = r.ts || "";
      li.appendChild(when);
      log.appendChild(li);
    });
    const board = $("questboard");
    board.replaceChildren();
    q.board.forEach((b) => {
      const card = el("div", "ach quest t-" + (TIERS.includes(b.tier) ? b.tier : "gold") + (b.completions ? " unlocked" : " locked"));
      card.appendChild(tierLabel(b.tier));
      card.appendChild(el("div", "name", b.name));
      if (!b.enabled) card.appendChild(el("span", "off", "off"));
      if (b.hint) card.appendChild(el("div", "desc", b.hint));
      const loot = b.drop_chance === null || b.drop_chance === undefined ? "" : " · " + pct(b.drop_chance) + " loot";
      card.appendChild(el("div", "meta", pct(b.chance) + " chance · " + b.minutes + " min · done " + b.completions + "x" + loot));
      board.appendChild(card);
    });
  }

  let currentKind = "";

  async function loadEvents() {
    const kind = currentKind;
    const rows = await api("/api/events?limit=200" + (kind ? "&kind=" + encodeURIComponent(kind) : ""));
    // A refresh started before the last chip click can land after it; drop its stale rows.
    if (kind !== currentKind) return;
    fill($("eventlog"), rows, "No events.");
  }

  // ---- Inventory ----
  // Every name, tier and flavor here is the item's face from the server: a disguised curse
  // arrives as its disguise.

  // The compact line on the Character tab: what's running, curses in crimson.
  async function loadEffectLine() {
    const line = $("effline");
    let inv;
    try { inv = await api("/api/inventory"); } catch (e) { line.hidden = true; return; }
    line.replaceChildren();
    inv.active.forEach((e, i) => {
      if (i) line.appendChild(document.createTextNode(" | "));
      line.appendChild(el("span", e.curse ? "curse" : null, e.summary));
    });
    line.hidden = !inv.active.length;
  }

  let lastInv = null;
  let busy = false;
  // Inline messages next to a button, by action key: { text, until }.
  const notes = {};
  const NOTE_MS = 4000;

  function note(key, text) {
    notes[key] = { text: text, until: Date.now() + NOTE_MS };
    setTimeout(() => {
      if (notes[key] && notes[key].until <= Date.now()) delete notes[key];
      if (lastInv) renderInventory(lastInv);
    }, NOTE_MS + 50);
  }

  function btn(label, key, fn, disabled) {
    const b = el("button", "btn", label);
    b.type = "button";
    b.dataset.act = key + "/" + label;
    b.disabled = !!disabled;
    b.addEventListener("click", fn);
    return b;
  }

  // A cell of buttons, with the action's inline message (if one is showing) after them.
  function acts(key, ...buttons) {
    const cell = el("span", "iacts");
    buttons.forEach((b) => cell.appendChild(b));
    const n = notes[key];
    if (n && n.until > Date.now()) cell.appendChild(el("span", "inote", n.text));
    return cell;
  }

  // Run one write; a refusal shows next to the button. The tab reloads either way.
  async function act(key, path, body, onOk) {
    if (busy) return;
    busy = true;
    try {
      const r = await post(path, body);
      if (onOk) onOk(r || {});
    } catch (e) {
      note(key, e.message);
    } finally {
      busy = false;
      loadInventory().catch((e) => console.error(e));
    }
  }

  function faceEl(face, cls) {
    const wrap = el("span", (cls || "iname") + (face.unknown ? " unknown" : ""));
    wrap.style.setProperty("--tier", tierVar(face.tier));
    wrap.appendChild(el("span", "gem"));
    wrap.appendChild(document.createTextNode(face.name));
    if (face.flavor) wrap.title = face.flavor;
    return wrap;
  }

  // An item's face as a button that opens its Inspect view. `back`, if given, returns to
  // whatever the modal was showing (the open-box reveal) instead of closing it.
  function inspectable(face, cls, back) {
    const b = el("button", "inspect");
    b.type = "button";
    b.title = "Inspect";
    b.appendChild(faceEl(face, cls));
    b.addEventListener("click", () => inspect(face, back));
    return b;
  }

  const WHEN = { consumable: "When used", charm: "While equipped", title: "When worn" };

  // What an item does (and its curse), in the Inspect markup.
  function itemBody(face) {
    const sec = el("div", "does");
    if (face.unknown) sec.appendChild(el("p", "why", "Its item file is gone, so nothing more is known about it."));
    else {
      sec.appendChild(el("h4", null, WHEN[face.category] || "What it does"));
      const ul = sec.appendChild(el("ul"));
      face.does.forEach((l) => ul.appendChild(el("li", null, l)));
      if (face.curse.length) {
        sec.appendChild(el("h4", "curse", "Curse"));
        const cl = sec.appendChild(el("ul", "curse"));
        face.curse.forEach((l) => cl.appendChild(el("li", null, l)));
      }
    }
    return sec;
  }

  // What an item is and what it does, in plain words.
  function inspect(face, back) {
    const nodes = [];
    const head = el("div", "ihead");
    head.appendChild(faceEl(face, "iname big"));
    // A known cursed item (its curse is listed) keeps the crimson look of its reveal.
    const cursed = face.curse.length > 0;
    head.appendChild(el("div", "psub" + (cursed ? " curse" : ""), (cursed ? "Cursed " + face.tier : cap(face.tier)) + " " + face.category));
    nodes.push(head);
    if (face.flavor) nodes.push(el("p", "iflavor", face.flavor));
    nodes.push(itemBody(face));
    const done = el("button", "btn", back ? "Back" : "Close");
    done.type = "button";
    done.addEventListener("click", back || closeModal);
    nodes.push(done);
    openModal(face.name, ...nodes);
    $("mtitle").hidden = true;
    $("mbox").classList.toggle("cursed", cursed);
  }

  function closeBtn(label, fn) {
    const b = el("button", "btn", label);
    b.type = "button";
    b.addEventListener("click", fn || closeModal);
    return b;
  }

  // A card for a curse revealed or an Identify result: kind is "curse", "item" or "rule".
  function revealCard(kind, d) {
    const cursed = kind === "curse" || (kind === "item" && d.cursed);
    const nodes = [el("h3", "rhead" + (cursed ? " curse" : ""), kind === "curse" ? "Cursed!" : "Identified")];
    if (kind === "rule") {
      nodes.push(el("p", "rname", d.name));
      nodes.push(el("p", "rhint", d.hint || "No hint. You'll know it when you see it."));
      nodes.push(closeBtn("Show on Achievements", () => { closeModal(); show("achievements"); }));
      nodes.push(closeBtn("Close"));
    } else {
      const face = d.face;
      if (cursed) {
        const pair = el("div", "flip");
        const was = el("span", "was");
        was.appendChild(faceEl(d.was));
        pair.appendChild(was);
        pair.appendChild(el("span", "arrow", "→"));
        const now = el("span", "now");
        now.appendChild(faceEl(face, "iname big"));
        pair.appendChild(now);
        nodes.push(pair);
        if (kind === "curse" && d.text) nodes.push(el("p", "rtext", d.text));
      } else {
        const one = el("div", "ihead");
        one.appendChild(faceEl(face, "iname big"));
        nodes.push(one);
        nodes.push(el("p", "rtext", "It's exactly what it looks like."));
      }
      nodes.push(itemBody(face));
      nodes.push(closeBtn("Close"));
    }
    openModal("", ...nodes);
    $("mtitle").hidden = true;
    $("mbox").classList.toggle("cursed", cursed);
  }

  // A stack: its face, ×count and its flavor on a second line, then its buttons.
  function stackRow(s, cell) {
    const li = el("li", "irow");
    const who = el("div", "iface");
    const top = el("div", "itop");
    top.appendChild(inspectable(s.face));
    top.appendChild(el("span", "icount", "×" + s.count));
    who.appendChild(top);
    if (s.face.flavor) {
      who.appendChild(el("div", "iflavor", s.face.flavor));
      who.title = s.face.flavor;
    }
    li.appendChild(who);
    li.appendChild(cell);
    return li;
  }

  function emptyRow(list, text) {
    list.appendChild(el("li", "empty", text));
  }

  // ---- Modal: pickers and the open-box reveal ----
  const modalOpen = () => !$("modal").hidden;
  let revealGen = 0;

  function openModal(title, ...nodes) {
    const box = $("mbox");
    box.replaceChildren();
    box.classList.remove("cursed");
    const h = el("h3", "mtitle", title);
    h.id = "mtitle";
    h.hidden = false;
    box.appendChild(h);
    nodes.forEach((n) => box.appendChild(n));
    $("modal").hidden = false;
    const first = box.querySelector("button");
    if (first) first.focus();
  }

  function closeModal() {
    if (!modalOpen()) return;
    revealGen++;
    $("modal").hidden = true;
    $("mbox").replaceChildren();
    loadInventory().catch((e) => console.error(e));
  }

  // options: [{ face } or { label }, with target]; pick(target) runs on a click.
  function picker(title, options, pick) {
    const list = el("ul", "picks");
    options.forEach((o) => {
      const li = el("li");
      const b = el("button", "pick");
      b.type = "button";
      if (o.face) b.appendChild(faceEl(o.face));
      else b.appendChild(el("span", "iname plain", o.label));
      if (o.sub) b.appendChild(el("span", "psub", o.sub));
      if (o.face && o.face.flavor) b.title = o.face.flavor;
      b.addEventListener("click", () => { closeModal(); pick(o.target); });
      li.appendChild(b);
      list.appendChild(li);
    });
    const cancel = el("button", "btn", "Cancel");
    cancel.type = "button";
    cancel.addEventListener("click", closeModal);
    openModal(title, list, cancel);
  }

  const bagStacks = (inv) => inv.consumables.concat(inv.charms.bag, inv.titles);

  function useStack(s, inv) {
    const key = "use:" + s.key;
    const use = (target) => act(key, "/api/loot/use", { row: s.key, target: target }, (r) => {
      if (r.curse) revealCard("curse", r.curse);
      else if (r.identified) revealCard(r.identified.kind, r.identified);
    });
    if (s.target === "identify") {
      const opts = [{ label: "A hidden achievement", target: { kind: "achievement" } }];
      bagStacks(inv).filter((o) => o.key !== s.key).forEach((o) => opts.push({ face: o.face, target: { kind: "item", row: o.key } }));
      picker("Identify what?", opts, use);
    } else if (s.target === "box") {
      const opts = inv.boxes.map((b) => ({ label: cap(b.tier) + " box", sub: "dropped " + ago(b.dropped_at), target: { kind: "box", id: b.id } }));
      picker("Transmute which box?", opts, use);
    } else {
      use(null);
    }
  }

  const reducedMotion = () => window.matchMedia("(prefers-reduced-motion: reduce)").matches;

  // The box shakes, cracks, then its items fade in one at a time. Open all shows the combined haul.
  function reveal(opened) {
    const gen = ++revealGen;
    const top = TIERS[Math.max(0, ...opened.map((o) => TIERS.indexOf(o.tier)))];
    const items = [].concat(...opened.map((o) => o.items));
    const box = el("div", "lootbox");
    box.style.setProperty("--tier", tierVar(top));
    box.appendChild(el("span", "gem"));
    box.appendChild(el("span", "lblabel", opened.length === 1 ? cap(opened[0].tier) + " box" : opened.length + " boxes"));
    const haul = el("ul", "haul");
    const done = el("button", "btn", "Close");
    done.type = "button";
    done.addEventListener("click", closeModal);
    const title = opened.length === 1 ? cap(opened[0].tier) + " box opened" : opened.length + " boxes opened";
    const back = () => openModal(title, box, haul, done);
    back();
    const still = reducedMotion();
    const show = (f) => {
      if (gen !== revealGen) return;
      const li = el("li", still ? null : "fadein");
      li.appendChild(inspectable(f, null, back));
      li.appendChild(el("span", "psub", cap(f.category)));
      if (f.flavor) li.title = f.flavor;
      haul.appendChild(li);
    };
    if (!items.length) haul.appendChild(el("li", "empty", "Empty. Somehow."));
    if (still) {
      box.classList.add("cracked");
      items.forEach(show);
      return;
    }
    box.classList.add("shake");
    setTimeout(() => {
      if (gen !== revealGen) return;
      box.classList.remove("shake");
      box.classList.add("cracked");
      items.forEach((f, i) => setTimeout(() => show(f), 300 + i * 250));
    }, 600);
  }

  const openBox = (key, path, body) => act(key, path, body, (r) => { if (r.opened && r.opened.length) reveal(r.opened); });

  function renderBoxes(inv) {
    const wrap = $("boxes");
    wrap.replaceChildren();
    if (!inv.boxes.length) {
      wrap.appendChild(el("p", "empty", "No boxes. Unlock something."));
      return;
    }
    const chips = el("div", "boxchips");
    TIERS.slice().reverse().forEach((t) => {
      const of = inv.boxes.filter((b) => b.tier === t);
      if (!of.length) return;
      const key = "box:" + t;
      // Boxes arrive oldest first: a chip opens the oldest of its tier.
      const b = btn(cap(t) + " ×" + of.length, key, () => openBox(key, "/api/loot/open", { box: of[0].id }));
      b.classList.add("boxchip");
      b.style.setProperty("--tier", tierVar(t));
      b.prepend(el("span", "gem"));
      chips.appendChild(acts(key, b));
    });
    wrap.appendChild(chips);
    wrap.appendChild(acts("openall", btn("Open all", "openall", () => openBox("openall", "/api/loot/open-all", {}))));
  }

  function renderConsumables(inv) {
    const list = $("consumables");
    list.replaceChildren();
    if (!inv.consumables.length) emptyRow(list, "Nothing to drink, read or break.");
    inv.consumables.forEach((s) => {
      const key = "use:" + s.key;
      const cell = acts(key, btn("Use", key, () => useStack(s, inv), !!s.blocked));
      if (s.blocked) cell.insertBefore(el("span", "why", s.blocked), cell.firstChild.nextSibling);
      list.appendChild(stackRow(s, cell));
    });
  }

  function renderCharms(inv) {
    const c = inv.charms;
    $("charmhead").textContent = "Charms (" + c.equipped.length + " of " + c.slots + " slots" +
      (c.locked_levels.length ? "; next at Lv " + c.locked_levels[0] : "") + ")";
    const list = $("charms");
    list.replaceChildren();
    c.equipped.forEach((e) => {
      const li = el("li", "irow worn");
      li.appendChild(el("div", "iface")).appendChild(inspectable(e.face));
      const key = "unequip:" + e.row;
      li.appendChild(e.stuck ? acts(key, el("span", "stuck", "Cursed. It won't come off."))
        : acts(key, btn("Unequip", key, () => act(key, "/api/loot/unequip", { row: e.row }))));
      list.appendChild(li);
    });
    for (let i = c.equipped.length; i < c.slots; i++) list.appendChild(el("li", "irow slot", "◇ empty"));
    if (c.locked_levels.length) {
      const li = el("li", "irow locks");
      c.locked_levels.forEach((l) => li.appendChild(el("span", "lock", "🔒 Lv " + l)));
      list.appendChild(li);
    }
    const bag = $("charmbag");
    bag.replaceChildren();
    if (!c.bag.length) emptyRow(bag, "No spare charms.");
    c.bag.forEach((s) => {
      const key = "charm:" + s.key;
      const buttons = [btn("Equip", key, () => act(key, "/api/loot/equip", { row: s.key }, (r) => { if (r.curse) revealCard("curse", r.curse); }))];
      if (s.can_combine) buttons.push(btn("Combine", key, () => act(key, "/api/loot/combine", { row: s.key })));
      bag.appendChild(stackRow(s, acts(key, ...buttons)));
    });
  }

  function renderTitle(inv) {
    const slot = $("titleslot");
    slot.replaceChildren();
    const worn = inv.titles.find((t) => inv.worn_title !== null && t.rows.includes(inv.worn_title));
    if (worn) {
      const n = inspectable(worn.face, "iname wtitle");
      n.firstChild.lastChild.textContent = "“" + worn.face.name + "”";
      slot.appendChild(n);
    } else slot.appendChild(el("span", "empty", inv.titles.length ? "None worn." : "No titles yet."));
    if (!inv.titles.length) return;
    const opts = inv.titles.map((t) => ({ face: t.face, sub: t === worn ? "worn" : "", target: t.key }));
    opts.push({ label: "None", target: null });
    const pick = (row) => act("title", "/api/loot/title", { row: row });
    slot.appendChild(acts("title", btn("Change", "title", () => picker("Wear which title?", opts, pick))));
  }

  function renderEffects(inv) {
    const list = $("effects");
    list.replaceChildren();
    if (!inv.active.length) emptyRow(list, "Nothing running.");
    inv.active.forEach((e) => {
      const li = el("li", "irow eff" + (e.curse ? " curse" : ""));
      li.appendChild(el("b", null, e.name));
      li.appendChild(el("span", null, e.summary));
      list.appendChild(li);
    });
  }

  function renderInventory(inv) {
    // The 5s refresh rebuilds the buttons; keep keyboard focus on the same one.
    const focused = document.activeElement && document.activeElement.dataset ? document.activeElement.dataset.act : null;
    renderBoxes(inv);
    renderConsumables(inv);
    renderCharms(inv);
    renderTitle(inv);
    renderEffects(inv);
    if (focused) {
      const again = document.querySelector('#invbody [data-act="' + CSS.escape(focused) + '"]');
      if (again) again.focus();
    }
  }

  async function loadInventory() {
    const r = await fetch("/api/inventory");
    let data = null;
    try { data = await r.json(); } catch (e) { data = null; }
    $("invoff").hidden = r.ok;
    $("invbody").hidden = !r.ok;
    if (!r.ok) {
      $("invoff").textContent = data && data.error ? data.error : "The inventory couldn't load.";
      return;
    }
    lastInv = data;
    renderInventory(data);
  }

  $("modal").addEventListener("click", (e) => { if (e.target === $("modal")) closeModal(); });
  document.addEventListener("keydown", (e) => { if (e.key === "Escape" && modalOpen()) closeModal(); });

  // Each tab's own data. The header bar always needs the character, so refresh loads it for every tab.
  const loaders = {
    character: loadEffectLine, achievements: loadAchievements, quests: loadQuests, events: loadEvents, inventory: loadInventory,
  };
  let current = "character";

  function show(tab) {
    current = tab;
    document.querySelectorAll(".tabs button").forEach((b) => b.classList.toggle("active", b.dataset.tab === tab));
    document.querySelectorAll(".panel").forEach((p) => { p.hidden = p.id !== "tab-" + tab; });
    refresh();
  }

  function refresh() {
    const jobs = [loadCharacter()];
    // A picker or the reveal open on the Inventory tab, or a write in flight: leave it be.
    if (!(current === "inventory" && (modalOpen() || busy))) jobs.push(loaders[current]());
    Promise.all(jobs).catch((e) => console.error(e));
  }

  document.querySelectorAll(".tabs button").forEach((b) => b.addEventListener("click", () => show(b.dataset.tab)));
  document.querySelectorAll("#kinds .chip").forEach((c) => c.addEventListener("click", () => {
    currentKind = c.dataset.kind;
    document.querySelectorAll("#kinds .chip").forEach((o) => {
      o.classList.toggle("on", o === c);
      o.setAttribute("aria-pressed", String(o === c));
    });
    loadEvents().catch((e) => console.error(e));
  }));
  loadAchievements().catch(() => {});
  refresh();
  setInterval(refresh, 5000);
})();
