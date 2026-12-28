//! Local CPU inference for pinned transformer and static models with candle (pure
//! Rust): the official safetensors weights and `tokenizer.json` are read from
//! disk, checked against the registry's SHA-256 pins, and run without Python
//! or a network.

use std::collections::BTreeMap;
use std::fs;
use std::io::Read;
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

struct Pinned {
    info: EmbedderInfo,
    config: Vec<u8>,
    tokenizer: Tokenizer,
    weights: Vec<u8>,
}

fn pinned_files(spec: &ModelSpec, dir: &Path) -> Result<Pinned> {
    let mut files = BTreeMap::new();
    let mut read_pinned = |name: &str| -> Result<Vec<u8>> {
        let path = dir.join(name);
        let missing = |source| Error::ModelFileMissing {
            path: path.clone(),
            name: spec.name.to_owned(),
            source,
        };
        // Bound allocations before digest verification, including growth
        // between stat and read. The largest registered weights are 504 MiB.
        let limit = match name {
            CONFIG_FILE => 1 << 20,
            TOKENIZER_FILE => 8 << 20,
            WEIGHTS_FILE if spec.name == super::registry::POTION => 32 << 20,
            WEIGHTS_FILE => 512 << 20,
            _ => return Err(Error::Invalid("unexpected model file".into())),
        };
        let meta = fs::metadata(&path).map_err(missing)?;
        if !meta.is_file() || meta.len() > limit {
            return Err(Error::Invalid(format!(
                "invalid or oversized model file: {}",
                path.display()
            )));
        }
        let mut bytes = Vec::with_capacity(usize::try_from(meta.len()).map_err(model_error)? + 1);
        fs::File::open(&path)
            .map_err(missing)?
            .take(meta.len() + 1)
            .read_to_end(&mut bytes)
            .map_err(missing)?;
        if bytes.len() as u64 != meta.len() {
            return Err(Error::Invalid(
                "model file size changed while reading".into(),
            ));
        }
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

    let mut tokenizer = Tokenizer::from_bytes(&tokenizer).map_err(model_error)?;
    tokenizer
        .with_truncation(
            (spec.name != super::registry::POTION).then_some(TruncationParams {
                max_length: spec.max_tokens,
                ..TruncationParams::default()
            }),
        )
        .map_err(model_error)?;
    tokenizer.with_padding(None);
    Ok(Pinned {
        info: EmbedderInfo {
            name: spec.name.to_owned(),
            model: spec.repo.to_owned(),
            revision: spec.revision.to_owned(),
            files,
            dims: 0,
            max_tokens: spec.max_tokens,
            query_prefix: spec.query_prefix.to_owned(),
            document_prefix: spec.document_prefix.to_owned(),
            pooling: "mean+l2".to_owned(),
        },
        tokenizer,
        config,
        weights,
    })
}

impl CandleEmbedder {
    /// Loads `spec` from `dir`, refusing any file whose SHA-256 differs from
    /// the pin.
    pub fn load(spec: &ModelSpec, dir: &Path) -> Result<Self> {
        let Pinned {
            info,
            config,
            tokenizer,
            weights,
        } = pinned_files(spec, dir)?;
        let device = Device::Cpu;
        let vb = VarBuilder::from_buffered_safetensors(weights, DType::F32, &device)
            .map_err(model_error)?;
        let config: Config = serde_json::from_slice(&config)?;
        // candle expects `model.`-prefixed names (the masked-LM checkpoint
        // layout); ruri ships the bare encoder.
        let vb = vb.rename_f(|name| name.strip_prefix("model.").unwrap_or(name).to_owned());
        let network = ModernBert::load(vb, &config).map_err(model_error)?;

        Ok(Self {
            info: EmbedderInfo {
                dims: config.hidden_size,
                ..info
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
        if let Some(index) = encoded.iter().position(|(_, truncated)| *truncated) {
            return Err(Error::Embedding(format!(
                "{}: {kind:?} of {} bytes exceeds the {}-token input limit and would be truncated",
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

// Potion stores one learned vector per WordPiece. Normalizing the sum
// gives the normalized mean without an intermediate division.
pub(super) struct Potion {
    info: EmbedderInfo,
    tokenizer: Tokenizer,
    table: Vec<Vec<f32>>,
}

impl Potion {
    pub(super) fn load(spec: &ModelSpec, dir: &Path) -> Result<Self> {
        let Pinned {
            mut info,
            tokenizer,
            weights,
            ..
        } = pinned_files(spec, dir)?;
        let tensor = candle_core::safetensors::load_buffer(&weights, &Device::Cpu)
            .map_err(model_error)?
            .remove("embeddings")
            .ok_or_else(|| Error::Embedding("missing static embeddings".into()))?;
        if tensor.dims() != [tokenizer.get_vocab_size(true), 256] {
            return Err(Error::Embedding("unexpected static embedding shape".into()));
        }
        info.dims = 256;
        info.pooling = "wordpiece-mean-no-unk+l2".into();
        Ok(Self {
            info,
            tokenizer,
            table: tensor.to_vec2().map_err(model_error)?,
        })
    }
}

impl Embedder for Potion {
    fn info(&self) -> &EmbedderInfo {
        &self.info
    }
    fn embed(&self, texts: &[&str], kind: TextKind) -> Result<Vec<Vec<f32>>> {
        let rows = self
            .tokenizer
            .encode_batch_fast(texts.to_vec(), false)
            .map_err(model_error)?;
        rows.into_iter()
            .map(|row| {
                // With no special tokens the post-processor can discard
                // overflow metadata. Count all tokens before pooling.
                if row.len() > self.info.max_tokens {
                    return Err(Error::Embedding(format!(
                        "{kind:?} exceeds {} tokens",
                        self.info.max_tokens
                    )));
                }
                let mut vector = vec![0.; self.info.dims];
                for &id in row.get_ids() {
                    // The pinned vocabulary reserves 1 for [UNK].
                    if id != 1 {
                        for (out, value) in vector.iter_mut().zip(&self.table[id as usize]) {
                            *out += value;
                        }
                    }
                }
                normalize(&mut vector);
                Ok(vector)
            })
            .collect()
    }
}
