// SPDX-License-Identifier: AGPL-3.0-only
//! Friendly node names (`controller/node_names.py`).
//!
//! Deterministic adjective-noun names derived from SHA-256 of the node ID, so
//! the same ID gets the same name on every controller without a stored map.
//! The word lists and index arithmetic match Python exactly.

use std::collections::{BTreeMap, BTreeSet};

use sha2::{Digest, Sha256};

pub const ADJECTIVES: &[&str] = &[
    "amber", "arctic", "azure", "bold", "bright", "brisk", "calm", "cedar", "clear", "cobalt",
    "coral", "crisp", "dusk", "ember", "fern", "flint", "frost", "gentle", "golden", "granite",
    "hazel", "hollow", "iron", "ivory", "jade", "keen", "lark", "lemon", "lunar", "maple",
    "mellow", "misty", "noble", "ocean", "olive", "onyx", "opal", "orchid", "pale", "pearl",
    "pine", "plum", "polar", "prime", "quiet", "rapid", "raven", "reed", "river", "robin",
    "royal", "ruby", "rustic", "sage", "sandy", "scarlet", "shadow", "sharp", "silver", "slate",
    "smooth", "solar", "solid", "spark", "spruce", "steady", "steel", "stone", "storm", "stout",
    "swift", "tawny", "teal", "timber", "topaz", "twin", "upper", "vast", "velvet", "verdant",
    "violet", "vivid", "warm", "west", "wild", "willow", "winter", "wise", "wren", "young",
    "zeal", "zen", "zinc", "alder", "birch", "brook", "chalk", "cliff", "cloud", "crest",
    "delta", "drift", "dune",
];

pub const NOUNS: &[&str] = &[
    "anchor", "apex", "arrow", "atlas", "badge", "basin", "beacon", "blade", "bloom", "bolt",
    "bridge", "cairn", "canyon", "carbon", "cask", "cedar", "chain", "cipher", "circuit", "cliff",
    "coil", "column", "compass", "conduit", "copper", "core", "crane", "crest", "crown", "crystal",
    "delta", "depot", "dome", "drift", "edge", "ember", "engine", "falcon", "ferry", "fiber",
    "field", "flame", "flare", "forge", "frame", "frost", "garden", "gate", "glyph", "grain",
    "grove", "guild", "harbor", "haven", "heron", "hollow", "horizon", "hub", "index", "inlet",
    "iris", "kernel", "lantern", "lattice", "ledge", "lever", "light", "link", "locus", "mantle",
    "mason", "matrix", "meadow", "mesa", "mirror", "nexus", "node", "orbit", "origin", "osprey",
    "outpost", "pane", "path", "peak", "perch", "pine", "pixel", "plinth", "point", "portal",
    "prism", "pulse", "quartz", "rail", "range", "reef", "relay", "ridge", "ring", "rover",
    "shard", "shelf", "signal", "socket", "spark", "spire", "spoke", "spring", "stack", "stone",
    "summit", "surge", "terrace", "thread", "tide", "timber", "tower", "trail", "truss", "vault",
    "vector", "vertex", "vista", "well", "zenith",
];

const GENERIC_HOSTNAMES: &[&str] = &[
    "localhost", "milkv-duos", "milkv-duo", "milkv", "lichee-rv", "licheerv", "raspberrypi",
    "raspberry", "orangepi", "orange-pi", "rock64", "rock-5b", "rock5b", "beaglebone", "beagle",
    "pine64", "pinebook", "nanopi", "tinkerboard", "odroid", "banana-pi", "bananapi", "unknown",
    "(none)", "",
];

/// Deterministic adjective-noun name for a node ID (`generate_name`).
pub fn generate_name(node_id: &str) -> String {
    let h = Sha256::digest(node_id.as_bytes());
    let adj = u16::from_be_bytes([h[0], h[1]]) as usize % ADJECTIVES.len();
    let noun = u16::from_be_bytes([h[2], h[3]]) as usize % NOUNS.len();
    format!("{}-{}", ADJECTIVES[adj], NOUNS[noun])
}

/// A name not in `existing`, numbered on collision (`generate_unique_name`).
pub fn generate_unique_name(node_id: &str, existing: &BTreeSet<String>) -> String {
    let base = generate_name(node_id);
    if !existing.contains(&base) {
        return base;
    }
    for i in 2..100 {
        let candidate = format!("{base}-{i}");
        if !existing.contains(&candidate) {
            return candidate;
        }
    }
    // Python slices the first 8 characters of the ID.
    let prefix: String = node_id.chars().take(8).collect();
    format!("{base}-{prefix}")
}

/// Whether a node needs an assigned name (`should_assign_name`): its hostname
/// is empty or generic, or more than one node uses it.
pub fn should_assign_name(hostname: &str, existing_hostnames: &BTreeMap<String, String>) -> bool {
    if GENERIC_HOSTNAMES.contains(&hostname) {
        return true;
    }
    existing_hostnames.values().filter(|h| h.as_str() == hostname).count() > 1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn word_lists_match_python_lengths() {
        assert_eq!(ADJECTIVES.len(), 103);
        assert_eq!(NOUNS.len(), 125);
    }

    #[test]
    fn names_match_python_node_names() {
        // Golden values from `python3 -c "import node_names; ..."`.
        assert_eq!(generate_name("hw-1._ozma._udp.local."), "cloud-canyon");
        assert_eq!(generate_name("vm-1._ozma._udp.local."), "vast-lantern");
        assert_eq!(generate_name("x"), "cliff-mesa");
    }

    #[test]
    fn names_are_deterministic_and_unique_on_collision() {
        let a = generate_name("hw-1._ozma._udp.local.");
        assert_eq!(a, generate_name("hw-1._ozma._udp.local."));
        let mut existing = BTreeSet::new();
        existing.insert(a.clone());
        assert_eq!(generate_unique_name("hw-1._ozma._udp.local.", &existing), format!("{a}-2"));
    }

    #[test]
    fn generic_and_duplicate_hostnames_need_a_name() {
        let mut hosts = BTreeMap::new();
        assert!(should_assign_name("", &hosts));
        assert!(should_assign_name("milkv-duos", &hosts));
        assert!(!should_assign_name("desk", &hosts));
        hosts.insert("a".into(), "desk".into());
        hosts.insert("b".into(), "desk".into());
        assert!(should_assign_name("desk", &hosts));
    }
}
