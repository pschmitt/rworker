import { prefs, shared, state, views } from "./state.js";
import { $, button, copy, el, emptyState, fail, glyph, icon, iconButton } from "./dom.js";
import { clock, detailLabels, detailOrder, filterTests, flattenDetails, isPool, jobTone, leaseInfo, openstackGlyph, profileGlyph, profileSpecs, providerKey, stripAnsi, timeFields } from "./format.js";
import { agentLabel, jobPill, leaseBar, select, splitActive, statusPill, workerFor, workerMenuButton, workerTile } from "./views.js";
import { buildLogPane, closeLogStream, followLogs, liveIndicator, renderLogTools, setLog, setLogFullscreen } from "./logs.js";
import { form, runAction } from "./forms.js";
import { openTerminal } from "./term.js";
import { request } from "./net.js";

export function openWorker(row, job) {
  const same = state.selected?.name === row.name;
  state.selected = row;
  state.job = job;
  if (!same) {
    state.tab = "logs";
    state.detailJobs = null;
    state.logQuery = "";
    state.raw = false;
    loadDetailJobs(row);
  }
  state.follow = !row.retired;
  detailPanel();
  updateDetail(true);
  if (!splitActive()) {
    $("detail-output").scrollTop = 0;
    $("detail-head").querySelector("h2")?.focus({ preventScroll: true });
  }
}

export async function loadDetailJobs(row) {
  try {
    const jobs = await request("jobs/" + encodeURIComponent(row.name));
    if (state.selected?.name !== row.name) return;
    state.detailJobs = Array.isArray(jobs) ? jobs : [];
    renderTabs();
    if (state.tab === "logs") renderLogTools();
  } catch { /* The jobs tab reports errors itself. */ }
}

export function workerMenu(row) {
  const items = [];
  if (!isPool(row)) items.push({ label: "Extend lease", icon: "clock", hint: "E", run: () => form("extend", row) });
  items.push(
    { label: "Edit topic", icon: "pencil", hint: "T", run: () => { if (state.selected?.name === row.name) editTopic(); else form("topic", row); } },
    { label: "Claim worker", icon: "user", run: () => form("claim", row) },
    { label: "Register log file", icon: "file", run: () => form("register", row) },
    { label: "Renew cache token", icon: "key", run: () => form("renew-token", row) },
    "-",
    { label: "Copy SSH command", icon: "copy", run: () => copy("rworker ssh " + row.name) },
    { label: "Copy builder entry", icon: "link", run: async () => {
      try { await copy(await request("builder/" + encodeURIComponent(row.name))); } catch (error) { fail(error.message); }
    } },
  );
  if (row.run_url) items.push({ label: "Open GitHub run", icon: "external", run: () => window.open(row.run_url, "_blank", "noopener") });
  items.push("-", { label: "Delete worker…", icon: "trash", hint: "D", danger: true, run: () => form("delete", row) });
  return items;
}

function layoutWorkspace() {
  const row = state.selected;
  const split = splitActive();
  const fullPage = Boolean(row) && !split;
  $("workspace").classList.toggle("split", split);
  $("splitter").hidden = !split;
  applySplit();
  $("keybar").hidden = !(split && prefs.layout === "console" && state.authenticated);
  $("detail").hidden = !row;
  $("detail-empty").hidden = !split || Boolean(row);
  $("detail-empty-text").textContent = state.view === "jobs" ? "Select a job to follow its log." : "Select a worker to see its logs, jobs and details.";
  $("inventory").hidden = fullPage;
  $("app").classList.toggle("detail-open", fullPage);
  $("back").hidden = !fullPage;
  $("filters").hidden = fullPage;
  $("search-box").hidden = fullPage;
  if (fullPage) $("banner").hidden = true;
  $("create").hidden = !state.authenticated;
  $("fab").hidden = !state.authenticated || state.view !== "workers";
  $("heading").textContent = views[state.view];
  $("banner").dataset.key = "";
  document.title = (row?.name || views[state.view]) + " · rworker";
}

