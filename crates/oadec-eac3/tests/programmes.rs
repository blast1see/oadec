//! The programme layer of Enhanced AC-3: choosing one programme of a stream
//! that carries several, and following a programme whose channels change in
//! mid-stream (clause E.2.8).
//!
//! The streams are built here from the committed fixtures, out of real frames
//! of Dolby's encoder. A second programme is a fixture whose independent
//! frames have had the three bits of `substreamid` rewritten and their CRC put
//! right: no bit moves, so the audio of a renumbered frame is the audio of the
//! frame it was made from, and the decode of a programme alone is what the
//! chosen programme of a stream of two must be, byte for byte. A programme
//! whose channels change is the 7.1 fixture with the dependent frame left out
//! of some groups.
//!
//! The 7.1 fixture carries one sine a channel, so a channel can be told by its
//! frequency: L 400 Hz, R 630 Hz, C 1000 Hz, LFE 55 Hz, Ls 1600 Hz, Rs 2500 Hz,
//! Lrs 4000 Hz, Rrs 6300 Hz.

use oadec_bits::BitWriter;
use oadec_eac3::program::{LayoutPolicy, ProgramConfig};
use oadec_eac3::{
    ChannelLoc, Decoder, Eac3Error, Frame, FrameHeader, Noise, OnCrcError, Options, ProgramDecoder,
    ProgramFrame, ProgramStats, StreamType, Syntax, repair,
};

/// The frames of one group: an independent frame and the dependent frames
/// that follow it.
type Group = Vec<Vec<u8>>;

/// A committed stream: the authored scene from the CLI's fixtures, the
/// generated signals from this crate's own.
fn fixture(name: &str) -> Vec<u8> {
    let path = if name == "authored-scene.ec3" {
        concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../oadec-cli/tests/fixtures/authored-scene.ec3"
        )
        .to_string()
    } else {
        format!("{}/tests/fixtures/{name}", env!("CARGO_MANIFEST_DIR"))
    };
    std::fs::read(&path).unwrap_or_else(|e| panic!("{path}: {e}"))
}

fn header(frame: &[u8]) -> FrameHeader {
    FrameHeader::parse(frame).expect("a syncframe")
}

/// The syncframes of a stream.
fn frames(stream: &[u8]) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    let mut at = 0;
    while at + 8 <= stream.len() {
        let bytes = header(&stream[at..]).frame_bytes;
        out.push(stream[at..at + bytes].to_vec());
        at += bytes;
    }
    assert_eq!(at, stream.len(), "the stream ends on a frame boundary");
    out
}

/// The frame groups of a stream, split at each frame that is not dependent.
fn groups(frames: &[Vec<u8>]) -> Vec<Group> {
    let mut out: Vec<Group> = Vec::new();
    for frame in frames {
        if header(frame).stream_type == StreamType::Dependent {
            out.last_mut()
                .expect("a dependent frame after an independent one")
                .push(frame.clone());
        } else {
            out.push(vec![frame.clone()]);
        }
    }
    out
}

fn flatten(groups: &[Group]) -> Vec<Vec<u8>> {
    groups.iter().flatten().cloned().collect()
}

fn fixture_groups(name: &str) -> Vec<Group> {
    groups(&frames(&fixture(name)))
}

/// 40 groups of 7.1: an independent frame and one dependent frame each.
fn tones() -> Vec<Group> {
    let g = fixture_groups("eac3-71-tones.ec3");
    assert_eq!(g.len(), 40);
    assert!(g.iter().all(|g| g.len() == 2));
    g
}

/// 63 groups of 5.1, one independent frame each.
fn scene() -> Vec<Group> {
    let g = fixture_groups("authored-scene.ec3");
    assert_eq!(g.len(), 63);
    assert!(g.iter().all(|g| g.len() == 1));
    g
}

/// `frame` with its `substreamid` set to `id` and its CRC put right. The
/// three bits sit in the third byte, under the two of `strmtyp`, so nothing
/// else in the frame moves.
fn renumbered(frame: &[u8], id: u8) -> Vec<u8> {
    assert!(id < 8, "a substream id is three bits");
    let before = header(frame);
    assert_eq!(
        before.syntax,
        Syntax::Eac3,
        "only E-AC-3 numbers substreams"
    );
    let mut out = frame.to_vec();
    out[2] = (out[2] & !0x38) | (id << 3);
    repair::fix_crcs(&mut out).expect("a whole syncframe");
    let after = header(&out);
    assert_eq!(after.substream_id, id);
    assert_eq!(
        FrameHeader {
            substream_id: before.substream_id,
            ..after
        },
        before,
        "only the substream id changed"
    );
    out
}

/// The groups as programme `id`: each independent frame renumbered. The
/// dependent frames keep their ids, which count within their programme
/// (clause E.1.3.1.2), so a dependent frame of programme 1 carries the same
/// key as one of programme 0 and only its place says which it belongs to.
fn as_programme(groups: &[Group], id: u8) -> Vec<Group> {
    groups
        .iter()
        .map(|g| {
            let mut g = g.clone();
            g[0] = renumbered(&g[0], id);
            g
        })
        .collect()
}

/// The groups of `a` and `b` taken in turn, the rest of the longer after.
fn interleaved(a: &[Group], b: &[Group]) -> Vec<Group> {
    let mut out = Vec::new();
    for i in 0..a.len().max(b.len()) {
        out.extend(a.get(i).cloned());
        out.extend(b.get(i).cloned());
    }
    out
}

fn one_after_the_other(a: &[Group], b: &[Group]) -> Vec<Group> {
    a.iter().chain(b).cloned().collect()
}

/// A way of spoiling a frame.
type Damage = fn(&[u8]) -> Vec<u8>;

/// Every frame of the groups passed through `damage`.
fn damaged(groups: &[Group], damage: Damage) -> Vec<Group> {
    groups
        .iter()
        .map(|g| g.iter().map(|f| damage(f)).collect())
        .collect()
}

/// Every bit of the audio set from a quarter of the way in, and the CRC made
/// right again: a frame whose header reads and whose audio does not.
fn undecodable(frame: &[u8]) -> Vec<u8> {
    let mut bad = frame.to_vec();
    let end = bad.len() - 2;
    for byte in &mut bad[frame.len() / 4..end] {
        *byte = 0xFF;
    }
    repair::fix_crcs(&mut bad).expect("a whole syncframe");
    bad
}

/// Bits flipped in the middle of the frame and the CRC left failing.
fn failing_its_crc(frame: &[u8]) -> Vec<u8> {
    let mut bad = frame.to_vec();
    let mid = bad.len() / 2;
    for byte in &mut bad[mid..mid + 16] {
        *byte ^= 0x5A;
    }
    bad
}

/// The 7.1 fixture as 5.1 for ten groups, 7.1 for twenty and 5.1 for the last
/// ten: the dependent frame left out of groups 0 to 9 and 30 to 39.
fn five_seven_five() -> Vec<Group> {
    tones()
        .into_iter()
        .enumerate()
        .map(|(n, mut g)| {
            if !(10..30).contains(&n) {
                g.truncate(1);
            }
            g
        })
        .collect()
}

/// Everything a pass hands out.
struct Run {
    groups: Vec<ProgramFrame>,
    stats: ProgramStats,
    /// Frames withheld or concealed for their checksum.
    crc_failures: u64,
    end: Result<(), Eac3Error>,
}

/// The frames through a programme decoder: made with `new` for `None`, with
/// `with_config` otherwise.
fn run(frames: &[Vec<u8>], config: Option<ProgramConfig>) -> Run {
    run_with(Options::default(), frames, config)
}

fn run_with(opts: Options, frames: &[Vec<u8>], config: Option<ProgramConfig>) -> Run {
    let mut dec = match config {
        None => ProgramDecoder::new(opts),
        Some(c) => ProgramDecoder::with_config(opts, c),
    };
    let mut out = Vec::new();
    for frame in frames {
        dec.push(frame, &header(frame)).expect("a push");
        out.extend(std::iter::from_fn(|| dec.pop()));
    }
    let end = dec.finish();
    out.extend(std::iter::from_fn(|| dec.pop()));
    Run {
        groups: out,
        stats: dec.stats().clone(),
        crc_failures: dec.crc_concealment().0,
        end,
    }
}

fn choose(programme: Option<u8>) -> Option<ProgramConfig> {
    Some(ProgramConfig {
        programme,
        layout: LayoutPolicy::Fixed,
        ..ProgramConfig::default()
    })
}

fn follow(programme: Option<u8>) -> Option<ProgramConfig> {
    Some(ProgramConfig {
        programme,
        layout: LayoutPolicy::Follow,
        ..ProgramConfig::default()
    })
}

/// The stats with the count of other programmes' frames taken out: what the
/// decode of a programme alone and the decode of it among others share.
fn own_stats(stats: &ProgramStats) -> String {
    let mut s = stats.clone();
    s.other_program_frames = 0;
    format!("{s:?}")
}

