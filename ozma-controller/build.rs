// SPDX-License-Identifier: AGPL-3.0-only
//! `cfg(b5_real_core)`: `tests/b5_real_core.rs` includes the B5 suites of
//! `ozma-capability` and gives their fixtures the real core (C7).
fn main() {
    println!("cargo::rustc-check-cfg=cfg(b5_real_core)");
    println!("cargo::rustc-cfg=b5_real_core");
}
