import { rowCache, shared, state, tableCache, views } from "./modules/state.js";
import { $, closeMenu, connection, narrow } from "./modules/dom.js";
import { detailViews, render, workerFor } from "./modules/views.js";
import { detailPanel, openWorker, setupSplitter, updateDetail } from "./modules/detail.js";
import { changeLogSearch, chooseLogSuggestion, closeLogStream, closeLogSuggestions, followLogs, logsPath, placeLogSuggestions, setLogFullscreen, showLogSuggestions, updateLogSearchHighlight } from "./modules/logs.js";
import { creates, form } from "./modules/forms.js";
import { applyPrefs, openPalette, openSettings, toggleRail } from "./modules/palette.js";
import { closeTerminal, terminalLive } from "./modules/term.js";
import { followInventory, loadBackground, refresh, refreshJobs, request } from "./modules/net.js";

export function lock() {
  closeLogStream();
  for (const dialog of document.querySelectorAll("dialog[open]")) dialog.close();
  closeMenu();
  state.authenticated = false;
  state.token = "";
  shared.workersCache = null;
  try { sessionStorage.removeItem("rworker.operator"); } catch { /* Storage disabled. */ }
  state.rows = {};
  state.selected = null;
  rowCache.clear();
  tableCache.clear();
  state.logText = "";
  state.logRendered = "";
  state.logSgr = {};
  state.detailJobs = null;
  state.logsJobs = null;
  shared.eventCursor = null;
  clearTimeout(shared.createPoll);
  for (const tracked of creates.values()) tracked.toast?.close();
  creates.clear();
  shared.lastRenderKey = "";
  shared.detailRequest++;
  shared.stream?.close();
  shared.stream = undefined;
  shared.streamLive = false;
  $("console").hidden = true;
  $("toolbar").hidden = true;
  $("login").hidden = false;
  $("lock").hidden = true;
  $("sign-out").hidden = true;
  $("create").hidden = true;
  $("fab").hidden = true;
  $("results").replaceChildren();
  $("detail-output").replaceChildren();
  $("session-detail").textContent = "";
  connection("Locked");
}

// Routing: #workers, #workers/NAME, #workers/NAME/JOB, #jobs, #events, #profiles.
function navigate() {
  // The installed app's "New worker" shortcut opens #new.
  if (location.hash === "#new") {
    history.replaceState(null, "", "#workers");
    if (state.authenticated) setTimeout(() => form("create"));
    else state.pendingCreate = true;
  }
  const [requested, worker, job] = location.hash.slice(1).split("/");
  const view = Object.hasOwn(views, requested) ? requested : "workers";
  if (view !== state.view) {
    closeLogSuggestions();
    if (state.logFullscreen) setLogFullscreen(false);
    state.limit = 200;
    $("search").value = "";
    state.logQuery = "";
    clearTimeout(shared.logSearchTimer);
    shared.logSearchPending = false;
    syncSearchOpen();
  }
  state.view = view;
  document.querySelectorAll("[data-view]").forEach((link) => {
    if (link.dataset.view === state.view) link.setAttribute("aria-current", "page");
    else link.removeAttribute("aria-current");
  });
  $("search").placeholder = { workers: "Filter workers", jobs: "Filter jobs", logs: "Search logs · topic: agent: agent-id:", events: "Filter events", profiles: "Filter profiles" }[view];
  updateLogSearchHighlight();
  if (view === "logs") {
    state.logsWorker = worker ? decodeURIComponent(worker) : "";
    state.logsJob = worker && job ? decodeURIComponent(job) : "";
    updateLogSearchHighlight();
  }
  if (state.authenticated && detailViews.has(view) && worker) {
    openWorker(workerFor(decodeURIComponent(worker)), job ? decodeURIComponent(job) : null);
  } else {
    state.selected = null;
    state.job = null;
    detailPanel();
  }
  shared.lastRenderKey = "";
  render();
  refresh();
}

async function openConsole(token = "", automatic = false) {
  state.token = token;
  try {
    const session = await request("session");
    state.authenticated = true;
    if (token) {
      try { sessionStorage.setItem("rworker.operator", token); } catch { /* Storage disabled. */ }
    }
    $("login").hidden = true;
    $("login-error").hidden = true;
    $("console").hidden = false;
    $("toolbar").hidden = false;
    $("lock").hidden = !token;
    $("session-detail").textContent = token ? "Operator token" : "Signed in";
    if (!token && session?.signOutUrl?.startsWith("https://")) {
      $("sign-out").href = session.signOutUrl;
      $("sign-out").hidden = false;
    }
    navigate();
    followInventory();
    loadBackground();
    if (state.pendingCreate) {
      state.pendingCreate = false;
      form("create");
    }
  } catch (error) {
    lock();
    if (!automatic || error.message !== "Enter the console access token.") {
      $("login-error").textContent = error.message;
      $("login-error").hidden = false;
    }
  }
}

