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
- For a bounded search check `stop_reason` even when `status` is `evidence`.
  A verified match beyond the output limit produces `hit_limit`. An unexamined
  candidate after 256 candidate blocks produces `candidate_limit`. With
  no verified hits the latter also sets the status to `candidate_limit`.
  An ordinary miss yields `unknown`. A cap never triggers a whole-file scan.
- Archive queries do not provide document identities, update, deletion,
  backup or migration through the ordinary v3 commands. Keep a separate
  backup of the source. Rebuild in a new directory on damage. Never mix
  this catalog with the ranked document store.

## Stream every occurrence

`archive search --all -- 'text'` exhausts the indexed candidates without
the 256-block or 1,024-hit caps. It is mutually exclusive with `--limit`.
Each line of stdout contains one match with the same `offset`, `length`
and `blake3` as in bounded search. A final line wraps the search metrics in
`summary`, with a numeric `hits` count and a null `stop_reason`. An empty
result has just that line with zero hits and status `unknown`.

Check the process exit code, the final summary, the catalog digest and
the count before accepting the stream as complete. A read, integrity or
output error can leave a prefix. Discard incomplete output. Use a fresh
destination with enough space as frequent matches can produce more output
than the input. In Rust, `Archive::search_all` passes each match to a
fallible callback and returns `SearchReport<usize>` on success. A callback error
stops the search immediately.

Both modes verify matches using the same index and source checks. The
streaming mode groups up to 15 adjacent candidate blocks per read and
adds at most the query length minus one byte, so each match start belongs
to exactly one group. Reads stay within the 1 MiB range limit. Dense queries
can select every block. Cumulative decoded bytes can exceed the input size
when windows touch the same QZT chunks. Neither the input nor the match
list needs to be retained in full.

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
three trials in separate temporary directories. Allow 2 GiB of free
working space for the archive, reference offsets and temporary output.

```sh
cargo build --release --locked --no-default-features --bin memory-pager
python3 scripts/bench-archive.py target/release/memory-pager "$CORPUS" target
```

An independent streaming byte search checks the fixture digest and supplies
the expected offsets. The bounded queries comprise five repeated words
(`Rutherford`, `entropy`, `adenine`, `Turing`, `identity`), six exact
samples from the start, end and four internal stripe boundaries, and one
absent string. An initial 96-byte sample had duplicates. The final fixture
uses 256-byte samples, trimmed at split Unicode scalars, and checks their
uniqueness. Each repeated word must return the first three offsets and
declare truncation. Each unique sample must return its only offset with no
cap. Each trial compares eight read ranges byte for byte, including a 1 MiB
range and seven 512-byte ranges.

The exhaustive check repeats the twelve queries with `--all` and adds
`tion` for a large result set. The oracle searches raw 4 MiB windows
with a 255-byte carry, advances one byte after each match and writes each
expected offset to a temporary file. Each CLI invocation writes JSON Lines
to a separate temporary file. After the process exits, the runner compares
every offset in order and checks lengths, the summary count, stop condition,
status, catalog digest and end of output. Neither list is loaded in full.

Measurements use a fresh CLI process per operation on macOS 27.0 arm64,
Rust 1.96.0 release, no embeddings. Wall times include process startup,
archive opening and capturing stdout. Page caches were left intact and
the source was read by the oracle first. Maximum resident memory comes
from the child's `wait4` record. The runner rejects any measured process
at or above 256 MiB RSS. This is an acceptance check for this workload,
not a universal allocation bound. The oracle is outside timed operations.

## Build, bounded search and range reads

| Operation | Runs | Median (ms) | Min–max (ms) | Peak RSS (MiB) |
| --- | ---: | ---: | ---: | ---: |
| Build | 3 | 8739.10 | 8542.45–8826.62 | 61.72 |
| Search | 36 | 7.64 | 5.64–20.31 | 11.02 |
| Read | 24 | 6.19 | 5.67–11.74 | 12.86 |

All 36 bounded search responses matched the reference offsets and stop conditions.
All 24 restored ranges were byte-identical. The repeated-word checks
establish the first three matches only. Each search opened 1,232,128 bytes
of index metadata and read another 24,576–1,137,152 index bytes for the
query. QZT decoded 0–8,007,923 bytes per search, at most 0.68% of the source
for the bounded searches.

The archive occupied 592,742,035 bytes (50.18% of the source), including
443,857,042 bytes of QZT data, 148,884,736 bytes of index and a 257-byte
catalog. These are logical file sizes. The measurements do not establish
cold-cache latency or performance relative to other engines.

## Exhaustive results

All 39 streams matched the independent reference exactly. Each of the
three trials returned 3,332,822 matches across 13 queries. The comparison
covered 9,998,466 offsets including repetitions across trials. Sample
labels give the byte position of the original 256-byte sampling window.
Counts are per run. Times include writing the matches to a temporary file.

| Query | Matches | Blocks checked | Median (ms) | Min–max (ms) | Peak RSS (MiB) |
| --- | ---: | ---: | ---: | ---: | ---: |
| `Rutherford` | 1,321 | 626 | 190.78 | 184.15–201.87 | 11.25 |
| `entropy` | 1,546 | 1,266 | 383.59 | 365.42–385.86 | 11.25 |
| `adenine` | 259 | 1,097 | 331.47 | 330.90–353.20 | 11.06 |
| `Turing` | 2,720 | 3,757 | 943.09 | 927.96–993.51 | 12.81 |
| `identity` | 9,143 | 11,646 | 2094.66 | 2072.01–2111.17 | 15.03 |
| `tion` | 3,317,827 | 18,024 | 3870.86 | 3809.71–3993.47 | 16.66 |
| `absent` | 0 | 0 | 6.10 | 5.46–6.40 | 10.13 |
| Byte 0 | 1 | 1 | 6.57 | 6.56–6.67 | 10.39 |
| Byte 268435328 | 1 | 5 | 7.94 | 7.71–8.28 | 10.50 |
| Byte 536870784 | 1 | 1 | 6.59 | 6.42–7.74 | 10.42 |
| Byte 805306240 | 1 | 2 | 7.02 | 6.91–7.89 | 10.39 |
| Byte 1073741696 | 1 | 10 | 9.11 | 8.86–10.08 | 10.52 |
| Byte 1181167291 | 1 | 2 | 6.93 | 6.60–7.22 | 10.42 |

On the same pinned v1 archive the previous CLI at `8bc270a` with
`--limit 1024` stopped at 256 candidates for `identity` (180 hits) and
`adenine` (83 hits). Both lists were exact prefixes of the corresponding
`--all` streams. No index rebuild was required.

For `tion`, all 18,024 blocks were candidates. The reader cumulatively
decoded 1,338,352,871 bytes including repeated chunks at read boundaries.
The peak RSS of 16.66 MiB measures the CLI process and excludes the
operating system file cache, output storage and independent verifier.
