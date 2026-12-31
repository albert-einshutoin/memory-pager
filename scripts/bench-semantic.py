"""Measure the pinned, local Wikipedia semantic archive. No model or corpus download."""
import argparse
from contextlib import ExitStack, contextmanager
from copy import copy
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
PANELS = {
    "independent": "45447940c4698f263e67f23b8f0e8f5dcac0673cfc9d99d631a0dedfbc67b694",
    "replication": "c16b63238bce2b2e5183ff6373b25eb30795cf49250f3b3ad175df7a84fc752b",
    "disk-qzi": "28d533f575376c6ff263dac3422865126bfe9163c4ca84bc9b250c7f21634209",
    "scored": "119ec17e22092560875d732f73fcb4b27975a1ca50e18125b1ba42761cf0dbf8",
    "scored-replication": "b7959ef1151b8afbc3c6a0f85b5bd3f6cca69cd05f59dd1ff8d282b293f75a24",
}
SCORED_PANELS = {"scored", "scored-replication"}


def load_cases(path, digest=None):
    raw = path.read_bytes()
    if digest:
        require(hashlib.sha256(raw).hexdigest() == digest, "panel changed")
    cases = []
    for line in raw.decode("utf-8").splitlines():
        offset, length, question = line.split("\t")
        start, length = int(offset), int(length)
        require(0 <= start < start + length <= SIZE and question.strip(), "bad gold span")
        cases.append((start, start + length, question))
    return cases


def check(reply, case, source, args, root=None):
    require(reply.get("qzi_root_blake3") == root, "unexpected QZI root")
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
    top5 = sum(bool(r) for r in cited)
    scored_top5 = sum(bool(r) for r in scored)
    return dict(questions=len(results), top1=cited.count(1), top5=top5, recall_at_5=top5/len(cited),
                scored_top5=scored_top5, scored_recall_at_5=scored_top5/len(scored),
                ranks=cited, scored_ranks=scored,
                mrr5=statistics.mean(1/r if r else 0 for r in cited),
                median_decoded_bytes=statistics.median(decoded), max_decoded_bytes=max(decoded),
                total_decoded_bytes=sum(decoded))


