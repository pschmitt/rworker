const leaseWarningSeconds = 15 * 60;

// Glyphs from the bundled icon font (agents.woff2). Keep in sync with
// scripts/web-icon-font.sh, which builds the font from these.
const agentGlyphs = new Set(["\u{ec82}", "\u{ec81}", "\u{f02ad}", "\u{f06a9}", "\u{ec10}", "\u{ec1e}", "\u{ea85}", "\u{f313}", "\u{f0508}", "\u{f02a0}"]);

const agentAliases = new Map([["claude-code", "claude"], ["antigravity", "agy"]]);

// How agents look: [{id, kind, label, icon, color}] from the server, which
// has checked them (src/looks.rs); none when the looks are switched off.
let agentLooks = [];

export function setAgentLooks(looks) {
  agentLooks = Array.isArray(looks) ? looks : [];
}

// The look of an agent by its recorded name, else that of the agent it is a
// variant of; the same rule as Looks::find in src/looks.rs.
export function agentLook(agent) {
  const lower = String(agent || "").toLowerCase();
  const name = agentAliases.get(lower) || lower;
  const own = agentLooks.find((look) => look.id === name);
  if (own) return own;
  const [base] = agentLooks.filter((look) => name.startsWith(look.id + "-")).sort((a, b) => b.id.length - a.id.length);
  return base && { ...base, label: agent };
}

// The glyph for a look: the font has only the known ones, so another one from
// the settings gives way to that of the agent's kind.
export function agentGlyph(look) {
  if (agentGlyphs.has(look?.icon)) return look.icon;
  const kind = agentLooks.find((other) => other.id === look?.kind);
  return agentGlyphs.has(kind?.icon) ? kind.icon : "";
}

export const githubGlyph = "\u{f09b}";

export const gitlabGlyph = "\u{f296}";

export const ciProviders = { github: "GitHub Actions", gitlab: "GitLab CI" };

export const openstackGlyph = "\u{e856}";

const workerGlyphs = new Set(["\u{f1064}", "\u{f06a9}", "\u{f048b}", "\u{f0508}", "\u{f059f}", githubGlyph]);

export function isPool(row) {
  return Boolean(row.kind) && !["adhoc", "unknown"].includes(row.kind);
}

export function workerGlyph(row) {
  if (row.name?.startsWith("gha-")) return githubGlyph;
  if (row.provider === "gitlab" || row.name?.startsWith("glci-")) return gitlabGlyph;
  if (row.icon && workerGlyphs.has(row.icon)) return row.icon;
  if (row.kind === "adhoc") return "\u{f1064}";
  if (row.kind === "nixbot" || row.kind === "pool") return "\u{f06a9}";
  return "\u{f048b}";
}

// The style class of a worker's glyph CHAR: its provider, or pool or ad-hoc.
export function glyphClass(char, row) {
  return char === githubGlyph ? "github" : char === gitlabGlyph ? "gitlab" : isPool(row) ? "pool" : "adhoc";
}

export function profileGlyph(row) {
  if (row.provider === "github") return githubGlyph;
  if (row.provider === "gitlab") return gitlabGlyph;
  return openstackGlyph;
}

export function providerKey(row) {
  return Object.hasOwn(ciProviders, row.provider) ? row.provider : "openstack";
}

// Formatting
export function duration(seconds) {
  seconds = Math.max(0, Math.floor(seconds));
  if (seconds < 60) return "<1m";
  const minutes = Math.floor(seconds / 60);
  if (minutes < 60) return minutes + "m";
  const hours = Math.floor(minutes / 60);
  if (hours < 24) return hours + "h" + (minutes % 60 ? " " + (minutes % 60) + "m" : "");
  return Math.floor(hours / 24) + "d" + (hours % 24 ? " " + (hours % 24) + "h" : "");
}

export function timestamp(value) {
  return typeof value === "number" ? value : Date.parse(value) / 1000;
}

export function relative(value, now = Date.now() / 1000) {
  const seconds = now - timestamp(value);
  if (!Number.isFinite(seconds)) return "";
  if (seconds < 45) return "just now";
  return duration(seconds) + " ago";
}

export function clock(value) {
  if (!value) return "—";
  const date = new Date(typeof value === "number" ? value * 1000 : value);
  return Number.isNaN(date.valueOf()) ? "—" : date.toLocaleString();
}

export function timeOfDay(value) {
  const date = new Date(timestamp(value) * 1000);
  return Number.isNaN(date.valueOf()) ? "" : date.toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });
}