$("unlock").addEventListener("submit", (event) => {
  event.preventDefault();
  const token = $("token").value.trim();
  $("token").value = "";
  if (token) openConsole(token);
});

$("lock").addEventListener("click", () => lock());

$("create").addEventListener("click", () => form("create"));

$("fab").addEventListener("click", () => form("create"));

$("back").addEventListener("click", () => { location.hash = state.view; });

$("palette-open").addEventListener("click", openPalette);

$("settings-open").addEventListener("click", openSettings);

$("rail-toggle").addEventListener("click", toggleRail);

applyPrefs();

$("settings-mobile").addEventListener("click", openSettings);

$("settings-close").addEventListener("click", () => $("settings").close());

$("keys-close").addEventListener("click", () => $("keys").close());

$("terminal-close").addEventListener("click", closeTerminal);

$("terminal-dialog").addEventListener("cancel", (event) => {
  // Esc: keep a live session unless the user confirms.
  if (terminalLive()) { event.preventDefault(); closeTerminal(); }
});

$("profile-close").addEventListener("click", () => $("profile-dialog").close());

$("event-close").addEventListener("click", () => $("event-dialog").close());

$("cancel").addEventListener("click", () => $("dialog").close());

$("dismiss").addEventListener("click", () => $("dialog").close());

// Phones show the search as an icon until it is used.
function syncSearchOpen() {
  const input = $("search");
  $("toolbar").classList.toggle("search-open", document.activeElement === input || input.value !== "");
}

$("search").addEventListener("focus", () => { syncSearchOpen(); shared.logSearchDismissed = false; showLogSuggestions(); });

$("search").addEventListener("blur", () => { syncSearchOpen(); closeLogSuggestions(); });

$("search").addEventListener("click", () => { shared.logSearchDismissed = false; showLogSuggestions(); });

$("search").addEventListener("keydown", (event) => {
  if (!shared.logSearchOptions.length) return;
  if (event.key === "ArrowDown" || event.key === "ArrowUp") {
    event.preventDefault();
    shared.logSearchOptionIndex = (shared.logSearchOptionIndex + (event.key === "ArrowDown" ? 1 : -1) + shared.logSearchOptions.length) % shared.logSearchOptions.length;
    showLogSuggestions();
  } else if (event.key === "Enter" || event.key === "Tab") {
    event.preventDefault();
    chooseLogSuggestion(shared.logSearchOptionIndex);
  } else if (event.key === "Escape") {
    event.preventDefault();
    shared.logSearchDismissed = true;
    closeLogSuggestions();
  }
});

$("search").addEventListener("keyup", (event) => {
  if (["ArrowLeft", "ArrowRight", "Home", "End"].includes(event.key)) { shared.logSearchDismissed = false; showLogSuggestions(); }
});

window.addEventListener("resize", () => { const panel = $("log-search-suggestions"); if (panel) placeLogSuggestions(panel); });

$("search").addEventListener("scroll", updateLogSearchHighlight, { passive: true });

let searchTimer;

$("search").addEventListener("input", (event) => {
  if (state.view === "logs" && !state.selected) {
    if (event.isTrusted) shared.logSearchDismissed = false;
    changeLogSearch($("search").value);
    if (!shared.logSearchDismissed) { shared.logSearchOptionIndex = 0; showLogSuggestions(); }
    return;
  }
  state.limit = 200;
  clearTimeout(searchTimer);
  searchTimer = setTimeout(render, 150);
});

for (const dialog of document.querySelectorAll("dialog:not(#terminal-dialog)")) {
  dialog.addEventListener("click", (event) => { if (event.target === dialog) dialog.close(); });
}

narrow.addEventListener("change", () => { detailPanel(); shared.lastRenderKey = ""; render(); });

window.addEventListener("hashchange", navigate);

// Workers follow the update socket. This timer keeps relative times current
// and polls only as a fallback while the socket is down.
setInterval(() => {
  if (!state.authenticated || document.hidden) return;
  if (state.view !== "profiles" && !shared.streamLive) refresh();
  else render();
}, 5000);

setInterval(() => { if (!document.hidden) refreshJobs(); }, 60000);

setInterval(() => {
  if (!state.authenticated || document.hidden || !state.follow || shared.logSocket) return;
  if (state.selected && state.tab === "logs" && !state.selected.retired) updateDetail();
  else if (state.view === "logs" && !state.selected && Date.now() >= shared.logRetryAt) followLogs(logsPath());
}, 2500);

$("toolbar").hidden = true;

setupSplitter();

if ("serviceWorker" in navigator) navigator.serviceWorker.register("/assets/sw.js", { scope: "/" }).catch(() => {});

navigate();

let savedToken = "";

try { savedToken = sessionStorage.getItem("rworker.operator") || ""; } catch { /* Storage disabled. */ }

openConsole(savedToken, true);
