//! E-AC-3 streams with JOC that are cut, damaged or joined (round 19, P14):
//! one that begins inside a frame, payloads that are missing or not as long
//! as they say, and parts whose objects end, begin or are others.
//!
//! The streams are made of the frames of an authored scene. What is expected
//! of one comes from another stream of the same frames, or from its channels.

mod support;

use std::path::PathBuf;

use oadec_emdf::{PAYLOAD_ID_JOC, PAYLOAD_ID_OAMD};
use oadec_engine::api::{
    ObjectOptions, PcmBytes, PcmOptions, Source, VerifyOptions, decode_objects,
    decode_objects_with, decode_pcm, is_ac3_family, verify, verify_from,
};
use oadec_engine::eac3_objects::{DECODER_DELAY, JocCompat, joc_pcm};
use oadec_engine::integrity::Verdict;
use oadec_engine::object_stream::{
    ObjectEnd, ObjectEvent, ObjectSink, ObjectStopReason, ObjectStreamOptions, SinkResult,
    decode_object_reader,
};
use oadec_engine::output::{Container, PcmForm};
use oadec_engine::render::RenderTo;
use oadec_render::layout as layout_named;
use oadec_synth::oamd::{
    BlockTiming, ElementBody, ElementMd, InfoBlock, ObjectElement, Payload, Ramp, SampleOffset,
    Timing,
};
use support::carrier;
use support::joc_writer::{PayloadSpec, Quant, write_joc};

const SCENE: &str = "../oadec-cli/tests/fixtures/authored-scene.ec3";
/// Samples in a frame.
const FRAME: usize = 1536;
/// Frames of the scene the streams here are made of.
const FRAMES: usize = 24;
/// Bytes of a frame of the scene.
const BYTES: usize = 1792;

/// What one frame of a stream is made to be.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Part {
    /// As the scene has it.
    Whole,
    /// Its container has no JOC payload, and it still declares JOC.
    Missing,
    /// Its JOC payload has other matrices, and bytes its syntax does not
    /// account for.
    WrongSize,
    /// Its JOC payload is as the scene has it, and bytes of a container that
    /// does not open follow the one that does.
    Broken,
    /// It has neither payloads of objects nor the declaration.
    Flat,
    /// It has its payloads and does not declare them.
    Undeclared,
    /// Neither the payload nor the declaration, and its metadata is there.
    Unsaid,
    /// Its payload has another downmix configuration.
    Config,
    /// Its payloads are of eleven objects.
    Fewer,
    /// The payloads are as many objects as the scene has, at other gains and
    /// clip gains: [`Loud`] and [`Quiet`].
    Loud,
    Quiet,
    /// It has no container, and no declaration: no skip field, or one of
    /// other bytes.
    Bare,
    /// Its container does not open.
    Shut,
    /// It is not there.
    Gone,
    /// It fails its checksum.
    Damaged,
}
use Part::{
    Bare, Broken, Config, Damaged, Fewer, Flat, Gone, Loud, Missing, Quiet, Shut, Undeclared,
    Unsaid, Whole, WrongSize,
};

/// The matrices of `objects` objects, far louder than those of the scene.
fn matrices(dmx_config: u8, objects: usize, seq_count: u16) -> Vec<u8> {
    let gains = vec![vec![4.0; 5]; objects];
    write_joc(&PayloadSpec::dense_static(
        dmx_config,
        &gains,
        Quant::Coarse,
        2,
        seq_count,
    ))
}

/// The metadata of an LFE and `objects` objects.
fn metadata(objects: usize) -> Vec<u8> {
    let mut payload = Payload::dynamic(objects + 1);
    payload
        .elements
        .push(ElementMd::new(ElementBody::Object(ObjectElement {
            timing: Timing {
                sample_offset: SampleOffset::Bits(0),
                blocks: vec![BlockTiming {
                    offset_factor: 0,
                    ramp: Ramp::Bits(0),
                }],
            },
            reserved: None,
            objects: vec![vec![InfoBlock::inactive()]; objects + 1],
        })));
    payload.write().unwrap()
}

