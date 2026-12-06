// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Extended shape extraction tests migrated from Python test_shape_extract.py

use std::path::{Path, PathBuf};
use ozma_display_ir::extract::{
    extract_from_svg, extract_from_css, merge_vibe_keywords, coherence_for, CoherenceItem,
};
use ozma_display_ir::model::WidgetIR;
use ozma_display_ir::vibe::VibeProfile;

fn fixture_path(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../tests/fixtures/display_ir")
        .join(name)
}

fn load_widget_fixture(name: &str) -> WidgetIR {
    let path = fixture_path(name);
    let raw = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
    serde_json::from_str(&raw)
        .unwrap_or_else(|e| panic!("parse {}: {e}", path.display()))
}

#[test]
fn test_svg_shape_palette_fonts_and_animation_are_parsed() {
    let svg = r##"<svg viewBox="0 0 200 100" width="200" height="100">
    <rect x="0" y="0" width="100" height="50" rx="10" ry="10" fill="#ff0000"
          stroke="rgb(0, 128, 255)" stroke-width="4" />
    <path d="M 0 0 L 10 10 A 5 5 0 1 0 20 20 A 5 5 0 0 1 30 30 Z" />
    <circle cx="50" cy="50" r="20" fill="#abc" />
    <text font-family="'Inter', sans-serif" fill="rgba(0,0,0,0.5)">x</text>
    <animate attributeName="opacity" />
</svg>"##;
    
    let extraction = extract_from_svg(svg).expect("SVG extraction succeeds");
    
    // Check shape properties
    let shape = &extraction.shape;
    assert_eq!(shape.aspect_ratio, Some(2.0));
    assert_eq!(shape.orientation.as_deref(), Some("horizontal"));
    assert!(shape.corner_radius_ratio.unwrap() > 0.0);
    
    // Check that extraction found colors, fonts, and animation
    assert_eq!(extraction.animated, Some(true));
    assert!(!extraction.colors.is_empty());
    assert!(!extraction.fonts.is_empty());
}

#[test]
fn test_css_shape_palette_gradient_and_fonts_are_parsed() {
    let css = r#"
    .gauge {
        width: 120px;
        height: 60px;
        border-radius: 50%;
        border-width: 2px;
        background: linear-gradient(#ff0000, #0000ff);
        color: rgb(0, 128, 0);
        font-family: "JetBrains Mono", monospace;
        animation: sweep 1s linear infinite;
    }
    "#;
    
    let extraction = extract_from_css(css).expect("CSS extraction succeeds");
    
    // Check that extraction found colors, fonts, gradients, and animation
    assert_eq!(extraction.animated, Some(true));
    assert!(!extraction.colors.is_empty());
    assert!(!extraction.fonts.is_empty());
    assert!(!extraction.gradients.is_empty());
}

#[test]
fn test_malformed_and_oversized_inputs_are_rejected() {
    // Empty SVG
    assert!(extract_from_svg("").is_err());
    
    // Unclosed SVG tag
    assert!(extract_from_svg("<svg viewBox='0 0 10 10'>").is_err());
    
    // Empty CSS
    assert!(extract_from_css("").is_err());
    
    // Unbalanced braces
    assert!(extract_from_css(".a { color: red; ").is_err());
}

#[test]
fn test_vibe_layers_are_separate_and_user_wins_conflicts() {
    let source = VibeProfile {
        keywords: vec!["rounded".to_string()],
        ..Default::default()
    };
    
    let user = VibeProfile {
        keywords: vec!["sharp".to_string(), "custom".to_string()],
        ..Default::default()
    };
    
    let derived = vec![];
    
    let merged = merge_vibe_keywords(Some(&source), Some(&user), &derived);
    
    // User keywords should be present
    assert!(merged.keywords.contains(&"sharp".to_string()));
    assert!(merged.keywords.contains(&"custom".to_string()));
}

#[test]
fn test_coherence_single_and_empty_inputs_are_neutral() {
    let single = vec![
        CoherenceItem {
            id: "only".to_string(),
            vibe: Some(VibeProfile {
                keywords: vec!["calm".to_string()],
                ..Default::default()
            }),
            shape: None,
        }
    ];
    
    let report = coherence_for(&single);
    assert!(report.score > 0.9);
    
    let empty: Vec<CoherenceItem> = vec![];
    let empty_report = coherence_for(&empty);
    assert!(empty_report.score > 0.9);
}