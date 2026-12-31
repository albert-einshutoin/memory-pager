//! Authenticated, optional trigram hints for semantic block selection.
use super::{
    Archive, BLOCK, Error, File, NamedTempFile, Path, Result, Source, blake3, check_hash, io_at,
    pages, position, recovery, regular, to_hex,
};
use qzt::{DiskQzi, ReadAt};
use serde::Serialize;
use std::io::{self, BufReader, BufWriter, Read, Seek, SeekFrom, Write};

#[cfg(all(test, feature = "candle"))]
mod bench;

// Both disk formats share the prefix layout. Its authenticated magic
// selects delta-only (01) or hybrid (02) postings inside QZT.
const DELTA: &[u8; 8] = b"QZIDSK01";
const HYBRID: &[u8; 8] = b"QZIDSK02";
const BUCKETS: usize = 16_384;
const PREFIX: usize = 64 + BUCKETS * 40 + 32;
const _: () = assert!(DiskQzi::<Source>::BLOCK_BYTES == BLOCK as u64);

const MAGIC: &[u8; 8] = b"MPQZI001";
const FOOTER: usize = PREFIX + BUCKETS * 36;

struct Bucket {
    logical: u64,
    raw: usize,
    physical: u64,
    stored: usize,
    hash: [u8; 32],
}

// The QZT reader owns its ReadAt source. Keep only a weak reference here
// so the last probe drops every decoded bucket, even on query failure.
type Active = std::sync::Arc<std::sync::Mutex<std::sync::Weak<pages::QueryPages>>>;

struct Pinned {
    active: Active,
    file: Source,
    prefix: Vec<u8>,
    buckets: Option<Vec<Bucket>>,
}

impl ReadAt for Pinned {
    fn read_exact_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        if offset < PREFIX as u64 {
            return self.prefix.read_exact_at(offset, buf);
        }
        let Some(buckets) = &self.buckets else {
            return self.file.read_exact_at(offset, buf);
        };
        // The pinned QZT version requests one entire nonempty bucket.
        // Refuse a change in that contract rather than overreading a frame.
        let i = buckets
            .binary_search_by_key(&offset, |b| b.logical)
            .map_err(|_| io::Error::other("unexpected QZI bucket start"))?;
        let bucket = &buckets[i];
        if buf.len() != bucket.raw {
            return Err(io::Error::other("unexpected QZI bucket size"));
        }
        let cache = self
            .active
            .lock()
            .map_err(|_| io::Error::other("QZI batch poisoned"))?
            .upgrade();
        if let Some(data) = cache.as_ref().and_then(|p| p.get(i)) {
            buf.copy_from_slice(data);
            return Ok(());
        }
        let mut frame = vec![0; bucket.stored];
        let start = cache.as_ref().and_then(|p| p.start());
        self.file.read_exact_at(bucket.physical, &mut frame)?;
        let read = start.map(|_| std::time::Instant::now());
        if blake3(&frame) != bucket.hash {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "packed QZI checksum mismatch",
            ));
        }
        let verified = start.map(|_| std::time::Instant::now());
        pages::decode(&frame, buf, 0)?;
        if let (Some(p), Some(start), Some(read), Some(verified)) = (&cache, start, read, verified)
        {
            p.recorded(start, read, verified, frame.len());
        }
        if let Some(cache) = cache {
            cache.remember(i, buf);
        }
        Ok(())
    }
}

fn directory(prefix: &[u8]) -> impl Iterator<Item = (u64, [u8; 32])> + '_ {
    prefix[64..PREFIX - 32]
        .as_chunks::<40>()
        .0
        .iter()
        .map(|entry| {
            (
                u64::from_le_bytes(entry[..8].try_into().expect("fixed offset")),
                entry[8..].try_into().expect("fixed digest"),
            )
        })
}

