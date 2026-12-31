//! Pinned vectors. Source-order pages have implicit row IDs. Clustered
//! pages carry the original IDs so both layouts use one scorer.
use super::{
    Archive, BLOCK, Error, NamedTempFile, Path, Reads, Result, Window, Work, blake3, io_at,
    position, regular, to_hex,
};
use super::{Prefetch, pages, qzi::Hints, timing};
use crate::lexical::{Bm25, WordFilter, WordSpans, tokenize, visit_words};
use crate::{Embedder, TextKind, embed, segment::MAX_PASSAGE_BYTES};
use serde::Serialize;
use std::io::{BufWriter, Read, Write};
mod routes;
pub use routes::RouteReceipt;
use routes::Routes;
use std::{
    cmp::Reverse,
    collections::{BinaryHeap, HashSet},
    ops::Range,
    path::PathBuf,
    sync::OnceLock,
    sync::atomic::{AtomicUsize, Ordering},
    time::Instant,
};

const STEP: usize = 384;
const BATCH: usize = 512;
const PAGE: usize = 8192;
const _: () = assert!(PAGE.is_multiple_of(BATCH));
const WIDTH: usize = MAX_PASSAGE_BYTES;
const SECTIONS_PER_BLOCK: usize = BLOCK.div_ceil(STEP);
// A block can start partway through a grid stride. Each stride has
// exactly one primary start and at most one interior, text-aligned start.
const PASSAGES_PER_BLOCK: usize = 2 * (1 + BLOCK.div_ceil(STEP));
const _: () = assert!(6 * WIDTH <= u16::MAX as usize);

#[derive(Debug, Serialize)]
pub struct SemanticReceipt {
    pub catalog_blake3: String,
    pub index_blake3: String,
    pub embedder: String,
    pub rows: usize,
    pub empty_rows: usize,
    pub work: Work,
}

fn name(digest: &[u8; 32]) -> String {
    format!("semantic-{}.bin", to_hex(digest))
}

fn header(archive: &Archive, model: &dyn Embedder) -> Result<Vec<u8>> {
    let info = model.info();
    if !(4..=1024).contains(&info.dims) || !info.dims.is_multiple_of(4) {
        return Err(Error::Invalid(
            "expected 4..1024 dimensions in groups of four".into(),
        ));
    }
    let mut bytes = b"MPSEM002".to_vec();
    bytes.extend(archive.digest);
    bytes.extend(blake3(&serde_json::to_vec(info)?));
    Ok(bytes)
}

fn rows(size: usize) -> usize {
    1 + size.saturating_sub(WIDTH).div_ceil(STEP)
}

// A passage can split a scalar at either edge. Internal errors are fatal.
pub(in crate::store::disk) fn text(bytes: &[u8]) -> Result<(usize, &str)> {
    let skip = bytes
        .iter()
        .take(3)
        .take_while(|b| **b & 0xc0 == 0x80)
        .count();
    let bytes = &bytes[skip..];
    let s = match std::str::from_utf8(bytes) {
        Ok(s) => s,
        Err(e) if e.error_len().is_none() => {
            std::str::from_utf8(&bytes[..e.valid_up_to()]).expect("valid prefix")
        }
        Err(_) => return Err(Error::Invalid("invalid archive text".into())),
    };
    Ok((skip, s))
}

fn documents(model: &dyn Embedder, texts: &[&str]) -> Result<Vec<Vec<f32>>> {
    let vectors = model.embed(texts, TextKind::Document)?;
    if vectors.len() != texts.len() {
        return Err(Error::Embedding("wrong semantic row count".into()));
    }
    for vector in &vectors {
        // An all-unknown static passage has no direction and cannot be ranked.
        if vector.len() == model.info().dims && vector.iter().all(|v| *v == 0.) {
            continue;
        }
        crate::store::validate_vectors(std::slice::from_ref(vector), model.info(), 1)?;
    }
    Ok(vectors)
}

// Two bits per component, in units of the RMS of a unit vector.
// An all-zero code is reserved for passages without a representation.
fn quantize(vector: &[f32], bytes: &mut Vec<u8>) -> bool {
    let scale = (vector.len() as f32).sqrt();
    if vector.iter().all(|v| *v == 0.) {
        bytes.resize(bytes.len() + vector.len() / 4, 0);
        return false;
    }
    let first = bytes.len();
    for group in vector.as_chunks::<4>().0 {
        let mut byte = 0;
        for (i, &v) in group.iter().enumerate() {
            let code = if v * scale < -1. {
                0
            } else if v < 0. {
                1
            } else if v * scale < 1. {
                2
            } else {
                3
            };
            byte |= code << (2 * i);
        }
        bytes.push(byte);
    }
    // Checked vectors can be slightly over unit norm, including the
    // all-negative corner at the first quantization boundary.
    if bytes[first..].iter().all(|&b| b == 0) {
        bytes[first] = 1;
    }
    true
}

fn verification_span(span: Range<usize>, size: usize) -> Range<usize> {
    span.start / BLOCK * BLOCK..span.end.next_multiple_of(BLOCK).min(size)
}

impl Window {
    fn span<'a>(&'a mut self, reads: &mut Reads<'_>, start: usize, end: usize) -> Result<&'a [u8]> {
        let size = position(reads.archive.source_bytes())?;
        let verified = verification_span(start..end, size);
        self.cover(reads, verified.start, verified.end)?;
        Ok(&self.bytes[start - self.start..end - self.start])
    }
}

impl Archive {
    /// Build a vector index from verified blocks, leaving the catalog and original unchanged.
    pub fn index_semantic(
        dir: &Path,
        pin: [u8; 32],
        model: &dyn Embedder,
    ) -> Result<SemanticReceipt> {
        let build = super::recovery::Derived::new(dir, pin)?;
        let archive = &build.archive;
        let size = position(archive.source_bytes())?;
        let count = rows(size);
        let mut tmp = NamedTempFile::new_in(dir).map_err(io_at(dir))?;
        let mut out = BufWriter::new(tmp.as_file_mut());
        let mut digest = blake3::Hasher::new();
        let mut write = |data: &[u8]| -> Result<()> {
            digest.update(data);
            out.write_all(data).map_err(io_at(dir))
        };
        write(&header(archive, model)?)?;
        let width = model.info().dims / 4;
        let mut encoder = zstd::bulk::Compressor::new(1).map_err(io_at(dir))?;
        let mut packed = Vec::with_capacity(PAGE * width);
        let mut window = Window::default();
        let mut empty_rows = 0;
        Reads::stripe(archive, &[], 0, Prefetch::Off, |reads| {
            for first in (0..count).step_by(BATCH) {
                let stop = count.min(first + BATCH);
                let start = first * STEP;
                let end = size.min((stop - 1) * STEP + WIDTH);
                let bytes = window.span(reads, start, end)?;
                let mut texts = Vec::with_capacity(stop - first);
                for offset in (0..(stop - first) * STEP).step_by(STEP) {
                    texts.push(text(&bytes[offset..bytes.len().min(offset + WIDTH)])?.1);
                }
                for vector in documents(model, &texts)? {
                    empty_rows += usize::from(!quantize(&vector, &mut packed));
                }
                if stop.is_multiple_of(PAGE) || stop == count {
                    let frame = pages::encode(&mut encoder, &packed, width)?;
                    write(&pages::length(frame.len())?)?;
                    write(&frame)?;
                    packed.clear();
                }
            }
            Ok(())
        })?;
        out.flush().map_err(io_at(dir))?;
        drop(out);
        let digest = *digest.finalize().as_bytes();
        build.publish(&name(&digest), tmp, digest)?;
        Ok(SemanticReceipt {
            catalog_blake3: to_hex(&pin),
            index_blake3: to_hex(&digest),
            embedder: model.info().name.clone(),
            rows: count,
            empty_rows,
            work: window.work,
        })
    }
}

// Bound expensive QZT neighborhoods separately from local reranking.
const DENSE: usize = 20;
const LEXICAL_BLOCKS: usize = 16;
const LOCAL: usize = 64;
const BM25_WEIGHT: f64 = 0.03;
// Two adjacent steps each way give the caller the surrounding reasoning.
// The shorter scored span is reported separately from its citation.
const CONTEXT: usize = 2 * STEP;

fn neighborhood(block: usize, size: usize) -> Range<usize> {
    block.saturating_sub(CONTEXT)..(block + BLOCK + WIDTH + CONTEXT).min(size)
}

