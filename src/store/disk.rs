//! The catalog is the only publication point. Immutable files already opened
//! by another reader remain usable while a writer publishes a new generation.
pub mod collection;
mod history;
mod metadata;
pub use history::{Call, History, Lookup, Message, Record, Replay};
#[cfg(test)]
mod tests;
use super::{
    DocumentRecord, Embedder, EmbedderInfo, EmbeddingIndex, Error, EvidenceFile, EvidenceStore,
    INDEX_FILE, INDEX_FORMAT, INDEX_FORMAT_VERSION, Index, IndexerInfo, PassageRecord, QZT_FILE,
    Result, Store, build_index, check_documents, checksum_from, collect_documents, evidence, io_at,
    segment, to_hex, validate_vectors,
};
use same_file::Handle;
use serde::{Deserialize, Serialize};
use std::io::{Read, Write};
use std::time::{SystemTime, UNIX_EPOCH};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs,
    path::Path,
};

pub mod archive;

pub(super) const MAX_RAW: usize = 64 << 20;
const MAX_INDEX: usize = 256 << 20;
const MAX_CATALOG: usize = 8 << 20;
const MAX_FILES: usize = 4096;
const MAX_LAYERS: usize = 256;
pub(super) const MAX_ROWS: usize = 150_000;
pub(super) const MAX_TERMS: usize = 4_000_000;
const PAYLOAD_VERSION: &[u8; 4] = b"MPG1";

#[derive(Serialize, Deserialize, Clone)]
#[serde(deny_unknown_fields)]
pub(super) struct Layer {
    pub evidence: EvidenceFile,
    pub documents: Vec<DocumentRecord>,
    pub recorded_at: u64,
    // Only an explicit null means unbounded retention. A missing key must
    // never revive an expired revision when opening or rebuilding a store.
    #[serde(deserialize_with = "Option::deserialize")]
    pub expires_at: Option<u64>,
    /// Withdrawals of documents in this layer that have since been re-added.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    withdrawn: BTreeMap<String, u64>,
    #[serde(with = "crate::evidence::hex32")]
    pub payload: [u8; 32],
}

#[derive(Serialize, Deserialize, Clone)]
#[serde(deny_unknown_fields)]
pub(super) struct Catalog {
    pub format: String,
    pub format_version: u32,
    pub indexer: IndexerInfo,
    #[serde(deserialize_with = "Option::deserialize")]
    pub embedder: Option<EmbedderInfo>,
    pub layers: Vec<Layer>,
    pub deleted: BTreeMap<String, u64>,
}

pub(super) fn now() -> Result<u64> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .map_err(|_| Error::Invalid("system clock before epoch".into()))
}

fn invalid(message: &str) -> Error {
    Error::UnsupportedIndex(format!("{message}; re-index required"))
}

// Reindex consumes the catalog and original files. It cannot repair either.
fn invalid_source(message: &str) -> Error {
    Error::UnsupportedIndex(format!(
        "{message}. Check the v3 catalog and original QZT files"
    ))
}

pub(super) fn bound(value: usize, max: usize) -> Result<()> {
    if value > max {
        return Err(Error::Invalid(format!(
            "resource limit exceeded ({value} > {max})"
        )));
    }
    Ok(())
}

