//! Local CPU inference for registered `ModernBERT` models with candle (pure
//! Rust): the official safetensors weights and `tokenizer.json` are read from
//! disk, checked against the registry's SHA-256 pins, and run without Python
//! or a network.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use candle_core::{DType, Device, Tensor};
use candle_nn::VarBuilder;
use candle_transformers::models::modernbert::{Config, ModernBert};
use sha2::{Digest, Sha256};
use tokenizers::{Tokenizer, TruncationParams};

use super::registry::{CONFIG_FILE, ModelSpec, TOKENIZER_FILE, WEIGHTS_FILE};
use super::{Embedder, EmbedderInfo, TextKind, normalize};
use crate::error::{Error, Result};
use crate::evidence::to_hex;

/// Inputs per forward pass; bounds peak memory.
const MAX_BATCH: usize = 16;

/// A registered model loaded for CPU inference.
pub struct CandleEmbedder {
    info: EmbedderInfo,
    tokenizer: Tokenizer,
    network: ModernBert,
    pad_id: u32,
    /// Most padding tokens one input may carry in a batch. `ModernBERT`'s
    /// sliding-window layers give a padding position no visible key once it
    /// is more than half a window past the last real token; its attention row
    /// is then all `-inf` and turns into NaN, which leaks into real tokens in
    /// later layers. Batches are built so padding stays below this bound.
    max_padding: usize,
    device: Device,
}

impl CandleEmbedder {
    /// Loads `spec` from `dir`, refusing any file whose SHA-256 differs from
    /// the pin.
    pub fn load(spec: &ModelSpec, dir: &Path) -> Result<Self> {
        let mut files = BTreeMap::new();
        let mut read_pinned = |name: &str| -> Result<Vec<u8>> {
            let path = dir.join(name);
            let bytes = fs::read(&path).map_err(|source| Error::ModelFileMissing {
                path: path.clone(),
                name: spec.name.to_owned(),
                source,
            })?;
            let expected = spec
                .files
                .iter()
                .find(|(file, _)| *file == name)
                .map(|(_, digest)| *digest)
                .ok_or_else(|| Error::Embedding(format!("{}: {name} is not pinned", spec.name)))?;
            let actual = to_hex(&Sha256::digest(&bytes));
            if actual != expected {
                return Err(Error::ModelFileMismatch {
                    path,
                    expected: expected.to_owned(),
                    actual,
                });
            }
            files.insert(name.to_owned(), actual);
            Ok(bytes)
        };
        let config = read_pinned(CONFIG_FILE)?;
        let tokenizer = read_pinned(TOKENIZER_FILE)?;
        let weights = read_pinned(WEIGHTS_FILE)?;

        let device = Device::Cpu;
        let vb = VarBuilder::from_buffered_safetensors(weights, DType::F32, &device)
            .map_err(model_error)?;
        let config: Config = serde_json::from_slice(&config)?;
        // candle expects `model.`-prefixed names (the masked-LM checkpoint
        // layout); ruri ships the bare encoder.
        let vb = vb.rename_f(|name| name.strip_prefix("model.").unwrap_or(name).to_owned());
        let network = ModernBert::load(vb, &config).map_err(model_error)?;

        let mut tokenizer = Tokenizer::from_bytes(&tokenizer).map_err(model_error)?;
        tokenizer
            .with_truncation(Some(TruncationParams {
                max_length: spec.max_tokens,
                ..TruncationParams::default()
            }))
            .map_err(model_error)?;
        tokenizer.with_padding(None);

        Ok(Self {
            info: EmbedderInfo {
                name: spec.name.to_owned(),
                model: spec.repo.to_owned(),
                revision: spec.revision.to_owned(),
                files,
                dims: config.hidden_size,
                max_tokens: spec.max_tokens,
                query_prefix: spec.query_prefix.to_owned(),
                document_prefix: spec.document_prefix.to_owned(),
                pooling: "mean+l2".to_owned(),
            },
            tokenizer,
            network,
            pad_id: config.pad_token_id,
            max_padding: config.local_attention / 2,
            device,
        })
    }

