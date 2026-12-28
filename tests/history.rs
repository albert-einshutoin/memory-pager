//! Local archive, dispatch boundary and CLI round trips.
use memory_pager::{
    Call, Error, HashEmbedder, History, Message, Store, evidence::from_hex, store::QZT_FILE,
};
use serde_json::{Value, json};
use std::{
    fs,
    io::Write,
    path::Path,
    process::{Command, Output, Stdio},
};

fn call(key: &str) -> Call {
    Call {
        key: key.into(),
        command: "cargo test".into(),
        exit: 1,
        tags: vec!["CI".into()],
    }
}

fn tool(key: &str, body: &str) -> Message {
    Message::Tool {
        key: key.into(),
        content: body.into(),
    }
}

#[test]
fn occurrences_survive_retry_reopen_and_backup() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let body = format!("{}𠮷\nか\u{3099}", "値".repeat(1023));
    let mut log = History::create(dir, call("a"), &body).unwrap();
    let first = log.records()[0].evidence.clone();
    let pin = from_hex(&log.store().catalog_digest()).unwrap();
    let mut stale = History::open(dir, Some(pin)).unwrap();
    assert_eq!(log.record(call("a"), &body).unwrap().evidence, first);
    assert!(log.record(call("a"), "different").is_err());
    assert!(
        log.record(
            Call {
                exit: 0,
                ..call("a")
            },
            &body
        )
        .is_err()
    );
    assert!(log.record(call("-option"), "").is_err());
    assert_eq!(from_hex::<32>(&log.store().catalog_digest()).unwrap(), pin);
    let next = log.record(call("b"), &body).unwrap();
    assert_ne!(next.evidence.container_id, first.container_id);
    assert!(matches!(
        stale.record(call("c"), ""),
        Err(Error::CatalogMismatch { .. })
    ));
    assert!(History::open(dir, Some(pin)).is_err());
    log.record(call("empty"), "").unwrap();
    assert!(Store::delete(dir, &first.doc_id).is_err());
    assert!(Store::add(dir, &dir.join("catalog.json"), None, false, None, None, &[]).is_err());
    assert!(Store::reindex(dir, Some(&HashEmbedder::new())).is_err());
    let backup = tempfile::tempdir().unwrap();
    log.store().backup(backup.path()).unwrap();
    Store::reindex(backup.path(), None).unwrap();
    let restored = History::open(backup.path(), None).unwrap();
    assert_eq!(restored.records().len(), 3);
    assert_eq!(restored.store().verify(&first).unwrap(), body.as_bytes());
    let replay = restored.replay("a").unwrap();
    assert_eq!(replay.chunks(), 2);
    assert_eq!(replay.chunk(0).unwrap().chars().count(), 1024);
    assert_eq!(replay.chunk(1).unwrap(), "\nか\u{3099}");
    assert!(replay.chunk(2).is_err());
    assert_eq!(restored.replay("empty").unwrap().chunk(0).unwrap(), "");
    fs::write(dir.join(QZT_FILE), b"broken").unwrap();
    assert!(
        log.dispatch::<()>(
            vec![tool("a", &body)],
            100,
            |_| Ok(1),
            |_| panic!("sent without original")
        )
        .is_err()
    );
    assert!(log.record(call("a"), &body).is_err());
    assert!(History::open(dir, None).is_err());
}

#[test]
fn dispatch_fails_closed_and_preserves_non_tool_content() {
    let tmp = tempfile::tempdir().unwrap();
    let log = History::create(tmp.path(), call("a"), "raw").unwrap();
    for input in [
        vec![],
        vec![tool("a", "RAW")],
        vec![tool("b", "raw")],
        vec![tool("a", "raw"), tool("a", "raw")],
    ] {
        assert!(
            log.dispatch::<()>(
                input,
                20,
                |_| panic!("invalid request counted"),
                |_| panic!("sent")
            )
            .is_err()
        );
    }
    for cost in [Ok(21), Err(Error::Invalid("tokenizer".into()))] {
        assert!(
            log.dispatch::<()>(vec![tool("a", "raw")], 20, |_| cost, |_| panic!("sent"))
                .is_err()
        );
    }
    let mut checked = vec![];
    let sent = log
        .dispatch(
            vec![
                Message::User {
                    content: "raw".into(),
                },
                tool("a", "raw"),
            ],
            20,
            |m| {
                checked = serde_json::to_vec(m)?;
                Ok(20)
            },
            |m| Ok(serde_json::to_vec(m)?),
        )
        .unwrap();
    assert_eq!(sent, checked);
    assert_eq!(
        serde_json::from_slice::<Value>(&sent).unwrap(),
        json!([
            {"role":"user","content":"raw"},{"role":"tool","key":"a","content":"[exit=1 recall a]"}
        ])
    );
}

fn cli(dir: &Path, args: &[&str], input: &Value) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_memory-pager"))
        .arg("--store")
        .arg(dir)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(input.to_string().as_bytes())
        .unwrap();
    child.wait_with_output().unwrap()
}

fn success(out: &Output) -> Value {
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).unwrap()
}

