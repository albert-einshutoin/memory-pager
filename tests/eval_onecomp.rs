//! End-to-end check of `memory-pager-eval onecomp` on small corpora, with the
//! model-free `hash-ngram-v1` embedder so CI needs no weights.

use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use serde_json::Value;

fn eval(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_memory-pager-eval"))
        .arg("onecomp")
        .args(args)
        .output()
        .expect("run memory-pager-eval")
}

fn run_ok(args: &[&str], out: &Path) -> Value {
    let mut all = vec!["--output-dir", out.to_str().unwrap()];
    all.extend_from_slice(args);
    let output = eval(&all);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(!out.join("work").exists(), "stores are removed");
    serde_json::from_str(&fs::read_to_string(out.join("result.json")).unwrap()).unwrap()
}

fn sets(result: &Value) -> Vec<(String, &Value)> {
    let mut out = Vec::new();
    for path in result["paths"].as_array().unwrap() {
        for ranker in path["rankers"].as_array().unwrap() {
            for set in ranker["sets"].as_array().unwrap() {
                let label = format!(
                    "{}/{}/{}",
                    path["path"].as_str().unwrap(),
                    ranker["ranker"].as_str().unwrap(),
                    set["set"].as_str().unwrap()
                );
                out.push((label, set));
            }
        }
    }
    out
}

#[test]
fn generated_run_stays_in_budget_and_recalls_exact_needles_lexically() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("out");
    let result = run_ok(
        &[
            "--observations",
            "6",
            "--body-chars",
            "3000",
            "--context-chars",
            "4000",
            "--embedder",
            "hash-ngram-v1",
            "--ingest-repeats",
            "1",
            "--warm-rounds",
            "1",
        ],
        &out,
    );

    let paths = result["paths"].as_array().unwrap();
    assert_eq!(paths.len(), 2, "lexical + one embedder");
    for path in paths {
        assert_eq!(path["catalog"]["catalog_completeness_rate"], 1.0);
        assert_eq!(path["catalog"]["extra_documents"], 0);
        assert_eq!(path["reconstruction"]["exact_reconstruction_rate"], 1.0);
        assert_eq!(path["reconstruction"]["checksum_verification_rate"], 1.0);
    }
    for (label, set) in sets(&result) {
        assert_eq!(set["queries"], 6, "{label}");
        assert_eq!(set["all_within_budget"], true, "{label}");
        assert_eq!(set["all_snippets_reverified"], true, "{label}");
        assert!(
            set["request_chars"]["max"].as_f64().unwrap() <= 4000.0,
            "{label}"
        );
        assert_eq!(set["latency"]["warm"]["query_ms"]["count"], 6, "{label}");
    }
    // The markers are unique tokens, so BM25 must put each first.
    let (_, lexical_exact) = &sets(&result)[0];
    assert_eq!(lexical_exact["needle_recall_rate"], 1.0);
    for key in ["recall_at_1", "recall_at_3", "recall_at_5"] {
        assert_eq!(lexical_exact[key], 1.0);
    }
    assert!(lexical_exact["snippet_precision"].as_f64().unwrap() > 0.0);
    assert_eq!(result["settings"]["stop_on_verbatim"], false);
    assert_eq!(
        lexical_exact["per_query"][0]["stop_reason"],
        "candidates_exhausted"
    );

    let report = fs::read_to_string(out.join("report.md")).unwrap();
    assert!(!report.contains("| OneComp published |"), "{report}");
    assert!(report.contains("corpus mode is `generated`"));
    // No body text leaks into the outputs: needles appear only as hashes.
    let json = fs::read_to_string(out.join("result.json")).unwrap();
    assert!(!json.contains("VERIFY-20260829-0000"));
}

