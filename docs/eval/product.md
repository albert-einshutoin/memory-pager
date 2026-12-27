# Memory Pager local preview · retrieval checks

This record measures retrieval, original-byte verification and context
selection. No generative answer model was used. Treat the small fixtures as
development cases. The ranking rules were adjusted while inspecting them.
A new domain needs a separate held-out evaluation.

## Japanese retrieval

The 40 paraphrases in `eval/ja/queries.tsv` each have one target document.
Each of the 40 documents is a single passage. The same ruri-v3-130m store
served semantic and hybrid lookups.

| Path | R@1 | R@3 | R@5 | MRR@10 |
| --- | ---: | ---: | ---: | ---: |
| Lexical | 0.275 | 0.450 | 0.550 | 0.389 |
| Semantic | 0.950 | 1.000 | 1.000 | 0.975 |
| Hybrid | 0.975 | 1.000 | 1.000 | 0.988 |
| Filtered hybrid lookup | 0.975 | 1.000 | 1.000 | 0.988 |

The first unweighted fusion of the CJK pair postings achieved 22/40 at
rank one. Favoring semantic order in Japanese with a small lexical
tie-break raised this to 39/40. One query separates the latter result
from the semantic baseline. These runs do not establish a general advantage.

On `tests/fixtures/corpus`, the unrelated contract-penalty question returned
no supported hit. Queries about disk space and cache lag retrieved the
corresponding Japanese passages. A real-model regression test checks both,
overlong input rejection and a separately recounted tokenizer budget.

## Decision evidence

The seven fictional records under QZT’s
`examples/decision-evidence/fixture/records` are the entire search corpus.
The example passes only `question` into retrieval. It uses the expected ids
afterward. It does not index the answer key, summaries or search hints.

| Budget in UTF-8 bytes | Questions with every target document | Two-source question | No-answer cases with zero hits |
| ---: | ---: | ---: | ---: |
| 600 | 6/6 | 2/2 | 0/2 |
| 2,000 | 6/6 | 2/2 | 0/2 |
| 8,000 | 6/6 | 2/2 | 0/2 |

For q5 the full second document initially failed to fit at 600 bytes.
The final assembly includes the first passage and a reverified excerpt
from the second source in 551 bytes. This checks source coverage. A short
excerpt can omit qualifications, so consult `excerpt_of` when necessary.

q7 and q8 ask about facts the record cannot establish. Both retrieve
passages explicitly discussing missing evidence. Both first hits carry the
`possible_record_gap` advisory at all three budgets. A consumer must preserve
the **unknown** answer. Interpreting any returned passage as confirmation
would fail both cases. These flags are phrase checks with false positives
and false negatives, and do not replace reading the evidence.

## LogHub

Eight logs from the pinned `dd61d09` fixture, seed 20260829, 64 candidates.
SHA-256 of NUL-separated bodies was
`898e9aaf2383e8798f1f426eb806615151f25da0fe9ad2ed063b4221dac39ba5`.
A hit requires the original needle in the rendered body from the target
observation. The table counts hits out of eight. Budgets use Unicode scalars
of rendered evidence including headers. Each budget was run separately.

| Selection | Budget | Exact | Digit-stripped | Hand paraphrase |
| --- | ---: | ---: | ---: | ---: |
| Lexical focused | 600 | 8 | 0 | 7 |
| Lexical focused | 2,000 | 8 | 0 | 8 |
| Lexical focused | 8,000 | 8 | 0 | 8 |
| Lexical focused | 24,000 | 8 | 0 | 8 |
| Lexical all | 24,000 | 8 | 4 | 8 |
| Hybrid focused, ruri-v3-130m | 2,000 | 8 | 0 | 8 |

The hybrid row was measured during implementation before adding the
ambiguity diagnostic and secondary-source excerpt. The final lexical
sweep includes both. All eight digit-stripped queries were flagged
`ambiguous` at all four focused lexical budgets. Removing digit-bearing
fields leaves 20 to 369 lines per target file with the same remaining words.
The three-body cap reduces coverage for such investigations. Add identifying
fields or choose `--selection all`. Changing a status does not count as a hit.

At 2,000 chars the hybrid exact hits were all rank one. The median context
was 428.5 chars. Hand paraphrases had seven first-place hits, with snippet
precision 0.375 across returned bodies. The hybrid index plus catalog took
11,411,450 bytes, the lexical one 732,692 bytes. The measured cold hybrid
ingest took about 388 seconds on this Apple Silicon run. The single warm
pass and simultaneous local work make timing indicative only. This is not a
controlled comparison with a hosted system or with the historical study.

## Identifier fragments (issue #9)

These lexical runs compare tokenizer `unicode-cjk-pairs-id-v2` at
`8ba38d4` with `unicode-cjk-pairs-id-v3`. Both use the v3 store format.
The earlier tables on this page predate the tokenizer change. Corpus
digests, query sets and settings matched between runs. Index bytes include
the catalog. All snippets reverified, all contexts fit, and every original
was reconstructed and checksum-verified. No query returned an empty context.

