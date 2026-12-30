//! A Store of verified archive descriptors. Only these small documents enter
//! the resident Store. Each large original stays in an immutable Archive.
use super::{
    Catalog, Embedder, EmbedderInfo, Error, EvidenceStore, INDEX_FORMAT_VERSION, Publication,
    Result, Store,
    archive::{Archive, SemanticIndex, recovery::digest},
    check_hash,
    evidence::{self, from_hex},
    io_at, now, pack_documents, read_catalog,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    fs,
    io::{self, Read},
    path::{Path, PathBuf},
};

const FORMAT: &str = "memory-pager-collection-v1";
const MAX_DESCRIPTOR: usize = 4096;

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Vectors {
    embedder: EmbedderInfo,
    index: String,
    routes: String,
    qzi: String,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Part {
    revision: String,
    recorded_at: u64,
    #[serde(with = "crate::evidence::hex32")]
    blocks: [u8; 32],
    #[serde(with = "crate::evidence::hex32")]
    files: [u8; 32],
    directory: String,
    bytes: u64,
    catalog: String,
    qzt: String,
    #[serde(deserialize_with = "Option::deserialize")]
    vectors: Option<Vectors>,
}

fn valid_key(key: &str) -> bool {
    key.len() == 24 && key.bytes().all(|b| b.is_ascii_alphanumeric())
}

impl Part {
    // Seal the exact file set. A rotation rechecks the bytes it actually
    // wrote, including pages that an approximate lookup would not touch.
    fn inventory(&self, dir: &Path, copy: Option<&Path>) -> Result<[u8; 32]> {
        let mut names = vec![
            super::INDEX_FILE.to_owned(),
            super::QZT_FILE.to_owned(),
            super::archive::INDEX.to_owned(),
        ];
        if let Some(v) = &self.vectors {
            from_hex::<32>(&v.routes)?;
            from_hex::<32>(&v.qzi)?;
            names.push(format!("routes-{}.bin", v.routes));
            names.push(format!("trigrams-{}.qzi", v.qzi));
        }
        let mut hashes = Vec::new();
        for name in names {
            let path = dir.join(&name);
            if !fs::symlink_metadata(&path).map_err(io_at(&path))?.is_file() {
                return Err(Error::Invalid("expected regular collection member".into()));
            }
            let file = fs::File::open(&path).map_err(io_at(&path))?;
            let hash = if let Some(target) = copy {
                let output = target.join(&name);
                let mut options = fs::OpenOptions::new();
                #[cfg(unix)]
                std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
                let mut out = options
                    .read(true)
                    .write(true)
                    .create_new(true)
                    .open(&output)
                    .map_err(io_at(&output))?;
                io::copy(&mut file.take((4_u64 << 30) + 1), &mut out).map_err(io_at(&output))?;
                out.sync_all().map_err(io_at(&output))?;
                digest(&out)?
            } else {
                digest(&file)?
            };
            if (name == super::QZT_FILE && hash != from_hex::<32>(&self.qzt)?)
                || (name == super::INDEX_FILE && hash != from_hex::<32>(&self.catalog)?)
            {
                return Err(Error::Invalid("collection member digest mismatch".into()));
            }
            hashes.extend(hash);
        }
        Ok(evidence::blake3(&hashes))
    }

    fn path(&self, root: &Path) -> Result<PathBuf> {
        if !valid_key(&self.directory) || !valid_key(&self.revision) {
            return Err(Error::Invalid("invalid archive revision".into()));
        }
        let path = root.join(&self.directory);
        if !fs::symlink_metadata(&path).map_err(io_at(&path))?.is_dir() {
            return Err(Error::Invalid("expected private archive directory".into()));
        }
        Ok(path)
    }

    fn archive(&self, root: &Path) -> Result<Archive> {
        let archive = Archive::open(&self.path(root)?, Some(from_hex(&self.catalog)?))?;
        if archive.source_bytes() != self.bytes || archive.block_identity() != self.blocks {
            return Err(Error::Invalid("archive content identity changed".into()));
        }
        Ok(archive)
    }

    fn semantic<'a>(&self, root: &Path, model: &'a dyn Embedder) -> Result<SemanticIndex<'a>> {
        let v = self.vectors.as_ref().ok_or(Error::NoEmbeddings)?;
        SemanticIndex::open(
            &self.path(root)?,
            from_hex(&self.catalog)?,
            from_hex(&v.index)?,
            model,
        )?
        .with_qzi(from_hex(&v.qzi)?)?
        .with_routes(from_hex(&v.routes)?)
    }

    fn reference(&self, doc_id: &str, offset: u64, length: usize, blake3: [u8; 32]) -> Reference {
        Reference {
            doc_id: doc_id.into(),
            revision: self.revision.clone(),
            offset,
            length,
            blake3,
        }
    }
}

