import { prefs, rowCache, shared, state, tableCache } from "./state.js";
import { $, button, dropdown, el, emptyState, glyph, icon, iconButton, narrow, openMenu } from "./dom.js";
import { agentIcons, ciProviders, dayLabel, diskLabel, eventKind, filterTests, githubGlyph, gitlabGlyph, isPool, jobTone, leaseInfo, profileGlyph, profileProvider, profileSpecs, providerKey, ramLabel, relative, searchMatch, timeOfDay, timestamp, viewFilters, workerGlyph, workerKind } from "./format.js";
import { workerMenu } from "./detail.js";
import { renderLogsView } from "./logs.js";
import { form, runAction } from "./forms.js";
import { openTerminal } from "./term.js";
import { request } from "./net.js";

export function workerTile(row) {
  const glyph = workerGlyph(row);
  const kind = glyph === githubGlyph ? " github" : glyph === gitlabGlyph ? " gitlab" : isPool(row) ? " pool" : "";
  const tile = el("span", "tile" + kind + (row.retired ? " retired" : ""), glyph);
  tile.setAttribute("aria-hidden", "true");
  return tile;
}

export function profileTile(row) {
  const tile = el("span", "tile " + providerKey(row), profileGlyph(row));
  tile.setAttribute("aria-hidden", "true");
  return tile;
}

export function agentLabel(agent, agentId) {
  if (!agent) return el("span", "muted", "—");
  const label = el("span");
  const known = agentIcons.get(agent);
  const wrap = el("span", null);
  wrap.append(...(known ? [glyph(known[0], known[1]), " "] : []), agent);
  if (agentId) wrap.append(el("span", "muted", " · " + agentId));
  label.append(wrap);
  return label;
}

export function leaseBar(lease, wide = false) {
  const bar = el("span", "bar" + (lease.kind === "pool" ? " pool-" + lease.tone : lease.tone ? " " + lease.tone : ""));
  const fill = el("i");
  fill.style.setProperty("--pct", Math.round(lease.pct) + "%");
  bar.append(fill);
  if (wide) bar.style.width = "100%";
  return bar;
}

export function statusPill(row) {
  if (row.retired) return el("span", "pill", "Retired");
  const text = String(row.status || "Unknown");
  const key = text.toLowerCase();
  if (isPool(row) && row.pool_state && key === "active") {
    return el("span", "pill " + (row.pool_state === "busy" ? "busy" : ""), row.pool_state === "busy" ? "Busy" : "Idle");
  }
  const tone = /^(active|ready|running)$/.test(key) ? "good" : /^(build|boot|reboot|deleting|pending)/.test(key) ? "busy" : /^(error|failed)/.test(key) ? "bad" : "";
  return el("span", "pill" + (tone ? " " + tone : ""), text.charAt(0) + text.slice(1).toLowerCase());
}

// A job state pill: running and registered keep the live dot, finished and
// archived jobs show what happened instead.
export function jobPill(value) {
  const [tone, ic] = jobTone(value);
  const live = ["running", "registered"].includes(String(value).toLowerCase());
  const pill = el("span", "pill" + (tone ? " " + tone : "") + (live ? "" : " plain"));
  if (!live) pill.append(icon(ic));
  pill.append(String(value));
  return pill;
}

function renderFilters(now) {
  const host = $("filters");
  const defs = viewFilters[state.view];
  const source = state.rows[state.view];
  const key = JSON.stringify([state.view, state.filters[state.view], state.sort, source?.length, source && defs.map(([id]) => source.filter((row) => filterTests[state.view][id](row, now)).length)]);
  if (host.dataset.key === key) return;
  host.dataset.key = key;
  host.replaceChildren();
  for (const [id, label, ic] of defs) {
    const chip = el("button", "chip");
    chip.type = "button";
    if (ic && state.view === "events") chip.append(icon(ic));
    chip.append(label);
    if (source && state.view !== "events") chip.append(" ", el("b", null, source.filter((row) => filterTests[state.view][id](row, now)).length));
    chip.setAttribute("aria-pressed", String(state.filters[state.view] === id));
    chip.addEventListener("click", () => {
      state.filters[state.view] = id;
      state.limit = 200;
      render();
    });
    host.append(chip);
  }
  if (state.view === "workers") {
    const sort = dropdown({ label: "Sort workers", onChange: (value) => { state.sort = value; state.tableSort = null; render(); } });
    sort.setOptions([
      { value: "newest", label: "Newest first", sub: "Most recently created on top", icon: "sort" },
      { value: "lease", label: "Expiring first", sub: "Shortest lease on top", icon: "clock" },
      { value: "name", label: "Name", sub: "Alphabetical", icon: "sort" },
    ]);
    sort.setValue(state.sort);
    host.append(sort);
  }
}

export function renderNav(now) {
  const workers = state.rows.workers;
  const jobs = state.rows.jobs;
  const set = (key, text, cls = "") => {
    for (const node of document.querySelectorAll(`[data-count="${key}"]`)) {
      node.textContent = text;
      node.className = "count lbl" + (cls ? " " + cls : "");
    }
  };
  set("workers", workers ? String(workers.filter((row) => !row.retired).length) : "");
  const running = jobs ? jobs.filter((row) => filterTests.jobs.active(row, now)).length : 0;
  set("jobs", running ? running + " running" : "", "busy");
  set("profiles", state.rows.profiles ? String(state.rows.profiles.length) : "");
}

