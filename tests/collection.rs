use memory_pager::{
    HashEmbedder, Store,
    evidence::from_hex,
    store::collection::{Collection, Reference},
};
use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    process::{Command, Stdio},
};

fn pin(hex: &str) -> [u8; 32] {
    from_hex(hex).unwrap()
}

#[test]
fn agent_reuses_one_snapshot_and_stops_on_publication() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("collection");
    let file = tmp.path().join("input");
    let original = "Approval was not recorded. 全員合意の記録はない。";
    fs::write(&file, original).unwrap();
    let digest = Collection::put(&root, None, "vote", &file, false, None).unwrap();
    let current = Collection::open(&root, pin(&digest)).unwrap();
    let tiny = current.reader(None).context("Approval", 8).unwrap();
    assert_eq!(tiny["verified"], false);
    assert_eq!(tiny["status"], "insufficient_budget");
    assert_eq!(tiny["possible_record_gap"], true);
    let mut child = Command::new(env!("CARGO_BIN_EXE_memory-pager"))
        .arg("--store")
        .arg(&root)
        .args(["--expected-catalog-blake3", &digest, "collection", "api"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut out = BufReader::new(child.stdout.take().unwrap());
    let mut input = child.stdin.take().unwrap();
    let mut call = |request: Value| {
        let req = json!({"schema":"memory-pager/collection/v1", "request":request});
        writeln!(input, "{req}").unwrap();
        let mut line = String::new();
        out.read_line(&mut line).unwrap();
        let reply: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(reply["schema"], req["schema"]);
        reply
    };
    let answer = call(json!({"op":"context","query":"Approval"}));
    assert_eq!(answer["catalog_blake3"], digest);
    let result = &answer["result"];
    assert_eq!(result["guidance"], "check_record_gap");
    let checked = call(json!({"op":"verify","evidence":result["snippets"][0]["evidence"]}));
    assert_eq!(checked["result"]["text"], original);
    assert_eq!(checked["result"]["current"], true);
    let selected = call(json!({"op":"resolve","documents":["vote"]}));
    assert_eq!(selected["result"]["status"], "current");
    Collection::delete(&root, pin(&digest), "vote").unwrap();
    let stale = call(json!({"op":"context","query":"Approval"}));
    assert!(stale["error"].is_string());
    assert!(stale.get("result").is_none());
    drop(input);
    assert!(!child.wait().unwrap().success());
}

#[test]
fn pinned_collection_preserves_revisions_and_exhaustive_order() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("collection");
    let file = tmp.path().join("input");
    fs::write(&file, "aaaaaa").unwrap();
    let first = pin(&Collection::put(&root, None, "a", &file, false, None).unwrap());
    assert!(Store::open(&root).is_err());
    let old = Collection::open(&root, first).unwrap();
    let mut refs = Vec::new();
    assert_eq!(
        old.search_all("aaaa", |r| {
            refs.push(r);
            Ok(())
        })
        .unwrap(),
        3
    );
    assert_eq!(refs.iter().map(|r| r.offset).collect::<Vec<_>>(), [0, 1, 2]);
    assert_eq!(old.verify(&refs[0]).unwrap(), (b"aaaa".to_vec(), true));
    fs::write(&file, "latest").unwrap();
    let second = pin(&Collection::put(&root, Some(first), "a", &file, true, None).unwrap());
    assert!(old.reader(None).search("aaaa", 5, false).is_err());
    assert!(Collection::delete(&root, first, "a").is_err());
    let third = pin(&Collection::put(&root, Some(second), "b", &file, false, None).unwrap());
    let updated = Collection::open(&root, third).unwrap();
    assert_eq!(updated.verify(&refs[0]).unwrap(), (b"aaaa".to_vec(), false));
    assert_eq!(updated.search_all("aaaa", |_| Ok(())).unwrap(), 0);
    assert_eq!(updated.search_all("latest", |_| Ok(())).unwrap(), 2);
    let info = updated.describe();
    let versions = info["revisions"].as_array().unwrap();
    assert_ne!(
        versions[0]["archive"]["revision"],
        versions[1]["archive"]["revision"]
    );
    assert_eq!(
        versions[0]["archive"]["directory"],
        versions[1]["archive"]["directory"]
    );
    let fourth = pin(&Collection::delete(&root, third, "b").unwrap());
    let live = Collection::open(&root, fourth).unwrap();
    assert_eq!(live.search_all("latest", |_| Ok(())).unwrap(), 1);
    let hit = live.reader(None).search("latest", 1, false).unwrap();
    let reference: Reference = serde_json::from_value(hit["hits"][0]["evidence"].clone()).unwrap();
    let dst = tmp.path().join("rotated");
    let rotated = Collection::open(&dst, pin(&live.rotate(&dst).unwrap())).unwrap();
    assert_eq!(
        rotated.verify(&reference).unwrap(),
        (b"latest".to_vec(), true)
    );
    assert!(rotated.verify(&refs[0]).is_err());
    assert!(!live.verify(&refs[0]).unwrap().1);
    assert!(live.rotate(&dst).is_err());
    refs[0].blake3[0] ^= 1;
    assert!(live.verify(&refs[0]).is_err());
    assert!(live.reader(None).search("latest", 1, true).is_err());
}

#[test]
fn semantic_collection_checks_pins_and_citations() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("collection");
    let file = tmp.path().join("input");
    let model = HashEmbedder::new();
    fs::write(&file, "worker finished\n").unwrap();
    let first = pin(&Collection::put(&root, None, "log", &file, false, Some(&model)).unwrap());
    let collection = Collection::open(&root, first).unwrap();
    let mut reader = collection.reader(Some(&model));
    for _ in 0..2 {
        let result = reader.search("worker finished", 1, true).unwrap();
        let hit = &result["hits"][0];
        let reference: Reference = serde_json::from_value(hit["evidence"].clone()).unwrap();
        let (bytes, current) = collection.verify(&reference).unwrap();
        assert!(current);
        assert_eq!(bytes, hit["text"].as_str().unwrap().as_bytes());
    }
    let part = &collection.describe()["revisions"][0]["archive"];
    let dir = root.join(part["directory"].as_str().unwrap());
    assert!(!fs::read_dir(&dir).unwrap().any(|e| {
        e.unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with("semantic-")
    }));
    fs::write(dir.join("catalog.json"), "{}").unwrap();
    let destination = tmp.path().join("bad-rotation");
    assert!(collection.rotate(&destination).is_err());
    assert!(!destination.join("catalog.json").exists());
    assert!(
        collection
            .reader(Some(&model))
            .search("worker", 1, true)
            .is_err()
    );
}
