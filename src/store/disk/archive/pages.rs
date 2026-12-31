//! One bounded zstd frame per logical page. Equal lengths denote raw bytes.
use super::{Error, Result, io_at};

use std::sync::{
    OnceLock,
    atomic::{AtomicUsize, Ordering},
};

#[derive(Default, serde::Serialize)]
pub(super) struct PageStats {
    reads: usize,
    hits: usize,
    stored_bytes: usize,
    io_ns: u64,
    verify_ns: u64,
    decode_ns: u64,
}

#[derive(Default)]
struct Durations {
    io: std::sync::atomic::AtomicU64,
    verify: std::sync::atomic::AtomicU64,
    decode: std::sync::atomic::AtomicU64,
    stored: AtomicUsize,
}

// Bound each table independently. A query owns the table, so a later
// request must read and authenticate its own pages even on the same handle.
pub(super) struct QueryPages {
    entries: Vec<OnceLock<Box<[u8]>>>,
    remaining: AtomicUsize,
    reads: AtomicUsize,
    hits: AtomicUsize,
    times: Option<Durations>,
}

impl QueryPages {
    pub fn new(count: usize, bytes: usize) -> Self {
        Self {
            entries: (0..count).map(|_| OnceLock::new()).collect(),
            remaining: AtomicUsize::new(bytes),
            reads: AtomicUsize::new(0),
            hits: AtomicUsize::new(0),
            times: std::env::var_os("MEMORY_PAGER_TRACE_SEARCH")
                .is_some_and(|v| v == "1")
                .then(Durations::default),
        }
    }
    pub fn get(&self, id: usize) -> Option<&[u8]> {
        let data = self.entries[id].get();
        if data.is_some() {
            self.hits.fetch_add(1, Ordering::Relaxed);
        } else {
            self.reads.fetch_add(1, Ordering::Relaxed);
        }
        data.map(AsRef::as_ref)
    }

    // Only publish a fully checked frame. Concurrent misses may both read
    // it. Reserve before copying and refund the losing writer's allocation.
    pub fn remember(&self, id: usize, bytes: &[u8]) {
        // Use try_update once the minimum Rust version reaches 1.95.
        let mut available = self.remaining.load(Ordering::Relaxed);
        while let Some(left) = available.checked_sub(bytes.len()) {
            match self.remaining.compare_exchange_weak(
                available,
                left,
                Ordering::Relaxed,
                Ordering::Relaxed,
            ) {
                Ok(_) => {
                    if self.entries[id].set(bytes.into()).is_err() {
                        self.remaining.fetch_add(bytes.len(), Ordering::Relaxed);
                    }
                    return;
                }
                Err(current) => available = current,
            }
        }
    }

    pub fn start(&self) -> Option<std::time::Instant> {
        self.times.as_ref().map(|_| std::time::Instant::now())
    }
    pub fn recorded(
        &self,
        start: std::time::Instant,
        read: std::time::Instant,
        verified: std::time::Instant,
        len: usize,
    ) {
        if let Some(t) = &self.times {
            let add = |counter: &std::sync::atomic::AtomicU64, d: std::time::Duration| {
                counter.fetch_add(
                    u64::try_from(d.as_nanos()).unwrap_or(u64::MAX),
                    Ordering::Relaxed,
                );
            };
            add(&t.decode, verified.elapsed());
            add(&t.verify, verified.duration_since(read));
            add(&t.io, read.duration_since(start));
            t.stored.fetch_add(len, Ordering::Relaxed);
        }
    }
    pub fn stats(&self) -> PageStats {
        let mut stats = PageStats {
            reads: self.reads.load(Ordering::Relaxed),
            hits: self.hits.load(Ordering::Relaxed),
            ..PageStats::default()
        };
        if let Some(t) = &self.times {
            stats.io_ns = t.io.load(Ordering::Relaxed);
            stats.verify_ns = t.verify.load(Ordering::Relaxed);
            stats.decode_ns = t.decode.load(Ordering::Relaxed);
            stats.stored_bytes = t.stored.load(Ordering::Relaxed);
        }
        stats
    }
}

