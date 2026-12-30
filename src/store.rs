//! Immutable evidence layers, a durable catalog and disposable indexes.
mod disk;
pub use disk::{Call, DocumentChange, History, Lookup, Message, Record, Replay};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::embed::{self, Embedder, EmbedderInfo, TextKind};
use crate::error::{Error, Result, io_at};
use crate::evidence::{self, EvidenceRef, checksum_from, to_hex};
use crate::lexical::{self, Bm25};
use crate::segment;

pub use disk::{archive, collection};

/// Evidence container file name inside a store directory.
pub const QZT_FILE: &str = "evidence.qzt";
/// Catalog file name inside a store directory.
pub const INDEX_FILE: &str = "catalog.json";
/// Index format tag.
pub const INDEX_FORMAT: &str = "memory-pager-index";
/// v3 separates the catalog from disposable payloads. Older
/// indexes are not read, only rebuilt by [`Store::reindex`].
pub const INDEX_FORMAT_VERSION: u32 = 3;
/// Reciprocal rank fusion constant for [`Ranker::Hybrid`] (Cormack et al.).
pub const RRF_K: f64 = 60.0;

/// Active passages. Use `Store::document_ref` to resolve document offsets.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Index {
    pub format: String,
    pub format_version: u32,
    /// Initial snapshot only. Each passage carries its own container id.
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
    /// BM25 for words and verified literal matches for identifier fragments.
    Lexical,
    /// Cosine similarity between the query vector and passage vectors.
    Semantic(&'a dyn Embedder),
    /// Reciprocal rank fusion with CJK and log ordering. Identifier fragments
    /// must match literally within the lexical candidate window.
    Hybrid(&'a dyn Embedder),
}

impl Ranker<'_> {
    pub(crate) fn potion_only(self) -> bool {
        matches!(self, Self::Semantic(e) if e.info().name == embed::registry::POTION)
    }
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
    /// Identity of the lexical BM25 indexer.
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
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Hit {
    pub evidence: EvidenceRef,
    pub score: f64,
    pub lexical_score: Option<f64>,
    pub semantic_score: Option<f64>,
    pub literal: bool,
    /// A possible gap, negation or qualification requires reading the source.
    pub possible_record_gap: bool,
    pub recorded_at: u64,
    pub expires_at: Option<u64>,
}

impl Hit {
    pub(crate) fn inspect(&mut self, query: &str, text: &str) {
        self.literal = text.contains(query);
        self.possible_record_gap = needs_review(text);
    }
}

/// Conservative cues for keeping qualifications with their claims.
pub(crate) fn needs_review(text: &str) -> bool {
    [
        "ない",
        "なかった",
        "ません",
        "未記録",
        "記録なし",
        "未確認",
        "未承認",
        "不明",
        "不足",
        "反対",
        "得られず",
        "取り下げ",
        "取下げ",
        "否定",
        "撤回",
        "取消",
        "取り消",
        "却下",
        "無効",
        "ただし",
        "但し",
        "例外",
        "条件付き",
    ]
    .iter()
    .any(|marker| text.contains(marker))
        || text
            .split(|c: char| !c.is_alphabetic() && !matches!(c, '\'' | '’'))
            .any(|word| {
                let word = word.to_ascii_lowercase();
                matches!(
                    word.as_str(),
                    "not"
                        | "no"
                        | "never"
                        | "withdrawn"
                        | "revoked"
                        | "retracted"
                        | "rescinded"
                        | "unknown"
                        | "missing"
                        | "insufficient"
                        | "without"
                        | "disagreed"
                        | "denied"
                        | "unless"
                        | "except"
                        | "however"
                        | "unrecorded"
                        | "unconfirmed"
                ) || word.ends_with("n't")
                    || word.ends_with("n’t")
            })
}

/// Distinct lines can match all query terms in order, with different
/// intervening fields. Report the ambiguity even when only one line fits.
pub(crate) fn ambiguous_lines(query: &str, rows: &[(Hit, String)]) -> bool {
    if !query.is_ascii() || !query.contains(char::is_whitespace) {
        return false;
    }
    let terms: Vec<_> = lexical::tokenize(query).collect();
    if terms.len() < 2 {
        return false;
    }
    let mut first = None;
    for line in rows.iter().flat_map(|(_, body)| body.lines()) {
        let mut words = lexical::tokenize(line);
        if terms.iter().all(|term| words.any(|w| w == *term)) {
            if first.is_some_and(|s| s != line) {
                return true;
            }
            first = Some(line);
        }
    }
    false
}

fn rank_messages(
    verifier: &Verifier<'_>,
    rows: &mut Vec<(Hit, String)>,
    message: &str,
    capped: bool,
) {
    let mut events = Vec::new();
    let mut rest = Vec::new();
    let mut ranked = Vec::with_capacity(rows.len());
    for (hit, text) in rows.drain(..) {
        if hit.literal {
            ranked.push((hit, text));
        } else if lexical::matches_message(verifier.complete_lines(&hit.evidence, &text), message) {
            events.push((hit, text));
        } else {
            rest.push((hit, text));
        }
    }
    // Alternate the strongest verified matches with later occurrences.
    // Offsets are comparable only within one active document.
    if capped
        && events.len() > 2
        && events
            .iter()
            .all(|(h, _)| h.evidence.doc_id == events[0].0.evidence.doc_id)
    {
        let mut later = events.split_off(events.len().div_ceil(2));
        later.sort_unstable_by_key(|(h, _)| h.evidence.offset);
        for row in events {
            ranked.push(row);
            ranked.extend(later.pop());
        }
    } else {
        ranked.extend(events);
    }
    ranked.extend(rest);
    *rows = ranked;
}

/// An opened store whose index is bound to its evidence file.
pub struct Store {
    evidence: EvidenceStore,
    index: Index,
    bm25: std::sync::OnceLock<Bm25<'static>>,
    index_bytes: usize,
}

/// The committed catalog and QZT layers, independent of disposable search
/// indexes. Use for backup and verifying a saved citation during recovery.
pub struct EvidenceStore {
    dir: PathBuf,
    catalog: disk::Catalog,
    catalog_bytes: Vec<u8>,
    readers: HashMap<[u8; 16], usize>,
    stores: Vec<qzt::QztReader>,
}

impl Store {
    /// Store directory.
    pub fn dir(&self) -> &Path {
        &self.evidence.dir
    }

    /// The derived index.
    pub fn index(&self) -> &Index {
        &self.index
    }

    /// Resolve an active document against its own container, including layers
    /// added after the initial snapshot.
    pub fn document_ref(&self, id: &str) -> Result<EvidenceRef> {
        let i = self
            .evidence
            .catalog
            .owner(id, disk::now()?)
            .ok_or_else(|| Error::UnknownDocument(id.into()))?;
        let layer = &self.evidence.catalog.layers[i];
        let d = layer
            .documents
            .iter()
            .find(|d| d.doc_id == id)
            .ok_or_else(|| Error::UnknownDocument(id.into()))?;
        Ok(EvidenceRef {
            container_id: layer.evidence.container_id,
            doc_id: d.doc_id.clone(),
            offset: d.offset,
            length: d.length,
            blake3: d.blake3,
        })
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
        Ok(self.query(query, limit, ranker, false)?.hits)
    }

    pub(crate) fn ranked(
        &self,
        query: &str,
        limit: usize,
        ranker: Ranker<'_>,
        message: Option<&str>,
    ) -> Result<(Vec<Hit>, bool)> {
        if query.len() > 16384 {
            return Err(Error::Invalid("query exceeds 16384 UTF-8 bytes".into()));
        }
        if query.trim().is_empty() {
            return Err(Error::Invalid("query is blank".into()));
        }
        if !(1..=4096).contains(&limit) {
            return Err(Error::Invalid("expected 1..4096 candidates".into()));
        }
        let at = disk::now()?;
        let layer = |i: usize| {
            let id = &self.index.passages[i].evidence.container_id;
            &self.evidence.catalog.layers[self.evidence.readers[id]]
        };
        let live = |i| layer(i).expires_at.is_none_or(|end| end > at);
        let identifier = lexical::identifier(query);
        let (lexical, gram_cap) = if matches!(ranker, Ranker::Semantic(_)) {
            (vec![], false)
        } else {
            self.bm25
                .get_or_init(|| Bm25::owned(self.index.passages.iter().map(|p| &p.terms)))
                .rank_live(query, limit, live)
        };
        let semantic = match ranker {
            Ranker::Lexical => vec![],
            // A semantic-only hit cannot satisfy the literal verification
            // rule. Score just the surviving candidates for hybrid ids.
            Ranker::Hybrid(e) if identifier => {
                self.semantic(query, e, lexical.iter().map(|&(i, _)| i))?
            }
            Ranker::Hybrid(e) | Ranker::Semantic(e) => self.semantic(
                query,
                e,
                (0..self.index.passages.len()).filter(|&i| live(i)),
            )?,
        };
        let lex: HashMap<_, _> = lexical.iter().copied().collect();
        let sem: HashMap<_, _> = semantic.iter().copied().collect();
        // A single common CJK pair used to put even a poor semantic
        // match above every paraphrase with no shared terms. For natural
        // CJK queries prefer model rank. Keep lexical rank as a tie break.
        let natural = matches!(ranker,Ranker::Hybrid(e) if embed::registry::is_ruri(&e.info().name))
            && query.chars().any(lexical::cjk);
        let mut order = match ranker {
            Ranker::Lexical => lexical,
            Ranker::Semantic(_) => semantic,
            Ranker::Hybrid(_) => reciprocal_rank_fusion(&[lexical, semantic]),
        };
        if natural {
            // A lexical tie-break can move a near-tie by at most 0.005.
            let peak = lex.values().copied().fold(0.0, f64::max).max(1.0);
            let blended =
                |i: &usize| sem[i] + 0.005 * lex.get(i).copied().unwrap_or_default() / peak;
            order.sort_by(|a, b| blended(&b.0).total_cmp(&blended(&a.0)));
        }
        // Don't let a poor semantic rank push the best exact candidates out
        // of the verification window. Preserve fusion scores as diagnostics.
        if !natural
            && matches!(ranker, Ranker::Hybrid(_))
            && query.bytes().any(|c| c.is_ascii_digit())
            && query.contains(char::is_whitespace)
        {
            order.sort_by(|a, b| {
                lex.get(&b.0)
                    .partial_cmp(&lex.get(&a.0))
                    .unwrap_or(std::cmp::Ordering::Equal)
            });
        }
        let capped = gram_cap || order.len() > limit;
        if order.len() > limit
            && let Some(message) = message
            && let Some(bm25) = self.bm25.get()
        {
            self.include_messages(bm25, message, &mut order, &lex, limit);
        }
        let hits = order
            .into_iter()
            .take(limit)
            .map(|(i, score)| Hit {
                evidence: self.index.passages[i].evidence.clone(),
                score,
                lexical_score: lex.get(&i).copied(),
                semantic_score: sem.get(&i).copied(),
                literal: false,
                possible_record_gap: false,
                recorded_at: layer(i).recorded_at,
                expires_at: layer(i).expires_at,
            })
            .collect();
        Ok((hits, capped))
    }

    // Keep the best half and the first copy of every plain-text passage
    // in the original window. Only duplicate or numeric rows can give up
    // a slot to a later candidate. Input order need not be time order.
    fn include_messages(
        &self,
        bm25: &Bm25<'_>,
        message: &str,
        order: &mut Vec<(usize, f64)>,
        lexical: &HashMap<usize, f64>,
        limit: usize,
    ) {
        let passages = &self.index.passages;
        let numeric = |i: usize| {
            passages[i]
                .terms
                .keys()
                .any(|s| s.bytes().any(|b| b.is_ascii_digit()))
        };
        let mut seen = HashSet::new();
        let mut keep = HashSet::new();
        for (rank, &(i, _)) in order[..limit].iter().enumerate() {
            let first = seen.insert(passages[i].evidence.blake3);
            if rank < limit.div_ceil(2) || first && !numeric(i) {
                keep.insert(i);
            }
        }
        if keep.len() == limit {
            return;
        }
        let later = bm25.later_candidates(
            message,
            |i| !keep.contains(&i) && lexical.contains_key(&i) && numeric(i),
            limit - keep.len(),
        );
        if later.is_empty() {
            return;
        }
        keep.extend(later);
        for &(i, _) in &order[..limit] {
            if keep.len() == limit {
                break;
            }
            keep.insert(i);
        }
        order.retain(|(i, _)| keep.contains(i));
    }

    /// Default CLI lookup. Keep lexical evidence or a strong ruri match.
    /// This is a retrieval heuristic, never a claim that a question is answered.
    pub fn lookup(&self, query: &str, limit: usize, ranker: Ranker<'_>) -> Result<Vec<Hit>> {
        Ok(self.query(query, limit, ranker, true)?.hits)
    }

    /// Diagnostic query. A candidate cap prevents concluding absence.
    pub fn query(
        &self,
        query: &str,
        limit: usize,
        ranker: Ranker<'_>,
        focused: bool,
    ) -> Result<QueryResult> {
        if limit == 0 {
            return Err(Error::Invalid("limit must be positive".into()));
        }
        let candidates = self.retrieve(query, limit.max(64), ranker, focused)?;
        let status = if ambiguous_lines(query, &candidates.rows) {
            crate::Status::Ambiguous
        } else if !candidates.rows.is_empty()
            && ranker.potion_only()
            && !candidates.rows.iter().take(limit).any(|(h, _)| h.literal)
        {
            crate::Status::SemanticCandidate
        } else if !candidates.rows.is_empty() {
            crate::Status::Evidence
        } else if candidates.capped {
            crate::Status::CandidateLimit
        } else {
            crate::Status::Unknown
        };
        Ok(QueryResult {
            status,
            candidates_capped: candidates.capped,
            verifications: candidates.verifications,
            more_hits: candidates.rows.len() > limit,
            catalog_blake3: self.catalog_digest(),
            hits: candidates
                .rows
                .into_iter()
                .take(limit)
                .map(|(h, _)| h)
                .collect(),
        })
    }

    pub(crate) fn retrieve(
        &self,
        query: &str,
        limit: usize,
        ranker: Ranker<'_>,
        focused: bool,
    ) -> Result<Candidates> {
        let message = match ranker {
            Ranker::Semantic(_) => None,
            _ => lexical::partial_message(query),
        };
        let (hits, capped) = self.ranked(query, limit, ranker, message)?;
        let mut verifier = self.verifier();
        let bodies = verifier.verify_many(&hits.iter().map(|h| &h.evidence).collect::<Vec<_>>())?;
        let verifications = hits.len();
        let mut rows = Vec::new();
        let identifier = lexical::identifier(query) && !matches!(ranker, Ranker::Semantic(_));
        let ruri = self
            .embedder_info()
            .is_some_and(|e| embed::registry::is_ruri(&e.name));
        let strongest = hits
            .iter()
            .filter_map(|h| h.semantic_score)
            .fold(-1.0, f64::max);
        let terms: HashSet<_> = lexical::tokenize(query)
            .filter(|t| {
                !matches!(
                    t.as_str(),
                    "a" | "the"
                        | "of"
                        | "to"
                        | "is"
                        | "and"
                        | "in"
                        | "for"
                        | "は"
                        | "が"
                        | "の"
                        | "です"
                        | "すか"
                        | "した"
                        | "する"
                        | "った"
                )
            })
            .collect();
        let min_shared = if terms.len() >= 5 { 2 } else { 1 };
        for (mut hit, bytes) in hits.into_iter().zip(bodies) {
            let text = String::from_utf8(bytes).map_err(|_| Error::SnippetNotUtf8 {
                doc_id: hit.evidence.doc_id.clone(),
            })?;
            hit.inspect(query, &text);
            if !hit.literal && identifier {
                continue;
            }
            if focused && !hit.literal {
                let semantic = ruri
                    && hit
                        .semantic_score
                        .is_some_and(|s| s >= 0.82 && strongest - s <= 0.025);
                let overlap = hit.lexical_score.is_some()
                    && lexical::tokenize(&text)
                        .filter(|t| terms.contains(t))
                        .collect::<HashSet<_>>()
                        .len()
                        >= min_shared;
                // Potion has no calibrated support threshold. Like Archive,
                // expose positive cosine matches as candidates for review.
                let candidate = ranker.potion_only() && hit.semantic_score.is_some_and(|s| s > 0.);
                if !(semantic || overlap || candidate) {
                    continue;
                }
            }
            rows.push((hit, text));
        }
        if let Some(message) = message {
            rank_messages(&verifier, &mut rows, message, capped);
        } else if !matches!(ranker, Ranker::Semantic(_)) {
            rows.sort_by_key(|(h, _)| !h.literal);
        }
        Ok(Candidates {
            rows,
            capped,
            verifications,
        })
    }

    /// Deep-check all layers, including superseded and deleted documents.
    pub fn verify_all(&self) -> Result<()> {
        for (reader, layer) in self
            .evidence
            .stores
            .iter()
            .zip(&self.evidence.catalog.layers)
        {
            reader.verify(qzt::VerifyLevel::Deep)?;
            for (i, d) in layer.documents.iter().enumerate() {
                let bytes = reader.read_document_verified(&d.doc_id, &checksum_from(d.blake3))?;
                if i == 0 {
                    self.evidence.catalog.history_call(layer, &bytes)?;
                }
            }
        }
        let mut verifier = self.verifier();
        for chunk in self.index.passages.chunks(256) {
            verifier.verify_many(&chunk.iter().map(|p| &p.evidence).collect::<Vec<_>>())?;
        }
        Ok(())
    }

    fn semantic(
        &self,
        query: &str,
        embedder: &dyn Embedder,
        candidates: impl Iterator<Item = usize>,
    ) -> Result<Vec<(usize, f64)>> {
        let embedding = self.index.embedding.as_ref().ok_or(Error::NoEmbeddings)?;
        if embedder.info() != &embedding.embedder {
            return Err(Error::EmbedderMismatch {
                index: embedding.embedder.describe(),
                query: embedder.info().describe(),
            });
        }
        let query = embed_checked(embedder, &[query], TextKind::Query)?.remove(0);
        let mut scored: Vec<_> = candidates
            .map(|index| {
                (
                    index,
                    f64::from(embed::cosine(&query, &embedding.vectors[index])),
                )
            })
            .collect();
        sort_ranked(&mut scored);
        Ok(scored)
    }

    /// A verifier that caches verified documents across refs.
    pub fn verifier(&self) -> Verifier<'_> {
        self.evidence.verifier()
    }

    /// Verify one reference against the committed evidence.
    pub fn verify(&self, evidence: &EvidenceRef) -> Result<Vec<u8>> {
        self.evidence.verify(evidence)
    }

    /// Verify the bytes and report whether this revision is still current.
    pub fn verify_citation(&self, evidence: &EvidenceRef) -> Result<serde_json::Value> {
        self.evidence.verify_citation(evidence)
    }
}

