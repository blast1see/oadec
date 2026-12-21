use crate::phase_data::{ANALYSIS_POST, ANALYSIS_PRE, SYNTHESIS_POST, SYNTHESIS_PRE};
use crate::qmf::{Analysis, BANDS, Complex, Synthesis};

// FNV-1a over little-endian IEEE bits, including the sign of zero.
fn fingerprint(values: impl IntoIterator<Item = f64>) -> u64 {
    values
        .into_iter()
        .flat_map(|value| value.to_bits().to_le_bytes())
        .fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
            (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
        })
}

#[test]
fn platform_bits_qmf_tables() {
    let phases = |values: &[Complex]| fingerprint(values.iter().flat_map(|v| [v.re, v.im]));
    assert_eq!(
        [
            phases(&ANALYSIS_PRE),
            phases(&ANALYSIS_POST),
            phases(&SYNTHESIS_PRE),
            phases(&SYNTHESIS_POST),
        ],
        [
            0x3dc7_d520_23c4_a476,
            0xabd3_d53f_657c_dc29,
            0x478e_d2d9_3029_c549,
            0xd8ab_2e28_37e2_04d9
        ],
        "analysis pre/post and synthesis pre/post",
    );
}

#[test]
fn platform_bits_qmf_outputs() {
    let mut seed = 127_u32;
    let mut sample = || {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        f64::from(seed >> 16) / 32_768.0 - 1.0
    };
    let mut analysis = Analysis::new();
    let mut synthesis = Synthesis::new();
    let mut slots = Vec::new();
    let mut pcm = Vec::new();
    // 24 slots exercise startup and steady state of both filters.
    for _ in 0..24 {
        let input = core::array::from_fn(|_| sample());
        let mut bands = [Complex::default(); BANDS];
        analysis.step(&input, &mut bands);
        slots.extend(bands.into_iter().flat_map(|v| [v.re, v.im]));
        let input = core::array::from_fn(|_| Complex {
            re: sample(),
            im: sample(),
        });
        let mut output = [0.0; BANDS];
        synthesis.step(&input, &mut output);
        pcm.extend(output);
    }
    assert_eq!(
        [fingerprint(slots), fingerprint(pcm)],
        [0xaf82_ea7c_60c7_2b30, 0x416e_4ed9_80f2_c246],
        "analysis subbands and synthesis PCM",
    );
}
