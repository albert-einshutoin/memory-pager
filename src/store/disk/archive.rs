//! Immutable, file-backed literal search over one large UTF-8 stream.
//! Offsets are relative to that stream. A streaming QZT has no Document
//! Index, so these offsets are never presented as document `EvidenceRef` values.
use super::{Error, INDEX_FILE, Publication, QZT_FILE, Result, check_hash, io_at, read_catalog};
use crate::{
    Status,
    evidence::{blake3, to_hex},
};
use qzt::{QztFileReader, QztFileWriter, ReadAt};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File},
    io::{Read, Write},
    path::{Path, PathBuf},
};
use tempfile::NamedTempFile;

const FORMAT: &str = "memory-pager-archive-v1";
const INDEX: &str = "blocks.bin";
const MAX_BYTES: u64 = 2 << 30;
const BLOCK: usize = 64 << 10;
const STRIPE: usize = 4096;
const SLOTS: usize = 1 << 16;
const PER_PAGE: usize = 16;
const PAGES: usize = SLOTS / PER_PAGE;
const MAX_QUERY: usize = 4096;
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

/// An open snapshot. Only the digest table and QZT metadata stay resident.
pub struct Archive {
    source: QztFileReader<Source>,
    index: Source,
    path: PathBuf,
    manifest: Manifest,
    hashes: Vec<[u8; 32]>,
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
    /// Digest table loaded once per open archive.
    pub index_open_bytes: usize,
    /// Index pages read for this query, excluding the digest table.
    pub index_query_bytes: usize,
    pub work: Work,
}

