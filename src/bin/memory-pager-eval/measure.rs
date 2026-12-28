//! The DESIGN §7.2 pipeline for one retrieval path: ingest the observations
//! into one `.qzt` store, then for every needle query rank, assemble a
//! context under `--context-chars` (counted in chars), and check it.
//!
//! Latency definitions (all wall clock, in-process, `Instant`):
//! - ingest: one `Store::ingest` call (read files, pack, segment, BM25 terms,
//!   embeddings if any, write, reopen with identity checks). Cold is the
//!   first ingest of the run, warm the repeats after it.
//! - query: one `Store::search` call (includes embedding the query).
//! - assemble: one `assemble` call, the product path (it ranks again, reads
//!   every candidate through qzt's verified reads and fits the budget).
//! - cold: every query runs on a store freshly opened with `Store::open`
//!   (whole-file BLAKE3, index parse, container checks; timed as `open`).
//!   The OS page cache is not dropped. Warm: one open store, one unrecorded
//!   warm-up pass, then `warm_rounds` recorded passes.

use std::collections::HashSet;
use std::error::Error;
use std::fs;
use std::path::Path;
use std::time::Instant;

use memory_pager::{
    Assembly, Chars, ContextOptions, Embedder, EvidenceRef, Ranker, Selection, StopReason, Store,
    TokenCounter, assemble_selected,
};
use serde_json::{Value, json};

use crate::corpus::Observation;
use crate::queries::{Query, QuerySet};
use crate::sha256::sha256_hex;
use crate::stats::{Summary, rate};

pub type Result<T> = std::result::Result<T, Box<dyn Error>>;

#[derive(Debug, Clone, Copy)]
pub struct Settings {
    pub context_chars: usize,
    pub max_candidates: usize,
    pub selection: Selection,
    pub ingest_repeats: usize,
    pub warm_rounds: usize,
}

impl Settings {
    pub fn to_json(self) -> Value {
        json!({
            "context_chars": self.context_chars,
            "token_counter": Chars.id(),
            "max_candidates": self.max_candidates,
            "stop_on_verbatim":self.selection==Selection::Verbatim,"selection":self.selection,
            "ingest_repeats": self.ingest_repeats,
            "warm_rounds": self.warm_rounds,
        })
    }
}

/// A retrieval path: BM25 over a vector-free store, or an embedder whose
/// store is ranked semantically and with hybrid RRF.
pub enum PathSpec<'a> {
    Lexical,
    Embedded {
        embedder: &'a dyn Embedder,
        load_ms: f64,
    },
}

impl PathSpec<'_> {
    fn label(&self) -> String {
        match self {
            Self::Lexical => "lexical".to_owned(),
            Self::Embedded { embedder, .. } => embedder.info().name.clone(),
        }
    }

    fn embedder(&self) -> Option<&dyn Embedder> {
        match self {
            Self::Lexical => None,
            Self::Embedded { embedder, .. } => Some(*embedder),
        }
    }

    fn rankers(&self) -> Vec<(&'static str, Ranker<'_>)> {
        match self {
            Self::Lexical => vec![("lexical", Ranker::Lexical)],
            Self::Embedded { embedder, .. } => vec![
                ("semantic", Ranker::Semantic(*embedder)),
                ("hybrid", Ranker::Hybrid(*embedder)),
            ],
        }
    }
}

