//! Passage segmentation: splits a document into retrievable byte ranges.
//!
//! `paragraph-v1`: a passage is a run of consecutive non-blank lines
//! (line endings included), split at line boundaries once it would exceed
//! [`MAX_PASSAGE_BYTES`]. A single line longer than the cap stays whole.

use std::ops::Range;

/// Segmenter identity recorded in the index so re-indexing is detectable.
pub const SEGMENTER: &str = "paragraph-v1";

/// Soft cap on passage size in bytes.
pub const MAX_PASSAGE_BYTES: usize = 480;

/// Returns passage byte ranges within `text`, in order, non-overlapping.
pub fn passages(text: &str) -> Vec<Range<usize>> {
    let mut out = Vec::new();
    let mut current: Option<Range<usize>> = None;
    let mut start = 0;
    for line in text.split_inclusive('\n') {
        let line_range = start..start + line.len();
        start = line_range.end;
        if line.trim().is_empty() {
            out.extend(current.take());
            continue;
        }
        current = Some(match current.take() {
            Some(open) if line_range.end - open.start <= MAX_PASSAGE_BYTES => {
                open.start..line_range.end
            }
            Some(open) => {
                out.push(open);
                line_range
            }
            None => line_range,
        });
    }
    out.extend(current);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texts<'a>(text: &'a str, ranges: &[Range<usize>]) -> Vec<&'a str> {
        ranges.iter().map(|r| &text[r.clone()]).collect()
    }

    #[test]
    fn splits_on_blank_lines_and_keeps_line_endings() {
        let text = "alpha one\nalpha two\n\n  \nbeta\r\n";
        let ranges = passages(text);
        assert_eq!(texts(text, &ranges), ["alpha one\nalpha two\n", "beta\r\n"]);
    }

    #[test]
    fn handles_missing_final_newline_and_empty_input() {
        assert_eq!(texts("a\nb", &passages("a\nb")), ["a\nb"]);
        assert_eq!(passages(""), [] as [Range<usize>; 0]);
        assert_eq!(passages("\n\n"), [] as [Range<usize>; 0]);
    }

    #[test]
    fn caps_long_paragraphs_at_line_boundaries() {
        let line = format!("{}\n", "x".repeat(100));
        let text = line.repeat(10);
        let ranges = passages(&text);
        assert!(ranges.len() > 1);
        for range in &ranges {
            assert!(range.len() <= MAX_PASSAGE_BYTES);
            assert_eq!(range.len() % line.len(), 0);
        }
        assert_eq!(ranges.last().unwrap().end, text.len());
    }

    #[test]
    fn keeps_an_oversized_single_line_whole() {
        let text = "y".repeat(MAX_PASSAGE_BYTES * 2);
        assert_eq!(passages(&text), vec![0..text.len()]);
    }
}
