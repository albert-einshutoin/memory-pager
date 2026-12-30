use super::*;
use crate::{HashEmbedder, lexical};

#[test]
fn replaced_temporary_index_does_not_overwrite_existing_index() {
    let dir = tempfile::tempdir().unwrap();
    let mut tx = Publication::new(dir.path(), true).unwrap();
    let index = dir.path().join(archive::INDEX);
    fs::write(&index, b"previous").unwrap();
    let tmp = tempfile::NamedTempFile::new_in(dir.path()).unwrap();
    let path = tmp.path().to_owned();
    let result = tx.publish_checked(archive::INDEX, tmp, true, || {
        fs::rename(&path, dir.path().join("moved")).unwrap();
        fs::write(&path, b"unrelated").unwrap();
        Ok(())
    });
    assert!(result.is_err());
    assert_eq!(fs::read(index).unwrap(), b"previous");
    assert_eq!(fs::read(path).unwrap(), b"unrelated");
}

#[test]
fn swapped_original_after_hashing_neither_commits_nor_removes_replacement() {
    let dir = tempfile::tempdir().unwrap();
    let qzt = dir.path().join(QZT_FILE);
    let mut tx = Publication::new(dir.path(), true).unwrap();
    tx.write(QZT_FILE, b"original", false).unwrap();
    tx.write(archive::INDEX, b"index", false).unwrap();
    let verified = fs::File::open(&qzt).unwrap();
    fs::rename(&qzt, dir.path().join("previous")).unwrap();
    fs::write(&qzt, b"replaced").unwrap();
    assert_eq!(std::io::read_to_string(verified).unwrap(), "original");
    let error = tx.write(INDEX_FILE, b"manifest", false).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("file replaced before publication")
    );
    drop(tx);
    assert!(!dir.path().join(INDEX_FILE).exists());
    assert!(!dir.path().join(archive::INDEX).exists());
    assert_eq!(fs::read(&qzt).unwrap(), b"replaced");
}

#[test]
fn metadata_round_trip_preserves_long_terms_counts_and_empty_rows() {
    let temp = tempfile::tempdir().unwrap();
    let input = temp.path().join("note");
    let words = [
        "İ".repeat(200),
        "a ".repeat(230),
        "AB-1111".into(),
        "!!!".into(),
    ];
    fs::write(&input, words.join("\n\n")).unwrap();
    let dir = temp.path().join("store");
    let store = Store::ingest(&input, &dir, None).unwrap();
    let rows = &store.index().passages;
    assert_eq!(rows.len(), words.len());
    for (row, word) in rows.iter().zip(words) {
        assert_eq!(row.terms, lexical::term_counts(&word));
    }
    store.verify_all().unwrap();
}

#[test]
fn invalid_payloads_are_refused_even_with_matching_digests() {
    let temp = tempfile::tempdir().unwrap();
    let input = temp.path().join("note");
    let dir = temp.path().join("store");
    fs::write(&input, "a b").unwrap();
    let store = Store::ingest(&input, &dir, None).unwrap();
    let (mut catalog, _) = Catalog::read_pinned(&dir, None).unwrap();
    let original = fs::read(dir.join(payload_name(&catalog.layers[0].payload))).unwrap();
    let mut reject = |bytes: &[u8]| {
        let hash = evidence::blake3(bytes);
        fs::write(dir.join(payload_name(&hash)), bytes).unwrap();
        catalog.layers[0].payload = hash;
        fs::write(dir.join(INDEX_FILE), serde_json::to_vec(&catalog).unwrap()).unwrap();
        assert!(matches!(Store::open(&dir), Err(Error::UnsupportedIndex(_))));
    };
    reject(&original[..43]);
    for (pos, value) in [
        (0, *b"MPG2"),
        (36, u32::MAX.to_le_bytes()),
        (40, u32::MAX.to_le_bytes()),
    ] {
        let mut bytes = original.clone();
        bytes[pos..pos + 4].copy_from_slice(&value);
        reject(&bytes);
    }
    let raw = metadata::encode(store.index()).unwrap();
    // Unknown document, impossible term count, short term, invalid UTF-8 and
    // duplicate keys. Recompress so that each test reaches the row parser.
    let start = metadata::ROW_HEADER;
    let mut reject_metadata = |modified: &[u8]| {
        let frame = zstd::bulk::compress(modified, 1).unwrap();
        let mut bytes = original[..40].to_vec();
        bytes.extend(u32::try_from(frame.len()).unwrap().to_le_bytes());
        bytes.extend(frame);
        reject(&bytes);
    };
    for (pos, byte) in [
        (0, 1),
        (start - 1, 255),
        (start, 64),
        (start + 1, 255),
        (start + 3, b'a'),
    ] {
        let mut modified = raw.clone();
        modified[pos] = byte;
        reject_metadata(&modified);
    }
    // A syntactically complete word that cannot come from the three-byte source.
    let mut oversized = raw[..start - 2].to_vec();
    oversized.extend([1, 0, 250]);
    oversized.extend([b'a'; 250]);
    reject_metadata(&oversized);
    Store::reindex(&dir, None).unwrap().verify_all().unwrap();
}

#[test]
fn interrupted_rebuild_keeps_old_catalog_and_indexes() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().join("store");
    let input = temp.path().join("a");
    fs::write(&input, "alpha").unwrap();
    Store::ingest(&input, &dir, None).unwrap();
    let other = temp.path().join("b");
    fs::write(&other, "beta").unwrap();
    let store = Store::add(&dir, &other, None, false, None, None, &[]).unwrap();
    let files = || {
        fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect::<HashSet<_>>()
    };
    let before = files();
    let second = dir.join(&store.evidence.catalog.layers[1].evidence.file);
    let bytes = fs::read(&second).unwrap();
    fs::write(&second, b"damaged").unwrap();
    assert!(matches!(
        Store::reindex(&dir, Some(&HashEmbedder::new())),
        Err(Error::StoreIdentityMismatch { .. })
    ));
    assert_eq!(files(), before);
    fs::write(second, bytes).unwrap();
    let restored = Store::open(&dir).unwrap();
    assert_eq!(restored.catalog_digest(), store.catalog_digest());
    restored.verify_all().unwrap();
}
