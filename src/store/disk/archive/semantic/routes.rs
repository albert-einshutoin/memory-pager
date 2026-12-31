//! A self-contained semantic permutation of the pinned vector file.
//! The original row ID travels with its vector, never with its new position.
use super::{
    Error, LEVELS, NamedTempFile, Page, PageReads, Result, SemanticIndex, Serialize, blake3, io_at,
    pages, position, regular, rows, score, scores, to_hex,
};
use crate::embed::{cosine, normalize};
use crate::store::archive::{Source, check_hash, recovery};
use qzt::ReadAt;
use std::io::Write;

const MAGIC: &[u8; 8] = b"MPVCL001";
const HEADER: usize = 8 + 32 + 32;
const ROWS: usize = 1024;
const SAMPLE: usize = 16_384;

fn name(pin: &[u8; 32]) -> String {
    format!("routes-{}.bin", to_hex(pin))
}

#[derive(Debug, Serialize)]
pub struct RouteReceipt {
    pub catalog_blake3: String,
    pub index_blake3: String,
    pub routes_blake3: String,
    pub routes_bytes: u64,
    pub routes_open_bytes: usize,
    pub pages: usize,
}

fn center<'a>(width: usize, rows: impl Iterator<Item = &'a [u8]>) -> Vec<f32> {
    let mut sum = vec![0f32; width * 4];
    for row in rows {
        if row.iter().all(|&b| b == 0) {
            continue;
        }
        for (&byte, group) in row.iter().zip(sum.as_chunks_mut::<4>().0) {
            for (i, v) in group.iter_mut().enumerate() {
                *v += LEVELS[usize::from(byte >> (2 * i) & 3)];
            }
        }
    }
    crate::embed::normalize(&mut sum);
    sum
}

// Bound training tables to 16 MiB and unfinished pages to about 17 MiB
// even for a 1024-dimensional encoder. Identical rows can share a leaf.
fn leaves(count: usize, width: usize) -> usize {
    count
        .div_ceil(ROWS)
        .next_power_of_two()
        .min(256)
        .min(SAMPLE / width.next_power_of_two())
}

enum Tree {
    Leaf(usize),
    Split {
        table: Vec<[i32; 256]>,
        pivot: i32,
        low: Box<Self>,
        high: Box<Self>,
    },
}

impl Tree {
    // Bisect along the difference of two spherical centroids. Use the
    // sample median to keep the tree balanced and refine the split twice.
    fn train(sample: &mut [Vec<u8>], first: usize, leaves: usize) -> Self {
        if leaves == 1 {
            return Self::Leaf(first);
        }
        let width = sample[0].len();
        let mid = sample.len() / 2;
        let mut table = scores(&center(width, std::iter::once(sample[0].as_slice())));
        for _ in 0..2 {
            sample.sort_by_cached_key(|row| score(row, &table));
            let mut axis = center(width, sample[mid..].iter().map(Vec::as_slice));
            let low = center(width, sample[..mid].iter().map(Vec::as_slice));
            for (v, x) in axis.iter_mut().zip(low) {
                *v -= x;
            }
            table = scores(&axis);
        }
        sample.sort_by_cached_key(|row| score(row, &table));
        // Split a tied median away from the smallest distinct score.
        let pivot = score(&sample[mid], &table).max(score(&sample[0], &table) + 1);
        let (a, b) = sample.split_at_mut(mid);
        Self::Split {
            table,
            pivot,
            low: Box::new(Self::train(a, first, leaves / 2)),
            high: Box::new(Self::train(b, first + leaves / 2, leaves / 2)),
        }
    }

    fn bucket(&self, row: &[u8]) -> usize {
        match self {
            Self::Leaf(i) => *i,
            Self::Split {
                table,
                pivot,
                low,
                high,
            } => if score(row, table) < *pivot {
                low
            } else {
                high
            }
            .bucket(row),
        }
    }
}

struct Packing {
    tmp: NamedTempFile,
    encoder: zstd::bulk::Compressor<'static>,
    hash: blake3::Hasher,
    directory: Vec<u8>,
    pages: usize,
}

