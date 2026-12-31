//! Immutable, file-backed literal and semantic search over one large UTF-8 stream.
//! Offsets are relative to that stream. A streaming QZT has no Document
//! Index, so these offsets are never presented as document `EvidenceRef` values.
use super::{Error, INDEX_FILE, Publication, QZT_FILE, Result, check_hash, io_at, read_catalog};
use crate::{
    Status,
    evidence::{blake3, to_hex},
};
mod decode;
mod index;
mod pages;
mod qzi;
pub(super) mod recovery;
mod semantic;
use decode::{Prefetch, Reads};
use index::Index;
pub use qzi::QziReceipt;
use qzt::{QztFileReader, QztFileWriter};
pub(super) use semantic::text as text_window;
pub use semantic::{RouteReceipt, SemanticHit, SemanticIndex, SemanticReceipt, SemanticSearch};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File},
    io::{Read, Write},
    path::Path,
};
use tempfile::NamedTempFile;

pub(super) const INDEX: &str = "blocks.bin";
const MAX_BYTES: u64 = 2 << 30;
const BLOCK: usize = 64 << 10;
const STRIPE: usize = 4096;
const MAX_QUERY: usize = 4096;
const MAX_BATCH: usize = u64::BITS as usize;
const MAX_CANDIDATES: usize = 256;
const MAX_RANGE: usize = 1 << 20;

#[cfg(unix)]
type Source = File;
#[cfg(windows)]
type Source = std::sync::Mutex<File>;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    format: String,
    bytes: u64,
    #[serde(with = "crate::evidence::hex16")]
    container_id: [u8; 16],
    #[serde(with = "crate::evidence::hex32")]
    footer: [u8; 32],
    #[serde(with = "crate::evidence::hex32")]
    hashes: [u8; 32],
}

/// An open snapshot. Only index and QZT metadata stay resident.
pub struct Archive {
    source: QztFileReader<Source>,
    worker_limit: usize,

    index: Index,
    manifest: Manifest,
    digest: [u8; 32],
}

/// Exact logical byte range, relative to this result's pinned archive.
#[derive(Debug, Serialize)]
pub struct Match {
    pub offset: u64,
    pub length: usize,
    #[serde(with = "crate::evidence::hex32")]
    pub blake3: [u8; 32],
}

/// Chunk payload work, excluding QZT metadata and the search index.
#[derive(Debug, Default, Serialize)]
pub struct Work {
    pub decoded_bytes: u64,
    pub compressed_bytes: u64,
    pub decoded_chunks: u64,
}

impl Work {
    fn record(&mut self, metrics: qzt::RangeReadMetrics) {
        self.decoded_bytes += metrics.decoded_bytes;
        self.compressed_bytes += metrics.compressed_bytes;
        self.decoded_chunks += metrics.decoded_chunks;
    }
}

// The index and the exact matcher always refer to the same input slot.
struct Needle<'a> {
    keys: Vec<usize>,
    finder: memchr::memmem::Finder<'a>,
    digest: [u8; 32],
}

impl<'a> Needle<'a> {
    fn new(index: &Index, query: &'a str) -> Result<Self> {
        if !(4..=MAX_QUERY).contains(&query.len()) {
            return Err(Error::Invalid("expected 4..4096 query bytes".into()));
        }
        // A subset of necessary keys is sufficient to reject a block.
        let mut keys: Vec<_> = query
            .as_bytes()
            .windows(4)
            .step_by((query.len() - 3).div_ceil(32))
            .map(|gram| index.columns.slot(gram))
            .collect();
        keys.sort_unstable();
        keys.dedup();
        Ok(Self {
            keys,
            finder: memchr::memmem::Finder::new(query.as_bytes()),
            digest: blake3(query.as_bytes()),
        })
    }
}

/// A forward-only window for one search. The end of a QZT chunk can
/// extend past the last verified logical block. Never search that tail
/// until the covering block has passed its own catalog hash check.
#[derive(Default)]
struct Window {
    start: usize,
    verified: usize,
    bytes: Vec<u8>,
    work: Work,
}

