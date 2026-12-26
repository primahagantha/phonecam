"""Synthetic records only. Never start the app or connect to a device."""
import contextlib
import csv
import io
import tempfile
import unittest
from pathlib import Path

import call_lab as lab


class LabTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.folder = Path(tmp.name)
        lab.init(self.folder)
        self.calls = [(*key, "pc", "android", "host", "measured", "", "10 20 30 " * 34,
                       30, 20, 100, 500, -10, 60, 10, "pass", "pass") for key in lab.plan()]
        self.setup = [(f"P{i}", "yes", "yes", 42, "") for i in range(1, 9)]

    def check_and_report(self):
        for name, header, rows in [("calls", lab.FIELDS, self.calls), ("setup", lab.SETUP, self.setup)]:
            with (self.folder / (name + ".csv")).open("w", newline="", encoding="utf-8") as file:
                csv.writer(file).writerows([header, *rows])
        return lab.inspect(self.folder)

    def check(self):
        with contextlib.redirect_stdout(io.StringIO()):
            return self.check_and_report()

    def test_complete(self):
        self.assertTrue(self.check())
        self.assertEqual(lab.percentiles("30 10 20"), [20, 30, 30])

    def test_complete_report_includes_recovery_and_setup(self):
        with contextlib.redirect_stdout(io.StringIO()) as output:
            self.assertTrue(self.check_and_report())
        for value in ("p50/p95/p99 ms 20.0 30.0 30.0", "A/V skew ms -10",
                      "startup ms 500", "reconnects 10", "Setup completions 8 of 8"):
            self.assertIn(value, output.getvalue())

    def test_partial_or_invalid_measurement(self):
        key = self.calls[0]
        self.calls[0] = (*key[:9], "12 " * 99, *key[10:])
        self.assertFalse(self.check())
        self.calls[0] = (*key[:9], "12 " * 100, *key[10:])
        self.assertTrue(self.check())
        for index, value in ((11, 101), (12, 0), (17, "unknown")):
            self.calls[0] = (*key[:index], value, *key[index+1:])
            with self.assertRaises(ValueError):
                self.check()

    def test_blocked_needs_reason(self):
        self.setup[0] = ("P1", "no", "no", 80, "")
        self.assertFalse(self.check())
        self.setup[0] = ("P1", "no", "no", 80, "QR")
        self.assertTrue(self.check())

    def test_invalid_records(self):
        for bad in [("P9", "yes", "yes", 40, ""), ("P2", "yes", "yes", 40, ""),
                    ("P1", "?", "yes", 40, ""), ("P1", "yes", "yes", "nan", "")]:
            self.setup[0] = bad
            with self.assertRaises(ValueError):
                self.check()

    def test_missing_and_duplicate(self):
        self.calls.pop()
        self.assertFalse(self.check())
        self.calls.append(self.calls[0])
        with self.assertRaises(ValueError):
            self.check()

    def test_bad_sample(self):
        for bad in ["-1", "nan", "inf", ""]:
            with self.assertRaises(ValueError):
                lab.percentiles(bad)


if __name__ == "__main__":
    unittest.main()
