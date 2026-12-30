//! Append-only tool history with a dedicated v3 catalog. Each occurrence is a
//! single atomic publication of its call metadata and unchanged output.
use super::{
    Catalog, EvidenceFile, Layer, MAX_RAW, Publication, Store, bound, check_hash, open_layer,
    pack_documents, read_file,
};
use crate::{Error, EvidenceRef, Result, Status, evidence};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::Path;

const MAX_CALL: usize = 16 * 1024;
const CHUNK_CHARS: usize = 1024;
pub(super) const FORMAT: &str = "memory-pager-history";

/// An immutable occurrence. Reuse a key only for an identical retry.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Call {
    pub key: String,
    pub command: String,
    pub exit: i32,
    #[serde(default)]
    pub tags: Vec<String>,
}

impl Call {
    fn validate(&self) -> Result<()> {
        if !(1..=128).contains(&self.key.len())
            || !self.key.as_bytes()[0].is_ascii_alphanumeric()
            || !self
                .key
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
            || self.command.trim().is_empty()
            || self.tags.len() > 64
        {
            return Err(Error::Invalid(
                "invalid call key, command or tag count".into(),
            ));
        }
        bound(self.command.len(), MAX_CALL)?;
        bound(self.tags.iter().map(String::len).sum(), MAX_CALL)?;
        bound(serde_json::to_vec(self)?.len(), MAX_CALL)
    }

    fn ids(&self) -> (String, String) {
        (
            format!("mp-call-v1/{}", self.key),
            format!("mp-output-v1/{}", self.key),
        )
    }
}

fn invalid_history() -> Error {
    Error::Invalid("expected an append-only tool history".into())
}

impl Catalog {
    pub(super) fn validate_history(&self) -> Result<()> {
        if self.format != FORMAT {
            return Ok(());
        }
        if !self.deleted.is_empty() || self.embedder.is_some() {
            return Err(invalid_history());
        }
        let mut keys = HashSet::new();
        for layer in &self.layers {
            let [meta, output] = layer.documents.as_slice() else {
                return Err(invalid_history());
            };
            let key = meta
                .doc_id
                .strip_prefix("mp-call-v1/")
                .ok_or_else(invalid_history)?;
            if layer.expires_at.is_some()
                || !layer.withdrawn.is_empty()
                || meta.length > MAX_CALL as u64
                || output.doc_id.strip_prefix("mp-output-v1/") != Some(key)
                || !keys.insert(key)
            {
                return Err(invalid_history());
            }
        }
        Ok(())
    }

    // Called on verified documents during deep verification and reindex too.
    pub(in crate::store) fn history_call(
        &self,
        layer: &Layer,
        bytes: &[u8],
    ) -> Result<Option<Call>> {
        if self.format != FORMAT {
            return Ok(None);
        }
        let call: Call = serde_json::from_slice(bytes)?;
        call.validate()?;
        if call.ids().0 != layer.documents[0].doc_id {
            return Err(invalid_history());
        }
        Ok(Some(call))
    }
}

/// Catalog entry with a reference to the complete original output.
#[derive(Serialize)]
pub struct Record {
    pub call: Call,
    pub evidence: EvidenceRef,
    #[serde(skip)]
    filter: Trigrams,
}

// Each body gets a bit per hashed byte triple. Collisions can only add
// candidates. Rebuild from verified outputs on open, never from metadata.
struct Trigrams(Vec<u8>);

impl Trigrams {
    fn bit(&self, triple: &[u8]) -> (usize, u8) {
        let n = u32::from_le_bytes([triple[0], triple[1], triple[2], 0]);
        let bits = self.0.len().trailing_zeros() + 3;
        let slot = (n.wrapping_mul(0x9e37_79b1) >> (32 - bits)) as usize;
        (slot / 8, 1 << (slot % 8))
    }

    fn new(body: &str) -> Self {
        // At most 2^24 distinct triples, even in a very large output.
        let mut filter = Self(vec![
            0;
            body.len().clamp(64, 1 << 22).next_power_of_two() / 2
        ]);
        for triple in body.as_bytes().windows(3) {
            let (i, mask) = filter.bit(triple);
            filter.0[i] |= mask;
        }
        filter
    }

    fn candidate(&self, query: &str) -> bool {
        query.as_bytes().windows(3).all(|triple| {
            let (i, mask) = self.bit(triple);
            self.0[i] & mask != 0
        })
    }
}

/// Newest verified literal occurrence, with an explicit candidate limit.
#[derive(Debug, Serialize)]
pub struct Lookup {
    pub status: Status,
    pub evidence: Option<EvidenceRef>,
    pub verifications: usize,
}

/// Request text. Tool output must exactly match a committed occurrence.
#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "role", rename_all = "lowercase", deny_unknown_fields)]
pub enum Message {
    System { content: String },
    User { content: String },
    Assistant { content: String },
    Tool { key: String, content: String },
}

