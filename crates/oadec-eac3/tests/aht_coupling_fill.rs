//! The fill of a coupling channel coded with the hybrid transform
//! (`oadec_eac3::frame::AhtCouplingFill`), as the decoder and the programme
//! decoder are told it: Dolby's by default, kept until told otherwise, and
//! on a stream whose coupling channel is not coded with the hybrid transform
//! the decode without it, to the bit. What the fill draws where it applies
//! is held in `frame.rs` (`aht_coupling_zero_bins_follow_the_identified_fill`),
//! against the values read off Dolby's decodes.

use std::path::Path;

use oadec_eac3::frame::AhtCouplingFill;
use oadec_eac3::{Decoder, FrameHeader, Noise, Options, ProgramConfig, ProgramDecoder};

/// Fixtures of the two test folders: AC-3, E-AC-3 2/0 and 5.1 with standard
/// coupling, 7.1 and JOC; none codes its coupling channel with the hybrid
/// transform, as `eac3-51-hybrid-coupled.ec3` does.
const FIXTURES: [&str; 5] = [
    "ac3-20-coupled.ac3",
    "eac3-20-coupled.ec3",
    "eac3-71-tones.ec3",
    "joc-512-tones.ec3",
    "../../../oadec-cli/tests/fixtures/authored-scene.ec3",
];

fn fixture(name: &str) -> Vec<u8> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name);
    std::fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

/// The syncframes of a stream that is nothing but whole syncframes.
fn frames(stream: &[u8]) -> Vec<(Vec<u8>, FrameHeader)> {
    let mut out = Vec::new();
    let mut at = 0;
    while at < stream.len() {
        let header = FrameHeader::parse(&stream[at..]).expect("a whole stream of frames");
        out.push((stream[at..at + header.frame_bytes].to_vec(), header.clone()));
        at += header.frame_bytes;
    }
    out
}

/// What a decoder told `fill` makes of every frame of its first
/// substream, each coded channel of each frame in turn as little-endian
/// `f32`; `None` leaves the decoder as made.
fn decoded(stream: &[u8], opts: Options, fill: Option<AhtCouplingFill>) -> Vec<u8> {
    let mut dec = Decoder::new(opts);
    if let Some(fill) = fill {
        dec.set_aht_coupling_fill(fill);
    }
    let first = frames(stream)[0].1.substream_id;
    let mut out = Vec::new();
    let mut keep = |pcm: &[Vec<f32>]| {
        for v in pcm.iter().flatten() {
            out.extend_from_slice(&v.to_le_bytes());
        }
    };
    for (bytes, header) in frames(stream) {
        if header.substream_id != first || header.stream_type == oadec_eac3::StreamType::Dependent {
            continue;
        }
        if let Some(d) = dec.decode(&bytes).expect("a clean stream") {
            keep(&d.pcm);
        }
    }
    while let Some(d) = dec.flush().expect("a clean stream") {
        keep(&d.pcm);
    }
    out
}

/// The same through the programme decoder, every group's channels in turn.
fn programme(stream: &[u8], opts: Options, config: ProgramConfig) -> Vec<u8> {
    let mut dec = ProgramDecoder::with_config(opts, config);
    let mut out = Vec::new();
    let take = |dec: &mut ProgramDecoder, out: &mut Vec<u8>| {
        while let Some(group) = dec.pop() {
            for ch in 0..group.channels() {
                for v in group.channel(ch) {
                    out.extend_from_slice(&v.to_le_bytes());
                }
            }
        }
    };
    for (bytes, header) in frames(stream) {
        dec.push(&bytes, &header).expect("a clean stream");
        take(&mut dec, &mut out);
    }
    dec.finish().expect("a clean stream");
    take(&mut dec, &mut out);
    out
}

