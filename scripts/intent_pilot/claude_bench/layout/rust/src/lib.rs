//! Generated standalone candidate for the diff mod's pure layout width
//! helpers.  `generated.rs` is produced from the reviewed TypeScript dependency
//! graph by `layout-generate`; this file re-exports it and owns shared
//! workload helpers used by the differential and timing harnesses.

pub mod generated;
pub mod workload;

pub use generated::{cell_width, charged_width, FIRST_WIDE_POINT, WIDE_RANGES, ZERO_WIDTH_RANGES};
