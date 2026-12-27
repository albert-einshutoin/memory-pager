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
    let all = run(&[
        "search",
        "--all",
        "end of input",
        "--expected-catalog-blake3",
        pin,
    ]);
    assert!(all.status.success());
    let lines: Vec<serde_json::Value> = serde_json::Deserializer::from_slice(&all.stdout)
        .into_iter()
        .map(Result::unwrap)
        .collect();
    assert_eq!(lines.len(), 2);
    assert_eq!(lines[0], search["hits"][0]);
    assert_eq!(lines[1]["summary"]["catalog_blake3"], pin);
    assert_eq!(lines[1]["summary"]["hits"], 1);
    assert_eq!(lines[1]["summary"]["status"], "evidence");
    let miss = run(&["search", "--all", "absent"]);
    let empty: serde_json::Value = serde_json::from_slice(&miss.stdout).unwrap();
    assert!(miss.status.success());
    assert_eq!(empty["summary"]["hits"], 0);
    assert_eq!(empty["summary"]["status"], "unknown");
    for args in [
        ["search", "--all", "end of input", "--limit", "10"],
        [
            "search",
            "--all",
            "end of input",
            "--expected-catalog-blake3",
            &"0".repeat(64),
        ],
    ] {
        let invalid = run(&args);
        assert!(!invalid.status.success() && invalid.stdout.is_empty());
    }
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
    block[60..71].copy_from_slice(b"ghijk-hijkl");
    for i in 0..256 {
        if i == 0 {
            block[50..56].copy_from_slice(b"uvwxyz");
        } else {
            block[50..56].fill(b' ');
        }
        f.write_all(&block).unwrap();
    }
    f.write_all(b"abcdef uvwxy-vwxyz ghijk-hijkl").unwrap();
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

    let all = a
        .search_all("abcdef", |hit| {
            assert_eq!(hit.offset, (BLOCK * 256) as u64);
            Ok(())
        })
        .unwrap();
    assert_eq!(all.hits, 1);
    assert_eq!(all.blocks_checked, 257);
    assert_eq!(all.status, Status::Evidence);
    assert_eq!(all.stop_reason, None);
    let early = a
        .search_all("uvwxyz", |hit| {
            assert_eq!(hit.offset, 50);
            Ok(())
        })
        .unwrap();
    assert_eq!(early.hits, 1);
    assert_eq!(early.blocks_checked, 257);
    assert_eq!(early.stop_reason, None);
    let miss = a.search_all("ghijkl", |_| panic!("false hit")).unwrap();
    assert_eq!(miss.blocks_checked, 257);
    assert_eq!(miss.hits, 0);
    assert_eq!(miss.status, Status::Unknown);
    assert_eq!(miss.stop_reason, None);
}

#[test]
fn streaming_keeps_overlaps_across_runs_and_propagates_output_failure() {
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("source");
    // Adjacent candidates spanning a coalesced read, including starts in its lookahead.
    let size = 16 * BLOCK + 3;
    let mut bytes = vec![b' '; size];
    for block in bytes.chunks_mut(BLOCK).take(16) {
        block[..4].fill(b'a');
    }
    bytes[15 * BLOCK - 3..].fill(b'a');
    fs::write(&input, &bytes).unwrap();
    let archive = Archive::build(&input, &dir.path().join("store")).unwrap();
    let mut want = bytes.windows(4).enumerate().filter(|(_, w)| *w == b"aaaa");
    let summary = archive
        .search_all("aaaa", |hit| {
            assert_eq!(hit.offset, want.next().unwrap().0 as u64);
            Ok(())
        })
        .unwrap();
    assert!(want.next().is_none());
    assert_eq!(summary.hits, 15 + BLOCK + 3);
    assert_eq!(summary.stop_reason, None);
    let mut calls = 0;
    let failed = archive.search_all("aaaa", |_| {
        calls += 1;
        if calls == 2 {
            return Err(std::io::ErrorKind::BrokenPipe.into());
        }
        Ok(())
    });
    assert!(
        matches!(failed, Err(Error::Io { source, .. }) if source.kind() == std::io::ErrorKind::BrokenPipe)
    );
    assert_eq!(calls, 2);

    // A later read can fail after the consumer saw a valid prefix.
    let mut prefix = 0;
    let damaged = archive.search_all("aaaa", |_| {
        if prefix == 0 {
            fs::write(dir.path().join("store").join(QZT_FILE), [])?;
        }
        prefix += 1;
        Ok(())
    });
    assert!(matches!(damaged, Err(Error::Qzt(_))));
    assert!((1..summary.hits).contains(&prefix));
}
