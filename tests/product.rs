//! Public product flows with synthetic local stores. No model download.
use memory_pager::{
    ContextOptions, EvidenceStore, HashEmbedder, Ranker, Selection, Status, Store, Utf8Bytes,
    assemble_selected,
    evidence::{blake3, from_hex},
    store::{INDEX_FILE, QZT_FILE},
};
use std::{
    fs,
    io::Write,
    path::Path,
    process::{Command, Stdio},
};
use tempfile::tempdir;

fn selected(
    store: &Store,
    query: &str,
    budget_tokens: usize,
    selection: Selection,
) -> memory_pager::Assembly {
    assemble_selected(
        store,
        query,
        Ranker::Lexical,
        ContextOptions {
            budget_tokens,
            max_candidates: 64,
        },
        &Utf8Bytes,
        selection,
    )
    .unwrap()
}

#[test]
fn japanese_and_numeric_fragments_have_verified_support() {
    let root = tempdir().unwrap();
    let input = root.path().join("data");
    fs::write(
        &input,
        "ディスク容量不足を検知しました。\n\nxVERIFY-20260829-0003y\n\n60829 ... 0003\n",
    )
    .unwrap();
    let store = Store::ingest(&input, &root.path().join("store"), None).unwrap();
    for q in [
        "ディスクの空きがない",
        "容量不足",
        "60829-0003",
        "VERIFY-20260829-0003",
    ] {
        let result = selected(&store, q, 600, Selection::Focused);
        assert_eq!(result.status, Status::Evidence, "{q}");
        assert_eq!(result.context.snippets().len(), 1);
        let s = &result.context.snippets()[0];
        assert_eq!(s.text().as_bytes(), store.verify(s.evidence()).unwrap());
        if q.contains('-') {
            assert!(s.text().contains(q));
        }
    }
    assert_eq!(
        selected(
            &store,
            "契約更新の違約金はいくらですか",
            600,
            Selection::Focused
        )
        .status,
        Status::Unknown
    );
    assert_eq!(
        selected(&store, "容量不足", 1, Selection::Focused).status,
        Status::InsufficientBudget
    );
    assert!(store.search("", 2, Ranker::Lexical).is_err());
    assert!(store.search("text", 0, Ranker::Lexical).is_err());
    assert!(matches!(
        store.search("missing-12", 1, Ranker::Hybrid(&HashEmbedder::new())),
        Err(memory_pager::Error::NoEmbeddings)
    ));
}

#[test]
fn identifier_fragments_keep_punctuation_inside_the_candidate_window() {
    let root = tempdir().unwrap();
    let input = root.path().join("data");
    let mut body = "run-12 xAA.123_456y\n\nAA-1111\n\n".repeat(80);
    body.push_str("xAA-123_456y\n\nembeddedAB-12tail\n\nnode:3/v2.7\n\nAA-1111111\n\nxID789y");
    fs::write(&input, body).unwrap();
    let embedder = HashEmbedder::new();
    let store = Store::ingest(&input, &root.path().join("store"), Some(&embedder)).unwrap();
    for ranker in [Ranker::Lexical, Ranker::Hybrid(&embedder)] {
        for q in [
            "AA-123_456",
            "AB-12",
            ":3/v2.",
            "AA-1111111",
            "B-1",
            "ID789",
        ] {
            let result = store.query(q, 1, ranker, false).unwrap();
            assert_eq!(result.status, Status::Evidence, "{q}");
            assert_eq!(result.verifications, 1, "{q}");
            assert!(!result.candidates_capped);
            let hit = &result.hits[0];
            assert!(hit.literal);
            assert!(
                String::from_utf8(store.verify(&hit.evidence).unwrap())
                    .unwrap()
                    .contains(q)
            );
        }
        for q in ["AA:123_456", "aa-123_456", "AB-13"] {
            let result = store.query(q, 1, ranker, false).unwrap();
            assert_eq!(result.status, Status::Unknown, "{q}");
            assert_eq!(result.verifications, 0);
        }
    }
    let common = store.query("AA.123_456", 1, Ranker::Lexical, true).unwrap();
    assert!(common.candidates_capped);
    assert_eq!(common.verifications, 64);
    assert!(common.hits[0].literal);
}

