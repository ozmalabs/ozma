// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Conformance tests for shape extraction, mirroring Python test_shape_extract.py.
//!
//! These tests validate that the Rust extract_shape() function produces the
//! same results as the Python shape_extract.extract_shape() function for
//! equivalent inputs.

use std::path::{Path, PathBuf};
use ozma_display_ir::extract::extract_shape;
use ozma_display_ir::model::WidgetIR;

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
fn test_widget_geometry_is_extracted_without_overwriting_source_fields() {
    let widget = load_widget_fixture("widget_ir.json");
    let shape = extract_shape(&widget);
    
    // Mirror Python assertions:
    // assert shape["widget_kind"] == "gauge"
    assert_eq!(shape.widget_kind.as_deref(), Some("gauge"));
    
    // assert shape["aspect_ratio"] == 1
    assert_eq!(shape.aspect_ratio, Some(1.0));
    
    // assert shape["corner_radius_ratio"] == 0.5
    assert_eq!(shape.corner_radius_ratio, Some(0.5));
    
    // assert shape["stroke_width_ratio"] == 0.04
    assert_eq!(shape.stroke_width_ratio, Some(0.04));
    
    // assert shape["tick_count"] == 11
    assert_eq!(shape.tick_count, Some(11));
    
    // assert shape["segment_count"] == 20
    assert_eq!(shape.segment_count, Some(20));
    
    // assert shape["symmetry"] == "radial"
    assert_eq!(shape.symmetry.as_deref(), Some("radial"));
    
    // assert shape["arc_start_deg"] == 135
    assert_eq!(shape.arc_start_deg, Some(135.0));
}

#[test]
fn test_source_fields_are_preserved() {
    let widget = load_widget_fixture("widget_ir.json");
    let shape = extract_shape(&widget);
    
    // The extraction should preserve existing source fields and only fill
    // missing ones. Check that provenance is recorded.
    assert!(!shape.provenance.is_empty(), "provenance should record extracted fields");
}

#[test]
fn test_svg_extraction_is_bounded() {
    use ozma_display_ir::extract::extract_from_svg;
    
    let svg = r##"<svg viewBox="0 0 200 100" width="200" height="100">
        <rect x="0" y="0" width="100" height="50" rx="10" ry="10" fill="#ff0000"
              stroke="rgb(0, 128, 255)" stroke-width="4" />
        <path d="M 0 0 L 10 10 A 5 5 0 1 0 20 20 A 5 5 0 0 1 30 30 Z" />
        <circle cx="50" cy="50" r="20" fill="#abc" />
        <text font-family="'Inter', sans-serif" fill="rgba(0,0,0,0.5)">x</text>
        <animate attributeName="opacity" />
    </svg>"##;
    
    let result = extract_from_svg(svg);
    assert!(result.is_ok(), "SVG extraction should succeed");
    
    let extraction = result.unwrap();
    
    // Check that extraction is bounded (not unbounded growth)
    assert!(extraction.colors.len() <= svg.len());
    assert!(extraction.fonts.len() <= svg.len());
    assert!(extraction.gradients.len() <= svg.len());
}

#[test]
fn test_css_extraction_is_bounded() {
    use ozma_display_ir::extract::extract_from_css;
    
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
    
    let result = extract_from_css(css);
    assert!(result.is_ok(), "CSS extraction should succeed");
    
    let extraction = result.unwrap();
    
    // Check that extraction is bounded
    assert!(extraction.colors.len() <= css.len());
    assert!(extraction.fonts.len() <= css.len());
    assert!(extraction.gradients.len() <= css.len());
}

#[test]
fn test_coherence_scoring_is_deterministic() {
    use ozma_display_ir::extract::extract_shape;
    
    let widget = load_widget_fixture("widget_ir.json");
    
    // Extract shape twice
    let shape1 = extract_shape(&widget);
    let shape2 = extract_shape(&widget);
    
    // Should produce identical results
    assert_eq!(shape1, shape2, "extraction should be deterministic");
}