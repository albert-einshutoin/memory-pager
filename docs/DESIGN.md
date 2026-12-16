# Memory Pager design

Status: draft, written with the initial skeleton. Everything under "Planned" is
a proposal. Decisions the user made on 2026-12-13 are recorded in
[§9.1](#91-decided-2026-12-13); everything in [§9.2](#92-still-open) is still
open and locks nothing.

## 1. Purpose and product split

Memory Pager finds the right pieces of stored evidence for a question. It then
hands an LLM a bounded context, and each piece in it carries a reference that
anyone can check against the original bytes.

The split with QZT was decided in qzt. Memory Pager follows it:

- qzt `docs/QZT_v0.1_Core_Spec.ja.md` §3: Memory Pager handles semantic
  search, hierarchy, ranking and LLM context assembly. QZT stores original
  evidence losslessly and handles partial restore and verification.
- Dependency direction: **Memory Pager uses QZT. QZT does not depend on
  Memory Pager.** The qzt README says "QZT is not a Memory Pager".
- qzt `tasks/Multimodal_Future_Plan`: Memory Pager owns ingest orchestration,
  embedding generation, model and preprocessing versions, the vector index,
  cross-modal retrieval and ranking, source pointers (hit to original
  position), and re-indexing. That plan names EmbeddingGemma 2 as an
  evaluation candidate only; Memory Pager's own candidate list is narrowed to
  models that are good at Japanese (§9.1, `docs/embedding-candidates.md`).
- qzt `examples/evidence_ref.rs` defines the integration contract:
  `read_range_verified(offset, length, &checksum)` and
  `read_document_verified(doc_id, &checksum)`.

## 2. Language and stack

**Decided (2026-12-13): Rust (edition 2024, MSRV 1.94).** qzt itself needs
1.87; the default `candle` feature raises the floor. Every `zip` release that
`candle-core` 0.11 accepts needs 1.88 or newer (the locked 9.9.0 needs 1.89),
and `candle-core` 0.11.1 calls `__cpuid_count` without `unsafe` on x86_64,
which compiles only from 1.94. CI checks the MSRV on x86_64 Linux with and
without default features.

Reasons:

1. qzt is a Rust crate, and its public API is Rust. Using it in-process means
   the verification path runs qzt's own code. There is no FFI, no subprocess
   and no second checksum implementation.
2. The evaluation compares against OneComp's ~10 ms compaction latency. Query
   and assembly latency only mean something without interpreter start-up or
   IPC in the measurement.
3. Memory Pager parses untrusted files and indexes. Memory safety and
   `unsafe_code = "forbid"` come at no cost.
4. It ships as one self-contained CLI binary, with no interpreter or runtime
   to install. (It still links the platform C library dynamically, e.g.
   libSystem on macOS; fully static builds are not a goal of the skeleton.)

The main argument against Rust: the embedding and ML ecosystem is mostly
Python. Mitigations:

- Embeddings sit behind an `Embedder` trait (`src/embed/`). Japanese support
  is a requirement, and inference stays local. The default model runs
  in-process through `candle` (pure Rust, official safetensors weights; see
  `docs/embedding-candidates.md` for why not `ort` or a sidecar). A sidecar
  remains possible as another `Embedder` implementation.
- An eval harness can be written in any language that drives the CLI with
  `--json`.

Rejected for now: Python with qzt called through its CLI. That puts process
spawns on every verified read. qzt has no Python bindings, and adding them
would be a qzt change.

Dependencies: `qzt` (git, pinned rev), `clap`, `serde`, `serde_json`, and
`tempfile` for tests only. The default-on `candle` feature adds
`candle-core`/`candle-nn`/`candle-transformers`, `tokenizers` and `sha2`.
No network at runtime: model files are fetched once, by the user, with
`scripts/fetch-model.sh`.

## 3. Architecture

```text
            ┌──────────────────────── Memory Pager ────────────────────────┐
 files ──▶  │ Ingest ─▶ Segmenter ─▶ Indexer (BM25 + optional embedder)     │
            │   │                         │                                 │
            │   ▼ spans                    ▼ passage records + refs         │
            │ ┌──────────┐            Index (derived, rebuildable)          │
            │ │ qzt crate│◀── verified reads ── Verifier ◀── Assembler ◀── query
            │ └──────────┘                                    ▲   │         │
            │   evidence.qzt (immutable original bytes)  Ranker ─┘   ▼        │
            └────────────────────────────────────────────── bounded context ┘
```

| Concern | Owner | Skeleton module |
|---|---|---|
| Lossless storage, chunked compression, checksums | QZT | (qzt crate) |
| Partial restore, verified range/document reads | QZT | (qzt crate) |
| Document Index (doc id → byte range, checksum) | QZT stores it; Memory Pager supplies spans | `store.rs` |
| QZI literal n-gram/token search | QZT (technical preview) | not used yet |
| File discovery, UTF-8 checks, doc ids | Memory Pager | `store.rs` |
| Passage segmentation | Memory Pager | `segment.rs` |
| Tokenizer, BM25 | Memory Pager | `lexical.rs` |
| Embedders, model registry and pins, vectors, hybrid fusion | Memory Pager | `embed/`, `store.rs` |
| Evidence refs, identity binding, ref verification | Memory Pager, using QZT reads | `evidence.rs`, `store.rs` |
| Budgeted context assembly, dedupe, ordering | Memory Pager | `context.rs` |
| CLI | Memory Pager | `main.rs` |

Invariants:

- The index never stores passage text. Snippet text exists only as the return
  value of a qzt verified read.
- Retrieval work never rewrites a `.qzt` file. Containers are immutable once
  written. Indexes are derived and disposable. `Store::ingest` refuses a
  non-empty store directory (`StoreNotEmpty`) rather than overwrite
  `evidence.qzt` or `index.json`; append semantics are open (§4.5, §9).
- When verification fails, the operation fails closed (see §6).

## 4. Data model

### 4.1 Store layout (skeleton)

```text
<store>/
  evidence.qzt   QZT container with a Document Index (one entry per ingested file)
  index.json     derived index, format "memory-pager-index" v2
```

### 4.2 Evidence ref

```json
{
  "container_id": "3b7fa407156dfac25fe72d602806ee91",
  "doc_id": "notes/review.txt",
  "offset": 638,
  "length": 108,
  "blake3": "5764b25b…(64 hex)"
}
```

- `container_id`: the 128-bit QZT container id (`QztInfo::container_id`). It
  says which container the ref points into.
- `doc_id`: the QZT Document Index id, a relative path with `/` separators.
- `offset` and `length`: the **logical (uncompressed) byte range in the
  container**. This is exactly what `read_range_verified` takes. Byte ranges
  are canonical. Line ranges are a derived view: qzt has `read_line_*`, and
  the Document Index records `first_line` and `line_count`.
- `blake3`: BLAKE3 of the exact range bytes, the same algorithm qzt's
  `Checksum::blake3` uses.

Short label form, used in rendered context:
`notes/review.txt@638+108#5764b25b`.

**File identity.** `index.json` records `evidence.file_blake3`, a BLAKE3 of
the whole `.qzt` file, plus `container_id` and `qzt_version`. `Store::open`
refuses the store if the file hash or container id differs. `container_id`
alone is not enough: two different packs can share an id when a caller sets
it. A whole-file hash is exact, but its cost grows with file size. qzt has no
cheaper public value that proves whole-container byte identity today (§8).

**Ref verification** (`Verifier::verify`) accepts a ref only if all of these
hold:

1. `container_id` equals the open container's id;
2. `doc_id` is a known document and `[offset, offset+length)` lies inside it;
3. `read_range_verified(offset, length, blake3)` succeeds;
4. `read_document_verified(doc_id, doc_blake3)` succeeds (cached per document
   per assembly);
5. the range bytes equal the same slice of the verified document.

Steps 4 and 5 bind the ref to its document. Without them, a ref with a correct
checksum but the wrong `doc_id` would pass. The e2e tests cover this case.

### 4.3 Index records

```text
Index {
  format: "memory-pager-index", format_version: 2,
  evidence: { file, container_id, file_blake3, qzt_version },
  indexer:  { kind, model, model_version, tokenizer, segmenter },
  documents: [ { doc_id, offset, length, blake3 } ],      // mirrors QZT Document Index
  passages:  [ { evidence: EvidenceRef, terms: {term: count} } ],
  embedding: null | {                                     // absent for lexical-only
    embedder: { name, model, revision, files: {file: sha256}, dims,
                max_tokens, query_prefix, document_prefix, pooling },
    vectors:  [ [f32; dims] ],                            // one per passage, L2-normalised
  },
}
```

Vectors are stored as JSON floats for now. That is simple and large; the
storage format is still open (§9.2). `Store::open` refuses an index whose
vector count or dimensions do not match its passages. Version 1 indexes are
not read by `open`; `reindex` reads only the fields every version shares
(`format`, `evidence`, `documents`), so it upgrades any older index.

The `documents` table copies data that qzt already stores. It exists because
qzt's Document Index has no public, documented accessor yet (§8).
`Store::open` and `Store::reindex` require it to equal the container's own
Document Index entry for entry (id, order, offset, length, BLAKE3), with no
duplicates and no gaps from byte 0 to the content length; any difference
fails with `DocumentListMismatch` and `index.json` is left as it was. The
container's list is read through `qzt::open_skeleton_details`, which is
`#[doc(hidden)]`; the qzt pin keeps it stable until the accessor exists.

### 4.4 Model and version tracking

`indexer` names everything that shapes passage features. The skeleton uses
`{kind: "lexical", model: "bm25", model_version: "k1=1.2,b=0.75",
tokenizer: "unicode-alnum-lower-v1", segmenter: "paragraph-v2/max=480"}`.
`paragraph-v2` splits at blank lines, then at line ends so that a passage
never exceeds 480 bytes; a longer single line is cut at a char boundary,
preferably right after whitespace or punctuation. The hard cap keeps every
passage inside the embedder's 512-token input, and an embedder refuses a
passage it would truncate instead of indexing it without its tail.

An index is usable only if its `indexer` exactly matches the running code's
indexer. `Store::open` enforces this: any difference in kind, model id, model
version, tokenizer or segmenter fails closed with `IndexerMismatch`
("re-index required").

Embeddings are tracked the same way, through `embedding.embedder`
(`EmbedderInfo`): registry name, Hugging Face repo and pinned revision, the
SHA-256 of every loaded file, dimensions, token cap, query/document prefixes
and pooling. Semantic or hybrid ranking requires the query embedder's
`EmbedderInfo` to equal the recorded one exactly, otherwise it fails with
`EmbedderMismatch` ("re-index required"). In the CLI this triggers in two ways:

- the configured model (`--embedder` / `MEMORY_PAGER_EMBEDDER`) names a
  different embedder than the index, including an index with no vectors
  (recorded as `none`). This holds for the default mode too, so a configured
  model never turns into a silent lexical search;
- the registry's pins for the same name moved on (new revision or weights).

An explicit `--mode lexical` keeps working in both cases. A model file whose SHA-256
differs from the registry pin is refused at load (`ModelFileMismatch`).
Tests: `changing_the_embedder_requires_a_reindex`,
`cli_flags_a_model_change_and_reindex_clears_it`,
`cli_flags_a_configured_model_over_a_lexical_only_index`.

### 4.5 Re-index story

The `.qzt` file is the source of truth. An index is a pure function of
(container bytes, indexer). Re-indexing therefore:

1. opens the container, checks the file identity, and checks the index's
   document list against the container's Document Index (§4.3);
2. reads each document with `read_document_verified`;
3. re-segments it and re-computes features with the current indexer and the
   chosen embedder;
4. writes the new `index.json` atomically (temp file + rename). Planned:
   `index-<indexer digest>.json` beside the old one, so old and new can be
   A/B-tested.

`memory-pager reindex [--embedder NAME|none]` does this today (`Store::reindex`).

The container is never rewritten. Old refs stay valid because byte ranges and
checksums do not depend on the indexer. Only the set of passages may change.

Today `ingest` only creates a store; re-ingesting into an existing store is
refused, never overwritten. Planned: appending evidence writes a **new**
container, so a store becomes a set of containers keyed by `container_id`. Refs already carry
`container_id`, so this needs no ref format change.

## 5. API and CLI surface

### Library (skeleton, `memory_pager`)

```rust
Store::ingest(input, store_dir, Option<&dyn Embedder>) -> Result<Store>
Store::reindex(store_dir, Option<&dyn Embedder>) -> Result<Store>
Store::open(store_dir: &Path) -> Result<Store>            // checks identity
Store::search(&self, query, limit, Ranker) -> Result<Vec<Hit>>
Ranker::{Lexical, Semantic(&dyn Embedder), Hybrid(&dyn Embedder)}  // hybrid = RRF, k=60
trait Embedder { fn info(&self) -> &EmbedderInfo;
                 fn embed(&self, &[&str], TextKind) -> Result<Vec<Vec<f32>>> }
embed::load(name, models_dir) -> Result<Box<dyn Embedder>> // registry + pins
HashEmbedder                                              // deterministic, for CI
Store::verifier(&self) -> Verifier                        // caches verified docs
Verifier::verify(&mut self, &EvidenceRef) -> Result<Vec<u8>>
Store::verify(&self, &EvidenceRef) -> Result<Vec<u8>>
assemble(&Store, query: &str, Ranker, ContextOptions { budget_tokens, max_candidates },
         &dyn TokenCounter) -> Result<Context>            // Context::render()
trait TokenCounter { fn id(&self) -> &str; fn count(&self, &str) -> usize }
Utf8Bytes, Chars                                          // built-in counters
```

`Context` and `Snippet` have private fields with read-only getters, so a
snippet can only come out of `assemble`, i.e. out of a verified read. Code
outside the crate cannot build a "verified" snippet with arbitrary text.

### CLI (skeleton)

```text
memory-pager [--store DIR] [--models-dir DIR] ingest <FILE|DIR> [--embedder NAME|none]
memory-pager [--store DIR] [--models-dir DIR] reindex [--embedder NAME|none]
memory-pager [--store DIR] [--models-dir DIR] query "<text>" [--top-k N]
             [--mode lexical|semantic|hybrid] [--embedder NAME]
memory-pager [--store DIR] [--models-dir DIR] context "<text>" [--budget-tokens N]
             [--token-counter utf8-bytes|chars] [--max-candidates N]
             [--mode lexical|semantic|hybrid] [--embedder NAME] [--json]
```

`--embedder` defaults to `ruri-v3-130m` for `ingest`/`reindex` and can be set
with `MEMORY_PAGER_EMBEDDER`; `--models-dir` with `MEMORY_PAGER_MODELS`.
`query`/`context` load the embedder recorded in the index. If an embedder is
configured and differs from the index's (`none` when it has no vectors),
they fail with "re-index required" unless `--mode lexical` is given. Otherwise
`--mode` defaults to hybrid when the index has vectors, else lexical.

`context` writes the rendered context to stdout and a one-line summary to
stderr. With `--json` it writes snippets, refs, scores and counts. A failed
verification exits non-zero.

### Planned

`verify` (re-verify every ref), `add` (new container), an
`eval onecomp` subcommand or separate binary, a model-tokenizer counter
(`--tokenizer <local tokenizer file>`, see §6), and a
`Retriever` trait so lexical, vector and QZI-literal channels can be fused.

## 6. LLM context assembly under a budget

- **Unit (decided 2026-12-13): tokens.** The budget counts tokens of the
  **rendered** context: headers plus text. Tokens are counted by a pluggable
  `TokenCounter` (`src/budget.rs`), and the context records which counter
  measured it (`token_counter` in `--json`).
- **Counters in the skeleton.** Neither needs model files.
  - `utf8-bytes` (default): one token per UTF-8 byte. This is an upper bound
    **only** for byte-level tokenizers whose pre-processing adds no bytes and
    that add no added/special tokens. It is not a bound in general: GPT-2's
    `ByteLevel` pre-tokenizer with `add_prefix_space` turns `"\n"` (1 byte)
    into 2 tokens (`Ġ`, `Ċ`). Common Japanese characters are 3 bytes in UTF-8;
    that is an encoding fact, not a measured bytes-per-token ratio for any
    model, and we have measured none. Special and chat-template tokens sit
    outside the context and are the caller's frame to budget.
  - `chars`: one token per Unicode scalar value. It is **not** an upper bound
    for real tokenizers. It is kept so evaluation can report OneComp-comparable
    "request chars" (§7).
- **Choosing the tokenizer (planned).** The right counter is the tokenizer of
  the model that will read the context, so it is configuration, not a product
  decision: a counter that loads a local tokenizer file (e.g. a Hugging Face
  `tokenizer.json` via the `tokenizers` crate, behind a cargo feature) and
  reports its id plus a digest of the file. No network tokenizer or
  token-counting API is called. For models whose tokenizer is not published,
  `utf8-bytes` is only an approximation, with the limits above.
- **Invariant.** `counter.count(render()) == used_tokens <= budget_tokens`.
  Assembly picks candidates by per-snippet cost, then re-counts the whole
  render and drops trailing snippets until it fits, so the bound also holds
  for counters that are not additive across snippets (BPE merges at
  boundaries). The e2e test checks this for both counters × 6 queries × 215
  budgets; a unit test covers the re-count path with a non-additive counter.
- **Any counter, same guarantee.** `TokenCounter` is a public trait, so the
  bound must not rely on the built-ins. Sums are overflow-checked (an
  overflowing sum counts as over budget). `BudgetUnsatisfiable` is returned
  only when the result after packing and re-count trimming is empty and that
  empty render still exceeds the budget (e.g. a counter with a fixed per-call
  cost and budget 0). A non-empty context that fits is returned even if the
  counter would charge more for the empty render. Any `Ok` context never
  exceeds its budget. Tests:
  `a_counter_with_fixed_cost_never_yields_a_context_over_budget`,
  `huge_counts_do_not_overflow_the_budget_sum` and
  `budget_unsatisfiable_only_when_the_fitted_context_is_empty`.
- **Selection.** Greedy in rank order. A candidate that does not fit is
  skipped, not truncated. Lower-ranked, smaller candidates may still fill the
  rest of the budget. Planned: truncating an oversized passage to a sub-range
  with its own re-verified ref; MMR or diversity reranking.
- **Ordering.** Output follows rank order, best first. Alternatives such as
  grouping by document in byte order are an open decision. Positions `[n]` are
  stable within one context.
- **Dedupe.** A candidate is skipped if its checksum equals one already
  included (the same text in another file) or if its byte range overlaps an
  included range.
- **Evidence.** Each snippet's text is the exact output of
  `Verifier::verify`, and the header names its ref. A consumer can re-verify
  any snippet with `read_range_verified` without trusting Memory Pager.
- **Failure policy.** Fail closed. One failed verification aborts assembly, so
  a store that cannot prove its evidence produces no context. The alternative
  is to skip bad refs and report them; that is an open decision.

## 7. Evaluation plan

Measured results, caveats and repro commands for this plan are in
[eval/onecomp-formal-v1.md](eval/onecomp-formal-v1.md) (`memory-pager-eval onecomp`).

### 7.1 Reference conditions

[OneCompression `benchmark/compaction`](https://github.com/FujitsuResearch/OneCompression/tree/main/benchmark/compaction)
(`formal-v1`) measures:

- final provider-request budget enforcement;
- complete catalog discovery;
- exact reconstruction and checksum verification;
- exact recall of needles;
- sequential chunk/range latency;
- compaction ratio and latency.

On the 8 LogHub 2k samples (2,079,045 chars) OneComp reports a 6,392-char
compacted request, exact recovery of every body and needle, and about 10 ms of
compaction with dispatch on a laptop CPU.

qzt PR #353 (`examples/onecomp-comparable`, merged at the pinned rev
`169e21a`) reproduces OneComp's conditions bit-for-bit:

- a CPython-compatible MT19937 for needle sampling;
- the same seed (20260829);
- corpus SHA-256 `898e9aaf…c39ba5`;
- `fetch-loghub.sh`, pinned and hash-checked.

That run measures storage, exact restore and QZI needle recall, and it states
plainly that **qzt makes no context-budget claim**. That claim belongs to
Memory Pager.

### 7.2 What Memory Pager adds

Memory Pager produces a final request (the rendered context) under a budget,
so it is the qzt-side counterpart of OneComp's compacted request.
`--context-chars` below is a parameter of the evaluation harness (OneComp's and
qzt #353's), not a `memory-pager` flag. The product equivalent is
`memory-pager context … --budget-tokens N --token-counter chars`, which the
eval binary would call with N = `--context-chars`. Plan:

1. **Same inputs.** Reuse #353's corpus loader, needle sampler and SHA-256
   check. Because they are example code rather than library API, copy them
   into a `memory-pager` eval binary with attribution, or propose a reusable
   home (§8). Show OneComp's published column only when the corpus SHA-256,
   observation ids, seed and `--context-chars` all match, as #353 does.
2. **Pipeline.** Ingest the 8 observations into one `.qzt`. For each needle,
   query, assemble under `--context-chars` (default 24,000, as published), and
   record the result.
3. **Metrics.**
   - *Final request chars*: `used_tokens` with `--token-counter chars`, the
     OneComp-comparable unit (plus any fixed prompt frame, if the comparison
     needs one). Must be ≤ budget. Token figures under a model tokenizer are
     reported separately, never in the OneComp column.
   - *Exact needle recall*: the needle line appears byte-exactly inside a
     verified snippet.
   - *Checksum-verified reconstruction*: every body restored with
     `read_document_verified`, plus every snippet ref re-verified.
   - *Catalog completeness*.
   - *Latency*: ingest (pack plus index), query, and assemble, reported as
     p50/p95 over all needles. Cold and warm runs reported separately.
4. **Comparability rules.**
   - Request chars under the same `--context-chars` **are** comparable.
   - Build latency is comparable only in kind. OneComp writes summaries;
     Memory Pager compresses, indexes and verifies.
   - Needle-as-query is easy for lexical retrieval. A second query set
     (paraphrased or partial needles) will be reported separately, never
     merged with the headline.
5. **Scale run.** OneComp's scale command
   (`--observations 8 --body-chars 1600000 --context-chars 32000`) in generated
   mode, to expose super-linear assembly costs.
6. **Hygiene.** Single-run timings carry machine, load and build profile. The
   corpus is never committed. Results record ids, lengths and hashes only, as
   in #353.

## 8. qzt change proposals (proposals only; nothing changed in qzt)

1. **Public Document Index accessor.** For example
   `QztFileReader::documents() -> Option<&[DocumentEntry]>` or
   `document(doc_id)`. Today it is reachable only through
   `#[doc(hidden)] skeleton_details()` / `open_skeleton_details()`, so
   Memory Pager keeps its own copy in `index.json` and checks it against the
   hidden accessor at open and re-index (§4.3). With a public accessor, that
   check would rest on a stable API and re-indexing would need no Memory
   Pager metadata.
2. **Container identity at open.** `container_id` is already public
   (`QztInfo`), and the footer checksum a sidecar binds to is already public
   on the sidecar side (`SidecarManifest.source_qzt_footer_checksum`). Only a
   reader-side accessor for that footer checksum is missing (it is
   `pub(crate)`). Such an accessor would let Memory Pager bind an index to a
   container the same way a sidecar does. It would **not** replace the
   whole-file hash: at the pinned rev `footer_checksum` hashes only the footer
   payload range, so it does not prove the bytes of the whole container. If
   cheap whole-container byte identity is wanted, that needs a separate
   proposal (e.g. a whole-container checksum recorded at pack time); until
   then Memory Pager keeps hashing the whole file at open.
3. **Batch verified reads.** `read_ranges_verified(&[(offset, len, checksum)])`
   that decodes each chunk once. Context assembly reads many small ranges, and
   a single-chunk cache already exists inside qzt.
4. **Reusable OneComp-condition inputs.** The MT19937, needle sampler and
   corpus SHA-256 live only in `examples/onecomp-comparable`. A small shared
   crate, or publishing them as a dev-only module, would prevent copies
   drifting apart.

## 9. Decisions

### 9.1 Decided (2026-12-13)

1. **Language: Rust.** As proposed in §2.
2. **Embeddings: Japanese support is required.** Candidates are narrowed to
   models with Japanese evidence, run locally. No hosted embedding API and no
   hosted vector DB.
3. **Budget unit: tokens.** The skeleton now budgets in tokens through a
   pluggable `TokenCounter`, with `utf8-bytes` as the default (an upper bound
   only under the conditions in §6) and `chars` kept for OneComp-comparable
   evaluation. A model-tokenizer counter is planned, not built.
4. **Swappable embedder; the default is the best of the evaluated Japanese
   candidates under the stated rule.** The user asked for a swappable model
   and, for now, the best one for Japanese. The evidence supports the best
   choice among the candidates and rule in the comparison, not a general
   "best Japanese model" claim.
   - Default: `cl-nagoya/ruri-v3-130m` (Apache-2.0), run in-process with
     `candle`. `ruri-v3-30m` is registered as a smaller alternative.
   - Rule, evidence and the comparison table (JMTEB with sources, local eval,
     size, speed on this Mac, license):
     [`docs/embedding-candidates.md`](embedding-candidates.md).
   - The default token counter stays `utf8-bytes`. The embedder's tokenizer
     does not count what the LLM reader sees.
5. **License and visibility (owner decision): MIT, public.** `Cargo.toml`
   declares `license = "MIT"`; the LICENSE file lands on `main` separately. Every
   registered model is Apache-2.0, and users download the weights themselves
   (the repo stores only pins), so nothing here restricts commercial use or
   the public release. Eval texts in `eval/ja/` were written for this project.

### 9.2 Still open

1. **Which model tokenizer** to load by default once the model-tokenizer
   counter exists (it follows the model that consumes the context).
2. **Failure policy.** Fail closed (current) or skip-and-report bad refs?
   The embedder path follows the current policy as well. A missing or
   mismatched model file, or an embedder mismatch, is an error; the CLI never
   falls back to lexical on its own, including when the index has no vectors
   but a model is configured (`--mode lexical` is explicit).
3. **Context ordering.** Rank order (current) or document/byte order?
4. **Index storage.** JSON (current) vs. SQLite vs. `tantivy` vs. a custom
   binary format. Vector index: brute force first (current), then an
   in-process HNSW library. No hosted vector DB. This now matters more:
   vectors are JSON floats in `index.json` (512 × f32 per passage with the
   default model), and format v2 has no v1 reader beyond `reindex`.
5. **Multi-container stores and append semantics** (§4.5).
6. **QZI as a retrieval channel.** Fuse qzt's literal search with BM25 and
   vectors, or keep Memory Pager independent of QZI?
7. **CJK tokenisation for BM25.** The lexical tokenizer splits on
   non-alphanumerics, so unspaced Japanese becomes one token per run.
   Options: character n-grams, a morphological analyser (e.g. `lindera`), or
   leave it to embeddings. With Japanese now required, this matters for the
   lexical channel too: on the Japanese eval set BM25 finds nothing
   (`docs/embedding-candidates.md`).
8. **qzt pin policy.** The skeleton pins rev `169e21a` (main after #353,
   17 commits after tag `v0.1.0-pre.6`). Alternatives: track tags only, or
   bump on a schedule.

## 10. 日本語サマリ

- **役割分担**: QZT は原本を lossless に保存し、partial restore と検証を担う。Memory Pager は ingest、分割、索引（BM25 と、設定時は embedding による semantic / hybrid）、ランキング、evidence ref、予算内の LLM context 組み立てを担う。依存は Memory Pager → QZT の一方向。
- **言語**: Rust に決定（2026-12-13）。qzt が Rust crate なので、検証経路を qzt 自身のコードのまま in-process で通せる。embedding は `Embedder` trait の後ろに置き、既定モデルは `candle`（pure Rust）で in-process 実行する。
- **データモデル**: evidence ref は `container_id`、`doc_id`、論理 byte の `offset`/`length`、BLAKE3 を持つ。store は `.qzt` のファイル全体の BLAKE3 と container id で index と束縛する。index は派生データで、.qzt を書き換えずに再生成できる。
- **検証**: `read_range_verified` と `read_document_verified` の両方を通し、範囲が文書内にあって文書の同じ位置と一致する場合だけ採用する。失敗したら context を返さない（fail closed）。
- **予算**: 単位はトークン（2026-12-13 決定）。トークン数は差し替え可能な `TokenCounter` で数え、既定の `utf8-bytes`（1 byte = 1 token。前処理でバイトを足さず added/special token も足さない byte-level トークナイザに限って上限になる。一般には上限ではなく、例えば GPT-2 の ByteLevel `add_prefix_space` では 1 byte の `"\n"` が 2 token になる。一般的な日本語の文字が UTF-8 で 3 byte というのは符号化の事実で、モデルの実測比ではない）と、OneComp と比較するための `chars` を同梱する。モデルのトークナイザ（ローカルの tokenizer ファイル）を読む counter は計画のみ。順位順に greedy に詰めたあと全体を数え直し、予算を超えれば末尾から落とすので、レンダリング結果のトークン数は必ず予算以下になる。counter は公開 trait なので、加算は overflow 検査付きで行い、詰め込みと数え直し後の削除で結果が空になり、その空の render ですら予算を超える場合に限って `BudgetUnsatisfiable` を返す（空でない context が収まれば、空の render の方が高くても Ok を返す）。いずれにせよ Ok の context は予算を超えない。重複と範囲の重なりは除く。
- **評価**: OneComp formal-v1 の LogHub 条件と qzt #353 の harness を再利用し、同じ `--context-chars`（評価 harness 側のパラメータ。製品側で対応するのは `memory-pager context … --budget-tokens N --token-counter chars`）での最終リクエスト文字数（`--token-counter chars` で測る）、needle の完全一致 recall、checksum 検証付き復元、レイテンシを測る計画。数値はまだ測っていない。
- **決定済み（2026-12-13）**:
  - 言語は Rust。
  - embedding は日本語対応が必須。ローカル実行のみ（hosted API・hosted vector DB は使わない）。
  - 予算単位はトークン（上記）。
  - embedder は差し替え可能（`--embedder` / `MEMORY_PAGER_EMBEDDER`、変更後は `reindex`。未 reindex のまま別モデルを指定すると、ベクトルのない索引に対しても既定モードで "re-index required" で止まる。明示した `--mode lexical` だけは通る）。既定は、比較した候補と定めた選定ルールの範囲で最良の `cl-nagoya/ruri-v3-130m`（Apache-2.0、JMTEB retrieval 81.89 で 310m と同点、サイズは 310m の約 4 割）。小型の `ruri-v3-30m` も選べる。根拠・比較表・再現手順は `docs/embedding-candidates.md`。既定のトークン数え方は `utf8-bytes` のまま（embedder の tokenizer は LLM の読む量を数えないため）。
  - ライセンスと公開: MIT で公開（オーナー決定）。`Cargo.toml` に `license = "MIT"`、LICENSE ファイルは main に別途入る。登録モデルはすべて Apache-2.0、重みは利用者が自分で取得し repo には pin だけを置く。評価用テキストは本プロジェクトで書き下ろしたもの。
- **未決事項**: 既定のモデルトークナイザ、失敗時の方針（fail closed か skip-and-report か）、並び順、索引の保存形式、複数 container、QZI 併用、BM25 向けの CJK 分割、qzt の pin 方針。
