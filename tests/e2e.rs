//! End-to-end: ingest -> query -> context over the synthetic fixture corpus.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use memory_pager::store::{INDEX_FILE, QZT_FILE};
use memory_pager::{
    Assembly, AssemblyPolicy, Chars, Context, ContextOptions, Embedder, Error, EvidenceRef,
    HashEmbedder, Ranker, StopReason, Store, TokenCounter, Utf8Bytes, assemble,
    assemble_with_policy,
};
use tempfile::TempDir;

const QUERIES: &[&str] = &[
    "disk full",
    "cache replication lag",
    "evidence archive checksum",
    "log archives rotated",
    "ディスク 容量",
    "キャッシュの複製遅延は何秒だった？",
    "job placement",
    "Review notes",
    "no such term anywhere",
];

fn corpus() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/corpus")
}

fn ingest() -> (TempDir, Store) {
    let dir = TempDir::new().unwrap();
    let store = Store::ingest(&corpus(), &dir.path().join("store"), None).unwrap();
    (dir, store)
}

fn options(budget_tokens: usize) -> ContextOptions {
    ContextOptions {
        budget_tokens,
        max_candidates: 64,
    }
}

fn context_with(
    store: &Store,
    query: &str,
    budget_tokens: usize,
    counter: &dyn TokenCounter,
) -> Context {
    assemble(
        store,
        query,
        Ranker::Lexical,
        options(budget_tokens),
        counter,
    )
    .unwrap()
}

fn context(store: &Store, query: &str, budget_tokens: usize) -> Context {
    context_with(store, query, budget_tokens, &Utf8Bytes)
}

#[test]
fn budget_is_never_exceeded() {
    let (_dir, store) = ingest();
    let mut non_empty = 0;
    let counters: [&dyn TokenCounter; 2] = [&Utf8Bytes, &Chars];
    for counter in counters {
        for query in QUERIES {
            for budget in (0..=1500).step_by(7) {
                let context = context_with(&store, query, budget, counter);
                let used = counter.count(&context.render());
                assert_eq!(context.token_counter(), counter.id());
                assert_eq!(used, context.used_tokens(), "{query} @ {budget}");
                assert!(used <= budget, "{query}: {used} > {budget}");
                non_empty += usize::from(!context.snippets().is_empty());
            }
        }
    }
    assert!(
        non_empty > 100,
        "budgets should admit snippets: {non_empty}"
    );
}

#[test]
fn every_snippet_round_trips_byte_exactly_through_qzt() {
    let (dir, store) = ingest();
    let container = fs::read(dir.path().join("store").join(QZT_FILE)).unwrap();
    let reader = qzt::QztReader::open(container).unwrap();
    let mut checked = 0;
    for query in QUERIES {
        for snippet in context(&store, query, 4000).snippets() {
            let evidence = snippet.evidence();
            let restored = reader
                .read_range_verified(evidence.offset, evidence.length, &evidence.checksum())
                .unwrap();
            assert_eq!(snippet.text().as_bytes(), restored.as_slice());

            let doc = store
                .index()
                .documents
                .iter()
                .find(|doc| doc.doc_id == evidence.doc_id)
                .unwrap();
            let doc_bytes = reader
                .read_document_verified(
                    &doc.doc_id,
                    &qzt::Checksum::blake3(&fs::read(corpus().join(&doc.doc_id)).unwrap()),
                )
                .unwrap();
            let start = usize::try_from(evidence.offset - doc.offset).unwrap();
            assert_eq!(
                &doc_bytes[start..start + restored.len()],
                restored.as_slice()
            );
            checked += 1;
        }
    }
    assert!(checked >= 8, "expected several snippets, got {checked}");
}

