//! Byte-capped LRU cache with explicit hit/miss/eviction/peak accounting (O(1) ops).
//! Mirrors shared/lru.mjs semantics and DEFAULT_CACHE_CAPS.
use std::collections::HashMap;
use std::hash::Hash;

#[derive(Clone, Copy, Debug)]
pub struct CacheCap {
    pub max_bytes: usize,
    pub max_entries: usize,
}

#[derive(Clone, Copy, Debug)]
pub struct CacheCaps {
    pub messages: CacheCap,
    pub tokens: CacheCap,
    pub rows: CacheCap,
    pub embeds: CacheCap,
    pub replies: CacheCap,
}

impl Default for CacheCaps {
    fn default() -> Self {
        Self {
            messages: CacheCap {
                max_bytes: 64 * 1024,
                max_entries: 256,
            },
            tokens: CacheCap {
                max_bytes: 64 * 1024,
                max_entries: 512,
            },
            rows: CacheCap {
                max_bytes: 128 * 1024,
                max_entries: 256,
            },
            embeds: CacheCap {
                max_bytes: 32 * 1024,
                max_entries: 128,
            },
            replies: CacheCap {
                max_bytes: 32 * 1024,
                max_entries: 256,
            },
        }
    }
}

#[derive(Clone, Debug)]
pub struct CacheStats {
    pub name: &'static str,
    pub max_bytes: usize,
    pub max_entries: usize,
    pub entries: usize,
    pub bytes: usize,
    pub peak_bytes: usize,
    pub peak_entries: usize,
    pub hits: u64,
    pub misses: u64,
    pub evictions: u64,
    pub puts: u64,
    pub oversize_skips: u64,
    pub budget_violations: u64,
}

impl CacheStats {
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "name": self.name,
            "maxBytes": self.max_bytes,
            "maxEntries": self.max_entries,
            "entries": self.entries,
            "bytes": self.bytes,
            "peakBytes": self.peak_bytes,
            "peakEntries": self.peak_entries,
            "hits": self.hits,
            "misses": self.misses,
            "evictions": self.evictions,
            "puts": self.puts,
            "oversizeSkips": self.oversize_skips,
            "budgetViolations": self.budget_violations,
        })
    }
}

struct Node<K, V> {
    key: K,
    value: V,
    bytes: usize,
    prev: Option<usize>,
    next: Option<usize>,
}

pub struct ByteLru<K: Eq + Hash + Clone, V> {
    name: &'static str,
    max_bytes: usize,
    max_entries: usize,
    map: HashMap<K, usize>,
    nodes: Vec<Option<Node<K, V>>>,
    free: Vec<usize>,
    head: Option<usize>,
    tail: Option<usize>,
    bytes: usize,
    peak_bytes: usize,
    peak_entries: usize,
    hits: u64,
    misses: u64,
    evictions: u64,
    puts: u64,
    oversize_skips: u64,
    budget_violations: u64,
}

impl<K: Eq + Hash + Clone, V> ByteLru<K, V> {
    pub fn new(name: &'static str, max_bytes: usize, max_entries: usize) -> Self {
        assert!(max_bytes >= 1, "bad maxBytes for {name}");
        assert!(max_entries >= 1, "bad maxEntries for {name}");
        Self {
            name,
            max_bytes,
            max_entries,
            map: HashMap::new(),
            nodes: Vec::new(),
            free: Vec::new(),
            head: None,
            tail: None,
            bytes: 0,
            peak_bytes: 0,
            peak_entries: 0,
            hits: 0,
            misses: 0,
            evictions: 0,
            puts: 0,
            oversize_skips: 0,
            budget_violations: 0,
        }
    }