// Covered spans are ordered by source offset and can overlap. Measure
// their union without allocating an entry per (possibly tiny) QZT chunk.
fn additional_bytes(span: &Range<usize>, covered: &[Range<usize>]) -> usize {
    let mut cursor = span.start;
    let mut bytes = 0;
    for range in covered {
        if range.start >= span.end {
            break;
        }
        bytes += range.start.saturating_sub(cursor);
        cursor = cursor.max(range.end);
    }
    bytes + span.end.saturating_sub(cursor)
}

/// A ranked candidate. Only the source bytes and range are verified.
#[derive(Debug, Serialize)]
pub struct SemanticHit {
    pub offset: u64,
    pub length: usize,
    #[serde(with = "crate::evidence::hex32")]
    pub blake3: [u8; 32],
    pub text: String,
    pub passage_offset: u64,
    pub passage_length: usize,
    pub cosine: f32,
    pub bm25: f64,
    pub score: f64,
}

#[derive(Debug, Serialize)]
pub struct SemanticSearch {
    pub catalog_blake3: String,
    pub index_blake3: String,
    pub embedder: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub qzi_root_blake3: Option<String>,
    pub approximate: bool,
    pub rows: usize,
    pub candidates: usize,
    /// Vector bytes read for this query, excluding any one-time directory load.
    pub vector_read_bytes: u64,
    pub vector_pages: usize,
    pub vector_pages_read: usize,
    /// Leaf centers compared after the optional coarse selection.
    pub vector_pages_considered: usize,
    /// Pinned directory loaded once when opening this session.
    pub routes_open_bytes: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub routes_blake3: Option<String>,
    pub hits: Vec<SemanticHit>,
    pub work: Work,
}

// Never cache a center block or share text across pinned snapshots. On
// small archives keep at most 4 MiB of verified context between queries.
struct Edges {
    prefix: Box<[u8]>,
    suffix: Box<[u8]>,
}

#[derive(Default, Serialize)]
struct SearchTiming {
    embedding: Option<timing::Lane>,
    rerank: Option<timing::Lane>,
    rank_steps: RankSteps,
    vector_lanes: Vec<timing::Lane>,
    vector_join_us: u128,
    lexical_join_us: u128,
    total_us: u128,
    candidates_us: u128,
    vector_us: u128,
    lexical_us: u128,
    lexical: LexicalTiming,
    neighborhood_us: u128,
    decode: super::decode::DecodeTiming,
    cached_edges: usize,
    rerank_us: u128,
}

#[derive(Default, Serialize)]
struct RankSteps {
    documents: usize,
    sections_us: u128,
    passages_us: u128,
    documents_us: u128,
}

#[derive(Default, Serialize)]
struct LexicalTiming {
    qzi_version: Option<u8>,
    lanes: Vec<timing::Lane>,
    terms: usize,
    workers: usize,
    qzi_sum_ns: u128,
    bitmap_sum_ns: u128,
    queue_sum_us: u128,
    slowest_worker_us: u128,
    qzi: pages::PageStats,
    bitmap: pages::PageStats,
}

/// A reusable archive snapshot and its independently pinned vector index.
pub struct SemanticIndex<'a> {
    archive: Archive,
    model: &'a dyn Embedder,
    path: PathBuf,
    digest: [u8; 32],
    header: Vec<u8>,
    qzi: Option<Hints>,
    routes: Option<Routes>,
    edges: Vec<OnceLock<Edges>>,
    section_words: Vec<WordSpans>,
    passage_words: Vec<WordSpans>,
}

const LEVELS: [f32; 4] = [-3., -1., 1., 3.];

fn score(row: &[u8], table: &[[i32; 256]]) -> i32 {
    // Each byte selects an independent signed contribution. Expose four
    // independent loads per iteration, including on variable-width models.
    let (groups, tail) = row.as_chunks::<4>();
    let (tables, rest) = table.as_chunks::<4>();
    let mut sum = 0;
    for (&[a, b, c, d], t) in groups.iter().zip(tables) {
        sum += t[0][a as usize] + t[1][b as usize] + t[2][c as usize] + t[3][d as usize];
    }
    tail.iter()
        .zip(rest)
        .fold(sum, |s, (&b, t)| s + t[b as usize])
}

#[test]
fn packed_scores_match_each_byte_across_widths() {
    for width in [1, 3, 4, 5, 63, 64, 65, 128, 256] {
        let row: Vec<u8> = (0..=255u8).rev().take(width).collect();
        let query: Vec<_> = row
            .iter()
            .flat_map(|&b| [f32::from(b) / 8192., 0., -0.01, 0.005])
            .collect();
        let table = scores(&query);
        let expected: i32 = row.iter().zip(&table).map(|(&b, t)| t[b as usize]).sum();
        assert_eq!(score(&row, &table), expected);
    }
}

// Precompute four dot-product contributions per byte. Even for 1024
// dimensions the sum fits i32 for a checked unit query.
#[allow(clippy::cast_possible_truncation)]
fn scores(query: &[f32]) -> Vec<[i32; 256]> {
    query
        .as_chunks::<4>()
        .0
        .iter()
        .map(|group| {
            std::array::from_fn(|byte| {
                let mut sum = 0.;
                for (i, v) in group.iter().enumerate() {
                    sum += v * LEVELS[(byte >> (i * 2)) & 3];
                }
                (sum * 4096.).round() as i32
            })
        })
        .collect()
}

struct Page {
    first: Option<usize>,
    bytes: Vec<u8>,
    raw_len: usize,
}

impl Page {
    fn decode<'a>(&'a self, width: usize, scratch: &'a mut Vec<u8>) -> Result<&'a [u8]> {
        if self.bytes.len() == self.raw_len {
            return Ok(&self.bytes);
        }
        scratch.resize(self.raw_len, 0);
        pages::decode(
            &self.bytes,
            scratch,
            if self.first.is_some() { width } else { 0 },
        )
        .map_err(io_at("vector page"))?;
        Ok(scratch)
    }
}

#[derive(Clone, Copy)]
struct PageReads {
    bytes: u64,
    considered: usize,
    pages: usize,
    total: usize,
}

type Best = BinaryHeap<(Reverse<i32>, usize)>;

fn keep(best: &mut Best, key: (Reverse<i32>, usize)) {
    if best.len() < DENSE {
        best.push(key);
    } else if key < best.peek().copied().expect("full heap") {
        *best.peek_mut().expect("full heap") = key;
    }
}

fn score_pages(
    input: impl Iterator<Item = Result<impl IntoIterator<Item = Page>>>,
    table: &[[i32; 256]],
    count: usize,
    row_count: usize,
) -> Result<(Best, Vec<i32>)> {
    let mut peaks = vec![i32::MIN; count];
    let mut best = BinaryHeap::with_capacity(DENSE + 1);
    let mut scratch = Vec::new();
    for batch in input {
        for input_page in batch? {
            let first = input_page.first;
            let page = input_page.decode(table.len(), &mut scratch)?;
            let stride = table.len() + if first.is_none() { 4 } else { 0 };
            let mut previous = None;
            for (i, record) in page.chunks_exact(stride).enumerate() {
                let (id, row) = if let Some(start) = first {
                    (start + i, record)
                } else {
                    let id = u32::from_le_bytes(record[..4].try_into().expect("row ID")) as usize;
                    if id >= row_count || previous.is_some_and(|last| last >= id) {
                        return Err(Error::Invalid("invalid clustered vector row".into()));
                    }
                    previous = Some(id);
                    (id, &record[4..])
                };
                if row.iter().all(|b| *b == 0) {
                    continue;
                }
                let score = score(row, table);
                let peak = &mut peaks[id * STEP / BLOCK];
                *peak = (*peak).max(score);
                keep(&mut best, (Reverse(score), id));
            }
        }
    }
    Ok((best, peaks))
}

impl<'a> SemanticIndex<'a> {
    /// Open the pinned archive. Authenticate the sidecar as each query consumes it.
    pub fn open(
        dir: &Path,
        catalog: [u8; 32],
        digest: [u8; 32],
        model: &'a dyn Embedder,
    ) -> Result<Self> {
        let archive = Archive::open(dir, Some(catalog))?;
        Ok(Self {
            header: header(&archive, model)?,
            section_words: Vec::new(),
            passage_words: Vec::new(),
            edges: {
                let count = super::blocks(archive.source_bytes())?;
                if count > 1 && count * (WIDTH + 2 * CONTEXT) <= 4 << 20 {
                    (0..count).map(|_| OnceLock::new()).collect()
                } else {
                    Vec::new()
                }
            },
            archive,
            model,
            path: dir.join(name(&digest)),
            digest,
            qzi: None,
            routes: None,
        })
    }

    fn directory(&self) -> Result<&Path> {
        self.path
            .parent()
            .ok_or_else(|| Error::Invalid("missing archive directory".into()))
    }