// Expiry banner: a lease about to run out, with a one-click extension.
function renderBanner(now) {
  const banner = $("banner");
  const fullPage = state.selected && !$("workspace").classList.contains("split");
  const expiring = state.view !== "workers" || fullPage ? [] : (state.rows.workers || []).filter((row) =>
    filterTests.workers.expiring(row, now) && !state.dismissed.has(row.name));
  const key = "k:" + expiring.map((row) => row.name + leaseInfo(row, now).text).join("|");
  if (banner.dataset.key === key) return;
  banner.dataset.key = key;
  banner.hidden = !expiring.length;
  if (!expiring.length) return;
  const [row] = expiring;
  const lease = leaseInfo(row, now);
  const link = el("a", "mono", row.name);
  link.href = workerHash(row);
  const text = el("span", null, link, " ", row.grace_until > now ? "is in its grace period" : lease.text.startsWith("overdue") ? "is overdue" : "expires in " + lease.text.replace(" left", ""),
    row.topic ? el("span", "muted", " · " + row.topic) : null,
    expiring.length > 1 ? el("span", "muted", ` · and ${expiring.length - 1} more`) : null);
  const actions = el("span", "actions",
    button("1h from now", () => runAction({ action: "extend", worker: row.name, ttl: "1h" }, `${row.name} now expires in 1 hour.`), { cls: "btn sm primary", ic: "clock" }),
    button("Extend…", () => form("extend", row), { cls: "btn sm" }),
    iconButton("x", "Dismiss", () => { state.dismissed.add(row.name); banner.dataset.key = ""; renderBanner(Date.now() / 1000); }));
  banner.replaceChildren(icon("alert"), text, actions);
}

export function render() {
  const now = Date.now() / 1000;
  if (!state.authenticated) return;
  renderNav(now);
  renderFilters(now);
  renderBanner(now);
  const view = state.view;
  $("inventory").classList.toggle("fill", view === "logs");
  if (view === "logs") {
    renderLogsView();
    return;
  }
  const source = state.rows[view];
  const results = $("results");
  const search = $("search").value.trim().toLowerCase();
  if (!source) {
    if (shared.lastRenderKey !== "loading:" + view) results.replaceChildren(emptyState("loader", "Loading " + view + "…"));
    shared.lastRenderKey = "loading:" + view;
    return;
  }
  const test = filterTests[view]?.[state.filters[view]] || (() => true);
  // Jobs also match the topic and agent shown in the list.
  const workerOf = view === "jobs" && search ? new Map((state.rows.workers || []).map((worker) => [worker.name, worker])) : null;
  const searchable = (row) => workerOf ? { ...row, topic: row.topic || workerOf.get(row.worker)?.topic, agent: workerOf.get(row.worker)?.agent } : row;
  let visible = source.filter((row) => searchMatch(searchable(row), search, !workerOf) && test(row, now));
  if (view === "events") visible = visible.slice().reverse();
  const key = JSON.stringify([view, prefs.layout, state.filters[view], state.sort, state.tableSort, state.jobSort, state.profileSort, search, state.limit,
    state.selected?.name, state.job, view === "jobs" ? (state.rows.workers || []).length : 0, Math.floor(now / 20), visible]);
  if (key === shared.lastRenderKey) return;
  shared.lastRenderKey = key;
  if (!visible.length) {
    const messages = {
      workers: { live: "No live workers.", pool: "No live pool workers.", expiring: "No leases expire in the next 15 minutes.", retired: "No retired workers." }[state.filters.workers],
      jobs: state.filters.jobs === "active" && source.length ? "No active jobs. Choose All to see earlier runs." : "No jobs yet.",
      events: "No events match.",
      profiles: "No profiles configured.",
    };
    const extra = view === "workers" && state.filters.workers === "live" && !search ? button("New worker", () => form("create"), { cls: "btn primary", ic: "plus" }) : null;
    results.replaceChildren(emptyState(search ? "search" : view === "workers" ? "server" : "info", search ? "Nothing matches your filter." : messages[view], extra));
    state.order = [];
    return;
  }
  const scroll = $("inventory").scrollTop;
  switch (view) {
    case "workers":
      if (prefs.layout === "cards") renderWorkerCards(visible, now);
      else if (prefs.layout === "console" && !narrow.matches) renderWorkerTable(visible, now);
      else renderWorkerList(visible, now);
      break;
    case "jobs":
      if (prefs.layout === "cards") renderJobCards(visible);
      else if (prefs.layout === "console" && !narrow.matches) renderJobTable(visible);
      else renderJobs(visible);
      break;
    case "events": renderEvents(visible, now); break;
    default:
      if (prefs.layout === "console" && !narrow.matches) renderProfileTable(visible);
      else if (prefs.layout === "split") renderProfileList(visible);
      else renderProfiles(visible);
  }
  $("inventory").scrollTop = scroll;
}

function showMore(container, total) {
  if (total <= state.limit) return;
  const more = el("div", "more-row", `Showing ${state.limit} of ${total} · `,
    button("Show more", () => { state.limit += 200; render(); }, { cls: "" }));
  container.append(more);
}

function sortWorkers(rows, now) {
  const sorted = rows.slice();
  if (state.sort === "name") sorted.sort((a, b) => a.name.localeCompare(b.name, undefined, { numeric: true }));
  else if (state.sort === "lease") {
    const left = (row) => isPool(row) ? Infinity : row.grace_until > now ? row.grace_until - now : row.expires_at > 0 ? row.expires_at - now : Infinity;
    sorted.sort((a, b) => left(a) - left(b));
  } else sorted.sort((a, b) => (timestamp(b.created_at) || 0) - (timestamp(a.created_at) || 0));
  return sorted;
}

