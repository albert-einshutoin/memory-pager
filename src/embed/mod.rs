//! Pluggable text embedders for semantic retrieval.
//!
//! An [`Embedder`] maps text to unit-length vectors. Its [`EmbedderInfo`] is
//! recorded in the index next to the passage vectors, and a query is only
//! scored against vectors made by an embedder with identical info: any change
//! of model, revision, weight files, prefixes or pooling means re-index (see
//! [`crate::Store::reindex`]), never a silent mix of vector spaces.
//!
//! Embedders are chosen by name through [`load`]. The built-in names are the
//! model registry in [`registry`] plus the deterministic [`HashEmbedder`],
//! which needs no model files and exists for tests and CI.

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};

mod hash;
pub mod registry;

#[cfg(feature = "candle")]
mod candle;

#[cfg(feature = "candle")]
pub use self::candle::CandleEmbedder;
pub use hash::HashEmbedder;

/// Name of the default embedder used by `ingest` and `reindex`.
pub const DEFAULT_EMBEDDER: &str = "ruri-v3-130m";

/// Whether text is a search query or a passage to be searched. Asymmetric
/// models (e.g. ruri) prepend a different prefix to each.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextKind {
    Query,
    Document,
}

/// Identity of an embedder. Two embedders whose info differs produce vectors
/// that must not be compared.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EmbedderInfo {
    /// Registry name, e.g. `ruri-v3-130m`.
    pub name: String,
    /// Upstream model id, e.g. `cl-nagoya/ruri-v3-130m`.
    pub model: String,
    /// Pinned upstream revision (commit hash) or implementation version.
    pub revision: String,
    /// SHA-256 hex digest of each file the embedder was loaded from.
    pub files: BTreeMap<String, String>,
    /// Vector length.
    pub dims: usize,
    /// Input token cap: overlong queries and passages are refused.
    pub max_tokens: usize,
    pub query_prefix: String,
    pub document_prefix: String,
    /// Pooling and normalisation, e.g. `mean+l2`.
    pub pooling: String,
}

impl EmbedderInfo {
    /// One-line identity, e.g.
    /// `ruri-v3-130m (cl-nagoya/ruri-v3-130m@e3114c6e, 512 dims, id 1f2e3d4c)`.
    /// The trailing id digests every field, so two infos that differ only in
    /// file digests or prefixes still describe differently.
    pub fn describe(&self) -> String {
        let short = self.revision.get(..8).unwrap_or(&self.revision);
        let id = serde_json::to_vec(self).map_or_else(
            |_| "?".to_owned(),
            |json| crate::evidence::to_hex(&crate::evidence::blake3(&json))[..8].to_owned(),
        );
        format!(
            "{} ({}@{short}, {} dims, id {id})",
            self.name, self.model, self.dims
        )
    }

    /// The prefix this embedder prepends for `kind`.
    pub fn prefix(&self, kind: TextKind) -> &str {
        match kind {
            TextKind::Query => &self.query_prefix,
            TextKind::Document => &self.document_prefix,
        }
    }
}

/// Maps text to L2-normalised vectors of `info().dims` floats.
pub trait Embedder {
    /// Identity recorded in the index.
    fn info(&self) -> &EmbedderInfo;

    /// Embeds each text (the embedder adds its own prefix for `kind`).
    /// Returns one unit-length vector per input, in input order.
    fn embed(&self, texts: &[&str], kind: TextKind) -> Result<Vec<Vec<f32>>>;
}

/// Loads the embedder registered as `name`, reading model files from
/// `<models_dir>/<name>/`. Model files are never downloaded; their digests
/// must match the registry pins.
pub fn load(name: &str, models_dir: Option<&Path>) -> Result<Box<dyn Embedder>> {
    if name == HashEmbedder::NAME {
        return Ok(Box::new(HashEmbedder::new()));
    }
    let spec = registry::find(name).ok_or_else(|| Error::UnknownEmbedder {
        name: name.to_owned(),
        known: registry::names().join(", "),
    })?;
    let dir = models_dir
        .ok_or_else(|| Error::ModelsDirRequired {
            name: name.to_owned(),
        })?
        .join(spec.name);
    load_spec(spec, &dir)
}

#[cfg(feature = "candle")]
fn load_spec(spec: &'static registry::ModelSpec, dir: &Path) -> Result<Box<dyn Embedder>> {
    if spec.name == registry::POTION {
        return Ok(Box::new(candle::Potion::load(spec, dir)?));
    }
    Ok(Box::new(CandleEmbedder::load(spec, dir)?))
}

#[cfg(not(feature = "candle"))]
fn load_spec(spec: &'static registry::ModelSpec, _dir: &Path) -> Result<Box<dyn Embedder>> {
    Err(Error::Embedding(format!(
        "{} needs the `candle` feature, which this build lacks",
        spec.name
    )))
}

/// Dot product; equals cosine similarity for unit-length vectors.
pub fn cosine(a: &[f32], b: &[f32]) -> f32 {
    a.iter().zip(b).map(|(x, y)| x * y).sum()
}

/// Scales `vector` to unit length (left as is when it is all zeros).
pub(crate) fn normalize(vector: &mut [f32]) {
    let norm = vector.iter().map(|x| x * x).sum::<f32>().sqrt();
    if norm > 0.0 {
        for x in vector {
            *x /= norm;
        }
    }
}