fn packed(file: Source, len: u64, root: [u8; 32]) -> Result<(Pinned, u64)> {
    let invalid = || Error::Invalid("invalid packed QZI directory".into());
    let end = len.checked_sub(FOOTER as u64).ok_or_else(invalid)?;
    let mut meta = vec![0; 8 + FOOTER];
    meta[..8].copy_from_slice(MAGIC);
    file.read_exact_at(end, &mut meta[8..])
        .map_err(io_at("packed QZI directory"))?;
    check_hash(&meta, root)?;
    let (header, entries) = meta[8..].split_at(PREFIX);
    let mut buckets = Vec::new();
    let mut logical = PREFIX as u64;
    let mut physical = 8u64;
    for ((next, _), entry) in directory(header).zip(entries.as_chunks::<36>().0) {
        let raw = position(next.checked_sub(logical).ok_or_else(invalid)?)?;
        let stored = u32::from_le_bytes(entry[..4].try_into().expect("fixed length")) as usize;
        if stored > raw || raw > 4 << 20 || (stored == 0) != (raw == 0) {
            return Err(invalid());
        }
        if raw != 0 {
            buckets.push(Bucket {
                logical,
                raw,
                physical,
                stored,
                hash: entry[4..].try_into().expect("fixed digest"),
            });
        }
        logical = next;
        physical += stored as u64;
    }
    if physical != end || logical > super::MAX_BYTES * 2 {
        return Err(invalid());
    }
    Ok((
        Pinned {
            active: Active::default(),
            file,
            prefix: header.to_vec(),
            buckets: Some(buckets),
        },
        logical,
    ))
}

fn name(root: &[u8; 32]) -> String {
    format!("trigrams-{}.qzi", to_hex(root))
}

fn prefix(file: &Source) -> Result<Vec<u8>> {
    let mut bytes = vec![0; PREFIX];
    file.read_exact_at(0, &mut bytes)
        .map_err(io_at("disk QZI directory"))?;
    Ok(bytes)
}

impl From<qzt::SearchError> for Error {
    fn from(error: qzt::SearchError) -> Self {
        Self::Invalid(format!("disk QZI: {error}"))
    }
}

#[derive(Debug, Serialize)]
pub struct QziReceipt {
    pub catalog_blake3: String,
    /// BLAKE3 of the format marker and directory, including all bucket hashes.
    pub qzi_root_blake3: String,
    pub terms: u64,
    pub postings: u64,
    pub index_bytes: u64,
    pub unpacked_bytes: u64,
    pub scratch_bytes: u64,
}

// QZT validates the directory and all offsets at open, but checks bucket
// hashes lazily. Before publication, validate every bucket in order and
// hash those same bytes, so a damaged build cannot block a clean rebuild.
fn pack(
    file: &File,
    expected_len: u64,
    archive: &Archive,
    output: &mut File,
) -> Result<([u8; 32], [u8; 32])> {
    let io = || io_at("disk QZI build");
    let len = file.metadata().map_err(io())?.len();
    if len != expected_len || len > super::MAX_BYTES * 2 {
        return Err(Error::Invalid("invalid disk QZI build size".into()));
    }
    let source = Source::from(file.try_clone().map_err(io())?);
    let header = prefix(&source)?;
    if !header.starts_with(HYBRID) {
        return Err(Error::Invalid("expected a hybrid QZI build".into()));
    }
    let pinned = Pinned {
        active: Active::default(),
        file: source,
        prefix: header.clone(),
        buckets: None,
    };
    DiskQzi::open_read_at(pinned, len, &archive.source)?;
    let mut meta = MAGIC.to_vec();
    meta.extend_from_slice(&header);
    let mut encoder = zstd::bulk::Compressor::new(3).map_err(io())?;
    let mut hash = blake3::Hasher::new();
    let mut output = BufWriter::with_capacity(128 << 10, output);
    let mut write = |bytes: &[u8]| -> Result<()> {
        hash.update(bytes);
        output.write_all(bytes).map_err(io())
    };
    write(MAGIC)?;
    let mut input = BufReader::with_capacity(128 << 10, file);
    input.seek(SeekFrom::Start(PREFIX as u64)).map_err(io())?;
    let mut offset = PREFIX;
    let mut bucket = Vec::new();
    for (end, digest) in directory(&header) {
        let end = position(end)?;
        bucket.resize(end - offset, 0);
        input.read_exact(&mut bucket).map_err(io())?;
        check_hash(&bucket, digest)?;
        let frame = pages::encode(&mut encoder, &bucket, 0)?;
        meta.extend(pages::length(frame.len())?);
        meta.extend(blake3(&frame));
        write(&frame)?;
        offset = end;
    }
    write(&meta[8..])?;
    output.flush().map_err(io())?;
    Ok((blake3(&meta), *hash.finalize().as_bytes()))
}

