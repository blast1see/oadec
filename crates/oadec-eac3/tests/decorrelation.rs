//! The experimental decorrelation of the coupled channels of an E-AC-3
//! stream (`oadec_eac3::decorr`, `docs/eac3.md`).
//!
//! What is held here is what the mode does and where it does nothing; not
//! that it equals Dolby's decode, which it is not claimed to. The figures of
//! the rule are held by the unit tests of `decorr.rs`.

use oadec_eac3::decorr::{Allpass, Decorrelator, FRONT, Mapping, SURROUND};
use oadec_eac3::frame::N;
use oadec_eac3::{
    Coupling, Decoder, Decorrelation, DecorrelationStatus, Frame, FrameHeader, Noise, NotApplied,
    Options, ProgrammeScope, StreamType, Syntax,
};

const SCENE: &str = "authored-scene.ec3";
const STEREO: &str = "eac3-20-coupled.ec3";
const AC3: &str = "ac3-20-coupled.ac3";
const SEVEN_ONE: &str = "eac3-71-tones.ec3";

/// A fixture: the authored scene of the CLI's tests, or one of this crate's.
fn fixture(name: &str) -> Vec<u8> {
    let folder = if name == SCENE {
        "../oadec-cli/tests/fixtures"
    } else {
        "tests/fixtures"
    };
    let path = format!("{}/{folder}/{name}", env!("CARGO_MANIFEST_DIR"));
    std::fs::read(path).expect("the fixture")
}

/// The syncframes of a stream with their headers.
fn frames(stream: &[u8]) -> Vec<(FrameHeader, &[u8])> {
    let mut out = Vec::new();
    let mut at = 0;
    while at + 8 <= stream.len() {
        let header = FrameHeader::parse(&stream[at..]).expect("a syncframe");
        out.push((header.clone(), &stream[at..at + header.frame_bytes]));
        at += header.frame_bytes;
    }
    out
}

