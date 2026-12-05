"""Self-tests of `tools/joc_bands.py --format-floor`, on signals made here: a
reference whose level falls by some 60 dB from the bottom of the band to the
top, as a film's does, and decodes of it that differ from it by known amounts.
No stream and no Dolby output is needed.

    python tools/test_joc_bands.py
"""
from __future__ import annotations

import sys
import unittest
from pathlib import Path

import numpy as np

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))

import joc_bands  # noqa: E402

RATE = joc_bands.RATE


def falling_reference(seconds=10.0, channels=2, seed=7):
    """Noise shaped to fall 3 dB an octave and 60 dB over the band, a few
    tenths of full scale, in 32-bit float as a Dolby decode is."""
    rng = np.random.default_rng(seed)
    n = int(seconds * RATE)
    spectrum = np.fft.rfft(rng.standard_normal((n, channels)), axis=0)
    hz = np.fft.rfftfreq(n, 1 / RATE)
    shape = 10 ** (-60 * (hz / hz[-1]) / 20) / np.sqrt(np.maximum(hz, 20.0) / 20.0)
    x = np.fft.irfft(spectrum * shape[:, None], n, axis=0)
    x *= 0.3 / np.max(np.abs(x))
    return x.astype(np.float32).astype(np.float64)


class FormatFloor(unittest.TestCase):
    def setUp(self):
        self.reference = falling_reference()
        self.at_24_bits = np.round(self.reference * 2.0 ** 23) / 2.0 ** 23

    def test_a_24_bit_copy_of_the_reference_stands_at_the_floor(self):
        record = joc_bands.compare(self.at_24_bits, self.reference, format_floor=True)
        for o in record['objects']:
            self.assertEqual(o['snr_db'], o['snr_of_the_reference_at_24_bits_db'])
            for band in o['bands']:
                self.assertEqual(band['snr_db'], band['snr_of_the_reference_at_24_bits_db'])
            # the floor is white: the top band, 60 dB quieter, is about 60 dB nearer to it
            self.assertLess(o['bands'][48]['snr_db'], o['bands'][2]['snr_db'] - 40)

    def test_a_decode_further_than_the_rounding_stands_below_the_floor(self):
        rng = np.random.default_rng(3)
        ours = self.at_24_bits + rng.standard_normal(self.reference.shape) * 1e-5
        record = joc_bands.compare(ours, self.reference, format_floor=True)
        for o in record['objects']:
            self.assertLess(o['snr_db'], o['snr_of_the_reference_at_24_bits_db'] - 20)

    def test_without_the_switch_the_record_is_unchanged(self):
        plain = joc_bands.compare(self.at_24_bits, self.reference)
        self.assertNotIn('snr_of_the_reference_at_24_bits_db', plain['objects'][0])
        self.assertNotIn('snr_of_the_reference_at_24_bits_db', plain['objects'][0]['bands'][0])
        with_floor = joc_bands.compare(self.at_24_bits, self.reference, format_floor=True)
        for a, b in zip(plain['objects'], with_floor['objects']):
            b = dict(b)
            b.pop('snr_of_the_reference_at_24_bits_db')
            b['bands'] = [{k: v for k, v in band.items() if k != 'snr_of_the_reference_at_24_bits_db'} for band in b['bands']]
            self.assertEqual(a, b)


if __name__ == '__main__':
    unittest.main()
