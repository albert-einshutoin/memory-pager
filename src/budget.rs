//! Token counting for the context budget.
//!
//! Count rendered snippets, including their headers. The chat template,
//! question, response reserve and JSON envelope are outside this budget.
/// Counts the tokens a model would see for `text`.
///
/// Contract with [`crate::assemble`]: any counter is accepted, including ones
/// that are not additive across snippets (BPE merges) or that charge a fixed
/// cost even for empty text. Assembly re-counts the full rendered context and
/// drops trailing snippets until `count(render) <= budget`. The empty render is
/// counted only when packing and trimming leave no snippet: only then, and
/// only if that empty render still exceeds the budget, does assembly return
/// [`crate::Error::BudgetUnsatisfiable`]. A counter that charges more for
/// empty text than for some snippet can therefore still yield a non-empty
/// `Ok` context. Either way, an `Ok` context never exceeds its budget.
/// Per-snippet costs are summed with overflow checks; a sum that would
/// overflow counts as over budget.
pub trait TokenCounter {
    /// Stable id recorded in the assembled context, e.g. `utf8-bytes`.
    fn id(&self) -> &str;
    /// Token count of `text`.
    fn count(&self, text: &str) -> usize;
}

/// Fallible counters report encoding errors during assembly.
pub trait Measure {
    fn unit(&self) -> &str;
    fn try_count(&self, text: &str) -> crate::Result<usize>;
}

impl<T: TokenCounter + ?Sized> Measure for T {
    fn unit(&self) -> &str {
        self.id()
    }
    fn try_count(&self, text: &str) -> crate::Result<usize> {
        Ok(self.count(text))
    }
}

/// Default: one token per UTF-8 byte of the rendered context.
///
/// This is an upper bound only for byte-level tokenizers whose pre-processing
/// adds no bytes to the input and that add no special tokens: then every token
/// covers at least one input byte. It is **not** a bound in general. For
/// example, GPT-2's `ByteLevel` pre-tokenizer with `add_prefix_space` turns
/// `"\n"` (1 byte) into 2 tokens (`Ġ`, `Ċ`). Chat-template and special tokens
/// are also outside this count. Use a model tokenizer counter when
/// the exact count matters.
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

/// Count with a local Hugging Face tokenizer. No padding, truncation or added
/// special tokens. Identity includes the digest of the tokenizer bytes.
#[cfg(feature = "candle")]
pub struct ModelCounter {
    tokenizer: tokenizers::Tokenizer,
    id: String,
}

#[cfg(feature = "candle")]
impl ModelCounter {
    pub fn load(path: &std::path::Path) -> crate::Result<Self> {
        let bytes = std::fs::read(path).map_err(crate::error::io_at(path))?;
        let mut tokenizer = tokenizers::Tokenizer::from_bytes(&bytes)
            .map_err(|e| crate::Error::Invalid(e.to_string()))?;
        tokenizer
            .with_padding(None)
            .with_truncation(None)
            .map_err(|e| crate::Error::Invalid(e.to_string()))?;
        let id = format!(
            "hf-blake3:{}",
            crate::evidence::to_hex(&crate::evidence::blake3(&bytes))
        );
        Ok(Self { tokenizer, id })
    }
}
#[cfg(feature = "candle")]
impl Measure for ModelCounter {
    fn unit(&self) -> &str {
        &self.id
    }
    fn try_count(&self, text: &str) -> crate::Result<usize> {
        self.tokenizer
            .encode(text, false)
            .map(|v| v.len())
            .map_err(|e| crate::Error::Invalid(e.to_string()))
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
