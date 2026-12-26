import unittest

from episodes import evaluate, FIELDS


def observation(n, pose, events, duration=1000, backend="landmarks"):
    return dict(zip(FIELDS, (backend, "core_three", "default", str(n), pose, str(duration), events)))


class Episodes(unittest.TestCase):
    def test_wrong_missed_and_repeated(self):
        data = [observation(1, "peace_v", "peace_v@540 peace_v@990"),
                observation(2, "shaka_call", ""),
                observation(3, "open_palm", "peace_v@600"),
                observation(4, "none", "open_palm@410", 7200000)]
        result = next(iter(evaluate(data).values()))
        self.assertEqual(result["precision"], 0.25)
        self.assertEqual(result["recall"], 1 / 3)
        self.assertEqual(result["exactly_once_rate"], 0)
        self.assertEqual(result["correct_first_action_p95_ms"], 540)
        self.assertEqual(result["false_actions_per_hour"], 0.5)
        self.assertEqual(result["first_action_matrix"]["shaka_call"]["none"], 1)

    def test_separate_backends_and_missing_evidence(self):
        results = evaluate([observation(1, "open_palm", "open_palm@520"),
                            observation(1, "none", "", 108000000, "silhouette")])
        self.assertEqual(len(results), 2)
        a, b = results.values()
        self.assertIsNone(a["false_actions_per_hour"])
        self.assertIsNone(b["precision"])
        self.assertAlmostEqual(b["zero_event_poisson_upper95_per_hour"], 0.1, places=3)

    def test_invalid_data(self):
        row = observation(1, "none", "")
        for rows in [[], [row, row], [observation(1, "none", "index_point@1")],
                     [observation(1, "none", "peace_v@1001")],
                     [observation(1, "none", "peace_v@90 open_palm@60")]]:
            with self.assertRaises(ValueError):
                evaluate(rows)


if __name__ == "__main__":
    unittest.main()
