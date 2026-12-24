//! Native hysteresis state machine for an opt-in V8 memory saver policy.
//!
//! This crate is deliberately free of V8 headers and Node dependencies. The
//! small C++ addon bridge passes numeric samples in and applies the returned
//! target mode through the supported `v8::Isolate::SetMemorySaverMode` API.
//! No garbage collection is forced and no heap contents are inspected.

use std::ptr;

pub const ACTION_NONE: i32 = 0;
pub const ACTION_ENABLE: i32 = 1;
pub const ACTION_DISABLE: i32 = 2;

pub const STATE_DEFAULT: u64 = 0;
pub const STATE_ACTIVE: u64 = 1;
pub const STATE_COOLDOWN: u64 = 2;

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct OzmaGovernorConfig {
    pub high_bytes: u64,
    pub low_bytes: u64,
    pub max_duty_ms: u64,
    pub cooldown_ms: u64,
    pub interval_ms: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct OzmaGovernorStats {
    pub samples: u64,
    pub high_triggers: u64,
    pub low_restores: u64,
    pub duty_restores: u64,
    pub cooldown_blocks: u64,
    pub cooldown_expirations: u64,
    pub manual_restores: u64,
    pub exit_restores: u64,
    pub apply_on_ok: u64,
    pub apply_off_ok: u64,
    pub apply_failures: u64,
    pub active_ms_total: u64,
    pub max_active_ms: u64,
    pub cooldown_ms_total: u64,
    pub peak_pressure_bytes: u64,
    pub peak_heap_used_bytes: u64,
    pub peak_heap_total_bytes: u64,
    pub peak_external_bytes: u64,
    pub peak_anon_bytes: u64,
    pub last_pressure_bytes: u64,
    pub last_heap_used_bytes: u64,
    pub last_heap_total_bytes: u64,
    pub last_external_bytes: u64,
    pub last_anon_bytes: u64,
    pub state: u64,
    pub mode: u64,
    pub enabled: u64,
    pub high_bytes: u64,
    pub low_bytes: u64,
    pub max_duty_ms: u64,
    pub cooldown_ms: u64,
    pub interval_ms: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    Default,
    Active,
    Cooldown,
}

impl State {
    fn as_u64(self) -> u64 {
        match self {
            State::Default => STATE_DEFAULT,
            State::Active => STATE_ACTIVE,
            State::Cooldown => STATE_COOLDOWN,
        }
    }
}

#[derive(Debug)]
pub struct Governor {
    config: OzmaGovernorConfig,
    state: State,
    enabled: bool,
    desired_mode: bool,
    applied_mode: bool,
    last_sample_ms: u64,
    active_since_ms: u64,
    cooldown_since_ms: u64,
    stats: OzmaGovernorStats,
}

impl Governor {
    pub fn new(config: OzmaGovernorConfig) -> Option<Self> {
        if config.high_bytes == 0
            || config.low_bytes >= config.high_bytes
            || config.max_duty_ms == 0
            || config.interval_ms == 0
        {
            return None;
        }
        let stats = OzmaGovernorStats {
            enabled: 1,
            high_bytes: config.high_bytes,
            low_bytes: config.low_bytes,
            max_duty_ms: config.max_duty_ms,
            cooldown_ms: config.cooldown_ms,
            interval_ms: config.interval_ms,
            ..OzmaGovernorStats::default()
        };
        Some(Self {
            config,
            state: State::Default,
            enabled: true,
            desired_mode: false,
            applied_mode: false,
            last_sample_ms: 0,
            active_since_ms: 0,
            cooldown_since_ms: 0,
            stats,
        })
    }

    fn begin_active(&mut self, now_ms: u64) {
        self.state = State::Active;
        self.active_since_ms = now_ms;
        self.cooldown_since_ms = 0;
        self.desired_mode = true;
        self.stats.high_triggers = self.stats.high_triggers.saturating_add(1);
    }

    fn finish_active(&mut self, now_ms: u64) {
        let duration = now_ms.saturating_sub(self.active_since_ms);
        if duration > self.stats.max_active_ms {
            self.stats.max_active_ms = duration;
        }
        self.desired_mode = false;
    }

    /// Consume one low-frequency numeric sample and return the requested V8
    /// transition (`ACTION_NONE`, `ACTION_ENABLE`, or `ACTION_DISABLE`).
    pub fn observe(
        &mut self,
        now_ms: u64,
        heap_used: u64,
        heap_total: u64,
        external: u64,
        anonymous: u64,
    ) -> i32 {
        if !self.enabled {
            return ACTION_NONE;
        }
        self.stats.samples = self.stats.samples.saturating_add(1);
        let pressure = heap_used.saturating_add(external).max(anonymous);
        self.stats.last_pressure_bytes = pressure;
        self.stats.last_heap_used_bytes = heap_used;
        self.stats.last_heap_total_bytes = heap_total;
        self.stats.last_external_bytes = external;
        self.stats.last_anon_bytes = anonymous;
        self.stats.peak_pressure_bytes = self.stats.peak_pressure_bytes.max(pressure);
        self.stats.peak_heap_used_bytes = self.stats.peak_heap_used_bytes.max(heap_used);
        self.stats.peak_heap_total_bytes = self.stats.peak_heap_total_bytes.max(heap_total);
        self.stats.peak_external_bytes = self.stats.peak_external_bytes.max(external);
        self.stats.peak_anon_bytes = self.stats.peak_anon_bytes.max(anonymous);

        if self.stats.samples > 1 && now_ms > self.last_sample_ms {
            let delta = now_ms - self.last_sample_ms;
            match self.state {
                State::Active => {
                    self.stats.active_ms_total =
                        self.stats.active_ms_total.saturating_add(delta);
                    let current = now_ms.saturating_sub(self.active_since_ms);
                    if current > self.stats.max_active_ms {
                        self.stats.max_active_ms = current;
                    }
                }
                State::Cooldown => {
                    self.stats.cooldown_ms_total =
                        self.stats.cooldown_ms_total.saturating_add(delta);
                }
                State::Default => {}
            }
        }
        self.last_sample_ms = now_ms;

        match self.state {
            State::Default => {
                if pressure >= self.config.high_bytes {
                    self.begin_active(now_ms);
                    ACTION_ENABLE
                } else {
                    ACTION_NONE
                }
            }
            State::Active => {
                if pressure <= self.config.low_bytes {
                    self.stats.low_restores = self.stats.low_restores.saturating_add(1);
                    self.finish_active(now_ms);
                    self.state = State::Default;
                    ACTION_DISABLE
                } else if now_ms.saturating_sub(self.active_since_ms) >= self.config.max_duty_ms
                {
                    self.stats.duty_restores = self.stats.duty_restores.saturating_add(1);
                    self.finish_active(now_ms);
                    if self.config.cooldown_ms > 0 {
                        self.state = State::Cooldown;
                        self.cooldown_since_ms = now_ms;
                    } else {
                        self.state = State::Default;
                    }
                    ACTION_DISABLE
                } else {
                    ACTION_NONE
                }
            }
            State::Cooldown => {
                if now_ms.saturating_sub(self.cooldown_since_ms) >= self.config.cooldown_ms {
                    self.state = State::Default;
                    self.stats.cooldown_expirations =
                        self.stats.cooldown_expirations.saturating_add(1);
                    if pressure >= self.config.high_bytes {
                        self.begin_active(now_ms);
                        ACTION_ENABLE
                    } else {
                        ACTION_NONE
                    }
                } else {
                    if pressure >= self.config.high_bytes {
                        self.stats.cooldown_blocks = self.stats.cooldown_blocks.saturating_add(1);
                    }
                    ACTION_NONE
                }
            }
        }
    }

    /// Record whether the bridge successfully applied the requested V8 mode.
    pub fn record_apply(&mut self, enabled_mode: bool, ok: bool) {
        if enabled_mode {
            if ok {
                self.stats.apply_on_ok = self.stats.apply_on_ok.saturating_add(1);
                self.applied_mode = true;
                self.desired_mode = true;
            } else {
                self.stats.apply_failures = self.stats.apply_failures.saturating_add(1);
                self.applied_mode = false;
                self.desired_mode = false;
                self.state = State::Default;
                self.enabled = false;
            }
        } else if ok {
            self.stats.apply_off_ok = self.stats.apply_off_ok.saturating_add(1);
            self.applied_mode = false;
        } else {
            self.stats.apply_failures = self.stats.apply_failures.saturating_add(1);
        }
    }

    /// Permanently disable the governor for this process and request restore
    /// to the default mode if memory saver had been engaged.
    pub fn disable(&mut self, now_ms: u64, exiting: bool) -> i32 {
        if self.enabled && now_ms > self.last_sample_ms {
            let delta = now_ms - self.last_sample_ms;
            match self.state {
                State::Active => {
                    self.stats.active_ms_total =
                        self.stats.active_ms_total.saturating_add(delta);
                    let current = now_ms.saturating_sub(self.active_since_ms);
                    if current > self.stats.max_active_ms {
                        self.stats.max_active_ms = current;
                    }
                }
                State::Cooldown => {
                    self.stats.cooldown_ms_total =
                        self.stats.cooldown_ms_total.saturating_add(delta);
                }
                State::Default => {}
            }
        }
        let needs_restore = self.applied_mode || self.desired_mode;
        self.enabled = false;
        self.desired_mode = false;
        self.state = State::Default;
        if needs_restore {
            if exiting {
                self.stats.exit_restores = self.stats.exit_restores.saturating_add(1);
            } else {
                self.stats.manual_restores = self.stats.manual_restores.saturating_add(1);
            }
            ACTION_DISABLE
        } else {
            ACTION_NONE
        }
    }

    pub fn applied_mode(&self) -> bool {
        self.applied_mode
    }

    pub fn enabled(&self) -> bool {
        self.enabled
    }

    pub fn stats(&self) -> OzmaGovernorStats {
        let mut stats = self.stats;
        stats.state = self.state.as_u64();
        stats.mode = u64::from(self.applied_mode);
        stats.enabled = u64::from(self.enabled);
        stats
    }
}

pub fn parse_smaps_rollup_anonymous_bytes(text: &str) -> Option<u64> {
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("Anonymous:") {
            let kib = rest.split_whitespace().next()?.parse::<u64>().ok()?;
            return kib.checked_mul(1024);
        }
    }
    None
}

