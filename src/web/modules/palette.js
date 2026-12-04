import { prefChoices, prefs, shared, state, views } from "./state.js";
import { $, closeMenu, copy, el, glyph, icon, openMenu, phone, root } from "./dom.js";
import { isPool, leaseInfo, workerGlyph } from "./format.js";
import { jobHash, render, select, workerFor, workerSub } from "./views.js";
import { applySplit, detailPanel, editTopic, renderTabs, updateDetail, workerMenu } from "./detail.js";
import { logRoot, setFollow, setLogFullscreen } from "./logs.js";
import { form, runAction } from "./forms.js";
import { openTerminal } from "./term.js";
import { refresh } from "./net.js";
import { lock } from "../app.js";

export function applyPrefs() {
  root.dataset.theme = prefs.theme;
  root.dataset.layout = prefs.layout;
  root.dataset.density = prefs.density;
  root.dataset.rail = prefs.rail;
  const toggle = document.getElementById("rail-toggle");
  if (toggle) {
    const collapsed = prefs.rail === "collapsed";
    toggle.title = (collapsed ? "Expand" : "Collapse") + " the sidebar ([)";
    toggle.setAttribute("aria-expanded", String(!collapsed));
    toggle.querySelector(".lbl").textContent = collapsed ? "Expand" : "Collapse";
  }
}

export function toggleRail() {
  setPref("rail", prefs.rail === "collapsed" ? "expanded" : "collapsed");
  applySplit();
}

function setPref(key, value) {
  if (!prefChoices[key]?.includes(value)) return;
  prefs[key] = value;
  try { localStorage.setItem("rworker.prefs", JSON.stringify(prefs)); } catch { /* Storage disabled. */ }
  applyPrefs();
  for (const input of document.querySelectorAll(`#settings input[name="${key}"]`)) input.checked = input.value === value;
  $("splitter").setAttribute("aria-orientation", prefs.layout === "console" ? "horizontal" : "vertical");
  shared.lastRenderKey = "";
  detailPanel();
  render();
}

applyPrefs();

// Command palette
const palette = { items: [], active: 0 };

function paletteEntries(ttl) {
  const entries = [];
  const add = (section, ic, label, keywords, run, hint = "") => {
    const entry = { section, ic, label, keywords: keywords.toLowerCase(), run, hint };
    entries.push(entry);
    return entry;
  };
  const selected = state.selected;
  if (selected && !selected.retired) {
    const name = selected.name;
    const tag = (text) => el("span", null, text + " ", el("span", "mono", name));
    add("This worker", "terminal", tag("Open SSH on"), "ssh terminal shell " + name, () => openTerminal(selected), "S");
    if (!isPool(selected)) add("This worker", "clock", ttl ? el("span", null, "Extend ", el("span", "mono", name), " to " + ttl + " from now") : tag("Extend"), "extend lease ttl " + name, () => ttl ? runAction({ action: "extend", worker: name, ttl }, `${name} now expires in ${ttl}.`) : form("extend", selected), "E");
    add("This worker", "play", tag("Start a job on"), "start job run command " + name, () => form("start", selected));
    add("This worker", "pencil", tag("Edit topic of"), "topic rename edit " + name, () => editTopic(), "T");
    add("This worker", "copy", tag("Copy SSH command for"), "copy ssh command " + name, () => copy("rworker ssh " + name));
    add("This worker", "trash", tag("Delete"), "delete down remove destroy " + name, () => form("delete", selected), "D");
  }
  add("Actions", "plus", el("span", null, "New worker"), "new create worker up", () => form("create", null, ttl ? { ttl } : {}), "N");
  for (const profile of state.rows.profiles || []) {
    add("Actions", "plus", el("span", null, "New worker from ", el("span", "mono", profile.name)), "new create worker profile " + profile.name + " " + (profile.arch || ""), () => form("create", null, { profile: profile.name, ...(ttl ? { ttl } : {}) }));
  }
  for (const row of (state.rows.workers || []).filter((item) => !item.retired)) {
    const now = Date.now() / 1000;
    const label = el("span", null, el("span", "mono", row.name), el("small", null, " · " + [workerSub(row), leaseInfo(row, now).text].filter(Boolean).join(" · ")));
    add("Workers", null, label, ["open", row.name, row.topic, row.agent, row.owner, row.profile].filter(Boolean).join(" "), () => select(row), "open").glyphRow = row;
    if (!isPool(row) && row.name !== selected?.name) {
      add("Workers", "clock", ttl ? el("span", null, "Extend ", el("span", "mono", row.name), " to " + ttl + " from now") : el("span", null, "Extend ", el("span", "mono", row.name)),
        "extend lease ttl " + row.name + " " + (row.topic || ""), () => ttl ? runAction({ action: "extend", worker: row.name, ttl }, `${row.name} now expires in ${ttl}.`) : form("extend", row));
      add("Workers", "terminal", el("span", null, "SSH into ", el("span", "mono", row.name)), "ssh terminal " + row.name + " " + (row.topic || ""), () => openTerminal(row));
    }
  }
  for (const [view, label] of Object.entries(views)) add("Go to", { workers: "server", jobs: "jobs", logs: "terminal", events: "activity", profiles: "layers" }[view], el("span", null, label), "go view " + view, () => { location.hash = view; });
  for (const [layout, label, ic] of [["split", "split view", "columns"], ["cards", "cards", "grid"], ["console", "console", "terminal"]]) {
    if (layout !== prefs.layout) add("Settings", ic, el("span", null, "Switch to the " + label + " layout"), "layout switch view design " + layout + " " + label, () => setPref("layout", layout));
  }
  add("Settings", "sun", el("span", null, "Theme: system, dark or light"), "theme dark light mode appearance", () => openSettings());
  add("Settings", "keyboard", el("span", null, "Keyboard shortcuts"), "keyboard shortcuts help keys", () => showKeys(), "?");
  if (state.token) add("Settings", "lock", el("span", null, "Lock console"), "lock sign out logout", () => lock());
  return entries;
}

