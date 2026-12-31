//! The retrieval path and trust boundary are testable without network or weights.
use memory_pager::{
    Embedder, EmbedderInfo, HashEmbedder, Result, TextKind, evidence,
    store::archive::{Archive, SemanticIndex},
};
use std::{
    fs,
    io::Write,
    process::{Command, Stdio},
};

struct Synonyms(EmbedderInfo);

impl Embedder for Synonyms {
    fn info(&self) -> &EmbedderInfo {
        &self.0
    }
    fn embed(&self, inputs: &[&str], kind: TextKind) -> Result<Vec<Vec<f32>>> {
        Ok(inputs
            .iter()
            .map(|s| match kind {
                TextKind::Query if s.contains("automobile") => vec![1., 0., 0., 0.],
                TextKind::Document if s.contains("自動車") => vec![1., 0., 0., 0.],
                _ if s.trim().is_empty() => vec![0.; 4],
                _ => vec![0., 1., 0., 0.],
            })
            .collect())
    }
}

fn model() -> Synonyms {
    let mut info = HashEmbedder::with_dims(4).info().clone();
    info.name = "fixture".into();
    Synonyms(info)
}

#[test]
fn potion_only_lookup_keeps_verified_paraphrases_as_candidates() {
    use memory_pager::{Ranker, Status, Store, embed::registry};
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("source");
    fs::write(&src, "自動車\n\npiano").unwrap();
    let mut embedder = model();
    embedder.0.name = registry::POTION.into();
    let store = Store::ingest(&src, &tmp.path().join("store"), Some(&embedder)).unwrap();
    let rank = Ranker::Semantic(&embedder);
    let result = store.query("automobile", 5, rank, true).unwrap();
    assert_eq!(result.status, Status::SemanticCandidate);
    assert_eq!(result.hits.len(), 1);
    assert!(!result.hits[0].literal);
    assert_eq!(
        store.verify(&result.hits[0].evidence).unwrap(),
        "自動車\n".as_bytes()
    );
}

#[test]
fn cross_block_paraphrase_reads_only_selected_evidence() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("archive");
    let src = tmp.path().join("source");
    // More than one index page. A split UTF-8 scalar lies at the block edge.
    let text = format!(
        "{}自動車は車庫にある。{}",
        "a".repeat(65536 * 50 - 1),
        "猫".repeat(270_000)
    );
    fs::write(&src, &text).unwrap();
    let archive = Archive::build(&src, &dir).unwrap();
    let pin = evidence::from_hex(&archive.catalog_digest()).unwrap();
    fs::remove_file(src).unwrap();
    let model = model();
    let receipt = Archive::index_semantic(&dir, pin, &model).unwrap();
    assert!(receipt.rows > 8192);
    assert_eq!(receipt.work.decoded_bytes, text.len() as u64);
    let digest = evidence::from_hex(&receipt.index_blake3).unwrap();
    let index = SemanticIndex::open(&dir, pin, digest, &model).unwrap();
    let q = "Where is the automobile?";
    let report = index.search(q, 5).unwrap();
    assert!(report.approximate);
    assert!(report.vector_read_bytes < receipt.rows as u64);
    assert!(report.work.decoded_bytes < text.len() as u64);
    let hit = &report.hits[0];
    assert!(hit.text.contains("自動車は車庫にある。"));
    assert_eq!(hit.bm25.to_bits(), 0f64.to_bits());
    let bytes = archive.read(hit.offset, hit.length).unwrap().0;
    assert_eq!(hit.text.as_bytes(), bytes);
    assert_eq!(hit.blake3, evidence::blake3(&bytes));
    let scored = archive
        .read(hit.passage_offset, hit.passage_length)
        .unwrap()
        .0;
    assert!(String::from_utf8(scored).unwrap().contains("自動車"));
    let warm = index.search(q, 5).unwrap();
    assert_eq!(
        serde_json::to_value(&warm.hits).unwrap(),
        serde_json::to_value(&report.hits).unwrap()
    );
    assert!(warm.work.decoded_bytes > 0 && warm.work.decoded_bytes <= report.work.decoded_bytes);
    for (question, k) in [("", 1), ("  !", 1), (&"a".repeat(4097), 1), (q, 0), (q, 21)] {
        assert!(index.search(question, k).is_err());
    }
}

