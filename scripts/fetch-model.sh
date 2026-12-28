#!/usr/bin/env bash
# Registry output is the only source of revisions, file names and SHA-256 pins.
set -euo pipefail
umask 077
name="${1:?usage: fetch-model.sh <name> <models-dir>}"
models_dir="${2:?usage: fetch-model.sh <name> <models-dir>}"
root="$(cd "$(dirname "$0")/.." && pwd)"
if [[ -n "${MEMORY_PAGER_BIN:-}" ]]; then
  pins="$("$MEMORY_PAGER_BIN" model-files "$name")"
else
  pins="$(cargo run --quiet --locked --no-default-features --manifest-path "$root/Cargo.toml" --bin memory-pager -- model-files "$name")"
fi
if command -v sha256sum >/dev/null; then
  digest=(sha256sum)
else
  digest=(shasum -a 256)
fi
matches() {
  local hash
  hash="$("${digest[@]}" < "$1")" || return 1
  [[ "${hash%% *}" == "$2" ]]
}
dest="$models_dir/$name"
mkdir -p "$dest"
[[ -d "$dest" && ! -L "$dest" ]] || { echo "invalid model directory" >&2; exit 1; }
part=
trap 'if [[ -n "$part" ]]; then rm -f -- "$part"; fi' EXIT
while read -r repo rev file sha; do
  [[ ( "$repo" == cl-nagoya/"$name" || ( "$repo" == minishlab/potion-base-8M && "$name" == potion-base-8M ) ) && "$rev" =~ ^[0-9a-f]{40}$ && "$sha" =~ ^[0-9a-f]{64}$ ]] || exit 1
  case "$file" in config.json|tokenizer.json|model.safetensors) ;; *) exit 1 ;; esac
  path="$dest/$file"
  [[ ! -L "$path" && ( ! -e "$path" || -f "$path" ) ]] || { echo "invalid destination: $path" >&2; exit 1; }
  if [[ -f "$path" ]] && matches "$path" "$sha"; then
    echo "verified $path"
    continue
  fi
  echo "fetch $repo@$rev/$file"
  part="$(mktemp "$dest/.$file.XXXXXXXX")"
  curl --proto '=https' --proto-redir '=https' -fsSL --retry 3 --connect-timeout 15 --max-time 900 --retry-max-time 1800 \
    -o "$part" "https://huggingface.co/$repo/resolve/$rev/$file"
  matches "$part" "$sha" || { echo "SHA-256 mismatch: $file" >&2; exit 1; }
  mv -f -- "$part" "$path"
  part=
done <<< "$pins"
echo "verified model: $dest"