function itemNode(item, index) {
  const node = el("button", "palette-item");
  node.type = "button";
  node.id = "palette-item-" + index;
  node.setAttribute("role", "option");
  node.setAttribute("aria-selected", String(index === palette.active));
  if (item.glyphRow) node.append(glyph(workerGlyph(item.glyphRow)));
  else node.append(icon(item.ic || "info"));
  node.append(el("span", "text", item.label), item.hint ? el("span", "hint", item.hint.length === 1 ? el("kbd", null, item.hint) : item.hint) : el("span"));
  node.addEventListener("click", () => runPalette(index));
  node.addEventListener("mousemove", () => { if (palette.active !== index) { palette.active = index; highlightPalette(); } });
  return node;
}

function renderPalette() {
  const query = $("palette-input").value.trim().toLowerCase();
  const words = query.split(/\s+/).filter(Boolean);
  const ttl = words.find((word) => /^\d+[hm](\d+m)?$/.test(word));
  const terms = words.filter((word) => word !== ttl);
  let items = paletteEntries(ttl).filter((item) => terms.every((term) => item.keywords.includes(term)));
  if (!terms.length && !ttl) items = items.filter((item) => item.section !== "Workers" || item.glyphRow);
  palette.items = items.slice(0, 60);
  palette.active = Math.min(palette.active, Math.max(0, palette.items.length - 1));
  const list = $("palette-list");
  list.replaceChildren();
  $("palette-input").setAttribute("aria-expanded", String(palette.items.length > 0));
  if (!palette.items.length) {
    list.append(el("div", "palette-empty", "Nothing matches. Try a worker name, “ssh”, “extend 1h” or “new”."));
    holdPaletteHeight();
    return;
  }
  let section = "";
  palette.items.forEach((item, index) => {
    if (item.section !== section) {
      section = item.section;
      list.append(el("div", "palette-section", section));
    }
    list.append(itemNode(item, index));
  });
  highlightPalette();
  holdPaletteHeight();
}

function holdPaletteHeight() {
  const sheet = $("palette");
  if (!sheet.open || !phone.matches) return;
  sheet.style.minHeight = `min(${sheet.offsetHeight}px, 92dvh)`;
}

function highlightPalette() {
  $("palette-list").querySelectorAll(".palette-item").forEach((node, index) => node.setAttribute("aria-selected", String(index === palette.active)));
  const active = $("palette-item-" + palette.active);
  active?.scrollIntoView({ block: "nearest" });
  $("palette-input").setAttribute("aria-activedescendant", active ? active.id : "");
}

function runPalette(index) {
  const item = palette.items[index];
  if (!item) return;
  $("palette").close();
  item.run();
}

export function openPalette() {
  if (!state.authenticated) return;
  closeMenu();
  for (const dialog of document.querySelectorAll("dialog[open]")) if (dialog.id !== "terminal-dialog") dialog.close();
  palette.active = 0;
  $("palette-input").value = "";
  renderPalette();
  $("palette").showModal();
  holdPaletteHeight();
  $("palette-input").focus();
}

