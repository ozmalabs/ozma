//! ozchat-core: pure std Rust core for the Ozma Discord-like channel bench.
//! Contains message validation/parsing, metadata, width/wrapping/clipping, renderer,
//! code highlighting, embeds/attachments/reactions/replies, byte-capped LRUs,
//! transcript/index/manifest codecs and lazy/eager engines.
//! No OS-only APIs (no fs/net/process/mmap/unsafe); compiles for wasm32-unknown-unknown.
pub mod crc32;
pub mod engine_eager;
pub mod engine_lazy;
pub mod error;
pub mod hash;
pub mod index;
pub mod lru;
pub mod manifest;
pub mod message;
pub mod meta;
pub mod render;
pub mod width;
pub mod width_data;