/// Two passes handed out the same groups: the same indices, layouts, flags
/// and samples in every channel.
fn assert_same(got: &[ProgramFrame], want: &[ProgramFrame], what: &str) {
    assert_eq!(got.len(), want.len(), "{what}: groups");
    for (a, b) in got.iter().zip(want) {
        let n = b.index;
        assert_eq!(a.index, b.index, "{what}: group index");
        assert_eq!(a.layout, b.layout, "{what}: group {n}, layout");
        assert_eq!(a.layout_changed, b.layout_changed, "{what}: group {n}");
        assert_eq!(a.parts.len(), b.parts.len(), "{what}: group {n}, parts");
        for ch in 0..b.channels() {
            assert!(
                a.channel(ch) == b.channel(ch),
                "{what}: group {n}, channel {ch} ({}) differs",
                b.layout.channels[ch].name()
            );
        }
    }
}

/// FNV-1a 64.
struct Fnv(u64);

impl Fnv {
    fn new() -> Self {
        Self(0xcbf2_9ce4_8422_2325)
    }

    fn eat(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 ^= u64::from(b);
            self.0 = self.0.wrapping_mul(0x0100_0000_01b3);
        }
    }
}

/// A digest of what a caller of the programme layer sees: each group's
/// index, flag, layout and the samples of every channel.
fn digest(groups: &[ProgramFrame]) -> u64 {
    let mut h = Fnv::new();
    for g in groups {
        h.eat(&g.index.to_le_bytes());
        h.eat(&[u8::from(g.layout_changed)]);
        h.eat(&(g.channels() as u64).to_le_bytes());
        for (loc, (part, coded)) in g.layout.channels.iter().zip(&g.layout.sources) {
            h.eat(loc.name().as_bytes());
            h.eat(&(*part as u64).to_le_bytes());
            h.eat(&(*coded as u64).to_le_bytes());
        }
        for ch in 0..g.channels() {
            for s in g.channel(ch) {
                h.eat(&s.to_bits().to_le_bytes());
            }
        }
    }
    h.0
}

/// The stats' `Debug` text as it read before `layout_follows`,
/// `leading_silence_dropped` and `undecoded_crc_failures` existed: the pinned digests were recorded then.
/// Each field is taken out only when it counted nothing, as it must have for
/// every pinned decode, so a pass that counted there would not match.
fn pinned_stats_text(stats: &ProgramStats) -> String {
    format!("{stats:?}")
        .replacen(", layout_follows: 0,", ",", 1)
        .replacen(", leading_silence_dropped: 0,", ",", 1)
        .replacen(", undecoded_crc_failures: {},", ",", 1)
}

fn text_digest(text: &str) -> u64 {
    let mut h = Fnv::new();
    h.eat(text.as_bytes());
    h.0
}

const FIVE_ONE: [ChannelLoc; 6] = {
    use ChannelLoc::{C, L, Lfe, Ls, R, Rs};
    [L, C, R, Ls, Rs, Lfe]
};

const SEVEN_ONE: [ChannelLoc; 8] = {
    use ChannelLoc::{C, L, Lfe, Lrs, Ls, R, Rrs, Rs};
    [L, C, R, Ls, Rs, Lfe, Lrs, Rrs]
};

/// The tone of each channel of the 7.1 fixture.
const TONES: [(ChannelLoc, f64); 8] = [
    (ChannelLoc::L, 400.0),
    (ChannelLoc::R, 630.0),
    (ChannelLoc::C, 1000.0),
    (ChannelLoc::Lfe, 55.0),
    (ChannelLoc::Ls, 1600.0),
    (ChannelLoc::Rs, 2500.0),
    (ChannelLoc::Lrs, 4000.0),
    (ChannelLoc::Rrs, 6300.0),
];

/// The power of `samples` at `freq`, at 48 kHz.
fn power(samples: &[f32], freq: f64) -> f64 {
    let w = 2.0 * std::f64::consts::PI * freq / 48_000.0;
    let (mut re, mut im) = (0.0, 0.0);
    for (n, &s) in samples.iter().enumerate() {
        let a = w * n as f64;
        re += f64::from(s) * a.cos();
        im -= f64::from(s) * a.sin();
    }
    re * re + im * im
}

/// Each channel of the 7.1 fixture that the groups carry holds its own tone,
/// twenty decibels above any other of the eight, over the groups from the
/// fourth on (the encoder's first frames are its start-up).
fn assert_tones(groups: &[ProgramFrame], what: &str) {
    let later = &groups[4.min(groups.len())..];
    assert!(!later.is_empty(), "{what}: no groups to listen to");
    for (loc, freq) in TONES {
        let Some(ch) = later[0].layout.channels.iter().position(|c| *c == loc) else {
            continue;
        };
        let samples: Vec<f32> = later
            .iter()
            .flat_map(|g| g.channel(ch).iter().copied())
            .collect();
        let own = power(&samples, freq);
        for (other, f) in TONES {
            if other != loc {
                let p = power(&samples, f);
                assert!(
                    own > 100.0 * p,
                    "{what}: channel {} carries {f} Hz ({}'s tone) at {p:.3e} against its own {own:.3e}",
                    loc.name(),
                    other.name()
                );
            }
        }
    }
}

/// The frames through a decoder of one substream: what that substream
/// decodes to on its own, flushed at the end.
fn decode_alone<'a>(frames: impl IntoIterator<Item = &'a Vec<u8>>) -> Vec<Vec<Vec<f32>>> {
    decode_alone_with(Options::default(), frames)
}

fn decode_alone_with<'a>(
    opts: Options,
    frames: impl IntoIterator<Item = &'a Vec<u8>>,
) -> Vec<Vec<Vec<f32>>> {
    let mut dec = Decoder::new(opts);
    let mut out = Vec::new();
    for frame in frames {
        if let Some(d) = dec.decode(frame).expect("the fixture decodes") {
            out.push(d.pcm);
        }
    }
    while let Some(d) = dec.flush().expect("a flush") {
        out.push(d.pcm);
    }
    out
}

/// The streams the regression pins, by name.
fn regression_streams() -> Vec<(&'static str, Vec<Vec<u8>>)> {
    vec![
        ("authored-scene.ec3", flatten(&scene())),
        ("eac3-71-tones.ec3", flatten(&tones())),
        (
            "eac3-20-coupled.ec3",
            flatten(&fixture_groups("eac3-20-coupled.ec3")),
        ),
        (
            "ac3-20-coupled.ac3",
            flatten(&fixture_groups("ac3-20-coupled.ac3")),
        ),
        ("5.1 then 7.1 then 5.1", flatten(&five_seven_five())),
        (
            "scene as 0, tones as 1, interleaved",
            flatten(&interleaved(&scene(), &as_programme(&tones(), 1))),
        ),
        (
            "tones as 0, scene as 1, interleaved",
            flatten(&interleaved(&tones(), &as_programme(&scene(), 1))),
        ),
        ("tones as 2 only", flatten(&as_programme(&tones(), 2))),
        ("empty", Vec::new()),
    ]
}

/// What the programme layer made of each regression stream before
/// `ProgramConfig` existed: groups, the digest of the groups, and the digest
/// of the stats' `Debug` text. Recorded from the code at `r3/base`, whose
/// behaviour `new` keeps; the digests of the groups were recorded again when
/// coefficients came to be rounded as Dolby's decoder rounds them.
const PINNED: [(&str, usize, u64, u64); 9] = [
    (
        "authored-scene.ec3",
        63,
        0xa814_ab2f_bc2b_e623,
        0x4498_54b6_1fe3_a240,
    ),
    (
        "eac3-71-tones.ec3",
        40,
        0x6d81_5c74_ddf8_c7c0,
        0x6dba_1e3f_aa54_dfad,
    ),
    (
        "eac3-20-coupled.ec3",
        63,
        0x2894_da5d_0564_7d0e,
        0x4498_54b6_1fe3_a240,
    ),
    (
        "ac3-20-coupled.ac3",
        63,
        0x51ce_f9ab_22e2_d9ca,
        0x4498_54b6_1fe3_a240,
    ),
    (
        "5.1 then 7.1 then 5.1",
        40,
        0xcb37_de84_b1a5_ca98,
        0x96ef_52ee_7673_5780,
    ),
    (
        "scene as 0, tones as 1, interleaved",
        63,
        0xa814_ab2f_bc2b_e623,
        0xca4e_96db_f191_b4a4,
    ),
    (
        "tones as 0, scene as 1, interleaved",
        40,
        0x6d81_5c74_ddf8_c7c0,
        0x3590_0264_b3e9_1cdc,
    ),
    (
        "tones as 2 only",
        0,
        0xcbf2_9ce4_8422_2325,
        0x1d74_c7a8_0a0d_113e,
    ),
    ("empty", 0, 0xcbf2_9ce4_8422_2325, 0xe43a_435f_4b32_35d0),
];