/// Runs one path. `corpus_dir` holds one file per observation, named by its
/// id; stores are created under `work_dir`. `before_timing` runs at the start
/// of each timed phase (it waits out other timing jobs, or fails when a guard
/// cannot be checked).
pub fn run_path(
    items: &[Observation],
    corpus_dir: &Path,
    work_dir: &Path,
    path: &PathSpec<'_>,
    sets: &[QuerySet],
    settings: Settings,
    before_timing: &dyn Fn() -> Result<()>,
) -> Result<Value> {
    let label = path.label();
    eprintln!("[{label}] ingest");
    before_timing()?;
    let store_dir = work_dir.join(format!("{label}-store"));
    let started = Instant::now();
    let store = Store::ingest(corpus_dir, &store_dir, path.embedder())?;
    let ingest_cold = ms(started);
    let mut ingest_warm = Vec::new();
    for repeat in 1..=settings.ingest_repeats {
        let dir = work_dir.join(format!("{label}-store-repeat-{repeat}"));
        before_timing()?;
        let started = Instant::now();
        let again = Store::ingest(corpus_dir, &dir, path.embedder())?;
        ingest_warm.push(ms(started));
        if again.index().evidence != store.index().evidence {
            return Err(format!("{label}: a repeated ingest built a different container").into());
        }
        drop(again);
        fs::remove_dir_all(&dir)?;
    }

    let catalog = catalog(&store, items);
    before_timing()?;
    let reconstruction = reconstruction(&store, items)?;
    let mut rankers = Vec::new();
    for (name, ranker) in path.rankers() {
        let mut set_results = Vec::new();
        for set in sets {
            eprintln!("[{label}/{name}] {} queries", set.kind.name());
            before_timing()?;
            set_results.push(run_set(&store_dir, items, set, ranker, settings)?);
        }
        rankers.push(json!({ "ranker": name, "sets": set_results }));
    }

    Ok(json!({
        "path": label,
        "embedder": path.embedder().map(|e| e.info().describe()),
        "model_load_ms": match path {
            PathSpec::Lexical => Value::Null,
            PathSpec::Embedded { load_ms, .. } => json!(load_ms),
        },
        "passages": store.index().passages.len(),
        "qzt_bytes": fs::metadata(store_dir.join(memory_pager::store::QZT_FILE))?.len(),
        "index_bytes": fs::metadata(store_dir.join(memory_pager::store::INDEX_FILE))?.len()+store.index_bytes() as u64,
        "ingest_ms": {
            "cold": ingest_cold,
            "warm": Summary::of(&ingest_warm).to_json(),
        },
        "catalog": catalog,
        "reconstruction": reconstruction,
        "rankers": rankers,
    }))
}

/// Every observation must be listed by id, and nothing else.
fn catalog(store: &Store, items: &[Observation]) -> Value {
    let listed: HashSet<&str> = store
        .index()
        .documents
        .iter()
        .map(|doc| doc.doc_id.as_str())
        .collect();
    let found = items
        .iter()
        .filter(|item| listed.contains(item.id.as_str()))
        .count();
    json!({
        "catalog_completeness_rate": rate(found, items.len()),
        "listed": listed.len(),
        "extra_documents": listed.len().saturating_sub(found),
    })
}

/// Restores every body through the store's verified reads (qzt
/// `read_range_verified` + `read_document_verified` against the BLAKE3 in the
/// container's Document Index), then compares bytes and SHA-256 with the
/// observation as loaded.
fn reconstruction(store: &Store, items: &[Observation]) -> Result<Value> {
    let index = store.index();
    let (mut exact, mut checksum) = (0, 0);
    let mut latencies = Vec::new();
    for item in items {
        let doc = index
            .documents
            .iter()
            .find(|doc| doc.doc_id == item.id)
            .ok_or_else(|| format!("{} is not in the store", item.id))?;
        let whole = EvidenceRef {
            container_id: index.evidence.container_id,
            doc_id: doc.doc_id.clone(),
            offset: doc.offset,
            length: doc.length,
            blake3: doc.blake3,
        };
        let started = Instant::now();
        let bytes = store.verify(&whole)?;
        latencies.push(ms(started));
        exact += usize::from(bytes == item.body.as_bytes());
        let digest = sha256_hex(&bytes);
        let source_matches = item
            .source
            .as_ref()
            .is_none_or(|source| source.lossy_decoded || source.sha256 == digest);
        checksum += usize::from(digest == sha256_hex(item.body.as_bytes()) && source_matches);
    }
    Ok(json!({
        "exact_reconstruction_rate": rate(exact, items.len()),
        "checksum_verification_rate": rate(checksum, items.len()),
        "restore_ms": Summary::of(&latencies).to_json(),
    }))
}