function groupWorkers(rows, now) {
  rows = sortWorkers(rows, now);
  if (state.filters.workers === "retired" || state.filters.workers === "expiring") return [[null, null, rows]];
  const adhoc = rows.filter((row) => !isPool(row));
  const pools = new Map();
  for (const row of rows.filter(isPool)) {
    const key = row.pool || row.kind;
    if (!pools.has(key)) pools.set(key, []);
    pools.get(key).push(row);
  }
  const groups = [];
  if (adhoc.length) groups.push(["Ad-hoc", "cloud", adhoc]);
  for (const [name, members] of pools) groups.push([name + " pool", "tent", members]);
  return groups;
}

// Workers created in the last five minutes get a "new" badge.
function isNew(row, now) {
  const created = timestamp(row.created_at);
  return !row.retired && Number.isFinite(created) && now - created < 300;
}

function newBadge(row, now) {
  return isNew(row, now) ? el("span", "tag new", "new") : null;
}

export function workerSub(row) {
  return row.topic || row.label || (isPool(row) ? row.kind + " pool" : row.owner) || "";
}

function workerRow(row, now) {
  const lease = leaseInfo(row, now);
  const data = JSON.stringify([row.topic, row.label, row.status, row.retired, lease.text, lease.tone, Math.round(lease.pct / 5), row.icon, isNew(row, now)]);
  const current = state.selected?.name === row.name;
  const cached = rowCache.get(row.name);
  if (cached && cached.data === data) {
    if (current) cached.node.setAttribute("aria-current", "true");
    else cached.node.removeAttribute("aria-current");
    return cached.node;
  }
  const node = el("a", "row worker-item");
  node.href = workerHash(row);
  node.dataset.worker = row.name;
  if (current) node.setAttribute("aria-current", "true");
  const right = lease.kind === "pool" ? el("span", "pill" + (lease.tone === "busy" ? " busy" : ""), lease.text) :
    lease.kind === "retired" ? el("span", "lease-text", relative(row.created_at, now)) :
      el("span", "lease", el("span", "lease-text" + (lease.tone ? " " + lease.tone : ""), lease.text), leaseBar(lease));
  node.append(workerTile(row), el("span", "ident", el("span", "name-line", el("span", "name", row.name), newBadge(row, now)), el("span", "sub", workerSub(row))), right);
  // Flash only on changes worth noticing, not on the lease countdown.
  const notable = JSON.stringify([row.topic, row.label, row.status, row.retired, row.pool_state, row.agent, lease.tone]);
  if (cached && cached.notable !== notable) node.classList.add("flash");
  rowCache.set(row.name, { node, data, notable });
  return node;
}

function renderWorkerList(visible, now) {
  const container = el("div", "worker-list");
  const order = [];
  let shown = 0;
  for (const [title, ic, rows] of groupWorkers(visible, now)) {
    if (title) container.append(el("div", "group", icon(ic), title, " ", el("span", null, rows.length)));
    for (const row of rows) {
      if (shown++ >= state.limit) break;
      container.append(workerRow(row, now));
      order.push(row.name);
    }
  }
  showMore(container, visible.length);
  state.order = order;
  $("results").replaceChildren(container);
}

// Drop cached nodes of workers that are gone, so the caches stay as small
// as the inventory.
export function pruneRowCaches() {
  const names = new Set((state.rows.workers || []).map((row) => row.name));
  for (const cache of [rowCache, tableCache]) for (const name of cache.keys()) if (!names.has(name)) cache.delete(name);
}

function tableRow(row, now) {
  const lease = leaseInfo(row, now);
  const data = JSON.stringify([row.topic, row.agent, row.status, row.retired, lease.text, lease.tone, Math.round(lease.pct / 5), isNew(row, now)]);
  const current = state.selected?.name === row.name;
  const cached = tableCache.get(row.name);
  if (cached && cached.data === data) {
    if (current) cached.node.setAttribute("aria-current", "true");
    else cached.node.removeAttribute("aria-current");
    return cached.node;
  }
  const status = row.retired ? ["retired", "idle"] : lease.kind === "pool" ? [row.pool_state, lease.tone === "busy" ? "busy" : "idle"] :
    [String(row.status || "?").toLowerCase(), /^(active|ready)$/i.test(row.status) ? "good" : /^(build|boot|deleting|pending)/i.test(row.status) ? "busy" : "bad"];
  const kind = workerKind(row);
  const glyphChar = workerGlyph(row);
  const glyphClass = glyphChar === githubGlyph ? "github" : glyphChar === gitlabGlyph ? "gitlab" : isPool(row) ? "pool" : "adhoc";
  const node = el("a", "ctr worker-item", el("span", "mark"), el("span", "nm", row.name, newBadge(row, now) ? " " : null, newBadge(row, now)), el("span", "kd", glyph(glyphChar, glyphClass), el("span", "muted", kind)), el("span", "st-" + status[1], status[0]),
    agentLabel(row.agent), el("span", "tp", row.topic || ""),
    el("span", "ls", leaseBar(lease), el("span", "lease-text" + (lease.tone && lease.kind !== "pool" ? " " + lease.tone : ""), lease.kind === "pool" ? lease.text : lease.text.replace(" left", ""))),
    el("span", "muted", relative(row.created_at, now).replace(" ago", "")));
  node.href = workerHash(row);
  node.dataset.worker = row.name;
  if (current) node.setAttribute("aria-current", "true");
  const notable = JSON.stringify([row.topic, row.status, row.retired, row.pool_state, row.agent, lease.tone]);
  if (cached && cached.notable !== notable) node.classList.add("flash");
  tableCache.set(row.name, { node, data, notable });
  return node;
}