| Corpus and query set | Target found, both | Rank 1, both | Median chars to hit, both | Warm query p95 ms, v2 → v3 | Warm assembly p95 ms, v2 → v3 |
| --- | ---: | ---: | ---: | ---: | ---: |
| Scale exact | 8/8 | 8/8 | 437 | 30.29 → 4.15 | 30.73 → 4.12 |
| Scale partial | 8/8 | 8/8 | 437 | 30.29 → 4.17 | 30.27 → 4.12 |
| LogHub exact | 8/8 | 8/8 | 428.5 | 1.46 → 1.53 | 1.45 → 1.54 |
| LogHub digit-stripped | 4/8 | 0/8 | 7,730 | 2.07 → 2.26 | 2.09 → 2.24 |
| LogHub paraphrase | 8/8 | 7/8 | 428.5 | 2.68 → 2.86 | 2.70 → 2.86 |

| Corpus | Index bytes, v2 → v3 | Cold ingest ms, v2 → v3 | Warm ingest p50 ms, v2 → v3 |
| --- | ---: | ---: | ---: |
| Scale | 12,720,535 → 12,721,488 | 1,037.76 → 1,140.40 | 1,016.74 → 1,114.45 |
| LogHub | 732,692 → 1,049,324 | 146.67 → 230.31 | 147.20 → 228.34 |

The numeric index already recovered all scale markers. For the first
observation it verified eight passages per query, dropping to one with
the new index. The other seven needed one on both versions. With a
second seed (20260304, eight observations of 12,000 characters each),
both v3 query sets recovered all eight targets at rank one.

LogHub digit-stripped ranks stayed at miss, 19, 17, miss, 18, miss, miss,
10 in observation order. The first paraphrase hit at rank two, all others
at rank one. Storing punctuation and letters increased LogHub index bytes
by 43%. The fixed fixtures and local timings do not establish a general
latency improvement. A separate regression places 80 wrong-separator
passages before a true match. Only the true match requires verification.
If the grams occur out of order a candidate still costs a verification
and can exhaust the window, reported by `candidates_capped`.

## Compact passage records (issue #10)

The baseline is `5919258`, which already stores vectors as binary f32
values. Both builds use the same tokenizer, v3 catalog, QZT revision,
release profile and Apple Accelerate features. The new `MPG1` payload
replaces compressed JSON passage records with compressed binary records.
The numbers below compare the baseline with this change on one Apple
Silicon machine. Each cell lists the baseline followed by the new result.

| Input | Index plus catalog (bytes) | First ingest (ms) | Fresh open p50 (ms) | Fresh open p95 (ms) | Max RSS (MiB) |
| --- | ---: | ---: | ---: | ---: | ---: |
| Scale, 40,097 passages | 12,721,488 → 12,231,744 | 1,093.29 → 904.44 | 226.15 → 90.51 | 226.56 → 94.94 | 1,192.7 → 1,179.9 |
| LogHub, 5,214 passages | 1,049,324 → 1,034,942 | 212.95 → 190.71 | 46.20 → 15.78 | 46.40 → 17.25 | 132.4 → 131.1 |
| ruri-v3-130m, 80 passages | 192,493 → 191,402 | 6,681.49 → 6,596.26 | 0.77 → 0.52 | 0.81 → 0.60 | 1,794.6 → 1,795.4 |

Open timings use the eight exact queries on each store, lexical for scale
and LogHub and hybrid for ruri. Each open parses a fresh store with the OS
page cache left intact. Max RSS covers the entire evaluation process,
including the lexical path and model load in the ruri run. The separate
macOS peak memory footprint metric increased from 78.2 to 89.1 MiB for
LogHub. Memory savings are workload-dependent. The small embedded run
does not establish the cost of a full embedded scale run.

Every recorded per-query outcome, including rank, matched the baseline.
The catalog listed all eight observations, every body reconstructed
exactly, all checksums matched and all returned snippets reverified
within budget. A separate CLI comparison used two layers, the fixture
corpus and an added document with identifiers, Unicode and repeated terms.
Reindexing preserved the QZT files, ordered evidence references and scores
in 35 lookups across lexical-only, hash and ruri-v3-130m stores.

## Partial log messages

Compared with `ac10cbb` on the same LogHub files, seed 20260829, 64
candidates. A hit still requires the exact original line from the target
file in the rendered context. Matching only the remembered fields does
not count. The earlier LogHub tables record historical builds.

| Ranking and selection | Character budget | Exact | Digit-stripped | Paraphrase |
| --- | ---: | ---: | ---: | ---: |
| Lexical, all | 24,000 | 8 → 8 | 4 → 6 | 8 → 8 |
| Hybrid with hash-ngram-v1, all | 24,000 | 8 → 8 | 4 → 6 | 8 → 8 |
| Lexical, focused | 2,000 | 8 → 8 | 0 → 0 | 8 → 8 |

