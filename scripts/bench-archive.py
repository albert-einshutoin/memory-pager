"""Reproduce the 1 GiB Wikipedia archive benchmark on macOS or Linux.

Usage: python3 scripts/bench-archive.py MEMORY_PAGER CORPUS_TXT WORK_DIR
Only the local fixture and a fresh temporary archive are accessed. No bodies
or sampled phrases are included in the resulting JSON report.
"""
import hashlib
import json
import os
from pathlib import Path
import statistics
import subprocess
import sys
import tempfile
import time

SHA256 = "a945452eb8dc4b9b0f31ebdb36786f25eb1373fd8f1f3b7cde0089c511c8309b"
SIZE = 1_181_167_547
MIB = 1 << 20
BOUNDARIES = [n * 256 * MIB for n in range(1, 5)]
WORDS = ["Rutherford", "entropy", "adenine", "Turing", "identity"]
LIMIT = 3


def require(ok, message):
    if not ok:
        raise RuntimeError(message)


def reference(source):
    """Independent streaming byte oracle. Keep only the first limit+1 offsets."""
    queries = {word: word.encode() for word in WORDS}
    queries["absent"] = b"memory-pager-negative-control-36f8d06"
    with source.open("rb") as f:
        require(os.fstat(f.fileno()).st_size == SIZE, "unexpected fixture length")
        for pos in [0, *(n - 128 for n in BOUNDARIES), SIZE - 256]:
            f.seek(pos)
            raw = f.read(256)
            # Only trim split Unicode scalars at either edge.
            phrase = raw.decode("utf-8", errors="ignore").encode()
            require(phrase in raw and len(phrase) >= 250, "invalid UTF-8 sample")
            queries[f"sample-{pos}"] = phrase

        f.seek(0)
        offsets = {k: [] for k in queries}
        digest = hashlib.sha256()
        carry = b""
        total = 0
        while chunk := f.read(4 * MIB):
            digest.update(chunk)
            buf = carry + chunk
            for name, q in queries.items():
                pos = max(0, len(carry) - len(q) + 1)
                while len(offsets[name]) <= LIMIT:
                    start = buf.find(q, pos)
                    if start < 0:
                        break
                    offsets[name].append(total - len(carry) + start)
                    pos = start + 1
            carry = buf[-255:]
            total += len(chunk)
        require(digest.hexdigest() == SHA256, "unexpected fixture digest")
    require(not offsets["absent"], "negative control found")
    for name in queries:
        if name.startswith("sample-"):
            require(len(offsets[name]) == 1, f"expected unique phrase for {name}")
        if name in WORDS:
            require(len(offsets[name]) > LIMIT, f"expected repeated word for {name}")
    return queries, offsets


def measure(command, samples):
    start = time.perf_counter_ns()
    with subprocess.Popen(command, stdout=subprocess.PIPE) as child:
        data = child.stdout.read()
        _, status, usage = os.wait4(child.pid, 0)
        child.returncode = os.waitstatus_to_exitcode(status)
    elapsed = (time.perf_counter_ns() - start) / 1e6
    require(child.returncode == 0, "memory-pager command failed")
    rss = usage.ru_maxrss * (1 if sys.platform == "darwin" else 1024)
    require(0 < rss < 256 * MIB, f"invalid or excessive child RSS: {rss}")
    samples.append((elapsed, rss))
    return data


def summary(samples):
    times, rss = zip(*samples)
    return dict(count=len(times), min_ms=min(times), median_ms=statistics.median(times),
                max_ms=max(times), max_rss_bytes=max(rss))


def main(binary, source, work):
    require(sys.platform in ("darwin", "linux"), "requires macOS or Linux wait4")
    queries, offsets = reference(source)
    ranges = [(0, 512), (65535, 512), (SIZE // 2, MIB), (SIZE - 512, 512)]
    ranges.extend((n - 128, 512) for n in BOUNDARIES)
    with source.open("rb") as f:
        expected = {}
        for pos, length in ranges:
            f.seek(pos)
            expected[pos] = f.read(length)

    builds, searches, restores = [], [], []
    details = {}
    for trial in range(3):
        with tempfile.TemporaryDirectory(dir=work) as archive:
            cmd = [binary, "--store", archive, "archive"]
            receipt = json.loads(measure(cmd + ["build", source], builds))
            require(receipt["source_bytes"] == SIZE, "wrong input size")
            pin = receipt["catalog_blake3"]
            sizes = {p.name: p.stat().st_size for p in Path(archive).iterdir()}
            cmd += ["--expected-catalog-blake3", pin]
            for name, query in queries.items():
                args = ["search", "--limit", str(LIMIT), "--", query.decode()]
                result = json.loads(measure(cmd + args, searches))
                want = offsets[name]
                hits = result["hits"]
                require(result["catalog_blake3"] == pin, "wrong snapshot")
                require(result["status"] == ("evidence" if want else "unknown"), name)
                stop = "hit_limit" if len(want) > LIMIT else None
                require(result["stop_reason"] == stop, f"unexpected cap for {name}")
                require([h["offset"] for h in hits] == want[:LIMIT], name)
                require(all(h["length"] == len(query) for h in hits), name)
                require(result["work"]["decoded_bytes"] < SIZE, "full decode")
                details[name] = dict(hits=len(hits), stop=stop,
                                     index_open_bytes=result["index_open_bytes"],
                                     index_query_bytes=result["index_query_bytes"],
                                     **result["work"])
            for pos, length in ranges:
                data = measure(cmd + ["read", str(pos), str(length)], restores)
                require(data == expected[pos], f"range mismatch at {pos}")
        print(f"trial {trial + 1} complete", file=sys.stderr)
    print(json.dumps(dict(source_bytes=SIZE, source_sha256=SHA256, sizes=sizes,
                          build=summary(builds), search=summary(searches),
                          read=summary(restores), queries=details), indent=2))


if __name__ == "__main__":
    main(*(Path(arg).resolve(strict=True) for arg in sys.argv[1:]))