fn pinned(name: &str) -> (usize, u64, u64) {
    let (_, groups, pcm, stats) = PINNED
        .iter()
        .find(|p| p.0 == name)
        .expect("a pinned stream");
    (*groups, *pcm, *stats)
}

/// Acceptance 1. `new` and `with_config` with the default configuration are
/// one decoder, and it is the decoder there was before: every fixture and
/// every stream built from them comes out as it did, groups, samples, flags
/// and counters.
#[test]
fn new_and_the_default_configuration_decode_as_before() {
    assert_eq!(
        ProgramConfig::default(),
        ProgramConfig {
            programme: None,
            layout: LayoutPolicy::Fixed,
            decorrelation: oadec_eac3::Decorrelation::Off,
            aht_coupling_fill: oadec_eac3::frame::AhtCouplingFill::Dolby,
        }
    );
    assert_eq!(
        ProgramDecoder::new(Options::default()).config(),
        ProgramConfig::default()
    );
    let mut got = Vec::new();
    for (name, frames) in regression_streams() {
        let a = run(&frames, None);
        let b = run(&frames, Some(ProgramConfig::default()));
        assert_eq!(a.end, Ok(()), "{name}: `new` never fails at the end");
        assert_eq!(b.end, Ok(()), "{name}");
        assert_same(&b.groups, &a.groups, name);
        assert_eq!(format!("{:?}", b.stats), format!("{:?}", a.stats), "{name}");
        got.push((
            name,
            a.groups.len(),
            digest(&a.groups),
            text_digest(&pinned_stats_text(&a.stats)),
        ));
    }
    assert_eq!(
        got,
        PINNED,
        "the default decode drifted from the pinned one; now:\n{}",
        got.iter()
            .map(|(n, g, p, s)| format!("    (\"{n}\", {g}, {p:#018x}, {s:#018x}),"))
            .collect::<Vec<_>>()
            .join("\n")
    );
}

/// Acceptance 2. Of two programmes, interleaved group by group or one after
/// the other, the chosen one comes out as it decodes alone, byte for byte,
/// and the other's frames are counted. Two pairs: a 5.1 programme with a
/// 7.1 one, and two halves of the 7.1 fixture, whose dependent substreams
/// carry the same key.
#[test]
fn the_chosen_programme_of_two_decodes_as_it_does_alone() {
    let t = tones();
    let pairs = [
        ("scene and tones", scene(), t.clone()),
        ("two halves of tones", t[..20].to_vec(), t[20..].to_vec()),
    ];
    for (pair, p0, p1) in pairs {
        let p1_renumbered = as_programme(&p1, 1);
        let arrangements = [
            ("interleaved", interleaved(&p0, &p1_renumbered)),
            ("0 then 1", one_after_the_other(&p0, &p1_renumbered)),
            ("1 then 0", one_after_the_other(&p1_renumbered, &p0)),
        ];
        for (how, stream) in arrangements {
            let stream = flatten(&stream);
            let frames_of = |g: &[Group]| g.iter().map(Vec::len).sum::<usize>() as u64;
            for (choice, alone, others) in [
                (None, &p0, frames_of(&p1)),
                (Some(0), &p0, frames_of(&p1)),
                (Some(1), &p1, frames_of(&p0)),
            ] {
                let what = format!("{pair}, {how}, programme {choice:?}");
                let want = run(&flatten(alone), None);
                let got = run(&stream, choose(choice));
                assert_eq!(got.end, Ok(()), "{what}");
                assert!(!want.groups.is_empty(), "{what}");
                assert_same(&got.groups, &want.groups, &what);
                assert_eq!(got.stats.other_program_frames, others, "{what}");
                assert_eq!(own_stats(&got.stats), own_stats(&want.stats), "{what}");
            }
        }
    }
}

/// Acceptance 3. A dependent frame belongs to the programme of the
/// independent frame before it, whatever its own substream id: at every
/// boundary between a 5.1 programme and a 7.1 one, the 5.1 programme gets no
/// channel of the 7.1 one and the 7.1 programme every channel of its own,
/// each holding its own tone.
#[test]
fn a_dependent_frame_belongs_to_the_programme_before_it() {
    // I0 I1 D I0 I1 D ... with the 7.1 programme as 1, and I0 D I1 I0 D I1
    // ... with it as 0
    for (scene_id, tones_id) in [(0u8, 1u8), (1, 0)] {
        let s = as_programme(&scene(), scene_id);
        let t = as_programme(&tones(), tones_id);
        let stream = if scene_id == 0 {
            flatten(&interleaved(&s, &t))
        } else {
            flatten(&interleaved(&t, &s))
        };

        let five = run(&stream, choose(Some(scene_id)));
        let what = format!("the 5.1 programme as {scene_id}");
        assert_eq!(five.end, Ok(()), "{what}");
        assert_eq!(five.groups.len(), 63, "{what}");
        for g in &five.groups {
            assert_eq!(
                g.parts.len(),
                1,
                "{what}: group {} took a dependent",
                g.index
            );
            assert_eq!(g.layout.channels, FIVE_ONE, "{what}: group {}", g.index);
        }
        assert_same(&five.groups, &run(&flatten(&scene()), None).groups, &what);

        let seven = run(&stream, choose(Some(tones_id)));
        let what = format!("the 7.1 programme as {tones_id}");
        assert_eq!(seven.end, Ok(()), "{what}");
        assert_eq!(seven.groups.len(), 40, "{what}");
        for g in &seven.groups {
            assert_eq!(
                g.parts.len(),
                2,
                "{what}: group {} lost its dependent",
                g.index
            );
            assert_eq!(g.layout.channels, SEVEN_ONE, "{what}: group {}", g.index);
        }
        assert_tones(&seven.groups, &what);
        assert_same(&seven.groups, &run(&flatten(&tones()), None).groups, &what);
    }
}

/// Acceptance 4. Frames of the programme not chosen that will not decode, or
/// fail their CRC, change nothing of the chosen programme: not its samples,
/// not its groups, not its counters.
#[test]
fn damage_to_the_other_programme_changes_nothing_of_the_chosen_one() {
    let t = tones();
    let pairs = [
        ("scene and tones", scene(), t.clone()),
        ("two halves of tones", t[..20].to_vec(), t[20..].to_vec()),
    ];
    let damages: [(&str, Damage); 2] = [
        ("undecodable", undecodable),
        ("failing its CRC", failing_its_crc),
    ];
    for (pair, p0, p1) in pairs {
        let p1 = as_programme(&p1, 1);
        for (damage_name, damage) in damages {
            for (choice, stream, alone) in [
                (Some(0), interleaved(&p0, &damaged(&p1, damage)), p0.clone()),
                (Some(1), interleaved(&damaged(&p0, damage), &p1), p1.clone()),
            ] {
                let what = format!("{pair}, the other {damage_name}, programme {choice:?}");
                let got = run(&flatten(&stream), choose(choice));
                // the chosen programme's frames carry id 1 here, so the decode
                // alone is of the same frames as programme 1 of a stream of one
                let want = run(&flatten(&alone), choose(choice));
                assert_eq!(got.end, Ok(()), "{what}");
                assert_eq!(want.end, Ok(()), "{what}");
                assert!(!want.groups.is_empty(), "{what}");
                assert_same(&got.groups, &want.groups, &what);
                assert!(
                    got.stats.decode_errors.is_empty(),
                    "{what}: {:?}",
                    got.stats
                );
                assert_eq!(own_stats(&got.stats), own_stats(&want.stats), "{what}");
            }
        }
    }
}

/// Acceptance 5, the error. A programme asked for by name that never comes is
/// an error at the end, with the programmes that did come, ascending; never
/// an empty decode that looks like success.
#[test]
fn a_programme_asked_for_that_never_comes_is_an_error() {
    let not_found = |wanted: u8, seen: &[u8]| {
        Err(Eac3Error::ProgrammeNotFound {
            wanted,
            seen: seen.to_vec(),
        })
    };
    let t = flatten(&tones());
    let r = run(&t, choose(Some(3)));
    assert_eq!(r.end, not_found(3, &[0]));
    assert!(r.groups.is_empty());

    let two = flatten(&interleaved(&as_programme(&tones(), 6), &scene()));
    let r = run(&two, choose(Some(2)));
    assert_eq!(r.end, not_found(2, &[0, 6]), "ascending, each once");
    assert!(r.groups.is_empty());

    let r = run(&t, choose(Some(8)));
    assert_eq!(r.end, not_found(8, &[0]), "no programme is numbered 8");

    let r = run(&[], choose(Some(0)));
    assert_eq!(
        r.end,
        not_found(0, &[]),
        "an empty stream has no programme 0"
    );

    let no_zero = flatten(&as_programme(&tones(), 2));
    let r = run(&no_zero, choose(Some(0)));
    assert_eq!(r.end, not_found(0, &[2]));
    assert!(r.groups.is_empty());
    assert_eq!(
        r.stats.other_program_frames, 80,
        "the frames are still counted"
    );
}