/// Byte coordinates inside a named archive revision, never a QZT Document Index entry.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Reference {
    pub doc_id: String,
    pub revision: String,
    pub offset: u64,
    pub length: usize,
    #[serde(with = "crate::evidence::hex32")]
    pub blake3: [u8; 32],
}

struct Revision {
    doc_id: String,
    part: Part,
    current: bool,
    withdrawn_at: Option<u64>,
}

pub struct Collection {
    store: Store,
    revisions: Vec<Revision>,
}

impl Collection {
    pub fn open(root: &Path, pin: [u8; 32]) -> Result<Self> {
        let raw = read_catalog(root, Some(pin))?;
        let catalog: Catalog = serde_json::from_slice(&raw)?;
        if catalog.format != FORMAT
            || catalog.format_version != INDEX_FORMAT_VERSION
            || catalog.layers.is_empty()
            || catalog.embedder.is_some()
            || catalog.layers.iter().any(|l| l.expires_at.is_some())
        {
            return Err(Error::Invalid("expected an archive collection v1".into()));
        }
        let store = Store::from_evidence(EvidenceStore::from_catalog(root, catalog, raw)?)?;
        let catalog = &store.evidence.catalog;
        let mut revisions = Vec::new();
        let mut ids = std::collections::HashSet::new();
        let at = now()?;
        let mut verifier = store.verifier();
        let mut latest = std::collections::HashSet::new();
        for (i, layer) in catalog.layers.iter().enumerate().rev() {
            for doc in &layer.documents {
                let id = &doc.doc_id;
                super::bound(
                    usize::try_from(doc.length).unwrap_or(usize::MAX),
                    MAX_DESCRIPTOR,
                )?;
                let reference = evidence::EvidenceRef {
                    container_id: layer.evidence.container_id,
                    doc_id: id.clone(),
                    offset: doc.offset,
                    length: doc.length,
                    blake3: doc.blake3,
                };
                let part: Part = serde_json::from_slice(&verifier.verify(&reference)?)?;
                if !valid_key(&part.revision)
                    || !valid_key(&part.directory)
                    || !ids.insert(part.revision.clone())
                {
                    return Err(Error::Invalid(
                        "invalid or repeated archive revision".into(),
                    ));
                }
                let withdrawn_at = if latest.insert(id) {
                    catalog.deleted.get(id)
                } else {
                    layer.withdrawn.get(id)
                };
                revisions.push(Revision {
                    doc_id: id.clone(),
                    part,
                    current: catalog.owner(id, at) == Some(i),
                    withdrawn_at: withdrawn_at.copied(),
                });
            }
        }
        drop(verifier);
        let result = Self { store, revisions };
        if result
            .revisions
            .iter()
            .any(|r| r.part.vectors.as_ref().map(|v| &v.embedder) != result.embedder_info())
        {
            return Err(Error::Invalid("mixed collection models".into()));
        }
        Ok(result)
    }

    pub fn catalog_digest(&self) -> String {
        self.store.catalog_digest()
    }

    pub fn check_current(&self) -> Result<()> {
        self.store.check_current()
    }

    pub fn embedder_info(&self) -> Option<&EmbedderInfo> {
        self.revisions
            .first()?
            .part
            .vectors
            .as_ref()
            .map(|v| &v.embedder)
    }

    pub fn describe(&self) -> Value {
        let revisions: Vec<_> = self
            .revisions
            .iter()
            .map(|r| {
                json!({
                    "doc_id":r.doc_id, "current":r.current, "recorded_at":r.part.recorded_at,
                    "withdrawn_at":r.withdrawn_at, "archive":r.part
                })
            })
            .collect();
        json!({"format":FORMAT,"catalog_blake3":self.catalog_digest(),"revisions":revisions})
    }