#[test]
fn the_token_counter_decides_what_fits() {
    const QUERY: &str = "ディスク 容量";
    let (_dir, store) = ingest();
    let full = context(&store, QUERY, 4000);
    let snippet = &full.snippets()[0];
    assert_eq!(snippet.evidence().doc_id, "notes/memo.ja.txt");
    let rendered = snippet.render(1);
    let (bytes, chars) = (Utf8Bytes.count(&rendered), Chars.count(&rendered));
    assert!(bytes > chars, "multibyte text costs more under utf8-bytes");

    let fits = |counter: &dyn TokenCounter, budget: usize| {
        context_with(&store, QUERY, budget, counter)
            .snippets()
            .iter()
            .any(|s| s.evidence() == snippet.evidence())
    };
    assert!(fits(&Utf8Bytes, bytes));
    assert!(!fits(&Utf8Bytes, bytes - 1));
    assert!(fits(&Chars, chars));
    assert!(!fits(&Chars, chars - 1));
    assert!(!fits(&Utf8Bytes, chars), "a char budget would undercount");
}

#[test]
fn duplicate_content_is_included_once() {
    let (_dir, store) = ingest();
    let context = context(&store, "evidence archive checksum", 4000);
    let hits = context
        .snippets()
        .iter()
        .filter(|s| s.text().starts_with("Never delete the evidence archive"))
        .count();
    assert_eq!(hits, 1);
    assert!(context.skipped_duplicate() >= 1);
}

const SINGLE: AssemblyPolicy = AssemblyPolicy {
    stop_on_verbatim: true,
};

// Equal BM25 scores keep these one-token documents in filename order.
// Every header contains "alpha", even when the body has different case.
fn alpha_store(bodies: &[&str]) -> (TempDir, Store) {
    let dir = TempDir::new().unwrap();
    let input = dir.path().join("input");
    fs::create_dir(&input).unwrap();
    for (i, body) in bodies.iter().enumerate() {
        fs::write(input.join(format!("alpha-{i}")), body).unwrap();
    }
    let store = Store::ingest(&input, &dir.path().join("store"), None).unwrap();
    (dir, store)
}

fn alpha_lookup(store: &Store, budget: usize, counter: &dyn TokenCounter) -> Assembly {
    assemble_with_policy(
        store,
        "alpha",
        Ranker::Lexical,
        options(budget),
        counter,
        SINGLE,
    )
    .unwrap()
}

#[test]
fn verbatim_stops_at_first_verified_body_across_sources() {
    let (_dir, store) = alpha_store(&["alpha!", "alpha?", "alpha!"]);
    let all = context(&store, "alpha", 4000);
    assert_eq!(all.snippets().len(), 2);
    assert_eq!(all.skipped_duplicate(), 1);
    let result = alpha_lookup(&store, 4000, &Utf8Bytes);
    assert_eq!(result.stop_reason, StopReason::Verbatim);
    assert_eq!(result.verifications, 1);
    assert_eq!(result.context.snippets().len(), 1);
    assert_eq!(result.context.snippets()[0].text(), "alpha!");
}

#[test]
fn verbatim_ignores_headers_scores_and_duplicate_content() {
    let (_dir, store) = alpha_store(&["ALPHA", "ALPHA", "Alpha"]);
    let result = alpha_lookup(&store, 4000, &Utf8Bytes);
    assert!(result.context.render().contains("alpha"));
    assert!(result.context.snippets().iter().all(|s| s.score() > 0.0));
    assert_eq!(result.stop_reason, StopReason::CandidatesExhausted);
    assert_eq!(result.context.skipped_duplicate(), 1);
    assert_eq!(result.verifications, 2);
    assert_eq!(
        result.context.render(),
        context(&store, "alpha", 4000).render()
    );
}

#[test]
fn oversized_verbatim_match_does_not_stop_selection() {
    let (_dir, store) = alpha_store(&[&format!("alpha{}", "!".repeat(200)), "alpha"]);
    let result = alpha_lookup(&store, 100, &Utf8Bytes);
    assert_eq!(result.stop_reason, StopReason::Verbatim);
    assert_eq!(result.verifications, 2);
    assert_eq!(result.context.skipped_over_budget(), 1);
    assert_eq!(result.context.snippets()[0].text(), "alpha");
}

