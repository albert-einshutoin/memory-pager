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
target/release/memory-pager --store /tmp/mp ingest tests/fixtures/corpus
otool -L target/release/memory-pager | grep Accelerate.framework  # linked?
```

The evaluator records the build in `result.json` as `environment.features`
(`["candle","accelerate"]` here, `["candle"]` for the portable build), and
`report.md` repeats it. Check it before comparing timings:

```sh
jq -c .environment.features "$OUT/result.json"
```

Leave the feature off for the portable build (Linux, Intel Macs, CI); it is
still the default. To compare the two builds on your machine, build each into
its own target directory, then alternate them over three paired trials with
fresh output directories and the same `RAYON_NUM_THREADS`:

```sh
cargo build --release --locked --bin memory-pager-eval                         # CARGO_TARGET_DIR=$PORTABLE
cargo build --release --locked --bin memory-pager-eval --features accelerate   # CARGO_TARGET_DIR=$ACCEL
memory-pager-eval onecomp --output-dir "$OUT" --observations 8 --body-chars 3200 \
  --seed 20260829 --context-chars 24000 --max-candidates 64 \
  --embedder ruri-v3-130m --models-dir "$MODELS" --ingest-repeats 0 --warm-rounds 1
```

Compare the ruri path's `ingest_ms.cold` (model load is `model_load_ms`,
reported separately). The passage count, per-query ranks and recall should
not change between builds.

Every snippet in a context is read back from the `.qzt` through
`read_range_verified` and `read_document_verified`, and the rendered context
never exceeds the token budget.

Tokens are counted by a pluggable `TokenCounter`. The default, `utf8-bytes`,
counts one token per UTF-8 byte. That is an upper bound only for byte-level
tokenizers whose pre-processing adds no bytes and that add no special tokens
(GPT-2 with `add_prefix_space`, for example, makes `"\n"` two tokens).
`--token-counter chars` matches OneComp's "request chars". Model tokenizers
are planned (see the design doc).

Evaluation under OneComp formal-v1 conditions (DESIGN §7), with measured
results and repro commands:
[docs/eval/onecomp-formal-v1.md](docs/eval/onecomp-formal-v1.md).