/// Acceptance 5, the default. With no programme named, programme 0 is
/// decoded and its absence is not an error: a stream without it and an empty
/// stream end as they always have. Named, programme 0 is the same decode.
#[test]
fn the_default_programme_is_programme_0_and_never_missing() {
    let no_zero = flatten(&as_programme(&tones(), 2));
    for config in [None, choose(None)] {
        let r = run(&no_zero, config);
        assert_eq!(r.end, Ok(()), "{config:?}");
        assert!(r.groups.is_empty());
        assert_eq!(r.stats.other_program_frames, 80);
        assert_eq!(r.stats.groups, 0);

        let r = run(&[], config);
        assert_eq!(r.end, Ok(()), "{config:?}");
        assert!(r.groups.is_empty());
        assert_eq!(
            format!("{:?}", r.stats),
            format!("{:?}", ProgramStats::default())
        );
    }
    for (name, frames) in [
        ("tones", flatten(&tones())),
        ("scene", flatten(&scene())),
        (
            "scene and tones",
            flatten(&interleaved(&scene(), &as_programme(&tones(), 1))),
        ),
    ] {
        let by_default = run(&frames, None);
        let by_name = run(&frames, choose(Some(0)));
        assert_eq!(by_name.end, Ok(()), "{name}");
        assert_same(&by_name.groups, &by_default.groups, name);
        assert_eq!(
            format!("{:?}", by_name.stats),
            format!("{:?}", by_default.stats),
            "{name}"
        );
    }
}

/// Every dependent frame before the first independent one is an orphan, under
/// either treatment of a failed checksum: no checksum fails here.
#[test]
fn every_dependent_frame_before_the_first_core_is_counted() {
    for lost in [1, 3, 6] {
        let mut frames = tones();
        for group in &mut frames[..lost] {
            group.remove(0);
        }
        let frames = flatten(&frames);
        for on_crc_error in [OnCrcError::Conceal, OnCrcError::Decode] {
            let mut dec = ProgramDecoder::new(Options::default()).with_crc_policy(on_crc_error);
            let mut groups = 0;
            for frame in &frames {
                dec.push(frame, &header(frame)).expect("a push");
                groups += std::iter::from_fn(|| dec.pop()).count();
            }
            dec.finish().expect("the end");
            groups += std::iter::from_fn(|| dec.pop()).count();
            let orphans = dec.stats().orphan_dependents;
            assert_eq!(orphans, lost as u64, "{on_crc_error:?}");
            assert_eq!(groups, 40 - lost, "{on_crc_error:?}");
        }
    }
}

/// The 7.1 fixture with the dependent frame kept in the groups `present`
/// says and left out of the others.
fn with_dependent_where(present: &[bool]) -> Vec<Group> {
    let t = tones();
    assert_eq!(present.len(), t.len());
    t.into_iter()
        .zip(present)
        .map(|(mut g, &keep)| {
            if !keep {
                g.truncate(1);
            }
            g
        })
        .collect()
}

/// Which of the 40 groups carry the dependent frame: those in `runs`.
fn present_in(runs: &[std::ops::Range<usize>]) -> Vec<bool> {
    (0..40)
        .map(|n| runs.iter().any(|r| r.contains(&n)))
        .collect()
}

/// A pass under [`LayoutPolicy::Follow`] over the 7.1 fixture with the
/// dependent frame only where `present` says: every group has its own
/// channels, each the very samples of the substream channel it comes from.
///
/// The core's reference is a decoder of its own over all forty independent
/// frames. Each run of dependent frames has a reference of its own: a decoder
/// that starts fresh at the run's first group and is flushed at its last,
/// which is what a substream that left the programme and came back must
/// decode to. Nothing is filled with silence, nothing left out, nothing
/// moved in time, and the change is flagged exactly where it happens.
fn assert_followed(opts: Options, r: &Run, present: &[bool], what: &str) {
    let t = tones();
    let core = decode_alone_with(opts, t.iter().map(|g| &g[0]));
    assert_eq!(core.len(), 40);
    // the reference of each group's dependent frame, by group
    let mut dependent: Vec<Option<Vec<Vec<f32>>>> = vec![None; 40];
    let mut n = 0;
    while n < 40 {
        if !present[n] {
            n += 1;
            continue;
        }
        let start = n;
        while n < 40 && present[n] {
            n += 1;
        }
        let run = decode_alone_with(opts, t[start..n].iter().map(|g| &g[1]));
        assert_eq!(run.len(), n - start, "{what}: the run from group {start}");
        for (k, pcm) in run.into_iter().enumerate() {
            dependent[start + k] = Some(pcm);
        }
    }
    let changes = (1..40).filter(|&n| present[n] != present[n - 1]).count();

    assert_eq!(r.end, Ok(()), "{what}");
    assert_eq!(r.groups.len(), 40, "{what}");
    let total: usize = r.groups.iter().map(ProgramFrame::samples).sum();
    assert_eq!(total, 40 * 1536, "{what}: samples");
    for (n, g) in r.groups.iter().enumerate() {
        assert_eq!(g.index, n as u64, "{what}");
        let seven = present[n];
        let want: &[ChannelLoc] = if seven { &SEVEN_ONE } else { &FIVE_ONE };
        assert_eq!(g.layout.channels, want, "{what}: group {n}");
        assert_eq!(
            g.layout_changed,
            n > 0 && present[n] != present[n - 1],
            "{what}: group {n}, the change is flagged where it happens"
        );
        for (i, loc) in g.layout.channels.iter().enumerate() {
            let c = &core[n];
            let d = dependent[n].as_ref();
            let dep = |k: usize| -> &[f32] { &d.expect("a dependent frame")[k] };
            let source: &[f32] = match (loc, seven) {
                (ChannelLoc::L, _) => &c[0],
                (ChannelLoc::C, _) => &c[1],
                (ChannelLoc::R, _) => &c[2],
                (ChannelLoc::Ls, false) => &c[3],
                (ChannelLoc::Rs, false) => &c[4],
                (ChannelLoc::Lfe, _) => &c[5],
                (ChannelLoc::Ls, true) => dep(0),
                (ChannelLoc::Rs, true) => dep(1),
                (ChannelLoc::Lrs, true) => dep(2),
                (ChannelLoc::Rrs, true) => dep(3),
                _ => panic!("{what}: group {n} has {loc:?}"),
            };
            assert_eq!(g.channel(i).len(), 1536, "{what}: group {n}");
            assert!(
                g.channel(i) == source,
                "{what}: group {n}, {} is not the samples it was coded as",
                loc.name()
            );
            if n >= 2 {
                assert!(
                    g.channel(i).iter().any(|&s| s != 0.0),
                    "{what}: group {n}, {} is silent",
                    loc.name()
                );
            }
        }
    }
    assert_eq!(
        r.stats.layout_follows, changes as u64,
        "{what}: every change, followed"
    );
    assert_eq!(
        r.stats.layout_changes, 0,
        "{what}: a change the stream signals is not a fault"
    );
    assert!(r.stats.is_clean(), "{what}: {:?}", r.stats);
}

/// Acceptance 6. Following the layout over 5.1, 7.1 and 5.1 again, every
/// group has its own channels, each the very samples of the substream channel
/// it comes from: nothing filled with silence, nothing left out, nothing
/// moved in time, and the change flagged on the two groups where it happens.
#[test]
fn following_the_layout_gives_each_group_its_own_channels() {
    let present = present_in(std::slice::from_ref(&(10..30)));
    let seq = five_seven_five();
    assert_eq!(flatten(&seq), flatten(&with_dependent_where(&present)));
    let r = run(&flatten(&seq), follow(None));
    assert_followed(Options::default(), &r, &present, "following");
    assert_eq!(r.stats.layout_follows, 2);
    assert_tones(&r.groups[10..30], "following");
    // and as the second programme of a stream of two
    let two = interleaved(&scene(), &as_programme(&seq, 1));
    let r = run(&flatten(&two), follow(Some(1)));
    assert_followed(Options::default(), &r, &present, "following programme 1");
    assert_eq!(r.stats.other_program_frames, 63);
}