#[test]
fn clustered_results_keep_distinct_scored_evidence_inside_one_citation() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("archive");
    let src = tmp.path().join("source");
    // The first scored passage includes the second paragraph's heading,
    // but its answer appears later. Both passages fit in one citation.
    let first = format!("{:<191}\n", "**Amber** was proposed in June.");
    let second = format!("Amber decision {} approved in July.", "岸".repeat(100));
    fs::write(&src, format!("{first}{second:<480}")).unwrap();
    let pin = evidence::from_hex(&Archive::build(&src, &dir).unwrap().catalog_digest()).unwrap();
    let model = model();
    let receipt = Archive::index_semantic(&dir, pin, &model).unwrap();
    let digest = evidence::from_hex(&receipt.index_blake3).unwrap();
    let index = SemanticIndex::open(&dir, pin, digest, &model).unwrap();
    let routes = evidence::from_hex(&index.index_routes().unwrap().routes_blake3).unwrap();
    let result = index
        .with_routes(routes)
        .unwrap()
        .search("Amber", 5)
        .unwrap();
    let hits = result.hits;
    assert_eq!(hits.len(), 2);
    assert_eq!(hits[0].passage_offset, 0);
    assert_eq!(hits[0].text, hits[1].text);
    assert_eq!(hits[1].passage_offset, first.len() as u64);
    assert!(hits[1].passage_length >= second.len());
}

#[test]
fn routes_seek_past_unselected_pages_and_authenticate_selected_frames() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("archive");
    let src = tmp.path().join("source");
    // The two topics alternate on disk. Each topic must end up on one
    // page, and page-local row numbers must never become source offsets.
    let mut text = vec![b'x'; 2048 * 384];
    for row in text.as_chunks_mut::<384>().0.iter_mut().skip(1).step_by(2) {
        row[192..201].copy_from_slice("自動車".as_bytes());
    }
    fs::write(&src, text).unwrap();
    let pin = evidence::from_hex(&Archive::build(&src, &dir).unwrap().catalog_digest()).unwrap();
    let model = model();
    let vectors = Archive::index_semantic(&dir, pin, &model).unwrap();
    let digest = evidence::from_hex(&vectors.index_blake3).unwrap();
    let open = || SemanticIndex::open(&dir, pin, digest, &model).unwrap();
    let receipt = open().index_routes().unwrap();
    let routes = evidence::from_hex(&receipt.routes_blake3).unwrap();
    let path = dir.join(format!("routes-{}.bin", receipt.routes_blake3));
    let q = "automobile";
    let selected = open().with_routes(routes).unwrap();
    let mut other = self::model();
    other.0.revision.push('2');
    assert!(
        SemanticIndex::open(&dir, pin, digest, &other)
            .unwrap()
            .with_routes(routes)
            .is_err()
    );
    assert!(
        SemanticIndex::open(&dir, pin, [0; 32], &model)
            .unwrap()
            .with_routes(routes)
            .is_err()
    );
    let full = open().search(q, 1).unwrap();
    let report = selected.search(q, 1).unwrap();
    assert_eq!(report.vector_pages, 2);
    assert_eq!(report.vector_pages_read, 1);
    assert_eq!(report.routes_open_bytes, receipt.routes_open_bytes);
    assert_eq!(report.hits[0].passage_offset, 384);
    assert!(report.hits[0].text.contains("自動車"));
    assert_eq!(report.hits[0].blake3, full.hits[0].blake3);
    let vector_file = dir.join(format!("semantic-{}.bin", vectors.index_blake3));
    fs::write(&vector_file, b"broken").unwrap();
    assert!(open().index_routes().is_err());
    assert!(open().search(q, 1).is_err());
    fs::remove_file(vector_file).unwrap();
    let mut bytes = fs::read(&path).unwrap();
    assert_eq!(bytes.len() as u64, receipt.routes_bytes);
    let footer = bytes.len() - receipt.routes_open_bytes;
    assert_eq!(&bytes[footer..footer + 8], b"MPVCL001");
    // Even rows filled the first page one row earlier.
    let first_len =
        u32::from_le_bytes(bytes[footer + 76..footer + 80].try_into().unwrap()) as usize;
    assert_eq!(report.vector_read_bytes, (footer - first_len) as u64);
    // Verify the physical permutation independently of lexical reranking.
    let page = zstd::bulk::decompress(&bytes[..first_len], 5 * 1024).unwrap();
    assert_eq!(page.len(), 5 * 1024);
    for (i, row) in page.as_chunks::<5>().0.iter().enumerate() {
        assert_eq!(
            u32::from_le_bytes(row[..4].try_into().unwrap()) as usize,
            2 * i
        );
    }
    bytes[0] ^= 1;
    fs::write(&path, &bytes).unwrap();
    let reopened = open().with_routes(routes).unwrap();
    assert_eq!(
        reopened.search(q, 1).unwrap().hits[0].blake3,
        full.hits[0].blake3
    );
    assert!(selected.search("other", 1).is_err());
    bytes[first_len] ^= 1;
    fs::write(&path, &bytes).unwrap();
    assert!(selected.search(q, 1).is_err());
    bytes[footer + 8] ^= 1;
    fs::write(&path, &bytes).unwrap();
    assert!(open().with_routes(routes).is_err());
    *bytes.last_mut().unwrap() ^= 1;
    fs::write(&path, bytes).unwrap();
    assert!(open().with_routes(routes).is_err());
}