    /// A missing pin is valid only for creation in an empty directory.
    pub fn put(
        root: &Path,
        pin: Option<[u8; 32]>,
        id: &str,
        input: &Path,
        replace: bool,
        model: Option<&dyn Embedder>,
    ) -> Result<String> {
        if id.trim().is_empty() || id.len() > 1024 || id.chars().any(char::is_control) {
            return Err(Error::Invalid("invalid collection document id".into()));
        }
        let name = input
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or_else(|| Error::NotUtf8 { path: input.into() })?;
        if crate::store::sensitive(name) {
            return Err(Error::Invalid("sensitive filename".into()));
        }
        let mut tx = Publication::new(root, pin.is_none())?;
        let mut revisions = vec![];
        let mut catalog = if let Some(pin) = pin {
            let previous = Self::open(root, pin)?;
            if previous.embedder_info() != model.map(Embedder::info) {
                return Err(Error::Invalid("collection model mismatch".into()));
            }
            revisions = previous.revisions;
            previous.store.evidence.catalog
        } else {
            let mut catalog = Catalog::new(None);
            catalog.format = FORMAT.into();
            catalog
        };
        if catalog.owner(id, now()?).is_some() != replace {
            return Err(Error::Invalid(
                "add needs an absent ID and update needs an active ID".into(),
            ));
        }
        super::bound(catalog.layers.len() + 1, super::MAX_LAYERS)?;
        let stage = tempfile::Builder::new()
            .prefix("")
            .rand_bytes(24)
            .tempdir_in(root)
            .map_err(io_at(root))?;
        let dir = stage.path();
        let revision = dir
            .file_name()
            .and_then(|s| s.to_str())
            .filter(|s| valid_key(s))
            .ok_or_else(|| Error::Invalid("invalid generated revision".into()))?
            .to_owned();
        let (archive, qzt) = Archive::build_with_digest(input, dir)?;
        let duplicate = revisions
            .into_iter()
            .map(|r| r.part)
            .find(|p| p.bytes == archive.source_bytes() && p.blocks == archive.block_identity());
        let reused = duplicate.is_some();
        let part = if let Some(mut old) = duplicate {
            if old.inventory(&old.path(root)?, None)? != old.files {
                return Err(Error::Invalid("damaged shared archive".into()));
            }
            old.revision = revision;
            old.recorded_at = now()?;
            old
        } else {
            let vectors = model
                .map(|m| Vectors::build(dir, archive.pin(), m))
                .transpose()?;
            let mut part = Part {
                directory: revision.clone(),
                revision,
                recorded_at: now()?,
                catalog: archive.catalog_digest(),
                bytes: archive.source_bytes(),
                qzt: evidence::to_hex(&qzt),
                vectors,
                blocks: archive.block_identity(),
                files: [0; 32],
            };
            part.files = part.inventory(dir, None)?;
            part
        };
        drop(archive);
        let descriptor = serde_json::to_string(&part)?;
        super::bound(descriptor.len(), MAX_DESCRIPTOR)?;
        let data = pack_documents([(id, descriptor.as_str())], catalog.layers.len())?;
        catalog.append(&mut tx, &data, None, None, replace)?;
        // After catalog rename even a directory sync error can mean the
        // generation is live. Never let a temporary guard delete it.
        if !reused {
            let _published = stage.keep();
        }
        Ok(catalog.commit(tx)?.catalog_digest())
    }

