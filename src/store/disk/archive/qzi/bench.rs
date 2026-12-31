//! Local comparison harness for the production packed QZI reader.
use super::{Archive, Hints};
use crate::evidence::{from_hex, to_hex};
use crate::store::archive::timing;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{env, path::PathBuf, time::Instant};

#[test]
#[ignore = "requires a private pinned Wikipedia archive and benchmark queries"]
fn packed_lookups() {
    let dir = PathBuf::from(env::var_os("MP_BENCH_STORE").unwrap());
    let catalog = from_hex(&env::var("MP_BENCH_CATALOG").unwrap()).unwrap();
    let root = from_hex(&env::var("MP_BENCH_ROOT").unwrap()).unwrap();
    let archive = Archive::open(&dir, Some(catalog)).unwrap();
    let hints = Hints::open(&dir, &archive, root).unwrap();
    let queries: Vec<String> = serde_json::from_reader(std::io::stdin().lock()).unwrap();
    if timing::launch().is_none() {
        let mut samples = vec![Vec::new(); queries.len()];
        // Exclude cache allocation, warm-up and tracing from latency.
        for pass in 0..=10 {
            for (i, query) in queries.iter().enumerate() {
                let _cache = hints.batch().unwrap();
                let start = Instant::now();
                let ranges = hints.index.candidates(query).unwrap();
                let ns = start.elapsed().as_nanos();
                std::hint::black_box(ranges);
                if pass > 0 {
                    samples[i].push(ns);
                }
            }
        }
        for times in samples {
            println!("\nMP_BENCH {}", json!(times));
        }
        return;
    }
    for query in &queries {
        let cache = hints.batch().unwrap();
        let (ranges, io) = timing::measure(Some(Instant::now()), || {
            Ok(hints.index.candidates(query)?)
        })
        .unwrap();
        let reads = json!(io);
        let index = json!(cache.stats());
        // Every positioned read in the candidate phase must be explained
        // by a packed frame. The index itself retains no QZT reader.
        let candidate_body = reads["read_bytes"]
            .as_u64()
            .unwrap()
            .checked_sub(index["stored_bytes"].as_u64().unwrap())
            .unwrap();
        assert_eq!(candidate_body, 0);
        assert_eq!(reads["reads"], index["reads"]);
        drop(cache);

        let cache = hints.batch().unwrap();
        let mut digest = Sha256::new();
        let mut count = 0_u64;
        let (decoded, io) = timing::measure(Some(Instant::now()), || {
            Ok(hints.index.visit_matches(
                &archive.source,
                query,
                archive.source_bytes(),
                |hit| {
                    count += 1;
                    digest.update(hit.logical_offset.to_le_bytes());
                },
            )?)
        })
        .unwrap();
        let total = json!(io);
        let verified_index = json!(cache.stats());
        let body = total["read_bytes"]
            .as_u64()
            .unwrap()
            .checked_sub(verified_index["stored_bytes"].as_u64().unwrap())
            .unwrap();
        let windows: Vec<_> = ranges
            .iter()
            .map(|r| (r.logical_offset, r.byte_length))
            .collect();
        let result = json!({
            "ranges": windows, "index_bytes": index["stored_bytes"],
            "index_reads": index["reads"], "candidate_body_bytes": candidate_body,
            "verified_count": count, "offset_sha256": to_hex(&digest.finalize()),
            "body_bytes": body, "decoded_bytes": decoded
        });
        println!("\nMP_BENCH {result}");
    }
}