#[test]
fn verbatim_recounts_the_prefix_and_continues_after_rejection() {
    struct BoundaryCost;
    impl TokenCounter for BoundaryCost {
        fn id(&self) -> &'static str {
            "boundary"
        }
        fn count(&self, text: &str) -> usize {
            if text.contains("ALPHA") && text.contains("alpha!") {
                1000
            } else {
                text.len()
            }
        }
    }
    let (_dir, store) = alpha_store(&["ALPHA", "alpha!", "alpha?"]);
    let result = alpha_lookup(&store, 90, &BoundaryCost);
    assert_eq!(result.stop_reason, StopReason::Verbatim);
    assert_eq!(result.verifications, 3);
    let context = result.context;
    assert_eq!(context.skipped_over_budget(), 1);
    assert_eq!(context.snippets()[0].text(), "ALPHA");
    assert_eq!(context.snippets()[1].text(), "alpha?");
    assert_eq!(context.used_tokens(), BoundaryCost.count(&context.render()));
    assert!(context.used_tokens() <= 90);
}

fn some_ref(store: &Store) -> EvidenceRef {
    store
        .search("disk full", 1, Ranker::Lexical)
        .unwrap()
        .remove(0)
        .evidence
}

#[test]
fn tampered_refs_are_rejected() {
    let (_dir, store) = ingest();
    let good = some_ref(&store);
    assert!(store.verify(&good).is_ok());

    let mut bad_checksum = good.clone();
    bad_checksum.blake3[0] ^= 1;
    assert!(matches!(
        store.verify(&bad_checksum),
        Err(Error::Qzt(qzt::QztError::VerifiedChecksumMismatch))
    ));

    let mut shifted = good.clone();
    shifted.offset += 1;
    assert!(store.verify(&shifted).is_err());

    let mut longer = good.clone();
    longer.length += 1;
    assert!(store.verify(&longer).is_err());

    let mut other_container = good.clone();
    other_container.container_id[0] ^= 1;
    assert!(matches!(
        store.verify(&other_container),
        Err(Error::ContainerMismatch { .. })
    ));

    let mut unknown = good.clone();
    unknown.doc_id = "missing.txt".into();
    assert!(matches!(
        store.verify(&unknown),
        Err(Error::UnknownDocument(_))
    ));
}

#[test]
fn a_correct_checksum_under_the_wrong_document_is_rejected() {
    let (_dir, store) = ingest();
    let good = some_ref(&store);
    let other = store
        .index()
        .documents
        .iter()
        .find(|doc| doc.doc_id != good.doc_id)
        .unwrap();
    let mut misattributed = good.clone();
    misattributed.doc_id = other.doc_id.clone();
    assert!(matches!(
        store.verify(&misattributed),
        Err(Error::RangeOutsideDocument { .. })
    ));
}

#[test]
fn tampered_index_blocks_context_assembly() {
    let (dir, _store) = ingest();
    let store_dir = dir.path().join("store");
    let index_path = store_dir.join(INDEX_FILE);
    let index: serde_json::Value = serde_json::from_slice(&fs::read(index_path).unwrap()).unwrap();
    let payload = store_dir.join(format!(
        "index-{}.bin",
        index["layers"][0]["payload"].as_str().unwrap()
    ));
    let mut bytes = fs::read(&payload).unwrap();
    bytes[36] ^= 1;
    fs::write(&payload, &bytes).unwrap();
    assert!(matches!(
        Store::open(&store_dir),
        Err(Error::UnsupportedIndex(_))
    ));
    let rebuilt = Store::reindex(&store_dir, None).unwrap();
    assert!(!context(&rebuilt, "disk full", 4000).snippets().is_empty());
    fs::remove_file(payload).unwrap();
    assert!(Store::open(&store_dir).is_err());
    Store::reindex(&store_dir, None)
        .unwrap()
        .verify_all()
        .unwrap();
}

#[test]
fn tampered_evidence_file_is_refused_at_open() {
    let (dir, _store) = ingest();
    let store_dir = dir.path().join("store");
    let qzt_path = store_dir.join(QZT_FILE);
    let mut bytes = fs::read(&qzt_path).unwrap();
    let middle = bytes.len() / 2;
    bytes[middle] ^= 0x01;
    fs::write(&qzt_path, bytes).unwrap();
    assert!(matches!(
        Store::open(&store_dir),
        Err(Error::StoreIdentityMismatch { .. })
    ));
}