/// `frame` with the flag of the JOC extension cleared in its `addbsi`: the
/// bits that say two bytes follow, the flag, and the complexity index of 16.
fn undeclared(frame: &mut [u8]) {
    let bit = |at: usize| u32::from(frame[at / 8] >> (7 - at % 8) & 1);
    let field = |at: usize| (0..23).fold(0, |v, i| v << 1 | bit(at + i));
    let at = (40..200)
        .find(|&at| field(at) == 0b100_0001_0000_0001_0001_0000)
        .expect("the frame declares JOC");
    frame[(at + 14) / 8] &= !(0x80 >> ((at + 14) % 8));
    oadec_eac3::repair::fix_crcs(frame).expect("a frame");
}

/// The first frames of the scene, one made into each part.
fn stream(parts: &[Part]) -> Vec<u8> {
    let scene = carrier::fixture(SCENE);
    let scene = &scene[..parts.len() * BYTES];
    let own = |id| carrier::first_payloads(scene, id);
    let (joc, oamd) = (own(PAYLOAD_ID_JOC), own(PAYLOAD_ID_OAMD));
    let mut out = Vec::new();
    for (g, &part) in parts.iter().enumerate() {
        let frame = &scene[g * BYTES..(g + 1) * BYTES];
        let (own_joc, own_oamd) = (joc[g].as_deref().unwrap(), oamd[g].as_deref().unwrap());
        // the counter of the scene's own payload: ten bits after the header
        let seq = oadec_emdf::joc::Joc::parse(own_joc, Default::default())
            .unwrap()
            .seq_count;
        let made = |payloads: &[(u32, &[u8])], behind: &[u8]| {
            let mut container = carrier::emdf_container(payloads);
            container.extend_from_slice(behind);
            carrier::with_containers(frame, |_| Some(container.clone())).unwrap()
        };
        let whole = [(PAYLOAD_ID_OAMD, own_oamd), (PAYLOAD_ID_JOC, own_joc)];
        let mut bytes = match part {
            Gone => continue,
            Whole => frame.to_vec(),
            Damaged => {
                let mut frame = frame.to_vec();
                frame[BYTES - 3] ^= 1;
                frame
            }
            Undeclared => made(&whole, &[]),
            Missing | Unsaid => made(&whole[..1], &[]),
            Broken => made(&whole, &[0x58, 0x38, 0x7F, 0xFF, 0, 0]),
            Flat => made(&[(1, &[0; 4])], &[]),
            Bare | Shut => {
                let bytes = if part == Bare {
                    vec![0; g % 2 * 8]
                } else {
                    vec![0x58, 0x38, 0x7F, 0xFF, 0, 0]
                };
                carrier::with_containers(frame, |_| Some(bytes.clone())).unwrap()
            }
            Loud | Quiet => {
                let (gain, clipgain_x) = if part == Loud { (2.0, 5) } else { (0.5, 4) };
                let gains = vec![vec![gain; 5]; 15];
                let mut joc = PayloadSpec::dense_static(3, &gains, Quant::Coarse, 2, seq);
                joc.clipgain_x = clipgain_x;
                if part == Quiet {
                    // an object that is not there is silent
                    joc.objects[4] = None;
                }
                let joc = write_joc(&joc);
                // nothing moves: a render goes from place to place in a ramp
                let still = oamd[0].as_deref().unwrap();
                made(&[(PAYLOAD_ID_OAMD, still), (PAYLOAD_ID_JOC, &joc)], &[])
            }
            WrongSize => {
                // with a count that is not the next either
                let mut joc = matrices(3, 15, 500);
                joc.extend([0; 3]);
                made(&[whole[0], (PAYLOAD_ID_JOC, &joc)], &[])
            }
            Config => made(&[whole[0], (PAYLOAD_ID_JOC, &matrices(0, 15, seq))], &[]),
            Fewer => {
                let (oamd, joc) = (metadata(11), matrices(3, 11, seq));
                made(&[(PAYLOAD_ID_OAMD, &oamd), (PAYLOAD_ID_JOC, &joc)], &[])
            }
        };
        if matches!(part, Flat | Bare | Undeclared | Unsaid) {
            undeclared(&mut bytes);
        }
        out.extend(bytes);
    }
    out
}

