use crate::imdct::Complex;
use crate::phase_data::{ECPL_POST, IMDCT_LONG, IMDCT_SHORT, TPNP_128, TPNP_256};

// FNV-1a over little-endian IEEE bits, including the sign of zero.
pub(super) fn fingerprint(bytes: impl IntoIterator<Item = u8>) -> u64 {
    bytes.into_iter().fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
    })
}

#[test]
fn platform_bits_eac3_tables() {
    let complex = |values: &[Complex]| {
        fingerprint(values.iter().flat_map(|v| {
            [v.re, v.im]
                .into_iter()
                .flat_map(|value| value.to_bits().to_le_bytes())
        }))
    };
    let fade = |values: &[f32]| {
        fingerprint(
            values
                .iter()
                .flat_map(|value| value.to_bits().to_le_bytes()),
        )
    };
    let post = fingerprint(
        ECPL_POST
            .iter()
            .flat_map(|value| value.to_bits().to_le_bytes()),
    );
    assert_eq!(
        [
            complex(&IMDCT_LONG),
            complex(&IMDCT_SHORT),
            post,
            fade(&TPNP_128),
            fade(&TPNP_256),
        ],
        [
            0x9412_9365_2707_cd15,
            0xf66f_b0e7_6bd4_cb07,
            0xd884_efe4_ee67_464c,
            0x0338_dd7b_e319_be08,
            0x55ce_fb77_cbcd_3b3b
        ],
        "IMDCT long, IMDCT short, ECPL post, TPNP 128, TPNP 256",
    );
}
