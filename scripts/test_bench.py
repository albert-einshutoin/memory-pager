"""Small contract checks independent of the downloaded evaluation corpora."""
from pathlib import Path
import runpy
import unittest


class RegressionGate(unittest.TestCase):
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

    def test_each_scifact_regression_fails_even_with_other_improvements(self):
        compare = runpy.run_path(str(Path(__file__).with_name("bench-scifact.py")))["no_regression"]
        base = dict(recall_at_5=.70, ndcg_at_10=.64, median_ms=20, p95_ms=26, median_vector_read_bytes=600)
        self.assertTrue(compare(base, base))
        better = dict(recall_at_5=.75, ndcg_at_10=.70, median_ms=18, p95_ms=21, median_vector_read_bytes=300)
        self.assertTrue(compare(better, base))
        for key, value in base.items():
            with self.subTest(metric=key):
                worse = value - .01 if key in ("recall_at_5", "ndcg_at_10") else value + 1
                self.assertFalse(compare({**better, key: worse}, base))


if __name__ == "__main__":
    unittest.main()