// Phones: pull the palette down to close it (from the list only when it
// is scrolled to the top).
{
  const sheet = $("palette");
  let start = null;
  let dy = 0;
  sheet.addEventListener("touchstart", (event) => {
    const list = $("palette-list");
    start = event.touches.length === 1 && (!list.contains(event.target) || list.scrollTop <= 0) ? event.touches[0].clientY : null;
    dy = 0;
  }, { passive: true });
  sheet.addEventListener("touchmove", (event) => {
    if (start === null) return;
    dy = event.touches[0].clientY - start;
    if (dy <= 0) { sheet.style.transform = ""; return; }
    sheet.style.transform = `translateY(${dy}px)`;
  }, { passive: true });
  const finish = () => {
    if (start === null) return;
    start = null;
    sheet.style.transform = "";
    if (dy > 80) sheet.close();
  };
  sheet.addEventListener("touchend", finish, { passive: true });
  sheet.addEventListener("touchcancel", () => { dy = 0; finish(); }, { passive: true });
}

// Phones: swipe up on the tab bar opens the palette.
{
  let start = null;
  $("tabbar").addEventListener("touchstart", (event) => {
    const touch = event.touches[0];
    start = event.touches.length === 1 ? { x: touch.clientX, y: touch.clientY } : null;
  }, { passive: true });
  $("tabbar").addEventListener("touchend", (event) => {
    const touch = event.changedTouches[0];
    if (!start || !touch) return;
    const dx = touch.clientX - start.x;
    const dy = touch.clientY - start.y;
    start = null;
    if (dy < -40 && Math.abs(dy) > 2 * Math.abs(dx)) openPalette();
  }, { passive: true });
  $("tabbar").addEventListener("touchcancel", () => { start = null; }, { passive: true });
}

$("palette-input").addEventListener("input", () => { palette.active = 0; renderPalette(); });

$("palette-input").addEventListener("keydown", (event) => {
  if (event.key === "ArrowDown") { event.preventDefault(); palette.active = Math.min(palette.items.length - 1, palette.active + 1); highlightPalette(); }
  if (event.key === "ArrowUp") { event.preventDefault(); palette.active = Math.max(0, palette.active - 1); highlightPalette(); }
  if (event.key === "Enter") { event.preventDefault(); runPalette(palette.active); }
});

$("palette").addEventListener("close", () => { $("palette").style.minHeight = ""; });

$("palette").addEventListener("click", (event) => { if (event.target === $("palette")) $("palette").close(); });

// Settings and shortcut help
export function openSettings() {
  for (const [key, value] of Object.entries(prefs)) {
    for (const input of document.querySelectorAll(`#settings input[name="${key}"]`)) input.checked = input.value === value;
  }
  $("settings").showModal();
}

document.querySelectorAll("#settings input[type=radio]").forEach((input) => input.addEventListener("change", () => setPref(input.name, input.value)));

const shortcuts = [
  [["Ctrl", "K"], "Jump to a worker or run an action"], [["/"], "Filter the current view"],
  [["1"], "Workers"], [["2"], "Jobs"], [["3"], "Logs"], [["4"], "Profiles"], [["5"], "Events"],
  [["N"], "New worker"], [["J"], "Next worker"], [["K"], "Previous worker"], [["Enter"], "Open the focused worker"],
  [["Esc"], "Close the worker or dialog"], [["S"], "SSH into the open worker"], [["E"], "Extend its lease"],
  [["T"], "Edit its topic"], [["D"], "Delete it"], [["L"], "Show its logs"], [["F"], "Follow or pause the log"],
  [["W"], "Wrap long log lines"], [["R"], "Refresh"], [["["], "Collapse or expand the sidebar"], [["?"], "This list"],
];

function showKeys() {
  $("keys-list").replaceChildren(...shortcuts.flatMap(([keys, text]) => [el("dt", null, ...keys.map((key) => el("kbd", null, key))), el("dd", null, text)]));
  $("keys").showModal();
}