#[test]
fn non_utf8_input_is_rejected() {
    let dir = TempDir::new().unwrap();
    let input = dir.path().join("input");
    fs::create_dir(&input).unwrap();
    fs::write(input.join("bad.bin"), [0xff, 0xfe, 0x00]).unwrap();
    assert!(matches!(
        Store::ingest(&input, &dir.path().join("store"), None),
        Err(Error::NotUtf8 { .. })
    ));
}

#[test]
fn ingest_is_deterministic_and_skips_its_own_store() {
    let dir = TempDir::new().unwrap();
    let input = dir.path().join("input");
    fs::create_dir(&input).unwrap();
    fs::write(input.join("a.txt"), "alpha beta\n\ngamma\n").unwrap();
    let first = Store::ingest(&input, &dir.path().join("first"), None).unwrap();
    let second = Store::ingest(&input, &dir.path().join("second"), None).unwrap();
    assert_eq!(first.index().evidence, second.index().evidence);

    let inside = Store::ingest(&input, &input.join(".memory-pager"), None).unwrap();
    assert_eq!(inside.index().documents.len(), 1);
    assert_eq!(inside.index().evidence, first.index().evidence);
}

#[test]
fn ingest_refuses_to_overwrite_an_existing_store() {
    let (dir, _store) = ingest();
    let store_dir = dir.path().join("store");
    let before = fs::read(store_dir.join(QZT_FILE)).unwrap();
    let index_before = fs::read(store_dir.join(INDEX_FILE)).unwrap();

    let other = dir.path().join("other");
    fs::create_dir(&other).unwrap();
    fs::write(other.join("new.txt"), "different evidence\n").unwrap();
    assert!(matches!(
        Store::ingest(&other, &store_dir, None),
        Err(Error::StoreNotEmpty { .. })
    ));
    assert_eq!(fs::read(store_dir.join(QZT_FILE)).unwrap(), before);
    assert_eq!(fs::read(store_dir.join(INDEX_FILE)).unwrap(), index_before);
    assert!(Store::open(&store_dir).is_ok());
}

#[test]
fn index_from_a_different_indexer_is_refused() {
    let (dir, _store) = ingest();
    let store_dir = dir.path().join("store");
    let index_path = store_dir.join(INDEX_FILE);
    let mut index: serde_json::Value =
        serde_json::from_slice(&fs::read(&index_path).unwrap()).unwrap();
    index["indexer"]["model_version"] = "k1=2.0,b=0.75".into();
    fs::write(&index_path, serde_json::to_vec(&index).unwrap()).unwrap();
    assert!(matches!(
        Store::open(&store_dir),
        Err(Error::IndexerMismatch { .. })
    ));
}