// The divider between list and worker: its position per layout, in px,
// kept in this browser.
const splitSizes = {};

try { Object.assign(splitSizes, JSON.parse(localStorage.getItem("rworker.split") || "{}")); } catch { /* Storage disabled. */ }

export function applySplit() {
  const workspace = $("workspace");
  const vertical = prefs.layout === "console";
  workspace.style.removeProperty("--split-left");
  workspace.style.removeProperty("--split-top");
  const size = splitSizes[prefs.layout];
  if (!size || !workspace.classList.contains("split")) return;
  const box = workspace.getBoundingClientRect();
  const limit = (vertical ? box.height : box.width) - 220;
  const clamped = Math.max(vertical ? 110 : 260, Math.min(size, limit > 0 ? limit : size));
  workspace.style.setProperty(vertical ? "--split-top" : "--split-left", Math.round(clamped) + "px");
}

function setSplit(size) {
  if (size == null) delete splitSizes[prefs.layout];
  else splitSizes[prefs.layout] = Math.round(size);
  try { localStorage.setItem("rworker.split", JSON.stringify(splitSizes)); } catch { /* Storage disabled. */ }
  applySplit();
}

export function setupSplitter() {
  const bar = $("splitter");
  const current = () => {
    const pane = $("inventory").getBoundingClientRect();
    return prefs.layout === "console" ? pane.height : pane.width;
  };
  bar.addEventListener("pointerdown", (event) => {
    if (event.button !== 0) return;
    event.preventDefault();
    bar.setPointerCapture(event.pointerId);
    bar.classList.add("dragging");
    document.body.classList.add("resizing");
    const box = $("workspace").getBoundingClientRect();
    const move = (moved) => {
      splitSizes[prefs.layout] = prefs.layout === "console" ? moved.clientY - box.top : moved.clientX - box.left;
      applySplit();
    };
    const done = () => {
      bar.removeEventListener("pointermove", move);
      bar.classList.remove("dragging");
      document.body.classList.remove("resizing");
      setSplit(current());
    };
    bar.addEventListener("pointermove", move);
    bar.addEventListener("pointerup", done, { once: true });
    bar.addEventListener("pointercancel", done, { once: true });
  });
  bar.addEventListener("dblclick", () => setSplit(null));
  bar.addEventListener("keydown", (event) => {
    const step = event.shiftKey ? 80 : 24;
    const delta = { ArrowUp: -step, ArrowLeft: -step, ArrowDown: step, ArrowRight: step }[event.key];
    if (!delta) return;
    event.preventDefault();
    setSplit(current() + delta);
  });
  bar.setAttribute("aria-label", "Resize the worker list");
  addEventListener("resize", applySplit);
}

export function detailPanel() {
  layoutWorkspace();
  if (!state.selected) {
    closeLogStream();
    shared.detailRequest++;
    shared.detailLoading = false;
    shared.lastHeadKey = "";
    $("detail-output").replaceChildren();
    return;
  }
  shared.lastHeadKey = "";
  renderDetailHead();
  renderTabs();
}

