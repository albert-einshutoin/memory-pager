//! A Memory Pager store: one `.qzt` evidence container plus a derived index.
//!
//! The `.qzt` file holds the original bytes and is never rewritten by
//! retrieval work. `index.json` is derived data (passages, terms, refs) and can
//! be rebuilt from the container at any time ([`Store::reindex`]).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::embed::{self, Embedder, EmbedderInfo, TextKind};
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
/// Index format version. v2 added the optional `embedding` section; older
/// indexes are not read, only rebuilt by [`Store::reindex`].
pub const INDEX_FORMAT_VERSION: u32 = 2;
/// Reciprocal rank fusion constant for [`Ranker::Hybrid`] (Cormack et al.).
pub const RRF_K: f64 = 60.0;

/// Derived index over one evidence container.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Index {
    pub format: String,
    pub format_version: u32,
    pub evidence: EvidenceFile,
    pub indexer: IndexerInfo,
    pub documents: Vec<DocumentRecord>,
    pub passages: Vec<PassageRecord>,
    /// Passage vectors and the embedder that made them, if any.
    pub embedding: Option<EmbeddingIndex>,
}

/// Passage vectors (one per passage, in passage order) plus the identity of
/// the embedder that produced them.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EmbeddingIndex {
    pub embedder: EmbedderInfo,
    pub vectors: Vec<Vec<f32>>,
}

