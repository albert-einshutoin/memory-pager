//! Lexical retrieval: a tokenizer and Okapi BM25 over passage term counts.
//! No embeddings and no network; this is the skeleton's stand-in ranker.

use std::borrow::Cow;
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
    postings: HashMap<Cow<'a, str>, Vec<(usize, u32)>>,
    lengths: Vec<f64>,
    avg_len: f64,
}

impl<'a> Bm25<'a> {
    /// Builds postings borrowing the collection's term strings.
    pub fn new(passages: impl IntoIterator<Item = &'a BTreeMap<String, u32>>) -> Self {
        Self::build(passages, Cow::Borrowed)
    }

    // A Store owns both the source index and its scorer, so the scorer must
    // own its keys. Copy each distinct term only once.
    pub(crate) fn owned<'t>(passages: impl IntoIterator<Item = &'t BTreeMap<String, u32>>) -> Self {
        Self::build(passages, |term| Cow::Owned(term.to_owned()))
    }

    fn build<'t>(
        passages: impl IntoIterator<Item = &'t BTreeMap<String, u32>>,
        key: impl Fn(&'t str) -> Cow<'a, str>,
    ) -> Self {
        let mut postings: HashMap<_, Vec<_>> = HashMap::new();
        let mut lengths = Vec::new();
        for (index, terms) in passages.into_iter().enumerate() {
            let mut length = 0.0;
            for (term, &tf) in terms {
                length += f64::from(tf);
                if let Some(list) = postings.get_mut(term.as_str()) {
                    list.push((index, tf));
                } else {
                    postings.insert(key(term), vec![(index, tf)]);
                }
            }
            lengths.push(length);
        }
        let avg_len = if lengths.is_empty() {
            0.0
        } else {
            lengths.iter().sum::<f64>() / lengths.len() as f64
        };
        Self {
            postings,
            lengths,
            avg_len,
        }
    }

    /// Scores matching passages; returns `(passage index, score)` for score > 0,
    /// best first, ties broken by passage index.
    pub fn rank(&self, query: &str) -> Vec<(usize, f64)> {
        let mut terms: Vec<String> = tokenize(query).collect();
        terms.sort();
        terms.dedup();
        let n = self.lengths.len() as f64;
        let mut scores = HashMap::new();
        // Visit terms in the same order for every passage to preserve f64 sums.
        for term in terms {
            let Some(list) = self.postings.get(term.as_str()) else {
                continue;
            };
            let df = list.len() as f64;
            let idf = ((n - df + 0.5) / (df + 0.5) + 1.0).ln();
            for &(index, tf) in list {
                let tf = f64::from(tf);
                let norm =
                    BM25_K1 * (1.0 - BM25_B + BM25_B * self.lengths[index] / self.avg_len.max(1.0));
                *scores.entry(index).or_insert(0.0) += idf * tf * (BM25_K1 + 1.0) / (tf + norm);
            }
        }
        let mut ranked: Vec<_> = scores
            .into_iter()
            .filter(|(_, score)| *score > 0.0)
            .collect();
        ranked.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
        ranked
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
    fn repeated_queries_preserve_scores_and_passage_order_on_ties() {
        let docs = [
            "alpha beta beta",
            "!!!",
            "alpha beta beta",
            "beta gamma gamma",
        ]
        .map(term_counts);
        let bm25 = Bm25::owned(&docs);
        // Four passages including the empty token list. All matches have
        // length 3, the mean is 9/4, and alpha and beta occur in 2 and 3.
        let norm = BM25_K1 * (1.0 - BM25_B + BM25_B * 3.0 / 2.25);
        let alpha = 2.0_f64.ln() * (BM25_K1 + 1.0) / (1.0 + norm);
        let beta_idf = (1.5_f64 / 3.5 + 1.0).ln();
        let both = alpha + beta_idf * 2.0 * (BM25_K1 + 1.0) / (2.0 + norm);
        let beta = beta_idf * (BM25_K1 + 1.0) / (1.0 + norm);
        let expected = [(0, both), (2, both), (3, beta)];
        assert_eq!(bm25.rank("BETA alpha beta"), expected);
        assert_eq!(bm25.rank("missing"), []);
        assert_eq!(bm25.rank("alpha beta"), expected);
    }

    #[test]
    fn empty_query_or_collection_yields_nothing() {
        let docs = [term_counts("alpha")];
        assert_eq!(Bm25::new(&docs).rank("  "), []);
        assert_eq!(Bm25::new(std::iter::empty()).rank("alpha"), []);
    }
}
