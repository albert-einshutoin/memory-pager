"""Local paired retrieval check on the original BEIR scifact.zip. Python 3.11+."""
import argparse
from bisect import bisect_right
from contextlib import ExitStack
import hashlib
import json
import math
from pathlib import Path
import runpy
import statistics
import subprocess
import tempfile
import time
import zipfile

require = runpy.run_path(str(Path(__file__).with_name("bench-archive.py")))["require"]
SHA256 = "536e14446a0ba56ed1398ab1055f39fe852686ecad24a6306c80c490fa8e0165"


def prepare(dataset, path):
    with dataset.open("rb") as f:
        require(hashlib.file_digest(f, "sha256").hexdigest() == SHA256, "wrong SciFact fixture")
    starts, ids, gold = [], [], {}
    with zipfile.ZipFile(dataset) as z:
        with path.open("xb") as out, z.open("scifact/corpus.jsonl") as docs:
            for doc in map(json.loads, docs):
                starts.append(out.tell())
                ids.append(doc["_id"])
                out.write((doc["title"] + "\n" + doc["text"] + "\n\n").encode())
            starts.append(out.tell())
        with z.open("scifact/qrels/test.tsv") as labels:
            next(labels)
            for line in labels:
                q, doc, score = line.decode().split()
                require(int(score) == 1 and doc in ids, "invalid test judgment")
                gold.setdefault(q, set()).add(doc)
        with z.open("scifact/queries.jsonl") as queries:
            cases = [(q["text"], gold[q["_id"]]) for q in map(json.loads, queries) if q["_id"] in gold]
    require(len(set(ids)) == len(ids) == 5183 and len(cases) == len(gold) == 300
            and sum(map(len, gold.values())) == 339, "incomplete test set")
    return starts, ids, cases


def documents(hits, starts, ids, source):
    # Map each scored span to the document with the greatest byte overlap.
    # The wider citation can include adjacent, unrelated abstracts.
    ranked = []
    for hit in hits:
        lo = hit["offset"]
        length = hit["length"]
        a = hit["passage_offset"]
        b = a + hit["passage_length"]
        require(0 <= lo <= a < b <= lo + length <= starts[-1], "invalid citation")
        source.seek(lo)
        require(source.read(length) == hit["text"].encode(), "unverified citation")
        candidates = range(bisect_right(starts, a) - 1, bisect_right(starts, b - 1))
        i = max(candidates, key=lambda i: min(b, starts[i + 1]) - max(a, starts[i]))
        if ids[i] not in ranked:
            ranked.append(ids[i])
    return ranked


def metrics(results):
    def dcg(matches):
        return sum(1 / math.log2(i + 2) for i, hit in enumerate(matches[:10]) if hit)

    recall, ndcg, latencies, reads, decoded = [], [], [], [], []
    for ranked, gold, ms, size, volume in results:
        matches = [doc in gold for doc in ranked]
        recall.append(sum(matches[:5]) / len(gold))
        ndcg.append(dcg(matches) / dcg([True] * len(gold)))
        latencies.append(ms)
        reads.append(size)
        decoded.append(volume)
    latencies.sort()
    return dict(queries=len(results), recall_at_5=statistics.mean(recall),
                ndcg_at_10=statistics.mean(ndcg), median_ms=statistics.median(latencies),
                p95_ms=latencies[math.ceil(len(results) * .95) - 1],
                p99_ms=latencies[math.ceil(len(results) * .99) - 1],
                max_ms=latencies[-1], median_vector_read_bytes=statistics.median(reads),
                median_decoded_bytes=statistics.median(decoded), max_decoded_bytes=max(decoded),
                total_decoded_bytes=sum(decoded))


def no_regression(current, previous):
    return (all(current[k] >= previous[k] for k in ("recall_at_5", "ndcg_at_10"))
            and all(current[k] <= previous[k] for k in (
                "median_ms", "p95_ms", "max_ms", "median_vector_read_bytes",
                "median_decoded_bytes", "max_decoded_bytes", "total_decoded_bytes")))