fn read_anonymous_bytes() -> Option<u64> {
    let text = std::fs::read_to_string("/proc/self/smaps_rollup").ok()?;
    parse_smaps_rollup_anonymous_bytes(&text)
}

/// Create a governor from a numeric configuration.
///
/// # Safety
/// `config` must be null or point to a valid `OzmaGovernorConfig`.
#[no_mangle]
pub unsafe extern "C" fn ozma_gov_new(
    config: *const OzmaGovernorConfig,
) -> *mut Governor {
    if config.is_null() {
        return ptr::null_mut();
    }
    let config = *config;
    match Governor::new(config) {
        Some(governor) => Box::into_raw(Box::new(governor)),
        None => ptr::null_mut(),
    }
}

/// Free a governor created by `ozma_gov_new`.
///
/// # Safety
/// `governor` must be null or a live pointer returned by `ozma_gov_new`.
#[no_mangle]
pub unsafe extern "C" fn ozma_gov_free(governor: *mut Governor) {
    if !governor.is_null() {
        drop(Box::from_raw(governor));
    }
}

/// Feed one numeric sample and return the requested policy action.
///
/// # Safety
/// `governor` must be null or a valid live pointer created by `ozma_gov_new`.
#[no_mangle]
pub unsafe extern "C" fn ozma_gov_sample(
    governor: *mut Governor,
    now_ms: u64,
    heap_used: u64,
    heap_total: u64,
    external: u64,
    rss_bytes: u64,
) -> i32 {
    if governor.is_null() {
        return ACTION_NONE;
    }
    let governor = &mut *governor;
    let anonymous = read_anonymous_bytes().unwrap_or(rss_bytes);
    governor.observe(now_ms, heap_used, heap_total, external, anonymous)
}

