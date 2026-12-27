use std::fmt;
use std::path::PathBuf;

/// Errors produced by Memory Pager.
#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    Invalid(String),
    /// A QZT read, write or verification failed.
    Qzt(qzt::QztError),
    /// Filesystem access failed.
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
    /// The index file could not be parsed or written.
    Index(serde_json::Error),
    /// An ingested file is not valid UTF-8 (QZT stores UTF-8 text).
    NotUtf8 {
        path: PathBuf,
    },
    /// The index was built for a different `.qzt` file than the one on disk.
    StoreIdentityMismatch {
        expected: String,
        actual: String,
    },
    /// The exact catalog bytes differ from the caller's trusted digest.
    CatalogMismatch {
        expected: String,
        actual: String,
    },
    /// An evidence ref names a different QZT container.
    ContainerMismatch {
        expected: String,
        actual: String,
    },
    /// An evidence ref names a document the index does not know.
    UnknownDocument(String),
    /// An evidence ref range lies outside its document.
    RangeOutsideDocument {
        doc_id: String,
    },
    /// Restored ref bytes disagree with the verified document bytes.
    DocumentRangeMismatch {
        doc_id: String,
    },
    /// The index file declares an unsupported format or version.
    UnsupportedIndex(String),
    /// The index's document list is not exactly the container's Document
    /// Index (same ids, order, offsets, lengths and checksums, covering the
    /// whole content without gaps).
    DocumentListMismatch(String),
    /// A hex digest field is malformed.
    InvalidHex(String),
    /// Verified evidence was not valid UTF-8.
    SnippetNotUtf8 {
        doc_id: String,
    },
    /// Ingest target already holds files; containers are never overwritten.
    StoreNotEmpty {
        path: PathBuf,
    },
    /// The index was built by a different indexer than this build runs.
    IndexerMismatch {
        expected: String,
        actual: String,
    },
    /// Packing and re-count trimming left no snippet, and the token counter
    /// charges more than the budget for that empty context. Not returned when
    /// a non-empty context fits, even if the empty render would not.
    BudgetUnsatisfiable {
        counter: String,
        budget: usize,
        empty_cost: usize,
    },
    /// No embedder is registered under this name.
    UnknownEmbedder {
        name: String,
        known: String,
    },
    /// A model embedder was selected but no models directory was given.
    ModelsDirRequired {
        name: String,
    },
    /// A model file could not be read.
    ModelFileMissing {
        path: PathBuf,
        name: String,
        source: std::io::Error,
    },
    /// A model file's SHA-256 differs from the registry pin.
    ModelFileMismatch {
        path: PathBuf,
        expected: String,
        actual: String,
    },
    /// Loading or running an embedding model failed.
    Embedding(String),
    /// The query embedder differs from the one that built the index vectors.
    EmbedderMismatch {
        index: String,
        query: String,
    },
    /// Semantic ranking was requested but the index holds no vectors.
    NoEmbeddings,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(message) => f.write_str(message),
            Self::Qzt(error) => write!(f, "qzt: {error}"),
            Self::Io { path, source } => write!(f, "{}: {source}", path.display()),
            Self::Index(error) => write!(f, "index: {error}"),
            Self::NotUtf8 { path } => write!(f, "{}: not valid UTF-8 text", path.display()),
            Self::StoreIdentityMismatch { expected, actual } => write!(
                f,
                "evidence file identity mismatch: index expects blake3 {expected}, file is {actual}"
            ),
            Self::CatalogMismatch { expected, actual } => write!(
                f,
                "catalog identity mismatch: expected blake3 {expected}, catalog is {actual}"
            ),
            Self::ContainerMismatch { expected, actual } => write!(
                f,
                "container id mismatch: ref names {expected}, container is {actual}"
            ),
            Self::UnknownDocument(doc_id) => write!(f, "unknown document {doc_id:?}"),
            Self::RangeOutsideDocument { doc_id } => {
                write!(f, "evidence range lies outside document {doc_id:?}")
            }
            Self::DocumentRangeMismatch { doc_id } => {
                write!(f, "range bytes disagree with verified document {doc_id:?}")
            }
            Self::UnsupportedIndex(reason) => write!(f, "unsupported index: {reason}"),
            Self::DocumentListMismatch(reason) => write!(
                f,
                "index document list disagrees with the evidence container: {reason}"
            ),
            Self::InvalidHex(field) => write!(f, "invalid hex digest: {field}"),
            Self::SnippetNotUtf8 { doc_id } => {
                write!(f, "verified evidence in {doc_id:?} is not valid UTF-8")
            }
            Self::StoreNotEmpty { path } => write!(
                f,
                "{} is not empty; refusing to overwrite an existing store (ingest into a new directory)",
                path.display()
            ),
            Self::IndexerMismatch { expected, actual } => write!(
                f,
                "index was built by indexer {actual} but this build runs {expected}; re-index required"
            ),
            Self::BudgetUnsatisfiable {
                counter,
                budget,
                empty_cost,
            } => write!(
                f,
                "token counter {counter} charges {empty_cost} tokens for an empty context, above the budget of {budget}"
            ),
            Self::UnknownEmbedder { name, known } => {
                write!(f, "unknown embedder {name:?} (known: {known})")
            }
            Self::ModelsDirRequired { name } => write!(
                f,
                "embedder {name} needs model files: pass --models-dir or set MEMORY_PAGER_MODELS"
            ),
            Self::ModelFileMissing { path, name, source } => write!(
                f,
                "{}: {source} (fetch it with scripts/fetch-model.sh {name} <models-dir>)",
                path.display()
            ),
            Self::ModelFileMismatch {
                path,
                expected,
                actual,
            } => write!(
                f,
                "{}: sha256 {actual} differs from the pinned {expected}; refusing unpinned model files",
                path.display()
            ),
            Self::Embedding(reason) => write!(f, "embedding: {reason}"),
            Self::EmbedderMismatch { index, query } => write!(
                f,
                "index vectors were built by {index} but the query embedder is {query}; re-index required (memory-pager reindex --embedder ...)"
            ),
            Self::NoEmbeddings => write!(
                f,
                "the index holds no embeddings; re-index with an embedder or use --mode lexical"
            ),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Qzt(error) => Some(error),
            Self::Io { source, .. } | Self::ModelFileMissing { source, .. } => Some(source),
            Self::Index(error) => Some(error),
            _ => None,
        }
    }
}

impl From<qzt::QztError> for Error {
    fn from(error: qzt::QztError) -> Self {
        Self::Qzt(error)
    }
}

impl From<serde_json::Error> for Error {
    fn from(error: serde_json::Error) -> Self {
        Self::Index(error)
    }
}

/// Result alias for Memory Pager operations.
pub type Result<T> = std::result::Result<T, Error>;

/// Attaches a path to an I/O error.
pub(crate) fn io_at(path: impl Into<PathBuf>) -> impl FnOnce(std::io::Error) -> Error {
    let path = path.into();
    move |source| Error::Io { path, source }
}