/// The syncframes of one substream.
fn substream<'a>(
    all: &[(FrameHeader, &'a [u8])],
    kind: StreamType,
    id: u8,
) -> Vec<(FrameHeader, &'a [u8])> {
    all.iter()
        .filter(|(h, _)| h.stream_type == kind && h.substream_id == id)
        .cloned()
        .collect()
}

/// The substreams a stream has, as `(type, id)`.
fn substreams(all: &[(FrameHeader, &[u8])]) -> Vec<(StreamType, u8)> {
    let mut out: Vec<(StreamType, u8)> = Vec::new();
    for (h, _) in all {
        if !out.contains(&(h.stream_type, h.substream_id)) {
            out.push((h.stream_type, h.substream_id));
        }
    }
    out
}

/// What a decode gives: the samples of every frame, by channel, as bits,
/// and the decorrelation status after every call that took a frame in.
struct Decode {
    pcm: Vec<Vec<Vec<u32>>>,
    status: Vec<DecorrelationStatus>,
}

/// Decodes `frames` from `first` on with a fresh decoder; `setup` is called
/// on it before the first frame, and `between(n, decoder)` before frame `n`.
/// A frame in `concealed` is concealed instead of decoded.
fn decode_with(
    frames: &[(FrameHeader, &[u8])],
    first: usize,
    setup: impl FnOnce(&mut Decoder),
    mut between: impl FnMut(usize, &mut Decoder),
    concealed: &[usize],
) -> Decode {
    let mut dec = Decoder::new(Options::default());
    setup(&mut dec);
    let mut out = Decode {
        pcm: Vec::new(),
        status: Vec::new(),
    };
    let keep = |d: oadec_eac3::Decoded, pcm: &mut Vec<Vec<Vec<u32>>>| {
        pcm.push(
            d.pcm
                .iter()
                .map(|ch| ch.iter().map(|v| v.to_bits()).collect())
                .collect(),
        );
    };
    for (n, (header, bytes)) in frames.iter().enumerate().skip(first) {
        between(n, &mut dec);
        let got = if concealed.contains(&n) {
            dec.conceal(bytes, header).expect("a concealed frame")
        } else {
            dec.decode(bytes).expect("a frame")
        };
        out.status.push(dec.decorrelation_status());
        if let Some(d) = got {
            keep(d, &mut out.pcm);
        }
    }
    while let Some(d) = dec.flush().expect("the end") {
        keep(d, &mut out.pcm);
    }
    out
}

fn decode(frames: &[(FrameHeader, &[u8])], setup: impl FnOnce(&mut Decoder)) -> Decode {
    decode_with(frames, 0, setup, |_, _| {}, &[])
}

fn plain(frames: &[(FrameHeader, &[u8])]) -> Decode {
    decode(frames, |_| {})
}

fn experimental(scope: ProgrammeScope) -> impl FnOnce(&mut Decoder) {
    move |d: &mut Decoder| d.set_decorrelation(Decorrelation::Experimental, scope)
}

/// The independent substream 0 of a fixture.
fn core(stream: &[u8]) -> Vec<(FrameHeader, &[u8])> {
    substream(&frames(stream), StreamType::Independent, 0)
}

/// The dependent substream 0 of a fixture.
fn dependent(stream: &[u8]) -> Vec<(FrameHeader, &[u8])> {
    substream(&frames(stream), StreamType::Dependent, 0)
}

/// Every frame of `frames` as the plain decode has its coefficients, and the
/// same frames run through one decorrelator with the mapping of `scope`.
fn decorrelated(
    frames: &[(FrameHeader, &[u8])],
    scope: ProgrammeScope,
) -> (Vec<Frame>, Vec<Frame>, Vec<DecorrelationStatus>) {
    let mut noise = Noise::default();
    let mut dec = Decorrelator::new();
    let mut plain = Vec::new();
    let mut done = Vec::new();
    let mut said = Vec::new();
    for (_, bytes) in frames {
        let frame = Frame::parse(bytes, &mut noise, Options::default()).expect("a frame");
        assert!(
            frame.blocks.iter().all(|b| b.ecpl.is_none()),
            "the fixtures use standard coupling"
        );
        let mapping = Mapping::of(&frame.header, &frame.bsi, scope).expect("a measured mapping");
        let mut out = frame.clone();
        said.push(dec.frame(&mapping, &mut out.blocks));
        plain.push(frame);
        done.push(out);
    }
    (plain, done, said)
}

// ---------------------------------------------------------------------
// 1. Off is the plain decode, on every fixture of AC-3 and E-AC-3.

#[test]
fn off_is_the_plain_decode_of_every_fixture() {
    for name in [SCENE, STEREO, AC3, SEVEN_ONE] {
        let stream = fixture(name);
        let all = frames(&stream);
        for (kind, id) in substreams(&all) {
            let frames = substream(&all, kind, id);
            let reference = plain(&frames);
            assert!(!reference.pcm.is_empty());
            for scope in [
                ProgrammeScope::Unknown,
                ProgrammeScope::CoreOnly,
                ProgrammeScope::SevenOne,
                ProgrammeScope::WithDependents,
            ] {
                let off = decode(&frames, |d| d.set_decorrelation(Decorrelation::Off, scope));
                assert!(
                    off.pcm == reference.pcm,
                    "{name} {kind:?} {id} {scope:?}: Off is not the plain decode"
                );
                assert!(
                    off.status
                        .iter()
                        .all(|s| *s == DecorrelationStatus::NotApplied(NotApplied::Off))
                );
            }
        }
    }
}

#[test]
fn a_new_decoder_is_off() {
    let dec = Decoder::new(Options::default());
    assert_eq!(
        dec.decorrelation_status(),
        DecorrelationStatus::NotApplied(NotApplied::Off)
    );
    assert_eq!(Decorrelation::default(), Decorrelation::Off);
    assert_eq!(ProgrammeScope::default(), ProgrammeScope::Unknown);
}

// ---------------------------------------------------------------------
// 2. AC-3 is never decorrelated.

#[test]
fn ac3_is_left_as_it_is() {
    let stream = fixture(AC3);
    let frames = core(&stream);
    assert_eq!(frames[0].0.syntax, Syntax::Ac3);
    let on = decode(&frames, experimental(ProgrammeScope::CoreOnly));
    assert!(on.pcm == plain(&frames).pcm);
    assert!(
        on.status
            .iter()
            .all(|s| *s == DecorrelationStatus::NotApplied(NotApplied::Ac3))
    );
    assert!(NotApplied::Ac3.to_string().contains("not applied"));
}

// ---------------------------------------------------------------------
// 3. A scope that is not known, or a programme with dependents that is not
//    7.1, is left as it is, and the decoder says why.

#[test]
fn unknown_or_dependent_scope_is_left_as_it_is() {
    for name in [STEREO, SCENE] {
        let stream = fixture(name);
        let frames = core(&stream);
        let reference = plain(&frames);
        for (scope, why) in [
            (ProgrammeScope::Unknown, NotApplied::ScopeUnknown),
            (ProgrammeScope::WithDependents, NotApplied::WithDependents),
        ] {
            let on = decode(&frames, experimental(scope));
            assert!(on.pcm == reference.pcm, "{name} {scope:?}");
            for status in &on.status {
                assert_eq!(*status, DecorrelationStatus::NotApplied(why), "{name}");
            }
            let text = on.status[0].to_string();
            assert!(text.contains("not applied"), "{text}");
        }
    }
    let mut dec = Decoder::new(Options::default());
    dec.set_decorrelation(Decorrelation::Experimental, ProgrammeScope::WithDependents);
    assert!(
        dec.decorrelation_status()
            .to_string()
            .contains("unproven mapping")
    );
}

/// A stereo stream told it is part of a 7.1 programme is not one whose
/// mapping was measured.
#[test]
fn stereo_told_seven_one_is_left_as_it_is() {
    let stream = fixture(STEREO);
    let frames = core(&stream);
    let on = decode(&frames, experimental(ProgrammeScope::SevenOne));
    assert!(on.pcm == plain(&frames).pcm);
    assert!(
        on.status
            .iter()
            .all(|s| *s == DecorrelationStatus::NotApplied(NotApplied::Layout))
    );
}

// ---------------------------------------------------------------------
// 4. The coupled region of the channels in coupling changes and nothing
//    else; the centre and the LFE never do.

fn changes_only_the_coupled_region(frames: &[(FrameHeader, &[u8])], scope: ProgrammeScope) {
    let (plain, done, said) = decorrelated(frames, scope);
    let mapping = Mapping::of(&plain[0].header, &plain[0].bsi, scope).expect("a mapping");
    let mut moved = 0usize;
    for ((p, d), status) in plain.iter().zip(&done).zip(&said) {
        let coupled = p.blocks.iter().any(|b| b.coupling.is_some());
        assert_eq!(*status == DecorrelationStatus::Applied, coupled);
        for (pb, db) in p.blocks.iter().zip(&d.blocks) {
            for ch in 0..pb.coeffs.len() {
                let region = match pb.coupling {
                    Some(c)
                        if ch < mapping.signs.len()
                            && mapping.signs[ch] != 0.0
                            && c.is_coupled(ch) =>
                    {
                        c.start..c.end
                    }
                    _ => 0..0,
                };
                for bin in 0..N {
                    let same = pb.coeffs[ch][bin].to_bits() == db.coeffs[ch][bin].to_bits();
                    if region.contains(&bin) {
                        moved += usize::from(!same);
                    } else {
                        assert!(
                            same,
                            "channel {ch} bin {bin} outside the coupled region moved"
                        );
                    }
                }
            }
        }
    }
    assert!(moved > 0, "nothing in the coupled region moved");

    // In the samples: the decode differs, and the decoder says so.
    let reference = self::plain(frames);
    let on = decode(frames, experimental(scope));
    assert!(on.pcm != reference.pcm, "the decode did not change");
    assert!(on.status.contains(&DecorrelationStatus::Applied));
}

#[test]
fn core_only_changes_only_the_coupled_region_of_stereo() {
    changes_only_the_coupled_region(&core(&fixture(STEREO)), ProgrammeScope::CoreOnly);
}

#[test]
fn core_only_changes_only_the_coupled_region_of_five_one() {
    changes_only_the_coupled_region(&core(&fixture(SCENE)), ProgrammeScope::CoreOnly);
}

// ---------------------------------------------------------------------
// 5. The two all-passes, and the signs: every coupled sub-band comes out as
//    `a X + b y`, `y` the all-pass run along the blocks on the coefficient
//    of the block before, and `b` takes the channel's sign.

/// The response of the all-pass of `c`, fed with an impulse a block late.
fn impulse_response(c: Allpass, len: usize) -> Vec<f64> {
    let [c1, c2, c3] = c;
    let (mut s, mut held) = ([0.0; 3], 1.0);
    (0..len)
        .map(|_| {
            let y = c3 * held + s[0];
            s = [
                c2 * held - c1 * y + s[1],
                c1 * held - c2 * y + s[2],
                held - c3 * y,
            ];
            held = 0.0;
            y
        })
        .collect()
}

#[test]
fn both_allpasses_have_unit_magnitude() {
    for c in [FRONT, SURROUND] {
        let h = impulse_response(c, 600);
        assert_eq!(h[0], c[2], "the first tap is c3");
        let energy: f64 = h.iter().map(|v| v * v).sum();
        assert!((energy - 1.0).abs() < 1e-9, "{energy}");
        for k in 0..16 {
            let w = std::f64::consts::PI * f64::from(k) / 16.0;
            let (re, im) = h.iter().enumerate().fold((0.0, 0.0), |(re, im), (n, v)| {
                let a = w * n as f64;
                (re + v * a.cos(), im - v * a.sin())
            });
            let mag = (re * re + im * im).sqrt();
            assert!((mag - 1.0).abs() < 1e-9, "|D| at {w}: {mag}");
        }
    }
}

/// Fits `y = a x + b d` on the bins of one sub-band.
fn fit(x: &[f64], d: &[f64], y: &[f64]) -> Option<(f64, f64, f64)> {
    let dot = |p: &[f64], q: &[f64]| p.iter().zip(q).map(|(a, b)| a * b).sum::<f64>();
    let (xx, xd, dd) = (dot(x, x), dot(x, d), dot(d, d));
    let det = xx * dd - xd * xd;
    if dd < 1e-20 || det.abs() < 1e-9 * xx * dd {
        return None;
    }
    let (xy, dy) = (dot(x, y), dot(d, y));
    let a = (xy * dd - dy * xd) / det;
    let b = (dy * xx - xy * xd) / det;
    let residual: f64 = (0..x.len())
        .map(|i| (y[i] - a * x[i] - b * d[i]).powi(2))
        .sum::<f64>();
    Some((a, b, residual / dot(y, y).max(1e-300)))
}

/// The `b` every channel of `frames` took in every coupled sub-band, read
/// back from the output with the all-pass run beside it.
fn filtered_parts(frames: &[(FrameHeader, &[u8])], scope: ProgrammeScope) -> Vec<Vec<f64>> {
    let (plain, done, _) = decorrelated(frames, scope);
    let mapping = Mapping::of(&plain[0].header, &plain[0].bsi, scope).expect("a mapping");
    let [c1, c2, c3] = mapping.allpass;
    let nf = mapping.signs.len();
    let mut state = vec![[[0.0f64; 3]; N]; nf];
    let mut held = vec![[0.0f64; N]; nf];
    let mut out = vec![Vec::new(); nf];
    for (p, d) in plain.iter().zip(&done) {
        for (pb, db) in p.blocks.iter().zip(&d.blocks) {
            for ch in 0..nf {
                let mut y = [0.0; N];
                for bin in 0..N {
                    let s = &mut state[ch][bin];
                    let x1 = held[ch][bin];
                    y[bin] = c3 * x1 + s[0];
                    *s = [
                        c2 * x1 - c1 * y[bin] + s[1],
                        c1 * x1 - c2 * y[bin] + s[2],
                        x1 - c3 * y[bin],
                    ];
                    held[ch][bin] = 0.0;
                }
                let Some(c) = pb.coupling.filter(|c: &Coupling| c.is_coupled(ch)) else {
                    continue;
                };
                held[ch][c.start..c.end].copy_from_slice(&pb.coeffs[ch][c.start..c.end]);
                for s in 0..c.sub_bands() {
                    let r = c.sub_band(s);
                    if let Some((_, b, residual)) =
                        fit(&pb.coeffs[ch][r.clone()], &y[r.clone()], &db.coeffs[ch][r])
                    {
                        assert!(residual < 1e-12, "channel {ch}: not a X + b y");
                        out[ch].push(b);
                    }
                }
            }
        }
    }
    out
}

fn signs_are(frames: &[(FrameHeader, &[u8])], scope: ProgrammeScope, signs: &[f64]) {
    let parts = filtered_parts(frames, scope);
    for (ch, &sign) in signs.iter().enumerate() {
        let moved: Vec<f64> = parts[ch]
            .iter()
            .copied()
            .filter(|b| b.abs() > 0.05)
            .collect();
        if sign == 0.0 {
            assert!(moved.is_empty(), "channel {ch} took a filtered part");
            continue;
        }
        assert!(!moved.is_empty(), "channel {ch} was not decorrelated");
        assert!(
            moved.iter().all(|b| b.signum() == sign),
            "channel {ch} takes the other sign"
        );
    }
}

#[test]
fn left_and_right_take_opposite_signs() {
    signs_are(
        &core(&fixture(STEREO)),
        ProgrammeScope::CoreOnly,
        &[1.0, -1.0],
    );
}

/// On a 5.1 stream the left takes the filtered part positive, the right
/// negative, the left surround negative and the right surround positive,
/// and the centre none. (The fixture of 7.1 has no coupling; the signs of
/// its dependent substream are held in `decorr.rs`.)
#[test]
fn the_signs_of_five_one() {
    signs_are(
        &core(&fixture(SCENE)),
        ProgrammeScope::CoreOnly,
        &[1.0, 0.0, -1.0, -1.0, 1.0],
    );
}

// ---------------------------------------------------------------------
// 6. Determinism, a concealed frame, a change of scope.

#[test]
fn two_fresh_decoders_agree_to_the_bit() {
    for name in [STEREO, SCENE] {
        let stream = fixture(name);
        let frames = core(&stream);
        let one = decode(&frames, experimental(ProgrammeScope::CoreOnly));
        let two = decode(&frames, experimental(ProgrammeScope::CoreOnly));
        assert!(one.pcm == two.pcm, "{name}");
        assert_eq!(one.status, two.status);
        assert!(one.status.contains(&DecorrelationStatus::Applied), "{name}");
    }
}

/// Decodes from frame 0 with `between` acting before frame `at` and
/// `concealed` frames, and holds what comes out from frame `at + 1` on to a
/// fresh decoder started at `at`. A decoder without `between`, and without
/// the concealed frame just before `at`, keeps its past at `at` and must
/// stand apart from the fresh one: else the test shows nothing.
fn starts_from_rest_at(at: usize, concealed: &[usize], between: impl FnMut(usize, &mut Decoder)) {
    let stream = fixture(STEREO);
    let frames = core(&stream);
    let through = decode_with(
        &frames,
        0,
        experimental(ProgrammeScope::CoreOnly),
        between,
        concealed,
    );
    let fresh = decode_with(
        &frames,
        at,
        experimental(ProgrammeScope::CoreOnly),
        |_, _| {},
        &[],
    );
    assert!(through.pcm[at + 1..] == fresh.pcm[1..]);
    let others: Vec<usize> = concealed.iter().copied().filter(|&n| n + 1 != at).collect();
    let control = decode_with(
        &frames,
        0,
        experimental(ProgrammeScope::CoreOnly),
        |_, _| {},
        &others,
    );
    assert!(
        control.pcm[at + 1..] != fresh.pcm[1..],
        "a decoder whose state was not brought back stands with the fresh one"
    );
}

/// A concealed frame brings every state back to its start, the generator
/// included.
#[test]
fn a_concealed_frame_starts_the_decorrelation_afresh() {
    const LOST: usize = 20;
    starts_from_rest_at(LOST + 1, &[LOST], |_, _| {});
    let stream = fixture(STEREO);
    let frames = core(&stream);
    let on = decode_with(
        &frames,
        0,
        experimental(ProgrammeScope::CoreOnly),
        |_, _| {},
        &[LOST],
    );
    assert_eq!(
        on.status[LOST],
        DecorrelationStatus::NotApplied(NotApplied::Concealed)
    );
    assert_eq!(on.status[LOST + 1], DecorrelationStatus::Applied);
}

#[test]
fn a_change_of_scope_starts_the_decorrelation_afresh() {
    const AT: usize = 15;
    starts_from_rest_at(AT, &[], |n, d| {
        if n == AT {
            d.set_decorrelation(Decorrelation::Experimental, ProgrammeScope::WithDependents);
            d.set_decorrelation(Decorrelation::Experimental, ProgrammeScope::CoreOnly);
        }
    });
}

/// A reset brings the decorrelation back to its start, the generator
/// included: a decoder that decorrelated from the start and is reset at
/// frame 12 writes, from there on, what a decoder that decorrelated nothing
/// before frame 12 and is reset there writes. (A reset keeps the dither
/// generator, so the two are held to each other and not to a fresh decoder.)
#[test]
fn a_reset_starts_the_decorrelation_afresh() {
    const AT: usize = 12;
    let stream = fixture(STEREO);
    let frames = core(&stream);
    let reset_at = |n: usize, d: &mut Decoder| {
        if n == AT {
            d.reset();
        }
    };
    let through = decode_with(
        &frames,
        0,
        experimental(ProgrammeScope::CoreOnly),
        reset_at,
        &[],
    );
    let late = decode_with(
        &frames,
        0,
        |_| {},
        |n, d| {
            if n == AT {
                d.set_decorrelation(Decorrelation::Experimental, ProgrammeScope::CoreOnly);
                d.reset();
            }
        },
        &[],
    );
    assert!(through.pcm[AT + 1..] == late.pcm[AT + 1..]);
    assert!(
        through.pcm[..AT] != late.pcm[..AT],
        "nothing was decorrelated before"
    );
    let kept = decode(&frames, experimental(ProgrammeScope::CoreOnly));
    assert!(
        kept.pcm[AT + 1..] != late.pcm[AT + 1..],
        "a decoder that was not reset stands with the one that was"
    );
}

// ---------------------------------------------------------------------
// 7. The substreams of 7.1 are taken only when the programme is said to be
//    7.1. The fixture has no coupling, so what shows is the mapping taken:
//    a frame told 7.1 is said to have no coupling, not to be unmapped.

#[test]
fn a_dependent_substream_is_taken_only_in_seven_one() {
    let stream = fixture(SEVEN_ONE);
    let dependent = dependent(&stream);
    assert!(!dependent.is_empty());
    let reference = plain(&dependent);
    for (scope, why) in [
        (ProgrammeScope::CoreOnly, NotApplied::DependentSubstream),
        (ProgrammeScope::SevenOne, NotApplied::NoCoupling),
    ] {
        let on = decode(&dependent, experimental(scope));
        assert!(on.pcm == reference.pcm, "{scope:?}");
        assert!(
            on.status
                .iter()
                .all(|s| *s == DecorrelationStatus::NotApplied(why)),
            "{scope:?}"
        );
    }
    let on = decode(&dependent, experimental(ProgrammeScope::CoreOnly));
    assert!(on.status[0].to_string().contains("unproven mapping"));
}

#[test]
fn the_core_of_seven_one_is_taken_only_when_told_so() {
    let stream = fixture(SEVEN_ONE);
    let frames = core(&stream);
    let reference = plain(&frames);
    for (scope, why) in [
        (ProgrammeScope::Unknown, NotApplied::ScopeUnknown),
        (ProgrammeScope::WithDependents, NotApplied::WithDependents),
        (ProgrammeScope::SevenOne, NotApplied::NoCoupling),
    ] {
        let on = decode(&frames, experimental(scope));
        assert!(on.pcm == reference.pcm, "{scope:?}");
        assert!(
            on.status
                .iter()
                .all(|s| *s == DecorrelationStatus::NotApplied(why)),
            "{scope:?}"
        );
    }
}