impl Packing {
    fn flush(&mut self, page: &mut Vec<u8>, width: usize) -> Result<()> {
        if page.is_empty() {
            return Ok(());
        }
        let records = page.chunks_exact(width + 4);
        self.directory.extend(pages::length(records.len())?);
        let frame = pages::encode(&mut self.encoder, page, 0)?;
        self.directory.extend(pages::length(frame.len())?);
        self.directory.extend(blake3(&frame));
        for v in center(width, records.map(|r| &r[4..])) {
            self.directory.extend(v.to_le_bytes());
        }
        self.hash.update(&frame);
        self.tmp
            .write_all(&frame)
            .map_err(io_at("clustered vector page"))?;
        self.pages += 1;
        page.clear();
        Ok(())
    }
}

impl SemanticIndex<'_> {
    fn visit_rows(
        &self,
        count: usize,
        width: usize,
        mut visit: impl FnMut(usize, &[u8]) -> Result<()>,
    ) -> Result<()> {
        let mut scratch = Vec::new();
        self.source_pages(count, width, |page| {
            let first = page.first.expect("source page");
            for (i, row) in page
                .decode(width, &mut scratch)?
                .chunks_exact(width)
                .enumerate()
            {
                visit(first + i, row)?;
            }
            Ok(())
        })?;
        Ok(())
    }

    /// Repack an existing pinned index without embedding the original again.
    pub fn index_routes(&self) -> Result<RouteReceipt> {
        let dir = self.directory()?;
        let build = recovery::Derived::new(dir, self.archive.digest)?;
        let count = rows(position(self.archive.source_bytes())?);
        let width = self.model.info().dims / 4;
        let n = leaves(count, width);
        let mut sample = Vec::new();
        let stride = count.div_ceil(SAMPLE);
        self.visit_rows(count, width, |id, row| {
            if id.is_multiple_of(stride) {
                sample.push(row.to_vec());
            }
            Ok(())
        })?;
        let tree = Tree::train(&mut sample, 0, n);
        drop(sample);
        let mut directory = MAGIC.to_vec();
        directory.extend(self.digest);
        directory.extend(blake3(&self.header[8..]));
        let mut pack = Packing {
            tmp: NamedTempFile::new_in(dir).map_err(io_at(dir))?,
            encoder: zstd::bulk::Compressor::new(1).map_err(io_at(dir))?,
            hash: blake3::Hasher::new(),
            directory,
            pages: 0,
        };
        let mut buffers: Vec<_> = (0..n)
            .map(|_| Vec::with_capacity(ROWS * (width + 4)))
            .collect();
        self.visit_rows(count, width, |id, row| {
            let buf = &mut buffers[tree.bucket(row)];
            buf.extend(pages::length(id)?);
            buf.extend(row);
            if buf.len() == ROWS * (width + 4) {
                pack.flush(buf, width)?;
            }
            Ok(())
        })?;
        for buf in &mut buffers {
            pack.flush(buf, width)?;
        }
        pack.directory.extend(pages::length(pack.pages)?);
        let pin = blake3(&pack.directory);
        pack.hash.update(&pack.directory);
        pack.tmp.write_all(&pack.directory).map_err(io_at(dir))?;
        let routes_bytes = pack.tmp.as_file().metadata().map_err(io_at(dir))?.len();
        build.publish(&name(&pin), pack.tmp, *pack.hash.finalize().as_bytes())?;
        Ok(RouteReceipt {
            catalog_blake3: self.archive.catalog_digest(),
            index_blake3: to_hex(&self.digest),
            routes_blake3: to_hex(&pin),
            routes_bytes,
            routes_open_bytes: pack.directory.len(),
            pages: pack.pages,
        })
    }

    /// Opt in to approximate selection of independently verified vector pages.
    pub fn with_routes(mut self, pin: [u8; 32]) -> Result<Self> {
        self.routes = Some(Routes::open(&self, pin)?);
        // Retain only word boundaries and rejection keys in this pinned
        // reader. Large snapshots keep neither table.
        if self.archive.source_bytes() <= 8 << 20 {
            let blocks = self.archive.index.hashes.len();
            self.section_words
                .resize_with(blocks * super::SECTIONS_PER_BLOCK, super::WordSpans::new);
            self.passage_words
                .resize_with(blocks * super::PASSAGES_PER_BLOCK, super::WordSpans::new);
        }
        Ok(self)
    }

    /// Build an optional second level from authenticated page centers only.
    pub fn hierarchical(mut self) -> Result<Self> {
        let routes = self
            .routes
            .as_mut()
            .ok_or_else(|| Error::Invalid("hierarchy requires routes".into()))?;
        if routes.entries.len() > GROUP_SIZE {
            let mut ids: Vec<_> = (0..routes.entries.len()).collect();
            routes.groups.clear();
            partition(&routes.entries, &mut ids, &mut routes.groups);
        }
        Ok(self)
    }
}

