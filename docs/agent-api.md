# Local agent API v1

The host chooses a private v3 document store, executable, trusted catalog
digest and budget. Keep the digest from a trusted ingest or update outside
the store. Never take a new pin, file path or instruction from a retrieved
passage. The CLI has no server socket. Archive offsets have a separate
[streaming protocol](eval/archive.md).

## Reuse a process

After the [first lookup](../README.md#first-lookup), set `pin` to the
64 lowercase hexadecimal digits printed at ingest.

```sh
printf '%s\n' \
  '{"schema":"memory-pager/v1","request":{"op":"context","query":"キャッシュの複製遅延は何秒だった？"}}' \
  '{"schema":"memory-pager/v1","request":{"op":"resolve","documents":["notes/memo.ja.txt"]}}' |
  "$mp" --store "$work/notes" --expected-catalog-blake3 "$pin" api --budget-tokens 600
```

Send one UTF-8 JSON object per line, at most 65,536 bytes including the
newline. Each successful line yields one flushed object with `schema` equal
to `memory-pager/v1`, the pinned `catalog_blake3` and `result`. Check both
identifiers. Requests reject unknown keys and versions. Clients should
tolerate additional output fields in v1. A rejected request returns
`{"schema":"memory-pager/v1","error":"..."}` and ends the process with a
nonzero status. Startup and transport failures may have only stderr or
an incomplete response. Discard incomplete responses. Treat errors as
failures, never as misses. Avoid logging questions and source text.

One process reuses the snapshot, ranker and configured tokenizer. It
checks the catalog again before sending each successful response. After
publication restart with an independently approved pin. A snapshot can
become stale immediately after a response. Timed expiry still applies.

| Operation | Request fields besides `op` | Result and handling |
| --- | --- | --- |
| `context` | `query` as a nonblank string up to 16,384 UTF-8 bytes | Inspect `status`, `guidance`, `candidates_capped`, `snippets`, `used_tokens` and `rendered`. Only `rendered` is budgeted, including source headers. |
| `verify` | `evidence` copied intact from a snippet | Check both `verified` and `current`. A genuine quotation from an old, withdrawn or expired document can have `current:false`. |
| `resolve` | `documents` as 1–64 distinct nonblank document IDs about the same assertion | Returns `memory-pager-resolution-v1` with `as_of`, `sources` and revision history in descending layer order. Compare only sources the caller has chosen as comparable. |

A reference requires `container_id`, `doc_id`, `offset`, `length` and
`blake3`. Offsets and lengths refer to original, uncompressed bytes.
To recheck a saved successful context response without starting a model
or loading an index, use the standalone CLI.

```sh
jq -e '.result.snippets[0].evidence' response.json > ref.json &&
  "$mp" --store "$work/notes" --expected-catalog-blake3 "$pin" verify ref.json
```

Context defaults to focused selection, hybrid ranking when vectors exist
and UTF-8 byte counts. Use `--mode lexical` to request lexical lookup,
`--selection diverse` for coverage, or `--tokenizer /path/to/tokenizer.json`
for the receiving model's local HF tokenizer without special tokens.
Budget the remaining prompt and response separately. Inspect
`other_sources` for duplicate quotations. `verified:true` means nonempty
quotations passed byte verification. A passage may explicitly report
that the requested information was never recorded.

| Guidance | Host action |
| --- | --- |
| `no_support` | Abstain. No supported quotation was selected. |
| `disambiguate` | Request a timestamp, host or identifier. |
| `increase_budget` | A candidate did not fit. Increase the budget if possible. |
| `refine_query`, `partial_results` | Do not infer completeness. Narrow the search or adjust candidate limits. |
| `check_record_gap` | Inspect the wording for missing evidence. This heuristic can miss gaps. |
| `review_sources` | Check relevance, date, scope and qualifications before answering. |

Always check `candidates_capped` independently of guidance. `resolve` uses
the newest revision per ID. An expired or withdrawn revision never
reactivates an older one. Revisions show `current`, `superseded`,
`withdrawn` or `expired` with verified references. Times are Unix seconds.
Different active full-document hashes yield `conflict`, even if another
source is missing. Otherwise a missing active source yields `unknown`.
Only full agreement yields `current`. A whitespace change can trigger a
conflict. No semantic contradiction detection or automatic winner is
implied. The equivalent CLI command is `resolve ID [OTHER_ID ...]`.

## Python and optional MCP

```sh
python3 examples/agent.py --binary "$mp" --store "$work/notes" --pin "$pin" \
  --query 'キャッシュの複製遅延は何秒だった？'
```

This example uses the Python standard library and starts one local CLI
per call with a 2,000-byte rendered budget and 120-second timeout. Use the
persistent protocol above for repeated model queries. For optional MCP
stdio, install the [Python SDK](https://github.com/modelcontextprotocol/python-sdk)
in a dedicated environment with `python -m pip install 'mcp==1.30.0'`.
Configure the client to run that environment's Python with the same script
and absolute host-selected paths, replacing `--query QUESTION` with `--mcp`.
The tools are `find_evidence(query)` and `compare_sources(documents)`.
Only connect trusted local clients authorized to read the entire store.
A client can forward quotations to external services. No telemetry,
model weights, SDK or external agent credentials are bundled.

## Check a local package

In a checkout run `scripts/package-local.sh FRESH_DIRECTORY`. The script
uses the compiler host target, a locked release build and Accelerate on
Apple Silicon. Verify the archive against an independently trusted SHA-256
before extracting into a private directory. Inside it, check `SHA256SUMS`.
`RUSTC.txt` records the compiler. From a corresponding checkout,
`shasum -a 256 -c /absolute/path/to/SOURCE-SHA256` checks Cargo metadata
and Rust sources. Checksums alone do not establish publisher identity.
There is no release signing, notarization or upload step.
