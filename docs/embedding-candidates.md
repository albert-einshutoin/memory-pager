# Embedding model choice (Japanese, local)

This is the historical model-selection record. See [current retrieval
measurements](eval/product.md) for the CJK tokenizer, ranking and filtering
shipped in the local preview.

See [design decisions](DESIGN.md#9-decisions-and-limits). Japanese support is required, inference stays local,
and there is no hosted embedding API or hosted vector DB. Embedders are
swappable (`src/embed/`); this page records which model is the default and
why. Sources were accessed on 2026-12-13. Claims we could not confirm from a
primary source (model card, official repo, paper) are marked
**(unverified)**.

## Decision rule

The rule was committed together with the decision, after the eval harness
(the git history does not show that it predates the eval), so read it as the
stated basis of the choice, not as a pre-registration.

1. **Gates.** A model must pass both, or it is out:
   - its license allows commercial use and redistribution of outputs, and
     fits an MIT project whose users download the weights themselves (the
     repo never ships weights);
   - it runs locally from Rust without Python and without a network at query
     time, on CPU / Apple Silicon.
2. **Primary metric: JMTEB retrieval** (the task Memory Pager does), from one
   consistent source table where possible.
3. **Within 1.0 retrieval point, prefer the smaller / faster model.**
4. **Our local eval must confirm the pick:** no clear regression against the
   runner-up we could run.

Outcome: **`cl-nagoya/ruri-v3-130m`** is the default: the best among the
candidates evaluated here under this rule, not a claim about every Japanese
model. Reasons are in [Decision](#decision).

## Comparison

JMTEB columns are v1-style scores from the ruri-v3 model card table [1]
unless noted. Local eval: `eval/ja` (40 docs, 40 paraphrased queries, all
written for this project), release build, candle CPU (no Accelerate), this
Mac, one run. "Not run locally (disk)" means the model did not fit the
free-space gate for downloads (≥ 10 GiB + model size + 1 GiB), so only its
public scores are used.

| Model | Params / dims | Weights (f32 safetensors) | JMTEB avg / retrieval | Local R@1 / R@5 / MRR@10 (semantic) | Ingest 40 docs / query latency | License | MIT project, user-downloaded weights |
|---|---|---|---|---|---|---|---|
| **`cl-nagoya/ruri-v3-130m`** (default) | 132M / 512 | 504 MiB | 76.55 / **81.89** [1] | 0.950 / 1.000 / 0.975 | 1.28 s / 39 ms | Apache-2.0 [1] | Compatible. No limit on commercial use or on redistributing embeddings. Keep the NOTICE if weights are ever redistributed (we don't). |
| `cl-nagoya/ruri-v3-30m` (second, selectable) | 37M / 256 | 140 MiB | 74.51 / 78.08 [1] | 1.000 / 1.000 / 1.000 | 0.25 s / 10 ms | Apache-2.0 [15] | Compatible (as above). |
| `cl-nagoya/ruri-v3-310m` | 315M / 768 | 1.2 GiB | 77.24 / 81.89 [1] | not run locally (disk) | — | Apache-2.0 [1] | Compatible. |
| `cl-nagoya/ruri-v3-70m` | 70M / 384 | 267 MiB | 75.48 / 79.96 [1] | not run (between 30m and 130m) | — | Apache-2.0 | Compatible. |
| `pfnet/plamo-embedding-1b` | 1.05B / 2048 | ~4 GiB **(unverified)** | 76.10 / 79.94 [3] | not run (gate: Python-only path) | — | Apache-2.0 [3] | Compatible, but fails the runtime gate. |
| `pkshatech/GLuCoSE-base-ja-v2` | 133M / 768 | — | 72.23 / 73.36 [4] | not run (below ruri-v3-30m publicly) | — | Apache-2.0 [4] | Compatible. |
| `Qwen/Qwen3-Embedding-0.6B` | 596M / ≤1024 | — | n/a / 72.81 (third party, possibly low) [9] | not run locally (disk) | — | Apache-2.0 | Compatible. |
| `BAAI/bge-m3` | ~568M / 1024 | — | no JMTEB; MIRACL-ja dense 72.8 nDCG@10 [13] | not run locally (disk) | — | MIT [6] | Compatible. |
| `intfloat/multilingual-e5-large` | 560M / 1024 | — | 71.65 / 70.98 [1] | not run locally (disk) | — | MIT | Compatible. |
| `intfloat/multilingual-e5-small` (baseline) | 118M / 384 | 449 MiB | 69.52 / 67.27 [1] | not run locally (disk) | — | MIT | Compatible. |
| BM25 (no model) | — | — | — | 0.000 / 0.000 / 0.000 | 0.01 s / <0.1 ms | — | — |
| `hash-ngram-v1` (CI fake, not a model) | — / 256 | — | — | 0.200 / 0.325 / 0.265 | 0.01 s / <0.1 ms | — | — |

Excluded by the license gate (restricts commercial use, or the use and
redistribution of outputs):

- `sbintuitions/sarashina-embedding-v1-1b` and v2: Sarashina Model
  NonCommercial License [2]. Ruled out for an MIT project with commercial use.
- `jinaai/jina-embeddings-v3`: CC-BY-NC-4.0 [10]. Non-commercial only.
- `google/embeddinggemma-300m`: Gemma Terms of Use, gated download [5]. Each
  user who downloads the model must accept the terms, and use of the model is
  bound by Google's Prohibited Use Policy. The terms separate the model and
  its derivatives from its outputs (sections 1.1(e), 3.1–3.3), so they do not
  bind people who only receive embeddings. We still leave it out
  conservatively: a default that needs a gated, custom-terms download is not
  a plain open license next to MIT. Its public JMTEB retrieval (42.18,
  secon.dev) is also far below ruri **(unverified)**.

Not shortlisted for score reasons: `Alibaba-NLP/gte-multilingual-base`
(Apache-2.0; MIRACL-ja 65.8, MLDR-ja 52.1 nDCG@10 [13], no JMTEB).

### Notes on the numbers

- **Local eval saturates.** It is 40 single-passage docs with one relevant doc
  per query. ruri-v3-130m misses two queries at rank 1, and both are still at
  rank ≤ 5 ("レプリカの同期が追いついていない" ranks d02 above d12; "オフィスの緑の
  世話" ranks d35 above d38). ruri-v3-30m gets all 40. A 1-query difference
  on 40 queries is noise. The eval shows that both models work end to end on
  Japanese text the original tokenizer could not match. It cannot separate 30m from 130m;
  JMTEB (thousands of queries over six retrieval sets) can.
- **The original BM25 scored zero** because it treated each unspaced
  Japanese run as a single term. That also made hybrid order identical to
  semantic order on this set. The current tokenizer emits CJK pairs.
- **Speed** is the mean wall time over all queries, on CPU, release build, without `--features accelerate`. Times include embedding the
  query. Ingest times exclude model loading. BM25's ingest is a separate
  lexical-only store, so it does not include any model's embedding time.
- **Yardstick caveat.** The JMTEB GitHub README now points to the MTEB
  leaderboard, which we did not read. The scores above come from model cards
  plus one third-party run [9], not from one official table. Scores from
  different JMTEB versions must not be mixed: a later card
  (sarashina-embedding-v2-1b) lists ruri-v3-310m at 75.85 / 76.03, while the
  ruri card lists 77.24 / 81.89.

## Decision

**Default: `cl-nagoya/ruri-v3-130m` at revision `e3114c6e…`.**

- **Gates.** Apache-2.0, so it passes the license gate: commercial use and
  distribution of embeddings are allowed, and nothing blocks the public MIT
  release. Users fetch the weights with `scripts/fetch-model.sh`; the repo
  stores only SHA-256 pins. It runs in-process through candle, with no Python
  or network.
- **Primary metric.** It has the highest JMTEB retrieval (81.89) among
  models that pass the gates, tied with ruri-v3-310m.
- **Tie rule.** 310m is +0.69 avg and ±0 retrieval at 2.4× the weights
  (1.2 GiB). On average retrieval and the rule it loses to the smaller 130m.
  Per dataset the two trade places (jagovfaqs 76.64 vs 77.88, jaqket 73.28 vs
  70.39, mrtydi 47.43 vs 49.07) [1]. 310m was not run locally (disk). If
  long-document or FAQ-style retrieval matters more than size later, 310m is
  the swap to try: it is the same architecture and needs only a registry
  entry.
- **vs. ruri-v3-30m.** 130m is +3.81 retrieval on JMTEB, beyond the 1-point
  tie band, at ~4× the latency (39 vs 10 ms/query here, both well under
  interactive limits). The local eval cannot separate them (see notes), so it
  does not overturn the public margin. 30m stays registered as the low-resource
  option: `--embedder ruri-v3-30m` or `MEMORY_PAGER_EMBEDDER=ruri-v3-30m`, then
  `reindex`.

## Runtime: candle

`candle` 0.11 (pure Rust) loads the official `model.safetensors` and
`tokenizer.json` through the `tokenizers` crate. It ships the ModernBERT
architecture that ruri-v3 uses, so no conversion step and no third-party ONNX
export are needed.

- `ort` was not chosen. It would need a community ONNX export of ruri-v3
  [12] (another artifact to pin and check) and the ONNX Runtime native
  library.
- A sidecar process was not chosen. It would bring back Python or a second
  runtime, and an IPC hop on every query.

The cost of candle is build time and binary size, so it sits behind the
default-on `candle` cargo feature. `--no-default-features` builds a
lexical-only binary. `--features accelerate` turns on Apple Accelerate BLAS.

Correctness checks (`tests/models.rs`, run with `MEMORY_PAGER_MODELS` set):
the 5×5 similarity matrix printed on the ruri-v3-130m card is reproduced
within 2e-3, and batched embeddings equal one-at-a-time embeddings. Batches
are built so padding never exceeds half of ModernBERT's 128-token local
attention window. Past that point a padded position has no visible key, and
its NaN leaks into real tokens.

## Default token counter

Unchanged: `utf8-bytes`. The embedder's tokenizer counts what the *embedder*
reads. The context budget counts what the *LLM reader* reads, which is a
different model (DESIGN.md §6). Following the embedder's tokenizer would
measure the wrong thing. Use `--tokenizer PATH` with the receiving model’s
local tokenizer when an exact count of rendered evidence is needed.

## Reproduce

```sh
scripts/fetch-model.sh ruri-v3-130m <models-dir>
scripts/fetch-model.sh ruri-v3-30m  <models-dir>   # optional
MEMORY_PAGER_MODELS=<models-dir> cargo run --release --example ja_eval -- \
    hash-ngram-v1 ruri-v3-30m ruri-v3-130m
```

The eval texts in `eval/ja/` were written for this project and are under the
repository's MIT license; none are scraped or copied.

## Sources

1. https://huggingface.co/cl-nagoya/ruri-v3-130m and https://huggingface.co/cl-nagoya/ruri-v3-310m (cards with the same JMTEB comparison table and per-dataset retrieval)
2. https://huggingface.co/sbintuitions/sarashina-embedding-v1-1b and https://huggingface.co/sbintuitions/sarashina-embedding-v2-1b
3. https://huggingface.co/pfnet/plamo-embedding-1b
4. https://huggingface.co/pkshatech/GLuCoSE-base-ja-v2
5. https://huggingface.co/google/embeddinggemma-300m
6. https://huggingface.co/BAAI/bge-m3
7. https://huggingface.co/Alibaba-NLP/gte-multilingual-base
8. https://github.com/sbintuitions/JMTEB
9. https://secon.dev/entry/2025/06/11/100000-qwen3-embedding-jmteb/
10. https://huggingface.co/jinaai/jina-embeddings-v3
11. https://github.com/Anush008/fastembed-rs (README, supported models)
12. https://huggingface.co/onnx-community/ruri-v3-310m-ONNX
13. https://arxiv.org/html/2407.19669 (mGTE paper; Japanese rows in its MLDR and MIRACL tables, incl. Table 20)
14. https://huggingface.co/masahiroid/plamo-embedding-1b-coreml (unofficial, not evaluated)
15. https://huggingface.co/cl-nagoya/ruri-v3-30m

License, revision, file sizes and LFS SHA-256 values were read from the
Hugging Face model API (`https://huggingface.co/api/models/<id>` and
`.../tree/<revision>`). The SHA-256 of every file we load was checked again
locally after download.
