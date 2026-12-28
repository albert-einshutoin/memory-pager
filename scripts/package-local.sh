#!/usr/bin/env bash
# Package the checked-out CLI for the build host. No publication or key access.
set -euo pipefail
cd "$(dirname "$0")/.."
out="${1:?usage: scripts/package-local.sh FRESH_DIRECTORY}"
mkdir "$out"
target="${CARGO_TARGET_DIR:-target}"
host="$(rustc -vV | awk '/^host: / {print $2}')"
version="$(awk -F '"' '/^version =/ {print $2; exit}' Cargo.toml)"
name="memory-pager-$version-$host"
set --
if [[ "$host" == aarch64-apple-darwin ]]; then
  set -- --features accelerate
fi
# Keep the builder's home and checkout paths out of embedded panic locations.
export CARGO_ENCODED_RUSTFLAGS="--remap-path-prefix=$HOME=/home/builder"$'\x1f'"--remap-path-prefix=$PWD=/src"$'\x1f'"--remap-path-prefix=${CARGO_HOME:-$HOME/.cargo}=/cargo"
cargo build --locked --release --bin memory-pager --target "$host" --target-dir "$target" "$@"
dest="$out/$name"
mkdir -p "$dest"/{examples,scripts,tests/fixtures,docs/eval,src/embed,eval/onecomp}
cp "$target/$host/release/memory-pager" LICENSE README.md README.ja.md "$dest/"
cp examples/agent.py "$dest/examples/"
cp scripts/fetch-model.sh "$dest/scripts/"
cp docs/{DESIGN.md,agent-api.md,embedding-candidates.md,qzt-pre8-guides.patch} "$dest/docs/"
cp docs/eval/{acceptance,archive,accelerate,product,onecomp-formal-v1,compaction}.md "$dest/docs/eval/"
cp src/embed/registry.rs "$dest/src/embed/"
cp eval/onecomp/paraphrases.tsv "$dest/eval/onecomp/"
for file in tests/fixtures/corpus/{logs/service.log,notes/memo.ja.txt,notes/review.txt,ops/runbook.md}; do
  [[ -f "$file" && ! -L "$file" ]]
  mkdir -p "$dest/${file%/*}"
  cp "$file" "$dest/$file"
done
rustc -vV > "$dest/RUSTC.txt"
digest=(shasum -a 256)
if command -v sha256sum >/dev/null; then digest=(sha256sum); fi
{ printf '%s\n' Cargo.lock Cargo.toml; find src -type f -name '*.rs'; } |
  LC_ALL=C sort | while IFS= read -r file; do "${digest[@]}" "$file"; done > "$dest/SOURCE-SHA256"
(
  cd "$dest"
  find . -type f ! -name SHA256SUMS | LC_ALL=C sort |
    while IFS= read -r file; do "${digest[@]}" "$file"; done > SHA256SUMS
  "${digest[@]}" -c SHA256SUMS
)
cd "$out"
COPYFILE_DISABLE=1 tar -czf "$name.tar.gz" "$name"
"${digest[@]}" "$name.tar.gz" | tee "$name.tar.gz.sha256"