impl Archive {
    /// Build disk QZI in a private working directory, preserving all existing indexes.
    pub fn index_qzi(dir: &Path, pin: [u8; 32]) -> Result<QziReceipt> {
        let build = recovery::Derived::new(dir, pin)?;
        let scratch = tempfile::tempdir_in(dir).map_err(io_at(dir))?;
        let path = scratch.path().join("trigrams.qzi");
        let stats = qzt::build_disk_qzi(&build.archive.source, &path)?;
        let (input, _) = regular(&path)?;
        let mut tmp = NamedTempFile::new_in(dir).map_err(io_at(dir))?;
        let (root, hash) = pack(&input, stats.index_bytes, &build.archive, tmp.as_file_mut())?;
        let index_bytes = tmp.as_file().metadata().map_err(io_at(dir))?.len();
        build.publish(&name(&root), tmp, hash)?;
        Ok(QziReceipt {
            catalog_blake3: to_hex(&pin),
            qzi_root_blake3: to_hex(&root),
            terms: stats.terms,
            postings: stats.postings,
            index_bytes,
            unpacked_bytes: stats.index_bytes,
            scratch_bytes: stats.scratch_bytes,
        })
    }
}

pub(super) struct Hints {
    pub root: [u8; 32],
    pub version: u8,
    active: Active,
    buckets: usize,
    index: DiskQzi<Pinned>,
}

impl Hints {
    pub fn open(dir: &Path, archive: &Archive, root: [u8; 32]) -> Result<Self> {
        let (file, len) = regular(&dir.join(name(&root)))?;
        if len > super::MAX_BYTES * 2 {
            return Err(Error::Invalid("disk QZI exceeds 4 GiB".into()));
        }
        let file = Source::from(file);
        let mut magic = [0; 8];
        file.read_exact_at(0, &mut magic)
            .map_err(io_at("disk QZI format"))?;
        let (source, logical) = match &magic {
            MAGIC => packed(file, len, root)?,
            DELTA | HYBRID => {
                let prefix = prefix(&file)?;
                check_hash(&prefix, root)?;
                (
                    Pinned {
                        active: Active::default(),
                        file,
                        prefix,
                        buckets: None,
                    },
                    len,
                )
            }
            _ => return Err(Error::Invalid("unknown disk QZI format".into())),
        };
        let version = match &source.prefix[..8] {
            b"QZIDSK01" => 1,
            b"QZIDSK02" => 2,
            _ => return Err(Error::Invalid("unknown QZI payload format".into())),
        };
        let active = source.active.clone();
        let buckets = source.buckets.as_ref().map_or(0, Vec::len);
        let index = DiskQzi::open_read_at(source, logical, &archive.source)?;
        Ok(Self {
            root,
            version,
            active,
            buckets,
            index,
        })
    }

