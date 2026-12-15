#!/usr/bin/env python3
"""The fill of a coupling channel coded with the hybrid transform, as Dolby's
decoder was measured to draw it, and the figures that say how a decode with
it stands to another decoder's.

Annex E of ETSI TS 102 366 codes the coupling channel of an E-AC-3 frame
with the adaptive hybrid transform when it is in coupling in all six blocks
and `cplahtinu` is set, and gives a coefficient whose `hebap` is 0 no bits
and no value: the transform across the six blocks has nothing to give it.
Dolby's Reference Player 4.3 puts a value there all the same, in every
channel coupled to it that asks for dither. Read off its decodes of five
streams (round 8, WP2a step 1), the value is:

- drawn after the coupling channel has been taken to each coupled channel,
  where the coupled dither of ordinary coupling is drawn (clause 7.4 with
  clause 7.3.4), and before spectral extension, whose notch at the border of
  its region then takes it too;
- in block `blk`, for channel `ch` (full-bandwidth channels in coded order),
  the next draw of the channel's coupled state of that block, one draw for
  each coefficient without bits in rising order, nothing for the others;
- of the size of the hybrid transform's own dither, `2 * ((sum * 28378) >>
  15)` in units of `2^-15` where `sum` is `(a >> 1) + (b >> 1)` of the two
  draws: the ordinary value times `sqrt(6)`;
- times the coupling channel's exponent and the channel's coordinate (and
  the sign of the phase flag in 2/0), as any coupled coefficient.

The generator and its seeds are those of `crates/oadec-eac3/src/dither.rs`:
16 bits, `x -> x * 47989 + 3`, sixty states a frame seeded from the 16 bits
that end 18 bits before the end of a frame of an independent substream, the
thirty own ones first and the thirty coupled ones after, block by block and
channel by channel. This file states them again so that the rule can be
read and checked without the decoder.

    python tools/aht_cpl_fill.py draws --tail 0x145F --channel 1 [--count 3]

prints, block by block, the first `--count` values the rule draws for the
coefficients without bits of channel `--channel` of a frame whose tail word
is `--tail`, in units of `2^-15`.

    oadec decode --aht-coupling-fill none stream.ec3 -o none.wav
    oadec decode --aht-coupling-fill dolby stream.ec3 -o dolby.wav
    python tools/aht_cpl_fill.py measure reference.f32 none.wav dolby.wav --channels 6 --first 109 --sub-bands 7

sets the two decodes of this decoder, without the fill and with it, against
a reference decode of the same stream (32-bit float, the channels
interleaved in the order of a WAVE file, starting `--lag` samples, 256 when
absent, into this decoder's). Each decode is taken back to its coefficients
(`tools/dither_probe.py`); the first `--skip-frames` frames (2) and the last
frame are left out. For every channel, under the names the JSON report gives
them:

- `coupled_snr_db`: the power of the reference over the power of what is
  left of it once the decode is taken out, over the coupled region
  (`--first`, and twelve coefficients a sub-band), for `none` and `dolby`,
  and `coupled_gain_db`, the second less the first;
- `full_band_snr_db`: the same over every coefficient, for both;
- `bound_db`: the power of the reference over the power of what is left of
  it outside the coupled region, of `none` (the most a full-band figure can
  reach if the coupled region were perfect);
- `fill_db`: the power of what the fill changed (`dolby` less `none`) over
  the power of the reference, over the coupled region; `null` where it
  changed nothing.

The report is JSON, and the same decodes give the same report.

    python tools/aht_cpl_fill.py --self-test

checks the generator stated here against the numbers `dither.rs` holds, the
rule against the values read off Dolby's decodes, and `measure` against
decodes whose figures are known.

Exit code: 0, 1 when a self-test fails or two decodes cannot be compared as
asked, 2 on a usage error.
"""

import argparse
import json
import sys
import tempfile
from pathlib import Path

import numpy as np

sys.path.insert(0, str(Path(__file__).resolve().parent))
from dither_probe import HALF, coefficients, read_decode, samples  # noqa: E402

BLOCKS = 6  # blocks of a frame
SLOTS = 5  # full-bandwidth channels a frame may have
SUB_BAND = 12  # coefficients of a coupling sub-band
MULTIPLIER = 47989
DRAW = 3  # what a draw adds
SEED = 1  # what a step of the seed generator adds
HYBRID_SCALE = 28378  # sqrt(3)/2 in units of 2^-15
OWN, COUPLED = 0, 1


def signed(x):
    return ((x + 32768) & 0xFFFF) - 32768


