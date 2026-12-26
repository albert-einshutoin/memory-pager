//! Small, reproducible Japanese retrieval eval over `eval/ja`.
//!
//! `eval/ja/docs` is ingested once without vectors for BM25 and once per
//! embedder, each into a fresh temporary store, and timed separately; every
//! query in `eval/ja/queries.tsv` is then ranked lexically (BM25),
//! semantically and with hybrid RRF, and scored against its one relevant doc.
//!
//! ```text
//! MEMORY_PAGER_MODELS=<models-dir> cargo run --release --example ja_eval -- \
//!     hash-ngram-v1 ruri-v3-30m ruri-v3-130m
//! ```
//!
//! Model names other than `hash-ngram-v1` need their pinned files in
//! `<models-dir>/<name>` (see `scripts/fetch-model.sh`).

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use memory_pager::{Ranker, Store, embed};

/// Ranks considered for MRR and recall.
const DEPTH: usize = 10;

struct Scores {
    recall_at_1: f64,
    recall_at_3: f64,
    recall_at_5: f64,
    mrr_at_10: f64,
    mean_latency: Duration,
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("eval/ja");
    let queries = read_queries(&root.join("queries.tsv"))?;
    let models_dir = std::env::var_os("MEMORY_PAGER_MODELS").map(PathBuf::from);
    let names: Vec<String> = std::env::args().skip(1).collect();
    if names.is_empty() {
        return Err("usage: ja_eval <embedder>... (e.g. hash-ngram-v1 ruri-v3-130m)".into());
    }

    println!(
        "{} queries, {} docs; depth {DEPTH}",
        queries.len(),
        fs::read_dir(root.join("docs"))?.count()
    );
    println!("| embedder | mode | R@1 | R@3 | R@5 | MRR@10 | ingest s | ms/query |");
    println!("|---|---|---|---|---|---|---|---|");
    // BM25 gets its own lexical-only store so its ingest time is not the
    // first model's embedding time.
    let temp = tempfile::TempDir::new()?;
    let started = Instant::now();
    let store = Store::ingest(&root.join("docs"), &temp.path().join("store"), None)?;
    let ingest = started.elapsed().as_secs_f64();
    print_row(
        "bm25",
        "lexical",
        &score(&store, &queries, Ranker::Lexical, false)?,
        ingest,
    );
    for name in &names {
        let embedder = embed::load(name, models_dir.as_deref())?;
        let temp = tempfile::TempDir::new()?;
        let started = Instant::now();
        let store = Store::ingest(
            &root.join("docs"),
            &temp.path().join("store"),
            Some(&*embedder),
        )?;
        let ingest = started.elapsed().as_secs_f64();
        for (mode, ranker) in [
            ("semantic", Ranker::Semantic(&*embedder)),
            ("focused", Ranker::Hybrid(&*embedder)),
            ("hybrid", Ranker::Hybrid(&*embedder)),
        ] {
            print_row(
                name,
                mode,
                &score(&store, &queries, ranker, mode == "focused")?,
                ingest,
            );
        }
    }
    Ok(())
}

fn print_row(label: &str, mode: &str, scores: &Scores, ingest_secs: f64) {
    println!(
        "| {label} | {mode} | {:.3} | {:.3} | {:.3} | {:.3} | {ingest_secs:.2} | {:.1} |",
        scores.recall_at_1,
        scores.recall_at_3,
        scores.recall_at_5,
        scores.mrr_at_10,
        scores.mean_latency.as_secs_f64() * 1000.0,
    );
}

fn read_queries(path: &Path) -> Result<Vec<(String, String)>, Box<dyn std::error::Error>> {
    fs::read_to_string(path)?
        .lines()
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(|line| {
            line.split_once('\t')
                .map(|(query, doc)| (query.to_owned(), doc.to_owned()))
                .ok_or_else(|| format!("malformed line: {line}").into())
        })
        .collect()
}

fn score(
    store: &Store,
    queries: &[(String, String)],
    ranker: Ranker<'_>,
    focused: bool,
) -> memory_pager::Result<Scores> {
    let (mut top1, mut top5, mut reciprocal) = (0_u32, 0_u32, 0.0);
    let mut top3 = 0_u32;
    let mut elapsed = Duration::ZERO;
    for (query, relevant) in queries {
        let started = Instant::now();
        let hits = if focused {
            store.lookup(query, DEPTH, ranker)?
        } else {
            store.search(query, DEPTH, ranker)?
        };
        elapsed += started.elapsed();
        // Docs are single passages, so the first matching hit is the doc's rank.
        if let Some(rank) = hits.iter().position(|hit| hit.evidence.doc_id == *relevant) {
            top1 += u32::from(rank == 0);
            top3 += u32::from(rank < 3);
            top5 += u32::from(rank < 5);
            reciprocal += 1.0 / (rank + 1) as f64;
        }
    }
    let count = queries.len() as f64;
    Ok(Scores {
        recall_at_1: f64::from(top1) / count,
        recall_at_3: f64::from(top3) / count,
        recall_at_5: f64::from(top5) / count,
        mrr_at_10: reciprocal / count,
        mean_latency: elapsed / u32::try_from(queries.len()).unwrap_or(u32::MAX).max(1),
    })
}
