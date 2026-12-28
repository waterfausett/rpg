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
    merge_conflict_resolved: "Resolved a merge conflict", agent_session_start: "Agent session started",
    agent_session_end: "Agent session ended",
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
    ["reviews", "Reviews"], ["sessions", "Agent sessions"],
  ];

  async function loadCharacter() {
    const c = await api("/api/character");
    $("name").textContent = c.name || "you";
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
    merge_conflict_resolved: "resolved merge conflict",
    agent_session_start: "agent session start", agent_session_end: "agent session",
  };

  // A skill limited to one agent names it: "Claude session".
  function eventPhrase(kind, provider) {
    const phrase = EVENT_PHRASES[kind] || kind;
    return provider && kind.startsWith("agent_session") ? phrase.replace("agent", provider) : phrase;
  }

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
    p.appendChild(document.createTextNode(" per " + earned.events.map((k) => eventPhrase(k, earned.provider)).join(" or ")));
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

  // The quest under way, on the Character and Quests tabs. The clock ticks between refreshes.
  let active = null;

  function timeLeft(ms) {
    const s = Math.max(0, Math.ceil(ms / 1000));
    const two = (n) => String(n).padStart(2, "0");
    const h = Math.floor(s / 3600), m = Math.floor(s / 60) % 60;
    return (h ? h + ":" + two(m) : String(m)) + ":" + two(s % 60);
  }

  function tickActive() {
    if (!active) return;
    const end = new Date(active.deadline).getTime();
    const left = end - Date.now();
    const total = Math.max(1, end - new Date(active.accepted_at).getTime());
    const text = left > 0 ? timeLeft(left) + " left" : active.has_github_step ? "checking GitHub…" : "time's up";
    document.querySelectorAll(".activequest").forEach((box) => {
      box.querySelector(".left").textContent = text;
      box.querySelector(".afill").style.width = Math.max(0, Math.min(100, (100 * left) / total)) + "%";
    });
  }

  function activeCard(a) {
    const card = el("div", "ach quest unlocked t-" + (TIERS.includes(a.tier) ? a.tier : "gold"));
    const head = el("div", "ahead");
    head.append(tierLabel(a.tier), el("span", "left"));
    head.querySelector(".tier").append(" quest under way");
    card.append(head, el("div", "name", a.name));
    if (a.hint) card.appendChild(el("div", "desc", a.hint));
    const steps = el("ul", "qsteps");
    let next = true;
    a.steps.forEach((s) => {
      const done = s.have >= s.need;
      const suffix = " ×" + s.need;
      const base = s.need > 1 && s.label.endsWith(suffix) ? s.label.slice(0, -suffix.length) : s.label;
      steps.appendChild(el("li", done ? "done" : next ? "next" : "", s.need > 1 ? base + " " + s.have + "/" + s.need : base));
      if (!done) next = false;
    });
    card.appendChild(steps);
    if (a.target) {
      const aim = el("div", "aim");
      aim.appendChild(el("b", null, a.target.name));
      if (a.target.title) aim.appendChild(el("span", null, a.target.title));
      aim.appendChild(el("small", null, "Only this " + a.target.scope + " counts"));
      card.appendChild(aim);
    }
    const bar = el("div", "abar");
    bar.appendChild(el("div", "afill"));
    card.append(bar, el("div", "meta", "+" + num(a.reward) + " exp · chain ×" + Math.round(a.multiplier * 100) / 100 + " at stake"));
    return card;
  }

  function renderActive(a) {
    active = a || null;
    document.querySelectorAll(".activequest").forEach((box) => {
      box.hidden = !active;
      box.replaceChildren(...(active ? [activeCard(active)] : []));
    });
    tickActive();
  }

  // When quests are switched off, the Quests tab shows only a note saying so.
  async function loadQuests() {
    const q = await api("/api/quests");
    renderActive(q.active);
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
      card.appendChild(el("div", "meta", pct(b.chance) + " chance · " + b.minutes + " min · done " + b.completions + "x"));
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

  const loaders = { character: loadCharacter, achievements: loadAchievements, quests: loadQuests, events: loadEvents };
  let current = "character";

  function show(tab) {
    current = tab;
    document.querySelectorAll(".tabs button").forEach((b) => b.classList.toggle("active", b.dataset.tab === tab));
    document.querySelectorAll(".panel").forEach((p) => { p.hidden = p.id !== "tab-" + tab; });
    refresh();
  }

  function refresh() {
    // The header bar always needs the character; other tabs load their own data.
    const jobs = [loadCharacter()];
    // The Character tab shows the quest under way too.
    jobs.push(current === "character" ? loadQuests() : loaders[current]());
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
  setInterval(tickActive, 1000);
})();
