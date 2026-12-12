//! A Memory Pager store: one `.qzt` evidence container plus a derived index.
//!
//! The `.qzt` file holds the original bytes and is never rewritten by
//! retrieval work. `index.json` is derived data (passages, terms, refs) and can
//! be rebuilt from the container at any time.

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::{Error, Result, io_at};
use crate::evidence::{self, EvidenceRef, checksum_from, to_hex};
use crate::lexical::{self, Bm25};
use crate::segment;

/// Evidence container file name inside a store directory.
pub const QZT_FILE: &str = "evidence.qzt";
/// Index file name inside a store directory.
pub const INDEX_FILE: &str = "index.json";
/// Index format tag.
pub const INDEX_FORMAT: &str = "memory-pager-index";
/// Index format version.
pub const INDEX_FORMAT_VERSION: u32 = 1;

/// Derived index over one evidence container.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Index {
    pub format: String,
    pub format_version: u32,
    pub evidence: EvidenceFile,
    pub indexer: IndexerInfo,
    pub documents: Vec<DocumentRecord>,
    pub passages: Vec<PassageRecord>,
}

/// Identity of the `.qzt` file the index was built from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EvidenceFile {
    pub file: String,
    #[serde(with = "crate::evidence::hex16")]
    pub container_id: [u8; 16],
    /// BLAKE3 of the whole `.qzt` file.
    #[serde(with = "crate::evidence::hex32")]
    pub file_blake3: [u8; 32],
    pub qzt_version: String,
}

/// Which retrieval model produced the passage features. For embeddings this
/// carries model id, version, dimensions and preprocessing; a change means
/// re-index, never a rewrite of the `.qzt`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IndexerInfo {
    pub kind: String,
    pub model: String,
    pub model_version: String,
    pub tokenizer: String,
    pub segmenter: String,
}

impl IndexerInfo {
    /// The lexical BM25 indexer shipped with the skeleton.
    pub fn lexical() -> Self {
        Self {
            kind: "lexical".to_owned(),
            model: "bm25".to_owned(),
            model_version: format!("k1={},b={}", lexical::BM25_K1, lexical::BM25_B),
            tokenizer: lexical::TOKENIZER.to_owned(),
            segmenter: format!("{}/max={}", segment::SEGMENTER, segment::MAX_PASSAGE_BYTES),
        }
    }
}

impl IndexerInfo {
    /// One-line identity, e.g. `lexical/bm25@k1=1.2,b=0.75 tok=... seg=...`.
    pub fn describe(&self) -> String {
        format!(
            "{}/{}@{} tok={} seg={}",
            self.kind, self.model, self.model_version, self.tokenizer, self.segmenter
        )
    }
}

/// One ingested document, mirroring its QZT Document Index entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocumentRecord {
    pub doc_id: String,
    pub offset: u64,
    pub length: u64,
    #[serde(with = "crate::evidence::hex32")]
    pub blake3: [u8; 32],
}

impl DocumentRecord {
    fn contains(&self, evidence: &EvidenceRef) -> bool {
        let doc_end = self.offset.checked_add(self.length);
        matches!((evidence.end(), doc_end), (Some(end), Some(doc_end))
            if evidence.offset >= self.offset && end <= doc_end)
    }
}

/// One retrievable passage: an evidence ref plus its lexical features.
/// The index holds no passage text; text always comes from a verified read.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PassageRecord {
    pub evidence: EvidenceRef,
    pub terms: BTreeMap<String, u32>,
}

/// A ranked passage.
#[derive(Debug, Clone, PartialEq)]
pub struct Hit {
    pub evidence: EvidenceRef,
    pub score: f64,
}

/// An opened store whose index is bound to its evidence file.
pub struct Store {
    dir: PathBuf,
    index: Index,
    reader: qzt::QztReader,
}

