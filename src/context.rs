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

use crate::budget::{Measure, TokenCounter};
use crate::error::{Error, Result};
use crate::evidence::EvidenceRef;
use crate::store::{Hit, Ranker, Store};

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
    #[serde(flatten)]
    hit: Hit,
    other_sources: Vec<EvidenceRef>,
    /// Scores refer to this containing passage when the body is an excerpt.
    #[serde(skip_serializing_if = "Option::is_none")]
    excerpt_of: Option<EvidenceRef>,
    text: String,
}

impl Snippet {
    fn whole(hit: Hit, text: String) -> Self {
        Self {
            hit,
            text,
            other_sources: vec![],
            excerpt_of: None,
        }
    }

    /// The ref the text was verified against.
    pub fn evidence(&self) -> &EvidenceRef {
        &self.hit.evidence
    }

    /// Retrieval score.
    pub fn score(&self) -> f64 {
        self.hit.score
    }

    /// Additional verified references to byte-identical content.
    pub fn other_sources(&self) -> &[EvidenceRef] {
        &self.other_sources
    }

    /// Advisory only. Read the full passage to interpret the limitation.
    pub fn possible_record_gap(&self) -> bool {
        self.hit.possible_record_gap
    }

    /// Exact verified text.
    pub fn text(&self) -> &str {
        &self.text
    }

    /// Recover a second source under tight budgets, without cutting a sentence
    /// or using an unrelated short sentence merely because it fits.
    fn excerpt(&self, query: &str) -> Option<Self> {
        // A later sentence may retract the very claim chosen by term overlap.
        if self.possible_record_gap() {
            return None;
        }
        let terms: HashSet<_> = crate::lexical::tokenize(query).collect();
        let mut start = 0;
        let (shared, offset, text) = self
            .text
            .split_inclusive(['。', '！', '？', '\n'])
            .map(|part| {
                let offset = start;
                start += part.len();
                let shared = crate::lexical::tokenize(part)
                    .filter(|t| terms.contains(t))
                    .collect::<HashSet<_>>()
                    .len();
                (shared, offset, part)
            })
            .max_by_key(|(shared, _, part)| (*shared, part.len()))?;
        if shared < 2 || text == self.text || !(text.ends_with(['。', '！', '？', '\n'])) {
            return None;
        }
        let mut hit = self.hit.clone();
        hit.evidence.offset += offset as u64;
        hit.evidence.length = text.len() as u64;
        hit.evidence.blake3 = crate::evidence::blake3(text.as_bytes());
        hit.inspect(query, text);
        // Even a seemingly affirmative excerpt may omit a condition in
        // wording we don't recognize. Keep the parent ref and warn callers.
        hit.possible_record_gap = true;
        Some(Self {
            hit,
            text: text.into(),
            excerpt_of: Some(self.evidence().clone()),
            other_sources: vec![],
        })
    }