/// Record whether the bridge applied the requested V8 policy mode.
///
/// # Safety
/// `governor` must be null or a valid live pointer created by `ozma_gov_new`.
#[no_mangle]
pub unsafe extern "C" fn ozma_gov_record_apply(
    governor: *mut Governor,
    enabled_mode: u32,
    ok: u32,
) {
    if governor.is_null() {
        return;
    }
    let governor = &mut *governor;
    governor.record_apply(enabled_mode != 0, ok != 0);
}

/// Disable the governor and request restore to default if needed.
///
/// # Safety
/// `governor` must be null or a valid live pointer created by `ozma_gov_new`.
#[no_mangle]
pub unsafe extern "C" fn ozma_gov_disable(
    governor: *mut Governor,
    now_ms: u64,
    exiting: u32,
) -> i32 {
    if governor.is_null() {
        return ACTION_NONE;
    }
    let governor = &mut *governor;
    governor.disable(now_ms, exiting != 0)
}

/// Copy the numeric statistics snapshot into `out`.
///
/// # Safety
/// `governor` and `out` must be null or valid live pointers.
#[no_mangle]
pub unsafe extern "C" fn ozma_gov_stats(
    governor: *const Governor,
    out: *mut OzmaGovernorStats,
) -> i32 {
    if governor.is_null() || out.is_null() {
        return 0;
    }
    *out = (*governor).stats();
    1
}

