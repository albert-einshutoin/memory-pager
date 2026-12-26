//! New stores use small chunks without changing document or UTF-8 boundaries.

use std::fs;

use memory_pager::{Error, EvidenceRef, Store, evidence, store::QZT_FILE};
use tempfile::tempdir;

#[test]
fn verified_ranges_span_chunks_but_never_documents() {
    let dir = tempdir().unwrap();
    let input = dir.path().join("input");
    let output = dir.path().join("store");
    fs::create_dir(&input).unwrap();

    // A line ends at the target. The next chunk straddles the document
    // boundary and reaches the hard limit inside a three-byte character.
    let target = 64 * 1024;
    let first = format!("{}終", "あ\n".repeat(target / 4));
    let second = "漢".repeat(256 * 1024 / 3 + 1);
    fs::write(input.join("a"), &first).unwrap();
    fs::write(input.join("b"), &second).unwrap();
    let store = Store::ingest(&input, &output, None).unwrap();
    let reader = qzt::QztReader::open(fs::read(output.join(QZT_FILE)).unwrap()).unwrap();
    assert_eq!(reader.info().chunk_count, 3);

    let range = |doc: &str, offset: usize, text: &str| EvidenceRef {
        container_id: store.index().evidence.container_id,
        doc_id: doc.to_owned(),
        offset: offset as u64,
        length: text.len() as u64,
        blake3: evidence::blake3(text.as_bytes()),
    };
    let tail = first.len() + second.len() - 9;
    for (reference, text) in [
        (range("a", target - 4, "あ\n終"), "あ\n終"),
        (range("b", tail, "漢漢漢"), "漢漢漢"),
    ] {
        let read = reader
            .read_range_with_metrics(reference.offset, reference.length)
            .unwrap();
        assert_eq!(read.metrics.decoded_chunks, 2);
        assert_eq!(store.verify(&reference).unwrap(), text.as_bytes());
        assert_eq!(
            Store::open(&output).unwrap().verify(&reference).unwrap(),
            text.as_bytes()
        );
    }
    assert!(matches!(
        store.verify(&range("a", target, "終漢")),
        Err(Error::RangeOutsideDocument { .. })
    ));
}
