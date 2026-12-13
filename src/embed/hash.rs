//! A deterministic, model-free embedder for tests and CI.

use std::collections::BTreeMap;

use super::{Embedder, EmbedderInfo, TextKind, normalize};
use crate::error::Result;

/// Feature-hashes character bigrams and trigrams into a fixed-size vector.
///
/// It is not a semantic model: it only rewards shared character n-grams. It
/// exists so the embedding path (index vectors, identity checks, hybrid
/// ranking, re-index) runs in CI without downloading model weights.
pub struct HashEmbedder {
    info: EmbedderInfo,
}

impl HashEmbedder {
    /// Registry name.
    pub const NAME: &'static str = "hash-ngram-v1";
    /// Default vector length.
    pub const DEFAULT_DIMS: usize = 256;

    /// The registered configuration.
    pub fn new() -> Self {
        Self::with_dims(Self::DEFAULT_DIMS)
    }

    /// A variant with another vector length (a different embedder identity).
    ///
    /// # Panics
    /// If `dims` is zero.
    pub fn with_dims(dims: usize) -> Self {
        assert!(dims > 0, "dims must be positive");
        Self {
            info: EmbedderInfo {
                name: Self::NAME.to_owned(),
                model: "memory-pager/hash-ngram".to_owned(),
                revision: "1".to_owned(),
                files: BTreeMap::new(),
                dims,
                max_tokens: usize::MAX,
                query_prefix: String::new(),
                document_prefix: String::new(),
                pooling: "char-2,3-gram-hash+l2".to_owned(),
            },
        }
    }

    fn embed_one(&self, text: &str) -> Vec<f32> {
        let dims = self.info.dims;
        let chars: Vec<char> = text.chars().flat_map(char::to_lowercase).collect();
        let mut vector = vec![0.0_f32; dims];
        for n in 2..=3 {
            for gram in chars.windows(n) {
                let gram: String = gram.iter().collect();
                let digest = crate::evidence::blake3(gram.as_bytes());
                let bucket = u64::from_le_bytes(digest[..8].try_into().expect("8 bytes"));
                // Lossless: the remainder is below `dims`, which is a usize.
                #[allow(clippy::cast_possible_truncation)]
                let slot = (bucket % dims as u64) as usize;
                vector[slot] += if digest[8] & 1 == 0 { 1.0 } else { -1.0 };
            }
        }
        normalize(&mut vector);
        vector
    }
}

impl Default for HashEmbedder {
    fn default() -> Self {
        Self::new()
    }
}

impl Embedder for HashEmbedder {
    fn info(&self) -> &EmbedderInfo {
        &self.info
    }

    fn embed(&self, texts: &[&str], _kind: TextKind) -> Result<Vec<Vec<f32>>> {
        Ok(texts.iter().map(|text| self.embed_one(text)).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::embed::cosine;

    #[test]
    fn deterministic_unit_vectors_that_reward_shared_ngrams() {
        let embedder = HashEmbedder::new();
        let texts = [
            "ディスクが満杯です",
            "ディスクが満杯になった",
            "猫が寝ている",
        ];
        let a = embedder.embed(&texts, TextKind::Document).unwrap();
        let b = embedder.embed(&texts, TextKind::Document).unwrap();
        assert_eq!(a, b);
        for vector in &a {
            assert_eq!(vector.len(), HashEmbedder::DEFAULT_DIMS);
            assert!((cosine(vector, vector) - 1.0).abs() < 1e-5);
        }
        assert!(cosine(&a[0], &a[1]) > cosine(&a[0], &a[2]));
    }
}