impl Window {
    fn cover(&mut self, reads: &mut Reads<'_>, offset: usize, end: usize) -> Result<()> {
        if self.verified >= end {
            return Ok(());
        }
        // Imported QZT chunks can span many blocks. Move the remaining
        // bytes only when extending the window, not once per candidate.
        if self.start + self.bytes.len() < end && offset > self.start {
            self.bytes
                .drain(..(offset - self.start).min(self.bytes.len()));
            self.start = offset;
        }
        while self.start + self.bytes.len() < end {
            let (skip, report) = reads.next(self.start + self.bytes.len(), end)?;
            self.work.record(report.metrics);
            if self.bytes.is_empty() && skip == 0 {
                self.bytes = report.bytes;
            } else {
                self.bytes.extend_from_slice(&report.bytes[skip..]);
            }
        }
        let from = self.verified.max(self.start);
        reads
            .archive
            .check_blocks(from, &self.bytes[from - self.start..end - self.start])?;
        self.verified = end;
        Ok(())
    }

    fn candidate(&mut self, reads: &mut Reads<'_>, offset: usize, query: &[u8]) -> Result<&[u8]> {
        let size = position(reads.archive.source_bytes())?;
        let end = (offset + BLOCK).min(size);
        self.cover(reads, offset, end)?;
        let tail = end - self.start;
        // A crossing match must start in the final query.len() - 1 bytes.
        // Prove that it cannot start there before skipping the next block.
        if end < size
            && memchr::memchr(query[0], &self.bytes[tail + 1 - query.len()..tail]).is_some()
        {
            self.cover(reads, offset, (end + BLOCK).min(size))?;
            return Ok(
                &self.bytes[offset - self.start..(end + query.len() - 1).min(size) - self.start]
            );
        }
        Ok(&self.bytes[offset - self.start..tail])
    }
}

/// A bounded search retains its matches, including when no matches are found.
pub type Search = SearchReport<Vec<Match>>;

/// Bounded search returns a vector of matches. Streaming search returns their count.
#[derive(Debug, Serialize)]
#[serde(rename = "Search")]
pub struct SearchReport<Hits> {
    pub catalog_blake3: String,
    pub status: Status,
    pub hits: Hits,
    pub stop_reason: Option<&'static str>,
    pub blocks_checked: usize,
    /// Index metadata loaded once per open archive.
    pub index_open_bytes: usize,
    /// Index pages read for this query, excluding metadata.
    pub index_query_bytes: usize,
    pub work: Work,
}

pub(super) fn position(n: u64) -> Result<usize> {
    usize::try_from(n).map_err(|_| Error::Invalid("archive position exceeds address space".into()))
}

fn blocks(bytes: u64) -> Result<usize> {
    if !(1..=MAX_BYTES).contains(&bytes) {
        return Err(Error::Invalid("archive expects 1 byte to 2 GiB".into()));
    }
    position(bytes.div_ceil(BLOCK as u64))
}

fn regular(path: &Path) -> Result<(File, u64)> {
    if !fs::symlink_metadata(path).map_err(io_at(path))?.is_file() {
        return Err(Error::Invalid(format!(
            "expected regular file: {}",
            path.display()
        )));
    }
    let f = File::open(path).map_err(io_at(path))?;
    let size = f.metadata().map_err(io_at(path))?.len();
    Ok((f, size))
}

fn index_stream(
    mut input: impl Read,
    size: u64,
    index: &mut File,
    mut accept: impl FnMut(&[u8]) -> qzt::Result<()>,
) -> Result<[u8; 32]> {
    let count = blocks(size)?;
    let mut hashes = Vec::with_capacity(count * 32);
    // Replay the training prefix from RAM so the input stays single-pass.
    let mut prefix = vec![0; position(size)?.min(4 << 20)];
    input
        .read_exact(&mut prefix)
        .map_err(io_at("archive input"))?;
    let mut pages = index::Columns::train(&prefix);
    let columns = index::Columns::from_table(&pages)?;
    let mut input = prefix.as_slice().chain(input);
    let mut buf = vec![0; BLOCK + MAX_QUERY - 1];
    let mut remaining = position(size)?;
    let mut carried = 0;
    for base in (0..count).step_by(STRIPE) {
        let rows = (count - base).min(STRIPE);
        let width = rows.div_ceil(8);
        let mut bitmap = vec![0u8; index::COLUMNS * width];
        for row in 0..rows {
            let n = remaining.min(buf.len());
            input
                .read_exact(&mut buf[carried..n])
                .map_err(io_at("archive input"))?;
            let take = n.min(BLOCK);
            accept(&buf[..take])?;
            hashes.extend(blake3(&buf[..take]));
            columns.insert(&mut bitmap, row, &buf[..n]);
            buf.copy_within(take..n, 0);
            carried = n - take;
            remaining -= take;
        }
        index::write_stripe(index, &bitmap, width, &mut pages)?;
    }
    if input.read(&mut [0]).map_err(io_at("archive input"))? != 0 {
        return Err(Error::Invalid("input grew while archiving".into()));
    }
    hashes.extend(pages);
    index.write_all(&hashes).map_err(io_at(INDEX))?;
    Ok(blake3(&hashes))
}

