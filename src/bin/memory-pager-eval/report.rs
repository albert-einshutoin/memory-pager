// The comparability gate (`REFERENCE_*` constants and the checks in
// `mismatches`) is adapted from albert-einshutoin/qzt,
// examples/onecomp-comparable/report.rs at commit
// 169e21ae77070f8f0f3b382137794e1ee826cb76 (qzt PR #353). qzt is licensed
// MIT OR Apache-2.0; this adaptation is used under the MIT license.
// Copyright (c) the qzt authors. memory-pager: the gate returns the reasons a
// run is not comparable instead of a bool; the tables are new.

//! Markdown report: memory-pager's retrieval paths side by side, with
//! `OneComp`'s published `LogHub` figures only for a run that matches them.

use std::fmt::Write as _;

use serde_json::Value;

/// Published `LogHub` figures from the reference README
/// (`benchmark/compaction/README.md`, "Real corpora").
const REFERENCE_LOGHUB_CHARS: u64 = 2_079_045;
const REFERENCE_LOGHUB_COMPACTED_CHARS: u64 = 6_392;
/// SHA-256 of the pinned `LogHub` bodies joined with NUL. `OneComp` published
/// no digest; this is the corpus qzt #353 pinned (loghub `dd61d09`) and
/// checked file by file and needle by needle against the Python reference.
const REFERENCE_LOGHUB_SHA256: &str =
    "898e9aaf2383e8798f1f426eb806615151f25da0fe9ad2ed063b4221dac39ba5";
/// Observation ids in the reference's path order.
const REFERENCE_LOGHUB_IDS: [&str; 8] = [
    "Apache_2k.log",
    "BGL_2k.log",
    "HDFS_2k.log",
    "Hadoop_2k.log",
    "Linux_2k.log",
    "OpenSSH_2k.log",
    "Spark_2k.log",
    "Zookeeper_2k.log",
];
const REFERENCE_SEED: u64 = 20_260_829;
const REFERENCE_CONTEXT_CHARS: u64 = 24_000;

/// Why this run is not the published `LogHub` run; empty when it is.
pub fn mismatches(corpus: &Value) -> Vec<String> {
    let mut reasons = Vec::new();
    if corpus["mode"] != "corpus" {
        reasons.push(format!(
            "corpus mode is `{}`; OneComp published figures only for the LogHub files",
            s(&corpus["mode"])
        ));
    }
    if corpus["corpus_sha256"] != REFERENCE_LOGHUB_SHA256 {
        reasons.push(format!(
            "corpus SHA-256 `{}` is not the pinned LogHub `{REFERENCE_LOGHUB_SHA256}`",
            s(&corpus["corpus_sha256"])
        ));
    }
    if corpus["total_chars"].as_u64() != Some(REFERENCE_LOGHUB_CHARS) {
        reasons.push(format!(
            "corpus has {} chars, the published run {REFERENCE_LOGHUB_CHARS}",
            corpus["total_chars"]
        ));
    }
    let ids: Option<Vec<&str>> = corpus["files"]
        .as_array()
        .map(|files| files.iter().filter_map(|f| f["id"].as_str()).collect());
    if ids.as_deref() != Some(&REFERENCE_LOGHUB_IDS[..]) {
        reasons.push("observation ids or their order differ from the published run".to_owned());
    }
    if corpus["seed"].as_u64() != Some(REFERENCE_SEED) {
        reasons.push(format!("seed {} is not {REFERENCE_SEED}", corpus["seed"]));
    }
    if corpus["context_chars"].as_u64() != Some(REFERENCE_CONTEXT_CHARS) {
        reasons.push(format!(
            "`--context-chars` {} is not {REFERENCE_CONTEXT_CHARS}",
            corpus["context_chars"]
        ));
    }
    reasons
}

