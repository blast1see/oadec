//! The precision coefficients are held in.
//!
//! The standard gives the values of a decode and leaves open how exactly a
//! decoder works them out. Dolby's Reference Player 4.3 was measured, from its
//! output alone, to hold a coefficient as a mantissa of 15 bits and a sign and
//! an exponent of its own, `m * 2^(-15 - e)`, and to round down where a result
//! has more bits (`docs/eac3.md`). These are those steps. Every value before
//! them is exact in an `f64`, so that they give the same numbers as whole
//! number arithmetic does.

use std::ops::Range;

/// `2^n`, for any `n` a coefficient comes near.
pub(crate) const fn pow2(n: i32) -> f64 {
    f64::from_bits(((1023 + n) as u64) << 52)
}

/// `x` rounded down (to minus infinity) to its first 15 bits.
pub(crate) fn floor15(x: f64) -> f64 {
    /// The bits of an `f64` behind the first 15, the leading one counted.
    const BELOW: u64 = (1 << 38) - 1;
    let bits = x.to_bits();
    // down is away from nought for a negative number
    let up = ((bits as i64 >> 63) as u64) & BELOW;
    f64::from_bits((bits + up) & !BELOW)
}

/// The inverse transform across the six blocks of a hybrid-transform channel
/// (clause E.2.4.5), `[coefficient][block]`, in units of `2^-13`.
const HYBRID: [[i32; 6]; 6] = [
    [8192, 8192, 8192, 8192, 8192, 8192],
    [11190, 8192, 2998, -2998, -8192, -11190],
    [10033, 0, -10033, -10033, 0, 10033],
    [8192, -8192, -8192, 8192, 8192, -8192],
    [5793, -11585, 5793, 5793, -11585, 5793],
    [2998, -8192, 11190, -11190, 8192, -2998],
];

/// Block `blk` of the inverse transform across the blocks, for the six
/// mantissas of every coefficient in `span` in units of `2^-15`
/// (`[block][bin]`) and its exponent. A sum is exact: it fits 32 bits for any
/// code a stream can have.
pub(crate) fn hybrid_block<const N: usize>(
    mantissas: &[[i32; N]],
    span: Range<usize>,
    blk: usize,
    exps: &[u8; N],
    out: &mut [f64; N],
) {
    let mut sums = [0i32; N];
    let sums = &mut sums[span.clone()];
    for (mantissas, c) in mantissas.iter().zip(&HYBRID) {
        for (sum, v) in sums.iter_mut().zip(&mantissas[span.clone()]) {
            *sum += v * c[blk];
        }
    }
    let exps = &exps[span.clone()];
    for ((out, &sum), &exp) in out[span].iter_mut().zip(&*sums).zip(exps) {
        *out = floor15(f64::from(sum)) * pow2(-28 - i32::from(exp));
    }
}

/// In the place of an exponent: the coefficient is nought and has none.
pub(crate) const NOUGHT: i32 = 100;

/// The exponent a coefficient is held with whose mantissa uses all its 15
/// bits, as one that comes out of [`hybrid_block`] does; [`NOUGHT`] for nought.
pub(crate) fn exponent_of(v: f64) -> i32 {
    if v == 0.0 {
        return NOUGHT;
    }
    let bits = v.abs().to_bits();
    let e = 1022 - (bits >> 52) as i32;
    // the mantissa of minus a power of two is -32768, not -16384
    let power = bits << 12 == 0;
    if v < 0.0 && power { e + 1 } else { e }
}

