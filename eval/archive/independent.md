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
