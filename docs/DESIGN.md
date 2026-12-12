# Memory Pager design

Status: draft, written with the initial skeleton. Everything under "Planned" is
a proposal, and nothing here locks product direction until the
[open decisions](#9-open-decisions-for-the-user) are settled.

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
  position), and re-indexing. EmbeddingGemma 2 is an evaluation candidate
  only.
- qzt `examples/evidence_ref.rs` defines the integration contract:
  `read_range_verified(offset, length, &checksum)` and
  `read_document_verified(doc_id, &checksum)`.

## 2. Language and stack

**Proposed: Rust (edition 2024, MSRV 1.87, matching qzt).**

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

- Embeddings sit behind an `Embedder` trait (planned). Local inference can run
  in-process through ONNX Runtime (`ort`) or `candle`. It can also run in a
  local sidecar process that returns vectors, so the evidence path stays in
  Rust.
- An eval harness can be written in any language that drives the CLI with
  `--json`.

Rejected for now: Python with qzt called through its CLI. That puts process
spawns on every verified read. qzt has no Python bindings, and adding them
would be a qzt change.

Skeleton dependencies: `qzt` (git, pinned rev), `clap`, `serde`, `serde_json`,
and `tempfile` for tests only. No network at runtime.

## 3. Architecture

```text
            ┌──────────────────────── Memory Pager ────────────────────────┐
 files ──▶  │ Ingest ─▶ Segmenter ─▶ Indexer (lexical now, embedder later)  │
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
| Tokenizer, BM25 (and later embeddings, vector index) | Memory Pager | `lexical.rs` |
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
  index.json     derived index, format "memory-pager-index" v1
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
  format: "memory-pager-index", format_version: 1,
  evidence: { file, container_id, file_blake3, qzt_version },
  indexer:  { kind, model, model_version, tokenizer, segmenter },
  documents: [ { doc_id, offset, length, blake3 } ],      // mirrors QZT Document Index
  passages:  [ { evidence: EvidenceRef, terms: {term: count} } ],
}
```

The `documents` table copies data that qzt already stores. It exists because
qzt's Document Index has no public accessor yet (§8).

### 4.4 Model and version tracking

`indexer` names everything that shapes passage features. The skeleton uses
`{kind: "lexical", model: "bm25", model_version: "k1=1.2,b=0.75",
tokenizer: "unicode-alnum-lower-v1", segmenter: "paragraph-v1/max=480"}`.

Planned fields for embeddings: model id, a digest of the weights file,
dimensions, normalisation, pooling, preprocessing version and quantisation. An
index is usable only if its `indexer` exactly matches the running code's
indexer. The skeleton enforces this at `Store::open`: any difference in
kind, model id, model version, tokenizer or segmenter fails closed with
`IndexerMismatch` ("re-index required").

### 4.5 Re-index story

The `.qzt` file is the source of truth. An index is a pure function of
(container bytes, indexer). Re-indexing therefore:

1. opens the container and checks the file identity;
2. reads each document with `read_document_verified`;
3. re-segments it and re-computes features with the new indexer;
4. writes a new index (planned: `index-<indexer digest>.json` beside the old
   one, so old and new can be A/B-tested), then switches the active index.

The container is never rewritten. Old refs stay valid because byte ranges and
checksums do not depend on the indexer. Only the set of passages may change.

Today `ingest` only creates a store; re-ingesting into an existing store is
refused, never overwritten. Planned: appending evidence writes a **new**
container, so a store becomes a set of containers keyed by `container_id`. Refs already carry
`container_id`, so this needs no ref format change.

## 5. API and CLI surface

### Library (skeleton, `memory_pager`)

```rust
Store::ingest(input: &Path, store_dir: &Path) -> Result<Store>
Store::open(store_dir: &Path) -> Result<Store>            // checks identity
Store::search(&self, query: &str, limit: usize) -> Vec<Hit>
Store::verifier(&self) -> Verifier                        // caches verified docs
Verifier::verify(&mut self, &EvidenceRef) -> Result<Vec<u8>>
Store::verify(&self, &EvidenceRef) -> Result<Vec<u8>>
assemble(&Store, query: &str, ContextOptions { budget_chars, max_candidates })
    -> Result<Context>                                    // Context::render()
```

`Context` and `Snippet` have private fields with read-only getters, so a
snippet can only come out of `assemble`, i.e. out of a verified read. Code
outside the crate cannot build a "verified" snippet with arbitrary text.

### CLI (skeleton)

```text
memory-pager [--store DIR] ingest <FILE|DIR>
memory-pager [--store DIR] query "<text>" [--top-k N]
memory-pager [--store DIR] context "<text>" [--budget-chars N] [--max-candidates N] [--json]
```

`context` writes the rendered context to stdout and a one-line summary to
stderr. With `--json` it writes snippets, refs, scores and counts. A failed
verification exits non-zero.

### Planned

