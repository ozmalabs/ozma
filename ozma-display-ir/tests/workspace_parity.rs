// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException

use ozma_display_ir::{
    compute_cvt_rb_timing, split_monitor, CruEdidProfile, DesktopIconProfile, DesktopIconSlot,
    FreeSyncRangeSpec, HdrStaticMetadataSpec, HotkeyBinding, MagicMirrorRegion, MonitorFadingSpec,
    MonitorGeometry, MonitorHardwareConfig, MouseManagementSpec, PageGroupSpec, TaskbarPosition,
    TaskbarSpec, TitlebarButtonKind, TitlebarButtonSpec, WindowRule, WindowRuleAction,
    ZoneLayoutKind, ZoneLayoutSpec,
};

#[test]
fn fancyzones_layouts_resolve_and_snap() {
    let priority = ZoneLayoutSpec {
        id: "fz-priority".to_owned(),
        name: "Priority 3-Col".to_owned(),
        kind: ZoneLayoutKind::PriorityGrid,
        zone_count: 3,
        spacing_px: 16.0,
        sensitivity_radius_px: 20.0,
        custom_zones: vec![],
    };
    priority.validate().expect("priority layout validates");
    let zones = priority.resolve_zones(1920.0, 1080.0);
    assert_eq!(zones.len(), 3);
    // Center priority zone should be wider than left/right
    assert!(zones[1].width > zones[0].width);
    assert!((zones[1].width - zones[0].width * 2.0).abs() < 0.01);

    let snapped = priority
        .snap_point(960.0, 540.0, 1920.0, 1080.0)
        .expect("snaps to center zone");
    assert_eq!(snapped.id, "zone-1");
}

#[test]
fn magicmirror_regions_and_pages_parity() {
    let mm = ZoneLayoutSpec {
        id: "mm-layout".to_owned(),
        name: "MagicMirror".to_owned(),
        kind: ZoneLayoutKind::MagicMirrorRegions,
        zone_count: 13,
        spacing_px: 0.0,
        sensitivity_radius_px: 0.0,
        custom_zones: vec![],
    };
    mm.validate().expect("mm layout validates");
    let zones = mm.resolve_zones(1920.0, 1080.0);
    assert_eq!(zones.len(), MagicMirrorRegion::ALL.len());
    assert_eq!(zones[0].region, Some(MagicMirrorRegion::TopBar));
    assert_eq!(zones[5].region, Some(MagicMirrorRegion::MiddleCenter));

    let mut pages = PageGroupSpec {
        id: "mmm-pages".to_owned(),
        pages: vec![
            "home".to_owned(),
            "weather".to_owned(),
            "calendar".to_owned(),
        ],
        active_index: 0,
        rotate_interval_sec: 30,
    };
    assert_eq!(pages.next_page(), Some("weather"));
    assert_eq!(pages.next_page(), Some("calendar"));
    assert_eq!(pages.next_page(), Some("home"));
    assert_eq!(pages.prev_page(), Some("calendar"));
}

#[test]
fn displayfusion_monitor_split_and_window_rules() {
    let ultrawide = MonitorGeometry {
        id: "DP-1".to_owned(),
        x: 0.0,
        y: 0.0,
        width: 5120.0,
        height: 1440.0,
        scale: 1.0,
        primary: true,
        taskbar_enabled: true,
    };
    let splits = split_monitor(&ultrawide, 1, 2);
    assert_eq!(splits.len(), 2);
    assert_eq!(splits[0].width, 2560.0);
    assert_eq!(splits[1].x, 2560.0);
    assert!(splits[0].primary);
    assert!(!splits[1].primary);

    let rule = WindowRule {
        id: "move-terminal".to_owned(),
        match_app_id: Some("alacritty".to_owned()),
        match_title_contains: Some("ozma".to_owned()),
        action: WindowRuleAction::SnapToZone,
        target_id: Some("zone-1".to_owned()),
    };
    assert!(rule.matches("Alacritty", "ozma-dev"));
    assert!(!rule.matches("firefox", "ozma-dev"));
}

#[test]
fn cru_cvt_rb_timing_and_full_displayfusion_profile() {
    let timing = compute_cvt_rb_timing(2560, 1440, 144.0);
    assert_eq!(timing.h_total(), 2720);
    assert!(timing.refresh_hz() > 140.0 && timing.refresh_hz() < 148.0);

    let cru = CruEdidProfile {
        vendor_id: "OZM".to_owned(),
        product_code: 0x1337,
        monitor_name: "Ozma OLED 144".to_owned(),
        detailed_timings: vec![timing],
        freesync_range: Some(FreeSyncRangeSpec {
            min_hz: 48,
            max_hz: 144,
            lfc_supported: true,
        }),
        hdr_metadata: Some(HdrStaticMetadataSpec {
            eotf_pq: true,
            max_luminance_nits: 1000.0,
            min_luminance_nits: 0.001,
            max_fall_nits: 400.0,
        }),
        audio_channels: 2,
        max_tmds_clock_mhz: 600,
    };
    let encoded = serde_json::to_string(&cru).expect("serializes CRU");
    let decoded: CruEdidProfile = serde_json::from_str(&encoded).expect("deserializes CRU");
    assert_eq!(cru, decoded);

    let tb = TaskbarSpec {
        monitor_id: "DP-1".to_owned(),
        enabled: true,
        position: TaskbarPosition::Bottom,
        auto_hide: false,
        show_clock: true,
        show_tray: true,
        pinned_apps: vec!["ozma-terminal".to_owned()],
    };
    let btn = TitlebarButtonSpec {
        kind: TitlebarButtonKind::MoveNextMonitor,
        enabled: true,
        hotkey: Some("Ctrl+Alt+Right".to_owned()),
    };
    let fading = MonitorFadingSpec {
        enabled: true,
        dim_inactive_monitors: true,
        dim_opacity: 0.35,
        exclude_active_window: true,
    };
    let mouse = MouseManagementSpec {
        lock_cursor_to_monitor: false,
        sticky_edges_px: 12.0,
        wrap_edges: true,
    };
    let hotkey = HotkeyBinding {
        id: "hk-1".to_owned(),
        accelerator: "Win+Shift+Right".to_owned(),
        action: WindowRuleAction::MoveToMonitor,
        target_id: Some("DP-2".to_owned()),
    };
    let icons = DesktopIconProfile {
        id: "icons-1".to_owned(),
        name: "Work".to_owned(),
        monitor_id: "DP-1".to_owned(),
        icons: vec![DesktopIconSlot {
            name: "Home".to_owned(),
            x: 32.0,
            y: 32.0,
        }],
    };
    let hw = MonitorHardwareConfig {
        monitor_id: "DP-1".to_owned(),
        width: 2560,
        height: 1440,
        refresh_hz: 144.0,
        bit_depth: 10,
        rotation_deg: 0,
        scale_percent: 100,
        hdr_enabled: true,
        vrr_enabled: true,
        bezel_px: 8,
        primary: true,
    };
    assert!(tb.enabled && btn.enabled && fading.dim_opacity < 0.5 && mouse.wrap_edges);
    assert_eq!(hotkey.action, WindowRuleAction::MoveToMonitor);
    assert_eq!(icons.icons.len(), 1);
    assert_eq!(hw.bit_depth, 10);
}
