#!/usr/bin/env bash
# Downloads one embedding model's files at a pinned Hugging Face revision into
# <models-dir>/<name>/. memory-pager never downloads by itself; it only reads
# these files and refuses them unless their SHA-256 digests match the pins in
# src/embed/registry.rs (the weights pin equals the Hugging Face LFS oid).
#
# usage: scripts/fetch-model.sh <name> <models-dir>
#   name: ruri-v3-130m | ruri-v3-30m
set -euo pipefail

name="${1:?usage: fetch-model.sh <name> <models-dir>}"
models_dir="${2:?usage: fetch-model.sh <name> <models-dir>}"

case "$name" in
  ruri-v3-130m) repo=cl-nagoya/ruri-v3-130m; rev=e3114c6ee10dbab8b4b235fbc6dcf9dd4d5ac1a6 ;;
  ruri-v3-30m) repo=cl-nagoya/ruri-v3-30m; rev=24899e5de370b56d179604a007c0d727bf144504 ;;
  *) echo "unknown model: $name" >&2; exit 2 ;;
esac

dest="$models_dir/$name"
mkdir -p "$dest"
for file in config.json tokenizer.json model.safetensors; do
  if [[ -s "$dest/$file" ]]; then
    echo "keep $dest/$file"
    continue
  fi
  echo "fetch $repo@$rev/$file"
  curl -fsSL --retry 3 -o "$dest/$file.part" "https://huggingface.co/$repo/resolve/$rev/$file"
  mv "$dest/$file.part" "$dest/$file"
done
echo "done: $dest"
