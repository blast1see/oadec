//! `Frame::inspect` against the full parse, on the committed streams that use
//! coupling and the adaptive hybrid transform.

use oadec_eac3::{Frame, FrameHeader, Noise, Options};

#[test]
fn inspection_reads_the_coupled_and_hybrid_fixtures_as_the_full_parse_does() {
    let (mut hybrid, mut coupled, mut refused) = (0, 0, 0);
    for name in [
        "eac3-20-coupled.ec3",
        "eac3-51-hybrid-coupled.ec3",
        "eac3-71-coupled.ec3",
    ] {
        let path = format!("{}/tests/fixtures/{name}", env!("CARGO_MANIFEST_DIR"));
        let stream = std::fs::read(path).expect("the fixture");
        let mut at = 0;
        while at < stream.len() {
            let length = FrameHeader::parse(&stream[at..])
                .expect("a syncframe")
                .frame_bytes;
            let frame = &stream[at..at + length];
            at += length;
            // the whole frame, and the frame cut short under a header that
            // says so
            for words in (24..=length / 2).rev().step_by(16) {
                let mut bytes = frame[..2 * words].to_vec();
                bytes[2] = bytes[2] & 0xF8 | ((words - 1) >> 8) as u8;
                bytes[3] = (words - 1) as u8;
                let opts = Options {
                    dither: false,
                    ..Options::default()
                };
                let full = Frame::parse(&bytes, &mut Noise::default(), opts);
                let seen = Frame::inspect(&bytes, &mut Noise::default());
                match (seen, full) {
                    (Ok(a), Ok(b)) => {
                        assert_eq!(a.end_bit, b.end_bit);
                        assert_eq!(a.coverage, b.coverage);
                        assert_eq!(a.breaches, b.breaches);
                        hybrid += usize::from(b.coverage.aht);
                        coupled += usize::from(b.coverage.coupling);
                    }
                    (Err(a), Err(b)) => {
                        assert_eq!(a, b);
                        refused += 1;
                    }
                    (a, b) => panic!("{name}: {:?} and {:?}", a.err(), b.err()),
                }
            }
        }
    }
    assert!(hybrid > 0 && coupled > hybrid && refused > 0);
}