/// Acceptance 6, a substream that comes back. Over 7.1, 5.1 and 7.1 again
/// the dependent substream leaves and returns, and when it returns it decodes
/// as a fresh decoder would from that group on. Two things of the decoder it
/// had must not reach its first frame back, and each pass below holds one of
/// them to that:
///
/// - the transform overlap its last frame before leaving left behind, which
///   would be mixed into the first block back: the pass without dither,
///   where nothing else could differ;
/// - its dither generator, which a dependent substream never reseeds from its
///   frames (only an independent one does), so a decoder that was only reset
///   would draw its zero-bit mantissas on from where it stood groups before:
///   the pass with dither, the default.
///
/// And a substream can leave and come back twice in one stream.
#[test]
fn a_substream_that_leaves_and_comes_back_starts_afresh() {
    let without_dither = Options {
        dither: false,
        ..Options::default()
    };
    for opts in [without_dither, Options::default()] {
        for (runs, changes) in [(vec![0..12, 24..40], 2u64), (vec![0..8, 14..22, 28..40], 4)] {
            let present = present_in(&runs);
            let what = format!(
                "following, dither {}, the dependent in groups {runs:?}",
                opts.dither
            );
            let frames = flatten(&with_dependent_where(&present));
            let r = run_with(opts, &frames, follow(None));
            assert_followed(opts, &r, &present, &what);
            assert_eq!(r.stats.layout_follows, changes, "{what}");
            let last = runs.last().expect("a run");
            assert_tones(&r.groups[last.clone()], &what);
        }
    }
}

/// Acceptance 7. Keeping the first group's layout over 5.1, 7.1 and 5.1 does
/// what it always did: the programme stays 5.1, the twenty 7.1 groups are
/// flagged and counted, their Ls and Rs come from the dependent substream
/// and their rear pair is left out. The samples are pinned with the rest of
/// the regression.
#[test]
fn keeping_the_first_layout_folds_the_seven_one_groups_into_five_one() {
    let t = tones();
    let core = decode_alone(t.iter().map(|g| &g[0]));
    let dependent = decode_alone(t[10..30].iter().map(|g| &g[1]));
    let frames = flatten(&five_seven_five());
    for config in [None, choose(None), choose(Some(0))] {
        let r = run(&frames, config);
        let what = format!("{config:?}");
        assert_eq!(r.end, Ok(()), "{what}");
        assert_eq!(r.groups.len(), 40, "{what}");
        assert_eq!(r.stats.layout_changes, 20, "{what}");
        assert_eq!(r.stats.layout_follows, 0, "{what}: nothing is followed");
        for (n, g) in r.groups.iter().enumerate() {
            let seven = (10..30).contains(&n);
            assert_eq!(g.layout.channels, FIVE_ONE, "{what}: group {n}");
            assert_eq!(g.layout_changed, seven, "{what}: group {n}");
            // L, C, R and LFE sit where the core codes them
            for i in [0, 1, 2, 5] {
                assert!(g.channel(i) == core[n][i], "{what}: group {n}, {i}");
            }
            let (ls, rs): (&[f32], &[f32]) = if seven {
                (&dependent[n - 10][0], &dependent[n - 10][1])
            } else {
                (&core[n][3], &core[n][4])
            };
            assert!(g.channel(3) == ls, "{what}: group {n}, Ls");
            assert!(g.channel(4) == rs, "{what}: group {n}, Rs");
        }
        let (groups, pcm, _) = pinned("5.1 then 7.1 then 5.1");
        assert_eq!((r.groups.len(), digest(&r.groups)), (groups, pcm), "{what}");
    }
}

/// A frame waits in the decoder for the reach of transient pre-noise
/// processing. When the channels of the substream change, the frame that
/// waits still comes out, as it does at the end of a stream, with its own
/// channels and in its turn, and the frames after it come out as they do from
/// a stream that begins there: from a decoder of one substream, heard or not.
#[test]
fn r18_p1_a_change_of_layout_delivers_the_frame_that_waits() {
    let surround = flatten(&scene()[..10]);
    let stereo = flatten(&fixture_groups("eac3-20-coupled.ec3")[..10]);
    for samples in [true, false] {
        let opts = Options {
            samples,
            ..Options::default()
        };
        let runs = [&surround, &stereo, &surround];
        let want: Vec<_> = runs
            .iter()
            .flat_map(|run| decode_alone_with(opts, *run))
            .collect();
        let mut dec = Decoder::new(opts);
        let mut got = Vec::new();
        for (n, frame) in runs.into_iter().flatten().enumerate() {
            let out = dec.decode(frame).expect("the fixture decodes");
            assert_eq!(out.is_some(), n > 0, "frame {n}: one waits, no more");
            got.extend(out);
        }
        while let Some(d) = dec.flush().expect("a flush") {
            got.push(d);
        }
        assert_eq!(got.len(), 30, "samples {samples}");
        for (n, (got, want)) in got.iter().zip(&want).enumerate() {
            let acmod = if (10..20).contains(&n) { 2 } else { 7 };
            assert_eq!(got.header.acmod, acmod, "frame {n}");
            assert!(got.pcm == *want, "frame {n}, samples {samples}");
        }
    }
}

/// The same change in a programme: every group comes out, numbered as the
/// stream has it, with the channels it was coded with and no frame missing,
/// whether the frame before the change is whole or fails its checksum.
#[test]
fn r18_p1_a_change_of_layout_loses_no_group_of_the_programme() {
    let stereo = fixture_groups("eac3-20-coupled.ec3");
    for damage in [false, true] {
        let mut groups = [&scene()[..10], &stereo[..10]].concat();
        if damage {
            groups[9][0] = failing_its_crc(&groups[9][0]);
        }
        let r = run(&flatten(&groups), follow(None));
        r.end.expect("programme 0 is there");
        let index: Vec<u64> = r.groups.iter().map(|g| g.index).collect();
        assert_eq!(index, (0..20).collect::<Vec<u64>>(), "damage {damage}");
        for (n, g) in r.groups.iter().enumerate() {
            assert_eq!(g.channels(), if n < 10 { 6 } else { 2 }, "group {n}");
            assert_eq!(g.core().header.acmod, if n < 10 { 7 } else { 2 });
            assert_eq!(g.core().crc_concealed, damage && n == 9, "group {n}");
            assert_eq!(g.layout_changed, n == 10, "group {n}");
        }
        assert_eq!(r.stats.missing_substream_frames, 0, "damage {damage}");
        assert!(r.stats.is_clean(), "{:?}", r.stats);
    }
}

/// Silence for a frame whose checksum fails waits as a frame does, and a
/// change of layout delivers it too, also when what follows is silence.
#[test]
fn r18_p1_a_change_of_layout_delivers_the_silence_that_waits() {
    let surround = &scene()[0][0];
    let stereo = &fixture_groups("eac3-20-coupled.ec3")[0][0];
    let mut dec = Decoder::new(Options::default());
    dec.set_on_crc_error(OnCrcError::Conceal);
    let mut got = Vec::new();
    for frame in [&failing_its_crc(surround), &failing_its_crc(stereo), stereo] {
        got.extend(dec.decode(frame).expect("a frame or silence"));
    }
    while let Some(d) = dec.flush().expect("a flush") {
        got.push(d);
    }
    let channels: Vec<usize> = got.iter().map(|d| d.pcm.len()).collect();
    assert_eq!(channels, [6, 2, 2]);
    assert!(got[..2].iter().all(|d| d.crc_concealed));
}

/// A dependent frame that decodes is counted with its group, one that does
/// not in `undecoded_crc_failures`, and one whose checksum holds in neither.
#[test]
fn r18_p1_the_checksum_of_a_dependent_frame_is_counted_once() {
    let mut groups = tones();
    groups[3][1] = failing_its_crc(&undecodable(&groups[3][1]));
    groups[5][1] = undecodable(&groups[5][1]);
    let last = groups[7][1].len() - 1;
    groups[7][1][last] ^= 1;
    let mut dec = ProgramDecoder::new(Options::default()).with_crc_policy(OnCrcError::Decode);
    for frame in flatten(&groups) {
        dec.push(&frame, &header(&frame)).expect("a push");
        while dec.pop().is_some() {}
    }
    dec.finish().expect("programme 0 is there");
    let counts =
        |map: &std::collections::BTreeMap<_, u64>| map.values().copied().collect::<Vec<_>>();
    assert_eq!(counts(&dec.stats().decode_errors), [2]);
    assert_eq!(counts(&dec.stats().undecoded_crc_failures), [1]);
}

/// `frame` of a dependent substream with its channel map set to `map` and
/// its CRC put right: the same audio, said to be other channels.
fn mapped(frame: &[u8], map: u16) -> Vec<u8> {
    // the map follows compre, compr where there is one, and chanmape
    let bit = |at: usize| frame[at / 8] >> (7 - at % 8) & 1;
    let at = if bit(50) == 1 { 60 } else { 52 };
    assert_eq!(bit(at - 1), 1, "a frame with a channel map");
    let mut out = frame.to_vec();
    for k in 0..16 {
        let (byte, shift) = ((at + k) / 8, 7 - (at + k) % 8);
        out[byte] = out[byte] & !(1 << shift) | ((map >> (15 - k) & 1) as u8) << shift;
    }
    repair::fix_crcs(&mut out).expect("a whole syncframe");
    out
}