/// The scene with `part` at each of `at`.
fn with(part: Part, at: impl IntoIterator<Item = usize>) -> Vec<Part> {
    let mut parts = vec![Whole; FRAMES];
    for g in at {
        parts[g] = part;
    }
    parts
}

fn options() -> ObjectOptions {
    let mut options = ObjectOptions::default();
    // the sequence of the dither would run on over a cut
    options.core.dither = false;
    options
}

/// What an object output wrote and said.
struct Set {
    partial: bool,
    /// The samples, an element or a loudspeaker a column.
    rows: Vec<Vec<f64>>,
    metadata: String,
    said: String,
    verdict: Verdict,
    missing: usize,
}

impl Set {
    fn says(&self, text: &str) {
        assert!(self.said.contains(text), "{text:?} in {}", self.said);
    }

    fn is_silent_about(&self, text: &str) {
        assert!(!self.said.contains(text), "{text:?} in {}", self.said);
    }
}

fn written(tag: &str, bytes: &[u8], options: &ObjectOptions) -> Set {
    written_as(tag, bytes, options, JocCompat::default())
}

fn written_as(tag: &str, bytes: &[u8], options: &ObjectOptions, compat: JocCompat) -> Set {
    let dir: PathBuf =
        std::env::temp_dir().join(format!("oadec-r19-parts-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut said = Vec::new();
    let source = Source::memory(tag, bytes.to_vec());
    let out = dir.join("set");
    let objects = if compat == JocCompat::default() {
        decode_objects(&source, &out, options, &mut said)
    } else {
        decode_objects_with(&source, &out, options, compat, &mut said)
    };
    let objects = objects.unwrap_or_else(|e| panic!("{tag}: {e:#}"));
    objects.print_summary(&mut said).unwrap();
    let findings = objects.findings().unwrap();
    findings.report(&mut said).unwrap();
    let mut set = Set {
        partial: false,
        rows: Vec::new(),
        metadata: String::new(),
        said: String::from_utf8(said).unwrap(),
        verdict: findings.verdict(),
        missing: findings.missing().len(),
    };
    for entry in std::fs::read_dir(&dir).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_str().unwrap();
        set.partial |= name.contains(".partial");
        let file = std::fs::read(&path).unwrap();
        if name.ends_with(".metadata") {
            set.metadata = String::from_utf8(file).unwrap();
        } else if name.ends_with(".audio") {
            let columns = u32::from_be_bytes(file[44..48].try_into().unwrap()) as usize;
            assert_eq!(&file[52..56], b"data");
            let sample =
                |s: &[u8]| f64::from(i32::from_be_bytes([s[0], s[1], s[2], 0])) / 2f64.powi(31);
            let samples = file[68..].as_chunks::<3>().0.iter();
            let samples: Vec<f64> = samples.map(|s| sample(s)).collect();
            set.rows = samples.chunks_exact(columns).map(<[f64]>::to_vec).collect();
        } else if options.render.is_some() {
            set.rows = floats(&file);
        }
    }
    std::fs::remove_dir_all(&dir).unwrap();
    set
}

/// The rows of six 32-bit floats.
fn floats(bytes: &[u8]) -> Vec<Vec<f64>> {
    let samples = bytes.as_chunks::<4>().0.iter();
    let samples: Vec<f64> = samples.map(|s| f64::from(f32::from_le_bytes(*s))).collect();
    samples
        .as_chunks::<6>()
        .0
        .iter()
        .map(|row| row.to_vec())
        .collect()
}

fn damf(tag: &str, bytes: &[u8]) -> Set {
    written(tag, bytes, &options())
}

fn metadata_only(tag: &str, bytes: &[u8]) -> Set {
    let options = ObjectOptions {
        metadata_only: true,
        ..ObjectOptions::default()
    };
    written(tag, bytes, &options)
}

/// The render to 5.1.
fn render(tag: &str, bytes: &[u8]) -> Set {
    render_as(tag, bytes, JocCompat::default())
}

fn render_as(tag: &str, bytes: &[u8], compat: JocCompat) -> Set {
    let layout = layout_named("5.1").unwrap();
    let options = ObjectOptions {
        render: Some(RenderTo::speakers(layout, PcmForm::of(Container::Pcm))),
        ..options()
    };
    written_as(tag, bytes, &options, compat)
}

/// The channels as coded, in the order of the render, without the delay of
/// the decoder.
fn channels(bytes: &[u8]) -> Vec<Vec<f64>> {
    let options = PcmOptions {
        dither: false,
        drop_decoder_delay: true,
        ..PcmOptions::default()
    };
    let mut sink = PcmBytes::default();
    let source = Source::memory("channels", bytes.to_vec());
    decode_pcm(&source, &options, &mut sink, &mut std::io::sink()).unwrap();
    floats(&sink.bytes)
}

/// How many findings `verify` has of each rule, and whether it is clean.
fn told(bytes: &[u8]) -> (Vec<(String, u64)>, bool) {
    let source = Source::memory("told", bytes.to_vec());
    let report = verify(&source, &VerifyOptions::default()).unwrap();
    let json = report.json().unwrap().unwrap();
    let rules = json["diagnostics"]["rules"].as_array().unwrap().iter();
    let rules = rules
        .map(|r| {
            (
                r["id"].as_str().unwrap().to_string(),
                r["count"].as_u64().unwrap(),
            )
        })
        // the containers written here have no protection word, and the
        // scene's own have one
        .filter(|(id, _)| !id.starts_with("emdf.protection_"))
        .collect();
    (rules, report.clean())
}

/// [`told`] of a stream with these findings alone, none of which is let pass.
fn tells(parts: &[Part], rules: &[(&str, u64)]) {
    let (found, clean) = told(&stream(parts));
    let mut rules: Vec<_> = rules.iter().map(|&(id, n)| (id.to_string(), n)).collect();
    let mut found = found;
    found.sort();
    rules.sort();
    assert_eq!(found, rules, "{parts:?}");
    // a gap alone is a warning: the stream may have been cut on purpose
    let faults = rules.iter().any(|(id, _)| id != "joc.sequence_gap");
    assert_eq!(clean, !faults, "{parts:?}");
}

/// The largest difference of two outputs over `rows`.
fn apart(a: &[Vec<f64>], b: &[Vec<f64>], rows: std::ops::Range<usize>) -> f64 {
    let pairs = a[rows.clone()].iter().zip(&b[rows]);
    pairs
        .flat_map(|(a, b)| a.iter().zip(b).map(|(a, b)| (a - b).abs()))
        .fold(0.0, f64::max)
}

struct Unheard;

impl ObjectSink for Unheard {
    fn on_event(&mut self, _: ObjectEvent<'_>) -> SinkResult {
        Ok(())
    }
}

/// Where the reader of a stream of objects ends.
fn read(parts: &[Part]) -> ObjectEnd {
    let bytes = stream(parts);
    decode_object_reader(&bytes[..], &ObjectStreamOptions::default(), &mut Unheard).unwrap()
}

#[test]
fn a_stream_cut_inside_a_frame_is_decoded_from_the_next_one() {
    let scene = stream(&[Whole; FRAMES]);
    let from_the_second = damf("from-second", &scene[BYTES..]);
    let mut led = vec![0; 100];
    led.extend(&scene);
    for (tag, bytes, skipped, expected) in [
        ("one", &scene[1..], BYTES - 1, &from_the_second),
        ("inside", &scene[700..], BYTES - 700, &from_the_second),
        ("led", &led[..], 100, &damf("sound", &scene)),
    ] {
        let source = Source::memory(tag, bytes.to_vec());
        assert!(is_ac3_family(&source).unwrap(), "{tag}");
        let options = VerifyOptions::default();
        let of_a_file = verify(&source, &options).unwrap();
        let as_it_comes = verify_from(tag, bytes, &options, None).unwrap();
        for report in [&of_a_file, &as_it_comes] {
            assert!(!report.clean(), "{tag}");
            let json = report.json().unwrap().unwrap();
            assert_eq!(json["failures"]["skipped_bytes"], skipped, "{tag}");
        }
        let set = damf(tag, bytes);
        assert!(set.rows == expected.rows, "{tag}");
        assert_eq!(set.metadata, expected.metadata, "{tag}");
        assert_eq!(set.verdict, Verdict::Faulty, "{tag}");
        set.says(&format!("{skipped} bytes"));
    }
}

/// The frames of a short file are fewer than a chain, and end where it ends.
#[test]
fn a_short_file_cut_inside_a_frame_is_a_stream() {
    let scene = stream(&[Whole; 4]);
    let family = |bytes: &[u8]| is_ac3_family(&Source::memory("short", bytes.to_vec())).unwrap();
    assert!(family(&scene[700..]), "three frames");
    assert!(family(&scene[BYTES + 700..]), "two");
    assert!(!family(&scene[2 * BYTES + 700..]), "one says nothing");
    assert!(!family(&scene[700..4 * BYTES - 1]), "not to the end");
}

#[test]
fn bytes_that_only_hold_a_sync_word_are_no_stream() {
    let scene = stream(&[Whole; FRAMES]);
    // two frames, and then something else
    let mut broken = vec![0; 10];
    broken.extend(&scene[..2 * BYTES]);
    broken.extend([0; 5000]);
    // the frames of a file format are not one run of bytes
    let mut boxed = b"\0\0\0\x18ftypisom\0\0\0\0isomdby1".to_vec();
    boxed.extend(&scene);
    for (tag, bytes) in [("broken", broken), ("boxed", boxed)] {
        let source = Source::memory(tag, bytes);
        assert!(!is_ac3_family(&source).unwrap(), "{tag}");
    }
}

#[test]
fn a_payload_that_is_not_as_long_as_it_says_is_not_used() {
    let wrong = stream(&with(WrongSize, [10]));
    let missing = stream(&with(Missing, [10]));
    let sound = damf("size-sound", &stream(&[Whole; FRAMES]));
    let (held, set) = (damf("size-held", &missing), damf("size-wrong", &wrong));
    // the matrices of the frame before hold, as where there is no payload
    assert!(set.rows == held.rows);
    assert_eq!(set.metadata, sound.metadata);
    assert_eq!(set.verdict, Verdict::Faulty);
    set.says("1 JOC payloads whose declared size was wrong");
    set.is_silent_about("without the JOC payload");
    // the objects in memory are of the same matrices
    let objects = |bytes: &[u8]| {
        let source = Source::memory("objects", bytes.to_vec());
        joc_pcm(&source, &options()).unwrap().objects
    };
    assert!(objects(&wrong) == objects(&missing));
    tells(&with(WrongSize, [10]), &[("joc.size_mismatch", 1)]);
}

#[test]
fn an_output_opens_at_the_first_payload_that_is_used() {
    let set = damf("size-first", &stream(&with(WrongSize, [0])));
    let from_the_second = damf("size-second", &stream(&with(Gone, [0])));
    assert_eq!(set.verdict, Verdict::Faulty);
    let end = set.rows.len();
    assert_eq!(end, from_the_second.rows.len() + FRAME);
    // past the ramp of the first frame and the overlap of the core
    let same = apart(
        &set.rows[FRAME..],
        &from_the_second.rows,
        2 * FRAME..end - FRAME,
    );
    assert!(same < 1e-6, "{same}");
}

#[test]
fn a_missing_payload_is_told_and_leaves_no_gap_in_the_count() {
    let sound = damf("missing-sound", &stream(&[Whole; FRAMES]));
    for (tag, at) in [("one", 10..11), ("three", 10..13)] {
        let parts = with(Missing, at.clone());
        let set = damf(&format!("missing-{tag}"), &stream(&parts));
        set.says(&format!(
            "{} frames without the JOC payload the programme carries",
            at.len()
        ));
        assert_eq!((set.verdict, set.missing), (Verdict::Faulty, 0));
        assert!(!set.partial);
        set.is_silent_about("did not follow the previous one");
        assert_eq!(set.metadata, sound.metadata);
        // the payload after it goes on from the one before: a splice would
        // begin its matrices anew
        let settled = (at.end + 2) * FRAME..sound.rows.len();
        assert_eq!(apart(&set.rows, &sound.rows, settled), 0.0, "{tag}");
        tells(&parts, &[("joc.missing_payload", at.len() as u64)]);
    }
}

#[test]
fn a_frame_that_is_not_there_is_still_a_gap() {
    let mut parts = with(Gone, [11]);
    let gone = damf("gap", &stream(&parts));
    assert_eq!(gone.missing, 1);
    tells(&parts, &[("joc.sequence_gap", 1)]);
    // beside a payload that is missing too
    parts[10] = Missing;
    let both = damf("gap-missing", &stream(&parts));
    assert_eq!(both.missing, 1);
    both.says("1 frames without the JOC payload");
    tells(
        &parts,
        &[("joc.missing_payload", 1), ("joc.sequence_gap", 1)],
    );
}

#[test]
fn a_second_container_that_does_not_open_is_told() {
    let set = damf("broken", &stream(&with(Broken, [10, 12])));
    set.says("2 EMDF containers beside another that did not open");
    assert_eq!(set.verdict, Verdict::Faulty);
    assert!(set.rows == damf("broken-sound", &stream(&[Whole; FRAMES])).rows);
    tells(&with(Broken, [10, 12]), &[("emdf.broken_container", 2)]);
    // the only one of its frame is missing, and not broken beside another
    let (found, _) = told(&stream(&with(Shut, [10])));
    assert!(!found.is_empty());
    assert!(
        found.iter().all(|(id, _)| id != "emdf.broken_container"),
        "{found:?}"
    );
}

/// A change of what the objects are ends every output of one layout, with
/// audio and without, at the same sample.
#[test]
fn an_output_of_objects_ends_where_they_are_others() {
    for (tag, part, what, why, reason, rules) in [
        (
            "config",
            Config,
            "the JOC layout changed from 15 objects over 5 downmix channels (config 3) to 15 \
             objects over 5 downmix channels (config 0)",
            "the JOC layout",
            ObjectStopReason::JocMapping,
            &[("joc.program_change", 1)][..],
        ),
        (
            "count",
            Fewer,
            "the JOC layout changed from 15 objects over 5 downmix channels (config 3) to 11 \
             objects over 5 downmix channels (config 3)",
            "the JOC layout",
            ObjectStopReason::JocMapping,
            &[
                ("joc.program_change", 1),
                ("bsi.complexity_index", FRAMES as u64 - 10),
                ("oamd.unusable", FRAMES as u64 - 10),
            ],
        ),
        (
            "flat",
            Flat,
            "the JOC objects end, and the channels go on alone",
            "the JOC objects end",
            ObjectStopReason::JocEnded,
            &[("joc.program_change", 1)],
        ),
    ] {
        let parts = with(part, 10..FRAMES);
        let bytes = stream(&parts);
        let (full, only) = (
            damf(&format!("{tag}-full"), &bytes),
            metadata_only(&format!("{tag}-only"), &bytes),
        );
        let end = 10 * FRAME - DECODER_DELAY;
        assert_eq!(full.rows.len(), end, "{tag}");
        for set in [&full, &only] {
            assert!(set.partial, "{tag}: {}", set.said);
            assert_eq!(set.verdict, Verdict::Faulty, "{tag}");
            set.says(&format!(
                "stopped at frame group 10: {what}, which one output cannot follow; {end} \
                 samples written"
            ));
            set.says(&format!(
                "mid-stream configuration change ({why}); the output ends there"
            ));
        }
        assert_eq!(full.metadata, only.metadata, "{tag}");
        // up to there it is the scene's
        let sound = damf(&format!("{tag}-sound"), &stream(&[Whole; 10]));
        assert!(full.rows == sound.rows, "{tag}");
        assert_eq!(full.metadata, sound.metadata, "{tag}");
        let source = Source::memory(tag, bytes);
        let in_memory = joc_pcm(&source, &options()).unwrap();
        assert_eq!(in_memory.objects[0].len(), end, "{tag}");
        let ObjectEnd::Stopped { change, .. } = read(&parts) else {
            panic!("{tag}: the reader goes on");
        };
        assert_eq!(change.reason, reason, "{tag}");
        tells(&parts, rules);
    }
}

/// The last frame comes out of the decoder only as the stream ends.
#[test]
fn objects_that_end_with_the_last_frame_end_the_output_too() {
    let last = FRAMES - 1;
    let set = damf("last", &stream(&with(Flat, [last])));
    set.says(&format!(
        "stopped at frame group {last}: the JOC objects end"
    ));
    assert!(set.partial);
    assert_eq!(set.rows.len(), last * FRAME - DECODER_DELAY);
}

/// A render plays the channels where there are no objects, each at its own
/// loudspeaker, and nothing is lost where the one follows the other.
#[test]
fn a_render_plays_the_channels_of_a_part_without_objects() {
    let mut parts = with(Flat, 8..16);
    let bytes = stream(&parts);
    let set = render("flat", &bytes);
    let sound = render("flat-sound", &stream(&[Whole; FRAMES]));
    let coded = channels(&bytes);
    assert_eq!((set.verdict, set.partial), (Verdict::Clean, false));
    set.says("frame group 8: the JOC objects end, and the channels go on alone");
    set.says("frame group 16: JOC objects begin after channels alone");
    assert_eq!(set.rows.len(), sound.rows.len());
    let begin = 8 * FRAME - DECODER_DELAY;
    let end = 16 * FRAME - DECODER_DELAY;
    // the objects up to the frame, then the channels, and over the overlap of
    // the transform both
    // the filter banks reach a little over the frame
    assert!(apart(&set.rows, &sound.rows, 0..begin) < 1e-6);
    let flat = apart(&set.rows, &coded, begin + DECODER_DELAY..end);
    assert!(flat < 1e-6, "{flat}");
    let other = apart(&set.rows, &sound.rows, begin + DECODER_DELAY..end);
    assert!(other > 1e-3, "the objects are other samples: {other}");
    for (row, ((set, objects), channels)) in set
        .rows
        .iter()
        .zip(&sound.rows)
        .zip(&coded)
        .enumerate()
        .skip(begin)
        .take(DECODER_DELAY)
    {
        let part = ((row - begin) as f64 + 0.5) / DECODER_DELAY as f64;
        for ((set, o), c) in set.iter().zip(objects).zip(channels) {
            let expected = o * (1.0 - part) + c * part;
            assert!(
                (set - expected).abs() < 1e-6,
                "row {row}: {set}, {expected}"
            );
        }
    }
    // and the objects again, without a hole or a ramp from silence
    let after = end + 2 * FRAME..sound.rows.len();
    assert_eq!(apart(&set.rows, &sound.rows, after), 0.0);
    let level = |rows: &[Vec<f64>]| {
        let sum: f64 = rows.iter().flatten().map(|x| x * x).sum();
        10.0 * (sum / rows.len() as f64).log10()
    };
    for at in (end..end + 2 * FRAME).step_by(256) {
        let (one, two) = (
            level(&set.rows[at..at + 256]),
            level(&sound.rows[at..at + 256]),
        );
        assert!((one - two).abs() < 3.0, "{one} and {two} dB at {at}");
    }
    tells(&parts, &[("joc.program_change", 2)]);
    // a part of one frame, and one to the end of the stream
    parts = with(Flat, (8..9).chain(20..FRAMES));
    let bytes = stream(&parts);
    let (set, coded) = (render("flat-twice", &bytes), channels(&bytes));
    let last = 20 * FRAME..set.rows.len();
    assert!(apart(&set.rows, &coded, last) < 1e-6);
    let between = 11 * FRAME..20 * FRAME - DECODER_DELAY;
    assert!(apart(&set.rows, &sound.rows, between) < 1e-6);
    tells(&parts, &[("joc.program_change", 3)]);
}

/// The channels play at the level they are coded at, whatever clip gain the
/// objects had, and the objects that begin again have their own matrices at
/// once: nothing is left of those before.
#[test]
fn neither_part_of_a_render_has_the_gains_of_the_other() {
    let mut parts = vec![Loud; 8];
    parts.extend([Bare; 8]);
    parts.extend([Quiet; 8]);
    let bytes = stream(&parts);
    let coded = channels(&bytes);
    let (begin, end) = (8 * FRAME - DECODER_DELAY, 16 * FRAME - DECODER_DELAY);
    for compat in [JocCompat::Dolby, JocCompat::Standard] {
        let set = render_as("gains", &bytes, compat);
        let quiet = render_as("gains-quiet", &stream(&[Quiet; FRAMES]), compat);
        assert_eq!(set.verdict, Verdict::Clean, "{}", set.said);
        let flat = apart(&set.rows, &coded, begin + DECODER_DELAY..end);
        assert!(flat < 1e-6, "{compat:?}: {flat}");
        // past the crossfade nothing is left of the matrices before, and
        // nothing comes in from silence
        let after = end + DECODER_DELAY..set.rows.len();
        assert_eq!(apart(&set.rows, &quiet.rows, after), 0.0, "{compat:?}");
    }
    // frames of channels owe no container
    tells(&parts, &[("joc.program_change", 2)]);
}

/// The count of the objects that begin again has nothing to do with that of
/// the ones before.
#[test]
fn a_count_that_begins_anew_after_channels_alone_leaves_no_gap() {
    let mut parts = with(Whole, []);
    parts[8..16].fill(Flat);
    let mut bytes = stream(&parts[..16]);
    bytes.extend(&stream(&[Whole; FRAMES])[3 * BYTES..]);
    let set = render("anew", &bytes);
    assert_eq!((set.verdict, set.missing), (Verdict::Clean, 0));
    let (found, _) = told(&bytes);
    assert_eq!(found, [("joc.program_change".to_string(), 2)]);
}

/// A render has one layout of objects as every output does.
#[test]
fn a_render_ends_where_the_objects_are_others() {
    for (tag, part) in [("render-config", Config), ("render-count", Fewer)] {
        let set = render(tag, &stream(&with(part, 10..FRAMES)));
        set.says("stopped at frame group 10: the JOC layout changed");
        set.says("which a render cannot follow");
        assert_eq!(set.verdict, Verdict::Faulty, "{tag}");
        assert!(set.partial, "{tag}");
        assert_eq!(set.rows.len(), 10 * FRAME - DECODER_DELAY, "{tag}");
    }
}

/// Damage beside the place does not say that the objects end.
#[test]
fn a_damaged_frame_does_not_end_the_objects() {
    let set = damf("damaged", &stream(&with(Damaged, [10, 11])));
    assert!(!set.partial, "{}", set.said);
    set.is_silent_about("the JOC objects end");
    set.is_silent_about("without the JOC payload");
    assert_eq!(set.missing, 0);
}

/// A payload no frame declares is used and told of; where payloads end in
/// such a stream only their number says so.
#[test]
fn payloads_that_nothing_declares_are_used_and_told() {
    let parts = [Undeclared; FRAMES];
    let set = damf("undeclared", &stream(&parts));
    assert!(set.rows == damf("undeclared-sound", &stream(&[Whole; FRAMES])).rows);
    tells(&parts, &[("joc.undeclared", FRAMES as u64)]);
    let mut parts = vec![Undeclared; 60];
    parts[5..52].fill(Unsaid);
    let held = damf("undeclared-held", &stream(&parts));
    assert!(!held.partial);
    held.says("47 frames without the JOC payload");
    parts[52] = Unsaid;
    let ended = damf("undeclared-ended", &stream(&parts));
    assert!(ended.partial);
    ended.says("stopped at frame group 52: the JOC objects end");
}

/// The complexity index is held to the metadata of its own frame.
#[test]
fn the_complexity_index_is_of_its_frame_and_not_of_the_first() {
    // the first frame alone has fewer objects than every frame declares
    tells(
        &with(Fewer, [0]),
        &[
            ("bsi.complexity_index", 1),
            ("joc.program_change", 1),
            // held to the programme of the first payload
            ("oamd.unusable", FRAMES as u64 - 1),
        ],
    );
}