#[test]
fn concurrent_decoders_share_overlapping_contexts() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("archive");
    let src = tmp.path().join("source");
    let mut raw = vec![b' '; 65_536 * 36];
    // One dense row in every third block, covering 36 blocks with
    // context. Adjacent hits near the start also share a neighbor.
    for block in (1usize..36).step_by(3).chain([2, 3]) {
        let start = (block * 65_536).next_multiple_of(384) + 192;
        raw[start..start + 9].copy_from_slice("自動車".as_bytes());
    }
    fs::write(&src, &raw).unwrap();
    let pin = evidence::from_hex(&Archive::build(&src, &dir).unwrap().catalog_digest()).unwrap();
    let model = model();
    let receipt = Archive::index_semantic(&dir, pin, &model).unwrap();
    let digest = evidence::from_hex(&receipt.index_blake3).unwrap();
    let index = SemanticIndex::open(&dir, pin, digest, &model).unwrap();
    let report = index.search("automobile", 20).unwrap();
    assert_eq!(report.hits.len(), 14);
    assert_eq!(report.work.decoded_bytes, raw.len() as u64);
    assert_eq!(report.work.decoded_chunks, receipt.work.decoded_chunks);
    let warm = index.search("automobile", 20).unwrap();
    assert!(warm.work.decoded_bytes < report.work.decoded_bytes);
    assert_eq!(
        serde_json::to_value(warm.hits).unwrap(),
        serde_json::to_value(report.hits).unwrap()
    );
}

