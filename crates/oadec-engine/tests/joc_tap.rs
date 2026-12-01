//! The read-only tap on the JOC object path (`eac3_objects::joc_pcm_tapped`).
//!
//! Two promises, both on the configuration 4 fixture as its encoder wrote it,
//! so that the quadrature and the operator on the lowest subband are in the
//! path: a tap changes no sample of what the objects decode to, and what it
//! is handed is what the objects are made of, so that the object subband
//! samples it reads, put through a synthesis bank of their own, give the
//! objects back.
//!
//! Below them, the measurement switches of round 7 (`TapOptions::first_frame`,
//! `clip_gain_start`, `splice_mute`): the tests that hold the decode with
//! them off, and those of what each does when it is on.

mod support;

use oadec_engine::damf::Options;
use oadec_engine::eac3_objects::{
    ClipGainStart, DECODER_DELAY, FirstFrame, JocPcm, JocTap, TapOptions, TapSlot, TapStart,
    joc_pcm, joc_pcm_tapped,
};
use oadec_engine::source::Source;
use oadec_joc::{BANDS, Complex, DELAY, LOW_DELAY, MATRIX_ALIGN, Synthesis};

use support::carrier::{self, FIXTURE_71, FIXTURE_512};
use support::joc_writer::{PayloadSpec, Quant, write_joc};

/// What the tap kept of one decode: the object subband samples of every slot,
/// in order, and what it was told at the start.
#[derive(Default)]
struct Kept {
    start: Option<TapStart>,
    slots: u64,
    /// The frames whose first slot came after a splice.
    resets: Vec<u64>,
    /// `[obj]`: the object subband samples of every slot, in order.
    objects: Vec<Vec<[Complex; BANDS]>>,
}

impl JocTap for Kept {
    fn start(&mut self, start: &TapStart) {
        self.objects = vec![Vec::new(); start.objects];
        self.start = Some(start.clone());
    }

    fn slot(&mut self, slot: &TapSlot<'_>) {
        self.slots += 1;
        if slot.reset && slot.ts == 0 {
            self.resets.push(slot.frame);
        }
        for (kept, q) in self.objects.iter_mut().zip(slot.objects) {
            kept.push(*q);
        }
    }
}

fn source() -> Source {
    Source::memory("joc-512-tones", carrier::fixture(FIXTURE_512))
}

fn bits(pcm: &JocPcm) -> Vec<Vec<u64>> {
    pcm.objects
        .iter()
        .chain(pcm.lfe.iter())
        .map(|v| v.iter().map(|s| s.to_bits()).collect())
        .collect()
}

#[test]
fn a_tap_changes_no_sample_of_the_objects() {
    let plain = joc_pcm(&source(), &Options::default()).expect("the objects decode");
    let mut kept = Kept::default();
    let tapped = joc_pcm_tapped(
        &source(),
        &Options::default(),
        TapOptions::default(),
        &mut kept,
    )
    .expect("the objects decode with a tap");
    assert_eq!(bits(&plain), bits(&tapped), "the samples, bit for bit");
    assert_eq!(plain.core.len(), tapped.core.len());
    assert_eq!(plain.frames, tapped.frames);
    assert_eq!(plain.splices, tapped.splices);
    assert_eq!(plain.object_delay, tapped.object_delay);
    assert!(kept.slots > 0, "the tap saw the slots");
}

#[test]
fn the_objects_the_tap_reads_synthesise_to_the_objects() {
    let mut kept = Kept::default();
    let pcm = joc_pcm_tapped(
        &source(),
        &Options::default(),
        TapOptions::default(),
        &mut kept,
    )
    .expect("the objects decode with a tap");
    let start = kept.start.as_ref().expect("the tap was started");
    assert_eq!(start.objects, pcm.objects.len());
    // the head the decode drops: the decoder delay, the banks and the hold
    let drop = start.object_delay;
    for (obj, slots) in kept.objects.iter().enumerate() {
        let mut syn = Synthesis::new();
        let mut out = [0.0f64; BANDS];
        let mut samples = Vec::with_capacity(slots.len() * BANDS);
        for q in slots {
            syn.step(q, &mut out);
            samples.extend_from_slice(&out);
        }
        let ours = &pcm.objects[obj];
        let from_the_tap = samples.get(drop..).unwrap_or(&[]);
        let n = ours.len().min(from_the_tap.len());
        assert!(n > 0, "object {obj}: nothing to compare");
        assert!(
            ours[..n]
                .iter()
                .zip(&from_the_tap[..n])
                .all(|(a, b)| a.to_bits() == b.to_bits()),
            "object {obj}: the tap's subband samples do not synthesise to the object"
        );
    }
}

