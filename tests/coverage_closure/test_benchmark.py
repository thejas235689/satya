"""Fail-closed scoreboard controls independent from the solver and simulator."""
import unittest

from benchmark import Vector, evaluate, classify, GOALS


class IndependentScoreboard(unittest.TestCase):
    def test_disjoint_reachable_bins(self):
        actual = set()
        for op in (0, 1):
            for a in range(256):
                for b in range(256):
                    arithmetic = a - b if op else a + b
                    actual.add(classify(op, arithmetic % 256,
                                        int(arithmetic < 0 if op else arithmetic > 255)))
        self.assertEqual(actual, set(GOALS))

    def test_accepts_actual_pin_payload_and_class(self):
        # +255 not carry; SUB 0-1 is result=255 WITH borrow. Both are edge,
        # not flag. Class precedence is independently tested.
        for vector, result, flag, goal in [
            (Vector(0, 1, 254), 255, 0, "add:edge"),
            (Vector(1, 0, 1), 255, 1, "sub:edge"),
            (Vector(0, 1, 255), 0, 1, "add:zero"),
            (Vector(1, 1, 3), 254, 1, "sub:flag"),
        ]:
            verdict = evaluate(vector, [f"REQ 3 {vector.op} {vector.a} {vector.b}",
                                        f"RESP 4 {result} {flag}"])
            self.assertTrue(verdict["ok"])
            self.assertEqual(verdict["bin"], goal)

    def test_rejects_fabricated_or_wrong_pin_evidence(self):
        vector = Vector(0, 1, 254)
        req = "REQ 3 0 1 254"
        resp = "RESP 4 255 0"
        cases = ([], [req], [resp], [req, req, resp], [req, resp, resp],
                 [req, "RESP 5 255 0"], [req, "RESP 4 254 0"],
                 [req, "RESP 4 255 1"], [req, "RESP 4 256 0"],
                 [req, "RESP 4 255 not-an-int"], ["REQ 3 1 1 254", resp],
                 ["REQ 3 0 1 254 7", resp])
        for lines in cases:
            with self.subTest(lines=lines):
                verdict = evaluate(vector, lines)
                self.assertFalse(verdict["ok"])
                self.assertIsNone(verdict["bin"])

    def test_rejects_malformed_solver_vectors(self):
        for fields in ({"op": 1, "a": 1}, {"op": True, "a": 1, "b": 2},
                       {"op": 1, "a": 256, "b": 1},
                       {"op": -1, "a": 1, "b": 1}):
            with self.subTest(fields=fields), self.assertRaises(ValueError):
                Vector.from_fields(fields)


if __name__ == "__main__":
    unittest.main(verbosity=2)
