import { shared, state } from "./state.js";
import { $, button, copy, download, dropdown, el, icon, iconButton, root } from "./dom.js";
import { applySgr, encodeLogFilters, logSearchSuggestions, parseLogSearch, stripAnsi } from "./format.js";
import { jobOptions, render, select, workerOptions } from "./views.js";
import { updateDetail } from "./detail.js";
import { request } from "./net.js";
import { lock } from "../app.js";

// Reconnect delays double up to 30 s and start over after a message.
let logBackoff = 2000;

let logStreamFilters = "{}";

let logValidatedFilters = "{}";

let logMatchingWorkers = new Set();

export function closeLogSuggestions() {
  $("log-search-suggestions")?.remove();
  const input = $("search");
  input.setAttribute("aria-expanded", "false");
  input.removeAttribute("aria-activedescendant");
  input.removeAttribute("aria-controls");
  input.removeAttribute("aria-autocomplete");
  input.removeAttribute("role");
  shared.logSearchOptions = [];
}

export function placeLogSuggestions(panel) {
  const box = $("search").getBoundingClientRect();
  const width = Math.min(Math.max(box.width, 260), innerWidth - 16);
  panel.style.width = width + "px";
  panel.style.left = Math.min(Math.max(8, box.left), innerWidth - width - 8) + "px";
  const below = box.bottom + 6;
  const above = box.top - panel.offsetHeight - 6;
  panel.style.top = (below + panel.offsetHeight <= innerHeight - 8 || above < 8 ? Math.min(below, innerHeight - 60) : above) + "px";
}

export function showLogSuggestions() {
  const input = $("search");
  if (state.view !== "logs" || state.selected || document.activeElement !== input || shared.logSearchDismissed) { closeLogSuggestions(); return; }
  const options = logSearchSuggestions(input.value, input.selectionStart ?? input.value.length, state.rows.workers || []);
  if (!options.length) { closeLogSuggestions(); return; }
  let panel = $("log-search-suggestions");
  if (!panel) {
    panel = el("div", "log-search-suggestions");
    panel.id = "log-search-suggestions";
    panel.setAttribute("role", "listbox");
    panel.setAttribute("aria-label", "Log search suggestions");
    document.body.append(panel);
  }
  shared.logSearchOptions = options;
  shared.logSearchOptionIndex = Math.min(shared.logSearchOptionIndex, options.length - 1);
  panel.replaceChildren();
  options.forEach((option, index) => {
    const row = el("div", "log-search-option", el("span", "log-search-option-name", option.label), el("span", "log-search-option-hint", option.hint));
    row.id = "log-search-option-" + index;
    row.setAttribute("role", "option");
    row.setAttribute("aria-selected", String(index === shared.logSearchOptionIndex));
    const choose = () => { if (shared.logSearchOptions[index] === option) chooseLogSuggestion(index); };
    row.addEventListener("pointerdown", (event) => { event.preventDefault(); choose(); });
    row.addEventListener("click", choose);
    panel.append(row);
  });
  placeLogSuggestions(panel);
  input.setAttribute("role", "combobox");
  input.setAttribute("aria-autocomplete", "list");
  input.setAttribute("aria-controls", panel.id);
  input.setAttribute("aria-expanded", "true");
  input.setAttribute("aria-activedescendant", "log-search-option-" + shared.logSearchOptionIndex);
  panel.children[shared.logSearchOptionIndex]?.scrollIntoView({ block: "nearest" });
}

export function chooseLogSuggestion(index) {
  const option = shared.logSearchOptions[index];
  if (!option) return;
  const input = $("search");
  input.setRangeText(option.insert, option.start, option.end, "end");
  if (!option.isField && (input.selectionEnd === input.value.length || !/\s/.test(input.value[input.selectionEnd]))) {
    input.setRangeText(" ", input.selectionEnd, input.selectionEnd, "end");
  }
  shared.logSearchDismissed = !option.isField;
  shared.logSearchOptionIndex = 0;
  input.dispatchEvent(new Event("input", { bubbles: true }));
  input.focus();
  if (option.isField) showLogSuggestions(); else closeLogSuggestions();
}

function logSearchFilters() {
  return state.view === "logs" && !state.selected ? parseLogSearch(state.logQuery).filters : {};
}