// Column widths of the console table, dragged in the header and kept in
// this browser. Columns without one keep their default track.
const tableTracks = ["minmax(150px, 1.3fr)", "110px", "84px", "minmax(90px, .8fr)", "minmax(0, 2fr)", "130px", "64px"];

const columnWidths = {};

try { Object.assign(columnWidths, JSON.parse(localStorage.getItem("rworker.columns") || "{}")); } catch { /* Storage disabled. */ }

function applyColumnWidths(table) {
  const tracks = tableColumns.map(([, key], index) => columnWidths[key] ? columnWidths[key] + "px" : tableTracks[index]);
  table.style.setProperty("--ctr-cols", "14px " + tracks.join(" "));
}

function saveColumnWidths() {
  try { localStorage.setItem("rworker.columns", JSON.stringify(columnWidths)); } catch { /* Storage disabled. */ }
}

function columnResizer(table, cell, key, label) {
  const handle = el("span", "col-resize");
  handle.setAttribute("role", "separator");
  handle.setAttribute("aria-orientation", "vertical");
  handle.setAttribute("aria-label", "Resize the " + label.toLowerCase() + " column");
  handle.tabIndex = 0;
  const set = (width) => {
    columnWidths[key] = Math.max(40, Math.min(900, Math.round(width)));
    applyColumnWidths(table);
  };
  handle.addEventListener("pointerdown", (event) => {
    if (event.button !== 0) return;
    event.preventDefault();
    event.stopPropagation();
    handle.setPointerCapture(event.pointerId);
    handle.classList.add("dragging");
    document.body.classList.add("resizing", "col");
    const left = cell.getBoundingClientRect().left;
    const move = (moved) => set(moved.clientX - left);
    const done = () => {
      handle.removeEventListener("pointermove", move);
      handle.classList.remove("dragging");
      document.body.classList.remove("resizing", "col");
      saveColumnWidths();
    };
    handle.addEventListener("pointermove", move);
    handle.addEventListener("pointerup", done, { once: true });
    handle.addEventListener("pointercancel", done, { once: true });
  });
  handle.addEventListener("click", (event) => event.stopPropagation());
  handle.addEventListener("dblclick", (event) => {
    event.stopPropagation();
    delete columnWidths[key];
    saveColumnWidths();
    applyColumnWidths(table);
  });
  handle.addEventListener("keydown", (event) => {
    const step = event.shiftKey ? 40 : 10;
    const delta = { ArrowLeft: -step, ArrowRight: step }[event.key];
    if (!delta) return;
    event.preventDefault();
    set(cell.getBoundingClientRect().width + delta);
    saveColumnWidths();
  });
  return handle;
}

// Column sort for the console table: [label, key, value].
const tableColumns = [
  ["NAME", "name", (row) => row.name],
  ["KIND", "kind", (row) => workerKind(row)],
  ["STATUS", "status", (row) => row.retired ? "retired" : isPool(row) && row.pool_state ? row.pool_state : String(row.status || "").toLowerCase()],
  ["AGENT", "agent", (row) => row.agent || ""],
  ["TOPIC", "topic", (row) => row.topic || ""],
  ["LEASE", "lease", (row, now) => isPool(row) || row.retired ? Infinity : row.grace_until > now ? row.grace_until - now : row.expires_at > 0 ? row.expires_at - now : Infinity],
  ["AGE", "age", (row, now) => now - (timestamp(row.created_at) || now)],
];

function tableSorted(rows, now) {
  const sort = state.tableSort;
  const column = sort && tableColumns.find(([, key]) => key === sort.key);
  if (!column) return sortWorkers(rows, now);
  const value = column[2];
  const empty = (v) => v === "" || v == null || v === Infinity;
  return rows.slice().sort((a, b) => {
    const left = value(a, now);
    const right = value(b, now);
    if (empty(left) || empty(right)) return empty(left) - empty(right);
    const order = typeof left === "number" ? left - right : String(left).localeCompare(String(right), undefined, { numeric: true, sensitivity: "base" });
    return sort.desc ? -order : order;
  });
}

function renderWorkerTable(visible, now) {
  const table = el("div", "ctable");
  table.setAttribute("role", "list");
  applyColumnWidths(table);
  const head = el("div", "ctr head", el("span"));
  for (const [label, key] of tableColumns) {
    const active = state.tableSort?.key === key;
    const heading = button(null, () => {
      state.tableSort = active && !state.tableSort.desc ? { key, desc: true } : { key, desc: false };
      render();
    }, { cls: "sort", title: "Sort by " + label.toLowerCase() });
    heading.append(label, el("span", "arrow", active ? (state.tableSort.desc ? "↓" : "↑") : ""));
    if (active) heading.setAttribute("aria-sort", state.tableSort.desc ? "descending" : "ascending");
    const cell = el("span", "th", heading);
    cell.append(columnResizer(table, cell, key, label));
    head.append(cell);
  }
  table.append(head);
  const order = [];
  for (const row of tableSorted(visible, now).slice(0, state.limit)) {
    table.append(tableRow(row, now));
    order.push(row.name);
  }
  showMore(table, visible.length);
  state.order = order;
  $("results").replaceChildren(table);
}

export function workerMenuButton(row, cls = "btn sm icon quiet") {
  const trigger = iconButton("more", "More actions", (event) => { event.preventDefault(); openMenu(trigger, workerMenu(row)); }, cls);
  return trigger;
}

