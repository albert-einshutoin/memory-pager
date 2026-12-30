"""Small contract checks independent of the downloaded evaluation corpora."""
from pathlib import Path
import runpy
import unittest


class RegressionGate(unittest.TestCase):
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
