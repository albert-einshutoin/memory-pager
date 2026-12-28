# memory-pager under OneComp formal-v1 conditions

For a single compacted transcript and a local rerun of the reference
implementation, see the [v3 compaction comparison](compaction.md).

**Historical v2 measurements.** This experiment predates catalog v3,
CJK lexical pairs, focused selection and QZT pre.8. Preserve these figures
as a baseline. Use [current results and commands](product.md) to evaluate
the current CLI. Descriptions of the implementation below refer to the
measured version. Running these commands today uses a different indexer.

This measured the original DESIGN §7. The `memory-pager-eval onecomp` binary
(`src/bin/memory-pager-eval/`) runs the 8 LogHub 2k observations that
[OneCompression `benchmark/compaction`](https://github.com/FujitsuResearch/OneCompression/tree/main/benchmark/compaction)
(`formal-v1`) uses:

- the same seed (20260829), the same needles and `--context-chars 24000`;
- the observations are ingested into one `.qzt` store;
- each needle is used as a query, and a context is assembled under a char
  budget and checked.

The corpus loader, needle sampler and SHA-256 come from qzt PR #353
(`examples/onecomp-comparable` at qzt `169e21a`). They are copied with
attribution headers; qzt itself is unchanged.

All figures are from single runs on one machine (see [Machine](#machine-and-build)).
The raw `result.json` and `report.md` files live outside git.

## Headline: LogHub, exact needles

The corpus SHA-256 matches the LogHub files qzt #353 pinned (OneComp
publishes no corpus hash), and the total chars, observation ids, seed and
`--context-chars` match the published run (see
[Comparability](#comparability-caveats)), so OneComp's published column is
shown.

| Metric | lexical (BM25) | ruri-v3-130m semantic | ruri-v3-130m hybrid (RRF) | OneComp published |
|---|---|---|---|---|
| Rendered context chars, p50 / p95 / max (budget 24,000) | 23,858 / 23,982 / 23,982 | 23,683 / 23,911 / 23,911 | 23,788 / 23,997 / 23,997 | 6,392 (one request for all 8) |
| All contexts ≤ budget | yes (8/8) | yes (8/8) | yes (8/8) | yes |
| Exact needle recall | **8/8** | 7/8 | **8/8** | 8/8 |
| Chars to the end of the hit snippet, p50 / max (hits only) | 428.5 / 1,930 | 10,942 / 21,628 | 2,071 / 6,717 | — |
| Every snippet re-verified (qzt BLAKE3) | yes | yes | yes | — |
| Checksum-verified reconstruction | 8/8 exact, 8/8 SHA-256 | same | same | every body exact |
| Catalog completeness | 8/8, no extra documents | same | same | not published |
| Ingest, cold / warm p50 | 77.5 ms / 64.8 ms | 1,079 s / 981 s (one store serves both rankers) | same | compaction + dispatch ~10 ms |
| Query (`search`) p50 / p95, cold | 7.0 / 9.3 ms | 68.9 / 107.1 ms | 91.9 / 131.4 ms | not published |
| Query p50 / p95, warm | 6.9 / 9.3 ms | 67.6 / 107.3 ms | 81.1 / 113.5 ms | not published |
| Assemble p50 / p95, cold | 111.7 / 114.5 ms | 175.9 / 215.5 ms | 199.8 / 222.7 ms | not published |
| Assemble p50 / p95, warm | 111.5 / 114.3 ms | 175.9 / 214.8 ms | 182.3 / 223.1 ms | not published |
| Store open (cold, per query) p50 | 17.4 ms | 74.1 ms | 75.1 ms | — |
| Restore one whole body p50 / p95 | 3.46 / 3.68 ms | 3.46 / 4.57 ms | same | not published |

Store size: the `.qzt` is 221,135 B for 2,079,045 B of logs. The `index.json`
is 5.3 MB for lexical and 62.8 MB with ruri vectors. There are 5,214 passages.
The ruri model load took 1.75 s.

*Chars to the end of the hit snippet* (in every table here) is the rendered
chars, snippet headers included, from the start of the context to the end of
the first snippet from the needle's own observation that contains the needle.
This is an observed prefix length. A smaller budget may change which
snippets fit earlier in the ranking, and even a larger budget can change
the selection. The needle starts somewhere inside the hit snippet. Misses are left out, so semantic's exact figures cover its
7 hits. The JSON key is `chars_to_needle`. Measuring the start offset would
mean repeating the long runs, so it was not done.

### Second query set: partial and paraphrased needles (reported separately)

These sets are never merged into the headline.

- **Partial:** each needle with its digit-bearing tokens removed (timestamps,
  ids, IPs).
- **Paraphrase:** a hand-written rewording that keeps the key facts, in
  [`eval/onecomp/paraphrases.tsv`](../../eval/onecomp/paraphrases.tsv).
  Each line is pinned to its needle's SHA-256.

| Set | lexical | ruri semantic | ruri hybrid |
|---|---|---|---|
| Partial: needle recall | 4/8 | 6/8 | **7/8** |
| Paraphrase: needle recall | **8/8** | 6/8 | **8/8** |
| Paraphrase: chars to the end of the hit snippet, p50 / max (hits only) | 428.5 / 951 | 11,066.5 / 13,233 | 1,733 / 11,919 |

In every set, every context stayed within 24,000 chars, and every snippet
re-verified.

## Scale configuration

OneComp's scale command is `--observations 8 --body-chars 1600000
--context-chars 32000`, run in generated mode. The corpus is 12,800,000 chars
(15,929,567 B). Its SHA-256 is `1fae7a3b…077aba`, the same digest qzt #353
recorded. OneComp published no figures for this configuration, so there is
no OneComp column (the report says so).

| Metric (exact needles, lexical) | value |
|---|---|
| Rendered context chars p50 / max (budget 32,000) | 3,436 / 3,436, all ≤ budget |
| Exact needle recall | 8/8; chars to the end of the hit snippet p50 1,875 / max 3,436 |
| Reconstruction / catalog | 8/8 exact + SHA-256 / 8/8 |
| Ingest cold / warm p50 | 642 ms / 636 ms (40,097 passages; `.qzt` 10.4 MB, index 45 MB) |
| Store open (cold) p50 / p95 | 158 / 162 ms |
| Query p50 / p95, cold / warm | 102 / 108 ms; 100 / 104 ms |
| Assemble p50 / p95, cold / warm | 218 / 218 ms; 218 / 222 ms |
| Restore one 1.6M-char body p50 / p95 | 14.2 / 26.3 ms |
| Partial-needle recall | 0/8 (empty contexts, see below) |

The ruri-v3-130m path on the same corpus (one store serves both rankers):

| Metric (exact needles, ruri-v3-130m) | semantic | hybrid (RRF) |
|---|---|---|
| Rendered context chars p50 / max (budget 32,000) | 19,080.5 / 22,069, all ≤ budget | 19,080.5 / 22,069, all ≤ budget |
| Exact needle recall | 8/8; chars to the end of the hit snippet p50 1,943.5 / max 6,484 | 8/8; chars to the end of the hit snippet p50 2,356 / max 3,436 |
| Reconstruction / catalog | 8/8 exact + SHA-256 / 8/8 | same |
| Ingest, cold only | 7,914 s (~2 h 12 min; 40,097 passages; `.qzt` 10.4 MB, index 488 MB) | same store |
| Model load | 1.97 s | same |
| Store open (cold) p50 / p95 | 597 / 610 ms | 598 / 620 ms |
| Query p50 / p95, cold / warm | 37 / 44 ms; 37 / 39 ms | 144 / 149 ms; 140 / 145 ms |
| Assemble p50 / p95, cold / warm | 474 / 478 ms; 475 / 483 ms | 577 / 583 ms; 576 / 583 ms |
| Restore one 1.6M-char body p50 / p95 | 15.2 / 26.4 ms | same |
| Partial-needle recall | 8/8; chars to the end of the hit snippet p50 1,973.5 / max 13,185 | 8/8; same contexts as semantic |

Caveats for the ruri scale figures:

- Ingest is a single cold sample (`--ingest-repeats 0`); there is no warm
  figure. The 1-min load average before the run was 12.28; the run was
  launched seconds after a release rebuild of the binary, so the ingest time
  may be inflated by that load. After the run it was 2.63.
- The first attempt (started 12/15 21:13) died during ruri ingest when the
  agent session that launched it ended. It was re-run detached from scratch;
  nothing from the dead attempt is used.
- This run also re-measured the lexical path. The lexical table above comes
  from the separate lexical-only run. This run's lexical quality figures are
  identical. Its lexical timings are slower: p50 by 0.3–12.0% (cold query
  114 against 102 ms) and p95 by 1.6–27.5% (warm query 133 against 104 ms,
  warm assemble 271 against 222 ms).

Ruri ingest scales roughly linearly: 7.7 times the LogHub passages took 7.3
times the LogHub cold ingest, and the JSON index grows from 62.8 MB to
488 MB. Semantic query did not grow with the corpus (37 ms here, 69 ms on
LogHub, where the queries are longer log lines), while hybrid query carries
the linear BM25 scan. Store open grows with the index (597 ms against 74 ms),
and assemble with the 1.6M-char bodies it verifies. Unlike lexical, semantic
and hybrid found every partial needle; the lexical path returns nothing for
these queries, so hybrid's contexts equal semantic's.

Compared with LogHub, the corpus is 6.2 times larger: ingest grows 8.3 times,
open 9.1 times, query 14.6 times and assemble 1.9 times. Query cost is a
linear BM25 scan over every passage. There is no inverted index yet, so this
is the super-linear risk DESIGN §7 asked the scale run to expose. Assemble
grows less because its verified reads are bounded by `max_candidates`.

The generated bodies are random alphanumerics with the needle marker
`VERIFY-20260829-NNNN` glued into them, so the tokenizer sees `…xVERIFY`, a
shared `20260829`, and `0003…`. Only the shared seed token matches. Each
context therefore holds the same 8 marker passages, so every needle is
present, but in an order set by BM25 length normalisation rather than by the
query. The partial queries (the marker's second half, `60829-0003`) share no
whole token with the bodies, so lexical returns nothing. qzt's trigram QZI
search would find them; memory-pager's word tokenizer cannot. This shows the
limits of whole-token BM25 on id-like substrings; it is not a budget failure.

## Where we win, where we lose, and why

**Win: bounded request with a verified needle.** Every assembled context stays
within `--context-chars`. This holds for 72 out of 72 query × ranker × set
combinations on LogHub.

`assemble` counts the rendered context with the same `chars` counter and
refuses to exceed the budget. The eval re-counts the render independently and
re-verifies every snippet against the container.

The needle arrives byte-exact inside the request itself:

- lexical and hybrid: 8/8;
- semantic: 7/8.

**Win: the needle sits early in the request.** For lexical the snippet that
carries it ends within the first 1,930 chars in every case, and within
428.5 chars at the median. For hybrid the maximum is 6,717 chars. These positions describe the measured 24,000-char runs.
Only an actual rerun at a different budget establishes recall there.

**Win: integrity and catalog.**

- Every body is restored byte-exactly through qzt's verified reads.
- Every restored body matches the source SHA-256.
- All 8 ids are listed and nothing extra.

This matches OneComp's "every body exact" and adds per-snippet verification.

**Lose: request size per question.** OneComp's 6,392 chars is a single
compacted request that stands in for all 8 bodies; it gets needles back from
its archive with separate recall calls. memory-pager fills the budget per
question: about 23.9k chars, roughly 3.7 times larger. Our request carries
evidence, not a summary, and the assembler always fills the budget up to
`max_candidates`. It has no stop rule such as "stop after the top hit".

**Lose: ingest latency.**

- Lexical ingest takes 64.8–77.5 ms against OneComp's ~10 ms compaction. It
  compresses, verifies and indexes every byte, while OneComp writes a summary.
- ruri ingest takes ~16–18 minutes. It embeds 5,214 passages with a 130M
  model on CPU (candle, no Accelerate feature).

This is the largest cost in the run. It is also why semantic store open and
query are 4–10 times slower than lexical. The 62.8 MB JSON index holds every
vector, and each query is embedded at query time.

**Lose: assemble is ~110 ms, against a ~7 ms query.** Assembly re-ranks, then
proves each candidate. Up to 64 candidates go through `read_range_verified`,
and each touched document goes through `read_document_verified`; at
3.5 ms per 260 KB body, that is most of the time. This is the price of
"verified before it enters the prompt".

**Mixed: semantic-only retrieval is the weakest path on logs.**

- It misses the Hadoop needle in every set.
- It ranks exact needles deep: the median hit snippet ends ~11k chars into
  the context.
- Hybrid recovers all exact and paraphrased needles.

Lexical struggles with partial needles (4/8): once the digits are gone, what
remains ("INFO", class names) repeats across thousands of near-identical log
lines. Semantic and hybrid do better there (6/8 and 7/8). The paraphrase set
is easy for lexical because the paraphrases keep the ids and IPs; that is a
property of these hand-written queries.

## Comparability caveats

- **OneComp published no corpus SHA-256.** "Matches theirs" here means:
  - the corpus qzt #353 pinned (loghub `dd61d09`) and checked file by file and
    needle by needle against the Python reference;
  - the published total of 2,079,045 chars;
  - the same 8 ids in path order, seed 20260829 and `--context-chars 24000`.

  The gate in `src/bin/memory-pager-eval/report.rs` checks all of these. Any
  difference removes the OneComp column and lists the reasons (unit-tested).
- **Request chars measure different requests.**
  - OneComp's request covers 8 observations, and its needles come from the
    archive.
  - Ours covers one question; the needle must be inside the request.
  - Our figure is `used_tokens` with the `chars` counter, as DESIGN §7
    specifies, so it excludes the query and any system prompt.
  - The 8 exact queries add 1,002 chars in total (≤ 208 each). With them, the
    largest exact request is 24,133 chars, still below 24,200.
- **Latency is comparable only in kind.** OneComp's ~10 ms is compaction plus
  dispatch. Our ingest packs, verifies, segments, indexes and (for ruri)
  embeds. OneComp published no query or assemble latency.
- **Cold and warm mean the following:**
  - Cold: each query runs on a freshly opened store. Opening hashes the whole
    `.qzt` and parses the index, and that time is reported separately. The OS
    page cache is not dropped.
  - Warm: one open store, one unrecorded warm-up pass, then 5 recorded passes.
  - Warm contexts must equal the cold ones. The recorded runs checked only
    that the rendered char count matched. This head also compares the
    rendered text and the evidence refs, in order.
- **Percentiles** follow the reference: p50 is `statistics.median`, and p95 is
  its `_percentile` (nearest rank with round-half-even). With 8 queries, the
  cold p95 is the maximum.
- **The 72 quality checks are deterministic. Timings are single runs.** The
  ORIGAMI R24 guard file was absent at every check the recorded runs made:
  at the start of each cold ingest, each model load and each query set.
  Those runs did not check again before warm ingest repeats or the restore
  pass, and would have treated a guard path that could not be checked as
  absent (the path used was a plain missing file). This head checks before
  those phases too and stops on any error other than "not found". The
  machine was not otherwise idle: the 1 / 5 / 15-min load average was
  5.78 / 5.38 / 5.37 before the LogHub run and 4.30 / 7.43 / 8.55 after.
- **Recall is strict.** A needle counts only when the needle line appears
  byte-exactly in a snippet from its own observation. Passages are capped at
  480 bytes and split at line boundaries. A longer single line would be split
  and could never match; no LogHub needle is that long.

## Machine and build

- Apple M4, 10 logical CPUs, 32 GiB RAM, macOS 27.0 (aarch64).
- rustc 1.96.0. `cargo build --release --locked` (default `release` profile;
  `Cargo.toml` sets no `[profile]` overrides). Default features (`candle`), no `accelerate`.
- `RAYON_NUM_THREADS` unset: candle uses its default thread pool. Measurement
  itself is single-threaded.
- memory-pager at this PR; qzt `169e21ae77070f8f0f3b382137794e1ee826cb76`;
  ruri-v3-130m at the revision pinned in `src/embed/registry.rs`.

## Reproduce

```sh
# 1. Pinned, hash-checked LogHub corpus (qzt #353's script, unchanged).
git clone https://github.com/albert-einshutoin/qzt && git -C qzt checkout 169e21ae77070f8f0f3b382137794e1ee826cb76
qzt/examples/onecomp-comparable/fetch-loghub.sh "$CORPUS"
# 2. Model files (pinned by SHA-256).
scripts/fetch-model.sh ruri-v3-130m "$MODELS"
# 3. Build and run.
cargo build --release --locked --bin memory-pager-eval
target/release/memory-pager-eval onecomp --output-dir "$OUT/loghub" \
  --corpus "$CORPUS" --seed 20260829 --context-chars 24000 \
  --embedder ruri-v3-130m --models-dir "$MODELS" \
  --paraphrases eval/onecomp/paraphrases.tsv
target/release/memory-pager-eval onecomp --output-dir "$OUT/scale-lexical" \
  --observations 8 --body-chars 1600000 --context-chars 32000
target/release/memory-pager-eval onecomp --output-dir "$OUT/scale-ruri" \
  --observations 8 --body-chars 1600000 --context-chars 32000 \
  --embedder ruri-v3-130m --models-dir "$MODELS" --ingest-repeats 0
```

Add `--wait-while-exists FILE` to pause at the start of each timed phase
(each ingest, model load, restore pass and query set) while another timing
job runs. Only a missing file counts as absent; any other error checking it
stops the run. Each run writes `result.json` (ids, lengths, hashes and
figures including relative document ids and the corpus label, without body text) and `report.md`. It removes its stores.
`cargo test` runs the same pipeline on small generated and fixture corpora
with the model-free `hash-ngram-v1` embedder.

## Historical proposals for qzt

The following proposals were written for the older pin. The current build
uses the shared `qzt-onecomp-conditions` package and verified range batching.
The additional document checksum and slice checks remain in force.

1. **A reusable home for the OneComp-comparable inputs.** The corpus loader,
   CPython-compatible MT19937 and needle sampler are example code in qzt.
   memory-pager had to copy them, so each copy can drift from the other. A
   small published crate or a `qzt::bench` module behind a feature would let
   both repositories share one verified implementation.
2. **Percentile rounding.** qzt's `examples/onecomp-comparable` p95 uses
   Rust's `round` (half away from zero). The reference uses Python's `round`
   (half to even). They differ when `(n - 1) * 0.95` is an even
   integer plus .5: for n = 31 the index 28.5 rounds to 28 against 29
   (n = 11 gives 9.5, which both round to 10). memory-pager uses half-to-even.
3. **Verified range reads without whole-document hashing.** memory-pager
   proves a snippet with `read_range_verified` plus `read_document_verified`.
   The second call decodes and hashes the whole document, and that dominates
   assemble time. A chunk-level proof that ties a range to the document
   checksum would cut it. This is a design question for qzt, not a defect.