    /// Add lexical hints from a separately pinned QZI on this same archive.
    pub fn with_qzi(mut self, root: [u8; 32]) -> Result<Self> {
        self.qzi = Some(Hints::open(self.directory()?, &self.archive, root)?);
        Ok(self)
    }

    // MPSEM001 has no page lengths. Normalize both layouts to the same
    // bounded input and authenticate the exact bytes sent to the scorers.
    fn source_pages(
        &self,
        count: usize,
        width: usize,
        mut visit: impl FnMut(Page) -> Result<()>,
    ) -> Result<PageReads> {
        let (mut file, size) = regular(&self.path)?;
        let mut data = vec![0; self.header.len()];
        file.read_exact(&mut data).map_err(io_at(&self.path))?;
        let packed = &data[..8] == b"MPSEM002";
        if (!packed && &data[..8] != b"MPSEM001") || data[8..] != self.header[8..] {
            return Err(Error::Invalid(
                "semantic index format, archive or embedder mismatch".into(),
            ));
        }
        let raw = data.len() + count * width;
        if (packed && size > (raw + 4 * count.div_ceil(PAGE)) as u64)
            || (!packed && size != raw as u64)
        {
            return Err(Error::Invalid("semantic index size mismatch".into()));
        }
        let mut digest = blake3::Hasher::new();
        digest.update(&data);
        let mut total = data.len();
        for first in (0..count).step_by(PAGE) {
            let raw_len = (count - first).min(PAGE) * width;
            let len = if packed {
                let mut prefix = [0; 4];
                file.read_exact(&mut prefix).map_err(io_at(&self.path))?;
                digest.update(&prefix);
                total += prefix.len();
                u32::from_le_bytes(prefix) as usize
            } else {
                raw_len
            };
            if !(1..=raw_len).contains(&len) {
                return Err(Error::Invalid("invalid vector page length".into()));
            }
            let mut bytes = vec![0; len];
            file.read_exact(&mut bytes).map_err(io_at(&self.path))?;
            digest.update(&bytes);
            total += len;
            visit(Page {
                first: Some(first),
                bytes,
                raw_len,
            })?;
        }
        if total as u64 != size || digest.finalize().as_bytes() != &self.digest {
            return Err(Error::Invalid(
                "semantic index size or checksum mismatch".into(),
            ));
        }
        let n = count.div_ceil(PAGE);
        Ok(PageReads {
            bytes: size,
            considered: n,
            pages: n,
            total: n,
        })
    }

    fn shortlist(
        &self,
        query: &[f32],
        count: usize,
        peaks: &mut [i32],
        timing: &mut SearchTiming,
    ) -> Result<(Vec<usize>, PageReads)> {
        let table = scores(query);
        let n = peaks.len();
        let lanes = std::thread::available_parallelism()
            .map_or(1, usize::from)
            .min(if count <= 4 * PAGE { 2 } else { 4 })
            .min(count.div_ceil(PAGE));
        let selection = self.routes.as_ref().map(|routes| {
            let (ids, read) = routes.select(query);
            (routes, Routes::runs(&ids), read)
        });
        let next = AtomicUsize::new(0);
        // A global top-20 entry is always in its worker's local top 20.
        // Merge with the original total order, including equal-score rows.
        let (best, read) = std::thread::scope(|scope| -> Result<_> {
            let mut workers = Vec::new();
            let table = &table;
            let launch = timing::launch();
            let mut here = None;
            let read = if let Some((routes, runs, read)) = &selection {
                // A descheduled lane holds at most one short run. The
                // caller and the remaining lanes keep taking work.
                let next = &next;
                let score = move || {
                    timing::measure(launch, || {
                        let batches = std::iter::from_fn(|| {
                            let run = runs.get(next.fetch_add(1, Ordering::Relaxed))?;
                            Some(routes.load(run.clone()))
                        });
                        score_pages(batches, table, n, count)
                    })
                };
                for _ in 1..lanes.min(runs.len()) {
                    workers.push(
                        std::thread::Builder::new()
                            .spawn_scoped(scope, score)
                            .map_err(io_at("vector scoring"))?,
                    );
                }
                here = Some(score());
                Ok(*read)
            } else {
                // Whole-file authentication requires one sequential reader.
                let mut senders = Vec::new();
                for _ in 0..lanes {
                    let (tx, rx) = std::sync::mpsc::sync_channel(0);
                    workers.push(
                        std::thread::Builder::new()
                            .spawn_scoped(scope, move || {
                                timing::measure(launch, || {
                                    score_pages(rx.into_iter().map(|p| Ok([p])), table, n, count)
                                })
                            })
                            .map_err(io_at("vector scoring"))?,
                    );
                    senders.push(tx);
                }
                let mut lane = 0;
                self.source_pages(count, table.len(), |page| {
                    senders[lane]
                        .send(page)
                        .map_err(|_| Error::Invalid("vector scoring stopped".into()))?;
                    lane = (lane + 1) % senders.len();
                    Ok(())
                })
            };
            // Join every worker even if another lane or the reader failed.
            let wait = Instant::now();
            let results = workers
                .into_iter()
                .map(std::thread::ScopedJoinHandle::join)
                .collect::<Vec<_>>();
            timing.vector_join_us = wait.elapsed().as_micros();
            let mut best = Best::with_capacity(DENSE + 1);
            for result in here.into_iter().map(Ok).chain(results) {
                let ((local, maxima), lane) =
                    result.map_err(|_| Error::Invalid("vector scoring failed".into()))??;
                timing.vector_lanes.extend(lane);
                for key in local {
                    keep(&mut best, key);
                }
                for (dst, score) in peaks.iter_mut().zip(maxima) {
                    *dst = (*dst).max(score);
                }
            }
            Ok((best, read?))
        })?;
        let mut offsets = best
            .into_iter()
            .map(|(_, row)| row * STEP)
            .collect::<Vec<_>>();
        offsets.sort_unstable();
        Ok((offsets, read))
    }

    fn lexical_blocks(
        mut votes: Vec<f64>,
        mut selected: Vec<usize>,
        peaks: &[i32],
        dense_blocks: Option<&[usize]>,
    ) -> (Vec<usize>, Vec<usize>) {
        let count = peaks.len();
        // Use the peak vector rank to break near ties between similar
        // bitmap votes, independent of the scale of the encoder.
        let mut sorted = peaks.to_vec();
        sorted.sort_unstable();
        for (vote, &peak) in votes.iter_mut().zip(peaks) {
            if *vote > 0. {
                let rank = count - sorted.partition_point(|&v| v < peak);
                *vote += 0.5 * (count as f64 / rank as f64).ln();
            }
        }
        // Keep the dense rows and protected lexical evidence. When both
        // signals agree, spend fewer slots on weaker votes. Without any
        // agreement, retain the wider search for ambiguous questions.
        let mut limit = LEXICAL_BLOCKS;
        let mut agreement = 0;
        if let Some(blocks) = dense_blocks {
            let protected = selected.len();
            selected.retain(|i| blocks.binary_search(&(i * BLOCK)).is_err());
            agreement = protected - selected.len();
            let extra = LEXICAL_BLOCKS / (1 + agreement);
            limit = (selected.len() + extra).min(DENSE + LEXICAL_BLOCKS - blocks.len());
            for &block in blocks {
                votes[block / BLOCK] = 0.;
            }
        }
        for &i in &selected {
            votes[i] = 0.;
        }
        let mut extra = strongest(&votes, limit - selected.len());
        if dense_blocks.is_some()
            && let Some(&first) = extra.first()
        {
            // The entire peak-rank bonus can account for a near tie.
            // Preserve those competing lexical leads before pricing the
            // tail. Narrow the margin as independent signals agree.
            let margin = 0.5 * (count as f64).ln() / (1 + agreement) as f64;
            let keep = extra.partition_point(|&i| votes[first] - votes[i] <= margin);
            selected.extend(extra.drain(..keep));
        }
        (selected, extra)
    }

    fn add_supplements(
        blocks: &mut Vec<usize>,
        extra: &[usize],
        peaks: &[i32],
        chunk_span: impl Fn(usize) -> Result<Range<usize>>,
    ) -> Result<()> {
        let mut covered = blocks
            .iter()
            .copied()
            .map(&chunk_span)
            .collect::<Result<Vec<_>>>()?;
        covered.sort_unstable_by_key(|r| r.start);
        let mut options = Vec::with_capacity(extra.len());
        let mut best = None;
        // Within the lexical shortlist, allow one additional neighborhood
        // with the highest positive vector peak per extra decoded byte.
        // Ties (including missing vector scores) retain vote order.
        for &id in extra {
            let span = chunk_span(id * BLOCK)?;
            let cost = additional_bytes(&span, &covered);
            if cost > 0 {
                let value = f64::from(peaks[id].max(0)) / cost as f64;
                if best.is_none_or(|(_, previous)| value > previous) {
                    best = Some((options.len(), value));
                }
            }
            options.push((id * BLOCK, span));
        }
        if let Some((index, _)) = best {
            covered.push(options[index].1.clone());
            covered.sort_unstable_by_key(|r| r.start);
        }
        // Revisit earlier votes too: the winning chunk can cover several.
        for (block, span) in options {
            if additional_bytes(&span, &covered) == 0 {
                blocks.push(block);
            }
        }
        Ok(())
    }

