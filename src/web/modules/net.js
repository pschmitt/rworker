import { shared, state } from "./state.js";
import { $, connection, fail, toast } from "./dom.js";
import { eventKind } from "./format.js";
import { detailViews, eventDetails, pruneRowCaches, render, renderNav, select, sourceWorker, workerFor } from "./views.js";
import { detailPanel, loadDetailJobs, renderDetailHead, updateDetail } from "./detail.js";
import { fillLogsPickers } from "./logs.js";
import { followCreates } from "./forms.js";
import { lock } from "../app.js";
import { actionsFor, firstBackoffMs, isSilent, nextBackoff, parseMessage, resyncActions } from "./channel.js";

// When a socket last delivered anything, heartbeats included. Browsers cannot
// see ping frames, so the servers send a message at least every 20 s and a
// socket silent for 60 s is treated as dead.
let streamSeen = 0;

let inventoryBackoff = firstBackoffMs;

let loading = false;

let refreshAgain = false;

let lastSearchView = "";

/** Sends the browser to the sign-in, back to this page afterwards. Returns
 * false when it just did, so a session the server keeps refusing cannot loop. */
function signIn(login) {
  const now = Date.now();
  let last = 0;
  try { last = Number(sessionStorage.getItem("rworker.signin")) || 0; } catch { /* Storage disabled. */ }
  if (now - last < 15000) return false;
  try { sessionStorage.setItem("rworker.signin", String(now)); } catch { /* Storage disabled. */ }
  location.assign(login + "?return=" + encodeURIComponent(location.pathname + location.search));
  return true;
}

export async function request(path, data) {
  const access = state.token;
  // A hung controller must not leave `loading` set forever. Mutations run
  // real commands (up to 45 s on the controller) and get longer.
  const abort = new AbortController();
  const timer = setTimeout(() => abort.abort(), data ? 90000 : 45000);
  const cached = path === "workers" && shared.workersCache?.access === access ? shared.workersCache : null;
  let response;
  try {
    response = await fetch("/v1/ui/" + path, {
      method: data ? "POST" : "GET",
      headers: {
        ...(access ? { Authorization: "Bearer " + access } : {}),
        ...(cached ? { "If-None-Match": cached.tag } : {}),
        ...(data ? { "Content-Type": "application/json" } : {}),
      },
      body: data ? JSON.stringify(data) : undefined,
      cache: "no-store",
      redirect: "manual",
      signal: abort.signal,
    });
  } catch (error) {
    if (error.name === "AbortError") throw new Error("The controller did not respond in time.");
    throw error;
  } finally {
    clearTimeout(timer);
  }
  if (response.type === "opaqueredirect") {
    throw new Error("Your sign-in session expired. Reload to sign in again.");
  }
  if (response.status === 401) {
    // With built-in sign-in the controller names the login route: go there
    // instead of asking for a token.
    const body = await response.json().catch(() => ({}));
    if (typeof body.login === "string" && signIn(body.login)) throw new Error("Redirecting to sign-in\u2026");
    if (state.token === access) lock();
    throw new Error(body.login ? "Sign-in did not complete. Reload to try again." : "Enter the console access token.");
  }
  if (response.status === 304 && cached) {
    state.inventoryStale = cached.stale;
    return cached.data;
  }
  const payload = await response.json().catch(() => ({}));
  if (!response.ok) {
    const failure = new Error(payload.error || "The controller did not respond.");
    failure.status = response.status;
    throw failure;
  }
  if (path === "workers") {
    state.inventoryStale = Boolean(payload.stale);
    const tag = response.headers.get("ETag");
    shared.workersCache = tag ? { tag, access, data: payload.data, stale: state.inventoryStale } : null;
  }
  return payload.data;
}

let eventPoll;

function pollEvents() {
  clearTimeout(eventPoll);
  eventPoll = setTimeout(async () => {
    if (!state.authenticated) return;
    let rows;
    try { rows = await request("events"); } catch { return; }
    if (!Array.isArray(rows)) return;
    if (state.view === "events") { state.rows.events = rows; render(); }
    const latest = rows.reduce((max, row) => Math.max(max, row.id || 0), 0);
    if (shared.eventCursor === null) { shared.eventCursor = latest; return; }
    const fresh = rows.filter((row) => row.id > shared.eventCursor).sort((a, b) => a.id - b.id);
    shared.eventCursor = Math.max(shared.eventCursor, latest);
    for (const row of fresh.slice(-3)) toastEvent(row);
    if (fresh.length > 3) toast((fresh.length - 3) + " more events", { tone: "info", actions: [{ label: "Events", run: () => { location.hash = "events"; } }] });
  }, 1500);
}

function toastEvent(row) {
  const [, , verb] = eventKind(row);
  const details = eventDetails(row.details).map((part) => (typeof part === "string" ? part : part.textContent)).join("").replace(/^ · /, "");
  const meta = [row.profile, row.topic].filter(Boolean).join(" · ");
  const [worker, job] = String(row.target).split("/");
  const failed = /^exit [1-9]/.test(details) || / → exit [1-9]/.test(details);
  toast(verb + " " + row.target + (details ? " · " + details : ""), {
    tone: failed ? "error" : "info",
    detail: meta || undefined,
    timeout: failed ? 9000 : 6000,
    actions: row.kind === "worker-deleted" ? [] : [{ label: "Open", run: () => select(workerFor(worker), job) }],
  });
}

