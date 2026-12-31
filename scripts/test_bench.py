"""Small contract checks independent of the downloaded evaluation corpora."""
import hashlib
import io
from pathlib import Path
import runpy
import unittest


class RegressionGate(unittest.TestCase):
    def test_hybrid_requires_the_owning_block_and_exact_verified_offsets(self):
        verify = runpy.run_path(str(Path(__file__).with_name("bench-hybrid.py")))["verify"]
        # The second window includes the tail but cannot own this match.
        expected = (65535).to_bytes(8, "little")
        row = dict(ranges=[[0, 65538], [65536, 65538]], verified_count=1,
                   offset_sha256=hashlib.sha256(expected).hexdigest(),
                   candidate_body_bytes=0, index_reads=1)
        checked = row.copy()
        verify(checked, b"xyz", io.BytesIO(expected))
        self.assertEqual((checked["candidates"], checked["matching_blocks"], checked["crossings"]), (2, 1, 1))
        for change in (dict(ranges=row["ranges"][1:]), dict(offset_sha256="0"*64),
                       dict(candidate_body_bytes=1), dict(verified_count=2)):
            with self.subTest(change=change), self.assertRaises(RuntimeError):
                verify(row | change, b"xyz", io.BytesIO(expected))

    def test_scored_gates_preserve_accuracy_and_bound_space_and_reads(self):
        gate = runpy.run_path(str(Path(__file__).with_name("bench-semantic.py")))["scored_gate"]
        base = dict(scored=dict(questions=40, scored_top5=39), active_bytes=801_379_076,
                    store_bytes=955_939_470, median_vector_read_bytes=100, max_vector_read_bytes=120)
        new = dict(base, median_vector_read_bytes=70)
        self.assertTrue(gate(new, base, "scored", True))
        for key in ("active_bytes", "store_bytes", "median_vector_read_bytes", "max_vector_read_bytes"):
            with self.subTest(metric=key):
                self.assertFalse(gate({**new, key: new[key]+1}, base, "scored", True))
        lower = dict(new, scored=dict(questions=40, scored_top5=38))
        self.assertFalse(gate(lower, base, "scored", True))
        self.assertTrue(gate(lower, lower, "scored", False))
        missed = dict(lower, scored=dict(questions=40, scored_top5=37))
        self.assertFalse(gate(missed, missed, "scored", False))

    def test_hierarchy_comparison_rejects_lost_evidence_and_worst_cases(self):
        gate = runpy.run_path(str(Path(__file__).with_name("bench-semantic.py")))["decode_gate"]
        old = dict(scored=dict(median_decoded_bytes=80, max_decoded_bytes=100, total_decoded_bytes=160,
                               ranks=[1, 0], scored_ranks=[3, 0]), warm=dict(max_ms=10))
        new = dict(scored=dict(old["scored"], median_decoded_bytes=70, max_decoded_bytes=90, total_decoded_bytes=140),
                   warm=dict(max_ms=9))
        self.assertTrue(gate(new, old, "scored"))
        self.assertFalse(gate(dict(new, warm=old["warm"]), old, "scored"))
        self.assertFalse(gate(dict(new, scored=dict(new["scored"], ranks=[2, 0])), old, "scored"))
        for key in ("median_decoded_bytes", "max_decoded_bytes", "total_decoded_bytes", "ranks", "scored_ranks"):
            value = [0, 1] if "ranks" in key else old["scored"][key]
            self.assertFalse(gate(dict(new, scored={**new["scored"], key: value}), old, "scored"))

    def test_each_scifact_regression_fails_even_with_other_improvements(self):
        compare = runpy.run_path(str(Path(__file__).with_name("bench-scifact.py")))["no_regression"]
        base = dict(recall_at_5=.70, ndcg_at_10=.64, median_ms=20, p95_ms=26, max_ms=40,
                    median_vector_read_bytes=600, median_decoded_bytes=80, max_decoded_bytes=100, total_decoded_bytes=160)
        self.assertTrue(compare(base, base))
        better = dict(recall_at_5=.75, ndcg_at_10=.70, median_ms=18, p95_ms=21, max_ms=35,
                      median_vector_read_bytes=300, median_decoded_bytes=70, max_decoded_bytes=90, total_decoded_bytes=140)
        self.assertTrue(compare(better, base))
        for key, value in base.items():
            with self.subTest(metric=key):
                worse = value - .01 if key in ("recall_at_5", "ndcg_at_10") else value + 1
                self.assertFalse(compare({**better, key: worse}, base))


if __name__ == "__main__":
    unittest.main()