    /// Mean-pooled, L2-normalised embeddings of equally padded token rows.
    fn forward(&self, rows: &[&[u32]]) -> Result<Vec<Vec<f32>>> {
        let width = rows.iter().map(|row| row.len()).max().unwrap_or(0);
        let mut ids = Vec::with_capacity(rows.len() * width);
        let mut mask = Vec::with_capacity(rows.len() * width);
        for row in rows {
            ids.extend_from_slice(row);
            ids.extend(std::iter::repeat_n(self.pad_id, width - row.len()));
            mask.extend(std::iter::repeat_n(1_u32, row.len()));
            mask.extend(std::iter::repeat_n(0_u32, width - row.len()));
        }
        let shape = (rows.len(), width);
        let ids = Tensor::from_vec(ids, shape, &self.device).map_err(model_error)?;
        let mask = Tensor::from_vec(mask, shape, &self.device).map_err(model_error)?;
        let hidden = self.network.forward(&ids, &mask).map_err(model_error)?;
        let weights = mask
            .to_dtype(DType::F32)
            .and_then(|m| m.unsqueeze(2))
            .map_err(model_error)?;
        let pooled = hidden
            .broadcast_mul(&weights)
            .and_then(|sum| sum.sum(1))
            .and_then(|sum| sum.broadcast_div(&weights.sum(1)?))
            .and_then(|mean| mean.to_vec2::<f32>())
            .map_err(model_error)?;
        Ok(pooled
            .into_iter()
            .map(|mut vector| {
                normalize(&mut vector);
                vector
            })
            .collect())
    }
}

impl Embedder for CandleEmbedder {
    fn info(&self) -> &EmbedderInfo {
        &self.info
    }

    fn embed(&self, texts: &[&str], kind: TextKind) -> Result<Vec<Vec<f32>>> {
        let prefix = self.info.prefix(kind);
        let prefixed: Vec<String> = texts.iter().map(|text| format!("{prefix}{text}")).collect();
        let encoded = self.encode(&prefixed)?;
        // A truncated passage would be indexed without its tail, so it could
        // never be found by that tail. The segmenter keeps passages short
        // enough; this catches any input that still is not.
        if kind == TextKind::Document
            && let Some(index) = encoded.iter().position(|(_, truncated)| *truncated)
        {
            return Err(Error::Embedding(format!(
                "{}: a passage of {} bytes exceeds the {}-token input limit and would be truncated",
                self.info.name,
                texts[index].len(),
                self.info.max_tokens
            )));
        }
        self.run(&encoded.into_iter().map(|(ids, _)| ids).collect::<Vec<_>>())
    }
}

impl CandleEmbedder {
    /// Embeds texts exactly as given, without the query/document prefix.
    /// For comparing against reference outputs that spell the prefix out.
    pub fn embed_raw(&self, texts: &[impl AsRef<str>]) -> Result<Vec<Vec<f32>>> {
        let encoded = self.encode(texts)?;
        self.run(&encoded.into_iter().map(|(ids, _)| ids).collect::<Vec<_>>())
    }

    /// Token ids of each text, and whether truncation to `max_tokens` cut it.
    fn encode(&self, texts: &[impl AsRef<str>]) -> Result<Vec<(Vec<u32>, bool)>> {
        texts
            .iter()
            .map(|text| {
                self.tokenizer
                    .encode(text.as_ref(), true)
                    .map(|encoding| {
                        let truncated = !encoding.get_overflowing().is_empty();
                        (encoding.get_ids().to_vec(), truncated)
                    })
                    .map_err(model_error)
            })
            .collect()
    }

    /// Embeds token rows, batching rows of similar length.
    fn run(&self, encoded: &[Vec<u32>]) -> Result<Vec<Vec<f32>>> {
        // Shortest first, so each batch pads little and within `max_padding`.
        let mut order: Vec<usize> = (0..encoded.len()).collect();
        order.sort_by_key(|&index| encoded[index].len());
        let mut out = vec![Vec::new(); encoded.len()];
        let mut start = 0;
        while start < order.len() {
            let shortest = encoded[order[start]].len();
            let mut end = start + 1;
            while end < order.len()
                && end - start < MAX_BATCH
                && encoded[order[end]].len() - shortest < self.max_padding
            {
                end += 1;
            }
            let rows: Vec<&[u32]> = order[start..end]
                .iter()
                .map(|&index| encoded[index].as_slice())
                .collect();
            for (&index, vector) in order[start..end].iter().zip(self.forward(&rows)?) {
                out[index] = vector;
            }
            start = end;
        }
        Ok(out)
    }
}

fn model_error(error: impl std::fmt::Display) -> Error {
    Error::Embedding(error.to_string())
}