#[test]
fn cli_counts_final_json_and_requires_the_pinned_generation() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let record = json!({"call":call("case.1"),"output":"秘密"});
    let receipt = success(&cli(dir, &["record"], &record));
    let pin = receipt["catalog_blake3"].as_str().unwrap();
    let catalog = success(&cli(dir, &["history"], &Value::Null));
    assert_eq!(catalog["records"][0]["call"], record["call"]);
    let request = json!([{"role":"user","content":"a\n日"},tool("case.1","秘密")]);
    let out = cli(dir, &["compact", "--budget-chars", "500"], &request);
    assert_eq!(success(&out)["messages"][0], request[0]);
    let encoded = String::from_utf8(out.stdout).unwrap();
    assert!(!encoded.contains("秘密"));
    let cost = encoded.chars().count();
    let exact = cli(
        dir,
        &["compact", "--budget-chars", &cost.to_string()],
        &request,
    );
    assert_eq!(exact.stdout, encoded.as_bytes());
    let over = cli(
        dir,
        &["compact", "--budget-chars", &(cost - 1).to_string()],
        &request,
    );
    assert!(!over.status.success() && over.stdout.is_empty());
    let replay = success(&cli(
        dir,
        &["recall", "case.1", "--expected-catalog-blake3", pin],
        &Value::Null,
    ));
    assert_eq!(replay["text"], "秘密");
    let append = ["record", "--expected-catalog-blake3", pin];
    success(&cli(
        dir,
        &append,
        &json!({"call":call("second"),"output":"ok"}),
    ));
    assert!(!cli(dir, &append, &record).status.success());
}

#[test]
fn literal_lookup_crosses_boundaries_but_never_accepts_trigrams_alone() {
    let tmp = tempfile::tempdir().unwrap();
    let text = format!("{}日本語 abcdef", "0".repeat(65_535));
    let mut log = History::create(tmp.path(), call("a"), &text).unwrap();
    let matched = "00日本語";
    let hit = log.lookup(matched).unwrap().evidence.unwrap();
    assert_eq!(log.store().verify(&hit).unwrap(), matched.as_bytes());
    assert!(log.lookup("cargo test").unwrap().evidence.is_none());
    assert!(log.lookup("00").is_err());
    for n in 1..=8 {
        log.record(call(&format!("b{n}")), "abc bcd cde def")
            .unwrap();
    }
    let result = log.lookup("abcdef").unwrap();
    assert_eq!(result.status, memory_pager::Status::CandidateLimit);
    assert_eq!(result.verifications, 8);
    assert!(result.evidence.is_none());
    let search = success(&cli(
        tmp.path(),
        &["history", "--contains", matched],
        &Value::Null,
    ));
    assert_eq!(search["result"]["evidence"], json!(hit));
}

#[test]
fn ordinary_verification_and_reindex_reject_history_retention_changes() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    History::create(dir, call("a"), "original").unwrap();
    let path = dir.join(memory_pager::store::INDEX_FILE);
    let original: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    let mut expired = original.clone();
    expired["layers"][0]["expires_at"] = json!(u64::MAX);
    let mut deleted = original;
    deleted["deleted"]["mp-output-v1/a"] = json!(1);
    for catalog in [expired, deleted] {
        let bytes = serde_json::to_vec(&catalog).unwrap();
        fs::write(&path, &bytes).unwrap();
        assert!(Store::open(dir).is_err());
        assert!(Store::reindex(dir, None).is_err());
        assert!(History::open(dir, None).is_err());
        assert_eq!(fs::read(&path).unwrap(), bytes);
    }
}

#[test]
fn dispatch_without_tool_output_rejects_a_stale_catalog() {
    let tmp = tempfile::tempdir().unwrap();
    let log = History::create(tmp.path(), call("a"), "first").unwrap();
    let mut writer = History::open(tmp.path(), None).unwrap();
    let result = log.dispatch::<()>(
        vec![Message::User {
            content: "question".into(),
        }],
        100,
        |_| {
            writer.record(call("b"), "second")?;
            Ok(1)
        },
        |_| panic!("sent a stale request"),
    );
    assert!(matches!(result, Err(Error::CatalogMismatch { .. })));
}

#[test]
fn compact_reports_failure_to_flush_a_short_request() {
    let tmp = tempfile::tempdir().unwrap();
    History::create(tmp.path(), call("a"), "first").unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_memory-pager"))
        .arg("--store")
        .arg(tmp.path())
        .args(["compact", "--budget-chars", "200"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    drop(child.stdout.take());
    child
        .stdin
        .take()
        .unwrap()
        .write_all(br#"[{"role":"user","content":"hello"}]"#)
        .unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(!output.status.success() && !output.stderr.is_empty());
}

#[test]
fn dispatch_rechecks_disk_after_counting_even_for_parallel_checks() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let mut log = History::create(dir, call("a"), "raw").unwrap();
    for key in ["b", "c", "d"] {
        log.record(call(key), "raw").unwrap();
    }
    let request = ["a", "b", "c", "d"]
        .iter()
        .map(|key| tool(key, "raw"))
        .collect();
    assert!(
        log.dispatch::<()>(
            request,
            100,
            |_| {
                fs::write(dir.join(QZT_FILE), b"broken").unwrap();
                Ok(1)
            },
            |_| panic!("sent without original")
        )
        .is_err()
    );
}
