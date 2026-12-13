# Embedding model candidates (Japanese, local)

Decision context: DESIGN.md §9.1 (2026-12-13). Japanese support is required,
inference stays local, and there is no hosted vector DB. **No model is chosen
here.** This is a shortlist to evaluate, with sources. Sources were accessed on
2026-12-13. Claims we could not confirm from a primary source (model card,
official repo, paper) are marked **(unverified)**.

## Yardstick caveat

The JMTEB GitHub README no longer hosts its own leaderboard and points to the
MTEB leaderboard instead, which we did not read. The JMTEB figures below are
therefore v1-style scores taken from model cards and from one third-party run
(secon.dev). They do **not** come from a single official table, and versions
must not be mixed. For example, a later card (sarashina-embedding-v2-1b) lists
ruri-v3-310m at 75.85 avg / 76.03 retrieval, while the ruri card lists 77.24 /
81.89. Before picking a model, run our own Japanese retrieval eval on one
harness (DESIGN.md §9.2).

## Candidates

| Model (Hugging Face id) | Params / dims / max seq | License | Japanese evidence (JMTEB v1-style avg / retrieval) | Local Rust path |
|---|---|---|---|---|
| `cl-nagoya/ruri-v3-310m` | 315M / 768 / 8192 | Apache-2.0 | 77.24 / 81.89 [1] | Community ONNX `onnx-community/ruri-v3-310m-ONNX` via `ort` [12]. Running its ModernBERT-based architecture through `ort` or `candle` is **(unverified)**. |
| `cl-nagoya/ruri-v3-130m` | 132M / 512 / 8192 (seq **unverified**) | Apache-2.0 | 76.55 / 81.89 [1] | Same pattern as 310m **(unverified)** |
| `cl-nagoya/ruri-v3-70m` | 70M / 384 / 8192 (seq **unverified**) | Apache-2.0 | 75.48 / 79.96 [1] | Same pattern **(unverified)** |
| `cl-nagoya/ruri-v3-30m` | 37M / 256 / 8192 (seq **unverified**) | Apache-2.0 | 74.51 / 78.08 [1] | Same pattern **(unverified)** |
| `intfloat/multilingual-e5-large` | 560M / 1024 **(unverified)** / 512 **(unverified)** | MIT | 71.65 / 70.98 [1] | Official ONNX in repo; listed in `fastembed-rs` [11] |
| `intfloat/multilingual-e5-base` | 278M / 768 **(unverified)** / 512 **(unverified)** | MIT | 70.12 / 68.21 [1] | Official ONNX; `fastembed-rs` [11] |
| `intfloat/multilingual-e5-small` | 118M / 384 **(unverified)** / 512 **(unverified)** | MIT | 69.52 / 67.27 [1] | Official ONNX; `fastembed-rs` [11] |
| `BAAI/bge-m3` | ~568M **(unverified)** / 1024 / 8192 | MIT | JMTEB not confirmed, and not measured by us. MIRACL-ja Dense 72.8 nDCG@10 (mGTE paper, Table 20) [13]; the card shows MIRACL only as an image [6]. | Official ONNX; `ggml-org/bge-m3-Q8_0-GGUF`; `fastembed-rs` [6][11] |
| `Qwen/Qwen3-Embedding-0.6B` | 596M / up to 1024 (MRL) / 32k | Apache-2.0 | Retrieval 72.81, avg n/a. The author of the run calls the figure possibly low [9]. | `fastembed-rs` (candle `qwen3` feature) [11]; `onnx-community/Qwen3-Embedding-0.6B-ONNX` |
| `pkshatech/GLuCoSE-base-ja-v2` | 133M / 768 / 512 | Apache-2.0 | 72.23 / 73.36 [4] | No ONNX in repo; BERT-style export should be easy **(unverified)** |
| `pfnet/plamo-embedding-1b` | 1.05B / 2048 / 4096 | Apache-2.0 | 76.10 / 79.94 [3] | The only official path we confirmed is Python (`trust_remote_code`). Other paths, e.g. an unofficial Core ML conversion [14], are not evaluated. |

