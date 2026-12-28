"""Local model startup, whole-process RSS and steady latency on eval/ja (macOS/Linux)."""
import json
import os
from pathlib import Path
import statistics
import subprocess
import sys
import tempfile
import time

SCHEMA = "memory-pager/v1"
BUDGET = 256


def trial(command, pin, tokenizer, cases):
    def lookup(query):
        line = {"schema": SCHEMA, "request": {"op": "context", "query": query}}
        proc.stdin.write((json.dumps(line, ensure_ascii=False) + "\n").encode())
        proc.stdin.flush()
        row = json.loads(proc.stdout.readline())
        if row["schema"] != SCHEMA or row["catalog_blake3"] != pin:
            raise RuntimeError("wrong response")
        ctx = row["result"]
        if ctx["used_tokens"] > BUDGET or ctx["verified"] != bool(ctx["snippets"]):
            raise RuntimeError("invalid budget or verification status")
        return ctx

    args = [*command, "--expected-catalog-blake3", pin, "api",
            "--budget-tokens", str(BUDGET), "--tokenizer", tokenizer]
    warm, tokens, hits = [], [], 0
    start = time.perf_counter_ns()
    with subprocess.Popen(args, stdin=subprocess.PIPE, stdout=subprocess.PIPE) as proc:
        lookup(cases[0][0])
        first = (time.perf_counter_ns() - start) / 1e6
        for question, expected in cases:
            start = time.perf_counter_ns()
            ctx = lookup(question)
            warm.append((time.perf_counter_ns() - start) / 1e6)
            tokens.append(ctx["used_tokens"])
            if ctx["snippets"] and ctx["snippets"][0]["evidence"]["doc_id"] == expected:
                hits += 1
        proc.stdin.close()
        _, status, usage = os.wait4(proc.pid, 0)
        proc.returncode = os.waitstatus_to_exitcode(status)
        if proc.returncode:
            raise RuntimeError("CLI failed")
    return dict(first_ms=first, queries=len(cases), first_hits=hits, max_tokens=max(tokens),
                median_ms=statistics.median(warm), p95_ms=statistics.quantiles(
                    warm, n=20, method="inclusive")[-1],
                peak_rss_bytes=usage.ru_maxrss * (1 if sys.platform == "darwin" else 1024))


def main(binary, models, tmp):
    root = Path(__file__).resolve().parents[1] / "eval" / "ja"
    cases = [line.split("\t") for line in (root / "queries.tsv").read_text(encoding="utf8").splitlines()
             if line and not line.startswith("#")]
    if len(cases) != 40 or sys.platform not in ("darwin", "linux"):
        raise RuntimeError("expected eval/ja on macOS or Linux")
    rows = {"ruri-v3-30m": [], "ruri-v3-130m": []}
    with tempfile.TemporaryDirectory(dir=tmp) as folder:
        commands = {}
        for model in rows:
            cmd = [binary, "--models-dir", models, "--store", Path(folder) / model]
            subprocess.run([*cmd, "ingest", root / "docs", "--embedder", model],
                           stdout=subprocess.DEVNULL, check=True)
            pin = json.loads(subprocess.check_output([*cmd, "info"]))["catalog_blake3"]
            commands[model] = cmd, pin, models / model / "tokenizer.json"
        for i in range(3):
            for model in (rows if i % 2 == 0 else reversed(rows)):
                rows[model].append(trial(*commands[model], cases))
    print(json.dumps(rows, indent=2))


if __name__ == "__main__":
    main(*(Path(arg).resolve(strict=True) for arg in sys.argv[1:]))