    fn move_to_back(&mut self, idx: usize) {
        if self.tail == Some(idx) {
            return;
        }
        let (prev, next) = {
            let n = self.nodes[idx].as_ref().unwrap();
            (n.prev, n.next)
        };
        if let Some(p) = prev {
            self.nodes[p].as_mut().unwrap().next = next;
        } else {
            self.head = next;
        }
        if let Some(nx) = next {
            self.nodes[nx].as_mut().unwrap().prev = prev;
        }
        let old_tail = self.tail;
        if let Some(t) = old_tail {
            self.nodes[t].as_mut().unwrap().next = Some(idx);
        }
        {
            let n = self.nodes[idx].as_mut().unwrap();
            n.prev = old_tail;
            n.next = None;
        }
        self.tail = Some(idx);
        if self.head.is_none() {
            self.head = Some(idx);
        }
    }

    fn detach(&mut self, idx: usize) -> Node<K, V> {
        let node = self.nodes[idx].take().unwrap();
        let (prev, next) = (node.prev, node.next);
        if let Some(p) = prev {
            self.nodes[p].as_mut().unwrap().next = next;
        } else {
            self.head = next;
        }
        if let Some(nx) = next {
            self.nodes[nx].as_mut().unwrap().prev = prev;
        } else {
            self.tail = prev;
        }
        self.free.push(idx);
        node
    }

    fn attach_back(&mut self, key: K, value: V, bytes: usize) -> usize {
        let idx = if let Some(f) = self.free.pop() {
            self.nodes[f] = Some(Node {
                key,
                value,
                bytes,
                prev: self.tail,
                next: None,
            });
            f
        } else {
            let i = self.nodes.len();
            self.nodes.push(Some(Node {
                key,
                value,
                bytes,
                prev: self.tail,
                next: None,
            }));
            i
        };
        if let Some(t) = self.tail {
            self.nodes[t].as_mut().unwrap().next = Some(idx);
        } else {
            self.head = Some(idx);
        }
        self.tail = Some(idx);
        idx
    }

    pub fn get(&mut self, key: &K) -> Option<&V> {
        if let Some(&idx) = self.map.get(key) {
            self.hits += 1;
            self.move_to_back(idx);
            return self.nodes[idx].as_ref().map(|n| &n.value);
        }
        self.misses += 1;
        None
    }

    pub fn has(&self, key: &K) -> bool {
        self.map.contains_key(key)
    }

    pub fn set(&mut self, key: K, value: V, bytes: usize) -> bool {
        if bytes > self.max_bytes {
            self.oversize_skips += 1;
            return false;
        }
        if let Some(&idx) = self.map.get(&key) {
            let old = self.detach(idx);
            self.bytes -= old.bytes;
            self.map.remove(&old.key);
        }
        while !self.map.is_empty()
            && (self.bytes + bytes > self.max_bytes || self.map.len() >= self.max_entries)
        {
            if let Some(oldest) = self.head {
                let node = self.detach(oldest);
                self.map.remove(&node.key);
                self.bytes -= node.bytes;
                self.evictions += 1;
            } else {
                break;
            }
        }
        if bytes > self.max_bytes || self.map.len() >= self.max_entries {
            self.budget_violations += 1;
            return false;
        }
        let idx = self.attach_back(key.clone(), value, bytes);
        self.map.insert(key, idx);
        self.bytes += bytes;
        self.puts += 1;
        if self.bytes > self.peak_bytes {
            self.peak_bytes = self.bytes;
        }
        if self.map.len() > self.peak_entries {
            self.peak_entries = self.map.len();
        }
        if self.bytes > self.max_bytes || self.map.len() > self.max_entries {
            self.budget_violations += 1;
        }
        true
    }

    pub fn stats(&self) -> CacheStats {
        CacheStats {
            name: self.name,
            max_bytes: self.max_bytes,
            max_entries: self.max_entries,
            entries: self.map.len(),
            bytes: self.bytes,
            peak_bytes: self.peak_bytes,
            peak_entries: self.peak_entries,
            hits: self.hits,
            misses: self.misses,
            evictions: self.evictions,
            puts: self.puts,
            oversize_skips: self.oversize_skips,
            budget_violations: self.budget_violations,
        }
    }
}
