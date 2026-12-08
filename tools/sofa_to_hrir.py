#!/usr/bin/env python3
"""Make oadec's HRIR set of a SOFA file, for `oadec decode --render binaural`.

    python tools/sofa_to_hrir.py IN.sofa OUT.wav

A SOFA file (AES69) holds head-related impulse responses in HDF5, which the
decoder does not read. This writes the same responses as oadec's own set:
OUT.wav, a WAVE file of two channels of 32-bit IEEE float, the left ear and
the right, with the responses of the directions one after another (`taps`
frames each); and OUT.json beside it, which gives the sample rate, the taps,
the directions (azimuth and elevation in degrees, distance in metres, in the
order of the responses), the SOFA file's name and the licence it states.
docs/render.md describes both files.

It reads a file of the SimpleFreeFieldHRIR convention, or any SOFA file of
its shape: impulse responses (`DataType` FIR) of M directions, 2 receivers
and N taps, one sample rate, no delays, the listener at the origin facing
the front. The receiver further to the left (larger y) is the left ear.
Directions given as Cartesian positions are turned to spherical ones. The
file must say what its numbers are: the sample rate in hertz, the source
positions of a `Type` and `Units`, spherical ones in degrees and metres; a
file without responses, of another position type or of other units is
refused (`tools/test_sofa_to_hrir.py`).

Nothing is resampled or interpolated: the set keeps the rate and the
directions of the SOFA file, and oadec refuses it for a stream at another
rate. Needs h5py (and numpy, which h5py brings); nothing else in oadec does.

No set is part of oadec. SADIE II (University of York; Apache-2.0; Armstrong
et al., "A Perceptual Evaluation of Individual and Non-Individual HRTFs: A
Case Study of the SADIE II Database", Applied Sciences 8(11), 2029, 2018,
doi:10.3390/app8112029) publishes SOFA files at 48 kHz that this converts.
"""

import argparse
import json
import os
import struct
import sys

import h5py
import numpy as np

FORMAT = 'oadec-hrir'
VERSION = 1


def text(v):
    """An attribute as a string."""
    if isinstance(v, bytes):
        return v.decode('utf-8', 'replace')
    if isinstance(v, np.ndarray) and v.size == 1:
        return text(v.reshape(-1)[0])
    return str(v)


def attr(node, name, default=''):
    return text(node.attrs[name]) if name in node.attrs else default


METRES = {'metre', 'metres', 'meter', 'meters'}
DEGREES = {'degree', 'degrees'}


def units(node):
    """The `Units` attribute of `node` as a list, one entry a coordinate; empty
    when it has none."""
    u = attr(node, 'Units')
    return [x.strip().lower() for x in u.replace(',', ' ').split()] if u else []


def kind_of(path, name, node):
    """What `Type` says of the coordinates of variable `name`: 'cartesian' or
    'spherical' (cartesian when it says nothing, as AES69 has it), refused
    otherwise. Spherical coordinates must say their units, degrees and
    metres: angles in radians would be read as degrees."""
    kind = attr(node, 'Type', 'cartesian')
    if kind not in ('cartesian', 'spherical'):
        raise SystemExit(f'{path}: {name} is of Type {kind!r}; this reads cartesian or spherical')
    u = units(node)
    if kind == 'spherical':
        if len(u) != 3 or u[0] not in DEGREES or u[1] not in DEGREES or u[2] not in METRES:
            raise SystemExit(f'{path}: {name} is spherical in units {attr(node, "Units")!r}; '
                             'this reads degree, degree, metre')
    elif u and not all(x in METRES for x in u):
        raise SystemExit(f'{path}: {name} is cartesian in units {attr(node, "Units")!r}; this reads metres')
    return kind


def cartesian(position, kind):
    """Rows of (x, y, z) from rows given as `kind` (spherical: degrees, degrees, metres)."""
    p = np.asarray(position, dtype=np.float64).reshape(-1, 3)
    if kind == 'spherical':
        az, el, r = np.radians(p[:, 0]), np.radians(p[:, 1]), p[:, 2]
        return np.stack([r * np.cos(el) * np.cos(az), r * np.cos(el) * np.sin(az), r * np.sin(el)], 1)
    return p


def spherical(xyz):
    """Rows of (azimuth, elevation, distance) from rows of (x, y, z)."""
    x, y, z = xyz[:, 0], xyz[:, 1], xyz[:, 2]
    az = np.degrees(np.arctan2(y, x)) % 360.0
    el = np.degrees(np.arctan2(z, np.hypot(x, y)))
    return np.stack([az, el, np.sqrt(x * x + y * y + z * z)], 1)


def same_direction(v, want):
    v = np.asarray(v, dtype=np.float64).reshape(-1)
    return v.shape == (3,) and np.linalg.norm(v) > 0 and np.allclose(v / np.linalg.norm(v), want, atol=1e-6)


def variable(f, name):
    if name not in f:
        raise SystemExit(f'{name}: not in the file; it is not a SOFA file of impulse responses')
    return f[name]