pub(super) fn read_file(path: &Path, max: usize) -> Result<Vec<u8>> {
    let meta = fs::symlink_metadata(path).map_err(io_at(path))?;
    if !meta.is_file() || meta.len() > max as u64 {
        return Err(Error::Invalid(format!(
            "expected regular file of at most {max} bytes: {}",
            path.display()
        )));
    }
    let mut bytes = Vec::new();
    fs::File::open(path)
        .map_err(io_at(path))?
        .take(max as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(io_at(path))?;
    bound(bytes.len(), max)?;
    Ok(bytes)
}

pub(super) fn lock(dir: &Path, new: bool) -> Result<fs::File> {
    if new {
        fs::create_dir_all(dir).map_err(io_at(dir))?;
    }
    if !fs::symlink_metadata(dir).map_err(io_at(dir))?.is_dir() {
        return Err(Error::Invalid("store must be a real directory".into()));
    }
    let path = dir.join(".write.lock");
    if new {
        for file in fs::read_dir(dir).map_err(io_at(dir))? {
            if file.map_err(io_at(dir))?.path() != path {
                return Err(Error::StoreNotEmpty { path: dir.into() });
            }
        }
    } else if !dir.join(INDEX_FILE).try_exists().map_err(io_at(dir))? {
        return Err(Error::Invalid(
            "missing catalog; restore from backup or migrate a v2 store to a fresh directory"
                .into(),
        ));
    }
    let file = match fs::File::create_new(&path) {
        Ok(file) => file,
        Err(e)
            if e.kind() == std::io::ErrorKind::AlreadyExists
                && fs::symlink_metadata(&path).map_err(io_at(&path))?.is_file() =>
        {
            fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(&path)
                .map_err(io_at(&path))?
        }
        Err(e) => return Err(io_at(&path)(e)),
    };
    file.try_lock()
        .map_err(|e| Error::Invalid(format!("cannot lock store: {e}")))?;
    if new {
        for entry in fs::read_dir(dir).map_err(io_at(dir))? {
            if entry.map_err(io_at(dir))?.path() != path {
                return Err(Error::StoreNotEmpty {
                    path: dir.to_owned(),
                });
            }
        }
    }
    Ok(file)
}

// The write lock is held until rollback completes. Only paths this transaction
// actually created may be removed. Once the catalog rename succeeds they
// belong to readers, even if the directory sync subsequently fails.
struct Publication<'a> {
    dir: &'a Path,
    created: Vec<(std::path::PathBuf, Option<Handle>)>,
    lock_file: fs::File,
}
impl Drop for Publication<'_> {
    fn drop(&mut self) {
        for (path, handle) in self.created.drain(..).rev() {
            if handle.is_some_and(|file| check_identity(&path, &file).is_err()) {
                eprintln!("leaving changed file in place: {}", path.display());
                continue;
            }
            if let Err(error) = fs::remove_file(&path) {
                eprintln!("cleanup {}: {error}", path.display());
            }
        }
        // A concurrently spawned child can temporarily share the descriptor.
        // Release explicitly instead of waiting for the last close.
        if let Err(error) = self.lock_file.unlock() {
            eprintln!("unlock {}: {error}", self.dir.display());
        }
    }
}
fn check_identity(path: &Path, original: &Handle) -> Result<()> {
    if !fs::symlink_metadata(path).map_err(io_at(path))?.is_file()
        || &Handle::from_path(path).map_err(io_at(path))? != original
    {
        return Err(Error::Invalid(format!(
            "file replaced before publication: {}",
            path.display()
        )));
    }
    Ok(())
}
impl<'a> Publication<'a> {
    fn new(dir: &'a Path, new: bool) -> Result<Self> {
        Ok(Self {
            dir,
            created: vec![],
            lock_file: lock(dir, new)?,
        })
    }
    fn write(&mut self, name: &str, bytes: &[u8], replace: bool) -> Result<()> {
        let dir = self.dir;
        let path = dir.join(name);
        let exists = path.try_exists().map_err(io_at(&path))?;
        if exists && !replace {
            if read_file(&path, bytes.len())? == bytes {
                return Ok(());
            }
            return Err(invalid_source("refusing to replace evidence"));
        }
        let mut tmp = tempfile::NamedTempFile::new_in(dir).map_err(io_at(dir))?;
        tmp.write_all(bytes).map_err(io_at(&path))?;
        self.publish(name, tmp, exists)
    }

    fn publish(&mut self, name: &str, tmp: tempfile::NamedTempFile, exists: bool) -> Result<()> {
        self.publish_checked(name, tmp, exists, || Ok(()))
    }

    fn publish_checked(
        &mut self,
        name: &str,
        mut tmp: tempfile::NamedTempFile,
        exists: bool,
        check: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        let dir = self.dir;
        let path = dir.join(name);
        tmp.as_file().sync_all().map_err(io_at(&path))?;
        // Every source and payload has been individually synced. Flush their
        // directory entries together before the single publication point.
        #[cfg(unix)]
        if name == INDEX_FILE {
            fs::File::open(dir)
                .and_then(|d| d.sync_all())
                .map_err(io_at(dir))?;
        }
        check()?;
        if name == INDEX_FILE {
            for (created, handle) in &self.created {
                if let Some(file) = handle {
                    check_identity(created, file)?;
                }
            }
        }
        // persist() renames a path. A replaced temporary path must neither
        // overwrite a committed index nor be removed by the temporary guard.
        let handle = Handle::from_file(tmp.as_file().try_clone().map_err(io_at(&path))?)
            .map_err(io_at(&path))?;
        if let Err(error) = check_identity(tmp.path(), &handle) {
            tmp.disable_cleanup(true);
            return Err(error);
        }
        if exists {
            tmp.persist(&path)
        } else {
            tmp.persist_noclobber(&path)
        }
        .map_err(|e| io_at(&path)(e.error))?;
        if name == INDEX_FILE {
            self.created.clear();
            #[cfg(unix)]
            fs::File::open(dir)
                .and_then(|d| d.sync_all())
                .map_err(|e| {
                    Error::Invalid(format!(
                        "catalog published but directory sync failed: {e}; inspect before retrying"
                    ))
                })?;
        } else if !exists {
            // Keep handles for the fixed archive pair through the final
            // digest pass without pinning hundreds of document layers.
            let handle = matches!(name, QZT_FILE | archive::INDEX).then_some(handle);
            self.created.push((path, handle));
        }
        Ok(())
    }
}

fn payload_name(digest: &[u8; 32]) -> String {
    format!("index-{}.bin", to_hex(digest))
}

fn evidence_name(hash: &[u8; 32], first: bool) -> String {
    if first {
        QZT_FILE.into()
    } else {
        format!("evidence-{}.qzt", to_hex(hash))
    }
}

