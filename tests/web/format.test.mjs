// Unit tests for the console's pure functions. Run: node --test tests/web/
import assert from "node:assert/strict";
import test from "node:test";

import {
  agentGlyph,
  agentLook,
  applySgr,
  dayLabel,
  duration,
  encodeLogFilters,
  filterTests,
  flattenDetails,
  glyphClass,
  isPool,
  jobTone,
  leaseInfo,
  logSearchSuggestions,
  logSearchToken,
  parseLogSearch,
  profileSpecs,
  relative,
  searchMatch,
  setAgentLooks,
  sortRows,
  stripAnsi,
  timestamp,
  ttlSeconds,
  workerKind,
} from "../../src/web/modules/format.js";

test("agents look as the server says, variants like their agent", () => {
  setAgentLooks([
    { id: "claude", kind: "claude", label: "Claude", icon: "\u{ec82}", color: "#d97757" },
    { id: "claude-team", kind: "claude", label: "Claude Team", icon: "\u{f0ad}", color: "#af87ff" },
  ]);
  assert.equal(agentLook("claude-team").color, "#af87ff");
  // Not in the console's font: the glyph of its kind
  assert.equal(agentGlyph(agentLook("claude-team")), "\u{ec82}");
  assert.deepEqual([agentLook("claude-lab").color, agentLook("claude-lab").label], ["#d97757", "claude-lab"]);
  assert.equal(agentLook("claude-code").id, "claude");
  assert.equal(agentLook("claudette"), undefined);
  assert.equal(agentGlyph(undefined), "");
  setAgentLooks([]);
  assert.equal(agentLook("claude"), undefined);
  setAgentLooks(undefined);
  assert.equal(agentLook("claude"), undefined);
});

test("duration shortens seconds to the two largest units", () => {
  assert.equal(duration(10), "<1m");
  assert.equal(duration(59), "<1m");
  assert.equal(duration(60), "1m");
  assert.equal(duration(3600), "1h");
  assert.equal(duration(5400), "1h 30m");
  assert.equal(duration(86400), "1d");
  assert.equal(duration(90000), "1d 1h");
  assert.equal(duration(-5), "<1m");
});

test("timestamp takes epoch seconds or an ISO date", () => {
  assert.equal(timestamp(1700000000), 1700000000);
  assert.equal(timestamp("2023-11-14T22:13:20Z"), 1700000000);
  assert.ok(Number.isNaN(timestamp("nonsense")));
});

test("relative says how long ago", () => {
  const now = 1700000000;
  assert.equal(relative(now - 10, now), "just now");
  assert.equal(relative(now - 7200, now), "2h ago");
  assert.equal(relative("nonsense", now), "");
});

test("dayLabel names today and yesterday", () => {
  const now = Date.now() / 1000;
  assert.equal(dayLabel(now), "Today");
  assert.equal(dayLabel(now - 86400), "Yesterday");
});

test("ttlSeconds parses lifetimes like the server", () => {
  assert.equal(ttlSeconds("2h"), 7200);
  assert.equal(ttlSeconds("90m"), 5400);
  assert.equal(ttlSeconds("1h30m"), 5400);
  assert.equal(ttlSeconds(""), null);
  assert.equal(ttlSeconds("h"), null);
  assert.equal(ttlSeconds("2d"), null);
});

test("leaseInfo describes retired, pool and leased workers", () => {
  const now = 1000000;
  assert.equal(leaseInfo({ retired: true }, now).kind, "retired");
  const pool = leaseInfo({ kind: "pool", pool_state: "busy" }, now);
  assert.deepEqual([pool.kind, pool.tone, pool.long], ["pool", "busy", "Busy"]);
  const soon = leaseInfo({ expires_at: now + 600, created_at: now - 3000 }, now);
  assert.deepEqual([soon.kind, soon.tone, soon.text], ["lease", "soon", "10m left"]);
  const over = leaseInfo({ expires_at: now - 120, created_at: now - 3000 }, now);
  assert.deepEqual([over.tone, over.text], ["urgent", "overdue 2m"]);
  const grace = leaseInfo({ grace_until: now + 300, expires_at: now - 1 }, now);
  assert.equal(grace.text, "grace 5m");
  assert.equal(leaseInfo({}, now).kind, "none");
  const healthy = leaseInfo({ expires_at: now + 3600, created_at: now - 3600 }, now);
  assert.equal(healthy.pct, 50);
});

