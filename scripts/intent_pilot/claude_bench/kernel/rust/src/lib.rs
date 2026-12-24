//! Generated standalone candidate for the diff mod's pure layout truncation
//! computation.  `generated.rs` is produced by the Rust-owned constrained
//! recognizer in `generator.rs` from raw tree-sitter AST input supplied by
//! `../generate.py`; this file re-exports the candidate and checks equivalence.

#[cfg(feature = "generated")]
pub mod generated;
pub mod generator;

#[cfg(feature = "generated")]
pub use generated::{
    cell_width, charged_width, truncate_start, FIRST_WIDE_POINT, WIDE_RANGES, ZERO_WIDTH_RANGES,
};

#[cfg(all(test, feature = "generated"))]
mod tests {
    use super::*;
    use std::borrow::Cow;

    /// Direct, allocation-heavy translation of the reviewed TypeScript loop,
    /// used only as an independent check of the borrowed/reduced-copy path.
    fn naive_truncate_start(text: &str, cells: usize) -> String {
        if charged_width(text) <= cells {
            return text.to_owned();
        }
        let characters: Vec<char> = text.chars().collect();
        let mut kept = String::new();
        for at in (0..characters.len()).rev() {
            let mut candidate = String::new();
            candidate.push(characters[at]);
            candidate.push_str(&kept);
            if charged_width(&candidate) + 1 > cells {
                break;
            }
            kept = candidate;
        }
        format!("…{kept}")
    }

    #[test]
    fn upstream_truncate_start_examples() {
        assert!(matches!(
            truncate_start("src/a.ts", 20),
            Cow::Borrowed("src/a.ts")
        ));
        let cut = truncate_start("very/long/leading/dirs/file.ts", 12);
        assert!(matches!(cut, Cow::Owned(_)));
        assert_eq!(cut.as_ref(), "…irs/file.ts");
        let padded = format!("src/{}x.ts", "\u{0301}".repeat(2000));
        let cut = truncate_start(&padded, 20);
        assert!(matches!(cut, Cow::Owned(_)));
        assert!(cut.starts_with('…'));
        assert!(cut.ends_with("x.ts"));
        assert!(cut.chars().count() <= 20);
        assert!(charged_width(&cut) <= 20);
    }

    #[test]
    fn width_tables_match_reviewed_ts_ranges() {
        assert_eq!(cell_width("abc"), 3);
        assert_eq!(cell_width("\u{0301}"), 0);
        assert_eq!(charged_width("\u{0301}"), 1);
        assert_eq!(cell_width("日本語"), 6);
        // The reviewed table covers 0x1f300..0x1f64f and 0x1f900..0x1f9ff.
        assert_eq!(cell_width("😀"), 2);
        assert_eq!(cell_width("🚀"), 1);
        assert_eq!(cell_width("\u{200b}"), 0);
        assert_eq!(charged_width("\u{200b}"), 1);
        assert_eq!(cell_width("\u{02ff}"), 1);
        assert_eq!(cell_width("\u{0300}"), 0);
        assert_eq!(cell_width("\u{02ff}\u{0300}日😀"), 5);
    }

    #[test]
    fn borrowed_iff_fits_and_matches_naive_translation() {
        let alphabet: Vec<char> = "ab/._-0123"
            .chars()
            .chain([
                ' ', '日', '本', '🚀', '\u{0301}', '\u{200b}', '\u{fe0f}', 'Ａ', 'é',
            ])
            .collect();
        let mut state: u64 = 0x9e37_79b9_7f4a_7c15;
        let mut next = || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        for _ in 0..4000 {
            let len = (next() % 55) as usize;
            let mut text = String::new();
            for _ in 0..len {
                text.push(alphabet[(next() as usize) % alphabet.len()]);
            }
            let cells = (next() % 48) as usize;
            let expected = naive_truncate_start(&text, cells);
            let actual = truncate_start(&text, cells);
            assert_eq!(actual.as_ref(), expected, "text={text:?} cells={cells}");
            if charged_width(&text) <= cells {
                assert!(matches!(actual, Cow::Borrowed(_)));
            } else {
                assert!(matches!(actual, Cow::Owned(_)));
                if cells >= 1 {
                    assert!(charged_width(&actual) <= cells);
                }
            }
        }
    }
}