/// How [`Store::search`] ranks passages.
#[derive(Clone, Copy)]
pub enum Ranker<'a> {
    /// BM25 over the lexical terms.
    Lexical,
    /// Cosine similarity between the query vector and passage vectors.
    Semantic(&'a dyn Embedder),
    /// Reciprocal rank fusion of the lexical and semantic rankings.
    Hybrid(&'a dyn Embedder),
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
    /// immutable, so ingest never replaces an existing store. With an
    /// `embedder`, every passage is also embedded and the vectors are stored
    /// with the embedder's identity.
    pub fn ingest(input: &Path, store_dir: &Path, embedder: Option<&dyn Embedder>) -> Result<Self> {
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
        // Each verified snippet read decompresses every chunk it touches.
        let container = qzt::WriterBuilder::new()
            .options(qzt::WriterOptions {
                chunker: qzt::ChunkerOptions {
                    target_chunk_size: 64 * 1024,
                    max_chunk_size: 256 * 1024,
                },
                ..Default::default()
            })
            .document_spans(spans)
            .pack(&packed)?;
        let container_id = qzt::QztReader::open(&container)?.info().container_id;
        let evidence_file = EvidenceFile {
            file: QZT_FILE.to_owned(),
            container_id,
            file_blake3: evidence::blake3(&container),
            qzt_version: qzt::version().to_owned(),
        };
        let texts: Vec<&str> = sources.iter().map(|(_, text)| text.as_str()).collect();
        let index = build_index(evidence_file, documents, &texts, embedder)?;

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
        if let Some(embedding) = &index.embedding {
            let dims = embedding.embedder.dims;
            if embedding.vectors.len() != index.passages.len()
                || embedding.vectors.iter().any(|vector| vector.len() != dims)
            {
                return Err(Error::UnsupportedIndex(
                    "embedding vectors do not match the passages".to_owned(),
                ));
            }
        }
        let reader = open_evidence(store_dir, &index.evidence, &index.documents)?;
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

    /// Rebuilds `index.json` from the documents in `evidence.qzt`, each read
    /// back through `read_document_verified`, re-segmenting and re-embedding
    /// them with `embedder` (or none). The `.qzt` file is not touched.
    ///
    /// Only the index's evidence identity and document list are read, and
    /// both must match the container exactly (file hash, container id, and
    /// the container's own Document Index), so this also upgrades an index
    /// written by another indexer, embedder or index format version, but
    /// never replaces `index.json` with one that drops or moves a document.
    pub fn reindex(store_dir: &Path, embedder: Option<&dyn Embedder>) -> Result<Self> {
        /// The fields every index format version shares.
        #[derive(Deserialize)]
        struct Anchor {
            format: String,
            evidence: EvidenceFile,
            documents: Vec<DocumentRecord>,
        }
        let index_path = store_dir.join(INDEX_FILE);
        let anchor: Anchor =
            serde_json::from_slice(&fs::read(&index_path).map_err(io_at(&index_path))?)?;
        if anchor.format != INDEX_FORMAT {
            return Err(Error::UnsupportedIndex(anchor.format));
        }
        let reader = open_evidence(store_dir, &anchor.evidence, &anchor.documents)?;
        let texts = anchor
            .documents
            .iter()
            .map(|doc| {
                let bytes =
                    reader.read_document_verified(&doc.doc_id, &checksum_from(doc.blake3))?;
                String::from_utf8(bytes).map_err(|_| Error::SnippetNotUtf8 {
                    doc_id: doc.doc_id.clone(),
                })
            })
            .collect::<Result<Vec<_>>>()?;
        let texts: Vec<&str> = texts.iter().map(String::as_str).collect();
        let index = build_index(anchor.evidence, anchor.documents, &texts, embedder)?;
        write_atomic(&index_path, &serde_json::to_vec_pretty(&index)?)?;
        Self::open(store_dir)
    }

    /// Identity of the embedder that made the index vectors, if any.
    pub fn embedder_info(&self) -> Option<&EmbedderInfo> {
        self.index
            .embedding
            .as_ref()
            .map(|embedding| &embedding.embedder)
    }

    /// Ranks passages for `query` with `ranker` and returns at most `limit`
    /// hits, best first.
    ///
    /// Semantic and hybrid ranking fail with [`Error::NoEmbeddings`] when the
    /// index has no vectors, and with [`Error::EmbedderMismatch`] unless the
    /// query embedder's identity equals the one recorded in the index.
    pub fn search(&self, query: &str, limit: usize, ranker: Ranker<'_>) -> Result<Vec<Hit>> {
        let order = match ranker {
            Ranker::Lexical => self.lexical(query),
            Ranker::Semantic(embedder) => self.semantic(query, embedder)?,
            Ranker::Hybrid(embedder) => {
                reciprocal_rank_fusion(&[self.lexical(query), self.semantic(query, embedder)?])
            }
        };
        Ok(order
            .into_iter()
            .take(limit)
            .map(|(index, score)| Hit {
                evidence: self.index.passages[index].evidence.clone(),
                score,
            })
            .collect())
    }

    fn lexical(&self, query: &str) -> Vec<(usize, f64)> {
        Bm25::new(self.index.passages.iter().map(|p| &p.terms)).rank(query)
    }

    fn semantic(&self, query: &str, embedder: &dyn Embedder) -> Result<Vec<(usize, f64)>> {
        let embedding = self.index.embedding.as_ref().ok_or(Error::NoEmbeddings)?;
        if embedder.info() != &embedding.embedder {
            return Err(Error::EmbedderMismatch {
                index: embedding.embedder.describe(),
                query: embedder.info().describe(),
            });
        }
        let query = embed_checked(embedder, &[query], TextKind::Query)?.remove(0);
        let mut scored: Vec<(usize, f64)> = embedding
            .vectors
            .iter()
            .enumerate()
            .map(|(index, vector)| (index, f64::from(embed::cosine(&query, vector))))
            .collect();
        sort_ranked(&mut scored);
        Ok(scored)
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

/// Segments documents, extracts lexical terms and (optionally) embeds every
/// passage. `texts[i]` is the verified text of `documents[i]`.
fn build_index(
    evidence_file: EvidenceFile,
    documents: Vec<DocumentRecord>,
    texts: &[&str],
    embedder: Option<&dyn Embedder>,
) -> Result<Index> {
    let container_id = evidence_file.container_id;
    let mut passages = Vec::new();
    let mut passage_texts = Vec::new();
    for (doc, text) in documents.iter().zip(texts) {
        for range in segment::passages(text) {
            let passage = &text[range.clone()];
            passages.push(PassageRecord {
                evidence: EvidenceRef {
                    container_id,
                    doc_id: doc.doc_id.clone(),
                    offset: doc.offset + range.start as u64,
                    length: passage.len() as u64,
                    blake3: evidence::blake3(passage.as_bytes()),
                },
                terms: lexical::term_counts(passage),
            });
            passage_texts.push(passage);
        }
    }
    let embedding = embedder
        .map(|embedder| {
            Ok::<_, Error>(EmbeddingIndex {
                embedder: embedder.info().clone(),
                vectors: embed_checked(embedder, &passage_texts, TextKind::Document)?,
            })
        })
        .transpose()?;
    Ok(Index {
        format: INDEX_FORMAT.to_owned(),
        format_version: INDEX_FORMAT_VERSION,
        evidence: evidence_file,
        indexer: IndexerInfo::lexical(),
        documents,
        passages,
        embedding,
    })
}

/// Embeds `texts`, refusing output whose shape disagrees with the embedder's
/// declared identity.
fn embed_checked(embedder: &dyn Embedder, texts: &[&str], kind: TextKind) -> Result<Vec<Vec<f32>>> {
    let vectors = embedder.embed(texts, kind)?;
    let dims = embedder.info().dims;
    if vectors.len() != texts.len() || vectors.iter().any(|vector| vector.len() != dims) {
        return Err(Error::Embedding(format!(
            "{} returned vectors of the wrong count or length",
            embedder.info().name
        )));
    }
    Ok(vectors)
}

/// Sorts best first, ties broken by passage index.
fn sort_ranked(ranked: &mut [(usize, f64)]) {
    ranked.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
}

/// Fuses rankings: each passage scores `sum 1 / (RRF_K + rank)` over the
/// rankings it appears in (rank starts at 1).
fn reciprocal_rank_fusion(rankings: &[Vec<(usize, f64)>]) -> Vec<(usize, f64)> {
    let mut fused: HashMap<usize, f64> = HashMap::new();
    for ranking in rankings {
        for (rank, (index, _)) in ranking.iter().enumerate() {
            *fused.entry(*index).or_insert(0.0) += 1.0 / (RRF_K + (rank + 1) as f64);
        }
    }
    let mut fused: Vec<(usize, f64)> = fused.into_iter().collect();
    sort_ranked(&mut fused);
    fused
}

/// Reads the `.qzt` file named by `evidence`, checks its BLAKE3 and
/// container id against the index, and checks `documents` against the
/// container's Document Index.
fn open_evidence(
    store_dir: &Path,
    expected: &EvidenceFile,
    documents: &[DocumentRecord],
) -> Result<qzt::QztReader> {
    let qzt_path = store_dir.join(&expected.file);
    let bytes = fs::read(&qzt_path).map_err(io_at(&qzt_path))?;
    let actual = evidence::blake3(&bytes);
    if actual != expected.file_blake3 {
        return Err(Error::StoreIdentityMismatch {
            expected: to_hex(&expected.file_blake3),
            actual: to_hex(&actual),
        });
    }
    let details = qzt::open_skeleton_details(&bytes)?;
    let reader = qzt::QztReader::open(bytes)?;
    let info = reader.info();
    if info.container_id != expected.container_id {
        return Err(Error::ContainerMismatch {
            expected: to_hex(&expected.container_id),
            actual: to_hex(&info.container_id),
        });
    }
    let container = details
        .document_index
        .ok_or_else(|| Error::DocumentListMismatch("the container has no Document Index".into()))?;
    check_documents(documents, &container.documents, info.original_size)?;
    Ok(reader)
}

/// Requires `documents` to equal the container's Document Index entry for
/// entry, and both to tile the content: no duplicates, each starting where
/// the previous one ended, the last ending at `content_len`.
fn check_documents(
    documents: &[DocumentRecord],
    container: &[qzt::DocumentEntry],
    content_len: u64,
) -> Result<()> {
    let mismatch = |reason: String| Err(Error::DocumentListMismatch(reason));
    if documents.len() != container.len() {
        return mismatch(format!(
            "{} documents listed, the container has {}",
            documents.len(),
            container.len()
        ));
    }
    let mut seen = HashSet::new();
    let mut end = 0_u64;
    for (doc, entry) in documents.iter().zip(container) {
        if !seen.insert(doc.doc_id.as_str()) {
            return mismatch(format!("{} is listed twice", doc.doc_id));
        }
        let same = doc.doc_id == entry.doc_id
            && doc.offset == entry.logical_offset
            && doc.length == entry.byte_length
            && entry.checksum.algorithm == "blake3"
            && doc.blake3 == entry.checksum.value;
        if !same {
            return mismatch(format!(
                "{}@{}+{} where the container has {}@{}+{}",
                doc.doc_id,
                doc.offset,
                doc.length,
                entry.doc_id,
                entry.logical_offset,
                entry.byte_length
            ));
        }
        if doc.offset != end {
            return mismatch(format!(
                "{} starts at {}, not at {end}",
                doc.doc_id, doc.offset
            ));
        }
        end = doc
            .offset
            .checked_add(doc.length)
            .ok_or_else(|| Error::DocumentListMismatch(format!("{} overflows", doc.doc_id)))?;
    }
    if end != content_len {
        return mismatch(format!("documents cover {end} bytes of {content_len}"));
    }
    Ok(())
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