test("pools are the workers with a kind other than ad-hoc", () => {
  assert.equal(isPool({ kind: "pool" }), true);
  assert.equal(isPool({ kind: "adhoc" }), false);
  assert.equal(isPool({ kind: "unknown" }), false);
  assert.equal(isPool({}), false);
  assert.equal(glyphClass("x", { kind: "pool" }), "pool");
  assert.equal(glyphClass("x", { kind: "adhoc" }), "adhoc");
  assert.equal(glyphClass("\u{f09b}", {}), "github");
  assert.equal(workerKind({ name: "gha-1" }), "github");
  assert.equal(workerKind({ name: "w", kind: "adhoc" }), "adhoc");
});

test("view filters pick workers, jobs and events", () => {
  const now = 1000;
  const workers = filterTests.workers;
  assert.equal(workers.live({ retired: false }), true);
  assert.equal(workers.live({ retired: true }), false);
  assert.equal(workers.retired({ retired: true }), true);
  assert.equal(workers.expiring({ expires_at: now + 60 }, now), true);
  assert.equal(workers.expiring({ expires_at: now + 7200 }, now), false);
  assert.equal(workers.expiring({ retired: true, expires_at: now + 60 }, now), false);
  assert.equal(workers.pool({ kind: "pool" }), true);
  assert.equal(filterTests.jobs.active({ state: "running" }), true);
  assert.equal(filterTests.jobs.active({ state: "exit 0" }), false);
  assert.equal(filterTests.jobs.active({ state: "archived" }), false);
  assert.equal(filterTests.events.jobs({ kind: "job-added" }), true);
  assert.equal(filterTests.events.workers({ kind: "job-added" }), false);
  assert.equal(filterTests.events.state({ kind: "worker-state" }), true);
  assert.equal(filterTests.events.failures({ details: "running -> exit 1" }), true);
  assert.equal(filterTests.events.failures({ details: "running -> exit 0" }), false);
});

test("searchMatch looks at the whole row, case-insensitively", () => {
  const row = { name: "adhoc-1", topic: "Build The Thing" };
  assert.equal(searchMatch(row, ""), true);
  assert.equal(searchMatch(row, "the thing"), true);
  assert.equal(searchMatch(row, "nothing"), false);
  // The cached text must not leak between rows.
  assert.equal(searchMatch({ name: "other" }, "adhoc"), false);
  assert.equal(searchMatch(row, "adhoc", false), true);
});

test("jobTone maps states to a tone and an icon", () => {
  assert.deepEqual(jobTone("running"), ["busy", "play"]);
  assert.deepEqual(jobTone("exit 0"), ["good", "check"]);
  assert.deepEqual(jobTone("exit 2"), ["bad", "x"]);
  assert.deepEqual(jobTone("archived"), ["archived", "archive"]);
  assert.deepEqual(jobTone(undefined), ["", "clock"]);
});

test("parseLogSearch splits worker filters from the text", () => {
  assert.deepEqual(parseLogSearch("error topic:build"), {
    filters: { topic: "build" },
    text: "error",
    tokens: [{ start: 6, keyEnd: 12, end: 17 }],
  });
  const quoted = parseLogSearch('agent:"my agent" agent-id:!x1 hello world');
  assert.deepEqual(quoted.filters, { agent: "my agent", agent_id: "!x1" });
  assert.equal(quoted.text, "hello world");
  assert.deepEqual(parseLogSearch("no filters here").filters, {});
  assert.equal(parseLogSearch("a\\ topic:x").text, "a\\");
  // An unterminated quote is not a value yet.
  assert.deepEqual(parseLogSearch('topic:"abc').filters, {});
});

test("logSearchToken finds the token under the caret", () => {
  assert.deepEqual(logSearchToken("foo topic:b", 11), { start: 4, end: 11, typed: "topic:b" });
  assert.deepEqual(logSearchToken('topic:"a b" x', 10), { start: 0, end: 11, typed: 'topic:"a b' });
  assert.deepEqual(logSearchToken("", 0), { start: 0, end: 0, typed: "" });
});

