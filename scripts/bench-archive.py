"""Reproduce the 1 GiB Wikipedia archive benchmark on macOS or Linux.

Usage: python3 scripts/bench-archive.py MEMORY_PAGER CORPUS_TXT WORK_DIR [--import-qzt FILE BLAKE3]
Only the local fixture and a fresh temporary archive are accessed. No bodies
or sampled phrases are included in the resulting JSON report.
"""
import argparse
from contextlib import ExitStack
import filecmp
import hashlib
import json
import os
from pathlib import Path
import statistics
import struct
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


def reference(source, stack, work):
    """Spool every overlapping offset to disk, including matches across read boundaries."""
    queries = {word: word.encode() for word in [*WORDS, "tion"]}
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
        offsets = {k: stack.enter_context(tempfile.TemporaryFile(dir=work)) for k in queries}
        digest = hashlib.sha256()
        carry = b""
        total = 0
        while chunk := f.read(4 * MIB):
            digest.update(chunk)
            buf = carry + chunk
            for name, q in queries.items():
                pos = max(0, len(carry) - len(q) + 1)
                while True:
                    start = buf.find(q, pos)
                    if start < 0:
                        break
                    offsets[name].write(struct.pack("<Q", total - len(carry) + start))
                    pos = start + 1
            carry = buf[-255:]
            total += len(chunk)
        require(digest.hexdigest() == SHA256, "unexpected fixture digest")
    require(not offsets["absent"].tell(), "negative control found")
    for name in queries:
        if name.startswith("sample-"):
            require(offsets[name].tell() == 8, f"expected unique phrase for {name}")
        if name in WORDS or name == "tion":
            require(offsets[name].tell() > LIMIT * 8, f"expected repeated word for {name}")
    return queries, offsets


def measure(command, samples, output=None):
    start = time.perf_counter_ns()
    with subprocess.Popen(command, stdout=output or subprocess.PIPE) as child:
        data = child.stdout.read() if output is None else None
        _, status, usage = os.wait4(child.pid, 0)
        child.returncode = os.waitstatus_to_exitcode(status)
    elapsed = (time.perf_counter_ns() - start) / 1e6
    require(child.returncode == 0, "memory-pager command failed")
    rss = usage.ru_maxrss * (1 if sys.platform == "darwin" else 1024)
    require(0 < rss < 256 * MIB, f"invalid or excessive child RSS: {rss}")
    samples.append((elapsed, rss, (usage.ru_utime + usage.ru_stime) * 1000))
    return data


def summary(samples):
    times, rss, cpu = zip(*samples)
    return dict(count=len(times), min_ms=min(times), median_ms=statistics.median(times),
                max_ms=max(times), max_rss_bytes=max(rss), median_cpu_ms=statistics.median(cpu))


def verify_stream(output, expected, query, pin, name):
    output.seek(0)
    expected.seek(0)
    total = 0
    hit_blocks = 0
    previous = None
    while raw := expected.read(8):
        hit = json.loads(output.readline())
        if hit["offset"] != struct.unpack("<Q", raw)[0] or hit["length"] != len(query):
            raise RuntimeError(f"{name} mismatch at hit {total}")
        block = hit["offset"] // 65536
        if block != previous:
            hit_blocks += 1
            previous = block
        total += 1
    result = json.loads(output.readline())["summary"]
    require(not output.read(1), f"trailing data for {name}")
    require(result["hits"] == total and result["stop_reason"] is None, name)
    require(result["catalog_blake3"] == pin, "wrong snapshot")
    require(result["status"] == ("evidence" if total else "unknown"), name)
    require(result["work"]["decoded_bytes"] <= SIZE, f"excessive decoding for {name}")
    require(hit_blocks <= result["blocks_checked"] <= (SIZE + 65535) // 65536, name)
    if name in ("identity", "adenine", "tion"):
        require(result["blocks_checked"] > 256, f"did not exceed candidate limit for {name}")
    if name == "tion":
        require(total > 1_000_000, "expected a high-volume result stream")
    return result, hit_blocks


def main(binary, source, work, stack, import_qzt=None):
    require(sys.platform in ("darwin", "linux"), "requires macOS or Linux wait4")
    queries, offsets = reference(source, stack, work)
    ranges = [(0, 512), (65535, 512), (SIZE // 2, MIB), (SIZE - 512, 512)]
    ranges.extend((n - 128, 512) for n in BOUNDARIES)
    with source.open("rb") as f:
        expected = {}
        for pos, length in ranges:
            f.seek(pos)
            expected[pos] = f.read(length)

    builds, searches, restores, repairs = [], [], [], []
    details = {}
    streams = {k: [] for k in queries}
    complete = {}
    for trial in range(3):
        with tempfile.TemporaryDirectory(dir=work) as archive:
            cmd = [binary, "--store", archive, "archive"]
            create = ["import", import_qzt[0], "--blake3", import_qzt[1]] if import_qzt else ["build", source]
            receipt = json.loads(measure(cmd + create, builds))
            require(receipt["source_bytes"] == SIZE, "wrong input size")
            pin = receipt["catalog_blake3"]
            sizes = {p.name: p.stat().st_size for p in Path(archive).iterdir()}
            cmd += ["--expected-catalog-blake3", pin]
            if import_qzt:
                store = Path(archive)
                index = store / "blocks.bin"
                previous = index.rename(store / "held.bin")
                require(json.loads(measure(cmd + ["reindex"], repairs)) == receipt, "receipt changed")
                require(receipt["qzt_blake3"] == import_qzt[1], "wrong QZT digest")
                require(filecmp.cmp(import_qzt[0], store / "evidence.qzt", shallow=False), "QZT changed")
                require(filecmp.cmp(previous, index, shallow=False), "index changed")
            for name, query in queries.items():
                with tempfile.TemporaryFile(dir=work) as output:
                    measure(cmd + ["search", "--all", "--", query.decode()], streams[name], output)
                    report, matched = verify_stream(output, offsets[name], query, pin, name)
                    complete[name] = dict(hits=report["hits"], blocks=report["blocks_checked"],
                                          empty_candidates=report["blocks_checked"] - matched,
                                          index_open_bytes=report["index_open_bytes"],
                                          index_query_bytes=report["index_query_bytes"],
                                          **report["work"], **summary(streams[name]))
                if name == "tion":
                    continue  # Extra output stress case, outside the original top-three benchmark.
                args = ["search", "--limit", str(LIMIT), "--", query.decode()]
                result = json.loads(measure(cmd + args, searches))
                offsets[name].seek(0)
                want = [x for x, in struct.iter_unpack("<Q", offsets[name].read(8 * (LIMIT + 1)))]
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
    setup = {"import": summary(builds), "reindex": summary(repairs)} if import_qzt else {"build": summary(builds)}
    print(json.dumps(dict(source_bytes=SIZE, source_sha256=SHA256, sizes=sizes,
                          **setup, search=summary(searches),
                          read=summary(restores), queries=details, complete=complete), indent=2))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    for arg in ("binary", "source", "work"):
        parser.add_argument(arg, type=Path)
    parser.add_argument("--import-qzt", nargs=2, metavar=("FILE", "BLAKE3"))
    args = parser.parse_args()
    with ExitStack() as files:
        main(args.binary.resolve(strict=True), args.source.resolve(strict=True),
             args.work.resolve(strict=True), files, args.import_qzt)
