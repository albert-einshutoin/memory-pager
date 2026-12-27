//! Authenticated bitmap pages for the immutable archive.
use super::{Error, INDEX, Result, STRIPE, Source, blake3, check_hash, io_at, regular};
use qzt::ReadAt;
use std::{
    cmp::Reverse,
    fs::File,
    io::Write,
    path::{Path, PathBuf},
};

const SLOTS: usize = 1 << 16;
const SPLITS: usize = 8192;
pub(super) const COLUMNS: usize = SLOTS + SPLITS;
const PER_PAGE: usize = 32;

pub(super) const FORMAT: &str = "memory-pager-archive-v2";

#[derive(Clone, Copy)]
enum Format {
    V1,
    V2,
}

fn key(gram: &[u8]) -> u32 {
    u32::from_le_bytes(gram.try_into().expect("four-byte window")).wrapping_mul(0x9e37_79b1)
}

// The high 16 bits always identify the original v1 column. Separate one
// representative from the other keys in each busy column. Even an atypical
// prefix can only subdivide an existing posting, never merge two of them.
pub(super) struct Columns(Vec<(u32, u32)>);

impl Columns {
    pub(super) fn train(prefix: &[u8]) -> Vec<u8> {
        let mut counts = vec![0u32; SLOTS];
        let mut first: Vec<u32> = (0..=u16::MAX).map(|n| u32::from(n) << 16).collect();
        for gram in prefix.windows(4) {
            let hash = key(gram);
            let i = (hash >> 16) as usize;
            if counts[i] == 0 {
                first[i] = hash;
            }
            counts[i] += 1;
        }
        first.select_nth_unstable_by_key(SPLITS, |&k| (Reverse(counts[(k >> 16) as usize]), k));
        first.truncate(SPLITS);
        first.sort_unstable();
        first.into_iter().flat_map(u32::to_le_bytes).collect()
    }

    pub(super) fn from_table(tags: &[u8]) -> Result<Self> {
        // An unassigned (0, 0) can match only key zero, whose base is already zero.
        let mut map = vec![(0, 0); SLOTS];
        let mut previous = None;
        for (column, &bytes) in (1u32 << 16..).zip(tags.as_chunks::<4>().0) {
            let k = u32::from_le_bytes(bytes);
            let base = (k >> 16) as usize;
            if previous.is_some_and(|n| base <= n) {
                return Err(Error::Invalid("unordered archive columns".into()));
            }
            map[base] = (k, column);
            previous = Some(base);
        }
        Ok(Self(map))
    }

    pub(super) fn slot(&self, gram: &[u8]) -> usize {
        let k = key(gram);
        let base = (k >> 16) as usize;
        let (tag, column) = self.0[base];
        // With mixed text the branch changes on almost every input byte.
        std::hint::select_unpredictable(tag == k, column as usize, base)
    }

    // Keep writes for eight consecutive blocks in one 72 KiB row. The
    // on-disk transpose only needs one page of scratch space.
    pub(super) fn insert(&self, bitmap: &mut [u8], row: usize, bytes: &[u8]) {
        let dst = &mut bitmap[row / 8 * COLUMNS..][..COLUMNS];
        for gram in bytes.windows(4) {
            dst[self.slot(gram)] |= 1 << (row % 8);
        }
    }
}

pub(super) fn write_stripe(
    index: &mut File,
    bitmap: &[u8],
    width: usize,
    table: &mut Vec<u8>,
) -> Result<()> {
    let mut encoder = zstd::bulk::Compressor::new(1).map_err(io_at(INDEX))?;
    let mut page = vec![0; width * PER_PAGE];
    for base in (0..COLUMNS).step_by(PER_PAGE) {
        for (i, row) in bitmap.as_chunks::<COLUMNS>().0.iter().enumerate() {
            for (j, &b) in row[base..base + PER_PAGE].iter().enumerate() {
                page[j * width + i] = b;
            }
        }
        let frame = encoder.compress(&page).map_err(io_at(INDEX))?;
        let len = u16::try_from(frame.len())
            .map_err(|_| Error::Invalid("archive page too large".into()))?;
        index.write_all(&frame).map_err(io_at(INDEX))?;
        table.extend(len.to_le_bytes());
        table.extend(blake3(&frame));
    }
    Ok(())
}

struct Page {
    offset: u64,
    len: usize,
    digest: [u8; 32],
}

pub(super) struct Index {
    file: Source,
    path: PathBuf,
    format: Format,
    pages: Vec<Page>,
    pub(super) columns: Columns,
    pub(super) hashes: Vec<[u8; 32]>,
    pub(super) open_bytes: usize,
}