function renderWorkerCards(visible, now) {
  const container = el("div");
  const sorted = sortWorkers(visible, now);
  const single = sorted.filter((row) => !isPool(row) || row.retired);
  const order = [];
  if (single.length) {
    if (state.filters.workers !== "retired") container.append(el("div", "group", icon("cloud"), "Ad-hoc ", el("span", null, single.length)));
    const grid = el("div", "cards");
    for (const row of single.slice(0, state.limit)) {
      const lease = leaseInfo(row, now);
      const card = el("article", "card");
      card.dataset.worker = row.name;
      const name = el("a", "name", row.name);
      name.href = workerHash(row);
      const profile = state.rows.profiles?.find((item) => item.name === row.profile);
      const facts = el("div", "card-facts",
        el("span", null, icon("cpu"), [row.profile, profile?.vcpus ? profile.vcpus + " vCPU" : ""].filter(Boolean).join(" · ") || "—"),
        el("span", null, agentLabel(row.agent)),
        el("span", null, icon("user"), row.owner || "—"),
        el("span", null, icon("clock"), relative(row.created_at, now).replace(" ago", " old")));
      card.append(el("div", "card-head", workerTile(row), el("div", "ident", el("span", "name-line", name, newBadge(row, now)), el("span", "sub", workerSub(row))), statusPill(row)), facts);
      if (lease.kind === "lease") {
        card.append(el("div", "card-lease", el("div", null, el("span", null, "Lease"), el("span", "lease-text" + (lease.tone ? " " + lease.tone : ""), lease.text)), leaseBar(lease, true)));
      }
      const actions = el("div", "card-actions");
      if (!row.retired) actions.append(button("SSH", () => openTerminal(row), { cls: "btn sm", ic: "terminal" }));
      const open = el("a", "btn sm", icon("file"), el("span", null, row.retired ? "Logs" : "Open"));
      open.href = workerHash(row);
      actions.append(open);
      if (!row.retired) actions.append(workerMenuButton(row));
      card.append(actions);
      grid.append(card);
      order.push(row.name);
    }
    container.append(grid);
  }
  const pools = new Map();
  for (const row of sorted.filter((item) => isPool(item) && !item.retired)) {
    const key = row.pool || row.kind;
    if (!pools.has(key)) pools.set(key, []);
    pools.get(key).push(row);
  }
  if (pools.size) {
    container.append(el("div", "group", icon("tent"), "Pools ", el("span", null, pools.size)));
    const grid = el("div", "pools");
    for (const [name, members] of pools) {
      const busy = members.filter((row) => row.pool_state === "busy").length;
      const strip = el("div", "pool-members");
      for (const row of members) {
        const lease = leaseInfo(row, now);
        const link = el("a", "pool-member", el("span", "sq" + (row.pool_state === "busy" ? " busy" : "")), el("span", "mono", row.name), el("span", "muted", lease.text));
        link.href = workerHash(row);
        link.dataset.worker = row.name;
        strip.append(link);
        order.push(row.name);
      }
      const profile = state.rows.profiles?.find((item) => item.name === members[0].profile);
      grid.append(el("article", "card",
        el("div", "card-head", workerTile(members[0]), el("div", "ident", el("strong", null, name), el("span", "sub", [members[0].topic, profile?.vcpus ? profile.vcpus + " vCPU each" : ""].filter(Boolean).join(" · "))),
          el("span", "muted", `${busy} busy · ${members.length - busy} idle`)),
        strip));
    }
    container.append(grid);
  }
  showMore(container, single.length);
  state.order = order;
  $("results").replaceChildren(container);
}

// A job's own topic, or its worker's when it has none. The agent is always
// the worker's.
function jobTopic(row, worker) {
  return row.topic || worker.topic || "";
}

function jobContext(visible) {
  const workers = new Map((state.rows.workers || []).map((worker) => [worker.name, worker]));
  const sorted = visible.slice().sort((a, b) => Number(filterTests.jobs.active(b)) - Number(filterTests.jobs.active(a)));
  return { workers, sorted };
}

function jobLink(cls, row) {
  const link = el("a", cls + " job-item");
  link.href = jobHash(row);
  link.dataset.worker = row.worker;
  link.dataset.job = row.job;
  if (state.selected?.name === row.worker && state.job === row.job) link.setAttribute("aria-current", "true");
  return link;
}

function topicCell(cls, topic, worker) {
  const cell = el("span", cls, topic);
  const other = worker.topic && worker.topic !== topic ? "Worker: " + worker.topic : "";
  cell.title = [topic, other].filter(Boolean).join("\n");
  return cell;
}

function finishJobs(container, rows, total) {
  showMore(container, total);
  state.order = rows.map(jobKey);
  $("results").replaceChildren(container);
}

function renderJobs(visible) {
  // Beside the worker panel the list is narrow: two-line rows, no header.
  const compact = splitActive();
  const container = el("div", "jobs-list" + (compact ? " compact" : ""));
  const { workers, sorted } = jobContext(visible);
  if (sorted.length && !compact) {
    const head = el("div", "job-row head", el("span"), el("span", "name", "Job"), el("span", "topic", "Topic"), el("span", "agent", "Agent"), el("span", "worker", "Worker"), el("span", "state", "State"));
    head.setAttribute("aria-hidden", "true");
    container.append(head);
  }
  const shown = sorted.slice(0, state.limit);
  for (const row of shown) {
    const [tone, ic] = jobTone(row.state);
    const worker = workers.get(row.worker) || {};
    const link = jobLink("job-row" + (tone === "archived" ? " archived" : ""), row);
    if (compact) {
      link.append(icon(ic, "tone-" + (tone || "info")),
        el("span", "ident", el("span", "name", row.job), el("span", "sub", [row.worker, jobTopic(row, worker)].filter(Boolean).join(" · "))), jobPill(row.state));
      link.title = [row.worker, jobTopic(row, worker), worker.agent].filter(Boolean).join(" · ");
    } else {
      link.append(icon(ic, "tone-" + (tone || "info")), el("span", "name", row.job), topicCell("topic", jobTopic(row, worker), worker),
        el("span", "agent", agentLabel(worker.agent)), el("span", "worker", row.worker), jobPill(row.state));
    }
    container.append(link);
  }
  finishJobs(container, shown, visible.length);
}