#[test]
fn previous_tokenizer_requires_reindex_and_preserves_evidence() {
    let root = tempdir().unwrap();
    let input = root.path().join("data");
    let dir = root.path().join("store");
    fs::write(&input, "embeddedAB-12tail").unwrap();
    let store = Store::ingest(&input, &dir, None).unwrap();
    let original = fs::read(dir.join(QZT_FILE)).unwrap();
    let path = dir.join(INDEX_FILE);
    let mut catalog: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    catalog["indexer"]["tokenizer"] = "unicode-cjk-pairs-id-v2".into();
    fs::write(&path, serde_json::to_vec(&catalog).unwrap()).unwrap();
    assert!(matches!(
        Store::open(&dir),
        Err(memory_pager::Error::IndexerMismatch { .. })
    ));
    let rebuilt = Store::reindex(&dir, None).unwrap();
    let hit = rebuilt
        .search("AB-12", 1, Ranker::Lexical)
        .unwrap()
        .remove(0);
    assert_eq!(store.verify(&hit.evidence).unwrap(), b"embeddedAB-12tail");
    assert_eq!(fs::read(dir.join(QZT_FILE)).unwrap(), original);
}

#[test]
fn trigram_collisions_are_not_evidence_even_when_capped() {
    let root = tempdir().unwrap();
    let input = root.path().join("data");
    fs::write(&input, "xAB-1 xB-12\n\n".repeat(65)).unwrap();
    let store = Store::ingest(&input, &root.path().join("store"), None).unwrap();
    for mode in [Selection::All, Selection::Verbatim] {
        let result = selected(&store, "AB-12", 600, mode);
        assert_eq!(result.status, Status::CandidateLimit);
        assert!(result.candidates_capped);
        assert_eq!(result.verifications, 64);
        assert_eq!(result.context.snippets().len(), 0);
    }
}

#[test]
fn prefix_is_monotone_and_deduplication_keeps_citations_across_layers() {
    let root = tempdir().unwrap();
    let dir = root.path().join("store");
    for (i, text) in ["alpha first", "alpha first", "alpha second"]
        .iter()
        .enumerate()
    {
        let input = root.path().join(i.to_string());
        fs::write(&input, text).unwrap();
        if i == 0 {
            Store::ingest(&input, &dir, None).unwrap();
        } else {
            Store::add(&dir, &input, None, false, None, None, &[]).unwrap();
        }
    }
    let store = Store::open(&dir).unwrap();
    let mut previous = String::new();
    for n in 0..160 {
        let result = selected(&store, "alpha", n, Selection::Prefix);
        let current = result.context.render();
        assert!(current.starts_with(&previous) && current.len() <= n);
        previous = current;
    }
    let result = selected(&store, "alpha", 600, Selection::Focused);
    assert_eq!(result.context.snippets().len(), 2);
    let s = &result.context.snippets()[0];
    let other = &s.other_sources()[0];
    assert_ne!(other.container_id, s.evidence().container_id);
    assert_eq!(store.verify(other).unwrap(), s.text().as_bytes());
}

#[test]
fn stale_writes_fail_and_readding_keeps_withdrawal_history() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path().join("store");
    let file = tmp.path().join("note");
    fs::write(&file, "first").unwrap();
    let first = Store::ingest(&file, &dir, None).unwrap();
    let pin = from_hex(&first.catalog_digest()).unwrap();
    let removed = Store::delete_pinned(&dir, "note", Some(pin)).unwrap();
    let removed_at =
        removed.resolve(&["note".into()]).unwrap()["sources"][0]["withdrawn_at"].clone();
    assert!(removed_at.is_number());
    fs::write(&file, "second").unwrap();
    let added = Store::add(&dir, &file, None, false, None, None, &[]).unwrap();
    for args in [
        vec!["delete", "note"],
        vec!["update", file.to_str().unwrap(), "--doc-id", "note"],
        vec!["add", file.to_str().unwrap()],
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_memory-pager"))
            .arg("--store")
            .arg(&dir)
            .args(["--expected-catalog-blake3", &first.catalog_digest()])
            .args(args)
            .output()
            .unwrap();
        assert!(!output.status.success());
        assert!(String::from_utf8_lossy(&output.stderr).contains("catalog"));
    }
    assert!(Store::delete_pinned(&dir, "note", Some(pin)).is_err());
    assert_eq!(
        Store::open(&dir).unwrap().catalog_digest(),
        added.catalog_digest()
    );
    let rebuilt = Store::reindex(&dir, None).unwrap();
    let result = rebuilt.resolve(&["note".into()]).unwrap();
    let versions = &result["sources"][0]["revisions"];
    assert_eq!(versions[0]["state"], "current");
    assert_eq!(versions[1]["state"], "withdrawn");
    assert_eq!(versions[1]["withdrawn_at"], removed_at);
    assert_eq!(
        rebuilt
            .verify(&first.document_ref("note").unwrap())
            .unwrap(),
        b"first"
    );
}