def seed_from_tail(word):
    """The sixty states of a frame of an independent substream whose tail
    word is `word`: `states[blk][ch][part]`, the own ones first."""
    states = [[[0, 0] for _ in range(SLOTS)] for _ in range(BLOCKS)]
    g = word & 0xFFFF
    for part in (OWN, COUPLED):
        for blk in range(BLOCKS):
            for ch in range(SLOTS):
                g = (g * MULTIPLIER + SEED) & 0xFFFF
                states[blk][ch][part] = g
    return states


def draw_sum(states, blk, ch, part):
    """Two draws of a state, as the sum of their halves; moves the state."""
    a = (states[blk][ch][part] * MULTIPLIER + DRAW) & 0xFFFF
    b = (a * MULTIPLIER + DRAW) & 0xFFFF
    states[blk][ch][part] = b
    return (signed(a) >> 1) + (signed(b) >> 1)


def hybrid_value(s):
    """The value of a coefficient of the hybrid transform without bits, in
    units of 2^-15, from the sum of two draws."""
    return 2 * ((s * HYBRID_SCALE) >> 15)


def fill(word, ch, counts):
    """What the rule gives the coefficients without bits of channel `ch` in
    a frame whose tail word is `word`: for each block, `counts[blk]` values
    in units of 2^-15, in rising order of the coefficients."""
    states = seed_from_tail(word)
    return [[hybrid_value(draw_sum(states, blk, ch, COUPLED)) for _ in range(counts[blk])]
            for blk in range(BLOCKS)]


# ---- measure

def power(x):
    return float(np.sum(x * x))


def ratio_db(signal, rest):
    if signal <= 0:
        return None
    return 200.0 if rest <= 0 else round(float(10 * np.log10(signal / rest)), 2)


class Incomparable(Exception):
    """Two decodes and a reference that cannot be compared as asked."""