/// Renders one table cell from a column, or from a column's query set.
type ColumnCell = dyn Fn(&Column<'_>) -> String;
type SetCell = dyn Fn(&Value) -> String;

/// One column of the tables: a path and one of its rankers.
struct Column<'a> {
    label: String,
    path: &'a Value,
    ranker: &'a Value,
}

fn columns(result: &Value) -> Vec<Column<'_>> {
    let mut out = Vec::new();
    for path in result["paths"].as_array().into_iter().flatten() {
        for ranker in path["rankers"].as_array().into_iter().flatten() {
            let name = s(&ranker["ranker"]);
            let label = if path["path"] == "lexical" {
                "lexical (BM25)".to_owned()
            } else {
                format!("{} {name}", s(&path["path"]))
            };
            out.push(Column {
                label,
                path,
                ranker,
            });
        }
    }
    out
}

fn set<'a>(column: &Column<'a>, kind: &str) -> Option<&'a Value> {
    column.ranker["sets"]
        .as_array()?
        .iter()
        .find(|set| set["set"] == kind)
}

pub fn render(result: &Value) -> String {
    let corpus = &result["corpus"];
    let reasons = mismatches(corpus);
    let published = reasons.is_empty();
    let columns = columns(result);
    let mut out = String::new();
    let _ = writeln!(
        out,
        "# memory-pager under OneComp formal-v1 conditions ({})\n",
        s(&corpus["label"])
    );
    corpus_section(&mut out, corpus, &result["settings"]);
    let _ = writeln!(out, "## Comparability\n");
    if published {
        out.push_str(concat!(
            "The corpus SHA-256 matches the LogHub files qzt #353 pinned (OneComp publishes no ",
            "corpus hash), and the total chars, observation ids, seed and `--context-chars` match ",
            "the published run, so OneComp's published column is shown. The two systems still ",
            "measure different things in some rows; the last column says which.\n\n",
        ));
    } else {
        out.push_str("OneComp's published column is not shown because:\n\n");
        for reason in &reasons {
            let _ = writeln!(out, "- {reason}");
        }
        out.push('\n');
    }

    let _ = writeln!(
        out,
        "Selection `{}`. Counts include rendered evidence headers and bodies. The query, instructions and response are outside this budget. Prefix length through a hit is descriptive. Re-run each budget to measure recall.\n",
        s(&result["settings"]["selection"])
    );
    headline(&mut out, &columns, published);
    for kind in ["partial", "paraphrase"] {
        if columns.iter().any(|c| set(c, kind).is_some()) {
            quality_table(&mut out, &columns, kind);
        }
    }
    latency_table(&mut out, &columns);
    environment_section(&mut out, &result["environment"]);
    out
}

fn corpus_section(out: &mut String, corpus: &Value, settings: &Value) {
    let _ = writeln!(out, "## Corpus\n");
    let _ = writeln!(
        out,
        "- Mode `{}`; observations {}; total chars {}; total bytes {}",
        s(&corpus["mode"]),
        corpus["observations"],
        corpus["total_chars"],
        corpus["total_bytes"]
    );
    let _ = writeln!(
        out,
        "- Corpus SHA-256 (bodies joined with NUL): `{}`",
        s(&corpus["corpus_sha256"])
    );
    let _ = writeln!(
        out,
        "- Seed {}; `--context-chars` {}; settings `{settings}`\n",
        corpus["seed"], corpus["context_chars"]
    );
}