#[test]
fn model_catalog_and_full_index_must_match_before_delivery() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("a");
    let src = tmp.path().join("source");
    fs::write(&src, "自動車".repeat(200)).unwrap();
    let archive = Archive::build(&src, &dir).unwrap();
    let pin = evidence::from_hex(&archive.catalog_digest()).unwrap();
    let model = model();
    let built = Archive::index_semantic(&dir, pin, &model).unwrap();
    let digest = evidence::from_hex(&built.index_blake3).unwrap();
    let path = dir.join(format!("semantic-{}.bin", built.index_blake3));
    let q = "automobile";
    assert!(SemanticIndex::open(&dir, [0; 32], digest, &model).is_err());
    let mut other = self::model();
    other.0.revision.push('2');
    assert!(
        SemanticIndex::open(&dir, pin, digest, &other)
            .unwrap()
            .search(q, 1)
            .is_err()
    );
    let index = SemanticIndex::open(&dir, pin, digest, &model).unwrap();
    let result = index.search(q, 1).unwrap();
    assert_eq!(result.hits.len(), 1);
    let mut raw = fs::read(&path).unwrap();
    // The four one-byte rows are stored verbatim. Recreate a pinned v1
    // file with the same encoder and catalog, without the length word.
    assert_eq!(&raw[..8], b"MPSEM002");
    assert_eq!(raw.len(), 76 + built.rows);
    assert_eq!(result.vector_read_bytes, raw.len() as u64);
    let mut v1 = raw.clone();
    v1[..8].copy_from_slice(b"MPSEM001");
    v1.drain(72..76);
    let old = evidence::blake3(&v1);
    fs::write(
        dir.join(format!("semantic-{}.bin", evidence::to_hex(&old))),
        &v1,
    )
    .unwrap();
    let v1_index = SemanticIndex::open(&dir, pin, old, &model).unwrap();
    let legacy = v1_index.search(q, 1).unwrap();
    let routes = v1_index.index_routes().unwrap();
    let selected = v1_index
        .with_routes(evidence::from_hex(&routes.routes_blake3).unwrap())
        .unwrap()
        .search(q, 1)
        .unwrap();
    assert_eq!(legacy.hits[0].blake3, selected.hits[0].blake3);
    assert_eq!(legacy.vector_read_bytes, v1.len() as u64);
    assert_eq!(legacy.hits[0].blake3, result.hits[0].blake3);
    for len in [0, u32::MAX] {
        let mut bad = raw.clone();
        bad[72..76].copy_from_slice(&len.to_le_bytes());
        fs::write(&path, bad).unwrap();
        assert!(index.search(q, 1).is_err());
    }
    *raw.last_mut().unwrap() ^= 1;
    fs::write(&path, &raw).unwrap();
    assert!(index.search(q, 1).is_err());
    assert!(Archive::index_semantic(&dir, pin, &model).is_err());
    assert_eq!(fs::read(&path).unwrap(), raw);
    fs::write(&path, &raw[..raw.len() - 1]).unwrap();
    assert!(index.search(q, 1).is_err());
    assert_eq!(
        Archive::open(&dir, Some(pin))
            .unwrap()
            .search_all("自動車", |_| Ok(()))
            .unwrap()
            .hits,
        200
    );
}

fn check_traces(stderr: Vec<u8>) {
    let traces = String::from_utf8(stderr).unwrap();
    assert!(!traces.contains("検索"));
    assert_eq!(traces.lines().count(), 3);
    for (i, line) in traces.lines().enumerate() {
        let trace: serde_json::Value = serde_json::from_str(line).unwrap();
        let lexical = &trace["semantic"]["lexical"];
        if i == 2 {
            assert_eq!(lexical["terms"], 0);
            assert_eq!(lexical["workers"], 0);
            assert!(lexical["lanes"].as_array().unwrap().is_empty());
            continue;
        }
        assert_eq!(trace["semantic"]["decode"]["jobs"], 1);
        assert_eq!(trace["semantic"]["decode"]["workers"], 1);
        assert!(trace["semantic"]["decode"]["join_us"].is_u64());
        let semantic = &trace["semantic"];
        let decode = &semantic["decode"]["lanes"][0];
        assert!(decode["reads"].as_u64().unwrap() > 0);
        assert!(decode["read_bytes"].as_u64().unwrap() > 0);
        assert!(decode["read_us"].as_u64().unwrap() >= decode["max_read_us"].as_u64().unwrap());
        for lane in [
            decode,
            &semantic["vector_lanes"][0],
            &semantic["lexical"]["lanes"][0],
            &semantic["embedding"],
            &semantic["rerank"],
        ] {
            assert!(lane["start_us"].is_u64());
            assert!(lane["read_us"].as_u64().unwrap() <= lane["wall_us"].as_u64().unwrap());
            for key in ["cpu_us", "read_wait_us", "other_wait_us"] {
                if cfg!(any(target_os = "linux", target_os = "macos")) {
                    assert!(lane[key].is_u64());
                } else {
                    assert!(lane[key].is_null());
                }
            }
        }
        assert!(lexical["slowest_worker_us"].is_u64());
        assert_eq!(lexical["qzi"]["reads"], 0);
        assert!(lexical["bitmap"]["io_ns"].is_u64());
        assert!(lexical["bitmap"]["verify_ns"].is_u64());
        assert!(lexical["bitmap"]["decode_ns"].is_u64());
        assert_eq!(trace["work"]["decoded_chunks"], 1);
    }
}

