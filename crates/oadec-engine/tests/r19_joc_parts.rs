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
    ObjectOptions, OnCrcError, PcmBytes, PcmOptions, Source, VerifyOptions, Warp, decode_objects,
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
    BasicInfo, Bed, BlockTiming, Coords, ElementBody, ElementMd, GainCode, InfoBlock, MixedProgram,
    ObjectElement, Payload, Position, Program, Ramp, RawBits, RenderInfo, SampleOffset, SizedBlock,
    Timing, TrimElement,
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
    /// As [`WrongSize`], of another downmix configuration.
    WrongConfig,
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
    /// The objects beside a bed are at the back on the left, or in front on
    /// the right from 320 samples into the frame on, over a ramp of a frame;
    /// or nothing says where they are. The matrices of all are the same.
    Back,
    Front,
    Placeless,
    /// As [`Back`], and its metadata has every element silent, the bed too.
    Off,
    /// As [`Back`], and its metadata turns the trims off, distributes the bed,
    /// or asks for no warping.
    Untrimmed,
    Spread,
    Unwarped,
    /// Its payload is one of `Config` whose extension is reserved.
    Reserved,
    /// A payload that is not as long as it says, and the scene's own behind it.
    Twice,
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
    Back, Bare, Broken, Config, Damaged, Fewer, Flat, Front, Gone, Loud, Missing, Off, Placeless,
    Quiet, Reserved, Shut, Spread, Twice, Undeclared, Unsaid, Untrimmed, Unwarped, Whole,
    WrongConfig, WrongSize,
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

/// The metadata of a 5.1 bed, turned down, and ten objects at one place:
/// across, 0 to 62 from the left, and to the back, 0 to 62, after `offset`
/// steps of 32 samples and over a ramp of a frame.
fn placed(x: u8, y: u8, offset: u8) -> Vec<u8> {
    programme(x, y, offset, Whole)
}

