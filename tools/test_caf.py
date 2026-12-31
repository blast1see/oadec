"""Self-tests of `tools/caf.py`, on files made here.

    python tools/test_caf.py
"""
from __future__ import annotations

import struct
import sys
import tempfile
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))

from caf import read_caf  # noqa: E402

FRAMES = [(1, -2), (0x123456, -0x800000)]


class ByteOrder(unittest.TestCase):
    def read(self, flags, order='big', coding=b'lpcm'):
        """What the reader gives of `FRAMES`, their bytes in `order`."""
        desc = struct.pack('>d4s5I', 48000.0, coding, flags, 6, 1, 2, 24)
        pcm = b''.join(v.to_bytes(3, order, signed=True) for f in FRAMES for v in f)
        with tempfile.TemporaryDirectory() as folder:
            path = Path(folder) / 'a.caf'
            path.write_bytes(b'caff' + struct.pack('>HH', 1, 0)
                             + b'desc' + struct.pack('>q', len(desc)) + desc
                             + b'data' + struct.pack('>qI', len(pcm) + 4, 0) + pcm)
            rows, _ = read_caf(str(path))
        return [tuple(int(v * 2 ** 23) for v in row) for row in rows]

    def test_big_endian(self):
        self.assertEqual(self.read(0, 'big'), FRAMES)

    def test_little_endian(self):
        self.assertEqual(self.read(2, 'little'), FRAMES)

    def test_a_flag_it_does_not_read_is_refused(self):
        for flags in (1, 3, 4, 6, 1 << 31):
            with self.subTest(flags=flags), self.assertRaisesRegex(SystemExit, 'flags 0x%x' % flags):
                self.read(flags)

    def test_the_flags_of_another_coding_are_not_read(self):
        with self.assertRaisesRegex(SystemExit, 'format'):
            self.read(2, coding=b'alac')


if __name__ == '__main__':
    unittest.main()
