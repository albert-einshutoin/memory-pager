# Memory Pager · local preview contract

[Quick start](../README.md) · [日本語ガイド](../README.ja.md) · [Measurements](eval/product.md)

## 1. Product boundary

Memory Pager ingests local UTF-8 documents, indexes passages, retrieves
candidates and returns budgeted, verifiable quotations. QZT owns the original
bytes, the Document Index and verified reads. Memory Pager depends on QZT in
one direction. The caller owns permissions, retention policy, the instruction
boundary and the decision whether the quoted evidence answers a question.

## 2. Build and dependencies

Rust 2024, MSRV 1.94. The default Candle build supports local Japanese
embeddings and HF tokenizer budgets. Apple Silicon users can opt into
`accelerate`. The portable lexical build uses `--no-default-features`.
The test-only hash embedder works in both. No subprocess is needed for
verification. The [MIT license](../LICENSE) covers this project.

Cargo pins `qzt` and `qzt-onecomp-conditions` to the same Git revision,
`b5f94d4c401a54b9a33818f59dd44e15d5b25965` (QZT 0.1.0-pre.11).
Update both pins together. Recheck the old-store migration, chunk crossings,
verified reads and sampler outputs on a bump. The evaluation harness uses
the shared corpus loader, sampler and SHA-256 implementation.

## 3. Ingest and publication

A file is named by basename. Directory input uses slash-separated relative
ids, sorted before packing. Single-file updates require an explicit active
id. Directory updates require all ids to exist. A missing input file never
implies deletion. Add rejects active ids. A later add can reintroduce a
previously hidden id. Use add and update separately.

`--expected-catalog-blake3` on add, update and delete binds a change to
one snapshot under the writer lock. The CLI also rechecks the snapshot
used to select the model for add and update. Rust callers can use
`Store::change` with a digest and `Store::delete_pinned`. When adding a
withdrawn ID again, the old layer records its withdrawal time in the
optional `withdrawn` map. Existing v3 stores acquire that field on the
first such write. Earlier readers with strict schemas may reject that
catalog, so upgrade all readers before reusing withdrawn IDs. Withdrawals
already lost by earlier writers cannot be inferred.

Directory traversal skips symlinks, dot names, exact excluded basenames,
common key and credential names, and the destination. Direct symlink inputs
are rejected. Non-UTF-8 data is an error. Use a private source tree that is
stable during ingest. Filename filtering cannot recognize secrets in text.

The initial QZT and each immutable addition use 64 KiB target and 256 KiB
maximum chunks. Passage boundaries are independent of physical chunks.
Writers acquire a per-store exclusive file lock. They write and sync
temporary files in the destination, publish evidence and derived files,
reopen and validate the proposed collection, then publish the catalog last.
On Unix one directory sync covers all prerequisites before the catalog
rename and a second one covers the rename. Before the rename an ordinary
error removes files newly created by that transaction. A post-rename sync
error reports uncertain durability. Inspect the catalog before retrying.
Process termination or power loss can leave unreferenced files. Preserve
them until the committed catalog and a backup have been checked. Automatic
garbage collection and secure erasure are outside this preview.

### Single-stream archives

`memory_pager::store::archive::Archive` uses the same exclusive creation
lock and catalog-last publication as document stores. Its separate
`memory-pager-archive-v2` catalog binds a QZT stream, its logical length and
a BLAKE3 digest of the source block hashes, column selectors and compressed
page directory. Existing v1 archives retain read access through the same
search and verification code. Build from a stable UTF-8 file or import a
byte-identical copy of a pinned QZT in a fresh private directory. Recover
v2 indexes from the pinned catalog and QZT without replacing either file.
See [archive format and limits](eval/archive.md).
An archive uses one byte coordinate space, ignoring any document boundaries. Its matches
are range coordinates scoped to a catalog digest. Existing v3 document
references and their full-document verification rules stay unchanged.

