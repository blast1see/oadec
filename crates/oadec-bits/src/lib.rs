//! Bit reader, CRCs and parity helpers for the oadec decoders.
//!
//! Part of the `oadec` object-audio decoder engine. This crate has no I/O and no
//! dependencies; everything here is pure and deterministic.

pub mod crc;
pub mod parity;
mod phase_data;
pub mod reader;
pub mod writer;

/// Returns the cosine and sine of `pi * index / 512` on the first half-turn.
///
/// The table uses the decoder's v0.16.0 Windows coefficients. Subsampling it
/// at power-of-two strides preserves the original radix-2 FFT angles, including
/// rounding before evaluation. See `tools/gen_platform_tables.rs`.
///
/// # Panics
///
/// When `index >= 512`.
#[inline]
#[must_use]
pub fn unit_twiddle(index: usize) -> (f64, f64) {
    phase_data::UNIT[index]
}

pub use crc::{CRC8_RESTART, CRC8_SUBSTREAM, CRC8_SUBSTREAM_INIT, CRC16_MAJOR_SYNC, Crc8, Crc16};
pub use parity::{fold_nibble, fold_u32, xor_bytes};
pub use reader::{BitError, BitReader};
pub use writer::BitWriter;

#[cfg(test)]
#[test]
fn platform_bits_unit_twiddles() {
    let hash = phase_data::UNIT
        .iter()
        .flat_map(|&(re, im)| [re, im])
        .flat_map(|value| value.to_bits().to_le_bytes())
        .fold(0xcbf2_9ce4_8422_2325u64, |hash, byte| {
            (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
        });
    assert_eq!(hash, 0xa4e1_22f1_be5d_ac17);
}