#[test]
fn corpus_run_uses_paraphrases_pinned_to_their_needles() {
    let dir = tempfile::tempdir().unwrap();
    let corpus = dir.path().join("corpus");
    fs::create_dir(&corpus).unwrap();
    // One qualifying line per file, so each needle is known in advance.
    fs::write(
        corpus.join("a.log"),
        "short\nalpha service started on port 8080\n",
    )
    .unwrap();
    fs::write(
        corpus.join("b.log"),
        "tiny\nbeta worker failed to connect\n",
    )
    .unwrap();
    // SHA-256 of the two needles above (`printf %s '<needle>' | shasum -a 256`).
    let a = "6a991cd9dd73c7cc15dbcb09f87262b5c67ad749fb069c305f4f58d5d73b3a54";
    let b = "c44151fdbec7b9e3061ba39247e54af70582f2ada579e919f1d338de92e353b6";
    let tsv = dir.path().join("p.tsv");
    fs::write(
        &tsv,
        format!(
            "# test\na.log\t{a}\tservice alpha listening, port 8080\nb.log\t{b}\tconnection failure in the beta worker\n"
        ),
    )
    .unwrap();
    let out = dir.path().join("out");
    let result = run_ok(
        &[
            "--corpus",
            corpus.to_str().unwrap(),
            "--paraphrases",
            tsv.to_str().unwrap(),
            "--stop-on-verbatim",
            "--ingest-repeats",
            "0",
            "--warm-rounds",
            "1",
        ],
        &out,
    );
    assert_eq!(result["settings"]["stop_on_verbatim"], true);
    for row in sets(&result)[0].1["per_query"].as_array().unwrap() {
        assert_eq!(row["stop_reason"], "verbatim");
        assert_eq!(row["verifications"], 1);
    }
    assert_eq!(result["corpus"]["mode"], "corpus");
    assert_eq!(result["corpus"]["files"][0]["id"], "a.log");
    let names: Vec<&str> = result["query_sets"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["set"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["exact", "partial", "paraphrase"]);
    for (label, set) in sets(&result) {
        assert_eq!(set["all_within_budget"], true, "{label}");
        assert_eq!(set["needle_recall_rate"], 1.0, "{label}");
    }

    // A paraphrase written for another needle is rejected, not scored.
    fs::write(&tsv, format!("a.log\t{b}\tx\nb.log\t{b}\ty\n")).unwrap();
    let rejected = eval(&[
        "--output-dir",
        dir.path().join("out2").to_str().unwrap(),
        "--corpus",
        corpus.to_str().unwrap(),
        "--paraphrases",
        tsv.to_str().unwrap(),
    ]);
    assert!(!rejected.status.success());
    assert!(String::from_utf8_lossy(&rejected.stderr).contains("written for needle"));
}

#[test]
fn refuses_a_non_empty_output_dir() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("keep"), "x").unwrap();
    let output = eval(&["--output-dir", dir.path().to_str().unwrap()]);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("must be new or empty"));
    assert_eq!(fs::read_to_string(dir.path().join("keep")).unwrap(), "x");
}

#[test]
fn a_guard_that_cannot_be_checked_stops_the_run() {
    let dir = tempfile::tempdir().unwrap();
    let plain = dir.path().join("plain");
    fs::write(&plain, "x").unwrap();
    let out = dir.path().join("out");
    // stat fails with ENOTDIR here; treating that as "absent" would time
    // phases the report then calls guarded.
    let output = eval(&[
        "--output-dir",
        out.to_str().unwrap(),
        "--observations",
        "2",
        "--body-chars",
        "200",
        "--wait-while-exists",
        plain.join("guard").to_str().unwrap(),
    ]);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("cannot check guard"));
    assert!(!out.join("result.json").exists());
    assert_eq!(fs::read_dir(out).unwrap().count(), 0);
}

#[test]
fn one_guarded_request_replays_every_page_and_cleans_up_on_failure() {
    let tmp = tempfile::tempdir().unwrap();
    let run = |budget: &str, out: &Path| {
        Command::new(env!("CARGO_BIN_EXE_memory-pager-eval"))
            .args([
                "compact",
                "--observations",
                "17",
                "--body-chars",
                "1600",
                "--context-chars",
                budget,
                "--output-dir",
            ])
            .arg(out)
            .output()
            .unwrap()
    };
    let out = tmp.path().join("run");
    let result = run("2000", &out);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let data = fs::read_to_string(out.join("result.json")).unwrap();
    assert!(!data.contains("VERIFY-"));
    let report: Value = serde_json::from_str(&data).unwrap();
    let m = &report["metrics"];
    assert_eq!(m["occurrence_count"], 17);
    assert_eq!(m["retry_idempotent"], true);
    assert_eq!(m["indexed_body_search_exact"], true);
    assert_eq!(m["sequential_chunk_reconstruction_exact"], true);
    assert_eq!(m["chunk_recall_ms"]["count"], 2);
    for key in [
        "catalog_completeness_rate",
        "exact_reconstruction_rate",
        "checksum_verification_rate",
        "needle_recovery_rate",
        "provider_guard_coverage",
    ] {
        assert_eq!(m[key], 1.0);
    }
    assert!(m["compacted_chars"].as_u64().unwrap() <= 2000);
    assert!(m["baseline_chars"].as_u64().unwrap() > 27000);
    assert_eq!(fs::read_dir(&out).unwrap().count(), 1);
    assert!(!run("2000", &out).status.success());
    let failed = tmp.path().join("failed");
    let error = run("10", &failed);
    assert!(!error.status.success());
    assert!(String::from_utf8_lossy(&error.stderr).contains("exceeds budget"));
    assert_eq!(fs::read_dir(failed).unwrap().count(), 0);
}

#[cfg(unix)]
#[test]
fn corpus_rejects_links_before_copying() {
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("input");
    fs::create_dir(&input).unwrap();
    let raw = dir.path().join("private");
    fs::write(&raw, "private body").unwrap();
    std::os::unix::fs::symlink(raw, input.join("link")).unwrap();
    let out = dir.path().join("out");
    let output = eval(&[
        "--corpus",
        input.to_str().unwrap(),
        "--output-dir",
        out.to_str().unwrap(),
    ]);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("regular files"));
    assert_eq!(fs::read_dir(out).unwrap().count(), 0);
}