/// `joc_seq_count` of a JOC payload set to zero: the field follows the
/// header (3 + 6 + 3 bits) and the clip gain (3 + 5), ten bits from bit 20
/// (TS 103 420 clause 6.2).
fn counting_from_zero(mut payload: Vec<u8>) -> Vec<u8> {
    for bit in 20..30 {
        payload[bit / 8] &= !(0x80u8 >> (bit % 8));
    }
    payload
}

/// The fixture twice over, the first payload of the second copy counting from
/// zero, so that it opens with a splice of the JOC sequence counter (clause
/// 6.3.3.3); and the frames of one copy.
fn spliced() -> (Source, u64) {
    let once = carrier::fixture(FIXTURE_512);
    let payloads = carrier::joc_payloads(&once);
    let first = payloads[0].clone().expect("the first frame carries JOC");
    let second = carrier::with_containers(&once, |g| {
        (g == 0).then(|| {
            carrier::emdf_container(&[(
                oadec_emdf::PAYLOAD_ID_JOC,
                &counting_from_zero(first.clone()),
            )])
        })
    })
    .expect("the payload goes back");
    let frames = payloads.len() as u64;
    (Source::memory("twice", [once, second].concat()), frames)
}

#[test]
fn reset_banks_changes_nothing_where_no_splice_is() {
    let plain = joc_pcm(&source(), &Options::default()).expect("the objects decode");
    assert_eq!(plain.splices, 0, "the fixture holds no splice");
    let reset = joc_pcm_tapped(
        &source(),
        &Options::default(),
        TapOptions {
            reset_banks: true,
            ..TapOptions::default()
        },
        &mut Kept::default(),
    )
    .expect("the objects decode");
    assert_eq!(bits(&plain), bits(&reset));
}

#[test]
fn reset_banks_changes_only_what_follows_a_splice() {
    let (stream, first) = spliced();
    let plain = joc_pcm(&stream, &Options::default()).expect("the objects decode");
    assert_eq!(plain.splices, 1, "the second copy opens with a splice");
    let mut kept = Kept::default();
    let reset = joc_pcm_tapped(
        &stream,
        &Options::default(),
        TapOptions {
            reset_banks: true,
            ..TapOptions::default()
        },
        &mut kept,
    )
    .expect("the objects decode");
    // the banks are cleared before the first slot of the splice frame: what
    // comes out of the synthesis before it is the same
    const FRAME: u64 = 1536;
    let cut = usize::try_from(first * FRAME).unwrap() - reset.object_delay;
    let mut differs = false;
    for (a, b) in plain.objects.iter().zip(&reset.objects) {
        assert!(
            a[..cut]
                .iter()
                .zip(&b[..cut])
                .all(|(x, y)| x.to_bits() == y.to_bits()),
            "a sample before the splice changed"
        );
        differs |= a[cut..].iter().zip(&b[cut..]).any(|(x, y)| x != y);
    }
    assert!(
        differs,
        "clearing the banks changed nothing after the splice"
    );
    // the tap was told which frame reset
    let resets: Vec<_> = kept.resets.clone();
    assert_eq!(resets, [first], "the tap saw the splice frame");
}

