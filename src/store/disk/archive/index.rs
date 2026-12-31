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

    pub(super) fn query_pages(&self) -> super::pages::QueryPages {
        super::pages::QueryPages::new(self.pages.len(), 16 << 20)
    }

    pub(super) fn probe<'a>(&'a self, keys: &'a [usize]) -> Probe<'a> {
        let (per_page, _, _, _) = self.format.layout();
        let groups = keys
            .chunk_by(|a, b| a / per_page == b / per_page)
            .map(|group| (group, u32::MAX))
            .collect();
        Probe {
            index: self,
            groups,
            frame: Vec::new(),
            decoded: Vec::new(),
            decoder: zstd::bulk::Decompressor::default(),
        }
    }
}

/// Reuse scratch space within one query. Scores only affect the order in
/// which necessary columns are intersected, never which blocks may match.
pub(super) struct Probe<'a> {
    index: &'a Index,
    groups: Vec<(&'a [usize], u32)>,
    frame: Vec<u8>,
    decoded: Vec<u8>,
    decoder: zstd::bulk::Decompressor<'static>,
}

impl Probe<'_> {
    fn read_page(
        &mut self,
        id: usize,
        size: usize,
        read: &mut usize,
        shared: Option<&super::pages::QueryPages>,
    ) -> Result<&[u8]> {
        let page = &self.index.pages[id];
        self.frame.resize(page.len, 0);
        let start = shared.and_then(super::pages::QueryPages::start);
        self.index
            .file
            .read_exact_at(page.offset, &mut self.frame)
            .map_err(io_at(&self.index.path))?;
        let got = start.map(|_| std::time::Instant::now());
        *read += self.frame.len();
        check_hash(&self.frame, page.digest)?;
        let verified = start.map(|_| std::time::Instant::now());
        let data = match self.index.format {
            Format::V1 => &self.frame,
            Format::V2 => {
                if zstd::zstd_safe::find_frame_compressed_size(&self.frame) != Ok(self.frame.len())
                    || zstd::zstd_safe::get_frame_content_size(&self.frame)
                        .ok()
                        .flatten()
                        != Some(size as u64)
                {
                    return Err(Error::Invalid("invalid compressed archive page".into()));
                }
                self.decoded.resize(size, 0);
                let n = self
                    .decoder
                    .decompress_to_buffer(&self.frame, self.decoded.as_mut_slice())
                    .map_err(io_at(&self.index.path))?;
                if n != size {
                    return Err(Error::Invalid("wrong decoded archive page length".into()));
                }
                &self.decoded
            }
        };
        if let (Some(p), Some(start), Some(got), Some(verified)) = (shared, start, got, verified) {
            p.recorded(start, got, verified, page.len);
        }
        Ok(data)
    }

    pub(super) fn candidates(&mut self, base: usize, read: &mut usize) -> Result<Vec<u8>> {
        self.intersect(base, read, None, None)
    }
    pub(super) fn intersect(
        &mut self,
        base: usize,
        read: &mut usize,
        possible: Option<&[usize]>,
        shared: Option<&super::pages::QueryPages>,
    ) -> Result<Vec<u8>> {
        let (per_page, per_stripe, _, _) = self.index.format.layout();
        let width = (self.index.hashes.len() - base).min(STRIPE).div_ceil(8);
        let mut bits = if let Some(ids) = possible {
            let mut bits = vec![0; width];
            for &id in ids {
                let i = id - base;
                bits[i / 8] |= 1 << (i % 8);
            }
            bits
        } else {
            vec![0xff; width]
        };
        // Try the sparsest previously observed columns first. Only an empty
        // intersection proves that the remaining pages can be skipped.
        if base != 0 {
            self.groups.sort_by_key(|&(_, score)| score);
        }
        let groups = self.groups.len();
        let rank_next = groups > 1 && base + STRIPE < self.index.hashes.len();
        for i in 0..groups {
            let group = self.groups[i].0;
            let id = base / STRIPE * per_stripe + group[0] / per_page;
            let page = if let Some(page) = shared.and_then(|p| p.get(id)) {
                page
            } else {
                let page = self.read_page(id, per_page * width, read, shared)?;
                if let Some(shared) = shared {
                    shared.remember(id, page);
                }
                page
            };
            let mut score = u32::MAX;
            for &key in group {
                let start = key % per_page * width;
                let column = &page[start..start + width];
                if rank_next {
                    score = score.min(column.iter().map(|b| b.count_ones()).sum());
                }
                for (dst, src) in bits.iter_mut().zip(column) {
                    *dst &= src;
                }
            }
            self.groups[i].1 = score;
            if i + 1 < groups && empty_bitmap(&bits) {
                break;
            }
        }
        Ok(bits)
    }
}

