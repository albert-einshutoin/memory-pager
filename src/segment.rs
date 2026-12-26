//! Passage segmentation: splits a document into retrievable byte ranges.
//!
//! `paragraph-v2`: a passage is a run of consecutive non-blank lines
//! (line endings included), split at line boundaries once it would exceed
//! [`MAX_PASSAGE_BYTES`]. A single line longer than the cap is split too, at a
//! char boundary, preferably right after whitespace or punctuation, so no
//! passage is ever longer than the cap. Embedders rely on that bound: a
//! passage past their input limit would be truncated and its tail would not
//! be searchable.

use std::ops::Range;

/// Segmenter identity recorded in the index so re-indexing is detectable.
pub const SEGMENTER: &str = "paragraph-v2";

/// Hard cap on passage size in bytes.
pub const MAX_PASSAGE_BYTES: usize = 480;

/// Returns passage byte ranges within `text`, in order, non-overlapping and
/// each at most [`MAX_PASSAGE_BYTES`] long.
pub fn passages(text: &str) -> Vec<Range<usize>> {
    bounded_passages(text, usize::MAX)
}

pub(crate) fn bounded_passages(text: &str, limit: usize) -> Vec<Range<usize>> {
    let mut out = Vec::new();
    let mut current: Option<Range<usize>> = None;
    let mut start = 0;
    for line in text.split_inclusive('\n') {
        if out.len() > limit {
            break;
        }
        let line_range = start..start + line.len();
        start = line_range.end;
        if line.trim().is_empty() {
            out.extend(current.take());
            continue;
        }
        for piece in pieces(text, line_range) {
            current = Some(match current.take() {
                Some(open) if piece.end - open.start <= MAX_PASSAGE_BYTES => open.start..piece.end,
                Some(open) => {
                    out.push(open);
                    piece
                }
                None => piece,
            });
        }
    }
    out.extend(current);
    out
}

/// Splits `line` into consecutive ranges of at most [`MAX_PASSAGE_BYTES`].
fn pieces(text: &str, line: Range<usize>) -> Vec<Range<usize>> {
    let mut out = Vec::new();
    let mut start = line.start;
    while line.end - start > MAX_PASSAGE_BYTES {
        let end = break_before(text, start, start + MAX_PASSAGE_BYTES);
        out.push(start..end);
        start = end;
    }
    out.push(start..line.end);
    out
}

/// The best end for a piece starting at `start` and ending at or before
/// `limit`: right after the last whitespace or punctuation in the second
/// half of the window, else the last char boundary.
fn break_before(text: &str, start: usize, limit: usize) -> usize {
    let mut end = limit;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    let mut half = start + (end - start) / 2;
    while !text.is_char_boundary(half) {
        half += 1;
    }
    text[half..end]
        .char_indices()
        .filter(|&(_, c)| c.is_whitespace() || is_break_punctuation(c))
        .map(|(offset, c)| half + offset + c.len_utf8())
        .next_back()
        .filter(|&at| at > start)
        .unwrap_or(end)
}

fn is_break_punctuation(c: char) -> bool {
    matches!(
        c,
        '。' | '、'
            | '．'
            | '，'
            | '！'
            | '？'
            | '」'
            | '』'
            | '）'
            | '.'
            | ','
            | '!'
            | '?'
            | ';'
            | ')'
    )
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
    fn splits_an_oversized_line_at_char_boundaries_and_keeps_every_byte() {
        // 2,600 bytes of 3-byte characters with no line break, as in a long
        // pasted Japanese paragraph; only the tail differs between documents.
        let text = format!("{}料理の話", "猫 ".repeat(650));
        let ranges = passages(&text);
        assert!(ranges.len() > 1);
        let mut end = 0;
        for range in &ranges {
            assert_eq!(range.start, end, "ranges must be contiguous");
            assert!(range.len() <= MAX_PASSAGE_BYTES, "{}", range.len());
            assert!(text.is_char_boundary(range.start) && text.is_char_boundary(range.end));
            end = range.end;
        }
        assert_eq!(end, text.len());
        assert!(text[ranges.last().unwrap().clone()].ends_with("料理の話"));
    }

    #[test]
    fn prefers_breaking_after_whitespace_or_punctuation() {
        let text = "あ".repeat(100) + "。" + &"い".repeat(100);
        let ranges = passages(&text);
        assert_eq!(texts(&text, &ranges)[0], "あ".repeat(100) + "。");
    }
}
