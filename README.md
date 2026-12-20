# memory-pager

Memory Pager: retrieval and bounded LLM context assembly over evidence stored
losslessly in [QZT](https://github.com/albert-einshutoin/qzt) containers.
Memory Pager uses QZT; QZT does not depend on Memory Pager.

Status: early skeleton. Hybrid retrieval: BM25 plus local Japanese-capable
embeddings (default `cl-nagoya/ruri-v3-130m`, run in-process with `candle`;
swappable). No network at run time. Design and open decisions:
[docs/DESIGN.md](docs/DESIGN.md); model choice:
[docs/embedding-candidates.md](docs/embedding-candidates.md).

```sh
# Model files are fetched once, by you, at a pinned revision (~510 MiB).
scripts/fetch-model.sh ruri-v3-130m ~/.cache/memory-pager/models
export MEMORY_PAGER_MODELS=~/.cache/memory-pager/models

cargo run --release -- --store /tmp/mp ingest tests/fixtures/corpus
cargo run --release -- --store /tmp/mp query "disk full"
cargo run --release -- --store /tmp/mp context "ディスクの空きがない" --budget-tokens 600

# Switch models: set the embedder, then rebuild the index from the .qzt.
MEMORY_PAGER_EMBEDDER=ruri-v3-30m cargo run --release -- --store /tmp/mp reindex

# Lexical only, no model files:
cargo run -- --store /tmp/mp-lex ingest tests/fixtures/corpus --embedder none
cargo test
```

### macOS on Apple Silicon: build with Accelerate

On macOS arm64, build the CLI and the evaluator with `--features accelerate`.
It runs the same model on Apple's Accelerate BLAS instead of candle's generic
CPU path. The model, revision, prefixes, pooling, batching rules and the
refusal to truncate a passage are the same in both builds. On an Apple M4
it cut cold ruri-v3-130m ingest from 16.3 s to 6.5 s (median of 3 paired
runs, 80 passages) with identical ranks and recall. `tests/models.rs`
passes with it.

```sh
cargo build --release --locked --features accelerate --bins
otool -L target/release/memory-pager | grep Accelerate.framework  # prints a line if linked
# ingest needs a new or empty store directory: an existing store fails with
# "is not empty". Model files come from MEMORY_PAGER_MODELS, as above.
STORE="$PWD/target/stores/accelerate-$(date +%s)"
target/release/memory-pager --store "$STORE" ingest tests/fixtures/corpus
```

Leave the feature off for the portable build (Linux, Intel Macs, CI); it is
still the default.

To compare the two builds on your machine, build each into its own target
directory and run each binary by its path. The evaluator takes the model
directory as `--models-dir`, the same directory `MEMORY_PAGER_MODELS` names.
Every run needs a new output directory (the time stamp gives one). This runs
one pair; repeat it three times, swapping which build goes first, with the
same `RAYON_NUM_THREADS`:

```sh
PORTABLE="$PWD/target/portable" ACCEL="$PWD/target/accelerate"
MODELS="$MEMORY_PAGER_MODELS"
CARGO_TARGET_DIR="$PORTABLE" cargo build --release --locked --bin memory-pager-eval
CARGO_TARGET_DIR="$ACCEL" cargo build --release --locked --bin memory-pager-eval --features accelerate
ARGS=(onecomp --observations 8 --body-chars 3200 --seed 20260829
  --context-chars 24000 --max-candidates 64 --embedder ruri-v3-130m
  --models-dir "$MODELS" --ingest-repeats 0 --warm-rounds 1)
SHOW='[.environment.features, (.paths[] | select(.path == "ruri-v3-130m")
  | {passages, cold_ms: .ingest_ms.cold, model_load_ms})]'
OUT="$PWD/target/bench/portable-$(date +%s)"
"$PORTABLE/release/memory-pager-eval" "${ARGS[@]}" --output-dir "$OUT"
jq -c "$SHOW" "$OUT/result.json"
OUT="$PWD/target/bench/accelerate-$(date +%s)"
"$ACCEL/release/memory-pager-eval" "${ARGS[@]}" --output-dir "$OUT"
jq -c "$SHOW" "$OUT/result.json"
```

Each run writes `result.json` and `report.md` to its `$OUT`. Check
`environment.features` before comparing timings: `["candle"]` for the
portable build, `["candle","accelerate"]` for the Accelerate one (`report.md`
repeats it). Compare the ruri path's `ingest_ms.cold`; model load is
`model_load_ms`, reported separately. The passage count, per-query ranks and
recall should not change between builds.

Every snippet in a context is read back from the `.qzt` through
`read_range_verified` and `read_document_verified`, and the rendered context
never exceeds the token budget.

For a single passage, add `--stop-on-verbatim` to `memory-pager context` or
`memory-pager-eval onecomp`. The library equivalent is `assemble_with_policy`
with `AssemblyPolicy { stop_on_verbatim: true }`. The first verified body
containing the entire non-empty query byte-for-byte ends selection only if
the full rendered prefix fits. Earlier snippets stay in the context. A shared
phrase can stop at another source, so keep the default for multiple sources.
The opt-in CLI reports `stop_reason` and `verifications` in JSON (or on
stderr for text). Evaluator `per_query` rows record both for either policy.
Counts include oversized candidates and exclude independent re-verification.

Tokens are counted by a pluggable `TokenCounter`. The default, `utf8-bytes`,
counts one token per UTF-8 byte. That is an upper bound only for byte-level
tokenizers whose pre-processing adds no bytes and that add no special tokens
(GPT-2 with `add_prefix_space`, for example, makes `"\n"` two tokens).
`--token-counter chars` matches OneComp's "request chars". Model tokenizers
are planned (see the design doc).

Evaluation under OneComp formal-v1 conditions (DESIGN §7), with measured
results and repro commands:
[docs/eval/onecomp-formal-v1.md](docs/eval/onecomp-formal-v1.md).