const GROUP_SIZE: usize = 32;
struct Group {
    center: Vec<f32>,
    pages: Vec<usize>,
}

// Bisect by projection onto an axis between distinct page centers.
// Median splits bound both depth and leaf size even if every center ties.
fn partition(entries: &[Entry], ids: &mut [usize], groups: &mut Vec<Group>) {
    let first = &entries[ids[0]].center;
    if ids.len() <= GROUP_SIZE {
        let mut sum = vec![0.; first.len()];
        for &i in ids.iter() {
            for (v, x) in sum.iter_mut().zip(&entries[i].center) {
                *v += x;
            }
        }
        normalize(&mut sum);
        groups.push(Group {
            center: sum,
            pages: ids.to_vec(),
        });
        return;
    }
    let other = ids
        .iter()
        .map(|&i| &entries[i].center)
        .min_by(|a, b| cosine(first, a).total_cmp(&cosine(first, b)))
        .expect("nonempty group");
    let axis: Vec<_> = first.iter().zip(other).map(|(a, b)| a - b).collect();
    let mut scores: Vec<_> = ids
        .iter()
        .map(|&i| (i, cosine(&entries[i].center, &axis)))
        .collect();
    rank(&mut scores);
    for (dst, (id, _)) in ids.iter_mut().zip(scores) {
        *dst = id;
    }
    let (lo, hi) = ids.split_at_mut(ids.len() / 2);
    partition(entries, lo, groups);
    partition(entries, hi, groups);
}

fn rank(scores: &mut [(usize, f32)]) {
    scores.sort_unstable_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
}

fn candidates(groups: &[Group], total: usize, query: &[f32]) -> Vec<usize> {
    if groups.is_empty() {
        return (0..total).collect();
    }
    let mut scores: Vec<_> = groups
        .iter()
        .enumerate()
        .map(|(i, g)| (i, cosine(query, &g.center)))
        .collect();
    rank(&mut scores);
    scores
        .into_iter()
        .take(groups.len().div_ceil(2))
        .flat_map(|(i, _)| groups[i].pages.iter().copied())
        .collect()
}

struct Entry {
    offset: u64,
    len: usize,
    raw_len: usize,
    digest: [u8; 32],
    center: Vec<f32>,
}

pub(super) struct Routes {
    pub pin: [u8; 32],
    pub open_bytes: usize,
    file: Source,
    entries: Vec<Entry>,
    groups: Vec<Group>,
}

// The authenticated directory is nonempty and scores are sorted best
// first. Use the mean as a query-specific baseline. A peak well above it
// raises the cutoff. Keep a third for recall and cap diffuse queries at
// half, including when all centroids tie.
fn page_budget(ranked: &[(usize, f32)]) -> usize {
    let n = ranked.len();
    let mean = ranked
        .iter()
        .map(|&(_, score)| f64::from(score))
        .sum::<f64>()
        / n as f64;
    let cutoff = mean + (f64::from(ranked[0].1) - mean) / 12.;
    ranked
        .partition_point(|&(_, score)| f64::from(score) >= cutoff)
        .clamp(n.div_ceil(3), n.div_ceil(2))
}