    pub fn batch(&self) -> Result<std::sync::Arc<pages::QueryPages>> {
        let mut active = self
            .active
            .lock()
            .map_err(|_| Error::Invalid("QZI batch poisoned".into()))?;
        if let Some(cache) = active.upgrade() {
            return Ok(cache);
        }
        let cache = std::sync::Arc::new(pages::QueryPages::new(self.buckets, 8 << 20));
        *active = std::sync::Arc::downgrade(&cache);
        Ok(cache)
    }

    pub fn blocks(&self, term: &str) -> Result<Vec<usize>> {
        if term.chars().count() == 3 {
            self.index
                .postings(term)?
                .block_ids
                .into_iter()
                .map(position)
                .collect()
        } else {
            self.index
                .candidates(term)?
                .into_iter()
                .map(|range| position(range.logical_offset / BLOCK as u64))
                .collect()
        }
    }
}

#[test]
fn verify_all_buckets_before_publication() {
    let temp = tempfile::tempdir().unwrap();
    let src = temp.path().join("text");
    std::fs::write(&src, "This is a test").unwrap();
    let archive = Archive::build(&src, &temp.path().join("store")).unwrap();
    let path = temp.path().join("index");
    let len = qzt::build_disk_qzi(&archive.source, &path)
        .unwrap()
        .index_bytes;
    let raw = std::fs::read(&path).unwrap();
    assert!(raw.starts_with(HYBRID));
    let pin = blake3(&raw[..PREFIX]);
    std::fs::copy(&path, temp.path().join(name(&pin))).unwrap();
    let current = Hints::open(temp.path(), &archive, pin).unwrap();
    assert_eq!(current.version, 2);
    assert_eq!(current.blocks("test").unwrap(), [0]);

    // A single block uses only delta lists. These buckets are valid in
    // both versions, but the directory checksum and its pin must change.
    let mut old = raw.clone();
    old[..8].copy_from_slice(DELTA);
    let checksum = blake3(&old[..PREFIX - 32]);
    old[PREFIX - 32..PREFIX].copy_from_slice(&checksum);
    let old_pin = blake3(&old[..PREFIX]);
    std::fs::write(temp.path().join(name(&old_pin)), &old).unwrap();
    let previous = Hints::open(temp.path(), &archive, old_pin).unwrap();
    assert_eq!(previous.version, 1);
    assert_eq!(previous.blocks("test").unwrap(), [0]);
    let verify = || {
        let mut out = tempfile::tempfile().unwrap();
        let (_, digest) = pack(&File::open(&path).unwrap(), len, &archive, &mut out)?;
        assert_eq!(digest, recovery::digest(&out)?);
        Ok::<_, Error>(())
    };
    verify().unwrap();
    std::fs::write(&path, old).unwrap();
    assert!(verify().is_err());
    let mut bytes = raw;
    bytes.push(0);
    std::fs::write(&path, &bytes).unwrap();
    assert!(verify().is_err());
    bytes.pop();
    *bytes.last_mut().unwrap() ^= 1;
    std::fs::write(&path, bytes).unwrap();
    assert!(verify().is_err());
}

#[test]
fn packed_hybrid_intersects_dense_and_sparse_lists_across_a_boundary() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().join("store");
    let src = temp.path().join("text");
    // 25 block IDs beat a 24-byte bitmap. The final 'y' is in block 25.
    std::fs::write(&src, "x".repeat(25 * BLOCK) + "y").unwrap();
    let archive = Archive::build(&src, &dir).unwrap();
    let receipt = Archive::index_qzi(&dir, archive.pin()).unwrap();
    let root = crate::evidence::from_hex(&receipt.qzi_root_blake3).unwrap();
    let hints = Hints::open(&dir, &archive, root).unwrap();
    assert_eq!(hints.version, 2);
    assert_eq!(hints.blocks("xxx").unwrap(), (0..25).collect::<Vec<_>>());
    assert_eq!(hints.blocks("xxxy").unwrap(), [24]);
    assert_eq!(hints.blocks("xxxa").unwrap(), [] as [usize; 0]);
}