function renderJobCards(visible) {
  const container = el("div", "cards job-cards");
  const { workers, sorted } = jobContext(visible);
  const shown = sorted.slice(0, state.limit);
  for (const row of shown) {
    const [tone, ic] = jobTone(row.state);
    const worker = workers.get(row.worker) || {};
    const card = jobLink("card job-card" + (tone === "archived" ? " archived" : ""), row);
    card.append(
      el("div", "card-head", el("span", "tile", icon(ic, "tone-" + (tone || "info"))), el("div", "ident", el("span", "name", row.job), el("span", "sub", row.worker)), jobPill(row.state)),
      el("div", "card-facts", el("span", "card-topic", jobTopic(row, worker) || "—"), el("span", null, agentLabel(worker.agent))));
    container.append(card);
  }
  finishJobs(container, shown, visible.length);
}

// Column sort for the console jobs table: [label, key, value].
const jobColumns = [
  ["JOB", "job", (row) => row.job],
  ["TOPIC", "topic", jobTopic],
  ["AGENT", "agent", (row, worker) => worker.agent || ""],
  ["WORKER", "worker", (row) => row.worker],
  ["STATE", "state", (row) => String(row.state || "")],
];

function renderJobTable(visible) {
  const table = el("div", "ctable jobs-table");
  table.setAttribute("role", "list");
  const { workers, sorted } = jobContext(visible);
  const sort = state.jobSort;
  const column = sort && jobColumns.find(([, key]) => key === sort.key);
  if (column) {
    const value = (row) => column[2](row, workers.get(row.worker) || {});
    sorted.sort((a, b) => {
      const left = value(a);
      const right = value(b);
      if (!left || !right) return Number(!left) - Number(!right);
      const order = String(left).localeCompare(String(right), undefined, { numeric: true, sensitivity: "base" });
      return sort.desc ? -order : order;
    });
  }
  const head = el("div", "ctr head", el("span"));
  for (const [label, key] of jobColumns) {
    const active = sort?.key === key;
    const heading = button(null, () => {
      state.jobSort = active && !sort.desc ? { key, desc: true } : { key, desc: false };
      render();
    }, { cls: "sort", title: "Sort by " + label.toLowerCase() });
    heading.append(label, el("span", "arrow", active ? (sort.desc ? "↓" : "↑") : ""));
    if (active) heading.setAttribute("aria-sort", sort.desc ? "descending" : "ascending");
    head.append(heading);
  }
  table.append(head);
  const shown = sorted.slice(0, state.limit);
  for (const row of shown) {
    const [tone] = jobTone(row.state);
    const worker = workers.get(row.worker) || {};
    const state_ = String(row.state || "?").toLowerCase();
    const node = jobLink("ctr" + (tone === "archived" ? " archived" : ""), row);
    node.append(el("span", "mark"), el("span", "nm", row.job), topicCell("tp", jobTopic(row, worker), worker), agentLabel(worker.agent),
      el("span", "muted", row.worker), el("span", "st-" + (tone === "busy" ? "busy" : tone === "good" ? "good" : tone === "bad" ? "bad" : "idle"), state_));
    table.append(node);
  }
  finishJobs(table, shown, visible.length);
}

function eventValue(value) {
  const key = value.toLowerCase();
  const tone = key === "exit 0" ? "good" : /^(exit |error$|failed$|failure$|shutoff$|deleted$)/.test(key) ? "bad" :
    /^(running|active|ready|succeeded|success|completed)$/.test(key) ? "good" : "busy";
  return el("strong", "tone-" + tone, value.toLowerCase());
}

export function eventDetails(details) {
  if (!details) return [];
  // Deletions name who deleted the worker and why: plain text, not a state.
  if (details.startsWith("by ")) return [" · ", el("span", "event-why", details.slice(3))];
  if (details.includes(" -> ")) {
    const [before, after] = details.split(" -> ", 2);
    return [" ", eventValue(before), " → ", eventValue(after)];
  }
  const field = /^([a-z_-]+)=(.*)$/.exec(details);
  return field ? [" · ", eventValue(field[2])] : [" · ", eventValue(details)];
}

function renderEvents(visible, now) {
  const container = el("div");
  let day = "";
  for (const row of visible.slice(0, state.limit)) {
    const label = dayLabel(row.timestamp);
    if (label !== day) {
      day = label;
      container.append(el("div", "day", label));
    }
    const [dot, ic, verb] = eventKind(row);
    const [worker, job] = String(row.target).split("/");
    const target = button(row.target, () => select(workerFor(worker), job), { cls: "target" });
    const meta = [row.profile, row.topic, row.agent, row.owner].filter(Boolean).join(" · ");
    const node = el("div", "event",
      el("span", "event-dot " + dot, icon(ic)),
      el("div", null, el("div", "event-what", button(verb, () => openEvent(row, verb), { cls: "event-open", title: "Event details" }), " ", target, ...eventDetails(row.details)), meta ? el("div", "event-meta", meta) : null),
      el("div", "event-when", el("div", null, timeOfDay(row.timestamp)), el("div", null, relative(row.timestamp, now))));
    // Mouse users can click anywhere on the row; keyboard and assistive
    // technology use the verb button, so no control is nested in another.
    node.addEventListener("click", (event) => { if (!event.target.closest("button")) openEvent(row, verb); });
    container.append(node);
  }
  showMore(container, visible.length);
  $("results").replaceChildren(container);
}