/// A dump that fails leaves nothing half written. A stream without JOC is
/// refused after the planes of the dump were made: they are removed, and so
/// is the directory the call made; one that was there stays, empty.
#[test]
fn a_dump_that_fails_leaves_nothing_behind() {
    use oadec_engine::eac3_objects::tap_to_dir;
    let stream = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../oadec-cli/tests/fixtures/authored-scene.mlp");
    let root = std::env::temp_dir().join(format!("oadec-joc-tap-fails-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();

    let made = root.join("made");
    let source = Source::file(&stream);
    assert!(tap_to_dir(&source, &made, &Options::default(), TapOptions::default()).is_err());
    assert!(!made.exists(), "the directory the dump made was left");

    let there = root.join("there");
    std::fs::create_dir_all(&there).unwrap();
    assert!(tap_to_dir(&source, &there, &Options::default(), TapOptions::default()).is_err());
    assert_eq!(std::fs::read_dir(&there).unwrap().count(), 0);

    // and files that were there are not a dump's to write over or remove
    std::fs::write(there.join("kept"), b"kept").unwrap();
    assert!(tap_to_dir(&source, &there, &Options::default(), TapOptions::default()).is_err());
    assert_eq!(std::fs::read(there.join("kept")).unwrap(), b"kept");
    std::fs::remove_dir_all(&root).unwrap();
}

// ---------------------------------------------------------------------------
// Round 7, P4: the first frame and the splice, as measurement switches.
//
// Where a time slot lands in the object output is worked out from the
// constants, before any sample is looked at. Object sample `i` is synthesis
// output sample `i + object_delay` (256 + 577 + 640). The matrix of the
// decoder's slot `k = 24 f + ts` meets the synthesis input slot `k` (the lag
// is the reach of the hold less `MATRIX_ALIGN`: zero), and the synthesis
// window reaches synthesis output samples `64 k + 1` to `64 k + 639` from it:
// 640 taps, the first of which is zero (clause 7.4, QWIN). So frame `f` reaches
// object samples `1536 f - 1472` to `1536 f + 638`, and a frame whose
// matrices are all zero leaves exactly 961 object samples at zero, from
// `1536 f - 897` to `1536 f + 63`, where the frames either side of it carry
// a signal.

/// Samples of a frame.
const FRAME: usize = 1536;
/// Time slots of a frame.
const SLOTS: usize = FRAME / BANDS;
/// The fine code nearest a gain of 1 is 106: `(106 - 96) * 820 / 8192`, by
/// hand (clause 6.6.4).
const SELECTION_GAIN: f64 = 1.000_976_562_5;
/// The frame group whose payload restarts the counter in the spliced streams.
const SPLICE_FRAME: usize = 10;

/// The selection payload of configuration 1 (object `k` is downmix input `k`
/// at [`SELECTION_GAIN`]) in every frame group of the 7.1 fixture, with
/// sequence counter `seq_of(group)` and clip gain `(1 + y/32)`.
fn selection(seq_of: impl Fn(u16) -> u16, clipgain_y: u8) -> Source {
    selection_clipped(seq_of, |_| clipgain_y)
}

/// [`selection`] with the clip gain's `y` of each frame group: `y_of(group)`.
fn selection_clipped(seq_of: impl Fn(u16) -> u16, y_of: impl Fn(u16) -> u8) -> Source {
    let stream = carrier::with_containers(&carrier::fixture(FIXTURE_71), |g| {
        let spec = PayloadSpec {
            clipgain_y: y_of(g as u16),
            ..PayloadSpec::selection(1, Quant::Fine, 7, seq_of(g as u16))
        };
        Some(carrier::emdf_container(&[(
            oadec_emdf::PAYLOAD_ID_JOC,
            &write_joc(&spec),
        )]))
    })
    .expect("the payload goes into the carrier");
    Source::memory("selection", stream)
}

/// The counter running from 0.
fn running(g: u16) -> u16 {
    g
}

/// The counter restarting at [`SPLICE_FRAME`]: a splice (clause 6.3.3.3).
fn restarting(g: u16) -> u16 {
    if usize::from(g) >= SPLICE_FRAME {
        g - SPLICE_FRAME as u16
    } else {
        g
    }
}

/// The counter skipping ten values at [`SPLICE_FRAME`] without a zero: a gap.
fn skipping(g: u16) -> u16 {
    if usize::from(g) >= SPLICE_FRAME {
        g + 10
    } else {
        g
    }
}

/// What one slot of the object path held, for the tests that read the
/// matrices and the clip gains rather than the samples.
#[derive(Debug, Clone, Copy)]
struct Held {
    frame: u64,
    ts: usize,
    flush: bool,
    reset: bool,
    clip_gain_before: f64,
    clip_gain: f64,
    /// Object 0's matrix on downmix input 0, subband 0.
    first: f64,
    /// The largest magnitude in the matrices of every object.
    largest: f64,
}

#[derive(Default)]
struct Seen {
    channels: usize,
    objects: usize,
    held: Vec<Held>,
}

impl Seen {
    fn of_frame(&self, frame: usize) -> impl Iterator<Item = &Held> {
        self.held
            .iter()
            .filter(move |h| !h.flush && h.frame == frame as u64)
    }
}

impl JocTap for Seen {
    fn start(&mut self, start: &TapStart) {
        self.channels = start.channels;
        self.objects = start.objects;
    }

    fn slot(&mut self, slot: &TapSlot<'_>) {
        let mut largest = 0.0f64;
        for obj in 0..self.objects {
            let m = slot.matrix(obj).expect("a matrix");
            for row in m.iter().take(self.channels) {
                largest = row.iter().fold(largest, |a, v| a.max(v.abs()));
            }
        }
        self.held.push(Held {
            frame: slot.frame,
            ts: slot.ts,
            flush: slot.flush,
            reset: slot.reset,
            clip_gain_before: slot.clip_gain_before,
            clip_gain: slot.clip_gain,
            first: slot.matrix(0).expect("object 0")[0][0],
            largest,
        });
    }
}

fn decode_with(stream: &Source, measure: TapOptions) -> (JocPcm, Seen) {
    let mut seen = Seen::default();
    let pcm = joc_pcm_tapped(stream, &Options::default(), measure, &mut seen)
        .expect("the objects decode");
    (pcm, seen)
}

fn same_bits(a: &[f64], b: &[f64]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(x, y)| x.to_bits() == y.to_bits())
}

/// The first object sample a change in the matrices of frame `f` can reach.
fn first_reached(f: usize, object_delay: usize) -> usize {
    (64 * SLOTS * f + 1).saturating_sub(object_delay)
}

/// The last object sample the matrices of frame `f` reach.
fn last_reached(f: usize, object_delay: usize) -> usize {
    64 * (SLOTS * f + SLOTS - 1) + 639 - object_delay
}

/// The longest run of exact zeros in `x[window]`: its start and length.
fn longest_zero_run(x: &[f64], window: std::ops::Range<usize>) -> (usize, usize) {
    let (mut best, mut at, mut run_start, mut run) = (0, 0, 0, 0);
    for i in window {
        if x[i] == 0.0 {
            if run == 0 {
                run_start = i;
            }
            run += 1;
            if run > best {
                (best, at) = (run, run_start);
            }
        } else {
            run = 0;
        }
    }
    (at, best)
}

#[test]
fn the_reach_of_a_frame_follows_from_the_constants() {
    let delay = DECODER_DELAY + DELAY + LOW_DELAY * BANDS;
    assert_eq!(delay, 1473);
    assert_eq!(oadec_joc::qmf_window::QWIN[0], 0.0, "the first tap is zero");
    assert_ne!(oadec_joc::qmf_window::QWIN[639], 0.0, "the last is not");
    assert_eq!(
        MATRIX_ALIGN, LOW_DELAY,
        "the matrices are held back by nothing"
    );
    // frame 0 reaches up to object sample 638; a muted frame 10 leaves the
    // samples from 1536 * 10 - 897 to 1536 * 10 + 63 at zero
    assert_eq!(last_reached(0, delay), 638);
    assert_eq!(
        first_reached(SPLICE_FRAME, delay),
        FRAME * SPLICE_FRAME - 1472
    );
    let zeros = last_reached(SPLICE_FRAME - 1, delay) + 1..first_reached(SPLICE_FRAME + 1, delay);
    assert_eq!(zeros, FRAME * SPLICE_FRAME - 897..FRAME * SPLICE_FRAME + 64);
    assert_eq!(zeros.len(), 961);
}

/// Today's first frame, held: the decode with a tap and the default options
/// ramps object 0 from the zero history, `(ts + 1) / 24` of the coded gain in
/// slot `ts`, and starts the clip gain from 1.
#[test]
fn the_first_frame_ramps_from_zero_as_printed_by_default() {
    assert_eq!(TapOptions::default().first_frame, FirstFrame::Printed);
    let (_, seen) = decode_with(&selection(running, 0), TapOptions::default());
    let frame0: Vec<&Held> = seen.of_frame(0).collect();
    assert_eq!(frame0.len(), SLOTS);
    for h in frame0 {
        let want = (h.ts as f64 + 1.0) / SLOTS as f64 * SELECTION_GAIN;
        assert!(
            (h.first - want).abs() < 1e-12,
            "slot {}: {} != {want}",
            h.ts,
            h.first
        );
        assert_eq!(h.clip_gain_before, 1.0);
    }
    for h in seen.of_frame(1) {
        assert!(
            (h.first - SELECTION_GAIN).abs() < 1e-12,
            "frame 1, slot {}",
            h.ts
        );
    }
}

/// With [`FirstFrame::OwnMatrix`] only the first frame changes: what frame 0
/// reaches, object samples 0 to 638, differs, and every sample from 639 on
/// is the default decode's to the bit, as are the core and the LFE.
#[test]
fn the_choice_changes_only_the_first_frame() {
    let stream = selection(running, 0);
    let plain = joc_pcm(&stream, &Options::default()).expect("the objects decode");
    let (own, seen) = decode_with(
        &stream,
        TapOptions {
            first_frame: FirstFrame::OwnMatrix,
            ..TapOptions::default()
        },
    );
    for h in seen.of_frame(0) {
        assert!(
            (h.first - SELECTION_GAIN).abs() < 1e-12,
            "slot {} of frame 0 does not hold the frame's own matrix: {}",
            h.ts,
            h.first
        );
    }
    let from = last_reached(0, plain.object_delay) + 1;
    assert_eq!(from, 639);
    let mut differs = false;
    for (obj, (a, b)) in plain.objects.iter().zip(&own.objects).enumerate() {
        assert!(
            same_bits(&a[from..], &b[from..]),
            "object {obj} after frame 0"
        );
        differs |= !same_bits(&a[..from], &b[..from]);
    }
    assert!(differs, "the first frame did not change");
    assert!(same_bits(
        plain.lfe.as_ref().expect("an LFE"),
        own.lfe.as_ref().expect("an LFE")
    ));
    for (a, b) in plain.core.iter().zip(&own.core) {
        assert!(same_bits(a, b), "the core");
    }
}

/// With [`ClipGainStart::OwnValue`] the first frame's clip gain starts at
/// its own value, 1.25 = 1 + 8/32 here, rather than at 1: the tap says so
/// for every slot of frame 0, the objects change only within the reach of the
/// first block, and frame 1 starts from 1.25 either way. The LFE does not
/// change: the first block is the decoder delay the output drops.
///
/// The reach: decoded samples 0 to 255 enter analysis slots 0 to 12, the hold
/// and the low-band operator move them by at most 20 slots, and synthesis slot
/// 32 reaches object sample 64 * 32 + 639 - 1473 = 1214, so every sample from
/// 1215 on is the default decode's (ONAY 1, section 3).
#[test]
fn the_clip_gain_of_the_first_frame_can_start_at_its_own_value() {
    const CLIP: f64 = 1.25;
    let stream = selection(running, 8);
    let (plain, plain_seen) = decode_with(&stream, TapOptions::default());
    let (own, seen) = decode_with(
        &stream,
        TapOptions {
            clip_gain_start: ClipGainStart::OwnValue,
            ..TapOptions::default()
        },
    );
    for h in plain_seen.of_frame(0) {
        assert_eq!((h.clip_gain_before, h.clip_gain), (1.0, CLIP), "default");
    }
    for h in seen.of_frame(0) {
        assert_eq!(
            (h.clip_gain_before, h.clip_gain),
            (CLIP, CLIP),
            "slot {}",
            h.ts
        );
    }
    for h in seen.of_frame(1) {
        assert_eq!(h.clip_gain_before, CLIP, "frame 1");
    }
    const FROM: usize = 64 * 32 + 639 - 1473 + 1;
    assert_eq!(FROM, 1215);
    let mut differs = false;
    for (obj, (a, b)) in plain.objects.iter().zip(&own.objects).enumerate() {
        assert!(same_bits(&a[FROM..], &b[FROM..]), "object {obj}");
        differs |= !same_bits(&a[..FROM], &b[..FROM]);
    }
    assert!(differs, "the start of the clip gain changed no object");
    assert!(same_bits(
        plain.lfe.as_ref().expect("an LFE"),
        own.lfe.as_ref().expect("an LFE")
    ));
}

/// The own value is where the first frame starts and nowhere else: with the
/// clip gain 1.25 in frames 0 to 2 and 1 from frame 3 on, frame 3 still starts
/// from frame 2's 1.25 and ramps to 1 when the first frame started from its own
/// value, as it does when it started from 1, and every object sample from 1215
/// on is the default decode's.
#[test]
fn the_clip_gain_starts_at_its_own_value_only_in_the_first_frame() {
    const CLIP: f64 = 1.25;
    const CHANGE: u16 = 3;
    let stream = selection_clipped(running, |g| if g < CHANGE { 8 } else { 0 });
    let (plain, plain_seen) = decode_with(&stream, TapOptions::default());
    let (own, seen) = decode_with(
        &stream,
        TapOptions {
            clip_gain_start: ClipGainStart::OwnValue,
            ..TapOptions::default()
        },
    );
    for h in seen.of_frame(0) {
        assert_eq!((h.clip_gain_before, h.clip_gain), (CLIP, CLIP), "frame 0");
    }
    for (name, s) in [("own value", &seen), ("default", &plain_seen)] {
        let mut slots = 0;
        for h in s.of_frame(usize::from(CHANGE)) {
            assert_eq!(
                (h.clip_gain_before, h.clip_gain),
                (CLIP, 1.0),
                "{name}: frame {CHANGE} slot {}",
                h.ts
            );
            slots += 1;
        }
        assert!(slots > 0, "{name}: frame {CHANGE} held no slot");
    }
    const FROM: usize = 1215;
    for (obj, (a, b)) in plain.objects.iter().zip(&own.objects).enumerate() {
        assert!(same_bits(&a[FROM..], &b[FROM..]), "object {obj}");
    }
}

/// `splice_mute` changes nothing where the counter never restarts: the
/// fixture as its encoder wrote it, and the selection stream counting on.
#[test]
fn splice_mute_changes_nothing_where_no_splice_is() {
    let mute = TapOptions {
        splice_mute: true,
        ..TapOptions::default()
    };
    let plain = joc_pcm(&source(), &Options::default()).expect("the objects decode");
    assert_eq!(plain.splices, 0, "the fixture holds no splice");
    let (muted, _) = decode_with(&source(), mute);
    assert_eq!(bits(&plain), bits(&muted), "the fixture");
    let stream = selection(running, 0);
    let plain = joc_pcm(&stream, &Options::default()).expect("the objects decode");
    assert_eq!(plain.splices, 0);
    let (muted, _) = decode_with(&stream, mute);
    assert_eq!(bits(&plain), bits(&muted), "the selection stream");
}

/// Hypothesis H-B1 of the JOC research, as a switch: at a splice the frame
/// that restarts the counter gives no object out, so every object holds 961
/// samples of exact zeros starting 897 samples before the splice frame's
/// first sample, and the frame after it ramps from zero, slot `ts` meeting
/// `(ts + 1) / 24` of its coded matrix.
#[test]
fn splice_mute_zeroes_one_frame_of_objects_and_ramps_the_next() {
    let stream = selection(restarting, 0);
    let (muted, seen) = decode_with(
        &stream,
        TapOptions {
            splice_mute: true,
            ..TapOptions::default()
        },
    );
    assert_eq!(muted.splices, 1);
    assert!(
        seen.of_frame(SPLICE_FRAME).all(|h| h.reset || h.ts > 0),
        "the tap is told of the splice"
    );
    for h in seen.of_frame(SPLICE_FRAME) {
        assert_eq!(h.largest, 0.0, "slot {} of the splice frame", h.ts);
    }
    for h in seen.of_frame(SPLICE_FRAME + 1) {
        let want = (h.ts as f64 + 1.0) / SLOTS as f64 * SELECTION_GAIN;
        assert!(
            (h.first - want).abs() < 1e-12,
            "slot {} after the splice: {} != {want}",
            h.ts,
            h.first
        );
    }
    let start = FRAME * SPLICE_FRAME - 897;
    for (obj, x) in muted.objects.iter().enumerate() {
        let (at, run) = longest_zero_run(x, FRAME * (SPLICE_FRAME - 2)..FRAME * (SPLICE_FRAME + 2));
        eprintln!("object {obj}: {run} zeros from {at} (expected 961 from {start})");
        assert!(run.abs_diff(961) <= 64, "object {obj}: {run} zeros");
        assert!(at.abs_diff(start) <= 64, "object {obj}: from {at}");
    }
}

/// `splice_mute` touches the objects and nothing else: the core and the LFE
/// of a spliced stream are those of the decode without it to the bit, and the
/// objects are too until the first sample the splice frame reaches.
#[test]
fn splice_mute_leaves_the_core_and_the_lfe_alone() {
    let stream = selection(restarting, 0);
    let plain = joc_pcm(&stream, &Options::default()).expect("the objects decode");
    let (muted, _) = decode_with(
        &stream,
        TapOptions {
            splice_mute: true,
            ..TapOptions::default()
        },
    );
    assert!(same_bits(
        plain.lfe.as_ref().expect("an LFE"),
        muted.lfe.as_ref().expect("an LFE")
    ));
    for (a, b) in plain.core.iter().zip(&muted.core) {
        assert!(same_bits(a, b), "the core");
    }
    let before = first_reached(SPLICE_FRAME, plain.object_delay);
    let mut differs = false;
    for (obj, (a, b)) in plain.objects.iter().zip(&muted.objects).enumerate() {
        assert!(
            same_bits(&a[..before], &b[..before]),
            "object {obj} before the splice"
        );
        differs |= !same_bits(&a[before..], &b[before..]);
    }
    assert!(differs, "the splice muted no object");
}

/// A counter that skips without a zero is counted and nothing more, today:
/// the decode is the one of the counter running on, to the bit, no slot is
/// told of a reset, and the gap is counted once and no splice at all.
#[test]
fn a_sequence_gap_is_counted_and_not_acted_on_by_default() {
    let (gap, seen) = decode_with(&selection(skipping, 0), TapOptions::default());
    let (run, _) = decode_with(&selection(running, 0), TapOptions::default());
    assert_eq!((gap.splices, gap.seq_gaps), (0, 1));
    assert_eq!((run.splices, run.seq_gaps), (0, 0));
    assert!(seen.held.iter().all(|h| !h.reset), "a reset was told");
    assert_eq!(bits(&gap), bits(&run));
    for (a, b) in gap.core.iter().zip(&run.core) {
        assert!(same_bits(a, b), "the core");
    }
}

/// Round 7, decision K17: a counter that skips without a zero is no splice
/// with `splice_mute` either. The decode is the default one to the bit, no
/// slot is told of a reset, and the gap is counted once.
#[test]
fn splice_mute_leaves_a_gap_alone() {
    let stream = selection(skipping, 0);
    let plain = joc_pcm(&stream, &Options::default()).expect("the objects decode");
    let (muted, seen) = decode_with(
        &stream,
        TapOptions {
            splice_mute: true,
            ..TapOptions::default()
        },
    );
    assert_eq!((muted.splices, muted.seq_gaps), (0, 1));
    assert!(seen.held.iter().all(|h| !h.reset), "a reset was told");
    assert!(
        seen.held.iter().all(|h| h.flush || h.largest > 0.0),
        "a slot was muted"
    );
    assert_eq!(bits(&plain), bits(&muted));
}

/// The numbers of the array under `key` in a JSON text, in the order they
/// are printed, each parsed from its own digits with `str::parse`.
fn printed_numbers(text: &str, key: &str) -> Vec<f64> {
    let start = text
        .find(&format!("\"{key}\":"))
        .expect("the key is printed");
    let open = start + text[start..].find('[').expect("an array follows");
    let mut depth = 0usize;
    let mut end = open;
    for (i, c) in text[open..].char_indices() {
        match c {
            '[' => depth += 1,
            ']' => depth -= 1,
            _ => {}
        }
        if depth == 0 {
            end = open + i;
            break;
        }
    }
    text[open..=end]
        .split(['[', ']', ','])
        .filter(|s| !s.trim().is_empty())
        .map(|s| s.trim().parse::<f64>().expect("a printed number"))
        .collect()
}

/// A dump says which switches it ran with and holds the first frame of the
/// objects through an analysis bank, `[ts][sb][obj]` for its 24 slots: what
/// the ratio of round 7, M7.1, is worked out on. With every switch off it is
/// the dump of the decode, and `frame0.json` is the analysis of its objects.
#[test]
fn a_dump_records_its_switches_and_the_first_frame_analysed() {
    use oadec_engine::eac3_objects::tap_to_dir;
    let root = std::env::temp_dir().join(format!("oadec-joc-tap-switches-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let path = root.join("stream.ec3");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(&path, carrier::fixture(FIXTURE_512)).unwrap();
    let stream = Source::file(&path);
    let read = |name: &str, measure: TapOptions| {
        let dir = root.join(name);
        tap_to_dir(&stream, &dir, &Options::default(), measure).expect("the dump is written");
        let index: serde_json::Value =
            serde_json::from_slice(&std::fs::read(dir.join("index.json")).unwrap()).unwrap();
        let frame0: serde_json::Value =
            serde_json::from_slice(&std::fs::read(dir.join("frame0.json")).unwrap()).unwrap();
        (index, frame0)
    };
    let (index, frame0) = read("off", TapOptions::default());
    assert_eq!(index["first_frame"], "printed");
    assert_eq!(index["clip_gain_start"], "one");
    assert_eq!(index["splice_mute"], false);
    let objects = index["objects"].as_u64().unwrap() as usize;
    let re = frame0["re"].as_array().unwrap();
    assert_eq!(re.len(), SLOTS);
    assert!(re.iter().all(|slot| {
        let bands = slot.as_array().unwrap();
        bands.len() == BANDS && bands.iter().all(|b| b.as_array().unwrap().len() == objects)
    }));
    // the analysis of the decode's own objects, slot 23, subband 5, object 0
    let pcm = joc_pcm(&stream, &Options::default()).expect("the objects decode");
    let mut bank = oadec_joc::Analysis::new();
    let mut slot = [Complex::default(); BANDS];
    for ts in 0..SLOTS {
        let chunk: [f64; BANDS] = std::array::from_fn(|i| pcm.objects[0][ts * BANDS + i]);
        bank.step(&chunk, &mut slot);
    }
    // Read back from the text, not from `serde_json::Value`: the dump prints
    // each f64 in its shortest round-trip form, but serde_json without its
    // `float_roundtrip` feature parses a number as significand / 10^k, which
    // can land one ULP off. `str::parse` rounds correctly, so the equality
    // stays exact. The value below is one the Linux CI met: serde_json gives
    // -9.29546254072426e-5 for it.
    assert_eq!(
        printed_numbers(r#"{"x":[-9.295462540724261e-5]}"#, "x"),
        [-9.295462540724261e-5]
    );
    let text = std::fs::read_to_string(root.join("off").join("frame0.json")).unwrap();
    let (re, im) = (printed_numbers(&text, "re"), printed_numbers(&text, "im"));
    assert_eq!(
        (re.len(), im.len()),
        (SLOTS * BANDS * objects, SLOTS * BANDS * objects)
    );
    let at = (SLOTS - 1) * BANDS * objects + 5 * objects;
    assert_eq!(re[at], slot[5].re);
    assert_eq!(im[at], slot[5].im);
    let (index, _) = read(
        "on",
        TapOptions {
            reset_banks: false,
            first_frame: FirstFrame::OwnMatrix,
            clip_gain_start: ClipGainStart::OwnValue,
            splice_mute: true,
        },
    );
    assert_eq!(index["first_frame"], "own-matrix");
    assert_eq!(index["clip_gain_start"], "own-value");
    assert_eq!(index["splice_mute"], true);
    std::fs::remove_dir_all(&root).unwrap();
}

/// [`selection`] whose first frame group carries the payload with a reserved
/// `joc_ext_config_idx` (5): read through and refused, so its header starts
/// the pipeline and its matrices are not used (TS 103 420 table 49).
fn selection_reserved_first(clipgain_y: u8) -> Source {
    let stream = carrier::with_containers(&carrier::fixture(FIXTURE_71), |g| {
        let spec = PayloadSpec {
            clipgain_y,
            ext_config: if g == 0 { 5 } else { 0 },
            ..PayloadSpec::selection(1, Quant::Fine, 7, g as u16)
        };
        Some(carrier::emdf_container(&[(
            oadec_emdf::PAYLOAD_ID_JOC,
            &write_joc(&spec),
        )]))
    })
    .expect("the payload goes into the carrier");
    Source::memory("selection, reserved first", stream)
}

/// Round 7 fix (P4): when the first frame's JOC payload is refused, the
/// first frame holds the zero history, and neither first-frame switch has a
/// payload to act on: the objects are the default decode's to the bit. The
/// dump keeps the switches as they were asked for and says, beside them,
/// that they did not act (`first_frame_read`, `first_frame_applied`,
/// `clip_gain_start_applied`); with a first payload it reads, they act and it
/// says so. It also says how many slots `frame0.json` holds and how many the
/// first frame has, which differ in a stream of frames shorter than six
/// blocks.
#[test]
fn a_dump_says_whether_its_first_frame_switches_acted() {
    use oadec_engine::eac3_objects::tap_to_dir;
    let on = TapOptions {
        first_frame: FirstFrame::OwnMatrix,
        clip_gain_start: ClipGainStart::OwnValue,
        ..TapOptions::default()
    };
    let refused = selection_reserved_first(8);
    let (plain, _) = decode_with(&refused, TapOptions::default());
    let (switched, seen) = decode_with(&refused, on);
    assert_eq!(
        bits(&plain),
        bits(&switched),
        "the switches acted on nothing"
    );
    assert!(seen.of_frame(0).next().is_some(), "frame 0 has slots");
    for h in seen.of_frame(0) {
        assert_eq!(h.clip_gain_before, 1.0, "slot {}: from 1", h.ts);
    }
    let root = std::env::temp_dir().join(format!("oadec-joc-tap-applied-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let read = |name: &str, stream: &Source, measure: TapOptions| -> serde_json::Value {
        let dir = root.join(name);
        tap_to_dir(stream, &dir, &Options::default(), measure).expect("the dump is written");
        serde_json::from_slice(&std::fs::read(dir.join("index.json")).unwrap()).unwrap()
    };
    let index = read("refused", &refused, on);
    assert_eq!(index["first_frame"], "own-matrix", "as asked");
    assert_eq!(index["clip_gain_start"], "own-value", "as asked");
    assert_eq!(index["first_frame_read"], false);
    assert_eq!(index["first_frame_applied"], false);
    assert_eq!(index["clip_gain_start_applied"], false);
    let read_first = selection(running, 8);
    let index = read("read", &read_first, on);
    assert_eq!(index["first_frame_read"], true);
    assert_eq!(index["first_frame_applied"], true);
    assert_eq!(index["clip_gain_start_applied"], true);
    assert_eq!(index["frame0_slots"], SLOTS);
    assert_eq!(index["first_frame_slots"], SLOTS);
    // with the switches off nothing is applied, a first payload read or not
    let index = read("off", &read_first, TapOptions::default());
    assert_eq!(index["first_frame_read"], true);
    assert_eq!(index["first_frame_applied"], false);
    assert_eq!(index["clip_gain_start_applied"], false);
    std::fs::remove_dir_all(&root).unwrap();
}