#[test]
fn the_fill_is_dolbys_by_default_and_kept_once_told() {
    assert_eq!(AhtCouplingFill::default(), AhtCouplingFill::Dolby);
    assert_eq!(
        Decoder::default().aht_coupling_fill(),
        AhtCouplingFill::Dolby
    );
    assert_eq!(
        ProgramConfig::default().aht_coupling_fill,
        AhtCouplingFill::Dolby
    );
    let mut dec = Decoder::default();
    dec.set_aht_coupling_fill(AhtCouplingFill::None);
    assert_eq!(dec.aht_coupling_fill(), AhtCouplingFill::None);
    // a reset forgets what was decoded, not what the decoder was told
    dec.reset();
    assert_eq!(dec.aht_coupling_fill(), AhtCouplingFill::None);
    dec.set_aht_coupling_fill(AhtCouplingFill::Dolby);
    assert_eq!(dec.aht_coupling_fill(), AhtCouplingFill::Dolby);
    let config = ProgramConfig {
        aht_coupling_fill: AhtCouplingFill::None,
        ..ProgramConfig::default()
    };
    assert_eq!(
        ProgramDecoder::with_config(Options::default(), config)
            .config()
            .aht_coupling_fill,
        AhtCouplingFill::None
    );
}

/// Where the fill acts, a decode told nothing is the one told Dolby's, and
/// not the one told none, through the frame parser, the decoder and the
/// programme decoder alike; with the dither off the three are one decode.
#[test]
fn a_decode_told_nothing_takes_dolbys_fill() {
    let stream = fixture("eac3-51-hybrid-coupled.ec3");
    let no_dither = Options {
        dither: false,
        ..Options::default()
    };
    for opts in [Options::default(), no_dither] {
        let [none, dolby] = [AhtCouplingFill::None, AhtCouplingFill::Dolby];
        let acts = opts.dither;

        let plain = decoded(&stream, opts, None);
        assert!(!plain.is_empty());
        assert!(plain == decoded(&stream, opts, Some(dolby)), "{opts:?}");
        assert_eq!(plain != decoded(&stream, opts, Some(none)), acts);

        let told = |aht_coupling_fill| ProgramConfig {
            aht_coupling_fill,
            ..ProgramConfig::default()
        };
        let plain = programme(&stream, opts, ProgramConfig::default());
        assert!(
            plain == programme(&stream, opts, told(dolby)),
            "{opts:?}: programme"
        );
        assert_eq!(plain != programme(&stream, opts, told(none)), acts);

        // the first frame, as parsed: what its blocks hold
        let frame = &frames(&stream)[0].0;
        let coefficients = |f: oadec_eac3::Frame| -> Vec<u64> {
            f.blocks
                .iter()
                .flat_map(|b| b.coeffs.iter().flatten().map(|v| v.to_bits()))
                .collect()
        };
        let parsed =
            coefficients(oadec_eac3::Frame::parse(frame, &mut Noise::default(), opts).unwrap());
        let with = |fill| {
            let noise = &mut Noise::default();
            coefficients(oadec_eac3::Frame::parse_with(frame, noise, opts, fill).unwrap())
        };
        assert!(parsed == with(dolby), "{opts:?}: frame");
        assert_eq!(parsed != with(none), acts);
    }
}

/// A stream whose coupling channel is not coded with the hybrid transform
/// has nothing the fill reaches: with it, every fixture decodes to the
/// bytes it decodes to without it, with the dither on and off, through the
/// decoder and through the programme decoder.
#[test]
fn without_a_hybrid_transform_coupling_channel_the_fill_changes_nothing() {
    let no_dither = Options {
        dither: false,
        ..Options::default()
    };
    for name in FIXTURES {
        let stream = fixture(name);
        for opts in [Options::default(), no_dither] {
            let plain = decoded(&stream, opts, None);
            assert!(!plain.is_empty(), "{name}: nothing decoded");
            for fill in [AhtCouplingFill::None, AhtCouplingFill::Dolby] {
                assert!(
                    decoded(&stream, opts, Some(fill)) == plain,
                    "{name} {opts:?}: {fill:?} changed the decode"
                );
            }
        }
        let plain = programme(&stream, Options::default(), ProgramConfig::default());
        let bare = programme(
            &stream,
            Options::default(),
            ProgramConfig {
                aht_coupling_fill: AhtCouplingFill::None,
                ..ProgramConfig::default()
            },
        );
        assert!(bare == plain, "{name}: the programme changed");
    }
}