fn docs(reader: &qzt::QztReader) -> Result<Vec<DocumentRecord>> {
    let entries = reader.documents().ok_or_else(|| {
        Error::DocumentListMismatch("missing Document Index; use qzt pack-docs".into())
    })?;
    bound(entries.len(), MAX_FILES)?;
    let records = entries
        .iter()
        .map(|entry| DocumentRecord {
            doc_id: entry.doc_id.clone(),
            offset: entry.logical_offset,
            length: entry.byte_length,
            blake3: entry.checksum.value,
        })
        .collect::<Vec<_>>();
    check_documents(&records, entries, reader.info().original_size)?;
    if records.is_empty()
        || records.iter().any(|d| {
            d.doc_id.is_empty() || d.doc_id.len() > 1024 || d.doc_id.chars().any(char::is_control)
        })
    {
        return Err(Error::DocumentListMismatch(
            "empty collection or invalid document id".into(),
        ));
    }
    Ok(records)
}

fn open_layer(
    dir: &Path,
    layer: &Layer,
    first: bool,
    raw_left: &mut usize,
) -> Result<qzt::QztReader> {
    let e = &layer.evidence;
    if e.file != evidence_name(&e.file_blake3, first) {
        return Err(invalid_source("invalid evidence filename"));
    }
    let bytes = read_file(&dir.join(&e.file), *raw_left)?;
    *raw_left -= bytes.len();
    check_hash(&bytes, e.file_blake3)?;
    let reader = qzt::QztReader::open(bytes)?;
    if reader.info().container_id != e.container_id {
        return Err(Error::ContainerMismatch {
            expected: to_hex(&e.container_id),
            actual: to_hex(&reader.info().container_id),
        });
    }
    if reader.info().original_size > MAX_RAW as u64 {
        return Err(invalid_source("oversize source"));
    }
    if docs(&reader)? != layer.documents {
        return Err(Error::DocumentListMismatch("metadata changed".into()));
    }
    Ok(reader)
}

fn check_hash(bytes: &[u8], expected: [u8; 32]) -> Result<()> {
    let actual = evidence::blake3(bytes);
    if actual != expected {
        return Err(Error::StoreIdentityMismatch {
            expected: to_hex(&expected),
            actual: to_hex(&actual),
        });
    }
    Ok(())
}

// A bounded zstd frame of binary passage metadata, then contiguous LE f32 rows.
// A fixed-size prefix binds the payload to the source and model, independent
// of which other containers have been added to the collection.
fn binding(layer: &Layer, catalog: &Catalog) -> Result<[u8; 32]> {
    Ok(evidence::blake3(&serde_json::to_vec(&(
        PAYLOAD_VERSION,
        INDEX_FORMAT_VERSION,
        &layer.evidence,
        &catalog.indexer,
        &catalog.embedder,
    ))?))
}
fn encode(index: &Index, binding: [u8; 32]) -> Result<Vec<u8>> {
    let metadata = metadata::encode(index)?;
    let compressed = zstd::bulk::compress(&metadata, 1).map_err(|e| invalid(&e.to_string()))?;
    let mut out = PAYLOAD_VERSION.to_vec();
    out.extend(binding);
    out.extend(
        u32::try_from(index.passages.len())
            .map_err(|_| invalid("row count"))?
            .to_le_bytes(),
    );
    out.extend_from_slice(
        &u32::try_from(compressed.len())
            .map_err(|_| invalid("metadata size"))?
            .to_le_bytes(),
    );
    out.extend_from_slice(&compressed);
    if let Some(emb) = &index.embedding {
        for value in emb.vectors.iter().flatten() {
            out.extend_from_slice(&value.to_le_bytes());
        }
    }
    bound(out.len(), MAX_INDEX)?;
    Ok(out)
}