fn position(n: u64) -> Result<usize> {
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

// A fixed dictionary avoids an unbounded vocabulary. Collisions can only
// add verification work. Never emit a hit based on a posting alone.
fn slot(gram: &[u8]) -> usize {
    let value = u32::from_le_bytes(gram.try_into().expect("four-byte window"));
    (value.wrapping_mul(0x9e37_79b1) >> 16) as usize
}

// Each column is a bitmap of blocks containing a four-byte key. Flush
// stripes independently to cap construction memory at 32 MiB of postings.
// A block owns match starts, including those that cross its right edge.
fn pack(input: &mut File, size: u64, source: &mut File, index: &mut File) -> Result<Vec<u8>> {
    let count = blocks(size)?;
    let options = qzt::WriterOptions {
        chunker: qzt::ChunkerOptions {
            target_chunk_size: BLOCK,
            max_chunk_size: BLOCK * 2,
        },
        ..Default::default()
    };
    let mut writer = QztFileWriter::new(source, options)?;
    let mut hashes = Vec::with_capacity(count * 32);
    let mut pages = Vec::new();
    let mut buf = vec![0; BLOCK + MAX_QUERY - 1];
    let mut remaining = position(size)?;
    let mut carried = 0;
    for base in (0..count).step_by(STRIPE) {
        let rows = (count - base).min(STRIPE);
        let width = rows.div_ceil(8);
        let mut bitmap = vec![0u8; SLOTS * width];
        for row in 0..rows {
            let n = remaining.min(buf.len());
            input
                .read_exact(&mut buf[carried..n])
                .map_err(io_at("archive input"))?;
            let take = n.min(BLOCK);
            writer.push(&buf[..take])?;
            hashes.extend(blake3(&buf[..take]));
            for gram in buf[..n].windows(4) {
                bitmap[slot(gram) * width + row / 8] |= 1 << (row % 8);
            }
            buf.copy_within(take..n, 0);
            carried = n - take;
            remaining -= take;
        }
        for page in bitmap.chunks_exact(width * PER_PAGE) {
            pages.extend(blake3(page));
        }
        index.write_all(&bitmap).map_err(io_at(INDEX))?;
    }
    if input.read(&mut [0]).map_err(io_at("archive input"))? != 0 {
        return Err(Error::Invalid("input grew while archiving".into()));
    }
    writer.finish()?;
    hashes.extend(pages);
    index.write_all(&hashes).map_err(io_at(INDEX))?;
    Ok(hashes)
}

impl Archive {
    /// Stream one stable local file into a fresh directory, publishing the catalog last.
    pub fn build(input: &Path, dir: &Path) -> Result<Self> {
        let (mut file, bytes) = regular(input)?;
        blocks(bytes)?;
        let mut tx = Publication::new(dir, true)?;
        let mut qzt = NamedTempFile::new_in(dir).map_err(io_at(dir))?;
        let mut index = NamedTempFile::new_in(dir).map_err(io_at(dir))?;
        let hashes = pack(&mut file, bytes, qzt.as_file_mut(), index.as_file_mut())?;
        tx.publish(QZT_FILE, qzt, false)?;
        tx.publish(INDEX, index, false)?;
        let source = QztFileReader::open_path(dir.join(QZT_FILE))?;
        let manifest = Manifest {
            format: FORMAT.into(),
            bytes,
            container_id: source.info().container_id,
            footer: source.footer_checksum()?.value,
            hashes: blake3(&hashes),
        };
        let raw = serde_json::to_vec(&manifest)?;
        let archive = Self::from_manifest(dir, manifest, blake3(&raw))?;
        tx.write(INDEX_FILE, &raw, false)?;
        Ok(archive)
    }

    /// Validate the catalog and index digest table without reading payloads.
    pub fn open(dir: &Path, pin: Option<[u8; 32]>) -> Result<Self> {
        let raw = read_catalog(dir, pin)?;
        Self::from_manifest(dir, serde_json::from_slice(&raw)?, blake3(&raw))
    }

    fn from_manifest(dir: &Path, manifest: Manifest, digest: [u8; 32]) -> Result<Self> {
        let count = blocks(manifest.bytes)?;
        let (file, size) = regular(&dir.join(QZT_FILE))?;
        let limits = qzt::ResourceLimits {
            max_uncompressed_chunk_size: (BLOCK * 2) as u64,
            max_compressed_chunk_size: (BLOCK * 3) as u64,
            ..Default::default()
        };
        let source = QztFileReader::open_read_at_with_limits(Source::from(file), size, limits)?;
        if manifest.format != FORMAT
            || source.info().container_id != manifest.container_id
            || source.info().original_size != manifest.bytes
            || source.footer_checksum()?.value != manifest.footer
        {
            return Err(Error::Invalid("archive identity mismatch".into()));
        }
        let path = dir.join(INDEX);
        let (f, len) = regular(&path)?;
        let index = Source::from(f);
        let offset = count.div_ceil(8) * SLOTS;
        let n = (count + count.div_ceil(STRIPE) * PAGES) * 32;
        if (offset + n) as u64 != len {
            return Err(Error::Invalid("archive index length mismatch".into()));
        }
        let mut table = vec![0; n];
        index
            .read_exact_at(offset as u64, &mut table)
            .map_err(io_at(&path))?;
        check_hash(&table, manifest.hashes)?;
        let hashes = table.as_chunks::<32>().0.to_vec();
        Ok(Self {
            source,
            index,
            path,
            manifest,
            hashes,
            digest,
        })
    }

    pub fn catalog_digest(&self) -> String {
        to_hex(&self.digest)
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
        for (n, block) in report.bytes.chunks(BLOCK).enumerate() {
            check_hash(block, self.hashes[start / BLOCK + n])?;
        }
        let m = report.metrics;
        Ok((
            report.bytes[pos - start..pos - start + length].to_vec(),
            Work {
                decoded_bytes: m.decoded_bytes,
                compressed_bytes: m.compressed_bytes,
                decoded_chunks: m.decoded_chunks,
            },
        ))
    }

    fn candidates(
        &self,
        keys: &[usize],
        base: usize,
        count: usize,
        read: &mut usize,
    ) -> Result<Vec<u8>> {
        let width = (count - base).min(STRIPE).div_ceil(8);
        let mut bits = vec![0xff; width];
        let mut page = vec![0; PER_PAGE * width];
        let mut current = None;
        for &key in keys {
            let id = key / PER_PAGE;
            if current != Some(id) {
                let offset = base / 8 * SLOTS + id * page.len();
                self.index
                    .read_exact_at(offset as u64, &mut page)
                    .map_err(io_at(&self.path))?;
                *read += page.len();
                check_hash(&page, self.hashes[count + base / STRIPE * PAGES + id])?;
                current = Some(id);
            }
            for (dst, src) in bits.iter_mut().zip(&page[key % PER_PAGE * width..]) {
                *dst &= src;
            }
            if bits.iter().all(|&b| b == 0) {
                break;
            }
        }
        Ok(bits)
    }

    /// Case-sensitive literal search, in byte order. Reports partial results
    /// explicitly when the output or verification budget is exhausted.
    pub fn search(&self, query: &str, limit: usize) -> Result<Search> {
        if !(1..=1024).contains(&limit) {
            return Err(Error::Invalid("expected 1..1024 hits".into()));
        }
        self.scan(query, Some(MAX_CANDIDATES), Vec::new(), |hits, hit| {
            if hits.len() == limit {
                return Ok(false);
            }
            hits.push(hit);
            Ok(true)
        })
    }

    /// Deliver every verified match, including overlaps, in increasing byte order.
    /// Only a successful return certifies completion. On error the consumer may
    /// have received a prefix. A common query can touch every candidate block.
    pub fn search_all(
        &self,
        query: &str,
        mut emit: impl FnMut(Match) -> std::io::Result<()>,
    ) -> Result<SearchReport<usize>> {
        self.scan(query, None, 0, |total, hit| {
            emit(hit).map_err(io_at("archive match output"))?;
            *total += 1;
            Ok(true)
        })
    }

    fn scan<H>(
        &self,
        query: &str,
        candidate_limit: Option<usize>,
        hits: H,
        mut accept: impl FnMut(&mut H, Match) -> Result<bool>,
    ) -> Result<SearchReport<H>> {
        if !(4..=MAX_QUERY).contains(&query.len()) {
            return Err(Error::Invalid("expected 4..4096 query bytes".into()));
        }
        let count = blocks(self.manifest.bytes)?;
        let mut result = SearchReport {
            catalog_blake3: self.catalog_digest(),
            status: Status::Unknown,
            hits,
            stop_reason: None,
            blocks_checked: 0,
            index_open_bytes: self.hashes.len() * 32,
            index_query_bytes: 0,
            work: Work::default(),
        };
        // A subset of necessary keys is sufficient to reject a block.
        let mut keys: Vec<_> = query
            .as_bytes()
            .windows(4)
            .step_by((query.len() - 3).div_ceil(32))
            .map(slot)
            .collect();
        keys.sort_unstable();
        keys.dedup();
        let finder = memchr::memmem::Finder::new(query.as_bytes());
        let digest = blake3(query.as_bytes());
        let size = position(self.manifest.bytes)?;
        for base in (0..count).step_by(STRIPE) {
            let bits = self.candidates(&keys, base, count, &mut result.index_query_bytes)?;
            let rows = (count - base).min(STRIPE);
            let candidate = |i: usize| bits[i / 8] & (1 << (i % 8)) != 0;
            let mut row = 0;
            while row < rows {
                if !candidate(row) {
                    row += 1;
                    continue;
                }
                if Some(result.blocks_checked) == candidate_limit {
                    result.stop_reason = Some("candidate_limit");
                    if result.status == Status::Unknown {
                        result.status = Status::CandidateLimit;
                    }
                    return Ok(result);
                }
                let offset = (base + row) * BLOCK;
                // Coalesce consecutive candidates only for exhaustive reads.
                // Reserve space for lookahead so each start belongs to one run.
                let mut run = 1;
                if candidate_limit.is_none() {
                    while run < MAX_RANGE / BLOCK - 1 && row + run < rows && candidate(row + run) {
                        run += 1;
                    }
                }
                let length = (size - offset).min(run * BLOCK + query.len() - 1);
                let (text, work) = self.read(offset as u64, length)?;
                row += run;
                result.blocks_checked += run;
                result.work.decoded_bytes += work.decoded_bytes;
                result.work.compressed_bytes += work.compressed_bytes;
                result.work.decoded_chunks += work.decoded_chunks;
                let mut start = 0;
                while let Some(delta) = finder.find(&text[start..]) {
                    let pos = start + delta;
                    let hit = Match {
                        offset: (offset + pos) as u64,
                        length: query.len(),
                        blake3: digest,
                    };
                    if !accept(&mut result.hits, hit)? {
                        result.stop_reason = Some("hit_limit");
                        return Ok(result);
                    }
                    result.status = Status::Evidence;
                    start = pos + 1;
                }
            }
        }
        Ok(result)
    }
}