pub(super) fn encode(
    encoder: &mut zstd::bulk::Compressor<'_>,
    raw: &[u8],
    stride: usize,
) -> Result<Vec<u8>> {
    let mut delta;
    let input = if stride > 0 {
        if raw.is_empty() || !raw.len().is_multiple_of(stride) {
            return Err(Error::Invalid("incomplete vector rows".into()));
        }
        // Neighboring vector rows tend to share signs and magnitudes.
        // Restart at each page so pages can be scored independently.
        delta = raw.to_vec();
        for (dst, &prev) in delta[stride..].iter_mut().zip(raw) {
            *dst ^= prev;
        }
        &delta[..]
    } else {
        raw
    };
    let stored = encoder
        .compress(input)
        .map_err(io_at("archive index compression"))?;
    if stored.len() < raw.len() {
        Ok(stored)
    } else {
        Ok(raw.to_vec())
    }
}

// Bulk decoding resets the frame state on each call. A scoring worker can
// consume hundreds of authenticated frames before its thread exits.
thread_local! {
    static DECODER: std::cell::RefCell<zstd::bulk::Decompressor<'static>> = std::cell::RefCell::default();
}

pub(super) fn decode(src: &[u8], dst: &mut [u8], stride: usize) -> std::io::Result<()> {
    let invalid = || {
        std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "invalid archive index frame",
        )
    };
    if stride > 0 && (dst.is_empty() || !dst.len().is_multiple_of(stride)) {
        return Err(invalid());
    }
    if src.len() == dst.len() {
        dst.copy_from_slice(src);
        return Ok(());
    }
    if src.len() > dst.len()
        || zstd::zstd_safe::find_frame_compressed_size(src) != Ok(src.len())
        || zstd::zstd_safe::get_frame_content_size(src).ok().flatten() != Some(dst.len() as u64)
        || DECODER.with_borrow_mut(|decoder| decoder.decompress_to_buffer(src, &mut *dst))?
            != dst.len()
    {
        return Err(invalid());
    }
    if stride > 0 {
        let mut rows = dst.chunks_exact_mut(stride);
        let mut prior = rows.next().ok_or_else(invalid)?;
        for row in rows {
            for (b, &a) in row.iter_mut().zip(prior.iter()) {
                *b ^= a;
            }
            prior = row;
        }
    }
    Ok(())
}

pub(super) fn length(size: usize) -> Result<[u8; 4]> {
    Ok(u32::try_from(size)
        .map_err(|_| Error::Invalid("oversized index page".into()))?
        .to_le_bytes())
}

#[test]
fn query_pages_respect_budget_and_keep_the_first_published_frame() {
    let cache = QueryPages::new(3, 7);
    cache.remember(0, b"one");
    cache.remember(0, b"two");
    cache.remember(1, b"over!");
    cache.remember(2, b"four");
    assert_eq!(cache.get(0), Some(&b"one"[..]));
    assert_eq!(cache.get(1), None);
    assert_eq!(cache.get(2), Some(&b"four"[..]));
    let stats = cache.stats();
    assert_eq!((stats.reads, stats.hits), (1, 2));
}

#[test]
fn round_trip_raw_and_compressed_pages() {
    let mut encoder = zstd::bulk::Compressor::new(1).unwrap();
    for stride in [0, 1, 64, 96, 256] {
        let raw: Vec<u8> = (0..251).cycle().take(30_720).collect();
        let mut frame = encode(&mut encoder, &raw, stride).unwrap();
        assert!(frame.len() < raw.len());
        let mut dst = vec![0; raw.len()];
        decode(&frame, &mut dst, stride).unwrap();
        assert!(dst == raw, "stride {stride}");
        assert!(decode(&frame[1..], &mut dst, stride).is_err());
        assert!(decode(&frame, &mut dst[1..], stride).is_err());
        frame.push(0);
        assert!(decode(&frame, &mut dst, stride).is_err());
    }
    let raw = [0, 42, 2, 3];
    assert!(encode(&mut encoder, &raw, 3).is_err());
    assert!(decode(&raw, &mut [0; 4], 3).is_err());
    let frame = encode(&mut encoder, &raw, 1).unwrap();
    assert_eq!(frame, raw);
    let mut dst = [0; 4];
    decode(&frame, &mut dst, 1).unwrap();
    assert_eq!(dst, raw);
}