export function renderDetailHead() {
  const row = state.selected;
  if (!row) return;
  const now = Date.now() / 1000;
  const lease = leaseInfo(row, now);
  const split = splitActive();
  const key = JSON.stringify([row, lease.text, Math.round(lease.pct), split, state.order, Boolean(state.rows.profiles)]);
  if (key === shared.lastHeadKey || $("detail-head").contains(document.activeElement) && document.activeElement.classList.contains("topic-input")) return;
  shared.lastHeadKey = key;

  const name = el("h2", null, row.name);
  name.tabIndex = -1;
  const titleLine = el("div", null, name, iconButton("copy", "Copy worker name", () => copy(row.name)), statusPill(row));
  const topic = el("button", "topic-button", el("span", null, row.topic || (row.retired ? "No topic" : "Add a topic")));
  topic.type = "button";
  if (!row.retired) {
    topic.append(icon("pencil"));
    topic.title = "Edit topic (T)";
    topic.addEventListener("click", editTopic);
  } else topic.disabled = true;
  const nameBlock = el("div", "detail-name", titleLine, topic);

  const actions = el("div", "detail-actions");
  if (!row.retired) {
    actions.append(button("SSH", () => openTerminal(row), { cls: "btn primary", ic: "terminal", title: "Open an SSH terminal (S)" }),
      button("Start job", () => form("start", row), { cls: "btn", ic: "play" }));
    if (!isPool(row)) actions.append(button("Extend", () => form("extend", row), { cls: "btn", ic: "clock", title: "Extend the lease (E)" }));
    actions.append(workerMenuButton(row, "btn icon"));
  }

  const title = el("div", "detail-title", workerTile(row), nameBlock, actions);
  const parts = [];
  if (!split) {
    const index = state.order.indexOf(row.name);
    const crumbs = el("div", "crumbs");
    if (index >= 0 && state.order.length > 1) {
      const step = (delta) => {
        const next = state.order[index + delta];
        if (next) select(workerFor(next));
      };
      const previous = iconButton("chev-l", "Previous worker (K)", () => step(-1), "btn sm icon");
      const next = iconButton("chev-r", "Next worker (J)", () => step(1), "btn sm icon");
      previous.disabled = index === 0;
      next.disabled = index === state.order.length - 1;
      crumbs.append(el("span", "stepper", `${index + 1} of ${state.order.length}`, previous, next));
    }
    if (crumbs.childElementCount) parts.push(crumbs);
  }
  parts.push(title);

  const facts = el("dl", "facts");
  const profile = state.rows.profiles?.find((item) => item.name === row.profile);
  const fact = (label, value, cls = "") => facts.append(el("div", "fact" + (cls ? " " + cls : ""), el("dt", null, label), el("dd", null, value)));
  if (row.profile) {
    const value = el("span", null, glyph(profile ? profileGlyph(profile) : openstackGlyph, profile ? providerKey(profile) : "openstack"), " ", row.profile);
    if (profile) value.append(el("span", "muted", " · " + profileSpecs(profile).slice(0, 2).join(" · ")));
    fact("Profile", value);
  }
  fact("Agent", agentLabel(row.agent, row.agent_id));
  if (row.owner) fact("Owner", el("span", null, row.owner));
  if (lease.kind === "lease") fact("Lease", el("span", null, el("span", "lease-text" + (lease.tone ? " " + lease.tone : ""), lease.long), leaseBar(lease, true)), "lease-fact");
  else if (lease.kind === "pool") fact("Pool", el("span", null, el("span", "lease-text", (row.pool || row.kind) + " · " + lease.long.toLowerCase()), leaseBar(lease, true)), "lease-fact");
  else if (row.retired) fact("Created", el("span", null, clock(row.created_at)));
  parts.push(facts);
  $("detail-head").replaceChildren(...parts);
}

export function editTopic() {
  const row = state.selected;
  if (!row || row.retired) return;
  const trigger = $("detail-head").querySelector(".topic-button");
  if (!trigger) return;
  const input = el("input", "topic-input");
  input.type = "text";
  input.maxLength = 255;
  input.value = row.topic || "";
  input.setAttribute("aria-label", "Topic");
  input.placeholder = "What is this worker for?";
  let done = false;
  const finish = async (save) => {
    if (done) return;
    done = true;
    const value = input.value.trim();
    shared.lastHeadKey = "";
    if (save && value !== (row.topic || "")) {
      const previous = row.topic;
      row.topic = value;
      renderDetailHead();
      // A failed save must not leave the unsaved topic on screen.
      if (!await runAction({ action: "topic", worker: row.name, topic: value }, "Topic saved.") && row.topic === value) {
        row.topic = previous;
        shared.lastHeadKey = "";
        if (state.selected === row) renderDetailHead();
      }
    } else renderDetailHead();
  };
  input.addEventListener("keydown", (event) => {
    if (event.key === "Enter") { event.preventDefault(); finish(true); }
    if (event.key === "Escape") { event.preventDefault(); event.stopPropagation(); finish(false); }
  });
  input.addEventListener("blur", () => finish(false));
  trigger.replaceWith(input);
  input.focus();
  input.select();
}

