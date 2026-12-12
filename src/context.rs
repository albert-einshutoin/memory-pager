//! Bounded LLM context assembly.
//!
//! Candidates come from [`Store::search`] in rank order. Each candidate's text
//! is obtained only through [`crate::store::Verifier::verify`], so every
//! snippet in a [`Context`] is byte-identical to verified QZT evidence. The
//! rendered context never exceeds the char budget.

use std::collections::HashSet;

use serde::Serialize;

use crate::error::{Error, Result};
use crate::evidence::EvidenceRef;
use crate::store::Store;

/// Default number of ranked candidates considered before budgeting.
pub const DEFAULT_MAX_CANDIDATES: usize = 64;

/// Options for [`assemble`].
#[derive(Debug, Clone, Copy)]
pub struct ContextOptions {
    /// Hard cap on `Context::render().chars().count()`.
    pub budget_chars: usize,
    /// Ranked candidates to consider.
    pub max_candidates: usize,
}

/// One verified snippet. Only [`assemble`] constructs it, so holding a
/// `Snippet` means its text came from a verified QZT read.
#[derive(Debug, Clone, Serialize)]
pub struct Snippet {
    evidence: EvidenceRef,
    score: f64,
    text: String,
}

impl Snippet {
    /// The ref the text was verified against.
    pub fn evidence(&self) -> &EvidenceRef {
        &self.evidence
    }

    /// Retrieval score.
    pub fn score(&self) -> f64 {
        self.score
    }

    /// Exact verified text.
    pub fn text(&self) -> &str {
        &self.text
    }

    /// Rendered form: a header line naming the ref, then the exact text.
    pub fn render(&self, position: usize) -> String {
        let newline = if self.text.ends_with('\n') { "" } else { "\n" };
        format!(
            "--- [{position}] {}\n{}{newline}",
            self.evidence.label(),
            self.text
        )
    }
}

/// An assembled context. Only [`assemble`] constructs it.
#[derive(Debug, Clone, Serialize)]
pub struct Context {
    query: String,
    budget_chars: usize,
    used_chars: usize,
    snippets: Vec<Snippet>,
    skipped_over_budget: usize,
    skipped_duplicate: usize,
}

impl Context {
    /// The query the context was assembled for.
    pub fn query(&self) -> &str {
        &self.query
    }

    /// The char budget.
    pub fn budget_chars(&self) -> usize {
        self.budget_chars
    }

    /// Chars of [`Self::render`]; never above the budget.
    pub fn used_chars(&self) -> usize {
        self.used_chars
    }

    /// Verified snippets in rank order.
    pub fn snippets(&self) -> &[Snippet] {
        &self.snippets
    }

    /// Candidates dropped because they would exceed the budget.
    pub fn skipped_over_budget(&self) -> usize {
        self.skipped_over_budget
    }

    /// Candidates dropped as duplicate content or overlapping an included range.
    pub fn skipped_duplicate(&self) -> usize {
        self.skipped_duplicate
    }

    /// The text handed to a model. Its char count equals `used_chars`.
    pub fn render(&self) -> String {
        self.snippets
            .iter()
            .enumerate()
            .map(|(index, snippet)| snippet.render(index + 1))
            .collect()
    }
}

/// Assembles a context for `query` under `options.budget_chars`.
///
/// Greedy in rank order: a candidate that does not fit is skipped and smaller
/// lower-ranked candidates may still fill the remainder. Exact duplicates (same
/// checksum) and ranges overlapping an included range are skipped. Any failed
/// verification aborts assembly: a store that cannot prove its evidence yields
/// no context.
pub fn assemble(store: &Store, query: &str, options: ContextOptions) -> Result<Context> {
    let mut verifier = store.verifier();
    let mut seen_checksums = HashSet::new();
    let mut snippets: Vec<Snippet> = Vec::new();
    let (mut used, mut over_budget, mut duplicate) = (0, 0, 0);

    for hit in store.search(query, options.max_candidates) {
        let overlaps = snippets
            .iter()
            .any(|kept| overlap(&kept.evidence, &hit.evidence));
        if overlaps || seen_checksums.contains(&hit.evidence.blake3) {
            duplicate += 1;
            continue;
        }
        let bytes = verifier.verify(&hit.evidence)?;
        let text = String::from_utf8(bytes).map_err(|_| Error::SnippetNotUtf8 {
            doc_id: hit.evidence.doc_id.clone(),
        })?;
        let snippet = Snippet {
            evidence: hit.evidence,
            score: hit.score,
            text,
        };
        let cost = snippet.render(snippets.len() + 1).chars().count();
        if used + cost > options.budget_chars {
            over_budget += 1;
            continue;
        }
        used += cost;
        seen_checksums.insert(snippet.evidence.blake3);
        snippets.push(snippet);
    }

    Ok(Context {
        query: query.to_owned(),
        budget_chars: options.budget_chars,
        used_chars: used,
        snippets,
        skipped_over_budget: over_budget,
        skipped_duplicate: duplicate,
    })
}

fn overlap(a: &EvidenceRef, b: &EvidenceRef) -> bool {
    match (a.end(), b.end()) {
        (Some(a_end), Some(b_end)) => a.offset < b_end && b.offset < a_end,
        _ => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn evidence(offset: u64, length: u64) -> EvidenceRef {
        EvidenceRef {
            container_id: [0; 16],
            doc_id: "d".into(),
            offset,
            length,
            blake3: [0; 32],
        }
    }

    #[test]
    fn overlap_is_half_open() {
        assert!(overlap(&evidence(0, 10), &evidence(9, 5)));
        assert!(!overlap(&evidence(0, 10), &evidence(10, 5)));
        assert!(overlap(&evidence(u64::MAX, 2), &evidence(0, 1)));
    }

    #[test]
    fn render_adds_header_and_terminating_newline() {
        let snippet = Snippet {
            evidence: evidence(4, 3),
            score: 1.0,
            text: "abc".into(),
        };
        let rendered = snippet.render(2);
        assert!(rendered.starts_with("--- [2] d@4+3#"));
        assert!(rendered.ends_with("\nabc\n"));
    }
}