// Split layout: one row per profile, like the worker list.
function renderProfileList(visible) {
  const list = el("div", "worker-list profile-list");
  for (const row of visible) {
    const node = el("div", "row profile-row");
    const open = el("button", "profile-open", profileTile(row), el("span", "ident",
      el("span", "name-line", el("span", "name", row.name), row.default ? el("span", "tag default", "default") : null),
      el("span", "sub", [profileProvider(row), row.flavor, row.arch, (row.image_tags || []).join(", ")].filter(Boolean).join(" · "))));
    open.type = "button";
    open.title = "Details of " + row.name;
    open.addEventListener("click", () => openProfile(row));
    const end = el("span", "profile-end", el("span", "specs", ...profileSpecs(row).map((spec) => el("span", "tag", spec))));
    if (state.authenticated) end.append(iconButton("plus", "New " + row.name + " worker", () => form("create", null, { profile: row.name }), "btn sm icon"));
    node.append(open, end);
    list.append(node);
  }
  $("results").replaceChildren(list);
}

// Console layout: a sortable table: [label, key, value].
const profileColumns = [
  ["PROFILE", "name", (row) => row.name],
  ["PROVIDER", "provider", (row) => profileProvider(row)],
  ["FLAVOR", "flavor", (row) => row.flavor || ""],
  ["ARCH", "arch", (row) => row.arch || ""],
  ["VCPU", "vcpus", (row) => row.vcpus ?? ""],
  ["RAM", "ram", (row) => row.ram_gb != null ? row.ram_gb * 1024 : row.ram_mib ?? ""],
  ["DISK", "disk", (row) => row.disk_total_bytes != null ? row.disk_total_bytes / 2 ** 30 : row.disk ?? ""],
  ["IMAGE TAGS", "tags", (row) => (row.image_tags || []).join(", ")],
];

function renderProfileTable(visible) {
  const table = el("div", "ctable profiles-table");
  const sort = state.profileSort;
  const column = sort && profileColumns.find(([, key]) => key === sort.key);
  const rows = visible.slice();
  if (column) {
    rows.sort((a, b) => {
      const left = column[2](a);
      const right = column[2](b);
      if (left === "" || right === "") return Number(left === "") - Number(right === "");
      const order = typeof left === "number" ? left - right : String(left).localeCompare(String(right), undefined, { numeric: true, sensitivity: "base" });
      return sort.desc ? -order : order;
    });
  }
  const head = el("div", "ctr head", el("span"));
  for (const [label, key] of profileColumns) {
    const active = sort?.key === key;
    const heading = button(null, () => {
      state.profileSort = active && !sort.desc ? { key, desc: true } : { key, desc: false };
      render();
    }, { cls: "sort", title: "Sort by " + label.toLowerCase() });
    heading.append(label, el("span", "arrow", active ? (sort.desc ? "↓" : "↑") : ""));
    if (active) heading.setAttribute("aria-sort", sort.desc ? "descending" : "ascending");
    head.append(heading);
  }
  table.append(head);
  for (const row of rows) {
    const node = el("button", "ctr", el("span", "mark"),
      el("span", "nm", row.name, row.default ? " " : null, row.default ? el("span", "tag default", "default") : null),
      el("span", "muted", profileProvider(row)), el("span", null, row.flavor || "—"), el("span", null, row.arch || "—"),
      el("span", null, row.vcpus ?? "—"), el("span", null, ramLabel(row) || "—"), el("span", null, diskLabel(row).replace(" disk", "") || "—"),
      el("span", "muted", (row.image_tags || []).join(", ") || "—"));
    node.type = "button";
    node.title = "Details of " + row.name;
    node.addEventListener("click", () => openProfile(row));
    table.append(node);
  }
  $("results").replaceChildren(table);
}

function renderProfiles(visible) {
  const grid = el("div", "profiles");
  for (const row of visible) {
    const head = el("div", "card-head", profileTile(row), el("div", "ident",
      el("span", null, el("span", "name", row.name), row.default ? el("span", "tag default", "default") : null),
      el("span", "sub", ciProviders[row.provider] || "OpenStack" + (row.flavor ? " · " + row.flavor : ""))));
    const specs = el("div", "specs", ...profileSpecs(row).map((spec) => el("span", "tag", spec)), row.arch ? el("span", "tag", row.arch) : null);
    const tags = (row.image_tags || []).join(", ");
    const actions = el("div", "card-actions");
    if (state.authenticated) actions.append(button("New worker", () => form("create", null, { profile: row.name }), { cls: "btn sm primary", ic: "plus" }));
    actions.append(button("Details", () => openProfile(row), { cls: "btn sm quiet", ic: "info" }));
    grid.append(el("article", "profile-card", head, specs, tags ? el("div", "sub", "Image tags: " + tags) : null, actions));
  }
  $("results").replaceChildren(grid);
}