    fn candidates(
        &self,
        query: &str,
        vector: &[f32],
        size: usize,
        timing: &mut SearchTiming,
    ) -> Result<(Vec<usize>, PageReads, Vec<usize>)> {
        let count = rows(size);
        let mut peaks = vec![i32::MIN; super::blocks(self.archive.source_bytes())?];
        // Both layouts score independently of the lexical probe.
        // Release probe and vector buffers before allocating decoder jobs.
        let index = &self.archive.index;
        let n = peaks.len();
        let qzi = self.qzi.as_ref();
        let hierarchical = self.routes.as_ref().is_some_and(Routes::is_hierarchical);
        let mut lexical = LexicalTiming::default();
        let mut lexical_us = 0;
        let ((offsets, read), (votes, selected)) = std::thread::scope(|scope| -> Result<_> {
            let worker = std::thread::Builder::new()
                .spawn_scoped(scope, || {
                    let now = Instant::now();
                    let result = hints(index, qzi, n, query, hierarchical, &mut lexical);
                    lexical_us = now.elapsed().as_micros();
                    result
                })
                .map_err(io_at("archive lexical probe"))?;
            let now = Instant::now();
            let offsets = self.shortlist(vector, count, &mut peaks, timing);
            timing.vector_us = now.elapsed().as_micros();
            let wait = Instant::now();
            let hints = worker
                .join()
                .map_err(|_| Error::Invalid("lexical probe failed".into()))?;
            timing.lexical_join_us = wait.elapsed().as_micros();
            Ok((offsets?, hints?))
        })?;
        timing.lexical = lexical;
        timing.lexical_us = lexical_us;
        let mut blocks: Vec<_> = offsets.iter().map(|o| o / BLOCK * BLOCK).collect();
        // A clustered page may contain most of a discussion but omit
        // its introduction or conclusion across a source block boundary.
        // Reuse duplicate slots for at most two adjacent source blocks.
        if self.routes.is_some()
            && let Some(block) = blocks
                .chunk_by(|a, b| a == b)
                .find(|group| group.len() > DENSE / 2)
                .map(|group| group[0])
        {
            blocks.push(block.saturating_sub(BLOCK));
            if block + BLOCK < size {
                blocks.push(block + BLOCK);
            }
        }
        blocks.sort_unstable();
        blocks.dedup();
        let dense = hierarchical.then_some(blocks.as_slice());
        let (protected, extra) = Self::lexical_blocks(votes, selected, &peaks, dense);
        blocks.extend(protected.into_iter().map(|i| i * BLOCK));
        if hierarchical && extra.len() > 1 {
            Self::add_supplements(&mut blocks, &extra, &peaks, |block| {
                // Charge every chunk touched by verification, including
                // both context edges and the partial last block.
                let span = verification_span(neighborhood(block, size), size);
                Ok(self.archive.chunk(span.start)?.start..self.archive.chunk(span.end - 1)?.end)
            })?;
        } else {
            blocks.extend(extra.into_iter().map(|i| i * BLOCK));
        }
        blocks.sort_unstable();
        blocks.dedup();
        Ok((offsets, read, blocks))
    }

    fn neighborhoods(
        &self,
        blocks: &[usize],
        size: usize,
        timing: &mut SearchTiming,
    ) -> Result<(Vec<Vec<u8>>, Work)> {
        let mut required = Vec::new();
        for &block in blocks {
            required.extend(verification_span(neighborhood(block, size), size).step_by(BLOCK));
        }
        required.sort_unstable();
        required.dedup();
        let cached = |b: usize| self.edges.get(b / BLOCK).and_then(OnceLock::get);
        let total = required.len();
        required.retain(|&b| blocks.binary_search(&b).is_ok() || cached(b).is_none());
        timing.cached_edges = total - required.len();
        let (data, work) =
            super::decode::neighborhood(&self.archive, &required, &mut timing.decode)?;
        for (&offset, bytes) in required.iter().zip(&data) {
            if let Some(slot) = self.edges.get(offset / BLOCK) {
                slot.get_or_init(|| Edges {
                    prefix: bytes[..bytes.len().min(WIDTH + CONTEXT)].into(),
                    suffix: bytes[bytes.len().saturating_sub(CONTEXT)..].into(),
                });
            }
        }
        let get = |b| {
            required
                .binary_search(&b)
                .map(|i| data[i].as_slice())
                .map_err(|_| Error::Invalid("missing semantic block".into()))
        };
        let mut pages = Vec::with_capacity(blocks.len());
        for &block in blocks {
            let span = neighborhood(block, size);
            let mut page = Vec::with_capacity(span.len());
            if block > 0 {
                let b = block - BLOCK;
                page.extend_from_slice(if let Some(edge) = cached(b) {
                    &edge.suffix
                } else {
                    &get(b)?[BLOCK - CONTEXT..]
                });
            }
            page.extend_from_slice(get(block)?);
            let next = block + BLOCK;
            if next < size {
                page.extend_from_slice(if let Some(edge) = cached(next) {
                    &edge.prefix
                } else {
                    &get(next)?[..span.end - next]
                });
            }
            pages.push(page);
        }
        Ok((pages, work))
    }

    /// Retrieve an approximate top-k. Rerank only against verified QZT bytes.
    pub fn search(&self, query: &str, limit: usize) -> Result<SemanticSearch> {
        if !(1..=20).contains(&limit)
            || query.len() > super::MAX_QUERY
            || !query.chars().any(char::is_alphanumeric)
        {
            return Err(Error::Invalid(
                "expected a nonempty question of up to 4096 bytes and limit 1..20".into(),
            ));
        }
        let start = Instant::now();
        let mut timing = SearchTiming::default();
        let (q, lane) = timing::measure(timing::launch(), || {
            crate::store::embed_checked(self.model, &[query], TextKind::Query)
        })?;
        timing.embedding = lane;
        if q[0].iter().all(|v| *v == 0.) {
            return Err(Error::Embedding("question has no usable vector".into()));
        }
        let size = position(self.archive.source_bytes())?;
        let count = rows(size);
        let now = Instant::now();
        let (offsets, read, blocks) = self.candidates(query, &q[0], size, &mut timing)?;
        timing.candidates_us = now.elapsed().as_micros();
        let now = Instant::now();
        let (pages, work) = self.neighborhoods(&blocks, size, &mut timing)?;
        timing.neighborhood_us = now.elapsed().as_micros();
        let now = Instant::now();
        let ((hits, steps), lane) = timing::measure(timing::launch(), || {
            self.rerank(&blocks, &pages, &offsets, &q[0], query, limit)
        })?;
        let candidates = steps.documents;
        if let Some(lane) = lane {
            timing.rerank = Some(lane);
            timing.rank_steps = steps;
            timing.rerank_us = now.elapsed().as_micros();
            timing.total_us = start.elapsed().as_micros();
            writeln!(
                std::io::stderr().lock(),
                "{}",
                serde_json::json!({"semantic":timing,"work":work})
            )
            .map_err(io_at("semantic trace"))?;
        }
        Ok(SemanticSearch {
            catalog_blake3: self.archive.catalog_digest(),
            index_blake3: to_hex(&self.digest),
            embedder: self.model.info().name.clone(),
            qzi_root_blake3: self.qzi.as_ref().map(|h| to_hex(&h.root)),
            approximate: true,
            rows: count,
            candidates,
            vector_read_bytes: read.bytes,
            vector_pages: read.total,
            vector_pages_read: read.pages,
            vector_pages_considered: read.considered,
            routes_open_bytes: self.routes.as_ref().map_or(0, |r| r.open_bytes),
            routes_blake3: self.routes.as_ref().map(|r| to_hex(&r.pin)),
            hits,
            work,
        })
    }