impl Archive {
    /// Stream one stable local file into a fresh directory, publishing the catalog last.
    pub fn build(input: &Path, dir: &Path) -> Result<Self> {
        Self::build_with_digest(input, dir).map(|(archive, _)| archive)
    }

    /// Also return the whole-file QZT digest checked under the publication lock.
    pub fn build_with_digest(input: &Path, dir: &Path) -> Result<(Self, [u8; 32])> {
        Self::build_chunked(input, dir, BLOCK, 0)
    }

    /// Trade more encoding time and wider literal reads for better compression
    /// than the default layout. The catalog and derived indexes need fresh pins.
    pub fn build_compact(input: &Path, dir: &Path) -> Result<(Self, [u8; 32])> {
        Self::build_chunked(input, dir, 8 * BLOCK, 10)
    }

    fn build_chunked(
        input: &Path,
        dir: &Path,
        target: usize,
        zstd_level: i32,
    ) -> Result<(Self, [u8; 32])> {
        let (mut file, bytes) = regular(input)?;
        blocks(bytes)?;
        let mut tx = Publication::new(dir, true)?;
        let mut qzt = NamedTempFile::new_in(dir).map_err(io_at(dir))?;
        let mut index = NamedTempFile::new_in(dir).map_err(io_at(dir))?;
        let options = qzt::WriterOptions {
            chunker: qzt::ChunkerOptions {
                target_chunk_size: target,
                max_chunk_size: target * 2,
            },
            zstd_level,
        };
        let mut writer = QztFileWriter::new(qzt.as_file_mut(), options)?;
        let hashes = index_stream(&mut file, bytes, index.as_file_mut(), |buf| {
            writer.push(buf)
        })?;
        writer.finish()?;
        let expected = recovery::digest(qzt.as_file())?;
        tx.publish(QZT_FILE, qzt, false)?;
        Self::publish(tx, index, bytes, hashes, expected)
    }

    fn publish(
        mut tx: Publication<'_>,
        index: NamedTempFile,
        bytes: u64,
        hashes: [u8; 32],
        expected: [u8; 32],
    ) -> Result<(Self, [u8; 32])> {
        let dir = tx.dir;
        tx.publish(INDEX, index, false)?;
        let source = Self::source(&dir.join(QZT_FILE))?;
        let manifest = Manifest {
            format: index::FORMAT.into(),
            bytes,
            container_id: source.info().container_id,
            footer: source.footer_checksum()?.value,
            hashes,
        };
        let raw = serde_json::to_vec(&manifest)?;
        let archive = Self::from_manifest(dir, manifest, blake3(&raw))?;
        recovery::check_file(&regular(&dir.join(QZT_FILE))?.0, expected)?;
        tx.write(INDEX_FILE, &raw, false)?;
        Ok((archive, expected))
    }

    /// Validate the catalog and index digest table without reading payloads.
    pub fn open(dir: &Path, pin: Option<[u8; 32]>) -> Result<Self> {
        let raw = read_catalog(dir, pin)?;
        Self::from_manifest(dir, serde_json::from_slice(&raw)?, blake3(&raw))
    }

    fn source(path: &Path) -> Result<QztFileReader<Source>> {
        let (file, size) = regular(path)?;
        Self::reader(file, size)
    }

    fn reader(file: File, size: u64) -> Result<QztFileReader<Source>> {
        // QZT pre.9's standard writer can emit up to 16 MiB per chunk.
        let limits = qzt::ResourceLimits {
            max_uncompressed_chunk_size: 16 << 20,
            max_compressed_chunk_size: 18 << 20,
            ..Default::default()
        };
        Ok(QztFileReader::open_read_at_with_limits(
            Source::from(file),
            size,
            limits,
        )?)
    }

    fn checked_source(file: File, size: u64, manifest: &Manifest) -> Result<QztFileReader<Source>> {
        let source = Self::reader(file, size)?;
        if source.info().container_id != manifest.container_id
            || source.info().original_size != manifest.bytes
            || source.footer_checksum()?.value != manifest.footer
        {
            return Err(Error::Invalid("archive identity mismatch".into()));
        }
        Ok(source)
    }

