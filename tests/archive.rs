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
fn compact_build_preserves_block_identity_and_utf8_across_chunk_boundaries() {
    let tmp = tempfile::tempdir().unwrap();
    let input = tmp.path().join("source");
    let compact = tmp.path().join("compact");
    let normal = tmp.path().join("normal");
    let text = format!("{}🌏東京{}", "a".repeat(16 * BLOCK - 1), "終".repeat(BLOCK));
    fs::write(&input, &text).unwrap();
    Archive::build(&input, &normal).unwrap();
    let build = Command::new(env!("CARGO_BIN_EXE_memory-pager"))
        .arg("--store")
        .arg(&compact)
        .args(["archive", "build", "--compact"])
        .arg(&input)
        .output()
        .unwrap();
    assert!(
        build.status.success(),
        "{}",
        String::from_utf8_lossy(&build.stderr)
    );
    let reply: serde_json::Value = serde_json::from_slice(&build.stdout).unwrap();
    let pin = evidence::from_hex(reply["catalog_blake3"].as_str().unwrap()).unwrap();
    assert_eq!(
        fs::read(normal.join("blocks.bin")).unwrap(),
        fs::read(compact.join("blocks.bin")).unwrap()
    );
    let archive = Archive::open(&compact, Some(pin)).unwrap();
    assert_eq!(
        archive.read((16 * BLOCK - 1) as u64, 10).unwrap().0,
        "🌏東京".as_bytes()
    );
    assert_eq!(archive.search_all("🌏東京", |_| Ok(())).unwrap().hits, 1);
    assert!(Archive::build_compact(&input, &compact).is_err());
}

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
    assert_eq!(found.index_open_bytes, 11 * 32 + 8192 * 4 + 2304 * 34);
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
fn split_columns_prune_a_known_collision_and_reopen_v1() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("store");
    let input = dir.path().join("source");
    // Both literals address v1 column 14835. The second first appears
    // after the training prefix and outside the previous block's lookahead.
    let mut bytes = vec![b' '; 65 * BLOCK];
    bytes[..4].copy_from_slice(b"aara");
    bytes[64 * BLOCK + 4096..64 * BLOCK + 4100].copy_from_slice(b"akak");
    fs::write(&input, &bytes).unwrap();
    let archive = Archive::build(&input, &path).unwrap();
    let pin = evidence::from_hex(&archive.catalog_digest()).unwrap();
    drop(archive);
    let current = Archive::open(&path, Some(pin)).unwrap();
    for (word, pos) in [("aara", 0), ("akak", 64 * BLOCK + 4096)] {
        let result = current.search(word, 10).unwrap();
        assert_eq!(result.hits.len(), 1);
        assert_eq!(result.hits[0].offset, pos as u64);
        assert_eq!(result.blocks_checked, 1);
        let (_, single) = current.read(pos as u64, 1).unwrap();
        assert_eq!(result.work.decoded_chunks, single.decoded_chunks);
    }
    drop(current);

    // A v1 posting page has 16 raw columns followed by a separate digest
    // table. Construct that older layout independently of the v2 writer.
    let mut bitmap = vec![0u8; 65536 * 9];
    let mut table = Vec::new();
    for (i, block) in bytes.chunks(BLOCK).enumerate() {
        table.extend(evidence::blake3(block));
        let end = bytes.len().min((i + 1) * BLOCK + 4095);
        for gram in bytes[i * BLOCK..end].windows(4) {
            let k = u32::from_le_bytes(gram.try_into().unwrap()).wrapping_mul(0x9e37_79b1);
            bitmap[(k >> 16) as usize * 9 + i / 8] |= 1 << (i % 8);
        }
    }
    for page in bitmap.as_chunks::<{ 16 * 9 }>().0 {
        table.extend(evidence::blake3(page));
    }
    let catalog = path.join(INDEX_FILE);
    let mut manifest: serde_json::Value =
        serde_json::from_slice(&fs::read(&catalog).unwrap()).unwrap();
    manifest["format"] = "memory-pager-archive-v1".into();
    manifest["hashes"] = evidence::to_hex(&evidence::blake3(&table)).into();
    bitmap.extend(table);
    fs::write(path.join("blocks.bin"), bitmap).unwrap();
    let raw = serde_json::to_vec(&manifest).unwrap();
    fs::write(&catalog, &raw).unwrap();
    let old = Archive::open(&path, Some(evidence::blake3(&raw))).unwrap();
    let found = old.search("akak", 10).unwrap();
    assert_eq!(found.blocks_checked, 2);
    assert_eq!(found.hits.len(), 1);
    assert_eq!(found.hits[0].offset, (64 * BLOCK + 4096) as u64);
    assert_eq!(found.index_query_bytes, 16 * 9);
}