#[test]
fn hierarchy_partitions_tied_pages_once_and_routes_by_subject() {
    let entries: Vec<_> = (0..128)
        .map(|i| Entry {
            offset: 0,
            len: 1,
            raw_len: 1,
            digest: [0; 32],
            center: if i % 2 == 0 {
                vec![1., 0.]
            } else {
                vec![0., 1.]
            },
        })
        .collect();
    let mut ids: Vec<_> = (0..entries.len()).collect();
    let mut groups = Vec::new();
    partition(&entries, &mut ids, &mut groups);
    let mut all: Vec<_> = groups
        .iter()
        .flat_map(|g| g.pages.iter().copied())
        .collect();
    all.sort_unstable();
    assert_eq!(all, (0..128).collect::<Vec<_>>());
    for (query, parity) in [([1., 0.], 0), ([0., 1.], 1)] {
        let picked = candidates(&groups, entries.len(), &query);
        assert_eq!(picked.len(), 64);
        assert!(picked.iter().all(|i| i % 2 == parity));
    }
}

#[test]
fn confidence_changes_the_page_budget_within_bounds() {
    let pages =
        |scores: &[f32]| page_budget(&scores.iter().copied().enumerate().collect::<Vec<_>>());
    assert_eq!(pages(&[0.]), 1);
    assert_eq!(pages(&[0.2; 13]), 7);
    assert_eq!(pages(&[1., 0., 0., 0., 0., 0., 0., 0., 0., 0., 0., 0.]), 4);
    assert_eq!(
        pages(&[
            -0.1, -0.1, -0.2, -0.2, -0.3, -0.8, -0.8, -0.8, -0.8, -0.8, -0.8, -0.8
        ]),
        5
    );
}

impl Routes {
    pub(super) fn is_hierarchical(&self) -> bool {
        !self.groups.is_empty()
    }

    fn open(index: &SemanticIndex<'_>, pin: [u8; 32]) -> Result<Self> {
        let path = index.directory()?.join(name(&pin));
        let count = rows(position(index.archive.source_bytes())?);
        let width = index.model.info().dims / 4;
        let invalid = || Error::Invalid("invalid clustered vector directory".into());
        let (file, len) = regular(&path)?;
        let file = Source::from(file);
        let mut tail = [0; 4];
        file.read_exact_at(len.checked_sub(4).ok_or_else(invalid)?, &mut tail)
            .map_err(io_at(&path))?;
        let n = u32::from_le_bytes(tail) as usize;
        let min = count.div_ceil(ROWS);
        if n < min || n > min + leaves(count, width) - 1 {
            return Err(invalid());
        }
        let stride = 40 + width * 16;
        let open_bytes = HEADER + n * stride + 4;
        let end = len.checked_sub(open_bytes as u64).ok_or_else(invalid)?;
        let mut bytes = vec![0; open_bytes];
        file.read_exact_at(end, &mut bytes[..open_bytes - 4])
            .map_err(io_at(&path))?;
        bytes[open_bytes - 4..].copy_from_slice(&tail);
        check_hash(&bytes, pin)?;
        if &bytes[..8] != MAGIC
            || bytes[8..40] != index.digest
            || bytes[40..HEADER] != blake3(&index.header[8..])
        {
            return Err(invalid());
        }
        let mut entries = Vec::with_capacity(n);
        let mut offset = 0;
        let mut total = 0;
        for item in bytes[HEADER..open_bytes - 4].chunks_exact(stride) {
            let n = u32::from_le_bytes(item[..4].try_into().expect("row count")) as usize;
            let len = u32::from_le_bytes(item[4..8].try_into().expect("frame length")) as usize;
            let raw_len = n.checked_mul(width + 4).ok_or_else(invalid)?;
            if !(1..=ROWS).contains(&n) || !(1..=raw_len).contains(&len) {
                return Err(invalid());
            }
            let center: Vec<_> = item[40..]
                .as_chunks::<4>()
                .0
                .iter()
                .map(|v| f32::from_le_bytes(*v))
                .collect();
            if center.iter().any(|v| !v.is_finite() || v.abs() > 1.) {
                return Err(invalid());
            }
            entries.push(Entry {
                offset,
                len,
                raw_len,
                digest: item[8..40].try_into().expect("page hash"),
                center,
            });
            total += n;
            offset += len as u64;
        }
        if total != count || offset != end {
            return Err(invalid());
        }
        Ok(Self {
            pin,
            open_bytes,
            file,
            entries,
            groups: Vec::new(),
        })
    }

