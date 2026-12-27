//! Large archives use byte positions in a single immutable stream.
use memory_pager::{
    Error, Status, evidence,
    store::{INDEX_FILE, QZT_FILE, archive::Archive},
};
use std::{
    fs,
    io::{Seek, SeekFrom, Write},
    process::Command,
};

const BLOCK: usize = 65536;

#[test]
fn cross_block_utf8_overlap_and_exact_partial_bytes() {
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("source");
    let path = dir.path().join("archive");
    let needle = "東🌏\r\n京";
    let text = format!(
        "{}{needle}{}aaaaa{needle}",
        "x".repeat(BLOCK - 1),
        "z".repeat(BLOCK * 9)
    );
    fs::write(&input, &text).unwrap();
    let store = Archive::build(&input, &path).unwrap();
    let pin = evidence::from_hex(&store.catalog_digest()).unwrap();
    drop(store);
    fs::remove_file(&input).unwrap();
    assert!(matches!(
        Archive::open(&path, Some([1; 32])),
        Err(Error::CatalogMismatch { .. })
    ));
    let archive = Archive::open(&path, Some(pin)).unwrap();
    let found = archive.search(needle, 10).unwrap();
    assert_eq!(found.status, Status::Evidence);
    assert_eq!(found.stop_reason, None);
    assert_eq!(found.hits.len(), 2);
    assert_eq!(found.index_open_bytes, (11 + 4096) * 32);
    assert!(found.index_query_bytes > 0);
    assert_eq!(found.hits[0].offset, BLOCK as u64 - 1);
    assert!(found.blocks_checked < 10);
    for hit in found.hits {
        let (bytes, work) = archive.read(hit.offset, hit.length).unwrap();
        assert_eq!(bytes, needle.as_bytes());
        assert_eq!(hit.blake3, evidence::blake3(&bytes));
        assert!(work.decoded_bytes < archive.source_bytes());
    }
    assert_eq!(archive.search("aaaa", 2).unwrap().hits.len(), 2);
    assert_eq!(
        archive.search("aaaa", 1).unwrap().stop_reason,
        Some("hit_limit")
    );
    assert_eq!(archive.search("absent", 1).unwrap().status, Status::Unknown);
    assert_eq!(
        archive.read(BLOCK as u64, 1).unwrap().0,
        text.as_bytes()[BLOCK..=BLOCK]
    );
    for (offset, len) in [
        (u64::MAX, 2),
        (0, 0),
        (0, 1_048_577),
        (archive.source_bytes(), 1),
    ] {
        assert!(archive.read(offset, len).is_err());
    }
    assert!(archive.search("abc", 1).is_err());
    assert!(archive.search(&"a".repeat(4097), 1).is_err());
    assert!(archive.search("abcd", 0).is_err());
}

#[test]
fn refuses_unpublished_or_corrupt_files() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("archive");
    let input = dir.path().join("source");
    fs::write(&input, [0xff]).unwrap();
    assert!(Archive::build(&input, &path).is_err());
    assert!(!path.join(INDEX_FILE).exists());
    fs::write(&input, "some literal text").unwrap();
    let a = Archive::build(&input, &path).unwrap();
    assert!(Archive::build(&input, &path).is_err());
    let index = path.join("blocks.bin");
    let mut raw = fs::read(&index).unwrap();
    raw[..65536].fill(0);
    fs::write(&index, &raw).unwrap();
    assert!(a.search("literal", 1).is_err());
    *raw.last_mut().unwrap() ^= 1;
    fs::write(&index, raw).unwrap();
    assert!(Archive::open(&path, None).is_err());
    let qzt = path.join(QZT_FILE);
    let file = fs::OpenOptions::new().write(true).open(qzt).unwrap();
    file.set_len(0).unwrap();
    assert!(a.read(0, 4).is_err());
    assert!(Archive::open(&path, None).is_err());
}

#[test]
fn cli_round_trip_with_pinned_catalog() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("archive");
    let input = dir.path().join("source");
    let mut f = fs::File::create(&input).unwrap();
    f.seek(SeekFrom::Start((BLOCK - 2) as u64)).unwrap();
    f.write_all(b"end of input").unwrap();
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_memory-pager"))
            .arg("--store")
            .arg(&path)
            .arg("archive")
            .args(args)
            .output()
            .unwrap()
    };
    let created = run(&["build", input.to_str().unwrap()]);
    assert!(
        created.status.success(),
        "{}",
        String::from_utf8_lossy(&created.stderr)
    );
    let receipt: serde_json::Value = serde_json::from_slice(&created.stdout).unwrap();
    let pin = receipt["catalog_blake3"].as_str().unwrap();
    let out = run(&["search", "end of input", "--expected-catalog-blake3", pin]);
    let search: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(search["hits"][0]["offset"], BLOCK - 2);
    let result = run(&["read", "65534", "12", "--expected-catalog-blake3", pin]);
    assert!(result.status.success());
    assert_eq!(result.stdout, b"end of input");
    let invalid = run(&[
        "read",
        "65534",
        "12",
        "--expected-catalog-blake3",
        &"0".repeat(64),
    ]);
    assert!(!invalid.status.success() && invalid.stdout.is_empty());
}

#[test]
fn unverified_candidates_never_turn_into_matches_or_a_claim_of_absence() {
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("source");
    let mut block = vec![b' '; BLOCK];
    block[..11].copy_from_slice(b"abcde-bcdef");
    let mut f = fs::File::create(&input).unwrap();
    block[30..41].copy_from_slice(b"uvwxy-vwxyz");
    for i in 0..256 {
        if i == 0 {
            block[50..56].copy_from_slice(b"uvwxyz");
        } else {
            block[50..56].fill(b' ');
        }
        f.write_all(&block).unwrap();
    }
    f.write_all(b"abcdef uvwxy-vwxyz").unwrap();
    let a = Archive::build(&input, &dir.path().join("store")).unwrap();
    let result = a.search("abcdef", 1).unwrap();
    assert_eq!(result.status, Status::CandidateLimit);
    assert_eq!(result.stop_reason, Some("candidate_limit"));
    assert!(result.hits.is_empty());
    let hit = a.search("uvwxyz", 1).unwrap();
    assert_eq!(hit.status, Status::Evidence);
    assert_eq!(hit.stop_reason, Some("candidate_limit"));
    assert_eq!(hit.hits.len(), 1);
    assert_eq!(hit.hits[0].offset, 50);
}