/// [`placed`], with what `part` has of its own.
fn programme(x: u8, y: u8, offset: u8, part: Part) -> Vec<u8> {
    let mut payload = Payload::dynamic(16);
    payload.program = Program::Mixed(MixedProgram {
        content_description: 0b1010,
        bed_chan_distribute: part == Spread,
        beds: vec![Bed::Standard(0b11_1100_0000)],
        isf_idx: 0,
        dynamic_objects: 10,
        reserved: SizedBlock {
            data: RawBits::default(),
            size: None,
        },
    });
    let position = Position {
        coords: Coords::Absolute {
            x,
            y,
            z_positive: true,
            z: 0,
        },
        distance: None,
    };
    let render = RenderInfo {
        position: Some(position),
        ..RenderInfo::CENTRE
    };
    let mut objects = vec![vec![InfoBlock::full(BasicInfo::UNITY, render)]; 16];
    let bed = BasicInfo {
        gain: Some(GainCode::Bits(20)),
        ..BasicInfo::UNITY
    };
    objects[..6].fill(vec![InfoBlock::bed(bed)]);
    if part == Off {
        objects.fill(vec![InfoBlock::inactive()]);
    }
    payload
        .elements
        .push(ElementMd::new(ElementBody::Object(ObjectElement {
            timing: Timing {
                sample_offset: SampleOffset::Zero,
                blocks: vec![BlockTiming {
                    offset_factor: offset,
                    ramp: Ramp::Code(2),
                }],
            },
            reserved: None,
            objects,
        })));
    // the warp mode of an output that is told none, and the trims off; or no
    // warp, and the trims there are without this element
    let trims = match part {
        Untrimmed => Some((1, 1)),
        Unwarped => Some((0, 0)),
        _ => None,
    };
    if let Some((warp_mode, global_trim_mode)) = trims {
        payload
            .elements
            .push(ElementMd::new(ElementBody::Trim(TrimElement {
                warp_mode,
                reserved: 0,
                global_trim_mode,
                configs: Vec::new(),
                disable_per_object: None,
            })));
    }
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
            WrongSize | WrongConfig => {
                // with a count that is not the next either
                let dmx_config = if part == WrongSize { 3 } else { 0 };
                let mut joc = matrices(dmx_config, 15, 500);
                joc.extend([0; 3]);
                made(&[whole[0], (PAYLOAD_ID_JOC, &joc)], &[])
            }
            Config => made(&[whole[0], (PAYLOAD_ID_JOC, &matrices(0, 15, seq))], &[]),
            Reserved => {
                let gains = vec![vec![0.5; 5]; 15];
                let mut joc = PayloadSpec::dense_static(0, &gains, Quant::Coarse, 2, seq);
                joc.ext_config = 1;
                made(&[whole[0], (PAYLOAD_ID_JOC, &write_joc(&joc))], &[])
            }
            Twice => {
                let mut joc = matrices(3, 15, 500);
                joc.extend([0; 3]);
                made(&[whole[0], (PAYLOAD_ID_JOC, &joc), whole[1]], &[])
            }
            Back | Front | Placeless | Off | Untrimmed | Spread | Unwarped => {
                let gains = vec![vec![0.5; 5]; 15];
                let joc = write_joc(&PayloadSpec::dense_static(3, &gains, Quant::Coarse, 2, seq));
                let joc = (PAYLOAD_ID_JOC, &joc[..]);
                match part {
                    Back => made(&[(PAYLOAD_ID_OAMD, &placed(0, 62, 0)), joc], &[]),
                    Front => made(&[(PAYLOAD_ID_OAMD, &placed(62, 0, 10)), joc], &[]),
                    Placeless => made(&[joc], &[]),
                    _ => made(&[(PAYLOAD_ID_OAMD, &programme(0, 62, 0, part)), joc], &[]),
                }
            }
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
    /// What the report says of the samples made with silence after the end.
    tail: Option<u64>,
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
        tail: source.record().delivery().flushed_tail,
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
    // nor does the output or `verify` take another layout from it
    let other = damf("size-other", &stream(&with(WrongConfig, [10])));
    assert!(other.rows == held.rows && !other.partial, "{}", other.said);
    tells(&with(WrongConfig, [10]), &[("joc.size_mismatch", 1)]);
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
    let end = 16 * FRAME;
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

/// The report has the samples at the end of a render that come out of the
/// filter banks with silence after the stream: those the same stream has
/// otherwise where it goes on. Channels that are decoded at the end are none.
#[test]
fn the_tail_of_a_render_is_of_its_objects_alone() {
    let ends = |of: &[(Part, usize)]| -> Vec<Part> {
        let parts = of.iter();
        parts
            .flat_map(|&(part, n)| std::iter::repeat_n(part, n))
            .collect()
    };
    for (parts, tail) in [
        (ends(&[(Back, 8)]), 1217),
        (ends(&[(Back, 7), (Flat, 1)]), 0),
        (ends(&[(Back, 4), (Flat, 4)]), 0),
        // objects again that nothing has said the place of
        (ends(&[(Back, 4), (Flat, 3), (Placeless, 1)]), 0),
        // from the first sample of the last frame but the 256 of the decoder,
        // and from 320 samples behind it
        (ends(&[(Back, 4), (Flat, 3), (Back, 1)]), 1217),
        (ends(&[(Back, 4), (Flat, 3), (Front, 1)]), 960),
        (ends(&[(Back, 4), (Flat, 2), (Front, 2)]), 1217),
    ] {
        let set = render("tail", &stream(&parts));
        // the last frame once more
        let on = [&parts[..], &parts[parts.len() - 1..]].concat();
        let on = render("tail-on", &stream(&on));
        let same = set.rows.iter().zip(&on.rows).take_while(|(a, b)| a == b);
        let other = set.rows.len() - same.count();
        assert_eq!(set.tail, (tail > 0).then_some(tail), "{parts:?}, {other}");
        // the first of them hardly have a part in the filters
        let tail = tail as usize;
        assert!(
            (tail.saturating_sub(256)..=tail).contains(&other),
            "{parts:?}: {other}"
        );
    }
    // the objects of a DAMF set end where the channels begin
    let set = damf("tail-damf", &stream(&ends(&[(Back, 4), (Flat, 4)])));
    assert_eq!((set.partial, set.tail), (true, Some(1217)));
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
    let (begin, end) = (8 * FRAME - DECODER_DELAY, 16 * FRAME);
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

/// Objects that begin again are at the place their own metadata gives them,
/// from the sample it is for: nothing of them is heard where the objects before
/// the channels were, none of them is on the way from there, and the channels
/// play up to that sample.
#[test]
fn objects_that_begin_again_are_where_their_own_metadata_has_them() {
    // at another place, for as long as nothing has said it, at the one the
    // objects had before, and after objects that were silent
    for (before, part, unsaid, first) in [
        (Back, Front, 0, 320),
        (Back, Front, 1, 320),
        (Back, Front, 3, 320),
        (Back, Back, 0, 0),
        (Off, Front, 0, 320),
        (Off, Back, 0, 0),
    ] {
        // the same frames as a stream of their own, and behind channels
        let mut own = [part; 8];
        own[..unsaid].fill(Placeless);
        let mut parts = vec![before; 8];
        parts.extend([Flat; 8]);
        parts.extend(own);
        let bytes = stream(&parts);
        let set = render(&format!("place-{unsaid}"), &bytes);
        assert_eq!(set.verdict, Verdict::Clean, "{}", set.said);
        let coded = channels(&bytes);
        let begin = (16 + unsaid) * FRAME;
        let ahead = stream(&parts[..16 + unsaid]).len();
        let own = render(&format!("own-{unsaid}"), &bytes[ahead..]);
        let before = 8 * FRAME..begin + first;
        assert!(apart(&set.rows, &coded, before) < 1e-6, "{unsaid}");
        // no row of silence: 961 of them would be a splice of the counter
        let around = &set.rows[15 * FRAME..begin + 2 * FRAME];
        assert!(around.iter().all(|row| row.iter().any(|&x| x != 0.0)));
        for (row, own) in own.rows.iter().enumerate().skip(first) {
            // a stream of its own comes in from silence, over the ramp
            let ramp = ((row - first) as f64 / FRAME as f64).min(1.0);
            if ramp == 0.0 {
                continue;
            }
            let part = (1.0 - ((row - first) as f64 + 0.5) / 256.0).max(0.0);
            let (set, coded) = (&set.rows[begin + row], &coded[begin + row]);
            for (speaker, ((set, own), coded)) in set.iter().zip(own).zip(coded).enumerate() {
                let expected = own / ramp * (1.0 - part) + coded * part;
                let off = (set - expected).abs();
                assert!(
                    off < 1e-4,
                    "{unsaid}, row {row}, {speaker}: {set}, {expected}"
                );
            }
        }
    }
}

/// Nor do they have the trims or the bed distribution of the objects before:
/// what their own metadata does not say is as in a stream that begins with
/// them.
#[test]
fn objects_that_begin_again_have_the_settings_of_their_own_metadata() {
    let render_to = |tag: &str, name: &str, bytes: &[u8]| {
        let options = ObjectOptions {
            render: Some(RenderTo::speakers(
                layout_named(name).unwrap(),
                PcmForm::of(Container::Pcm),
            )),
            ..options()
        };
        written(tag, bytes, &options)
    };
    // `rows` of a frame, which are of six samples here
    for (name, rows, settings) in [
        ("5.1", FRAME, [(Untrimmed, Back), (Back, Untrimmed)]),
        ("7.1.2", FRAME * 10 / 6, [(Spread, Back), (Spread, Spread)]),
    ] {
        for (before, part) in settings {
            let tag = format!("settings-{before:?}-{part:?}");
            let mut parts = vec![before; 8];
            parts.extend([Flat; 8]);
            let ahead = stream(&parts).len();
            parts.extend([part; 8]);
            let bytes = stream(&parts);
            let set = render_to(&tag, name, &bytes);
            let own = render_to(&tag, name, &bytes[ahead..]);
            // past the ramp a stream of its own begins with
            let from = 2 * rows;
            let begun = &set.rows[16 * rows..];
            assert_eq!(begun.len(), own.rows.len());
            let after = apart(begun, &own.rows, from..begun.len());
            assert!(after < 1e-6, "{tag}: {after}");
            // and the settings before are others that are heard
            parts[16..].fill(before);
            let other = render_to(&tag, name, &stream(&parts)[ahead..]);
            let heard = apart(&other.rows, &own.rows, from..begun.len());
            assert_eq!(heard > 1e-3, before != part, "{tag}: {heard}");
        }
    }
}

/// A render follows one warp mode, that of the first metadata, and says so
/// where the objects that begin again ask for another, by asking for none too.
#[test]
fn objects_that_begin_again_with_another_warp_mode_are_told() {
    for (before, part, lost) in [
        (Unwarped, Back, true),
        (Unwarped, Untrimmed, true),
        (Unwarped, Unwarped, false),
        (Untrimmed, Back, false),
        (Back, Back, false),
    ] {
        let mut parts = vec![before; 4];
        parts.extend([Flat; 4]);
        parts.extend([part; 4]);
        let set = render("warp", &stream(&parts));
        let told = set.said.contains("1 warp mode setting");
        assert_eq!(told, lost, "{before:?} {part:?}: {}", set.said);
    }
    // one that was asked for is the one of every part
    let bytes = stream(&[&[Back; 4][..], &[Flat; 4], &[Back; 4]].concat());
    let layout = layout_named("5.1").unwrap();
    let options = ObjectOptions {
        render: Some(RenderTo::speakers(layout, PcmForm::of(Container::Pcm))),
        warp: Some(Warp::Normal),
        ..options()
    };
    let set = written("warp-asked", &bytes, &options);
    set.is_silent_about("warp mode setting");
}

/// A stream of 7.1, a tone in every channel.
const TONES: &str = "../oadec-eac3/tests/fixtures/eac3-71-tones.ec3";

/// The frames of the independent substream of `bytes`.
fn independent(bytes: &[u8]) -> Vec<&[u8]> {
    let mut frames = Vec::new();
    let mut at = 0;
    while at < bytes.len() {
        let length = (usize::from(bytes[at + 2] & 7) << 8 | usize::from(bytes[at + 3])) * 2 + 2;
        if bytes[at + 2] >> 6 != 1 {
            frames.push(&bytes[at..at + length]);
        }
        at += length;
    }
    frames
}

/// The LFE of a part without objects is as loud as it is coded, whatever gain
/// the metadata of the objects had for the LFE of their bed, and has the gain
/// of the metadata again where objects are.
#[test]
fn the_gain_of_the_lfe_of_the_objects_is_not_that_of_the_channels() {
    let tones = carrier::fixture(TONES);
    let tones = independent(&tones);
    let gains = vec![vec![0.5; 5]; 15];
    let again: Vec<u8> = (8..16)
        .flat_map(|g| {
            let joc = write_joc(&PayloadSpec::dense_static(
                3,
                &gains,
                Quant::Coarse,
                2,
                g as u16,
            ));
            let oamd = placed(0, 62, 0);
            let payloads = [(PAYLOAD_ID_OAMD, &oamd[..]), (PAYLOAD_ID_JOC, &joc)];
            let container = carrier::emdf_container(&payloads);
            carrier::with_containers(tones[g], |_| Some(container.clone())).unwrap()
        })
        .collect();
    let own = render("lfe-own", &again);
    let lfe = |rows: &[Vec<f64>], at: std::ops::Range<usize>| {
        let sum: f64 = rows[at.clone()].iter().map(|row| row[3] * row[3]).sum();
        10.0 * (sum / at.len() as f64).log10()
    };
    let (flat, objects) = (10 * FRAME..15 * FRAME, 18 * FRAME..22 * FRAME);
    let there = 2 * FRAME..6 * FRAME;
    // turned down before the channels, and silent
    for before in [Back, Off] {
        let bytes = [&stream(&[before; 8])[..], &tones[..8].concat(), &again].concat();
        let (set, coded) = (render("lfe", &bytes), channels(&bytes));
        let coded_at = lfe(&coded, flat.clone());
        assert!(coded_at > -40.0, "a tone: {coded_at} dB");
        assert!((lfe(&set.rows, flat.clone()) - coded_at).abs() < 1e-3);
        let turned = lfe(&own.rows, there.clone());
        assert!(turned < coded_at - 5.0, "turned down: {turned} dB");
        assert!((lfe(&set.rows, objects.clone()) - turned).abs() < 1e-3);
        // and every other channel is as it is coded
        assert!(apart(&set.rows, &coded, 8 * FRAME..15 * FRAME) < 1e-6);
    }
}

/// A 5.1.2 programme whose dependent substream carries the objects, 24 groups.
const DEPENDENT: &str = "../oadec-eac3/tests/fixtures/joc-512-tones.ec3";
/// A 5.1 programme of another encoder, 12 frames.
const FIVE: &str = "../oadec-eac3/tests/fixtures/eac3-51-hybrid-coupled.ec3";

/// The frame groups of [`DEPENDENT`], each its independent and its dependent
/// frame.
fn dependent_groups(bytes: &[u8]) -> Vec<(&[u8], &[u8])> {
    let whole = bytes.as_chunks::<4608>().0;
    whole.iter().map(|group| group.split_at(2304)).collect()
}

/// Objects a dependent substream carries end where another programme follows
/// that has none, at its first frame, and not after as many frames as a lost
/// payload is held for.
#[test]
fn objects_of_a_dependent_substream_end_where_another_programme_follows() {
    let (objects, five) = (carrier::fixture(DEPENDENT), carrier::fixture(FIVE));
    let bytes = [&objects[..], &five, &objects].concat();
    let (found, _) = told(&bytes);
    let of = |id: &str| found.iter().find(|(rule, _)| rule == id).map(|f| f.1);
    assert_eq!(of("joc.program_change"), Some(2), "{found:?}");
    assert_eq!(of("joc.missing_payload"), None, "{found:?}");
    assert_eq!(of("joc.sequence_gap"), None, "{found:?}");
    let set = damf("dependent", &bytes);
    assert!(set.partial);
    assert_eq!(set.rows.len(), 24 * FRAME - DECODER_DELAY);
    set.says("stopped at frame group 24: the JOC objects end");
    // a render plays the channels of the other, all of them
    let set = render("dependent-render", &bytes);
    assert!(!set.partial);
    set.says("frame group 24: the JOC objects end, and the channels go on alone");
    set.says("frame group 36: JOC objects begin after channels alone");
    set.is_silent_about("without the JOC payload");
    let own = channels(&five);
    let (begin, end) = (25 * FRAME, 36 * FRAME - DECODER_DELAY);
    let part = &set.rows[begin..end];
    assert!(apart(part, &own[FRAME..], 0..part.len()) < 1e-6);
}

/// The same substream can be lost beside the one it hangs on: that one states
/// what it did, and the objects go on for as long as it may come back.
#[test]
fn a_dependent_substream_that_is_lost_does_not_end_its_objects() {
    let objects = carrier::fixture(DEPENDENT);
    let groups = dependent_groups(&objects);
    let sound = damf("dependent-sound", &objects);
    for (lost, damaged) in [(1, false), (2, false), (3, false), (3, true)] {
        let mut bytes = Vec::new();
        for (g, (independent, dependent)) in groups.iter().enumerate() {
            bytes.extend(*independent);
            let gone = (10..10 + lost).contains(&g);
            if !gone || damaged {
                bytes.extend(*dependent);
            }
            if gone && damaged {
                let at = bytes.len() - 9;
                bytes[at] ^= 1;
            }
        }
        let set = damf("dependent-lost", &bytes);
        assert_eq!(set.verdict, Verdict::Faulty);
        let (found, _) = told(&bytes);
        let ended = found.iter().any(|(rule, _)| rule == "joc.program_change");
        let ends = lost == 3 && !damaged;
        assert_eq!((set.partial, ended), (ends, ends), "{lost}: {}", set.said);
        if ends {
            set.says("stopped at frame group 12: the JOC objects end");
            continue;
        }
        assert_eq!(set.rows.len(), sound.rows.len());
        assert!(apart(&set.rows, &sound.rows, 0..9 * FRAME) == 0.0);
        let after = 16 * FRAME..set.rows.len();
        assert!(apart(&set.rows, &sound.rows, after) < 1e-6);
        // a frame that lost its whole container is filed for that
        let missing = found
            .iter()
            .find(|(rule, _)| rule == "emdf.missing_container");
        let missing = missing.map_or(0, |f| f.1);
        assert_eq!(missing, if damaged { 0 } else { lost as u64 }, "{found:?}");
    }
}

/// What the head of a damaged independent frame states is no word of the
/// programme: where the dependent substream is lost behind it, the objects go
/// on, for every output and for `verify`.
#[test]
fn a_damaged_independent_frame_states_nothing() {
    let objects = carrier::fixture(DEPENDENT);
    let groups = dependent_groups(&objects);
    let tones = carrier::fixture(TONES);
    let tones = independent(&tones);
    let own: Vec<&[u8]> = groups.iter().map(|group| group.0).collect();
    // in the head of an AC-3 frame, and in the checksum of an E-AC-3 one
    for (core, at) in [(&own, 6), (&tones, tones[9].len() - 1)] {
        let mut bytes = Vec::new();
        for (g, (_, dependent)) in groups.iter().enumerate() {
            let from = bytes.len();
            bytes.extend(core[g]);
            if g == 9 {
                bytes[from + at] ^= 1;
            }
            if g != 10 {
                bytes.extend(*dependent);
            }
        }
        let (found, clean) = told(&bytes);
        assert!(!clean);
        for rule in ["joc.program_change", "joc.sequence_gap"] {
            assert!(!found.iter().any(|(id, _)| id == rule), "{at}: {found:?}");
        }
        for on_crc_error in [OnCrcError::Decode, OnCrcError::Conceal] {
            let mut options = options();
            options.joc.on_crc_error = Some(on_crc_error);
            let set = written("damaged-core", &bytes, &options);
            assert!(!set.partial, "{at}, {on_crc_error:?}: {}", set.said);
            assert_eq!(set.rows.len(), groups.len() * FRAME - DECODER_DELAY);
            let layout = layout_named("5.1").unwrap();
            options.render = Some(RenderTo::speakers(layout, PcmForm::of(Container::Pcm)));
            let set = written("damaged-core-render", &bytes, &options);
            set.is_silent_about("the JOC objects end");
            set.is_silent_about("JOC objects begin");
        }
    }
}

/// Channels a render of the objects has no loudspeaker for are not left out
/// unsaid: the output ends before them.
#[test]
fn a_part_with_a_channel_that_has_no_place_ends_the_render() {
    let back = carrier::fixture("../oadec-eac3/tests/fixtures/eac3-31.ec3");
    let scene = stream(&[Whole; 8]);
    let bytes = [&scene[..], &back, &scene].concat();
    for set in [render("back", &bytes), damf("back-damf", &bytes)] {
        assert!(set.partial, "{}", set.said);
        assert_eq!(set.verdict, Verdict::Faulty);
        assert_eq!(set.rows.len(), 8 * FRAME - DECODER_DELAY);
        set.says("stopped at frame group 8: the JOC objects end");
    }
}

/// A part of more channels than the objects' core has is played as its
/// independent substream has it, which has the sound of all: none of it goes
/// under unsaid, and it is no part that lost its payloads.
#[test]
fn a_part_of_more_channels_is_played_whole_in_those_there_are() {
    let seven = carrier::fixture(TONES);
    let five = independent(&seven).concat();
    let (head, tail) = (stream(&[Back; 8]), stream(&[Front; 8]));
    let joined = |part: &[u8]| [&head[..], part, &tail[..]].concat();
    let (set, plain) = (
        render("seven", &joined(&seven)),
        render("five", &joined(&five)),
    );
    assert_eq!(set.rows.len(), plain.rows.len());
    assert!(set.rows == plain.rows);
    let end = set.rows.len() - 7 * FRAME - 1024;
    let coded = channels(&joined(&five));
    assert!(apart(&plain.rows, &coded, 8 * FRAME..end) < 1e-6);
    set.says("frame group 8: the JOC objects end, and the channels go on alone");
    set.says(
        "frame group 8: the channels are not those of the programme; L C R Ls Rs LFE of the \
         independent substream play",
    );
    assert_eq!(
        set.said.matches("are not those of the programme").count(),
        1
    );
    set.is_silent_about("without the JOC payload");
    set.says("mid-stream channel layout changes");
    assert_eq!(
        (set.verdict, plain.verdict),
        (Verdict::Faulty, Verdict::Clean)
    );
    plain.is_silent_about("are not those of the programme");
}

/// Where payloads end again before anything said where their objects are, the
/// channels play all through.
#[test]
fn objects_that_never_had_a_place_are_not_heard() {
    let mut parts = vec![Back; 6];
    parts.extend([Flat; 4]);
    parts.extend([Placeless; 2]);
    parts.extend([Flat; 4]);
    parts.extend([Front; 4]);
    let bytes = stream(&parts);
    let set = render("never", &bytes);
    let through = 6 * FRAME..16 * FRAME + 320;
    assert!(apart(&set.rows, &channels(&bytes), through) < 1e-6);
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

/// A payload that is not used for its reserved extension says what it is laid
/// out for all the same, and the output is laid out for it.
#[test]
fn the_layout_of_a_reserved_payload_is_the_first() {
    let mut parts = with(Whole, []);
    parts[0] = Reserved;
    let rules = [("joc.program_change", 1), ("joc.reserved_ext_config", 1)];
    tells(&parts, &rules);
    let set = damf("reserved", &stream(&parts));
    assert!(set.partial);
    set.says("stopped at frame group 1: the JOC layout changed");
    // and the same layout goes on
    parts[1..].fill(Config);
    tells(&parts, &rules[1..]);
    assert!(!damf("reserved-same", &stream(&parts)).partial);
    // one that comes later lays out nothing: the matrices before it hold
    let parts = with(Reserved, [10]);
    tells(&parts, &rules[1..]);
    assert!(!damf("reserved-later", &stream(&parts)).partial);
}

/// The number of a payload that is read counts, whatever stands before it.
#[test]
fn a_payload_behind_one_that_is_not_used_counts() {
    tells(
        &with(Twice, [10]),
        &[("joc.size_mismatch", 1), ("emdf.payload_frequency", 1)],
    );
}

/// Frames of channels ahead of the first that declares JOC owe no container.
#[test]
fn channels_ahead_of_the_objects_owe_no_container() {
    let parts = with(Bare, 0..8);
    tells(&parts, &[("joc.program_change", 1)]);
    let mut sink = PcmBytes::default();
    let source = Source::memory("ahead", stream(&parts));
    let decoded = decode_pcm(
        &source,
        &PcmOptions::default(),
        &mut sink,
        &mut std::io::sink(),
    )
    .unwrap();
    assert_eq!(decoded.findings().unwrap().verdict(), Verdict::Clean);
    // one that lost its own is told, and so is one among channels that carry
    // other data in theirs
    let mut lost = parts;
    lost[12] = Shut;
    let mut others = with(Flat, 0..8);
    others[3] = Bare;
    for parts in [lost, others] {
        tells(
            &parts,
            &[("joc.program_change", 1), ("emdf.missing_container", 1)],
        );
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

/// A frame that does not decode though its checksum holds is told as that: it
/// is silence, which owes no container and no payload.
#[test]
fn a_frame_that_does_not_decode_lost_no_container() {
    let mut bytes = stream(&[Whole; 12]);
    let frames = independent(&bytes);
    let from: usize = frames[..6].iter().map(|frame| frame.len()).sum();
    let length = frames[6].len();
    let frame = &mut bytes[from..from + length];
    frame[length / 4..length - 2].fill(0xFF);
    oadec_eac3::repair::fix_crcs(frame).expect("a frame");
    let (found, clean) = told(&bytes);
    assert!(!clean);
    assert!(
        found.contains(&("frame.decode".to_string(), 1)),
        "{found:?}"
    );
    for rule in ["emdf.missing_container", "joc.missing_payload"] {
        assert!(!found.iter().any(|(id, _)| id == rule), "{found:?}");
    }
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
    // a frame without metadata has nothing to be held to
    let mut parts = with(Fewer, [0]);
    parts[1] = Placeless;
    let (found, _) = told(&stream(&parts));
    let index = found.iter().find(|(id, _)| id == "bsi.complexity_index");
    assert_eq!(index.map(|f| f.1), Some(1), "{found:?}");
}
