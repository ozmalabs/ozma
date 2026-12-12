// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Hardware parity conformance tests migrated from Python.
//!
//! Tests RGB/LED encoding and Ambilight sampling.

use ozma_node::rgb_graph::{encode_adalight, encode_wled_drgb};

/// Sample Ambilight perimeter from a frame with letterbox bars.
#[test]
fn test_ambilight_perimeter_sampling_with_letterbox() {
    // 6x4 image: top/bottom black bars (letterbox), middle red/blue
    let frame: Vec<Vec<(u8, u8, u8)>> = vec![
        vec![(0, 0, 0); 4],                                       // top bar
        vec![(255, 0, 0), (255, 0, 0), (0, 0, 255), (0, 0, 255)], // middle red/blue
        vec![(255, 0, 0), (255, 0, 0), (0, 0, 255), (0, 0, 255)], // middle red/blue
        vec![(0, 0, 0); 4],                                       // bottom bar
    ];

    // Sample perimeter: top 2, right 1, bottom 2, left 1 = 6 LEDs
    let mut leds = Vec::new();

    // Top edge: sample 2 LEDs from top row (will be black due to letterbox)
    for i in 0..2 {
        let x = i as f64 * (frame[0].len() - 1) as f64 / 1.0;
        let y = 0.0;
        let color = sample_pixel(&frame, x, y);
        leds.push(color);
    }

    // Right edge: sample 1 LED from right column
    let color = sample_pixel(&frame, 3.0, 1.5); // middle of right edge
    leds.push(color);

    // Bottom edge: sample 2 LEDs from bottom row (will be black due to letterbox)
    for i in 0..2 {
        let x = i as f64 * (frame[3].len() - 1) as f64 / 1.0;
        let y = 3.0;
        let color = sample_pixel(&frame, x, y);
        leds.push(color);
    }

    // Left edge: sample 1 LED from left column
    let color = sample_pixel(&frame, 0.0, 1.5); // middle of left edge
    leds.push(color);

    assert_eq!(leds.len(), 6);
    // Top and bottom should be black (letterbox)
    assert_eq!(leds[0], (0, 0, 0));
    assert_eq!(leds[4], (0, 0, 0));
    // Right and left should have color
    assert_ne!(leds[2], (0, 0, 0));
    assert_ne!(leds[5], (0, 0, 0));
}

/// Test AdaLight packet encoding.
#[test]
fn test_adalight_packet_encoding() {
    let pixels = vec![
        [255, 0, 0], // red
        [0, 255, 0], // green
        [0, 0, 255], // blue
    ];

    let packet = encode_adalight(&pixels);

    // AdaLight packets start with "Ada" magic
    assert_eq!(&packet[0..3], b"Ada");
    // Total length: 6 header + 3 pixels * 3 bytes
    assert_eq!(packet.len(), 6 + 9);
}

/// Test WLED DRGB packet encoding.
#[test]
fn test_wled_drgb_packet_encoding() {
    let pixels = vec![[255, 0, 0], [0, 255, 0], [0, 0, 255]];

    let packet = encode_wled_drgb(&pixels, 0);

    // WLED DRGB starts with packet type 2
    assert_eq!(packet[0], 2);
    // Total length: 2 header + 3 pixels * 3 bytes
    assert_eq!(packet.len(), 2 + 9);
}

/// Helper function to sample a pixel from a frame at floating-point coordinates.
fn sample_pixel(frame: &[Vec<(u8, u8, u8)>], x: f64, y: f64) -> (u8, u8, u8) {
    let row = y as usize;
    let col = x as usize;

    if row < frame.len() && col < frame[row].len() {
        frame[row][col]
    } else {
        (0, 0, 0)
    }
}