impl EvidenceStore {
    fn verifier(&self) -> Verifier<'_> {
        Verifier {
            store: self,
            documents: HashMap::new(),
        }
    }

    /// Verifies one ref; see [`Verifier::verify`].
    pub fn verify(&self, evidence: &EvidenceRef) -> Result<Vec<u8>> {
        self.verifier().verify(evidence)
    }

    /// A historical citation can still be authentic after withdrawal or expiry.
    pub fn verify_citation(&self, evidence: &EvidenceRef) -> Result<serde_json::Value> {
        let length = self.verify(evidence)?.len();
        let current = self
            .catalog
            .owner(&evidence.doc_id, disk::now()?)
            .is_some_and(|i| self.catalog.layers[i].evidence.container_id == evidence.container_id);
        Ok(
            serde_json::json!({"verified":true, "current":current, "length":length,
            "evidence":evidence, "catalog_blake3":self.catalog_digest()}),
        )
    }
}

#[derive(Debug, Serialize)]
pub struct QueryResult {
    pub status: crate::Status,
    pub candidates_capped: bool,
    pub more_hits: bool,
    pub verifications: usize,
    pub catalog_blake3: String,
    pub hits: Vec<Hit>,
}

pub(crate) struct Candidates {
    pub rows: Vec<(Hit, String)>,
    pub capped: bool,
    pub verifications: usize,
}