/// What one assembled context achieved for its query.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outcome {
    /// Chars of the rendered context, counted independently of `assemble`.
    pub request_chars: usize,
    pub budget: usize,
    pub snippets: usize,
    pub verifications: usize,
    pub stop_reason: StopReason,
    pub status: memory_pager::Status,
    /// Every snippet ref re-verified by a fresh verifier and equal to its text.
    pub reverified: bool,
    /// 1-based position of the first snippet from the needle's own
    /// observation that contains the needle byte-exactly.
    pub rank: Option<usize>,
    pub relevant: usize,
    pub capped: bool,
    /// The needle appears in some snippet, from any observation.
    pub found_anywhere: bool,
    /// Rendered chars (headers included) from the start of the context to
    /// the end of the snippet at `rank`; `None` on a miss. Greedy selection can
    /// change at other budgets. The JSON key stays
    /// `chars_to_needle` so earlier `result.json` files read the same.
    pub chars_to_needle: Option<usize>,
}

/// Checks one context against its observation.
pub fn evaluate(
    store: &Store,
    assembly: &Assembly,
    item: &Observation,
    budget: usize,
) -> Result<Outcome> {
    let context = &assembly.context;
    let request_chars = Chars.count(&context.render());
    if request_chars != context.used_tokens() {
        return Err(format!(
            "assemble reported {} chars, the render has {request_chars}",
            context.used_tokens()
        )
        .into());
    }
    let mut verifier = store.verifier();
    let mut reverified = true;
    for snippet in context.snippets() {
        reverified &= verifier.verify(snippet.evidence())? == snippet.text().as_bytes();
    }
    let snippets = context.snippets();
    let rank = snippets
        .iter()
        .position(|s| s.evidence().doc_id == item.id && s.text().contains(&item.needle));
    let chars_to_needle = rank.map(|position| {
        snippets[..=position]
            .iter()
            .enumerate()
            .map(|(index, s)| Chars.count(&s.render(index + 1)))
            .sum()
    });
    Ok(Outcome {
        request_chars,
        budget,
        snippets: snippets.len(),
        verifications: assembly.verifications,
        stop_reason: assembly.stop_reason,
        status: assembly.status,
        reverified,
        relevant: snippets
            .iter()
            .filter(|s| s.evidence().doc_id == item.id && s.text().contains(&item.needle))
            .count(),
        capped: assembly.candidates_capped,
        rank: rank.map(|position| position + 1),
        found_anywhere: snippets.iter().any(|s| s.text().contains(&item.needle)),
        chars_to_needle,
    })
}

fn options(settings: Settings) -> ContextOptions {
    ContextOptions {
        budget_tokens: settings.context_chars,
        max_candidates: settings.max_candidates,
    }
}

/// Runs one query set cold, then warm, and summarises it.
fn run_set(
    store_dir: &Path,
    items: &[Observation],
    set: &QuerySet,
    ranker: Ranker<'_>,
    settings: Settings,
) -> Result<Value> {
    let (mut open, mut query_cold, mut assemble_cold) = (Vec::new(), Vec::new(), Vec::new());
    let mut outcomes = Vec::new();
    let mut cold_contexts = Vec::new();
    for query in &set.queries {
        let started = Instant::now();
        let store = Store::open(store_dir)?;
        open.push(ms(started));
        let (query_ms, assemble_ms, context) = timed_query(&store, query, ranker, settings)?;
        query_cold.push(query_ms);
        assemble_cold.push(assemble_ms);
        outcomes.push(evaluate(
            &store,
            &context,
            &items[query.observation],
            settings.context_chars,
        )?);
        cold_contexts.push(fingerprint(&context));
    }

    let store = Store::open(store_dir)?;
    for query in &set.queries {
        timed_query(&store, query, ranker, settings)?;
    }
    let (mut query_warm, mut assemble_warm) = (Vec::new(), Vec::new());
    for _ in 0..settings.warm_rounds {
        for (query, cold) in set.queries.iter().zip(&cold_contexts) {
            let (query_ms, assemble_ms, context) = timed_query(&store, query, ranker, settings)?;
            query_warm.push(query_ms);
            assemble_warm.push(assemble_ms);
            // Ranking and assembly are deterministic; a different warm result
            // would make the cold quality figures meaningless. The rendered
            // text and the evidence refs (order included) must both match.
            if &fingerprint(&context) != cold {
                return Err("a warm run assembled a different context than the cold run".into());
            }
        }
    }

    Ok(summarise(
        set,
        items,
        &outcomes,
        &json!({
            "cold": {
                "open_ms": Summary::of(&open).to_json(),
                "query_ms": Summary::of(&query_cold).to_json(),
                "assemble_ms": Summary::of(&assemble_cold).to_json(),
            },
            "warm": {
                "query_ms": Summary::of(&query_warm).to_json(),
                "assemble_ms": Summary::of(&assemble_warm).to_json(),
            },
        }),
    ))
}

