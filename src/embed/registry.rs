//! Known embedding models, each pinned to an upstream revision and to the
//! SHA-256 of every file read at load time.
//!
//! The weights pin equals the Hugging Face LFS oid of `model.safetensors` at
//! that revision, so it can be checked against upstream without downloading.
//! `scripts/fetch-model.sh <name> <models-dir>` downloads exactly these files
//! at exactly these revisions. Adding a model means adding a spec here (and a
//! line in that script); why the default is the default is recorded in
//! `docs/embedding-candidates.md`.

/// A pinned local sentence-embedding model.
#[derive(Debug)]
pub struct ModelSpec {
    /// Registry name and directory name under the models dir.
    pub name: &'static str,
    /// Hugging Face repository.
    pub repo: &'static str,
    /// Pinned commit of `repo`.
    pub revision: &'static str,
    /// SPDX license id of the weights, as declared by the model card.
    pub license: &'static str,
    /// `(file name, SHA-256 hex)` for every file read at load time.
    pub files: &'static [(&'static str, &'static str)],
    pub query_prefix: &'static str,
    pub document_prefix: &'static str,
    /// Input token cap. Passages are at most 480 bytes (a hard cap of the
    /// segmenter), which stays under 512 tokens with the document prefix;
    /// a passage that would still be truncated is refused at index time.
    /// Long queries are refused too.
    pub max_tokens: usize,
}

/// Files every spec reads.
pub const CONFIG_FILE: &str = "config.json";
pub const TOKENIZER_FILE: &str = "tokenizer.json";
pub const WEIGHTS_FILE: &str = "model.safetensors";

/// ruri-v3 uses the same `SentencePiece` tokenizer file in every size.
const RURI_V3_TOKENIZER: &str = "0a94ac9a0a02c067bdef25b72ae9f4ee33f48f552e55988d444f6d25eeb1d062";

/// Static English encoder for high-throughput archive indexing.
pub const POTION: &str = "potion-base-8M";

/// All registered models; the first is the default.
pub const MODELS: &[ModelSpec] = &[
    ModelSpec {
        name: "ruri-v3-130m",
        repo: "cl-nagoya/ruri-v3-130m",
        revision: "e3114c6ee10dbab8b4b235fbc6dcf9dd4d5ac1a6",
        license: "Apache-2.0",
        files: &[
            (
                CONFIG_FILE,
                "d1dd6fc1235582f38e4d6820d4ca5b4e8e7a118320a9e346dffec162c2793284",
            ),
            (TOKENIZER_FILE, RURI_V3_TOKENIZER),
            (
                WEIGHTS_FILE,
                "1c342581efc23d0b50b92fb11ac1eeb02719691bcc59bdc0dc0b09a36b4fc6d1",
            ),
        ],
        query_prefix: "検索クエリ: ",
        document_prefix: "検索文書: ",
        max_tokens: 512,
    },
    ModelSpec {
        name: "ruri-v3-30m",
        repo: "cl-nagoya/ruri-v3-30m",
        revision: "24899e5de370b56d179604a007c0d727bf144504",
        license: "Apache-2.0",
        files: &[
            (
                CONFIG_FILE,
                "3230a8666ce50d245a0e68f5bff4682c419c541f1212ba001a497f327fb7a9e5",
            ),
            (TOKENIZER_FILE, RURI_V3_TOKENIZER),
            (
                WEIGHTS_FILE,
                "e94155e342cbfc33280c345c6e2912905fb5de6e1a3adeb938f395aafd2f8832",
            ),
        ],
        query_prefix: "検索クエリ: ",
        document_prefix: "検索文書: ",
        max_tokens: 512,
    },
    ModelSpec {
        name: POTION,
        repo: "minishlab/potion-base-8M",
        revision: "bf8b056651a2c21b8d2565580b8569da283cab23",
        license: "MIT",
        files: &[
            (
                CONFIG_FILE,
                "2a6ac0e9aaa356a68a5688070db78fc3a464fefe85d2f06a1905ce3718687553",
            ),
            (
                TOKENIZER_FILE,
                "e67e803f624fb4d67dea1c730d06e1067e1b14d830e2c2202569e3ef0f70bb50",
            ),
            (
                WEIGHTS_FILE,
                "f65d0f325faadc1e121c319e2faa41170d3fa07d8c89abd48ca5358d9a223de2",
            ),
        ],
        query_prefix: "",
        document_prefix: "",
        max_tokens: 512,
    },
];

/// The spec registered as `name`.
pub fn find(name: &str) -> Option<&'static ModelSpec> {
    MODELS.iter().find(|spec| spec.name == name)
}

// The ordinary store's CJK ranking and support cutoffs were measured
// only for these two encoders.
pub(crate) fn is_ruri(name: &str) -> bool {
    matches!(name, "ruri-v3-30m" | "ruri-v3-130m")
}

/// Every selectable embedder name, including the test-only hash embedder.
pub fn names() -> Vec<&'static str> {
    MODELS
        .iter()
        .map(|spec| spec.name)
        .chain([super::HashEmbedder::NAME])
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_embedder_is_registered_first() {
        assert_eq!(MODELS[0].name, super::super::DEFAULT_EMBEDDER);
        assert!(names().contains(&super::super::HashEmbedder::NAME));
    }

    #[test]
    fn every_spec_pins_a_full_revision_and_every_file() {
        for spec in MODELS {
            assert_eq!(spec.revision.len(), 40, "{}", spec.name);
            for file in [CONFIG_FILE, TOKENIZER_FILE, WEIGHTS_FILE] {
                let digest = spec.files.iter().find(|(name, _)| *name == file);
                assert_eq!(
                    digest.map(|(_, d)| d.len()),
                    Some(64),
                    "{} {file}",
                    spec.name
                );
            }
        }
    }
}