    /// Publish live revisions to an empty destination. Original history and
    /// its pins stay available in the source. Active references stay stable.
    pub fn rotate(&self, destination: &Path) -> Result<String> {
        let _source_lock = super::lock(self.store.dir(), false)?;
        self.check_current()?;
        let mut tx = Publication::new(destination, true)?;
        let mut copied = std::collections::HashSet::new();
        let mut descriptors = Vec::new();
        for r in self.revisions.iter().filter(|r| r.current) {
            let part = &r.part;
            if copied.insert(&part.directory) {
                let source = part.path(self.store.dir())?;
                let target = destination.join(&part.directory);
                let mut builder = fs::DirBuilder::new();
                #[cfg(unix)]
                std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
                builder.create(&target).map_err(io_at(&target))?;
                if part.inventory(&source, Some(&target))? != part.files {
                    return Err(Error::Invalid("collection copy mismatch".into()));
                }
                #[cfg(unix)]
                fs::File::open(&target)
                    .and_then(|d| d.sync_all())
                    .map_err(io_at(&target))?;
                part.archive(destination)?;
            }
            descriptors.push((&r.doc_id, serde_json::to_string(part)?));
        }
        if descriptors.is_empty() {
            return Err(Error::Invalid("no live archives to rotate".into()));
        }
        descriptors.sort_by_key(|(id, _)| *id);
        let data = pack_documents(
            descriptors
                .iter()
                .map(|(id, part)| (id.as_str(), part.as_str())),
            0,
        )?;
        let mut catalog = Catalog::new(None);
        catalog.format = FORMAT.into();
        catalog.append(&mut tx, &data, None, None, false)?;
        self.check_current()?;
        Ok(catalog.commit(tx)?.catalog_digest())
    }

    pub fn delete(root: &Path, pin: [u8; 32], id: &str) -> Result<String> {
        let tx = Publication::new(root, false)?;
        let mut catalog = Self::open(root, pin)?.store.evidence.catalog;
        let at = now()?;
        if catalog.owner(id, at).is_none() {
            return Err(Error::UnknownDocument(id.into()));
        }
        catalog.deleted.insert(id.into(), at);
        Ok(catalog.commit(tx)?.catalog_digest())
    }

    pub fn verify(&self, reference: &Reference) -> Result<(Vec<u8>, bool)> {
        let revision = self
            .revisions
            .iter()
            .find(|r| r.doc_id == reference.doc_id && r.part.revision == reference.revision)
            .ok_or_else(|| Error::UnknownDocument(reference.doc_id.clone()))?;
        let (bytes, _) = revision
            .part
            .archive(self.store.dir())?
            .read(reference.offset, reference.length)?;
        check_hash(&bytes, reference.blake3)?;
        self.check_current()?;
        Ok((bytes, revision.current))
    }

    /// Only a successful return certifies completion across all live archives.
    pub fn search_all(
        &self,
        query: &str,
        mut emit: impl FnMut(Reference) -> std::io::Result<()>,
    ) -> Result<u64> {
        if !(4..=4096).contains(&query.len()) {
            return Err(Error::Invalid("expected 4..4096 query bytes".into()));
        }
        let mut total = 0;
        for r in self.revisions.iter().filter(|r| r.current) {
            let report = r.part.archive(self.store.dir())?.search_all(query, |hit| {
                emit(
                    r.part
                        .reference(&r.doc_id, hit.offset, hit.length, hit.blake3),
                )
            })?;
            total += report.hits as u64;
        }
        self.check_current()?;
        Ok(total)
    }

    pub fn reader<'a>(&'a self, model: Option<&'a dyn Embedder>) -> Reader<'a> {
        Reader {
            collection: self,
            model,
            cache: None,
            hierarchical: false,
        }
    }
}

impl Vectors {
    fn build(dir: &Path, pin: [u8; 32], model: &dyn Embedder) -> Result<Self> {
        let vector = Archive::index_semantic(dir, pin, model)?;
        let routes = SemanticIndex::open(dir, pin, from_hex(&vector.index_blake3)?, model)?
            .index_routes()?;
        let qzi = Archive::index_qzi(dir, pin)?;
        // This directory is still private to the new, unpublished revision.
        // The verified route file is self-contained. Retain the vector pin.
        let source = dir.join(format!("semantic-{}.bin", vector.index_blake3));
        fs::remove_file(&source).map_err(io_at(&source))?;
        #[cfg(unix)]
        fs::File::open(dir)
            .and_then(|d| d.sync_all())
            .map_err(io_at(dir))?;
        Ok(Self {
            embedder: model.info().clone(),
            index: vector.index_blake3,
            routes: routes.routes_blake3,
            qzi: qzi.qzi_root_blake3,
        })
    }
}

#[derive(Serialize)]
struct Quotation {
    evidence: Reference,
    text: String,
    score: f64,
    possible_record_gap: bool,
}

