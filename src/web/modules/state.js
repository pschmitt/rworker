import { RowCache } from "./rowcache.js";

// Mutable values shared between modules. Module bindings cannot be
// reassigned by an importer, so they live on one object.
export const shared = {
  stream: undefined,
  // True while the update socket is open: only then is polling unnecessary.
  streamLive: false,
  logSeen: 0,
  // The last workers answer and its ETag, for If-None-Match.
  workersCache: null,
  logSocket: undefined,
  logRetryAt: 0,
  logSearchTimer: undefined,
  logSearchPending: false,
  detailRequest: 0,
  detailLoading: false,
  currentAction: undefined,
  lastRenderKey: "",
  lastHeadKey: "",
  // Event toasts: new events since the last look, in the bottom right corner.
  // The first fetch only sets the cursor, so a reload shows nothing old.
  eventCursor: null,
  logSearchOptions: [],
  logSearchOptionIndex: 0,
  logSearchDismissed: false,
  // Menus: a popover on desktop, a bottom sheet on phones (CSS).
  menuState: undefined,
  createPoll: undefined,
};

export const views = { workers: "Workers", jobs: "Jobs", logs: "Logs", profiles: "Profiles", events: "Events" };

// Preferences: layout (split view or cards), theme and density, kept per browser.
export const prefChoices = { layout: ["split", "cards", "console"], theme: ["system", "dark", "light"], density: ["comfortable", "compact"], rail: ["expanded", "collapsed"], shortcuts: ["on", "off"] };

export const prefs = { layout: "split", theme: "system", density: "comfortable", rail: "expanded", shortcuts: "on" };

try { Object.assign(prefs, JSON.parse(localStorage.getItem("rworker.prefs") || "{}")); } catch { /* Storage disabled. */ }

for (const [key, choices] of Object.entries(prefChoices)) if (!choices.includes(prefs[key])) prefs[key] = choices[0];

export const state = {
  token: "", authenticated: false, view: "workers", rows: {}, selected: null, job: null, tab: "logs",
  filters: { workers: "live", jobs: "active", events: "all" }, sort: "newest", tableSort: null,
  redact: true, follow: true, wrap: true, logQuery: "", logText: "", logRendered: "", logSgr: {}, limit: 200,
  detailJobs: null, raw: false, dismissed: new Set(), order: [],
  logsWorker: "", logsJob: "", logsJobs: null, logsKey: "",
};

export const rowCache = new RowCache();

export const tableCache = new RowCache();