def benchmark(binary, dataset, work, compare=None, hierarchical=False, compare_lexical=False):
    source = work / "corpus.txt"
    starts, ids, cases = prepare(dataset, source)
    cmd = [binary, "--store", work / "archive"]

    def build(*args):
        return json.loads(subprocess.check_output([*cmd, "archive", *args]))

    catalog = build("build", source)["catalog_blake3"]
    cmd.extend(["--expected-catalog-blake3", catalog])
    vectors = build("index-semantic")["index_blake3"]
    root = build("index-qzi")["qzi_root_blake3"]
    routes = build("index-routes", "--index-blake3", vectors)
    pin = routes["routes_blake3"]
    query = [*cmd, "archive", "semantic", "--index-blake3", vectors, "--qzi-root-blake3", root,
             "--limit", "20"]
    commands = {"full": query, "selective": query + ["--routes-blake3", pin]}
    if compare:
        commands["previous"] = [compare, *commands["selective"][1:]]
    if hierarchical:
        commands["selective"].append("--hierarchical")
        if compare_lexical:
            commands["previous"].append("--hierarchical")
    results = {key: [] for key in commands}
    budgets = {key: [] for key in commands}
    totals = {}
    with ExitStack() as stack:
        raw = stack.enter_context(source.open("rb"))
        children = {key: stack.enter_context(subprocess.Popen(
            command, stdin=subprocess.PIPE, stdout=subprocess.PIPE)) for key, command in commands.items()}
        order = list(children)
        try:
            for i, (text, gold) in enumerate([cases[0], *cases]):
                request = json.dumps(text).encode() + b"\n"
                paired = []
                for key in order:
                    selective = key != "full"
                    child = children[key]
                    t0 = time.perf_counter_ns()
                    child.stdin.write(request)
                    child.stdin.flush()
                    line = child.stdout.readline(256 * 1024)
                    ms = (time.perf_counter_ns() - t0) / 1e6
                    if compare_lexical and selective:
                        paired.append(line)
                    reply = json.loads(line)
                    total = routes["pages"] if selective else math.ceil(reply["rows"] / 8192)
                    count = reply["vector_pages_read"]
                    if hierarchical and key == "selective":
                        require(total <= 32 and reply["vector_pages_considered"] == total,
                                "the small SciFact index should keep all leaf centers")
                    require(reply["catalog_blake3"] == catalog and reply["index_blake3"] == vectors
                            and reply["qzi_root_blake3"] == root
                            and reply.get("routes_blake3") == (pin if selective else None)
                            and reply["embedder"] == "potion-base-8M" and reply["approximate"]
                            and 0 < len(reply["hits"]) <= 20
                            and reply["routes_open_bytes"] == (routes["routes_open_bytes"] if selective else 0)
                            and reply["vector_pages"] == total
                            and (math.ceil(total/3) <= count <= math.ceil(total/2) if selective else count == total),
                            "wrong mode or page budget")
                    require(totals.setdefault(key, total) == total, "changed page count")
                    ranked = documents(reply["hits"], starts, ids, raw)
                    if i:
                        budgets[key].append(count)
                        volume = reply["work"]["decoded_bytes"]
                        require(0 < volume <= starts[-1], "invalid QZT decode volume")
                        results[key].append((ranked, gold, ms, reply["vector_read_bytes"], volume))
                if compare_lexical:
                    require(paired[0] == paired[1], "paired search responses differ")
                order.append(order.pop(0))
            for child in children.values():
                child.stdin.close()
                require(not child.stdout.read(1) and child.wait() == 0, "search failed")
        finally:
            for child in children.values():
                if child.poll() is None:
                    child.kill()

    def report(key):
        counts = budgets[key]
        return dict(vector_pages=totals[key], min_pages_read=min(counts),
                    median_pages_read=statistics.median(counts), max_pages_read=max(counts),
                    **metrics(results[key]))

    full, selective = report("full"), report("selective")
    passed = (selective["min_pages_read"] < selective["max_pages_read"]
              and all(selective[key] > full[key] for key in ("recall_at_5", "ndcg_at_10"))
              and all(selective[key] < full[key] for key in ("median_ms", "p95_ms", "median_vector_read_bytes")))
    # PR #30 fixture, including both vector layouts and the complete disk QZI.
    stored = sum(path.stat().st_size for path in (work / "archive").iterdir() if path.is_file())
    passed &= stored <= 8_597_220
    result = dict(dataset_sha256=SHA256, documents=len(ids), source_bytes=starts[-1], store_bytes=stored,
                  hierarchical=hierarchical, compare_lexical=compare_lexical,
                  routes=routes, full=full, selective=selective)
    if compare:
        previous = result["previous"] = report("previous")
        passed &= no_regression(selective, previous)
        if hierarchical:
            if compare_lexical:
                passed &= selective["total_decoded_bytes"] <= 866_716_489
                passed &= selective["p99_ms"] < previous["p99_ms"]
            else:
                passed &= 5 * selective["total_decoded_bytes"] <= 4 * previous["total_decoded_bytes"]
            passed &= all(selective[key] < previous[key] for key in ("median_ms", "p95_ms", "max_ms"))
    return dict(**result, passed=passed)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary")
    parser.add_argument("dataset", type=Path)
    parser.add_argument("work_dir", type=Path)
    parser.add_argument("--compare", help="also time the previous clustered reader against the same store")
    parser.add_argument("--hierarchical", action="store_true", help="exercise the small-index boundary")
    parser.add_argument("--compare-lexical", action="store_true",
                        help="require identical responses and preserve the PR #33 QZT budget")
    args = parser.parse_args()
    if args.compare_lexical and not (args.compare and args.hierarchical):
        parser.error("--compare-lexical requires --compare and --hierarchical")
    with tempfile.TemporaryDirectory(dir=args.work_dir) as tmp:
        result = benchmark(args.binary, args.dataset, Path(tmp), args.compare, args.hierarchical,
                           args.compare_lexical)
        print(json.dumps(result, indent=2))
        if not result["passed"]:
            raise SystemExit("adaptive retrieval target missed")
