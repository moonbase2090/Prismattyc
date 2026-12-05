# SPDX-License-Identifier: MIT
import unittest

import summarize

LINES = [
    f"host: key-trace input_to_write_us=1 write_to_echo_us=2 echo_to_frame_us=3 frame_to_commit_us={n} "
    f"raster_us=5 present_us=6 write_us=7 commit_us=8 dirty_tiles=9 changed_tiles=4 total_us={n + 6}"
    for n in range(1, 101)
]


class SummarizeTest(unittest.TestCase):
    def test_percentiles_pick_the_expected_samples(self):
        stats = summarize.summarize(summarize.parse(LINES + ["unrelated line"]))
        self.assertEqual(stats["frame_to_commit_us"], (51, 95, 100))
        self.assertEqual(stats["total_us"], (57, 101, 106))

    def test_a_stage_missing_from_any_row_is_left_out(self):
        rows = summarize.parse(LINES) + [{"total_us": 1}]
        self.assertNotIn("frame_to_commit_us", summarize.summarize(rows))
        self.assertIn("total_us", summarize.summarize(rows))


if __name__ == "__main__":
    unittest.main()