export function updateLogSearchHighlight() {
  const input = $("search");
  const box = $("search-box");
  const active = state.view === "logs" && !state.selected;
  let overlay = box.querySelector(".search-syntax");
  if (!overlay) { overlay = el("span", "search-syntax"); overlay.setAttribute("aria-hidden", "true"); box.insertBefore(overlay, input); }
  box.classList.toggle("syntax-search", active);
  if (!active) { overlay.replaceChildren(); input.removeAttribute("aria-invalid"); input.removeAttribute("title"); return; }
  const parsed = parseLogSearch(input.value);
  overlay.replaceChildren();
  let end = 0;
  for (const token of parsed.tokens) {
    overlay.append(input.value.slice(end, token.start), el("span", "search-key", input.value.slice(token.start, token.keyEnd)), el("span", "search-value", input.value.slice(token.keyEnd, token.end)));
    end = token.end;
  }
  overlay.append(input.value.slice(end));
  overlay.scrollLeft = input.scrollLeft;
  if (input.getAttribute("aria-invalid") !== "true") input.title = 'Worker filters: topic:, agent:, agent-id:. Use ! to exclude and quotes for spaces.';
}

function workerMatchesLogFilters(worker, filters) {
  if (!Object.keys(filters).length) return true;
  return JSON.stringify(filters) === logValidatedFilters && Boolean(worker && logMatchingWorkers.has(worker.name));
}

function logWorkerMatchesFilters() {
  if (!state.logsWorker) return true;
  const worker = (state.rows.workers || []).find((row) => row.name === state.logsWorker);
  return workerMatchesLogFilters(worker, logSearchFilters());
}

export function changeLogSearch(query) {
  state.logQuery = query;
  $("search").removeAttribute("aria-invalid");
  updateLogSearchHighlight();
  setLog(state.logText, { keepEnd: false });
  clearTimeout(shared.logSearchTimer);
  const filters = logSearchFilters();
  const serialized = JSON.stringify(filters);
  if (serialized === logStreamFilters && shared.logSocket) { shared.logSearchPending = false; return; }
  shared.logSearchPending = true;
  shared.logSearchTimer = setTimeout(async () => {
    try {
      const result = Object.keys(filters).length ? await request("log-filter-check?filters=" + encodeLogFilters(filters)) : { matching_workers: [] };
      if (serialized !== JSON.stringify(logSearchFilters())) return;
      logValidatedFilters = serialized;
      logMatchingWorkers = new Set(result.matching_workers);
      shared.logSearchPending = false;
      $("search").removeAttribute("aria-invalid");
      if (!state.follow) { setLog(state.logText, { keepEnd: false }); return; }
      shared.logRetryAt = 0;
      startLogsStream();
    } catch (error) {
      if (serialized !== JSON.stringify(logSearchFilters())) return;
      shared.logSearchPending = false;
      closeLogStream();
      $("search").setAttribute("aria-invalid", "true");
      $("search").title = "Invalid filter regex or search unavailable";
      liveIndicator("Invalid filter regex or search unavailable", "wait");
    }
  }, 400);
}

// Logs view: all jobs on all workers (like `rworker logs -f`), or one
// worker's or job's, with a line filter.
export function logsPath() {
  const view = state.redact ? "logs" : "raw-logs";
  if (!state.logsWorker) {
    const filters = logSearchFilters();
    if (!Object.keys(filters).length) return view;
    return view + "?filters=" + encodeLogFilters(filters);
  }
  return view + "/" + encodeURIComponent(state.logsWorker) + (state.logsJob ? "/" + encodeURIComponent(state.logsJob) : "");
}

function startLogsStream(reset = true) {
  closeLogStream();
  if (reset) setLog("");
  logStreamFilters = JSON.stringify(logSearchFilters());
  if (!logWorkerMatchesFilters()) liveIndicator("Worker does not match search", "wait");
  else if (state.follow) followLogs(logsPath());
  else liveIndicator("Paused");
}

function logsHash(worker, job) {
  return "#logs" + (worker ? "/" + encodeURIComponent(worker) + (job ? "/" + encodeURIComponent(job) : "") : "");
}

