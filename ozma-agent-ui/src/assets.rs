//! Embedded tray status icon PNGs (16x16 solid color indicators).

/// Grey icon — agent disconnected or unreachable.
pub static GREY_ICON: &[u8] = include_bytes!("../assets/grey.png");

/// Yellow icon — pending approval awaiting user decision.
pub static YELLOW_ICON: &[u8] = include_bytes!("../assets/yellow.png");

/// Green icon — connected and running normally.
pub static GREEN_ICON: &[u8] = include_bytes!("../assets/green.png");

/// Red icon — agent paused or error state.
pub static RED_ICON: &[u8] = include_bytes!("../assets/red.png");
