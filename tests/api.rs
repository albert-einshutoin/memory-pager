//! The host owns the snapshot pin. Quoted text cannot authorize an update.
use memory_pager::Store;
use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    process::{Command, Stdio},
};

fn client(store: &Store) -> Command {
    let mut cli = Command::new(env!("CARGO_BIN_EXE_memory-pager"));
    cli.arg("--store")
        .arg(store.dir())
        .args(["--expected-catalog-blake3", &store.catalog_digest(), "api"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    cli
}

fn call(store: &Store, line: &Value, success: bool) -> Value {
    let mut p = client(store).spawn().unwrap();
    writeln!(p.stdin.take().unwrap(), "{line}").unwrap();
    let out = p.wait_with_output().unwrap();
    assert_eq!(out.status.success(), success, "{:?}", out.stderr);
    let reply: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(reply["schema"], "memory-pager/v1");
    if success {
        assert_eq!(reply["catalog_blake3"], store.catalog_digest());
        return reply["result"].clone();
    }
    assert!(reply.get("result").is_none());
    assert!(reply["error"].is_string());
    reply
}

fn request(op: Value) -> Value {
    let mut value = json!({"schema":"memory-pager/v1"});
    value["request"] = op;
    value
}

#[test]
fn citations_are_verified_but_gaps_require_review() {
    let temp = tempfile::tempdir().unwrap();
    let note = temp.path().join("decision");
    fs::write(&note, "approval not recorded").unwrap();
    let store = Store::ingest(&note, &temp.path().join("store"), None).unwrap();
    let ctx = |q: &str| request(json!({"op":"context","query":q}));
    let answer = call(&store, &ctx("approval"), true);
    assert_eq!(answer["verified"], true);
    assert_eq!(answer["guidance"], "check_record_gap");
    let mut evidence = answer["snippets"][0]["evidence"].clone();
    let check = |e: &Value| request(json!({"op":"verify","evidence":e}));
    assert_eq!(call(&store, &check(&evidence), true)["verified"], true);
    let array = json!([
        evidence["container_id"],
        evidence["doc_id"],
        evidence["offset"],
        evidence["length"],
        evidence["blake3"]
    ]);
    call(&store, &check(&array), false);
    evidence["length"] = json!(1);
    call(&store, &check(&evidence), false);
    let miss = call(&store, &ctx("snow"), true);
    assert_eq!(miss["verified"], false);
    assert_eq!(miss["guidance"], "no_support");
    for (q, reason) in [("  ", "blank"), (&"界".repeat(5500), "16384")] {
        assert!(
            call(&store, &ctx(q), false)["error"]
                .as_str()
                .unwrap()
                .contains(reason)
        );
    }
    let mut wrong = ctx("approval");
    call(
        &store,
        &json!(["memory-pager/v1", {"op":"context","query":"approval"}]),
        false,
    );
    wrong["schema"] = json!("memory-pager/v2");
    call(&store, &wrong, false);
    call(
        &store,
        &request(json!({"op":"context","query":"x","store":"other"})),
        false,
    );
    call(&store, &ctx(&"a".repeat(65536)), false);
}

#[test]
fn stale_session_fails_and_revisions_do_not_resurrect() {
    let temp = tempfile::tempdir().unwrap();
    let docs = temp.path().join("docs");
    fs::create_dir(&docs).unwrap();
    fs::write(docs.join("a"), "enabled").unwrap();
    fs::write(docs.join("b"), "disabled").unwrap();
    let dir = temp.path().join("store");
    let store = Store::ingest(&docs, &dir, None).unwrap();
    let mut p = client(&store).spawn().unwrap();
    let mut input = p.stdin.take().unwrap();
    let mut answers = BufReader::new(p.stdout.take().unwrap()).lines();
    let ask = request(json!({"op":"resolve","documents":["a","b"]}));
    writeln!(input, "{ask}").unwrap();
    let response = |s: &str| serde_json::from_str::<Value>(s).unwrap();
    assert_eq!(
        response(&answers.next().unwrap().unwrap())["result"]["status"],
        "conflict"
    );
    let updated = Store::add(&dir, &docs.join("b"), None, true, Some("a"), None, &[]).unwrap();
    writeln!(input, "{ask}").unwrap();
    drop(input);
    let stale = response(&answers.next().unwrap().unwrap());
    assert!(stale.get("error").is_some() && stale.get("result").is_none());
    assert!(!p.wait().unwrap().success());
    let agreed = call(&updated, &ask, true);
    assert_eq!(agreed["status"], "current");
    let versions = &agreed["sources"][0]["revisions"];
    assert_eq!(versions[0]["state"], "current");
    assert_eq!(versions[1]["state"], "superseded");
    let deleted = Store::delete(&dir, "a").unwrap();
    let old = call(
        &deleted,
        &request(json!({"op":"verify","evidence":store.document_ref("a").unwrap()})),
        true,
    );
    assert_eq!(old["verified"], true);
    assert_eq!(old["current"], false);
    let result = call(&deleted, &ask, true);
    assert_eq!(result["status"], "unknown");
    assert_eq!(result["sources"][0]["revisions"][0]["state"], "withdrawn");
    assert_eq!(
        deleted.verify(&store.document_ref("a").unwrap()).unwrap(),
        b"enabled"
    );
    assert!(deleted.resolve(&["a".into(), "a".into()]).is_err());
}