#[test]
fn cli_pinned_json_lines() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("data");
    let src = tmp.path().join("source");
    fs::write(&src, "検索テスト").unwrap();
    let pin = Archive::build(&src, &dir).unwrap().catalog_digest();
    let command = || {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_memory-pager"));
        cmd.arg("--store").arg(&dir).arg("archive");
        cmd
    };
    let index_command = || {
        let mut cmd = command();
        cmd.args(["index-semantic", "--embedder", HashEmbedder::NAME]);
        cmd
    };
    assert!(!index_command().output().unwrap().status.success());
    let built = index_command()
        .args(["--expected-catalog-blake3", &pin])
        .output()
        .unwrap();
    assert!(
        built.status.success(),
        "{}",
        String::from_utf8_lossy(&built.stderr)
    );
    let receipt: serde_json::Value = serde_json::from_slice(&built.stdout).unwrap();
    let index = receipt["index_blake3"].as_str().unwrap();
    let route_command = || {
        let mut cmd = command();
        cmd.args([
            "index-routes",
            "--index-blake3",
            index,
            "--embedder",
            HashEmbedder::NAME,
        ]);
        cmd
    };
    assert!(!route_command().output().unwrap().status.success());
    let result = route_command()
        .args(["--expected-catalog-blake3", &pin])
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let routes: serde_json::Value = serde_json::from_slice(&result.stdout).unwrap();
    let mut child = command()
        .env("MEMORY_PAGER_TRACE_SEARCH", "1")
        .args([
            "semantic",
            "--expected-catalog-blake3",
            &pin,
            "--index-blake3",
            index,
            "--routes-blake3",
            routes["routes_blake3"].as_str().unwrap(),
            "--embedder",
            HashEmbedder::NAME,
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all("\"検索テスト\"\n\"検索\"\n\"xy\"\n".as_bytes())
        .unwrap();
    let result = child.wait_with_output().unwrap();
    assert!(result.status.success());
    check_traces(result.stderr);
    let raw = String::from_utf8(result.stdout).unwrap();
    assert_eq!(raw.lines().count(), 3);
    for (i, line) in raw.lines().enumerate() {
        let row: serde_json::Value = serde_json::from_str(line).unwrap();
        if i < 2 {
            assert_eq!(row["hits"][0]["text"], "検索テスト");
        }
        assert_eq!(row["catalog_blake3"], pin);
        assert_eq!(row["index_blake3"], receipt["index_blake3"]);
        assert_eq!(row["routes_blake3"], routes["routes_blake3"]);
        assert_eq!(row["vector_pages_read"], 1);
    }
}

#[test]
fn empty_index_has_no_semantic_decode_work() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("source");
    fs::write(&src, "   ").unwrap();
    let dir = tmp.path().join("empty");
    let model = model();
    let archive = Archive::build(&src, &dir).unwrap();
    let pin = evidence::from_hex(&archive.catalog_digest()).unwrap();
    let built = Archive::index_semantic(&dir, pin, &model).unwrap();
    assert_eq!(built.empty_rows, 1);
    let digest = evidence::from_hex(&built.index_blake3).unwrap();
    let report = SemanticIndex::open(&dir, pin, digest, &model)
        .unwrap()
        .search("automobile", 1)
        .unwrap();
    assert_eq!(report.hits.len(), 0);
    assert_eq!(report.work.decoded_chunks, 0);
}

