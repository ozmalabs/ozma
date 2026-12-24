// Byte-capped LRU cache with explicit accounting and eviction statistics.

export class LRUCache {
  constructor(name, maxBytes) {
    if (typeof name !== "string" || name.length === 0) {
      throw new TypeError("cache name must be a non-empty string");
    }
    if (!Number.isSafeInteger(maxBytes) || maxBytes <= 0) {
      throw new RangeError("cache maxBytes must be a positive safe integer");
    }
    this.name = name;
    this.maxBytes = maxBytes;
    this.map = new Map();
    this.bytes = 0;
    this.peakBytes = 0;
    this.hits = 0;
    this.misses = 0;
    this.evictions = 0;
    this.oversized = 0;
  }

  get(key) {
    const entry = this.map.get(key);
    if (entry === undefined) {
      this.misses += 1;
      return undefined;
    }
    this.hits += 1;
    // Refresh recency.
    this.map.delete(key);
    this.map.set(key, entry);
    return entry.value;
  }

  has(key) {
    return this.map.has(key);
  }

  set(key, value, bytes) {
    if (!Number.isSafeInteger(bytes) || bytes < 0) {
      throw new RangeError("cache entry bytes must be a non-negative safe integer");
    }
    if (bytes > this.maxBytes) {
      this.oversized += 1;
      return false;
    }
    const previous = this.map.get(key);
    if (previous !== undefined) {
      this.bytes -= previous.bytes;
      this.map.delete(key);
    }
    while (this.bytes + bytes > this.maxBytes && this.map.size > 0) {
      const oldestKey = this.map.keys().next().value;
      const oldest = this.map.get(oldestKey);
      this.map.delete(oldestKey);
      this.bytes -= oldest.bytes;
      this.evictions += 1;
    }
    this.map.set(key, { value, bytes });
    this.bytes += bytes;
    if (this.bytes > this.peakBytes) this.peakBytes = this.bytes;
    if (this.bytes > this.maxBytes) {
      throw new Error(`cache ${this.name} exceeded byte cap`);
    }
    return true;
  }

  getOrCompute(key, estimate, compute) {
    const hit = this.get(key);
    if (hit !== undefined) return hit;
    const value = compute();
    const bytes = estimate(key, value);
    this.set(key, value, bytes);
    return value;
  }

  delete(key) {
    const previous = this.map.get(key);
    if (previous === undefined) return false;
    this.map.delete(key);
    this.bytes -= previous.bytes;
    return true;
  }

  clear() {
    this.map.clear();
    this.bytes = 0;
  }

  stats() {
    return {
      name: this.name,
      maxBytes: this.maxBytes,
      bytes: this.bytes,
      peakBytes: this.peakBytes,
      entries: this.map.size,
      hits: this.hits,
      misses: this.misses,
      evictions: this.evictions,
      oversized: this.oversized,
    };
  }
}