export function dayLabel(value) {
  const date = new Date(timestamp(value) * 1000);
  const today = new Date();
  const start = (d) => new Date(d.getFullYear(), d.getMonth(), d.getDate()).valueOf();
  const days = Math.round((start(today) - start(date)) / 864e5);
  if (days === 0) return "Today";
  if (days === 1) return "Yesterday";
  return date.toLocaleDateString([], { weekday: "long", day: "numeric", month: "long" });
}

export function leaseInfo(row, now) {
  if (row.retired) return { kind: "retired", text: "retired", long: "Retired", tone: "", pct: 0 };
  if (isPool(row) && row.pool_state) {
    const busy = row.pool_state === "busy";
    const idleFor = !busy && row.last_busy > 0 ? duration(now - row.last_busy) : "";
    return { kind: "pool", text: row.pool_state + (idleFor ? " " + idleFor : ""), long: busy ? "Busy" : "Idle" + (idleFor ? " for " + idleFor : ""), tone: busy ? "busy" : "idle", pct: 100 };
  }
  if (row.grace_until > now) {
    const left = row.grace_until - now;
    return { kind: "lease", text: "grace " + duration(left), long: "In its grace period, " + duration(left) + " left", tone: "urgent", pct: 100 };
  }
  if (row.expires_at > 0) {
    const left = row.expires_at - now;
    const created = timestamp(row.created_at);
    const total = Number.isFinite(created) ? row.expires_at - created : 0;
    const pct = total > 0 ? Math.min(100, Math.max(0, left / total * 100)) : 100;
    const tone = left < 0 ? "urgent" : left < leaseWarningSeconds ? "soon" : "";
    return {
      kind: "lease", pct, tone,
      text: left < 0 ? "overdue " + duration(-left) : duration(left) + " left",
      long: left < 0 ? "Overdue by " + duration(-left) : duration(left) + " left · expires " + timeOfDay(row.expires_at),
    };
  }
  return { kind: "none", text: "—", long: "No lease", tone: "", pct: 0 };
}

export function jobTone(value) {
  const key = String(value || "").toLowerCase();
  if (key === "running") return ["busy", "play"];
  // A registered log file: the job is live, its process is not ours to track.
  if (key === "registered") return ["busy", "activity"];
  if (key === "exit 0") return ["good", "check"];
  if (/^exit /.test(key) || /error|failed/.test(key)) return ["bad", "x"];
  if (key === "archived") return ["archived", "archive"];
  return ["", "clock"];
}