#[test]
fn revisions_tombstones_and_restore_keep_exact_originals() {
    let temp = tempdir().unwrap();
    let root = temp.path();
    let input = root.join("docs");
    let dir = root.join("store");
    fs::create_dir_all(input.join("sub")).unwrap();
    let file = input.join("sub/a");
    fs::write(&file, "original").unwrap();
    fs::write(input.join("a"), "unrelated").unwrap();
    let store = Store::ingest(&input, &dir, None).unwrap();
    let pin = from_hex(&store.catalog_digest()).unwrap();
    Store::open_pinned(&dir, Some(pin)).unwrap();
    let old = store.document_ref("sub/a").unwrap();
    let original = fs::read(dir.join(QZT_FILE)).unwrap();
    fs::write(&file, "updated").unwrap();
    let revise = |id| Store::add(&dir, &file, None, true, id, None, &[]);
    assert!(revise(None).is_err());
    assert!(revise(Some("missing")).is_err());
    assert!(Store::add(&dir, &file, None, false, None, None, &[]).is_err());
    let changed = revise(Some("sub/a")).unwrap();
    assert!(matches!(
        Store::open_pinned(&dir, Some(pin)),
        Err(memory_pager::Error::CatalogMismatch { .. })
    ));
    assert_eq!(
        changed.verify(&changed.document_ref("a").unwrap()).unwrap(),
        b"unrelated"
    );
    assert_eq!(changed.search("original", 1, Ranker::Lexical).unwrap(), []);
    let new = changed.document_ref("sub/a").unwrap();
    assert_ne!(new.container_id, old.container_id);
    assert_eq!(changed.verify(&new).unwrap(), b"updated");
    assert_eq!(changed.verify(&old).unwrap(), b"original");
    assert_eq!(fs::read(dir.join(QZT_FILE)).unwrap(), original);
    Store::delete(&dir, "sub/a").unwrap();
    assert!(revise(Some("sub/a")).is_err());
    let catalog = dir.join(INDEX_FILE);
    fs::OpenOptions::new()
        .append(true)
        .open(&catalog)
        .unwrap()
        .write_all(b"\n")
        .unwrap();
    let backup = root.join("backup");
    Store::open(&dir).unwrap().backup(&backup).unwrap();
    assert_eq!(
        fs::read(&catalog).unwrap(),
        fs::read(backup.join(INDEX_FILE)).unwrap()
    );
    assert!(Store::open(&backup).is_err());
    let restored = Store::reindex(&backup, Some(&HashEmbedder::new())).unwrap();
    assert!(restored.document_ref("sub/a").is_err());
    assert_eq!(restored.search("updated", 1, Ranker::Lexical).unwrap(), []);
    assert_eq!(restored.verify(&old).unwrap(), b"original");
    assert_eq!(restored.verify(&new).unwrap(), b"updated");
    restored.verify_all().unwrap();
}

