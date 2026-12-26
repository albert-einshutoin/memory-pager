# Apple Silicon build comparison

Run from the repository root with the model files installed as described in the [quick start](../../README.md).

To compare the two builds on your machine, build each into its own target
directory and run each binary by its path. The evaluator takes the model
directory as `--models-dir`, the same directory `MEMORY_PAGER_MODELS` names.
Every run needs a new output directory (the time stamp gives one). This runs
one pair; repeat it three times, swapping which build goes first, with the
same `RAYON_NUM_THREADS`:

```sh
PORTABLE="$PWD/target/portable" ACCEL="$PWD/target/accelerate"
MODELS="$MEMORY_PAGER_MODELS"
CARGO_TARGET_DIR="$PORTABLE" cargo build --release --locked --bin memory-pager-eval
CARGO_TARGET_DIR="$ACCEL" cargo build --release --locked --bin memory-pager-eval --features accelerate
ARGS=(onecomp --observations 8 --body-chars 3200 --seed 20260829
  --context-chars 24000 --max-candidates 64 --embedder ruri-v3-130m
  --models-dir "$MODELS" --ingest-repeats 0 --warm-rounds 1)
SHOW='[.environment.features, (.paths[] | select(.path == "ruri-v3-130m")
  | {passages, cold_ms: .ingest_ms.cold, model_load_ms})]'
OUT="$PWD/target/bench/portable-$(date +%s)"
"$PORTABLE/release/memory-pager-eval" "${ARGS[@]}" --output-dir "$OUT"
jq -c "$SHOW" "$OUT/result.json"
OUT="$PWD/target/bench/accelerate-$(date +%s)"
"$ACCEL/release/memory-pager-eval" "${ARGS[@]}" --output-dir "$OUT"
jq -c "$SHOW" "$OUT/result.json"
```

Each run writes `result.json` and `report.md` to its `$OUT`. Check
`environment.features` before comparing timings: `["candle"]` for the
portable build, `["candle","accelerate"]` for the Accelerate one (`report.md`
repeats it). Compare the ruri path's `ingest_ms.cold`; model load is
`model_load_ms`, reported separately. The passage count, per-query ranks and
recall should not change between builds.
