//! Real-model checks. They need model files fetched with
//! `scripts/fetch-model.sh <name> <dir>` and `MEMORY_PAGER_MODELS=<dir>`, so
//! they are ignored by default and CI never downloads weights:
//!
//! `MEMORY_PAGER_MODELS=<dir> cargo test --release --test models -- --ignored`

#![cfg(feature = "candle")]

use std::path::PathBuf;

use memory_pager::embed::{CandleEmbedder, Embedder, TextKind, cosine, registry};
use memory_pager::{ContextOptions, Ranker, Store, Utf8Bytes, assemble};

fn models_dir() -> PathBuf {
    std::env::var_os("MEMORY_PAGER_MODELS")
        .map(PathBuf::from)
        .expect("set MEMORY_PAGER_MODELS to the directory fetch-model.sh wrote")
}

fn load(name: &str) -> CandleEmbedder {
    let spec = registry::find(name).unwrap();
    CandleEmbedder::load(spec, &models_dir().join(name)).unwrap()
}

/// The cosine-similarity matrix published on the ruri-v3-130m model card
/// (sentence-transformers, same revision), reproduced to 2e-3.
#[test]
#[ignore = "needs ruri-v3-130m model files; set MEMORY_PAGER_MODELS"]
fn ruri_v3_130m_matches_the_model_card_similarities() {
    let sentences = [
        "川べりでサーフボードを持った人たちがいます",
        "サーファーたちが川べりに立っています",
        "トピック: 瑠璃色のサーファー",
        "検索クエリ: 瑠璃色はどんな色？",
        "検索文書: 瑠璃色（るりいろ）は、紫みを帯びた濃い青。名は、半貴石の瑠璃（ラピスラズリ、英: lapis lazuli）による。JIS慣用色名では「こい紫みの青」（略号 dp-pB）と定義している[1][2]。",
    ];
    let expected = [
        [1.0000, 0.9564, 0.8183, 0.7000, 0.7108],
        [0.9564, 1.0000, 0.8112, 0.6994, 0.7117],
        [0.8183, 0.8112, 1.0000, 0.8788, 0.8514],
        [0.7000, 0.6994, 0.8788, 1.0000, 0.9448],
        [0.7108, 0.7117, 0.8514, 0.9448, 1.0000],
    ];
    let vectors = load("ruri-v3-130m").embed_raw(&sentences).unwrap();
    for (i, row) in expected.iter().enumerate() {
        for (j, want) in row.iter().enumerate() {
            let got = cosine(&vectors[i], &vectors[j]);
            assert!(
                (got - want).abs() < 2e-3,
                "[{i}][{j}] got {got:.4}, want {want:.4}"
            );
        }
    }
}

/// Batching (with padding) must not change any vector.
#[test]
#[ignore = "needs ruri-v3-130m model files; set MEMORY_PAGER_MODELS"]
fn batched_embeddings_equal_one_at_a_time() {
    let embedder = load("ruri-v3-130m");
    let short = "猫";
    let long = "ディスクが満杯になったので古いログを圧縮して別のボリュームへ移した。".repeat(6);
    let texts = [short, long.as_str(), "設定ファイルの場所"];
    let batched = embedder.embed(&texts, TextKind::Document).unwrap();
    for (text, vector) in texts.iter().zip(&batched) {
        let alone = embedder
            .embed(&[text], TextKind::Document)
            .unwrap()
            .remove(0);
        assert!(cosine(vector, &alone) > 0.9999, "{text}");
        assert!(vector.iter().all(|x| x.is_finite()));
    }
}

