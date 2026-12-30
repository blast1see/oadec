//! How long a frame says it is: what the size of a sample is held against.

use crate::tracks::Codec;

/// How much of a frame [`length`] looks at.
pub(crate) const HEAD: usize = 8;

/// The nominal rates of an AC-3 syncframe in kbit/s (ETSI TS 102 366,
/// table 4.13), by `frmsizecod` / 2.
const RATES: [u32; 19] = [
    32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 384, 448, 512, 576, 640,
];

/// The bytes of the frame that begins with `head`; `None` where that is the
/// beginning of none.
pub(crate) fn length(codec: Codec, head: &[u8]) -> Option<u32> {
    if codec == Codec::TrueHd {
        // access_unit_length, in words of 16 bits
        let words = u16::from_be_bytes(*head.first_chunk()?) & 0xfff;
        // the first two words of any are its length and its timing
        return Some(u32::from(words) * 2).filter(|&bytes| bytes >= 4);
    }
    let mut head = *head.first_chunk::<6>()?;
    if head[..2] == [0x77, 0x0b] {
        // annex F.1: a stream of the other byte order is one too
        for pair in head.as_chunks_mut::<2>().0 {
            pair.swap(0, 1);
        }
    }
    if head[..2] != [0x0b, 0x77] {
        return None;
    }
    match head[5] >> 3 {
        0..=10 => ac3(head[4]),
        11..=16 if codec == Codec::Eac3 => {
            let frmsiz = u32::from(u16::from_be_bytes([head[2], head[3]]) & 0x7ff);
            Some((frmsiz + 1) * 2)
        }
        _ => None,
    }
}

/// The bytes of an AC-3 syncframe, by its `fscod` and `frmsizecod`.
fn ac3(code: u8) -> Option<u32> {
    let size = usize::from(code & 0x3f);
    let rate = *RATES.get(size / 2)?;
    // 1536 samples at the rate, in words of 16 bits
    let words = match code >> 6 {
        0 => rate * 2,
        1 => rate * 320 / 147 + (size as u32 & 1),
        2 => rate * 3,
        _ => return None,
    };
    Some(words * 2)
}

/// Whether the access unit that begins with `head` has a major sync, of
/// TrueHD or of MLP.
pub(crate) fn major_sync(head: &[u8]) -> bool {
    matches!(head.get(4..8), Some([0xf8, 0x72, 0x6f, 0xba | 0xbb]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_ac3_frame_is_as_long_as_its_codes_say() {
        // table 4.13: words at 48, 44.1 and 32 kHz
        for (code, words) in [
            (0, [64, 69, 96]),
            (1, [64, 70, 96]),
            (20, [384, 417, 576]),
            (21, [384, 418, 576]),
            (36, [1280, 1393, 1920]),
            (37, [1280, 1394, 1920]),
        ] {
            for (fscod, words) in words.into_iter().enumerate() {
                let code = (fscod as u8) << 6 | code;
                let head = [0x0b, 0x77, 0, 0, code, 8 << 3];
                assert_eq!(length(Codec::Ac3, &head), Some(words * 2), "{code:#x}");
                assert_eq!(length(Codec::Eac3, &head), Some(words * 2), "{code:#x}");
            }
        }
        for code in [38, 63, 3 << 6] {
            assert_eq!(length(Codec::Ac3, &[0x0b, 0x77, 0, 0, code, 0x40]), None);
        }
    }

    #[test]
    fn the_other_frames_state_their_length() {
        let eac3 = [0x0b, 0x77, 0x0a, 0xff, 0x3f, 16 << 3];
        assert_eq!(length(Codec::Eac3, &eac3), Some(0x300 * 2));
        assert_eq!(length(Codec::Ac3, &eac3), None);
        let swapped = [0x77, 0x0b, 0xff, 0x0a, 16 << 3, 0x3f];
        assert_eq!(length(Codec::Eac3, &swapped), Some(0x300 * 2));
        assert_eq!(length(Codec::Eac3, &[0x0b, 0x77, 0, 0, 0, 17 << 3]), None);
        assert_eq!(length(Codec::Eac3, &[0x0b, 0x76, 0, 0, 0, 0x40]), None);
        assert_eq!(length(Codec::Eac3, &eac3[..5]), None);
        assert_eq!(length(Codec::TrueHd, &[0xf1, 0x2c]), Some(0x12c * 2));
        // the length and the timing alone are two words
        assert_eq!(length(Codec::TrueHd, &[0xf0, 2]), Some(4));
        assert_eq!(length(Codec::TrueHd, &[0xf0, 1]), None);
        assert_eq!(length(Codec::TrueHd, &[0xf0, 0]), None);
        assert!(major_sync(&[0, 0, 0, 0, 0xf8, 0x72, 0x6f, 0xbb]));
        assert!(!major_sync(&[0, 0, 0, 0, 0xf8, 0x72, 0x6f, 0xbc]));
        assert!(!major_sync(&[0xf8, 0x72, 0x6f, 0xba]));
    }
}