test("logSearchSuggestions offers field names, then values", () => {
  const workers = [
    { topic: "build", agent: "claude", agent_id: "a1" },
    { topic: "Build all", agent: "codex" },
    { topic: "deploy" },
  ];
  assert.deepEqual(logSearchSuggestions("to", 2, workers).map((s) => s.insert), ["topic:"]);
  assert.deepEqual(logSearchSuggestions("zz", 2, workers), []);
  const values = logSearchSuggestions("topic:bui", 9, workers);
  assert.deepEqual(values.map((s) => s.label), ["build", "Build all"]);
  assert.equal(values[0].insert, "topic:build");
  assert.equal(logSearchSuggestions('topic:"Build a', 14, workers)[0].insert, 'topic:"Build all"');
  assert.deepEqual(logSearchSuggestions("agent-id:", 9, workers).map((s) => s.label), ["a1"]);
  // Regex characters are escaped, and ! means exclude.
  const dotted = logSearchSuggestions("topic:!a", 8, [{ topic: "a.b" }]);
  assert.equal(dotted[0].insert, 'topic:"!a\\\\.b"');
});

test("encodeLogFilters is URL-safe base64 of the JSON", () => {
  const encoded = encodeLogFilters({ topic: "ü>?" });
  assert.match(encoded, /^[A-Za-z0-9_-]+$/);
  const bytes = Buffer.from(encoded.replace(/-/g, "+").replace(/_/g, "/"), "base64");
  assert.deepEqual(JSON.parse(bytes.toString("utf8")), { topic: "ü>?" });
});

test("stripAnsi removes escape sequences", () => {
  assert.equal(stripAnsi("\u001b[1;31mred\u001b[0m text"), "red text");
  assert.equal(stripAnsi("plain"), "plain");
});

test("applySgr tracks colors and attributes", () => {
  const st = {};
  applySgr(st, "1;31");
  assert.equal(st.bold, true);
  assert.equal(st.fg, 1);
  applySgr(st, "94");
  assert.equal(st.fg, 12);
  applySgr(st, "38;5;196");
  assert.equal(st.fg, null);
  assert.equal(st.color, "rgb(255,0,0)");
  applySgr(st, "38;2;1;2;3");
  assert.equal(st.color, "rgb(1,2,3)");
  applySgr(st, "");
  assert.deepEqual([st.bold, st.fg, st.color], [false, null, null]);
  applySgr(st, "38;5;232");
  assert.equal(st.color, "rgb(8,8,8)");
});

test("flattenDetails flattens nested objects and skips empty values", () => {
  const rows = flattenDetails({
    name: "w",
    metadata: { x: 1 },
    ips: { netbird: "100.1.1.1", tailscale: "" },
    tags: [],
    list: ["a"],
    nothing: null,
  });
  assert.deepEqual(rows, [["name", "w"], ["ips.netbird", "100.1.1.1"], ["list", ["a"]]]);
});

test("profileSpecs lists cores, memory and disk", () => {
  assert.deepEqual(profileSpecs({ vcpus: 8, ram_gb: 16, disk: 100 }), ["8 vCPU", "16 GB", "100 GiB disk"]);
  assert.deepEqual(profileSpecs({ ram_mib: 2048 }), ["2 GiB"]);
  assert.deepEqual(profileSpecs({}), []);
});

test("sortRows orders numbers and text, empty values last", () => {
  const rows = [{ v: "w10" }, { v: "w2" }, { v: "" }, { v: "W1" }];
  const value = (row) => row.v;
  assert.deepEqual(sortRows(rows, value).map(value), ["W1", "w2", "w10", ""]);
  assert.deepEqual(sortRows(rows, value, true).map(value), ["w10", "w2", "W1", ""]);
  const numbers = [{ v: 3 }, { v: Infinity }, { v: 1 }, { v: null }];
  assert.deepEqual(sortRows(numbers, value).map(value), [1, 3, Infinity, null]);
  assert.equal(rows[0].v, "w10", "the input is not modified");
});