/// Verifies evidence refs against the container.
pub struct Verifier<'a> {
    store: &'a EvidenceStore,
    documents: HashMap<([u8; 16], String), (u64, Vec<u8>)>,
}

impl Verifier<'_> {
    // Segmentation can split a long line. Only compare complete lines
    // inside this verified range, including an unterminated final line.
    fn complete_lines<'t>(&self, evidence: &EvidenceRef, text: &'t str) -> &'t str {
        let (base, doc) = &self.documents[&(evidence.container_id, evidence.doc_id.clone())];
        let start = usize::try_from(evidence.offset - base).expect("verified document offset");
        let end = start + text.len();
        let mut lines = text;
        if start > 0 && doc[start - 1] != b'\n' {
            lines = lines.split_once('\n').map_or("", |(_, rest)| rest);
        }
        if end < doc.len() && !lines.ends_with('\n') {
            lines = lines.rsplit_once('\n').map_or("", |(head, _)| head);
        }
        lines
    }

    /// Returns the ref's bytes only if all of these hold:
    /// the ref names this container; its document is known and contains the
    /// range; `read_range_verified` matches the ref checksum;
    /// `read_document_verified` matches the document checksum; and the
    /// range bytes equal the same slice of the verified document.
    pub fn verify(&mut self, evidence: &EvidenceRef) -> Result<Vec<u8>> {
        Ok(self.verify_many(&[evidence])?.remove(0))
    }

    /// Group by container for QZT batch restore, preserving caller order.
    pub fn verify_many(&mut self, refs: &[&EvidenceRef]) -> Result<Vec<Vec<u8>>> {
        disk::bound(refs.len(), 4096)?;
        let store = self.store;
        let mut groups = BTreeMap::<usize, Vec<_>>::new();
        let mut total = 0;
        for (pos, &evidence) in refs.iter().enumerate() {
            let i = *store.readers.get(&evidence.container_id).ok_or_else(|| {
                Error::ContainerMismatch {
                    expected: to_hex(&evidence.container_id),
                    actual: to_hex(&store.catalog.layers[0].evidence.container_id),
                }
            })?;
            let doc = store.catalog.layers[i]
                .documents
                .iter()
                .find(|doc| doc.doc_id == evidence.doc_id)
                .ok_or_else(|| Error::UnknownDocument(evidence.doc_id.clone()))?;
            if !doc.contains(evidence) {
                return Err(Error::RangeOutsideDocument {
                    doc_id: doc.doc_id.clone(),
                });
            }
            total += evidence.length;
            if total > disk::MAX_RAW as u64 {
                return Err(Error::Invalid("batch too large".into()));
            }
            groups.entry(i).or_default().push((
                pos,
                doc,
                qzt::VerifiedRange::new(evidence.offset, evidence.length, evidence.checksum()),
            ));
        }
        let mut result = vec![vec![]; refs.len()];
        for (i, entries) in groups {
            let reader = &store.stores[i];
            let ranges = entries
                .iter()
                .map(|(_, _, r)| r.clone())
                .collect::<Vec<_>>();
            for ((pos, doc, _), bytes) in entries
                .into_iter()
                .zip(reader.read_ranges_verified(&ranges)?)
            {
                let evidence = refs[pos];
                let key = (evidence.container_id, doc.doc_id.clone());
                if !self.documents.contains_key(&key) {
                    let verified =
                        reader.read_document_verified(&doc.doc_id, &checksum_from(doc.blake3))?;
                    self.documents.insert(key.clone(), (doc.offset, verified));
                }
                let doc_bytes = &self.documents[&key].1;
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
                result[pos] = bytes;
            }
        }
        Ok(result)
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
    let mut term_count = 0;
    for (doc, text) in documents.iter().zip(texts) {
        for range in segment::bounded_passages(text, disk::MAX_ROWS - passages.len()) {
            disk::bound(passages.len() + 1, disk::MAX_ROWS)?;
            let passage = &text[range.clone()];
            let terms = lexical::term_counts(passage);
            term_count += terms.len();
            disk::bound(term_count, disk::MAX_TERMS)?;
            passages.push(PassageRecord {
                evidence: EvidenceRef {
                    container_id,
                    doc_id: doc.doc_id.clone(),
                    offset: doc.offset + range.start as u64,
                    length: passage.len() as u64,
                    blake3: evidence::blake3(passage.as_bytes()),
                },
                terms,
            });
            passage_texts.push(passage);
        }
    }

    if let Some(e) = embedder {
        disk::bound(
            passages
                .len()
                .saturating_mul(e.info().dims)
                .saturating_mul(4),
            256 << 20,
        )?;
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
    validate_vectors(&vectors, embedder.info(), texts.len())?;
    Ok(vectors)
}

fn validate_vectors(vectors: &[Vec<f32>], info: &EmbedderInfo, rows: usize) -> Result<()> {
    let dims = info.dims;
    if dims == 0
        || vectors.len() != rows
        || vectors.iter().any(|vector| {
            vector.len() != dims || vector.iter().any(|v| !v.is_finite()) || {
                let norm = embed::cosine(vector, vector);
                (norm - 1.0).abs() > 0.002
                    && !(info.name == crate::HashEmbedder::NAME && norm == 0.0)
            }
        })
    {
        return Err(Error::Embedding(format!(
            "{} returned vectors of the wrong count or length",
            info.name
        )));
    }
    Ok(())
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
fn collect_documents(
    root: &Path,
    store_dir: &Path,
    exclude: &[String],
) -> Result<Vec<(String, String)>> {
    let mut paths = Vec::new();
    if fs::symlink_metadata(root)
        .map_err(io_at(root))?
        .is_symlink()
    {
        return Err(Error::Invalid("symlink input".into()));
    }
    if root.is_file() {
        paths.push(root.to_owned());
    } else {
        walk(root, store_dir, &mut paths, exclude, 0)?;
    }
    let base = if root.is_file() {
        root.parent().unwrap_or(root)
    } else {
        root
    };
    let mut left = disk::MAX_RAW;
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
            if sensitive(
                path.file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or_default(),
            ) || exclude.contains(&doc_id)
            {
                return Err(Error::Invalid("sensitive filename".into()));
            }
            let bytes = disk::read_file(&path, left)?;
            left -= bytes.len();
            let text = String::from_utf8(bytes).map_err(|_| Error::NotUtf8 { path })?;
            Ok((doc_id, text))
        })
        .collect::<Result<Vec<_>>>()?;
    out.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(out)
}

