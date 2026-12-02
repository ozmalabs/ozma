// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException

use ozma_display_ir::{
    split_monitor, MagicMirrorRegion, MonitorGeometry, PageGroupSpec, WindowRule,
    WindowRuleAction, ZoneLayoutKind, ZoneLayoutSpec,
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
        pages: vec!["home".to_owned(), "weather".to_owned(), "calendar".to_owned()],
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