export function renderTabs() {
  const row = state.selected;
  if (!row) return;
  const tabs = $("detail-tabs");
  tabs.replaceChildren();
  const running = state.detailJobs?.filter((job) => filterTests.jobs.active(job)).length;
  for (const [key, title, ic] of [["logs", "Logs", "terminal"], ["jobs", "Jobs", "jobs"], ["processes", "Processes", "cpu"], ["details", "Details", "info"]]) {
    if (row.retired && key === "processes") continue;
    const tab = button(title, () => {
      if (key !== "logs" && state.logFullscreen) setLogFullscreen(false);
      state.tab = key;
      renderTabs();
      updateDetail(true);
    }, { cls: "tab", ic });
    tab.setAttribute("role", "tab");
    tab.id = "tab-" + key;
    tab.setAttribute("aria-controls", "detail-output");
    tab.setAttribute("aria-selected", String(state.tab === key));
    // Roving tabindex: Tab enters the tab list once, arrows move within it.
    tab.tabIndex = state.tab === key ? 0 : -1;
    if (state.tab === key) $("detail-output").setAttribute("aria-labelledby", tab.id);
    if (key === "jobs" && running) tab.append(el("span", "n busy", String(running)));
    tabs.append(tab);
  }
}

$("detail-tabs").addEventListener("keydown", (event) => {
  const tabs = [...$("detail-tabs").querySelectorAll('[role="tab"]')];
  const at = tabs.indexOf(document.activeElement);
  if (at < 0) return;
  const to = { ArrowRight: (at + 1) % tabs.length, ArrowLeft: (at + tabs.length - 1) % tabs.length, Home: 0, End: tabs.length - 1 }[event.key];
  if (to === undefined) return;
  event.preventDefault();
  tabs[to].focus();
  tabs[to].click();
  // renderTabs rebuilt the buttons: focus the new one.
  $("detail-tabs").querySelectorAll('[role="tab"]')[to]?.focus();
});

function renderDetails(data, boot) {
  const output = $("detail-output");
  const pane = el("div", "pane-pad");
  const tools = el("div", "pane-tools");
  const rawToggle = button(state.raw ? "Show fields" : "Raw JSON", () => { state.raw = !state.raw; renderDetails(data, boot); }, { cls: "btn sm", ic: state.raw ? "info" : "file" });
  tools.append(rawToggle, iconButton("copy", "Copy JSON", () => copy(JSON.stringify(boot || data, null, 2)), "btn sm icon"));
  if (!state.selected?.retired && !boot) {
    tools.append(button("Load boot metadata", async () => {
      try { renderDetails(data, await request("boot/" + encodeURIComponent(state.selected.name))); } catch (error) { fail(error.message); }
    }, { cls: "btn sm", ic: "download" }));
  }
  pane.append(tools);
  if (state.raw || boot || typeof data !== "object") {
    pane.append(el("pre", "raw", typeof data === "string" && !boot ? data : JSON.stringify(boot || data, null, 2)));
  } else {
    const fields = flattenDetails(data);
    const rank = (key) => { const index = detailOrder.indexOf(key); return index < 0 ? 999 : index; };
    fields.sort((a, b) => rank(a[0]) - rank(b[0]));
    const grid = el("dl", "kv-grid");
    for (const [key, value] of fields) {
      if (timeFields.has(key) && !(Number(value) > 0 || typeof value === "string")) continue;
      const shown = timeFields.has(key) ? clock(value) : Array.isArray(value) ? value.join(", ") : String(value);
      const label = detailLabels[key] || key.replaceAll("_", " ").replace(/^./, (c) => c.toUpperCase());
      const dd = el("dd");
      if (/^https:\/\//.test(shown)) {
        const link = el("a", null, shown);
        link.href = shown;
        link.target = "_blank";
        link.rel = "noopener";
        dd.append(link);
      } else dd.append(el("span", null, shown));
      dd.append(iconButton("copy", "Copy " + label, () => copy(String(value))));
      grid.append(el("div", "kv", el("dt", null, label), dd));
    }
    pane.append(grid);
  }
  output.replaceChildren(pane);
}