    // Retrieve neighboring passages even if the strongest semantic signal
    // occurs later in the same discussion. Keep every dense candidate so
    // a paraphrase with no shared terms can still win.
    fn rerank(
        &self,
        blocks: &[usize],
        pages: &[Vec<u8>],
        dense: &[usize],
        q: &[f32],
        query: &str,
        limit: usize,
    ) -> Result<(Vec<SemanticHit>, RankSteps)> {
        let mut steps = RankSteps::default();
        let start = Instant::now();
        let sections = self
            .routes
            .as_ref()
            .map(|_| section_scores(query, blocks, pages, &self.section_words))
            .transpose()?;
        steps.sections_us = start.elapsed().as_micros();
        let start = Instant::now();
        let mut texts = Vec::new();
        let mut ranges = Vec::new();
        let mut spans = Vec::new();
        let mut relevance = Vec::new();
        let count = rows(position(self.archive.source_bytes())?);
        let mut shortlist = Vec::new();
        for (&block, bytes) in blocks.iter().zip(pages) {
            let base = block.saturating_sub(CONTEXT);
            for offset in passage_starts(block, count, bytes, dense, sections.as_deref()) {
                let at = offset - base;
                let is_dense = dense.binary_search(&offset).is_ok();
                let len = WIDTH.min(bytes.len() - at);
                let mid = (offset + len / 2).min(block + BLOCK - 1);
                // Keep every dense candidate, including paraphrases
                // that share no terms with the question.
                let support = sections
                    .as_ref()
                    .map_or(Some(0.), |scores| section_at(scores, mid));
                if !is_dense && support.is_none() {
                    continue;
                }
                let (trim, passage) = text(&bytes[at..at + len])?;
                // Empty padding would skew both IDF and length normalization.
                if passage.trim().is_empty() {
                    continue;
                }
                let start = (at + trim).saturating_sub(CONTEXT);
                let stop = (at + trim + passage.len() + CONTEXT).min(bytes.len());
                let (skip, body) = text(&bytes[start..stop])?;
                if is_dense {
                    shortlist.push(texts.len());
                }
                relevance.push(BM25_WEIGHT * support.unwrap_or(0.));
                texts.push(passage);
                if !self.passage_words.is_empty() {
                    spans.push(&self.passage_words[passage_slot(block, offset)]);
                }
                let line_start = offset == 0 || bytes[at - 1] == b'\n';
                ranges.push((base + start + skip, body, offset + trim, line_start));
            }
        }
        let words = tokenize(query).collect::<Vec<_>>();
        let mut lexical = vec![0.; texts.len()];
        let mut local = Bm25::neighborhood(query, &texts, &spans)?;
        for (i, score) in &mut local {
            lexical[*i] = *score;
            *score = *score * BM25_WEIGHT + relevance[*i];
            if ranges[*i].3 && subject(&words, texts[*i]) {
                *score += 0.45;
            }
            relevance[*i] = *score;
        }
        add_local_passages(&mut shortlist, local);
        let selected: Vec<_> = shortlist.iter().map(|&i| texts[i]).collect();
        let mut ranked = Vec::new();
        steps.passages_us = start.elapsed().as_micros();
        steps.documents = selected.len();
        let start = Instant::now();
        let vectors = documents(self.model, &selected)?;
        steps.documents_us = start.elapsed().as_micros();
        let overlap = Overlap::new(&words);
        for (i, vector) in shortlist.into_iter().zip(vectors) {
            let cosine = embed::cosine(q, &vector);
            if cosine > 0. {
                let score = f64::from(cosine) + relevance[i] + overlap.score(texts[i], ranges[i].3);
                ranked.push((i, score, cosine));
            }
        }
        ranked.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
        let mut hits = Vec::<SemanticHit>::new();
        for (i, score, cosine) in ranked {
            let (offset, body, passage, line_start) = ranges[i];
            let start = passage as u64;
            let span = start..start + texts[i].len() as u64;
            let opening = sections.is_some() && line_start;
            if hits.iter().any(|h| duplicate(h, &span, opening)) {
                continue;
            }
            hits.push(SemanticHit {
                offset: offset as u64,
                length: body.len(),
                blake3: blake3(body.as_bytes()),
                text: body.to_owned(),
                passage_offset: passage as u64,
                passage_length: texts[i].len(),
                cosine,
                bm25: lexical[i],
                score,
            });
            if hits.len() == limit {
                break;
            }
        }
        Ok((hits, steps))
    }
}

fn add_local_passages(shortlist: &mut Vec<usize>, mut local: Vec<(usize, f64)>) {
    local.sort_unstable_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
    shortlist.extend(local.into_iter().take(LOCAL).map(|(i, _)| i));
    shortlist.sort_unstable();
    shortlist.dedup();
}

#[test]
fn supplements_charge_only_new_chunks_and_revisit_earlier_votes() {
    // Two protected neighborhoods overlap. Block 2 is already covered.
    // Block 3 has a higher peak, but 5 adds only 20 bytes and covers 4.
    let spans = [0..30, 20..40, 10..40, 70..110, 40..60, 30..60];
    let mut blocks = vec![BLOCK, 0];
    SemanticIndex::add_supplements(&mut blocks, &[2, 3, 4, 5], &[0, 0, 0, 9, 4, 6], |b| {
        Ok(spans[b / BLOCK].clone())
    })
    .unwrap();
    assert_eq!(blocks, [BLOCK, 0, 2 * BLOCK, 4 * BLOCK, 5 * BLOCK]);
    assert_eq!(additional_bytes(&(10..90), &[0..30, 20..40, 60..80]), 30);

    let mut tied = Vec::new();
    SemanticIndex::add_supplements(&mut tied, &[3, 0], &[i32::MIN; 4], |b| {
        Ok(spans[b / BLOCK].clone())
    })
    .unwrap();
    assert_eq!(tied, [3 * BLOCK]);
}

#[test]
fn planned_verification_covers_both_edges_and_stops_at_eof() {
    let size = 5 * BLOCK + 13;
    let verified = |block| verification_span(neighborhood(block, size), size);
    assert_eq!(verified(0), 0..2 * BLOCK);
    assert_eq!(verified(2 * BLOCK), BLOCK..4 * BLOCK);
    assert_eq!(verified(5 * BLOCK), 4 * BLOCK..size);
}

#[test]
fn pruned_routes_preserve_disputed_evidence_and_bound_agreeing_hints() {
    let peaks = [0; 64];
    let votes = vec![1.; peaks.len()];
    let shared = vec![0, 1, 2, 3];
    let dense: Vec<_> = (0..DENSE - 2).map(|i| i * BLOCK).collect();
    let (protected, extra) =
        SemanticIndex::lexical_blocks(votes.clone(), shared.clone(), &peaks, Some(&dense));
    assert_eq!(protected, [18, 19, 20]);
    assert_eq!(extra, Vec::<usize>::new());
    let (protected, extra) =
        SemanticIndex::lexical_blocks(votes.clone(), vec![50, 51, 52, 53], &peaks, Some(&dense));
    assert_eq!(&protected[..4], [50, 51, 52, 53]);
    assert_eq!(protected[4..], (18..32).collect::<Vec<_>>());
    assert_eq!(extra, Vec::<usize>::new());
    let (protected, extra) = SemanticIndex::lexical_blocks(votes, shared, &peaks, None);
    assert_eq!(protected, [0, 1, 2, 3]);
    assert_eq!(extra, (4..LEXICAL_BLOCKS).collect::<Vec<_>>());
}

#[test]
fn agreement_narrows_the_protected_vote_margin_without_losing_the_leader() {
    let mut votes = vec![0.; 64];
    votes[1..5].copy_from_slice(&[5., 4., 3., 2.]);
    let peaks = [0; 64];
    let choose = |dense: &[usize]| {
        SemanticIndex::lexical_blocks(votes.clone(), vec![0], &peaks, Some(dense))
    };
    assert_eq!(choose(&[5 * BLOCK]), (vec![0, 1, 2, 3], vec![4]));
    assert_eq!(choose(&[0]), (vec![1, 2], vec![3, 4]));
}

// Context is for reading. In clustered search a separate line may
// supply new evidence even when its entire text is already quoted.
// Keep a new half-stride of evidence. For a short final passage,
// still require a majority of previously unscored bytes.
fn duplicate(hit: &SemanticHit, span: &Range<u64>, opening: bool) -> bool {
    if hit.offset > span.start || hit.offset + (hit.length as u64) < span.end {
        return false;
    }
    let end = hit.passage_offset + hit.passage_length as u64;
    let covered = end
        .min(span.end)
        .saturating_sub(hit.passage_offset.max(span.start));
    let length = span.end - span.start;
    !opening || length - covered < (length / 2 + 1).min((STEP / 2) as u64)
}