impl Revision {
    fn surrounding(
        &self,
        archive: &Archive,
        hit: &super::archive::Match,
    ) -> Result<(Quotation, u64)> {
        let start = hit.offset.saturating_sub(240);
        let end = (hit.offset + hit.length as u64 + 240).min(archive.source_bytes());
        let (raw, work) = archive.read(start, super::archive::position(end - start)?)?;
        let (skip, text) = super::archive::text_window(&raw)?;
        let quote = Quotation {
            evidence: self.part.reference(
                &self.doc_id,
                start + skip as u64,
                text.len(),
                evidence::blake3(text.as_bytes()),
            ),
            possible_record_gap: crate::store::needs_review(text),
            text: text.to_owned(),
            score: 1.,
        };
        Ok((quote, work.decoded_bytes))
    }
}

/// Cache one authenticated directory, independently of collection size.
pub struct Reader<'a> {
    collection: &'a Collection,
    model: Option<&'a dyn Embedder>,
    cache: Option<SemanticIndex<'a>>,
    hierarchical: bool,
}

impl Reader<'_> {
    pub fn hierarchical(mut self) -> Result<Self> {
        if self.model.is_none() {
            return Err(Error::NoEmbeddings);
        }
        self.hierarchical = true;
        self.cache = None;
        Ok(self)
    }

    pub fn search(&mut self, query: &str, limit: usize, semantic: bool) -> Result<Value> {
        self.retrieve(query, limit, semantic, None)
    }

    /// Pack whole verified quotations only, with a bounded UTF-8 byte budget.
    pub fn context(&mut self, query: &str, budget: usize) -> Result<Value> {
        if !(1..=65536).contains(&budget) {
            return Err(Error::Invalid("expected 1..65536 context bytes".into()));
        }
        self.retrieve(query, 5, self.model.is_some(), Some(budget))
    }

    fn retrieve(
        &mut self,
        query: &str,
        limit: usize,
        semantic: bool,
        budget: Option<usize>,
    ) -> Result<Value> {
        if !(1..=20).contains(&limit)
            || query.trim().is_empty()
            || query.len() > 4096
            || (!semantic && query.len() < 4)
            || (semantic && !query.chars().any(char::is_alphanumeric))
        {
            return Err(Error::Invalid("invalid collection query or limit".into()));
        }
        if semantic && self.model.is_none() {
            return Err(Error::NoEmbeddings);
        }
        let mut hits = Vec::new();
        let mut capped = false;
        let mut gap = false;
        let mut vector_bytes = 0;
        let mut decoded = 0;
        let mut checked = 0;
        for r in self.collection.revisions.iter().filter(|r| r.current) {
            let root = self.collection.store.dir();
            let reference =
                |offset, length, digest| r.part.reference(&r.doc_id, offset, length, digest);
            checked += 1;
            if semantic {
                let model = self.model.ok_or(Error::NoEmbeddings)?;
                let hierarchical = self.hierarchical;
                let open = || {
                    let index = r.part.semantic(root, model)?;
                    if hierarchical {
                        index.hierarchical()
                    } else {
                        Ok(index)
                    }
                };
                // Keep the first live directory between requests. Other
                // archives are opened and dropped one at a time.
                let transient;
                let index = if checked == 1 {
                    if self.cache.is_none() {
                        self.cache = Some(open()?);
                    }
                    self.cache.as_ref().ok_or(Error::NoEmbeddings)?
                } else {
                    transient = open()?;
                    &transient
                };
                let result = index.search(query, limit)?;
                vector_bytes += result.vector_read_bytes;
                decoded += result.work.decoded_bytes;
                for h in result.hits {
                    hits.push(Quotation {
                        evidence: reference(h.offset, h.length, h.blake3),
                        possible_record_gap: crate::store::needs_review(&h.text),
                        text: h.text,
                        score: h.score,
                    });
                }
                hits.sort_by(|a, b| b.score.total_cmp(&a.score));
            } else {
                let archive = r.part.archive(root)?;
                let result = archive.search(query, limit)?;
                decoded += result.work.decoded_bytes;
                capped |= result.stop_reason.is_some();
                for h in result.hits {
                    if budget.is_some() {
                        let (quote, bytes) = r.surrounding(&archive, &h)?;
                        decoded += bytes;
                        hits.push(quote);
                        continue;
                    }
                    hits.push(Quotation {
                        evidence: reference(h.offset, h.length, h.blake3),
                        possible_record_gap: crate::store::needs_review(query),
                        text: query.to_owned(),
                        score: 1.,
                    });
                }
            }
            gap |= hits.iter().any(|h| h.possible_record_gap);
            capped |= hits.len() > limit;
            hits.truncate(limit);
        }
        self.collection.check_current()?;
        if let Some(budget) = budget {
            return Ok(pack_context(hits, budget, semantic, capped, gap));
        }
        let status = if hits.is_empty() {
            if capped { "candidate_limit" } else { "unknown" }
        } else if semantic {
            "semantic_candidate"
        } else {
            "evidence"
        };
        Ok(
            json!({"status":status,"approximate":semantic,"hits":hits,"candidates_capped":capped,
            "catalog_blake3":self.collection.catalog_digest(), "archives_checked":checked, "possible_record_gap":gap,
            "vector_read_bytes":vector_bytes,"decoded_bytes":decoded}),
        )
    }
}