impl Message {
    pub fn content(&self) -> &str {
        match self {
            Self::System { content }
            | Self::User { content }
            | Self::Assistant { content }
            | Self::Tool { content, .. } => content,
        }
    }
}

/// One verified output with a reusable index of 1,024-character chunks.
pub struct Replay {
    text: String,
    starts: Vec<usize>,
}

impl Replay {
    pub fn chunks(&self) -> usize {
        self.starts.len()
    }

    pub fn chunk(&self, index: usize) -> Result<&str> {
        let start = self
            .starts
            .get(index)
            .ok_or_else(|| Error::Invalid("no such chunk".into()))?;
        let end = self
            .starts
            .get(index + 1)
            .copied()
            .unwrap_or(self.text.len());
        Ok(&self.text[*start..end])
    }
}

/// A single local host's tool outputs. Open a separate directory per history.
pub struct History {
    store: Store,
    records: Vec<Record>,
}

// These are always complete catalog documents. No user-supplied range
// needs the additional range verification of Store::verify.
fn original(store: &Store, evidence: &EvidenceRef) -> Result<String> {
    let source = &store.evidence;
    let reader = &source.stores[source.readers[&evidence.container_id]];
    let bytes = reader.read_document_verified(&evidence.doc_id, &evidence.checksum())?;
    String::from_utf8(bytes).map_err(|_| Error::SnippetNotUtf8 {
        doc_id: evidence.doc_id.clone(),
    })
}

impl History {
    /// Record the first event in a fresh directory.
    pub fn create(dir: &Path, call: Call, body: &str) -> Result<Self> {
        call.validate()?;
        let tx = Publication::new(dir, true)?;
        let mut catalog = Catalog::new(None);
        catalog.format = FORMAT.into();
        let store = append(catalog, tx, &call, body)?;
        let evidence = store.document_ref(&call.ids().1)?;
        Ok(Self {
            store,
            records: vec![Record {
                call,
                evidence,
                filter: Trigrams::new(body),
            }],
        })
    }

    /// Reopen a committed history, validating its event shape and identities.
    pub fn open(dir: &Path, pin: Option<[u8; 32]>) -> Result<Self> {
        let store = Store::open_pinned(dir, pin)?;
        let catalog = &store.evidence.catalog;
        let mut records = Vec::new();
        if catalog.format != FORMAT {
            return Err(invalid_history());
        }
        for layer in &catalog.layers {
            // Catalog validation guarantees one unique pair per layer.
            let meta = store.document_ref(&layer.documents[0].doc_id)?;
            let call = catalog
                .history_call(layer, original(&store, &meta)?.as_bytes())?
                .ok_or_else(invalid_history)?;
            let evidence = store.document_ref(&layer.documents[1].doc_id)?;
            let filter = Trigrams::new(&original(&store, &evidence)?);
            records.push(Record {
                call,
                evidence,
                filter,
            });
        }
        Ok(Self { store, records })
    }

    pub fn store(&self) -> &Store {
        &self.store
    }

    /// Ordered committed records. Hosts can page this slice without copying bodies.
    pub fn records(&self) -> &[Record] {
        &self.records
    }

    fn find(&self, key: &str) -> Result<&Record> {
        bound(key.len(), 128)?;
        self.records
            .iter()
            .find(|r| r.call.key == key)
            .ok_or_else(|| Error::UnknownDocument(key.into()))
    }

    /// A stale writer must reopen the history before trying again.
    pub fn record(&mut self, call: Call, body: &str) -> Result<&Record> {
        call.validate()?;
        bound(body.len(), MAX_RAW)?;
        let dir = self.store.dir();
        let tx = Publication::new(dir, false)?;
        let digest = evidence::blake3(&self.store.evidence.catalog_bytes);
        let (catalog, _) = Catalog::read_pinned(dir, Some(digest))?;
        if let Some(pos) = self.records.iter().position(|r| r.call.key == call.key) {
            let record = &self.records[pos];
            // A retry acknowledges durable data, not just our in-memory copy.
            let mut left = MAX_RAW * 2;
            let reader = open_layer(dir, &catalog.layers[pos], pos == 0, &mut left)?;
            if record.call != call
                || reader
                    .read_document_verified(&record.evidence.doc_id, &record.evidence.checksum())?
                    != body.as_bytes()
            {
                return Err(Error::Invalid(
                    "conflicting retry for a committed call".into(),
                ));
            }
            return Ok(record);
        }
        let store = append(catalog, tx, &call, body)?;
        let evidence = store.document_ref(&call.ids().1)?;
        self.store = store;
        let pos = self.records.len();
        self.records.push(Record {
            call,
            evidence,
            filter: Trigrams::new(body),
        });
        Ok(&self.records[pos])
    }

    /// Validate the entire original once, then serve indexed Unicode chunks.
    pub fn replay(&self, key: &str) -> Result<Replay> {
        let record = self.find(key)?;
        let text = original(&self.store, &record.evidence)?;
        let mut starts: Vec<_> = if text.is_ascii() {
            (0..text.len()).step_by(CHUNK_CHARS).collect()
        } else {
            text.char_indices()
                .step_by(CHUNK_CHARS)
                .map(|(i, _)| i)
                .collect()
        };
        if starts.is_empty() {
            starts.push(0);
        }
        Ok(Replay { text, starts })
    }