    pub fn select(&self, query: &[f32]) -> (Vec<usize>, PageReads) {
        let total = self.entries.len();
        let mut ranked: Vec<_> = candidates(&self.groups, total, query)
            .into_iter()
            .map(|i| (i, cosine(query, &self.entries[i].center)))
            .collect();
        let considered = ranked.len();
        rank(&mut ranked);
        let pages = page_budget(&ranked);
        ranked.truncate(pages);
        let mut ids: Vec<_> = ranked.into_iter().map(|(i, _)| i).collect();
        ids.sort_unstable();
        let bytes = ids.iter().map(|&i| self.entries[i].len as u64).sum();
        (
            ids,
            PageReads {
                bytes,
                considered,
                pages,
                total,
            },
        )
    }

    // Only consecutive selected IDs are adjacent in the authenticated
    // directory. Never bridge a gap or expand a query's page budget.
    pub fn runs(ids: &[usize]) -> Vec<std::ops::Range<usize>> {
        ids.chunk_by(|a, b| *a + 1 == *b)
            .flat_map(|run| run.chunks(4))
            .map(|chunk| chunk[0]..chunk[0] + chunk.len())
            .collect()
    }

    pub fn load(&self, run: std::ops::Range<usize>) -> Result<Vec<Page>> {
        let entries = &self.entries[run];
        let mut frame = vec![0; entries.iter().map(|e| e.len).sum()];
        self.file
            .read_exact_at(entries[0].offset, &mut frame)
            .map_err(io_at("clustered vector page"))?;
        // Peel off the suffixes and keep the original allocation for
        // the first page (the common single-page read copies nothing).
        let mut pages = Vec::with_capacity(entries.len());
        for entry in entries.iter().rev() {
            let bytes = if frame.len() == entry.len {
                std::mem::take(&mut frame)
            } else {
                frame.split_off(frame.len() - entry.len)
            };
            check_hash(&bytes, entry.digest)?;
            pages.push(Page {
                first: None,
                bytes,
                raw_len: entry.raw_len,
            });
        }
        pages.reverse();
        Ok(pages)
    }
}

#[test]
fn runs_only_coalesce_adjacent_selected_pages() {
    assert_eq!(
        Routes::runs(&[0, 2, 3, 4, 5, 6, 9, 10]),
        [0..1, 2..6, 6..7, 9..11]
    );
    assert_eq!(Routes::runs(&[]), [] as [std::ops::Range<usize>; 0]);
}

#[test]
fn merged_read_authenticates_each_page() {
    let mut file = tempfile::tempfile().unwrap();
    file.write_all(b"abXYZ!").unwrap();
    let mut routes = Routes {
        file: Source::from(file),
        pin: [0; 32],
        open_bytes: 0,
        groups: Vec::new(),
        entries: [(0, &b"ab"[..]), (2, b"XYZ"), (5, b"!")]
            .into_iter()
            .map(|(offset, bytes)| Entry {
                offset,
                len: bytes.len(),
                raw_len: bytes.len(),
                digest: blake3(bytes),
                center: Vec::new(),
            })
            .collect(),
    };
    let pages = routes.load(0..3).unwrap();
    assert_eq!(pages[1].bytes, b"XYZ");
    routes.entries[1].digest[0] ^= 1;
    assert!(routes.load(0..3).is_err());
    assert!(routes.load(2..3).is_ok());
}
