import assert from "node:assert/strict";
import test from "node:test";

import {
  actionsFor,
  firstBackoffMs,
  isSilent,
  maxBackoffMs,
  nextBackoff,
  parseMessage,
  resyncActions,
  silenceMs,
} from "../../src/web/modules/channel.js";

test("parseMessage reads the type of a known message", () => {
  for (const type of ["inventory", "jobs", "events", "creates", "heartbeat"]) {
    assert.equal(parseMessage(JSON.stringify({ type })), type);
  }
});

test("parseMessage ignores what it does not know", () => {
  assert.equal(parseMessage('{"type":"future"}'), null);
  assert.equal(parseMessage("{}"), null);
  assert.equal(parseMessage("not json"), null);
  assert.equal(parseMessage("null"), null);
  assert.equal(parseMessage(""), null);
  // The old protocol's bare words are not messages any more.
  assert.equal(parseMessage("updated"), null);
  assert.equal(parseMessage(new ArrayBuffer(2)), null);
});

test("an inventory message refetches the workers only where they are shown", () => {
  assert.deepEqual(actionsFor("inventory", "workers"), ["workers", "events"]);
  assert.deepEqual(actionsFor("inventory", "jobs"), ["workers", "events"]);
  assert.deepEqual(actionsFor("inventory", "profiles"), ["events"]);
  assert.deepEqual(actionsFor("inventory", "logs"), ["events"]);
});

test("the other messages name what to refetch", () => {
  assert.deepEqual(actionsFor("jobs", "workers"), ["jobs", "events"]);
  assert.deepEqual(actionsFor("events", "events"), ["events"]);
  assert.deepEqual(actionsFor("creates", "workers"), ["creates"]);
  assert.deepEqual(actionsFor("heartbeat", "workers"), []);
  assert.deepEqual(actionsFor(null, "workers"), []);
});

test("a reconnect refetches everything once", () => {
  assert.deepEqual(resyncActions("workers"), ["workers", "events", "jobs", "creates"]);
  assert.deepEqual(resyncActions("events"), ["events", "jobs", "creates"]);
});

test("the backoff doubles up to its limit", () => {
  let delay = firstBackoffMs;
  const seen = [];
  for (let i = 0; i < 6; i++) {
    seen.push(delay);
    delay = nextBackoff(delay);
  }
  assert.deepEqual(seen, [2000, 4000, 8000, 16000, 30000, 30000]);
  assert.equal(delay, maxBackoffMs);
});

test("a channel is silent after the watchdog limit", () => {
  assert.equal(isSilent(1000 + silenceMs, 1000), false);
  assert.equal(isSilent(1001 + silenceMs, 1000), true);
  assert.equal(isSilent(1000, 1000), false);
});
