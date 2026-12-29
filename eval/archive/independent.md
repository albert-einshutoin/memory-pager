# Independent archive retrieval protocol

Freeze these 40 questions before changing retrieval. No searches on this
panel until the candidate is fixed. Use all 47 earlier questions for
development. Report all 40 results, including misses. A later change
informed by this panel needs a new independent sample.

Use the pinned English Wikipedia snapshot from the [archive benchmark](../../docs/eval/archive.md).
Divide its byte range into 40 equal strata. Starting at each midpoint,
take the first matching line in that stratum using the alternating
patterns below (Python bytes, multiline, one-based numbering). Require
more than 210 bytes, at least 23 spaces and fewer than five vertical
bars in the first 215 bytes. This mixes bold leads and ordinary prose
without requiring either to be an article boundary.

```python
odd = rb"(?m)^'''[^\n]{2,70}?''' [^\n]{145,}"
even = rb"(?m)^[A-Z][a-zA-Z0-9' ,\[\]().-]{20,120}[^\n]{135,}"
```

Write one natural English question per line from its content and mark a
supporting prefix in raw UTF-8 bytes. Each label starts in a different
64 KiB block from every earlier label. The questions include names and
other literal clues, as in the previous sets. This is an in-house test
of evidence retrieval from unseen passages in the same collection.
It is neither an external QA benchmark nor a test of pure paraphrases.

Use the existing single-label citation rule. One of the first five hits
must contain the entire span, with no credit for partial overlap or
combining hits. Require at least 38 of 40 (Recall@5 ≥ 95%). Separately
report coverage by the scored text alone. Compare the release builds
against the same archive, model, questions, host and thread count.
Require no increase in warm median or p95 latency over 120 requests
per build, partial QZT decoding for every question and peak process
RSS below 256 MiB. Keep the cold starts separate.

## Replication after the first miss

The first candidate reached 37/40. Keep that panel intact and include
its results in future comparisons. Treat it as development data for
all subsequent changes. Freeze a second, final 40-question panel
(`replication.tsv`) before revising retrieval. Use the same sampling
procedure, questions in English, evidence rule, speed, RSS and recall
thresholds. Move each starting point to the first quarter of its stratum.
Skip 64 KiB blocks containing any previous gold label. This advances
question 17 to the next eligible block. Require 38/40 on the replication
alone. Report the first panel separately even if the replication passes.

## Disk QZI evaluation

The earlier replication also scored 37/40. Both panels and the earlier
47 cases are now development data. For the disk QZI integration we froze
[disk-qzi.tsv](disk-qzi.tsv) locally before retrieval changes, recording
SHA-256 `28d533f575376c6ff263dac3422865126bfe9163c4ca84bc9b250c7f21634209`.
Use the same 40 strata and patterns, starting three quarters of the way
through each stratum, at floor(size × (4i + 3) / 160) for zero-based i.
The space and pipe filters use the first 215 bytes. Exclude previous
gold blocks. The harness checks every block touched by all 40 spans
against all 127 prior cases and against each other. Questions and gold
prefixes were written by the same developer, with no retrieval on this
panel during tuning. This is a new same-corpus holdout, not a blind
third-party assessment.

Compare the previous pushed candidate (`7db6aff`, code at `5964eef`)
with the new QZI-enabled release binary on the same catalog, vector
index and local model. Run the frozen candidate once through the paired
protocol above using `--compare BASE --panel disk-qzi --qzi-root-blake3 ROOT`.
Keep the same 38/40, latency, byte verification, partial decode and RSS
gates. Report any misses, including cases where the baseline succeeded.

## Scored passage holdout

For the next change, freeze [scored.tsv](scored.tsv) before editing
retrieval. SHA-256 is
`119ec17e22092560875d732f73fcb4b27975a1ca50e18125b1ba42761cf0dbf8`.
Use the same sampling rules, starting one eighth into each stratum at
floor(size × (8i + 1) / 320) for zero-based i. Exclude the 64 KiB blocks
touched by the first 480 bytes of a prospective line start if they
overlap any of the 167 earlier labels. Label one contiguous supporting
prefix per question, including the following list items when needed.
This English panel was written from the source by the implementer.
It tests new passages from the same archive and includes literal clues.

Freeze the candidate before searching this panel. Compare against
`2435191` with the same pinned QZI and clustered routes for both readers.
Keep all the previous citation, integrity, memory and speed requirements.
Additionally require at least 38/40 questions with one top-five **scored
passage** covering the whole label. The maximum stays 480 bytes. Do not
combine spans or give credit for the wider citation. Report both sets
of ranks and retain misses. Any tuning using this panel requires another
independent evaluation.

## Scored passage replication

The first scored holdout returned 36/40 scored hits and 37/40 citations
for both `2435191` and `6fe9388`. Keep it intact and report it as
development data after inspecting its misses. Freeze
[scored-replication.tsv](scored-replication.tsv) with SHA-256
`b7959ef1151b8afbc3c6a0f85b5bd3f6cca69cd05f59dd1ff8d282b293f75a24`
before further retrieval changes. Use the same filters and English
question procedure, starting three eighths into each stratum at
floor(size × (8i + 3) / 320). Exclude all 207 prior labels' blocks.
Keep the same baseline, scoring rule, latency, integrity, partial
decoding and memory requirements. Run the frozen final candidate
on all 40 new questions without tuning against this second panel.