## Notes

- **ruri-v3** is the strongest permissively licensed Japanese family found.
  - 130m equals 310m on retrieval, so it is the likely size/quality sweet spot.
  - 30m is the low-resource tier.
  - ONNX comes from community repos only, so we must pin the revision and check its outputs against the reference model.
- **multilingual-e5** has the easiest Rust path (official ONNX plus
  `fastembed-rs`), but its Japanese retrieval is clearly below ruri-v3. Use it
  as the evaluation baseline; it is not a final pick.
- **bge-m3** has broad runtime support. JMTEB is not confirmed and we have not
  measured it; the only Japanese figure we cite is MIRACL-ja Dense 72.8
  nDCG@10 from the mGTE paper [13]. Include it only if our own eval supports it.
- **Qwen3-Embedding-0.6B** has a permissive license and long context, but its
  only JMTEB figure is provisional [9]. Queries need an instruction prefix.
- **GLuCoSE-base-ja-v2** is small with a 512-token limit. It is a fallback if
  ruri's runtime path fails.
- **plamo-embedding-1b** has good scores and is 1B parameters. The only
  official path we confirmed is Python (`trust_remote_code`); other paths,
  e.g. an unofficial Core ML conversion [14], are not evaluated.

## Not shortlisted

- `sbintuitions/sarashina-embedding-v1-1b` (and v2): the Sarashina Model
  NonCommercial License [2], plus 1.22B parameters.
- `jinaai/jina-embeddings-v3`: CC-BY-NC-4.0, from the card metadata [10].
- `google/embeddinggemma-300m`: Gemma terms, gated download [5]. Its JMTEB
  v1-style avg is 58.10 and retrieval 42.18, per secon.dev; we saw only a
  search summary of that post **(unverified)**. The qzt plan named
  "EmbeddingGemma 2". We found no primary source for a model by that name
  **(unverified)**, so it would need its own evidence before it is shortlisted.
- `Alibaba-NLP/gte-multilingual-base`: Apache-2.0. The mGTE paper reports
  Japanese retrieval numbers, MLDR-ja 52.1 and MIRACL-ja 65.8 nDCG@10 [13];
  these are not JMTEB, so they are not comparable with the table above. The
  card states native support in `transformers>=5.18.0` [7]. We found no ONNX
  in the repo. Kept as a low priority only.

## Sources

1. https://huggingface.co/cl-nagoya/ruri-v3-310m (card with the JMTEB comparison table)
2. https://huggingface.co/sbintuitions/sarashina-embedding-v1-1b and https://huggingface.co/sbintuitions/sarashina-embedding-v2-1b
3. https://huggingface.co/pfnet/plamo-embedding-1b
4. https://huggingface.co/pkshatech/GLuCoSE-base-ja-v2
5. https://huggingface.co/google/embeddinggemma-300m
6. https://huggingface.co/BAAI/bge-m3
7. https://huggingface.co/Alibaba-NLP/gte-multilingual-base
8. https://github.com/sbintuitions/JMTEB
9. https://secon.dev/entry/2025/06/11/100000-qwen3-embedding-jmteb/
10. https://huggingface.co/jinaai/jina-embeddings-v3
11. https://github.com/Anush008/fastembed-rs (README, supported models)
12. https://huggingface.co/onnx-community/ruri-v3-310m-ONNX
13. https://arxiv.org/html/2407.19669 (mGTE paper; Japanese rows in its MLDR and MIRACL tables, incl. Table 20)
14. https://huggingface.co/masahiroid/plamo-embedding-1b-coreml (unofficial, not evaluated)

License and file-listing facts were also checked through the Hugging Face model
API (`https://huggingface.co/api/models/<id>`) for each id above.
