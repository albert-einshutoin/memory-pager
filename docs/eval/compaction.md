# Memory Pager tool history and OneComp formal-v1

On 2026-12-27, Memory Pager used **557 characters** for the eight LogHub
observations in one compacted transcript. The local OneComp 1.5.0 run used
**6,168**. Both recovered every original and sampled line. Memory Pager's
write latency was substantially higher on LogHub and the default generated
workload. The result supports a smaller initial request. It does not establish
a lower total cost, fewer model calls or better answers.

## Test boundary

The [reference instructions](https://github.com/FujitsuResearch/OneCompression/blob/b2c4bcf46eda847280258b30c3dcf95189da7e7c/benchmark/compaction/README.md)
report 6,392 characters and about 10 ms on a laptop. All comparisons below
use fresh runs of the [pinned runner](https://github.com/FujitsuResearch/OneCompression/blob/b2c4bcf46eda847280258b30c3dcf95189da7e7c/benchmark/compaction/run_benchmark.py).
The older [retrieval study](onecomp-formal-v1.md) created one context per
needle. The new `compact` subcommand measures one request for the entire
history.

- Same machine and local volume, macOS 27.0 arm64, 10 logical CPUs,
  Rust 1.96.0 release without default features, Python 3.13.5. Three fresh
  processes per implementation per workload. Memory Pager ran first in
  rounds one and three, OneComp first in round two. No cache flush.
- The two systems used the same bodies, order, commands, call keys, exit
  codes, tags, system and user text, seed 20260829 and zero recent outputs
  retained. Each call was recorded separately. The first call was retried.
- Both counters sum message content in Unicode characters. Neither counts
  JSON framing, tool schemas, actual provider tokens or subsequent recalls
  here. Memory Pager retains assistant commands and returns an exit code
  and recall key for each result. It does not supply an output summary.
  The two representations carry different information. A host must teach
  its model how to recall text. The CLI's whole-JSON guard is stricter.
- Memory Pager checked the compacted request once and called a local
  provider stub once. Timings include input-body checks, disk rechecks and
  the callback. Writes and reopening are separate. Memory Pager opened a
  fresh pinned snapshot before checking catalog pages of 13, all metadata,
  verified restoration and literal search.
- In **every run of both implementations**, occurrence counts matched,
  identical retries were idempotent, guard coverage, catalog completeness,
  byte reconstruction, checksum verification and sampled-needle recovery
  were 100%. Sequential reconstruction and the last indexed lookup succeeded.
  Needles are checked in restored text. This does not measure model recall.
  Memory Pager also verified the exact lookup range in the last output.
- Sequential timing covers the first whole output. Memory Pager pays for
  a verified decode and a reusable Unicode offset table, then borrows
  1,024-character slices in memory. OneComp makes separate service calls.
  Comparing per-slice latency or inferring RPC latency would be misleading.
  Literal lookup times cover a single query against an initialized archive.
  Memory Pager builds filters during writes and again on reopen.

## Measurements

Each time is in milliseconds, reported as the median of three run values.
Brackets give the observed minimum and maximum. Per-call p50 and p95 are
computed within each run before taking the median. The sample is too small
for tail-latency guarantees. All character counts were stable across runs.

| Workload | Input characters MP / OneComp | Budget | Compacted MP / OneComp | Dispatch MP | Dispatch OneComp |
| --- | ---: | ---: | ---: | ---: | ---: |
| LogHub 8 files | 2,079,346 / 2,079,346 | 24,000 | 557 / 6,168 | 0.550 [0.542, 0.682] | 1.323 [1.299, 1.416] |
| Default 48 × 8,000 | 386,693 / 386,693 | 24,000 | 4,267 / 8,072 | 0.733 [0.629, 0.773] | 4.489 [4.377, 4.528] |
| Scale 8 × 1,600,000 | 12,800,515 / 8,000,515 | 32,000 | 771 / 6,608 | 4.008 [3.900, 4.119] | 4.530 [4.442, 4.725] |

The [OneComp message projection](https://github.com/FujitsuResearch/OneCompression/blob/b2c4bcf46eda847280258b30c3dcf95189da7e7c/onecomp/compaction/adapters/messages.py)
defaults to 1,000,000 characters per message. This changes the scale
baseline despite identical original bodies. Exclude scale from comparisons
of compression ratios.

| Workload | System | Write p50 [range] | Write p95 | Restore p50 / p95 | Sequential [range] | Literal lookup [range] | Reopen |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| LogHub | MP | 60.12 [59.03, 85.49] | 83.19 | 0.332 / 0.545 | 0.251 [0.224, 0.278] | 0.330 [0.329, 0.363] | 22.27 |
| LogHub | OneComp | 10.13 [10.07, 10.26] | 39.48 | 0.827 / 1.284 | 7.211 [7.204, 7.348] | 2.200 [2.142, 2.244] | — |
| Default | MP | 37.76 [37.08, 38.89] | 42.85 | 0.052 / 0.058 | 0.052 [0.047, 0.060] | 0.038 [0.031, 0.038] | 11.15 |
| Default | OneComp | 1.882 [1.835, 1.885] | 19.63 | 0.093 / 0.115 | 0.385 [0.381, 0.386] | 0.429 [0.425, 0.430] | — |
| Scale | MP | 187.0 [185.1, 188.0] | 233.3 | 7.746 / 8.321 | 7.864 [7.841, 7.931] | 5.888 [5.824, 5.901] | 157.9 |
| Scale | OneComp | 313.6 [285.5, 321.4] | 348.2 | 15.46 / 16.33 | 75.63 [75.26, 76.29] | 13.10 [12.97, 13.13] | — |

## Reproduce

Use a private, stable fixture tree. Use the eight LogHub 2k files from
[logpai/loghub at dd61d09](https://github.com/logpai/loghub/tree/dd61d0952749ee7963bde24220d1be5ede023033)
with basenames Apache, BGL, HDFS, Hadoop, Linux, OpenSSH, Spark and Zookeeper
followed by `_2k.log`. Set `LOGHUB` to their directory and `ONECOMP` to a
checkout of FujitsuResearch/OneCompression at
`b2c4bcf46eda847280258b30c3dcf95189da7e7c` with its Python dependencies
available. The reference saves a SQLite archive containing the raw outputs.
Keep that directory private. Memory Pager removes its temporary store after
a normal return or a handled evaluation error. Relative file names, sizes
and hashes remain in its report. Do not use sensitive inputs.

```sh
set -eu
cargo build --release --locked --no-default-features --bins
work=$(mktemp -d)
export PYTHONPATH="$ONECOMP" MPLBACKEND=Agg
pair() {
  name=$1
  shift
  if [ "$round" = 2 ]; then
    python3 "$ONECOMP/benchmark/compaction/run_benchmark.py" --output-dir "$work/ref-$name-$round" "$@"
  fi
  target/release/memory-pager-eval compact --output-dir "$work/mp-$name-$round" "$@"
  if [ "$round" != 2 ]; then
    python3 "$ONECOMP/benchmark/compaction/run_benchmark.py" --output-dir "$work/ref-$name-$round" "$@"
  fi
}
for round in 1 2 3; do
  pair log --corpus "$LOGHUB"
  pair default
  pair scale --observations 8 --body-chars 1600000 --context-chars 32000
done
```

Compare `result.json` and `benchmark-results.json` only after checking
versions, parameters, quality gates and ordered file names. For this run,
the reference generator and sampler were also used independently to
check every command, length and sampled-needle SHA-256. Expected SHA-256
of the NUL-joined UTF-8 bodies in order follows.

| Input | SHA-256 |
| --- | --- |
| LogHub | `898e9aaf2383e8798f1f426eb806615151f25da0fe9ad2ed063b4221dac39ba5` |
| Default | `7572f81bb1e72cf320f868823e5d8372bfbec73ede4570a1489d8a8cc445f323` |
| Scale | `1fae7a3b85e14d8b11c62ef0868275a05e33652ca936360deb95be9641077aba` |

## Production checklist for a local host

Two additional local checks exercised the boundary separately from the
timings above. A run with `--observations 256 --body-chars 384 --context-chars
32000` restored 256/256 outputs and sampled needles, with 22,777 compacted
characters. Three simultaneous CLI histories used the same six keys in
different directories. Each restored its own Unicode text and rejected the
other histories' content and catalog pins. This checks directory separation
under a trusted caller. It does not test authorization between tenants.

| Priority | Requirement | Evidence or remaining work |
| --- | --- | --- |
| P0 | Atomic call and body, retry identity, stale writer refusal, backup and recovery | Implemented in the [history contract](../DESIGN.md#tool-history). Fault tests cover broken originals, retention edits and failed publication. Physical power loss on the intended filesystem still needs qualification. |
| P0 | Fail closed on bad input, unavailable originals, count failure and over-budget requests | SDK and CLI tests include original corruption during counting. A real provider still needs its tokenizer, completion reserve, recall tool and end-to-end envelope checks. |
| P0 | Confidentiality and lifecycle | Run under a private account with an isolated directory per history. The host owns redaction, authorization, encryption and destruction of old stores and backups. There is no shared-tenant service. |
| P1 | Bounded search and reconstruction | Verified UTF-8 chunks and newest exact match with a candidate limit. Opening a history reads and verifies the bodies. Check peak memory near the deployment limits. |
| P1 | Sustained write throughput | Every event syncs immutable files and reopens the proposed collection. Small writes remain expensive. Measure full-session latency and storage growth on the target volume before choosing a write SLO. |
| P1 | Task quality and operating cost | Run held-out agent tasks with real tool schemas. Count total tokens including recalls, answer correctness, failures and latency through the final response. No model or provider was contacted in this experiment. |
