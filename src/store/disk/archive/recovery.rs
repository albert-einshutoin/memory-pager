//! Rebuild only from independently identified evidence, never from index pages.
use super::{
    Archive, Error, File, INDEX, MAX_BYTES, Manifest, NamedTempFile, Path, Publication, QZT_FILE,
    QztFileReader, Read, Result, Source, blocks, index, index_stream, io_at, read_catalog, regular,
    to_hex,
};
use std::io::{self, Cursor, Seek};

// Keep one QZT chunk across reads so a logical block boundary never causes
// the chunk to be decoded again during index construction.
struct Original<'a> {
    source: &'a QztFileReader<Source>,
    next: usize,
    chunk: Cursor<Vec<u8>>,
}

impl Read for Original<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.chunk.position() == self.chunk.get_ref().len() as u64 {
            let Some(entry) = self.source.skeleton_details().chunk_entries.get(self.next) else {
                return Ok(0);
            };
            self.chunk = Cursor::new(
                self.source
                    .read_range(entry.logical_offset, entry.uncompressed_size)
                    .map_err(io::Error::other)?,
            );
            self.next += 1;
        }
        self.chunk.read(buf)
    }
}

fn rebuild(source: &QztFileReader<Source>, index: &mut File) -> Result<[u8; 32]> {
    let size = source.info().original_size;
    blocks(size)?;
    source.verify(qzt::VerifyLevel::Deep)?;
    let original = Original {
        source,
        next: 0,
        chunk: Cursor::default(),
    };
    index_stream(original, size, index, |_| Ok(()))
}

pub(in crate::store::disk) fn digest(mut file: &File) -> Result<[u8; 32]> {
    let path = QZT_FILE;
    let size = file.metadata().map_err(io_at(path))?.len();
    if size > MAX_BYTES * 2 {
        return Err(Error::Invalid("archive container exceeds 4 GiB".into()));
    }
    file.rewind().map_err(io_at(path))?;
    let mut hasher = blake3::Hasher::new();
    let n = io::copy(&mut file.take(size + 1), &mut hasher).map_err(io_at(path))?;
    if n != size {
        return Err(Error::Invalid("archive changed during hashing".into()));
    }
    Ok(*hasher.finalize().as_bytes())
}

pub(super) fn check_file(file: &File, expected: [u8; 32]) -> Result<()> {
    let actual = digest(file)?;
    if actual != expected {
        return Err(Error::StoreIdentityMismatch {
            expected: to_hex(&expected),
            actual: to_hex(&actual),
        });
    }
    Ok(())
}

impl Archive {
    /// Copy a pinned QZT byte for byte and construct a fresh v2 archive.
    pub fn import(input: &Path, dir: &Path, expected: [u8; 32]) -> Result<(Self, [u8; 32])> {
        let (file, size) = regular(input)?;
        if size > MAX_BYTES * 2 {
            return Err(Error::Invalid("archive container exceeds 4 GiB".into()));
        }
        let mut tx = Publication::new(dir, true)?;
        let mut copy = NamedTempFile::new_in(dir).map_err(io_at(dir))?;
        if io::copy(&mut file.take(size + 1), copy.as_file_mut()).map_err(io_at(input))? != size {
            return Err(Error::Invalid("archive changed during import".into()));
        }
        // Hash and decode the same open file. The temporary pathname
        // does not establish identity if it is replaced during import.
        check_file(copy.as_file(), expected)?;
        let source = Self::reader(copy.as_file().try_clone().map_err(io_at(dir))?, size)?;
        let mut index = NamedTempFile::new_in(dir).map_err(io_at(dir))?;
        let hashes = rebuild(&source, index.as_file_mut())?;
        let bytes = source.info().original_size;
        drop(source);
        tx.publish(QZT_FILE, copy, false)?;
        Self::publish(tx, index, bytes, hashes, expected)
    }

    /// Atomically restore a v2 index only if it reproduces the pinned digest table.
    pub fn reindex(dir: &Path, pin: [u8; 32]) -> Result<(Self, [u8; 32])> {
        let mut tx = Publication::new(dir, false)?;
        let raw = read_catalog(dir, Some(pin))?;
        let manifest: Manifest = serde_json::from_slice(&raw)?;
        if manifest.format != index::FORMAT {
            return Err(Error::Invalid("reindex requires a v2 archive".into()));
        }
        blocks(manifest.bytes)?;
        let qzt = dir.join(QZT_FILE);
        let (file, size) = regular(&qzt)?;
        let expected = digest(&file)?;
        let original = same_file::Handle::from_file(file.try_clone().map_err(io_at(&qzt))?)
            .map_err(io_at(&qzt))?;
        let source = Self::checked_source(file, size, &manifest)?;
        let mut index = NamedTempFile::new_in(dir).map_err(io_at(dir))?;
        if rebuild(&source, index.as_file_mut())? != manifest.hashes {
            return Err(Error::Invalid(
                "rebuilt index differs from pinned archive".into(),
            ));
        }
        let path = dir.join(INDEX);
        let exists = path.try_exists().map_err(io_at(&path))?;
        check_file(&regular(&qzt)?.0, expected)?;
        tx.publish_checked(INDEX, index, exists, || {
            read_catalog(dir, Some(pin))?;
            super::super::check_identity(&qzt, &original)
        })?;
        let archive = Self::open(dir, Some(pin))?;
        // The existing catalog already binds this exact index. Never
        // rewrite it during repair, even if a concurrent restore fails.
        tx.created.clear();
        #[cfg(unix)]
        File::open(dir)
            .and_then(|d| d.sync_all())
            .map_err(io_at(dir))?;
        Ok((archive, expected))
    }
}

// Optional sidecars must be derived from the same stable, pinned
// snapshot. Keep the writer lock and source handle through publication.
pub(super) struct Derived<'a> {
    pub archive: Archive,
    tx: Publication<'a>,
    original: same_file::Handle,
    expected: [u8; 32],
}

impl<'a> Derived<'a> {
    pub fn new(dir: &'a Path, pin: [u8; 32]) -> Result<Self> {
        let tx = Publication::new(dir, false)?;
        let qzt = dir.join(QZT_FILE);
        let (source, size) = regular(&qzt)?;
        let expected = digest(&source)?;
        let original = same_file::Handle::from_file(source.try_clone().map_err(io_at(&qzt))?)
            .map_err(io_at(&qzt))?;
        let raw = read_catalog(dir, Some(pin))?;
        let archive = Archive::from_source(dir, serde_json::from_slice(&raw)?, pin, source, size)?;
        Ok(Self {
            archive,
            tx,
            original,
            expected,
        })
    }

    pub fn publish(mut self, file: &str, tmp: NamedTempFile, hash: [u8; 32]) -> Result<()> {
        let dir = self.tx.dir;
        let qzt = dir.join(QZT_FILE);
        let current = || {
            check_file(&regular(&qzt)?.0, self.expected)?;
            read_catalog(dir, Some(self.archive.digest))?;
            super::super::check_identity(&qzt, &self.original)
        };
        let path = dir.join(file);
        check_file(tmp.as_file(), hash)?;
        if path.try_exists().map_err(io_at(&path))? {
            check_file(&regular(&path)?.0, hash)?;
            current()?;
        } else {
            self.tx.publish_checked(file, tmp, false, current)?;
            self.tx.created.clear();
            #[cfg(unix)]
            File::open(dir)
                .and_then(|d| d.sync_all())
                .map_err(io_at(dir))?;
        }
        Ok(())
    }
}