function openEvent(row, verb) {
  const [worker, job] = String(row.target).split("/");
  const when = new Date(row.timestamp * 1000);
  $("event-title").replaceChildren(verb + " ", el("span", "mono", row.target));
  const details = row.details?.startsWith("by ") ? row.details.slice(3) : row.details;
  const fields = [
    ["Event", row.kind], ["When", when.toLocaleString() + " · " + relative(row.timestamp, Date.now() / 1000)],
    [row.kind === "worker-deleted" ? "Deleted by" : "Details", details],
    ["Worker", worker], ["Job", job], ["Status", row.status], ["Profile", row.profile], ["Provider", row.provider],
    ["Agent", [row.agent, row.agent_id].filter(Boolean).join(" · ")], ["Topic", row.topic], ["Owner", row.owner], ["Event ID", row.id],
  ];
  $("event-metadata").replaceChildren(...fields.filter(([, value]) => value != null && value !== "").map(([key, value]) =>
    el("div", "kv", el("dt", null, key), el("dd", null, el("span", null, String(value))))));
  $("event-open").onclick = () => {
    $("event-dialog").close();
    select(workerFor(worker), job);
  };
  $("event-dialog").showModal();
}

async function openProfile(row) {
  const dialog = $("profile-dialog");
  const status = $("profile-status");
  const metadata = $("profile-metadata");
  $("profile-title").replaceChildren(el("span", "mono", row.name));
  $("profile-create").onclick = () => {
    dialog.close();
    form("create", null, { profile: row.name });
  };
  $("profile-create").hidden = !state.authenticated;
  const show = (profile) => {
    const ciProvider = ciProviders[profile.provider];
    const fields = [
      ["Provider", ciProvider || "OpenStack"],
      [ciProvider ? "Runner" : "Flavor", profile.flavor], ["Architecture", profile.arch],
      ["vCPUs", profile.vcpus], ["RAM", profile.ram_gb != null ? profile.ram_gb + " GB" :
        profile.ram_mib != null ? (profile.ram_mib * 2 ** 20 / 1e9).toFixed(1) + " GB" : null],
      ["Disk", profile.disk_total_bytes != null ? (profile.disk_total_bytes / 1e9).toFixed(1) + " GB" :
        profile.disk != null ? (profile.disk * 2 ** 30 / 1e9).toFixed(1) + " GB" : null],
      ["Tags", profile.image_tags?.join(", ")],
      ["Image name", profile.image_name || profile.image_status],
      ["Image ID", profile.image_id], ["Image created", profile.image_created_at],
    ];
    metadata.replaceChildren(...fields.filter(([, value]) => value != null && value !== "").map(([key, value]) =>
      el("div", "kv", el("dt", null, key), el("dd", null, el("span", null, value)))));
  };
  show(row);
  status.textContent = "Loading image details…";
  status.hidden = Object.hasOwn(ciProviders, row.provider);
  dialog.showModal();
  if (status.hidden) return;
  const create = $("profile-create").onclick;
  try {
    const [profile] = await request("profiles/" + encodeURIComponent(row.name));
    if (!dialog.open || $("profile-create").onclick !== create) return;
    if (profile) show(profile);
    status.hidden = true;
  } catch (error) {
    if (dialog.open && $("profile-create").onclick === create) status.textContent = error.message;
  }
}

// Worker detail
function workerHash(row, job) {
  return "#workers/" + encodeURIComponent(row.name) + (job ? "/" + encodeURIComponent(job) : "");
}

export function select(row, job) {
  location.hash = workerHash(row, job);
}

// Views whose items open the worker panel beside (or below) the list.
export const detailViews = new Set(["workers", "jobs"]);

export function jobHash(row) {
  return "#jobs/" + encodeURIComponent(row.worker) + "/" + encodeURIComponent(row.job);
}

function jobKey(row) {
  return row.worker + "/" + row.job;
}

export function sourceWorker(name) {
  return (state.rows.workers || []).find((worker) => worker.name === name);
}

export function workerFor(name) {
  return sourceWorker(name) || { name };
}

export function splitActive() {
  return prefs.layout !== "cards" && detailViews.has(state.view) && !narrow.matches;
}

export function workerOptions(includeAll) {
  const now = Date.now() / 1000;
  const rows = (state.rows.workers || []).filter((row) => !row.retired);
  const options = includeAll ? [{ value: "", label: "All workers", sub: "Every job on every worker", icon: "server" }] : [];
  for (const row of sortWorkers(rows, now)) {
    const lease = leaseInfo(row, now);
    const glyphChar = workerGlyph(row);
    options.push({
      value: row.name, label: row.name, mono: true,
      sub: [row.topic, row.agent, row.owner].filter(Boolean).join(" · "),
      glyph: glyphChar, glyphCls: glyphChar === githubGlyph ? "github" : glyphChar === gitlabGlyph ? "gitlab" : isPool(row) ? "pool" : "adhoc",
      meta: lease.text, group: isPool(row) ? (row.pool || row.kind) + " pool" : "Ad-hoc",
      search: [row.profile, row.kind].filter(Boolean).join(" "),
    });
  }
  return options;
}

export function jobOptions(jobs, { withWorker = false, allLabel = "All jobs" } = {}) {
  const unique = [...new Map(jobs.map((job) => [(job.worker || "") + "/" + job.job, job])).values()]
    .sort((a, b) => (withWorker ? (a.worker || "").localeCompare(b.worker || "") : 0) ||
      Number(filterTests.jobs.active(b)) - Number(filterTests.jobs.active(a)) || a.job.localeCompare(b.job));
  return [{ value: "", label: allLabel, icon: "jobs" }, ...unique.map((job) => {
    const [tone, ic] = jobTone(job.state);
    return {
      value: withWorker ? job.worker + "/" + job.job : job.job, label: job.job, mono: true,
      sub: [withWorker ? job.worker : "", job.topic, job.started_at ? "started " + relative(job.started_at) : ""].filter(Boolean).join(" · "),
      icon: ic, iconCls: "tone-" + (tone || "info"), meta: job.state ? jobPill(job.state) : null,
      group: withWorker ? job.worker : undefined,
    };
  })];
}