def compare(reference, none, dolby, first, sub_bands, lag, skip_frames):
    """The figures of `measure` for every channel. Raises `Incomparable`
    where the decodes, `lag` samples in, and the reference share no block
    beyond those left out."""
    shared = min(len(reference), len(none) - lag, len(dolby) - lag)
    n = max(shared, 0) // HALF * HALF
    # a run of n samples holds n / 256 - 1 whole blocks of 512
    # (`dither_probe.coefficients`)
    blocks = max(n // HALF - 1, 0)
    head, tail = skip_frames * BLOCKS, BLOCKS
    if blocks <= head + tail:
        raise Incomparable(
            f'too little to compare: past the lag of {lag} samples the decodes and the reference '
            f'share {blocks} blocks, and {head + tail} are left out')
    region = slice(first, min(first + SUB_BAND * sub_bands, HALF))
    rows = []
    for ch in range(reference.shape[1]):
        theirs = coefficients(reference[:n, ch])
        plain = coefficients(none[lag:lag + n, ch])
        filled = coefficients(dolby[lag:lag + n, ch])
        theirs, plain, filled = (x[head:len(x) - tail] for x in (theirs, plain, filled))
        outside = np.ones(HALF, dtype=bool)
        outside[region] = False
        coupled = power(theirs[:, region])
        moved = power(filled[:, region] - plain[:, region])
        snr_none = ratio_db(coupled, power(theirs[:, region] - plain[:, region]))
        snr_dolby = ratio_db(coupled, power(theirs[:, region] - filled[:, region]))
        rows.append({
            'channel': ch,
            'coupled_snr_db': {'none': snr_none, 'dolby': snr_dolby},
            'coupled_gain_db': None if None in (snr_none, snr_dolby) else round(snr_dolby - snr_none, 2),
            'full_band_snr_db': {
                'none': ratio_db(power(theirs), power(theirs - plain)),
                'dolby': ratio_db(power(theirs), power(theirs - filled)),
            },
            'bound_db': ratio_db(power(theirs), power(theirs[:, outside] - plain[:, outside])),
            'fill_db': None if moved <= 0 or coupled <= 0 else round(float(10 * np.log10(moved / coupled)), 2),
        })
    return {
        'blocks_compared': blocks - head - tail,
        'lag': lag,
        'coupled_region': [region.start, region.stop],
        'channels': rows,
    }


# ---- self-test

# Read off Dolby Reference Player 4.3's decodes of locally encoded streams
# (round 8, WP2a step 1): in a frame whose tail word is the first number,
# coefficient `bin` of the centre (channel 1 of 3/2) is the first of the
# frame without bits in every block, and what the decode has there, over
# the exponent and the coordinate, rounded to whole units of 2^-15, is the
# six numbers, one a block. The same numbers stand in the decoder's test
# `aht_coupling_zero_bins_follow_the_identified_fill`.
DOLBY = [
    (0x145F, 157, [21273, 46630, 26916, 2902, 33862, 5594]),
    (0xCEF0, 160, [6598, 27623, 31710, 6302, 17220, 43259]),
    (0x3274, 192, [-25168, 4698, -34809, -7700, 640, 21776]),
    (0xF42F, 136, [22021, -19688, -2264, 35241, -19928, -7072]),
    (0x273C, 96, [12508, 21478, 28251, 18946, -18218, 4192]),
    (0x88B6, 106, [-16442, 9864, 22165, -38867, 48882, 45397]),
    (0x8BB7, 103, [34533, 9618, 20555, 27413, -1874, 14475]),
]
# How far a value of the rule may stand from Dolby's, in units of 2^-15:
# Dolby's numbers are read through its 32-bit float output and a transform,
# and differ from whole numbers by up to a few tenths of a unit.
TOLERANCE = 2


def known(rng, blocks):
    """Coefficients of `blocks` blocks of two channels."""
    return [rng.standard_normal((blocks, HALF)) * 1e-2 for _ in range(2)]


def self_test():
    checks = {}
    # the generator: the numbers of dither.rs's tests
    states = seed_from_tail(0x150A)
    checks['the own states of a frame seeded from 0x150A are dither.rs\'s'] = (
        [states[0][ch][OWN] for ch in range(SLOTS)] == [60307, 2864, 11505, 38182, 60511]
        and [states[2][ch][OWN] for ch in range(SLOTS)] == [56841, 3358, 59575, 2212, 48885])
    own = [hybrid_value(draw_sum(states, 0, 2, OWN)) for _ in range(10)]
    checks['the hybrid draws of channel 2 block 0 are dither.rs\'s'] = own == [
        -1676, 31064, -7890, 11602, 1524, -17946, 10608, 54156, -24982, -29268]
    states = seed_from_tail(0x31EF)
    checks['the coupled states come after the own ones'] = (
        [states[1][0][COUPLED], states[1][1][COUPLED]] == [35163, 16280]
        and [states[4][0][COUPLED], states[4][1][COUPLED]] == [24738, 32779])
    # the rule against Dolby's numbers
    for word, bin_, want in DOLBY:
        got = [values[0] for values in fill(word, 1, [1] * BLOCKS)]
        worst = max(abs(g - w) for g, w in zip(got, want))
        checks[f'tail {word:#06x} bin {bin_}: within {TOLERANCE} of Dolby (worst {worst})'] = worst <= TOLERANCE
    # a value of the hybrid size: even, and never above sqrt(3) in magnitude
    values = [v for block in fill(0x1234, 3, [500] * BLOCKS) for v in block]
    checks['every value is even and within sqrt(3)'] = all(
        v % 2 == 0 and abs(v) <= 2 * HYBRID_SCALE for v in values)
    checks['the draw is the ordinary one sqrt(6) as large'] = abs(
        np.std(values) / 32768 - np.sqrt(6) * np.sqrt(1 / 12)) < 0.01
    # a draw of the wrong state is told apart
    other = seed_from_tail(0x145F)
    wrong = [hybrid_value(draw_sum(other, blk, 1, OWN)) for blk in range(BLOCKS)]
    checks['the own state does not give Dolby\'s numbers'] = max(
        abs(g - w) for g, w in zip(wrong, DOLBY[0][2])) > 100 * TOLERANCE

    # measure: decodes whose figures are known
    rng = np.random.default_rng(20261202)
    frames = 8
    blocks = frames * BLOCKS
    first, sub_bands = 109, 3
    region = slice(first, first + SUB_BAND * sub_bands)
    theirs = known(rng, blocks)
    plain, filled = [], []
    for ch in range(2):
        p = theirs[ch].copy()
        p[:, region] *= 0.5  # half of the coupled region is missing: 6.02 dB
        f = theirs[ch].copy()
        f[:, region] *= 0.99  # one hundredth missing: 40 dB
        outside = np.ones(HALF, dtype=bool)
        outside[region] = False
        p[:, outside] += rng.standard_normal(p[:, outside].shape) * 1e-5  # 60 dB outside
        f[:, outside] = p[:, outside]
        plain.append(p)
        filled.append(f)
    lag = 256

    def as_pcm(blocks_of):
        return np.stack([samples(c) for c in blocks_of], axis=1)

    reference = as_pcm(theirs)[lag:]
    ours_none, ours_dolby = as_pcm(plain), as_pcm(filled)
    # the reference starts `lag` samples into ours: block b of ours is block
    # b - 1 of the reference, so the reference is read from its second block
    report = compare(reference, ours_none, ours_dolby, first, sub_bands, lag, 2)
    row = report['channels'][0]
    checks['coupled SNR of the decode that halves the region: 6.02 dB'] = (
        abs(row['coupled_snr_db']['none'] - 6.02) < 0.01)
    checks['coupled SNR of the decode that keeps 99 %: 40 dB'] = (
        abs(row['coupled_snr_db']['dolby'] - 40.0) < 0.01)
    checks['the gain is the difference'] = abs(row['coupled_gain_db'] - 33.98) < 0.02
    want_bound = 10 * np.log10(1 / (1e-10 * (HALF - SUB_BAND * sub_bands) / (1e-4 * HALF)))
    checks['the bound is the error outside the region'] = abs(row['bound_db'] - want_bound) < 0.3
    checks['the fill is what the second decode changed'] = abs(
        row['fill_db'] - 10 * np.log10(0.49 ** 2)) < 0.01
    # finding B2 of the round 8 review: a run of n samples holds n / 256 - 1
    # whole blocks of 512, here the reference's `blocks`, and the report
    # counts those compared, the first two frames and the last left out
    checks['the blocks compared are those of the figures'] = (
        report['blocks_compared'] == blocks - 1 - 3 * BLOCKS)
    # a decode shorter than the lag, and decodes that share too few blocks,
    # are told as such and not as a failure of numpy
    for what, args in (
            ('a decode shorter than the lag',
             (reference, ours_none[:lag // 2], ours_dolby, first, sub_bands, lag, 2)),
            ('a lag longer than the decodes',
             (reference, ours_none, ours_dolby, first, sub_bands, len(ours_none) + 1, 2)),
            ('fewer blocks than are left out',
             (reference[:4 * HALF], ours_none, ours_dolby, first, sub_bands, lag, 2))):
        try:
            compare(*args)
            checks[f'{what}: refused'] = False
        except Incomparable:
            checks[f'{what}: refused'] = True
    with tempfile.TemporaryDirectory() as tmp:
        names = [Path(tmp) / name for name in ('reference.f32', 'none.f32', 'dolby.f32')]
        for name, pcm in zip(names, (reference, ours_none[:lag // 2], ours_dolby)):
            name.write_bytes(pcm.astype('<f4').tobytes())
        code = main(['measure', *map(str, names), '--channels', '2', '--first', str(first),
                     '--sub-bands', str(sub_bands)])
        checks['measure ends with 1 where the decodes cannot be compared'] = code == 1
    same = compare(reference, ours_none, ours_none, first, sub_bands, lag, 2)
    checks['two equal decodes: no fill'] = all(c['fill_db'] is None for c in same['channels'])
    checks['the report is the same twice'] = json.dumps(report) == json.dumps(
        compare(reference, ours_none, ours_dolby, first, sub_bands, lag, 2))
    for name, ok in checks.items():
        print(f'{"ok  " if ok else "FAIL"} {name}')
    return 0 if all(checks.values()) else 1


def main(argv=None):
    parser = argparse.ArgumentParser(
        description='The fill of a hybrid-transform coupling channel, and how a decode with it stands.')
    parser.add_argument('--self-test', action='store_true')
    sub = parser.add_subparsers(dest='command')
    d = sub.add_parser('draws', help='the values the rule draws for a frame')
    d.add_argument('--tail', required=True, type=lambda s: int(s, 0), help='the tail word of the frame')
    d.add_argument('--channel', required=True, type=int, help='full-bandwidth channel, coded order')
    d.add_argument('--count', type=int, default=1, help='values a block')
    m = sub.add_parser('measure', help='two decodes of this decoder against a reference')
    m.add_argument('reference')
    m.add_argument('none')
    m.add_argument('dolby')
    m.add_argument('--channels', required=True, type=int)
    m.add_argument('--first', required=True, type=int, help='first coupled coefficient')
    m.add_argument('--sub-bands', required=True, type=int)
    m.add_argument('--lag', type=int, default=256)
    m.add_argument('--skip-frames', type=int, default=2)
    m.add_argument('--out')
    args = parser.parse_args(argv)
    if args.self_test:
        return self_test()
    if args.command == 'draws':
        if not 0 <= args.channel < SLOTS or args.count < 0:
            parser.error('a channel is 0 to 4, and a count not below 0')
        for blk, values in enumerate(fill(args.tail, args.channel, [args.count] * BLOCKS)):
            print(f'block {blk}: {" ".join(str(v) for v in values)}')
        return 0
    if args.command == 'measure':
        if (args.first < 0 or args.sub_bands < 1 or args.lag < 0 or args.skip_frames < 0
                or args.channels < 1):
            parser.error('--first, --lag and --skip-frames are not below 0, --sub-bands and '
                         '--channels not below 1')
        reference, none, dolby = (read_decode(p, args.channels)
                                  for p in (args.reference, args.none, args.dolby))
        try:
            report = compare(reference, none, dolby, args.first, args.sub_bands, args.lag,
                             args.skip_frames)
        except Incomparable as e:
            print(f'error: {e}', file=sys.stderr)
            return 1
        text = json.dumps(report, indent=1)
        if args.out:
            Path(args.out).write_text(text + '\n')
        print(text)
        return 0
    parser.print_usage()
    return 2


if __name__ == '__main__':
    sys.exit(main())
