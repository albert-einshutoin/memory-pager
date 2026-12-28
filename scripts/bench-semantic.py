"""Measure the pinned, local Wikipedia semantic archive. No model or corpus download."""
import argparse
import hashlib
import json
import math
import os
from pathlib import Path
import runpy
import statistics
import subprocess
import sys
import time

archive = runpy.run_path(str(Path(__file__).with_name("bench-archive.py")))
require = archive["require"]
SIZE = archive["SIZE"]
ROOT = Path(__file__).resolve().parents[1] / "eval" / "archive"


def load_cases(path):
    cases = []
    for line in path.read_text(encoding="utf-8").splitlines():
        offset, length, question = line.split("\t")
        start, length = int(offset), int(length)
        require(0 <= start < start + length <= SIZE and question.strip(), "bad gold span")
        cases.append((start, start + length, question))
    return cases


def check(reply, case, source, args):
    start, end, _ = case
    require(reply["catalog_blake3"] == args.catalog and reply["index_blake3"] == args.index
            and reply["embedder"] == "potion-base-8M" and reply["approximate"], "wrong snapshot or model")
    require(len(reply["hits"]) <= 5 and reply["rows"] == 3_075_957, "unexpected search bounds")
    decoded = reply["work"]["decoded_bytes"]
    require(0 < decoded < SIZE, "expected partial QZT reads")
    ranks = [0, 0]
    for rank, hit in enumerate(reply["hits"], 1):
        lo, n = hit["offset"], hit["length"]
        p, m = hit["passage_offset"], hit["passage_length"]
        require(0 <= lo <= p < p + m <= lo + n <= SIZE and m <= 480 and n <= 2016, "bad citation")
        source.seek(lo)
        require(source.read(n) == hit["text"].encode("utf-8"), "source bytes differ")
        for i, (left, right) in enumerate(((lo, lo+n), (p, p+m))):
            if not ranks[i] and left <= start and end <= right:
                ranks[i] = rank
    return ranks, decoded


def report(results):
    ranks, decoded = zip(*results)
    cited, scored = zip(*ranks)
    return dict(questions=len(results), top1=cited.count(1), top5=sum(bool(r) for r in cited),
                scored_top5=sum(bool(r) for r in scored), ranks=cited,
                mrr5=statistics.mean(1/r if r else 0 for r in cited),
                median_decoded_bytes=statistics.median(decoded), max_decoded_bytes=max(decoded))


def run(args, source):
    dev = load_cases(ROOT / "questions.tsv")
    heldout = load_cases(ROOT / "heldout.tsv")
    test = load_cases(ROOT / "test.tsv")
    cases = dev + heldout + test
    require(len(dev) == 23 and len(heldout) == 12 and len(test) == 12, "incomplete question set")
    command = [args.binary, "--store", args.store, "--expected-catalog-blake3", args.catalog,
               "archive", "semantic", "--index-blake3", args.index]
    cold, latencies, expected, results = [], [], {}, {}
    probe = cases[0]
    for _ in range(3):
        line = archive["measure"]([*command, probe[2]], cold)
        check(json.loads(line), probe, source, args)
        require(expected.setdefault(probe, line) == line, "cold result changed")

    # Warm the process, then time one complete request and response at a time.
    with subprocess.Popen(command, stdin=subprocess.PIPE, stdout=subprocess.PIPE) as child:
        try:
            for round_no in range(4):
                order = [probe] if not round_no else cases if round_no % 2 else reversed(cases)
                for case in order:
                    request = json.dumps(case[2]).encode() + b"\n"
                    t0 = time.perf_counter_ns()
                    child.stdin.write(request)
                    child.stdin.flush()
                    line = child.stdout.readline(256 * 1024)
                    elapsed_ms = (time.perf_counter_ns() - t0) / 1e6
                    require(line.endswith(b"\n"), "incomplete response")
                    require(expected.setdefault(case, line) == line, "repeat result changed")
                    results[case] = check(json.loads(line), case, source, args)
                    if round_no:
                        latencies.append(elapsed_ms)
            child.stdin.close()
            require(not child.stdout.read(1), "extra result")
            _, status, usage = os.wait4(child.pid, 0)
            child.returncode = os.waitstatus_to_exitcode(status)
            require(child.returncode == 0, "search failed")
        except BaseException:
            child.kill()
            raise

    rss = usage.ru_maxrss * (1 if sys.platform == "darwin" else 1024)
    require(0 < rss < 256 * archive["MIB"], f"invalid process RSS or exceeded 256 MiB: {rss}")
    latencies.sort()
    return dict(catalog_blake3=args.catalog, index_blake3=args.index,
                development=report([results[c] for c in dev]),
                validation=report([results[c] for c in heldout]),
                test=report([results[c] for c in test]),
                cold=archive["summary"](cold), warm=dict(
                    count=len(latencies), max_rss_bytes=rss, min_ms=latencies[0],
                    median_ms=statistics.median(latencies), max_ms=latencies[-1],
                    p95_ms=latencies[math.ceil(0.95*len(latencies))-1]))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    for arg in ("binary", "corpus", "store", "catalog", "index"):
        parser.add_argument(arg)
    arguments = parser.parse_args()
    with open(arguments.corpus, "rb") as corpus:
        require(os.fstat(corpus.fileno()).st_size == SIZE and
                hashlib.file_digest(corpus, "sha256").hexdigest() == archive["SHA256"], "wrong corpus")
        print(json.dumps(run(arguments, corpus), indent=2))