#[test]
fn exclusions_import_and_expiration_are_fail_closed() {
    let temp = tempdir().unwrap();
    let input = temp.path().join("docs");
    let store = temp.path().join("store");
    fs::create_dir_all(&input).unwrap();
    for name in ["keep", "private", ".env", "a.key", "id_rsa"] {
        fs::write(input.join(name), "text").unwrap();
    }
    let first = Store::ingest_excluding(&input, &store, None, &["private".into()]).unwrap();
    assert_eq!(first.index().documents.len(), 1);
    let container = store.join(QZT_FILE);
    let imported = temp.path().join("imported");
    assert!(Store::import(&container, &imported, [0; 32], None).is_err());
    let bytes = fs::read(&container).unwrap();
    let second = Store::import(&container, &imported, blake3(&bytes), None).unwrap();
    assert_eq!(first.index().evidence, second.index().evidence);
    let file = input.join("keep");
    fs::write(&file, "new revision").unwrap();
    assert!(Store::add(&store, &file, None, true, Some("keep"), Some(0), &[]).is_err());
    Store::add(&store, &file, None, true, Some("keep"), Some(u64::MAX), &[]).unwrap();
    let path = store.join(INDEX_FILE);
    let mut state: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    state["layers"][1]["recorded_at"] = 0.into();
    state["layers"][1]["expires_at"] = 1.into();
    fs::write(&path, serde_json::to_vec(&state).unwrap()).unwrap();
    let after = Store::open(&store).unwrap();
    assert_eq!(after.index().documents, []);
    assert!(after.document_ref("keep").is_err());

    for field in ["expires_at", "embedder"] {
        let mut broken = state.clone();
        let object = if field == "expires_at" {
            &mut broken["layers"][1]
        } else {
            &mut broken
        };
        object.as_object_mut().unwrap().remove(field).unwrap();
        let bytes = serde_json::to_vec(&broken).unwrap();
        fs::write(&path, &bytes).unwrap();
        assert!(EvidenceStore::open_pinned(&store, Some(blake3(&bytes))).is_err());
        assert!(Store::open(&store).is_err());
        assert!(Store::reindex(&store, None).is_err());
        assert_eq!(fs::read(&path).unwrap(), bytes);
    }
    state["format_version"] = 99.into();
    fs::write(&path, serde_json::to_vec(&state).unwrap()).unwrap();
    let err = EvidenceStore::open_pinned(&store, None).err().unwrap();
    assert!(err.to_string().contains("v3 catalog"));
    assert!(!err.to_string().contains("re-index required"));
}

#[test]
fn failed_backup_does_not_leave_uncommitted_evidence() {
    let temp = tempdir().unwrap();
    let out = temp.path().join("out");
    let dir = temp.path().join("store");
    let input = temp.path().join("a");
    fs::write(&input, "alpha").unwrap();
    Store::ingest(&input, &dir, None).unwrap();
    let second = temp.path().join("b");
    fs::write(&second, "beta").unwrap();
    let store = Store::add(&dir, &second, None, false, None, None, &[]).unwrap();
    let info = store.describe().unwrap();
    let path = dir.join(
        info["catalog"]["layers"][1]["evidence"]["file"]
            .as_str()
            .unwrap(),
    );
    let bytes = fs::read(&path).unwrap();
    fs::write(&path, "corrupt").unwrap();
    let pin = from_hex(&store.catalog_digest()).unwrap();
    assert!(matches!(
        EvidenceStore::open_pinned(&dir, Some(pin)),
        Err(memory_pager::Error::StoreIdentityMismatch { .. })
    ));
    assert!(store.backup(&out).is_err());
    assert!(!out.join(QZT_FILE).exists());
    assert!(!out.join(INDEX_FILE).exists());
    fs::write(&path, bytes).unwrap();
    store.backup(&out).unwrap();
}

fn cli(store: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_memory-pager"));
    cmd.env_remove("MEMORY_PAGER_EMBEDDER")
        .arg("--store")
        .arg(store);
    cmd
}

