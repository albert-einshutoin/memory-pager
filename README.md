# memory-pager

Memory Pager: retrieval and bounded LLM context assembly over evidence stored
losslessly in [QZT](https://github.com/albert-einshutoin/qzt) containers.
Memory Pager uses QZT; QZT does not depend on Memory Pager.

Status: early skeleton. Lexical (BM25) retrieval only, no embeddings, no
network. Design and open decisions: [docs/DESIGN.md](docs/DESIGN.md).

```sh
cargo run -- --store /tmp/mp ingest tests/fixtures/corpus
cargo run -- --store /tmp/mp query "disk full"
cargo run -- --store /tmp/mp context "disk full log archives" --budget-chars 600
cargo test
```

Every snippet in a context is read back from the `.qzt` through
`read_range_verified` and `read_document_verified`, and the rendered context
never exceeds the char budget.