/// End to end with the default model: ingest, hybrid query, budgeted context
/// whose every snippet was read back through qzt's verified reads.
#[test]
#[ignore = "needs ruri-v3-130m model files; set MEMORY_PAGER_MODELS"]
fn default_model_end_to_end() {
    let corpus = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/corpus");
    let dir = tempfile::tempdir().unwrap();
    let embedder = load("ruri-v3-130m");
    let store = Store::ingest(&corpus, &dir.path().join("store"), Some(&embedder)).unwrap();
    let ranker = Ranker::Hybrid(&embedder);
    assert!(
        store
            .lookup("契約更新の違約金はいくらですか", 5, ranker)
            .unwrap()
            .is_empty()
    );
    for (query, expected) in [
        ("ディスクの空きがない", "ディスク"),
        ("キャッシュの複製遅延は何秒だった？", "41"),
    ] {
        let hits = store.lookup(query, 5, ranker).unwrap();
        let body = String::from_utf8(store.verify(&hits[0].evidence).unwrap()).unwrap();
        assert!(body.contains(expected), "{body}");
    }
    let path = models_dir().join("ruri-v3-130m/tokenizer.json");
    let counter = memory_pager::budget::ModelCounter::load(&path).unwrap();
    let result = memory_pager::assemble_selected(
        &store,
        "ディスクの空きがない",
        ranker,
        ContextOptions {
            budget_tokens: 100,
            max_candidates: 64,
        },
        &counter,
        memory_pager::Selection::Focused,
    )
    .unwrap();
    let mut tokenizer = tokenizers::Tokenizer::from_file(path).unwrap();
    tokenizer.with_padding(None).with_truncation(None).unwrap();
    let count = tokenizer
        .encode(result.context.render(), false)
        .unwrap()
        .len();
    assert!(count > 0 && count <= 100);
    assert_eq!(result.context.used_tokens(), count);
    let hits = store
        .search(
            "ストレージの空きがなくなった",
            3,
            Ranker::Semantic(&embedder),
        )
        .unwrap();
    assert_eq!(hits[0].evidence.doc_id, "notes/memo.ja.txt");
    let options = ContextOptions {
        budget_tokens: 600,
        max_candidates: 16,
    };
    let context = assemble(
        &store,
        "ストレージの空きがなくなった",
        Ranker::Hybrid(&embedder),
        options,
        &Utf8Bytes,
    )
    .unwrap();
    assert!(!context.snippets().is_empty());
    assert!(context.used_tokens() <= 600);
    for snippet in context.snippets() {
        assert_eq!(
            store.verify(snippet.evidence()).unwrap(),
            snippet.text().as_bytes()
        );
    }
}

/// The tail of a long unbroken line stays searchable: two documents that
/// differ only after 2,600 bytes of shared text get different passages, and
/// the tail query finds its own document. A passage past the model's input
/// limit is refused instead of being silently truncated.
#[test]
#[ignore = "needs ruri-v3-130m model files; set MEMORY_PAGER_MODELS"]
fn long_lines_keep_their_tail_searchable() {
    let shared = "猫 ".repeat(650);
    let docs = tempfile::tempdir().unwrap();
    std::fs::write(
        docs.path().join("meal.txt"),
        format!("{shared}夕食に鍋料理を作った"),
    )
    .unwrap();
    std::fs::write(
        docs.path().join("move.txt"),
        format!("{shared}来月に引っ越しをする"),
    )
    .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let embedder = load("ruri-v3-130m");
    let store = Store::ingest(docs.path(), &dir.path().join("store"), Some(&embedder)).unwrap();
    for (query, doc_id) in [("引っ越しの予定", "move.txt"), ("鍋料理", "meal.txt")] {
        let hits = store.search(query, 1, Ranker::Semantic(&embedder)).unwrap();
        assert_eq!(hits[0].evidence.doc_id, doc_id, "{query}");
    }

    let too_long = shared.repeat(2);
    let error = embedder
        .embed(&[too_long.as_str()], TextKind::Document)
        .unwrap_err();
    assert!(error.to_string().contains("would be truncated"), "{error}");
    assert!(
        embedder
            .embed(&[too_long.as_str()], TextKind::Query)
            .is_err()
    );
}