export function fillLogsPickers(root) {
  const [workerPicker, jobPicker] = root.querySelectorAll(".log-tools .dropdown");
  const workers = workerOptions(true);
  if (state.logsWorker && !workers.some((option) => option.value === state.logsWorker)) {
    workers.splice(1, 0, { value: state.logsWorker, label: state.logsWorker, mono: true, sub: "not live", icon: "archive" });
  }
  workerPicker.setOptions(workers);
  workerPicker.setValue(state.logsWorker);
  if (state.logsWorker) {
    const jobs = (state.logsJobs || []).map((job) => ({ worker: state.logsWorker, ...job }));
    if (state.logsJob && !jobs.some((job) => job.job === state.logsJob)) jobs.unshift({ worker: state.logsWorker, job: state.logsJob, state: "" });
    jobPicker.setOptions(jobOptions(jobs));
    jobPicker.setValue(state.logsJob);
  } else {
    // Without a worker: any job, grouped by worker; picking one picks both.
    const live = new Set((state.rows.workers || []).filter((row) => !row.retired).map((row) => row.name));
    const jobs = (state.rows.jobs || []).filter((job) => job.state !== "archived" || live.has(job.worker));
    jobPicker.setOptions(jobOptions(jobs, { withWorker: true, allLabel: "All jobs on all workers" }));
    jobPicker.setValue("");
  }
}

export function renderLogsView() {
  const results = $("results");
  const key = JSON.stringify([state.logsWorker, state.logsJob, state.redact]);
  const existing = results.querySelector(".logs-view");
  if (existing && state.logsKey === key) {
    fillLogsPickers(existing);
    return;
  }
  state.logsKey = key;
  if (state.logsWorker && !state.logsJobs) {
    request("jobs/" + encodeURIComponent(state.logsWorker)).then((jobs) => {
      state.logsJobs = jobs;
      const view = $("results").querySelector(".logs-view");
      if (view) fillLogsPickers(view);
    }).catch(() => {});
  }
  const container = el("div", "logs-view");
  const tools = el("div", "log-tools");
  const workerSelect = dropdown({ label: "Worker", searchPlaceholder: "Worker, topic, agent", onChange: (value) => { state.logsJobs = null; location.hash = logsHash(value); } });
  const jobSelect = dropdown({ label: "Job", searchPlaceholder: "Job or worker", onChange: (value) => {
    if (state.logsWorker) location.hash = logsHash(state.logsWorker, value);
    else if (value) {
      const [worker, ...job] = value.split("/");
      state.logsJobs = null;
      location.hash = logsHash(worker, job.join("/"));
    }
  } });
  const follow = button(state.follow ? "Following" : "Paused", () => setFollow(!state.follow), { cls: "btn sm follow" + (state.follow ? " on" : ""), ic: state.follow ? "pause" : "play", title: "Follow new output (F)" });
  follow.setAttribute("aria-pressed", String(state.follow));
  const toggle = (ic, title, on, change) => {
    const node = iconButton(ic, title, () => { change(); node.classList.toggle("on"); node.setAttribute("aria-pressed", String(node.classList.contains("on"))); }, "btn sm icon" + (on ? " on" : ""));
    node.setAttribute("aria-pressed", String(on));
    return node;
  };
  const frame = el("div", "log-frame" + (state.wrap ? " wrap" : ""));
  tools.append(workerSelect, jobSelect, el("span", "spacer"), follow,
    toggle("wrap", "Wrap long lines (W)", state.wrap, () => { state.wrap = !state.wrap; frame.classList.toggle("wrap", state.wrap); }),
    toggle("shield", "Redact secrets", state.redact, () => { state.redact = !state.redact; render(); }),
    iconButton("copy", "Copy shown log (last 256 KB)", () => copy(stripAnsi(state.logText)), "btn sm icon"),
    iconButton("download", "Download shown log (last 256 KB)", () => download(stripAnsi(state.logText), (state.logsWorker || "all-workers") + (state.logsJob ? "-" + state.logsJob : "") + "-tail.log"), "btn sm icon"),
    fullscreenButton(container));
  const pre = el("pre", null, "Connecting…");
  pre.tabIndex = 0;
  const jump = button("Jump to latest", () => { pre.scrollTop = pre.scrollHeight; if (!state.follow) setFollow(true); }, { cls: "btn sm jump", ic: "down" });
  jump.hidden = true;
  pre.addEventListener("scroll", () => { jump.hidden = pre.scrollHeight - pre.clientHeight - pre.scrollTop < 12; }, { passive: true });
  frame.append(el("span", "live", "Connecting…"), pre, jump);
  container.append(tools, frame);
  results.replaceChildren(container);
  fillLogsPickers(container);
  state.logText = "";
  startLogsStream();
}

export function closeLogStream() {
  const socket = shared.logSocket;
  shared.logSocket = undefined;
  shared.logRetryAt = 0;
  logBackoff = 2000;
  socket?.close();
}

// Log viewer
export function logRoot() {
  return state.view === "logs" && !state.selected ? $("results") : $("detail-output");
}