fn decode(
    bytes: &[u8],
    layer: &Layer,
    catalog: &Catalog,
    metadata_left: &mut usize,
    rows_left: &mut usize,
) -> Result<Index> {
    let (header, body) = bytes
        .split_first_chunk::<44>()
        .ok_or_else(|| invalid("truncated header"))?;
    if &header[..4] != PAYLOAD_VERSION {
        return Err(invalid("unsupported payload version"));
    }
    if evidence::blake3(bytes) != layer.payload || header[4..36] != binding(layer, catalog)? {
        return Err(invalid("index digest or binding mismatch"));
    }
    let rows = u32::from_le_bytes(header[36..40].try_into().unwrap()) as usize;
    *rows_left = rows_left
        .checked_sub(rows)
        .ok_or_else(|| invalid("too many rows"))?;
    let n = u32::from_le_bytes(header[40..].try_into().unwrap()) as usize;
    let (frame, raw) = body
        .split_at_checked(n)
        .ok_or_else(|| invalid("truncated index"))?;
    let width = match &catalog.embedder {
        Some(info) => info
            .dims
            .checked_mul(4)
            .filter(|n| *n > 0 && *n <= 65536)
            .ok_or_else(|| invalid("dimensions"))?,
        None => 0,
    };
    if width.checked_mul(rows) != Some(raw.len()) {
        return Err(invalid("wrong vector length"));
    }
    if zstd::zstd_safe::find_frame_compressed_size(frame) != Ok(n) {
        return Err(invalid("expected one metadata frame"));
    }
    let size = zstd::zstd_safe::get_frame_content_size(frame)
        .ok()
        .flatten()
        .filter(|s| *s <= MAX_INDEX as u64)
        .ok_or_else(|| invalid("oversize metadata"))?;
    let size = usize::try_from(size).map_err(|_| invalid("size"))?;
    if !(rows * metadata::ROW_HEADER..=rows * metadata::MAX_ROW).contains(&size) {
        return Err(invalid("metadata size inconsistent with row count"));
    }
    *metadata_left = metadata_left
        .checked_sub(size)
        .ok_or_else(|| invalid("metadata exceeds collection limit"))?;
    let metadata = zstd::bulk::decompress(frame, size).map_err(|e| invalid(&e.to_string()))?;
    let passages = metadata::decode(&metadata, layer, rows)?;
    let embedding = if let Some(info) = &catalog.embedder {
        let vectors = raw
            .chunks_exact(width)
            .map(|row| {
                row.as_chunks::<4>()
                    .0
                    .iter()
                    .copied()
                    .map(f32::from_le_bytes)
                    .collect::<Vec<_>>()
            })
            .collect::<Vec<_>>();
        validate_vectors(&vectors, info, passages.len())?;
        Some(EmbeddingIndex {
            embedder: info.clone(),
            vectors,
        })
    } else {
        None
    };
    Ok(Index {
        format: INDEX_FORMAT.into(),
        format_version: INDEX_FORMAT_VERSION,
        evidence: layer.evidence.clone(),
        documents: layer.documents.clone(),
        indexer: catalog.indexer.clone(),
        passages,
        embedding,
    })
}

fn read_catalog(dir: &Path, pin: Option<[u8; 32]>) -> Result<Vec<u8>> {
    let bytes = read_file(&dir.join(INDEX_FILE), MAX_CATALOG)?;
    if let Some(expected) = pin {
        let actual = evidence::blake3(&bytes);
        if actual != expected {
            return Err(Error::CatalogMismatch {
                expected: to_hex(&expected),
                actual: to_hex(&actual),
            });
        }
    }
    Ok(bytes)
}

impl Catalog {
    fn new(embedder: Option<&dyn Embedder>) -> Self {
        Self {
            format: INDEX_FORMAT.into(),
            format_version: INDEX_FORMAT_VERSION,
            indexer: IndexerInfo::lexical(),
            embedder: embedder.map(|e| e.info().clone()),
            layers: vec![],
            deleted: BTreeMap::new(),
        }
    }

    fn read_pinned(dir: &Path, pin: Option<[u8; 32]>) -> Result<(Self, Vec<u8>)> {
        let bytes = read_catalog(dir, pin)?;
        Ok((Self::parse(&bytes)?, bytes))
    }

    fn parse(bytes: &[u8]) -> Result<Self> {
        let catalog: Self = serde_json::from_slice(bytes)?;
        if !matches!(catalog.format.as_str(), INDEX_FORMAT | history::FORMAT)
            || catalog.format_version != INDEX_FORMAT_VERSION
            || catalog.layers.is_empty()
        {
            return Err(invalid_source("expected a nonempty v3 catalog"));
        }
        bound(catalog.layers.len(), MAX_LAYERS)?;
        Ok(catalog)
    }

    fn require_mutable(&self) -> Result<()> {
        if self.format == history::FORMAT {
            return Err(Error::Invalid(
                "tool histories are append-only; use record".into(),
            ));
        }
        Ok(())
    }

    fn rebuild_layer(
        &self,
        tx: &mut Publication<'_>,
        layer: &mut Layer,
        reader: &qzt::QztReader,
        embedder: Option<&dyn Embedder>,
    ) -> Result<()> {
        reader.verify(qzt::VerifyLevel::Deep)?;
        let texts = layer
            .documents
            .iter()
            .map(|doc| {
                String::from_utf8(
                    reader.read_document_verified(&doc.doc_id, &checksum_from(doc.blake3))?,
                )
                .map_err(|_| Error::SnippetNotUtf8 {
                    doc_id: doc.doc_id.clone(),
                })
            })
            .collect::<Result<Vec<_>>>()?;
        let texts = texts.iter().map(String::as_str).collect::<Vec<_>>();
        self.history_call(layer, texts[0].as_bytes())?;
        let index = build_index(
            layer.evidence.clone(),
            layer.documents.clone(),
            &texts,
            embedder,
        )?;
        let bytes = encode(&index, binding(layer, self)?)?;
        layer.payload = evidence::blake3(&bytes);
        tx.write(&payload_name(&layer.payload), &bytes, true)
    }