/// Forty groups of twelve channels: the core of the 7.1 fixture, its
/// dependent frame (Ls, Rs, Lrs, Rrs), and the same frame as Vhl, Vhr, Lts and
/// Rts. In the groups `swapped` the second comes before the first.
fn twelve_channels(swapped: std::ops::Range<usize>) -> Vec<Vec<u8>> {
    let groups = tones().into_iter().enumerate();
    groups
        .flat_map(|(n, group)| {
            let mut dependents = [group[1].clone(), mapped(&group[1], 0x0014)];
            if swapped.contains(&n) {
                dependents.reverse();
            }
            let [first, second] = dependents;
            [
                group[0].clone(),
                renumbered(&first, 0),
                renumbered(&second, 1),
            ]
        })
        .collect()
}

/// A programme whose dependent substreams change places has the same channels
/// as before, and is the same programme: every channel goes on where it was,
/// with its own samples, and nothing is a change of layout.
#[test]
fn r20_p8_channels_in_another_order_are_the_same_programme() {
    use ChannelLoc::{Lts, Rts, Vhl, Vhr};
    // the dither of a substream goes on in the one that takes its number
    let opts = Options {
        dither: false,
        ..Options::default()
    };
    let t = tones();
    let core = decode_alone_with(opts, t.iter().map(|g| &g[0]));
    let rear = decode_alone_with(opts, t.iter().map(|g| &g[1]));
    let channels = [&SEVEN_ONE[..], &[Vhl, Vhr, Lts, Rts]].concat();
    for config in [None, choose(None), follow(None)] {
        for swapped in [0..0, 20..40, 10..30] {
            let what = format!("{config:?}, {swapped:?}");
            let r = run_with(opts, &twelve_channels(swapped.clone()), config);
            assert_eq!((r.end, r.groups.len()), (Ok(()), 40), "{what}");
            assert!(r.stats.is_clean(), "{what}: {:?}", r.stats);
            assert_eq!(r.stats.layout_follows, 0, "{what}");
            for (n, g) in r.groups.iter().enumerate() {
                assert_eq!(g.layout.channels, channels, "{what}: group {n}");
                assert!(!g.layout_changed, "{what}: group {n}");
                if n > 0 && [swapped.start, swapped.end].contains(&n) {
                    // the overlap of the one that had the number before
                    continue;
                }
                let (core, rear) = (&core[n], &rear[n]);
                let want = [
                    &core[0], &core[1], &core[2], &rear[0], &rear[1], &core[5], &rear[2], &rear[3],
                    &rear[0], &rear[1], &rear[2], &rear[3],
                ];
                for (ch, want) in want.into_iter().enumerate() {
                    let name = channels[ch].name();
                    assert!(g.channel(ch) == want, "{what}: group {n}, {name}");
                }
            }
        }
    }
}

/// A frame of `bytes` bytes that begins as `like` does and fails its
/// checksum, of programme `id`.
fn short(like: &[u8], id: u8, bytes: usize) -> Vec<u8> {
    let mut frame = vec![0; bytes];
    frame[..6].copy_from_slice(&like[..6]);
    let words = bytes / 2 - 1;
    frame[2] = id << 3 | (words >> 8) as u8;
    frame[3] = words as u8;
    let h = header(&frame);
    assert_eq!(
        (h.frame_bytes, h.samples()),
        (bytes, header(like).samples())
    );
    assert!(!oadec_eac3::frame::crc_ok(&frame, &h));
    frame
}

/// The samples of a pass with the silence before them, and that silence
/// alone, which frames that were concealed one by one are part of.
fn with_the_lead(r: &Run) -> (u64, u64) {
    let all = |g: &ProgramFrame| g.leading_silence + g.samples() as u64;
    let lead = r.groups.iter().take_while(|g| g.core().crc_concealed);
    let lead: u64 = lead.map(all).sum();
    let first = r.groups.iter().find(|g| !g.core().crc_concealed);
    let rest = first.map_or(0, |g| g.leading_silence);
    (r.groups.iter().map(all).sum(), lead + rest)
}

/// Damaged frames before the first sound one are silence of 16 samples a byte
/// at most, at every sampling frequency, however long they say they are and
/// whether or not they are more than the decoder looks ahead over; what is
/// left out is counted and said.
#[test]
fn r20_p8_the_silence_at_the_beginning_is_held_to_the_bytes_there() {
    for name in [
        "eac3-20-48000.ec3",
        "eac3-20-44100.ec3",
        "eac3-20-32000.ec3",
        "authored-scene.ec3",
    ] {
        let sound = &flatten(&fixture_groups(name))[..3];
        for (count, bytes) in [(1, 8), (62, 8), (63, 8), (1000, 8), (62, 94), (200, 94)] {
            let what = format!("{name}, {count} of {bytes} bytes");
            let mut frames = vec![short(&sound[0], 0, bytes); count];
            frames.extend_from_slice(sound);
            let asked = count as u64 * 1536;
            let most = (count * bytes) as u64 * 16;
            for config in [None, follow(None), choose(Some(0))] {
                let r = run(&frames, config);
                assert_eq!(r.end, Ok(()), "{what}");
                let given = asked.min(most);
                assert_eq!(with_the_lead(&r), (given + 3 * 1536, given), "{what}");
                assert_eq!(r.stats.leading_silence_dropped, asked - given, "{what}");
                let said = r.stats.first_error.as_deref().unwrap_or_default();
                assert_eq!(said.contains("too few"), given < asked, "{what}: {said}");
                assert_eq!(r.stats.is_clean(), given == asked, "{what}");
            }
        }
    }
    // frames that take all the room of their bytes leave none to the next
    let sound = &flatten(&scene())[..3];
    for count in [1, 40, 100] {
        let mut frames = vec![short(&sound[0], 0, 96); 3];
        frames.extend(vec![short(&sound[0], 0, 8); count]);
        frames.extend_from_slice(sound);
        let given = 3 * 1536 + count as u64 * 128;
        let r = run(&frames, None);
        assert_eq!(with_the_lead(&r), (given + 3 * 1536, given), "{count}");
        let dropped = count as u64 * 1408;
        assert_eq!(r.stats.leading_silence_dropped, dropped, "{count}");
    }
}

/// A stream of 24 kbit/s and up has room for all its damaged frames, in the
/// lookahead and behind it, and so has a short frame among whole ones.
#[test]
fn r20_p8_a_damaged_beginning_keeps_its_time() {
    let scene = flatten(&scene());
    let low = short(&scene[0], 0, 96);
    let whole = failing_its_crc(&scene[0]);
    let shortest = short(&scene[0], 0, 8);
    for count in [1, 10, 62, 63, 200] {
        for (kind, mut frames) in [
            ("24 kbit/s", vec![low.clone(); count]),
            ("whole", vec![whole.clone(); count]),
            (
                "a short one first",
                [vec![shortest.clone()], vec![whole.clone(); count]].concat(),
            ),
            (
                "a short one last",
                [vec![whole.clone(); count], vec![shortest.clone()]].concat(),
            ),
        ] {
            let lead = frames.len() as u64 * 1536;
            frames.extend_from_slice(&scene[..3]);
            let r = run(&frames, None);
            let what = format!("{count} {kind}");
            assert_eq!(with_the_lead(&r), (lead + 3 * 1536, lead), "{what}");
            assert!(r.stats.is_clean(), "{what}: {:?}", r.stats);
        }
    }
}