#[test]
fn cli_demonstrates_ingest_query_context() {
    let dir = TempDir::new().unwrap();
    let store = dir.path().join("store");
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_memory-pager"))
            .env_remove("MEMORY_PAGER_MODELS")
            .env_remove("MEMORY_PAGER_EMBEDDER")
            .arg("--store")
            .arg(&store)
            .args(args)
            .output()
            .unwrap()
    };
    let ingest = run(&[
        "ingest",
        corpus().to_str().unwrap(),
        "--embedder",
        "hash-ngram-v1",
    ]);
    assert!(ingest.status.success(), "{ingest:?}");
    let summary = String::from_utf8_lossy(&ingest.stdout);
    assert!(summary.contains("ingested 4 documents"), "{summary}");
    assert!(summary.contains("embedder: hash-ngram-v1"), "{summary}");

    let query = run(&["query", "disk full", "--top-k", "2"]);
    assert!(query.status.success());
    assert_eq!(String::from_utf8_lossy(&query.stdout).lines().count(), 2);

    let context = run(&["context", "disk full", "--budget-tokens", "400"]);
    assert!(context.status.success());
    assert!(String::from_utf8_lossy(&context.stderr).contains("tokens (utf8-bytes)"));
    let text = String::from_utf8(context.stdout).unwrap();
    assert!(text.starts_with("--- [1] "));
    assert!(text.len() <= 400);

    let chars = run(&[
        "context",
        "ディスク 容量",
        "--budget-tokens",
        "300",
        "--token-counter",
        "chars",
        "--json",
    ]);
    assert!(chars.status.success());
    let json: serde_json::Value = serde_json::from_slice(&chars.stdout).unwrap();
    assert_eq!(json["token_counter"], "chars");
    assert!(json["used_tokens"].as_u64().unwrap() <= 300);

    assert_eq!(json["status"], "evidence");
    assert!(json["stop_reason"].is_string());
    let single = run(&[
        "context",
        "disk full",
        "--mode",
        "lexical",
        "--stop-on-verbatim",
        "--json",
    ]);
    assert!(single.status.success());
    let json: serde_json::Value = serde_json::from_slice(&single.stdout).unwrap();
    assert_eq!(json["stop_reason"], "verbatim");
    assert_eq!(json["verifications"], 1);
    assert_eq!(json["snippets"].as_array().unwrap().len(), 1);

    let lexical = run(&["query", "disk full", "--mode", "lexical"]);
    assert!(lexical.status.success());

    let reingest = run(&[
        "ingest",
        corpus().join("ops").to_str().unwrap(),
        "--embedder",
        "none",
    ]);
    assert!(!reingest.status.success());
    assert!(String::from_utf8_lossy(&reingest.stderr).contains("not empty"));

    let qzt_path = store.join(QZT_FILE);
    let mut bytes = fs::read(&qzt_path).unwrap();
    bytes[0] ^= 0x01;
    fs::write(&qzt_path, bytes).unwrap();
    let refused = run(&["context", "disk full"]);
    assert!(!refused.status.success());
    assert!(String::from_utf8_lossy(&refused.stderr).contains("identity mismatch"));
}

/// Charges one token even for empty text.
struct FixedCost;

impl TokenCounter for FixedCost {
    fn id(&self) -> &'static str {
        "fixed-cost"
    }

    fn count(&self, text: &str) -> usize {
        1 + text.len()
    }
}

#[test]
fn a_counter_with_fixed_cost_never_yields_a_context_over_budget() {
    let (_dir, store) = ingest();
    let result = assemble(&store, "disk full", Ranker::Lexical, options(0), &FixedCost);
    assert!(matches!(
        result,
        Err(Error::BudgetUnsatisfiable {
            budget: 0,
            empty_cost: 1,
            ..
        })
    ));

    for budget in [1, 50, 400, 4000] {
        let context = context_with(&store, "disk full", budget, &FixedCost);
        assert_eq!(context.used_tokens(), FixedCost.count(&context.render()));
        assert!(context.used_tokens() <= budget, "{budget}");
    }
}

/// Charges more for empty text than for any non-empty text.
struct EmptyCostsMore;

impl TokenCounter for EmptyCostsMore {
    fn id(&self) -> &'static str {
        "empty-costs-more"
    }

    fn count(&self, text: &str) -> usize {
        if text.is_empty() { 2 } else { 1 }
    }
}

#[test]
fn budget_unsatisfiable_only_when_the_fitted_context_is_empty() {
    let (_dir, store) = ingest();

    let context = context_with(&store, "disk full", 1, &EmptyCostsMore);
    assert_eq!(context.snippets().len(), 1);
    assert_eq!(context.used_tokens(), 1);

    let result = assemble(
        &store,
        "zzzqqq-no-such-term",
        Ranker::Lexical,
        options(1),
        &EmptyCostsMore,
    );
    assert!(matches!(
        result,
        Err(Error::BudgetUnsatisfiable {
            budget: 1,
            empty_cost: 2,
            ..
        })
    ));
}

/// Charges `usize::MAX` for any non-empty text.
struct Saturating;

impl TokenCounter for Saturating {
    fn id(&self) -> &'static str {
        "saturating"
    }

    fn count(&self, text: &str) -> usize {
        if text.is_empty() { 0 } else { usize::MAX }
    }
}

#[test]
fn huge_counts_do_not_overflow_the_budget_sum() {
    let (_dir, store) = ingest();
    let context = context_with(&store, "disk full", usize::MAX, &Saturating);
    assert_eq!(context.snippets().len(), 1);
    assert!(context.skipped_over_budget() >= 1);
    assert_eq!(context.used_tokens(), usize::MAX);
}