    fn append(
        &mut self,
        tx: &mut Publication<'_>,
        bytes: &[u8],
        embedder: Option<&dyn Embedder>,
        expires_at: Option<u64>,
        replace: bool,
    ) -> Result<()> {
        let reader = qzt::QztReader::open(bytes)?;
        let documents = docs(&reader)?;
        let recorded_at = now()?;
        if expires_at.is_some_and(|v| v <= recorded_at) {
            return Err(Error::Invalid("expiry must be in the future".into()));
        }
        let hash = evidence::blake3(bytes);
        let evidence = EvidenceFile {
            file: evidence_name(&hash, self.layers.is_empty()),
            file_blake3: hash,
            container_id: reader.info().container_id,
            qzt_version: qzt::version().into(),
        };
        let mut layer = Layer {
            evidence,
            documents,
            recorded_at,
            expires_at,
            withdrawn: BTreeMap::new(),
            payload: [0; 32],
        };
        for doc in &layer.documents {
            let present = self.owner(&doc.doc_id, recorded_at).is_some();
            if replace && !present {
                return Err(Error::UnknownDocument(doc.doc_id.clone()));
            }
            if !replace && present {
                return Err(Error::Invalid(format!(
                    "{} already exists; use update",
                    doc.doc_id
                )));
            }
            if let Some(at) = self.deleted.remove(&doc.doc_id) {
                let old = self
                    .layers
                    .iter_mut()
                    .rev()
                    .find(|l| l.documents.iter().any(|d| d.doc_id == doc.doc_id))
                    .ok_or_else(|| invalid_source("orphan withdrawal"))?;
                old.withdrawn.insert(doc.doc_id.clone(), at);
            }
        }
        self.layers.push(layer.clone());
        self.validate_size()?;
        self.layers.pop();
        self.rebuild_layer(tx, &mut layer, &reader, embedder)?;
        tx.write(&layer.evidence.file, bytes, false)?;
        self.layers.push(layer);
        Ok(())
    }

    fn validate_size(&self) -> Result<()> {
        bound(self.layers.len(), MAX_LAYERS)?;
        self.validate_history()?;
        bound(
            self.layers.iter().map(|l| l.documents.len()).sum(),
            MAX_FILES,
        )?;
        if self
            .layers
            .iter()
            .any(|l| l.expires_at.is_some_and(|v| v <= l.recorded_at))
            || self.deleted.keys().any(|id| {
                !self
                    .layers
                    .iter()
                    .any(|l| l.documents.iter().any(|d| d.doc_id == *id))
            })
        {
            return Err(invalid_source("inconsistent retention metadata"));
        }
        let mut total = 0u64;
        let mut seen = HashSet::new();
        let mut newer = HashSet::new();
        for layer in self.layers.iter().rev() {
            for id in layer.withdrawn.keys() {
                if !newer.contains(id) || !layer.documents.iter().any(|d| d.doc_id == *id) {
                    return Err(invalid_source("inconsistent withdrawal history"));
                }
            }
            if !seen.insert(layer.evidence.container_id) {
                return Err(invalid_source("duplicate container id"));
            }
            for doc in &layer.documents {
                newer.insert(&doc.doc_id);
                total = total
                    .checked_add(doc.length)
                    .filter(|&n| n <= MAX_RAW as u64)
                    .ok_or_else(|| invalid_source("store exceeds 64 MiB raw limit"))?;
            }
        }
        Ok(())
    }

    // A later replacement shadows an older version even after it expires.
    pub(super) fn owner(&self, id: &str, at: u64) -> Option<usize> {
        if self.deleted.contains_key(id) {
            return None;
        }
        self.layers
            .iter()
            .rposition(|l| l.documents.iter().any(|d| d.doc_id == id))
            .filter(|&i| self.layers[i].expires_at.is_none_or(|end| end > at))
    }

    fn commit(self, mut tx: Publication<'_>) -> Result<Store> {
        let bytes = serde_json::to_vec(&self)?;
        bound(bytes.len(), MAX_CATALOG)?;
        let evidence = EvidenceStore::from_catalog(tx.dir, self, bytes)?;
        let store = Store::from_evidence(evidence)?;
        tx.write(INDEX_FILE, &store.evidence.catalog_bytes, true)?;
        Ok(store)
    }
}

/// Inputs to one append or replacement. A caller can bind the write to a snapshot.
#[derive(Clone, Copy)]
pub struct DocumentChange<'a> {
    pub input: &'a Path,
    pub replace: bool,
    pub doc_id: Option<&'a str>,
    pub expires_at: Option<u64>,
    pub exclude: &'a [String],
}

impl Store {
    pub fn ingest(input: &Path, dir: &Path, embedder: Option<&dyn Embedder>) -> Result<Self> {
        Self::ingest_excluding(input, dir, embedder, &[])
    }

    pub fn ingest_excluding(
        input: &Path,
        dir: &Path,
        embedder: Option<&dyn Embedder>,
        exclude: &[String],
    ) -> Result<Self> {
        let mut tx = Publication::new(dir, true)?;
        let data = pack(input, dir, exclude, 0, None)?;
        let mut catalog = Catalog::new(embedder);
        catalog.append(&mut tx, &data, embedder, None, false)?;
        catalog.commit(tx)
    }