export async function refresh(manual = false) {
  if (!state.authenticated) return;
  // A message that arrives mid-fetch must not be lost: fetch again after.
  if (loading) { refreshAgain = true; return; }
  loading = true;
  const view = state.view;
  const access = state.token;
  try {
    if (view === "logs") {
      state.rows.workers = await request("workers");
      if (state.logsWorker) state.logsJobs = await request("jobs/" + encodeURIComponent(state.logsWorker)).catch(() => state.logsJobs);
      else state.rows.jobs = await request("jobs").catch(() => state.rows.jobs);
      connection("Live", "online");
      if (state.view === "logs") render();
      return;
    }
    const data = await request(view);
    if (state.token !== access) return;
    state.rows[view] = Array.isArray(data) ? data : [];
    if (view === "workers") pruneRowCaches();
    // The Jobs view offers SSH, extend and delete per worker, so it needs
    // fresh workers, not whatever was loaded last.
    if (view !== "workers" && (!state.rows.workers || view === "jobs")) {
      state.rows.workers = await request("workers");
    }
    const stale = state.inventoryStale && view === "workers";
    // Without the event channel nothing refreshes the list by itself.
    if (!shared.streamLive) connection("Reconnecting\u2026", "stale");
    else connection(stale ? "Cached inventory" : "Live", stale ? "stale" : "online");
    if (state.selected && detailViews.has(view)) {
      const current = sourceWorker(state.selected.name);
      if (current) {
        const retired = Boolean(current.retired) !== Boolean(state.selected.retired);
        state.selected = current;
        if (retired) {
          state.follow = !current.retired;
          detailPanel();
          updateDetail(true);
        } else renderDetailHead();
      }
    }
    if (view === state.view) render();
  } catch (error) {
    if (state.authenticated) connection("Disconnected", "error");
    if (manual || !state.rows[view]) fail(error.message);
  } finally {
    loading = false;
    if (state.authenticated && (state.view !== view || refreshAgain)) { refreshAgain = false; refresh(); }
  }
}

export async function loadBackground() {
  pollEvents();
  followCreates(true);
  try { state.rows.profiles = await request("profiles"); } catch { /* Shown when the view is opened. */ }
  try { state.rows.jobs = await request("jobs"); } catch { /* Shown when the view is opened. */ }
  shared.lastRenderKey = "";
  render();
  if (state.selected) renderDetailHead();
}

// The console's one event channel: a single WebSocket of typed messages
// (see channel.js) that replaces the old timers and polling. Whatever
// happened while it was down is caught up with the ETagged endpoints when it
// reconnects.
function resync(actions) {
  for (const action of actions) {
    if (action === "workers") refresh();
    else if (action === "jobs") refreshJobs();
    else if (action === "events") pollEvents();
    else if (action === "creates") followCreates(true);
  }
}

export function followInventory() {
  if (!state.authenticated || shared.stream) return;
  const url = new URL("/v1/ui/updates", location.href);
  url.protocol = url.protocol === "https:" ? "wss:" : "ws:";
  const socket = new WebSocket(url);
  shared.stream = socket;
  streamSeen = Date.now();
  socket.onopen = () => {
    if (state.token) socket.send(state.token);
    shared.streamLive = true;
    streamSeen = Date.now();
    resync(resyncActions(state.view));
  };
  socket.onmessage = ({data}) => {
    streamSeen = Date.now();
    inventoryBackoff = firstBackoffMs;
    resync(actionsFor(parseMessage(data), state.view));
  };
  socket.onclose = (event) => {
    if (shared.stream !== socket) return;
    shared.stream = undefined;
    shared.streamLive = false;
    if (event.code === 4401) {
      lock();
      return;
    }
    if (state.authenticated) connection("Reconnecting\u2026", "stale");
    setTimeout(followInventory, inventoryBackoff);
    inventoryBackoff = nextBackoff(inventoryBackoff);
  };
}

// Reconnects, with the sockets' usual backoff, when a socket has gone silent
// (a half-open connection never reports a close).
function dropIfSilent(socket, seen) {
  if (!socket || !isSilent(Date.now(), seen)) return;
  const handler = socket.onclose;
  socket.onopen = socket.onmessage = socket.onerror = socket.onclose = null;
  socket.close();
  handler?.call(socket, { code: 1006 });
}

setInterval(() => {
  dropIfSilent(shared.stream, streamSeen);
  dropIfSilent(shared.logSocket, shared.logSeen);
}, 10000);

// Job lists follow the "jobs" messages of the event channel.
let refreshingJobs = false;

export async function refreshJobs() {
  if (!state.authenticated || refreshingJobs) return;
  refreshingJobs = true;
  try {
    state.rows.jobs = await request("jobs");
    renderNav(Date.now() / 1000);
    if (state.view === "jobs") render();
    if (state.view === "logs" && !state.selected) {
      if (state.logsWorker) state.logsJobs = await request("jobs/" + encodeURIComponent(state.logsWorker));
      const view = $("results").querySelector(".logs-view");
      if (view) fillLogsPickers(view);
    }
  } catch { /* Shown when the Jobs page is opened. */ } finally { refreshingJobs = false; }
  if (state.selected) loadDetailJobs(state.selected);
}
