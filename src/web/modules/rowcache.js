// A cache of rendered list rows, keyed by worker name. A row is rebuilt only
// when the data it shows changed; `notable` is the part of it worth a flash.
// Nodes are opaque here, so the cache needs no DOM.
export class RowCache {
  #rows = new Map();

  // The node stored for KEY when DATA is what it was built from.
  fresh(key, data) {
    const cached = this.#rows.get(key);
    return cached && cached.data === data ? cached.node : null;
  }

  // Whether KEY has a stored row whose notable data is not NOTABLE.
  changed(key, notable) {
    const cached = this.#rows.get(key);
    return Boolean(cached) && cached.notable !== notable;
  }

  store(key, data, notable, node) {
    this.#rows.set(key, { node, data, notable });
  }

  // Drops the rows whose key is not in KEEP (a Set), so the cache stays as
  // small as the inventory.
  prune(keep) {
    for (const key of this.#rows.keys()) if (!keep.has(key)) this.#rows.delete(key);
  }

  clear() {
    this.#rows.clear();
  }

  get size() {
    return this.#rows.size;
  }
}