export function liveIndicator(text, tone = "") {
  const node = logRoot().querySelector(".live");
  if (!node) return;
  node.textContent = text;
  node.className = "live" + (tone ? " " + tone : "");
}

function logElements() {
  const output = logRoot();
  return { pre: output.querySelector(".log-frame pre"), jump: output.querySelector(".jump") };
}

let logHighlight = "";

function ansiInto(target, text, st) {
  const pattern = /\x1b\[([0-9;?]*)[ -/]*([@-~])|\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)|\x1b[^[\]]/g;
  let last = 0;
  const fragment = document.createDocumentFragment();
  // Mark the filter's matches inside each colored chunk.
  const appendMarked = (parent, chunk) => {
    if (!logHighlight) { parent.append(chunk); return; }
    const lower = chunk.toLowerCase();
    let index = 0;
    for (let at = lower.indexOf(logHighlight); at >= 0; at = lower.indexOf(logHighlight, index)) {
      if (at > index) parent.append(chunk.slice(index, at));
      parent.append(el("mark", null, chunk.slice(at, at + logHighlight.length)));
      index = at + logHighlight.length;
    }
    if (index < chunk.length) parent.append(chunk.slice(index));
  };
  const flush = (chunk) => {
    if (!chunk) return;
    if (st.prefixSpace) {
      st.prefixSpace = false;
      if (chunk.startsWith(" ")) {
        fragment.append(el("span", "log-prefix", " "));
        chunk = chunk.slice(1);
        if (!chunk) return;
      }
    }
    const isPrefix = st.lineStart !== false && st.bold && st.fg != null && /^[A-Za-z0-9_.-]+\/[A-Za-z0-9_.-]+$/.test(chunk);
    st.lineStart = chunk.endsWith("\n");
    if (isPrefix) st.prefixSpace = true;
    const cls = [st.bold ? "b" : "", st.dim ? "d" : "", st.italic ? "it" : "", st.underline ? "u" : "", st.fg != null ? "f" + st.fg : "", isPrefix ? "log-prefix" : ""].filter(Boolean).join(" ");
    if (!cls && !st.color) { appendMarked(fragment, chunk); return; }
    const span = document.createElement("span");
    if (cls) span.className = cls;
    if (st.color) span.style.color = st.color;
    appendMarked(span, chunk);
    fragment.append(span);
  };
  for (const match of text.matchAll(pattern)) {
    flush(text.slice(last, match.index));
    last = match.index + match[0].length;
    if (match[2] === "m") applySgr(st, match[1]);
  }
  flush(text.slice(last));
  target.append(fragment);
}

// Drops the first COUNT characters of the rendered log, whole nodes where
// possible, so a full window sheds old lines without a re-render.
function trimLogHead(pre, count) {
  while (count > 0) {
    let leaf = pre.firstChild;
    if (!leaf) return;
    while (leaf.firstChild) leaf = leaf.firstChild;
    if (leaf.nodeType === Node.TEXT_NODE && leaf.length > count) { leaf.deleteData(0, count); return; }
    if (leaf.nodeType === Node.TEXT_NODE) count -= leaf.length;
    while (leaf !== pre && leaf.parentNode !== pre && leaf.parentNode.childNodes.length === 1) leaf = leaf.parentNode;
    leaf.remove();
  }
}