function moveSelection(delta) {
  if (state.view === "jobs") {
    if (state.selected && state.job) {
      const index = state.order.indexOf(state.selected.name + "/" + state.job);
      const next = state.order[index < 0 ? 0 : index + delta];
      if (next) {
        const [worker, ...job] = next.split("/");
        location.hash = jobHash({ worker, job: job.join("/") });
      }
      return;
    }
  } else if (state.view !== "workers") return;
  if (state.view === "workers" && state.selected) {
    const index = state.order.indexOf(state.selected.name);
    const next = state.order[index < 0 ? 0 : index + delta];
    if (next) select(workerFor(next));
    return;
  }
  const items = [...document.querySelectorAll("#results .worker-item, #results .job-item, #results .card .name, #results .pool-member")];
  if (!items.length) return;
  const index = items.indexOf(document.activeElement);
  (items[index < 0 ? (delta > 0 ? 0 : items.length - 1) : Math.min(items.length - 1, Math.max(0, index + delta))]).focus();
}

document.addEventListener("keydown", (event) => {
  if (!state.authenticated) return;
  if ((event.ctrlKey || event.metaKey) && event.key.toLowerCase() === "k") {
    // Ctrl+K belongs to the shell while the SSH terminal has focus.
    if (event.target.closest?.(".xterm") || $("terminal-dialog").open) return;
    event.preventDefault();
    if ($("palette").open) $("palette").close();
    else openPalette();
    return;
  }
  if (event.defaultPrevented || event.altKey || event.ctrlKey || event.metaKey) return;
  if (document.querySelector("dialog[open]") || shared.menuState) return;
  if (event.key === "Escape" && state.logFullscreen) {
    event.preventDefault();
    setLogFullscreen(false);
    return;
  }
  const target = event.target;
  if (target.closest?.("input, textarea, select, [contenteditable=true], .xterm")) {
    if (event.key === "Escape" && target.id === "search") {
      target.value = "";
      target.blur();
      render();
    }
    return;
  }
  // Single-key shortcuts can be switched off in Settings (WCAG 2.1.4);
  // Escape and the Ctrl+K palette stay.
  if (prefs.shortcuts === "off" && event.key !== "Escape") return;
  const row = state.selected;
  const live = row && !row.retired;
  const keys = {
    "/": () => $("search-box").hidden || $("search").focus(),
    "?": showKeys,
    "[": toggleRail,
    "1": () => { location.hash = "workers"; }, "2": () => { location.hash = "jobs"; },
    "3": () => { location.hash = "logs"; }, "4": () => { location.hash = "profiles"; }, "5": () => { location.hash = "events"; },
    n: () => form("create"), j: () => moveSelection(1), k: () => moveSelection(-1),
    r: () => refresh(true),
    Escape: () => { if (row) location.hash = state.view; },
    s: () => live && openTerminal(row),
    e: () => live && !isPool(row) && form("extend", row),
    t: () => live && editTopic(),
    d: () => live && form("delete", row),
    l: () => { if (row) { state.tab = "logs"; renderTabs(); updateDetail(true); } },
    f: () => ((live && state.tab === "logs") || (state.view === "logs" && !row)) && setFollow(!state.follow),
    w: () => ((row && state.tab === "logs") || state.view === "logs") && logRoot().querySelector('[aria-label^="Wrap"]')?.click(),
  };
  const handler = keys[event.key];
  if (!handler) return;
  event.preventDefault();
  handler();
});

// Right-click (or long-press) on a worker or job opens its actions.
function contextItems(target) {
  const row = workerFor(target.dataset.worker);
  const job = target.dataset.job;
  const items = [];
  if (job) {
    items.push({ label: "Open job log", icon: "terminal", run: () => { state.tab = "logs"; select(row, job); } },
      { label: "Copy job name", icon: "copy", run: () => copy(job) }, "-");
  }
  items.push({ label: "Open worker", icon: "server", hint: "Enter", run: () => select(row) });
  if (row.retired) {
    items.push({ label: "Copy worker name", icon: "copy", run: () => copy(row.name) });
    return items;
  }
  items.push({ label: "Open SSH", icon: "terminal", hint: "S", run: () => openTerminal(row) },
    { label: "Start job", icon: "play", run: () => form("start", row) },
    { label: "Copy worker name", icon: "copy", run: () => copy(row.name) }, "-");
  return items.concat(workerMenu(row).map((item) => item !== "-" && item.label === "Edit topic" ? { ...item, run: () => form("topic", row) } : item));
}

document.addEventListener("contextmenu", (event) => {
  if (!state.authenticated || event.shiftKey) return;
  const target = event.target.closest?.("#results [data-worker]");
  if (!target || !target.dataset.worker) return;
  event.preventDefault();
  openMenu(target, contextItems(target), { x: event.clientX, y: event.clientY });
});
