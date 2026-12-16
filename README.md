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