// DELTA, when the text only slid (DROPPED characters gone from the front,
// the rest appended), lets a full window update in place.
export function setLog(text, { keepEnd = true, delta = null } = {}) {
  state.logText = text;
  const { pre, jump } = logElements();
  if (!pre) return;
  const atEnd = pre.scrollHeight - pre.clientHeight - pre.scrollTop < 12;
  const structured = state.view === "logs" && !state.selected ? parseLogSearch(state.logQuery) : null;
  const query = (structured ? structured.text : state.logQuery).toLowerCase();
  const pausedFilters = structured && !state.follow && !state.logsWorker ? structured.filters : {};
  // Hold back an escape sequence cut off at the end of a chunk.
  const safe = text.replace(/\x1b(\[[0-9;?]*[ -/]*)?$/, "");
  if (!safe) {
    pre.textContent = query ? "No lines match “" + state.logQuery + "”." : "No output yet.";
    pre.dataset.mode = "";
  } else if (query || Object.keys(pausedFilters).length) {
    const workers = new Map((state.rows.workers || []).map((row) => [row.name, row]));
    const lines = safe.split("\n").filter((line) => {
      const plain = stripAnsi(line);
      if (query && !plain.toLowerCase().includes(query)) return false;
      if (!Object.keys(pausedFilters).length) return true;
      const name = plain.match(/^([^/\s]+)\//)?.[1];
      return workerMatchesLogFilters(workers.get(name), pausedFilters);
    });
    pre.replaceChildren();
    logHighlight = query;
    if (lines.length) ansiInto(pre, lines.join("\n"), {});
    else pre.textContent = "No logs match “" + state.logQuery + "”.";
    logHighlight = "";
    pre.dataset.mode = "filter";
  } else if (pre.dataset.mode === "full" && safe.startsWith(state.logRendered)) {
    ansiInto(pre, safe.slice(state.logRendered.length), state.logSgr);
    state.logRendered = safe;
  } else if (pre.dataset.mode === "full" && delta && delta.dropped > 0 && delta.dropped <= state.logRendered.length
    && safe.startsWith(state.logRendered.slice(delta.dropped))) {
    const kept = state.logRendered.length - delta.dropped;
    trimLogHead(pre, delta.dropped);
    ansiInto(pre, safe.slice(kept), state.logSgr);
    state.logRendered = safe;
  } else {
    pre.replaceChildren();
    state.logSgr = {};
    ansiInto(pre, safe, state.logSgr);
    state.logRendered = safe;
    pre.dataset.mode = "full";
  }
  if (keepEnd && (atEnd || !pre.dataset.seen) && state.follow) pre.scrollTop = pre.scrollHeight;
  pre.dataset.seen = "1";
  if (jump) jump.hidden = pre.scrollHeight - pre.clientHeight - pre.scrollTop < 12;
}

export function renderLogTools() {
  const row = state.selected;
  const tools = $("detail-output").querySelector(".log-tools");
  if (!row || !tools) return;
  const picker = tools.querySelector(".dropdown");
  if (picker) {
    const jobs = [...(state.detailJobs || [])];
    if (state.job && !jobs.some((job) => job.job === state.job)) jobs.push({ job: state.job, state: "" });
    picker.setOptions(jobOptions(jobs));
    picker.setValue(state.job || "");
  }
}

// Full-window log: the tools and the log cover the console until toggled
// back (button or Esc). Kept across job switches and re-renders.
function fullscreenButton(target) {
  target.classList.toggle("log-fullscreen", Boolean(state.logFullscreen));
  const node = iconButton(state.logFullscreen ? "minimize" : "expand", state.logFullscreen ? "Exit full screen (Esc)" : "Full screen", () => {
    setLogFullscreen(!state.logFullscreen);
  }, "btn sm icon fullscreen" + (state.logFullscreen ? " on" : ""));
  node.setAttribute("aria-pressed", String(Boolean(state.logFullscreen)));
  return node;
}

export function setLogFullscreen(enabled) {
  state.logFullscreen = enabled;
  for (const target of document.querySelectorAll(".logs-view, #detail-output")) target.classList.toggle("log-fullscreen", enabled);
  for (const node of document.querySelectorAll(".log-tools .fullscreen")) {
    node.classList.toggle("on", enabled);
    node.setAttribute("aria-pressed", String(enabled));
    node.title = enabled ? "Exit full screen (Esc)" : "Full screen";
    node.setAttribute("aria-label", node.title);
    node.replaceChildren(icon(enabled ? "minimize" : "expand"));
  }
  document.body.classList.toggle("log-fullscreen-open", enabled);
}

export function buildLogPane(row) {
  const output = $("detail-output");
  const tools = el("div", "log-tools");
  const jobSelect = dropdown({ label: "Job", searchPlaceholder: "Job", onChange: (value) => select(row, value || null) });
  const live = el("span", "live", row.retired ? "Archived" : "Snapshot");
  const search = el("label", "search", icon("search"));
  const input = el("input");
  input.type = "search";
  input.placeholder = "Filter lines";
  input.value = state.logQuery;
  input.setAttribute("aria-label", "Filter log lines");
  let filterTimer;
  input.addEventListener("input", () => {
    state.logQuery = input.value;
    clearTimeout(filterTimer);
    filterTimer = setTimeout(() => setLog(state.logText, { keepEnd: false }), 150);
  });
  search.append(input);
  const toggle = (label, ic, on, change, title) => {
    const node = iconButton(ic, title, () => {
      change();
      node.classList.toggle("on");
      node.setAttribute("aria-pressed", String(node.classList.contains("on")));
    }, "btn sm icon" + (on ? " on" : ""));
    node.setAttribute("aria-pressed", String(on));
    return node;
  };
  tools.append(jobSelect, el("span", "spacer"), search);
  if (!row.retired) {
    const follow = button(state.follow ? "Following" : "Paused", () => setFollow(!state.follow), { cls: "btn sm follow" + (state.follow ? " on" : ""), ic: state.follow ? "pause" : "play", title: "Follow new output (F)" });
    follow.setAttribute("aria-pressed", String(state.follow));
    tools.append(follow);
  }
  tools.append(
    toggle("Wrap", "wrap", state.wrap, () => { state.wrap = !state.wrap; output.querySelector(".log-frame")?.classList.toggle("wrap", state.wrap); }, "Wrap long lines (W)"),
    toggle("Redact", "shield", state.redact, () => { state.redact = !state.redact; updateDetail(true); }, "Redact secrets"),
    iconButton("copy", "Copy shown log (last 256 KB)", () => copy(stripAnsi(state.logText)), "btn sm icon"),
    iconButton("download", "Download shown log (last 256 KB)", () => download(stripAnsi(state.logText), `${row.name}${state.job ? "-" + state.job : ""}-tail.log`), "btn sm icon"),
    fullscreenButton(output));
  const frame = el("div", "log-frame" + (state.wrap ? " wrap" : ""));
  const pre = el("pre", null, "Loading…");
  pre.tabIndex = 0;
  const jump = button("Jump to latest", () => { pre.scrollTop = pre.scrollHeight; if (!state.follow && !row.retired) setFollow(true); }, { cls: "btn sm jump", ic: "down" });
  jump.hidden = true;
  pre.addEventListener("scroll", () => { jump.hidden = pre.scrollHeight - pre.clientHeight - pre.scrollTop < 12; }, { passive: true });
  frame.append(live, pre, jump);
  output.replaceChildren(tools, frame);
  renderLogTools();
}

export function setFollow(enabled) {
  state.follow = enabled;
  const button = logRoot().querySelector(".follow");
  if (button) {
    button.classList.toggle("on", enabled);
    button.setAttribute("aria-pressed", String(enabled));
    button.replaceChildren(icon(enabled ? "pause" : "play"), el("span", null, enabled ? "Following" : "Paused"));
  }
  if (enabled) {
    if (state.view === "logs" && !state.selected) startLogsStream();
    else updateDetail(true);
  } else {
    closeLogStream();
    liveIndicator("Paused");
  }
}

export function followLogs(path) {
  if (shared.logSocket || Date.now() < shared.logRetryAt || (state.view === "logs" && !state.selected && (shared.logSearchPending || $("search").getAttribute("aria-invalid") === "true" || !logWorkerMatchesFilters()))) return;
  liveIndicator("Connecting…", "wait");
  const url = new URL("/v1/ui/follow/" + path, location.href);
  url.protocol = url.protocol === "https:" ? "wss:" : "ws:";
  const socket = new WebSocket(url);
  shared.logSocket = socket;
  socket.binaryType = "arraybuffer";
  const decoder = new TextDecoder();
  let buffer = "";
  let opened = false;
  shared.logSeen = Date.now();
  socket.onopen = () => { opened = true; shared.logSeen = Date.now(); if (state.token) socket.send(state.token); };
  socket.onmessage = ({data}) => {
    if (shared.logSocket !== socket) return;
    shared.logSeen = Date.now();
    logBackoff = 2000;
    let delta = null;
    if (typeof data === "string") {
      const message = JSON.parse(data);
      if (message.heartbeat) return;
      buffer = message.snapshot;
      liveIndicator("Cached");
    } else {
      const joined = buffer + decoder.decode(data, {stream: true});
      const dropped = Math.max(0, joined.length - 262144);
      buffer = joined.slice(dropped);
      delta = { dropped };
      liveIndicator("Live", "on");
    }
    setLog(buffer, { delta });
  };
  socket.onclose = (event) => {
    if (shared.logSocket !== socket) return;
    shared.logSocket = undefined;
    if (event.code === 4401) {
      lock();
      return;
    }
    if (event.code === 4000) {
      // The job finished: do not respawn `logs --follow` every few seconds.
      shared.logRetryAt = Date.now() + 30000;
      liveIndicator("Ended", "wait");
      return;
    }
    shared.logRetryAt = Date.now() + logBackoff;
    logBackoff = Math.min(logBackoff * 2, 30000);
    liveIndicator(opened ? "Reconnecting…" : "Unavailable, retrying…", "wait");
  };
}
