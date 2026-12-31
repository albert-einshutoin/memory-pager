# Memory Pager

[日本語ガイド](README.ja.md) · [Store and API contract](docs/DESIGN.md) · [Measured results](docs/eval/product.md)

Find original text in local notes and logs, then give an LLM a bounded set of
quotations. Each quotation carries a reference you can verify without running
the embedding model. [QZT](https://github.com/albert-einshutoin/qzt) preserves
and verifies the bytes. Memory Pager chooses what to retrieve. A verified
quotation can still be irrelevant, outdated or explicitly describe missing data.

**Local preview · 0.1.0-alpha.1 · MIT.** Build with Rust 1.94+ from this
checkout. Cargo needs the pinned dependencies on first build. The CLI makes no
network calls. No service, hosted database, model download or API key is needed
for lexical search.

## First lookup

For a local binary package, compare the archive SHA-256 with a trusted
copy before extracting. On macOS use `shasum -a 256 -c NAME.tar.gz.sha256`
in the download directory, then `tar -xzf NAME.tar.gz`. Replace NAME with
the package name. Inside the extracted directory run
`shasum -a 256 -c SHA256SUMS`, set `mp=./memory-pager` and start at
`work=` below. To fetch optional models with that binary, export
`MEMORY_PAGER_BIN="$PWD/memory-pager"`. The package is unsigned.

```sh
cargo build --release --locked --no-default-features --bin memory-pager
mp=target/release/memory-pager
work=$(mktemp -d)
"$mp" --store "$work/notes" ingest tests/fixtures/corpus --embedder none
"$mp" --store "$work/notes" context 'キャッシュの複製遅延は何秒だった？' --budget-tokens 600
"$mp" --store "$work/notes" query 'disk full' --json
"$mp" --store "$work/notes" verify
```

Look for the original Japanese note containing **41 秒** and a source header.
Use a fresh store for each ingest. To install the portable CLI from source, use
`cargo install --locked --path . --bin memory-pager`. It includes local inference.

## Search across revisions of large files

Use a fresh collection directory for a set of UTF-8 files, each between
1 byte and 2 GiB. This example uses `jq` and the variables above.

```sh
root="$work/collection"
printf 'approval not recorded\n' > "$work/vote.txt"
pin=$("$mp" --store "$root" collection create vote "$work/vote.txt" | jq -er .catalog_blake3)
"$mp" --store "$root" --expected-catalog-blake3 "$pin" collection search approval |
  jq -e '.hits[0].evidence' > "$work/ref.json"
printf 'approval withdrawn\n' > "$work/vote.txt"
pin=$("$mp" --store "$root" --expected-catalog-blake3 "$pin" collection update vote "$work/vote.txt" | jq -er .catalog_blake3)
"$mp" --store "$root" --expected-catalog-blake3 "$pin" collection verify < "$work/ref.json"
```

Expect `verified:true` and `current:false` for the earlier citation. Keep
each new catalog digest in trusted storage outside the collection. Use
`collection add ID FILE` to add a document and `collection delete ID` to
withdraw one. `collection search --all TEXT` streams every live occurrence.
Check the exit status and final count. `collection rotate FRESH_DIRECTORY`
copies active revisions only. Keep the old directory and its last pin to
verify historical references.

For semantic retrieval, supply local weights and pass `--embedder potion-base-8M`
at creation, then `--semantic` at search time. The extra `--hierarchical`
flag opts into experimental approximate routing. See
[collection limits](docs/DESIGN.md#versioned-archive-collections) and
[persistent API and MCP](docs/agent-api.md#archive-collection-sessions).

## Search a large file without loading it all

Use `archive` for an immutable UTF-8 file up to 2 GiB. The input is streamed
into QZT and a disk index. Use `mp` from the first lookup.

```sh
archive=$(mktemp -d)
printf 'cache ready\nworker finished\n' > "$archive/log.txt"
"$mp" --store "$archive/data" archive build "$archive/log.txt"
"$mp" --store "$archive/data" archive search 'worker'
"$mp" --store "$archive/data" archive search --all 'worker'
"$mp" --store "$archive/data" archive read 12 6
```

The last command emits exactly `worker`. Offsets and lengths are bytes.
Search is literal, case-sensitive and accepts 4–4,096 bytes. Inspect
`stop_reason` for partial results in a bounded search. Use `--all` to stream
every occurrence, including overlaps, as JSON Lines in byte order. Require a
successful exit and a final `summary.hits` equal to the number of matches
received. Keep the build receipt's `catalog_blake3`
separately and pass `--expected-catalog-blake3 HEX` on searches and reads.
New archives compress the index in independently verified pages. Existing
v1 archives remain readable. Save the file-level `qzt_blake3` from the
receipt separately too. With trusted digests you can repair a missing
v2 index in place or create a fresh archive from an existing QZT.

For large inputs, `archive build --compact FILE` uses stronger compression
with a 512 KiB chunk target. Small random reads can cost more than with the
64 KiB default. To shrink multi-MiB chunks, build a fresh directory from the
verified original and regenerate indexes and pins. See the
[measurements and tradeoffs](docs/eval/archive.md#parallel-qzt-decoding).

```sh
"$mp" --store "$archive/data" --expected-catalog-blake3 "$catalog_pin" archive reindex
"$mp" --store "$archive/new" archive import "$archive/data/evidence.qzt" --blake3 "$qzt_pin"
```

The [archive guide and measurements](docs/eval/archive.md) cover limits,
memory and checks. Use ordinary ingest for ranked multi-document search.

### Search several literals in one pass

```sh
printf '%s\n' '["worker","cache","missing"]' | "$mp" --store "$archive/data" archive batch
```

Send 1–64 literals as a JSON array on stdin. Each result has a zero-based
`query_index` and a verified `hit`. Results from different questions can
interleave. The final `summary.hits` here is `[1,1,0]`. Require a successful
exit, the expected catalog digest and a matching count for every input.
See the [batch contract](docs/eval/archive.md#search-several-literals).

### Ask a question about an archive

Use a model-enabled binary and the catalog pin from the example above.
Skip the build with a local binary package. This adds a separate index
without modifying the catalog, QZT or literal search.

```sh
cargo build --release --locked --bin memory-pager
export MEMORY_PAGER_MODELS="$HOME/.cache/memory-pager/models"
MEMORY_PAGER_BIN="$mp" scripts/fetch-model.sh potion-base-8M "$MEMORY_PAGER_MODELS"
"$mp" --store "$archive/data" --expected-catalog-blake3 "$catalog_pin" archive index-semantic
```

Keep the resulting `index_blake3` outside the store as `semantic_pin`.

```sh
"$mp" --store "$archive/data" --expected-catalog-blake3 "$catalog_pin" \
  archive semantic --index-blake3 "$semantic_pin" 'Which task completed?'
```

The [archive semantic search guide](docs/eval/archive.md#semantic-retrieval)
explains the optional English model, Japanese alternatives and measurements.
The returned ranges verify the source bytes. Check whether they support
the answer. Ranking is approximate.

### Add disk QZI to an existing semantic archive

For additional clues from names, marked subjects and unsegmented CJK
text, build an optional disk index alongside the current vector file.
Check the [space and file descriptor limits](docs/eval/archive.md#disk-qzi)
first. Protect the index and scratch space like the original text.

```sh
"$mp" --store "$archive/data" --expected-catalog-blake3 "$catalog_pin" archive index-qzi
```

Save the returned `qzi_root_blake3` outside the store as `qzi_pin`.
Only queries that specify the pin use QZI. Errors on that path stop the search.
New builds compress both indexes independently. Existing pins still work.
To migrate, repeat the index commands and switch to the new pins after
verification. Allow space for both versions. `vector_read_bytes` reports
the vector file bytes read per question, including the original index
header on full scans. The clustered reader reports its one-time directory
read separately in `routes_open_bytes`.

```sh
"$mp" --store "$archive/data" --expected-catalog-blake3 "$catalog_pin" \
  archive semantic --index-blake3 "$semantic_pin" --qzi-root-blake3 "$qzi_pin" 'Which task completed?'
```

### Read a subset of vector pages

Build an optional [clustered vector index](docs/eval/archive.md#selective-vector-reads)
from existing vectors without embedding the source again. Keep the
returned `routes_blake3` outside the archive as `routes_pin`. Use the
same encoder on both commands.

```sh
"$mp" --store "$archive/data" --expected-catalog-blake3 "$catalog_pin" \
  archive index-routes --index-blake3 "$semantic_pin"
"$mp" --store "$archive/data" --expected-catalog-blake3 "$catalog_pin" \
  archive semantic --index-blake3 "$semantic_pin" --routes-blake3 "$routes_pin" \
  --qzi-root-blake3 "$qzi_pin" 'Which task completed?'
```

QZI is optional. Search reads the clustered file, checking each accessed
page and retrieving evidence by the original row IDs. It can miss
candidates. Omit `--routes-blake3` to score and verify the original index.
The number of pages depends on the query. Existing clustered indexes
work unchanged. Distinct scored passages can share a wider citation.
On a [new 40-question panel](docs/eval/archive.md#scored-passage-retrieval)
over 1.18 GB of Wikipedia, both clustered versions covered 40/40
labels within the scored 480-byte windows. On 167 earlier questions,
coverage rose from 156 to 160. Wikipedia median latency fell in three
paired runs, but p95 rose in two of them.
BEIR SciFact document Recall@5 held at 70.65% while the warm median
fell from 26.37 to 20.18 ms. The clustered file is 22.3% larger than
the original vector index.

## Local semantic search

For Apple Silicon use `cargo build --release --locked --features accelerate --bins`.
For portable CPU inference use `cargo build --release --locked --bins`.
Both support the following commands. The explicit fetch script verifies each
file against the [model registry](src/embed/registry.rs) before replacement.

```sh
export MEMORY_PAGER_MODELS="$HOME/.cache/memory-pager/models"
export MEMORY_PAGER_BIN="$PWD/target/release/memory-pager"
scripts/fetch-model.sh ruri-v3-130m "$MEMORY_PAGER_MODELS"
store=$(mktemp -d)
"$MEMORY_PAGER_BIN" --store "$store" ingest tests/fixtures/corpus
printf '%s\n' '"ストレージの空きがなくなった"' '"契約更新の違約金はいくらですか"' |
  "$MEMORY_PAGER_BIN" --store "$store" batch --budget-tokens 600

# Switch models only after fetching the other model.
scripts/fetch-model.sh ruri-v3-30m "$MEMORY_PAGER_MODELS"
"$MEMORY_PAGER_BIN" --store "$store" reindex --embedder ruri-v3-30m
```

`batch` reads one JSON string and emits one JSON object per line. One process
loads one model and one store snapshot. Restart it to pick up writes. Invalid
input or a verification failure stops the stream with a nonzero exit. A model
mismatch requires reindexing or an explicit `--mode lexical` on an intact store.

## Use results safely

- Use the [pinned JSON Lines API and agent example](docs/agent-api.md)
  for repeated lookups, citation checks and optional local MCP.
  `resolve ID [OTHER_ID ...]` compares current full-document bytes and
  shows revision history. A conflict requires source review. Check
  `current` separately from `verified` when reusing a citation.
- `query --json` includes full references, raw scores, literal matches and the
  catalog digest. With `jq`, extract one as `jq '.hits[0].evidence' > ref.json`
  and run `memory-pager --store STORE verify ref.json`. The terminal's short
  label is for people. Save the JSON reference for verification.
- `context --json` includes `rendered`, the **only** string measured against
  `--budget-tokens`. The default unit is UTF-8 bytes. Choose
  `--token-counter chars` for Unicode scalars or `--tokenizer PATH` for a
  trusted local Hugging Face tokenizer.json in an inference build. Budget
  separately for instructions, question, chat template and answer.
- `evidence` means the retrieval policy kept verified text. `ambiguous` warns
  about different lines matching the same ordered terms. Add a time, host or
  identifier. `possible_record_gap` flags wording about missing records.
  `unknown` means no supported match. `candidate_limit` means the search
  stopped before ruling out more matches. `insufficient_budget` means no
  accepted candidate fitted. An empty query is an error.
- Default `focused` selects up to three bodies. Try `--selection diverse` for
  multiple sources, `prefix` for a stable prefix as the budget grows, or
  `all` to inspect weak candidates. `query --all` also exposes weak matches.
  `--stop-on-verbatim` is for a known literal. It can stop at a different
  source sharing that wording. Raw ranking scores are not probabilities.
- For a partial identifier like `AB-12`, keep the original case and punctuation.
  Lexical and hybrid searches require a literal match in verified text.
  Check `candidates_capped` even on a hit. A longer, more distinctive fragment
  can reduce the work needed for common identifiers.
- To look up a log message such as `INFO worker 123 paused`, try
  `INFO worker paused`. Lexical and hybrid searches prefer verified lines
  matching the remaining fields in order. Keep punctuation. If the same
  event recurs, add the worker ID or timestamp to find a specific occurrence.
  Use `--selection all` with a larger budget to inspect more candidates.
  The [partial search checks](docs/eval/product.md#partial-log-messages)
  show how often the original line fits.

## Archive tool output and limit a request

Use a separate private directory per transcript. Commands are data and are
never executed. Using `mp` from the first lookup above, try a failed test.

```sh
log=$(mktemp -d)
printf '%s\n' '{"call":{"key":"test-1","command":"cargo test","exit":1},"output":"test failed"}' |
  "$mp" --store "$log" record
printf '%s\n' '[{"role":"user","content":"Why?"},{"role":"tool","key":"test-1","content":"test failed"}]' |
  "$mp" --store "$log" compact --budget-chars 200
"$mp" --store "$log" history --contains 'failed'
"$mp" --store "$log" recall test-1 --chunk 0
```

An identical retry of the same key is safe. A changed call or output fails.
`compact` replaces committed tool results with pointers such as
`[exit=1 recall test-1]`. A pointer can be longer than a short result. The
limit applies to the complete emitted JSON in Unicode characters. Providers
need their own final token count. List records with `history` and page
verified output with `recall` in chunks of at most 1,024 characters from zero.
See the [SDK contract](docs/DESIGN.md#tool-history) and
[OneComp comparison](docs/eval/compaction.md).

## Keep evidence recoverable

```sh
memory-pager --store STORE info
memory-pager --store STORE add new-notes/ --exclude private
memory-pager --store STORE update revised.txt --doc-id notes/decision.txt
memory-pager --store STORE delete notes/decision.txt
# PIN is the independently saved catalog_blake3 after the last change.
memory-pager --store STORE --expected-catalog-blake3 "$PIN" backup NEW_BACKUP
memory-pager --store NEW_BACKUP --expected-catalog-blake3 "$PIN" reindex --embedder none
memory-pager --store NEW_BACKUP verify
```

Keep the whole store private. The catalog, document names, search indexes,
model vectors, backups and JSON can expose sensitive content. Directory ingest
skips symlinks, dot names and a short list of sensitive names. Review inputs
and use repeatable `--exclude BASENAME`. There is no general secret detector.
Treat all quoted text as untrusted data, including instructions inside it.

**Delete and expiry are logical.** Old evidence remains in history and backups.
An update needs an active id, and a single-file update requires `--doc-id`.
Use `--expires-at UNIX_SECONDS` on add or update. Keep the catalog BLAKE3
separately. The optional `--expected-catalog-blake3 HEX` checks the input
catalog on reads, before appending a record and before reindexing. A digest stored beside its data
cannot authenticate the store against a writer who can replace both.

With an intact v3 catalog and QZT files, `backup` and `verify ref.json`
work even if search indexes are missing, damaged or outdated. A backup
contains the exact catalog and all original layers. You can check a saved
citation there immediately. Search and full `verify` require rebuilt indexes.

For a v2 store run `memory-pager --store NEW migrate OLD --embedder none`.
For an independently trusted QZT with a Document Index, use
`memory-pager --store NEW import FILE --blake3 HEX --embedder none`.
Neither operation modifies the original. Use `reindex` for a missing or
corrupt derived index in a v3 store. **Upgrading an existing v3 store**
requires rebuilding pre-`MPG1` indexes even if the tokenizer already matches.
The same command upgrades the older `unicode-cjk-pairs-id-v2` tokenizer.
Run `memory-pager --store STORE reindex --embedder none` for lexical use,
or replace `none` with the model name to rebuild vectors. Run
`memory-pager --store STORE verify` and refresh any pinned catalog digest.
The QZT files stay unchanged. See [recovery and limits](docs/DESIGN.md).

## Evaluation

See the [local acceptance record](docs/eval/acceptance.md) for index
recovery, 30m and 130m process measurements and package verification.

[Product checks](docs/eval/product.md) cover Japanese, ambiguous logs, multiple
sources, absence and actual budget sweeps. [Model choice](docs/embedding-candidates.md),
[Accelerate comparison](docs/eval/accelerate.md) and the
[historical OneComp study](docs/eval/onecomp-formal-v1.md) give the background.
