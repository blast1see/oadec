"""Self-tests of `tools/sofa_to_hrir.py`, on SOFA files made here with h5py:
a small set of four directions is converted and read back sample for sample,
and files the tool cannot read right are refused with a reason. No HRIR set
is needed.

    python tools/test_sofa_to_hrir.py

Needs h5py, as the tool does; without it the tests are skipped.
"""
from __future__ import annotations

import json
import os
import struct
import subprocess
import sys
import tempfile
import unittest

try:
    import h5py
    import numpy as np
except ImportError:  # pragma: no cover
    h5py = None

TOOL = os.path.join(os.path.dirname(os.path.abspath(__file__)), 'sofa_to_hrir.py')


def write_sofa(path, *, ir=None, source=None, source_attrs=None, rate_units='hertz',
               receiver=None):
    """A SimpleFreeFieldHRIR file: four directions of three taps unless told
    otherwise."""
    if ir is None:
        ir = np.arange(4 * 2 * 3, dtype=np.float64).reshape(4, 2, 3) / 32.0
    if source is None:
        source = np.array([[0.0, 0.0, 1.5], [90.0, 0.0, 1.5], [180.0, 30.0, 1.5], [270.0, -30.0, 1.5]])
    with h5py.File(path, 'w') as f:
        f.attrs['Conventions'] = 'SOFA'
        f.attrs['DataType'] = 'FIR'
        f.attrs['License'] = 'made by the test'
        f['Data.IR'] = ir
        f['Data.SamplingRate'] = np.array([48000.0])
        if rate_units is not None:
            f['Data.SamplingRate'].attrs['Units'] = rate_units
        f['Data.Delay'] = np.zeros((1, 2))
        f['SourcePosition'] = source
        for k, v in (source_attrs or {'Type': 'spherical', 'Units': 'degree, degree, metre'}).items():
            f['SourcePosition'].attrs[k] = v
        f['ReceiverPosition'] = receiver if receiver is not None else np.array(
            [[[0.0], [0.09], [0.0]], [[0.0], [-0.09], [0.0]]])
        f['ReceiverPosition'].attrs['Type'] = 'cartesian'
        f['ReceiverPosition'].attrs['Units'] = 'metre'


def convert(sofa, wav):
    return subprocess.run([sys.executable, '-I', TOOL, sofa, wav], capture_output=True, text=True)


def read_float_wave(path):
    b = open(path, 'rb').read()
    i, fmt = 12, None
    while i < len(b):
        tag, n = b[i:i + 4], struct.unpack('<I', b[i + 4:i + 8])[0]
        if tag == b'fmt ':
            fmt = struct.unpack('<HHI', b[i + 8:i + 16])
        if tag == b'data':
            return fmt, np.frombuffer(b[i + 8:i + 8 + n], '<f4')
        i += 8 + n + (n & 1)
    raise AssertionError('no data chunk')


@unittest.skipIf(h5py is None, 'h5py is not installed')
class SofaToHrir(unittest.TestCase):
    def setUp(self):
        self.dir = tempfile.TemporaryDirectory()
        self.sofa = os.path.join(self.dir.name, 'in.sofa')
        self.wav = os.path.join(self.dir.name, 'out.wav')

    def tearDown(self):
        self.dir.cleanup()

    def refused(self, why, **kw):
        write_sofa(self.sofa, **kw)
        r = convert(self.sofa, self.wav)
        self.assertNotEqual(r.returncode, 0, r.stderr)
        self.assertIn(why, r.stderr)
        self.assertFalse(os.path.exists(self.wav), 'nothing is written of a file refused')

    def test_a_set_is_the_responses_of_the_file(self):
        write_sofa(self.sofa)
        r = convert(self.sofa, self.wav)
        self.assertEqual(r.returncode, 0, r.stderr)
        fmt, samples = read_float_wave(self.wav)
        self.assertEqual(fmt, (3, 2, 48000))
        ir = np.arange(4 * 2 * 3, dtype=np.float64).reshape(4, 2, 3) / 32.0
        # directions one after another, each taps frames of (left, right)
        want = np.transpose(ir, (0, 2, 1)).reshape(-1)
        self.assertEqual(samples.tolist(), want.astype('<f4').tolist())
        d = json.load(open(self.wav[:-4] + '.json', encoding='utf-8'))
        self.assertEqual((d['format'], d['version'], d['sample_rate'], d['taps']), ('oadec-hrir', 1, 48000, 3))
        self.assertEqual(d['directions'][2], [180.0, 30.0, 1.5])
        self.assertEqual(d['license'], 'made by the test')

    def test_the_left_ear_is_the_receiver_on_the_left(self):
        write_sofa(self.sofa, receiver=np.array([[[0.0], [-0.09], [0.0]], [[0.0], [0.09], [0.0]]]))
        self.assertEqual(convert(self.sofa, self.wav).returncode, 0)
        _, samples = read_float_wave(self.wav)
        ir = np.arange(4 * 2 * 3, dtype=np.float64).reshape(4, 2, 3) / 32.0
        self.assertEqual(samples[0], np.float32(ir[0, 1, 0]))

    def test_cartesian_positions_are_turned_to_spherical(self):
        source = np.array([[1.0, 0.0, 0.0], [0.0, 2.0, 0.0], [-1.0, 0.0, 0.0], [0.0, 0.0, 1.0]])
        write_sofa(self.sofa, source=source, source_attrs={'Type': 'cartesian', 'Units': 'metre'})
        self.assertEqual(convert(self.sofa, self.wav).returncode, 0)
        d = json.load(open(self.wav[:-4] + '.json', encoding='utf-8'))
        self.assertEqual([round(x, 9) for x in d['directions'][1]], [90.0, 0.0, 2.0])
        self.assertEqual([round(x, 9) for x in d['directions'][3]], [0.0, 90.0, 1.0])

    def test_no_responses_are_refused(self):
        self.refused('holds no response', ir=np.zeros((0, 2, 3)), source=np.zeros((0, 3)))
        self.refused('holds no response', ir=np.zeros((4, 2, 0)))

    def test_a_position_type_it_does_not_know_is_refused(self):
        self.refused("Type 'polar'", source_attrs={'Type': 'polar', 'Units': 'degree, degree, metre'})

    def test_positions_without_their_type_and_units_are_refused(self):
        self.refused('does not say its Type and Units', source_attrs={'Type': 'spherical'})

    def test_angles_in_radians_are_refused(self):
        self.refused('this reads degree, degree, metre',
                     source_attrs={'Type': 'spherical', 'Units': 'radian, radian, metre'})

    def test_a_rate_not_in_hertz_is_refused(self):
        self.refused('this reads hertz', rate_units='kHz')
        self.refused('this reads hertz', rate_units=None)


if __name__ == '__main__':
    unittest.main()