    /// Import a separately authenticated, Document Index-bearing QZT snapshot.
    pub fn import(
        input: &Path,
        dir: &Path,
        expected: [u8; 32],
        embedder: Option<&dyn Embedder>,
    ) -> Result<Self> {
        let data = read_file(input, MAX_RAW * 2)?;
        check_hash(&data, expected)?;
        let mut tx = Publication::new(dir, true)?;
        let mut catalog = Catalog::new(embedder);
        catalog.append(&mut tx, &data, embedder, None, false)?;
        catalog.commit(tx)
    }

    /// Add one immutable layer. Only its new passages require inference.
    pub fn add(
        dir: &Path,
        input: &Path,
        embedder: Option<&dyn Embedder>,
        replace: bool,
        doc_id: Option<&str>,
        expires_at: Option<u64>,
        exclude: &[String],
    ) -> Result<Self> {
        Self::change(
            dir,
            None,
            embedder,
            DocumentChange {
                input,
                replace,
                doc_id,
                expires_at,
                exclude,
            },
        )
    }

    pub fn change(
        dir: &Path,
        pin: Option<[u8; 32]>,
        embedder: Option<&dyn Embedder>,
        change: DocumentChange<'_>,
    ) -> Result<Self> {
        let DocumentChange {
            input,
            replace,
            doc_id,
            expires_at,
            exclude,
        } = change;
        let mut tx = Publication::new(dir, false)?;
        let (mut catalog, _) = Catalog::read_pinned(dir, pin)?;
        catalog.require_mutable()?;
        if embedder.map(Embedder::info) != catalog.embedder.as_ref() {
            return Err(invalid("embedder changed"));
        }
        if doc_id.is_some() != (replace && input.is_file()) {
            return Err(Error::Invalid(
                "use --doc-id exactly for a single-file update".into(),
            ));
        }
        let data = pack(input, dir, exclude, catalog.layers.len(), doc_id)?;
        catalog.append(&mut tx, &data, embedder, expires_at, replace)?;
        catalog.commit(tx)
    }

    pub fn delete(dir: &Path, id: &str) -> Result<Self> {
        Self::delete_pinned(dir, id, None)
    }

    pub fn delete_pinned(dir: &Path, id: &str, pin: Option<[u8; 32]>) -> Result<Self> {
        let tx = Publication::new(dir, false)?;
        let (mut catalog, _) = Catalog::read_pinned(dir, pin)?;
        catalog.require_mutable()?;
        let at = now()?;
        if catalog.owner(id, at).is_none() {
            return Err(Error::UnknownDocument(id.into()));
        }
        catalog.deleted.insert(id.into(), at);
        catalog.commit(tx)
    }

    pub fn open(dir: &Path) -> Result<Self> {
        Self::open_pinned(dir, None)
    }

    pub fn open_pinned(dir: &Path, pin: Option<[u8; 32]>) -> Result<Self> {
        Self::from_evidence(EvidenceStore::open_pinned(dir, pin)?)
    }

    pub fn catalog_digest(&self) -> String {
        self.evidence.catalog_digest()
    }

    /// Reject stale snapshots before returning an agent response.
    pub fn check_current(&self) -> Result<()> {
        read_catalog(
            self.dir(),
            Some(evidence::blake3(&self.evidence.catalog_bytes)),
        )?;
        Ok(())
    }

    /// Compare caller-selected sources for the same assertion. Distinct
    /// current bytes require human review, regardless of relative timestamps.
    pub fn resolve(&self, documents: &[String]) -> Result<serde_json::Value> {
        use serde_json::json;
        let mut seen = HashSet::new();
        if !(1..=64).contains(&documents.len())
            || documents
                .iter()
                .any(|d| d.trim().is_empty() || !seen.insert(d))
        {
            return Err(Error::Invalid(
                "expected 1..64 distinct document ids".into(),
            ));
        }
        let catalog = &self.evidence.catalog;
        let at = now()?;
        let mut sources = Vec::new();
        let mut active = Vec::new();
        let mut verifier = self.verifier();
        for id in documents {
            let mut revisions = Vec::new();
            let deleted = catalog.deleted.get(id);
            // Immutable layer order decides ties even on a one-second clock.
            for (i, layer) in catalog.layers.iter().enumerate().rev() {
                let Some(doc) = layer.documents.iter().find(|d| &d.doc_id == id) else {
                    continue;
                };
                let reference = evidence::EvidenceRef {
                    container_id: layer.evidence.container_id,
                    doc_id: id.clone(),
                    offset: doc.offset,
                    length: doc.length,
                    blake3: doc.blake3,
                };
                verifier.verify(&reference)?;
                let withdrawn_at = if revisions.is_empty() {
                    deleted
                } else {
                    layer.withdrawn.get(id)
                };
                let state = if withdrawn_at.is_some() {
                    "withdrawn"
                } else if !revisions.is_empty() {
                    "superseded"
                } else if catalog.owner(id, at) == Some(i) {
                    active.push(doc.blake3);
                    "current"
                } else {
                    "expired"
                };
                revisions.push(json!({"state":state, "evidence":reference,
                    "recorded_at":layer.recorded_at, "expires_at":layer.expires_at, "withdrawn_at":withdrawn_at}));
            }
            sources.push(json!({"doc_id":id, "withdrawn_at":deleted, "revisions":revisions}));
        }
        let status = if active.windows(2).any(|w| w[0] != w[1]) {
            "conflict"
        } else if active.len() != documents.len() {
            "unknown"
        } else {
            "current"
        };
        Ok(
            json!({"schema":"memory-pager-resolution-v1", "catalog_blake3":self.catalog_digest(),
            "as_of":at, "status":status, "sources":sources}),
        )
    }