@contextmanager
def session(args, source, binary, sets, summary, root):
    command = [binary, "--store", args.store, "--expected-catalog-blake3", args.catalog,
               "archive", "semantic", "--index-blake3", args.index]
    if root:
        command.extend(["--qzi-root-blake3", root])
        summary["qzi_root_blake3"] = root
        summary["qzi_bytes"] = (Path(args.store) / f"trigrams-{root}.qzi").stat().st_size
    if args.routes_blake3:
        command.extend(["--routes-blake3", args.routes_blake3])
        if args.hierarchical:
            command.append("--hierarchical")
        summary["routes_blake3"] = args.routes_blake3
        path = Path(args.store) / f"routes-{args.routes_blake3}.bin"
        summary["routes_bytes"] = path.stat().st_size
        with path.open("rb") as f:
            f.seek(-4, 2)
            pages = int.from_bytes(f.read(4), "little")
        summary["vector_pages"] = pages
        summary["routes_open_bytes"] = 76 + pages * (40 + 256 * 4)
    reads, budgets = [], []
    summary["vector_bytes"] = (Path(args.store) / f"semantic-{args.index}.bin").stat().st_size
    base = sum((Path(args.store) / name).stat().st_size
               for name in ("catalog.json", "blocks.bin", "evidence.qzt"))
    summary["active_bytes"] = (base + summary.get("qzi_bytes", 0)
                               + summary.get("routes_bytes", summary["vector_bytes"]))
    summary["store_bytes"] = sum(p.stat().st_size for p in Path(args.store).iterdir() if p.is_file())
    cold, latencies, expected, results = [], [], {}, {}
    probe = next(iter(sets.values()))[0]
    for _ in range(3):
        line = archive["measure"]([*command, probe[2]], cold)
        check(json.loads(line), probe, source, args, root)
        require(expected.setdefault(probe, line) == line, "cold result changed")

    # Warm the process, then time one complete request and response at a time.
    with subprocess.Popen(command, stdin=subprocess.PIPE, stdout=subprocess.PIPE) as child:
        def send(case, timed):
            request = json.dumps(case[2]).encode() + b"\n"
            t0 = time.perf_counter_ns()
            child.stdin.write(request)
            child.stdin.flush()
            line = child.stdout.readline(256 * 1024)
            elapsed_ms = (time.perf_counter_ns() - t0) / 1e6
            require(line.endswith(b"\n"), "incomplete response")
            require(expected.setdefault(case, line) == line, "repeat result changed")
            reply = json.loads(line)
            results[case] = check(reply, case, source, args, root)
            require(reply.get("routes_blake3") == args.routes_blake3, "unexpected routes pin")
            if args.routes_blake3:
                require(reply["routes_open_bytes"] == summary["routes_open_bytes"]
                        and reply["vector_pages"] == pages and 0 < reply["vector_pages_read"] < pages
                        and 0 < reply["vector_read_bytes"] < summary["vector_bytes"], "invalid selective reads")
                considered = reply["vector_pages_considered"] if args.hierarchical else pages
                if args.hierarchical:
                    require(0 < considered <= math.ceil(pages * .52), "hierarchy did not prune enough pages")
                require(math.ceil(considered / 3) <= reply["vector_pages_read"] <= math.ceil(considered / 2),
                        "out of bounds page budget")
                if timed:
                    budgets.append(reply["vector_pages_read"])
                    reads.append(reply["vector_read_bytes"])
            elif args.compare_routes:
                require(reply["vector_read_bytes"] == summary["vector_bytes"]
                        and reply["routes_open_bytes"] == 0
                        and reply["vector_pages"] == reply["vector_pages_read"] == 376,
                        "expected full baseline")
                summary.update(vector_pages=376, vector_pages_read=376)
            if timed:
                latencies.append(elapsed_ms)
            if args.compare_index_blake3:
                read = reply.pop("vector_read_bytes", None)
                if binary == args.binary or read is not None:
                    require(read == summary["vector_bytes"], "incorrect vector byte count")
                del reply["index_blake3"], reply["qzi_root_blake3"]
                for key in ("vector_pages", "vector_pages_read", "vector_pages_considered", "routes_open_bytes"):
                    reply.pop(key, None)
                return reply
            return line

        try:
            send(probe, False)
            yield send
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
    if reads:
        summary.update(min_pages_read=min(budgets), median_pages_read=statistics.median(budgets),
                       max_pages_read=max(budgets), median_vector_read_bytes=statistics.median(reads),
                       max_vector_read_bytes=max(reads))
    summary.update(catalog_blake3=args.catalog, index_blake3=args.index,
                   **{name: report([results[c] for c in group]) for name, group in sets.items()},
                   cold=archive["summary"](cold), warm=dict(
                       count=len(latencies), max_rss_bytes=rss, min_ms=latencies[0],
                       median_ms=statistics.median(latencies), max_ms=latencies[-1],
                       p95_ms=latencies[math.ceil(0.95*len(latencies))-1],
                       p99_ms=latencies[math.ceil(0.99*len(latencies))-1]))


def run(args, source, sets, *binaries, history=None):
    cases = [case for group in sets.values() for case in group]
    reports = sets | (history or {})
    summaries = [{} for _ in binaries]
    with ExitStack() as stack:
        # A format comparison pins both stores' sidecars. The earlier QZI
        # ablation shares one vector file and only pins QZI on the candidate.
        clients = []
        for binary, summary in zip(binaries, summaries, strict=True):
            cfg = copy(args)
            if len(binaries) == 2 and not clients:
                cfg.hierarchical = args.compare_hierarchical
                cfg.index = args.compare_index_blake3 or args.index
                if args.compare_snapshot:
                    (cfg.store, cfg.catalog, cfg.index, cfg.qzi_root_blake3,
                     cfg.routes_blake3) = args.compare_snapshot
                if not args.routes_blake3:
                    cfg.qzi_root_blake3 = args.compare_qzi_root_blake3
                if args.panel not in SCORED_PANELS:
                    cfg.routes_blake3 = None
            clients.append(stack.enter_context(session(cfg, source, binary, reports, summary, cfg.qzi_root_blake3)))
        # Pair each question on the same host without overlapping work.
        # Balance first access to cached files across the two processes.
        for order in (cases, reversed(cases), cases):
            for case in order:
                replies = [send(case, True) for send in clients]
                if args.compare_index_blake3 or args.compare_lexical:
                    require(replies[0] == replies[1], "paired search responses differ")
                clients.reverse()
        # Check earlier questions once, outside the timed panel. Keep the
        # same reader processes, pins, byte oracle and peak RSS limit.
        if history:
            for group in history.values():
                for case in group:
                    replies = [send(case, False) for send in clients]
                    if args.compare_lexical:
                        require(replies[0] == replies[1], "historical search responses differ")
    return summaries