fn sensitive(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    name.starts_with('.')
        || matches!(
            name.as_str(),
            "id_rsa" | "id_ed25519" | "credentials" | "credentials.json" | "secrets.json"
        )
        || [".pem", ".key", ".p12", ".pfx"]
            .iter()
            .any(|ext| name.ends_with(ext))
}
fn walk(
    dir: &Path,
    skip: &Path,
    out: &mut Vec<PathBuf>,
    exclude: &[String],
    depth: usize,
) -> Result<()> {
    disk::bound(depth, 64)?;
    if fs::canonicalize(dir).map_err(io_at(dir))? == skip {
        return Ok(());
    }
    for entry in fs::read_dir(dir).map_err(io_at(dir))? {
        let path = entry.map_err(io_at(dir))?.path();
        let name = path
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or_else(|| Error::NotUtf8 { path: path.clone() })?;
        if sensitive(name) || exclude.iter().any(|s| s == name) {
            eprintln!("excluded {}", path.display());
            continue;
        }
        let kind = fs::symlink_metadata(&path)
            .map_err(io_at(&path))?
            .file_type();
        if kind.is_dir() {
            walk(&path, skip, out, exclude, depth + 1)?;
        } else if kind.is_file() {
            out.push(path);
            disk::bound(out.len(), 4096)?;
        }
    }
    Ok(())
}
