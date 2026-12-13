# memory-pager

Memory Pager: retrieval and bounded LLM context assembly over evidence stored
losslessly in [QZT](https://github.com/albert-einshutoin/qzt) containers.
Memory Pager uses QZT; QZT does not depend on Memory Pager.

Status: early skeleton. Lexical (BM25) retrieval only, no embeddings, no
network. Design and open decisions: [docs/DESIGN.md](docs/DESIGN.md).

```sh
cargo run -- --store /tmp/mp ingest tests/fixtures/corpus
cargo run -- --store /tmp/mp query "disk full"
cargo run -- --store /tmp/mp context "disk full log archives" --budget-tokens 600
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
