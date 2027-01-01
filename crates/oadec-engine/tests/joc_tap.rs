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
//! `clip_gain_start`) and the splice and gap rules of round 8
//! (`TapOptions::splice`, `gap`): the tests that hold the decode with them
//! off, and those of what each does when it is on.

mod support;

use oadec_engine::damf::Options;
use oadec_engine::eac3_objects::{
    ClipGainStart, DECODER_DELAY, FirstFrame, GapRule, JocCompat, JocPcm, JocTap, SpliceRule,
    TapOptions, TapSlot, TapStart, joc_pcm, joc_pcm_tapped,
};
use oadec_engine::source::Source;
use oadec_joc::qmf::LENGTH;
use oadec_joc::{BANDS, Complex, DELAY, LOW_DELAY, MATRIX_ALIGN, Synthesis};

use support::carrier::{self, FIXTURE_71, FIXTURE_512};
use support::joc_writer::{PayloadSpec, Point, Quant, Slope, write_joc};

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

    // a stream that is gone by then is named, and no directory is made for it
    let gone = Source::file(&root.join("gone.ec3"));
    let e = tap_to_dir(&gone, &made, &Options::default(), TapOptions::default()).unwrap_err();
    assert_eq!(e.to_string(), format!("opening {}", gone.name()));
    assert!(
        e.chain()
            .nth(1)
            .is_some_and(|why| why.is::<std::io::Error>())
    );
    assert!(!made.exists());

    // and files that were there are not a dump's to write over or remove
    std::fs::write(there.join("kept"), b"kept").unwrap();
    assert!(tap_to_dir(&source, &there, &Options::default(), TapOptions::default()).is_err());
    assert_eq!(std::fs::read(there.join("kept")).unwrap(), b"kept");
    // which is said before the stream is looked for
    let e = tap_to_dir(&gone, &there, &Options::default(), TapOptions::default()).unwrap_err();
    assert!(!e.to_string().starts_with("opening"), "{e}");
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

/// The splice and gap rules of `JocCompat::Dolby` change nothing where the
/// counter never restarts and never skips: the fixture as its encoder wrote
/// it, and the selection stream counting on. (The first frame rule is held
/// apart, by `first_frame_differs_only_below_575`.)
#[test]
fn the_splice_and_gap_rules_change_nothing_where_the_counter_runs_on() {
    let rules = TapOptions {
        splice: SpliceRule::MuteKeepOwn,
        gap: GapRule::ResetRamp,
        ..TapOptions::default()
    };
    let plain = joc_pcm(&source(), &Options::default()).expect("the objects decode");
    assert_eq!(
        (plain.splices, plain.seq_gaps),
        (0, 0),
        "the fixture runs on"
    );
    let (ruled, _) = decode_with(&source(), rules);
    assert_eq!(bits(&plain), bits(&ruled), "the fixture");
    let stream = selection(running, 0);
    let plain = joc_pcm(&stream, &Options::default()).expect("the objects decode");
    assert_eq!((plain.splices, plain.seq_gaps), (0, 0));
    let (ruled, _) = decode_with(&stream, rules);
    assert_eq!(bits(&plain), bits(&ruled), "the selection stream");
}