export async function updateDetail(reset = false) {
  const row = state.selected;
  if (!row || !state.authenticated || (shared.detailLoading && !reset)) return;
  shared.detailLoading = true;
  const tab = state.tab;
  const target = encodeURIComponent(row.name);
  const job = state.job;
  const id = ++shared.detailRequest;
  const destination = $("detail-output");
  if (reset) {
    closeLogStream();
    if (tab === "logs") buildLogPane(row);
    else destination.replaceChildren(emptyState("loader", "Loading…"));
  }
  try {
    if (tab === "logs") {
      if (!destination.querySelector(".log-frame")) buildLogPane(row);
      const live = !row.retired && state.follow;
      const endpoint = row.retired ? (state.redact ? "archived-logs" : "raw-archive") : (state.redact ? "logs" : "raw-logs");
      const path = target + (job ? "/" + encodeURIComponent(job) : "");
      if (live && Date.now() >= shared.logRetryAt) {
        if (reset) setLog("");
      } else {
        const data = await request(endpoint + "/" + path).catch((error) => {
          if (!live) throw error;
          return state.logText;
        });
        if (id !== shared.detailRequest) return;
        setLog(String(data ?? ""));
        if (!live) liveIndicator(row.retired ? "Archived" : state.follow ? "Reconnecting…" : "Paused", state.follow && !row.retired ? "wait" : "");
      }
      if (live) followLogs((state.redact ? "logs" : "raw-logs") + "/" + path);
      return;
    }
    let data;
    if (row.retired && tab === "details") data = row;
    else data = await request((tab === "details" ? "inspect" : tab) + "/" + target);
    if (id !== shared.detailRequest) return;
    if (tab === "jobs") {
      state.detailJobs = Array.isArray(data) ? data : [];
      renderTabs();
      if (!state.detailJobs.length) {
        destination.replaceChildren(emptyState("jobs", "No jobs on this worker yet.", row.retired ? null : button("Start job", () => form("start", row), { cls: "btn primary", ic: "play" })));
        return;
      }
      const list = el("div", "list");
      for (const entry of state.detailJobs) {
        const [tone, ic] = jobTone(entry.state);
        list.append(el("div", "item" + (tone === "archived" ? " archived" : ""), icon(ic, "tone-" + (tone || "info")), el("span", "ident", el("span", "name", entry.job), entry.topic ? el("span", "sub", entry.topic) : ""), jobPill(entry.state),
          button("Logs", () => { state.tab = "logs"; select(row, entry.job); }, { cls: "btn sm", ic: "terminal" })));
      }
      destination.replaceChildren(el("div", "pane-pad", list));
      return;
    }
    if (tab === "processes") {
      if (String(data).trim().split("\n").length <= 1) {
        destination.replaceChildren(emptyState("cpu", "No running job processes."));
        return;
      }
      destination.replaceChildren(el("div", "pane-pad", el("pre", "raw", stripAnsi(String(data)))));
      return;
    }
    renderDetails(data);
  } catch (error) {
    if (id !== shared.detailRequest) return;
    if (tab === "processes" && state.authenticated) {
      destination.replaceChildren(emptyState("cpu", error.message, button("Copy CLI command", () => copy("rworker ps " + row.name), { cls: "btn", ic: "copy" })));
    } else if (tab === "logs") {
      setLog(error.message);
      liveIndicator("Unavailable");
    } else destination.replaceChildren(emptyState("alert", error.message));
  } finally {
    if (id === shared.detailRequest) shared.detailLoading = false;
  }
}