/// What the bytes of another programme would last gives a programme no room,
/// and what comes behind its first sound frame is not of its beginning.
#[test]
fn r20_p8_the_beginning_of_a_programme_is_its_own() {
    let scene = flatten(&scene());
    let shortest = short(&scene[0], 0, 8);
    let other = failing_its_crc(&renumbered(&scene[0], 1));
    for count in [40, 1000] {
        let mut frames: Vec<_> = (0..count)
            .flat_map(|_| [shortest.clone(), other.clone()])
            .collect();
        frames.extend_from_slice(&scene[..3]);
        for config in [None, choose(Some(0))] {
            let r = run(&frames, config);
            let given = count * 128;
            assert_eq!(with_the_lead(&r).1, given, "{count}");
            assert_eq!(r.stats.leading_silence_dropped, count * 1408, "{count}");
        }
        let r = run(&frames, choose(Some(1)));
        assert_eq!(r.stats.leading_silence_dropped, 0, "{count}");
    }
    // nor where the sound frames show the other programme too, whether its
    // frames before them are damaged or sound
    let sound = renumbered(&scene[0], 1);
    for before in [&other, &sound] {
        // though the first damaged frame alone may have room
        for first in [8, 96] {
            let mut frames = vec![before.clone(), short(&scene[0], 0, first), before.clone()];
            for _ in 0..39 {
                frames.extend([shortest.clone(), before.clone()]);
            }
            for frame in &scene[..3] {
                frames.extend([frame.clone(), sound.clone()]);
            }
            let r = run(&frames, None);
            let room = 16 * (first as u64 + 39 * 8);
            assert_eq!(with_the_lead(&r), (room + 3 * 1536, room));
            assert_eq!(r.stats.leading_silence_dropped, 40 * 1536 - room);
            assert_eq!(r.stats.other_program_frames, 41 + 3);
        }
    }
    // a frame whose checksum is right ends it, though it does not decode
    for first in [undecodable(&scene[0]), scene[0].clone()] {
        let mut frames = vec![shortest.clone(), first];
        frames.extend(vec![shortest.clone(); 10]);
        frames.extend_from_slice(&scene[1..3]);
        let r = run(&frames, None);
        assert_eq!(with_the_lead(&r).0, 128 + 13 * 1536);
        assert_eq!(r.stats.leading_silence_dropped, 1408);
    }
    let mut frames = vec![scene[0].clone()];
    frames.extend(vec![shortest; 10]);
    frames.extend_from_slice(&scene[1..3]);
    let r = run(&frames, None);
    assert_eq!(with_the_lead(&r), (13 * 1536, 0));
    assert_eq!(r.stats.leading_silence_dropped, 0);
    // nor where the layout is not known yet, of a sound core whose dependent
    // frame is damaged
    let tones = tones();
    let mut frames = Vec::new();
    for group in &tones[..2] {
        frames.extend([group[0].clone(), failing_its_crc(&group[1])]);
    }
    frames.extend(vec![short(&tones[0][0], 0, 8); 10]);
    frames.extend(flatten(&tones[2..5]));
    let r = run(&frames, None);
    assert_eq!(with_the_lead(&r).0, 15 * 1536);
    assert_eq!(r.stats.leading_silence_dropped, 0);
}

/// A silent 2/0 frame of 400 bytes, with the codes of its block count and its
/// sampling frequency; the third is `fscod2`, for an `fscod` of 3.
fn silent(numblkscod: u32, fscod: u32, fscod2: u32) -> Vec<u8> {
    let six = fscod == 3 || numblkscod == 3;
    let blocks = if six { 6 } else { numblkscod as usize + 1 };
    let mut w = BitWriter::new();
    w.write(0x0B77, 16);
    w.write(0, 2 + 3); // strmtyp, substreamid
    w.write(200 - 1, 11);
    w.write(fscod, 2);
    w.write(if fscod == 3 { fscod2 } else { numblkscod }, 2);
    w.write(2, 3); // acmod
    w.write(0, 1); // lfeon
    w.write(16, 5); // bsid
    w.write(27, 5); // dialnorm
    w.write(0, 3); // compre, mixmdate, infomdate
    if !six {
        w.write(0, 1); // convsync
    }
    w.write(0, 1); // addbsie
    if six {
        w.write(0b10, 2); // expstre, ahte
    }
    w.write(0, 10); // snroffststr to spxattene
    w.write(0, blocks as u32); // cplinu of block 0, cplstre of the others
    w.write(0b0101, 4); // D15 in block 0
    for _ in 1..blocks {
        w.write(0, 4);
    }
    if six {
        w.write(0, 10); // convexpstr
    } else {
        w.write(0, 1); // convexpstre
    }
    w.write(0, 10); // frmcsnroffst, frmfsnroffst
    if blocks > 1 {
        w.write(0, 1); // blkstrtinfoe
    }
    for blk in 0..blocks {
        w.write(0, 2); // dynrnge, spxinu or spxstre
        if blk == 0 {
            w.write(0, 4 + 2 * 6); // rematflg, chbwcod
            for _ in 0..2 {
                w.write(12, 4);
                for _ in 0..24 {
                    w.write(62, 7); // three differences of nought
                }
                w.write(0, 2); // gainrng
            }
        } else {
            w.write(0, 1); // rematstr
        }
        w.write(0, 1); // convsnroffste
    }
    let mut out = w.finish();
    out.resize(400, 0);
    repair::fix_crcs(&mut out).expect("a whole syncframe");
    let parsed = Frame::parse(&out, &mut Noise::default(), Options::default());
    assert!(parsed.expect("a legal frame").breaches.is_empty());
    out
}

/// A damaged beginning of a legal stream loses nothing: every block count and
/// sampling frequency, at 32 kbit/s, the lowest rate of AC-3, and at half of
/// it for the half sampling frequencies, which gives frames of the same size.
/// The frames are whole words, so that some are a little below the rate.
#[test]
fn r20_p8_a_legal_stream_keeps_its_damaged_beginning() {
    let full = (0..3).flat_map(|fscod| (0..4).map(move |blocks| (blocks, fscod, 0, 32_000)));
    let half = (0..3).map(|fscod2| (3, 3, fscod2, 16_000));
    let mut formats = std::collections::BTreeSet::new();
    for (numblkscod, fscod, fscod2, bit_rate) in full.chain(half) {
        let sound = silent(numblkscod, fscod, fscod2);
        let h = header(&sound);
        let (samples, rate) = (h.samples(), h.sample_rate as usize);
        formats.insert((samples, rate));
        let bytes = bit_rate * samples / rate / 16 * 2;
        // one frame, and what is on either side of the lookahead of 2 s
        for count in [1, rate / samples, 5 * rate / samples] {
            let mut frames = vec![short(&sound, 0, bytes); count];
            frames.extend(vec![sound.clone(); 3]);
            let r = run(&frames, None);
            let what = format!("{count} of {samples} samples at {rate} Hz in {bytes} bytes");
            assert_eq!(r.end, Ok(()), "{what}");
            let lead = (count * samples) as u64;
            assert_eq!(
                with_the_lead(&r),
                (lead + 3 * samples as u64, lead),
                "{what}"
            );
            assert!(r.stats.is_clean(), "{what}: {:?}", r.stats);
        }
    }
    assert_eq!(formats.len(), 15);
}

/// A damaged frame that has no room at the beginning says nothing of the
/// sound frames behind it: a damaged dependent frame of a sound core is still
/// concealed, and the layout is 7.1 from the first group on, as long as the
/// first whole group is in the lookahead.
#[test]
fn r20_p8_a_short_beginning_leaves_the_layout_alone() {
    let tones = tones();
    for count in [1, 40, 60] {
        let mut frames = vec![short(&tones[0][0], 0, 8); count];
        frames.extend([tones[0][0].clone(), failing_its_crc(&tones[0][1])]);
        frames.extend(flatten(&tones[1..6]));
        for config in [None, choose(Some(0)), follow(None)] {
            let r = run(&frames, config);
            let what = format!("{count}, {config:?}");
            assert_eq!(r.end, Ok(()), "{what}");
            assert_eq!(r.stats.layout_follows, 0, "{what}");
            let sound = r.groups.iter().filter(|g| !g.core().crc_concealed);
            assert_eq!(sound.count(), 6, "{what}");
            for g in &r.groups {
                assert_eq!(g.layout.channels, SEVEN_ONE, "{what}: {}", g.index);
                assert!(!g.layout_changed, "{what}: {}", g.index);
            }
        }
    }
}

/// The limit ends with the first sound frame, also where that is still in the
/// lookahead and the damage behind it is longer than the lookahead.
#[test]
fn r20_p8_damage_behind_a_sound_frame_keeps_its_time() {
    let tones = tones();
    for count in [10, 65, 130, 200] {
        for lead in [0, 3] {
            let mut frames = vec![short(&tones[0][0], 0, 8); lead];
            frames.extend([tones[0][0].clone(), failing_its_crc(&tones[0][1])]);
            frames.extend(vec![short(&tones[0][0], 0, 8); count]);
            frames.extend(flatten(&tones[1..4]));
            for config in [None, follow(None)] {
                let r = run(&frames, config);
                let what = format!("{lead} before and {count} behind, {config:?}");
                let want = (count as u64 + 4) * 1536 + lead as u64 * 128;
                assert_eq!(with_the_lead(&r).0, want, "{what}");
                let dropped = lead as u64 * 1408;
                assert_eq!(r.stats.leading_silence_dropped, dropped, "{what}");
            }
        }
    }
}