Lexical partial ranks with `all` changed from miss, 19, 17, miss, 18, miss,
miss, 10 to miss, 37, 17, 44, 8, miss, 12, 19. Snippet precision changed
from 4/411 to 6/414. The median characters through a hit increased from
7,730 to 8,083. All eight queries remained ambiguous. With only three
focused passages, a matching log message still did not identify the
particular event. Include the timestamp or ID when available.

On eight more seeds (integers 20260830 through 20260837), lexical `all`
recovered 35/64 partial targets versus 33/64, with 8 gains and 6 losses.
Rank-one hits increased from 3 to 6. Only 44 partial query strings were
distinct. Exact recall stayed at 63/64. The same corpus and recurring
templates limit what these numbers say about other logs.

All snippets reverified and fit the configured budgets. The scale exact
and identifier-fragment checks both retained 8/8 at rank one. The LogHub
lexical index and catalog stayed at 1,034,942 bytes. Cold ingest was
224.84 → 221.37 ms. Warm partial query and assembly p95 were
2.24 → 2.39 ms and 2.35 → 2.40 ms respectively on this local run.

Use the release build and `measure_lexical` commands below on both revisions.
For the hybrid control, add `--embedder hash-ngram-v1` to the LogHub command
and use zero ingest repeats and one warm round. For the additional seeds,
use those same repeat counts, omit the embedder and seed-specific paraphrase
file, and use a fresh output directory for each seed.

## Large single-file archives

See the [pre.9 streaming archive benchmark](archive.md) for the separate
literal search and byte-range path. The historical document retrieval
measurements above used pre.8.

## Reproduce

Use a fresh output directory and non-sensitive inputs. Run from the
Memory Pager checkout. Set `QZT` to a separate checkout at `7cb56b0`,
`CORPUS` to the pinned LogHub directory, and `MEMORY_PAGER_MODELS` to
the local model directory described in the [README](../../README.md).
Omit `--features accelerate` on a portable CPU build.

```sh
cargo build --locked --release --features accelerate --bins --examples
target/release/examples/ja_eval ruri-v3-130m
target/release/examples/decision_eval "$QZT/examples/decision-evidence/fixture" ruri-v3-130m
out=$(mktemp -d)
for budget in 600 2000 8000 24000; do
  target/release/memory-pager-eval onecomp --corpus "$CORPUS" \
    --paraphrases eval/onecomp/paraphrases.tsv --seed 20260829 \
    --selection focused --context-chars "$budget" --max-candidates 64 \
    --output-dir "$out/lex-$budget" --ingest-repeats 0 --warm-rounds 1
done
target/release/memory-pager-eval onecomp --corpus "$CORPUS" \
  --paraphrases eval/onecomp/paraphrases.tsv --selection all \
  --context-chars 24000 --output-dir "$out/all" --ingest-repeats 0 --warm-rounds 1
target/release/memory-pager-eval onecomp --corpus "$CORPUS" \
  --paraphrases eval/onecomp/paraphrases.tsv --selection focused \
  --context-chars 2000 --embedder ruri-v3-130m --output-dir "$out/hybrid" \
  --ingest-repeats 0 --warm-rounds 1
```

For the identifier comparison use the same release build and pinned corpus
on each revision. Run the following separately in each checkout.

```sh
out=$(mktemp -d)
measure_lexical() {
  target/release/memory-pager-eval onecomp --selection all --max-candidates 64 \
    --ingest-repeats 2 --warm-rounds 5 "$@"
}
measure_lexical --output-dir "$out/scale" --observations 8 --body-chars 1600000 \
  --seed 20260829 --context-chars 32000
measure_lexical --output-dir "$out/loghub" --corpus "$CORPUS" \
  --paraphrases eval/onecomp/paraphrases.tsv --seed 20260829 --context-chars 24000
measure_lexical --output-dir "$out/small" --observations 8 --body-chars 12000 \
  --seed 20260304 --context-chars 32000
```

For the compact index comparison, run the scale and LogHub cases above
on each revision and add the following small model case. On macOS, prefix
each evaluation binary invocation with `/usr/bin/time -l` for peak memory.

```sh
target/release/memory-pager-eval onecomp --output-dir "$out/model" \
  --observations 8 --body-chars 3200 --seed 20260829 --context-chars 24000 \
  --max-candidates 64 --embedder ruri-v3-130m --models-dir "$MEMORY_PAGER_MODELS" \
  --ingest-repeats 0 --warm-rounds 1
```

`result.json` contains per-query ranks, status, counts and relative ids.
`request_chars` is the measured render length. `chars_to_needle` is the
prefix through the hit snippet in that run. Neither field measures a complete
LLM request or a minimum sufficient budget. See the
[historical comparison](onecomp-formal-v1.md) for the old v2 implementation.
