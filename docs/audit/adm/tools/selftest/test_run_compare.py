"""The timecode round trip of run_compare.py."""
import os
import tempfile
import unittest

from admaudit import normalise
from run_compare import timecode_roundtrip
from selftest.test_axml import GOOD_CHNA, _chna, _doc
from selftest.test_riff import _chunk, _fmt, _pcm24, _riff


class TimecodeRoundtrip(unittest.TestCase):
    def roundtrip(self, first, second, end):
        """Of two blocks, each (rtime, duration), in a programme up to ``end``; the fractions of a second."""
        text = _doc().decode()
        for old, new in (
            ('rtime="00:00:00.00000" duration="00:00:00.03200"', first),
            ('rtime="00:00:00.03200" duration="00:00:00.03200"', second),
        ):
            self.assertEqual(text.count(old), 1)
            text = text.replace(old, 'rtime="00:00:00.%s" duration="00:00:00.%s"' % new)
        text = text.replace('end="00:00:00.06400"', f'end="00:00:00.{end}"')
        with tempfile.TemporaryDirectory() as folder:
            path = os.path.join(folder, "x.wav")
            with open(path, "wb") as f:
                f.write(_riff(_chunk(b"fmt ", _fmt(channels=3)) + _chunk(b"data", _pcm24([0] * 9))
                              + _chunk(b"axml", text.encode()) + _chunk(b"chna", _chna(GOOD_CHNA))))
            return timecode_roundtrip(normalise.from_adm(path))

    # samples 32, 64 and 128 at 48 kHz are written 0.00067, 0.00133 and
    # 0.00267; 32 samples on their own are 0.00067 and 64 are 0.00133

    def test_a_duration_is_the_difference_of_the_written_times(self):
        r = self.roundtrip(("00067", "00066"), ("00133", "00134"), "00267")
        self.assertEqual((r["timecodes"], r["re_encode_mismatches"]), (4, 0), r["examples"])

    def test_a_duration_rounded_on_its_own_is_a_mismatch(self):
        r = self.roundtrip(("00067", "00067"), ("00133", "00133"), "00267")
        self.assertEqual([(x["raw"], x["re_encoded"]) for x in r["examples"]],
                         [("00:00:00.00067", "00:00:00.00066"), ("00:00:00.00133", "00:00:00.00134")])

    def test_a_block_that_stops_short_is_a_mismatch(self):
        r = self.roundtrip(("00067", "00033"), ("00133", "00100"), "00267")
        self.assertEqual([x["re_encoded"] for x in r["examples"]], ["00:00:00.00066", "00:00:00.00134"])

    def test_a_written_time_off_by_one_unit_is_one_mismatch(self):
        r = self.roundtrip(("00067", "00066"), ("00134", "00134"), "00267")
        self.assertEqual(r["re_encode_mismatches"], 1, r["examples"])

    def test_a_block_after_the_next_one_has_no_duration_to_write(self):
        r = self.roundtrip(("00133", "00066"), ("00067", "00200"), "00267")
        self.assertEqual([x["re_encoded"] for x in r["examples"]], [None])


if __name__ == "__main__":
    unittest.main()