fn headline(out: &mut String, columns: &[Column<'_>], published: bool) {
    let _ = writeln!(out, "## Headline (exact needles)\n");
    table_header(out, columns, published);
    let budget = |c: &Column<'_>| {
        set(c, "exact").map_or_else(String::new, |set| {
            let chars = &set["request_chars"];
            format!(
                "{} / {} / {} ({})",
                n(&chars["p50"]),
                n(&chars["p95"]),
                n(&chars["max"]),
                if set["all_within_budget"] == true {
                    "all ≤ budget"
                } else {
                    "**over budget**"
                }
            )
        })
    };
    let recall = |c: &Column<'_>| set(c, "exact").map_or_else(String::new, recall_cell);
    let reconstruction = |c: &Column<'_>| {
        let r = &c.path["reconstruction"];
        format!(
            "exact {}, checksum {}",
            pct(&r["exact_reconstruction_rate"]),
            pct(&r["checksum_verification_rate"])
        )
    };
    let catalog = |c: &Column<'_>| pct(&c.path["catalog"]["catalog_completeness_rate"]);
    let ingest = |c: &Column<'_>| {
        let i = &c.path["ingest_ms"];
        format!(
            "cold {}; warm p50 {}",
            ms(&i["cold"]),
            ms(&i["warm"]["p50"])
        )
    };
    let rows: [(&str, &ColumnCell, String, &str); 5] = [
        (
            "Rendered context chars p50 / p95 / max",
            &budget,
            format!("{REFERENCE_LOGHUB_COMPACTED_CHARS} (one request, all 8)"),
            "**Partly.** Ours is the assembled context for one query under the budget; theirs is the whole compacted request that replaces all 8 bodies.",
        ),
        (
            "Exact needle recall",
            &recall,
            "8/8 exact".to_owned(),
            "Same needles, byte-exact. Ours: retrieved into the bounded context; theirs: recalled from the archive.",
        ),
        (
            "Body reconstruction",
            &reconstruction,
            "every body exact".to_owned(),
            "Yes: byte-exact restore with a checksum (ours: qzt BLAKE3 verified read + SHA-256).",
        ),
        (
            "Catalog completeness",
            &catalog,
            "not published".to_owned(),
            "Every observation listed by id.",
        ),
        (
            "Ingest latency",
            &ingest,
            "compaction + dispatch ~10 ms".to_owned(),
            "**No.** Ours packs, verifies, segments and indexes (and embeds) every byte.",
        ),
    ];
    for (metric, cell, theirs, note) in rows {
        let _ = write!(out, "| {metric} |");
        for column in columns {
            let _ = write!(out, " {} |", cell(column));
        }
        if published {
            let _ = write!(out, " {theirs} | {note} |");
        }
        out.push('\n');
    }
    out.push('\n');
}