#[test]
fn malformed_v2_directory_cannot_redirect_reads() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("store");
    let input = dir.path().join("source");
    fs::write(&input, "corpus").unwrap();
    drop(Archive::build(&input, &path).unwrap());
    let catalog = path.join(INDEX_FILE);
    let mut manifest: serde_json::Value =
        serde_json::from_slice(&fs::read(&catalog).unwrap()).unwrap();
    assert_eq!(manifest["format"], "memory-pager-archive-v2");
    for invalid in [
        serde_json::json!({"memory-pager-archive-v2":null}),
        serde_json::json!("memory-pager-archive-v3"),
    ] {
        let mut bad = manifest.clone();
        bad["format"] = invalid;
        fs::write(&catalog, serde_json::to_vec(&bad).unwrap()).unwrap();
        assert!(Archive::open(&path, None).is_err());
    }
    let index = path.join("blocks.bin");
    let raw = fs::read(&index).unwrap();
    let entries = raw.len() - 2304 * 34;
    let tags = entries - 8192 * 4;
    for damage in 0..3 {
        let mut bad = raw.clone();
        match damage {
            0 => bad.copy_within(tags..tags + 4, tags + 4),
            1 => bad[entries..entries + 2].fill(0xff),
            _ => bad[entries..entries + 2].copy_from_slice(&1u16.to_le_bytes()),
        }
        // Exercise structure validation even when the table hash agrees.
        manifest["hashes"] = evidence::to_hex(&evidence::blake3(&bad[tags - 32..])).into();
        fs::write(&catalog, serde_json::to_vec(&manifest).unwrap()).unwrap();
        fs::write(&index, bad).unwrap();
        assert!(matches!(Archive::open(&path, None), Err(Error::Invalid(_))));
    }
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
fn restore_only_from_a_trusted_qzt_and_rebuild_a_lost_index() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().join("archive");
    let path = temp.path().join("only.qzt");
    let text = format!(
        "{}日本語 edge {}",
        "x".repeat(BLOCK - 1),
        "abc".repeat(100_000)
    );
    let bytes = qzt::pack_bytes(text.as_bytes(), qzt::WriterOptions::default()).unwrap();
    fs::write(&path, &bytes).unwrap();
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_memory-pager"))
            .arg("--store")
            .arg(&dir)
            .arg("archive")
            .args(args)
            .output()
            .unwrap()
    };
    let bad = "0".repeat(64);
    let pin = evidence::to_hex(&evidence::blake3(&bytes));
    assert!(
        !run(&["import", path.to_str().unwrap(), "--blake3", &bad])
            .status
            .success()
    );
    assert!(!dir.join(INDEX_FILE).exists());
    let imported = run(&["import", path.to_str().unwrap(), "--blake3", &pin]);
    assert!(
        imported.status.success(),
        "{}",
        String::from_utf8_lossy(&imported.stderr)
    );
    let receipt: serde_json::Value = serde_json::from_slice(&imported.stdout).unwrap();
    assert_eq!(receipt["qzt_blake3"], pin);
    let digest = receipt["catalog_blake3"].as_str().unwrap();
    let catalog = fs::read(dir.join(INDEX_FILE)).unwrap();
    let index = dir.join("blocks.bin");
    let original = fs::read(&index).unwrap();
    fs::remove_file(&index).unwrap();
    assert!(Archive::open(&dir, None).is_err());
    assert!(!run(&["reindex"]).status.success());
    assert!(
        !run(&["reindex", "--expected-catalog-blake3", &bad])
            .status
            .success()
    );
    assert!(!index.exists());
    let rebuild = || run(&["reindex", "--expected-catalog-blake3", digest]);
    assert!(rebuild().status.success());
    assert_eq!(fs::read(&index).unwrap(), original);
    fs::write(&index, b"damaged").unwrap();
    assert!(rebuild().status.success());
    assert_eq!(fs::read(dir.join(INDEX_FILE)).unwrap(), catalog);
    assert_eq!(fs::read(dir.join(QZT_FILE)).unwrap(), bytes);
    assert_eq!(fs::read(path).unwrap(), bytes);
    let store = Archive::open(&dir, Some(evidence::from_hex(digest).unwrap())).unwrap();
    let hits = store.search("日本語 edge", 2).unwrap().hits;
    assert_eq!(hits[0].offset, BLOCK as u64 - 1);
    assert_eq!(
        store.read(hits[0].offset, hits[0].length).unwrap().0,
        "日本語 edge".as_bytes()
    );
    drop(store);
    fs::write(dir.join(QZT_FILE), b"broken").unwrap();
    assert!(!rebuild().status.success());
    assert_eq!(fs::read(index).unwrap(), original);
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
    assert!(result.work.decoded_bytes <= a.source_bytes());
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
    assert_eq!(all.work.decoded_bytes, a.source_bytes());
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
fn exhaustive_and_bounded_reads_agree_across_sparse_boundary_hits() {
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("input");
    let mut bytes = vec![b'x'; 120 * BLOCK + 2];
    let mut expected = Vec::new();
    for block in (0..120).step_by(3).chain([119]) {
        let start = (block + 1) * BLOCK - 2;
        bytes[start..start + 4].copy_from_slice(b"edge");
        expected.push(start as u64);
    }
    fs::write(&input, bytes).unwrap();
    let archive = Archive::build(&input, &dir.path().join("store")).unwrap();
    let bounded = archive.search("edge", 64).unwrap();
    let mut offsets = Vec::new();
    let all = archive
        .search_all("edge", |hit| {
            offsets.push(hit.offset);
            Ok(())
        })
        .unwrap();
    assert_eq!(offsets, expected);
    assert_eq!(bounded.stop_reason, None);
    assert_eq!(all.blocks_checked, bounded.blocks_checked);
    assert_eq!(all.work.decoded_chunks, bounded.work.decoded_chunks);
    assert_eq!(all.work.decoded_bytes, bounded.work.decoded_bytes);
    assert_eq!(all.work.compressed_bytes, bounded.work.compressed_bytes);
}

