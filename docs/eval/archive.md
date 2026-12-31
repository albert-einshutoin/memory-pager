# Large UTF-8 files with QZT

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
  backup of the source and both trusted digests. Never mix
  this catalog with the ranked document store.

## Collection and hierarchical regression checks

Use an isolated work directory and the Wikipedia file identified below.
For the semantic comparisons, use the same dual-layout archive and
environment as the [scored passage test](#scored-passage-retrieval),
with `BASE` built from `fb918e2`. These are repeat measurements on known
questions. Earlier results on this page describe the versions named in
those sections and do not establish the performance of hierarchical search.

```sh
python3 -B scripts/test_bench.py
python3 -B scripts/bench-collection.py "$mp" "$CORPUS" "$WORK"
python3 -B scripts/bench-semantic.py "$mp" "$CORPUS" "$STORE" "$PIN" "$VECTOR" \
  --qzi-root-blake3 "$ROOT" --routes-blake3 "$ROUTES" --compare "$BASE" \
  --panel scored-replication --hierarchical
python3 -B scripts/bench-scifact.py "$mp" "$SCIFACT_ZIP" "$WORK" --compare "$BASE" --hierarchical
```

The collection test streams the SHA-256 checked source, adds it to a small
literal collection, compares every occurrence of a common term, appends
a marker to a private copy and replaces the document. It checks current
and historical evidence, storage after adding a duplicate, withdrawal
and rotation. It measures each CLI process under the 256 MiB peak RSS
limit. Allow several GiB for temporary versions, reference data and a
fresh destination. The source and previous archive are untouched.

`archive semantic --hierarchical` requires `--routes-blake3`. Above 32
pages, the reader partitions authenticated page centers in memory into
groups of up to 32. It scores all group centers and considers the closest
half of the groups, then applies adaptive selection within that set.
`vector_pages_considered` counts individual centers scored. Only
`vector_pages_read` payloads are read. The directory still opens in full.
This option can miss passages. Smaller indexes retain single-level routing.

The paired Wikipedia check requires at least 95% citation and scored
Recall@5 with neither below baseline, faster warm median and p95, and
no increase in maximum vector bytes read. Against a single-level baseline,
hierarchical search must reduce median vector bytes by at least 30%.
Active and total archive footprints
must stay within 801,379,076 and 955,939,470 bytes respectively. SciFact
checks its 32-page boundary, quality, median and p95, median vector reads
and a total footprint of at most 8,597,220 bytes including both layouts.
With a previous reader it also rejects increases in maximum latency and
median, maximum or total physical QZT bytes decoded.
Inspect the JSON and require a zero exit code from every command.

### Compare QZT work with the previous hierarchical reader

Build `PREVIOUS` from `79e5be3` to measure the marginal chunk selector.
The earlier block-budget comparison used `84f24ca` and `f41045f`.
Use the same release features, encoder,
thread count, inputs and trusted pins for both readers. Leave the
single-level comparison above in place as a separate routing check.

```sh
python3 -B scripts/bench-semantic.py "$mp" "$CORPUS" "$STORE" "$PIN" "$VECTOR" \
  --qzi-root-blake3 "$ROOT" --routes-blake3 "$ROUTES" --compare "$PREVIOUS" \
  --panel scored-replication --hierarchical --compare-hierarchical --check-history
python3 -B scripts/bench-semantic.py "$mp" "$CORPUS" "$STORE" "$PIN" "$VECTOR" \
  --qzi-root-blake3 "$ROOT" --routes-blake3 "$ROUTES" --compare "$PREVIOUS" \
  --panel scored --hierarchical --compare-hierarchical
python3 -B scripts/bench-scifact.py "$mp" "$SCIFACT_ZIP" "$WORK" --compare "$PREVIOUS" --hierarchical
```

With both readers pruning pages, require no increase in median or maximum
vector bytes, preserve or improve each existing top-five citation and
scored passage rank, and require lower warm median, p95 and maximum
latency. Median, maximum and total decoded bytes must all decrease.
Wikipedia counts each of the 40 questions once for volume and checks
identical responses across three warm rounds (120 timings). Cold starts
are measured separately on the first question. SciFact times 300 queries
after warm-up. Both reports include the nearest-rank warm p99 for
diagnosis. The maximum is sensitive to host load.

`--check-history` checks all 167 earlier questions after the timed panel.
It rejects any loss of a previously correct top-five citation or scored
rank. The additional requests count toward process peak RSS but do not
enter the panel's timing, vector read or decode statistics. These are
known regression cases, not a new independent sample.

### SciFact tail latency at two CPU loads

The baseline is `f6efc10` (#37). The question is whether p99 **and**
maximum SciFact latency improve in each of three warm comparisons without
added load, while preserving retrieval, decoded volume, median and p95.
The second condition adds six CPU tasks as described in the decoder
scheduling study below. Zero additional tasks does not mean an idle
host. Other applications, storage and macOS scheduling were uncontrolled.

We used the same M4, Rust 1.96 release builds with Accelerate, six Rayon
threads, pinned Potion model, Wikipedia source and SciFact fixture as in
that study. Both versions opened identical data within each pair.
For each build use each of these comparisons with tracing off.

- `scripts/bench-scifact.py` with `--compare`, `--hierarchical` and
  `--compare-lexical` rotates full, revised and previous readers per
  question. One warm-up precedes 300 scored requests per reader.
- `scripts/bench-semantic.py` with `--compare`, `--hierarchical` and
  `--compare-lexical` alternates first reader per question. This sets
  hierarchical comparison internally. Each panel uses 40 questions in
  forward, reverse and forward order, or 120 warm requests per reader.
  We checked 167 historical questions once per build outside timing.
- Both scripts compare complete JSON replies from the two hierarchical
  readers and check citations against source bytes. The tables report
  wall time from request write through response read, excluding index
  construction and startup. The host CPU column covers the whole run.
  The compact Wikipedia layout is a supplementary one-run check under
  each load, using its own pinned indexes.

The first revision joined adjacent fragments of the same block, increased
parallelism for many small reads, split short Potion batches into at most
four contiguous slices and scanned each passage once for term and pair
bonuses. SciFact median, p95 and p99 improved in all six comparisons.
Without added load the worst maximum increased from 26.28 to 30.98 ms.
With six extra tasks it increased from 51.56 to 100.51 ms. In a separate
loaded trace, p99 process runnable time minus CPU time rose from 10.44
to 23.71 ms. The longest revised decode took 10.76 ms on a request
with no physical reads. Without added load, the three slowest revised
trace requests all had physical reads near the start of the session.
These traces describe different requests from the untraced maxima.

The second revision allowed at most one extra decode lane over the
original budget. On routed snapshots up to 8 MiB it reused token
boundaries for verified passages as well as sections. This trades
resident memory for less scanning. Center blocks still require fresh
QZT reads and catalog checks. There is no on-disk format change.

#### Second revision results

These are paired warm latencies in ms from baseline to candidate.
Each row reports the median of three runs for each percentile and
the maximum, then the largest observation across those runs. Wins
count strict improvements for median, p95, p99 and maximum in order.
Compact rows have one run each and cannot establish stability.

| Extra CPU tasks | Panel | Median | p95 | p99 | Median of maxima | Worst | Wins |
|---:|---|---:|---:|---:|---:|---:|---|
| 0 | SciFact | 10.75 → 7.56 | 15.11 → 14.79 | 19.23 → 19.62 | 26.81 → 24.14 | 49.26 → 98.29 | 3/3/2/2 |
| 0 | scored | 66.37 → 65.78 | 89.37 → 86.01 | 102.72 → 100.33 | 108.27 → 101.10 | 185.88 → 109.75 | 2/3/2/3 |
| 0 | scored-replication | 65.75 → 66.36 | 100.48 → 95.32 | 105.64 → 135.20 | 224.13 → 174.54 | 300.49 → 177.03 | 1/2/0/2 |
| 0 | compact-scored | 29.65 → 28.84 | 53.23 → 51.17 | 71.16 → 101.64 | 95.63 → 139.51 | 95.63 → 139.51 | 1/1/0/0 |
| 0 | compact-scored-replication | 31.75 → 30.65 | 42.50 → 44.40 | 48.20 → 64.73 | 73.42 → 67.86 | 73.42 → 67.86 | 1/0/0/1 |
| 6 | SciFact | 10.41 → 7.19 | 12.11 → 8.51 | 16.04 → 10.10 | 40.50 → 23.49 | 92.93 → 24.97 | 3/3/3/3 |
| 6 | scored | 66.21 → 65.05 | 88.09 → 91.67 | 123.05 → 116.47 | 143.11 → 183.55 | 186.91 → 209.44 | 3/0/1/2 |
| 6 | scored-replication | 67.55 → 64.77 | 90.54 → 90.71 | 107.88 → 133.10 | 116.90 → 157.83 | 197.49 → 198.20 | 3/2/2/1 |
| 6 | compact-scored | 37.78 → 36.39 | 58.11 → 59.95 | 90.20 → 90.14 | 147.39 → 91.85 | 147.39 → 91.85 | 1/0/1/1 |
| 6 | compact-scored-replication | 43.39 → 38.02 | 88.69 → 59.32 | 99.66 → 79.23 | 126.31 → 88.40 | 126.31 → 88.40 | 1/1/1/1 |

**The stability target was missed.** Without added load, SciFact's
median and p95 improved in three of three pairs, p99 and maximum in
two. In the third run the maximum nearly doubled. CPU busy time
was 87.3%, 100% and 100% across these runs. With six extra tasks all
four measures improved in all three pairs. Across the 12 original-layout
Wikipedia pairs, median improved nine times and p95 seven times.
With six extra tasks,
p95 regressed in all three runs on the first scored panel.
The untraced timings alone cannot isolate the cause of the outlier.

We also ran three supplementary SciFact pairs without added tasks.
Before these runs we required five consecutive one-second samples
below 50% host CPU busy within a 60 s window. We left the original
comparisons unchanged. All three supplementary pairs preserved the
same responses, quality and decode totals. The third maximum still
regressed even at lower CPU utilization.

| Run | Median | p95 | p99 | Maximum | Host CPU busy | Gate |
|---:|---:|---:|---:|---:|---:|---|
| 1 | 6.04 → 4.26 | 7.12 → 5.36 | 7.95 → 6.49 | 8.62 → 7.44 | 46.3% | pass |
| 2 | 6.49 → 4.74 | 7.91 → 5.75 | 9.15 → 7.22 | 10.22 → 7.97 | 53.0% | pass |
| 3 | 6.34 → 4.61 | 7.51 → 5.53 | 9.15 → 8.65 | 13.31 → 21.65 | 54.0% | fail |

In a separate trace with no extra tasks, median reranking fell from
3.34 to 2.21 ms, while median CPU time across threads rose from
12.82 to 13.67 ms per query. The slowest revised reply (91.06 ms)
recorded zero physical read bytes. It spent 21.43 ms on candidates,
22.50 ms in parallel decoding and 32.72 ms reranking, including
29.62 ms of reranking off CPU. Process runnable time minus CPU time
was 202.57 ms summed over threads. This shows CPU scheduling delays
across stages. The trace cannot attribute the separate 98.29 ms
untraced maximum to that cause. With six added tasks, p99 runnable
time minus CPU time increased from 20.99 to 30.97 ms. A shared,
bounded set of workers across search stages is worth testing before
further changes to per-stage lane counts.

In these SciFact traces, the largest RSS sample after each response
rose from 140.0 to 151.3 MiB without added tasks and from 140.0 to
156.5 MiB with six. Sampling can miss transient peaks. The 8 MiB
threshold limits source size. For an 8 MiB input with single-letter
words, 128 blocks × 344 slots × 240 tokens × 6 bytes bounds the new
passage span payload at 60.5 MiB before table and allocator overhead.
Wikipedia bypasses the span tables. Its highest measured process RSS
across the 16 pairs went from 223.2 to 225.7 MiB.

All 22 pairs preserved complete hierarchical responses including QZT
work. SciFact retained Recall@5 of 0.7065, nDCG@10 of 0.64524 and
866,716,489 decoded bytes per 300 questions. Wikipedia scored passage
Recall@5 stayed at 38/40 and 40/40 on the two panels. The 282-chunk
source decoded 3,911,058,210 and 3,757,418,926 bytes per 40 questions.
The compact layout retained 692,872,938 and 637,578,619 bytes
(82.3% and 83.0% below the respective 282-chunk totals). The new
reader made no further reduction. The 282-chunk runs exceed the
compact byte limits, so every such script gate fails regardless of
speed. Five of six SciFact and one of four compact Wikipedia pairs
passed the full script gates in the main comparison.

<details>
<summary>All second revision pairs and unmodified script gates</summary>

| Extra CPU tasks | Panel and run | Median | p95 | p99 | Maximum | Host CPU busy | Gate |
|---:|---|---:|---:|---:|---:|---:|---|
| 0 | SciFact 1 | 8.30 → 6.50 | 11.42 → 8.89 | 12.74 → 10.50 | 13.58 → 12.85 | 87.3% | pass |
| 0 | SciFact 2 | 11.18 → 7.56 | 19.35 → 18.88 | 23.98 → 23.04 | 26.81 → 24.14 | 100.0% | pass |
| 0 | SciFact 3 | 10.75 → 7.72 | 15.11 → 14.79 | 19.23 → 19.62 | 49.26 → 98.29 | 100.0% | fail |
| 0 | scored 1 | 66.37 → 64.22 | 87.32 → 82.58 | 92.98 → 100.33 | 101.81 → 101.10 | 100.0% | fail |
| 0 | scored 2 | 70.70 → 65.78 | 98.89 → 88.50 | 145.43 → 104.99 | 185.88 → 109.75 | 100.0% | fail |
| 0 | scored 3 | 65.54 → 65.90 | 89.37 → 86.01 | 102.72 → 97.65 | 108.27 → 97.96 | 100.0% | fail |
| 0 | scored-replication 1 | 65.75 → 67.58 | 91.66 → 95.32 | 105.64 → 135.20 | 300.49 → 177.03 | 99.6% | fail |
| 0 | scored-replication 2 | 69.92 → 66.36 | 109.06 → 105.95 | 126.13 → 158.77 | 224.13 → 174.54 | 99.9% | fail |
| 0 | scored-replication 3 | 62.96 → 63.00 | 100.48 → 89.07 | 103.44 → 110.62 | 118.16 → 122.71 | 96.0% | fail |
| 0 | compact-scored 1 | 29.65 → 28.84 | 53.23 → 51.17 | 71.16 → 101.64 | 95.63 → 139.51 | 50.2% | fail |
| 0 | compact-scored-replication 1 | 31.75 → 30.65 | 42.50 → 44.40 | 48.20 → 64.73 | 73.42 → 67.86 | 83.9% | fail |
| 6 | SciFact 1 | 10.40 → 7.19 | 12.30 → 9.08 | 16.04 → 12.23 | 92.93 → 24.97 | 100.0% | pass |
| 6 | SciFact 2 | 10.56 → 7.22 | 12.11 → 8.51 | 16.27 → 10.10 | 36.85 → 23.49 | 100.0% | pass |
| 6 | SciFact 3 | 10.41 → 7.17 | 12.10 → 8.42 | 14.80 → 9.93 | 40.50 → 11.95 | 100.0% | pass |
| 6 | scored 1 | 66.21 → 65.05 | 96.86 → 105.75 | 157.17 → 160.28 | 186.91 → 183.55 | 100.0% | fail |
| 6 | scored 2 | 65.05 → 61.16 | 83.89 → 84.01 | 123.05 → 93.26 | 143.11 → 101.78 | 100.0% | fail |
| 6 | scored 3 | 68.61 → 65.54 | 88.09 → 91.67 | 105.30 → 116.47 | 115.06 → 209.44 | 100.0% | fail |
| 6 | scored-replication 1 | 61.76 → 59.50 | 80.28 → 75.15 | 107.88 → 87.40 | 114.21 → 198.20 | 100.0% | fail |
| 6 | scored-replication 2 | 79.32 → 69.76 | 125.87 → 108.05 | 170.19 → 133.10 | 197.49 → 142.55 | 100.0% | fail |
| 6 | scored-replication 3 | 67.55 → 64.77 | 90.54 → 90.71 | 106.14 → 139.88 | 116.90 → 157.83 | 100.0% | fail |
| 6 | compact-scored 1 | 37.78 → 36.39 | 58.11 → 59.95 | 90.20 → 90.14 | 147.39 → 91.85 | 100.0% | fail |
| 6 | compact-scored-replication 1 | 43.39 → 38.02 | 88.69 → 59.32 | 99.66 → 79.23 | 126.31 → 88.40 | 100.0% | pass |

</details>

#### Submitted build

Clippy required a shorter reranking function. We moved the existing
sort, merge and deduplication of local candidates to a helper. The
release binary changed, so we repeated the same 22 pairs with no
further performance tuning. Both readers returned identical responses
and QZT work in each pair. Recall, nDCG and decode totals matched the
second revision. All six SciFact comparisons improved on all four
latencies. The runs without added tasks used 78.7%, 76.0% and 97.2%
of host CPU. The different ambient load and previous outliers limit
the evidence for sustained tail improvements.

| Extra CPU tasks | Panel | Median | p95 | p99 | Median of maxima | Worst | Wins |
|---:|---|---:|---:|---:|---:|---:|---|
| 0 | SciFact | 7.30 → 5.58 | 12.01 → 8.94 | 16.92 → 13.54 | 35.00 → 21.87 | 38.10 → 24.66 | 3/3/3/3 |
| 0 | scored | 60.35 → 59.45 | 81.54 → 80.36 | 87.02 → 88.90 | 98.77 → 97.95 | 104.31 → 122.64 | 3/3/1/1 |
| 0 | scored-replication | 58.38 → 57.43 | 77.42 → 76.29 | 82.62 → 81.16 | 149.04 → 87.24 | 156.58 → 130.55 | 3/3/3/3 |
| 0 | compact-scored | 33.29 → 32.91 | 46.53 → 51.07 | 62.59 → 86.49 | 89.76 → 120.44 | 89.76 → 120.44 | 1/0/0/0 |
| 0 | compact-scored-replication | 31.48 → 30.83 | 39.78 → 37.15 | 44.89 → 45.44 | 72.23 → 103.49 | 72.23 → 103.49 | 1/1/0/0 |
| 6 | SciFact | 10.46 → 7.53 | 14.62 → 12.66 | 20.44 → 17.38 | 40.46 → 21.91 | 47.69 → 36.89 | 3/3/3/3 |
| 6 | scored | 66.25 → 63.55 | 95.17 → 90.36 | 107.48 → 108.71 | 122.22 → 176.67 | 139.74 → 198.09 | 3/1/1/0 |
| 6 | scored-replication | 63.51 → 62.80 | 89.24 → 96.56 | 111.80 → 114.27 | 132.44 → 127.85 | 173.43 → 161.01 | 2/0/1/2 |
| 6 | compact-scored | 39.58 → 37.12 | 56.29 → 58.48 | 87.59 → 74.84 | 92.48 → 83.27 | 92.48 → 83.27 | 1/0/1/1 |
| 6 | compact-scored-replication | 39.67 → 37.51 | 68.63 → 60.67 | 81.43 → 77.66 | 100.91 → 109.32 | 100.91 → 109.32 | 1/1/1/0 |

On the 282-chunk layout, median and p95 improved in every run without
added tasks. With six extra tasks median improved five times and p95
only once in six comparisons. Wikipedia peak RSS stayed below 256 MiB,
with a high of 230.25 MiB for the candidate. Compact p95 improved in
two of four pairs and maximum in one. The submitted build passed
6 of six SciFact gates and 0 of four compact Wikipedia gates.
All 12 original-layout gates still failed. These are repeat
measurements on known questions.

<details>
<summary>Submitted build pairs and unmodified script gates</summary>

| Extra CPU tasks | Panel and run | Median | p95 | p99 | Maximum | Host CPU busy | Gate |
|---:|---|---:|---:|---:|---:|---:|---|
| 0 | SciFact 1 | 7.30 → 5.58 | 9.74 → 7.41 | 12.62 → 9.36 | 18.76 → 12.97 | 78.7% | pass |
| 0 | SciFact 2 | 7.23 → 5.51 | 12.01 → 8.94 | 16.92 → 13.54 | 35.00 → 21.87 | 76.0% | pass |
| 0 | SciFact 3 | 9.61 → 6.80 | 13.43 → 9.81 | 23.14 → 19.42 | 38.10 → 24.66 | 97.2% | pass |
| 0 | scored 1 | 60.35 → 59.45 | 81.54 → 80.47 | 87.02 → 88.90 | 104.31 → 97.95 | 95.6% | fail |
| 0 | scored 2 | 51.28 → 50.31 | 65.60 → 65.36 | 70.52 → 69.24 | 74.53 → 74.98 | 81.5% | fail |
| 0 | scored 3 | 63.17 → 61.75 | 86.92 → 80.36 | 95.98 → 108.55 | 98.77 → 122.64 | 98.0% | fail |
| 0 | scored-replication 1 | 65.68 → 62.02 | 93.43 → 90.81 | 123.89 → 101.18 | 149.04 → 130.55 | 90.8% | fail |
| 0 | scored-replication 2 | 52.04 → 50.65 | 72.45 → 69.35 | 79.71 → 72.20 | 156.58 → 85.93 | 85.4% | fail |
| 0 | scored-replication 3 | 58.38 → 57.43 | 77.42 → 76.29 | 82.62 → 81.16 | 117.04 → 87.24 | 92.6% | fail |
| 0 | compact-scored 1 | 33.29 → 32.91 | 46.53 → 51.07 | 62.59 → 86.49 | 89.76 → 120.44 | 84.9% | fail |
| 0 | compact-scored-replication 1 | 31.48 → 30.83 | 39.78 → 37.15 | 44.89 → 45.44 | 72.23 → 103.49 | 83.2% | fail |
| 6 | SciFact 1 | 10.46 → 7.53 | 14.62 → 12.93 | 22.72 → 19.90 | 40.46 → 36.89 | 100.0% | pass |
| 6 | SciFact 2 | 9.83 → 7.14 | 14.17 → 11.08 | 20.44 → 14.05 | 47.69 → 21.91 | 100.0% | pass |
| 6 | SciFact 3 | 10.67 → 7.75 | 14.77 → 12.66 | 19.63 → 17.38 | 32.82 → 21.38 | 99.9% | pass |
| 6 | scored 1 | 67.28 → 65.43 | 100.62 → 109.71 | 125.26 → 177.30 | 139.74 → 198.09 | 99.8% | fail |
| 6 | scored 2 | 64.01 → 62.33 | 81.82 → 86.76 | 105.55 → 98.30 | 107.15 → 176.67 | 99.5% | fail |
| 6 | scored 3 | 66.25 → 63.55 | 95.17 → 90.36 | 107.48 → 108.71 | 122.22 → 133.14 | 99.7% | fail |
| 6 | scored-replication 1 | 62.59 → 62.80 | 89.24 → 98.73 | 111.80 → 116.43 | 173.43 → 116.58 | 100.0% | fail |
| 6 | scored-replication 2 | 63.51 → 60.19 | 83.50 → 84.25 | 92.20 → 102.54 | 100.81 → 161.01 | 99.2% | fail |
| 6 | scored-replication 3 | 70.40 → 67.58 | 92.63 → 96.56 | 114.88 → 114.27 | 132.44 → 127.85 | 100.0% | fail |
| 6 | compact-scored 1 | 39.58 → 37.12 | 56.29 → 58.48 | 87.59 → 74.84 | 92.48 → 83.27 | 99.9% | fail |
| 6 | compact-scored-replication 1 | 39.67 → 37.51 | 68.63 → 60.67 | 81.43 → 77.66 | 100.91 → 109.32 | 100.0% | fail |

</details>

### Decoder scheduling under CPU contention

The control is `4369ca9`, the first revision of PR #37. Both binaries were
built with Rust 1.96 in release mode with Accelerate, six Rayon threads
and the same Potion model. The host was a ten-core Apple M4. For the
loaded comparison, six single-process CPU loops repeatedly hashed a
private 64 KiB buffer with SHA-256. The loops started before the readers
and stopped after each pair, with a 180 s safety limit. We sampled host
CPU ticks before and during the run. Other applications continued to run.
This controls added demand without isolating the cores or the filesystem.
We did not change scheduling priority.

Separate diagnostic sessions used `MEMORY_PAGER_TRACE_SEARCH=1` with one
warm-up followed by both Wikipedia panels (80 questions) or SciFact
(300 questions). On macOS we sampled `proc_pid_rusage` v4 before sending
each question and after reading its reply. We converted Mach ticks to
microseconds. Runnable time minus user and system time estimates time
ready for CPU across the process. It can exceed elapsed time because
threads overlap. The last lane is the one with the largest
`start_us + wall_us`. Its off-CPU time outside reads includes synchronization.
Physical reads are process counters and can differ from file bytes requested.

The revised parallel reader lets the caller wait after vector scoring.
It launches one more thread but keeps the same number of concurrent
decodes and the same payload bound. Workers verify whole blocks as they
finish. The caller assembles and authenticates only split blocks. Short
single-lane reads stay inline. We also skip column counts that cannot
affect a later stripe, check empty intersections in 16-byte groups with
a byte tail and reject impossible ASCII tokens before BM25 lookup.

#### Identifying the queueing delay

We first ran the control with 0, 6, 6 and 0 extra CPU tasks. The
Wikipedia caller finished last in 44/160 decodes without added work
and 94/160 with six extra tasks. The median last-lane time off CPU
outside reads rose from 10.78 to 31.21 ms. SciFact's corresponding p99
rose from 2.74 to 28.61 ms. We also saw storage stalls.
One 643.91 ms Wikipedia response without added work spent 523.43 ms on
candidates and recorded 77,024 KiB of physical reads.

To check the caller specifically we sampled its Darwin thread state and
priority approximately every millisecond while awaiting replies in
separate loaded sessions (control, revised, revised, control). We used
the interior of the estimated parallel interval, excluding 750 µs at
both ends. The process start of each query is approximate because the
parent timestamps the pipe write. Of 6,020 Wikipedia control samples
in the running/runnable state, 4,760 showed a current priority below the
base of 31. The control caller was last in 124/160 decodes. In the
revised sessions it was sleeping in 2,549/3,639 interior samples.
The busiest thread could previously claim a chunk and then wait for CPU
while other workers exhausted the queue. The revision removes that
dependency. A priority sample alone cannot distinguish waiting from
execution or prove the cause of an individual deadline miss.

Physical read traffic differed between diagnostic sessions. Restricting
to matched questions with zero physical bytes read by **both** processes
gave the following results in ms. These are secondary diagnostics.
The end-to-end results below retain every query.

| Diagnostic | Wikipedia, 80 pairs | SciFact, 589 pairs |
| --- | ---: | ---: |
| Parallel decode median | 55.07 → 36.29 | 2.26 → 2.26 |
| Parallel decode p99 | 123.95 → 92.68 | 34.53 → 15.30 |
| Last lane off CPU outside reads, p95 | 60.29 → 7.44 | 0.76 → 0.21 |
| Process runnable minus CPU, median | 95.11 → 66.14 | 0.89 → 0.72 |
| Process CPU, median | 306.48 → 310.31 | 18.35 → 17.97 |

Wikipedia CPU time rose slightly even as parallel elapsed time fell.
The sampled SciFact end-to-end maximum rose from 78.20 to 89.88 ms.
Session order, scheduling, sampling and page cache state can affect the
tails. The paired builds also differ in bitmap and token filtering.

#### Paired measurements with six extra CPU tasks

Both versions opened the same 282-chunk Wikipedia archive (1,181,167,547
source bytes), hybrid QZI, clustered vectors and hierarchical routes.
Use `scripts/bench-semantic.py` with `--hierarchical --compare-lexical`
and each scored panel. For `scripts/bench-scifact.py` use
`--hierarchical --compare-lexical` with the same comparison binary.
We rotated reader order within each question and reversed panel order
on the second run. Each Wikipedia run timed 120 requests per reader
(40 questions in forward, reverse and forward order). SciFact used 300
questions per run. The first replication comparison also checked 167
historical questions outside the timing window. Tracing was off.
Host CPU busy time rounded to 100% for each loaded pair.

| Run | Median ms | p95 ms | p99 ms | Maximum ms |
| --- | ---: | ---: | ---: | ---: |
| scored 1 | 154.98 → 92.77 | 358.83 → 294.62 | 524.83 → 368.50 | 535.48 → 384.83 |
| scored 2 | 149.29 → 95.43 | 313.06 → 273.84 | 482.98 → 409.43 | 1326.52 → 491.34 |
| scored 3 | 166.23 → 100.44 | 328.38 → 212.86 | 423.93 → 237.00 | 715.93 → 254.53 |
| scored-replication 1 | 141.53 → 84.95 | 279.99 → 184.21 | 468.25 → 212.54 | 500.51 → 277.28 |
| scored-replication 2 | 191.85 → 97.36 | 394.66 → 265.45 | 464.65 → 403.51 | 703.63 → 607.67 |
| scored-replication 3 | 145.28 → 84.87 | 270.83 → 160.56 | 354.17 → 242.36 | 420.26 → 262.07 |
| sci 1 | 10.56 → 10.37 | 18.26 → 17.23 | 32.51 → 29.70 | 85.21 → 38.61 |
| sci 2 | 11.53 → 10.97 | 53.76 → 22.42 | 223.92 → 82.06 | 239.21 → 122.05 |
| sci 3 | 9.83 → 9.20 | 12.72 → 11.87 | 16.51 → 13.89 | 50.01 → 27.16 |

All nine comparisons improved all four warm latency statistics. The
largest observation over the three runs fell from 1,326.52 to 491.34 ms
on scored and from 703.63 to 607.67 ms on replication. SciFact p99 had
a median of 32.51 → 29.70 ms across runs. These are observations under
contention. The wide run-to-run ranges preclude a latency guarantee.
The largest Wikipedia RSS increased from 221,741,056 to 234,274,816
bytes and stayed under 256 MiB.

The paired harnesses required identical JSON replies including QZT
work and checked citations against source bytes. Scored passage recall@5
was 38/40 and 40/40. SciFact recall@5 was 0.7065 and nDCG@10 was
0.64524 with 866,716,489 decoded bytes. All three SciFact gates passed.
The original Wikipedia layout still decoded 3,911,058,210 and
3,757,418,926 bytes per panel. All six original-layout reports failed
the separate compact decode limits. No gate was relaxed.

One additional paired comparison per panel used the same source in
512 KiB chunks with its own pins under the same added load. Both passed
all gates with identical replies and 692,872,938 and 637,578,619 decoded
bytes. The 82.3% and 83.0% reductions come from the existing layout.

| Compact panel | Median ms | p95 ms | p99 ms | Maximum ms |
| --- | ---: | ---: | ---: | ---: |
| scored | 76.80 → 54.50 | 156.34 → 129.21 | 206.01 → 172.14 | 266.92 → 175.41 |
| scored-replication | 77.95 → 53.78 | 181.51 → 162.47 | 246.17 → 214.84 | 420.75 → 243.96 |

#### Cross-check against main without injected load

This separate comparison against `f27196f` includes all of PR #37.
Ambient CPU utilization was still 97.9–99.6%. We repeated SciFact twice
after the first p99 regression. The paired replies and decode volumes
matched throughout. All five medians and p95s improved. **SciFact p99
improved twice out of three and its maximum regressed twice.** Only
SciFact run 2 passed the full gate in this cross-check. The loaded
results do not demonstrate stable tail improvement across environments.

| Run | Median ms | p95 ms | p99 ms | Maximum ms |
| --- | ---: | ---: | ---: | ---: |
| scored | 75.01 → 67.02 | 112.39 → 107.56 | 122.49 → 120.03 | 198.41 → 125.01 |
| scored-replication | 73.50 → 67.15 | 103.04 → 94.01 | 117.08 → 107.75 | 118.39 → 110.23 |
| SciFact 1 | 10.18 → 9.67 | 12.99 → 12.29 | 15.24 → 16.02 | 59.64 → 81.43 |
| SciFact 2 | 10.59 → 10.30 | 13.59 → 13.15 | 18.69 → 15.25 | 50.36 → 20.14 |
| SciFact 3 | 10.63 → 10.25 | 14.47 → 13.29 | 18.41 → 16.55 | 28.55 → 37.21 |

#### AArch64 kernel experiment

The release build already emitted NEON `and.16b` and `cnt.16b` for bitmap
intersection and column popcount. The empty test still branched per byte.
An isolated AArch64 experiment compared equivalent results against
handwritten instructions, including fused AND, CNT, UADALP and a nonzero
reduction. Times are median thread CPU ns over nine rotating trials after
warm-up. Each trial used 300,000 bitmap calls per variant or 60 scans of
8,192 packed 64-byte rows with a 64 KiB lookup table. Inputs were
deterministic synthetic data. Bitmap counts, emptiness, output bytes and
every row score were checked before timing.

| Operation | Original Rust | Rust, 16-byte zero test | Handwritten AArch64 |
| --- | ---: | ---: | ---: |
| 512-byte bitmap, empty | 188.01 | 19.74 | 13.83 |
| 512-byte bitmap, first byte survives | 12.23 | 17.68 | 14.71 |
| Packed lookup score, per row | 19.08 | — | 17.61 |

The handwritten score used four indexed loads and two accumulators.
Neither the score nor the nonempty test consistently beat the compiler
across trials. The empty case benefits substantially from wide comparisons
in safe Rust. These isolated times exclude authentication, decompression,
I/O and top-k selection. They do not establish an end-to-end benefit from
assembly. The product retains its unsafe-code prohibition.

### Reducing repeated work in semantic search

Against `f27196f`, the reader moves a QZT output buffer directly into
block assembly when the entire range belongs to one block. Split blocks
are still assembled in source order and checked against the catalog.
Each thread reuses its Zstandard decoder for independent index frames.
Frame sizes, checksums and decoded lengths are checked on every read.
Vector scoring groups four byte lookups at a time with the same integer
sum, including a scalar remainder for narrower encoders.

For batches of two or more documents totaling at most 64 KiB, Potion
can reuse a normalized vector from the same loaded model. The slot index
uses 12 bits of the document digest. A hit requires all 32 BLAKE3 bytes
to match. Replacement is local to the slot. At most 4,096 vectors
(4 MiB of vector data plus metadata) live until replacement or model
drop. Treat those vectors and digests as sensitive. This cache stores
no query vectors, original text, citations or search responses. The
reader still loads and authenticates center blocks for every query.

We used the same hardware, release settings, 282-chunk Wikipedia
snapshot, model, panels and alternating order as in the pre.11 study
below. Each run compared complete JSON responses, including physical
QZT work. We also checked the 167 historical queries once. The table
shows end-to-end warm latencies in ms. Measurements with tracing enabled
are separate.

| Run | Median | p95 | p99 | Maximum |
| --- | ---: | ---: | ---: | ---: |
| scored 1 | 64.78 → 63.20 | 90.50 → 87.71 | 105.17 → 103.61 | 105.28 → 323.58 |
| scored 2 | 57.49 → 54.42 | 72.90 → 70.32 | 89.20 → 98.16 | 113.89 → 196.03 |
| scored 3 | 86.81 → 83.08 | 154.09 → 154.05 | 320.83 → 274.23 | 779.59 → 297.08 |
| scored-replication 1 | 69.61 → 68.48 | 105.64 → 157.13 | 138.14 → 172.61 | 167.02 → 269.46 |
| scored-replication 2 | 64.64 → 63.17 | 89.30 → 89.46 | 103.97 → 136.01 | 107.92 → 158.81 |
| scored-replication 3 | 67.57 → 67.72 | 157.05 → 121.06 | 215.21 → 228.80 | 255.48 → 349.39 |
| SciFact 1 | 6.70 → 6.58 | 8.42 → 8.32 | 12.00 → 12.85 | 52.33 → 37.59 |
| SciFact 2 | 7.17 → 7.00 | 10.52 → 9.91 | 14.42 → 12.87 | 27.38 → 18.75 |
| SciFact 3 | 7.22 → 7.11 | 12.25 → 11.45 | 14.90 → 18.84 | 50.65 → 45.48 |

**The tail target was missed.** The median improved in eight comparisons,
p95 in seven, p99 in three and maximum in four. Only two of nine improved
all four. The scored maximum across all runs fell from 779.59 to
323.58 ms. A single large baseline observation drove that result. The
median of the three scored maxima rose from 113.89 to 297.08 ms. Every
replication maximum increased. SciFact's median of three p99s fell
from 14.42 to 12.87 ms, but two individual p99s increased.

The complete responses matched. Scored recall@5 remained 38/40 and
40/40. SciFact recall@5 was 0.7065 with nDCG@10 of 0.64524. Peak
Wikipedia RSS was 233,684,992 → 232,931,328 bytes. The original
Wikipedia layout decoded 3,911,058,210 and 3,757,418,926 bytes per
40-question pass. Both exceed the compact-layout budgets. With
`--compare-lexical`, only SciFact run 2 passed **all** gates.
Its decoded bytes remained 866,716,489 per 300 questions in every run.
The latency counts above do not substitute for these gates.

A separate single comparison per panel with the 512 KiB layout and
its pinned QZI preserved both volume limits (692,872,938 and
637,578,619 bytes) and recall. The scored panel passed, with a maximum
of 133.46 → 83.77 ms. Replication failed, with p99 of 75.49 → 122.04 ms
and maximum of 78.86 → 219.08 ms.

Separate diagnostic passes traced the two readers in sequence on 80
Wikipedia and 300 SciFact questions. In the slowest revised Wikipedia
request (346.97 ms), the last QZT lane spent 34.58 ms on CPU, 0.27 ms
off CPU inside reads and 232.57 ms off CPU elsewhere. In the slowest
revised SciFact request (59.44 ms), the reranker spent 22.78 ms off CPU.
The last lexical lane of the slowest baseline Wikipedia trace instead
spent 111.34 ms off CPU in reads. These traces cannot attribute the
individual untraced maxima to hardware, scheduling or a specific change.
A pilot sharing a worker pool across stages increased both Wikipedia
scored maximum and SciFact p99. We discarded that implementation.

### Hybrid QZI and semantic worker budgets

We compared the pre.11 integration at `4a5c2d1` with the worker and
section changes on a 10-core Apple M4, Rust 1.96.0 release, Accelerate,
six Rayon threads and Potion. Both readers used the same packed
`QZIDSK02`, vectors and routing directory. The original Wikipedia
archive contains 1,181,167,547 source bytes in 282 chunks. Its QZT
BLAKE3 is `22ca3e0f1096c89693300dd8be9c3a7653331ee859a445d7b000fc70b6dadbf1`.
This is the original layout used for the pre.11 comparison. Its decode
volumes exceed the separate 512 KiB layout limits in `--compare-lexical`.
We did not apply those compact-layout thresholds to this measurement or
change the regression gates.

For Wikipedia use `bench-semantic.py`'s paired sessions with both readers
in hierarchical mode, alternating first access on each question. Compare
the entire JSON line including work. Each panel has 40 questions, timed
forward, backward and forward again. Check the earlier 167 questions
once outside timing. For SciFact use `bench-scifact.py` with
`--hierarchical --compare PREVIOUS --compare-lexical` (300 timed queries).
Run replication, scored and SciFact in that order, reversing the order
on the second of three runs. Warm JSON requests in ms, tracing off.
Each p99 is the second slowest Wikipedia request or the fourth slowest
SciFact request in that run.

| Run | Median | p95 | p99 | Maximum |
| --- | ---: | ---: | ---: | ---: |
| scored 1 | 75.21 → 64.09 | 109.10 → 97.55 | 162.01 → 148.18 | 175.27 → 200.58 |
| scored 2 | 86.85 → 75.03 | 138.90 → 115.21 | 179.64 → 150.41 | 234.17 → 275.88 |
| scored 3 | 70.09 → 58.77 | 94.62 → 87.85 | 105.54 → 122.03 | 106.20 → 135.67 |
| scored-replication 1 | 84.48 → 68.27 | 131.85 → 126.52 | 192.62 → 165.98 | 220.49 → 182.78 |
| scored-replication 2 | 73.89 → 61.60 | 105.55 → 85.75 | 114.20 → 89.61 | 117.41 → 94.44 |
| scored-replication 3 | 66.65 → 56.18 | 91.86 → 76.08 | 96.14 → 82.77 | 109.53 → 151.07 |
| SciFact 1 | 8.09 → 7.06 | 29.64 → 24.37 | 34.99 → 30.23 | 44.56 → 33.04 |
| SciFact 2 | 10.47 → 8.99 | 23.33 → 20.91 | 29.82 → 30.78 | 34.96 → 42.68 |
| SciFact 3 | 7.90 → 6.89 | 9.35 → 8.06 | 10.72 → 9.52 | 30.08 → 38.00 |

All nine comparisons preserved responses and QZT work. Scored passage
recall@5 was 38/40 and 40/40. SciFact recall@5 was 0.7065 and nDCG@10
was 0.64524. Every median and p95 improved. Seven p99s and three maxima
improved. Only three runs met all latency targets. The scored maximum
regressed in all three runs. Peak Wikipedia process RSS across both
panels increased from 197,033,984 to 228,311,040 bytes, below 256 MiB.

For a separate comparison of the entire change against `8c9788f`, we
switched only the reader and corresponding QZI pin. We validated each
pin before excluding it from the response comparison. A single paired
run per panel gave the following times in ms. This check does not replace
the three same-format comparisons above.

| Panel | Median | p95 | p99 | Maximum |
| --- | ---: | ---: | ---: | ---: |
| scored | 85.58 → 63.14 | 134.29 → 97.67 | 184.00 → 152.17 | 218.60 → 176.72 |
| scored-replication | 77.40 → 57.70 | 107.06 → 76.96 | 119.82 → 97.12 | 126.95 → 99.24 |

**Independent traces.** In an initial pre.11 run the slowest request
took 246 ms. Its last lexical lane spent 135 ms off CPU in positioned
reads. The last vector lane spent 89 ms there concurrently. The old
QZI reader also showed this effect. These measurements cannot attribute
the outlier to hybrid posting decode alone.

In a separate interleaved trace of 240 requests per reader, median
Wikipedia lexical time fell from 13.0 to 10.5 ms and neighborhood
decoding and assembly from 45.7 to 32.9 ms. In the slowest revised
trace (233 ms), the last decoding lane spent 56.9 ms on CPU and 87.9 ms
off CPU outside reads. The last vector lane spent 39.1 ms off CPU
outside reads. On SciFact, separate 300-query traces showed median
section scoring falling from 2.2 to 0.9 ms. Worker starts, scheduling
and synchronization can all affect elapsed times on a shared host.
These diagnostic samples do not identify the cause of any particular
untraced maximum.

### Worker and read waits

Use the three `--compare-lexical` commands below with `PREVIOUS` built
from `83a5a73`. The current gate additionally requires lower warm p99
on both benchmarks. Run the three commands three times, reversing
dataset order on the second run and using `--check-history` only on
the first replication run. Time normal JSON responses with tracing off.
Wikipedia times 120 requests per panel per run, so nearest-rank p99
is the second slowest sample. On SciFact it is the fourth slowest of
300. The maximum is reported separately.

For diagnosis only, set `MEMORY_PAGER_TRACE_SEARCH=1` on a persistent
`archive semantic` process. Send a warm-up question, then the two
Wikipedia panels in replication-first order, or the 300 SciFact
queries. `semantic.vector_lanes`, `lexical.lanes` and `decode.lanes`
list each participating lane, including the caller where applicable.
All times below are microseconds.

- `start_us` is the offset from the stage's common launch point to
  lane entry. It includes launch order and thread startup. The lexical
  launch starts at the term loop, after building the list of terms.
- `wall_us` covers the lane body. `reads`, `read_bytes`, `read_us` and
  `max_read_us` count and time positioned file reads, including retries
  inside a read and filesystem cache hits. Cached decoded pages are
  excluded. Without routes, a separate sequential reader passes pages
  to scorers and its I/O is outside the lane measurements.
- On Linux and macOS, `cpu_us` uses the thread CPU clock. Subtracting
  CPU time inside positioned reads from their wall time estimates
  `read_wait_us`. The remaining off-CPU time is `other_wait_us`. Clamp
  small negative differences to zero. Unavailable CPU-derived values
  are null. Preemption can affect either estimate. Locks and waiting
  for child tasks also contribute to the latter. These are not hardware
  device service times or OS run queue counters.
- `vector_join_us` and `lexical_join_us` measure the caller's remaining
  waits for the respective workers. Worker intervals overlap. Do not
  sum them or add join time to lane time. `embedding` and `rerank` measure
  the caller only. `rank_steps` separates section scoring, passage
  selection and document embedding from final scoring and deduplication.

#### What delayed requests

We instrumented the previous reader before changing scheduling. The
slowest Wikipedia request in this diagnostic pass took 346.68 ms.
Its last QZT worker spent 8.58 ms on CPU, 8.44 ms off CPU during reads
and 87.89 ms off CPU elsewhere. A different 299.48 ms request stalled
in both concurrent index probes. The last lexical lane spent 156.39 ms
off CPU in reads and the last vector lane 135.69 ms. The slowest
SciFact request took 155.59 ms with 145.88 ms in reranking, including
140.29 ms off CPU on the caller. Across SciFact, document embedding
alone had a p95 of 44.57 ms. No single stage explains every outlier.

The caller now helps score routed pages. Each available lane claims at
most four consecutive selected pages at a time. One positioned read
serves the run and each page still needs its own digest check. Complete
QZT blocks retain their buffers through verification. In that comparison
Potion ran small batches on the caller and sent larger batches through
the tokenizer's parallel iterator. Its pinned uncased BERT tokenizer permits direct WordPiece
lookup on simple ASCII spans. Special-token candidates, control bytes
and Unicode still use full normalization. The token order, cap and
pooling are unchanged. To compare against the pinned tokenizer, run
`cargo test --locked --lib potion_ids_match_full_encoding -- --ignored`
with the same model directory.

| Independent trace | Vector read calls before → after | Selected bytes in each reader |
| --- | ---: | ---: |
| Wikipedia, 80 questions | 42,898 → 33,411 | 2,563,484,647 |
| SciFact, 300 questions | 4,331 → 1,893 | 166,848,308 |

The two passes ran at different host loads and include clock overhead.
The slowest revised Wikipedia trace still spent 93.44 ms off CPU in
lexical reads on its last lane. Use the interleaved runs for latency.

#### Paired results against 83a5a73

Warm end-to-end latency in milliseconds, before → after, with tracing
disabled. On the 10-core Apple Silicon host, one-minute load averages
ranged from 16 to 43 at the start of each comparison. These runs did
not record the cause of each individual timed outlier.

| Panel and run | Median | p95 | p99 | Maximum | All gates |
| --- | ---: | ---: | ---: | ---: | --- |
| Wikipedia replication 1 | 48.40 → 44.63 | 75.21 → 79.88 | 97.01 → 148.42 | 108.74 → 176.54 | fail |
| Wikipedia replication 2 | 56.97 → 58.21 | 122.05 → 95.31 | 173.25 → 123.71 | 211.76 → 194.37 | fail |
| Wikipedia replication 3 | 60.02 → 58.56 | 108.48 → 94.90 | 128.44 → 104.09 | 153.00 → 159.77 | fail |
| Wikipedia scored 1 | 49.68 → 46.76 | 79.24 → 58.94 | 98.59 → 66.70 | 152.88 → 80.56 | pass |
| Wikipedia scored 2 | 58.05 → 54.67 | 123.42 → 102.48 | 182.58 → 169.41 | 182.97 → 169.72 | pass |
| Wikipedia scored 3 | 86.11 → 67.87 | 135.91 → 141.22 | 185.24 → 220.11 | 212.95 → 274.11 | fail |
| SciFact 1 | 10.89 → 9.19 | 29.75 → 12.33 | 43.32 → 16.91 | 50.71 → 53.16 | fail |
| SciFact 2 | 9.93 → 8.43 | 28.40 → 11.94 | 41.23 → 14.67 | 52.89 → 16.84 | pass |
| SciFact 3 | 12.12 → 10.81 | 41.52 → 16.83 | 55.16 → 24.31 | 63.41 → 56.04 | pass |

Only four of nine comparisons passed every gate. Median improved in
eight, p95 and p99 in seven each, and maximum in five. The median of
the three replication medians rose from 56.97 to 58.21 ms. The worst
scored latency rose from 212.95 to 274.11 ms. This does not establish
consistent improvement under contention.

Both Wikipedia panels, the 167 historical cases and SciFact returned
identical response bytes. Scored Recall@5 remained 40/40 and 38/40
on Wikipedia. SciFact retained 70.65% Recall@5 and 0.64524 nDCG@10.
QZT decoding stayed at 637,578,619 and 692,872,938 bytes per 40
questions and 866,716,489 bytes per 300 SciFact questions. Maximum
warm Wikipedia RSS was 160.73 MiB before and 159.41 MiB after.

### Lexical probe comparison

Use the same compact Wikipedia archive, Potion weights and trusted
pins for both binaries. Build `PREVIOUS` from `12073ad` and `mp` from
the candidate with `cargo build --release --locked --features accelerate
--bin memory-pager` on Apple Silicon. Set `RAYON_NUM_THREADS=6`.

```sh
python3 -B scripts/bench-semantic.py "$mp" "$CORPUS" "$STORE" "$PIN" "$VECTOR" \
  --qzi-root-blake3 "$ROOT" --routes-blake3 "$ROUTES" --compare "$PREVIOUS" \
  --panel scored-replication --hierarchical --compare-lexical --check-history
python3 -B scripts/bench-semantic.py "$mp" "$CORPUS" "$STORE" "$PIN" "$VECTOR" \
  --qzi-root-blake3 "$ROOT" --routes-blake3 "$ROUTES" --compare "$PREVIOUS" \
  --panel scored --hierarchical --compare-lexical
python3 -B scripts/bench-scifact.py "$mp" "$SCIFACT_ZIP" "$WORK" \
  --compare "$PREVIOUS" --hierarchical --compare-lexical
```

This comparison requires byte-identical JSON responses, including every
score, span, citation, digest, vector page count and QZT work counter.
It also enforces the previous compact QZT budgets of 637,578,619 and
692,872,938 decoded bytes for the two Wikipedia panels and 866,716,489
for SciFact. The original comparison required lower warm median, p95
and maximum. The current gate also requires lower p99. Use the
separate layout comparison below when changing QZT chunk sizes.

Workers share decoded frames for the duration of a query. The bitmap
table holds at most 16 MiB of page data and the packed QZI table at most
8 MiB. Slot metadata and temporary worker buffers are separate. Once the
budget is exhausted, subsequent misses still read and check the required
frames. Concurrent misses can duplicate a read. QZT continues to check
the logical bucket digest and posting bounds. The next query must read
and authenticate its own frames. No sidecar rebuild is required.

For an independent trace, set `MEMORY_PAGER_TRACE_SEARCH=1` as described
below. Under `semantic.lexical`, `qzi_sum_ns` and `bitmap_sum_ns` sum
probe durations across workers. Each table reports frame reads, reuse
hits, stored bytes, and elapsed nanoseconds for reading, checking the
stored frame hash and decoding. These counters describe the Memory Pager
wrapper. `qzi_version` identifies the pinned payload (1 for delta lists,
2 for hybrid lists, null without QZI). Native reads contribute to QZI probe time but bypass
the packed frame counters. QZT's logical hash checks, posting decode and
intersection are included in QZI probe time. `queue_sum_us` counts time
obtaining jobs and `slowest_worker_us` is the longest worker duration.
These overlapping durations do not add up to `semantic.lexical_us`.

#### What made the probes slow

An instrumented build of `12073ad` reproduced the earlier 130 ms
lexical tail. The slowest of 80 Wikipedia probes took 155.05 ms.
Four workers spent 601 ms combined on 80 terms. Reading the bitmap
frames accounted for 306 ms of that sum, checking them for 21 ms and
decoding them for 42 ms. The corresponding QZI figures were 97, 11
and 32 ms. Another 88 ms covered the rest of QZI probing, including
logical verification and posting processing. Taking jobs cost under
0.02 ms combined. Elapsed read time also includes scheduling delays.
That request loaded 858 buckets for 211 distinct bucket IDs and
2,101 bitmap frames for 883 distinct IDs.

The revised reader starts the bitmap intersection with only the owners
returned by QZI and can stop once no eligible bit remains. It also skips
looking for a second passage start when no midpoint can belong to a
retained section and there is no dense grid row. ASCII-only passages
count the same alphanumeric runs with a byte scan. Mixed text still uses
the Unicode tokenizer.

| Independent trace | Packed QZI reads | Bitmap reads | Combined stored bytes requested |
| --- | ---: | ---: | ---: |
| Wikipedia, 80 questions | 61,161 → 16,835 | 155,549 → 63,156 | 2,146,406,219 → 787,891,750 |
| SciFact, 300 questions | 61,273 → 25,445 | 41,285 → 19,458 | 22,030,935 → 10,136,416 |

These are application reads, including filesystem cache hits. The trace
passes ran separately under different host loads. During a high-load
candidate trace both lexical and vector work took about 229 ms on one
request. Fewer page reads cannot bound scheduler or storage delays.

#### Paired results against 12073ad

Three runs used the 1,181,167,547-byte Wikipedia corpus and BEIR
SciFact on a 10-core Apple Silicon host. Each row shows warm end-to-end
milliseconds before → after, with tracing off. The second run reversed
the dataset order. Only the first replication run checked history.
This first series used the initial implementation of slot reservation,
as did the independent diagnostic traces above.

| Panel and run | Median | p95 | Maximum | All gates |
| --- | ---: | ---: | ---: | --- |
| Wikipedia replication 1 | 93.19 → 72.97 | 169.89 → 128.59 | 291.17 → 191.80 | pass |
| Wikipedia replication 2 | 78.13 → 63.56 | 136.62 → 105.07 | 186.07 → 377.74 | fail |
| Wikipedia replication 3 | 75.51 → 57.61 | 117.09 → 91.32 | 316.08 → 298.80 | pass |
| Wikipedia scored 1 | 76.66 → 58.36 | 105.31 → 88.13 | 124.41 → 132.16 | fail |
| Wikipedia scored 2 | 74.43 → 57.66 | 109.13 → 91.41 | 163.01 → 148.34 | pass |
| Wikipedia scored 3 | 67.93 → 53.50 | 108.13 → 81.02 | 126.04 → 165.69 | fail |
| SciFact 1 | 17.47 → 14.29 | 48.11 → 47.24 | 64.61 → 62.53 | pass |
| SciFact 2 | 16.06 → 12.74 | 44.64 → 41.41 | 58.85 → 62.08 | fail |
| SciFact 3 | 14.62 → 11.93 | 29.07 → 26.94 | 76.80 → 82.10 | fail |

The maximum latency target failed in five comparisons. All nine
improved median and p95. One-minute load averages ranged from 42 to 57
at the start of the comparisons. These observations cannot isolate the
effect of contention on individual outliers. Peak Wikipedia warm RSS
increased from 141.56 to 163.94 MiB.

Responses matched byte for byte, including the 167 earlier Wikipedia
cases. Scored Recall@5 stayed at 40/40 and 38/40 respectively. SciFact
Recall@5 stayed at 70.65% and nDCG@10 at 0.64524. Both readers decoded
exactly the QZT volumes listed above.

#### Final Rust 1.94-compatible reader

The stable CI compiler deprecated `fetch_update`. To keep supporting
Rust 1.94 the final build reserves the same capacity with a checked
compare-and-exchange loop. The following series repeated the protocol
against the original baseline with this build. Starting one-minute
load averages were 19–30. Compare each row within its own run.

| Panel and run | Median | p95 | Maximum | All gates |
| --- | ---: | ---: | ---: | --- |
| Wikipedia replication 1 | 70.83 → 55.48 | 110.60 → 96.07 | 140.40 → 204.55 | fail |
| Wikipedia replication 2 | 71.24 → 54.63 | 196.70 → 127.19 | 871.90 → 476.08 | pass |
| Wikipedia replication 3 | 77.44 → 57.12 | 135.08 → 107.32 | 433.39 → 231.36 | pass |
| Wikipedia scored 1 | 60.80 → 46.99 | 91.93 → 70.10 | 111.64 → 133.95 | fail |
| Wikipedia scored 2 | 54.98 → 42.21 | 72.22 → 55.22 | 82.80 → 74.61 | pass |
| Wikipedia scored 3 | 74.10 → 55.50 | 97.95 → 79.55 | 146.28 → 194.69 | fail |
| SciFact 1 | 11.49 → 9.14 | 22.60 → 20.16 | 56.03 → 38.69 | pass |
| SciFact 2 | 10.93 → 8.75 | 19.81 → 18.99 | 32.39 → 39.09 | fail |
| SciFact 3 | 15.81 → 12.86 | 25.05 → 21.81 | 149.34 → 97.33 | pass |

All responses, recall scores and QZT volumes again matched the
baseline. Median and p95 fell in all nine comparisons. Four failed
the maximum latency gate, including two of three scored runs. The
worst observed replication latency fell from 871.90 to 476.08 ms, but
replication p99 rose in all three runs. Peak Wikipedia warm RSS rose
from 143.16 to 165.89 MiB. The reader does not reliably reduce tail
latency.

### Parallel QZT decoding

To compare a multi-MiB QZT with a new layout, keep the original archive
and its four trusted pins. In a **fresh** directory build from the same
verified UTF-8 file with `archive build --compact FILE`. This selects
512 KiB target chunks, 1 MiB maximum and zstd level 10. The default
remains 64 KiB, 128 KiB and level 0. Import and reindex preserve the
original QZT layout. Save the new catalog and QZT pins separately,
then run `index-semantic`, `index-qzi` and `index-routes` as described
below. Never copy the old sidecars to the new directory.

Use the two Wikipedia commands under “Compare QZT work with the previous
hierarchical reader” with the new archive and pins. Append this option
to each `--compare-hierarchical` command:

```sh
--compare-snapshot "$OLD_STORE" "$OLD_PIN" "$OLD_VECTOR" "$OLD_ROOT" "$OLD_ROUTES"
```

The harness checks identical block digests and bitmaps, validates
citations against the hashed corpus and checks each reader's own pins.
It requires at least 20% less total decoding for each comparison between
layouts. The same-layout command continues to require a strict decrease
in total, median and maximum volume. On SciFact `--compare` together
with `--hierarchical` requires at least 20% less total decoding and
strictly lower median, p95 and maximum latency on the same archive.
The previous reader uses single-level routing. At 32 leaves the
hierarchy keeps all centers, using the same page selection policy.

For a separate diagnostic pass, set `MEMORY_PAGER_TRACE_SEARCH=1` on
`archive semantic`. Each successful query produces one JSON line on
stderr containing timings and physical work counts without the query
or evidence. `semantic.total_us` includes query embedding through ranking,
excluding serialization. `vector_us` and `lexical_us` overlap within
`candidates_us`. Within `neighborhood_us`, `decode.parallel_us` covers
worker creation through completion, including checks of whole blocks.
`join_us` measures the caller's wait for parallel workers after launch.
`verify_us` covers reassembly and checks of split blocks. In the historical
measurements below the caller also decoded in parallel, so join measured
its residual wait and all block checks ran during reassembly.
`decoder_sum_us` sums elapsed QZT call durations
across workers. It can exceed wall time. `slowest_job_us` measures the
longest individual call. Timed comparisons leave tracing off.

#### Results against `79e5be3`

Four paired runs per workload used Potion, Rust 1.96, Accelerate and
six Rayon threads on the same Mac. The fourth run confirmed the build
after handling stderr write errors. Each run met the warm median, p95,
maximum, volume, accuracy, vector-read and size gates. Times below are
in milliseconds. Median and p95 are the medians of the four reports.
Maximum is the worst request across all four. The panels are known
regression cases. These observations provide no latency guarantee.

| Workload | Recall@5, both | Total decoded bytes per pass | Median | p95 | Maximum |
| --- | ---: | ---: | ---: | ---: | ---: |
| Wikipedia scored-replication | 40/40 | 4,239,697,030 → 637,578,619 (−85.0%) | 116.17 → 51.51 | 152.36 → 66.75 | 258.95 → 97.89 |
| Wikipedia scored | 38/40 | 4,414,300,493 → 692,872,938 (−84.3%) | 113.13 → 50.78 | 135.88 → 63.41 | 186.37 → 117.21 |
| BEIR SciFact | 70.65% | 1,404,601,186 → 866,716,489 (−38.3%) | 12.19 → 9.91 | 14.45 → 11.73 | 22.11 → 15.16 |

Wikipedia used identical 1,181,167,547-byte input with 282 original
chunks versus 2,256 compact chunks. With both vector layouts the store
shrank from 955,939,470 to 932,229,683 bytes. Peak warm RSS remained
below 140 MiB on the new layout. All 247 citation and scored ranks were
unchanged, including the 167 cases checked once outside the timed runs.
Using the changed reader on the **original** QZT saved only 11.4% on
each scored panel. The larger saving requires rebuilding. Fresh-process
medians improved, but the first replication cold maximum increased from
419.45 to 558.30 ms. Startup is outside the warm gate.

SciFact used the same default archive for both readers and retained
nDCG@10 of 0.64524. Savings depend on reusing the reader across distinct
questions. An experiment omitting context when ranking sections reduced
nDCG@10 to 0.64303 and was discarded. Reducing the dense shortlist also
lost known correct answers. The shipped path keeps all 20 dense rows.

#### Time breakdown

We separately instrumented the previous ordered decoder **after** the
marginal selector described below. On 80 Wikipedia questions its slowest
request took 282.4 ms through candidate selection, decoding and ranking.
Lexical probing took 229.4 ms, overlapping 88.8 ms of vector work.
QZT neighborhoods took 45.3 ms and ranking took 6.9 ms. Static probe
partitions left costly terms on the critical path. The new scheduler
assigns terms dynamically, skips bitmap stripes with no QZI candidates
and reduces results in the original order. Median lexical time fell
from 63.45 to 37.87 ms with the original layout. The slowest compact
trace still spent 130.0 ms probing lexical indexes.

| Workload, new reader | Median neighborhood (ms) | Parallel wall | Sum of QZT calls | Caller join | Assembly and verification |
| --- | ---: | ---: | ---: | ---: | ---: |
| Original Wikipedia | 42.08 | 39.91 | 148.05 | 2.75 | 2.20 |
| Compact Wikipedia | 11.52 | 9.23 | 35.19 | 0.31 | 2.17 |
| SciFact | 2.08 | 1.22 | 4.55 | 0.03 | 0.80 |

On the original Wikipedia layout the ordered reader spent a median
37.79 ms waiting for lane results within 41.54 ms of neighborhood
work. Producers spent a combined 11.24 ms waiting to send. These
overlap. The caller also decoded in that comparison, so join measured its
residual wait. The scheduling change alone did not shorten overall
neighborhood time on wide chunks. For SciFact the ordered path used
4.12 ms for neighborhoods, including 2.06 ms waiting for lanes. Ranking
remains the largest stage (6.96 ms median in the new trace).

### Marginal QZT decode costs

We measured the hierarchical reader against `79e5be3` on the same
1,181,167,547-byte archive with Potion, Accelerate and six Rayon threads.
The initial policy kept every dense and protected hint, then selected
one additional neighborhood by peak per byte and included all blocks
already covered. It cut total decoded bytes by 21.6% and 22.2% on the
two scored panels but lost eight correct answers on the earlier 167
questions. We rejected it. Six of the losses had no agreement between
dense and protected lexical candidates.

Protecting the leading lexical votes before charging for the remaining
blocks restored all eight answers. All 247 known questions kept their
previous citation and scored ranks. The 20% reduction target was missed.
Each volume below counts each question once, including misses.

| Panel | Top five | Total decoded bytes before | Total decoded bytes after |
| --- | ---: | ---: | ---: |
| scored-replication | 40/40 | 4,239,697,030 | 3,757,418,926 |
| scored | 38/40 | 4,414,300,493 | 3,911,058,210 |
| Earlier questions | 160/167 | 18,907,640,155 | 17,037,232,501 |

Paired warm latencies in milliseconds, with the same binaries in both
runs. The second replication run also checked the 167 earlier cases
outside the timing window. Wikipedia peak RSS stayed below 176 MiB.

| Panel and run | Median | p95 | p99 | Maximum |
| --- | ---: | ---: | ---: | ---: |
| scored-replication 1 | 187.59 → 175.42 | 277.79 → 247.65 | 377.07 → 384.95 | 390.21 → 420.23 |
| scored-replication 2 | 141.67 → 137.07 | 270.87 → 283.07 | 494.53 → 344.38 | 513.17 → 445.02 |
| scored 1 | 171.73 → 158.66 | 235.24 → 221.35 | 331.71 → 328.00 | 353.39 → 385.04 |
| scored 2 | 126.30 → 119.14 | 158.96 → 156.05 | 176.19 → 163.57 | 184.05 → 165.70 |
| SciFact 1 | 15.10 → 15.11 | 19.40 → 19.49 | 30.89 → 27.02 | 52.82 → 46.08 |
| SciFact 2 | 13.60 → 13.59 | 17.71 → 17.64 | 20.72 → 22.04 | 25.89 → 30.94 |

Only the second `scored` run passed every gate. Wikipedia median latency
fell in all four comparisons, p95 in three and maximum in two. SciFact
stayed at the 32-page boundary where this selector is inactive. Its 300
questions retained 70.65% Recall@5, 0.64524 nDCG@10 and 1,404,601,186
decoded bytes. Neither run passed all latency checks against the previous
reader. These measurements do not establish a reliable tail latency gain.

### QZT decode budget results

We compared `84f24ca` to `f41045f` on Apple Silicon with Accelerate,
six Rayon threads, Potion and the same pinned 1,181,167,547-byte archive. These are repeated measurements on known questions.
Both layouts stayed within the storage and process RSS limits. Each
correct citation and scored-passage rank was preserved across both
panels. The two misses on `scored` are shared with the previous reader.

| Panel | Top five | Decoded per 40 questions (bytes) | Median bytes | Maximum bytes |
| --- | ---: | ---: | ---: | ---: |
| scored-replication | 40/40 | 5,318,745,681 → 4,239,697,030 | 137,659,538.5 → 104,114,007.5 | 155,165,346 → 150,978,949 |
| scored | 38/40 | 5,349,490,654 → 4,414,300,493 | 135,562,468.5 → 111,138,247 | 146,782,667 → 142,589,288 |

Warm times in milliseconds, 120 requests per reader in each row.
The first pair of runs predates the total-volume and per-rank assertions.

| Panel and run | Median | p95 | Maximum |
| --- | ---: | ---: | ---: |
| scored-replication 1 | 190.14 → 169.01 | 251.89 → 222.72 | 409.70 → 306.83 |
| scored-replication 2 | 194.47 → 163.65 | 302.36 → 278.04 | 401.22 → 536.17 |
| scored-replication 3 | 174.01 → 145.30 | 259.68 → 242.15 | 399.25 → 385.74 |
| scored 1 | 167.55 → 145.16 | 227.14 → 217.48 | 481.54 → 382.87 |
| scored 2 | 192.58 → 165.21 | 250.48 → 222.69 | 387.98 → 429.37 |
| scored 3 | 152.78 → 134.11 | 213.40 → 206.91 | 434.25 → 298.04 |

Each panel improved median and p95 in all three comparisons. Both
failed the maximum-latency check in run 2. The same binaries passed
in run 3, after a pause to reduce contention. Across all runs the
worst replication request rose from 409.70 to 536.17 ms. The other
panel's maximum fell from 481.54 to 429.37 ms. These results do not
establish a reliable upper bound. Cold starts also varied. For example,
the replication cold median rose from 357.54 to 392.83 ms in run 1.

Against the older single-level reader (`fb918e2`), both panels passed
the separate routing check. Median vector reads fell 50.7% and 49.9%.
Total decoded bytes were still higher than that older reader's
4,038,395,508 and 4,180,908,191 bytes respectively.

The 300 SciFact queries kept Recall@5 at 70.65% and nDCG@10 at
0.64524. The final paired median, p95 and maximum went from
24.04 / 30.76 / 154.90 ms to 18.17 / 22.78 / 39.92 ms. On the first
run the maximum changed from 37.13 to 35.91 ms. As expected at the
32-page boundary, total decoded bytes were unchanged at 1,404,601,186.
Applying the same candidate restriction to single-level search in an
experiment reduced that volume by 10% but lowered Recall@5 to 70.07%
and nDCG@10 to 0.63908. That change was discarded.

### PR #31 regression results

On Apple Silicon with an `e4a0bec` release build, Accelerate, six Rayon threads and
`potion-base-8M`, we compared `fb918e2` with `--hierarchical` on the
same pinned Wikipedia archive (1,181,167,547 source bytes, 3,128 routed
pages). For the second panel repeat the command above with
`--panel scored`. Each panel used 40 known questions and three interleaved
warm rounds per reader. We inspected misses while developing the change,
so neither panel is a fresh holdout. Citation and scored-passage Recall@5
agreed in each row.

| Wikipedia panel | Reader | Top-5 successes | Median / p95 (ms) | Median vector bytes | Median QZT bytes decoded |
| --- | --- | ---: | ---: | ---: | ---: |
| scored-replication | previous | 40/40 | 154.53 / 187.94 | 63,494,711.5 | 108,307,429.5 |
| scored-replication | hierarchical | 40/40 | 131.29 / 162.87 | 31,299,313.5 | 137,659,538.5 |
| scored | previous | 38/40 | 142.98 / 167.65 | 62,571,986 | 104,845,924 |
| scored | hierarchical | 38/40 | 121.67 / 153.55 | 31,343,657 | 135,562,468.5 |

The first hierarchical run dropped one scored hit and missed the p95
target. Reusing overlapping candidate slots recovered the hit. A second
panel exposed another miss involving an apostrophe. Preserving separators
for all searches reduced SciFact Recall@5 to 69.92%, so literal pairs
are limited to coarse pruning. The final reader halves median vector
reads, with a trade-off on the replication panel of 27.1% more median
QZT decoding and a higher worst observed warm latency (322.50 ms vs
221.72 ms). Peak warm child RSS across the panels was 192,741,376 bytes.
The active and dual-layout sizes were unchanged at the limits above.

The 5,183-document SciFact comparison kept all 32 page centers and
read 11–16 vector pages. This checks the small-index boundary. The index
occupied 8,597,220 bytes. The differences in timing between the two
selective readers are small and can vary with host load.

| SciFact, 300 queries | Recall@5 | nDCG@10 | Median / p95 (ms) | Median vector bytes |
| --- | ---: | ---: | ---: | ---: |
| Full scan | 66.92% | 0.59826 | 26.27 / 31.20 | 1,065,156 |
| Previous selective | 70.65% | 0.64524 | 17.16 / 20.18 | 577,653.5 |
| Selective, hierarchy requested | 70.65% | 0.64524 | 17.03 / 20.03 | 577,653.5 |

The literal collection returned all 9,143 offsets of `identity` in order.
Peak child RSS was 81,084,416 bytes. Adding a duplicate of the revised
file cost 3,772 bytes. Rotation wrote a 560,207,366-byte live collection
from 1,120,267,739 bytes including history. The old collection retained
the historical evidence.

## Semantic retrieval

Start with the [archive question walkthrough](../../README.md#ask-a-question-about-an-archive).
Use a default-feature build. The optional English encoder uses the pinned
[static WordPiece weights](https://huggingface.co/minishlab/potion-base-8M/tree/bf8b056651a2c21b8d2565580b8569da283cab23)
and tokenizer from Potion Base 8M. The CLI runs locally. The fetch script is
the only download step. Vectors are normalized sums without special tokens
or unknown pieces. Use the same `--embedder ruri-v3-30m` or
`--embedder ruri-v3-130m` on both commands for Japanese workloads.
Transformer indexing can take much longer. The ordinary document store
still defaults to ruri-v3-130m.

- `archive index-semantic` requires the independent catalog pin. It reads
  verified QZT blocks once in order, also streaming the compressed file
  digest before and after construction. It embeds up to 512 windows at a
  time. The width is 480 bytes, the stride 384 bytes, and each edge is
  trimmed to a UTF-8 boundary. The receipt counts zero vectors as
  `empty_rows`. These windows cannot contribute dense matches.
- Keep the returned `index_blake3` separately. Treat derived vectors like
  sensitive source data. The sidecar `semantic-<index_blake3>.bin` starts
  with `MPSEM002`, the 32-byte catalog digest and the 32-byte BLAKE3 of the
  JSON encoder identity. Each row uses two bits per dimension with implicit
  byte coordinates. An all-zero row is reserved. Each page holds up to
  8,192 rows with a little-endian u32 stored length. The first row is
  unchanged. Subsequent rows are XORed with their previous original row
  within the page before zstd compression. If this saves no space, store
  the original rows verbatim. The pin covers the whole stored file. A new
  encoder or format needs its own index. To rebuild a lost sidecar repeat
  the build with trusted inputs. A mismatched existing file at the target
  name stops publication. Preserve it separately before repairing.
- `archive semantic --index-blake3 HEX [--limit K] [QUESTION]` requires
  the trusted catalog pin too. Omit QUESTION to send one JSON string per
  line to a single process. Each question needs an alphanumeric character,
  at most 4,096 UTF-8 bytes and at most the model's 512 tokens including
  prefixes. Each input line is limited to 64 KiB. The result limit is
  1–20, default 5. A failed request ends the session.
- By default the search streams and authenticates every quantized row. It retains
  the top 20 approximate dot products and the best score per 64 KiB
  block. Up to four workers decompress and score one page each, plus
  one page in the reader. They merge by score and then by source order.
  `vector_read_bytes` counts bytes read from the file including framing.
  OS cache hits count too. At most two vector workers score up to 32,768
  rows. Up to eight additional workers probe the
  authenticated lexical indexes for up to 16 more slots in single-level
  search. The lexical limit is two through 256 blocks. Larger indexes
  use up to four lanes plus spare cores beyond eight, capped by available
  parallelism and one lane per eight terms rounded up. The hierarchy
  adjusts the slot budget as described below. Each probe
  contributes at most half the archive block count rounded up. At most
  96 such lists are reduced in the original term order to preserve scores
  and ties. All workers finish before QZT decoding. Without disk QZI, probes use the longest 16 distinct alphanumeric runs of at least four
  bytes and the longest 16 distinct adjacent pairs of at least seven
  bytes total. With or without QZI, pairs use a space between words
  unless the hierarchy prunes pages. In that case literal pairs retain
  the original separators, including apostrophes and hyphens, to recover
  distinctive names. These case-sensitive hints can collide.
  A probe matching more than half the blocks (rounded up) has no vote.
  Up to four slots go to rare word matches. Remaining slots combine
  inverse block frequency votes for words and pairs with a bonus for
  high vector rank.
- Semantic search plans the union of the selected blocks and context.
  After trimming, two adjacent ranges contained in the same source block
  form one job. Ranges separated by even one byte stay separate.
  Jobs start in descending order of estimated payload. For a single
  chunk, charge compressed input, the complete decoded chunk and the
  trimmed output. For a crossing range, charge the conservative estimate
  used by literal search. A single decoder runs on the caller.
  Otherwise up to eight workers share a queue while the caller waits.
  Start with one lane per MiB of planned decoding, rounded up. Above
  one MiB, allow one more lane if each lane would have at least four
  jobs on average. Available CPUs and the eight-worker cap still apply.
  The largest simultaneous charges must fit
  48 MiB for parallel decoding. A single larger job runs alone.
  The trace reports this estimate as `decode.planned_payload_bytes`.
  It excludes saved fragments, allocator overhead, stacks and decoder
  scratch. QZT authenticates whole chunks even when the output range
  is trimmed. Only fragments of requested blocks
  are retained. Workers check complete blocks against the catalog.
  The caller checks split blocks after reassembly, before ranking.
  Literal lookahead remains conditional.
  When all context edges fit in 4 MiB, the same pinned reader can reuse
  verified prefixes (up to 1,248 bytes) and suffixes (up to 768 bytes).
  Center blocks are always read again. This can change per-query work
  counters on repeated requests. A cached edge reflects the immutable
  snapshot at verification time. Use `archive read` to check the current
  bytes again. For routed archives of at most 8 MiB of source, the
  reader also retains word offsets and a rejection key derived from
  the first and last folded ASCII bytes and length. Non-ASCII words
  always go through Unicode case folding. Section slots belong to a
  block and section ordinal. Passage slots use the block, stride and
  whether the start is inside the stride. These keys use coordinates
  before UTF-8 trimming in a single pinned snapshot. Each query checks
  center blocks, compares tokens in the current verified text and
  recomputes BM25 for its selections. Closing the reader frees the tables.
  Local ranking checks block starts and the original grid.
  Within a stride it also tries a long line start or a half-stride
  offset to keep a subject with its explanation. Blank spans are skipped.
  Up to 64 passages join the dense shortlist by local relevance. The
  encoder rescores the union at full precision. Only positive cosines qualify.
  For multi-document batches of at most 64 KiB, Potion sizes the team
  by complete groups of 16 texts and 8 KiB of input. The smaller count
  applies, capped by four and available parallelism. Below two lanes the
  caller runs the entire batch. Otherwise it processes the first slice
  while scoped workers process the others. Results keep input order.
  Query embeddings and larger batches keep their original path.
- Local relevance starts at 0.03 times neighborhood BM25. Add 0.45
  for a line opening with a strong subject in Markdown (`**`) or
  wikitext (`'''`) if the complete token sequence inside the delimiters
  appears in the query. This requires at least three bytes between the
  markers on the same line of verified text. The `bm25` field keeps the
  original BM25 value.
- Build sets of query words and qualifying pairs once. Scan each
  passage in order using the same ASCII rejection keys as BM25.
  Every rejected token advances the opening position and breaks
  adjacency. A key match still requires exact folded text equality.
  The score adds local relevance to cosine, plus 0.05 per distinct
  shared token (at least three bytes), 0.11 per distinct shared adjacent
  pair (at least six token bytes) and 0.22 if a line starts the passage
  and its first four tokens include a qualifying shared token. A passage
  fully covered by a higher-ranked citation is normally skipped. In
  clustered search, a line opening can survive when enough of its
  scored bytes fall outside each such hit's scored passage. Require
  192 new bytes (half a grid step) or a strict majority for a short
  passage, whichever is smaller. Distinct passages can share a citation.
  This filter preserves score order. A high score cannot certify an answer.
- `passage_offset` and `passage_length` identify the scored text.
  `offset`, `length`, `blake3` and `text` describe the larger verified
  citation with up to 768 bytes on each side. Re-read that range with
  pinned `archive read`. A citation may contain unrelated neighbors,
  markup or instructions. Treat it as untrusted text. The result is
  approximate even when every vector is checked. For complete literal
  matches use `archive search --all` or `archive batch`.

## Selective vector reads

`archive index-routes --index-blake3 HEX` repacks an existing vector
index into an optional clustered file. It needs the original catalog
pin and encoder. The builder checks the QZT identity under the archive
writer lock and authenticates the complete `MPSEM001` or `MPSEM002` file
on both passes. It never re-embeds the source. Keep the returned
`routes_blake3` and original pins outside the archive. Give the new
file the same protection as the original vectors.

- Sample up to 16,384 rows at a fixed stride. Recursively split the
  sample by projection onto the difference between two normalized
  centers, refining the axis twice. The tree has at most 256 leaves,
  fewer for small corpora or wider vectors. The second pass assigns
  each row to a leaf and flushes its buffer every 1,024 rows. Empty
  codes retain their row IDs and contribute nothing to a center.
- `routes-<routes_blake3>.bin` holds the pages followed by a directory.
  Each record stores the original u32 row ID and the unchanged packed
  vector. Pages use zstd or raw records when compression saves no space.
  All numbers are little endian. The directory starts with `MPVCL001`,
  the original 32-byte vector digest and BLAKE3 of the catalog and
  encoder digests together. Each entry holds two u32 values (row count
  and stored length), BLAKE3 of the stored page, and one f32 per dimension
  for the normalized sum of decoded quantized vectors. A final u32 gives
  the page count. The route pin covers the directory including that count.
- `archive semantic --routes-blake3 HEX` bounds the count using the trusted
  source length and encoder width before reading the directory. It verifies
  the pin, identities, lengths and total rows. The original vector file is
  only needed for construction or a full scan. Retain it for comparisons.
- In parallel with lexical probing, rank pages by cosine with the query,
  breaking ties by file order. For each query compute the mean and best
  centroid scores. Count pages scoring at least
  `mean + (best - mean) / 12`. A high peak raises the bar, and more
  pages can qualify for a broad query. Clamp this count between one
  third and one half of the pages, rounding each bound up. A single
  page is always read. Up to four workers take runs of at most four
  adjacent selected pages from a shared queue. Each worker authenticates each stored frame
  before scoring. Check original row IDs for range and strict order
  within the page. Use those IDs to recover source offsets and break ties.
  The same scorer keeps the top 20 dense rows. When a majority comes from
  one block, include its immediate neighbors to capture a discussion
  spanning a boundary. When the hierarchy prunes pages, count each
  dense source block and its selected neighbors just once. Keep all
  protected subject and word hints. If `k` of those hints are already
  covered by the dense blocks or their neighbors, shortlist up to
  `floor(16 / (1 + k))` other blocks by vote, subject to the combined
  limit of 36 distinct blocks.
- When the hierarchy prunes pages, protect shortlisted votes within
  `0.5 * ln(block_count) / (1 + k)` of the strongest remaining vote.
  At zero agreement this covers the maximum vector rank bonus. This
  keeps lexical alternatives when the two signals disagree.
  Estimate the extra QZT bytes needed by each remaining block.
  Round both context edges to whole
  verification blocks, find the covering chunks in the validated QZT
  table and subtract the union already required by protected and dense
  blocks. Of the candidates with positive cost, allow one neighborhood
  that maximizes the block's positive vector peak per additional byte.
  Missing and negative peaks count as zero. Ties keep the lexical vote
  order. Include every shortlisted block whose entire span is now
  covered, even if it preceded the winner. A neighborhood may span
  several chunks. This policy bounds supplemental reads, can miss
  relevant passages and leaves all literal searches unchanged.
- Before scoring overlapping passages in clustered mode, rank disjoint
  sections of the verified blocks by BM25. Within each 64 KiB block, end
  a section at the first double LF starting at or after byte 384, up to
  1,920 bytes. A passage belongs to only one section. For scoring,
  extend 240 bytes across artificial cuts and up to 480 bytes past the
  owning block end, using only the verified context and trimming to
  UTF-8 boundaries. This preserves terms spanning the cuts. Ignore blank
  scoring ranges. Keep the best 64 matching sections. Retain passages whose midpoint
  lies inside one of them, clamping the midpoint to the owning block.
  Retain all dense candidates even without a matching section. Add
  0.03 times the section BM25 to the local score. The reported `bm25`
  remains the passage score. This bounds the overlapping text processed
  for lexical ranking and lets terms in adjacent sentences contribute.
  For large neighborhoods, up to four threads count terms in disjoint
  passage ranges after decoding. Merge counts in source order before
  computing global lengths, document frequencies and scores.
  No change to the stored `MPVCL001` file or pins is needed.
- The selector is approximate. It can miss a page and change local BM25
  scores and result order. An invalid pin or damaged accessed page stops
  the query. Skipped pages are unchecked. Rebuild from the pinned source
  index to check a complete clustered file at the same path. Omitting
  `--routes-blake3` checks and scores the original index. Literal search
  is unaffected.

`vector_pages_read` and `vector_pages` report the actual and total page
counts for the active layout. Add `routes_open_bytes` once per session
to the sum of per-query `vector_read_bytes`. These are application bytes
with filesystem caches intact. Model, bitmap, QZI and QZT reads are
separate. The build receipt's `routes_bytes` includes the directory.

## Disk QZI

The [disk QZI API](https://github.com/albert-einshutoin/qzt/blob/b5f94d4c401a54b9a33818f59dd44e15d5b25965/docs/disk-qzi.md)
adds lexical hints to a semantic archive without
rebuilding vectors, migrating the catalog or changing exact searches.

Upgrade readers first. Memory Pager with QZT pre.11 reads native and packed
payloads for both `QZIDSK01` and `QZIDSK02`. Pre.10 and earlier
cannot read the new format. Keep the previous file and pin for rollback.
New builds use `build_disk_qzi` to choose a delta list or bitmap per trigram.
The new prefix changes the root and therefore the published filename.

1. Run `memory-pager --store DIR --expected-catalog-blake3 PIN archive index-qzi`
   in a private stable directory. QZT checks the original stream while
   building in a temporary subdirectory. The existing writer lock, source
   identity and catalog checks cover publication. Memory Pager checks
   the file length, QZT binding and every bucket before publishing
   `trigrams-<qzi_root_blake3>.qzi`. An existing file must be byte-identical.
2. Keep the returned `qzi_root_blake3` outside the archive. It hashes
   `MPQZI001` followed by the footer. The file starts with that marker,
   followed by the bucket payloads and then the footer. Each bucket is a
   zstd frame or the original bytes when compression saves no space.
   The footer contains the 655,456-byte QZT prefix (`QZIDSK02` on new builds) and 16,384
   pairs of little-endian u32 stored length and 32-byte BLAKE3 of the stored
   bucket. This wrapper is specific to Memory Pager. The receipt reports
   `index_bytes` on disk and `unpacked_bytes` for QZT's intermediate file. A trusted
   build is required because a producer could omit occurrences. Treat
   temporary files, trigrams and positions as sensitive source data.
3. Add `--qzi-root-blake3 HEX` to `archive semantic` alongside the vector
   pin. The response echoes the root. The reader authenticates the directory
   once and stored buckets on access. QZT validates the corresponding decoded
   bytes. A missing or mismatched file,
   a corrupt accessed bucket or an exhausted budget fails the request.
   Omit this option to use bitmap and vector search alone.

The builder needs 129 file descriptors plus process and reader overhead.
Allow space beside the archive for up to 8 GiB of scratch partitions and a
QZT index of up to 4 GiB. During packing the intermediate index coexists
with the packed output (at most another 4 GiB plus 589,832 bytes).
Publication rejects either file over 4 GiB.
Vocabulary skew can reach upstream partition
or bucket limits earlier. The Memory Pager archive limit remains 2 GiB.
The index is case-sensitive. Three-scalar probes use posting lists,
longer probes up to 256 bytes use candidate start blocks. Both operations
read only QZI. For probes of four bytes or more the bitmap also has to
agree. Terms outside QZI limits can contribute bitmap votes when at least
four bytes long. Neither index proves a match.

The pre-compression archives from `36dbb4a` use unframed `MPSEM001` rows
and native `QZIDSK01` files pinned by their prefix. Readers recognize only
explicit version markers and normalize both versions before scoring or
probing. Rebuild each optional index independently with the original
catalog pin and encoder. Verify the new pins before switching. The old
files stay in place. Retire the old readers at the next archive major
format change once the published fixtures and supported stores have
migrated and the migration check has verified matching results.

To compare packed lookups, build the ignored `qzi::bench` test on both
revisions with `cargo test --locked --release --lib --no-run` and identical
features (including `candle`). For a baseline predating that test, copy only
the test module and its test-only declaration. Keep separate executables
and QZI pins for the same catalog. Run on a private Wikipedia fixture:

```sh
python3 scripts/bench-hybrid.py CORPUS CATALOG_PIN \
  --old OLD_TEST_BINARY OLD_STORE OLD_QZI_PIN \
  --new NEW_TEST_BINARY NEW_STORE NEW_QZI_PIN
```

Each run measures ten passes after one warm-up with a fresh page cache per
probe, excluding allocation. Separate traced processes account for packed
reads and verify hits. The streaming byte oracle checks every candidate's
extent, coverage of each match start and the ordered digest of all verified
offsets. The report follows the 13-query order in `bench-archive.py` and
omits source text. For end-to-end timing, use the semantic CLI with the
corresponding root. Literal `archive search` uses the block bitmap alone.

With QZI the minimum word length is three bytes. The additional probes
cover up to 16 consecutive CJK triples and 24 possible subjects marked
with Markdown or wikitext strong emphasis. Subjects come from title-cased
words or adjacent pairs and runs of capitalized or numeric words within
3–96 bytes. Prefer ASCII numbers before sorting by decreasing byte
length and then lexical order. Both vector layouts use the strongest
single marked match per block to avoid stacking incidental subjects.
For the first four lexical slots, rank blocks with subject matches by
their strongest match plus one quarter of the combined word and subject
votes. Up to four more slots go to remaining combined votes.
Pairs and vector rank inform the remaining selections. All 20 dense
candidates remain eligible. Quoted bytes still require QZT and catalog
block verification. The approximate rank can improve or regress by query.

## Recover from a trusted QZT

Save the receipt's `qzt_blake3` (whole QZT file) and `catalog_blake3`
(exact catalog bytes) outside the store. Use a private, stable directory.
The writer lock coordinates Memory Pager writers. It cannot exclude a
different application modifying a file in place. Restrict filesystem
permissions and stop external writers during backup or recovery.

- For a missing or damaged v2 `blocks.bin`, run
  `memory-pager --store DIR --expected-catalog-blake3 HEX archive reindex`.
  This requires the original catalog and QZT. Deep verification and a
  separate streaming pass must reproduce the pinned hash table. The
  writer checks the catalog and QZT again before replacing only the index.
  Keep the previous pin. A mismatched table or version stops recovery.
- With only an independently authenticated QZT, run
  `memory-pager --store NEW archive import FILE.qzt --blake3 HEX`.
  Supply the whole-file digest here. The fresh archive holds a byte-exact
  copy and a new v2 index. Retain its new receipt. Do not derive a trust
  anchor from a potentially damaged copy. QZT metadata, where present,
  stays in the copy. Searches span the entire logical byte stream.
- Verify a known search and byte range with the saved catalog digest
  before switching readers. Keep the backup until those checks pass.

The logical limit remains 1 byte to 2 GiB. Import limits the physical file
to 4 GiB and QZT chunks to 16 MiB decoded and 18 MiB compressed, subject
to the reader's remaining resource limits. Import and reindex require
temporary disk space for the new index. Import also needs a QZT copy.
Choose UTF-8 text for searching. The index handles bytes without transcoding
or validating the encoding of the entire stream.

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
fallible callback and returns `SearchReport<usize>` on success. A callback
error stops delivery immediately. In-flight decodes finish before return.

## Search several literals

`archive batch` reads one UTF-8 JSON array from stdin through EOF. Supply
1–64 strings of 4–4,096 bytes each within 2 MiB including JSON syntax.
All inputs are checked before delivery. Each output line before the final
summary has a zero-based `query_index` and a `hit` in the same format as
`archive search --all`. For example, to search a pinned snapshot:

```sh
printf '%s\n' '["entropy","Turing","entropy"]' |
  memory-pager --store "$STORE" --expected-catalog-blake3 "$PIN" archive batch
```

This is exhaustive literal search. Each slot preserves byte order and
overlaps. Slots can interleave. Repeated strings produce separate streams
for their input positions. Require a successful exit, final `summary`,
matching catalog digest, null `stop_reason` and a `hits` array equal to
the per-slot counts. A zero entry indicates no match. The aggregate
status is `unknown` only if every slot missed. Discard partial results
on any failure. `Archive::search_batch` takes a slice of strings and a
fallible callback receiving the input index and verified match.

Each input intersects its own index columns. A 64-bit mask per block of
the current stripe records which inputs survived. The reader visits the
union once and checks each selected literal against the same verified
window. Per-query probes keep independent page ordering and scratch
space. `blocks_checked` counts distinct candidates and `work` counts
actual shared QZT decodes. No results accumulate in the search process.

## Verified search window

All modes visit candidate blocks in byte order. A match belongs to the
block containing its first byte. Only if the first query byte occurs in
the final `query.len() - 1` bytes can a match extend into the next block.
The search then verifies that block and includes just enough lookahead
to cover all such starts, including overlapping matches.

The search window retains the current 64 KiB block, at most one block of
lookahead and the decoded tail of the last QZT chunk (at most 128 KiB for
native builds). This bounds the logical window at 256 KiB for those builds.
Wider imported chunks allow up to 16 MiB plus 128 KiB of logical window
data. An empty window takes ownership of a complete returned buffer
when no leading bytes need to be skipped. QZT verifies
chunks on decode. Each block must also pass its catalog hash check before
matching, including when its bytes came from a retained tail. The window
moves forward across stripe boundaries so even a dense search that selects
every block decodes each chunk at most once. The implementation depends on
the chunk table exposed by the pinned QZT reader's
`skeleton_details()`. Recheck this unstable interface when upgrading QZT.

For exhaustive searches with at least 32 candidate blocks in a stripe,
the reader plans disjoint ranges for the chunks intersecting those blocks.
At open it estimates the largest per-worker payload across the validated
chunk table. The estimate for a chunk is its compressed size plus twice
its decoded size (QZT cache and output), plus two 64 KiB blocks for
earlier output and a previous cache entry in a multi-chunk read. The
reader divides a 48 MiB parallel payload budget by this estimate, rounds
down and caps the result at four workers and the available CPU count.
This budget applies to each search. It excludes the caller's window,
index metadata, allocator overhead, thread stacks and decoder scratch.
Measure peak process RSS separately.

With fewer than two available workers or ranges, the caller decodes
directly. Bounded searches, smaller candidate sets and hosts with an
unknown CPU count also use the caller. Thread creation errors fail the
search. No stored format, index or command-line changes are required.

Each worker hands off one range at a time with no queue of decoded results.
A range covers at most a 64 KiB block plus the final QZT chunk. The plan
contains at most two ranges per candidate in the current stripe.
The caller consumes ranges in order, verifies blocks and invokes the callback.
The caller also decodes any gaps needed for lookahead, stopping at planned
chunks so it cannot decode them twice. The archive layout and the output
format are unchanged.

## Why this index

The ordinary v3 ingest path declined this fixture at the 64 MiB input
limit. Separately, with the original single QZT in the upstream experiment,
pre.9's `build_search_sidecar_from_file_grouped` with Unicode trigrams,
64 KiB groups and default options stopped at key 262,145 against a limit
of 262,144. Grouping reduces postings but cannot bound vocabulary. The new
path uses QZT's file writer and positioned reader with a Memory Pager index
whose memory budget is independent of vocabulary size. It does not change QZI limits.

The v2 archive writer reads each source byte once. It feeds QZT in
64 KiB units and keeps at most 4,095 extra bytes of lookahead to cover
searches that start in the current block. Each four-byte window, interpreted
as a little-endian integer, is multiplied by `0x9e3779b1` modulo 2³².
The upper 16 bits choose one of the 65,536 original bitmap columns.

The writer counts column occurrences in the first 4 MiB and reuses those
bytes as input. In each of the busiest 8,192 columns it assigns the first
observed key to a dedicated column. Ties favor lower column numbers.
For unused columns the low 16 bits of the selector default to zero.
All other keys keep their original columns. Each v2 posting is a subset
of its v1 posting for the same source, including when the language changes
after the prefix. Hash collisions still require byte verification.

Each stripe holds up to 4,096 blocks (256 MiB of logical input) with at most
36 MiB of bitmaps. The last stripe rounds its active rows up to whole bytes.

`blocks.bin` stores the stripes in order, column-major within each stripe.
Each page of 32 columns is a separate Zstandard frame with at most 16 KiB
of decoded data. The authenticated trailer contains a 32-byte BLAKE3 per
source block, the selected 32-bit keys ordered by original column and
a 16-bit frame length plus 32-byte BLAKE3 per page in storage order.
Integers use little-endian byte order. The catalog binds the trailer,
logical size, QZT container id and footer digest. Opening checks the
trailer and length totals. Queries verify each touched frame before
decompression and require the exact expected size. They intersect up to
32 necessary keys per stripe. Every hit requires an exact comparison
against checked source bytes. A block owns only matches starting in it.

One search reuses its page buffers and Zstandard decoder across stripes.
For each page it records the smallest population count among the queried
columns. Later stripes try pages with smaller observed counts first.
The score changes only the order. Skipping the remaining pages requires
an empty intersection in the current stripe.

The catalog selects the layout explicitly. Existing
`memory-pager-archive-v1` files use their original 16-column raw pages
and block/page hashes. Unknown versions and malformed pages fail closed.
For v2, import the pinned QZT or rebuild from the original file in a new directory, compare results
and retain the new pin. The v1 reader serves previously built snapshots,
including the pinned Wikipedia archive. Review its use by 2027-06-30.
Retire it only after supported v1 snapshots have been rebuilt and checked.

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
The report also counts checked blocks with no match starting inside them
by subtracting distinct match-start blocks from `blocks_checked`.

Measurements use a fresh CLI process per operation on macOS 27.0 arm64,
Rust 1.96.0 release, no embeddings. Wall times include process startup,
archive opening and capturing stdout. Page caches were left intact and
the source was read by the oracle first. Maximum resident memory comes
from the child's `wait4` record. CPU time sums user and system time across
all threads in the child. The runner rejects any measured process
at or above 256 MiB RSS. This is an acceptance check for this workload,
not a universal allocation bound. The oracle is outside timed operations.

## Questions over 1.18 GB

### Original ranking at 7db7524

This local Apple Silicon run used the imported QZT and the exact corpus
identified above, a release binary with Accelerate, Potion Base 8M and
six Rayon threads. The semantic index has 3,075,957 rows. It adds
196,861,320 bytes (187.74 MiB, 16.67% of the source). The original QZT,
literal index, catalog and semantic index together occupy 60.04% of
the raw size, excluding the model. The build reported 264 zero-vector
rows. It decoded all 282 QZT chunks once. Separate streaming checks of
the compressed file protect publication against an in-place overwrite.

The test uses hand-written English questions about this particular
Wikipedia snapshot. Each label is one zero-based offset and byte length
fixed before running that question set. The harness checks each returned
citation against the raw source. Credit requires a single hit containing
the **entire** labeled span. A different passage might support an answer
and still score zero. Some questions have named entities or other words
in common with the target. Scores combine dense and lexical retrieval.

| Set | Cited @1 | Cited @5 | Scored span @5 | Citation MRR@5 |
| --- | ---: | ---: | ---: | ---: |
| Development, 23 leads | 12/23 | 18/23 | 13/23 | 0.632 |
| Validation, 12 other passages | 6/12 | 8/12 | 4/12 | 0.549 |
| Final test, 12 further passages | 8/12 | 8/12 | 8/12 | 0.667 |

The 23 leads informed local BM25 expansion. The validation set
(`heldout.tsv`) motivated the additional block probes for rare terms.
The final test set was reserved until after that change. Before these
probes, the same 35 development and validation questions had citation
hits in the top five for 17/23 and 7/12 respectively. The scored-span
column uses only the central 480 bytes or less. Citation ranks include
the surrounding text. These small, in-house sets measure retrieval
of particular evidence. They cannot establish general question-answering
accuracy, rejection of unsupported claims, Japanese recall or competitor
performance.

The fresh index build took 85.18 seconds with 147.56 MiB peak process RSS.
Rebuilding from the same pinned source produced a byte-identical index.
For latency, the harness runs three new processes on the same first
question. It then warms a single process and runs all 47 questions
three times in forward, reverse and forward order. It requires identical
output for each repeat. The per-question timer includes the JSON Lines
exchange, index authentication and QZT reads. Raw comparison runs outside
the timer. The largest read by decoded volume used 239,033,622 bytes
of QZT output, streamed through a moving window.

| Run | Samples | Median (ms) | P95 (ms) | Range (ms) | Peak RSS (MiB) |
| --- | ---: | ---: | ---: | ---: | ---: |
| Fresh process, same question | 3 | 611.3 | — | 604.4–624.6 | 142.95 |
| Reused process, mixed questions | 141 | 455.1 | 597.4 | 304.5–715.7 | 201.66 |

Repeated requests with parallel decoders exceeded the 256 MiB test limit
on wide QZT chunks. That version used one ordered decode window.
The model, query mix and layout all affect memory and timing.

To reproduce the original measurements, build at `7db7524` with the same trusted imported archive
and model files. Save the catalog digest during import. The corpus stays
outside the store and is used only by the independent benchmark harness.
Use Python 3.11+ on macOS or Linux. The benchmark keeps filesystem caches
intact and rejects a search process reaching 256 MiB RSS on this fixture.

```sh
export RAYON_NUM_THREADS=6
cargo build --release --locked --features accelerate --bin memory-pager  # Apple Silicon
mp=target/release/memory-pager
export MEMORY_PAGER_MODELS="$HOME/.cache/memory-pager/models"
MEMORY_PAGER_BIN="$mp" scripts/fetch-model.sh potion-base-8M "$MEMORY_PAGER_MODELS"
"$mp" --store "$STORE" --expected-catalog-blake3 "$PIN" archive index-semantic
# Set SEMANTIC_PIN to index_blake3 from this trusted build.
python3 -B scripts/bench-semantic.py "$mp" "$CORPUS" "$STORE" "$PIN" "$SEMANTIC_PIN"
```

On other CPUs omit `--features accelerate`. The TSV files under
`eval/archive/` contain the start, length and question. Each rank of
zero in the report means that none of the five citations covered the label.

### Independent retrieval comparison

We compared release builds on the same 1,181,167,547-byte archive,
model, host and thread settings as above. The two pinned indexes needed
no rebuild. The harness checks the raw corpus SHA-256, then reads only
the cited bytes for comparison outside each timer. The search processes
receive the archive path, pins and questions. Neither receives the raw
corpus path or the labels.

We froze [the protocol](../../eval/archive/independent.md) before
changing retrieval. Each of 40 English questions has one supporting
span. Recall@5 counts a question once if any of the five citations covers
the full span. The narrower scored-span measure uses at most 480 bytes.
The pass criteria require at least 38 hits, no increase in either warm
median or p95, partial decoding on every request and peak RSS under
256 MiB per process. For each binary we measured three fresh processes,
warmed another process, then measured three passes through all questions
(120 requests). Each pair ran serially, alternating which process went
first. Repeats had to be byte-identical.

The [first panel](../../eval/archive/independent.tsv) was frozen in
`be23ac0`. The original build scored 36/40. The first candidate
(`8f2c519`) missed questions 5, 11 and 19, reaching **37/40 (92.5%)**.
Median and p95 fell from 733.0 and 1,207.1 ms to 606.0 and 1,103.6 ms
in that run. This failed the recall target. We retained all cases as
development data and froze the [replication](../../eval/archive/replication.tsv)
in `575fa29` before the next change. Its labels occupy separate 64 KiB
blocks from the first 40 and all 47 earlier examples. We used the initial
misses to develop verified subject matching. No result from the replication
informed that candidate. Both panels were later used in disk QZI development.

| Replication on 40 questions | Cited @1 | Cited @5 | Scored span @5 | Citation MRR@5 |
| --- | ---: | ---: | ---: | ---: |
| Original `7db7524` | 27 | 35 (87.5%) | 26 | 0.7625 |
| Revised `5964eef` | 35 | 37 (92.5%) | 37 | 0.9000 |

| Reused process, 120 requests | Median (ms) | P95 (ms) | Peak RSS (MiB) | Median QZT bytes decoded | Max QZT bytes decoded |
| --- | ---: | ---: | ---: | ---: | ---: |
| Original | 459.5 | 593.9 | 169.77 | 174,034,804 | 260,010,927 |
| Revised | 352.4 | 565.3 | 154.97 | 109,041,419 | 146,784,514 |

The revised build met both latency limits and the memory requirement.
It **missed the recall target by one question**. The original build
missed 2, 3, 19, 33 and 37 (one-based TSV order). The revised build
recovered 2, 3 and 19, lost 15 (John Horton Conway), and still missed
33 (the Gregorian year) and 37 (the exit poll). Questions 10 and 14
ranked second. All other revised hits ranked first. Compare timings
within each paired run because host load varied between runs.

A separate diagnostic run logged selected blocks from a disposable
copy, with responses byte-identical to the fixed binary at limit 20.
All three missed questions lacked the labeled block in the candidate
set (28, 29 and 28 blocks selected respectively). Changing final score
weights cannot recover an absent block. A more selective posting index
would need its own size, rebuild cost and retrieval evaluation.

In a separate regression run with 261 warm requests per build, the
original 47 questions improved from 34 to 43 citation hits, losing
the first development question and gaining ten others. On the initial
40, now used for development, the revised build scored 38/40, missing
5 and 19. Paired median and p95 for these 87 questions went from
416.4 and 518.9 ms to 327.1 and 384.5 ms. These scores do not count
toward the replication threshold.

For a paired comparison, save a release binary built from `7db7524`
as `$BASE`. Use the current checkout for the Python harness and build
the revision under test with the same Cargo flags. Use the environment,
archive, original source and model from the commands above.

```sh
python3 -B scripts/bench-semantic.py "$mp" "$CORPUS" "$STORE" "$PIN" "$SEMANTIC_PIN" --compare "$BASE"
```

This emits the per-question ranks and returns a nonzero status if either
the recall or latency threshold is missed. To reproduce the earlier panel
add `--panel independent` with the first candidate. With no comparison
flag the harness evaluates the original 47 examples only. Both panels are
now known. Future changes informed by either need fresh evaluation data.
The samples measure English evidence retrieval in the same collection.
Neither panel estimates recall on unstructured private data or other languages.

### Disk QZI comparison on 1.18 GB

We froze a [new 40-question panel](../../eval/archive/disk-qzi.tsv)
before changing retrieval. It shares no labeled 64 KiB block with
the 127 existing questions. See the [sampling and pass criteria](../../eval/archive/independent.md#disk-qzi-evaluation).
This is an in-house English Wikipedia test with labels written by the
developer. It cannot establish a population recall of 95% or predict
large-scale Japanese results.

The previous pushed build was `7db6aff` (code at `5964eef`). The local
candidate used QZT `fdb9aeb`, optional QZI hints and concurrent vector
scoring. Its release binary SHA-256 was
`923dc659ffb4c4fd8b3993a042acaa6006fa4daa2905f0c0ad4088f49d3ec9e3`.
Both used Rust 1.96.0, the Accelerate feature, six Rayon threads, the
same local Potion model, catalog and vector pins. The raw byte oracle
was streamed to disk from the original QZT and checked against the
independent SHA-256 above. Only the harness consulted the oracle.

| Metric | Previous | Candidate with QZI |
| --- | ---: | ---: |
| Top citation contains full label | 36/40 | 36/40 |
| Any top-five citation contains full label | 38/40 | 38/40 |
| Any top-five scored passage contains full label | 35/40 | 35/40 |
| Warm median / p95 over 120 calls (ms) | 343.98 / 518.87 | 321.22 / 476.80 |
| Slowest warm call (ms) | 1,608.83 | 1,925.76 |
| Warm peak process RSS (MiB) | 164.23 | 168.92 |
| Median / max QZT bytes decoded | 102,744,604 / 138,396,514 | 104,841,866 / 146,777,255 |
| Three fresh processes, median wall time (ms) | 443.05 | 474.45 |
| Three fresh processes, median CPU time (ms) | 405.93 | 661.27 |

Both builds missed questions 26 (Spain's Council of State) and 39
(Edward II). Questions 19 and 40 ranked second on both. All others
ranked first. Every returned quotation matched the original bytes.
Repeated requests produced identical responses per binary. The candidate
met the recall, warm median, warm p95, partial decoding and memory gates.
The new panel showed no accuracy gain. The warm median and p95 fell
6.6% and 8.1% for the combined change. Fresh process time, CPU cost,
worst latency and decoded bytes increased.

Indexing took 36.88 s and 107.56 MiB peak process RSS, including the
publication checks. QZI contained 1,085,450 distinct trigrams and
164,964,722 postings. Temporary partitions used 1,979,576,664 bytes.
The extra index occupied 194,213,826 bytes (16.44% of source). All
archive files together occupied 903,419,151 bytes (76.49%). The QZT,
catalog, bitmap and vectors remained byte-identical. Another construction
produced identical QZI bytes. The directory root was
`6f1a10182382d3d7d34e11200fb0a9c459af02dcf821f226f9f3a02aeba35fb6`.

To reproduce that historical comparison use `mp` from `36dbb4a`, set
`BASE` to the previous pushed release binary and save the QZI receipt's
root as `ROOT` outside the store.

```sh
"$mp" --store "$STORE" --expected-catalog-blake3 "$PIN" archive index-qzi
python3 -B scripts/bench-semantic.py "$mp" "$CORPUS" "$STORE" "$PIN" "$SEMANTIC_PIN" \
  --compare "$BASE" --panel disk-qzi --qzi-root-blake3 "$ROOT"
```

### Regression checks after enabling QZI

In one untimed pass over all 127 known questions, the default path
returned the same JSON bytes as the previous pushed binary for every
question. With QZI, 121 of 127 citations covered their labels, up from
118. The first 47 questions stayed at 43 hits, gaining Pope Innocent I
and losing the Morphy number. The two older 40-question sets rose from
38 to 39 and 37 to 39. QZI recovered California, John Horton Conway
and the exit poll. These are development results.

To isolate the cost of the optional index, we also paired the **same**
new binary with and without QZI on the known replication questions,
120 requests per configuration. The two additional hits came with
a warm median of 307.58 versus 302.60 ms and a p95 of 365.06 versus
360.73 ms. Peak RSS was 157.58 versus 151.58 MiB. The harness returned
a failure on this secondary comparison because both latency measures
increased. The faster result against the previous pushed build includes
concurrent vector scoring. QZI remains opt-in. To reproduce this check
use `--compare "$mp" --panel replication --qzi-root-blake3 "$ROOT"`.

After the dependency change, a separate check of the 13 literal probes
on the imported QZT matched all 3,332,822 overlapping start offsets
and lengths against a streaming reference. Five 512-byte partial reads
also matched the reference. This exhaustive batch touched all 282 chunks
once. A query can decode the entire stream in bounded memory.

### Compressed vector and QZI indexes on 1.18 GB

We paired the merged `36dbb4a` release build with the new reader and
compressed sidecars on the same 1,181,167,547-byte Wikipedia fixture.
Both used disk QZI, the same catalog, Potion Base 8M, Rust 1.96.0,
Accelerate and six Rayon threads on macOS 27.0 arm64. The 40 questions
from `disk-qzi.tsv` are a fixed regression panel, already used above.
Each process answered each question three times, alternating which
process went first. We kept filesystem caches intact. Compare within
this run because host load and tail latency varied across runs.

| Metric | 36dbb4a | Compressed |
| --- | ---: | ---: |
| Vector bytes streamed per question | 196,861,320 | 154,560,394 |
| QZI file bytes | 194,213,826 | 100,060,323 |
| Active archive bytes including QZT, bitmap and catalog | 903,419,151 | 766,964,722 |
| First / top-five citation covers the full label | 36 / 38 of 40 | 36 / 38 of 40 |
| Scored passage covers the full label in top five | 35/40 | 35/40 |
| Warm median / p95 over 120 requests (ms) | 416.23 / 1,169.42 | 337.81 / 631.78 |
| Slowest warm request (ms) | 1,667.24 | 830.56 |
| Warm peak process RSS (MiB) | 174.59 | 246.36 |
| Median / max QZT bytes decoded | 104,841,866 / 146,777,255 | 104,841,866 / 146,777,255 |
| Fresh process median wall / CPU time, three runs (ms) | 376.45 / 511.72 | 321.75 / 700.49 |

The two optional indexes shrank 34.9% together and vector file reads fell 21.5%.
Each query still scores every vector row. Only requested QZI buckets
are read. The archive totals exclude superseded copies and the model.
A separate streaming comparison decoded all 376 vector pages and 16,384
QZI buckets using Python zstandard and checked every payload byte against
the previous files. The paired harness checked every quotation against
the raw oracle and required equal responses apart from the two pins and
the new read counter. Both versions missed questions 26 and 39.

We also compared the previous build, the new reader using the original
pins and the new reader using compressed files on all 127 earlier cases.
All three returned identical evidence, scores, order and QZT work. Full
citation coverage remained 43/47, 39/40 on `independent.tsv` and 39/40
on `replication.tsv`. Those cases are development data.

Warm median and p95 fell 18.8% and 46.0% with the combined compression,
parallel scoring and bounded QZT prefetch changes. Fresh CPU time rose
36.9%. Peak RSS came within 9.64 MiB of the 256 MiB fixture threshold.
This comparison gives no throughput guarantee on a busy server.
Building vectors took 121.42 s and 153.66 MiB peak RSS. QZI took
34.85 s and 107.98 MiB, with 1,979,576,664 bytes of scratch partitions
and a 194,213,826-byte intermediate index.

To reproduce, run `cargo build --release --locked --features accelerate --bin memory-pager`
for both versions. Set `BASE` to the binary from `36dbb4a`
and `mp` to the new binary. Run both index commands above with each
binary against the same private copy. Save each pair of receipts
separately. Use the old vector and QZI pins as `OLD_VECTOR` and
`OLD_ROOT` and the new pins as `VECTOR` and `ROOT`.

```sh
export RAYON_NUM_THREADS=6
python3 -B scripts/bench-semantic.py "$mp" "$CORPUS" "$STORE" "$PIN" "$VECTOR" \
  --qzi-root-blake3 "$ROOT" --compare "$BASE" --panel disk-qzi \
  --compare-index-blake3 "$OLD_VECTOR" --compare-qzi-root-blake3 "$OLD_ROOT"
```

### Evaluating selective reads

The commands below run the current adaptive selector. The fixed-budget
results in this section and the SciFact section describe `0c20fdb`.
See [adaptive selection](#adaptive-selection) for `2435191` and
[scored passage retrieval](#scored-passage-retrieval) for the latest comparison.

Use the same Wikipedia archive, vectors, QZI and encoder in both
sessions. Record `routes_blake3` as `ROUTES` after constructing the
clustered file. Both sessions use the same release binary. This measures
the complete clustered path, including its neighborhood selection.

```sh
export RAYON_NUM_THREADS=6
"$mp" --store "$STORE" --expected-catalog-blake3 "$PIN" \
  archive index-routes --index-blake3 "$VECTOR"
python3 -B scripts/bench-semantic.py "$mp" "$CORPUS" "$STORE" "$PIN" "$VECTOR" \
  --qzi-root-blake3 "$ROOT" --compare "$mp" --panel disk-qzi --routes-blake3 "$ROUTES"
```

The paired run keeps the same 40 questions, three warm rounds, source
checks and memory ceiling. The warm median and p95 must both fall.
Citation Recall@5 must reach 95% and match or exceed the full reader's
recall. Even the largest selective vector read plus a fresh directory
load must be smaller than the full file.

The paired comparison used the same 1,181,167,547-byte Wikipedia
fixture and Potion model as above. The local macOS arm64 release build
used Rust 1.96.0 and Accelerate. The clustered index occupies 188,974,748
bytes including a 3,328,268-byte directory loaded once per session.
The active archive occupies 801,379,076 bytes with the clustered file
alone or 955,939,470 bytes retaining both vector layouts. A fresh repack
took 6.55 s and 152.36 MiB peak RSS. The two builds produced identical
files. The original vector index occupies 154,560,394 bytes.

An independent streaming decoder verified that each of 3,075,957 IDs
appeared once with the original packed vector. Grouping the source rows
into consecutive sets of 1,024 gives mean within-page cosine 0.336.
The clustered pages reached 0.434. For this check, normalize each
nonempty quantized vector, sum the vectors in each page, subtract the
row count from the squared norm of that sum, and divide the accumulated
result by the total number of ordered pairs of distinct nonempty rows.

| Metric | Full vector scan | Clustered pages |
| --- | ---: | ---: |
| Pages read / available | 376 / 376 | 1,043 / 3,128 |
| Median vector bytes per query | 154,560,394 | 62,259,288 |
| First / top-five citation covers the full label | 36 / 38 of 40 | 36 / 38 of 40 |
| Top-five scored passage covers the full label | 35/40 | 35/40 |
| Median / max decoded QZT bytes | 104,841,866 / 146,777,255 | 106,939,717.5 / 146,777,434 |
| Warm median / p95 over 120 requests (ms) | 224.57 / 300.61 | 194.92 / 285.54 |
| Warm peak RSS (MiB) | 159.66 | 160.00 |
| Three fresh processes, median wall / CPU time (ms) | 305.86 / 705.68 | 290.48 / 517.03 |

The paired run passed. Median vector reads fell 59.7%. The largest
read including a fresh directory load was 66,368,866 bytes, down 57.1%.
Warm median and p95 fell 13.2% and 5.0%. The single slowest request
increased from 395.45 to 464.09 ms. The clustered vector file grew
22.3% and median decoded QZT bytes rose 2.0%. Both configurations missed
questions 26 and 39 and agreed on the first matching rank for all 40.
The scored spans alone covered 87.5% of labels. The 95% result measures
the wider citations on this fixed regression panel.

A second check rotated three warmed processes over 127 earlier
questions once each. All three covered 121/127 citations, including
39/40 on each of the older 40-question panels. The full reader
matched all responses from `e5e3c6d` after removing the new telemetry.
These are known questions. Neither panel establishes general recall.

| 127 development questions | Median (ms) | p95 (ms) |
| --- | ---: | ---: |
| Previous full reader (`e5e3c6d`) | 239.05 | 366.28 |
| Current full reader | 222.56 | 390.35 |
| Current clustered reader | 187.21 | 279.78 |

The default full reader had a lower median but a higher p95 than
the previous build. The clustered reader reduced both on this panel.

An earlier unmerged prototype selected original-order pages with
eight-row summaries. Its paired median rose from 279.75 to 297.00 ms.
In development, taking a fifth of the new clustered pages lost two
of 121 known hits. Cutting the dense shortlist to ten when lexical
slots were full lost four. Neither policy shipped. The first paired
clustered build used a single reader. Its median fell from 307.90 to
284.17 ms, but its p95 rose from 472.92 to 526.49 ms. This failed the
latency check. The next build moved verified positional reads to the
scoring workers. Its median fell from 280.18 to 268.35 ms and its p95
rose from 349.76 to 365.18 ms. Both runs preserved 38/40 citations.
An attempt with up to four concurrent lexical probes exceeded the
256 MiB ceiling (288,325,632 bytes RSS). No latency result from that run
qualifies. With two lexical workers and prefetch disabled for wide
chunks, the paired test passed but the clustered reader was slower than
`e5e3c6d` on 127 development queries (277.32 vs 251.43 ms median).
Restoring prefetch alone produced no valid report when the harness
failed at session teardown. The final build instead trims the QZT
output ranges, retains the original prefetch limits and uses at
most two lexical workers in both layouts. Compare paired measurements
within a run because host load varies.

### Public document retrieval benchmark

The [BEIR SciFact test set](https://github.com/beir-cellar/beir) provides
5,183 documents, 300 test queries and 339 positive judgments. Use Python
3.11+ and the same local encoder as above. Supply the official
[scifact.zip](https://public.ukp.informatik.tu-darmstadt.de/thakur/BEIR/datasets/scifact.zip)
and an existing private scratch directory. The script checks the ZIP
digest and builds its own temporary archive and indexes.

```sh
python3 -B scripts/bench-scifact.py "$mp" "$SCIFACT_ZIP" "$WORK"
```

The adapter concatenates title, newline, abstract and two newlines in
corpus order. It requests up to 20 passages and assigns each to the
document with the largest byte overlap with the scored span, preferring
the earlier document on ties. Deduplicate in rank order. A wider citation
alone earns no credit. Recall@5 averages the fraction of relevant documents
retrieved per query. nDCG@10 uses binary gains and log-base-two discount.
Each configuration warms up on the first query, then runs every query once
in alternating order. Latency includes the JSON exchange. Mapping and
checking the quotations against the original corpus happen outside the timer.
These document metrics and the Wikipedia citation metric use different
units and labels. Report them separately.

On the 7,788,747-byte SciFact text stream both configurations used
Potion and QZI. The selector read 16 of 32 pages and opened 34,124
bytes of directory data once. The original layout read all three pages.
Both fit in a small working set. Vector reads fell 42.1%, but the
median fell just 0.8%, p95 rose 1.4% and document recall fell by 0.67
percentage points. There is no evidence of a substantial speedup on
this corpus. The same test set was also used during development.
These are descriptive results without a statistical significance claim.

| Metric over 300 test queries | Full vector scan | Clustered pages |
| --- | ---: | ---: |
| Document Recall@5 | 0.6692 | 0.6625 |
| nDCG@10 | 0.5983 | 0.5954 |
| Median vector bytes per query | 1,065,156 | 616,221.5 |
| Warm median / p95 (ms) | 40.11 / 48.24 | 39.78 / 48.90 |

### Adaptive selection

These measurements used `2435191`. Use the two commands above
for [Wikipedia](#evaluating-selective-reads)
and [SciFact](#public-document-retrieval-benchmark) with the same
release binary on each side. Both scripts check that page counts vary
and stay within the declared bounds. The Wikipedia script also checks
repeatability, quoted source bytes, partial QZT decoding and the
256 MiB process limit. The SciFact script requires higher document
Recall@5 and nDCG@10, lower warm median and p95, and fewer median vector
bytes. These runs used Rust 1.96.0, macOS arm64, Accelerate, six Rayon
threads, Potion and QZI, with filesystem caches intact. The adaptive
reader reused the original clustered format with no index rebuild.

| Wikipedia, 1,181,167,547 bytes | Full | Adaptive |
| --- | ---: | ---: |
| Vector pages per query / available | 376 / 376 | 1,043–1,459 / 3,128 |
| Median vector bytes per query | 154,560,394 | 62,490,133.5 |
| Top-five citations covering the label | 38/40 | 38/40 |
| Top-five scored spans covering the label | 35/40 | 36/40 |
| Warm median / p95 over 120 requests (ms) | 225.34 / 269.41 | 170.04 / 213.30 |
| Fresh process median over three starts (ms) | 293.14 | 236.30 |
| Warm peak RSS (MiB) | 142.88 | 153.05 |
| Median / max decoded QZT bytes | 104,841,866 / 146,777,255 | 106,940,435 / 146,777,434 |

The adaptive median fell 24.5% and p95 fell 20.8%. Both readers
missed questions 26 and 39. The 95% threshold applies to the wider
citation on this fixed panel. The median page count was 1,043.
Even the largest vector read plus the 3,328,268-byte directory used
89,965,805 bytes. Resident memory and median decoded QZT bytes rose.

| SciFact, 300 test queries over 5,183 documents | Full | Adaptive |
| --- | ---: | ---: |
| Vector pages per query / available | 3 / 3 | 11–16 / 32 |
| Median vector bytes per query | 1,065,156 | 577,653.5 |
| Document Recall@5 | 66.92% | 70.65% |
| nDCG@10 | 0.5983 | 0.6452 |
| Warm median / p95 (ms) | 40.77 / 49.10 | 24.50 / 29.12 |

Document Recall@5 rose 3.73 percentage points, median latency fell
39.9% and p95 fell 40.7%. The median query read 15 pages. As in the
previous evaluation, each query ran once per mode with alternating
order. We verified every returned quotation against the raw stream.

To separate the two changes, a development run took every fourth
query from the 809 SciFact training queries in file order, starting
with the first. Four warmed processes shared one store and rotated the
first reader after each question. The page-only prototype used the
adaptive cutoff and the previous passage scorer. It accumulated the
mean in f32. The final build uses f64. Both chose identical page counts
for all 203 questions.

| SciFact training subset | Recall@5 | nDCG@10 | Median / p95 (ms) | Median vector bytes |
| --- | ---: | ---: | ---: | ---: |
| Full | 69.21% | 0.6474 | 40.74 / 50.15 | 1,065,156 |
| Fixed page count (`0c20fdb`) | 68.72% | 0.6441 | 40.02 / 50.06 | 616,512 |
| Adaptive page count alone | 68.72% | 0.6440 | 40.17 / 48.65 | 579,189 |
| Adaptive pages and section scoring | 73.40% | 0.6782 | 24.20 / 29.64 | 579,189 |

Changing only the page count reduced median vector traffic compared
with the fixed budget. The material gains in accuracy and response
time on this subset came from ranking sections first.

We also rotated four warmed readers over the 127 earlier Wikipedia
questions once each. All four covered the same 121 labels. The current
full scan returned identical JSON values to the previous full scan.

| Wikipedia development questions | Median (ms) | p95 (ms) |
| --- | ---: | ---: |
| Full (`0c20fdb`) | 249.13 | 351.74 |
| Current full | 249.75 | 353.49 |
| Fixed page count (`0c20fdb`) | 203.07 | 295.50 |
| Adaptive pages and section scoring | 185.64 | 252.88 |

These timings are local observations. The comparison covers the entire
adaptive path including section selection, scoring and page reads.
Both evaluation sets were used in earlier work. These measurements
provide regression evidence without establishing quality on new data.

### Scored passage retrieval

We fixed [40 new questions](../../eval/archive/scored.tsv) and their
labels in `78dd4e7` before changing retrieval, then froze `6fe9388`
before the first search on that panel. After the miss, we froze
[another 40 questions](../../eval/archive/scored-replication.tsv) in
`3415829` before further changes and fixed `4750f8f` before searching
the second panel. The
[sampling protocol](../../eval/archive/independent.md#scored-passage-holdout)
uses 40 different strata and excludes every 64 KiB block containing a
label from an earlier panel (167 and 207 previous questions respectively).
We wrote the English questions from the same Wikipedia snapshot.
The test measures held-out passages
on a known corpus with literal clues. It cannot establish performance
on a new collection or guarantee population recall.

Use the previous release binary (`2435191`) as `BASE` and the candidate
as `mp`. Both use the same pins, model, page selection and passage
limits. We ran Rust 1.96.0 with Accelerate on macOS arm64, local Potion
weights, disk QZI and warm filesystem caches.

```sh
export RAYON_NUM_THREADS=6
python3 -B scripts/bench-semantic.py "$mp" "$CORPUS" "$STORE" "$PIN" "$VECTOR" \
  --qzi-root-blake3 "$ROOT" --routes-blake3 "$ROUTES" --compare "$BASE" --panel scored-replication
python3 -B scripts/bench-scifact.py "$mp" "$SCIFACT_ZIP" "$WORK" --compare "$BASE"
```

The Wikipedia test uses two clustered readers. Each answer must be
contained in a **single** top-five scored span of at most 480 bytes.
The labels range from 118 to 428 bytes on the first panel and 92 to 476
on the second. `scored_ranks` gives the first covering rank per question
and zero for misses. The separate citation
metric allows up to 2,016 bytes. We check quotations against the raw
stream outside the timer, require partial QZT decoding, and check peak
process RSS against 256 MiB. Timings cover the whole JSON request and
response. Each reader gets three fresh starts and three warm rounds
of 40 requests, alternating which reader goes first.

The first run with `--panel scored` missed the target. Both versions
covered 36/40 scored labels (missing 2, 8, 13 and 34) and 37/40
citations. Warm median / p95 fell from 221.36 / 290.55 ms to
213.19 / 274.28 ms. The first SciFact run kept 70.65% document Recall@5
and 0.6452 nDCG@10, with median / p95 falling from 33.77 / 45.22 ms
to 26.08 / 34.50 ms compared with the previous clustered reader.

On the earlier 167 development questions, the first candidate's scored
hits rose from 156 to 159. Both versions returned 159 citation hits.
No previous success was lost. The additional scored hits were
question 17 in `questions.tsv`
and questions 2 and 32 in `disk-qzi.tsv`. The three older 40-question
panels reached 39, 39 and 38 scored hits in chronological order.
Two experiments boosting line openings each reached 158 scored hits
and lost one citation. The first candidate kept the original scores
and changed which nearby passages survived. The transient BM25 scorer
filters impossible ASCII lookups by initial and length while counting
every token for normalization.

A preliminary 47-question timing check overlapped a build. Its median
fell from 261.64 to 251.36 ms but p95 rose from 550.48 to 618.13 ms.
The held-out comparison ran separately after compilation. Compare
timings within each run because host load varies.

Further development included the first 40-question holdout. Three
misses were outside the selected blocks. One opening was scored second
but suppressed by an overlapping passage. The revised reader favored
rare marked names, reserved space for numeric subjects, and kept
openings adding a half-stride of new evidence. It recovered questions
2 and 34. That first panel now has 38/40 scored and citation hits.
On the original 167 questions it reached 160 scored and 161 citation
hits, with no lost hits relative to `2435191`. The consecutive older
40-question panels reached 39, 40 and 39 scored hits. An experiment
expanding adjacent blocks even without a dense majority added
16,774,485 decoded bytes over the 207 questions with no aggregate
recall improvement. We kept the original expansion policy.

#### Independent replication

Both the previous and final clustered readers covered all 40 labels
at rank one in the **scored text**. This clears 95% but provides no
evidence of higher recall than the previous reader on the new panel.
The measured gains in coverage apply to development questions.
Both readers fetched 1,043–1,419 of 3,128 vector pages per request
(median 63,494,711.5 bytes). Median decoded QZT bytes increased from
106,940,962.5 to 108,307,429.5. The final reader decoded at most
142,585,755 of 1,181,167,547 bytes per question.

The first paired run missed the p95 target. We scheduled two further
runs with unchanged binaries, pins and questions to check variability.
The table includes every run. Each row contains 120 warm requests
per reader. The gate checks both warm median and p95 on that run.

| Run | Previous median / p95 (ms) | Final median / p95 (ms) | Peak warm RSS, previous / final (MiB) | Gate |
| --- | ---: | ---: | ---: | --- |
| 1 | 193.92 / 272.72 | 188.25 / 309.63 | 147.50 / 148.64 | Miss |
| 2 | 427.02 / 1015.99 | 405.49 / 904.84 | 142.78 / 147.50 | Pass |
| 3 | 190.60 / 287.90 | 182.76 / 293.75 | 143.48 / 149.59 | Miss |

The median improved in all three runs. The p95 rose by 13.5% and
2.0% in runs 1 and 3. Only run 2 passed both timing gates. Load varied
substantially during these measurements. This leaves the p95 requirement
unresolved. The repeated runs use the same 40 labels and provide no
additional independent quality samples.

#### SciFact comparison with the previous clustered reader

With `--compare`, three processes share the newly built archive and
rotate the first reader after every query. The same 300 test queries
and document mapping apply. The script checks the original full-scan
comparison and requires no increase in warm median or p95 over the
previous clustered reader.

| Reader | Recall@5 | nDCG@10 | Median / p95 (ms) |
| --- | ---: | ---: | ---: |
| Full scan, final build | 66.92% | 0.5983 | 30.99 / 40.93 |
| Clustered, previous | 70.65% | 0.6452 | 26.37 / 34.18 |
| Clustered, final | 70.65% | 0.6452 | 20.18 / 25.96 |

The final clustered median was 23.5% lower and p95 was 24.0% lower
than the previous clustered reader. Both document metrics were
unchanged. This is a regression benchmark on a known public test set.

## Shared batch decoding on 1.18 GB

We used the same 13 exhaustive searches described above, including the
absent term, cross-stripe samples and the frequent substring `tion`.
For each archive we compared 13 sequential `archive search --all`
processes with one `archive batch` process using the same release binary.
The four rounds alternated which mode ran first. Times include opening
the store and writing all JSON Lines to a temporary file. The cache
was left intact. Index construction and the independent byte oracle
were outside the timer. No embedding model was involved.

| Layout and mode | Median elapsed (range), s | Chunks decoded | Bytes decoded | Peak process RSS, MiB |
| --- | ---: | ---: | ---: | ---: |
| Imported, separate | 7.901 (5.347–9.094) | 1,623 | 6,797,639,953 | 71.44 |
| Imported, batch | 2.647 (2.013–3.286) | 282 | 1,181,167,547 | 61.58 |
| Native, separate | 3.111 (2.966–5.425) | 41,564 | 2,698,497,068 | 13.30 |
| Native, batch | 1.919 (1.872–1.936) | 18,196 | 1,181,167,547 | 14.88 |

Every mode returned the same 3,332,822 matches per round. In the first
round each input slot was compared in order with its raw reference offsets
and lengths. Batch hit digests were checked against single-query results.
The next three rounds required identical SHA-256 digests for each complete
output stream within its mode. Source, catalog and index files were
unchanged. The dense batch touched every chunk once. A full traversal
does not require retaining the entire decoded stream.

The ratios of median wall times were 2.98× for imported and 1.62× for
native. These include saved process starts. Shared work depends on
candidate overlap. Disjoint queries can save little, and each duplicate
input still incurs output costs. Peak RSS for the native batch rose
by 1.58 MiB.

To repeat with Python 3.11+ on macOS or Linux, build the model-free
release above. Run the following for each trusted archive using the
catalog digest from its creation receipt. The batch check opens the
existing archive read-only.

```sh
python3 scripts/bench-archive.py target/release/memory-pager "$CORPUS" target \
  --batch "$STORE" "$PIN"
```

## Parallel search on imported QZT

We compared the previous 128 KiB parallelism cutoff with the payload
budget described above. Both builds used Rust 1.96.0 and
`cargo build --release --locked --no-default-features --bin memory-pager`
on the same macOS arm64 host with ten available CPUs. The previous build
was the working tree from the [local acceptance run](acceptance.md),
including the ordered reader and QZT import. This experiment measures
literal search only.

For a standalone correctness run on the existing 1,181,167,547-byte
Wikipedia stream, use the same local material and trusted QZT digest.

```sh
python3 scripts/bench-archive.py target/release/memory-pager "$CORPUS" target \
  --import-qzt "$WHOLE" 22ca3e0f1096c89693300dd8be9c3a7653331ee859a445d7b000fc70b6dadbf1
```

For timing, we imported once and pinned the same catalog for both builds.
We repeated the 13 exhaustive queries, 12 bounded queries and eight reads
four times per build, reversing which binary ran first in successive rounds.
The raw byte oracle ran first. Caches were left intact. Each measurement
includes a fresh CLI process and its output. The 282 chunks in this QZT
reach 4 MiB decoded, allowing four workers for busy stripes.

| Imported QZT | Previous | Payload budget |
| --- | ---: | ---: |
| Sum of 13 per-query median wall times | 12.424 s | 4.442 s |
| Min–max sum per round | 12.092–12.941 s | 4.111–4.735 s |
| Sum of 13 per-query median CPU times | 12.240 s | 14.355 s |
| Maximum exhaustive search RSS | 35.81 MiB | 73.22 MiB |
| Median bounded query | 14.94 ms | 14.88 ms |
| Median range read | 11.03 ms | 11.31 ms |

The exhaustive wall-time sum fell 64.2% at the cost of 17.3% more CPU
time and higher peak RSS. Each build returned all 3,332,822 ordered
matches per round. The first run was checked against raw offsets, lengths
and stop conditions. SHA-256 of each complete JSON Lines stream matched
across all runs, including the summary and the 1,623 total chunk decodes
per round. Bounded responses matched byte for byte. Every read matched
the source. The QZT, index and catalog retained their original hashes.

On a separate native archive of the same text, both builds already
used parallel decoding. The same checks passed. Round totals varied
from 3.10 to 7.48 s before and 3.07 to 5.34 s after, too much variation
to infer a native speedup. The imported-file measurements do not predict
multi-client throughput or semantic search performance.

Separate 64 MiB fixtures with 4, 8 and 16 MiB chunk targets exercised
four, two and one available decoding lanes respectively. All 1,023
UTF-8 boundary hits per fixture matched the expected offsets. Corrupting
the final chunk stopped each stream with an error and no success summary.

## Ordered parallel decoding

Use the script above with both the release binary built at
[54c24fa](https://github.com/albert-einshutoin/memory-pager/tree/54c24fa)
and the current binary. The OS reported ten available CPUs. We ran the
serial baseline first, then the new reader with up to four decoder threads.
Each version matched 9,998,466 ordered offsets in 39 exhaustive searches,
36 bounded responses and 24 partial reads. The new reader also passed all
13 exhaustive queries and seven 4 KiB reads on a pinned v1 archive.

The sum of the 13 per-query median wall times fell from 4,998.33 ms to
2,376.47 ms (52.45% shorter). The corresponding sum of median CPU times
rose from 4,963.25 ms to 6,256.90 ms (26.06% higher). Peak RSS across
the exhaustive runs rose from 11.14 to 12.88 MiB. These figures measure
latency for a single client. Concurrent clients share the CPU budget.

| Query | Wall before (ms) | Wall after (ms) | Wall min–max after (ms) | CPU before (ms) | CPU after (ms) |
| --- | ---: | ---: | ---: | ---: | ---: |
| `Rutherford` | 119.83 | 44.43 | 43.99–52.85 | 118.41 | 149.79 |
| `entropy` | 253.08 | 112.83 | 110.11–126.40 | 252.01 | 317.67 |
| `adenine` | 167.22 | 70.50 | 69.35–88.82 | 166.20 | 209.77 |
| `Turing` | 617.11 | 206.36 | 205.17–254.13 | 615.88 | 770.43 |
| `identity` | 1,195.39 | 483.88 | 456.38–511.79 | 1,194.15 | 1,539.80 |
| `tion` | 2,597.15 | 1,406.21 | 1,390.20–1,406.90 | 2,575.61 | 3,226.11 |
| `absent` | 5.96 | 6.39 | 6.22–6.94 | 4.81 | 5.10 |
| Byte 0 | 6.06 | 6.80 | 6.06–6.93 | 5.00 | 5.50 |
| Byte 268435328 | 8.47 | 8.95 | 8.62–8.96 | 7.37 | 7.69 |
| Byte 536870784 | 6.24 | 6.92 | 6.60–7.45 | 5.17 | 5.59 |
| Byte 805306240 | 7.09 | 7.54 | 7.28–7.56 | 5.95 | 6.27 |
| Byte 1073741696 | 8.04 | 8.53 | 8.33–8.54 | 6.96 | 7.27 |
| Byte 1181167291 | 6.70 | 7.12 | 6.96–7.14 | 5.73 | 5.93 |

The miss and unique samples stayed serial. Bounded searches also stayed
serial and their median rose from 6.83 to 7.49 ms in the separate runs.
To check this difference, we repeated the twelve bounded queries twelve
times each on one pinned v2 archive, alternating which binary ran first
for each pair. All 144 response pairs were byte-identical. The medians
were 7.08 and 7.01 ms, with a median paired difference of +0.07 ms.
These runs do not establish a bounded-search speedup.

In a separate local concurrency check, four CLI processes each searched
one term (`Rutherford`, `entropy`, `Turing`, `identity`) exhaustively on
the same pinned v2 archive. We alternated binary order over four rounds.
Median time from launching the first process to all four completing was
1,366.55 ms before (1,345.28–2,555.84) and 543.37 ms after (536.98–546.71).
The JSON Lines outputs matched byte for byte. This mix includes one much
longer search and does not establish throughput under sustained load.

Candidate counts, index reads and QZT work matched the baseline for
every query. In separate untimed runs, we compared chunk IDs from each
range against a single-thread build of the same reader. Both used the
same chunks with zero repeats per query, totaling 41,564 decodes across
the 13 exhaustive queries and 175 across the 12 bounded queries.

## Search performance with the v2 index

Run the commands above at [7b2c39a](https://github.com/albert-einshutoin/memory-pager/tree/7b2c39a)
and at [54c24fa](https://github.com/albert-einshutoin/memory-pager/tree/54c24fa),
using each revision's own script. These results predate parallel decoding.
The script at `54c24fa` also rejects any exhaustive query whose cumulative
QZT decoding exceeds the input size. The baseline ran first. Each version built its own v2
archives with identical file sizes. No rebuild is needed to use the new
reader on existing v1 or v2 archives.

Each version passed 39 exhaustive searches (9,998,466 ordered offsets),
36 bounded searches and 24 partial reads. All 13 exhaustive queries
checked the same number of candidate blocks as before. On a separate
pinned v1 archive the new reader also matched all 3,332,822 offsets
across the 13 queries and seven 4 KiB reads.

The sum of the 13 per-query medians fell from 6,999.34 to 5,201.12 ms
(25.69% less time). Peak RSS across the 39 exhaustive searches fell
from 14.75 to 11.50 MiB. The median of the 36 bounded searches fell
from 7.946 to 6.715 ms. The times include faster hexadecimal encoding
of each hit digest, particularly relevant for `tion`. These are warm-cache
measurements on one host. Small differences can reflect scheduling.

| Query | Matches | Median before (ms) | Median after (ms) | Min–max after (ms) | Peak RSS after (MiB) |
| --- | ---: | ---: | ---: | ---: | ---: |
| `Rutherford` | 1,321 | 191.03 | 122.00 | 121.73–127.17 | 11.06 |
| `entropy` | 1,546 | 331.49 | 257.32 | 255.37–278.65 | 11.08 |
| `adenine` | 259 | 237.13 | 168.55 | 167.91–184.35 | 11.05 |
| `Turing` | 2,720 | 899.34 | 633.39 | 631.50–678.45 | 11.09 |
| `identity` | 9,143 | 1,491.72 | 1,314.90 | 1,216.44–1,360.08 | 11.50 |
| `tion` | 3,317,827 | 3,795.15 | 2,657.29 | 2,650.37–2,788.37 | 11.00 |
| `absent` | 0 | 6.40 | 6.01 | 5.70–6.08 | 10.47 |
| Byte 0 | 1 | 7.33 | 5.78 | 5.75–5.84 | 10.66 |
| Byte 268435328 | 1 | 9.19 | 8.34 | 8.27–8.39 | 10.80 |
| Byte 536870784 | 1 | 6.80 | 6.22 | 6.17–6.24 | 10.70 |
| Byte 805306240 | 1 | 7.91 | 6.81 | 6.64–6.89 | 10.63 |
| Byte 1073741696 | 1 | 8.67 | 7.90 | 7.77–8.01 | 10.73 |
| Byte 1181167291 | 1 | 7.18 | 6.60 | 6.59–6.61 | 10.70 |

The following totals cover one pass over the 13 exhaustive queries or
the 12 bounded queries. Index traffic excludes the 1,001,216 bytes of
metadata read at open. In a separate untimed run on one pinned v2 archive,
we logged page IDs and decoded sizes at each page read. We mapped each QZT
range to chunk IDs using the chunk table, checked the counts against QZT
metrics and counted repeated IDs within each query. Avoiding unnecessary
lookahead also reduces the number of distinct chunks touched.

| Work | Exhaustive before | Exhaustive after | Bounded before | Bounded after |
| --- | ---: | ---: | ---: | ---: |
| Index pages decoded | 716 | 664 | 619 | 567 |
| Index bytes decoded | 10,444,000 | 9,729,568 | 9,090,528 | 8,376,096 |
| Index bytes read | 7,386,033 | 6,901,344 | 6,408,815 | 5,924,126 |
| QZT chunks decoded | 50,936 | 41,564 | 260 | 175 |
| Repeat chunk decodes | 4,367 | 0 | 48 | 0 |
| QZT bytes decoded | 3,306,726,516 | 2,698,497,068 | 16,858,800 | 11,339,455 |

## Historical comparison of the v1 and v2 writers

These measurements predate the search changes above. They used the
[benchmark at 7b2c39a](https://github.com/albert-einshutoin/memory-pager/blob/7b2c39a/scripts/bench-archive.py)
with release binaries built from `cbe3b97` for v1 and `7b2c39a` for v2.
Each binary built its own archives. The v1
trials ran first. The two sets use the same fixture, host and measurement
method. Small timing differences can reflect scheduling and cache state.
After timing, a Clippy change to fixed-size row iteration in the writer
produced a byte-identical v2 index on rebuild. The final binary also
passed all 13 exhaustive queries and seven 4 KiB range comparisons on
each of the pinned v1 and v2 snapshots.

| Operation | Format | Runs | Median (ms) | Min–max (ms) | Peak RSS (MiB) |
| --- | --- | ---: | ---: | ---: | ---: |
| Build | v1 | 3 | 8,094.88 | 8,058.16–9,166.30 | 61.72 |
| Build | v2 | 3 | 7,549.70 | 7,542.85–7,551.47 | 68.80 |
| Bounded search | v1 | 36 | 6.90 | 5.28–26.63 | 10.89 |
| Bounded search | v2 | 36 | 7.46 | 5.98–15.15 | 10.73 |
| Partial read | v1 | 24 | 5.17 | 4.90–7.31 | 11.58 |
| Partial read | v2 | 24 | 5.37 | 5.07–7.57 | 12.98 |

For each version, all 36 bounded responses matched the reference offsets
and stop conditions and all 24 reads were byte-identical. The v2 index
occupied 116,192,817 bytes compared with 148,884,736 bytes for v1, a reduction
of 21.96%. With 443,857,042 bytes of QZT data and a 257-byte
catalog, the v2 archive occupied 560,050,116 bytes (47.41% of the source).
These are logical file sizes. Index size depends on posting density.
V2 uses additional build memory and can grow on incompressible bitmaps.
It read 1,001,216 bytes of index metadata at open, down from 1,232,128.
The bounded queries read another 38,069–1,360,426 index bytes for v2
and 24,576–1,137,152 for v1.

### Exhaustive results for the two writers

Both versions passed all 39 comparisons. Each trial returned 3,332,822
matches across 13 queries for a total of 9,998,466 offsets checked per
version. Sample labels give the original sampling position. Counts are
per trial. Timing includes writing the JSON Lines file.

| Query | Matches | Blocks v1 | Blocks v2 | Median v1 (ms) | Median v2 (ms) | Min–max v2 (ms) | Peak RSS v2 (MiB) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `Rutherford` | 1,321 | 626 | 615 | 177.70 | 177.50 | 175.74–178.06 | 11.86 |
| `entropy` | 1,546 | 1,266 | 1,150 | 346.98 | 326.55 | 319.06–331.35 | 12.36 |
| `adenine` | 259 | 1,097 | 756 | 314.09 | 225.81 | 224.30–226.13 | 11.45 |
| `Turing` | 2,720 | 3,757 | 3,733 | 909.87 | 893.57 | 891.81–908.41 | 12.67 |
| `identity` | 9,143 | 11,646 | 7,239 | 2,013.71 | 1,551.69 | 1,537.91–1,558.03 | 14.58 |
| `tion` | 3,317,827 | 18,024 | 18,021 | 3,767.13 | 3,756.03 | 3,687.30–3,855.00 | 16.09 |
| `absent` | 0 | 0 | 0 | 5.87 | 6.47 | 6.34–6.58 | 10.41 |
| Byte 0 | 1 | 1 | 1 | 6.00 | 6.93 | 6.59–7.24 | 10.58 |
| Byte 268435328 | 1 | 5 | 4 | 7.12 | 9.17 | 9.04–9.47 | 10.70 |
| Byte 536870784 | 1 | 1 | 1 | 5.68 | 6.87 | 6.83–7.15 | 10.64 |
| Byte 805306240 | 1 | 2 | 2 | 6.07 | 7.51 | 7.41–7.58 | 10.61 |
| Byte 1073741696 | 1 | 10 | 5 | 8.45 | 8.49 | 8.33–8.58 | 10.69 |
| Byte 1181167291 | 1 | 2 | 2 | 5.85 | 7.13 | 6.93–7.25 | 10.72 |

Across all 13 queries, checked blocks without a single match start fell
from 13,269 to 8,361 (36.99% fewer). Cumulative QZT decoding fell from
3,677,879,613 to 3,306,726,516 bytes. For `tion`, almost every block
contains a hit, so finer filtering saves little work. For long queries
that already select one block, decoding the index pages can add latency.
The tests do not measure cold-cache latency or competitors.