export function stripAnsi(value) {
  return value.replace(/\u001b\[[0-?]*[ -/]*[@-~]/g, "");
}

// Filters per view.
export const viewFilters = {
  workers: [["live", "Live"], ["pool", "Pools"], ["expiring", "Expiring"], ["retired", "Retired"]],
  jobs: [["active", "Active"], ["all", "All"]],
  logs: [],
  events: [["all", "All", "activity"], ["workers", "Workers", "server"], ["jobs", "Jobs", "jobs"], ["state", "State changes", "swap"], ["failures", "Failures", "alert"]],
  profiles: [],
};

export const filterTests = {
  workers: {
    live: (row) => !row.retired,
    pool: (row) => !row.retired && isPool(row),
    expiring: (row, now) => !row.retired && !(isPool(row) && row.pool_state) &&
      (row.grace_until > now || (row.expires_at > 0 && row.expires_at - now < leaseWarningSeconds)),
    retired: (row) => Boolean(row.retired),
  },
  jobs: {
    active: (row) => row.state !== "archived" && !String(row.state).startsWith("exit "),
    all: () => true,
  },
  events: {
    all: () => true,
    workers: (row) => String(row.kind ?? "").startsWith("worker-"),
    jobs: (row) => String(row.kind ?? "").startsWith("job-"),
    state: (row) => String(row.kind ?? "").endsWith("-state"),
    failures: (row) => /exit [1-9]|error|failed|failure/i.test(row.details || ""),
  },
};

// Row objects are replaced on every refresh, so the lowercase text of a row
// is computed once per row, not once per keystroke.
const searchText = new WeakMap();

export function searchMatch(row, search, cache = true) {
  if (!search) return true;
  if (!cache) return JSON.stringify(row).toLowerCase().includes(search);
  let text = searchText.get(row);
  if (text === undefined) {
    text = JSON.stringify(row).toLowerCase();
    searchText.set(row, text);
  }
  return text.includes(search);
}

export function workerKind(row) {
  return row.name.startsWith("gha-") ? "github" : row.provider === "gitlab" || row.name.startsWith("glci-") ? "gitlab" : isPool(row) ? (row.pool || row.kind) : row.kind || "";
}

const eventKinds = {
  "worker-added": ["add", "plus", "Created"], "worker-deleted": ["del", "minus", "Deleted"],
  "worker-state": ["chg", "swap", "Worker"], "job-added": ["job", "play", "Job started"], "job-state": ["job", "jobs", "Job"],
};

export function eventKind(row) {
  const kind = String(row.kind ?? "");
  return eventKinds[kind] || ["chg", "info", kind.replaceAll("-", " ") || "event"];
}

export function ramLabel(row) {
  return row.ram_gb != null ? row.ram_gb + " GB" : row.ram_mib == null ? "" : row.ram_mib % 1024 === 0 ? row.ram_mib / 1024 + " GiB" : row.ram_mib + " MiB";
}

export function diskLabel(row) {
  return row.disk_total_bytes != null ? `${(row.disk_total_bytes / 2 ** 30).toFixed(0)} GiB disk` : row.disk ? row.disk + " GiB disk" : "";
}

export function profileSpecs(row) {
  return [row.vcpus ? row.vcpus + " vCPU" : "", ramLabel(row), diskLabel(row)].filter(Boolean);
}

export function profileProvider(row) {
  return ciProviders[row.provider] || "OpenStack";
}

// Structured filters select workers like `logs -f`; remaining text filters lines.
export function parseLogSearch(query) {
  const filters = {};
  const tokens = [];
  const pattern = /(^|\s)(topic|agent-id|agent):(!?"(?:[^"\\]|\\.)*(?:"|$)|[^\s]*)/gi;
  let text = "", end = 0, match;
  while ((match = pattern.exec(query))) {
    const start = match.index + match[1].length;
    text += query.slice(end, start);
    const raw = match[3];
    const invertedQuote = raw.startsWith('!"');
    const quoted = invertedQuote ? raw.slice(1) : raw;
    const value = quoted.startsWith('"') ? (quoted.endsWith('"') && quoted.length > 1 ? (invertedQuote ? "!" : "") + quoted.slice(1, -1).replace(/\\(["\\])/g, "$1") : "") : raw;
    const key = match[2].toLowerCase().replace("-", "_");
    if (value) filters[key] = value;
    tokens.push({ start, keyEnd: start + match[2].length + 1, end: pattern.lastIndex });
    end = pattern.lastIndex;
  }
  return { filters, text: (text + query.slice(end)).replace(/\s+/g, " ").trim(), tokens };
}

const logSearchFields = [
  { key: "topic", label: "Worker topic", property: "topic" },
  { key: "agent", label: "Creating agent", property: "agent" },
  { key: "agent-id", label: "Agent ID", property: "agent_id" },
];

export function logSearchToken(query, caret) {
  let start = 0, end = query.length, quoted = false, escaped = false;
  for (let i = 0; i < query.length; i++) {
    const char = query[i];
    if (escaped) { escaped = false; continue; }
    if (quoted && char === "\\") { escaped = true; continue; }
    if (char === '"') { quoted = !quoted; continue; }
    if (!quoted && /\s/.test(char)) {
      if (i < caret) start = i + 1;
      else { end = i; break; }
    }
  }
  return { start, end, typed: query.slice(start, caret) };
}

export function logSearchSuggestions(query, caret, workers) {
  const token = logSearchToken(query, caret);
  const separator = token.typed.indexOf(":");
  if (separator < 0) {
    const typed = token.typed.toLowerCase();
    return logSearchFields.filter((field) => field.key.startsWith(typed))
      .map((field) => ({ ...token, insert: field.key + ":", label: field.key + ":", hint: field.label, isField: true }));
  }
  const field = logSearchFields.find((entry) => entry.key === token.typed.slice(0, separator).toLowerCase());
  if (!field) return [];
  let typed = token.typed.slice(separator + 1);
  if (typed.startsWith('"')) typed = typed.slice(1);
  const exclude = typed.startsWith("!");
  if (exclude) typed = typed.slice(1);
  if (typed.startsWith('"')) typed = typed.slice(1);
  typed = typed.toLowerCase();
  const values = [...new Set(workers.map((worker) => worker[field.property]).filter((value) => typeof value === "string" && value.trim()))];
  return values.filter((value) => value.toLowerCase().includes(typed)).sort((a, b) => a.localeCompare(b)).slice(0, 8).map((value) => {
    let escaped = value.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
    if (escaped.startsWith("!")) escaped = "\\x21" + escaped.slice(1);
    const pattern = (exclude ? "!" : "") + escaped;
    const encoded = /[\s"\\]/.test(pattern) ? JSON.stringify(pattern) : pattern;
    return { ...token, insert: field.key + ":" + encoded, label: value, hint: field.label, isField: false };
  });
}

export function encodeLogFilters(filters) {
  const bytes = new TextEncoder().encode(JSON.stringify(filters));
  return btoa(String.fromCharCode(...bytes)).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
}

// ANSI colors in logs (job prefixes from jobs.sh, compiler output): SGR
// codes become spans, every other escape sequence is dropped.
const ansiPalette = 16;

function ansi256(n) {
  if (n < 16) return null;
  if (n >= 232) { const v = 8 + (n - 232) * 10; return `rgb(${v},${v},${v})`; }
  const i = n - 16;
  const level = (x) => (x ? 55 + x * 40 : 0);
  return `rgb(${level(Math.floor(i / 36))},${level(Math.floor(i / 6) % 6)},${level(i % 6)})`;
}

export function applySgr(st, params) {
  const codes = params === "" ? [0] : params.split(";").map((value) => Number(value) || 0);
  for (let i = 0; i < codes.length; i++) {
    const code = codes[i];
    if (code === 0) { st.bold = st.dim = st.italic = st.underline = false; st.fg = null; st.color = null; }
    else if (code === 1) st.bold = true;
    else if (code === 2) st.dim = true;
    else if (code === 3) st.italic = true;
    else if (code === 4) st.underline = true;
    else if (code === 22) st.bold = st.dim = false;
    else if (code === 23) st.italic = false;
    else if (code === 24) st.underline = false;
    else if (code >= 30 && code <= 37) { st.fg = code - 30; st.color = null; }
    else if (code >= 90 && code <= 97) { st.fg = code - 90 + 8; st.color = null; }
    else if (code === 39) { st.fg = null; st.color = null; }
    else if (code === 38 || code === 48) {
      const mode = codes[i + 1];
      if (mode === 5) {
        if (code === 38) {
          const n = codes[i + 2];
          if (n < ansiPalette) { st.fg = n; st.color = null; } else { st.fg = null; st.color = ansi256(n); }
        }
        i += 2;
      } else if (mode === 2) {
        if (code === 38) { st.fg = null; st.color = `rgb(${codes[i + 2] || 0},${codes[i + 3] || 0},${codes[i + 4] || 0})`; }
        i += 4;
      }
    }
  }
}

export function flattenDetails(data, prefix = "", out = []) {
  for (const [key, value] of Object.entries(data || {})) {
    if (key === "metadata" || value == null || value === "" || (Array.isArray(value) && !value.length)) continue;
    const name = prefix + key;
    if (typeof value === "object" && !Array.isArray(value)) flattenDetails(value, name + ".", out);
    else out.push([name, value]);
  }
  return out;
}

export const detailOrder = ["name", "status", "profile", "flavor", "owner", "agent", "agent_id", "topic", "ip", "ips.netbird", "ips.tailscale", "created_at", "expires_at", "grace_until", "max_lifetime_end", "niks3_token_expires_at", "image_name", "image_id", "availability_zone", "host_key", "run_url", "job_url"];

export const timeFields = new Set(["created_at", "expires_at", "grace_until", "max_lifetime_end", "niks3_token_expires_at", "last_busy", "last_active", "last_seen"]);

export const detailLabels = { ip: "IP", "ips.netbird": "NetBird IP", "ips.tailscale": "Tailscale IP", agent_id: "Agent ID", run_url: "GitHub run", job_url: "GitHub job", niks3_token_expires_at: "Cache token expires", max_lifetime_end: "Maximum lifetime", availability_zone: "Zone", host_key: "Host key", image_id: "Image ID", image_name: "Image" };

export function ttlSeconds(value) {
  const match = /^(?:(\d+)h)?(?:(\d+)m)?$/.exec(value || "");
  if (!match || (!match[1] && !match[2])) return null;
  return (Number(match[1] || 0) * 60 + Number(match[2] || 0)) * 60;
}

export function whenLabel(seconds) {
  const date = new Date(seconds * 1000);
  const day = dayLabel(seconds);
  const time = date.toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });
  return (day === "Today" ? "today" : day === "Yesterday" ? "yesterday" : Math.round((seconds - Date.now() / 1000) / 3600) < 36 ? "tomorrow" : date.toLocaleDateString([], { weekday: "short", day: "numeric", month: "short" })) + " at " + time;
}

// ROWS ordered by VALUE(row) (a copy, the sort is stable). Numbers compare
// as numbers, everything else as text with numbers in order ("w2" < "w10");
// empty values go last whichever way the order runs.
export function sortRows(rows, value, desc = false) {
  const empty = (v) => v === "" || v == null || v === Infinity;
  return rows.slice().sort((a, b) => {
    const left = value(a);
    const right = value(b);
    if (empty(left) || empty(right)) return empty(left) - empty(right);
    const order = typeof left === "number" ? left - right : String(left).localeCompare(String(right), undefined, { numeric: true, sensitivity: "base" });
    return desc ? -order : order;
  });
}
