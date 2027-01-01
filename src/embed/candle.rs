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
use tokenizers::{Model, Tokenizer, TruncationParams, utils::parallelism::MaybeParallelIterator};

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
    documents: std::sync::OnceLock<Box<[DocumentSlot]>>,
}

// Each slot belongs to one immutable model. Keep at most 4 MiB of pooled
// vectors, without retaining text, query embeddings, scores or provenance.
const SLOTS: usize = 4096;
type DocumentSlot = std::sync::Mutex<Option<([u8; 32], Vec<f32>)>>;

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
            documents: std::sync::OnceLock::new(),
        })
    }

    fn vector(&self, text: &str, kind: TextKind) -> Result<Vec<f32>> {
        let row = self.ids(text)?;
        // With no special tokens the post-processor can discard
        // overflow metadata. Count all tokens before pooling.
        if row.len() > self.info.max_tokens {
            return Err(Error::Embedding(format!(
                "{kind:?} exceeds {} tokens",
                self.info.max_tokens
            )));
        }
        let mut vector = vec![0.; self.info.dims];
        for id in row {
            // The pinned vocabulary reserves 1 for [UNK].
            if id != 1 {
                for (out, value) in vector.iter_mut().zip(&self.table[id as usize]) {
                    *out += value;
                }
            }
        }
        normalize(&mut vector);
        Ok(vector)
    }

    fn document(&self, text: &str) -> Result<Vec<f32>> {
        let digest = crate::evidence::blake3(text.as_bytes());
        let slots = self
            .documents
            .get_or_init(|| (0..SLOTS).map(|_| DocumentSlot::default()).collect());
        let index = usize::from(u16::from_le_bytes([digest[0], digest[1]])) % SLOTS;
        let mut slot = slots[index]
            .lock()
            .map_err(|_| Error::Embedding("document cache poisoned".into()))?;
        if let Some((key, vector)) = &*slot
            && *key == digest
        {
            return Ok(vector.clone());
        }
        let vector = self.vector(text, TextKind::Document)?;
        *slot = Some((digest, vector.clone()));
        Ok(vector)
    }

    // A short batch of passages can still contain thousands of WordPieces.
    // Bound parallelism independently of the shared inference pool and join
    // contiguous slices in input order, including on a cache collision.
    fn documents(&self, texts: &[&str], bytes: usize) -> Result<Vec<Vec<f32>>> {
        let encode = |part: &[&str]| {
            part.iter()
                .map(|s| self.document(s))
                .collect::<Result<Vec<_>>>()
        };
        let lanes = (bytes / (8 << 10)).min(texts.len() / 16).min(4);
        if lanes < 2 {
            return encode(texts);
        }
        let lanes = std::thread::available_parallelism().map_or(1, |n| lanes.min(n.get()));
        let width = texts.len().div_ceil(lanes);
        std::thread::scope(|scope| {
            let (first, rest) = texts.split_at(width);
            let mut handles = Vec::new();
            for part in rest.chunks(width) {
                handles.push(
                    std::thread::Builder::new()
                        .spawn_scoped(scope, move || encode(part))
                        .map_err(model_error)?,
                );
            }
            let first = encode(first);
            let others: Vec<_> = handles
                .into_iter()
                .map(std::thread::ScopedJoinHandle::join)
                .collect();
            let mut vectors = first?;
            for result in others {
                vectors.extend(result.map_err(|_| model_error("document worker failed"))??);
            }
            Ok(vectors)
        })
    }

    // The pinned Potion tokenizer uses uncased BERT with no padding or
    // truncation. These four separators cannot occur inside its five
    // added tokens. Preserve full normalization for Unicode, controls and
    // possible special tokens. WordPiece still owns all subword splitting.
    fn ids(&self, text: &str) -> Result<Vec<u32>> {
        let model = self.tokenizer.get_model();
        let mut ids = Vec::new();
        let mut folded = String::new();
        for word in text
            .split([' ', '\t', '\r', '\n'])
            .filter(|s| !s.is_empty())
        {
            if !word.bytes().all(|b| b.is_ascii_graphic() && b != b'[') {
                let row = self
                    .tokenizer
                    .encode_fast(word, false)
                    .map_err(model_error)?;
                ids.extend_from_slice(row.get_ids());
                continue;
            }
            folded.clear();
            folded.push_str(word);
            folded.make_ascii_lowercase();
            let mut rest = folded.as_str();
            while !rest.is_empty() {
                let len = rest
                    .bytes()
                    .take_while(u8::is_ascii_alphanumeric)
                    .count()
                    .max(1);
                let (piece, tail) = rest.split_at(len);
                if len <= 100
                    && let Some(id) = model.token_to_id(piece)
                {
                    ids.push(id);
                } else {
                    ids.extend(
                        model
                            .tokenize(piece)
                            .map_err(model_error)?
                            .iter()
                            .map(|t| t.id),
                    );
                }
                rest = tail;
            }
        }
        Ok(ids)
    }
}