#[test]
fn pinned_recovery_and_historical_refs_do_not_need_search_indexes() {
    let root = tempdir().unwrap();
    let dir = root.path().join("store");
    let backup = root.path().join("backup");
    let input = root.path().join("note");
    fs::write(&input, "first version").unwrap();
    let store = Store::ingest(&input, &dir, None).unwrap();
    let reference = store.document_ref("note").unwrap();
    let path = root.path().join("ref.json");
    fs::write(&path, serde_json::to_vec(&reference).unwrap()).unwrap();
    let stale = store.catalog_digest();
    fs::write(&input, "revised").unwrap();
    Store::add(&dir, &input, None, true, Some("note"), None, &[]).unwrap();
    let store = Store::delete(&dir, "note").unwrap();
    let pin = store.catalog_digest();
    let catalog = fs::read(dir.join(INDEX_FILE)).unwrap();
    let info = store.describe().unwrap();
    let index = info["catalog"]["layers"][0]["payload"].as_str().unwrap();
    fs::write(dir.join(format!("index-{index}.bin")), b"truncated").unwrap();

    let pinned = |dir: &Path, digest: &str| {
        let mut cmd = cli(dir);
        cmd.args(["--expected-catalog-blake3", digest]);
        cmd
    };
    for args in [&["verify"][..], &["query", "first"]] {
        let out = pinned(&dir, &pin).args(args).output().unwrap();
        assert!(!out.status.success(), "{out:?}");
        assert!(String::from_utf8_lossy(&out.stderr).contains("index"));
    }
    let copy = |digest| {
        pinned(&dir, digest)
            .arg("backup")
            .arg(&backup)
            .output()
            .unwrap()
    };
    assert!(!copy(&stale).status.success());
    assert!(!backup.exists());
    let out = copy(&pin);
    assert!(out.status.success(), "{out:?}");
    assert_eq!(fs::read(backup.join(INDEX_FILE)).unwrap(), catalog);
    assert!(Store::open(&backup).is_err());
    for source in [&dir, &backup] {
        let check = |digest| {
            pinned(source, digest)
                .arg("verify")
                .arg(&path)
                .output()
                .unwrap()
        };
        let out = check(&pin);
        assert!(out.status.success(), "{out:?}");
        let result: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(result["catalog_blake3"], pin);
        assert_eq!(result["length"], reference.length);
        assert!(!check(&stale).status.success());
    }
    let mut forged = reference.clone();
    forged.blake3[0] ^= 1;
    let evidence = EvidenceStore::open_pinned(&backup, Some(blake3(&catalog))).unwrap();
    assert!(evidence.verify(&forged).is_err());
    let rebuild = |digest| {
        pinned(&backup, digest)
            .args(["reindex", "--embedder", "none"])
            .output()
            .unwrap()
    };
    let rejected = rebuild(&stale);
    assert!(!rejected.status.success());
    assert!(String::from_utf8_lossy(&rejected.stderr).contains("catalog"));
    assert_eq!(fs::read(backup.join(INDEX_FILE)).unwrap(), catalog);
    assert!(fs::read_dir(&backup).unwrap().all(|e| {
        !e.unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with("index-")
    }));
    let out = rebuild(&pin);
    assert!(out.status.success(), "{out:?}");
    let restored = Store::open(&backup).unwrap();
    restored.verify_all().unwrap();
    assert!(restored.document_ref("note").is_err());
    assert_eq!(restored.verify(&reference).unwrap(), b"first version");
    assert_eq!(fs::read(dir.join(INDEX_FILE)).unwrap(), catalog);
}

