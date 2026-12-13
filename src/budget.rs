//! Token counting for the context budget.
//!
//! The context budget is expressed in tokens. Which tokenizer counts them is
//! pluggable through [`TokenCounter`]: the skeleton ships two counters that
//! need no model files, and a model tokenizer (e.g. a local `tokenizer.json`)
//! is planned as another implementation of the same trait.

/// Counts the tokens a model would see for `text`.
///
/// [`crate::assemble`] re-counts the full rendered context with this counter
/// and drops trailing snippets until it fits, so the budget holds even when
/// counts are not additive across snippets (as with BPE merges).
pub trait TokenCounter {
    /// Stable id recorded in the assembled context, e.g. `utf8-bytes`.
    fn id(&self) -> &str;
    /// Token count of `text`.
    fn count(&self, text: &str) -> usize;
}

/// Conservative default: one token per UTF-8 byte.
///
/// For byte-level BPE tokenizers every token covers at least one byte of the
/// input, so this never undercounts the text itself (special or chat-template
/// tokens are outside the context and not counted).
#[derive(Debug, Clone, Copy, Default)]
pub struct Utf8Bytes;

impl TokenCounter for Utf8Bytes {
    fn id(&self) -> &'static str {
        "utf8-bytes"
    }

    fn count(&self, text: &str) -> usize {
        text.len()
    }
}

/// One token per Unicode scalar value. Not an upper bound for real
/// tokenizers; kept so evaluation can match `OneComp`'s "request chars".
#[derive(Debug, Clone, Copy, Default)]
pub struct Chars;

impl TokenCounter for Chars {
    fn id(&self) -> &'static str {
        "chars"
    }

    fn count(&self, text: &str) -> usize {
        text.chars().count()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utf8_bytes_counts_multibyte_text_conservatively() {
        assert_eq!(Utf8Bytes.count("abc"), 3);
        assert_eq!(Utf8Bytes.count("容量"), 6);
        assert_eq!(Utf8Bytes.id(), "utf8-bytes");
    }

    #[test]
    fn chars_counts_scalar_values() {
        assert_eq!(Chars.count("容量"), 2);
        assert_eq!(Chars.id(), "chars");
    }
}