/// What a warm context must reproduce from its cold run.
fn fingerprint(assembly: &Assembly) -> (String, Vec<EvidenceRef>, StopReason, usize) {
    let context = &assembly.context;
    let refs = context
        .snippets()
        .iter()
        .map(|s| s.evidence().clone())
        .collect();
    (
        context.render(),
        refs,
        assembly.stop_reason,
        assembly.verifications,
    )
}

fn timed_query(
    store: &Store,
    query: &Query,
    ranker: Ranker<'_>,
    settings: Settings,
) -> Result<(f64, f64, Assembly)> {
    let started = Instant::now();
    store.query(
        &query.text,
        settings.max_candidates,
        ranker,
        matches!(settings.selection, Selection::Focused | Selection::Diverse),
    )?;
    let query_ms = ms(started);
    let started = Instant::now();
    let context = assemble_selected(
        store,
        &query.text,
        ranker,
        options(settings),
        &Chars,
        settings.selection,
    )?;
    Ok((query_ms, ms(started), context))
}

/// Set-level figures plus one body-free row per query (ids, lengths, hashes).
pub fn summarise(
    set: &QuerySet,
    items: &[Observation],
    outcomes: &[Outcome],
    latency: &Value,
) -> Value {
    let n = outcomes.len();
    let chars: Vec<f64> = outcomes.iter().map(|o| o.request_chars as f64).collect();
    let to_needle: Vec<f64> = outcomes
        .iter()
        .filter_map(|o| o.chars_to_needle.map(|c| c as f64))
        .collect();
    let per_query: Vec<Value> = set
        .queries
        .iter()
        .zip(outcomes)
        .map(|(query, outcome)| {
            json!({
                "observation": items[query.observation].id,
                "query_chars": query.text.chars().count(),
                "query_sha256": sha256_hex(query.text.as_bytes()),
                "request_chars": outcome.request_chars,
                "snippets": outcome.snippets,
                "verifications": outcome.verifications,
                "stop_reason": outcome.stop_reason,"status":outcome.status,
                "rank": outcome.rank,
                "relevant_snippets": outcome.relevant,
                "candidates_capped": outcome.capped,
                "found_anywhere": outcome.found_anywhere,
                "chars_to_needle": outcome.chars_to_needle,
            })
        })
        .collect();
    let recall = |k| {
        rate(
            outcomes
                .iter()
                .filter(|o| o.rank.is_some_and(|r| r <= k))
                .count(),
            n,
        )
    };
    let returned: usize = outcomes.iter().map(|o| o.snippets).sum();
    json!({
        "set": set.kind.name(),
        "recall_at_1":recall(1),"recall_at_3":recall(3),"recall_at_5":recall(5),
        "snippet_precision":(returned>0).then(||rate(outcomes.iter().map(|o|o.relevant).sum(),returned)),
        "queries": n,
        "ambiguous_queries":outcomes.iter().filter(|o|o.status==memory_pager::Status::Ambiguous).count(),
        "needle_recall_rate": rate(outcomes.iter().filter(|o| o.rank.is_some()).count(), n),
        "found_anywhere_rate": rate(outcomes.iter().filter(|o| o.found_anywhere).count(), n),
        "all_within_budget": outcomes.iter().all(|o| o.request_chars<=o.budget),
        "all_snippets_reverified": outcomes.iter().all(|o| o.reverified),
        "request_chars": Summary::of(&chars).to_json(),
        "chars_to_needle": Summary::of(&to_needle).to_json(),
        "latency": latency,
        "per_query": per_query,
    })
}

pub fn ms(started: Instant) -> f64 {
    started.elapsed().as_secs_f64() * 1_000.0
}