#[test]
fn cli_reuses_store_and_verifies_exported_json() {
    let root = tempdir().unwrap();
    let dir = root.path().join("store");
    let input = root.path().join("source");
    fs::write(&input, "disk full").unwrap();
    let store = Store::ingest(&input, &dir, None).unwrap();
    let mut batch = cli(&dir)
        .arg("batch")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    batch
        .stdin
        .take()
        .unwrap()
        .write_all(b"\"disk full\"\n\"absent\"\n")
        .unwrap();
    let out = batch.wait_with_output().unwrap();
    assert!(out.status.success());
    let rows: Vec<serde_json::Value> = String::from_utf8(out.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(rows[0]["status"], "evidence");
    assert_eq!(
        rows[0]["used_tokens"],
        rows[0]["rendered"].as_str().unwrap().len()
    );
    assert_eq!(rows[1]["status"], "unknown");
    let response = cli(&dir)
        .args([
            "--expected-catalog-blake3",
            &store.catalog_digest(),
            "query",
            "disk",
            "--json",
        ])
        .output()
        .unwrap();
    let json: serde_json::Value = serde_json::from_slice(&response.stdout).unwrap();
    let mut reference = json["hits"][0]["evidence"].clone();
    let path = root.path().join("ref");
    for expected in [true, false] {
        fs::write(&path, serde_json::to_vec(&reference).unwrap()).unwrap();
        assert_eq!(
            cli(&dir)
                .arg("verify")
                .arg(&path)
                .output()
                .unwrap()
                .status
                .success(),
            expected
        );
        reference["offset"] = 1.into();
    }
}

#[test]
fn partial_log_lines_survive_a_window_full_of_scattered_words() {
    let root = tempdir().unwrap();
    let input = root.path().join("events");
    let decoy = "paused worker INFO\nINFO worker\npaused\n\n";
    let event = "INFO host-42 worker 123 paused";
    fs::write(&input, format!("{}{event}", decoy.repeat(80))).unwrap();
    let model = HashEmbedder::new();
    let store = Store::ingest(&input, &root.path().join("store"), Some(&model)).unwrap();
    let query = "info   worker paused";
    for ranker in [Ranker::Lexical, Ranker::Hybrid(&model)] {
        let result = store.query(query, 1, ranker, true).unwrap();
        assert!(result.candidates_capped);
        assert_eq!(result.verifications, 64);
        let hit = &result.hits[0];
        assert_eq!(store.verify(&hit.evidence).unwrap(), event.as_bytes());
        assert!(!hit.literal);
        assert_eq!(result.status, Status::Evidence);
    }
    let result = selected(&store, query, 600, Selection::Focused);
    assert_eq!(result.context.snippets()[0].text(), event);
}

#[test]
fn a_partial_window_cannot_evict_the_only_plain_literal() {
    let root = tempdir().unwrap();
    let input = root.path().join("events");
    let query = "INFO worker paused";
    let before = "paused worker INFO\n\n".repeat(32);
    let after = "INFO worker 1 paused\n\n".repeat(32);
    fs::write(&input, format!("{before}{query}\n\n{after}")).unwrap();
    let store = Store::ingest(&input, &root.path().join("store"), None).unwrap();
    let result = store.query(query, 1, Ranker::Lexical, true).unwrap();
    assert!(result.hits[0].literal);
    assert_eq!(result.verifications, 64);
}

#[test]
fn a_split_or_carriage_return_cannot_hide_the_rest_of_a_message() {
    let root = tempdir().unwrap();
    let input = root.path().join("events");
    let long = format!("INFO 1 worker {}denied", "1 ".repeat(233));
    fs::write(&input, format!("worker INFO\n\n{long}\n\nINFO 1\rworker\n")).unwrap();
    let store = Store::ingest(&input, &root.path().join("store"), None).unwrap();
    let hits = store.search("info worker", 3, Ranker::Lexical).unwrap();
    assert_eq!(store.verify(&hits[0].evidence).unwrap(), b"worker INFO\n");
}

#[test]
fn repeated_partial_events_keep_ranked_and_late_occurrences() {
    let root = tempdir().unwrap();
    let input = root.path().join("events");
    let mut log = fs::File::create(&input).unwrap();
    for i in 100..200 {
        writeln!(log, "INFO worker {i} paused\n").unwrap();
    }
    let store = Store::ingest(&input, &root.path().join("store"), None).unwrap();
    let result = selected(&store, "INFO worker paused", 24000, Selection::All);
    assert_eq!(result.status, Status::Ambiguous);
    assert!(result.candidates_capped);
    assert_eq!(result.verifications, 64);
    let snippets = result.context.snippets();
    assert_eq!(snippets.len(), 64);
    assert_eq!(snippets[0].text(), "INFO worker 100 paused\n");
    assert_eq!(snippets[1].text(), "INFO worker 199 paused\n");
}

#[test]
fn partial_logs_signal_ambiguity_before_budgeting() {
    let root = tempdir().unwrap();
    let input = root.path().join("events");
    fs::write(&input, "INFO worker 123 paused\n\nINFO worker 456 paused").unwrap();
    let store = Store::ingest(&input, &root.path().join("store"), None).unwrap();
    let q = "INFO worker paused";
    assert_eq!(
        store.query(q, 1, Ranker::Lexical, true).unwrap().status,
        Status::Ambiguous
    );
    assert_eq!(
        selected(&store, q, 70, Selection::Focused).status,
        Status::Ambiguous
    );
    assert_eq!(
        selected(&store, "INFO worker 123 paused", 70, Selection::Focused).status,
        Status::Evidence
    );
}

#[test]
fn tight_budget_reverifies_a_sentence_from_a_second_source() {
    let root = tempdir().unwrap();
    let input = root.path().join("docs");
    fs::create_dir(&input).unwrap();
    fs::write(input.join("one"), "前提変更の理由。").unwrap();
    fs::write(
        input.join("two"),
        format!("{}。前提変更は延期。", "あ".repeat(80)),
    )
    .unwrap();
    let store = Store::ingest(&input, &root.path().join("store"), None).unwrap();
    let result = selected(&store, "前提変更の記録", 150, Selection::Focused);
    let s = &result.context.snippets()[1];
    assert_eq!(s.text(), "前提変更は延期。");
    assert!(result.possible_record_gap && s.possible_record_gap());
    assert!(
        result
            .context
            .render()
            .contains("[excerpt, check full source]")
    );
    assert_eq!(store.verify(s.evidence()).unwrap(), s.text().as_bytes());
    assert_eq!(result.verifications, 3);
    assert!(result.context.render().len() <= 150);
}

#[test]
fn focused_budget_never_detaches_a_qualification_from_its_claim() {
    let root = tempdir().unwrap();
    let docs = root.path().join("docs");
    fs::create_dir(&docs).unwrap();
    fs::write(docs.join("one"), "前提変更の理由。").unwrap();
    for (i, warning) in [
        "記録がない。",
        "承認は撤回。",
        "合意の有無は不明。",
        "後日、決定を取り下げた。",
        "同意は得られず。",
        "NOT approved.",
        "Approval revoked.",
        "Approval was rescinded.",
        "They didn’t agree.",
    ]
    .iter()
    .enumerate()
    {
        fs::write(
            docs.join("two"),
            format!("前提変更は延期。{}。{warning}", "あ".repeat(80)),
        )
        .unwrap();
        let store = Store::ingest(&docs, &root.path().join(i.to_string()), None).unwrap();
        let tight = selected(&store, "前提変更の記録", 150, Selection::Focused);
        assert!(tight.possible_record_gap);
        assert!(!tight.context.render().contains("延期"));
        assert_eq!(tight.context.skipped_over_budget(), 1);
        let full = selected(&store, "前提変更の記録", 600, Selection::Focused);
        assert!(full.context.render().contains(warning));
        assert!(full.possible_record_gap);
    }
}

#[test]
fn explicit_migration_requires_a_matching_v2_anchor() {
    let temp = tempdir().unwrap();
    let input = temp.path().join("note");
    fs::write(&input, "alpha").unwrap();
    let base = Store::ingest(&input, &temp.path().join("source"), None).unwrap();
    let old = temp.path().join("old");
    let new = temp.path().join("new");
    fs::create_dir(&old).unwrap();
    fs::copy(base.dir().join(QZT_FILE), old.join(QZT_FILE)).unwrap();
    let mut index = serde_json::to_value(base.index()).unwrap();
    let path = old.join("index.json");
    fs::write(&path, serde_json::to_vec(&index).unwrap()).unwrap();
    assert!(Store::migrate(&old, &new, None).is_err());
    index["format_version"] = 2.into();
    let bytes = serde_json::to_vec(&index).unwrap();
    fs::write(&path, &bytes).unwrap();
    assert!(Store::reindex(&old, None).is_err());
    let migrated = Store::migrate(&old, &new, None).unwrap();
    assert_eq!(
        migrated.document_ref("note").unwrap(),
        base.document_ref("note").unwrap()
    );
    assert_eq!(fs::read(path).unwrap(), bytes);
    assert!(!old.join(INDEX_FILE).exists());
}

#[test]
fn locked_or_invalid_writes_leave_the_catalog_unchanged() {
    let temp = tempdir().unwrap();
    let input = temp.path().join("note");
    fs::write(&input, "alpha").unwrap();
    let dir = temp.path().join("store");
    let store = Store::ingest(&input, &dir, None).unwrap();
    let lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(dir.join(".write.lock"))
        .unwrap();
    lock.try_lock().unwrap();
    assert!(Store::delete(&dir, "note").is_err());
    let opened = Store::open(&dir).unwrap();
    assert_eq!(opened.catalog_digest(), store.catalog_digest());
    assert_eq!(
        opened
            .verify(&opened.document_ref("note").unwrap())
            .unwrap(),
        b"alpha"
    );
    drop(lock);
}