    fn from_manifest(dir: &Path, manifest: Manifest, digest: [u8; 32]) -> Result<Self> {
        let (file, size) = regular(&dir.join(QZT_FILE))?;
        Self::from_source(dir, manifest, digest, file, size)
    }

    fn from_source(
        dir: &Path,
        manifest: Manifest,
        digest: [u8; 32],
        file: File,
        size: u64,
    ) -> Result<Self> {
        let count = blocks(manifest.bytes)?;
        let source = Self::checked_source(file, size, &manifest)?;
        let peak = source
            .skeleton_details()
            .chunk_entries
            .iter()
            .map(|c| c.compressed_size + 2 * c.uncompressed_size)
            .max()
            .ok_or_else(|| Error::Invalid("missing archive chunks".into()))?;
        let index = Index::open(dir, count, &manifest.format, manifest.hashes)?;
        Ok(Self {
            source,
            worker_limit: decode::worker_limit(position(peak)?),
            index,
            manifest,
            digest,
        })
    }

    pub fn catalog_digest(&self) -> String {
        to_hex(&self.digest)
    }
    pub(super) fn pin(&self) -> [u8; 32] {
        self.digest
    }
    pub(super) fn block_identity(&self) -> [u8; 32] {
        // Exclude page sizes and compressed frame hashes. A new index
        // encoding must not turn identical source bytes into a conflict.
        blake3(self.index.hashes.as_flattened())
    }
    pub fn source_bytes(&self) -> u64 {
        self.manifest.bytes
    }

    /// Restore exact bytes, checking touched blocks against the catalog.
    /// Byte offsets may split a Unicode scalar.
    pub fn read(&self, offset: u64, length: usize) -> Result<(Vec<u8>, Work)> {
        if !(1..=MAX_RANGE).contains(&length)
            || offset
                .checked_add(length as u64)
                .is_none_or(|end| end > self.manifest.bytes)
        {
            return Err(Error::Invalid(
                "range must be within source and 1..1048576 bytes".into(),
            ));
        }
        let pos = position(offset)?;
        let start = pos / BLOCK * BLOCK;
        let end = (pos + length)
            .next_multiple_of(BLOCK)
            .min(position(self.manifest.bytes)?);
        let report = self
            .source
            .read_range_with_metrics(start as u64, (end - start) as u64)?;
        self.check_blocks(start, &report.bytes)?;
        let mut work = Work::default();
        work.record(report.metrics);
        Ok((
            report.bytes[pos - start..pos - start + length].to_vec(),
            work,
        ))
    }

    fn check_blocks(&self, start: usize, bytes: &[u8]) -> Result<()> {
        for (n, block) in bytes.chunks(BLOCK).enumerate() {
            check_hash(block, self.index.hashes[start / BLOCK + n])?;
        }
        Ok(())
    }

    /// Case-sensitive literal search, in byte order. Reports partial results
    /// explicitly when the output or verification budget is exhausted.
    pub fn search(&self, query: &str, limit: usize) -> Result<Search> {
        if !(1..=1024).contains(&limit) {
            return Err(Error::Invalid("expected 1..1024 hits".into()));
        }
        self.scan(
            &[query],
            Some(MAX_CANDIDATES),
            Vec::new(),
            |hits, _, hit| {
                if hits.len() == limit {
                    return Ok(false);
                }
                hits.push(hit);
                Ok(true)
            },
        )
    }

    /// Deliver every verified match, including overlaps, in increasing byte order.
    /// Only a successful return certifies completion. On error the consumer may
    /// have received a prefix. A common query can touch every candidate block.
    pub fn search_all(
        &self,
        query: &str,
        mut emit: impl FnMut(Match) -> std::io::Result<()>,
    ) -> Result<SearchReport<usize>> {
        self.scan(&[query], None, 0, |total, _, hit| {
            emit(hit).map_err(io_at("archive match output"))?;
            *total += 1;
            Ok(true)
        })
    }

    /// Search 1..=64 literals exhaustively in one forward pass. The callback
    /// receives the zero-based input slot, including for repeated queries.
    /// Matches are ordered per slot. Only successful completion certifies
    /// the returned per-slot counts. Block and decode metrics are shared.
    pub fn search_batch(
        &self,
        queries: &[&str],
        mut emit: impl FnMut(usize, Match) -> std::io::Result<()>,
    ) -> Result<SearchReport<Vec<usize>>> {
        if !(1..=MAX_BATCH).contains(&queries.len()) {
            return Err(Error::Invalid(format!("expected 1..{MAX_BATCH} queries")));
        }
        self.scan(queries, None, vec![0; queries.len()], |counts, i, hit| {
            emit(i, hit).map_err(io_at("archive match output"))?;
            counts[i] += 1;
            Ok(true)
        })
    }