fn ingest_embedded(embedder: &dyn Embedder) -> (TempDir, Store) {
    let dir = TempDir::new().unwrap();
    let store = Store::ingest(&corpus(), &dir.path().join("store"), Some(embedder)).unwrap();
    (dir, store)
}

#[test]
fn empty_query_cannot_stop_at_a_semantic_hit() {
    let embedder = HashEmbedder::new();
    let (_dir, store) = ingest_embedded(&embedder);
    let result = assemble_with_policy(
        &store,
        "",
        Ranker::Semantic(&embedder),
        options(4000),
        &Utf8Bytes,
        SINGLE,
    );
    assert!(matches!(result, Err(Error::Invalid(_))));
    assert!(store.search("  ", 1, Ranker::Lexical).is_err());
}

#[test]
fn embedded_store_ranks_semantically_and_hybrid_with_verified_context() {
    let embedder = HashEmbedder::new();
    let (_dir, store) = ingest_embedded(&embedder);
    let embedding = store.index().embedding.as_ref().unwrap();
    assert_eq!(embedding.embedder, *embedder.info());
    assert_eq!(embedding.vectors.len(), store.index().passages.len());

    for ranker in [Ranker::Semantic(&embedder), Ranker::Hybrid(&embedder)] {
        let hits = store.search("disk full alert", 5, ranker).unwrap();
        assert_eq!(hits.len(), 5);
        assert!(hits.windows(2).all(|pair| pair[0].score >= pair[1].score));
        for budget in [0, 120, 400, 2000] {
            let context = assemble(
                &store,
                "ディスク容量の警告",
                ranker,
                options(budget),
                &Utf8Bytes,
            )
            .unwrap();
            assert!(context.used_tokens() <= budget);
            for snippet in context.snippets() {
                assert_eq!(
                    store.verify(snippet.evidence()).unwrap(),
                    snippet.text().as_bytes()
                );
            }
        }
    }
}

#[test]
fn hybrid_fuses_lexical_and_semantic_ranks() {
    let embedder = HashEmbedder::new();
    let (_dir, store) = ingest_embedded(&embedder);
    let lexical = store.search("disk full", 1, Ranker::Lexical).unwrap();
    let hybrid = store
        .search("disk full", 64, Ranker::Hybrid(&embedder))
        .unwrap();
    // A passage ranked first by both lists scores 2/(60+1); one listed by
    // only one ranking can score at most 1/61.
    assert!(hybrid[0].score <= 2.0 / 61.0 + 1e-12);
    assert!(hybrid.iter().any(|hit| hit.evidence == lexical[0].evidence));
}

#[test]
fn changing_the_embedder_requires_a_reindex() {
    let original = HashEmbedder::new();
    let (dir, store) = ingest_embedded(&original);
    let store_dir = dir.path().join("store");
    let qzt_before = fs::read(store_dir.join(QZT_FILE)).unwrap();

    let replacement = HashEmbedder::with_dims(128);
    for ranker in [Ranker::Semantic(&replacement), Ranker::Hybrid(&replacement)] {
        assert!(matches!(
            store.search("disk full", 3, ranker),
            Err(Error::EmbedderMismatch { .. })
        ));
    }
    let error = assemble(
        &store,
        "disk full",
        Ranker::Hybrid(&replacement),
        options(400),
        &Utf8Bytes,
    )
    .unwrap_err();
    assert!(error.to_string().contains("re-index required"), "{error}");

    let store = Store::reindex(&store_dir, Some(&replacement)).unwrap();
    assert_eq!(store.embedder_info(), Some(replacement.info()));
    assert_eq!(
        store
            .search("disk full", 3, Ranker::Hybrid(&replacement))
            .unwrap()
            .len(),
        3
    );
    assert!(matches!(
        store.search("disk full", 3, Ranker::Semantic(&original)),
        Err(Error::EmbedderMismatch { .. })
    ));
    assert_eq!(fs::read(store_dir.join(QZT_FILE)).unwrap(), qzt_before);

    let lexical_only = Store::reindex(&store_dir, None).unwrap();
    assert!(lexical_only.embedder_info().is_none());
    assert!(matches!(
        lexical_only.search("disk full", 3, Ranker::Semantic(&replacement)),
        Err(Error::NoEmbeddings)
    ));
}

