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

use oadec_eac3::program::{LayoutPolicy, ProgramConfig};
use oadec_eac3::{
    ChannelLoc, Decoder, Eac3Error, FrameHeader, OnCrcError, Options, ProgramDecoder, ProgramFrame,
    ProgramStats, StreamType, Syntax, repair,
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
    end: Result<(), Eac3Error>,
}

/// The frames through a programme decoder: made with `new` for `None`, with
/// `with_config` otherwise.
fn run(frames: &[Vec<u8>], config: Option<ProgramConfig>) -> Run {
    run_with(Options::default(), frames, config)
}

fn run_with(opts: Options, frames: &[Vec<u8>], config: Option<ProgramConfig>) -> Run {
    let dec = match config {
        None => ProgramDecoder::new(opts),
        Some(c) => ProgramDecoder::with_config(opts, c),
    };
    drive(dec, frames)
}

fn drive(mut dec: ProgramDecoder, frames: &[Vec<u8>]) -> Run {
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
/// `undecoded_crc_failures`, `silence_left_out` and `first_error_beside_changes`
/// existed: the pinned digests were recorded then. Each count is taken out only
/// when it counted nothing, as it must have for every pinned decode, so a pass
/// that counted there would not match; the text is the first problem itself
/// where no group is of other channels and no substream stalled.
fn pinned_stats_text(stats: &ProgramStats) -> String {
    let beside = &stats.first_error_beside_changes;
    if stats.layout_changes == 0 && stats.stalled_substreams == 0 {
        assert_eq!(beside, &stats.first_error);
    }
    format!("{stats:?}")
        .replacen(
            &format!(", first_error_beside_changes: {beside:?} }}"),
            " }",
            1,
        )
        .replacen(", layout_follows: 0,", ",", 1)
        .replacen(", undecoded_crc_failures: {},", ",", 1)
        .replacen(", silence_left_out: 0,", ",", 1)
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

/// Eight bytes that begin as `frame` does and say that this is all of them,
/// with a checksum that fails.
fn eight_bytes_of(frame: &[u8]) -> Vec<u8> {
    let mut short = frame[..6].to_vec();
    short[2] &= !7;
    short[3] = 3;
    short.extend([0, 0]);
    let h = header(&short);
    assert!(!oadec_eac3::frame::crc_ok(&short, &h));
    short
}

fn limited(frames: &[Vec<u8>], config: ProgramConfig, core_only: bool) -> Run {
    let allowance = oadec_eac3::SilenceAllowance::new(core_only);
    let dec = ProgramDecoder::with_config(Options::default(), config);
    drive(dec.with_silence_allowance(Some(allowance)), frames)
}

/// Every group the limit of the silence keeps is, in its place among the
/// ones left out, what it is without it; the last ones, sound, are all there.
#[test]
fn r21_p1_the_groups_kept_are_what_they_are_without_a_limit() {
    let sound = tones();
    let short = vec![eight_bytes_of(&sound[0][0])];
    // the core alone damaged, both frames, and both again behind sound ones
    let mut all = sound[..3].to_vec();
    all.extend(std::iter::repeat_n(short.clone(), 400));
    all.extend(sound[3..5].iter().cloned());
    all.push(vec![short[0].clone(), sound[5][1].clone()]);
    all.push(vec![short[0].clone(), failing_its_crc(&sound[6][1])]);
    all.push(vec![short[0].clone(), failing_its_crc(&sound[7][1])]);
    // and the dependent one gone behind its first damaged frame
    all.push(vec![short[0].clone(), sound[8][1].clone()]);
    all.push(vec![short[0].clone(), failing_its_crc(&sound[9][1])]);
    all.push(short.clone());
    all.extend(sound[8..12].iter().cloned());
    let frames = flatten(&all);
    for layout in [LayoutPolicy::Fixed, LayoutPolicy::Follow] {
        let config = ProgramConfig {
            layout,
            ..ProgramConfig::default()
        };
        let whole = run(&frames, Some(config));
        let r = limited(&frames, config, false);
        assert_eq!(whole.groups.len(), all.len());
        let mut left_out = 0;
        let mut kept = Vec::new();
        for (n, got) in r.groups.iter().enumerate() {
            assert_eq!(got.index, n as u64);
            left_out += got.groups_left_out;
            let want = &whole.groups[n + left_out as usize];
            assert_eq!(got.silence_left_out, got.groups_left_out * 1536);
            assert_eq!(got.layout.channels, want.layout.channels, "group {n}");
            for ch in 0..want.channels() {
                assert!(got.channel(ch) == want.channel(ch), "group {n}, {ch}");
            }
            kept.push(n + left_out as usize);
        }
        assert_eq!(r.stats.silence_left_out, left_out * 1536);
        // 4.002 seconds and 128 samples for each frame of eight bytes
        let silent = kept.iter().filter(|n| (3..403).contains(*n)).count();
        assert_eq!(silent as u64, (192_096 + 400 * 128) / 1536, "{layout:?}");
        // the first damaged frame of the dependent substream has the end of
        // its sound, the ones after it have nothing
        assert_eq!(
            kept[kept.len() - 10..],
            [403, 404, 405, 406, 408, 409, 411, 412, 413, 414],
            "{layout:?}"
        );
        let peak = |g: &ProgramFrame| {
            let samples = (0..g.channels()).flat_map(|ch| g.channel(ch));
            samples.fold(0f32, |peak, s| peak.max(s.abs()))
        };
        for (n, sound) in [(406, true), (407, false), (409, true), (410, false)] {
            assert_eq!(
                peak(&whole.groups[n]) > 0.01,
                sound,
                "{layout:?}, group {n}"
            );
        }
    }
}

/// A damaged frame at the beginning gives samples for its bytes once, also
/// where the frames behind the first four seconds could be those of two
/// programmes: the cores there only count samples.
#[test]
fn r21_p1_a_damaged_beginning_gives_its_bytes_to_one_programme() {
    let sound = tones();
    let core = &sound[0][0];
    let (one, two) = (renumbered(core, 1), renumbered(core, 2));
    let short = eight_bytes_of(core);
    let mut third = eight_bytes_of(core);
    third[2] |= 3 << 3;
    let mut frames = vec![one.clone()];
    for n in 0..4 {
        frames.extend(std::iter::repeat_n(short.clone(), 50));
        frames.extend([third.clone(), two.clone(), two.clone()]);
        if n < 3 {
            frames.push(one.clone());
        }
    }
    frames.extend([core.clone(), sound[1][0].clone()]);
    let mut silent = 0;
    for programme in 0..3 {
        let config = choose(Some(programme)).unwrap();
        let r = limited(&frames, config, false);
        let of_groups: u64 = r.groups.iter().map(|g| g.leading_silence).sum();
        let concealed = r.groups.iter().filter(|g| g.core().concealed).count();
        let samples = of_groups + concealed as u64 * 1536;
        silent += samples.saturating_sub(192_096);
    }
    let damaged = 4 * 50 * 8 + 4 * 8;
    assert!(
        silent <= damaged * 16,
        "{silent} samples for {damaged} bytes"
    );
    let r = limited(&frames, choose(Some(0)).unwrap(), false);
    let silence: u64 = r
        .groups
        .iter()
        .map(|g| g.leading_silence + g.samples() as u64)
        .sum();
    assert_eq!((silence, r.stats.silence_left_out), (220_768, 89_504));
}

/// One block of digital silence, mono, in 24 bytes.
fn one_block() -> Vec<u8> {
    let block = vec![
        0x0b, 0x77, 0x00, 0x0b, 0x02, 0x86, 0xc0, 0x00, 0x60, 0x00, 0x03, 0xdf, 0x3e, 0x7c, 0xf9,
        0xf3, 0xe0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x5a, 0xdf,
    ];
    assert!(oadec_eac3::frame::crc_ok(&block, &header(&block)));
    block
}

/// The same where the first programme has frames of one block: the seconds of
/// the damaged ones before the first layout are then up in one programme and
/// not in the other, and the two no longer give a frame the same place.
#[test]
fn r21_p1_a_late_frame_gives_its_bytes_to_one_programme() {
    let block = one_block();
    let second = renumbered(&tones()[0][0], 1);
    let long = eight_bytes_of(&second);
    let mut unlike = long.clone();
    unlike[4] &= !0x30;
    let mut frames = Vec::new();
    for _ in 0..370 {
        frames.extend([block.clone(), long.clone(), unlike.clone()]);
    }
    for _ in 0..3 {
        frames.extend([block.clone(), second.clone()]);
    }
    frames.extend(std::iter::repeat_n(eight_bytes_of(&block), 2000));
    let damaged = (370 * 2 + 2000) * 8;
    let silent: u64 = (0..2)
        .map(|programme| {
            let r = limited(&frames, choose(Some(programme)).unwrap(), false);
            assert!(r.stats.silence_left_out > 0, "programme {programme}");
            let concealed = r.groups.iter().filter(|g| g.core().concealed);
            let silent = concealed.map(|g| g.samples() as u64).sum::<u64>();
            let leading: u64 = r.groups.iter().map(|g| g.leading_silence).sum();
            (silent + leading).saturating_sub(192_096)
        })
        .sum();
    assert!(
        silent <= damaged * 16,
        "{silent} samples for {damaged} bytes"
    );
}

const RATES: [u32; 6] = [48_000, 44_100, 32_000, 24_000, 22_050, 16_000];

/// `frame`, of six blocks at one of the first three rates, saying that it is
/// at `rate`, with its checksum put right.
fn at_rate(frame: &[u8], rate: u32) -> Vec<u8> {
    let mut out = frame.to_vec();
    let code = RATES.iter().position(|&r| r == rate).expect("a rate") as u8;
    // the second code of a low rate has the place of the number of blocks
    let codes = if code < 3 {
        code << 6 | 0x30
    } else {
        0xc0 | (code - 3) << 4
    };
    out[4] = out[4] & 0x0f | codes;
    repair::fix_crcs(&mut out).expect("a whole syncframe");
    let h = header(&out);
    assert_eq!((h.sample_rate, h.blocks), (rate, 6));
    out
}

/// A frame at `rate` that decodes: of a stereo fixture, which another rate
/// gives other bits, so that not every frame does.
fn sound_at(rate: u32) -> Vec<u8> {
    let decodes = |frame: &Vec<u8>| Decoder::default().decode(frame).is_ok();
    ["48000", "44100", "32000"]
        .iter()
        .flat_map(|name| frames(&fixture(&format!("eac3-20-{name}.ec3"))))
        .map(|frame| at_rate(&frame, rate))
        .find(decodes)
        .expect("one that decodes")
}

/// Eight bytes that say they are at `rate`, whose checksum holds if `holds`.
/// There is no audio to decode in them either way.
fn eight_bytes_at(frame: &[u8], rate: u32, holds: bool) -> Vec<u8> {
    let mut short = at_rate(&eight_bytes_of(frame), rate);
    if !holds {
        short[7] ^= 1;
    }
    assert_eq!(oadec_eac3::frame::crc_ok(&short, &header(&short)), holds);
    short
}

fn limited_at(frames: &[Vec<u8>], on_crc_error: OnCrcError) -> Run {
    let allowance = oadec_eac3::SilenceAllowance::new(false);
    let dec = ProgramDecoder::new(Options::default()).with_crc_policy(on_crc_error);
    drive(dec.with_silence_allowance(Some(allowance)), frames)
}

/// The samples in 4.002 seconds at `rate`.
fn seconds(rate: u32) -> u64 {
    u64::from(rate) * 4002 / 1000
}

/// The 4.002 seconds are of the output, whose rate the first group gives it:
/// what a damaged frame says of its own changes nothing.
#[test]
fn r21_p1_the_limit_is_a_duration_of_the_output() {
    let sound = frames(&fixture("eac3-20-48000.ec3"));
    for output in RATES {
        let own = sound_at(output);
        for says in RATES {
            for (holds, policy) in [(true, OnCrcError::Conceal), (false, OnCrcError::Decode)] {
                let short = eight_bytes_at(&sound[0], says, holds);
                for damaged in [40, 200] {
                    let mut frames = vec![own.clone(); 2];
                    frames.extend(std::iter::repeat_n(short.clone(), damaged));
                    frames.extend([own.clone(), own.clone()]);
                    let r = limited_at(&frames, policy);
                    let silent = r.groups.iter().filter(|g| g.core().concealed).count();
                    let room = (seconds(output) + damaged as u64 * 128) / 1536;
                    assert_eq!(
                        silent as u64,
                        room.min(damaged as u64),
                        "{damaged} frames of {says} Hz at {output} Hz, {policy:?}"
                    );
                    assert_eq!(r.groups.len(), silent + 4);
                }
            }
        }
    }
}

/// What is wrong with the frames of a group left out is counted as in one that
/// is delivered.
#[test]
fn r21_p1_a_group_left_out_counts_its_faults() {
    let sound = tones();
    let short = eight_bytes_of(&sound[0][0]);
    let mut all = sound[..2].to_vec();
    all.extend(std::iter::repeat_n(vec![short.clone()], 300));
    // four channels, and a map of one
    let unlike = |n: usize| vec![short.clone(), mapped(&sound[n][1], 0x0080)];
    all.extend((2..7).map(unlike));
    all.push(sound[8].clone());
    let frames = flatten(&all);
    let whole = run(&frames, choose(None)).stats;
    let limited = limited(&frames, choose(None).unwrap(), false).stats;
    assert!(limited.silence_left_out > 0);
    assert_eq!(whole.location_errors, 5);
    assert_eq!(limited.location_errors, 5);
    assert_eq!(limited.dependent_dropped, whole.dependent_dropped);
    assert_eq!(limited.first_error, whole.first_error);
}

/// The first group of a programme is delivered though the silence before it
/// has used the allowance: the output begins with it, and has its rate. A
/// decoder that goes on with the allowance has no such group.
#[test]
fn r21_p1_the_first_group_is_delivered_and_gives_the_rate() {
    let sound = frames(&fixture("eac3-20-48000.ec3"));
    for output in RATES {
        for says in RATES {
            let mut frames = vec![eight_bytes_at(&sound[0], says, false); 300];
            // has no audio, and is where the programme begins
            frames.push(eight_bytes_at(&sound[0], output, true));
            frames.extend([eight_bytes_at(&sound[0], says, true), sound_at(output)]);
            let r = limited_at(&frames, OnCrcError::Conceal);
            let what = format!("{says} Hz at {output} Hz");
            let [first, last] = &r.groups[..] else {
                panic!("{what}: {} groups", r.groups.len())
            };
            assert!(first.core().concealed && !last.core().concealed, "{what}");
            assert_eq!(first.core().header.sample_rate, output, "{what}");
            let room = seconds(output) + 300 * 128;
            assert_eq!(first.leading_silence, room, "{what}");
            assert_eq!(first.silence_left_out, 300 * 1536 - room, "{what}");
            assert_eq!(last.groups_left_out, 1, "{what}");
        }
    }
    let short = eight_bytes_at(&sound[0], 48_000, true);
    let mut left = Some(oadec_eac3::SilenceAllowance::new(false));
    // 4.002 seconds and what the bytes give, and then what the bytes give
    for want in [142, 17] {
        let mut dec = ProgramDecoder::new(Options::default()).with_silence_allowance(left);
        for _ in 0..205 {
            dec.push(&short, &header(&short)).expect("a push");
        }
        dec.finish().expect("an end");
        assert_eq!(std::iter::from_fn(|| dec.pop()).count(), want);
        left = dec.silence_allowance();
    }
}

/// Silence before a group that is left out has been taken from the allowance:
/// it is delivered before the next group, whole, and is not taken again.
#[test]
fn r21_p1_silence_is_taken_from_the_allowance_once() {
    let sound = frames(&fixture("eac3-20-48000.ec3"));
    let short = eight_bytes_of(&sound[0]);
    // a damaged frame of another programme: which one the next damaged frames
    // are of is not known, and they are silence before the next group
    let other = eight_bytes_of(&renumbered(&sound[0], 1));
    // another layout, whose checksum holds: a group without audio
    let mut mono = short.clone();
    mono[4] = mono[4] & !0x0f | 1 << 1;
    repair::fix_crcs(&mut mono).expect("a whole syncframe");
    for damaged in [136, 300] {
        let mut frames = vec![sound[0].clone(), other.clone()];
        frames.extend([sound[1].clone(), other.clone()]);
        frames.extend(std::iter::repeat_n(short.clone(), damaged));
        frames.extend([mono.clone(), sound[2].clone(), sound[3].clone()]);
        let r = limited(&frames, choose(None).unwrap(), false);
        let damaged = damaged as u64;
        let room = (192_096 + damaged * 128).min(damaged * 1536);
        assert_eq!(r.groups.len(), 4);
        assert_eq!(r.groups[2].leading_silence, room, "{damaged} frames");
        assert_eq!(r.groups[2].groups_left_out, 1);
        let all = (damaged + 1) * 1536;
        assert_eq!(r.stats.silence_left_out, all - room, "{damaged} frames");
    }
}

/// What comes after a group left out is what it is without the limit, to its
/// channels: those the programme keeps are of the first group whose channels
/// are known, also where that one is left out.
#[test]
fn r21_p1_a_group_left_out_says_the_channels_it_would() {
    let sound = frames(&fixture("eac3-20-48000.ec3"));
    let short = eight_bytes_of(&sound[0]);
    let mut mono = short.clone();
    mono[4] = mono[4] & !0x0f | 1 << 1;
    repair::fix_crcs(&mut mono).expect("a whole syncframe");
    // damaged, and of a substream that is not known: the channels of the first
    // group are not either
    let dependent = eight_bytes_of(&tones()[0][1]);
    for unknown in [false, true] {
        let mut frames = vec![sound[0].clone(), dependent.clone()];
        frames.extend(std::iter::repeat_n(short.clone(), 300));
        frames.push(mono.clone());
        // nor are those of the one left out, with such a frame of its own
        frames.extend(unknown.then(|| dependent.clone()));
        frames.extend([sound[1].clone(), sound[2].clone()]);
        let limited = limited(&frames, choose(None).unwrap(), false);
        let whole = run(&frames, choose(None));
        assert_eq!((limited.groups.len(), whole.groups.len()), (3, 4));
        assert_eq!(limited.groups[1].groups_left_out, 1);
        for (kept, all) in limited.groups[1..].iter().zip(&whole.groups[2..]) {
            assert_eq!(kept.layout.channels, all.layout.channels, "{unknown}");
            for ch in 0..all.channels() {
                assert_eq!(kept.channel(ch), all.channel(ch), "channel {ch}");
            }
        }
    }
}

/// The groups of `r` that are kept for their audio have some, or are as many
/// as the silence has room for.
fn silent_groups(r: &Run) -> usize {
    let silent =
        |g: &&ProgramFrame| (0..g.channels()).all(|ch| g.channel(ch).iter().all(|&s| s == 0.0));
    r.groups.iter().filter(silent).count()
}

/// A dependent substream that comes back damaged has no sound of before it
/// left: its decoder is a new one, or begins again, and its frame keeps no
/// group.
#[test]
fn r21_p1_a_substream_that_begins_again_has_no_sound_to_end() {
    let sound = tones();
    let short = eight_bytes_of(&sound[0][0]);
    let back = vec![short.clone(), eight_bytes_of(&sound[0][1])];
    let gone = |n: usize| vec![sound[n][0].clone()];
    let room = |damaged: u64| ((192_096 + damaged * 128) / 1536) as usize;
    // it has left the programme
    let mut left = sound[..2].to_vec();
    left.push(gone(2));
    // or it does not decode, and its decoder forgets what it had
    let mut failed = sound[..2].to_vec();
    failed.push(vec![sound[2][0].clone(), undecodable(&sound[2][1])]);
    for (what, start) in [("left", left), ("failed", failed)] {
        for layout in [LayoutPolicy::Fixed, LayoutPolicy::Follow] {
            let mut all = start.clone();
            all.extend(std::iter::repeat_n(vec![short.clone()], 300));
            all.push(gone(3));
            all.extend([vec![short.clone()], vec![short.clone()], back.clone()]);
            all.extend([gone(4), gone(5)]);
            let config = ProgramConfig {
                layout,
                ..ProgramConfig::default()
            };
            let r = limited(&flatten(&all), config, false);
            if what == "left" && layout == LayoutPolicy::Fixed {
                // the decoder has gone on, and still has the end of its sound
                assert!(silent_groups(&r) <= room(303), "{what}");
                continue;
            }
            // one of the damaged groups has the end of the first sound
            assert_eq!(silent_groups(&r), room(303) - 1, "{what}, {layout:?}");
            assert!(
                r.groups.iter().rev().take(4).all(|g| g.parts.len() == 1),
                "{what}"
            );
        }
    }
}

/// A damaged frame of another layout than the sound one before it has nothing
/// of its sound, and keeps no group.
#[test]
fn r21_p1_another_layout_has_no_sound_to_end() {
    let sound = tones();
    let own = vec![sound[0][0].clone()];
    for (acmod, kept) in [(7, 1), (2, 0)] {
        // decodes to nothing, and its checksum holds: its header is believed
        let mut short = eight_bytes_of(&own[0]);
        short[4] = short[4] & !0x0f | acmod << 1 | 1;
        repair::fix_crcs(&mut short).expect("a whole syncframe");
        let mut all = vec![own.clone()];
        // 153 of them are kept, and there is room for no other
        all.extend(std::iter::repeat_n(vec![short.clone()], 336));
        all.push(own.clone());
        all.extend([vec![short.clone()], own.clone()]);
        let r = limited(&flatten(&all), follow(None).unwrap(), false);
        let silent = r.groups.iter().filter(|g| g.core().concealed).count();
        let room = (192_096 + 337 * 128) / 1536;
        assert_eq!(silent, room + kept, "acmod {acmod}");
    }
}

/// A caller may give the frame and what comes after it: the bytes of the frame
/// count, and no others.
#[test]
fn r21_p1_bytes_behind_a_frame_give_nothing() {
    let sound = tones();
    let short = eight_bytes_of(&sound[0][0]).repeat(300);
    let own = |n: usize| sound[n][0].clone();
    // the last damaged one is the end of a sound, which is asked of the samples
    let end = [own(1), own(2), short[..8].to_vec(), own(3)].concat();
    for start in [vec![], vec![own(0)]] {
        let bytes = [start.concat(), short.clone(), end.clone()].concat();
        let given = |whole: bool, samples: bool| {
            let options = Options {
                samples,
                ..Options::default()
            };
            let allowance = oadec_eac3::SilenceAllowance::new(false);
            let mut dec = ProgramDecoder::new(options).with_silence_allowance(Some(allowance));
            let mut at = 0;
            while at < bytes.len() {
                let h = header(&bytes[at..]);
                let end = at + h.frame_bytes;
                let end = if whole { bytes.len() } else { end };
                dec.push(&bytes[at..end], &h).expect("a push");
                at += h.frame_bytes;
            }
            dec.finish().expect("an end");
            while dec.pop().is_some() {}
            (dec.stats().groups, dec.stats().silence_left_out)
        };
        let alone = given(false, true);
        assert!(alone.1 > 0);
        for (whole, samples) in [(true, true), (false, false), (true, false)] {
            let what = format!("{} sound frames before, {samples}", start.len());
            assert_eq!(given(whole, samples), alone, "{what}");
        }
    }
}

/// What the limit costs where the core is small. 96 bytes pay for one group
/// that has the end of a sound in it: where the core has used that, the end of
/// the dependent substream's sound is left out.
#[test]
fn r21_p1_a_small_core_pays_for_one_end_of_a_sound() {
    let sound = tones();
    // six blocks of digital silence, stereo
    let mut small = vec![0; 96];
    small[..28].copy_from_slice(&[
        0x0b, 0x77, 0x00, 0x2f, 0x34, 0x86, 0xc2, 0x00, 0x00, 0xf0, 0, 0, 0, 0, 0, 0, 0x01, 0xef,
        0x9f, 0x3e, 0x7c, 0xf9, 0xf1, 0xef, 0x9f, 0x3e, 0x7c, 0xf9,
    ]);
    small[28] = 0xf0;
    repair::fix_crcs(&mut small).expect("a whole syncframe");
    assert!(Decoder::default().decode(&small).is_ok());
    let short = eight_bytes_of(&small);
    let pair = |core: &[u8], n: usize| vec![core.to_vec(), sound[n][1].clone()];
    let mut all = vec![pair(&small, 0), pair(&small, 1)];
    all.extend(std::iter::repeat_n(vec![short.clone()], 200));
    all.push(pair(&small, 0));
    all.extend([vec![short.clone()], pair(&short, 2)]);
    all.push(vec![short.clone(), failing_its_crc(&sound[3][1])]);
    all.extend([pair(&small, 4), pair(&small, 5)]);
    let frames = flatten(&all);
    let whole = run(&frames, choose(None));
    let r = limited(&frames, choose(None).unwrap(), false);
    // the last damaged group has sound, and is not there
    let lost = &whole.groups[205];
    let has_sound = (0..lost.channels()).any(|ch| lost.channel(ch).iter().any(|s| s.abs() > 0.1));
    assert!(lost.core().concealed && has_sound);
    let last = &r.groups[r.groups.len() - 2..];
    assert_eq!(last[0].offset, whole.groups[206].offset);
    assert_eq!(last[0].groups_left_out, 1);
}

/// How many groups each frame lets go.
fn let_go(mut dec: ProgramDecoder, frames: &[Vec<u8>]) -> Vec<usize> {
    let of = |frame: &Vec<u8>| {
        dec.push(frame, &header(frame)).expect("a push");
        std::iter::from_fn(|| dec.pop()).count()
    };
    frames.iter().map(of).collect()
}

/// The groups of a decode, without their samples.
fn places(r: &Run) -> Vec<(u64, u64, u64, u64, usize)> {
    let place = |g: &ProgramFrame| {
        let silence = (g.leading_silence, g.silence_left_out);
        (g.index, g.offset, silence.0, silence.1, g.parts.len())
    };
    r.groups.iter().map(place).collect()
}

/// A decoder that makes no samples makes them from the first damage on that
/// takes from the allowance, and leaves out what one that makes all of them
/// does: the end of a sound is one in both, or in neither. The groups come out
/// in the same calls.
#[test]
fn r21_p1_a_decoder_without_samples_leaves_the_same_out() {
    let without = Options {
        samples: false,
        ..Options::default()
    };
    let limit = Some(oadec_eac3::SilenceAllowance::new(false));
    let has_samples = |g: &ProgramFrame| -> Vec<bool> {
        let channels = g.parts.iter().flat_map(|part| &part.decoded.pcm);
        channels.map(|channel| !channel.is_empty()).collect()
    };
    for name in ["eac3-71-tones.ec3", "eac3-71-coupled.ec3"] {
        let sound = fixture_groups(name);
        let core = &sound[0][0];
        let short = eight_bytes_of(core);
        let mut holds = short.clone();
        repair::fix_crcs(&mut holds).expect("a whole syncframe");
        let many = |frame: &[u8]| vec![vec![frame.to_vec()]; 200];
        let end = |damaged: &[u8]| {
            // the end of a sound where the allowance is used up
            let groups = [&sound[4..6], &[vec![damaged.to_vec()]], &sound[6..8]];
            groups.concat()
        };
        // damaged frames of no known programme, and a sound before them
        let mut unknown = short.clone();
        unknown[2] |= 1 << 3;
        let unknown = [&sound[..2], &[vec![unknown]], &many(&short)[..]].concat();
        // half of what pays for the frame
        let mut longer = [&short[..], &[0; 40]].concat();
        longer[3] = 23;
        assert_eq!(header(&longer).frame_bytes, 48);
        // of one block, as the damaged frames behind them then are: more than
        // one of them waits for the samples behind it
        let blocks = vec![vec![one_block()]; 8];
        for (what, before, all) in [
            (
                "withheld",
                2,
                [&sound[..2], &many(&short), &end(&short)].concat(),
            ),
            (
                "failed",
                2,
                [&sound[..2], &many(&holds), &end(&holds)].concat(),
            ),
            (
                "half",
                2,
                [&sound[..2], &many(&longer), &many(&longer), &end(&longer)].concat(),
            ),
            (
                "blocks",
                8,
                [&blocks[..], &vec![vec![short.clone()]; 1600], &end(&short)].concat(),
            ),
            ("first", 0, [many(&short), end(&short)].concat()),
            (
                "unknown",
                2,
                [&unknown[..], &[vec![holds.clone()]], &end(&short)].concat(),
            ),
        ] {
            for layout in [LayoutPolicy::Fixed, LayoutPolicy::Follow] {
                let what = format!("{name}, {what}, {layout:?}");
                let config = ProgramConfig {
                    layout,
                    ..ProgramConfig::default()
                };
                let decode = |opts| {
                    let dec = ProgramDecoder::with_config(opts, config);
                    drive(dec.with_silence_allowance(limit), &flatten(&all))
                };
                let calls = |opts| {
                    let dec = ProgramDecoder::with_config(opts, config);
                    let_go(dec.with_silence_allowance(limit), &flatten(&all))
                };
                assert_eq!(calls(without), calls(Options::default()), "{what}");
                let (want, got) = (decode(Options::default()), decode(without));
                assert!(want.stats.silence_left_out > 0, "{what}");
                assert_eq!(places(&got), places(&want), "{what}");
                assert_eq!(got.stats.silence_left_out, want.stats.silence_left_out);
                for (n, g) in got.groups.iter().enumerate() {
                    let has = has_samples(g);
                    assert!(has.iter().all(|&has| has == (n >= before)), "{what}, {n}");
                }
            }
        }
    }

    // where nothing is taken from the 4.002 seconds, or nothing is limited,
    // there are none; a decoder that goes on with less has them at once
    let mut sound = scene();
    sound.truncate(8);
    let mut damaged = sound.clone();
    damaged[3] = vec![failing_its_crc(&sound[3][0])];
    let short = eight_bytes_of(&sound[0][0]);
    let mut silent = sound.clone();
    silent.insert(4, vec![short.clone()]);
    let mut used = ProgramDecoder::new(without).with_silence_allowance(limit);
    for frame in [&sound[0][0], &short] {
        used.push(frame, &header(frame)).expect("a push");
    }
    used.finish().expect("an end");
    while used.pop().is_some() {}
    for (what, groups, allowance, want) in [
        ("sound", &sound, limit, false),
        ("paid for", &damaged, limit, false),
        ("no limit", &silent, None, false),
        ("used", &sound, used.silence_allowance(), true),
    ] {
        let dec = ProgramDecoder::new(without).with_silence_allowance(allowance);
        let r = drive(dec, &flatten(groups));
        assert_eq!(r.groups.len(), groups.len(), "{what}");
        let has = |g| has_samples(g).iter().all(|&has| has == want);
        assert!(r.groups.iter().all(has), "{what}");
    }
}

/// What the limit costs where a stream of two programmes begins damaged. A
/// frame behind the first four seconds that either could count gives nothing
/// for its bytes, here 1792 each, though only one does count it.
#[test]
fn r21_p1_a_long_damaged_beginning_of_two_programmes_is_cut() {
    let block = one_block();
    let second = renumbered(&scene()[0][0], 1);
    let mut frames = Vec::new();
    for n in 0..373 {
        let damaged = match n {
            0..125 => eight_bytes_of(&second),
            125..370 => failing_its_crc(&second),
            _ => second.clone(),
        };
        frames.extend([block.clone(), damaged]);
    }
    let left_out = [0, 1].map(|programme| {
        let r = limited(&frames, choose(Some(programme)).unwrap(), false);
        r.stats.silence_left_out
    });
    assert_eq!(left_out, [0, 360_224]);
}

/// A dependent frame whose checksum fails, in a programme that had none: what
/// it is is not known, and the group says that it was there. Its sound is that
/// of the group without it.
#[test]
fn r22_p6_a_dependent_frame_of_no_known_substream_is_told() {
    let mut groups = tones();
    for group in &mut groups[..4] {
        group.truncate(1);
    }
    let without = run(&flatten(&groups), follow(None));
    let damaged = failing_its_crc(&tones()[3][1]);
    groups[3].push(damaged.clone());
    // and one too many in a group whose own is whole
    groups[8].push(damaged);
    let r = run(&flatten(&groups), follow(None));
    assert_eq!(r.groups.len(), without.groups.len());
    for (n, (got, want)) in r.groups.iter().zip(&without.groups).enumerate() {
        let told = (got.undecoded_dependents, got.undecoded_carrier_crc);
        let (count, carrier) = (u32::from(n == 3 || n == 8), (n == 3).then_some(false));
        assert_eq!(told, (count, carrier), "group {n}");
        assert!(!got.unresolved_crc, "group {n}");
        assert_eq!(got.layout.channels, want.layout.channels, "group {n}");
        for ch in 0..want.channels() {
            assert!(got.channel(ch) == want.channel(ch), "group {n}, {ch}");
        }
    }
}

/// What a dependent substream delivered before its last group is what the
/// groups before it say, though it has left by the time that group comes out:
/// the channels go over to it and back as where the substream stays.
#[test]
fn r22_p6_the_last_group_of_a_substream_that_leaves_is_what_it_was() {
    let last = 20;
    for bad in [vec![last - 1], vec![last], vec![last - 1, last]] {
        let mut stream = with_dependent_where(&present_in(std::slice::from_ref(&(0..last + 1))));
        for &n in &bad {
            stream[n][1] = failing_its_crc(&stream[n][1]);
        }
        let stream = flatten(&stream);
        let want = run(&stream, None);
        let got = run(&stream, follow(None));
        let (want, got) = (&want.groups[..=last], &got.groups[..=last]);
        assert!(got.iter().all(|g| g.channels() == 8));
        assert_same(got, want, &format!("damaged: {bad:?}"));
    }
    // and is forgotten when it comes back
    let stream = with_dependent_where(&present_in(&[0..last + 1, last + 5..40]));
    let mut bad = stream.clone();
    bad[last][1] = failing_its_crc(&bad[last][1]);
    let [want, got] = [stream, bad].map(|stream| run(&flatten(&stream), follow(None)).groups);
    assert_same(&got[last + 5..], &want[last + 5..], "back");
}

/// `frame` cut to eight bytes that say they are of one channel: nothing in
/// them decodes, and their checksum holds if `holds`.
fn silent_mono(frame: &[u8], holds: bool) -> Vec<u8> {
    let mut mono = eight_bytes_of(frame);
    mono[4] = mono[4] & !0x0f | 1 << 1;
    repair::fix_crcs(&mut mono).expect("a whole syncframe");
    if !holds {
        mono[7] ^= 1;
    }
    assert_eq!(header(&mono).nchans(), 1);
    mono
}

/// A group of other channels is counted where it is left out as where it is
/// delivered: `verify` leaves nothing out, and says what `decode` says. The
/// same channels in another order are no change, left out or not.
#[test]
fn r22_p6_a_group_left_out_counts_its_change_of_layout() {
    let silence = |clean: &[Vec<u8>], at: usize, silent: Vec<Vec<u8>>| {
        let (before, after) = clean.split_at(at);
        let silent: Vec<_> = (0..300).flat_map(|_| silent.clone()).collect();
        [before, &silent, after].concat()
    };
    let clean = flatten(&scene());
    let other = silence(&clean, 2, vec![silent_mono(&clean[0], true)]);
    // the third and the fourth group say the order the damaged ones have
    let swapped = twelve_channels(2..40);
    let [core, first, second] = [9, 10, 11].map(|n: usize| &swapped[n]);
    let silent = vec![
        eight_bytes_of(core),
        failing_its_crc(first),
        failing_its_crc(second),
    ];
    let swapped = silence(&swapped, 12, silent);
    for (frames, changes) in [(other, 300), (swapped, 0)] {
        let whole = run(&frames, None).stats;
        let limited = limited(&frames, ProgramConfig::default(), false).stats;
        assert!(limited.silence_left_out > 0);
        assert_eq!(
            (whole.layout_changes, limited.layout_changes),
            (changes, changes)
        );
        assert_eq!(whole.first_error, limited.first_error);
    }
    // where each has its own, one left out has too, whatever was before it
    let mut whole_core = eight_bytes_of(&clean[0]);
    repair::fix_crcs(&mut whole_core).expect("a whole syncframe");
    let both = silence(&clean, 2, vec![silent_mono(&clean[0], true), whole_core]);
    let own = ProgramConfig {
        layout: LayoutPolicy::Follow,
        ..ProgramConfig::default()
    };
    let own = limited(&both, own, false).stats;
    assert!(own.silence_left_out > 0);
    assert_eq!(own.layout_changes, 0);
}