`reindex`, `verify` (re-verify every ref), `add` (new container), an
`eval onecomp` subcommand or separate binary, `--budget-tokens`, and a
`Retriever` trait so lexical, vector and QZI-literal channels can be fused.

## 6. LLM context assembly under a budget

- **Unit.** The skeleton counts Unicode scalar values (`chars`) of the
  **rendered** context: headers plus text. This matches OneComp's "request
  chars". A token budget will use the same accounting with a pluggable
  `Tokenizer` that counts the rendered string. Which model's tokenizer to use
  is an open decision.
- **Invariant.** `render().chars().count() == used_chars <= budget_chars`. The
  e2e test checks this for 6 queries × 215 budgets.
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

This section is a plan only. No numbers below were measured by Memory Pager.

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

Memory Pager produces a final request (the rendered context) under
`--context-chars`, so it is the qzt-side counterpart of OneComp's compacted
request. Plan:

1. **Same inputs.** Reuse #353's corpus loader, needle sampler and SHA-256
   check. Because they are example code rather than library API, copy them
   into a `memory-pager` eval binary with attribution, or propose a reusable
   home (§8). Show OneComp's published column only when the corpus SHA-256,
   observation ids, seed and `--context-chars` all match, as #353 does.
2. **Pipeline.** Ingest the 8 observations into one `.qzt`. For each needle,
   query, assemble under `--context-chars` (default 24,000, as published), and
   record the result.
3. **Metrics.**
   - *Final request chars*: `used_chars` (plus any fixed prompt frame, if the
     comparison needs one). Must be ≤ budget.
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
   `#[doc(hidden)] skeleton_details()`, so Memory Pager keeps its own copy in
   `index.json`. With the accessor, refs could be checked against qzt's own
   record and re-indexing would need no Memory Pager metadata.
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

## 9. Open decisions for the user

1. **Language.** Rust is proposed (§2). Confirm, or choose Python or a hybrid.
2. **Embedding model.** EmbeddingGemma 2 is a candidate only. Others to
   evaluate, all local, no network service without approval: multilingual
   small encoders (Japanese matters here), plus dimensions, quantisation and
   runtime (`ort` or `candle` vs. a sidecar).
3. **Public or private, and when.** The repo stays private for now. Going
   public would need a license and a scrub of fixtures and history.
4. **License.** Not added. qzt uses MIT OR Apache-2.0; matching it is the
   obvious option, but that is the user's call.
5. **Budget unit.** Chars only, or chars plus tokens? Which tokenizer?
6. **Failure policy.** Fail closed (current) or skip-and-report bad refs?
7. **Context ordering.** Rank order (current) or document/byte order?
8. **Index storage.** JSON (skeleton) vs. SQLite vs. `tantivy` vs. a custom
   binary format. Vector index: brute force first, then an in-process HNSW
   library. No hosted vector DB without approval.
9. **Multi-container stores and append semantics** (§4.5).
10. **QZI as a retrieval channel.** Fuse qzt's literal search with BM25 and
    vectors, or keep Memory Pager independent of QZI?
11. **CJK tokenisation.** The skeleton splits on non-alphanumerics, so
    unspaced Japanese becomes one token per run. Options: character n-grams,
    a morphological analyser (e.g. `lindera`), or leave it to embeddings.
12. **qzt pin policy.** The skeleton pins rev `169e21a` (main after #353,
    17 commits after tag `v0.1.0-pre.6`). Alternatives: track tags only, or
    bump on a schedule.

## 10. 日本語サマリ

- **役割分担**: QZT は原本を lossless に保存し、partial restore と検証を担う。Memory Pager は ingest、分割、索引（今は BM25、将来は embedding）、ランキング、evidence ref、予算内の LLM context 組み立てを担う。依存は Memory Pager → QZT の一方向。
- **言語**: Rust を提案する。qzt が Rust crate なので、検証経路を qzt 自身のコードのまま in-process で通せる。embedding は trait の後ろに置き、ローカル推論か sidecar で扱う。
- **データモデル**: evidence ref は `container_id`、`doc_id`、論理 byte の `offset`/`length`、BLAKE3 を持つ。store は `.qzt` のファイル全体の BLAKE3 と container id で index と束縛する。index は派生データで、.qzt を書き換えずに再生成できる。
- **検証**: `read_range_verified` と `read_document_verified` の両方を通し、範囲が文書内にあって文書の同じ位置と一致する場合だけ採用する。失敗したら context を返さない（fail closed）。
- **予算**: レンダリング後の文字数が必ず予算以下になる。順位順に greedy に詰め、重複と範囲の重なりを除く。
- **評価**: OneComp formal-v1 の LogHub 条件と qzt #353 の harness を再利用し、同じ `--context-chars` での最終リクエスト文字数、needle の完全一致 recall、checksum 検証付き復元、レイテンシを測る計画。数値はまだ測っていない。
- **未決事項**: 言語、embedding モデル、公開の可否と時期、ライセンス、予算単位、失敗時の方針、並び順、索引の保存形式、複数 container、QZI 併用、CJK の分割、qzt の pin 方針。
