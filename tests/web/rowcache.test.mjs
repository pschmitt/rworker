import assert from "node:assert/strict";
import test from "node:test";

import { RowCache } from "../../src/web/modules/rowcache.js";

test("a row is reused only while its data is unchanged", () => {
  const cache = new RowCache();
  const node = { id: 1 };
  assert.equal(cache.fresh("w1", "a"), null);
  cache.store("w1", "a", "n1", node);
  assert.equal(cache.fresh("w1", "a"), node);
  assert.equal(cache.fresh("w1", "b"), null);
  assert.equal(cache.fresh("w2", "a"), null);
});

test("changed reports a difference only for a stored row", () => {
  const cache = new RowCache();
  assert.equal(cache.changed("w1", "n"), false);
  cache.store("w1", "a", "n1", {});
  assert.equal(cache.changed("w1", "n1"), false);
  assert.equal(cache.changed("w1", "n2"), true);
});

test("prune drops the rows that are gone", () => {
  const cache = new RowCache();
  for (const key of ["a", "b", "c"]) cache.store(key, "d", "n", {});
  cache.prune(new Set(["b"]));
  assert.equal(cache.size, 1);
  assert.notEqual(cache.fresh("b", "d"), null);
  cache.clear();
  assert.equal(cache.size, 0);
});
