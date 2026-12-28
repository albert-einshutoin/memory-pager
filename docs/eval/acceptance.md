# Memory Pager local acceptance record · 2026-12-28

These results apply to the local working tree based on `54c24fa` with
QZT pre.9 (`6328264`). Both QZT crates were already pinned to this revision.
This run exercised those pins, including a pre-existing whole-file container,
a v1 archive reader and a v2 repair. No upstream PR or release is implied.
The host ran macOS 27.0 on Apple Silicon, Rust 1.96.0 and Python 3.13.5.
The packaged CLI used the release profile and Apple Accelerate.

## Recovery and integrity

An archive uses exact byte offsets in one stream. A v3 document store
instead requires verified document boundaries. Keep their receipts and
recovery commands separate. See [archive recovery](archive.md#recover-from-a-trusted-qzt)
and [document store recovery](../DESIGN.md#recovery).

- In the document-store tests, imports required a trusted digest. Backup
  and checking an individual citation worked without a usable search
  payload. Reindexing preserved original QZT bytes. A deleted document
  remained verifiable from its original reference.
- The interrupted publication checks covered a locked store, invalid
  writes, a replaced original after hashing and a stale catalog. Additional
  checks replaced a temporary QZT during import and changed the catalog
  during repair. An external writer can still bypass the advisory lock.
- Directory traversal, exclusions and sensitive basenames were checked.
  A caller must still review content. Archive import copies the entire
  supplied file and never attempts to redact it.

### Full-scale archive check

For the [pinned Wikipedia fixture](archive.md#reproduce-the-real-data-check)
set `CORPUS` to the raw text, `WHOLE` to the upstream whole-file QZT and
`BIN` to the extracted CLI. The test directory must already exist.

```sh
python3 scripts/bench-archive.py "$BIN" "$CORPUS" target --import-qzt "$WHOLE" \
  22ca3e0f1096c89693300dd8be9c3a7653331ee859a445d7b000fc70b6dadbf1
python3 scripts/bench-archive.py "$BIN" "$CORPUS" target
```

The first command imports the pinned original, moves the derived index
aside, rebuilds from the stored QZT and compares both files byte for byte.
The second builds a new QZT and index directly from the same raw data.
Each path uses three independent working directories. The oracle reads the
raw corpus separately. CLI timings include process startup and output.
The OS file cache was left enabled. RSS is the largest child-process
measurement for the named operation.

| Operation | Median wall time | Peak RSS |
| --- | ---: | ---: |
| Import existing QZT | 7.673 s | 82.06 MiB |
| Restore missing v2 index | 7.239 s | 81.95 MiB |
| Build new QZT and index | 8.747 s | 73.69 MiB |
| Bounded search after repair | 15.95 ms | 35.31 MiB |
| Bounded search after new build | 9.67 ms | 15.70 MiB |
| Range read after repair | 12.21 ms | 23.56 MiB |
| Range read after new build | 7.69 ms | 17.61 MiB |

Each path matched 3,332,822 ordered offsets and lengths per trial over
13 exhaustive queries against 1,181,167,547 raw bytes. Each path also
passed 36 bounded searches and 24 byte-exact reads across trials.
The sum of per-query median exhaustive times was 11.876 s after repair
(40.45 MiB peak) and 2.375 s after a native build (17.48 MiB peak).
The 396,150,931-byte imported QZT has 282 chunks. Native construction
uses 18,196 smaller chunks and a 443,857,042-byte QZT. Both indexes were
116,192,817 bytes. This package used serial decoding for larger imported
chunks. A [subsequent comparison](archive.md#parallel-search-on-imported-qzt)
measures the reader with a size-dependent worker limit.
A dense search such as `tion` decoded the entire logical stream
incrementally, visiting 18,021 candidate blocks. The CLI did not retain
the full stream or result list in memory.

## Evidence selection and cost

Use local, verified model files in `MEMORY_PAGER_MODELS`. Set `FIXTURE`
to QZT pre.9's `examples/decision-evidence/fixture` directory.

```sh
python3 scripts/bench-agent.py "$BIN" "$MEMORY_PAGER_MODELS" target
for model in ruri-v3-30m ruri-v3-130m; do
  cargo run --locked --release --features accelerate --example ja_eval -- "$model"
  cargo run --locked --release --features accelerate --example decision_eval -- "$FIXTURE" "$model"
done
```

The agent benchmark starts three new processes per model, alternating
order. Each opens a model and store for the first response, then serves
40 focused hybrid queries on the same process. First-response time includes
one lookup. The first question is repeated in the timed set. Values below
are medians across trials, including the median of the three within-trial
p95 measurements. Peak RSS is the maximum across trials. The target budget
was 256 units from each model's own tokenizer, counting the entire rendered
context. The largest observed result was 155 tokens for each model.

| Model | Target first per trial | First response | Warm median | Warm p95 | Peak RSS |
| --- | ---: | ---: | ---: | ---: | ---: |
| ruri-v3-30m | 40/40 | 438 ms | 3.76 ms | 4.42 ms | 417.31 MiB |
| ruri-v3-130m | 39/40 | 1,203 ms | 17.11 ms | 18.15 ms | 1,075.69 MiB |

This is a small development set of Japanese paraphrases. The 130m default
was retained. Measure target data before changing a model or budget.
The budget does not cover a downstream assistant's prompt or answer.

On QZT's seven decision records, both models returned every required
document for 6/6 answerable questions at each of 600, 2,000 and 8,000
UTF-8 bytes. The two unanswerable questions returned relevant quotations
about missing evidence. Both first quotations carried a gap warning at
every budget. Neither produced an empty result. A hit does not certify
that the requested event happened. This evaluation scores retrieval,
without a generative answer model or a head-to-head OneComp trial.

The regression suite exercises Japanese fragments, punctuation in identifiers,
candidate caps, ambiguity, blank and overlong requests, duplicate sources,
verified sentence excerpts and tokenizer recounts. The existing document
writer already targets 64 KiB with a 256 KiB maximum and verified reads
across chunk boundaries. Document layers use binary vectors and incremental
indexing. These are distinct from the archive bitmap index.

## Long-term state and agent integration

The local tests cover additions, updates, logical deletion, expiry, backup,
rebuild and store statistics. In a persistent API session a changed catalog
produced an error. A fresh session reported the replacement and superseded
revision. Withdrawing the replacement did not revive its predecessor.
Comparisons use exact current document bytes for caller-selected IDs.
No model decides whether differently worded claims agree.

The [read-only agent example](../agent-api.md) and an MCP stdio client
using Python SDK 1.30.0 returned the same verified quotation. Initialization,
tool listing, source comparison and rejection of a blank query passed.
An assisted search about unanimous agreement in the fictional decision
records returned an explicit
record gap. The latest record's 326-byte reference verified as current.
This is one assisted task. Independent onboarding, user satisfaction and
performance on private production data have not been established.

## Verification

- `cargo test --locked` and `cargo test --locked --no-default-features`
  each passed 109 tests. Four model tests skipped by the default run
  passed separately with `cargo test --locked --release --features accelerate --test models -- --ignored --test-threads=1`.
- Formatting, Clippy with warnings denied (Rust 1.96 and 1.99), library
  documentation with warnings denied, and Rust 1.94 checks with and
  without default features passed. The offline advisory database contained
  1,695 entries. The audit reported an unmaintained transitive dependency,
  `paste` 1.0.15 (RUSTSEC-2024-0436). This was an offline check.
- `scripts/package-local.sh` built a macOS arm64 package. The extracted
  CLI matched the target binary. Archive, content and source checksums,
  relative documentation links and the 41-second quick start passed.
  A modified executable failed the checksum test. Invalid catalog and
  citation digests failed verification. No remote CI, signing,
  notarization or public distribution was performed.
