//! Memory Pager: retrieval, ranking and bounded LLM context assembly over
//! original evidence stored losslessly in QZT containers.
//!
//! Dependency direction: Memory Pager uses QZT; QZT does not depend on Memory
//! Pager. QZT owns original bytes, partial restore and verification. Memory
//! Pager owns ingest orchestration, segmentation, indexing, ranking, evidence
//! refs and context assembly. See `docs/DESIGN.md`.

pub mod budget;
pub mod context;
pub mod embed;
pub mod error;
pub mod evidence;
pub mod lexical;
pub mod segment;
pub mod store;

pub use budget::{Chars, TokenCounter, Utf8Bytes};
pub use context::{
    Assembly, AssemblyPolicy, Context, ContextOptions, Selection, Snippet, Status, StopReason,
    assemble, assemble_selected, assemble_with_policy,
};
pub use embed::{Embedder, EmbedderInfo, HashEmbedder, TextKind};
pub use error::{Error, Result};
pub use evidence::EvidenceRef;
pub use store::{
    Call, EvidenceStore, History, Hit, Lookup, Message, Ranker, Record, Replay, Store,
};