    fn scan<H>(
        &self,
        queries: &[&str],
        candidate_limit: Option<usize>,
        hits: H,
        mut accept: impl FnMut(&mut H, usize, Match) -> Result<bool>,
    ) -> Result<SearchReport<H>> {
        let needles = queries
            .iter()
            .map(|q| Needle::new(&self.index, q))
            .collect::<Result<Vec<_>>>()?;
        let mut probes: Vec<_> = needles.iter().map(|n| self.index.probe(&n.keys)).collect();
        let count = blocks(self.manifest.bytes)?;
        let mut result = SearchReport {
            catalog_blake3: self.catalog_digest(),
            status: Status::Unknown,
            hits,
            stop_reason: None,
            blocks_checked: 0,
            index_open_bytes: self.index.open_bytes,
            index_query_bytes: 0,
            work: Work::default(),
        };
        let mut window = Window::default();
        for base in (0..count).step_by(STRIPE) {
            // One bit per input. Visit the union once, retaining which
            // literals actually need verification in each candidate block.
            let mut masks = vec![0u64; (count - base).min(STRIPE)];
            for (i, probe) in probes.iter_mut().enumerate() {
                let bits = probe.candidates(base, &mut result.index_query_bytes)?;
                for (row, mask) in masks.iter_mut().enumerate() {
                    if bits[row / 8] & (1 << (row % 8)) != 0 {
                        *mask |= 1u64 << i;
                    }
                }
            }
            let offsets: Vec<_> = masks
                .iter()
                .enumerate()
                .filter(|&(_, &mask)| mask != 0)
                .map(|(row, _)| (base + row) * BLOCK)
                .collect();
            let covered = window.start + window.bytes.len();
            Reads::stripe(
                self,
                &offsets,
                covered,
                if candidate_limit.is_none() {
                    Prefetch::Literal
                } else {
                    Prefetch::Off
                },
                |reads| {
                    for &offset in &offsets {
                        if Some(result.blocks_checked) == candidate_limit {
                            result.stop_reason = Some("candidate_limit");
                            if result.status == Status::Unknown {
                                result.status = Status::CandidateLimit;
                            }
                            return Ok(());
                        }
                        result.blocks_checked += 1;
                        let mut mask = masks[offset / BLOCK - base];
                        while mask != 0 {
                            let i = mask.trailing_zeros() as usize;
                            mask &= mask - 1;
                            let needle = &needles[i];
                            let query = needle.finder.needle();
                            let text = window.candidate(reads, offset, query)?;
                            let mut start = 0;
                            while let Some(delta) = needle.finder.find(&text[start..]) {
                                let pos = start + delta;
                                let hit = Match {
                                    offset: (offset + pos) as u64,
                                    length: query.len(),
                                    blake3: needle.digest,
                                };
                                if !accept(&mut result.hits, i, hit)? {
                                    result.stop_reason = Some("hit_limit");
                                    return Ok(());
                                }
                                result.status = Status::Evidence;
                                start = pos + 1;
                            }
                        }
                    }
                    Ok(())
                },
            )?;
            if result.stop_reason.is_some() {
                break;
            }
        }
        result.work = window.work;
        Ok(result)
    }
}

#[test]
fn cached_chunk_tail_requires_its_own_verified_block() {
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("input");
    let mut bytes = vec![b'x'; 2 * BLOCK];
    bytes[..4].copy_from_slice(b"head");
    bytes[BLOCK - 1..BLOCK + 3].copy_from_slice(b"edge");
    bytes[BLOCK + 3..BLOCK + 7].copy_from_slice(b"head");
    fs::write(&input, bytes).unwrap();
    let mut archive = Archive::build(&input, &dir.path().join("store")).unwrap();
    archive.index.hashes[1][0] ^= 1;
    let mut hits = Vec::new();
    let result = archive.search_all("head", |hit| {
        hits.push(hit.offset);
        Ok(())
    });
    assert!(result.is_err());
    assert_eq!(hits, [0]);
    assert!(archive.search("edge", 1).is_err());
}