def read(path):
    with h5py.File(path, 'r') as f:
        if attr(f, 'Conventions') != 'SOFA':
            raise SystemExit(f'{path}: not a SOFA file (Conventions is {attr(f, "Conventions")!r})')
        if attr(f, 'DataType') != 'FIR':
            raise SystemExit(f'{path}: DataType {attr(f, "DataType")!r}; this reads impulse responses (FIR)')
        ir = np.asarray(variable(f, 'Data.IR')[...], dtype=np.float64)
        if ir.ndim != 3 or ir.shape[1] != 2:
            raise SystemExit(f'{path}: Data.IR is {ir.shape}; this reads directions x 2 receivers x taps')
        if ir.shape[0] == 0 or ir.shape[2] == 0:
            raise SystemExit(f'{path}: Data.IR is {ir.shape}; it holds no response')
        rate_node = variable(f, 'Data.SamplingRate')
        if units(rate_node) not in (['hertz'], ['hz']):
            raise SystemExit(f'{path}: Data.SamplingRate is in units {attr(rate_node, "Units")!r}; '
                             'this reads hertz')
        rates = np.unique(np.asarray(rate_node[...]).reshape(-1))
        if len(rates) != 1 or rates[0] != round(rates[0]) or rates[0] <= 0:
            raise SystemExit(f'{path}: sample rates {rates.tolist()}; this reads one rate of whole hertz')
        if 'Data.Delay' in f and np.any(np.asarray(f['Data.Delay'][...]) != 0):
            raise SystemExit(f'{path}: Data.Delay is not zero; this reads responses that hold their delays')
        for name, want in (('ListenerView', (1.0, 0.0, 0.0)), ('ListenerUp', (0.0, 0.0, 1.0))):
            if name in f:
                v = cartesian(f[name][...], kind_of(path, name, f[name]))
                if not all(same_direction(row, want) for row in v):
                    raise SystemExit(f'{path}: {name} is {v.tolist()}; this reads a listener facing the front, upright')
        if 'ListenerPosition' in f and np.any(np.asarray(f['ListenerPosition'][...]) != 0):
            raise SystemExit(f'{path}: the listener is not at the origin; this reads directions from the origin')
        source = variable(f, 'SourcePosition')
        if 'Type' not in source.attrs or 'Units' not in source.attrs:
            raise SystemExit(f'{path}: SourcePosition does not say its Type and Units')
        kind = kind_of(path, 'SourcePosition', source)
        positions = np.asarray(source[...], dtype=np.float64).reshape(-1, 3)
        if len(positions) == 1 and len(ir) > 1:
            raise SystemExit(f'{path}: one source position for {len(ir)} responses')
        if len(positions) != len(ir):
            raise SystemExit(f'{path}: {len(positions)} source positions for {len(ir)} responses')
        directions = positions if kind == 'spherical' else spherical(positions)
        left = 0
        if 'ReceiverPosition' in f:
            r = np.asarray(f['ReceiverPosition'][...], dtype=np.float64).reshape(2, 3, -1)[:, :, 0]
            r = cartesian(r, kind_of(path, 'ReceiverPosition', f['ReceiverPosition']))
            if r[1, 1] > r[0, 1]:
                left = 1
        ir = ir[:, [left, 1 - left], :]
        if not np.all(np.isfinite(ir)) or not np.all(np.isfinite(directions)):
            raise SystemExit(f'{path}: a response or a direction is not a number')
        about = {
            'license': attr(f, 'License', 'none given in the SOFA file'),
            'title': ' '.join(x for x in (attr(f, 'DatabaseName'), attr(f, 'Title')) if x),
            'references': attr(f, 'References'),
        }
        return int(rates[0]), ir, directions, about


def float_wave(path, frames, rate):
    """Writes interleaved two-channel float32 frames as a WAVE_FORMAT_IEEE_FLOAT file."""
    data = np.ascontiguousarray(frames, dtype='<f4').tobytes()
    if len(data) > 0xFFFFFFFF - 64:
        raise SystemExit('the set is too large for a WAVE file')
    fmt = struct.pack('<HHIIHHH', 3, 2, rate, rate * 8, 8, 32, 0)
    fact = struct.pack('<I', len(frames))
    with open(path, 'wb') as out:
        out.write(b'RIFF' + struct.pack('<I', 4 + 8 + len(fmt) + 8 + len(fact) + 8 + len(data)) + b'WAVE')
        out.write(b'fmt ' + struct.pack('<I', len(fmt)) + fmt)
        out.write(b'fact' + struct.pack('<I', len(fact)) + fact)
        out.write(b'data' + struct.pack('<I', len(data)) + data)


def main():
    ap = argparse.ArgumentParser(description=(__doc__ or '').split('\n\n')[0])
    ap.add_argument('sofa', help='the SOFA file')
    ap.add_argument('wav', help='the WAVE file to write; the JSON file is written beside it')
    a = ap.parse_args()
    if not a.wav.lower().endswith('.wav'):
        raise SystemExit(f'{a.wav}: name the WAVE file .wav; the JSON file takes the same name')
    rate, ir, directions, about = read(a.sofa)
    m, _, taps = ir.shape
    # directions one after another, each taps frames of (left, right)
    frames = np.transpose(ir, (0, 2, 1)).reshape(m * taps, 2)
    float_wave(a.wav, frames, rate)
    description = {
        'format': FORMAT,
        'version': VERSION,
        'sample_rate': rate,
        'taps': int(taps),
        'directions': [[float(x) for x in d] for d in directions],
        'source': os.path.basename(a.sofa),
        'license': about['license'],
        'title': about['title'],
        'references': about['references'],
    }
    json_path = a.wav[:-4] + '.json'
    head = {k: v for k, v in description.items() if k != 'directions'}
    with open(json_path, 'w', encoding='utf-8') as out:
        # one direction a line
        out.write(json.dumps(head, indent=1)[:-2] + ',\n "directions": [\n')
        out.write(',\n'.join('  ' + json.dumps(d) for d in description['directions']))
        out.write('\n ]\n}\n')
    worst = float(np.max(np.abs(ir)))
    print(f'{a.wav}: {m} directions of {taps} taps at {rate} Hz, largest sample {worst:.4f}; '
          f'{json_path}', file=sys.stderr)


if __name__ == '__main__':
    main()
