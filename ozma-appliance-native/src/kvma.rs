// SPDX-License-Identifier: AGPL-3.0-only
#[cfg(feature = "kvma")]
mod native;

#[cfg(feature = "kvma")]
pub use native::run;

#[cfg(all(feature = "portable-kvma", not(feature = "kvma")))]
mod portable;
#[cfg(all(feature = "portable-kvma", not(feature = "kvma")))]
pub use portable::run;

#[cfg(not(any(feature = "kvma", feature = "portable-kvma")))]
pub fn run(_: &[String], _: &mut crate::Window) -> Result<(), String> {
    Err("KVMA requires --features kvma or portable-kvma".into())
}
