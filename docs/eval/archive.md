# Large UTF-8 files with QZT pre.9

Use `memory-pager --store DIR archive build FILE` for one stable regular
UTF-8 file between 1 byte and 2 GiB. Keep the input and archive in private
directories. The destination must be fresh. Save the returned
`catalog_blake3` independently. Use this digest with
`--expected-catalog-blake3` on both search and read to prevent switching
snapshots. The [CLI walkthrough](../../README.md#search-a-large-file-without-loading-it-all)
uses a small file. Keep the whole archive directory together.

- `archive search --limit 10 -- 'text'` searches exact, case-sensitive UTF-8
  substrings of 4–4,096 **bytes**. Results include overlapping occurrences
  in ascending byte order. The limit is 1–1,024. A query can cross lines,
  QZT chunks, index blocks and stripes. There is no language normalization,
  BM25 ranking or embedding model on this path.
- Each hit is scoped to the returned catalog digest. `offset` is zero-based,
  `length` is in bytes and `blake3` covers just the matching bytes. A host
  can verify that digest after `archive read OFFSET LENGTH`. The command
  writes the requested bytes exactly, even across UTF-8 scalar boundaries.
  Choose a range of 1 byte to 1 MiB entirely inside the source. Avoid
  redirecting output onto the archive or input.
- Check `stop_reason` even when `status` is `evidence`. A further verified
  match beyond the output limit produces `hit_limit`. An unexamined
  candidate after 256 candidate blocks produces `candidate_limit`. With
  no verified hits the latter also sets the status to `candidate_limit`.
  An ordinary miss yields `unknown`. A cap never triggers a whole-file scan.
- Archive queries do not provide document identities, update, deletion,
  backup or migration through the ordinary v3 commands. Keep a separate
  backup of the source. Rebuild in a new directory on damage. Never mix
  this catalog with the ranked document store.

## Why this index

The ordinary v3 ingest path declined this fixture at the 64 MiB input
limit. Separately, with the original single QZT in the upstream experiment,
pre.9's `build_search_sidecar_from_file_grouped` with Unicode trigrams,
64 KiB groups and default options stopped at key 262,145 against a limit
of 262,144. Grouping reduces postings but cannot bound vocabulary. The new
path uses QZT's file writer and positioned reader with a Memory Pager index
whose size is determined by input length. It does not change QZI limits.

The v1 archive writer reads each source byte once. It feeds QZT in
64 KiB units and keeps at most 4,095 extra bytes of lookahead to cover
searches that start in the current block. A bitmap column records which
blocks contain a given hash of four consecutive bytes. There are 65,536
columns. Each stripe holds up to 4,096 blocks (256 MiB of logical input)
with at most 32 MiB of bitmaps. The final stripe stores only its active
rows, rounded to whole bytes.

`blocks.bin` stores the stripes in order, column-major within each stripe.
The trailing BLAKE3 table covers each original block, then every index
page of 16 adjacent columns. The catalog binds the table, logical size,
QZT container id and footer digest. Opening loads the table and QZT
metadata. A query intersects up to 32 necessary keys per stripe, checking
each touched index page. Only candidate ranges are decoded. Collisions
can increase work. Every hit requires an exact comparison against checked
source bytes. A block owns only matches starting in that block.

Reads check the QZT chunks and the covering original blocks. They do
not deep-verify unrelated payloads or prove that an untrusted writer
built a complete index. An unpinned catalog and matching files can be
replaced together. Treat a search term passed on the command line as
visible to local process inspection.

## Reproduce the real-data check

The fixture is the concatenated UTF-8 wikitext of 23,743 English Wikipedia
articles from the [QZT 1 GiB evaluation](https://github.com/albert-einshutoin/qzt/blob/632826411bc00aeccdbb906cd6221c874a27ebaf/examples/gib-scale-evaluation/RESULT.ja.md).
The normalized source is 1,181,167,547 bytes with SHA-256
`a945452eb8dc4b9b0f31ebdb36786f25eb1373fd8f1f3b7cde0089c511c8309b`.
The [upstream procedure](https://github.com/albert-einshutoin/qzt/blob/632826411bc00aeccdbb906cd6221c874a27ebaf/examples/gib-scale-evaluation/README.ja.md)
describes the fixed dump and local material. Set `CORPUS` to its
`material/corpus.txt`. The source is not distributed here. The script
requires Python 3 on macOS or Linux, reads local files only and runs
three trials in separate temporary directories.

```sh
cargo build --release --locked --no-default-features --bin memory-pager
python3 scripts/bench-archive.py target/release/memory-pager "$CORPUS" target
```

An independent streaming byte search checks the fixture digest and supplies
the expected offsets. The fixed queries comprise five repeated words
(`Rutherford`, `entropy`, `adenine`, `Turing`, `identity`), six exact
samples from the start, end and four internal stripe boundaries, and one
absent string. An initial 96-byte sample had duplicates. The final fixture
uses 256-byte samples, trimmed at split Unicode scalars, and checks their
uniqueness. Each repeated word must return the first three offsets and
declare truncation. Each unique sample must return its only offset with no
cap. Each trial compares eight read ranges byte for byte, including a 1 MiB
range and seven 512-byte ranges.

Measurements use a fresh CLI process per operation on macOS 27.0 arm64,
Rust 1.96.0 release, no embeddings. Wall times include process startup,
archive opening and capturing stdout. Page caches were left intact and
the source was read by the oracle first. Maximum resident memory comes
from the child's `wait4` record. The runner rejects any measured process
at or above 256 MiB RSS. This is an acceptance check for this workload,
not a universal allocation bound. The oracle is outside timed operations.

## Results on the fixed corpus

| Operation | Runs | Median (ms) | Min–max (ms) | Peak RSS (MiB) |
| --- | ---: | ---: | ---: | ---: |
| Build | 3 | 8,410.36 | 8,391.02–8,431.88 | 61.67 |
| Search | 36 | 7.44 | 5.24–20.01 | 10.81 |
| Read | 24 | 5.50 | 5.14–8.18 | 11.56 |

All 36 search responses matched the reference offsets and stop conditions.
All 24 restored ranges were byte-identical. The repeated-word checks
establish the first three matches only. Each search opened 1,232,128 bytes
of index metadata and read another 24,576–1,137,152 index bytes for the
query. QZT decoded 0–8,007,923 bytes per search, at most 0.68% of the source
for this workload.

The archive occupied 592,742,035 bytes (50.18% of the source), including
443,857,042 bytes of QZT data, 148,884,736 bytes of index and a 257-byte
catalog. These are logical file sizes. The measurements do not establish
cold-cache latency or performance relative to other engines.
