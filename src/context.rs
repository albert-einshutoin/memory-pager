//! Bounded LLM context assembly.
//!
//! Candidates come from [`Store::search`] in rank order, ranked by the
//! caller's [`Ranker`] (lexical, semantic or hybrid). Each candidate's text
//! is obtained only through [`crate::store::Verifier::verify`], so every
//! snippet in a [`Context`] is byte-identical to verified QZT evidence. The
//! rendered context never exceeds the token budget, as counted by the
//! caller's [`TokenCounter`].

use std::collections::HashSet;

use serde::Serialize;

use crate::budget::TokenCounter;
use crate::error::{Error, Result};
use crate::evidence::EvidenceRef;
use crate::store::{Ranker, Store};

/// Default number of ranked candidates considered before budgeting.
pub const DEFAULT_MAX_CANDIDATES: usize = 64;

/// Options for [`assemble`].
#[derive(Debug, Clone, Copy)]
pub struct ContextOptions {
    /// Hard cap on the token count of `Context::render()`.
    pub budget_tokens: usize,
    /// Ranked candidates to consider.
    pub max_candidates: usize,
}

/// One verified snippet. Only the assembler constructs it, so holding a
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

/// An assembled context. Only the assembler constructs it.
#[derive(Debug, Clone, Serialize)]
pub struct Context {
    query: String,
    token_counter: String,
    budget_tokens: usize,
    used_tokens: usize,
    snippets: Vec<Snippet>,
    skipped_over_budget: usize,
    skipped_duplicate: usize,
}

impl Context {
    /// The query the context was assembled for.
    pub fn query(&self) -> &str {
        &self.query
    }

    /// Id of the [`TokenCounter`] that measured the budget.
    pub fn token_counter(&self) -> &str {
        &self.token_counter
    }

    /// The token budget.
    pub fn budget_tokens(&self) -> usize {
        self.budget_tokens
    }

    /// Tokens of [`Self::render`] per the counter; never above the budget.
    pub fn used_tokens(&self) -> usize {
        self.used_tokens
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

    /// The text handed to a model. Its token count equals `used_tokens`.
    pub fn render(&self) -> String {
        self.snippets
            .iter()
            .enumerate()
            .map(|(index, snippet)| snippet.render(index + 1))
            .collect()
    }
}

/// Selection policy for [`assemble_with_policy`]. The default collects multiple snippets.
#[derive(Debug, Clone, Copy, Default)]
pub struct AssemblyPolicy {
    /// Stop at the first accepted body containing the entire non-empty query
    /// byte-for-byte. Repeated text cannot identify a specific source.
    pub stop_on_verbatim: bool,
}

/// Why assembly finished.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StopReason {
    /// All ranked candidates up to the search limit were considered.
    CandidatesExhausted,
    /// A verified literal match survived the full render recount.
    Verbatim,
}

/// Context and diagnostics for one assembly.
#[derive(Debug, Clone, Serialize)]
pub struct Assembly {
    /// Verified, budgeted context.
    #[serde(flatten)]
    pub context: Context,
    /// Why selection ended.
    pub stop_reason: StopReason,
    /// Calls to the verifier, including candidates rejected for cost.
    pub verifications: usize,
}

/// Assembles a context for `query`, ranked by `ranker`, under
/// `options.budget_tokens` counted by `counter`.
///
/// Greedy in rank order: a candidate that does not fit is skipped and smaller
/// lower-ranked candidates may still fill the remainder. The full render is
/// then re-counted and trailing snippets are dropped until it fits, so the
/// budget also holds for counters that are not additive across snippets. If
/// that leaves no snippet and the counter charges more than the budget for
/// the empty render, assembly fails with [`Error::BudgetUnsatisfiable`]
/// instead of returning a context over budget. Exact duplicates (same
/// checksum) and ranges overlapping an included range are skipped. Any failed
/// verification aborts assembly: a store that cannot prove its evidence yields
/// no context.
pub fn assemble(
    store: &Store,
    query: &str,
    ranker: Ranker<'_>,
    options: ContextOptions,
    counter: &dyn TokenCounter,
) -> Result<Context> {
    Ok(assemble_with_policy(
        store,
        query,
        ranker,
        options,
        counter,
        AssemblyPolicy::default(),
    )?
    .context)
}