/// Hypothesis H-A1 of the JOC research (`SpliceRule::MuteKeepOwn`), on the
/// tap: the frame that restarts the counter gives no object out, so every
/// object holds 961 samples of exact zeros starting 897 samples before the
/// splice frame's first sample; and the frame after it starts from the muted
/// frame's own matrix, so with the same matrix in every frame it meets that
/// matrix in every slot instead of ramping from zero. The tap is told of the
/// splice either way.
#[test]
fn mute_keep_own_zeroes_one_frame_and_the_next_meets_its_matrix() {
    let stream = selection(restarting, 0);
    let (muted, seen) = decode_with(
        &stream,
        TapOptions {
            splice: SpliceRule::MuteKeepOwn,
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
    let mut slots = 0;
    for h in seen.of_frame(SPLICE_FRAME + 1) {
        assert!(
            (h.first - SELECTION_GAIN).abs() < 1e-12,
            "slot {} after the splice: {} != {SELECTION_GAIN} (a ramp from zero would give {})",
            h.ts,
            h.first,
            (h.ts as f64 + 1.0) / SLOTS as f64 * SELECTION_GAIN
        );
        slots += 1;
    }
    assert_eq!(slots, SLOTS, "the frame after the splice has its slots");
    let start = FRAME * SPLICE_FRAME - 897;
    for (obj, x) in muted.objects.iter().enumerate() {
        let (at, run) = longest_zero_run(x, FRAME * (SPLICE_FRAME - 2)..FRAME * (SPLICE_FRAME + 2));
        assert_eq!((at, run), (start, 961), "object {obj}: the zero run");
    }
}

/// `SpliceRule::MuteKeepOwn` touches the objects and nothing else: the core
/// and the LFE of a spliced stream are those of the decode without it to the
/// bit, and the objects are too until the first sample the splice frame
/// reaches.
#[test]
fn mute_keep_own_leaves_the_core_and_the_lfe_alone() {
    let stream = selection(restarting, 0);
    let plain = joc_pcm(&stream, &Options::default()).expect("the objects decode");
    let (muted, _) = decode_with(
        &stream,
        TapOptions {
            splice: SpliceRule::MuteKeepOwn,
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
/// under `SpliceRule::MuteKeepOwn` either. With the gap rule left as the
/// decode has it, the decode is the default one to the bit, no slot is told
/// of a reset, no slot is muted, and the gap is counted once.
#[test]
fn mute_keep_own_leaves_a_gap_alone() {
    let stream = selection(skipping, 0);
    let plain = joc_pcm(&stream, &Options::default()).expect("the objects decode");
    let (muted, seen) = decode_with(
        &stream,
        TapOptions {
            splice: SpliceRule::MuteKeepOwn,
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
    assert_eq!(index["splice"], "reset-ramp");
    assert_eq!(index["gap"], "ignore");
    assert_eq!(index["seq_gaps"], 0);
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
            splice: SpliceRule::MuteKeepOwn,
            gap: GapRule::ResetRamp,
            leading_channels: false,
        },
    );
    assert_eq!(index["first_frame"], "own-matrix");
    assert_eq!(index["clip_gain_start"], "own-value");
    assert_eq!(index["splice"], "mute-keep-own");
    assert_eq!(index["gap"], "reset-ramp");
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

// ---------------------------------------------------------------------------
// round 8, WP1: `JocCompat`, the discontinuity policy

/// [`selection`] with `edit(group, spec)` applied to the payload of every
/// frame group, for the known-answer streams that need a slope, an offset
/// or an absent object somewhere.
fn selection_edited(seq_of: impl Fn(u16) -> u16, edit: impl Fn(u16, &mut PayloadSpec)) -> Source {
    let stream = carrier::with_containers(&carrier::fixture(FIXTURE_71), |g| {
        let mut spec = PayloadSpec::selection(1, Quant::Fine, 7, seq_of(g as u16));
        edit(g as u16, &mut spec);
        Some(carrier::emdf_container(&[(
            oadec_emdf::PAYLOAD_ID_JOC,
            &write_joc(&spec),
        )]))
    })
    .expect("the payload goes into the carrier");
    Source::memory("selection, edited", stream)
}

/// The object delay, from the constants and nothing else: the core's, the
/// two banks' and the hold of the operator on the lowest subband.
const OBJECT_DELAY: usize = DECODER_DELAY + DELAY + LOW_DELAY * BANDS;

/// The last object sample the matrix of decoder time slot `g` reaches, or
/// `None` when it reaches none. With the matrices held back by nothing
/// (`MATRIX_ALIGN == LOW_DELAY`), slot `g` goes into the synthesis as slot
/// `g`, whose window covers the `LENGTH` output samples from `64 g`; the
/// first of them has weight `QWIN[0] = 0`, the last does not. So slot `g`
/// reaches object samples `64 g + 1 - OBJECT_DELAY` to
/// `64 g + LENGTH - 1 - OBJECT_DELAY`.
fn reach_end(g: usize) -> Option<usize> {
    (g * BANDS + LENGTH - 1).checked_sub(OBJECT_DELAY)
}

/// The first object sample the matrix of decoder time slot `g` reaches.
fn reach_start(g: usize) -> usize {
    (g * BANDS + 1).saturating_sub(OBJECT_DELAY)
}

/// The first sample at which `a` and `b` differ in their bits outside the
/// half-open `regions`, or `None`.
fn differs_outside(a: &[f64], b: &[f64], regions: &[std::ops::Range<usize>]) -> Option<usize> {
    assert_eq!(a.len(), b.len(), "two decodes of one stream");
    (0..a.len())
        .find(|&i| !regions.iter().any(|r| r.contains(&i)) && a[i].to_bits() != b[i].to_bits())
}

/// Whether any object of the two decodes differs at sample `i`.
fn any_object_differs_at(a: &JocPcm, b: &JocPcm, i: usize) -> bool {
    a.objects
        .iter()
        .zip(&b.objects)
        .any(|(x, y)| x[i].to_bits() != y[i].to_bits())
}

/// The core and the LFE of two decodes of one stream, to the bit.
fn assert_same_core_and_lfe(a: &JocPcm, b: &JocPcm, what: &str) {
    for (x, y) in a.core.iter().zip(&b.core) {
        assert!(same_bits(x, y), "{what}: the core");
    }
    assert!(
        same_bits(
            a.lfe.as_ref().expect("an LFE"),
            b.lfe.as_ref().expect("an LFE")
        ),
        "{what}: the LFE"
    );
}

/// Round 8, WP1 (the B0 gate in small): `JocCompat::Standard` is the decode
/// as it stands, switch for switch and sample for sample, on the encoder's
/// fixture and on selection streams whose counter runs, restarts, skips, and
/// restarts after a stream of its own. The lead's gate holds the same against
/// the B0 binary on the corpus; this holds it where a test can.
#[test]
fn standard_mode_is_b0_byte_for_byte() {
    assert_eq!(
        TapOptions::compat(JocCompat::Standard),
        TapOptions::default()
    );
    let streams = [
        ("the fixture", source()),
        ("running", selection(running, 0)),
        ("restarting", selection(restarting, 0)),
        ("skipping", selection(skipping, 0)),
        ("twice over", spliced().0),
    ];
    for (what, stream) in streams {
        let plain = joc_pcm(&stream, &Options::default()).expect("the objects decode");
        let (standard, _) = decode_with(&stream, TapOptions::compat(JocCompat::Standard));
        assert_eq!(bits(&plain), bits(&standard), "{what}: the objects");
        assert_same_core_and_lfe(&plain, &standard, what);
        assert_eq!(
            (plain.frames, plain.splices, plain.seq_gaps),
            (standard.frames, standard.splices, standard.seq_gaps),
            "{what}: the counts"
        );
    }
}

/// Round 8, WP1, the first frame under `JocCompat::Dolby` (its own matrix,
/// round 7 M7.1b) against the decode, with the bound worked out from the
/// constants before any sample is read (`reach_end`):
///
/// - smooth, one data point: slot `ts` differs by `(1 - (ts + 1) / 24)` of
///   the matrix, which is nothing in slot 23, so the last slot that differs
///   is 22 and the last sample it reaches is 574: every sample from 575 on
///   is the decode's, and 574 is not;
/// - steep with an offset the frame does not reach (25, the measured reading
///   switching at slot 24): the whole frame holds the history, zero against
///   the frame's own, so slot 23 differs too and the bound is 639, 638 not;
/// - smooth, two data points: only the first half ramps, slots 0 to 10
///   differ, and slot 10 reaches no object sample at all: the decode to the
///   bit;
/// - steep, two data points (finding B2 of the round 8 review): the slots
///   before the first switch hold the history, zero against the frame's own
///   first data point, as with one. The measured reading switches at slot
///   `joc_offset_ts - 1`, so offset 15 leaves slots 0 to 13 apart, and slot
///   13 reaches no object sample: the decode to the bit; offset 16 leaves
///   slot 14 apart too, which reaches up to sample 62; offset 25 leaves the
///   whole frame apart, up to 638.
///
/// The core and the LFE never move.
#[test]
fn first_frame_differs_only_below_575() {
    assert_eq!(OBJECT_DELAY, 1473);
    let smooth = reach_end(SLOTS - 2).map(|e| e + 1);
    let steep = reach_end(SLOTS - 1).map(|e| e + 1);
    let two_points = reach_end(SLOTS / 2 - 2).map(|e| e + 1);
    assert_eq!((smooth, steep, two_points), (Some(575), Some(639), None));
    // the last slot before the switch of offset `o`, measured reading
    let steep_two = |o: usize| reach_end((o - 1).min(SLOTS) - 1).map(|e| e + 1);
    assert_eq!(
        (steep_two(15), steep_two(16), steep_two(25)),
        (None, Some(63), Some(639))
    );
    let steep_two_points = |offsets: [u8; 2]| {
        selection_edited(running, move |g, spec| {
            if g == 0 {
                for o in spec.objects.iter_mut().flatten() {
                    o.slope = Slope::Steep;
                    o.offsets_ts = offsets.to_vec();
                    let p = o.points[0].clone();
                    o.points.push(p);
                }
            }
        })
    };
    let cases: [(&str, Source, Option<usize>); 6] = [
        (
            "steep, two data points, offsets 15 and 20",
            steep_two_points([15, 20]),
            steep_two(15),
        ),
        (
            "steep, two data points, offsets 16 and 20",
            steep_two_points([16, 20]),
            steep_two(16),
        ),
        (
            "steep, two data points, offsets 25 and 26",
            steep_two_points([25, 26]),
            steep_two(25),
        ),
        ("smooth, one data point", selection(running, 0), smooth),
        (
            "steep, offset 25",
            selection_edited(running, |g, spec| {
                if g == 0 {
                    for o in spec.objects.iter_mut().flatten() {
                        o.slope = Slope::Steep;
                        o.offsets_ts = vec![25];
                    }
                }
            }),
            steep,
        ),
        (
            "smooth, two data points",
            selection_edited(running, |g, spec| {
                if g == 0 {
                    for o in spec.objects.iter_mut().flatten() {
                        let p = o.points[0].clone();
                        o.points.push(p);
                    }
                }
            }),
            two_points,
        ),
    ];
    for (what, stream, end) in cases {
        let (plain, _) = decode_with(&stream, TapOptions::default());
        let (dolby, _) = decode_with(&stream, TapOptions::compat(JocCompat::Dolby));
        assert_eq!(dolby.splices + dolby.seq_gaps, 0, "{what}: no event");
        let region = 0..end.unwrap_or(0);
        for (obj, (a, b)) in plain.objects.iter().zip(&dolby.objects).enumerate() {
            assert_eq!(
                differs_outside(a, b, std::slice::from_ref(&region)),
                None,
                "{what}: object {obj} outside {region:?}"
            );
        }
        if let Some(end) = end {
            assert!(
                any_object_differs_at(&plain, &dolby, end - 1),
                "{what}: sample {} is the last the first frame reaches, and it did not change",
                end - 1
            );
        }
        assert_same_core_and_lfe(&plain, &dolby, what);
    }
}

/// Round 8, M9.4 (decision D27): Dolby Reference Player 4.3 mutes every
/// zero of the counter after the first frame, a zero that follows a zero
/// included, so under `JocCompat::Dolby` every frame of a run of zeros is
/// muted as `SpliceRule::MuteKeepOwn` mutes one, keeping its own matrix as
/// the history. What the frame after the run does was not measured: it
/// starts from the last muted frame's own matrix, as after one muted frame.
///
/// At the start of a stream, `[0, 0, 0, 1, ...]`, frame 0 is the first
/// frame (its own matrix) and frames 1 and 2 are muted; in the middle,
/// `[0 .. 9, 0, 0, 0, 1, ...]`, frames 10 to 12. Known answers, from the
/// constants: every slot of a muted frame meets the zero matrix; the frame
/// after the run meets the selection gain from its first slot; each object
/// holds one run of exact zeros from one past what the slot before the run
/// reaches to where the slot after it starts, `n · 1536 − 575` samples for
/// `n` muted frames (M9.4 measured 5 569 and 4 033 on Dolby's output for 4
/// and 3); and outside the first frame's reach and the run's,
/// `[J − 1472, J_last + 638]`, the decode to the bit.
#[test]
fn dolby_compat_mutes_every_zero_of_a_run() {
    let first = 0..reach_end(SLOTS - 2).expect("in the output") + 1;
    let at_start = |g: u16| g.saturating_sub(2);
    let in_the_middle = |g: u16| if g < 10 { g } else { g.saturating_sub(12) };
    assert_eq!((at_start(2), at_start(3)), (0, 1));
    assert_eq!(
        (in_the_middle(9), in_the_middle(12), in_the_middle(13)),
        (9, 0, 1)
    );
    let cases: [(&str, Source, std::ops::Range<usize>); 2] = [
        ("at the start", selection(at_start, 0), 1..3),
        ("in the middle", selection(in_the_middle, 0), 10..13),
    ];
    for (what, stream, muted) in cases {
        let (plain, _) = decode_with(&stream, TapOptions::default());
        let (dolby, seen) = decode_with(&stream, TapOptions::compat(JocCompat::Dolby));
        let n = muted.len();
        assert_eq!((dolby.splices, dolby.seq_gaps), (n as u64, 0), "{what}");
        for frame in muted.clone() {
            let mut slots = 0;
            for h in seen.of_frame(frame) {
                assert_eq!(h.largest, 0.0, "{what}: frame {frame} slot {}", h.ts);
                slots += 1;
            }
            assert_eq!(slots, SLOTS, "{what}: frame {frame}");
        }
        for h in seen.of_frame(muted.end) {
            assert!(
                (h.first - SELECTION_GAIN).abs() < 1e-12,
                "{what}: frame {} slot {} after the run: {} != {SELECTION_GAIN}",
                muted.end,
                h.ts,
                h.first
            );
        }
        let zero_from = reach_end(SLOTS * muted.start - 1).expect("in the output") + 1;
        let zero_to = reach_start(SLOTS * muted.end);
        assert_eq!(zero_to - zero_from, n * FRAME - 575, "{what}");
        let around = FRAME * (muted.start - 1)..FRAME * (muted.end + 1);
        for (obj, x) in dolby.objects.iter().enumerate() {
            assert_eq!(
                longest_zero_run(x, around.clone()),
                (zero_from, zero_to - zero_from),
                "{what}: object {obj}: the zero run"
            );
        }
        let run = reach_start(SLOTS * muted.start)
            ..reach_end(SLOTS * muted.end - 1).expect("in the output") + 1;
        assert_eq!(run.end, FRAME * (muted.end - 1) + 639, "{what}");
        let regions = [first.clone(), run.clone()];
        for (obj, (a, b)) in plain.objects.iter().zip(&dolby.objects).enumerate() {
            assert_eq!(
                differs_outside(a, b, &regions),
                None,
                "{what}: object {obj} outside {regions:?}"
            );
        }
        assert!(
            any_object_differs_at(&plain, &dolby, run.end - 1),
            "{what}: sample {} is the last the run reaches, and it did not change",
            run.end - 1
        );
        assert_same_core_and_lfe(&plain, &dolby, what);
    }
}

/// Finding F4 of the round 8 review: under `JocCompat::Dolby` the frame
/// after a run of zeros starts from the last muted frame's own data point,
/// as `JocDecoder::mute` keeps it (not measured, decision D32(2)), and not
/// from the first muted frame's nor from the one before the run. With one
/// matrix in every frame the three are one; here object 0's gain on input 0
/// is a code of its own in every frame group, so they part: the run is
/// frames 10 to 12, as in `dolby_compat_mutes_every_zero_of_a_run`, and
/// frame 13 ramps, smooth, from frame 12's gain to its own.
#[test]
fn after_a_run_of_zeros_the_history_is_the_last_muted_frames_own() {
    let code = |g: u16| Quant::Fine.nearest(0.25 + 0.125 * f64::from(g % 7));
    let gain = |g: u16| Quant::Fine.dequantized(code(g));
    let in_the_middle = |g: u16| if g < 10 { g } else { g.saturating_sub(12) };
    let moving = move |g: u16, spec: &mut PayloadSpec| {
        let o = spec.objects[0].as_mut().expect("object 0");
        let Point::Dense(rows) = &mut o.points[0] else {
            panic!("a dense data point")
        };
        rows[0].iter_mut().for_each(|q| *q = code(g));
    };
    let stream = selection_edited(in_the_middle, moving);
    let (dolby, seen) = decode_with(&stream, TapOptions::compat(JocCompat::Dolby));
    assert_eq!((dolby.splices, dolby.seq_gaps), (3, 0));
    let (before, first_muted, last_muted, after) = (9, 10, 12, 13);
    for frame in [before, first_muted, 11, last_muted] {
        assert!(
            (gain(frame) - gain(frame + 1)).abs() > 0.05,
            "frame {frame}: the gains must move"
        );
    }
    let mut slots = 0;
    for h in seen.of_frame(usize::from(after)) {
        let w = (h.ts as f64 + 1.0) / SLOTS as f64;
        let from = |prev: f64| prev + w * (gain(after) - prev);
        assert!(
            (h.first - from(gain(last_muted))).abs() < 1e-12,
            "slot {}: {} != {} (from the last muted frame's own)",
            h.ts,
            h.first,
            from(gain(last_muted))
        );
        if h.ts + 1 < SLOTS {
            for other in [before, first_muted] {
                assert!(
                    (h.first - from(gain(other))).abs() > 1e-3,
                    "slot {}: frame {other}'s history gives the same",
                    h.ts
                );
            }
        }
        slots += 1;
    }
    assert_eq!(slots, SLOTS);
}

/// Round 8, WP1: a counter that wraps from 1 023 to 1 is counting on
/// (clause 6.3.3.3), neither a splice nor a gap, under `JocCompat::Dolby` as
/// in the decode: no event is counted and every object sample the first
/// frame does not reach is the decode's.
#[test]
fn a_counter_that_wraps_to_one_is_no_event_under_dolby_compat() {
    let wrapping = |g: u16| (1013 + g) % 1023 + 1;
    assert_eq!((wrapping(0), wrapping(9), wrapping(10)), (1014, 1023, 1));
    let stream = selection(wrapping, 0);
    let (plain, _) = decode_with(&stream, TapOptions::default());
    let (dolby, _) = decode_with(&stream, TapOptions::compat(JocCompat::Dolby));
    assert_eq!((plain.splices, plain.seq_gaps), (0, 0));
    assert_eq!((dolby.splices, dolby.seq_gaps), (0, 0));
    let first = 0..reach_end(SLOTS - 2).expect("in the output") + 1;
    for (obj, (a, b)) in plain.objects.iter().zip(&dolby.objects).enumerate() {
        assert_eq!(
            differs_outside(a, b, std::slice::from_ref(&first)),
            None,
            "object {obj}"
        );
    }
    assert_same_core_and_lfe(&plain, &dolby, "wrapping");
}

/// Round 8, WP1, hypothesis H-A2 (`GapRule::ResetRamp`): under
/// `JocCompat::Dolby` a counter that skips without a zero forgets the matrix
/// history, so the frame after the gap ramps from zero; nothing is muted, no
/// bank is reset and no splice is counted. Known answers, one object chosen
/// for the tap (object 0 on input 0, subband 0) and every object for the
/// samples:
///
/// - `[0 .. 9, 20, 21, ...]` and `[90 .. 99, 1, 2, ...]`: frame 10, smooth,
///   meets `(ts + 1) / 24` of its matrix; it changes nothing it does not
///   reach, slots 240 to 262 (`reach_start` to `reach_end`), and slot 262
///   reaches sample `J + 574`, the last that may differ;
/// - the same with frame 10 steep at an offset the frame does not reach
///   (25): it holds the zero history in every slot and its matrix becomes the
///   history, so frame 11 meets the matrix from its first slot; slot 263
///   differs too, and `J + 638` is the last sample that may;
/// - the same with object 0 absent from frame 10: it holds the zero history
///   through frame 10 and ramps from zero in frame 11, when it is carried
///   again, so for it the bound is frame 11's slot 22.
///
/// The first frame may differ as well (its own matrix, below 575).
#[test]
fn a_gap_ramps_from_zero_under_dolby_compat() {
    let k = SPLICE_FRAME;
    let j = FRAME * k;
    let first = 0..reach_end(SLOTS - 2).expect("in the output") + 1;
    let gap_from = reach_start(SLOTS * k);
    assert_eq!(gap_from, j - 1472);
    let ninety = |g: u16| if g < 10 { 90 + g } else { g - 9 };
    assert_eq!(
        (ninety(9), ninety(10)),
        (99, 1),
        "a gap, 99 to 1 and not 100"
    );
    let steep_at_k = |g: u16, spec: &mut PayloadSpec| {
        if usize::from(g) == k {
            for o in spec.objects.iter_mut().flatten() {
                o.slope = Slope::Steep;
                o.offsets_ts = vec![25];
            }
        }
    };
    let absent_at_k = |g: u16, spec: &mut PayloadSpec| {
        if usize::from(g) == k {
            spec.objects[0] = None;
        }
    };
    let g = SELECTION_GAIN;
    // what the tap should read for object 0 in frames k and k + 1, and the
    // last decoder slot that may differ from the decode
    type Want = fn(usize, f64) -> f64;
    let cases: [(&str, Source, Want, Want, usize); 4] = [
        (
            "skipping ten",
            selection(skipping, 0),
            |ts, g| (ts as f64 + 1.0) / SLOTS as f64 * g,
            |_, g| g,
            SLOTS * k + SLOTS - 2,
        ),
        (
            "99 to 1",
            selection(ninety, 0),
            |ts, g| (ts as f64 + 1.0) / SLOTS as f64 * g,
            |_, g| g,
            SLOTS * k + SLOTS - 2,
        ),
        (
            "steep at the gap, offset 25",
            selection_edited(skipping, steep_at_k),
            |_, _| 0.0,
            |_, g| g,
            SLOTS * k + SLOTS - 1,
        ),
        (
            "object 0 absent at the gap",
            selection_edited(skipping, absent_at_k),
            |_, _| 0.0,
            |ts, g| (ts as f64 + 1.0) / SLOTS as f64 * g,
            SLOTS * (k + 1) + SLOTS - 2,
        ),
    ];
    for (what, stream, frame_k, frame_after, last_slot) in cases {
        let (plain, _) = decode_with(&stream, TapOptions::default());
        let (dolby, seen) = decode_with(&stream, TapOptions::compat(JocCompat::Dolby));
        assert_eq!(
            (plain.splices, plain.seq_gaps),
            (0, 1),
            "{what}: the decode"
        );
        assert_eq!((dolby.splices, dolby.seq_gaps), (0, 1), "{what}: Dolby");
        for h in seen.of_frame(k - 1) {
            assert!((h.first - g).abs() < 1e-12, "{what}: frame {}", k - 1);
        }
        let mut slots = 0;
        for h in seen.of_frame(k) {
            let want = frame_k(h.ts, g);
            assert!(
                (h.first - want).abs() < 1e-12,
                "{what}: slot {} of the frame after the gap: {} != {want} (the history is not forgotten)",
                h.ts,
                h.first
            );
            slots += 1;
        }
        assert_eq!(slots, SLOTS, "{what}");
        for h in seen.of_frame(k + 1) {
            let want = frame_after(h.ts, g);
            assert!(
                (h.first - want).abs() < 1e-12,
                "{what}: frame {} slot {}: {} != {want}",
                k + 1,
                h.ts,
                h.first
            );
        }
        let end = reach_end(last_slot).expect("in the output") + 1;
        let regions = [first.clone(), gap_from..end];
        for (obj, (a, b)) in plain.objects.iter().zip(&dolby.objects).enumerate() {
            assert_eq!(
                differs_outside(a, b, &regions),
                None,
                "{what}: object {obj} outside {regions:?}"
            );
        }
        assert!(
            any_object_differs_at(&plain, &dolby, end - 1),
            "{what}: sample {} is the last the gap reaches, and it did not change",
            end - 1
        );
        assert_same_core_and_lfe(&plain, &dolby, what);
    }
}

/// Finding B2 of the round 8 review: where `standard` and `dolby` can part
/// around an event, when an object is not in the payload of the frame that
/// decides its history. `standard` forgets the history at the event and
/// holds the object at zero until a frame carries it again; `dolby` keeps
/// the history the object had. So the two part until that frame meets its
/// data point: its slot 22 when it is smooth (`J_m + 574`), its slot 23 when
/// it is steep at an offset it never reaches (`J_m + 638`). Every other
/// object keeps the bound of the event. From the constants, four streams,
/// object 0 the one left out, `J = 1536 k`, `k = 10`:
///
/// - a splice, object 0 absent from frames `k` and `k + 1`: to `J + 2 · 1536
///   + 574`, past the `J + 1536 + 574` of one absent frame;
/// - a splice, object 0 absent from frame `k` and steep at offset 25 in
///   `k + 1`: to `J + 1536 + 638`;
/// - a gap, object 0 absent from frames `k` and `k + 1`: to `J + 2 · 1536 +
///   574`, the others to `J + 574`;
/// - a run of zeros in frames 10 to 12, object 0 absent from the last: to
///   `J_13 + 574`, the others to `J_12 + 638`.
///
/// The first frame may differ as well (its own matrix, below 575); outside,
/// the decode to the bit, and the last sample of object 0's bound differs.
#[test]
fn dolby_compat_parts_until_an_absent_object_is_carried_again() {
    let k = SPLICE_FRAME;
    let first = 0..reach_end(SLOTS - 2).expect("in the output") + 1;
    let from = |f: usize| reach_start(SLOTS * f);
    // one past the last sample slot `ts` of frame `f` reaches
    let upto = |f: usize, ts: usize| reach_end(SLOTS * f + ts).expect("in the output") + 1;
    let in_the_middle = |g: u16| if g < 10 { g } else { g.saturating_sub(12) };
    let absent_in = |frames: &'static [usize]| {
        move |g: u16, spec: &mut PayloadSpec| {
            if frames.contains(&usize::from(g)) {
                spec.objects[0] = None;
            }
        }
    };
    let absent_then_steep = move |g: u16, spec: &mut PayloadSpec| {
        if usize::from(g) == k {
            spec.objects[0] = None;
        } else if usize::from(g) == k + 1
            && let Some(o) = spec.objects[0].as_mut()
        {
            o.slope = Slope::Steep;
            o.offsets_ts = vec![25];
        }
    };
    type Case = (&'static str, Source, (u64, u64), Range, Range);
    type Range = std::ops::Range<usize>;
    let cases: [Case; 4] = [
        (
            "a splice, object 0 absent from k and k + 1",
            selection_edited(restarting, absent_in(&[10, 11])),
            (1, 0),
            from(k)..upto(k + 2, SLOTS - 2),
            from(k)..upto(k, SLOTS - 1),
        ),
        (
            "a splice, object 0 absent from k and steep at 25 in k + 1",
            selection_edited(restarting, absent_then_steep),
            (1, 0),
            from(k)..upto(k + 1, SLOTS - 1),
            from(k)..upto(k, SLOTS - 1),
        ),
        (
            "a gap, object 0 absent from k and k + 1",
            selection_edited(skipping, absent_in(&[10, 11])),
            (0, 1),
            from(k)..upto(k + 2, SLOTS - 2),
            from(k)..upto(k, SLOTS - 2),
        ),
        (
            "a run of zeros, object 0 absent from its last frame",
            selection_edited(in_the_middle, absent_in(&[12])),
            (3, 0),
            from(k)..upto(k + 3, SLOTS - 2),
            from(k)..upto(k + 2, SLOTS - 1),
        ),
    ];
    let j = FRAME * k;
    assert_eq!(from(k), j - 1472);
    assert_eq!(cases[0].3.end, j + 2 * FRAME + 575);
    assert_eq!(cases[1].3.end, j + FRAME + 639);
    for (what, stream, events, absent, others) in cases {
        let (plain, _) = decode_with(&stream, TapOptions::default());
        let (dolby, _) = decode_with(&stream, TapOptions::compat(JocCompat::Dolby));
        assert_eq!((dolby.splices, dolby.seq_gaps), events, "{what}");
        for (obj, (a, b)) in plain.objects.iter().zip(&dolby.objects).enumerate() {
            let event = if obj == 0 { &absent } else { &others };
            let regions = [first.clone(), event.clone()];
            assert_eq!(
                differs_outside(a, b, &regions),
                None,
                "{what}: object {obj} outside {regions:?}"
            );
        }
        let last = absent.end - 1;
        assert!(
            plain.objects[0][last].to_bits() != dolby.objects[0][last].to_bits(),
            "{what}: object 0 at {last}, the last sample its bound reaches, did not change"
        );
        assert_same_core_and_lfe(&plain, &dolby, what);
    }
}

/// Findings B1 and B6 of the round 8 review: a dump records, frame by frame
/// and object by object, what decides whether the frame's last slot meets
/// its last data point -- the slope, the number of data points and the
/// offsets as coded (one-based), or `null` for an object the payload does not
/// carry and for a frame without a payload -- and the reading of the steep
/// switch, so that `tools/joc_discontinuity.py` refuses what it cannot
/// rebuild instead of guessing.
#[test]
fn a_dump_records_each_objects_slope_offsets_and_presence() {
    use oadec_engine::eac3_objects::tap_to_dir;
    let stream = carrier::with_containers(&carrier::fixture(FIXTURE_71), |g| {
        if g == 5 {
            return None;
        }
        let mut spec = PayloadSpec::selection(1, Quant::Fine, 7, g as u16);
        match g {
            2 => {
                for o in spec.objects.iter_mut().flatten() {
                    o.slope = Slope::Steep;
                    o.offsets_ts = vec![25];
                }
            }
            3 => spec.objects[1] = None,
            4 => {
                let o = spec.objects[0].as_mut().expect("object 0");
                o.slope = Slope::Steep;
                o.offsets_ts = vec![3, 17];
                let p = o.points[0].clone();
                o.points.push(p);
            }
            _ => {}
        }
        Some(carrier::emdf_container(&[(
            oadec_emdf::PAYLOAD_ID_JOC,
            &write_joc(&spec),
        )]))
    })
    .expect("the payload goes into the carrier");
    let stream = Source::memory("recorded", stream);
    let root = std::env::temp_dir().join(format!("oadec-joc-tap-records-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let read = |name: &str, opts: &Options| -> serde_json::Value {
        let dir = root.join(name);
        tap_to_dir(&stream, &dir, opts, TapOptions::default()).expect("the dump is written");
        serde_json::from_slice(&std::fs::read(dir.join("index.json")).unwrap()).unwrap()
    };
    let index = read("measured", &Options::default());
    assert_eq!(index["steep_reading"], "measured");
    assert_eq!(
        index["frame_object_fields"],
        serde_json::json!(["slope", "num_dpoints", "offset_ts_0", "offset_ts_1"])
    );
    let frames = index["frame_objects"].as_array().expect("frame_objects");
    assert_eq!(frames.len() as u64, index["frames"].as_u64().unwrap());
    let objects = index["objects"].as_u64().unwrap() as usize;
    let smooth = serde_json::json!(["smooth", 1, 0, 0]);
    for (f, frame) in frames.iter().enumerate() {
        if f == 5 {
            assert!(frame.is_null(), "frame 5 has no payload: {frame}");
            continue;
        }
        let frame = frame.as_array().expect("a frame with a payload");
        assert_eq!(frame.len(), objects, "frame {f}");
        for (o, record) in frame.iter().enumerate() {
            let want = match (f, o) {
                (2, _) => serde_json::json!(["steep", 1, 25, 0]),
                (3, 1) => serde_json::Value::Null,
                (4, 0) => serde_json::json!(["steep", 2, 3, 17]),
                _ => smooth.clone(),
            };
            assert_eq!(record, &want, "frame {f} object {o}");
        }
    }
    let printed = Options {
        steep_as_printed: true,
        ..Options::default()
    };
    assert_eq!(read("printed", &printed)["steep_reading"], "as-printed");
    std::fs::remove_dir_all(&root).unwrap();
}

/// Finding B5 of the round 8 review: the switches of `examples/joc_tap.rs`,
/// read by `tap_args` -- `--joc-compat` first, each rule switch over it, the
/// stream and the directory left -- and what it refuses, the round 7
/// `--splice-mute` among it.
#[test]
fn the_tap_example_reads_its_switches() {
    use oadec_engine::eac3_objects::tap_args;
    let parse = |args: &[&str]| {
        let mut args: Vec<String> = args.iter().map(|a| (*a).to_string()).collect();
        tap_args(&mut args).map(|(measure, dither)| (measure, dither, args))
    };
    let left = vec!["in.ec3".to_string(), "dir".to_string()];
    assert_eq!(
        parse(&["in.ec3", "dir"]),
        Ok((TapOptions::default(), true, left.clone()))
    );
    assert_eq!(
        parse(&["in.ec3", "--joc-compat", "dolby", "dir"]),
        Ok((TapOptions::compat(JocCompat::Dolby), true, left.clone()))
    );
    assert_eq!(
        parse(&[
            "--splice",
            "reset-ramp",
            "in.ec3",
            "dir",
            "--joc-compat",
            "dolby"
        ]),
        Ok((
            TapOptions {
                splice: SpliceRule::ResetRamp,
                ..TapOptions::compat(JocCompat::Dolby)
            },
            true,
            left.clone()
        ))
    );
    assert_eq!(
        parse(&[
            "in.ec3",
            "--gap",
            "reset-ramp",
            "--reset-banks",
            "--first-frame-own",
            "--clip-gain-own",
            "--leading-channels",
            "--no-dither",
            "--joc-compat",
            "standard",
            "dir",
        ]),
        Ok((
            TapOptions {
                reset_banks: true,
                first_frame: FirstFrame::OwnMatrix,
                clip_gain_start: ClipGainStart::OwnValue,
                splice: SpliceRule::ResetRamp,
                gap: GapRule::ResetRamp,
                leading_channels: true,
            },
            false,
            left
        ))
    );
    for (args, words) in [
        (
            &["in.ec3", "dir", "--splice-mute"][..],
            "--splice-mute is not a switch",
        ),
        (
            &["in.ec3", "dir", "--joc-compat"][..],
            "--joc-compat needs a value",
        ),
        (
            &["in.ec3", "dir", "--joc-compat", "dolbi"][..],
            "not one of the values",
        ),
        (
            &["in.ec3", "dir", "--splice", "mute"][..],
            "not one of the values",
        ),
        (
            &["in.ec3", "dir", "--gap", "mute"][..],
            "not one of the values",
        ),
    ] {
        match parse(args) {
            Err(e) => assert!(e.contains(words), "{args:?}: {e}"),
            Ok(parsed) => panic!("{args:?} read as {parsed:?}"),
        }
    }
}