/// A short damaged core behind a sound one is concealed in its place, and a
/// sound dependent frame behind it is heard; so it is at the beginning where
/// there is room.
#[test]
fn r20_p8_a_sound_dependent_behind_a_short_core_is_kept() {
    let tones = tones();
    let bad = |bytes| vec![short(&tones[0][0], 0, bytes), tones[1][1].clone()];
    for (first, at) in [(vec![tones[0].clone(), bad(8)], 1), (vec![bad(96)], 0)] {
        let frames = flatten(&[first, tones[2..5].to_vec()].concat());
        for config in [None, follow(None)] {
            let r = run(&frames, config);
            assert_eq!(r.groups.len(), at + 4);
            assert!(r.groups.iter().all(|g| g.leading_silence == 0));
            let g = &r.groups[at];
            assert!(g.core().crc_concealed);
            assert_eq!(g.layout.channels, SEVEN_ONE);
            let dependent = &g.parts[1].decoded;
            assert!(!dependent.crc_concealed);
            assert!(
                dependent
                    .pcm
                    .iter()
                    .all(|ch| ch.iter().any(|v| v.abs() > 0.01))
            );
        }
    }
}

/// The frame with `strmtyp` made independent, or the codes of its sampling
/// frequency and block count set, and its checksum left failing.
fn saying(frame: &[u8], strmtyp: u8, rates: u8) -> Vec<u8> {
    let mut out = failing_its_crc(frame);
    out[2] = out[2] & 0x3F | strmtyp << 6;
    out[4] = out[4] & 0x0F | rates << 4;
    out
}

/// What a damaged header says of the rate, the blocks and the substream does
/// not count where the sound frames say otherwise.
#[test]
fn r20_p8_the_beginning_goes_by_what_the_sound_frames_say() {
    // another sampling frequency gives no more room and no less
    let sound = &flatten(&fixture_groups("eac3-20-32000.ec3"))[..3];
    let mut other = short(&sound[0], 0, 8);
    other[4] &= 0x3F;
    assert_eq!(header(&other).sample_rate, 48_000);
    let frames = [vec![other; 100], sound.to_vec()].concat();
    assert_eq!(with_the_lead(&run(&frames, None)).1, 100 * 128);
    let sound = &flatten(&fixture_groups("eac3-20-48000.ec3"))[..3];
    let whole = short(&sound[0], 0, 256);
    let slow = saying(&whole, 0, 0b1110);
    assert_eq!(header(&slow).sample_rate, 16_000);
    // one block each: for twice the lookahead, 125 frames of the six blocks
    // the sound ones have, they are concealed each in its place, and those
    // behind that have the one block they say
    let one = saying(&whole, 0, 0b0000);
    assert_eq!(header(&one).samples(), 256);
    for (count, frame, lead) in [
        (70, slow, 70 * 1536),
        (125, one.clone(), 125 * 1536),
        (200, one, 125 * 1536 + 75 * 256),
    ] {
        let frames = [vec![frame; count], sound.to_vec()].concat();
        let r = run(&frames, None);
        assert_eq!(with_the_lead(&r), (lead + 3 * 1536, lead), "{count}");
        assert!(r.stats.is_clean(), "{count}: {:?}", r.stats);
    }
    // with no room for that, all have the time the sound frames say, and the
    // first behind twice the lookahead, here the longest, is counted once
    let of_one_block = |bytes| saying(&short(&sound[0], 0, bytes), 0, 0b0000);
    let mut frames = vec![of_one_block(80); 125];
    frames.push(of_one_block(1000));
    frames.extend(vec![of_one_block(32); 20]);
    frames.extend_from_slice(sound);
    let (asked, room) = (146 * 1536, 16 * (125 * 80 + 1000 + 20 * 32));
    let r = run(&frames, None);
    assert_eq!(with_the_lead(&r), (room + 3 * 1536, room));
    assert_eq!(r.stats.leading_silence_dropped, asked - room);
    // a dependent frame gives the core neither its time nor its bytes,
    // whether it says that it is one or not
    let tones = tones();
    for strmtyp in [0, 1] {
        let mut frames = vec![
            short(&tones[0][0], 0, 8),
            saying(&tones[0][1], strmtyp, tones[0][1][4] >> 4),
        ];
        frames.extend(flatten(&tones[1..4]));
        let r = run(&frames, None);
        assert_eq!(with_the_lead(&r), (128 + 3 * 1536, 128), "{strmtyp}");
        assert_eq!(r.stats.leading_silence_dropped, 1408, "{strmtyp}");
        assert_eq!(r.crc_failures, 2, "{strmtyp}");
    }
}

/// Any order of sound and damaged frames, independent and dependent, short
/// and whole, alone or with another programme, against the rule itself:
/// before the first sound independent frame the damaged ones have 16 samples
/// a byte at most and not more than they say, behind it each has the time it
/// says, and every sound group comes out with all its channels.
#[test]
fn r20_p8_any_damaged_stream_keeps_the_rule_of_its_beginning() {
    let tones = tones();
    let other = renumbered(&tones[0][0], 1);
    let mut state = 0x5EEE_u64;
    let mut below = |n: usize| {
        // splitmix64
        state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = state;
        z = (z ^ z >> 30).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ z >> 27).wrapping_mul(0x94D0_49BB_1331_11EB);
        ((z ^ z >> 31) % n as u64) as usize
    };
    let (mut limited, mut long) = (0, 0);
    for case in 0..48 {
        let mut frames = Vec::new();
        let mut order = Vec::new();
        // the rule: what the beginning asks for, its bytes, the positions
        // behind it, and the sound groups with their dependent frame or not
        let (mut asked, mut bytes, mut behind) = (0, 0, 0);
        let mut sound = Vec::new();
        // the positions before the first whole group with a sound core behind
        // it, which shows that the group has ended, and whether a damaged core
        // among them has no dependent frame
        let (mut before, mut bare, mut whole) = (None, false, false);
        // the other programme has its place behind every group, or is not there
        let two = below(3) == 0;
        let parts = 1 + below(7);
        for _ in 0..parts {
            let run = [1, 1, 2, 5, 30, 70][below(6)];
            let size = [8, 8, 20, 64, 96, 200, 0][below(7)];
            let kind = below(7);
            let dependent = below(3);
            order.push((kind, run, size, dependent));
            for _ in 0..if kind < 3 { 1 + run % 3 } else { run } {
                let group = &tones[sound.len() % tones.len()];
                match kind {
                    0 | 1 => {
                        frames.extend(group.clone());
                        if std::mem::replace(&mut whole, true) {
                            before.get_or_insert(asked / 1536 + behind);
                        }
                        sound.push(true);
                        behind += 1;
                    }
                    2 => {
                        frames.extend([group[0].clone(), failing_its_crc(&group[1])]);
                        if std::mem::replace(&mut whole, false) {
                            before.get_or_insert(asked / 1536 + behind);
                        }
                        sound.push(false);
                        behind += 1;
                    }
                    _ => {
                        let core = match size {
                            0 => failing_its_crc(&group[0]),
                            _ => short(&group[0], 0, size),
                        };
                        if sound.is_empty() {
                            asked += 1536;
                            bytes += core.len() as u64;
                        } else {
                            behind += 1;
                        }
                        frames.push(core);
                        bare |= dependent == 0 && before.is_none();
                        whole = false;
                        if dependent > 0 {
                            frames.push(failing_its_crc(&group[1]));
                        }
                    }
                }
                if two {
                    frames.push(match below(4) {
                        0 => short(&other, 1, 8),
                        1 if !sound.is_empty() => other.clone(),
                        _ => failing_its_crc(&other),
                    });
                }
            }
        }
        // the stream ends with groups that say what it is
        for group in &tones[..2] {
            frames.extend(group.clone());
            if two {
                frames.push(other.clone());
            }
            if std::mem::replace(&mut whole, true) {
                before.get_or_insert(asked / 1536 + behind);
            }
            sound.push(true);
            behind += 1;
        }
        let lead = asked.min(16 * bytes);
        limited += u32::from(lead < asked);
        long += u32::from(asked > 2 * 48_000);
        for config in [follow(Some(0)), choose(Some(0))] {
            let r = run(&frames, config);
            let what = format!(
                "case {case}, {:?}, {two}, {order:?}",
                config.map(|c| c.layout)
            );
            assert_eq!(r.end, Ok(()), "{what}");
            assert_eq!(with_the_lead(&r), (lead + behind * 1536, lead), "{what}");
            assert_eq!(r.stats.leading_silence_dropped, asked - lead, "{what}");
            assert_eq!(r.stats.orphan_dependents, 0, "{what}");
            let got: Vec<_> = r
                .groups
                .iter()
                .filter(|g| !g.core().crc_concealed)
                .collect();
            assert_eq!(got.len(), sound.len(), "{what}");
            // The lookahead is 62 positions. A concealed core alone is a 5.1
            // group, and another programme that is damaged all through hides
            // the layout of both.
            let known = !two && !bare && before.is_some_and(|n| n < 62);
            for (g, whole) in got.iter().zip(&sound) {
                if known || *whole && config == follow(Some(0)) {
                    assert_eq!(g.layout.channels, SEVEN_ONE, "{what}: {}", g.index);
                }
            }
        }
    }
    assert!(limited > 9 && long > 4, "{limited} limited, {long} long");
}