// Rank sections before building overlapping passages.
// Limit both the size of a section and the number of tiny fragments, even
// for arbitrary text without paragraph separators or with many blank lines.
fn section_scores(
    query: &str,
    blocks: &[usize],
    pages: &[Vec<u8>],
    cache: &[WordSpans],
) -> Result<Vec<(Range<usize>, f64)>> {
    let mut spans = Vec::new();
    let mut bodies = Vec::new();
    let mut words = Vec::new();
    for (&block, bytes) in blocks.iter().zip(pages) {
        let mut slot = block / BLOCK * SECTIONS_PER_BLOCK;
        let base = block.saturating_sub(CONTEXT);
        let mut start = block - base;
        let stop = bytes.len().min(start + BLOCK);
        let mut left = start.saturating_sub(WIDTH / 2);
        while start < stop {
            let cap = (start + 4 * WIDTH).min(stop);
            let from = (start + STEP).min(cap);
            let boundary = memchr::memmem::find(&bytes[from..cap], b"\n\n").map(|i| from + i + 2);
            let end = boundary.unwrap_or(cap);
            // Ownership stays disjoint. Score through an artificial cut so
            // it cannot split a term in both sections. At the block end,
            // even a passage starting on the last byte belongs here.
            let right = if end == stop {
                end + WIDTH
            } else if boundary.is_some() {
                end
            } else {
                end + WIDTH / 2
            };
            let (_, part) = text(&bytes[left..right.min(bytes.len())])?;
            if !part.trim().is_empty() {
                spans.push(base + start..base + end);
                bodies.push(part);
                // Block verification precedes every lookup. Bind each
                // slot to its source section, independent of query order.
                if !cache.is_empty() {
                    words.push(&cache[slot]);
                }
            }
            slot += 1;
            left = if boundary.is_some() {
                end
            } else {
                end.saturating_sub(WIDTH / 2)
            };
            start = end;
        }
    }
    let mut best = Bm25::neighborhood(query, &bodies, &words)?;
    best.truncate(LOCAL);
    best.sort_unstable_by_key(|(i, _)| *i);
    Ok(best
        .into_iter()
        .map(|(i, score)| (spans[i].clone(), score))
        .collect())
}

// The row covering the prefix can start in an unselected block. Include
// that prefix even when no grid row starts in this block.
fn strides(block: usize, count: usize, stop: usize) -> impl Iterator<Item = Range<usize>> {
    let first = (block + 1).next_multiple_of(STEP);
    let grid = (first..(block + BLOCK).min(count * STEP)).step_by(STEP);
    std::iter::once(block).chain(grid).map(move |offset| {
        offset
            ..(offset + 1)
                .next_multiple_of(STEP)
                .min(block + BLOCK)
                .min(stop)
    })
}

// Use the untrimmed start. UTF-8 trimming and line alignment are fixed
// by the verified bytes, independent of which other blocks were selected.
fn passage_slot(block: usize, offset: usize) -> usize {
    let stride = offset / STEP - block / STEP;
    let interior = offset != block && !offset.is_multiple_of(STEP);
    block / BLOCK * PASSAGES_PER_BLOCK + 2 * stride + usize::from(interior)
}

#[test]
fn passage_slots_are_unique_at_grid_block_and_line_cuts() {
    let size = 4 * BLOCK + 107;
    let mut slots = HashSet::new();
    for block in (0..size).step_by(BLOCK) {
        let base = block.saturating_sub(CONTEXT);
        let mut bytes = vec![b'a'; size.min(block + BLOCK + WIDTH + CONTEXT) - base];
        for i in (21..bytes.len()).step_by(103) {
            bytes[i] = b'\n';
        }
        for offset in passage_starts(block, rows(size), &bytes, &[], None) {
            let slot = passage_slot(block, offset);
            assert!(slot < (block / BLOCK + 1) * PASSAGES_PER_BLOCK);
            assert!(slots.insert(slot), "{block} {offset}");
        }
    }
}

fn passage_starts(
    block: usize,
    count: usize,
    bytes: &[u8],
    dense: &[usize],
    mut sections: Option<&[(Range<usize>, f64)]>,
) -> impl Iterator<Item = usize> {
    let base = block.saturating_sub(CONTEXT);
    strides(block, count, base + bytes.len())
        .filter(move |stride| {
            sections
                .as_mut()
                .is_none_or(|scores| can_score(scores, stride.clone()))
                || dense.binary_search(&stride.start).is_ok()
        })
        .flat_map(move |stride| {
            let offset = stride.start;
            let extra = aligned(&bytes[offset - base..], stride.len()).map(|n| offset + n);
            std::iter::once(offset).chain(extra)
        })
}

// Strides arrive in source order. Every passage midpoint is at least
// the stride start and strictly below end + WIDTH/2, even after clamping
// at a block boundary or EOF. Dense grid rows bypass this lexical filter.
fn can_score(sections: &mut &[(Range<usize>, f64)], stride: Range<usize>) -> bool {
    while sections.first().is_some_and(|(r, _)| r.end <= stride.start) {
        *sections = &sections[1..];
    }
    sections
        .first()
        .is_some_and(|(r, _)| r.start < stride.end + WIDTH / 2)
}

fn section_at(sections: &[(Range<usize>, f64)], position: usize) -> Option<f64> {
    let pos = sections.partition_point(|(range, _)| range.end <= position);
    let (range, score) = sections.get(pos)?;
    range.contains(&position).then_some(*score)
}

#[test]
fn filtered_starts_match_exhaustive_grid_at_block_cuts_and_eof() {
    for (block, size) in [
        (0, BLOCK + WIDTH),
        (BLOCK, 2 * BLOCK + WIDTH),
        (2 * BLOCK, 2 * BLOCK + 713),
    ] {
        let base = block.saturating_sub(CONTEXT);
        let mut bytes = vec![b'x'; size - base];
        for i in (7..bytes.len()).step_by(211) {
            bytes[i] = b'\n';
        }
        let dense = [block.next_multiple_of(STEP)];
        let sections = [(block + 91..block + 135, 1.), (size - WIDTH - 3..size, 2.)];
        let eligible = |offset: &usize| {
            let mid = (*offset + WIDTH.min(size - *offset) / 2).min(block + BLOCK - 1);
            dense.contains(offset) || section_at(&sections, mid).is_some()
        };
        let starts = |support| {
            passage_starts(block, rows(size), &bytes, &dense, support)
                .filter(eligible)
                .collect::<Vec<_>>()
        };
        assert_eq!(starts(Some(&sections)), starts(None));
    }
}

#[test]
fn stride_filter_covers_every_eligible_midpoint() {
    let cuts = [
        (STEP + WIDTH / 2 - 1..STEP + WIDTH / 2, 1.),
        (BLOCK - 1..BLOCK + 1, 1.),
    ];
    let mut sections = cuts.as_slice();
    assert!(can_score(&mut sections, 0..STEP));
    assert!(can_score(&mut sections, STEP..STEP * 2));
    assert!(!can_score(&mut sections, STEP * 2..STEP * 3));
    assert!(can_score(&mut sections, BLOCK - 1..BLOCK));
    assert!(can_score(&mut sections, BLOCK..BLOCK + 1));
    assert!(!can_score(&mut sections, BLOCK + 1..BLOCK + 2));
}

#[test]
fn section_scores_use_verified_source_coordinates() {
    let mut first = vec![b' '; CONTEXT];
    first.extend_from_slice("猫".repeat(150).as_bytes());
    first.extend_from_slice(b"\n\ncobalt sample");
    let second = "猫".repeat(700);
    let scores = section_scores(
        "cobalt",
        &[BLOCK, 3 * BLOCK],
        &[first, second.as_bytes().to_vec()],
        &[],
    )
    .unwrap();
    assert_eq!(scores.len(), 1);
    assert_eq!(scores[0].0, BLOCK + 452..BLOCK + 465);
    assert_eq!(section_at(&scores, BLOCK + 451), None);
    assert!(section_at(&scores, BLOCK + 452).is_some());
    assert_eq!(section_at(&scores, BLOCK + 465), None);
}