/// Left and right of a rematrixed coefficient (clause 6.5.4), from what is
/// coded for each channel and the exponent that is held with. The two are
/// taken to the smaller exponent first, rounding down; one 16 bits or more
/// under the other is nought there. A coefficient without an exponent
/// ([`NOUGHT`]) leaves the other as it is.
#[inline]
pub(crate) fn rematrix(first: (f64, i32), second: (f64, i32)) -> (f64, f64) {
    /// In units of the last bit of a mantissa: added to a number with at most
    /// 15 bits behind the point and taken away again, the first rounds it to a
    /// whole number, and with the second, nearly a half, taken from it before,
    /// down.
    const WHOLE: f64 = 6_755_399_441_055_744.0;
    const HALF: f64 = 0.5 - 1.0 / 131_072.0;
    let e = first.1.min(second.1);
    let unit = |x: f64| f64::from_bits(x.to_bits() - (((15 + e) as u64) << 52));
    let (whole, half) = (unit(WHOLE), unit(HALF));
    let at = |(v, own): (f64, i32)| {
        let down = v - half + whole - whole;
        if own - e < 16 { down } else { 0.0 }
    };
    let (a, b) = (at(first), at(second));
    (floor15(a + b), floor15(a - b))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// [`hybrid_block`] of one coefficient.
    fn one(mantissas: [i32; 6], blk: usize, exp: u8) -> f64 {
        let mut out = [0.0];
        hybrid_block(&mantissas.map(|m| [m]), 0..1, blk, &[exp], &mut out);
        out[0]
    }

    /// Products of a coefficient and a coupling coordinate in sixteenths.
    #[test]
    fn a_product_is_rounded_down_to_15_bits() {
        for (m, q, want) in [
            (-21845, 26, -35500.0),
            (-17476, 26, -28399.0),
            (26214, 20, 32767.0),
            // 15 bits hold the half of it
            (-9362, 20, -11702.5),
            (0, 20, 0.0),
            // a power of two stays, and what is past one by a little does not
            (-32768, 16, -32768.0),
            (-32769, 16, -32770.0),
            (32769, 16, 32768.0),
            (-65535, 16, -65536.0),
        ] {
            let product = f64::from(m * q) / 16.0;
            assert_eq!(floor15(product), want, "{m} * {q} / 16");
            // and at any size
            assert_eq!(floor15(product * pow2(-30)), want * pow2(-30));
        }
    }

    #[test]
    fn the_transform_across_the_blocks_is_worked_out_in_whole_numbers() {
        let v = [1000, -2000, 3000, 0, 500, -7];
        for (blk, m, e) in [(0, 18346, 3), (1, -27202, 4), (5, 31049, 2)] {
            for exp in [0u8, 7, 24] {
                let want = f64::from(m) * pow2(-15 - e - i32::from(exp));
                assert_eq!(one(v, blk, exp), want, "block {blk}");
                assert_eq!(
                    exponent_of(want),
                    e + i32::from(exp),
                    "block {blk}, exponent {exp}"
                );
            }
        }
        assert_eq!(one([0; 6], 3, 5), 0.0);
        assert_eq!(exponent_of(0.0), NOUGHT);
        // a sum of -131072 is a mantissa of -32768, two bits down
        let v = one([-16, 0, 0, 0, 0, 0], 2, 4);
        assert_eq!(v, -32768.0 * pow2(-15 - 4 - 11));
        assert_eq!(exponent_of(v), 4 + 11);
        // the largest mantissa a code can give, in every place: no overflow
        let v = [-1, 1, 1, -1, 1, -1].map(|sign| 37449 * sign);
        for blk in 0..6 {
            assert!(one(v, blk, 0).abs() < 8.0);
        }
    }

    /// The matrix is the cosines of clause E.2.4.5 to the nearest `2^-13`.
    #[test]
    fn the_matrix_is_the_one_of_the_standard() {
        for (j, row) in HYBRID.iter().enumerate() {
            for (blk, &c) in row.iter().enumerate() {
                let phase = std::f64::consts::PI * (2 * blk + 1) as f64 * j as f64 / 12.0;
                let r = if j == 0 { 1.0 } else { 2f64.sqrt() };
                assert_eq!((r * phase.cos() * 8192.0).round() as i32, c, "{j} {blk}");
            }
        }
    }

    #[test]
    fn rematrixing_takes_both_channels_to_the_smaller_exponent() {
        // (m, e) of each channel, then (m, e) of left and right
        type Held = (i32, i32);
        let cases: [(Held, Held, Held, Held); 8] = [
            ((-17873, 14), (12288, 12), (7819, 12), (-16757, 12)),
            // sixteen bits under the other: nought, and not -1
            ((17408, 5), (-4010, 21), (17408, 5), (17408, 5)),
            // fifteen: -1
            ((17408, 5), (-4010, 20), (17407, 5), (17409, 5)),
            ((-32768, 6), (10974, 15), (-32747, 6), (-16395, 5)),
            ((18432, 7), (21845, 7), (20138, 6), (-3413, 7)),
            ((12288, 9), (-2048, 10), (11264, 9), (13312, 9)),
            // a coefficient of nought brings its exponent
            ((0, 3), (21845, 6), (2730, 3), (-2730, 3)),
            // full scale twice: the exponent goes under nought
            ((-32768, 0), (-32768, 0), (-32768, -1), (0, 0)),
        ];
        let value = |(m, e): Held| f64::from(m) * pow2(-15 - e);
        for (first, second, left, right) in cases {
            let got = rematrix((value(first), first.1), (value(second), second.1));
            assert_eq!(got, (value(left), value(right)), "{first:?} {second:?}");
        }
        // a coefficient without an exponent leaves the other alone
        let v = value((-21845, 9));
        assert_eq!(rematrix((v, 9), (0.0, NOUGHT)), (v, v));
        assert_eq!(rematrix((0.0, NOUGHT), (v, 9)), (v, -v));
        assert_eq!(rematrix((0.0, NOUGHT), (0.0, NOUGHT)), (0.0, 0.0));
    }
}