#[cfg(feature = "candle")]
#[test]
#[ignore = "needs potion-base-8M in MEMORY_PAGER_MODELS"]
fn static_encoder_prefers_paraphrase_and_rejects_truncation() {
    use memory_pager::embed::{cosine, load, registry};
    let dir = std::env::var_os("MEMORY_PAGER_MODELS").unwrap();
    let model = load(registry::POTION, Some(std::path::Path::new(&dir))).unwrap();
    let query = model.embed(&["automobile"], TextKind::Query).unwrap();
    let docs = model.embed(&["car", "piano"], TextKind::Document).unwrap();
    assert!(cosine(&query[0], &docs[0]) > cosine(&query[0], &docs[1]));
    assert!(
        model
            .embed(&[&"road ".repeat(513)], TextKind::Query)
            .is_err()
    );
}

#[test]
fn rechecks_publication_for_new_and_reused_indexes() {
    struct Swap(Synonyms, std::path::PathBuf, bool);
    impl Embedder for Swap {
        fn info(&self) -> &EmbedderInfo {
            self.0.info()
        }
        fn embed(&self, inputs: &[&str], kind: TextKind) -> Result<Vec<Vec<f32>>> {
            if self.2 {
                fs::write(&self.1, b"").unwrap();
            } else {
                let old = self.1.with_extension("old");
                fs::rename(&self.1, &old).unwrap();
                fs::copy(old, &self.1).unwrap();
            }
            self.0.embed(inputs, kind)
        }
    }
    for (reuse, overwrite) in [(false, false), (true, false), (false, true), (true, true)] {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("archive");
        let src = tmp.path().join("input");
        fs::write(&src, "自動車").unwrap();
        let pin =
            evidence::from_hex(&Archive::build(&src, &dir).unwrap().catalog_digest()).unwrap();
        if reuse {
            Archive::index_semantic(&dir, pin, &model()).unwrap();
        }
        let swap = Swap(model(), dir.join(memory_pager::store::QZT_FILE), overwrite);
        assert!(Archive::index_semantic(&dir, pin, &swap).is_err());
        assert_eq!(
            fs::read_dir(&dir)
                .unwrap()
                .filter(|e| e
                    .as_ref()
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .starts_with("semantic-"))
                .count(),
            usize::from(reuse)
        );
    }
}

#[test]
fn contexts_cross_left_block_boundary() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("data");
    let src = tmp.path().join("source");
    let mut raw = vec![b' '; 4 * 65536];
    let start = 3 * 65536;
    raw[start - 25..start - 21].copy_from_slice(b"TEST");
    raw[start + 200..start + 209].copy_from_slice("自動車".as_bytes());
    fs::write(&src, raw).unwrap();
    let pin = evidence::from_hex(&Archive::build(&src, &dir).unwrap().catalog_digest()).unwrap();
    let embedding = model();
    let built = Archive::index_semantic(&dir, pin, &embedding).unwrap();
    let digest = evidence::from_hex(&built.index_blake3).unwrap();
    let index = SemanticIndex::open(&dir, pin, digest, &embedding).unwrap();
    let report = index.search("automobile", 1).unwrap();
    assert!(report.hits[0].text.contains("TEST"));
}

#[test]
fn rejects_unsupported_dimensions_before_embedding() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("archive");
    let src = tmp.path().join("source");
    fs::write(&src, "short").unwrap();
    let pin = evidence::from_hex(&Archive::build(&src, &dir).unwrap().catalog_digest()).unwrap();
    let large = HashEmbedder::with_dims(usize::MAX);
    assert!(SemanticIndex::open(&dir, pin, [0; 32], &large).is_err());
}

#[cfg(feature = "candle")]
#[test]
fn oversized_config_is_refused_before_hashing() {
    let dir = tempfile::tempdir().unwrap();
    let name = memory_pager::embed::registry::POTION;
    let model = dir.path().join(name);
    fs::create_dir(&model).unwrap();
    fs::File::create(model.join("config.json"))
        .unwrap()
        .set_len(1_048_577)
        .unwrap();
    assert!(matches!(
        memory_pager::embed::load(name, Some(dir.path())),
        Err(memory_pager::Error::Invalid(_))
    ));
}