#[test]
fn section_positions_follow_source_blocks_across_queries() {
    let first = "cobalt δέλτα\n\n".repeat(5000).into_bytes();
    let second = "風見鶏 rose\n\n".repeat(6000).into_bytes();
    let cache: Vec<_> = (0..2 * SECTIONS_PER_BLOCK)
        .map(|_| OnceLock::new())
        .collect();
    let pages = [first, second];
    section_scores("cobalt", &[0, BLOCK], &pages, &cache).unwrap();
    for query in ["風見鶏", "ROSE"] {
        let score = |slots| section_scores(query, &[BLOCK], &pages[1..], slots).unwrap();
        let fresh = score(&[]);
        assert_ne!(fresh, [] as [(Range<usize>, f64); 0]);
        assert_eq!(score(&cache), fresh);
    }
}
#[test]
fn lexical_evidence_survives_section_and_block_cuts() {
    for cut in [4 * WIDTH, BLOCK] {
        let mut raw = vec![b' '; BLOCK + WIDTH + CONTEXT];
        raw[cut - 3..cut + 3].copy_from_slice(b"cobalt");
        let scores = section_scores("cobalt", &[0], &[raw], &[]).unwrap();
        assert!(section_at(&scores, cut - 1).is_some(), "before {cut}");
        if cut < BLOCK {
            assert!(section_at(&scores, cut).is_some(), "after {cut}");
        }
    }
    let mut next = vec![b' '; CONTEXT + BLOCK];
    next[CONTEXT - 3..CONTEXT + 3].copy_from_slice(b"cobalt");
    let scores = section_scores("cobalt", &[BLOCK], &[next], &[]).unwrap();
    assert!(section_at(&scores, BLOCK).is_some());
}

const MARKERS: [&str; 2] = ["'''", "**"];

// Strong emphasis at a line start often names the subject. Check whole
// tokens in verified text. A bitmap collision earns no bonus.
fn subject(query: &[String], text: &str) -> bool {
    MARKERS.into_iter().any(|marker| {
        let Some((name, _)) = text
            .strip_prefix(marker)
            .and_then(|rest| rest.split_once(marker))
        else {
            return false;
        };
        if name.len() < 3 || name.contains(['\r', '\n']) {
            return false;
        }
        let terms = tokenize(name).collect::<Vec<_>>();
        !terms.is_empty() && query.windows(terms.len()).any(|w| w == terms)
    })
}

#[test]
fn subject_requires_a_complete_ordered_phrase() {
    let query = tokenize("When did the amber project start?").collect::<Vec<_>>();
    assert!(subject(&query, "**Amber Project** started in May."));
    assert!(subject(&query, "'''Amber Project''' started in May."));
    for other in [
        "**Project Amber**",
        "**Amber Project Two**",
        "**Amber\nProject**",
        "**Amber",
    ] {
        assert!(!subject(&query, other));
    }
}

fn matches(
    index: &super::Index,
    qzi: Option<&Hints>,
    shared: &pages::QueryPages,
    count: usize,
    term: &str,
    timing: &mut LexicalTiming,
) -> Result<Vec<usize>> {
    // Four-byte signatures and collision-free trigrams have different
    // false positives. Intersect them at the owning start block. Three
    // ASCII bytes can only use QZI, long and two-scalar terms only bitmap.
    let start = Instant::now();
    let possible = qzi
        .filter(|_| term.len() <= 256 && term.chars().nth(2).is_some())
        .map(|h| h.blocks(term))
        .transpose()?;
    timing.qzi_sum_ns += start.elapsed().as_nanos();
    if possible.as_ref().is_some_and(Vec::is_empty) {
        return Ok(Vec::new());
    }
    let start = Instant::now();
    let matching = if term.len() < 4 {
        let Some(ids) = possible else {
            // A single three-byte character is too short for either index.
            return Ok(Vec::new());
        };
        ids
    } else {
        let needle = super::Needle::new(index, term)?;
        let mut probe = index.probe(&needle.keys);
        let mut matching = Vec::new();
        let mut read = 0;
        for base in (0..count).step_by(super::STRIPE) {
            let end = (base + super::STRIPE).min(count);
            if let Some(ids) = &possible {
                let stripe =
                    &ids[ids.partition_point(|&id| id < base)..ids.partition_point(|&id| id < end)];
                if !stripe.is_empty() {
                    let bits = probe.intersect(base, &mut read, Some(stripe), Some(shared))?;
                    matching.extend(stripe.iter().copied().filter(|id| {
                        let i = id - base;
                        bits[i / 8] & (1 << (i % 8)) != 0
                    }));
                }
            } else {
                let bits = probe.intersect(base, &mut read, None, Some(shared))?;
                matching.extend(
                    (0..end - base)
                        .filter(|i| bits[i / 8] & (1 << (i % 8)) != 0)
                        .map(|i| base + i),
                );
            }
        }
        matching
    };
    timing.bitmap_sum_ns += start.elapsed().as_nanos();
    Ok(if matching.len() > count.div_ceil(2) {
        Vec::new()
    } else {
        matching
    })
}

fn vote(votes: &mut [f64], matching: &[usize], combine: fn(f64, f64) -> f64) {
    if !matching.is_empty() {
        let weight = ((votes.len() + 1) as f64 / matching.len() as f64).ln();
        for &row in matching {
            votes[row] = combine(votes[row], weight);
        }
    }
}

// Probe marked subjects before decoding so the article introducing a
// name can compete with the many blocks merely mentioning it. Include
// title-cased phrases, contiguous names and numeric subjects.
fn subjects(words: &[&str]) -> Vec<String> {
    let mut names = Vec::new();
    for run in
        words.split(|w| !w.starts_with(char::is_uppercase) && !w.starts_with(char::is_numeric))
    {
        if !run.is_empty() {
            names.push(run.join(" "));
        }
    }
    for width in 1..=2 {
        for part in words.windows(width) {
            let term = part.join(" ");
            let mut chars = term.chars();
            if let Some(first) = chars.next() {
                names.push(format!("{}{}", first.to_uppercase(), chars.as_str()));
            }
        }
    }
    names.retain(|name| (3..=96).contains(&name.len()));
    // Short numeric subjects would otherwise be displaced by generated
    // two-word titles on longer queries.
    names.sort_unstable_by(|a, b| {
        let priority = |name: &str| (name.bytes().all(|c| c.is_ascii_digit()), name.len());
        priority(b).cmp(&priority(a)).then(a.cmp(b))
    });
    names.dedup();
    names.truncate(24);
    names
}

#[test]
fn rare_numeric_subject_survives_a_crowded_probe_budget() {
    let words = "Which assembly approved draft 317 before another meeting about regional funding proposals began last spring"
        .split_whitespace()
        .collect::<Vec<_>>();
    let names = subjects(&words);
    assert_eq!(names.len(), 24);
    assert!(names.iter().any(|name| name == "317"));

    let mut marked = [0.; 8];
    vote(&mut marked, &[0, 1, 2], f64::max);
    vote(&mut marked, &[0, 3, 4], f64::max);
    vote(&mut marked, &[5], f64::max);
    assert_eq!(strongest(&marked, 1), [5]);
}

// After coarse pruning use exact separators to recover distinctive
// names and identifiers. Single-level search keeps space-normalized
// pairs for recall across variants such as hyphenated technical terms.
fn probe_words(query: &str, hierarchical: bool) -> (Vec<&str>, Vec<String>) {
    let mut words = Vec::new();
    let mut pairs = Vec::new();
    let mut previous: Option<Range<usize>> = None;
    let mut start = 0;
    for (end, separator) in query
        .match_indices(|c: char| !c.is_alphanumeric())
        .chain(std::iter::once((query.len(), "")))
    {
        if start < end {
            if let Some(prev) = previous {
                pairs.push(if hierarchical {
                    query[prev.start..end].to_owned()
                } else {
                    format!("{} {}", &query[prev], &query[start..end])
                });
            }
            words.push(&query[start..end]);
            previous = Some(start..end);
        }
        start = end + separator.len();
    }
    (words, pairs)
}

#[test]
fn literal_pairs_preserve_internal_separators() {
    let query = " ‘Workers’ Union’ alpha_beta-東京?";
    let (words, pairs) = probe_words(query, true);
    assert_eq!(words, ["Workers", "Union", "alpha", "beta", "東京"]);
    assert_eq!(
        pairs,
        ["Workers’ Union", "Union’ alpha", "alpha_beta", "beta-東京"]
    );
    let (flat_words, flat_pairs) = probe_words(query, false);
    assert_eq!(flat_words, words);
    assert_eq!(
        flat_pairs,
        ["Workers Union", "Union alpha", "alpha beta", "beta 東京"]
    );
}

