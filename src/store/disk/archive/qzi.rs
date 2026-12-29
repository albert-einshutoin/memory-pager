//! Authenticated, optional trigram hints for semantic block selection.
use super::{
    Archive, BLOCK, Error, File, NamedTempFile, Path, Result, Source, check_hash, io_at, position,
    recovery, regular, to_hex,
};
use qzt::{DiskQzi, ReadAt};
use serde::Serialize;
use std::io::{self, BufReader, Read, Seek, SeekFrom};

// QZIDSK01 fixes the identity, bucket directory and its checksum in this
// prefix. Pin exactly the bytes the upstream reader will parse. The reader
// then authenticates individual buckets against the in-memory directory.
const PREFIX: usize = 64 + 16_384 * 40 + 32;
const _: () = assert!(DiskQzi::<Source>::BLOCK_BYTES == BLOCK as u64);

pub(super) struct Pinned {
    file: Source,
    prefix: Vec<u8>,
}

impl ReadAt for Pinned {
    fn read_exact_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        if offset < PREFIX as u64 {
            self.prefix.read_exact_at(offset, buf)
        } else {
            self.file.read_exact_at(offset, buf)
        }
    }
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
    /// BLAKE3 of the fixed directory prefix, including all bucket hashes.
    pub qzi_root_blake3: String,
    pub terms: u64,
    pub postings: u64,
    pub index_bytes: u64,
    pub scratch_bytes: u64,
}

// QZT validates the directory and all offsets at open, but checks bucket
// hashes lazily. Before publication, validate every bucket in order and
// hash those same bytes, so a damaged build cannot block a clean rebuild.
fn verify_build(file: &File, expected_len: u64, archive: &Archive) -> Result<([u8; 32], [u8; 32])> {
    let io = || io_at("disk QZI build");
    let len = file.metadata().map_err(io())?.len();
    if len != expected_len || len > super::MAX_BYTES * 2 {
        return Err(Error::Invalid("invalid disk QZI build size".into()));
    }
    let source = Source::from(file.try_clone().map_err(io())?);
    let directory = prefix(&source)?;
    let pinned = Pinned {
        file: source,
        prefix: directory.clone(),
    };
    DiskQzi::open_read_at(pinned, len, &archive.source)?;
    let mut hash = blake3::Hasher::new();
    hash.update(&directory);
    let root = *hash.finalize().as_bytes();
    let mut input = BufReader::with_capacity(128 << 10, file);
    input.seek(SeekFrom::Start(PREFIX as u64)).map_err(io())?;
    let mut offset = PREFIX;
    let mut bucket = Vec::new();
    for entry in directory[64..PREFIX - 32].as_chunks::<40>().0 {
        let end = position(u64::from_le_bytes(
            entry[..8].try_into().expect("fixed offset"),
        ))?;
        bucket.resize(end - offset, 0);
        input.read_exact(&mut bucket).map_err(io())?;
        check_hash(&bucket, entry[8..].try_into().expect("fixed digest"))?;
        hash.update(&bucket);
        offset = end;
    }
    Ok((root, *hash.finalize().as_bytes()))
}

impl Archive {
    /// Build disk QZI in a private working directory, preserving all existing indexes.
    pub fn index_qzi(dir: &Path, pin: [u8; 32]) -> Result<QziReceipt> {
        let build = recovery::Derived::new(dir, pin)?;
        let scratch = tempfile::tempdir_in(dir).map_err(io_at(dir))?;
        let path = scratch.path().join("trigrams.qzi");
        let stats = qzt::build_disk_qzi(&build.archive.source, &path)?;
        let file = File::options()
            .read(true)
            .write(true)
            .open(&path)
            .map_err(io_at(&path))?;
        let tmp = NamedTempFile::from_parts(
            file,
            tempfile::TempPath::try_from_path(&path).map_err(io_at(&path))?,
        );
        let (root, hash) = verify_build(tmp.as_file(), stats.index_bytes, &build.archive)?;
        build.publish(&name(&root), tmp, hash)?;
        Ok(QziReceipt {
            catalog_blake3: to_hex(&pin),
            qzi_root_blake3: to_hex(&root),
            terms: stats.terms,
            postings: stats.postings,
            index_bytes: stats.index_bytes,
            scratch_bytes: stats.scratch_bytes,
        })
    }
}

pub(super) struct Hints {
    pub root: [u8; 32],
    index: DiskQzi<Pinned>,
}

impl Hints {
    pub fn open(dir: &Path, archive: &Archive, root: [u8; 32]) -> Result<Self> {
        let (file, len) = regular(&dir.join(name(&root)))?;
        let file = Source::from(file);
        let prefix = prefix(&file)?;
        check_hash(&prefix, root)?;
        let index = DiskQzi::open_read_at(Pinned { file, prefix }, len, &archive.source)?;
        Ok(Self { root, index })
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
    let verify = || verify_build(&File::open(&path).unwrap(), len, &archive);
    assert_eq!(
        verify().unwrap().1,
        recovery::digest(&File::open(&path).unwrap()).unwrap()
    );
    let mut bytes = std::fs::read(&path).unwrap();
    bytes.push(0);
    std::fs::write(&path, &bytes).unwrap();
    assert!(verify().is_err());
    bytes.pop();
    *bytes.last_mut().unwrap() ^= 1;
    std::fs::write(&path, bytes).unwrap();
    assert!(verify().is_err());
}
