import unittest

from duration import format_duration


class DurationTests(unittest.TestCase):
    def test_output(self):
        for seconds, expected in [
            (0, "0s"),
            (9, "9s"),
            (60, "1m"),
            (95, "1m 35s"),
            (3601, "1h 1s"),
            (7325, "2h 2m 5s"),
        ]:
            with self.subTest(seconds=seconds):
                self.assertEqual(format_duration(seconds), expected)