#[test]
fn rare_name_recovers_a_block_beyond_dense_ties() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("archive");
    let src = tmp.path().join("source");
    // This fixture encoder gives every passage the same vector. Dense
    // ordering alone would only consider the first 20 rows.
    let text = format!(
        "{} Project zephyrmarker closed in July.",
        "x".repeat(65536 * 12)
    );
    fs::write(&src, &text).unwrap();
    let pin = evidence::from_hex(&Archive::build(&src, &dir).unwrap().catalog_digest()).unwrap();
    let model = model();
    let receipt = Archive::index_semantic(&dir, pin, &model).unwrap();
    let digest = evidence::from_hex(&receipt.index_blake3).unwrap();
    let index = SemanticIndex::open(&dir, pin, digest, &model).unwrap();
    let report = index.search("When did zephyrmarker close?", 1).unwrap();
    assert!(report.hits[0].text.contains("zephyrmarker closed in July"));
    assert!(report.hits[0].bm25 > 0.);
}

#[test]
fn phrase_reaches_a_distant_block_and_preserves_the_paragraph_start() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("archive");
    let src = tmp.path().join("source");
    // Every block has both terms and every nonempty vector ties. Only
    // the final block has the phrase. Its subject crosses the grid cut.
    let mut raw = vec![b' '; 25 * 65536];
    for block in raw.as_chunks_mut::<65536>().0 {
        block[..16].copy_from_slice(b"amber and lagoon");
    }
    let start = 24 * 65536 + 380;
    let evidence = format!("amber lagoon opened in July. {}", "岸".repeat(111));
    raw[start - 1] = b'\n';
    raw[start..start + evidence.len()].copy_from_slice(evidence.as_bytes());
    fs::write(&src, raw).unwrap();
    let pin = evidence::from_hex(&Archive::build(&src, &dir).unwrap().catalog_digest()).unwrap();
    let model = model();
    let receipt = Archive::index_semantic(&dir, pin, &model).unwrap();
    let digest = evidence::from_hex(&receipt.index_blake3).unwrap();
    let index = SemanticIndex::open(&dir, pin, digest, &model).unwrap();
    let report = index.search("When did amber lagoon open?", 5).unwrap();
    let hit = &report.hits[0];
    assert_eq!(hit.passage_offset, start as u64);
    assert!(hit.text.contains(&evidence));
    assert!(report.work.decoded_bytes < 25 * 65536);
}

#[test]
fn rank_the_prefix_before_the_first_grid_row_of_a_selected_block() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("archive");
    let src = tmp.path().join("source");
    // Common phrase, absent in the first (dense) block. Only the
    // distant clue beyond the bitmap lookahead selects block 13.
    let mut raw = vec![b' '; 14 * 65536];
    raw[..65536].fill(b'x');
    for block in raw.as_chunks_mut::<65536>().0.iter_mut().skip(1) {
        block[..12].copy_from_slice(b"amber lagoon");
    }
    let start = 13 * 65536;
    raw[start + 5000..start + 5006].copy_from_slice(b"beacon");
    fs::write(&src, raw).unwrap();
    let pin = evidence::from_hex(&Archive::build(&src, &dir).unwrap().catalog_digest()).unwrap();
    let model = model();
    let receipt = Archive::index_semantic(&dir, pin, &model).unwrap();
    let digest = evidence::from_hex(&receipt.index_blake3).unwrap();
    let index = SemanticIndex::open(&dir, pin, digest, &model).unwrap();
    let report = index.search("amber lagoon beacon", 5).unwrap();
    assert!(
        report
            .hits
            .iter()
            .any(|hit| hit.passage_offset == start as u64)
    );
}