// Keep only numeric diagnostics. The term text never enters the trace.
fn probe_terms(
    index: &super::Index,
    qzi: Option<&Hints>,
    count: usize,
    terms: &[String],
    lists: &mut [Vec<usize>],
    timing: &mut LexicalTiming,
) -> Result<()> {
    if terms.is_empty() {
        return Ok(());
    }
    let buckets = qzi.map(Hints::batch).transpose()?;
    let bitmap = index.query_pages();
    // Large indexes issue many independent, sparse reads. Use spare
    // cores beyond the four vector lanes to overlap those waits. On
    // small tables a late-starting worker can outlive the term queue.
    let cores = std::thread::available_parallelism().map_or(1, std::num::NonZero::get);
    let limit = if count <= 256 {
        2
    } else {
        cores.saturating_sub(4).clamp(4, 8)
    };
    let lanes = cores.min(terms.len().div_ceil(8)).min(limit);
    let jobs = std::sync::Mutex::new(terms.iter().zip(lists));
    let launch = timing::launch();
    let probe = || {
        timing::measure(launch, || {
            let begin = Instant::now();
            let mut stats = LexicalTiming::default();
            let mut wait = std::time::Duration::ZERO;
            loop {
                let now = Instant::now();
                let job = jobs
                    .lock()
                    .map_err(|_| Error::Invalid("lexical probe failed".into()))?
                    .next();
                wait += now.elapsed();
                let Some((term, list)) = job else {
                    stats.slowest_worker_us = begin.elapsed().as_micros();
                    stats.queue_sum_us = wait.as_micros();
                    return Ok(stats);
                };
                *list = matches(index, qzi, &bitmap, count, term, &mut stats)?;
            }
        })
    };
    std::thread::scope(|scope| -> Result<()> {
        let mut workers = Vec::new();
        for _ in 1..lanes {
            workers.push(
                std::thread::Builder::new()
                    .spawn_scoped(scope, probe)
                    .map_err(io_at("archive lexical probe"))?,
            );
        }
        let (stats, lane) = probe()?;
        *timing = stats;
        timing.lanes.extend(lane);
        for worker in workers {
            let (t, lane) = worker
                .join()
                .map_err(|_| Error::Invalid("lexical probe failed".into()))??;
            timing.lanes.extend(lane);
            timing.qzi_sum_ns += t.qzi_sum_ns;
            timing.bitmap_sum_ns += t.bitmap_sum_ns;
            timing.queue_sum_us += t.queue_sum_us;
            timing.slowest_worker_us = timing.slowest_worker_us.max(t.slowest_worker_us);
        }
        Ok(())
    })?;
    if let Some(buckets) = buckets {
        timing.qzi = buckets.stats();
    }
    timing.bitmap = bitmap.stats();
    timing.workers = lanes;
    timing.terms = terms.len();
    Ok(())
}

// Keep single-word hints even if an incidental phrase dominates.
fn hints(
    index: &super::Index,
    qzi: Option<&Hints>,
    count: usize,
    query: &str,
    hierarchical: bool,
    timing: &mut LexicalTiming,
) -> Result<(Vec<f64>, Vec<usize>)> {
    let (words, word_pairs) = probe_words(query, hierarchical);
    let phrases = |mut terms: Vec<String>, min_bytes| {
        terms.retain(|s| s.len() >= min_bytes);
        terms.sort_unstable_by(|a, b| b.len().cmp(&a.len()).then(a.cmp(b)));
        terms.dedup();
        terms.truncate(16);
        terms
    };
    let mut terms = phrases(
        words.iter().map(ToString::to_string).collect(),
        if qzi.is_some() { 3 } else { 4 },
    );
    if qzi.is_some() {
        // A CJK name can run directly into a question ending.
        let chars: Vec<_> = query.chars().collect();
        terms.extend(
            chars
                .windows(3)
                .filter(|w| w.iter().all(|&c| crate::lexical::cjk(c)))
                .take(16)
                .map(|triple| triple.iter().collect::<String>()),
        );
    }
    let titles = terms.len();
    if qzi.is_some() {
        for name in subjects(&words) {
            for marker in MARKERS {
                terms.push(format!("{marker}{name}{marker}"));
            }
        }
    }
    let pairs = terms.len();
    terms.extend(phrases(word_pairs, 7));

    // These reads are independent of the vector layout. At most 96 lists
    // of half the block count survive. Reduce in the original order to
    // preserve floating-point scores, title priority and tie breaking.
    let mut lists = vec![Vec::new(); terms.len()];
    probe_terms(index, qzi, count, &terms, &mut lists, timing)?;
    timing.qzi_version = qzi.map(|h| h.version);
    let mut votes = vec![0.; count];
    for list in &lists[..titles] {
        vote(&mut votes, list, std::ops::Add::add);
    }
    let mut selected = Vec::new();
    if titles < pairs {
        let mut marked = vec![0.; count];
        // A block containing many incidental marked words should not
        // crowd out a rare name. Reserve the subject slots using the most
        // specific single match, with the rest of the query as context.
        for list in &lists[titles..pairs] {
            vote(&mut marked, list, f64::max);
        }
        for (vote, title) in votes.iter_mut().zip(&mut marked) {
            *vote += *title;
            if *title > 0. {
                *title += 0.25 * *vote;
            }
        }
        selected = strongest(&marked, 4);
    }
    for &i in &selected {
        votes[i] = 0.;
    }
    selected.extend(strongest(&votes, 4));
    for list in &lists[pairs..] {
        vote(&mut votes, list, std::ops::Add::add);
    }
    Ok((votes, selected))
}

fn strongest(votes: &[f64], limit: usize) -> Vec<usize> {
    let mut order: Vec<_> = (0..votes.len()).filter(|&i| votes[i] > 0.).collect();
    order.sort_unstable_by(|&a, &b| votes[b].total_cmp(&votes[a]).then(a.cmp(&b)));
    order.truncate(limit);
    order
}

// Keep the exact dense row and try a second start inside its stride.
// Prefer the start of a long line so the subject stays with its explanation.
fn aligned(bytes: &[u8], stride: usize) -> Option<usize> {
    let mut start = 0;
    let mut best = (0, 0);
    let sample = &bytes[..bytes.len().min(stride + WIDTH)];
    for line in sample.split(|&b| b == b'\n') {
        if start >= stride {
            break;
        }
        if start > 0 && line.len() > best.0 {
            best = (line.len(), start);
        }
        start += line.len() + 1;
    }
    if best.0 >= 64 {
        Some(best.1)
    } else {
        (stride == STEP && bytes.len() > WIDTH).then_some(STEP / 2)
    }
}

// Only query terms can earn overlap credit. Keep the position of every
// token, including rejected words, for adjacency and the opening bonus.
struct Overlap<'a> {
    words: HashSet<&'a str>,
    pairs: HashSet<(&'a str, &'a str)>,
    filter: WordFilter,
}

impl<'a> Overlap<'a> {
    fn new(query: &'a [String]) -> Self {
        let pairs = query
            .windows(2)
            .filter(|t| t[0].len() + t[1].len() >= 6)
            .map(|t| (t[0].as_str(), t[1].as_str()))
            .collect();
        Self {
            words: query.iter().map(String::as_str).collect(),
            pairs,
            filter: WordFilter::new(query.iter().map(String::as_str)),
        }
    }

    fn score(&self, passage: &str, line_start: bool) -> f64 {
        let mut terms = HashSet::new();
        let mut pairs = HashSet::new();
        let mut previous = None;
        let mut position = 0;
        let mut subject = false;
        visit_words(passage, |start, end, key| {
            position += 1;
            let last = previous.take();
            if !self.filter.allows(key) {
                return;
            }
            let folded = passage[start..end].to_lowercase();
            if let Some(&word) = self.words.get(folded.as_str()) {
                if word.len() >= 3 {
                    terms.insert(word);
                    subject |= line_start && position <= 4;
                }
                if let Some(prev) = last
                    && self.pairs.contains(&(prev, word))
                {
                    pairs.insert((prev, word));
                }
                previous = Some(word);
            }
        });
        0.05 * terms.len() as f64 + 0.11 * pairs.len() as f64 + if subject { 0.22 } else { 0. }
    }
}

#[test]
fn overlap_preserves_distinct_pairs_and_opening_positions() {
    let query = tokenize("river of tea river of tea 車庫 kelvin İ").collect::<Vec<_>>();
    let scorer = Overlap::new(&query);
    for text in [
        "River of tea river of tea",
        "other unrelated text RIVER",
        "one two three four river",
        "river unrelated of",
        "river radar of",
        "車庫 \u{212A}elvin İ",
        "İ 車庫",
        "",
    ] {
        let words = tokenize(text).collect::<Vec<_>>();
        let terms: HashSet<_> = query
            .iter()
            .filter(|s| s.len() >= 3 && words.contains(s))
            .collect();
        let pairs: HashSet<_> = query
            .windows(2)
            .filter(|p| p[0].len() + p[1].len() >= 6 && words.windows(2).any(|w| w == *p))
            .collect();
        for opening in [false, true] {
            let subject = opening && words.iter().take(4).any(|w| terms.contains(w));
            let expected = 0.05 * terms.len() as f64
                + 0.11 * pairs.len() as f64
                + if subject { 0.22 } else { 0. };
            assert_eq!(scorer.score(text, opening).to_bits(), expected.to_bits());
        }
    }
}
