// Byte-capped LRU cache with explicit hit/miss/eviction accounting.
// Byte sizes are caller-supplied conservative estimates of retained payload bytes.
export class ByteLRU {
  constructor(name, maxBytes, maxEntries) {
    if (!Number.isInteger(maxBytes) || maxBytes < 1) throw new Error(`bad maxBytes for ${name}`);
    if (!Number.isInteger(maxEntries) || maxEntries < 1) throw new Error(`bad maxEntries for ${name}`);
    this.name = name;
    this.maxBytes = maxBytes;
    this.maxEntries = maxEntries;
    this.map = new Map();
    this.bytes = 0;
    this.peakBytes = 0;
    this.peakEntries = 0;
    this.hits = 0;
    this.misses = 0;
    this.evictions = 0;
    this.puts = 0;
    this.oversizeSkips = 0;
    this.budgetViolations = 0;
  }

  get(key) {
    const e = this.map.get(key);
    if (e === undefined) { this.misses++; return undefined; }
    this.hits++;
    this.map.delete(key);
    this.map.set(key, e);
    return e.value;
  }

  has(key) {
    return this.map.has(key);
  }

  set(key, value, bytes) {
    if (!Number.isInteger(bytes) || bytes < 0) throw new Error(`bad bytes for ${this.name}`);
    if (bytes > this.maxBytes) { this.oversizeSkips++; return false; }
    const prev = this.map.get(key);
    if (prev !== undefined) {
      this.bytes -= prev.bytes;
      this.map.delete(key);
    }
    while (this.map.size > 0 && (this.bytes + bytes > this.maxBytes || this.map.size >= this.maxEntries)) {
      const oldestKey = this.map.keys().next().value;
      const oldest = this.map.get(oldestKey);
      this.map.delete(oldestKey);
      this.bytes -= oldest.bytes;
      this.evictions++;
    }
    if (bytes > this.maxBytes || this.map.size >= this.maxEntries) {
      // Cannot happen after eviction loop unless maxEntries === 0 (rejected in ctor).
      this.budgetViolations++;
      return false;
    }
    this.map.set(key, { value, bytes });
    this.bytes += bytes;
    this.puts++;
    if (this.bytes > this.peakBytes) this.peakBytes = this.bytes;
    if (this.map.size > this.peakEntries) this.peakEntries = this.map.size;
    if (this.bytes > this.maxBytes || this.map.size > this.maxEntries) this.budgetViolations++;
    return true;
  }

  stats() {
    return {
      name: this.name,
      maxBytes: this.maxBytes,
      maxEntries: this.maxEntries,
      entries: this.map.size,
      bytes: this.bytes,
      peakBytes: this.peakBytes,
      peakEntries: this.peakEntries,
      hits: this.hits,
      misses: this.misses,
      evictions: this.evictions,
      puts: this.puts,
      oversizeSkips: this.oversizeSkips,
      budgetViolations: this.budgetViolations,
    };
  }
}

export const DEFAULT_CACHE_CAPS = {
  messages: { maxBytes: 64 * 1024, maxEntries: 256 },
  tokens: { maxBytes: 64 * 1024, maxEntries: 512 },
  rows: { maxBytes: 128 * 1024, maxEntries: 256 },
  embeds: { maxBytes: 32 * 1024, maxEntries: 128 },
  replies: { maxBytes: 32 * 1024, maxEntries: 256 },
};