def scored_gate(candidate, baseline, panel, hierarchical):
    # Even when rebuilding from identical source blocks, compare against the
    # PR #30 footprint so that a larger repack cannot pass by construction.
    group = candidate[panel]
    return (group["scored_top5"] * 100 >= 95 * group["questions"]
            and group["scored_top5"] >= baseline[panel]["scored_top5"]
            and candidate["active_bytes"] <= 801_379_076
            and candidate["store_bytes"] <= 955_939_470
            and candidate["median_vector_read_bytes"] <= baseline["median_vector_read_bytes"]
            and candidate["max_vector_read_bytes"] <= baseline["max_vector_read_bytes"]
            and (not hierarchical or 10 * candidate["median_vector_read_bytes"]
                 <= 7 * baseline["median_vector_read_bytes"]))


def preserves_ranks(new, old):
    return all(all(not before or 0 < after <= before for before, after in zip(old[k], new[k], strict=True))
               for k in ("ranks", "scored_ranks"))


def decode_gate(candidate, baseline, panel):
    new, old = candidate[panel], baseline[panel]
    return (all(new[key] < old[key] for key in (
                "median_decoded_bytes", "max_decoded_bytes", "total_decoded_bytes"))
            and candidate["warm"]["max_ms"] < baseline["warm"]["max_ms"]
            and preserves_ranks(new, old))


