//! Native host support library: allocator counters, memory sampling, mmap source, file host.
pub mod alloc;
pub mod bench;
pub mod concurrency;
pub mod controls;
pub mod host;
pub mod mem;
pub mod rng;
pub mod source;

#[global_allocator]
static GLOBAL: alloc::CountingAlloc = alloc::CountingAlloc;