impl Store {
    /// Ingests every regular file under `input` (recursively, path order) as
    /// one UTF-8 document, packs them into `<store>/evidence.qzt`, writes
    /// `<store>/index.json`, then reopens the store with identity checks.
    ///
    /// `store_dir` must not exist or must be empty: a written container is
    /// immutable, so ingest never replaces an existing store.
    pub fn ingest(input: &Path, store_dir: &Path) -> Result<Self> {
        fs::create_dir_all(store_dir).map_err(io_at(store_dir))?;
        let has_entries = fs::read_dir(store_dir)
            .map_err(io_at(store_dir))?
            .next()
            .is_some();
        if has_entries {
            return Err(Error::StoreNotEmpty {
                path: store_dir.to_owned(),
            });
        }
        let store_canonical = fs::canonicalize(store_dir).map_err(io_at(store_dir))?;
        let sources = collect_documents(input, &store_canonical)?;
        let mut packed = Vec::new();
        let mut spans = Vec::with_capacity(sources.len());
        let mut documents = Vec::with_capacity(sources.len());
        for (doc_id, text) in &sources {
            let offset = packed.len() as u64;
            packed.extend_from_slice(text.as_bytes());
            spans.push(qzt::DocumentSpan::new(
                doc_id.clone(),
                offset,
                text.len() as u64,
            ));
            documents.push(DocumentRecord {
                doc_id: doc_id.clone(),
                offset,
                length: text.len() as u64,
                blake3: evidence::blake3(text.as_bytes()),
            });
        }
        let container = qzt::WriterBuilder::new()
            .document_spans(spans)
            .pack(&packed)?;
        let container_id = qzt::QztReader::open(&container)?.info().container_id;

        let passages = sources
            .iter()
            .zip(&documents)
            .flat_map(|((doc_id, text), doc)| {
                segment::passages(text).into_iter().map(move |range| {
                    let bytes = &text.as_bytes()[range.clone()];
                    PassageRecord {
                        evidence: EvidenceRef {
                            container_id,
                            doc_id: doc_id.clone(),
                            offset: doc.offset + range.start as u64,
                            length: bytes.len() as u64,
                            blake3: evidence::blake3(bytes),
                        },
                        terms: lexical::term_counts(&text[range]),
                    }
                })
            })
            .collect();
        let index = Index {
            format: INDEX_FORMAT.to_owned(),
            format_version: INDEX_FORMAT_VERSION,
            evidence: EvidenceFile {
                file: QZT_FILE.to_owned(),
                container_id,
                file_blake3: evidence::blake3(&container),
                qzt_version: qzt::version().to_owned(),
            },
            indexer: IndexerInfo::lexical(),
            documents,
            passages,
        };

        write_atomic(&store_dir.join(QZT_FILE), &container)?;
        write_atomic(
            &store_dir.join(INDEX_FILE),
            &serde_json::to_vec_pretty(&index)?,
        )?;
        Self::open(store_dir)
    }

    /// Opens a store, refusing it unless the index format is supported, the
    /// indexer matches this build exactly, the `.qzt` file hash matches the
    /// index, and the container id agrees.
    pub fn open(store_dir: &Path) -> Result<Self> {
        let index_path = store_dir.join(INDEX_FILE);
        let index: Index =
            serde_json::from_slice(&fs::read(&index_path).map_err(io_at(&index_path))?)?;
        if index.format != INDEX_FORMAT || index.format_version != INDEX_FORMAT_VERSION {
            return Err(Error::UnsupportedIndex(format!(
                "{} v{}",
                index.format, index.format_version
            )));
        }
        let expected = IndexerInfo::lexical();
        if index.indexer != expected {
            return Err(Error::IndexerMismatch {
                expected: expected.describe(),
                actual: index.indexer.describe(),
            });
        }
        let qzt_path = store_dir.join(&index.evidence.file);
        let bytes = fs::read(&qzt_path).map_err(io_at(&qzt_path))?;
        let actual = evidence::blake3(&bytes);
        if actual != index.evidence.file_blake3 {
            return Err(Error::StoreIdentityMismatch {
                expected: to_hex(&index.evidence.file_blake3),
                actual: to_hex(&actual),
            });
        }
        let reader = qzt::QztReader::open(bytes)?;
        let container_id = reader.info().container_id;
        if container_id != index.evidence.container_id {
            return Err(Error::ContainerMismatch {
                expected: to_hex(&index.evidence.container_id),
                actual: to_hex(&container_id),
            });
        }
        Ok(Self {
            dir: store_dir.to_owned(),
            index,
            reader,
        })
    }

    /// Store directory.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// The derived index.
    pub fn index(&self) -> &Index {
        &self.index
    }

    /// Ranks passages for `query` and returns at most `limit` hits.
    pub fn search(&self, query: &str, limit: usize) -> Vec<Hit> {
        let bm25 = Bm25::new(self.index.passages.iter().map(|p| &p.terms));
        bm25.rank(query)
            .into_iter()
            .take(limit)
            .map(|(index, score)| Hit {
                evidence: self.index.passages[index].evidence.clone(),
                score,
            })
            .collect()
    }