fn empty_bitmap(bits: &[u8]) -> bool {
    let (words, tail) = bits.as_chunks::<16>();
    words.iter().all(|word| *word == [0; 16]) && tail.iter().all(|&b| b == 0)
}

#[test]
fn empty_bitmap_checks_every_bit_in_short_and_full_stripes() {
    for width in [1, 15, 16, 17, STRIPE / 8] {
        let mut bits = vec![0; width];
        assert!(empty_bitmap(&bits));
        for i in 0..width {
            bits[i] = 1 << (i % 8);
            assert!(!empty_bitmap(&bits));
            bits[i] = 0;
        }
    }
}

#[test]
fn sparse_page_can_eliminate_the_next_stripe_before_a_dense_read() {
    // Only two pages per stripe are addressed. The final stripe is short.
    let mut file = tempfile::tempfile().unwrap();
    let stride = COLUMNS / PER_PAGE;
    let mut pages = Vec::new();
    let mut offset = 0;
    for id in 0..stride + 2 {
        let (width, first) = match id {
            0 => (STRIPE / 8, 0xff),
            1 => (STRIPE / 8, 1),
            i if i == stride => (1, 1),
            i if i == stride + 1 => (1, 0),
            _ => {
                pages.push(Page {
                    offset,
                    len: 0,
                    digest: [0; 32],
                });
                continue;
            }
        };
        let mut raw = vec![0; width * PER_PAGE];
        raw[..width].fill(first);
        let frame = zstd::bulk::compress(&raw, 1).unwrap();
        file.write_all(&frame).unwrap();
        pages.push(Page {
            offset,
            len: frame.len(),
            digest: blake3(&frame),
        });
        offset += frame.len() as u64;
    }
    let index = Index {
        file: Source::from(file),
        path: INDEX.into(),
        format: Format::V2,
        pages,
        columns: Columns::from_table(&[]).unwrap(),
        hashes: vec![[0; 32]; STRIPE + 1],
        open_bytes: 0,
    };
    let mut probe = index.probe(&[0, PER_PAGE]);
    let mut read = 0;
    assert_eq!(probe.candidates(0, &mut read).unwrap(), vec![1; STRIPE / 8]);
    read = 0;
    assert_eq!(probe.candidates(STRIPE, &mut read).unwrap(), [0]);
    assert_eq!(read, index.pages[stride + 1].len);

    let shared = index.query_pages();
    let mut read = 0;
    for _ in 0..2 {
        let mut probe = index.probe(&[0, PER_PAGE]);
        // The last stripe cannot match the single QZI owner once its
        // sparse column is checked. Both readers use the same pages.
        let bits = probe
            .intersect(0, &mut read, Some(&[1, 8, 16]), Some(&shared))
            .unwrap();
        assert_eq!(&bits[..4], &[0, 1, 1, 0]);
        assert_eq!(
            probe
                .intersect(STRIPE, &mut read, Some(&[STRIPE]), Some(&shared))
                .unwrap(),
            [0]
        );
    }
    assert_eq!(
        read,
        index.pages[0].len + index.pages[1].len + index.pages[stride + 1].len
    );
}