def benchmark(args, source):
    previous = dict(development=load_cases(ROOT / "questions.tsv"),
                    validation=load_cases(ROOT / "heldout.tsv"),
                    test=load_cases(ROOT / "test.tsv"))
    require([len(cases) for cases in previous.values()] == [23, 12, 12], "incomplete question set")
    if not args.compare:
        return run(args, source, previous, args.binary)[0]

    seen = {block for group in previous.values() for start, end, _ in group
            for block in range(start // 65536, (end - 1) // 65536 + 1)}
    panel = args.panel or "replication"
    for name, digest in PANELS.items():
        cases = load_cases(ROOT / f"{name}.tsv", digest)
        require(len(cases) == len({q for _, _, q in cases}) == 40, "incomplete panel")
        for start, end, _ in cases:
            if name in SCORED_PANELS:
                require(end - start <= 480, "label exceeds scored passage limit")
            blocks = set(range(start // 65536, (end - 1) // 65536 + 1))
            require(seen.isdisjoint(blocks), "shared gold block")
            seen.update(blocks)
        if name == panel:
            break
        if name not in SCORED_PANELS:
            previous[name] = cases
    history = previous if args.check_history else {}
    baseline, candidate = run(args, source, {panel: cases}, args.compare, args.binary, history=history)
    passed = (candidate[panel]["top5"] * 100 >= 95 * len(cases)
              and all(candidate["warm"][key] <= baseline["warm"][key]
                      for key in ("median_ms", "p95_ms")))
    if args.compare_index_blake3:
        passed &= all(candidate[key] < baseline[key] for key in ("vector_bytes", "qzi_bytes"))
        passed &= candidate["warm"]["median_ms"] < baseline["warm"]["median_ms"]
    if args.routes_blake3:
        passed &= all(candidate["warm"][key] < baseline["warm"][key]
                      for key in ("median_ms", "p95_ms"))
        passed &= candidate[panel]["top5"] >= baseline[panel]["top5"]
        passed &= candidate["min_pages_read"] < candidate["max_pages_read"]
        passed &= candidate["max_vector_read_bytes"] + candidate["routes_open_bytes"] < baseline["vector_bytes"]
    if panel in SCORED_PANELS:
        passed &= scored_gate(candidate, baseline, panel, args.hierarchical and not args.compare_hierarchical)
    if args.compare_lexical:
        # Exact response equality above includes physical QZT work.
        limit = {"scored-replication": 637_578_619, "scored": 692_872_938}
        passed &= candidate[panel]["total_decoded_bytes"] <= limit[panel]
        passed &= all(candidate["warm"][key] < baseline["warm"][key]
                      for key in ("p99_ms", "max_ms"))
    elif args.compare_hierarchical:
        passed &= decode_gate(candidate, baseline, panel)
        passed &= all(preserves_ranks(candidate[key], baseline[key]) for key in history)
        if args.compare_snapshot:
            passed &= 5 * candidate[panel]["total_decoded_bytes"] <= 4 * baseline[panel]["total_decoded_bytes"]
    return dict(panel_sha256=digest, hierarchical=args.hierarchical, compare_lexical=args.compare_lexical,
                compare_hierarchical=args.compare_hierarchical, baseline=baseline,
                candidate=candidate, passed=passed)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    for arg in ("binary", "corpus", "store", "catalog", "index"):
        parser.add_argument(arg)
    parser.add_argument("--qzi-root-blake3", help="pin the candidate's optional disk QZI")
    parser.add_argument("--routes-blake3", help="selective reads on both sides for scored panels, candidate only otherwise")
    parser.add_argument("--compare", metavar="BASELINE",
                        help="compare on a frozen panel (default: replication)")
    parser.add_argument("--compare-index-blake3", help="baseline vector pin for lossless comparison")
    parser.add_argument("--compare-qzi-root-blake3", help="baseline QZI pin for lossless comparison")
    parser.add_argument("--panel", choices=PANELS, help="select a frozen panel with --compare")
    parser.add_argument("--hierarchical", action="store_true", help="require 30% lower median vector reads against clustered baseline")
    parser.add_argument("--compare-hierarchical", action="store_true",
                        help="also use hierarchy on baseline and require less decoding and lower maximum latency")
    parser.add_argument("--check-history", action="store_true",
                        help="also require no citation or scored rank loss on the 167 earlier questions")
    parser.add_argument("--compare-lexical", action="store_true",
                        help="compare identical hierarchical responses on the same compact archive")
    parser.add_argument("--compare-snapshot", nargs=5, metavar=("STORE", "CATALOG", "INDEX", "QZI", "ROUTES"),
                        help="compare with a separately pinned layout and require at least 20%% less decoding")
    arguments = parser.parse_args()
    if arguments.compare_lexical:
        if arguments.compare_snapshot or arguments.compare_hierarchical:
            parser.error("--compare-lexical is a separate same-layout comparison")
        arguments.compare_hierarchical = True
    if arguments.compare_snapshot:
        if not arguments.compare_hierarchical:
            parser.error("--compare-snapshot requires --compare-hierarchical")
        # Includes the digest of each original 64 KiB block and the search bitmap.
        def fingerprint(store):
            with (Path(store) / "blocks.bin").open("rb") as f:
                return hashlib.file_digest(f, "sha256").digest()

        require(fingerprint(arguments.store) == fingerprint(arguments.compare_snapshot[0]),
                "different source blocks or bitmap")
    if arguments.check_history and not arguments.compare_hierarchical:
        parser.error("--check-history requires --compare-hierarchical")
    if arguments.compare_hierarchical and not (arguments.compare and arguments.hierarchical):
        parser.error("--compare-hierarchical requires --compare and --hierarchical")
    if arguments.hierarchical and arguments.panel not in SCORED_PANELS:
        parser.error("--hierarchical requires a paired scored panel")
    arguments.compare_routes = bool(arguments.routes_blake3 and arguments.compare)
    if arguments.routes_blake3 and (arguments.compare_index_blake3 or arguments.compare_qzi_root_blake3):
        parser.error("routing comparisons require the same indexes on both sides")
    if (arguments.compare_index_blake3 or arguments.compare_qzi_root_blake3) and not all((
            arguments.compare, arguments.qzi_root_blake3, arguments.compare_index_blake3,
            arguments.compare_qzi_root_blake3)):
        parser.error("lossless comparison requires --compare and both sets of pins")
    if arguments.panel == "disk-qzi" and not arguments.qzi_root_blake3:
        parser.error("disk-qzi requires --qzi-root-blake3")
    if arguments.panel in SCORED_PANELS and not (arguments.qzi_root_blake3 and arguments.routes_blake3):
        parser.error("scored panels require --qzi-root-blake3 and --routes-blake3")
    if arguments.panel and not arguments.compare:
        parser.error("--panel requires --compare")
    with open(arguments.corpus, "rb") as corpus:
        require(os.fstat(corpus.fileno()).st_size == SIZE and
                hashlib.file_digest(corpus, "sha256").hexdigest() == archive["SHA256"], "wrong corpus")
        result = benchmark(arguments, corpus)
        print(json.dumps(result, indent=2))
        if arguments.compare and not result["passed"]:
            sys.exit("recall, latency or index size target missed")