    /// Case-sensitive UTF-8 search across passage and chunk boundaries.
    /// Inspect at most eight candidate outputs. Never search call metadata.
    pub fn lookup(&self, query: &str) -> Result<Lookup> {
        if !(3..=16384).contains(&query.len()) {
            return Err(Error::Invalid(
                "expected 3..16384 literal query bytes".into(),
            ));
        }
        let mut result = Lookup {
            status: Status::Unknown,
            evidence: None,
            verifications: 0,
        };
        for record in self.records.iter().rev() {
            if record.evidence.length < query.len() as u64 || !record.filter.candidate(query) {
                continue;
            }
            if result.verifications == 8 {
                result.status = Status::CandidateLimit;
                break;
            }
            result.verifications += 1;
            if let Some(pos) = original(&self.store, &record.evidence)?.find(query) {
                result.status = Status::Evidence;
                result.evidence = Some(EvidenceRef {
                    offset: record.evidence.offset + pos as u64,
                    length: query.len() as u64,
                    blake3: evidence::blake3(query.as_bytes()),
                    ..record.evidence.clone()
                });
                break;
            }
        }
        Ok(result)
    }

    /// Replace committed tool bodies only. The host counts the actual final
    /// request (including its provider envelope) before the callback can run.
    pub fn dispatch<T>(
        &self,
        mut messages: Vec<Message>,
        budget: usize,
        count: impl FnOnce(&[Message]) -> Result<usize>,
        send: impl FnOnce(&[Message]) -> Result<T>,
    ) -> Result<T> {
        if messages.is_empty() || messages.len() > 4096 || budget == 0 {
            return Err(Error::Invalid(
                "expected 1..4096 messages and a positive budget".into(),
            ));
        }
        let mut replacements = Vec::new();
        let mut seen = HashSet::new();
        let mut total = 0usize;
        for message in &mut messages {
            total = total.saturating_add(message.content().len());
            bound(total, MAX_RAW)?;
            if let Message::Tool { key, content } = message {
                let record = self.find(key)?;
                if !seen.insert(key.as_str()) || content.len() as u64 != record.evidence.length {
                    return Err(Error::Invalid("duplicate or mismatched tool output".into()));
                }
                let source = &self.store.evidence;
                let index = source.readers[&record.evidence.container_id];
                let marker = format!("[exit={} recall {key}]", record.call.exit);
                replacements.push((
                    std::mem::replace(content, marker),
                    record,
                    &source.catalog.layers[index].evidence,
                ));
            }
        }
        check_each(&replacements, |(body, record, _)| {
            if evidence::blake3(body.as_bytes()) != record.evidence.blake3 {
                return Err(Error::Invalid("mismatched tool output".into()));
            }
            Ok(())
        })?;
        let cost = count(&messages)?;
        if cost > budget {
            return Err(Error::Invalid(format!(
                "final request exceeds budget ({cost} > {budget})"
            )));
        }
        if !replacements.is_empty() {
            // Recheck after the host callback. The digest covers the entire
            // previously verified QZT including its call and Document Index.
            let dir = self.store.dir();
            check_each(&replacements, |(_, _, file)| {
                check_hash(
                    &read_file(&dir.join(&file.file), MAX_RAW * 2)?,
                    file.file_blake3,
                )
            })?;
        }
        self.store.check_current()?;
        drop(replacements);
        send(&messages)
    }
}

type Replacement<'a> = (String, &'a Record, &'a EvidenceFile);

// Independent immutable files. Limit concurrent reads even on large hosts.
fn check_each(
    items: &[Replacement<'_>],
    check: impl Fn(&Replacement<'_>) -> Result<()> + Sync,
) -> Result<()> {
    if items.len() < 4 {
        return items.iter().try_for_each(check);
    }
    std::thread::scope(|scope| {
        let mut workers = Vec::new();
        for chunk in items.chunks(items.len().div_ceil(4)) {
            workers.push(
                std::thread::Builder::new()
                    .spawn_scoped(scope, || chunk.iter().try_for_each(&check))
                    .map_err(|e| Error::Invalid(format!("cannot start history check: {e}")))?,
            );
        }
        for worker in workers {
            worker
                .join()
                .map_err(|_| Error::Invalid("history check failed".into()))??;
        }
        Ok(())
    })
}

fn append(mut catalog: Catalog, mut tx: Publication<'_>, call: &Call, body: &str) -> Result<Store> {
    let (meta, output) = call.ids();
    let json = serde_json::to_string(call)?;
    let data = pack_documents(
        [(meta.as_str(), json.as_str()), (output.as_str(), body)],
        catalog.layers.len(),
    )?;
    catalog.append(&mut tx, &data, None, None, false)?;
    catalog.commit(tx)
}