#[test]
fn batch_shares_decodes_and_keeps_every_query_independent() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("input");
    let mut bytes = vec![b' '; BLOCK * 300 + 4];
    for row in 0..300 {
        let pos = (row + 1) * BLOCK;
        bytes[pos - 2..pos + 4].copy_from_slice(b"aaaaaa");
        if row % 3 == 0 {
            bytes[pos - 15..pos - 6].copy_from_slice("照合語".as_bytes());
        }
    }
    fs::write(&source, &bytes).unwrap();
    let archive = Archive::build(&source, &dir.path().join("store")).unwrap();
    let mut queries = ["none"; 64];
    queries[0] = "aaaa";
    queries[1] = "照合語";
    queries[63] = "aaaa";
    let mut offsets = vec![Vec::new(); queries.len()];
    let report = archive
        .search_batch(&queries, |i, hit| {
            let query = queries[i].as_bytes();
            assert_eq!(hit.length, query.len());
            assert_eq!(hit.blake3, evidence::blake3(query));
            offsets[i].push(hit.offset);
            Ok(())
        })
        .unwrap();
    assert_eq!(report.hits[0], 900);
    assert_eq!(report.hits[1], 100);
    assert_eq!(report.hits[63], 900);
    assert_eq!(report.stop_reason, None);
    assert!(report.blocks_checked > 256);
    let single = archive.search_all("aaaa", |_| Ok(())).unwrap();
    assert_eq!(report.work.decoded_chunks, single.work.decoded_chunks);
    assert_eq!(report.work.decoded_bytes, bytes.len() as u64);
    for (i, q) in queries.iter().enumerate() {
        assert_eq!(report.hits[i], offsets[i].len());
        if i > 1 && i < 63 {
            assert_eq!(offsets[i], [] as [u64; 0]);
        } else {
            let mut expected = Vec::new();
            archive
                .search_all(q, |hit| {
                    expected.push(hit.offset);
                    Ok(())
                })
                .unwrap();
            assert_eq!(offsets[i], expected);
        }
    }
    for invalid in [&[][..], &["aaaa", "a"], &["aaaa"; 65]] {
        assert!(
            archive
                .search_batch(invalid, |_, _| panic!("partial output"))
                .is_err()
        );
    }
    let failed = archive.search_batch(&queries, |_, _| Err(std::io::ErrorKind::BrokenPipe.into()));
    assert!(
        matches!(failed, Err(Error::Io {source, ..}) if source.kind()==std::io::ErrorKind::BrokenPipe)
    );
}

