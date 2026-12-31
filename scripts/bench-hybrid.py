"""Compare two pinned Memory Pager packed QZIs against a streaming byte oracle."""
import argparse
from contextlib import ExitStack
import hashlib
import json
import math
import os
from pathlib import Path
import runpy
import statistics
import struct
import tempfile

archive = runpy.run_path(str(Path(__file__).with_name("bench-archive.py")))
require = archive["require"]
BLOCK = 65536
TEST = "store::disk::archive::qzi::bench::packed_lookups"


def verify(row, query, offsets):
    """A start belongs to exactly one block, including at an overlapping suffix."""
    windows = row.pop("ranges")
    ends = {}
    for start, length in windows:
        require(start % BLOCK == 0 and start not in ends and start >= 0, "invalid block")
        require(length == min(archive["SIZE"] - start, BLOCK + len(query) - 1)
                and length >= len(query), "invalid candidate extent")
        ends[start] = start + length
    require(list(ends) == sorted(ends), "unordered candidates")
    offsets.seek(0)
    digest = hashlib.sha256()
    matched = set()
    crossings = 0
    while chunk := offsets.read(1 << 20):
        digest.update(chunk)
        for (pos,) in struct.iter_unpack("<Q", chunk):
            owner = pos - pos % BLOCK
            require(ends.get(owner, 0) >= pos + len(query), "missed candidate")
            crossings += pos + len(query) > owner + BLOCK
            matched.add(owner)
    require(row["verified_count"] * 8 == offsets.tell()
            and row["offset_sha256"] == digest.hexdigest(), "verified offsets differ")
    require(row["candidate_body_bytes"] == 0 and row["index_reads"] > 0, "unexpected I/O")
    row.update(candidates=len(ends), matching_blocks=len(matched), crossings=crossings,
               ranges_sha256=hashlib.sha256(json.dumps(windows).encode()).hexdigest())


def run(config, catalog, queries, offsets):
    binary, store, root = config
    samples = []
    def probe(trace):
        command = ["env", f"MEMORY_PAGER_TRACE_SEARCH={trace}",
                   f"MP_BENCH_STORE={store}", f"MP_BENCH_CATALOG={catalog}",
                   f"MP_BENCH_ROOT={root}", binary, "--ignored", "--nocapture", "--exact", TEST]
        with tempfile.TemporaryFile() as stdin:
            stdin.write(json.dumps([q.decode() for q in queries.values()]).encode())
            stdin.seek(0)
            data = archive["measure"](command, samples, stdin=stdin)
        return [json.loads(line[9:]) for line in data.splitlines() if line.startswith(b"MP_BENCH ")]

    timings, rows = probe(0), probe(1)
    for name, row, times in zip(queries, rows, timings, strict=True):
        require(len(times) == 10 and min(times) > 0, "incomplete timing samples")
        row["ns"] = times
        verify(row, queries[name], offsets[name])
    require(sum(r["crossings"] > 0 for r in rows[-5:-1]) == 4, "missing boundary controls")
    return dict(rows=rows, peak_rss=samples[0][1], verification_peak_rss=samples[1][1])


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("corpus", type=Path)
    parser.add_argument("catalog")
    for version in ("old", "new"):
        parser.add_argument("--" + version, nargs=3, metavar=("TEST_BINARY", "STORE", "QZI_ROOT"),
                            required=True)
    args = parser.parse_args()
    output = {"old": [], "new": []}
    with ExitStack() as stack:
        queries, offsets = archive["reference"](args.corpus, stack, Path(tempfile.gettempdir()))
        for version in ("old", "new", "new", "old", "old", "new"):
            output[version].append(run(getattr(args, version), args.catalog, queries, offsets))
    for runs in output.values():
        times = sorted(ns / 1e6 for trial in runs for row in trial["rows"] for ns in row["ns"])
        for trial in runs:
            for a, b in zip(output["old"][0]["rows"], trial["rows"], strict=True):
                require(a["ranges_sha256"] == b["ranges_sha256"], "candidate windows changed")
        runs[0]["pooled"] = dict(count=len(times), median_ms=statistics.median(times),
                                 p95_ms=times[math.ceil(.95 * len(times)) - 1], max_ms=times[-1])
    print(json.dumps(output))


if __name__ == "__main__":
    main()