    fn from_evidence(evidence: EvidenceStore) -> Result<Self> {
        let catalog = &evidence.catalog;
        let expected = IndexerInfo::lexical();
        if catalog.indexer != expected {
            return Err(Error::IndexerMismatch {
                expected: expected.describe(),
                actual: catalog.indexer.describe(),
            });
        }
        let mut index = Index {
            format: INDEX_FORMAT.into(),
            format_version: INDEX_FORMAT_VERSION,
            evidence: catalog.layers[0].evidence.clone(),
            indexer: expected,
            documents: vec![],
            passages: vec![],
            embedding: catalog.embedder.clone().map(|embedder| EmbeddingIndex {
                embedder,
                vectors: vec![],
            }),
        };
        let mut bytes_left = MAX_INDEX;
        let mut metadata_left = MAX_INDEX;
        let mut index_bytes = 0;
        let at = now()?;
        let mut owners = HashMap::new();
        let mut rows_left = MAX_ROWS;
        for (i, l) in catalog.layers.iter().enumerate() {
            for d in &l.documents {
                owners.insert(&d.doc_id, i);
            }
        }
        for (i, layer) in catalog.layers.iter().enumerate() {
            let raw = read_file(&evidence.dir.join(payload_name(&layer.payload)), bytes_left)?;
            bytes_left -= raw.len();
            index_bytes += raw.len();
            let part = decode(&raw, layer, catalog, &mut metadata_left, &mut rows_left)?;
            let active = |id: &String| {
                owners.get(id) == Some(&i)
                    && !catalog.deleted.contains_key(id)
                    && layer.expires_at.is_none_or(|v| v > at)
            };
            index
                .documents
                .extend(part.documents.into_iter().filter(|d| active(&d.doc_id)));
            let mut vectors = part.embedding.map(|e| e.vectors.into_iter());
            for p in part.passages {
                let vector = vectors.as_mut().and_then(Iterator::next);
                if active(&p.evidence.doc_id) {
                    index.passages.push(p);
                    if let (Some(dst), Some(v)) = (&mut index.embedding, vector) {
                        dst.vectors.push(v);
                    }
                }
            }
        }
        Ok(Self {
            evidence,
            index,
            bm25: std::sync::OnceLock::new(),
            index_bytes,
        })
    }

    pub fn index_bytes(&self) -> usize {
        self.index_bytes
    }

    /// Migrate only a known v2 source, with a fresh destination. Never use
    /// the old index for automatic recovery after a catalog loss.
    pub fn migrate(source: &Path, dir: &Path, embedder: Option<&dyn Embedder>) -> Result<Self> {
        #[derive(Deserialize)]
        struct Anchor {
            format: String,
            format_version: u32,
            evidence: EvidenceFile,
            documents: Vec<DocumentRecord>,
        }
        if source
            .join(INDEX_FILE)
            .try_exists()
            .map_err(io_at(source))?
        {
            return Err(invalid("already a v3 store"));
        }
        let old = source.join("index.json");
        if !old.try_exists().map_err(io_at(&old))? {
            return Err(Error::Invalid(
                "missing catalog; restore the backup or import a trusted QZT into a fresh store"
                    .into(),
            ));
        }
        let anchor: Anchor = serde_json::from_slice(&read_file(&old, 512 << 20)?)?;
        if anchor.format != INDEX_FORMAT || anchor.format_version != 2 {
            return Err(invalid("unknown index version"));
        }
        let data = read_file(&source.join(QZT_FILE), MAX_RAW * 2)?;
        check_hash(&data, anchor.evidence.file_blake3)?;
        let reader = qzt::QztReader::open(&data)?;
        if anchor.evidence.file != QZT_FILE
            || reader.info().container_id != anchor.evidence.container_id
            || docs(&reader)? != anchor.documents
        {
            return Err(invalid("inconsistent v2 source"));
        }
        let mut tx = Publication::new(dir, true)?;
        let mut catalog = Catalog::new(embedder);
        catalog.append(&mut tx, &data, embedder, None, false)?;
        catalog.commit(tx)
    }

    /// Reconstruct derived files without consulting any previous index.
    pub fn reindex(dir: &Path, embedder: Option<&dyn Embedder>) -> Result<Self> {
        Self::reindex_pinned(dir, embedder, None)
    }