impl Format {
    fn layout(self) -> (usize, usize, usize, usize) {
        // Columns per page, pages per stripe, selector bytes, page entry bytes.
        match self {
            Self::V1 => (16, SLOTS / 16, 0, 32),
            Self::V2 => (PER_PAGE, COLUMNS / PER_PAGE, SPLITS * 4, 34),
        }
    }
}

impl Index {
    pub(super) fn open(dir: &Path, count: usize, name: &str, expected: [u8; 32]) -> Result<Self> {
        let format = match name {
            "memory-pager-archive-v1" => Format::V1,
            FORMAT => Format::V2,
            _ => return Err(Error::Invalid("unknown archive format".into())),
        };
        let path = dir.join(INDEX);
        let (f, len) = regular(&path)?;
        let file = Source::from(f);
        let (per_page, per_stripe, selectors, entry) = format.layout();
        let open_bytes = count * 32 + selectors + count.div_ceil(STRIPE) * per_stripe * entry;
        let start = len
            .checked_sub(open_bytes as u64)
            .ok_or_else(|| Error::Invalid("short archive index".into()))?;
        let mut table = vec![0; open_bytes];
        file.read_exact_at(start, &mut table)
            .map_err(io_at(&path))?;
        check_hash(&table, expected)?;
        let (hashes, tail) = table.split_at(count * 32);
        let hashes = hashes.as_chunks::<32>().0.to_vec();
        let (tags, entries) = tail.split_at(selectors);
        let columns = Columns::from_table(tags)?;
        let mut pages = Vec::with_capacity(entries.len() / entry);
        let mut offset = 0;
        for (i, record) in entries.chunks_exact(entry).enumerate() {
            let rows = (count - i / per_stripe * STRIPE).min(STRIPE);
            let raw = rows.div_ceil(8) * per_page;
            let size = match format {
                Format::V1 => raw,
                Format::V2 => usize::from(u16::from_le_bytes([record[0], record[1]])),
            };
            if size == 0 || size > zstd::zstd_safe::compress_bound(raw) {
                return Err(Error::Invalid("invalid archive page length".into()));
            }
            let digest = record[entry - 32..].try_into().expect("page digest");
            pages.push(Page {
                offset,
                len: size,
                digest,
            });
            offset += size as u64;
        }
        if offset != start {
            return Err(Error::Invalid("archive index length mismatch".into()));
        }
        Ok(Self {
            file,
            path,
            format,
            pages,
            columns,
            hashes,
            open_bytes,
        })
    }

    fn read_page(
        &self,
        id: usize,
        size: usize,
        read: &mut usize,
        decoder: &mut zstd::bulk::Decompressor<'_>,
    ) -> Result<Vec<u8>> {
        let page = &self.pages[id];
        let mut bytes = vec![0; page.len];
        self.file
            .read_exact_at(page.offset, &mut bytes)
            .map_err(io_at(&self.path))?;
        *read += bytes.len();
        check_hash(&bytes, page.digest)?;
        match self.format {
            Format::V1 => Ok(bytes),
            Format::V2 => {
                if zstd::zstd_safe::find_frame_compressed_size(&bytes) != Ok(bytes.len())
                    || zstd::zstd_safe::get_frame_content_size(&bytes)
                        .ok()
                        .flatten()
                        != Some(size as u64)
                {
                    return Err(Error::Invalid("invalid compressed archive page".into()));
                }
                decoder.decompress(&bytes, size).map_err(io_at(&self.path))
            }
        }
    }

    pub(super) fn candidates(
        &self,
        keys: &[usize],
        base: usize,
        read: &mut usize,
    ) -> Result<Vec<u8>> {
        let (per_page, per_stripe, _, _) = self.format.layout();
        let width = (self.hashes.len() - base).min(STRIPE).div_ceil(8);
        let mut bits = vec![0xff; width];
        let mut decoder = zstd::bulk::Decompressor::default();
        for group in keys.chunk_by(|a, b| a / per_page == b / per_page) {
            let id = base / STRIPE * per_stripe + group[0] / per_page;
            let page = self.read_page(id, per_page * width, read, &mut decoder)?;
            for &key in group {
                for (dst, src) in bits.iter_mut().zip(&page[key % per_page * width..]) {
                    *dst &= src;
                }
                if bits.iter().all(|&b| b == 0) {
                    return Ok(bits);
                }
            }
        }
        Ok(bits)
    }
}
