//! Lexical retrieval: a tokenizer and Okapi BM25 over passage term counts.
//! No embeddings and no network; this is the skeleton's stand-in ranker.

use std::collections::{BTreeMap, HashMap};

/// Tokenizer identity recorded in the index.
pub const TOKENIZER: &str = "unicode-alnum-lower-v1";

/// BM25 term-frequency saturation.
pub const BM25_K1: f64 = 1.2;
/// BM25 length normalisation.
pub const BM25_B: f64 = 0.75;

/// Splits on non-alphanumeric chars and lowercases.
///
/// CJK text without spaces becomes one token per run; a real segmenter is an
/// open decision (see docs/DESIGN.md).
pub fn tokenize(text: &str) -> impl Iterator<Item = String> + '_ {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|token| !token.is_empty())
        .map(str::to_lowercase)
}

/// Term counts for one passage, sorted for deterministic serialisation.
pub fn term_counts(text: &str) -> BTreeMap<String, u32> {
    tokenize(text).fold(BTreeMap::new(), |mut counts, token| {
        *counts.entry(token).or_insert(0) += 1;
        counts
    })
}

/// BM25 scorer over a fixed passage collection.
pub struct Bm25<'a> {
    passages: Vec<&'a BTreeMap<String, u32>>,
    lengths: Vec<f64>,
    avg_len: f64,
    doc_freq: HashMap<&'a str, usize>,
}

impl<'a> Bm25<'a> {
    /// Builds collection statistics.
    pub fn new(passages: impl IntoIterator<Item = &'a BTreeMap<String, u32>>) -> Self {
        let passages: Vec<_> = passages.into_iter().collect();
        let lengths: Vec<f64> = passages
            .iter()
            .map(|terms| f64::from(terms.values().sum::<u32>()))
            .collect();
        let avg_len = if lengths.is_empty() {
            0.0
        } else {
            lengths.iter().sum::<f64>() / lengths.len() as f64
        };
        let mut doc_freq = HashMap::new();
        for terms in &passages {
            for term in terms.keys() {
                *doc_freq.entry(term.as_str()).or_insert(0) += 1;
            }
        }
        Self {
            passages,
            lengths,
            avg_len,
            doc_freq,
        }
    }

    /// Scores every passage; returns `(passage index, score)` for score > 0,
    /// best first, ties broken by passage index.
    pub fn rank(&self, query: &str) -> Vec<(usize, f64)> {
        let mut terms: Vec<String> = tokenize(query).collect();
        terms.sort();
        terms.dedup();
        let n = self.passages.len() as f64;
        let mut scored: Vec<(usize, f64)> = self
            .passages
            .iter()
            .enumerate()
            .map(|(index, counts)| {
                let norm =
                    BM25_K1 * (1.0 - BM25_B + BM25_B * self.lengths[index] / self.avg_len.max(1.0));
                let score = terms
                    .iter()
                    .filter_map(|term| {
                        let tf = f64::from(*counts.get(term)?);
                        let df = *self.doc_freq.get(term.as_str())? as f64;
                        let idf = ((n - df + 0.5) / (df + 0.5) + 1.0).ln();
                        Some(idf * tf * (BM25_K1 + 1.0) / (tf + norm))
                    })
                    .sum::<f64>();
                (index, score)
            })
            .filter(|(_, score)| *score > 0.0)
            .collect();
        scored.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
        scored
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokenizes_lowercase_alnum() {
        let tokens: Vec<_> = tokenize("Disk-full ERROR on node_7!").collect();
        assert_eq!(tokens, ["disk", "full", "error", "on", "node", "7"]);
    }

    #[test]
    fn ranks_matching_passages_first_and_drops_non_matches() {
        let docs = [
            term_counts("the cache warmed up"),
            term_counts("disk full on volume two, disk alarm"),
            term_counts("disk check passed"),
        ];
        let ranked = Bm25::new(&docs).rank("disk full");
        let order: Vec<_> = ranked.iter().map(|(index, _)| *index).collect();
        assert_eq!(order, [1, 2]);
    }

    #[test]
    fn empty_query_or_collection_yields_nothing() {
        let docs = [term_counts("alpha")];
        assert!(Bm25::new(&docs).rank("  ").is_empty());
        assert!(Bm25::new(std::iter::empty()).rank("alpha").is_empty());
    }
}