/// Return the currently applied policy mode (0 or 1), or -1 if invalid.
///
/// # Safety
/// `governor` must be null or a valid live pointer created by `ozma_gov_new`.
#[no_mangle]
pub unsafe extern "C" fn ozma_gov_applied_mode(governor: *const Governor) -> i32 {
    if governor.is_null() {
        return -1;
    }
    i32::from((*governor).applied_mode())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config() -> OzmaGovernorConfig {
        OzmaGovernorConfig {
            high_bytes: 1000,
            low_bytes: 500,
            max_duty_ms: 1000,
            cooldown_ms: 2000,
            interval_ms: 100,
        }
    }

    #[test]
    fn hysteresis_triggers_and_restores_below_low_watermark() {
        let mut governor = Governor::new(config()).unwrap();
        assert_eq!(governor.observe(0, 999, 1000, 0, 0), ACTION_NONE);
        assert_eq!(governor.observe(100, 1000, 1000, 0, 0), ACTION_ENABLE);
        governor.record_apply(true, true);
        assert!(governor.applied_mode());
        assert_eq!(governor.observe(200, 700, 800, 0, 0), ACTION_NONE);
        assert_eq!(governor.observe(300, 500, 600, 0, 0), ACTION_DISABLE);
        governor.record_apply(false, true);
        assert!(!governor.applied_mode());
        let stats = governor.stats();
        assert_eq!(stats.high_triggers, 1);
        assert_eq!(stats.low_restores, 1);
        assert_eq!(stats.apply_on_ok, 1);
        assert_eq!(stats.apply_off_ok, 1);
        assert_eq!(stats.state, STATE_DEFAULT);
        assert_eq!(stats.mode, 0);
    }

    #[test]
    fn duty_window_restores_and_cooldown_bounds_cost() {
        let mut governor = Governor::new(config()).unwrap();
        assert_eq!(governor.observe(100, 1200, 1200, 0, 0), ACTION_ENABLE);
        governor.record_apply(true, true);
        assert_eq!(governor.observe(600, 1200, 1200, 0, 0), ACTION_NONE);
        // 1000 ms after activation at 100 -> duty limit reached at 1100.
        assert_eq!(governor.observe(1100, 1200, 1200, 0, 0), ACTION_DISABLE);
        governor.record_apply(false, true);
        assert_eq!(governor.stats().state, STATE_COOLDOWN);
        assert_eq!(governor.stats().duty_restores, 1);
        assert_eq!(governor.stats().max_active_ms, 1000);
        assert_eq!(governor.stats().active_ms_total, 1000);
        // Pressure stays high during cooldown; no enable and block counted.
        assert_eq!(governor.observe(1200, 1200, 1200, 0, 0), ACTION_NONE);
        assert_eq!(governor.stats().cooldown_blocks, 1);
        assert_eq!(governor.observe(1600, 1200, 1200, 0, 0), ACTION_NONE);
        assert_eq!(governor.stats().cooldown_blocks, 2);
        // Cooldown ends at 3100 ms; still-high pressure triggers again.
        assert_eq!(governor.observe(3100, 1200, 1200, 0, 0), ACTION_ENABLE);
        governor.record_apply(true, true);
        assert_eq!(governor.stats().cooldown_expirations, 1);
        assert_eq!(governor.stats().high_triggers, 2);
    }

    #[test]
    fn cooldown_does_not_trigger_when_pressure_is_low() {
        let mut governor = Governor::new(config()).unwrap();
        assert_eq!(governor.observe(100, 1200, 1200, 0, 0), ACTION_ENABLE);
        governor.record_apply(true, true);
        assert_eq!(governor.observe(1100, 1200, 1200, 0, 0), ACTION_DISABLE);
        governor.record_apply(false, true);
        assert_eq!(governor.observe(3100, 100, 200, 0, 0), ACTION_NONE);
        assert_eq!(governor.stats().state, STATE_DEFAULT);
        assert_eq!(governor.stats().cooldown_expirations, 1);
        assert_eq!(governor.stats().high_triggers, 1);
    }

    #[test]
    fn disable_restores_default_and_stops_future_triggers() {
        let mut governor = Governor::new(config()).unwrap();
        assert_eq!(governor.observe(100, 1200, 1200, 0, 0), ACTION_ENABLE);
        governor.record_apply(true, true);
        assert_eq!(governor.disable(250, false), ACTION_DISABLE);
        governor.record_apply(false, true);
        assert_eq!(governor.stats().manual_restores, 1);
        assert_eq!(governor.stats().mode, 0);
        assert_eq!(governor.stats().enabled, 0);
        assert_eq!(governor.disable(300, true), ACTION_NONE);
        assert_eq!(governor.observe(400, 5000, 5000, 0, 0), ACTION_NONE);
        assert_eq!(governor.stats().exit_restores, 0);
        assert_eq!(governor.stats().high_triggers, 1);
        assert_eq!(governor.stats().active_ms_total, 150);
    }

    #[test]
    fn exit_disable_restores_and_counts_once() {
        let mut governor = Governor::new(config()).unwrap();
        assert_eq!(governor.observe(100, 1200, 1200, 0, 0), ACTION_ENABLE);
        governor.record_apply(true, true);
        assert_eq!(governor.disable(120, true), ACTION_DISABLE);
        governor.record_apply(false, true);
        assert_eq!(governor.stats().exit_restores, 1);
        assert_eq!(governor.disable(130, true), ACTION_NONE);
        assert_eq!(governor.stats().exit_restores, 1);
    }

    #[test]
    fn external_and_anonymous_pressure_participate() {
        let mut governor = Governor::new(config()).unwrap();
        assert_eq!(
            governor.observe(100, 400, 500, 600, 10),
            ACTION_ENABLE,
            "heapUsed + external reaches high watermark"
        );
        governor.record_apply(true, true);
        assert_eq!(governor.observe(200, 100, 100, 100, 999), ACTION_NONE);
        assert_eq!(governor.observe(300, 100, 100, 100, 1000), ACTION_NONE);
        let stats = governor.stats();
        assert_eq!(stats.peak_external_bytes, 600);
        assert_eq!(stats.peak_anon_bytes, 1000);
        assert_eq!(stats.peak_pressure_bytes, 1000);
    }

    #[test]
    fn failed_apply_disables_governor() {
        let mut governor = Governor::new(config()).unwrap();
        assert_eq!(governor.observe(100, 1200, 1200, 0, 0), ACTION_ENABLE);
        governor.record_apply(true, false);
        assert_eq!(governor.stats().apply_failures, 1);
        assert_eq!(governor.stats().enabled, 0);
        assert_eq!(governor.stats().mode, 0);
        assert_eq!(governor.observe(200, 5000, 5000, 0, 0), ACTION_NONE);
    }

    #[test]
    fn invalid_config_is_rejected() {
        let mut cfg = config();
        cfg.low_bytes = cfg.high_bytes;
        assert!(Governor::new(cfg).is_none());
        let mut cfg = config();
        cfg.max_duty_ms = 0;
        assert!(Governor::new(cfg).is_none());
        let mut cfg = config();
        cfg.interval_ms = 0;
        assert!(Governor::new(cfg).is_none());
    }

    #[test]
    fn smaps_parser_reads_anonymous_kib() {
        let text = "00400000-7fff0000 ---p 00000000 00:00 0\nRss: 123 kB\nAnonymous: 456 kB\n";
        assert_eq!(parse_smaps_rollup_anonymous_bytes(text), Some(456 * 1024));
        assert_eq!(parse_smaps_rollup_anonymous_bytes("Rss: 1 kB\n"), None);
    }
}
