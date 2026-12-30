"""Exercise a versioned 1 GiB Wikipedia collection without loading the corpus in RAM."""
import argparse
from contextlib import ExitStack
import json
from pathlib import Path
import runpy
import shutil
import struct
import tempfile

archive = runpy.run_path(str(Path(__file__).with_name("bench-archive.py")))
require = archive["require"]


def size(root):
    return sum(f.stat().st_size for f in root.rglob("*") if f.is_file())


def benchmark(binary, corpus, work):
    samples = {}
    root = work / "versions"
    pin = None

    def run(*args, output=None, stdin=None):
        cmd = [binary, "--store", root]
        if pin:
            cmd.extend(["--expected-catalog-blake3", pin])
        data = archive["measure"]([*cmd, "collection", *args],
                                  samples.setdefault(args[0], []), output, stdin)
        if output is None:
            return json.loads(data)

    def verify(ref, text, current):
        with tempfile.TemporaryFile(dir=work) as buf:
            buf.write(json.dumps(ref).encode())
            buf.seek(0)
            checked = run("verify", stdin=buf)
            require(checked["verified"] and checked["current"] is current
                    and checked["catalog_blake3"] == pin and checked["evidence"] == ref
                    and checked["text"] == text, "bad citation")

    # Compare every offset, including matches spanning an input buffer.
    with ExitStack() as stack:
        queries, offsets = archive["reference"](corpus, stack, work)
        needle = queries["identity"].decode()
        expected = offsets[needle]
        note = work / "note"
        note.write_text("approval not recorded", encoding="utf-8")
        pin = run("create", "note", note)["catalog_blake3"]
        pin = run("add", "wiki", corpus)["catalog_blake3"]
        initial = size(root)
        with tempfile.TemporaryFile(dir=work) as stream:
            run("search", needle, "--all", output=stream)
            stream.seek(0)
            expected.seek(0)
            count = 0
            while raw := expected.read(8):
                hit = json.loads(stream.readline())
                require(hit["doc_id"] == "wiki" and hit["offset"] == struct.unpack("<Q", raw)[0]
                        and hit["length"] == len(needle), "missing or reordered hit")
                count += 1
            summary = json.loads(stream.readline())["summary"]
            require(count > 256 and summary == dict(hits=count, catalog_blake3=pin)
                    and not stream.read(1), "incomplete stream")
        verify(hit, needle, True)

    revised = work / "revision"
    suffix = "mp-collection-revision-46debe"
    with corpus.open("rb") as src, revised.open("xb") as dst:
        shutil.copyfileobj(src, dst, 1 << 20)
        dst.write(suffix.encode())
    pin = run("update", "wiki", revised)["catalog_blake3"]
    verify(hit, needle, False)
    latest = run("search", suffix)["hits"][0]["evidence"]
    require(latest["offset"] == archive["SIZE"] and latest["revision"] != hit["revision"],
            "wrong replacement")
    verify(latest, suffix, True)
    before = size(root)
    pin = run("add", "copy", revised)["catalog_blake3"]
    shared = size(root)
    require(0 < shared - before < archive["MIB"], "duplicate index retained")
    require(len(run("search", suffix)["hits"]) == 2, "duplicate citation lost")
    pin = run("delete", "copy")["catalog_blake3"]
    require(len(run("search", suffix)["hits"]) == 1, "withdrawal ignored")
    total = size(root)
    destination = work / "rotated"
    new_pin = run("rotate", destination)["catalog_blake3"]
    verify(hit, needle, False)
    root, pin = destination, new_pin
    verify(latest, suffix, True)
    live = size(root)
    require(live < total and live <= initial + archive["MIB"], "retained inactive indexes")
    return dict(source_bytes=archive["SIZE"], source_sha256=archive["SHA256"], exact_hits=count,
                initial_bytes=initial, duplicate_increment_bytes=shared - before,
                history_bytes=total, rotated_bytes=live,
                commands={name: archive["summary"](times) for name, times in samples.items()},
                passed=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("corpus", type=Path)
    parser.add_argument("work", type=Path)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(dir=args.work) as folder:
        print(json.dumps(benchmark(args.binary.resolve(strict=True), args.corpus, Path(folder))))