    /// Rendered form: a header line naming the ref, then the exact text.
    pub fn render(&self, position: usize) -> String {
        let newline = if self.text.ends_with('\n') { "" } else { "\n" };
        let notice = if self.excerpt_of.is_some() {
            " [excerpt, check full source]"
        } else {
            ""
        };
        format!(
            "--- [{position}] {}{notice}\n{}{newline}",
            self.hit.evidence.label(),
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

/// How to choose among ranked, verified sources.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, clap::ValueEnum)]
#[serde(rename_all = "snake_case")]
pub enum Selection {
    /// Prefer literal evidence and keep at most three supported passages.
    Focused,
    /// Give each matching document a turn before repeating a document.
    Diverse,
    /// A stable prefix, stopping as soon as the next passage does not fit.
    Prefix,
    /// Greedily pack the ranked candidate pool, including weak matches.
    All,
    /// Opt-in first accepted verbatim match, without disambiguation.
    Verbatim,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Evidence,
    /// Verified text retrieved by an uncalibrated semantic score alone.
    SemanticCandidate,
    Ambiguous,
    Unknown,
    InsufficientBudget,
    CandidateLimit,
}

/// Why assembly finished.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StopReason {
    /// All ranked candidates up to the search limit were considered.
    CandidatesExhausted,
    /// A verified literal match survived the full render recount.
    Verbatim,
    Budget,
    Focused,
    CandidateLimit,
}

/// Context and diagnostics for one assembly.
#[derive(Debug, Clone, Serialize)]
pub struct Assembly {
    /// Verified, budgeted context.
    #[serde(flatten)]
    pub context: Context,
    /// Why selection ended.
    pub stop_reason: StopReason,
    pub status: Status,
    pub selection: Selection,
    pub candidates_capped: bool,
    pub skipped_weak: usize,
    /// Includes verified candidates omitted by selection or budget.
    pub possible_record_gap: bool,
    /// Number supported before budget/selection and deduplication.
    pub supported_candidates: Option<usize>,
    /// Multiple verified bodies may share even a literal phrase.
    pub literal_candidates: Option<usize>,
    /// Verified ranges, including candidates rejected for cost.
    pub verifications: usize,
}

/// Assembles a context for `query`, ranked by `ranker`, under
/// `options.budget_tokens` counted by `counter`.
///
/// Focused selection keeps up to three supported passages. Greedy in rank order: a candidate that does not fit is skipped and smaller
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
    assemble_selected(
        store,
        query,
        ranker,
        options,
        counter,
        if policy.stop_on_verbatim {
            Selection::Verbatim
        } else {
            Selection::Focused
        },
    )
}

fn prepare(
    store: &Store,
    query: &str,
    ranker: Ranker<'_>,
    limit: usize,
    selection: Selection,
) -> Result<crate::store::Candidates> {
    let lazy = selection == Selection::Verbatim;
    let mut result = if lazy {
        let (hits, capped) = store.ranked(query, limit, ranker, None)?;
        crate::store::Candidates {
            rows: hits.into_iter().map(|h| (h, String::new())).collect(),
            capped,
            verifications: 0,
        }
    } else {
        store.retrieve(
            query,
            limit,
            ranker,
            matches!(selection, Selection::Focused | Selection::Diverse),
        )?
    };
    if selection == Selection::Diverse {
        let mut seen = HashSet::new();
        let (mut first, rest): (Vec<_>, Vec<_>) = result
            .rows
            .into_iter()
            .partition(|(h, _)| seen.insert(h.evidence.doc_id.clone()));
        first.extend(rest);
        result.rows = first;
    }
    Ok(result)
}

impl Context {
    fn empty(query: &str, unit: &str, budget: usize) -> Self {
        Context {
            query: query.into(),
            token_counter: unit.into(),
            budget_tokens: budget,
            used_tokens: 0,
            snippets: vec![],
            skipped_duplicate: 0,
            skipped_over_budget: 0,
        }
    }

    fn duplicate(&mut self, evidence: &EvidenceRef, verified: bool) -> bool {
        if let Some(s) = self
            .snippets
            .iter_mut()
            .find(|s| s.evidence().blake3 == evidence.blake3)
        {
            if verified {
                s.other_sources.push(evidence.clone());
            }
            return true;
        }
        self.snippets
            .iter()
            .any(|s| overlap(s.evidence(), evidence))
    }

    fn fit_candidate(
        &self,
        snippet: Snippet,
        counter: &(impl Measure + ?Sized),
        selection: Selection,
    ) -> Result<Option<(Snippet, usize)>> {
        let cost = |s: &Snippet| -> Result<Option<usize>> {
            let units = counter.try_count(&s.render(self.snippets.len() + 1))?;
            Ok(self
                .used_tokens
                .checked_add(units)
                .filter(|&n| n <= self.budget_tokens))
        };
        if let Some(total) = cost(&snippet)? {
            return Ok(Some((snippet, total)));
        }
        if selection == Selection::Focused
            && !snippet.hit.literal
            && !self.snippets.is_empty()
            && self
                .snippets
                .iter()
                .all(|s| s.evidence().doc_id != snippet.evidence().doc_id)
            && let Some(excerpt) = snippet.excerpt(&self.query)
            && let Some(total) = cost(&excerpt)?
        {
            return Ok(Some((excerpt, total)));
        }
        Ok(None)
    }