#[test]
fn reindex_refuses_a_tampered_evidence_file() {
    let (dir, _store) = ingest_embedded(&HashEmbedder::new());
    let store_dir = dir.path().join("store");
    let qzt_path = store_dir.join(QZT_FILE);
    let mut bytes = fs::read(&qzt_path).unwrap();
    let last = bytes.len() - 1;
    bytes[last] ^= 0x01;
    fs::write(&qzt_path, bytes).unwrap();
    assert!(matches!(
        Store::reindex(&store_dir, None),
        Err(Error::StoreIdentityMismatch { .. })
    ));
}

#[test]
fn index_vectors_that_do_not_match_passages_are_refused() {
    let (dir, _store) = ingest_embedded(&HashEmbedder::new());
    let store_dir = dir.path().join("store");
    let index_path = store_dir.join(INDEX_FILE);
    let mut index: serde_json::Value =
        serde_json::from_slice(&fs::read(&index_path).unwrap()).unwrap();
    let hash = &mut index["layers"][0]["payload"];
    let mut bytes =
        fs::read(store_dir.join(format!("index-{}.bin", hash.as_str().unwrap()))).unwrap();
    bytes.pop();
    let digest = memory_pager::evidence::to_hex(&memory_pager::evidence::blake3(&bytes));
    fs::write(store_dir.join(format!("index-{digest}.bin")), bytes).unwrap();
    *hash = digest.into();
    fs::write(&index_path, serde_json::to_vec(&index).unwrap()).unwrap();
    assert!(matches!(
        Store::open(&store_dir),
        Err(Error::UnsupportedIndex(_))
    ));
}

#[test]
fn cli_flags_a_model_change_and_reindex_clears_it() {
    let dir = TempDir::new().unwrap();
    let store = dir.path().join("store");
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_memory-pager"))
            .env_remove("MEMORY_PAGER_MODELS")
            .env("MEMORY_PAGER_EMBEDDER", "hash-ngram-v1")
            .arg("--store")
            .arg(&store)
            .args(args)
            .output()
            .unwrap()
    };
    let ingest = run(&["ingest", corpus().to_str().unwrap()]);
    assert!(ingest.status.success(), "{ingest:?}");
    assert!(run(&["query", "disk full"]).status.success());

    // Switching the configured model without re-indexing is flagged.
    let switched = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_memory-pager"))
            .env_remove("MEMORY_PAGER_MODELS")
            .env("MEMORY_PAGER_EMBEDDER", "ruri-v3-30m")
            .arg("--store")
            .arg(&store)
            .args(args)
            .output()
            .unwrap()
    };
    for command in ["query", "context"] {
        let output = switched(&[command, "disk full"]);
        assert!(!output.status.success(), "{output:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains("re-index required"), "{stderr}");
        assert!(stderr.contains("hash-ngram-v1"), "{stderr}");
    }
    assert!(
        switched(&["query", "disk full", "--mode", "lexical"])
            .status
            .success()
    );

    // Simulate a build whose pinned model revision moved on.
    let index_path = store.join(INDEX_FILE);
    let mut index: serde_json::Value =
        serde_json::from_slice(&fs::read(&index_path).unwrap()).unwrap();
    index["embedder"]["revision"] = "0".into();
    fs::write(&index_path, serde_json::to_vec(&index).unwrap()).unwrap();

    let stale = run(&["context", "disk full"]);
    assert!(!stale.status.success());
    assert!(String::from_utf8_lossy(&stale.stderr).contains("re-index required"));
    assert!(
        !run(&["query", "disk full", "--mode", "lexical"])
            .status
            .success()
    );

    let reindex = run(&["reindex"]);
    assert!(reindex.status.success(), "{reindex:?}");
    assert!(String::from_utf8_lossy(&reindex.stdout).contains("re-indexed 4 documents"));
    assert!(
        run(&["context", "disk full", "--mode", "semantic"])
            .status
            .success()
    );

    let model = run(&["reindex", "--embedder", "ruri-v3-130m"]);
    assert!(!model.status.success());
    assert!(String::from_utf8_lossy(&model.stderr).contains("MEMORY_PAGER_MODELS"));
    let unknown = run(&["reindex", "--embedder", "no-such-model"]);
    assert!(String::from_utf8_lossy(&unknown.stderr).contains("unknown embedder"));
    assert!(
        run(&["query", "disk full", "--mode", "hybrid"])
            .status
            .success()
    );
}