For [semantic retrieval](eval/archive.md#semantic-retrieval),
`Archive::index_semantic` builds an optional, content-addressed index
from verified blocks. `SemanticIndex::open` needs the original catalog pin,
the trusted index digest and the same encoder. Each search authenticates
the vector pages it consumes and verifies returned QZT ranges. The reader
streams all rows by default. With a separate [route pin](eval/archive.md#selective-vector-reads)
it reads a separate file of vectors clustered by similarity. Each selected
page binds the original row IDs and vectors under a pinned directory.
The query's centroid scores determine how many pages to read. In this
mode, section scores narrow lexical reranking while preserving the
dense shortlist. Sections share verified context at hard boundaries.
An opening line can contribute a separate scored passage even inside
an earlier citation if it adds half a grid step of new evidence
or a majority of a shorter passage.
Use passage coordinates to distinguish hits sharing a citation.
Both layouts merge worker-local top lists and per-block maxima before
the bounded QZT reads. Only the ordinary document store uses the ruri-specific CJK and evidence thresholds.

`Archive::index_qzi` optionally adds a disk QZI with its own trusted
directory digest. The directory binds both stored and decoded bucket bytes.
New builds use hybrid `QZIDSK02` postings. The reader accepts both
`QZIDSK01` and `QZIDSK02`, native or inside the `MPQZI001` wrapper.
`SemanticIndex::with_qzi` checks the pinned directory
and QZT binding before enabling trigram hints. Index hits only guide
candidate selection. The same verification and ranking code handles
all selected blocks. See [disk QZI](eval/archive.md#disk-qzi).

### Versioned archive collections

`memory_pager::store::collection::Collection` uses a distinct
`memory-pager-collection-v1` catalog. Its v3 Store layers contain sealed
archive descriptors of at most 4,096 bytes each. The large text lives in
independent Archive directories. Keep the entire tree private, including
old revisions. Only trusted, stable local inputs are supported. The same
sensitive filename rules as single-file Store ingest apply. QZT checks
UTF-8 when writing. A collection requires one consistent encoder identity
or literal-only mode. There is no implicit conversion of an existing store.

- Creation requires a fresh directory. Writes after creation require the
  current pin and publish the catalog last. Keep the receipt outside the
  directory. Use `collection info` for archive pins and revision history.
  The upper bounds are 256 layers and 4,096 descriptor records including
  history, subject to the Store byte and index limits. Rotate before
  reaching a limit. Expiry is unavailable for collection documents.
- A changed document gets a new archive. Unchanged documents keep their
  indexes. An exact duplicate still incurs temporary compression, then
  shares a validated archive based on its length and the ordered hashes
  of its 64 KiB source blocks. Each revision keeps a distinct identifier.
  Semantic builds keep QZI and clustered vectors and discard the redundant
  source-order vector file before publication. A change inside a document
  rebuilds that document in full.
- Search visits live archives one at a time. Literal search returns bounded
  hits in catalog traversal order, then byte order within a document.
  `--all` streams exact matches including overlaps. Discard partial output
  on failure or a missing or mismatched final summary. Semantic search
  merges bounded per-archive hits by score. Scores depend on local term
  statistics and do not measure comparable relevance probabilities.
- `collection rotate DEST` locks the source and copies one physical archive
  per distinct live content to a fresh destination. It checks the complete
  file digests and publishes one descriptor layer. Active references survive.
  Rotation requires space for both trees. Only the original tree retains
  old references and withdrawals. A failed publication can leave unpublished
  directories. Check the last committed catalog and backup before cleanup.
  There is no automatic erasure or in-place garbage collection.

## 4. Store and evidence

| v3 file | Role |
| --- | --- |
| `catalog.json` | Authority for layer order, evidence identities, document metadata, timestamps, expiry, tombstones, indexer, embedder and payload digests |
| `evidence.qzt`, `evidence-<blake3>.qzt` | Immutable original containers, including history |
| `index-<blake3>.bin` | Rebuildable per-layer passages, lexical terms and optional vectors |
| `.write.lock` | Writer coordination, never an indicator of a committed store |

The v3 catalog and the derived payload have independent versions.
All multibyte fields in the payload are little-endian. The 44-byte header
contains the four bytes `MPG1`, a 32-byte binding to the payload and catalog
versions, evidence identity, indexer and model, then the passage count and
compressed metadata length (two u32 values).

One zstd frame holds the passage records. Each record stores the validated
Document Index ordinal (u16), logical offset (u32), length (u16), 32-byte
passage BLAKE3 and distinct term count (u16). Terms follow in strictly
increasing order. A nonzero byte gives the UTF-8 length for a single
occurrence. Zero introduces an explicit length and frequency (two u16
values). The term bytes follow either header. The vector region after the
frame contains contiguous f32 values in passage order.

Open checks the digest, binding, remaining row and decoded byte budgets,
frame boundaries and vector dimensions and length before decompression.
It checks document containment, passage order, term sizes and counts, UTF-8
and finite normalized vectors. Test hash vectors can be zero. The lexical postings
are built once per open store on first lexical use. Semantic scoring
visits every active vector except in hybrid identifier lookups, where it
scores only the lexical candidates. A process holds the container bytes in memory.

Use `Store::document_ref(id)` for an active document. `Index::evidence`
identifies only the initial snapshot. Each full `EvidenceRef` has a container
id, document id, logical uncompressed byte offset, byte length and BLAKE3.
The document list must equal QZT's public Document Index and tile the
container. The verifier groups ranges by container, uses
`read_ranges_verified`, checks `read_document_verified` and compares each
range to the corresponding slice. The document cache key includes both
container and document id. A historical citation remains verifiable after
replacement, deletion or expiry. `verify` checks every container and document
and the active indexed passages. It does not establish semantic correctness.
For one reference, `verify ref.json` reports authenticity and current
membership separately. Compare full revisions for selected IDs using
`resolve`. Different current bytes require review regardless of timestamp.

**Trust boundary.** Keep stores and model/tokenizer files on a trusted local
filesystem. Use `--expected-catalog-blake3` on reads and reindex when an
independently retained digest is available. The digest covers the exact
input catalog bytes and may change on publication. Unpinned checks detect
inconsistency, but a writer able to replace every file can replace local
digests. No encryption or access controls are provided by Memory Pager.
Query JSON, diagnostic paths, backups, term data and embeddings can all
disclose information. Treat returned text as data, never as model instructions.

### Recovery

- `EvidenceStore::open_pinned` validates the v3 catalog and the identities
  and document lists of all QZT layers without loading search payloads.
  `verify ref.json` uses this path to check one citation, even on a backup.
  `Store::open_pinned` also checks the indexer and loads the search indexes
  for queries and full `verify`.
- Rust callers matching pin failures from `Store::open_pinned` should now
  handle `Error::CatalogMismatch`. `Error::StoreIdentityMismatch` identifies
  a QZT file whose digest differs from the expected one.
- `backup` deep-checks every QZT layer, checks the bytes copied and publishes
  the unchanged catalog last. This includes historical data. Rebuild the
  destination with `reindex --embedder NAME` and check it with `verify`.
  `Store::reindex_pinned` checks the input digest under the writer lock
  before rebuilding. Use `none` to deliberately drop vectors.
- Missing or damaged derived files can be rebuilt from validated originals.
  Pre-`MPG1` v3 payloads require the same `reindex` operation, even when
  the tokenizer matches. Only the current payload format is queried.
  Verify the rebuilt store and update any pinned catalog digest.
  A missing catalog requires a backup. Do not infer the live set by scanning
  filenames. Recovering one trusted QZT into a fresh directory with `import`
  requires its whole-file BLAKE3 and a complete Document Index. It cannot
  recover collection-level history or deletion state.
- Only `migrate OLD` accepts the previous v2 `index.json` as an identity
  anchor, checks the source and creates a fresh v3 store. The source stays
  unchanged. Direct queries and normal reindex accept only v3. Retire this
  importer when v2 users have verified their replacement stores. Older or
  unknown catalog versions are refused.

### Resource limits

Collection checks include 64 MiB original bytes including history, 128 MiB
of QZT files, 256 MiB of live payload files and separately of decoded
metadata, 8 MiB of catalog, 256 layers, 4,096 document entries including
revisions, and 150,000 indexed passages. An individual build also limits
term entries to four million. Input traversal depth is limited to 64.
These bounds are not an RSS guarantee. The model, decoded objects, postings
and document verification require additional memory. Use smaller stores
for large histories. Expiry is a Unix timestamp in seconds. A layer without
expiry must record an explicit null. Missing expiry or model fields invalidate
the catalog, including during reindexing. The last version
shadows every earlier one even after it expires.

### Tool history

`History` stores one host's tool executions under the distinct v3 catalog
format `memory-pager-history`. Ordinary document catalogs keep their existing
format. Use one private directory per tenant and transcript. Each immutable
layer pairs the JSON call `mp-call-v1/KEY` with the exact UTF-8 document
`mp-output-v1/KEY`. Keys are unique, start with an ASCII alphanumeric and
contain up to 128 ASCII letters, digits, dots, underscores or hyphens.
Commands are nonblank strings. The exit status is a signed 32-bit integer.
Tags default to an empty list and allow up to 64 strings. The serialized
call is at most 16 KiB. Empty tool output is valid.

`History::create` commits the first event. `History::record` checks the
current catalog under the writer lock before publishing or acknowledging
a retry. Reuse a key only for the same command, exit status, ordered tags
and output. Reopen after a concurrent append. CLI `record` accepts a trusted
input pin for appends. Save the returned digest independently for the next
operation. `add`, `update`, `delete`, expiry and vector reindexing are disabled
for histories. Back up and recover with the ordinary v3 commands and
`reindex --embedder none`. Earlier binaries reject this catalog format.
Rotate before 256 events or 64 MiB including metadata, subject to the other
store limits. Keep old directories if their references are still needed.

`History::open` checks each pair and builds an in-memory byte-trigram filter
from verified bodies. `history --contains` and `History::lookup` accept
3–16,384 UTF-8 bytes and search newest first, case sensitively. Only an
exact match in a verified output yields a range reference. A ninth candidate
after eight misses yields `candidate_limit`. Filters can admit extra
candidates. A miss returns `unknown`. Ordinary ranked document search uses
the lexical index separately. `replay` verifies and decodes the complete
output once per handle, then serves borrowed 1,024-scalar chunks. An empty
output has one empty chunk. Reuse the handle for sequential access. Each CLI
invocation pays the open cost.

`History::dispatch` accepts 1–4,096 messages and at most 64 MiB of content.
The host authenticates roles, assigns keys and associates commands with
their results. Each tool key must occur once in the request and match
the committed body. The SDK keeps system, user and assistant content intact
and substitutes a recall pointer for each tool output. It checks the final
cost, rechecks the referenced QZT files and current catalog, then invokes
the send callback once. An error before dispatch prevents that callback.
The host must count the same provider envelope it sends, reserve completion
space, supply the recall tool, and budget subsequent recalls. A failed
network send has no automatic retry. Store inputs must remain private and
stable through the operation. There is no cross-process transaction with
an external provider.

CLI `record` and `compact` consume up to 64 MiB of UTF-8 JSON from stdin.
`compact` counts every Unicode scalar of its serialized JSON, including
escaping and the messages envelope. It emits no trailing newline. No CLI
command contacts an LLM. See the [example](../README.md#archive-tool-output-and-limit-a-request).

## 5. Retrieval

Passages are non-overlapping paragraph ranges of at most 480 UTF-8 bytes,
split at line boundaries or safe character boundaries. BM25 uses k1 1.2
and b 0.75, lowercased alphanumeric words and overlapping CJK pairs.
A single ASCII run of at least three bytes containing a digit and a
separator (`-_.:/`) uses case-sensitive trigrams over the whole query,
including punctuation. Runs otherwise contain only letters and digits.
For example, `AB-12` matches inside `xAB-12y`. Alphanumeric queries with
at least five bytes and three consecutive digits use numeric trigrams.
Neither type of trigram contributes to BM25 scores or lengths.

Start with the shortest posting list. Require each gram at least as often
as in the query. The scan budgets 65,536 posting checks per lookup,
charging one per distinct gram for each row considered, including rejected
rows. Stop on the first additional live candidate beyond the window.
Either limit sets `candidates_capped`. A collision can consume a slot, so
only accept a contiguous literal match in verified text for lexical and
hybrid identifier lookups. A phrase crossing a passage boundary may be missed.
The tokenizer identity is `unicode-cjk-pairs-id-v3`. Rebuild earlier
v3 stores with `reindex` and the intended embedder before querying.

`Store::search` returns a broad verified ranking. `lookup` applies the
support filter. `query` also reports caps and status. The CLI uses the filter
unless `--all` is requested. The query window is at least 64 candidates,
up to 4,096. Context uses its explicit `max_candidates` (default 64).
Whitespace-only input, more than 16,384 query bytes, invalid limits and
embedding inputs exceeding the registered token limit fail with diagnostics.

- Hybrid records reciprocal rank fusion with k=60. CJK queries with a
  registered ruri model use cosine order with a normalized BM25 tie-break
  of at most 0.005. For identifiers the lexical intersection sets the
  verification window before fusion. For numeric multiline or multiword
  searches lexical order protects the window. Verified literal bodies
  precede other hits in lexical and hybrid retrieval. The raw `score` can
  therefore differ from the final order. Inspect `lexical_score`,
  `semantic_score` and `literal` separately.
- Focused and diverse selection keep literal matches, meaningful lexical
  overlap (one distinct term, two for five or more query terms), or a
  registered ruri candidate with cosine at least 0.82 and within 0.025
  of the best in the window. These heuristic cutoffs have limited local
  evidence. They are not probabilities or portable calibration.
  Explicit Potion semantic mode preserves positive cosine matches and
  marks nonliteral-only results as `semantic_candidate` for review.
- For a single ASCII line of at most 480 bytes with no digits and at least
  two whitespace-separated fields containing letters, lexical and hybrid
  retrieval also look for a log message. In a capped window, keep the
  highest-ranked half rounded up and the first copy of each digit-free
  passage in the original window. Use available slots for numeric passages
  with all query terms at the required frequencies, then fill any unused
  slots in score order. This uses existing live postings, starting from the
  end of the rarest list with the same 65,536-probe bound as identifiers.
  A lower-ranked duplicate or passage with digits can leave the window,
  even if it contains a literal. No extra passages are verified beyond the cap.
- Verified literals still lead. For partial matches, compare complete ASCII
  lines in each passage, ignoring ASCII case and spacing. Skip fields with
  digits in the original line, preserving all remaining fields, punctuation
  and order. Check the line boundaries against the verified document.
  When a capped search has several such matches in one document, alternate
  the stronger half with the rest in descending byte offset. Input order
  need not be chronological. Remaining candidates retain their ranking.
  A partial match alone never sets `literal`. Semantic-only ranking and lazy
  verbatim selection do not use this policy. No index migration is required.
- `ambiguous` detects distinct verified lines sharing ordered ASCII query
  terms with intervening fields. `possible_record_gap` is a short phrase
  check in English and Japanese. Both can miss cases. Negative evidence
  can be relevant. No status establishes answerability or proves absence.
  Check `candidates_capped`, including on a nonempty result.

## 6. Context contract

`assemble` and the CLI default to focused selection. `assemble_selected`
exposes all options. Focused keeps up to three supported bodies and prefers
literal bodies once one fits. If another document cannot fit, focused may
select a whole terminated sentence or line sharing at least two query terms.
Recognized negations, withdrawals and record gaps disable this shortening.
Every excerpt carries a visible warning and sets `possible_record_gap`.
The assembly also warns about flagged candidates skipped during packing.
These checks are heuristic and cannot detect every qualification across
passage boundaries or outside the verified candidate set.
Its exact subrange is verified again and `excerpt_of` identifies the passage
scored. Check the surrounding source for qualifications. Identical bodies
are shown once with verified `other_sources`. Overlap is container-local.

Diverse considers the first hit per document before additional passages.
All greedily packs broad matches. Prefix stops on the first over-budget
candidate, preserving earlier choices for a fixed ranking and counter.
Verbatim verifies lazily and ends only after a byte-exact body match and a
successful full recount. It can skip duplicate bodies before verifying them
and returns no estimate of unexamined literal matches. It cannot select a
specific occurrence of a repeated message.

The renderer counts numbered headers, exact text and terminating newlines.
Per-snippet costs are added with overflow checks. A final full recount drops
trailing material if needed. If even the empty result costs too much,
assembly fails. Greedy skipping can change the result when the budget grows.
`utf8-bytes` and `chars` measure bytes and Unicode scalars respectively.
Neither guarantees a particular token count. The optional HF counter disables
padding, truncation and added special tokens, identifies the tokenizer by
BLAKE3 and propagates encoding errors. Count the complete downstream prompt
separately. A model that answers from the evidence is outside this library.

## 7. Evaluation

Use `memory-pager-eval compact` for the [single-request compaction
comparison](eval/compaction.md). For retrieval see [product checks](eval/product.md)
and the [historical study](eval/onecomp-formal-v1.md). The `onecomp` subcommand defaults to
`all` for earlier experiments. Pass `--selection focused` for the CLI policy.
OneComp observations, seeds and sampler are shared with QZT. The primary
metric requires the target passage from its own observation. Partial and
paraphrase queries are separate. A hit prefix length is descriptive. Measure
each budget directly. Evaluation reports include relative document ids,
hashes and corpus labels. Use non-sensitive inputs.

## 8. Integration status

The [v1 JSON Lines API](agent-api.md) serves read-only context, verification
and revision comparison in one pinned process. The agent example offers
an optional stdio MCP adapter. Treat retrieved text as untrusted input.

The pinned library provides streaming file readers and writers, the Document
Index accessor, verified batch reads and shared evaluation conditions. The public QZT CLI is not needed
for runtime. The [separate documentation patch](qzt-pre8-guides.patch)
is a historical patch for QZT revision 7cb56b0. It is not applied to pre.9.

## 9. Decisions and limits

The [embedding decision record](embedding-candidates.md) explains the choice
of local ruri-v3-130m and the smaller 30m option. The registry pins each
revision and each file's SHA-256. Mismatched identities require reindexing.
No automatic downgrade to a different model occurs. Native image/audio
retrieval, graph-based ANN indexing, hosted access, physical purge and background refresh
are outside this local UTF-8 preview.