    fn status(&self, capped: bool, ambiguous: bool, ranker: Ranker<'_>) -> Status {
        if ambiguous && !self.snippets.is_empty() {
            Status::Ambiguous
        } else if ranker.potion_only()
            && !self.snippets.is_empty()
            && !self.snippets.iter().any(|s| s.hit.literal)
        {
            Status::SemanticCandidate
        } else if !self.snippets.is_empty() {
            Status::Evidence
        } else if self.skipped_over_budget > 0 {
            Status::InsufficientBudget
        } else if capped {
            Status::CandidateLimit
        } else {
            Status::Unknown
        }
    }
}

fn verified_text(
    verifier: &mut crate::store::Verifier<'_>,
    reference: &EvidenceRef,
) -> Result<String> {
    String::from_utf8(verifier.verify(reference)?).map_err(|_| Error::SnippetNotUtf8 {
        doc_id: reference.doc_id.clone(),
    })
}

/// Assemble with an explicit policy. Only the verbatim policy verifies lazily.
pub fn assemble_selected(
    store: &Store,
    query: &str,
    ranker: Ranker<'_>,
    options: ContextOptions,
    counter: &(impl Measure + ?Sized),
    selection: Selection,
) -> Result<Assembly> {
    let lazy = selection == Selection::Verbatim;
    let crate::store::Candidates {
        rows,
        capped,
        mut verifications,
    } = prepare(store, query, ranker, options.max_candidates, selection)?;
    let ambiguous = !lazy && crate::store::ambiguous_lines(query, &rows);
    let mut possible_record_gap = rows.iter().any(|(hit, _)| hit.possible_record_gap);
    let skipped_weak = verifications.saturating_sub(rows.len());
    let supported_candidates = (!lazy).then_some(rows.len());
    let literal_candidates = (!lazy).then(|| rows.iter().filter(|(h, _)| h.literal).count());
    let mut reason = if capped {
        StopReason::CandidateLimit
    } else {
        StopReason::CandidatesExhausted
    };
    let mut verifier = store.verifier();
    let mut context = Context::empty(query, counter.unit(), options.budget_tokens);
    for (mut hit, mut text) in rows {
        if context.duplicate(&hit.evidence, !lazy) {
            context.skipped_duplicate += 1;
            continue;
        }
        if selection == Selection::Focused
            && (context.snippets.len() >= 3
                || !hit.literal && context.snippets.first().is_some_and(|s| s.hit.literal))
        {
            reason = StopReason::Focused;
            continue;
        }
        if lazy {
            verifications += 1;
            text = verified_text(&mut verifier, &hit.evidence)?;
            hit.inspect(query, &text);
            possible_record_gap |= hit.possible_record_gap;
            if !hit.literal
                && crate::lexical::identifier(query)
                && !matches!(ranker, Ranker::Semantic(_))
            {
                continue;
            }
        }
        let stop = lazy && hit.literal;
        let snippet = Snippet::whole(hit, text);
        let Some((snippet, total)) = context.fit_candidate(snippet, counter, selection)? else {
            context.skipped_over_budget += 1;
            if selection == Selection::Prefix {
                reason = StopReason::Budget;
                break;
            }
            continue;
        };
        if snippet.excerpt_of.is_some() {
            verifier.verify(snippet.evidence())?;
            possible_record_gap = true;
            verifications += 1;
            if context.duplicate(snippet.evidence(), true) {
                context.skipped_duplicate += 1;
                continue;
            }
        }
        context.snippets.push(snippet);
        if stop || selection == Selection::Prefix {
            let recounted = counter.try_count(&context.render())?;
            if recounted > options.budget_tokens {
                context.snippets.pop();
                context.skipped_over_budget += 1;
                if selection == Selection::Prefix {
                    reason = StopReason::Budget;
                    break;
                }
                continue;
            }
            if stop {
                reason = StopReason::Verbatim;
                break;
            }
        }
        context.used_tokens = total;
    }
    fit_to_budget(&mut context, counter)?;
    let status = context.status(capped, ambiguous, ranker);
    Ok(Assembly {
        context,
        stop_reason: reason,
        status,
        selection,
        verifications,
        candidates_capped: capped,
        skipped_weak,
        possible_record_gap,
        supported_candidates,
        literal_candidates,
    })
}

/// Re-counts the whole render and drops trailing snippets until it fits.
///
/// Fails with [`Error::BudgetUnsatisfiable`] only when no snippet is left and
/// the empty render still costs more than the budget, so an `Ok` context
/// always satisfies `used_tokens <= budget_tokens`.
fn fit_to_budget(context: &mut Context, counter: &(impl Measure + ?Sized)) -> Result<()> {
    loop {
        let used = counter.try_count(&context.render())?;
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
    if a.container_id != b.container_id {
        return false;
    }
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
            hit: Hit {
                evidence: evidence(offset, text.len() as u64),
                score: 1.0,
                lexical_score: None,
                semantic_score: None,
                literal: false,
                possible_record_gap: false,
                recorded_at: 0,
                expires_at: None,
            },
            other_sources: vec![],
            excerpt_of: None,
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
        let snippet = snippet(4, "abc");
        let rendered = snippet.render(2);
        assert!(rendered.starts_with("--- [2] d@4+3#"));
        assert!(rendered.ends_with("\nabc\n"));
    }
}