    /// Check the input catalog under the writer lock before rebuilding anything.
    /// A successful publication may have a different digest.
    pub fn reindex_pinned(
        dir: &Path,
        embedder: Option<&dyn Embedder>,
        pin: Option<[u8; 32]>,
    ) -> Result<Self> {
        let mut tx = Publication::new(dir, false)?;
        let (mut catalog, _) = Catalog::read_pinned(dir, pin)?;
        catalog.validate_size()?;
        if embedder.is_some() {
            catalog.require_mutable()?;
        }
        let mut raw_left = MAX_RAW * 2;
        catalog.indexer = IndexerInfo::lexical();
        catalog.embedder = embedder.map(|e| e.info().clone());
        for i in 0..catalog.layers.len() {
            let mut layer = catalog.layers[i].clone();
            let reader = open_layer(dir, &layer, i == 0, &mut raw_left)?;
            catalog.rebuild_layer(&mut tx, &mut layer, &reader, embedder)?;
            catalog.layers[i] = layer;
        }
        catalog.commit(tx)
    }

    pub fn describe(&self) -> Result<serde_json::Value> {
        Ok(serde_json::json!({
            "schema": "memory-pager-info-v1",
            "catalog_blake3": self.catalog_digest(),
            "catalog": self.evidence.catalog,
            "active_documents": self.index.documents,
            "passages": self.index.passages.len(),
            "index_bytes": self.index_bytes,
        }))
    }

    /// Copy only committed sources and their catalog. Restore by reindexing.
    pub fn backup(&self, destination: &Path) -> Result<()> {
        self.evidence.backup(destination)
    }
}

impl EvidenceStore {
    /// Validate the catalog and every original container without opening
    /// any search payload. The optional pin covers the exact catalog bytes.
    pub fn open_pinned(dir: &Path, pin: Option<[u8; 32]>) -> Result<Self> {
        let (catalog, bytes) = Catalog::read_pinned(dir, pin)?;
        Self::from_catalog(dir, catalog, bytes)
    }

    fn from_catalog(dir: &Path, catalog: Catalog, catalog_bytes: Vec<u8>) -> Result<Self> {
        catalog.validate_size()?;
        let mut raw_left = MAX_RAW * 2;
        let mut readers = HashMap::new();
        let mut stores = Vec::with_capacity(catalog.layers.len());
        for (i, layer) in catalog.layers.iter().enumerate() {
            stores.push(open_layer(dir, layer, i == 0, &mut raw_left)?);
            readers.insert(layer.evidence.container_id, i);
        }
        Ok(Self {
            dir: dir.into(),
            catalog,
            catalog_bytes,
            readers,
            stores,
        })
    }

    /// Digest of this snapshot, including any whitespace in the catalog.
    pub fn catalog_digest(&self) -> String {
        to_hex(&evidence::blake3(&self.catalog_bytes))
    }

    /// Verify each QZT layer and copy its original bytes, publishing the
    /// unchanged catalog last. Reindex the destination before searching.
    pub fn backup(&self, destination: &Path) -> Result<()> {
        let mut tx = Publication::new(destination, true)?;
        for (layer, reader) in self.catalog.layers.iter().zip(&self.stores) {
            reader.verify(qzt::VerifyLevel::Deep)?;
            let bytes = read_file(&self.dir.join(&layer.evidence.file), MAX_RAW * 2)?;
            check_hash(&bytes, layer.evidence.file_blake3)?;
            tx.write(&layer.evidence.file, &bytes, false)?;
        }
        tx.write(INDEX_FILE, &self.catalog_bytes, false)
    }
}

fn pack(
    input: &Path,
    dir: &Path,
    exclude: &[String],
    generation: usize,
    doc_id: Option<&str>,
) -> Result<Vec<u8>> {
    let sources = collect_documents(input, &fs::canonicalize(dir).map_err(io_at(dir))?, exclude)?;
    if sources.is_empty() {
        return Err(Error::Invalid("no eligible UTF-8 documents".into()));
    }
    bound(sources.len(), MAX_FILES)?;
    pack_documents(
        sources
            .iter()
            .map(|(id, text)| (doc_id.unwrap_or(id), text.as_str())),
        generation,
    )
}

fn pack_documents<'a>(
    sources: impl IntoIterator<Item = (&'a str, &'a str)>,
    generation: usize,
) -> Result<Vec<u8>> {
    let mut packed = Vec::new();
    let mut spans = Vec::new();
    for (id, text) in sources {
        bound(packed.len().saturating_add(text.len()), MAX_RAW)?;
        spans.push(qzt::DocumentSpan::new(
            id,
            packed.len() as u64,
            text.len() as u64,
        ));
        packed.extend_from_slice(text.as_bytes());
    }
    let mut writer = qzt::WriterBuilder::new().options(qzt::WriterOptions {
        chunker: qzt::ChunkerOptions {
            target_chunk_size: 64 * 1024,
            max_chunk_size: 256 * 1024,
        },
        ..Default::default()
    });
    if generation > 0 {
        // Equal bodies can recur in a new revision. Keep their refs distinct.
        let hash = evidence::blake3(&serde_json::to_vec(&(
            generation,
            evidence::blake3(&packed),
            spans
                .iter()
                .map(|s| (&s.doc_id, s.byte_length))
                .collect::<Vec<_>>(),
        ))?);
        writer = writer.container_id(hash[..16].try_into().unwrap());
    }
    Ok(writer.document_spans(spans).pack(&packed)?)
}