    /// A verifier that caches verified documents across refs.
    pub fn verifier(&self) -> Verifier<'_> {
        Verifier {
            store: self,
            documents: HashMap::new(),
        }
    }

    /// Verifies one ref; see [`Verifier::verify`].
    pub fn verify(&self, evidence: &EvidenceRef) -> Result<Vec<u8>> {
        self.verifier().verify(evidence)
    }
}

/// Verifies evidence refs against the container.
pub struct Verifier<'a> {
    store: &'a Store,
    documents: HashMap<String, Vec<u8>>,
}

impl Verifier<'_> {
    /// Returns the ref's bytes only if all of these hold:
    /// the ref names this container; its document is known and contains the
    /// range; `read_range_verified` matches the ref checksum;
    /// `read_document_verified` matches the document checksum; and the
    /// range bytes equal the same slice of the verified document.
    pub fn verify(&mut self, evidence: &EvidenceRef) -> Result<Vec<u8>> {
        let store = self.store;
        if evidence.container_id != store.index.evidence.container_id {
            return Err(Error::ContainerMismatch {
                expected: to_hex(&evidence.container_id),
                actual: to_hex(&store.index.evidence.container_id),
            });
        }
        let doc = store
            .index
            .documents
            .iter()
            .find(|doc| doc.doc_id == evidence.doc_id)
            .ok_or_else(|| Error::UnknownDocument(evidence.doc_id.clone()))?;
        if !doc.contains(evidence) {
            return Err(Error::RangeOutsideDocument {
                doc_id: doc.doc_id.clone(),
            });
        }
        let bytes = store.reader.read_range_verified(
            evidence.offset,
            evidence.length,
            &evidence.checksum(),
        )?;
        if !self.documents.contains_key(&doc.doc_id) {
            let verified = store
                .reader
                .read_document_verified(&doc.doc_id, &checksum_from(doc.blake3))?;
            self.documents.insert(doc.doc_id.clone(), verified);
        }
        let doc_bytes = &self.documents[&doc.doc_id];
        let start = usize::try_from(evidence.offset - doc.offset).map_err(|_| {
            Error::RangeOutsideDocument {
                doc_id: doc.doc_id.clone(),
            }
        })?;
        if doc_bytes.get(start..start + bytes.len()) != Some(bytes.as_slice()) {
            return Err(Error::DocumentRangeMismatch {
                doc_id: doc.doc_id.clone(),
            });
        }
        Ok(bytes)
    }
}

/// Reads every regular file under `root` as `(doc_id, text)`, sorted by id.
/// A single file is ingested as one document named by its file name.
/// The store directory itself is skipped; symlinks are not followed.
fn collect_documents(root: &Path, store_dir: &Path) -> Result<Vec<(String, String)>> {
    let mut paths = Vec::new();
    if root.is_file() {
        paths.push(root.to_owned());
    } else {
        walk(root, store_dir, &mut paths)?;
    }
    let base = if root.is_file() {
        root.parent().unwrap_or(root)
    } else {
        root
    };
    let mut out = paths
        .into_iter()
        .map(|path| {
            let relative = path.strip_prefix(base).unwrap_or(&path);
            let doc_id = relative
                .components()
                .map(|part| part.as_os_str().to_str())
                .collect::<Option<Vec<_>>>()
                .ok_or_else(|| Error::NotUtf8 { path: path.clone() })?
                .join("/");
            let bytes = fs::read(&path).map_err(io_at(&path))?;
            let text = String::from_utf8(bytes).map_err(|_| Error::NotUtf8 { path })?;
            Ok((doc_id, text))
        })
        .collect::<Result<Vec<_>>>()?;
    out.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(out)
}

fn walk(dir: &Path, skip: &Path, out: &mut Vec<PathBuf>) -> Result<()> {
    if fs::canonicalize(dir).map_err(io_at(dir))? == skip {
        return Ok(());
    }
    for entry in fs::read_dir(dir).map_err(io_at(dir))? {
        let path = entry.map_err(io_at(dir))?.path();
        let kind = fs::symlink_metadata(&path)
            .map_err(io_at(&path))?
            .file_type();
        if kind.is_dir() {
            walk(&path, skip, out)?;
        } else if kind.is_file() {
            out.push(path);
        }
    }
    Ok(())
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let tmp = path.with_extension("tmp");
    fs::write(&tmp, bytes).map_err(io_at(&tmp))?;
    fs::rename(&tmp, path).map_err(io_at(path))
}