#[test]
fn cli_flags_a_configured_model_over_a_lexical_only_index() {
    let dir = TempDir::new().unwrap();
    let store = dir.path().join("store");
    let run = |embedder: &str, args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_memory-pager"))
            .env_remove("MEMORY_PAGER_MODELS")
            .env("MEMORY_PAGER_EMBEDDER", embedder)
            .arg("--store")
            .arg(&store)
            .args(args)
            .output()
            .unwrap()
    };
    let ingest = run("none", &["ingest", corpus().to_str().unwrap()]);
    assert!(ingest.status.success(), "{ingest:?}");
    assert!(run("none", &["query", "disk full"]).status.success());

    // A model is configured but the index has no vectors: the default mode
    // must not quietly fall back to lexical.
    for command in ["query", "context"] {
        let output = run("hash-ngram-v1", &[command, "disk full"]);
        assert!(!output.status.success(), "{command}: {output:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains("re-index required"), "{stderr}");
    }
    let lexical = run(
        "hash-ngram-v1",
        &["query", "disk full", "--mode", "lexical"],
    );
    assert!(lexical.status.success(), "{lexical:?}");
    assert_ne!(lexical.stdout, [] as [u8; 0]);

    assert!(run("hash-ngram-v1", &["reindex"]).status.success());
    assert!(
        run("hash-ngram-v1", &["context", "disk full"])
            .status
            .success()
    );
    // And the reverse: vectors in the index, none configured.
    let output = run("none", &["query", "disk full"]);
    assert!(!output.status.success(), "{output:?}");
    assert!(String::from_utf8_lossy(&output.stderr).contains("re-index required"));
}

/// Rewrites `catalog.json`'s document list with `edit` and returns the store dir.
fn store_with_edited_documents(edit: impl Fn(&mut Vec<serde_json::Value>)) -> (TempDir, PathBuf) {
    let (dir, _store) = ingest();
    let store_dir = dir.path().join("store");
    let index_path = store_dir.join(INDEX_FILE);
    let mut index: serde_json::Value =
        serde_json::from_slice(&fs::read(&index_path).unwrap()).unwrap();
    edit(index["layers"][0]["documents"].as_array_mut().unwrap());
    fs::write(&index_path, serde_json::to_vec(&index).unwrap()).unwrap();
    (dir, store_dir)
}

#[test]
fn reindex_and_open_refuse_a_document_list_that_disagrees_with_the_container() {
    type Edit = fn(&mut Vec<serde_json::Value>);
    let edits: [(&str, Edit); 4] = [
        ("dropped", |docs| {
            docs.remove(0);
        }),
        ("shifted", |docs| {
            docs[0]["offset"] = 1.into();
        }),
        ("duplicated", |docs| {
            let first = docs[0].clone();
            docs.insert(1, first);
        }),
        ("reordered", |docs| docs.swap(0, 1)),
    ];
    for (name, edit) in edits {
        let (_dir, store_dir) = store_with_edited_documents(edit);
        let index_before = fs::read(store_dir.join(INDEX_FILE)).unwrap();
        for result in [
            Store::reindex(&store_dir, None).map(drop),
            Store::open(&store_dir).map(drop),
        ] {
            let error = result.expect_err(name);
            assert!(
                error
                    .to_string()
                    .contains("document list disagrees with the evidence container"),
                "{name}: {error}"
            );
        }
        assert_eq!(
            fs::read(store_dir.join(INDEX_FILE)).unwrap(),
            index_before,
            "{name}: a refused reindex must not replace catalog.json"
        );
    }
}