#[test]
fn pinned_qzi_finds_short_and_unsegmented_clues_and_rejects_damage() {
    // A disk QZI build needs 129 open files. Keep CLI and library coverage
    // together so concurrent test threads don't multiply this requirement.
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().join("store");
    let src = temp.path().join("source");
    let text = format!(
        "{}\nXYZ opened in July.\n風見鶏は屋根にある。\n",
        "x".repeat(24 * 65536)
    );
    fs::write(&src, &text).unwrap();
    let catalog = Archive::build(&src, &dir).unwrap().catalog_digest();
    let pin = evidence::from_hex(&catalog).unwrap();
    let model = model();
    let vectors = Archive::index_semantic(&dir, pin, &model).unwrap();
    let digest = evidence::from_hex(&vectors.index_blake3).unwrap();
    let open = || SemanticIndex::open(&dir, pin, digest, &model).unwrap();
    // Every document vector ties, well outside the dense shortlist.
    assert!(
        !open().search("XYZ", 1).unwrap().hits[0]
            .text
            .contains("XYZ")
    );
    let cli = || {
        let mut c = Command::new(env!("CARGO_BIN_EXE_memory-pager"));
        c.arg("--store").arg(&dir).arg("archive");
        c
    };
    assert!(!cli().arg("index-qzi").output().unwrap().status.success());
    let built = cli()
        .args(["index-qzi", "--expected-catalog-blake3", &catalog])
        .output()
        .unwrap();
    assert!(
        built.status.success(),
        "{}",
        String::from_utf8_lossy(&built.stderr)
    );
    let receipt: serde_json::Value = serde_json::from_slice(&built.stdout).unwrap();
    let root = receipt["qzi_root_blake3"].as_str().unwrap();
    assert_eq!(receipt["catalog_blake3"], catalog);
    assert_eq!(Archive::index_qzi(&dir, pin).unwrap().qzi_root_blake3, root);
    let root_bytes = evidence::from_hex(root).unwrap();
    let index = open().with_qzi(root_bytes).unwrap();
    for (query, answer) in [("XYZ", "XYZ opened"), ("風見鶏の場所", "風見鶏は屋根")] {
        let result = index.search(query, 1).unwrap();
        assert_eq!(result.qzi_root_blake3.as_deref(), Some(root));
        assert!(result.work.decoded_bytes < text.len() as u64);
        let hit = &result.hits[0];
        assert!(hit.text.contains(answer));
        assert_eq!(
            hit.text.as_bytes(),
            &text.as_bytes()[usize::try_from(hit.offset).unwrap()..][..hit.length]
        );
    }
    // The two-scalar, single-scalar and long inputs don't fit the QZI API.
    for q in ["猫", "風見", &"x".repeat(257)] {
        index.search(q, 1).unwrap();
    }
    check_cli_qzi(&dir, &catalog, root);
    let path = dir.join(format!("trigrams-{root}.qzi"));
    let wrong = dir.join(format!("trigrams-{}.qzi", "00".repeat(32)));
    fs::copy(&path, wrong).unwrap();
    assert!(open().with_qzi([0; 32]).is_err());
    // Keep the directory valid and damage all posting buckets in place.
    let mut bytes = fs::read(&path).unwrap();
    assert_eq!(&bytes[..8], b"MPQZI001");
    *bytes.last_mut().unwrap() ^= 1;
    fs::write(&path, &bytes).unwrap();
    assert!(open().with_qzi(root_bytes).is_err());
    *bytes.last_mut().unwrap() ^= 1;
    let end = bytes.len() - 655_456 - 16_384 * 36;
    for byte in &mut bytes[8..end] {
        *byte ^= 1;
    }
    fs::write(&path, &bytes).unwrap();
    assert!(index.search("XYZ", 5).is_err());
    assert!(
        open()
            .with_qzi(root_bytes)
            .unwrap()
            .search("風見鶏の場所", 1)
            .is_err()
    );
    assert!(Archive::index_qzi(&dir, pin).is_err());
    assert_eq!(fs::read(&path).unwrap(), bytes);
    assert_eq!(
        Archive::open(&dir, Some(pin)).unwrap().catalog_digest(),
        catalog
    );
}

fn check_cli_qzi(dir: &std::path::Path, catalog: &str, root: &str) {
    let pin = evidence::from_hex(catalog).unwrap();
    let vectors = Archive::index_semantic(dir, pin, &HashEmbedder::new()).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_memory-pager"))
        .arg("--store")
        .arg(dir)
        .args([
            "archive",
            "semantic",
            "--expected-catalog-blake3",
            catalog,
            "--index-blake3",
            &vectors.index_blake3,
            "--embedder",
            HashEmbedder::NAME,
            "--qzi-root-blake3",
            root,
            "XYZ",
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let result: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result["qzi_root_blake3"], root);
}