#[test]
fn batch_cli_uses_input_positions_and_requires_valid_input_before_output() {
    use std::process::Stdio;
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("input");
    let path = dir.path().join("store");
    fs::write(&source, b"aaaaa test").unwrap();
    let pin = Archive::build(&source, &path).unwrap().catalog_digest();
    let run = |data: &[u8], digest: &str| {
        let mut p = Command::new(env!("CARGO_BIN_EXE_memory-pager"))
            .arg("--store")
            .arg(&path)
            .args(["--expected-catalog-blake3", digest, "archive", "batch"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        p.stdin.take().unwrap().write_all(data).unwrap();
        p.wait_with_output().unwrap()
    };
    let out = run(br#"["aaaa","absent","test"]"#, &pin);
    assert!(out.status.success(), "{:?}", out.stderr);
    let rows: Vec<serde_json::Value> = serde_json::Deserializer::from_slice(&out.stdout)
        .into_iter()
        .map(Result::unwrap)
        .collect();
    assert_eq!(rows.len(), 4);
    assert_eq!(rows[0]["query_index"], 0);
    assert_eq!(rows[1]["hit"]["offset"], 1);
    assert_eq!(rows[2]["query_index"], 2);
    assert_eq!(rows[2]["hit"]["offset"], 6);
    assert_eq!(rows[3]["summary"]["hits"], serde_json::json!([2, 0, 1]));
    assert_eq!(rows[3]["summary"]["catalog_blake3"], pin);
    for input in ["[]", r#"["aaaa","abc"]"#, r#"["aaaa"] []"#, "null"] {
        let rejected = run(input.as_bytes(), &pin);
        assert!(!rejected.status.success() && rejected.stdout.is_empty());
    }
    let rejected = run(br#"["aaaa"]"#, &"0".repeat(64));
    assert!(!rejected.status.success() && rejected.stdout.is_empty());
}

#[test]
fn imported_wide_chunks_preserve_sparse_hits_order_and_exact_decode_work() {
    let dir = tempfile::tempdir().unwrap();
    // The first match crosses a logical block and the next QZT chunk.
    // Other candidates start in the middle of chunks already in flight.
    let width = 7 * BLOCK + 1;
    let mut bytes = vec![b' '; 196 * BLOCK + 9];
    let mut expected = Vec::new();
    for block in (7..=196).step_by(3) {
        let start = block * BLOCK - 2;
        bytes[start..start + 4].copy_from_slice(b"edge");
        expected.push(start as u64);
    }
    let packed = qzt::pack_bytes(
        &bytes,
        qzt::WriterOptions {
            chunker: qzt::ChunkerOptions {
                target_chunk_size: width,
                max_chunk_size: width,
            },
            ..Default::default()
        },
    )
    .unwrap();
    let path = dir.path().join("original.qzt");
    fs::write(&path, &packed).unwrap();
    let (archive, _) =
        Archive::import(&path, &dir.path().join("store"), evidence::blake3(&packed)).unwrap();
    let serial = archive.search("edge", 100).unwrap();
    assert_eq!(serial.stop_reason, None);
    let mut hits = Vec::new();
    let all = archive
        .search_all("edge", |hit| {
            hits.push(hit.offset);
            Ok(())
        })
        .unwrap();
    assert_eq!(hits, expected);
    assert_eq!(all.blocks_checked, serial.blocks_checked);
    assert_eq!(all.work.decoded_chunks, serial.work.decoded_chunks);
    assert_eq!(all.work.decoded_bytes, bytes.len() as u64);
    assert_eq!(all.work.compressed_bytes, serial.work.compressed_bytes);
}

#[test]
fn streaming_keeps_overlaps_across_runs_and_propagates_output_failure() {
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("source");
    // Enough work to leave outstanding reads when the callback fails.
    let size = 64 * BLOCK + 3;
    let mut bytes = vec![b' '; size];
    for block in bytes.as_chunks_mut::<BLOCK>().0 {
        block[..4].fill(b'a');
    }
    bytes[63 * BLOCK - 3..].fill(b'a');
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
    assert_eq!(summary.hits, 63 + BLOCK + 3);
    assert_eq!(summary.work.decoded_bytes, archive.source_bytes());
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