fn pack_context(
    hits: Vec<Quotation>,
    budget: usize,
    semantic: bool,
    capped: bool,
    gap: bool,
) -> Value {
    let mut rendered = String::new();
    let mut snippets = Vec::new();
    let mut skipped = 0;
    let mut seen = std::collections::HashSet::new();
    for h in hits {
        let r = &h.evidence;
        if !seen.insert((r.revision.clone(), r.offset, r.length)) {
            continue;
        }
        let body = format!(
            "--- [{}] {}@{}+{}\n{}\n",
            snippets.len() + 1,
            r.doc_id,
            r.offset,
            r.length,
            h.text
        );
        if rendered.len() + body.len() > budget {
            skipped += 1;
            continue;
        }
        rendered.push_str(&body);
        snippets.push(h);
    }
    let (status, guidance) = if snippets.is_empty() {
        if skipped > 0 {
            ("insufficient_budget", "increase_budget")
        } else if capped {
            ("candidate_limit", "refine_query")
        } else {
            ("unknown", "no_support")
        }
    } else {
        let status = if semantic {
            "semantic_candidate"
        } else {
            "evidence"
        };
        let guidance = if gap {
            "check_record_gap"
        } else if semantic {
            "review_relevance"
        } else if capped {
            "partial_results"
        } else {
            "review_sources"
        };
        (status, guidance)
    };
    json!({"status":status,"guidance":guidance,"verified":!snippets.is_empty(),"approximate":semantic,
        "candidates_capped":capped,"possible_record_gap":gap,"skipped_over_budget":skipped,
        "used_bytes":rendered.len(),"budget_bytes":budget,"rendered":rendered,"snippets":snippets})
}

impl Collection {
    /// Compare pinned block identities of explicitly selected live documents.
    pub fn resolve(&self, documents: &[String]) -> Result<Value> {
        let mut seen = std::collections::HashSet::new();
        if !(1..=64).contains(&documents.len())
            || documents
                .iter()
                .any(|id| id.trim().is_empty() || !seen.insert(id))
        {
            return Err(Error::Invalid(
                "expected 1..64 distinct document ids".into(),
            ));
        }
        let mut active = Vec::new();
        let mut sources = Vec::new();
        for id in documents {
            let mut versions = Vec::new();
            for r in self.revisions.iter().filter(|r| &r.doc_id == id) {
                if r.current {
                    let archive = r.part.archive(self.store.dir())?;
                    active.push((archive.source_bytes(), archive.block_identity()));
                }
                versions.push(json!({"revision":r.part.revision,"current":r.current,"withdrawn_at":r.withdrawn_at,"recorded_at":r.part.recorded_at}));
            }
            sources.push(json!({"doc_id":id,"revisions":versions}));
        }
        self.check_current()?;
        let status = if active.windows(2).any(|w| w[0] != w[1]) {
            "conflict"
        } else if active.len() != documents.len() {
            "unknown"
        } else {
            "current"
        };
        Ok(json!({"sources":sources,"status":status}))
    }
}