fn table_header(out: &mut String, columns: &[Column<'_>], published: bool) {
    out.push_str("| Metric |");
    for column in columns {
        let _ = write!(out, " {} |", column.label);
    }
    if published {
        out.push_str(" OneComp published | Comparable? |");
    }
    out.push_str("\n|---|");
    for _ in columns {
        out.push_str("---|");
    }
    if published {
        out.push_str("---|---|");
    }
    out.push('\n');
}

fn recall_cell(set: &Value) -> String {
    let queries = set["queries"].as_u64().unwrap_or(0);
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let hits = (f(&set["needle_recall_rate"]) * queries as f64).round() as u64;
    let to_needle = &set["chars_to_needle"];
    let mut cell = format!(
        "{hits}/{queries} ({}){}",
        pct(&set["needle_recall_rate"]),
        if set["all_snippets_reverified"] == true {
            ""
        } else {
            " **unverified snippet**"
        }
    );
    if to_needle["count"].as_u64().unwrap_or(0) > 0 {
        let _ = write!(
            cell,
            "; chars to end of hit snippet p50 {}, max {} (hits only)",
            n(&to_needle["p50"]),
            n(&to_needle["max"])
        );
    }
    if set["recall_at_1"].is_number() {
        let _ = write!(
            cell,
            ", R@1/3/5 {}/{}/{}, snippet precision {}",
            pct(&set["recall_at_1"]),
            pct(&set["recall_at_3"]),
            pct(&set["recall_at_5"]),
            if set["snippet_precision"].is_number() {
                pct(&set["snippet_precision"])
            } else {
                "n/a".to_owned()
            }
        );
    }
    cell
}

fn quality_table(out: &mut String, columns: &[Column<'_>], kind: &str) {
    let _ = writeln!(out, "## {kind} queries (reported separately)\n");
    table_header(out, columns, false);
    let rows: [(&str, &SetCell); 3] = [
        ("Needle recall (own observation)", &recall_cell),
        ("Needle anywhere in context", &|set| {
            pct(&set["found_anywhere_rate"])
        }),
        ("Context chars p50 / max", &|set| {
            format!(
                "{} / {}",
                n(&set["request_chars"]["p50"]),
                n(&set["request_chars"]["max"])
            )
        }),
    ];
    for (metric, cell) in rows {
        let _ = write!(out, "| {metric} |");
        for column in columns {
            let _ = write!(
                out,
                " {} |",
                set(column, kind).map_or_else(String::new, cell)
            );
        }
        out.push('\n');
    }
    out.push('\n');
}

fn latency_table(out: &mut String, columns: &[Column<'_>]) {
    let _ = writeln!(out, "## Latency, ms (exact set; p50 / p95)\n");
    table_header(out, columns, false);
    let pair = |v: &Value| format!("{} / {}", ms(&v["p50"]), ms(&v["p95"]));
    let rows: [(&str, &str, &str); 5] = [
        ("Store open (cold)", "cold", "open_ms"),
        ("Query, cold", "cold", "query_ms"),
        ("Query, warm", "warm", "query_ms"),
        ("Assemble, cold", "cold", "assemble_ms"),
        ("Assemble, warm", "warm", "assemble_ms"),
    ];
    for (metric, phase, key) in rows {
        let _ = write!(out, "| {metric} |");
        for column in columns {
            let cell = set(column, "exact")
                .map_or_else(String::new, |set| pair(&set["latency"][phase][key]));
            let _ = write!(out, " {cell} |");
        }
        out.push('\n');
    }
    let _ = write!(out, "| Ingest, cold / warm p50 / warm p95 |");
    for column in columns {
        let i = &column.path["ingest_ms"];
        let _ = write!(
            out,
            " {} / {} / {} |",
            ms(&i["cold"]),
            ms(&i["warm"]["p50"]),
            ms(&i["warm"]["p95"])
        );
    }
    let _ = write!(out, "\n| Restore one body p50 / p95 |");
    for column in columns {
        let _ = write!(
            out,
            " {} |",
            pair(&column.path["reconstruction"]["restore_ms"])
        );
    }
    let _ = write!(out, "\n| Model load |");
    for column in columns {
        let _ = write!(out, " {} |", ms(&column.path["model_load_ms"]));
    }
    out.push_str("\n\n");
}

fn environment_section(out: &mut String, env: &Value) {
    let _ = writeln!(out, "## Environment\n");
    let _ = writeln!(
        out,
        "- CPU {}; logical CPUs {}; RAM {}; OS {} {} {}",
        s(&env["cpu"]),
        env["logical_cpus"],
        s(&env["memory"]),
        s(&env["os"]),
        s(&env["os_version"]),
        s(&env["arch"])
    );
    let _ = writeln!(
        out,
        "- {}; build profile {}; features {}; RAYON_NUM_THREADS {}",
        s(&env["rustc"]),
        s(&env["build_profile"]),
        env["features"],
        s(&env["rayon_num_threads"])
    );
    let _ = writeln!(
        out,
        "- Load average before / after: {} / {}; timing guard: {}",
        s(&env["load_average_before"]),
        s(&env["load_average_after"]),
        s(&env["timing_guard"])
    );
}

fn s(value: &Value) -> &str {
    value.as_str().unwrap_or("unknown")
}

fn f(value: &Value) -> f64 {
    value.as_f64().unwrap_or(f64::NAN)
}

fn n(value: &Value) -> String {
    value
        .as_f64()
        .map_or_else(|| "–".to_owned(), |v| format!("{v:.0}"))
}

fn ms(value: &Value) -> String {
    value.as_f64().map_or_else(
        || "–".to_owned(),
        |v| {
            if v < 10.0 {
                format!("{v:.3}")
            } else {
                format!("{v:.1}")
            }
        },
    )
}

fn pct(value: &Value) -> String {
    value
        .as_f64()
        .map_or_else(|| "–".to_owned(), |v| format!("{:.1}%", v * 100.0))
}

#[cfg(test)]
mod tests {
    use super::{REFERENCE_LOGHUB_IDS, mismatches, render};
    use serde_json::{Value, json};

    fn pinned_loghub_result() -> Value {
        let files: Vec<Value> = REFERENCE_LOGHUB_IDS
            .iter()
            .map(|id| json!({ "id": id }))
            .collect();
        json!({
            "corpus": {
                "mode": "corpus",
                "label": "loghub",
                "seed": 20_260_829,
                "context_chars": 24_000,
                "observations": 8,
                "total_chars": 2_079_045,
                "total_bytes": 2_079_045,
                "corpus_sha256": "898e9aaf2383e8798f1f426eb806615151f25da0fe9ad2ed063b4221dac39ba5",
                "files": files,
            },
            "paths": [{
                "path": "lexical",
                "catalog": { "catalog_completeness_rate": 1.0 },
                "reconstruction": { "exact_reconstruction_rate": 1.0, "checksum_verification_rate": 1.0 },
                "ingest_ms": { "cold": 12.0, "warm": { "count": 1, "p50": 11.0, "p95": 11.0 } },
                "rankers": [{ "ranker": "lexical", "sets": [{
                    "set": "exact", "queries": 8, "needle_recall_rate": 1.0,
                    "all_within_budget": true, "all_snippets_reverified": true,
                    "request_chars": { "p50": 23_000.0, "p95": 23_900.0, "max": 23_990.0 },
                    "chars_to_needle": { "count": 8, "p50": 300.0, "max": 900.0 },
                }]}],
            }],
            "settings": {},
            "environment": {},
        })
    }

    #[test]
    fn pinned_loghub_run_shows_published_figures() {
        let result = pinned_loghub_result();
        assert_eq!(mismatches(&result["corpus"]), Vec::<String>::new());
        let report = render(&result);
        assert!(report.contains("| OneComp published |"), "{report}");
        assert!(report.contains("6392"));
        assert!(report.contains("8/8 (100.0%)"));
        assert!(report.contains("all ≤ budget"));
    }

    #[test]
    fn same_size_corpus_with_other_bytes_shows_no_published_figures() {
        let mut result = pinned_loghub_result();
        result["corpus"]["corpus_sha256"] =
            json!("2fddc5e0fe86fd90e8326714501568ea89a48fb36442d8743b2492ffffa260a4");
        let report = render(&result);
        assert!(!report.contains("| OneComp published |"), "{report}");
        assert!(!report.contains("6392"));
        assert!(report.contains("corpus SHA-256 `2fddc5e0"));
    }

    #[test]
    fn every_other_condition_is_named_when_it_differs() {
        for (field, value, reason) in [
            ("seed", json!(1), "seed 1"),
            ("context_chars", json!(32_000), "`--context-chars` 32000"),
            ("files", json!([{ "id": "renamed.log" }]), "observation ids"),
            ("mode", json!("generated"), "corpus mode"),
        ] {
            let mut result = pinned_loghub_result();
            result["corpus"][field] = value;
            let report = render(&result);
            assert!(!report.contains("| OneComp published |"), "{field}");
            assert!(report.contains(reason), "{field}: {report}");
        }
    }

    #[test]
    fn over_budget_and_unverified_contexts_are_flagged() {
        let mut result = pinned_loghub_result();
        let set = &mut result["paths"][0]["rankers"][0]["sets"][0];
        set["all_within_budget"] = json!(false);
        set["all_snippets_reverified"] = json!(false);
        let report = render(&result);
        assert!(report.contains("**over budget**"));
        assert!(report.contains("**unverified snippet**"));
    }
}
