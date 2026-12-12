//! End-to-end: ingest -> query -> context over the synthetic fixture corpus.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use memory_pager::store::{INDEX_FILE, QZT_FILE};
use memory_pager::{Context, ContextOptions, Error, EvidenceRef, Store, assemble};
use tempfile::TempDir;

const QUERIES: &[&str] = &[
    "disk full",
    "cache replication lag",
    "evidence archive checksum",
    "log archives rotated",
    "ディスク 容量",
    "no such term anywhere",
];

fn corpus() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/corpus")
}

fn ingest() -> (TempDir, Store) {
    let dir = TempDir::new().unwrap();
    let store = Store::ingest(&corpus(), &dir.path().join("store")).unwrap();
    (dir, store)
}

fn context(store: &Store, query: &str, budget_chars: usize) -> Context {
    let options = ContextOptions {
        budget_chars,
        max_candidates: 64,
    };
    assemble(store, query, options).unwrap()
}

#[test]
fn budget_is_never_exceeded() {
    let (_dir, store) = ingest();
    let mut non_empty = 0;
    for query in QUERIES {
        for budget in (0..=1500).step_by(7) {
            let context = context(&store, query, budget);
            let rendered = context.render().chars().count();
            assert_eq!(rendered, context.used_chars(), "{query} @ {budget}");
            assert!(rendered <= budget, "{query}: {rendered} > {budget}");
            non_empty += usize::from(!context.snippets().is_empty());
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
fn char_budget_counts_chars_not_bytes() {
    const QUERY: &str = "ディスク 容量";
    let (_dir, store) = ingest();
    let full = context(&store, QUERY, 4000);
    let snippet = &full.snippets()[0];
    assert_eq!(snippet.evidence().doc_id, "notes/memo.ja.txt");
    let cost = snippet.render(1).chars().count();
    assert!(
        snippet.render(1).len() > cost,
        "multibyte text costs chars, not bytes"
    );
    assert_eq!(
        context(&store, QUERY, cost).snippets()[0].evidence(),
        snippet.evidence()
    );
    let short = context(&store, QUERY, cost - 1);
    assert!(
        short
            .snippets()
            .iter()
            .all(|s| s.evidence() != snippet.evidence())
    );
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

fn some_ref(store: &Store) -> EvidenceRef {
    store.search("disk full", 1).remove(0).evidence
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
    let mut index: serde_json::Value =
        serde_json::from_slice(&fs::read(&index_path).unwrap()).unwrap();
    for passage in index["passages"].as_array_mut().unwrap() {
        let offset = passage["evidence"]["offset"].as_u64().unwrap();
        passage["evidence"]["offset"] = (offset + 1).into();
    }
    fs::write(&index_path, serde_json::to_vec(&index).unwrap()).unwrap();

    let store = Store::open(&store_dir).unwrap();
    let options = ContextOptions {
        budget_chars: 4000,
        max_candidates: 64,
    };
    assert!(assemble(&store, "disk full", options).is_err());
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
        Store::ingest(&input, &dir.path().join("store")),
        Err(Error::NotUtf8 { .. })
    ));
}

#[test]
fn ingest_is_deterministic_and_skips_its_own_store() {
    let dir = TempDir::new().unwrap();
    let input = dir.path().join("input");
    fs::create_dir(&input).unwrap();
    fs::write(input.join("a.txt"), "alpha beta\n\ngamma\n").unwrap();
    let first = Store::ingest(&input, &dir.path().join("first")).unwrap();
    let second = Store::ingest(&input, &dir.path().join("second")).unwrap();
    assert_eq!(first.index().evidence, second.index().evidence);

    let inside = Store::ingest(&input, &input.join(".memory-pager")).unwrap();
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
        Store::ingest(&other, &store_dir),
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
            .arg("--store")
            .arg(&store)
            .args(args)
            .output()
            .unwrap()
    };
    let ingest = run(&["ingest", corpus().to_str().unwrap()]);
    assert!(ingest.status.success(), "{ingest:?}");
    assert!(String::from_utf8_lossy(&ingest.stdout).contains("ingested 4 documents"));

    let query = run(&["query", "disk full", "--top-k", "2"]);
    assert!(query.status.success());
    assert_eq!(String::from_utf8_lossy(&query.stdout).lines().count(), 2);

    let context = run(&["context", "disk full", "--budget-chars", "400"]);
    assert!(context.status.success());
    let text = String::from_utf8(context.stdout).unwrap();
    assert!(text.starts_with("--- [1] "));
    assert!(text.chars().count() <= 400);

    let reingest = run(&["ingest", corpus().join("ops").to_str().unwrap()]);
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