/// Like [`assemble`], with explicit selection policy and diagnostics.
pub fn assemble_with_policy(
    store: &Store,
    query: &str,
    ranker: Ranker<'_>,
    options: ContextOptions,
    counter: &dyn TokenCounter,
    policy: AssemblyPolicy,
) -> Result<Assembly> {
    let mut verifier = store.verifier();
    let mut seen_checksums = HashSet::new();
    let mut used = 0_usize;
    let mut verifications = 0;
    let mut context = Context {
        query: query.to_owned(),
        token_counter: counter.id().to_owned(),
        budget_tokens: options.budget_tokens,
        used_tokens: 0,
        snippets: Vec::new(),
        skipped_over_budget: 0,
        skipped_duplicate: 0,
    };

    for hit in store.search(query, options.max_candidates, ranker)? {
        let overlaps = context
            .snippets
            .iter()
            .any(|kept| overlap(&kept.evidence, &hit.evidence));
        let checksum = hit.evidence.blake3;
        if overlaps || seen_checksums.contains(&checksum) {
            context.skipped_duplicate += 1;
            continue;
        }
        let bytes = verifier.verify(&hit.evidence)?;
        verifications += 1;
        let text = String::from_utf8(bytes).map_err(|_| Error::SnippetNotUtf8 {
            doc_id: hit.evidence.doc_id.clone(),
        })?;
        let snippet = Snippet {
            evidence: hit.evidence,
            score: hit.score,
            text,
        };
        let cost = counter.count(&snippet.render(context.snippets.len() + 1));
        let Some(total) = used
            .checked_add(cost)
            .filter(|total| *total <= options.budget_tokens)
        else {
            context.skipped_over_budget += 1;
            continue;
        };
        let matched = policy.stop_on_verbatim && !query.is_empty() && snippet.text.contains(query);
        context.snippets.push(snippet);
        if matched {
            // Commit neither cost nor dedup state until the full prefix fits.
            let recounted = counter.count(&context.render());
            if recounted <= options.budget_tokens {
                context.used_tokens = recounted;
                return Ok(Assembly {
                    context,
                    stop_reason: StopReason::Verbatim,
                    verifications,
                });
            }
            context.snippets.pop();
            context.skipped_over_budget += 1;
            continue;
        }
        used = total;
        seen_checksums.insert(checksum);
    }

    fit_to_budget(&mut context, counter)?;
    Ok(Assembly {
        context,
        stop_reason: StopReason::CandidatesExhausted,
        verifications,
    })
}

/// Re-counts the whole render and drops trailing snippets until it fits.
///
/// Fails with [`Error::BudgetUnsatisfiable`] only when no snippet is left and
/// the empty render still costs more than the budget, so an `Ok` context
/// always satisfies `used_tokens <= budget_tokens`.
fn fit_to_budget(context: &mut Context, counter: &dyn TokenCounter) -> Result<()> {
    loop {
        let used = counter.count(&context.render());
        if used <= context.budget_tokens {
            context.used_tokens = used;
            return Ok(());
        }
        if context.snippets.pop().is_none() {
            return Err(Error::BudgetUnsatisfiable {
                counter: context.token_counter.clone(),
                budget: context.budget_tokens,
                empty_cost: used,
            });
        }
        context.skipped_over_budget += 1;
    }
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

    /// Charges extra once a render holds more than one snippet, so per-snippet
    /// costs undercount the whole render (like a non-additive tokenizer).
    struct Superadditive;

    impl TokenCounter for Superadditive {
        fn id(&self) -> &'static str {
            "superadditive"
        }

        fn count(&self, text: &str) -> usize {
            let penalty = if text.matches("--- [").count() > 1 {
                100
            } else {
                0
            };
            text.len() + penalty
        }
    }

    fn snippet(offset: u64, text: &str) -> Snippet {
        Snippet {
            evidence: evidence(offset, text.len() as u64),
            score: 1.0,
            text: text.into(),
        }
    }

    #[test]
    fn fit_to_budget_drops_trailing_snippets_for_non_additive_counters() {
        let snippets = vec![snippet(0, "alpha"), snippet(10, "beta")];
        let per_snippet: usize = snippets
            .iter()
            .enumerate()
            .map(|(i, s)| Superadditive.count(&s.render(i + 1)))
            .sum();
        let mut context = Context {
            query: "q".into(),
            token_counter: "superadditive".into(),
            budget_tokens: per_snippet,
            used_tokens: 0,
            snippets,
            skipped_over_budget: 0,
            skipped_duplicate: 0,
        };
        assert!(Superadditive.count(&context.render()) > per_snippet);

        fit_to_budget(&mut context, &Superadditive).unwrap();

        assert_eq!(context.snippets.len(), 1);
        assert_eq!(context.skipped_over_budget, 1);
        assert_eq!(context.used_tokens, Superadditive.count(&context.render()));
        assert!(context.used_tokens <= context.budget_tokens);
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