impl Embedder for Potion {
    fn info(&self) -> &EmbedderInfo {
        &self.info
    }
    fn embed(&self, texts: &[&str], kind: TextKind) -> Result<Vec<Vec<f32>>> {
        let bytes = texts.iter().map(|s| s.len()).sum::<usize>();
        let parallel = bytes > 64 << 10;
        if !parallel && kind == TextKind::Document && texts.len() > 1 {
            return self.documents(texts, bytes);
        }
        texts
            .into_maybe_par_iter_cond(parallel)
            .map(|text| self.vector(text, kind))
            .collect()
    }
}

#[test]
#[ignore = "requires the pinned Potion tokenizer and weights"]
fn potion_reuses_only_exact_documents() {
    let root = std::env::var_os("MEMORY_PAGER_MODELS").unwrap();
    let spec = super::registry::find(super::registry::POTION).unwrap();
    let model = Potion::load(spec, &Path::new(&root).join(spec.name)).unwrap();
    let a = "東京 Blue river";
    let slot = |s: &str| {
        let d = crate::evidence::blake3(s.as_bytes());
        usize::from(u16::from_le_bytes([d[0], d[1]])) % SLOTS
    };
    let b = (0..100_000)
        .map(|i| format!("green light {i}"))
        .find(|s| slot(s) == slot(a))
        .unwrap();
    let texts = [a, a, &b, a];
    let expected = model.embed(&texts, TextKind::Query).unwrap();
    assert!(model.documents.get().is_none());
    assert_ne!(expected[0], expected[2]);
    assert_eq!(model.embed(&texts, TextKind::Document).unwrap(), expected);
    let oversized = "a ".repeat(model.info.max_tokens + 1);
    assert!(model.embed(&[a, &oversized], TextKind::Document).is_err());
    // Enough distinct passages to exercise all four slices, with the
    // same two colliding entries assigned to different slices.
    let passages: Vec<_> = (0..67)
        .map(|i| format!("{i} {}", "green river ".repeat(45)))
        .collect();
    let mut batch: Vec<_> = passages.iter().map(String::as_str).collect();
    batch[0] = a;
    batch[35] = &b;
    batch[66] = a;
    assert_eq!(
        model.embed(&batch, TextKind::Document).unwrap(),
        model.embed(&batch, TextKind::Query).unwrap()
    );
    batch[66] = &oversized;
    assert!(model.embed(&batch, TextKind::Document).is_err());
}

#[test]
#[ignore = "requires the pinned Potion tokenizer and weights"]
fn potion_ids_match_full_encoding() {
    let root = std::env::var_os("MEMORY_PAGER_MODELS").unwrap();
    let spec = super::registry::find(super::registry::POTION).unwrap();
    let model = Potion::load(spec, &Path::new(&root).join(spec.name)).unwrap();
    let check = |text: &str| {
        let reference = model.tokenizer.encode_fast(text, false).unwrap();
        assert_eq!(model.ids(text).unwrap(), reference.get_ids(), "{text:?}");
    };
    for text in [
        "",
        "can'T A.B_3-45/9 https://x:90!!",
        "a[CLS]B [SEP][PAD] [UNK] [MASK] [mask]",
        "東京 ABC\tCafé\r\nfoo\u{301} A\u{0000}B  \u{FFFD} 𐐀💡",
        "aΣ ΑΣ Σ \u{00a0} control\u{000b}word",
        &"A".repeat(100),
        &"a".repeat(101),
    ] {
        check(text);
    }
    for byte in 0..=127 {
        check(&format!(
            "A1{}Wordп C{}d0",
            char::from(byte),
            char::from(byte)
        ));
    }
}
