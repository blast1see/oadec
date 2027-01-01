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
    ObjectOptions, Objects, OnCrcError, PcmBytes, PcmOptions, Source, VerifyOptions, Warp,
    decode_objects, decode_objects_with, decode_pcm, is_ac3_family, verify, verify_from,
};
use oadec_engine::eac3_objects::{
    DECODER_DELAY, JocCompat, JocPcm, JocTap, TapOptions, TapSlot, joc_pcm, joc_pcm_tapped,
    tap_to_dir,
};
use oadec_engine::integrity::Verdict;
use oadec_engine::object_stream::{
    ObjectBlock, ObjectColumn, ObjectConfig, ObjectEnd, ObjectError, ObjectEvent, ObjectFinding,
    ObjectSink, ObjectStopReason, ObjectStreamOptions, SinkResult, Timeline, decode_object_reader,
};
use oadec_engine::output::{Container, PcmForm};
use oadec_engine::render::{RenderTiming, RenderTo};
use oadec_render::{Element, ElementSpec, RenderError, Renderer, Trims, layout as layout_named};
use oadec_synth::oamd::{
    BasicInfo, Bed, BlockTiming, Coords, ElementBody, ElementMd, GainCode, InfoBlock, MixedProgram,
    ObjectElement, Payload, Position, Program, Ramp, RawBits, RenderInfo, SampleOffset, SizedBlock,
    Timing, TrimElement,
};
use support::bits::overwrite;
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
    /// Its metadata is of eleven objects without a bed, and its matrices are
    /// those of the scene.
    Bedless,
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
    Back, Bare, Bedless, Broken, Config, Damaged, Fewer, Flat, Front, Gone, Loud, Missing, Off,
    Placeless, Quiet, Reserved, Shut, Spread, Twice, Undeclared, Unsaid, Untrimmed, Unwarped,
    Whole, WrongConfig, WrongSize,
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
    described(x, y, offset, part).write().unwrap()
}

fn described(x: u8, y: u8, offset: u8, part: Part) -> Payload {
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
    payload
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
            Bedless => made(&[(PAYLOAD_ID_OAMD, &metadata(10)), whole[1]], &[]),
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
    let source = Source::memory(tag, bytes.to_vec());
    written_from(tag, &source, options, compat).unwrap_or_else(|e| panic!("{tag}: {e:#}"))
}

/// What the only output of `source` has, or why there is none.
fn written_from(
    tag: &str,
    source: &Source,
    options: &ObjectOptions,
    compat: JocCompat,
) -> anyhow::Result<Set> {
    let (mut sets, _) = sets_from(tag, source, options, compat)?;
    assert_eq!(sets.len(), 1, "{tag}");
    Ok(sets.remove(0))
}

/// The sets of `source`, in order, and the report of them all. What is said
/// is said of all.
fn sets_from(
    tag: &str,
    source: &Source,
    options: &ObjectOptions,
    compat: JocCompat,
) -> anyhow::Result<(Vec<Set>, serde_json::Value)> {
    let dir: PathBuf =
        std::env::temp_dir().join(format!("oadec-r19-parts-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut said = Vec::new();
    let out = dir.join("set");
    let objects = if compat == JocCompat::default() {
        decode_objects(source, &out, options, &mut said)
    } else {
        decode_objects_with(source, &out, options, compat, &mut said)
    };
    let objects = match objects {
        Ok(objects) => objects,
        Err(e) => {
            let left = std::fs::read_dir(&dir).unwrap().count();
            std::fs::remove_dir_all(&dir).unwrap();
            return Err(e.context(format!("{left} files are left")));
        }
    };
    objects.print_summary(&mut said).unwrap();
    let report = match &objects {
        Objects::Ac3(written) => written.output_report(),
        Objects::TrueHd(written) => written.output_report(),
    };
    let findings = objects.findings().unwrap();
    findings.report(&mut said).unwrap();
    let mut sets = std::collections::BTreeMap::new();
    for entry in std::fs::read_dir(&dir).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_str().unwrap();
        let of = name.split('.').nth(1).and_then(|of| of.parse::<u32>().ok());
        let of = of.unwrap_or(1);
        let set = sets.entry(of).or_insert_with(|| Set {
            partial: false,
            rows: Vec::new(),
            metadata: String::new(),
            said: String::from_utf8(said.clone()).unwrap(),
            verdict: findings.verdict(),
            missing: findings.missing().len(),
            tail: source.record().delivery().flushed_tail,
        });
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
    assert!(sets.keys().copied().eq(1..=sets.len() as u32), "{tag}");
    Ok((sets.into_values().collect(), report))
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

/// The frames `tones` of 5.1, which have a tone in every channel, with objects
/// made of them and a bed that is turned down.
fn toned(tones: &[&[u8]]) -> Vec<u8> {
    let gains = vec![vec![0.5; 5]; 15];
    let framed = tones.iter().enumerate().flat_map(|(g, frame)| {
        let seq = g as u16 + 8;
        let joc = write_joc(&PayloadSpec::dense_static(3, &gains, Quant::Coarse, 2, seq));
        let oamd = placed(0, 62, 0);
        let payloads = [(PAYLOAD_ID_OAMD, &oamd[..]), (PAYLOAD_ID_JOC, &joc)];
        let container = carrier::emdf_container(&payloads);
        carrier::with_containers(frame, |_| Some(container.clone())).unwrap()
    });
    framed.collect()
}

/// The LFE of a part without objects is as loud as it is coded, whatever gain
/// the metadata of the objects had for the LFE of their bed, and has the gain
/// of the metadata again where objects are.
#[test]
fn the_gain_of_the_lfe_of_the_objects_is_not_that_of_the_channels() {
    let tones = carrier::fixture(TONES);
    let tones = independent(&tones);
    let again = toned(&tones[8..16]);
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
    // which are others than those of the objects, and none of them is lost,
    // nor is a frame of the substream that ends; the programme as a whole is
    // still told of both
    assert_eq!(set.verdict, Verdict::Clean, "{}", set.said);
    assert_eq!(of("program.stalled_substream"), Some(1), "{found:?}");
    assert_eq!(of("program.layout_change"), Some(12), "{found:?}");
    set.says("frame group 24: the JOC objects end, and the channels go on alone");
    set.says("frame group 36: JOC objects begin after channels alone");
    set.is_silent_about("without the JOC payload");
    let own = channels(&five);
    let (begin, end) = (25 * FRAME, 36 * FRAME - DECODER_DELAY);
    let part = &set.rows[begin..end];
    assert!(apart(part, &own[FRAME..], 0..part.len()) < 1e-6);
    // where the substream is back before that, nothing is wrong
    let bytes = [&objects[..], &frames(&five, 0, 4), &objects].concat();
    let set = render("dependent-short", &bytes);
    assert_eq!(set.verdict, Verdict::Clean, "{}", set.said);
}

/// Channels alone take nothing from objects whose core a dependent substream
/// carries, 5.1.2 or 7.1, however many of them there are and on whichever
/// side.
#[test]
fn r20_p7_a_substream_that_ends_with_its_programme_is_no_fault() {
    let high = carrier::fixture(DEPENDENT);
    let wide = seven_objects(10);
    for (what, objects) in [("5.1.2", &high), ("7.1", &wide)] {
        for n in [1, 5, 6, 7, 20] {
            let five = plain("5.1", 12);
            let five = frames(&five.repeat(2), 0, n);
            // a group closes where the next begins
            for (bytes, most) in [
                ([&objects[..], &five].concat(), 5),
                ([&objects[..], &five, objects].concat(), 4),
            ] {
                let set = render("ends-with-it", &bytes);
                let at = format!("{what}, {n}: {}", set.said);
                assert_eq!((set.verdict, set.partial), (Verdict::Clean, false), "{at}");
                let found = damf("ends-with-it-damf", &bytes);
                found.is_silent_about("stopped supplying frames");
                let (parts, _) = sets("ends-with-it-split", &bytes, &split());
                assert_eq!(parts[0].verdict, Verdict::Clean, "{at}");
                let (rules, clean) = told(&bytes);
                let stalls = rules.iter().any(|(r, _)| r == "program.stalled_substream");
                assert_eq!((stalls, clean), (n > most, false), "{what}, {n}: {rules:?}");
            }
        }
    }
}

/// Eight bytes that begin as `frame` does and say that this is all of them.
fn eight_bytes_of(frame: &[u8]) -> Vec<u8> {
    [&frame[..2], &[frame[2] & !7, 3], &frame[4..6], &[0, 0]].concat()
}

/// Nor is it where its last groups are silence that is left out: it leaves
/// with them, before the part that follows.
#[test]
fn r21_p1_a_substream_that_ends_in_silence_left_out_is_no_fault() {
    let wide = seven_objects(10);
    let core = eight_bytes_of(&wide);
    let dependent = &wide[independent(&wide)[0].len()..];
    let short = [core, eight_bytes_of(dependent)].concat();
    let five = plain("5.1", 12).repeat(2);
    // the last of 300 is kept, for the samples that the others give
    for damaged in [3, 300, 306] {
        let bytes = [&wide[..], &short.repeat(damaged), &five].concat();
        let (parts, _) = sets("ends-in-silence", &bytes, &split());
        let said = &parts[0].said;
        assert_eq!(said.contains("left out"), damaged > 3, "{said}");
        assert!(
            !said.contains("stopped supplying frames"),
            "{damaged}: {said}"
        );
        // and where the output ends there
        for set in [
            damf("ends-in-silence", &bytes),
            metadata_only("ends-in-silence", &bytes),
            written("ends-in-silence", &bytes, &rendered()),
        ] {
            let said = &set.said;
            assert!(
                !said.contains("stopped supplying frames"),
                "{damaged}: {said}"
            );
        }
    }
}

/// The metadata alone is that of the decode of the samples where silence is
/// left out: behind channels alone, and with objects that move after it.
#[test]
fn r21_p1_the_metadata_alone_is_that_of_the_samples() {
    let mut parts = with(Bare, 0..4);
    parts[20..].fill(Back);
    let bytes = stream(&parts);
    let frames = independent(&bytes);
    let short = eight_bytes_of(frames[0]);
    let mut bytes = [frames[..8].concat(), short.repeat(300)].concat();
    for pair in frames[8..].chunks(2) {
        // the first of the damaged frames is the end of the sound before
        bytes.extend([pair.concat(), short.repeat(4)].concat());
    }
    let samples = damf("samples-of-silence", &bytes);
    samples.says("left out");
    let alone = metadata_only("metadata-of-silence", &bytes);
    alone.says("left out");
    assert!(alone.metadata == samples.metadata);
    assert_eq!(
        (alone.partial, alone.missing),
        (samples.partial, samples.missing)
    );
}

/// One that is lost out of a programme that goes on is a fault for as long as
/// it is away: its payloads are missing, or its channels.
#[test]
fn r20_p7_a_substream_that_is_lost_for_long_is_a_fault() {
    let high = carrier::fixture(DEPENDENT);
    let groups = dependent_groups(&high);
    let without = |at: std::ops::Range<usize>| -> Vec<u8> {
        let whole = groups.iter().enumerate().map(|(g, (core, high))| {
            let high: &[u8] = if at.contains(&g) { &[] } else { high };
            [core, high].concat()
        });
        whole.collect::<Vec<_>>().concat()
    };
    for lost in [6..18, 6..24] {
        for options in [rendered(), options()] {
            let set = written("lost-for-long", &without(lost.clone()), &options);
            assert_eq!(set.verdict, Verdict::Faulty, "{lost:?}: {}", set.said);
        }
    }
    // among channels alone, 7.1 and then the 5.1 of its independent substream
    let seven = plain("7.1", 4);
    let core: Vec<u8> = independent(&seven).concat();
    let bytes = [&high[..], &seven, &core, &core, &high].concat();
    let set = render("lost-among-channels", &bytes);
    assert_eq!(set.verdict, Verdict::Faulty, "{}", set.said);
}

/// `frame` of a dependent substream as one of the number `id`, with its
/// channels said to be those of `map`.
fn dependent(frame: &[u8], id: u64, map: u64) -> Vec<u8> {
    // the map follows compre, compr where there is one, and chanmape
    let bit = |at: usize| frame[at / 8] >> (7 - at % 8) & 1;
    let at = if bit(50) == 1 { 60 } else { 52 };
    assert_eq!(bit(at - 1), 1, "a frame with a channel map");
    let mut out = frame.to_vec();
    overwrite(&mut out, 18, 3, id);
    overwrite(&mut out, at, 16, map);
    oadec_eac3::repair::fix_crcs(&mut out).expect("a whole syncframe");
    out
}

/// A programme of 5.1.2 in three substreams: dependent substream 0 replaces L,
/// R, Ls and Rs of the independent one, and 1 has the height channels, and the
/// objects where there are any. Without 0 in the groups `lost`, its channels
/// and its payloads are what they were, and nothing but the substream is gone.
fn three_substreams(objects: bool, lost: std::ops::Range<usize>) -> Vec<u8> {
    let bytes = if objects {
        carrier::fixture(DEPENDENT)
    } else {
        plain("7.1", 24)
    };
    let mut out = Vec::new();
    for (g, group) in carrier::groups(&bytes).unwrap().iter().enumerate() {
        let [core, high] = &group[..] else {
            panic!("a group of two");
        };
        let of =
            |(at, header): &(usize, oadec_eac3::FrameHeader)| &bytes[*at..*at + header.frame_bytes];
        out.extend_from_slice(of(core));
        if !lost.contains(&g) {
            out.extend(dependent(of(high), 0, 0xB800));
        }
        out.extend(dependent(of(high), 1, 0xA010));
    }
    out
}

/// A dependent substream that has neither the payloads nor a channel of its
/// own is lost without a trace in either. Between two groups of one part, of
/// objects or of channels alone, that is a fault as it is of the programme,
/// whatever parts there are around it; where a part ends, substreams leave.
#[test]
fn r20_p7_a_substream_that_is_lost_inside_a_part_is_a_fault() {
    let (whole, flat) = (three_substreams(true, 0..0), plain("5.1", 12));
    let high = carrier::fixture(DEPENDENT);
    let own = three_substreams(false, 0..0);
    let mut cases = vec![
        ("whole", whole.clone(), 0),
        ("channels behind", [&whole[..], &flat].concat(), 0),
        ("channels between", [&whole[..], &flat, &whole].concat(), 0),
        ("its own channels", [&high[..], &own, &high].concat(), 0),
        ("for a short time", three_substreams(true, 5..8), 0),
    ];
    for lost in [5..12, 17..24] {
        let hurt = three_substreams(true, lost.clone());
        cases.extend([
            ("alone", hurt.clone(), 1),
            ("before channels", [&hurt[..], &flat].concat(), 1),
            ("behind channels", [&flat[..], &hurt].concat(), 1),
            ("between", [&flat[..], &hurt, &flat, &whole].concat(), 1),
        ]);
        let hurt = three_substreams(false, lost);
        cases.push(("among channels", [&high[..], &hurt, &high].concat(), 1));
    }
    let what = "substreams flushed after they stopped supplying frames";
    for (n, (case, bytes, lost)) in cases.iter().enumerate() {
        let tag = format!("inside-{n}");
        let (sets, _) = sets(&tag, bytes, &split());
        let outputs = [("render", &render(&tag, bytes)), ("split", &sets[0])];
        for (output, set) in outputs {
            let at = format!("{case}, {n}, {output}: {}", set.said);
            assert_eq!(set.said.contains(what), *lost > 0, "{at}");
            assert_eq!(
                set.said.contains(&format!("{lost} {what}")),
                *lost > 0,
                "{at}"
            );
            assert_eq!(set.verdict == Verdict::Clean, *lost == 0, "{at}");
        }
        // one without the option ends with the first objects
        let set = damf(&tag, bytes);
        let reached = *lost > 0 && *case != "among channels";
        assert_eq!(
            set.said.contains(what),
            reached,
            "{case}, {n}: {}",
            set.said
        );
    }
}

/// A part ends as well where the objects become others without channels alone
/// between them, by their JOC layout or by their programme alone: a substream
/// that leaves there is no fault.
#[test]
fn r20_p7_a_substream_can_leave_where_the_objects_become_others() {
    let high = carrier::fixture(DEPENDENT);
    let joc = carrier::first_payloads(&high, PAYLOAD_ID_JOC);
    let oamd = metadata(10);
    let programme = carrier::with_containers(&high, |g| {
        let payloads = [
            (PAYLOAD_ID_OAMD, &oamd[..]),
            (PAYLOAD_ID_JOC, joc[g].as_ref()?),
        ];
        Some(carrier::emdf_container(&payloads))
    });
    for (what, first, then) in [
        ("the JOC layout changed", high.clone(), stream(&[Back; 12])),
        (
            "the object programme changed",
            three_substreams(true, 0..0),
            programme.unwrap(),
        ),
    ] {
        let bytes = [first, then].concat();
        let (parts, _) = sets("become-others", &bytes, &split());
        assert_eq!(parts.len(), 2, "{what}: {}", parts[0].said);
        parts[0].says(what);
        assert_eq!(
            parts[0].verdict,
            Verdict::Clean,
            "{what}: {}",
            parts[0].said
        );
        let (rules, _) = told(&bytes);
        let stalls = rules.iter().any(|(r, _)| r == "program.stalled_substream");
        assert!(stalls, "{what}: {rules:?}");
    }
}

/// Which dependent substream a channel comes in is not what the programme is,
/// in a part of other channels than the stream began with too.
#[test]
fn r20_p7_channels_that_change_substreams_are_the_same_part() {
    let core = plain("5.0", 8);
    let core = independent(&core);
    let source = carrier::fixture(TONES);
    let tones = carrier::groups(&source).unwrap();
    let flat = |swapped: std::ops::Range<usize>| -> Vec<u8> {
        let groups = core.iter().enumerate().flat_map(|(g, core)| {
            let (at, header) = &tones[g][1];
            let frame = &source[*at..*at + header.frame_bytes];
            // L, C, R and LFE, and Ls, Rs, Vhl and Vhr
            let mut maps = [0xE001, 0x1810];
            if swapped.contains(&g) {
                maps.reverse();
            }
            let [first, second] = maps;
            [
                core.to_vec(),
                dependent(frame, 0, first),
                dependent(frame, 1, second),
            ]
            .concat()
        });
        groups.collect()
    };
    let (five, high) = (plain("5.1", 4), carrier::fixture(DEPENDENT));
    for swapped in [0..0, 4..8, 2..6] {
        for ahead in [&[][..], &five] {
            let bytes = [ahead, &high, &flat(swapped.clone()), &high].concat();
            let set = render("swapped", &bytes);
            let at = format!("{swapped:?}, {}: {}", ahead.len(), set.said);
            assert_eq!(
                (set.verdict, others_told(&set)),
                (Verdict::Clean, 0),
                "{at}"
            );
        }
    }
}

/// The first `n` groups of [`TONES`], 7.1 in two substreams, with objects made
/// of them.
fn seven_objects(n: usize) -> Vec<u8> {
    let (oamd, gains) = (placed(0, 62, 0), vec![vec![0.25; 7]; 15]);
    let container = |g: usize| {
        let spec = PayloadSpec::dense_static(1, &gains, Quant::Coarse, 2, g as u16);
        let joc = write_joc(&spec);
        let payloads = [(PAYLOAD_ID_OAMD, &oamd[..]), (PAYLOAD_ID_JOC, &joc)];
        Some(carrier::emdf_container(&payloads))
    };
    carrier::with_containers(&plain("7.1", n), container).unwrap()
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

// Programmes that begin with channels alone, and a set for every part of one
// (round 20, P7).

/// The filter banks of the objects hold what was before a part for so many
/// samples of it.
const BANKS: usize = 1215;

/// `n` of each part, one behind the other.
fn runs(of: &[(Part, usize)]) -> Vec<Part> {
    let parts = of.iter();
    parts
        .flat_map(|&(part, n)| std::iter::repeat_n(part, n))
        .collect()
}

/// A stream that can be read once, as it arrives.
fn piped(tag: &str, bytes: &[u8]) -> Source {
    Source::once(tag, std::io::Cursor::new(bytes.to_vec())).unwrap()
}

/// The frames of `bytes` from `from` on, `n` of them.
fn frames(bytes: &[u8], from: usize, n: usize) -> Vec<u8> {
    independent(bytes)[from..from + n].concat()
}

/// The options of a render to 5.1.
fn rendered() -> ObjectOptions {
    let layout = layout_named("5.1").unwrap();
    ObjectOptions {
        render: Some(RenderTo::speakers(layout, PcmForm::of(Container::Pcm))),
        ..options()
    }
}

/// The options of a set for every part.
fn split() -> ObjectOptions {
    ObjectOptions {
        split: true,
        ..options()
    }
}

fn sets(tag: &str, bytes: &[u8], options: &ObjectOptions) -> (Vec<Set>, serde_json::Value) {
    let source = Source::memory(tag, bytes.to_vec());
    let sets = sets_from(tag, &source, options, JocCompat::default());
    sets.unwrap_or_else(|e| panic!("{tag}: {e:#}"))
}

/// Why `source` has no output, in full.
fn refused(tag: &str, source: &Source, options: &ObjectOptions) -> String {
    match written_from(tag, source, options, JocCompat::default()) {
        Ok(set) => panic!("{tag}: {}", set.said),
        Err(e) => {
            let why = format!("{e:#}");
            let why = why.strip_prefix("0 files are left: ");
            why.expect("what is refused leaves nothing").to_string()
        }
    }
}

/// The largest difference of the column of the LFE over `rows`.
fn lfe_apart(a: &[Vec<f64>], b: &[Vec<f64>], rows: std::ops::Range<usize>) -> f64 {
    let pairs = a[rows.clone()].iter().zip(&b[rows]);
    pairs.map(|(a, b)| (a[3] - b[3]).abs()).fold(0.0, f64::max)
}

/// Channels alone at the beginning of a stream are heard in a render, each at
/// its own loudspeaker and from the first sample on; the objects come in where
/// their metadata has them first, and are those of their own frames.
#[test]
fn r20_p7_a_render_plays_the_channels_a_stream_begins_with() {
    // the first place of the objects, and the end of the ramp to it
    for (part, place) in [(Back, 0), (Front, 320)] {
        let parts = runs(&[(Flat, 8), (part, 12)]);
        let bytes = stream(&parts);
        let set = render("ahead", &bytes);
        let coded = channels(&bytes);
        assert_eq!((set.verdict, set.partial), (Verdict::Clean, false));
        assert_eq!(set.rows.len(), 20 * FRAME - DECODER_DELAY);
        set.says(
            "frame group 0: channels alone before the first JOC objects, each at its own \
             loudspeaker",
        );
        set.says("frame group 8: JOC objects begin after channels alone");
        let begin = 8 * FRAME;
        let flat = apart(&set.rows, &coded, 0..begin + place);
        assert!(flat < 1e-6, "{part:?}: {flat}");
        // the same frames alone
        let own = render("ahead-own", &frames(&bytes, 8, 12));
        let settled = place + FRAME;
        assert!(settled > BANKS);
        assert!(
            set.rows[begin + settled..] == own.rows[settled..],
            "{part:?}"
        );
        assert!(set.rows[begin + settled - 1] != own.rows[settled - 1]);
        assert_eq!(set.tail, own.tail);
    }
}

/// The frame the metadata comes with first can be lost: the channels of a
/// render play until something says where the objects are, and a set is silent
/// until then.
#[test]
fn r20_p7_the_first_metadata_can_be_lost_behind_channels() {
    let parts = runs(&[(Flat, 4), (Damaged, 1), (Back, 9)]);
    let bytes = stream(&parts);
    let set = render("ahead-lost", &bytes);
    assert_eq!((set.verdict, set.partial), (Verdict::Faulty, false));
    set.says("frame group 5: JOC objects begin after channels alone");
    let coded = channels(&stream(&runs(&[(Flat, 4), (Whole, 10)])));
    assert!(apart(&set.rows, &coded, 0..4 * FRAME - DECODER_DELAY) < 1e-6);
    let own = render("ahead-lost-own", &frames(&bytes, 5, 9));
    // the frame behind a lost one is made anew as well
    assert!(set.rows[7 * FRAME..] == own.rows[2 * FRAME..]);
    // a payload without metadata places nothing, and one that is lost is told
    let parts = runs(&[(Flat, 4), (Placeless, 2), (Back, 8)]);
    let bytes = stream(&parts);
    let set = render("ahead-placeless", &bytes);
    assert_eq!(set.verdict, Verdict::Clean);
    assert!(apart(&set.rows, &channels(&bytes), 0..6 * FRAME) < 1e-6);
    let damf_set = damf("ahead-placeless-damf", &bytes);
    let silent = damf_set
        .rows
        .iter()
        .take_while(|row| row.iter().all(|x| *x == 0.0));
    assert!((6 * FRAME..7 * FRAME).contains(&silent.count()));
    let set = render(
        "ahead-missing",
        &stream(&runs(&[(Flat, 4), (Missing, 1), (Back, 9)])),
    );
    set.says("1 frames without the JOC payload");
    assert_eq!(set.verdict, Verdict::Faulty);
}

/// A set of objects has no place for channels alone: their time is silent, as
/// it is in one that ends where they begin nothing is written of them, and the
/// run says so. The rest is that of the objects' own frames, so much later.
#[test]
fn r20_p7_a_set_is_silent_where_its_stream_begins_with_channels() {
    let bytes = stream(&runs(&[(Flat, 8), (Back, 4), (Front, 8)]));
    let own = damf("silent-own", &frames(&bytes, 8, 12));
    let set = damf("silent", &bytes);
    assert_eq!((set.verdict, set.partial), (Verdict::Faulty, false));
    set.says("frame group 8: JOC objects begin after channels alone");
    set.says("8 frame groups of channels alone before the first JOC objects, silence");
    let begin = 8 * FRAME;
    assert_eq!(set.rows.len(), begin + own.rows.len());
    assert!(set.rows[..begin].iter().flatten().all(|x| *x == 0.0));
    let shifted = &set.rows[begin..];
    assert!(shifted[BANKS..] == own.rows[BANKS..]);
    // the same metadata, every event so many samples later
    let places = |text: &str| -> Vec<usize> {
        let lines = text
            .lines()
            .filter_map(|line| line.trim().strip_prefix("- samplePos: "));
        let lines = lines.chain(
            text.lines()
                .filter_map(|l| l.trim().strip_prefix("samplePos: ")),
        );
        lines.map(|at| at.parse().unwrap()).collect()
    };
    let (late, first) = (places(&set.metadata), places(&own.metadata));
    assert!(first.len() > 2, "{}", own.metadata);
    let later: Vec<usize> = first.iter().map(|at| at + begin).collect();
    assert_eq!(late, later);
    let bare = metadata_only("silent-metadata", &bytes);
    assert_eq!(bare.metadata, set.metadata);
    assert_eq!(bare.verdict, Verdict::Faulty);
    let options = ObjectOptions {
        metadata_only: true,
        ..ObjectOptions::default()
    };
    let (_, report) = sets("silent-length", &bytes, &options);
    let written = &report["object_output"]["sets"][0];
    assert_eq!(written["samples"], set.rows.len());
}

/// Every part with objects has a set of its own, from its own first sample:
/// that of its own frames alone, but for what the filter banks still hold.
#[test]
fn r20_p7_every_part_of_objects_has_a_set_of_its_own() {
    let runs_of = [(Flat, 4), (Back, 6), (Flat, 3), (Front, 7), (Flat, 2)];
    let bytes = stream(&runs(&runs_of));
    let (found, report) = sets("split", &bytes, &split());
    assert_eq!(found.len(), 2);
    let written = report["object_output"]["sets"].as_array().unwrap();
    let mut at = 0;
    let mut k = 0;
    for (part, n) in runs_of {
        let own = frames(&bytes, at, n);
        if part != Flat {
            let (set, own) = (&found[k], damf("split-own", &own));
            assert_eq!((set.verdict, set.partial), (Verdict::Clean, false));
            assert_eq!(set.rows.len(), n * FRAME - DECODER_DELAY);
            assert_eq!(set.rows.len(), own.rows.len());
            assert!(set.rows[BANKS..] == own.rows[BANKS..], "{part:?}");
            assert_eq!(lfe_apart(&set.rows, &own.rows, 0..own.rows.len()), 0.0);
            assert_eq!(set.metadata, own.metadata);
            assert_eq!(
                written[k]["stream_start"],
                serde_json::json!({
                    "unit": at,
                    "byte": frames(&bytes, 0, at).len(),
                    "sample": at * FRAME,
                })
            );
            assert_eq!(written[k]["flushed_tail_samples"], 1217);
            k += 1;
        }
        at += n;
    }
    let byte = |group| frames(&bytes, 0, group).len();
    found[0].says(&format!(
        "split at frame group 10 (byte {}): the JOC objects end",
        byte(10)
    ));
    found[0].says(&format!(
        "the set begins at frame group 13 (byte {}), sample 19968 of the stream",
        byte(13)
    ));
    found[0].says("9 frame groups of channels alone are in no set");
    // without audio, the same metadata and places
    let options = ObjectOptions {
        metadata_only: true,
        split: true,
        ..ObjectOptions::default()
    };
    let (bare, bare_report) = sets("split-metadata", &bytes, &options);
    for (k, (bare, set)) in bare.iter().zip(&found).enumerate() {
        assert_eq!(bare.metadata, set.metadata);
        let bare = &bare_report["object_output"]["sets"][k];
        assert_eq!(bare["stream_start"], written[k]["stream_start"]);
        assert_eq!(bare["samples"], written[k]["samples"]);
    }
}

/// The LFE goes past the filter banks: that of a set of its own is the one of
/// its own frames from the first sample on, and behind silence it comes in over
/// the window of the transform.
#[test]
fn r20_p7_the_lfe_of_a_part_is_whole_from_its_first_sample() {
    let tones = carrier::fixture(TONES);
    let tones = independent(&tones);
    let part = toned(&tones[8..16]);
    let bytes = [&tones[..8].concat()[..], &part].concat();
    let own = damf("lfe-part-own", &part);
    let rows = own.rows.len();
    assert!(
        own.rows[..DECODER_DELAY]
            .iter()
            .any(|row| row[3].abs() > 1e-3)
    );
    let (found, _) = sets("lfe-part", &bytes, &split());
    assert_eq!(lfe_apart(&found[0].rows, &own.rows, 0..rows), 0.0);
    assert!(found[0].rows[BANKS..] == own.rows[BANKS..]);
    let begin = 8 * FRAME;
    let set = damf("lfe-part-silent", &bytes);
    let late = &set.rows[begin..];
    assert!(set.rows[..begin].iter().flatten().all(|x| *x == 0.0));
    assert!(lfe_apart(late, &own.rows, 0..DECODER_DELAY) > 1e-3);
    assert_eq!(lfe_apart(late, &own.rows, DECODER_DELAY..rows), 0.0);
    assert!(late[BANKS..] == own.rows[BANKS..]);
}

/// Objects laid out in another way, and a programme of others, begin a set
/// where they begin; a stream of one part is one set, the one it has without
/// the split.
#[test]
fn r20_p7_objects_that_are_others_begin_a_set() {
    let bytes = stream(&runs(&[(Whole, 5), (Config, 5), (Whole, 5), (Bedless, 5)]));
    let (found, report) = sets("others", &bytes, &split());
    assert_eq!(found.len(), 4);
    for (k, set) in found.iter().enumerate() {
        let own = damf("others-own", &frames(&bytes, k * 5, 5));
        assert_eq!(set.verdict, Verdict::Clean, "{}", set.said);
        assert!(set.rows[BANKS..] == own.rows[BANKS..], "{k}");
        assert_eq!(set.metadata, own.metadata);
        let start = &report["object_output"]["sets"][k]["stream_start"]["unit"];
        assert_eq!(start, k * 5);
    }
    found[0].says(": the JOC layout changed from 15 objects");
    found[0].says(": the object programme changed from 1 bed channels and 15 objects");
    let bytes = stream(&with(Damaged, [0, 9]));
    let (one, report) = sets("one", &bytes, &split());
    let own = damf("one-own", &bytes);
    assert_eq!(one.len(), 1);
    assert!(one[0].rows == own.rows && one[0].metadata == own.metadata);
    assert_eq!((one[0].verdict, one[0].tail), (own.verdict, own.tail));
    let start = &report["object_output"]["sets"][0]["stream_start"];
    assert_eq!(start["sample"], 0);
}

/// A group that is lost where a part begins is of that part.
#[test]
fn r20_p7_a_part_begins_behind_the_last_channels() {
    let bytes = stream(&runs(&[(Flat, 4), (Damaged, 1), (Back, 9)]));
    let (found, report) = sets("begins", &bytes, &split());
    let own = damf("begins-own", &frames(&bytes, 4, 10));
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].rows.len(), own.rows.len());
    let settled = FRAME + BANKS;
    assert!(found[0].rows[settled..] == own.rows[settled..]);
    assert_eq!(found[0].metadata, own.metadata);
    let start = &report["object_output"]["sets"][0]["stream_start"];
    assert_eq!(start["unit"], 4);
}

/// A stream read as it arrives has the outputs of the same bytes in a file.
#[test]
fn r20_p7_a_pipe_has_the_outputs_of_a_file() {
    let bytes = stream(&runs(&[(Flat, 4), (Back, 8), (Flat, 4), (Front, 8)]));
    let bare = ObjectOptions {
        metadata_only: true,
        ..ObjectOptions::default()
    };
    for (what, options) in [
        ("render", rendered()),
        ("damf", options()),
        ("bare", bare),
        ("split", split()),
    ] {
        let (file, file_report) = sets("pipe-file", &bytes, &options);
        let source = piped("pipe-file", &bytes);
        let (pipe, mut report) =
            sets_from("pipe-file", &source, &options, JocCompat::default()).unwrap();
        assert_eq!(pipe.len(), file.len(), "{what}");
        for (pipe, file) in pipe.iter().zip(&file) {
            assert!(pipe.rows == file.rows, "{what}");
            assert_eq!(pipe.metadata, file.metadata, "{what}");
            assert_eq!(
                (pipe.verdict, pipe.partial, pipe.tail),
                (file.verdict, file.partial, file.tail)
            );
        }
        let output = report["object_output"].take();
        assert_eq!(output, file_report["object_output"], "{what}");
    }
}

/// A stream of channels alone has no objects to write, however it is read.
#[test]
fn r20_p7_channels_alone_are_no_output_of_objects() {
    let bytes = stream(&[Flat; 12]);
    for options in [rendered(), options(), split()] {
        for source in [
            Source::memory("alone", bytes.clone()),
            piped("alone", &bytes),
        ] {
            let why = refused("alone", &source, &options);
            assert!(
                why.ends_with("the first frame carries no JOC payload"),
                "{why}"
            );
            assert_eq!(why.starts_with("--render"), options.render.is_some());
        }
    }
    let both = ObjectOptions {
        split: true,
        ..rendered()
    };
    let source = Source::memory("both", stream(&[Whole; 4]));
    assert!(refused("both", &source, &both).starts_with("--on-layout-change split"));
}

/// Channels before the objects that are others than those the objects are made
/// of: fewer are all heard, and nothing is wrong with that; of more the
/// independent substream is, and that is told.
#[test]
fn r20_p7_the_channels_ahead_can_be_others_than_those_of_the_objects() {
    let (objects, five) = (carrier::fixture(DEPENDENT), carrier::fixture(FIVE));
    let bytes = [&five[..], &objects].concat();
    let set = render("fewer-ahead", &bytes);
    assert_eq!(set.verdict, Verdict::Clean, "{}", set.said);
    let own = channels(&five);
    assert!(apart(&set.rows, &own, 0..own.len()) < 1e-6);
    let begin = 12 * FRAME;
    let solo = render("fewer-ahead-own", &objects);
    let settled = 2 * FRAME;
    assert!(set.rows[begin + settled..] == solo.rows[settled..]);
    // a set is made of all the channels the objects have
    let set = damf("fewer-ahead-damf", &bytes);
    let solo = damf("fewer-ahead-damf-own", &objects);
    assert!(set.rows[begin + BANKS..] == solo.rows[BANKS..]);
    let (parts, _) = sets("fewer-ahead-split", &bytes, &split());
    assert_eq!(parts[0].verdict, Verdict::Clean, "{}", parts[0].said);
    assert!(parts[0].rows[BANKS..] == solo.rows[BANKS..]);

    let seven = carrier::fixture(TONES);
    let independent = independent(&seven).concat();
    let scene = stream(&[Back; 12]);
    let set = render("more-ahead", &[&seven[..], &scene].concat());
    let plain = render("more-ahead-five", &[&independent[..], &scene].concat());
    assert!(set.rows == plain.rows);
    set.says("frame group 0: the channels are not those of the programme");
    set.says("mid-stream channel layout changes");
    assert_eq!(
        (set.verdict, plain.verdict),
        (Verdict::Faulty, Verdict::Clean)
    );
}

/// Channels alone that change among themselves can have lost a substream, and
/// are told; a part of two channels that are both heard is not.
#[test]
fn r20_p7_only_channels_that_are_not_all_heard_are_told() {
    let two = carrier::fixture("../oadec-eac3/tests/fixtures/eac3-20-48000.ec3");
    let (head, flat, tail) = (stream(&[Back; 6]), stream(&[Flat; 6]), stream(&[Front; 6]));
    let set = render("two", &[&head[..], &two, &tail].concat());
    assert_eq!(set.verdict, Verdict::Clean, "{}", set.said);
    let set = render("five-two", &[&head[..], &flat, &two, &tail].concat());
    set.says("1 mid-stream channel layout changes");
    assert_eq!(set.verdict, Verdict::Faulty);
    // no set is of them, so none has lost any
    let (found, _) = sets("two-split", &[&head[..], &two, &tail].concat(), &split());
    assert_eq!(found.len(), 2);
    assert_eq!(found[0].verdict, Verdict::Clean, "{}", found[0].said);
}

/// A channel ahead of the objects that has no loudspeaker ends the render
/// before it: there is none where that is the first.
#[test]
fn r20_p7_a_channel_ahead_without_a_loudspeaker_is_not_left_out() {
    let back = carrier::fixture("../oadec-eac3/tests/fixtures/eac3-31.ec3");
    let (flat, scene) = (stream(&[Flat; 6]), stream(&[Back; 6]));
    let bytes = [&back[..], &scene].concat();
    let why = refused("no-place", &Source::memory("no-place", bytes), &rendered());
    assert_eq!(
        why,
        "frame group 0: a channel before the JOC objects has no loudspeaker"
    );
    let set = render("no-place-later", &[&flat[..], &back, &scene].concat());
    assert!(set.partial);
    assert_eq!(set.rows.len(), 6 * FRAME - DECODER_DELAY);
    set.says("stopped at frame group 6: a channel before the JOC objects has no loudspeaker");
    set.says("configuration change (the channels before the JOC objects)");
}

/// What a damaged beginning says is no word of the programme: with channels
/// behind it that no objects follow, the run ends on the damage.
#[test]
fn r20_p7_channels_behind_damage_are_refused_with_the_damage() {
    let bytes = stream(&runs(&[(Damaged, 1), (Flat, 9)]));
    for options in [rendered(), options(), split()] {
        for source in [Source::memory("hurt", bytes.clone()), piped("hurt", &bytes)] {
            let why = refused("hurt", &source, &options);
            assert!(
                why.contains("no usable JOC/OAMD structure followed"),
                "{why}"
            );
        }
    }
    // and with objects, the channels are heard
    let bytes = stream(&runs(&[(Damaged, 1), (Flat, 5), (Back, 8)]));
    let set = render("hurt-flat", &bytes);
    assert_eq!(set.rows.len(), 14 * FRAME - DECODER_DELAY);
    let coded = channels(&stream(&runs(&[(Whole, 1), (Flat, 5), (Back, 8)])));
    assert!(apart(&set.rows, &coded, 2 * FRAME..6 * FRAME) < 1e-6);
}

/// Channels ahead of the objects owe no container, whatever their frames
/// carry in its place.
#[test]
fn r20_p7_channels_ahead_owe_no_container_to_an_output() {
    let mut parts = runs(&[(Flat, 8), (Back, 8)]);
    parts[3] = Bare;
    let bytes = stream(&parts);
    let set = render("bare-ahead", &bytes);
    assert_eq!(set.verdict, Verdict::Clean, "{}", set.said);
    let (found, _) = sets("bare-ahead-split", &bytes, &split());
    assert_eq!(found[0].verdict, Verdict::Clean, "{}", found[0].said);
}

/// Frame groups that are missing are told at their place in the sets one
/// behind the other, and are filled in the set they are missing from.
#[test]
fn r20_p7_a_gap_is_told_and_filled_in_its_set() {
    let bytes = stream(&runs(&[
        (Flat, 2),
        (Back, 6),
        (Flat, 2),
        (Back, 4),
        (Gone, 2),
        (Back, 6),
    ]));
    let source = Source::memory("gap", bytes.clone());
    let dir = std::env::temp_dir().join(format!("oadec-p7-gap-{}", std::process::id()));
    let said = &mut std::io::sink();
    let objects = decode_objects(&source, &dir.join("set"), &split(), said).unwrap();
    let findings = objects.findings().unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
    let places: Vec<_> = findings.missing().iter().map(|m| m.sample).collect();
    let first = 6 * FRAME - DECODER_DELAY;
    assert_eq!(places, [Some((first + 4 * FRAME) as u64)]);
    let filled = ObjectOptions {
        fill_missing: true,
        ..split()
    };
    let (found, _) = sets("gap-filled", &bytes, &filled);
    assert_eq!(found[0].rows.len(), 6 * FRAME - DECODER_DELAY);
    assert_eq!(found[1].rows.len(), 12 * FRAME - DECODER_DELAY);
    let alone = ObjectOptions {
        fill_missing: true,
        ..options()
    };
    let own = written("gap-own", &frames(&bytes, 10, 10), &alone);
    assert!(found[1].rows[BANKS..] == own.rows[BANKS..]);
}

/// Every set has a loss report of its own, named as the set is; one that is
/// there already ends the run, which keeps the sets it has as partial.
#[test]
fn r20_p7_every_set_has_its_own_names() {
    let bytes = stream(&runs(&[(Back, 5), (Flat, 3), (Front, 5)]));
    let dir = std::env::temp_dir().join(format!("oadec-p7-names-{}", std::process::id()));
    let names = |dir: &std::path::Path| {
        let files = std::fs::read_dir(dir).unwrap();
        let mut names: Vec<String> = files
            .map(|f| f.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    };
    let options = ObjectOptions {
        adm: true,
        loss_report: Some(dir.join("losses.json")),
        ..split()
    };
    let decode = |bytes: &[u8]| {
        let source = Source::memory("names", bytes.to_vec());
        decode_objects(&source, &dir.join("set"), &options, &mut std::io::sink())
    };
    decode(&bytes).unwrap().write_loss_report().unwrap();
    let all = ["losses.002.json", "losses.json", "set.002.wav", "set.wav"];
    assert_eq!(names(&dir), all);
    std::fs::remove_dir_all(&dir).unwrap();
    // objects the matrices do not make end the run at the second set
    let bytes = stream(&runs(&[(Back, 5), (Fewer, 5)]));
    let why = format!("{:#}", decode(&bytes).unwrap_err());
    assert!(why.contains("the program needs 12 JOC objects"), "{why}");
    let left = names(&dir);
    assert!(left.len() == 1 && left[0].contains(".partial"), "{left:?}");
    std::fs::remove_dir_all(&dir).unwrap();
}

/// The stream that is decoded is not written over by a later set of it.
#[test]
fn r20_p7_a_later_set_is_not_written_over_the_stream() {
    let bytes = stream(&runs(&[(Back, 5), (Flat, 3), (Front, 5)]));
    let dir = std::env::temp_dir().join(format!("oadec-p7-input-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let input = dir.join("set.002.wav");
    std::fs::write(&input, &bytes).unwrap();
    let options = ObjectOptions {
        adm: true,
        ..split()
    };
    let source = Source::file(&input);
    let ended = decode_objects(&source, &dir.join("set"), &options, &mut std::io::sink());
    assert!(ended.is_err());
    assert!(std::fs::read(&input).unwrap() == bytes);
    drop(source);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A frame of 5.1 of one block, 256 samples, without payloads: its
/// coefficients have no bits.
fn one_block() -> Vec<u8> {
    const BYTES: usize = 256;
    let mut w = oadec_synth::bits::BitWriter::new();
    for (bits, value) in [
        // syncword; strmtyp, substreamid, frmsiz, fscod, numblkscod, acmod,
        // lfeon, bsid, dialnorm, compre
        (16, 0x0B77),
        (5, 0),
        (11, BYTES as u64 / 2 - 1),
        (4, 0),
        (3, 7),
        (1, 1),
        (5, 16),
        (5, 31),
        (1, 0),
        // mixmdate, infomdate, convsync, addbsie
        (4, 0),
        // snroffststrg, the eight flags of the frame, cplinu
        (11, 0),
        // chexpstr D15 of five channels, lfeexpstr
        (10, 0b01_0101_0101),
        (1, 1),
        // convexpstre, frmcsnroffst, frmfsnroffst
        (11, 0),
        // dynrnge, spxinu, chbwcod
        (32, 0),
    ] {
        w.put(bits, value);
    }
    // the first exponent and groups of differences of 0, 73 coefficients of
    // a channel, with gainrng, and 7 of the LFE; convsnroffste
    for groups in [24, 24, 24, 24, 24, 2] {
        w.put(4, 15);
        for _ in 0..groups {
            w.put(7, 62);
        }
        w.put(if groups == 2 { 1 } else { 2 }, 0);
    }
    let mut frame = w.into_bytes();
    frame.resize(BYTES, 0);
    oadec_eac3::repair::fix_crcs(&mut frame).unwrap();
    frame
}

/// A part can begin or end with a frame of fewer blocks than six: what is
/// behind it begins so much earlier, and is what it is alone.
#[test]
fn r20_p7_a_short_frame_moves_the_parts_behind_it() {
    let bytes = stream(&runs(&[(Flat, 4), (Back, 8)]));
    let (flat, own) = (frames(&bytes, 0, 4), frames(&bytes, 4, 8));
    let short = one_block();
    let settled = 2 * FRAME;
    let (one, alone) = (damf("short-own", &own), render("short-own-render", &own));
    // the short frame, where the objects begin, and how many groups are ahead
    for (tag, ahead, samples, groups) in [
        (
            "short-last",
            [&flat[..], &short].concat(),
            4 * FRAME + 256,
            5,
        ),
        (
            "short-first",
            [&short[..], &flat].concat(),
            4 * FRAME + 256,
            5,
        ),
        ("short-alone", short.clone(), 256, 1),
    ] {
        // objects, and then channels again that begin with a short frame
        let bytes = [&ahead[..], &own, &short, &flat].concat();
        let (found, report) = sets(tag, &bytes, &split());
        let [set] = &found[..] else {
            panic!("{tag}: {}", found.len())
        };
        assert_eq!((set.verdict, set.partial), (Verdict::Clean, false), "{tag}");
        assert_eq!(set.rows.len(), one.rows.len(), "{tag}");
        assert!(set.rows[BANKS..] == one.rows[BANKS..], "{tag}");
        assert_eq!(set.metadata, one.metadata, "{tag}");
        assert_eq!(
            report["object_output"]["sets"][0]["stream_start"],
            serde_json::json!({"unit": groups, "byte": ahead.len(), "sample": samples}),
            "{tag}"
        );
        let set = render(tag, &bytes);
        assert_eq!((set.verdict, set.partial), (Verdict::Clean, false), "{tag}");
        let all = samples + 12 * FRAME + 256;
        assert_eq!(set.rows.len(), all - DECODER_DELAY, "{tag}");
        let coded = channels(&bytes);
        assert!(apart(&set.rows, &coded, 0..samples - DECODER_DELAY) < 1e-6);
        let to = 8 * FRAME - DECODER_DELAY - BANKS - FRAME;
        assert!(
            set.rows[samples + settled..samples + to] == alone.rows[settled..to],
            "{tag}"
        );
        let behind = samples + 8 * FRAME + 256;
        assert!(apart(&set.rows, &coded, behind..all - DECODER_DELAY) < 1e-6);
    }
}

/// Frames of a stream with these channels and no objects, `n` of them.
fn plain(channels: &str, n: usize) -> Vec<u8> {
    let of = |name: &str| carrier::fixture(&format!("../oadec-eac3/tests/fixtures/{name}.ec3"));
    match channels {
        "2.0" => frames(&of("eac3-20-48000"), 0, n),
        "5.0" => frames(&of("eac3-50"), 0, n),
        "5.1" => frames(&carrier::fixture(FIVE), 0, n),
        // an independent frame and a dependent one
        "7.1" => {
            let seven = carrier::fixture(TONES);
            let group = seven.len() / independent(&seven).len();
            seven[..n * group].to_vec()
        }
        _ => panic!("{channels}"),
    }
}

/// The findings of `set` that its channels are others: how many, or none.
fn others_told(set: &Set) -> u64 {
    let what = " mid-stream channel layout changes";
    let Some(at) = set.said.find(what) else {
        return 0;
    };
    let digits = set.said[..at].rsplit(|c: char| !c.is_ascii_digit());
    digits.into_iter().next().unwrap().parse().unwrap()
}

/// Every change among the channels of a part without objects is told once,
/// back to those the stream begins with too, before, between and behind the
/// objects; a part of one kind of channels that are all heard is not.
#[test]
fn r20_p7_every_change_of_channels_beside_objects_of_5_1_is_told() {
    every_change_is_told(&stream(&[Back; 4]));
}

/// And beside those whose core has the channels of a dependent substream.
#[test]
fn r20_p7_every_change_of_channels_beside_objects_of_5_1_2_is_told() {
    every_change_is_told(&carrier::fixture(DEPENDENT)[..4 * 4608]);
}

fn every_change_is_told(objects: &[u8]) {
    const N: usize = 2;
    const KINDS: [&str; 4] = ["2.0", "5.0", "5.1", "7.1"];
    let layout = layout_named("7.1.4").unwrap();
    let wide = ObjectOptions {
        render: Some(RenderTo::speakers(layout, PcmForm::of(Container::Pcm))),
        ..options()
    };
    // what the parts are made of: one kind, two, and there and back
    let mut parts: Vec<Vec<&str>> = Vec::new();
    for a in KINDS {
        parts.push(vec![a]);
        for b in KINDS.into_iter().filter(|b| *b != a) {
            parts.push(vec![a, b]);
            parts.push(vec![a, b, a]);
        }
    }
    parts.push(KINDS.to_vec());
    parts.push(KINDS.into_iter().rev().collect());
    for part in &parts {
        let flat: Vec<u8> = part.iter().flat_map(|kind| plain(kind, N)).collect();
        // 7.1 is heard as its independent substream has it, and that is told
        // of each of its groups, the first of them included
        let told = part.iter().enumerate().map(|(k, kind)| match *kind {
            "7.1" => N as u64,
            _ => u64::from(k > 0),
        });
        let told: u64 = told.sum();
        for (place, bytes) in [
            ("before", [&flat[..], objects].concat()),
            ("between", [objects, &flat, objects].concat()),
            ("behind", [objects, &flat].concat()),
        ] {
            let tag = format!("{place}: {part:?}");
            let source = Source::memory("order", bytes);
            let set = written_from(
                &format!("order-{}", objects.len()),
                &source,
                &wide,
                JocCompat::default(),
            );
            let set = set.unwrap_or_else(|e| panic!("{tag}: {e:#}"));
            assert_eq!(others_told(&set), told, "{tag}: {}", set.said);
            let clean = set.verdict == Verdict::Clean;
            assert_eq!(clean, told == 0, "{tag}: {}", set.said);
            assert!(!set.partial, "{tag}");
        }
    }
}

/// What a file and a pipe of the same bytes give is the same, an output or why
/// there is none, whatever comes ahead of the objects.
#[test]
fn r20_p7_a_file_and_a_pipe_give_the_same_answer() {
    for parts in [
        vec![(Flat, 4), (Placeless, 1), (Whole, 6)],
        vec![(Flat, 4), (Placeless, 1), (Config, 6)],
        vec![(Flat, 4), (Placeless, 1), (Flat, 2), (Config, 6)],
        vec![(Flat, 4), (Placeless, 2)],
        vec![(Flat, 4), (Damaged, 1)],
        vec![(Flat, 4), (WrongSize, 1), (Flat, 4), (Whole, 6)],
        vec![(Flat, 4), (WrongConfig, 1), (Whole, 6)],
        vec![(Damaged, 1), (Flat, 4)],
        vec![(Damaged, 1), (Flat, 4), (Whole, 6)],
        vec![(Damaged, 2), (Placeless, 1), (Flat, 2), (Config, 6)],
        vec![(WrongSize, 1), (Flat, 4), (Whole, 6)],
        vec![(Missing, 2), (Flat, 2), (Whole, 6)],
    ] {
        let bytes = stream(&runs(&parts));
        for (what, options) in [
            ("render", rendered()),
            ("damf", options()),
            ("split", split()),
        ] {
            let decoded =
                |source: &Source| sets_from("answer", source, &options, JocCompat::default());
            let of = |source: &Source| match decoded(source) {
                Ok((sets, mut report)) => {
                    // but for how long it took
                    let said = |set: &Set| -> Vec<String> {
                        let lines = set.said.lines().filter(|line| !line.starts_with("core: "));
                        lines.map(str::to_string).collect()
                    };
                    let sets: Vec<_> = sets
                        .into_iter()
                        .map(|s| (said(&s), s.rows, s.metadata, s.verdict, s.partial))
                        .collect();
                    Ok((sets, report["object_output"].take()))
                }
                Err(e) => Err(format!("{e:#}")),
            };
            let file = of(&Source::memory("answer", bytes.clone()));
            let pipe = of(&piped("answer", &bytes));
            assert!(
                file == pipe,
                "{what} {parts:?}: {:?} and {:?}",
                file.map(|f| f.0.len()),
                pipe.map(|p| p.0.len())
            );
        }
    }
}

/// A payload that is not as long as it says begins no objects: none end
/// behind it, and those that come have their outputs, each of which tells of
/// the payload.
#[test]
fn r20_p7_a_damaged_payload_ahead_of_the_objects_does_not_end_them() {
    for (at, parts) in [
        (9, vec![(Flat, 4), (WrongSize, 1), (Flat, 4), (Back, 6)]),
        (5, vec![(WrongSize, 1), (Flat, 4), (Back, 6)]),
    ] {
        let bytes = stream(&runs(&parts));
        let own = damf("hurt-own", &frames(&bytes, at, 6));
        let set = damf("hurt-ahead", &bytes);
        assert_eq!((set.verdict, set.partial), (Verdict::Faulty, false));
        set.says("1 JOC payloads whose declared size was wrong");
        let begin = at * FRAME;
        assert_eq!(set.rows.len(), begin + 6 * FRAME - DECODER_DELAY);
        assert!(set.rows[..begin].iter().flatten().all(|s| *s == 0.0));
        assert!(set.rows[begin + BANKS..] == own.rows[BANKS..]);
        let set = render("hurt-ahead-render", &bytes);
        assert_eq!((set.verdict, set.partial), (Verdict::Faulty, false));
        assert_eq!(set.rows.len(), begin + 6 * FRAME - DECODER_DELAY);
        let (found, _) = sets("hurt-ahead-split", &bytes, &split());
        assert_eq!(found.len(), 1);
        assert!(found[0].rows[BANKS..] == own.rows[BANKS..]);
    }
}

/// A stream that fails: these bytes, and an error in the place of the rest.
struct Failing(std::io::Cursor<Vec<u8>>);

impl std::io::Read for Failing {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self.0.read(buf)? {
            0 => Err(std::io::Error::other("the disk is gone")),
            n => Ok(n),
        }
    }
}

/// An error of reading behind channels is told as one, and not as a stream
/// without objects.
#[test]
fn r20_p7_an_error_of_reading_behind_channels_is_told() {
    let bytes = stream(&[Flat; FRAMES]).repeat(3);
    for options in [rendered(), options(), split()] {
        let source = Source::once("fails", Failing(std::io::Cursor::new(bytes.clone())));
        let why = refused("fails", &source.unwrap(), &options);
        assert_eq!(why, "the disk is gone");
    }
}

/// Puts other bytes into a file as soon as a walk over it is told how far it
/// is.
#[derive(Debug, Clone)]
struct Swap(PathBuf, Vec<u8>);

impl oadec_engine::source::Watcher for Swap {
    fn begin(&self, _: &'static str, _: u64) -> Box<dyn oadec_engine::source::Walk> {
        Box::new(self.clone())
    }
}

impl oadec_engine::source::Walk for Swap {
    fn at(&mut self, _: u64) {
        if !self.1.is_empty() {
            std::fs::write(&self.0, std::mem::take(&mut self.1)).unwrap();
        }
    }
}

/// A file that is another when its objects are read than it was when they were
/// looked for is no success: the output ends before objects that are others,
/// and one whose objects are gone says so.
#[test]
fn r20_p7_objects_that_are_not_those_found_ahead_are_told() {
    // the look ahead is over when the decode reads for the second time
    let ahead = [stream(&[Flat; 4]), vec![0; 4 << 20]].concat();
    let of = |part| [&ahead[..], &stream(&[part; 6])].concat();
    let others = "configuration change (the JOC objects are not those the stream had when it was \
                  read ahead); the output ends there";
    let gone = "1 stream without the JOC objects it had when it was read ahead";
    let dir = std::env::temp_dir().join(format!("oadec-p7-swap-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    for (now, groups, told) in [
        (Whole, 10, None),
        (Config, 4, Some(others)),
        (Bedless, 4, Some(others)),
        (Flat, 10, Some(gone)),
    ] {
        let path = dir.join("stream.ec3");
        std::fs::write(&path, of(Whole)).unwrap();
        let source = Source::file(&path).watched(std::sync::Arc::new(Swap(path, of(now))));
        let set = written_from("swap", &source, &rendered(), JocCompat::default()).unwrap();
        for text in [others, gone] {
            assert_eq!(set.said.contains(text), told == Some(text), "{}", set.said);
        }
        assert_eq!(set.partial, told == Some(others), "{now:?}");
        assert_eq!(set.rows.len(), groups * FRAME - DECODER_DELAY, "{now:?}");
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

/// What is missing where a set ends is told at the first sample of the next,
/// the sets one behind the other.
#[test]
fn r20_p7_a_gap_between_two_sets_is_told_where_the_second_begins() {
    let bytes = stream(&runs(&[(Whole, 6), (Gone, 2), (Config, 6)]));
    let source = Source::memory("between", bytes);
    let dir = std::env::temp_dir().join(format!("oadec-p7-between-{}", std::process::id()));
    let said = &mut std::io::sink();
    let objects = decode_objects(&source, &dir.join("set"), &split(), said).unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
    let findings = objects.findings().unwrap();
    let places: Vec<_> = (findings.missing().iter())
        .map(|m| (m.sample, m.samples))
        .collect();
    let first = 6 * FRAME - DECODER_DELAY;
    assert_eq!(places, [(Some(first as u64), Some(2 * FRAME as u64))]);
}

/// The objects are made of the channels of their own group, where a damaged
/// one of fewer came first.
#[test]
fn r20_p7_a_damaged_group_of_fewer_channels_does_not_lay_the_objects_out() {
    let objects = carrier::fixture(DEPENDENT);
    let mut hurt = plain("5.1", 1);
    let last = hurt.len() - 3;
    hurt[last] ^= 1;
    let set = damf("hurt-five", &[&hurt[..], &objects].concat());
    let own = damf("hurt-five-own", &objects);
    assert_eq!((set.verdict, set.partial), (Verdict::Faulty, false));
    assert_eq!(set.rows.len(), 25 * FRAME - DECODER_DELAY);
    assert!(set.rows[FRAME + BANKS..] == own.rows[BANKS..]);
}

// The channels a stream begins with, for a receiver of the objects (round 21,
// P8b).

/// A renderer behind the object reader, to 7.1.4: what a receiver has to do
/// with the channels a stream begins with, and nothing the reader does not
/// tell it.
#[derive(Default)]
struct Player {
    config: Option<ObjectConfig>,
    timeline: Timeline,
    renderer: Option<Renderer>,
    rows: Vec<Vec<f64>>,
    /// Every event, a block of samples by its place and its sum.
    events: Vec<String>,
    /// The groups the objects begin at, and the samples.
    begins: Vec<(u64, u64)>,
    matched: Vec<usize>,
}

impl Player {
    fn open(&mut self, config: &ObjectConfig) {
        let channel = |column: &ObjectColumn| match *column {
            ObjectColumn::Channel { channel, .. } => Some(channel),
            _ => None,
        };
        let channels: Vec<_> = config.columns.iter().filter_map(channel).collect();
        let programme = &config.columns[..config.columns.len() - channels.len()];
        let elements = programme.iter().map(|column| ElementSpec {
            id: column.element_id(),
            kind: match *column {
                ObjectColumn::Bed { channel, .. } => Element::Bed(channel),
                ObjectColumn::Dynamic { .. } => Element::Object,
                _ => panic!("{column:?} in {:?}", config.columns),
            },
        });
        let elements: Vec<_> = elements.collect();
        let layout = layout_named("7.1.4").unwrap();
        let mut renderer = Renderer::new(layout, &elements)
            .unwrap()
            .with_initial_ramp();
        renderer.add_channels(&channels);
        self.renderer = Some(renderer);
        self.timeline = config.timeline();
        assert!(self.config.replace(config.clone()).is_none());
    }

    fn play(&mut self, block: &ObjectBlock<'_>) {
        let renderer = self.renderer.as_mut().unwrap();
        assert_eq!(block.first_sample, renderer.position());
        assert_eq!(block.columns, renderer.elements());
        let input: Vec<f32> = (block.pcm.iter())
            .map(|&v| v as f32 / 8_388_608.0)
            .collect();
        let mut output = vec![0.0; block.frames * 12];
        renderer.render(&input, &mut output);
        let row = |row: &[f32; 12]| row.iter().map(|&v| f64::from(v)).collect();
        self.rows.extend(output.as_chunks().0.iter().map(row));
    }
}

impl ObjectSink for Player {
    fn on_event(&mut self, event: ObjectEvent<'_>) -> SinkResult {
        let told = match &event {
            ObjectEvent::Pcm(block) => {
                let sum = block
                    .pcm
                    .iter()
                    .fold(0i64, |sum, &v| sum * 31 % 1_000_003 + i64::from(v));
                format!("pcm {} {} {sum}", block.unit, block.first_sample)
            }
            event => format!("{event:?}"),
        };
        self.events.push(told);
        match event {
            ObjectEvent::Opened(config) => self.open(config),
            ObjectEvent::Finding(ObjectFinding::ObjectsBegin {
                unit, at_sample, ..
            }) => {
                self.begins.push((unit, at_sample));
                self.timeline.current.clear();
                self.renderer.as_mut().unwrap().begin_anew(at_sample);
            }
            ObjectEvent::Metadata(update) => {
                self.matched.push(update.matched_columns);
                // of other columns than the programme has, the channels before
                // the objects not counted among them
                let columns = self.config.as_ref().unwrap().columns.iter();
                let ahead = |c: &&ObjectColumn| matches!(c, ObjectColumn::Channel { .. });
                let columns = columns.len() - columns.clone().filter(ahead).count();
                if update.matched_columns < columns || update.payload.object_count != columns {
                    return Ok(());
                }
                let renderer = self.renderer.as_mut().unwrap();
                let (oamd, from) = (update.payload, update.first_sample);
                let offset = u64::from(update.container_offset);
                let base = update.base_sample;
                let pushed = self.timeline.push(oamd, base, offset, |event| {
                    // one of a programme with more elements has no column
                    let pushed = renderer.push_event(event);
                    assert!(matches!(pushed, Ok(()) | Err(RenderError::UnknownId(_))));
                });
                if pushed.is_ok() {
                    let program = &oamd.program;
                    renderer.set_bed_distribution(program.bed_chan_distribute, &program.beds, from);
                    if let Some(trims) = oamd.trim_element() {
                        renderer.set_trims(Trims::from_element(trims), from);
                    }
                }
            }
            ObjectEvent::Pcm(block) => self.play(&block),
            _ => {}
        }
        Ok(())
    }
}

/// `bytes`, read `piece` bytes at a time.
struct Pieces<'a>(&'a [u8], usize);

impl std::io::Read for Pieces<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = buf.len().min(self.1);
        self.0.read(&mut buf[..n])
    }
}

fn leading() -> ObjectStreamOptions {
    let mut options = ObjectStreamOptions::default();
    options.leading_channels = true;
    options
}

/// What the reader gives of `bytes`, the same however they arrive.
fn heard(bytes: &[u8], options: &ObjectStreamOptions) -> (Result<ObjectEnd, ObjectError>, Player) {
    let [(end, player), pieces] = [usize::MAX, 257].map(|piece| {
        let mut player = Player::default();
        let end = decode_object_reader(Pieces(bytes, piece), options, &mut player);
        (end, player)
    });
    assert_eq!(format!("{end:?}"), format!("{:?}", pieces.0));
    assert!(player.events == pieces.1.events);
    (end, player)
}

/// The render of the engine that a receiver without the steps of a player
/// makes.
fn render_as_streamed(tag: &str, bytes: &[u8]) -> Set {
    let mut to = RenderTo::speakers(layout_named("7.1.4").unwrap(), PcmForm::of(Container::Pcm));
    to.timing = RenderTiming::Stream;
    let options = ObjectOptions {
        render: Some(to),
        ..ObjectOptions::default()
    };
    let mut set = written(tag, bytes, &options);
    // the rows are read as those of six loudspeakers
    set.rows = set
        .rows
        .as_chunks::<2>()
        .0
        .iter()
        .map(|two| two.concat())
        .collect();
    set
}

/// The reader gives `bytes` whole, and what is made of it is what the engine
/// renders. An error is counted where the render has a fault, and nowhere else
/// but for what a counter shows to be missing.
fn plays_as_rendered(tag: &str, bytes: &[u8]) -> Player {
    plays_as(tag, bytes, bytes, 0..0)
}

/// [`plays_as_rendered`], the sound that of a render of `clean`, whose frames
/// are others at the rows `other`: the dither of a frame goes by its last
/// bytes.
fn plays_as(tag: &str, bytes: &[u8], clean: &[u8], other: std::ops::Range<usize>) -> Player {
    let (end, player) = heard(bytes, &leading());
    let Ok(ObjectEnd::Complete(stats)) = end else {
        panic!("{tag}: {end:?}")
    };
    let set = render_as_streamed(tag, bytes);
    let clean = render_as_streamed(tag, clean).rows;
    assert_eq!(player.rows.len(), clean.len(), "{tag}");
    for (rows, most) in [
        (0..other.start, 1 << 20),
        (other.clone(), 1 << 15),
        (other.end..clean.len(), 1 << 20),
    ] {
        let far = apart(&player.rows, &clean, rows);
        assert!(far <= 1.0 / f64::from(most), "{tag}: {far}");
    }
    let missing = |e: &&String| e.starts_with("Finding(Gap") && e.contains(" bytes: 0,");
    let missing = player.events.iter().filter(missing).count();
    assert_eq!(
        stats.errors > missing as u64,
        set.verdict == Verdict::Faulty,
        "{tag}: {stats:?}, {}",
        set.said
    );
    player
}

/// The channels alone that a stream begins with come in columns of their own,
/// behind those of the programme, and the objects where their metadata has
/// them first: together they are what a render of the stream plays.
#[test]
fn r21_p8b_a_receiver_plays_the_channels_a_stream_begins_with() {
    let column = |c: &ObjectColumn| matches!(c, ObjectColumn::Channel { .. });
    for (name, parts, begin) in [
        ("back", runs(&[(Flat, 8), (Back, 12)]), (8, 0)),
        ("front", runs(&[(Flat, 8), (Front, 12)]), (8, 320)),
        ("one", runs(&[(Flat, 1), (Back, 3)]), (1, 0)),
        // known at the end of the stream alone
        ("short", runs(&[(Flat, 1), (Back, 1)]), (1, 0)),
        ("spread", runs(&[(Flat, 3), (Spread, 6)]), (3, 0)),
        ("untrimmed", runs(&[(Flat, 3), (Untrimmed, 6)]), (3, 0)),
        (
            "placeless",
            runs(&[(Flat, 4), (Placeless, 2), (Back, 8)]),
            (6, 0),
        ),
        (
            "bare",
            runs(&[(Flat, 3), (Bare, 2), (Flat, 1), (Back, 6)]),
            (6, 0),
        ),
        // with a fault, which is told
        ("lost", runs(&[(Flat, 4), (Damaged, 1), (Back, 9)]), (5, 0)),
        ("hurt", runs(&[(Damaged, 1), (Flat, 5), (Back, 8)]), (6, 0)),
        (
            "size",
            runs(&[(WrongSize, 1), (Flat, 5), (Back, 6)]),
            (6, 0),
        ),
        (
            "cut",
            runs(&[(Flat, 4), (Back, 4), (Gone, 1), (Back, 4)]),
            (4, 0),
        ),
    ] {
        let player = plays_as_rendered(&format!("p8b-{name}"), &stream(&parts));
        let place = (begin.0, begin.0 * FRAME as u64 + begin.1);
        assert_eq!(player.begins, [place], "{name}");
        let columns = &player.config.as_ref().unwrap().columns;
        // a 5.1 bed and ten objects, and the six channels
        assert_eq!(columns.len(), 22, "{name}");
        assert!(columns[16..].iter().all(column), "{name}");
        assert!(!columns[..16].iter().any(column), "{name}");
        assert!(columns[16..].iter().all(|c| c.element_id().is_none()));
        // the columns of the programme are those of the metadata, but of the
        // group without a payload, whose metadata is of another programme
        let others = player.matched.iter().filter(|&&n| n != 16).count();
        assert_eq!(others, usize::from(name == "missing"), "{name}");
        let timeline = format!("{:?}", player.config.as_ref().unwrap().timeline());
        assert!(timeline.contains("columns: Some(16)"), "{timeline}");
        // a payload that is not as it should be is told of its own group
        let told: Vec<_> = (player.events.iter())
            .filter(|e| e.contains("invalid EMDF, OAMD or JOC payload"))
            .collect();
        let of = match name {
            "missing" => Some("unit: 4, count: 1,"),
            "size" => Some("unit: 0, count: 1,"),
            _ => None,
        };
        assert_eq!(told.len(), usize::from(of.is_some()), "{name}: {told:?}");
        assert!(of.is_none_or(|of| told[0].contains(of)), "{name}: {told:?}");
        // what is told of the beginning comes before the metadata of its group
        let at = |start: &str| player.events.iter().position(|e| e.starts_with(start));
        assert!(at("Opened") < at("Finding(ObjectsBegin"), "{name}");
        let first = at("Finding(ObjectsBegin") < at("Metadata");
        assert_eq!(first, name != "missing", "{name}");
    }
}

/// Payloads that are damaged begin no objects where channels alone go on behind
/// them: those play on, and the first objects that are whole come in behind.
/// Where metadata beside the damage has a place for the objects they have come
/// in with it, silent, and the channels come back.
#[test]
fn r21_p8b_damaged_payloads_among_the_channels_end_nothing() {
    let at = |unit: u64| (unit, unit * FRAME as u64);
    let parts = runs(&[(Flat, 3), (WrongSize, 1), (Flat, 3), (Whole, 6)]);
    let player = plays_as_rendered("p8b-among", &stream(&parts));
    assert_eq!(player.begins, [at(3), at(7)]);
}

/// The channels before the objects can be others than those the objects are
/// made of, and the decoder is laid out for the first: of fewer all are heard
/// and no fault is told, of more those of the independent substream.
#[test]
fn r21_p8b_the_channels_ahead_can_be_others_than_those_of_the_objects() {
    let (objects, five) = (carrier::fixture(DEPENDENT), carrier::fixture(FIVE));
    let two = carrier::fixture("../oadec-eac3/tests/fixtures/eac3-20-48000.ec3");
    let seven = carrier::fixture(TONES);
    let scene = stream(&[Back; 12]);
    let player = plays_as_rendered("p8b-fewer", &[&five[..], &objects].concat());
    let channels = |player: &Player| {
        let columns = &player.config.as_ref().unwrap().columns;
        let channels = columns
            .iter()
            .filter(|c| matches!(c, ObjectColumn::Channel { .. }));
        channels.count()
    };
    // those of the objects, though the stream begins with six
    assert_eq!(channels(&player), 8);
    let player = plays_as_rendered("p8b-two", &[&two[..], &scene].concat());
    assert_eq!(channels(&player), 6);
    let told = |e: &&String| e.contains("did not carry the active channel layout");
    let player = plays_as_rendered("p8b-more", &[&seven[..], &scene].concat());
    assert_eq!(channels(&player), 6);
    // the channels of its dependent frames are not heard, which is told
    let ahead = independent(&seven).len();
    assert_eq!(player.events.iter().filter(told).count(), ahead);
    // channels that become fewer can have lost a substream
    let flat = stream(&[Flat; 6]);
    let player = plays_as_rendered("p8b-fewer-later", &[&flat[..], &two, &scene].concat());
    assert_eq!(player.events.iter().filter(told).count(), 1);
}

/// A channel ahead has a column where the objects are made of it, and not for
/// being a loudspeaker of the beds: the LFE of 5.1 has none before objects made
/// of five channels.
#[test]
fn r21_p8b_a_channel_ahead_is_one_the_objects_are_made_of() {
    let mut oamd = described(0, 62, 0, Back);
    oamd.object_count = 15;
    let ElementBody::Object(object) = &mut oamd.elements[0].body else {
        panic!("{oamd:?}")
    };
    object.objects.remove(3);
    let Program::Mixed(program) = &mut oamd.program else {
        panic!("{oamd:?}")
    };
    program.beds = vec![Bed::Standard(0b11_0100_0000)];
    let oamd = oamd.write().unwrap();
    let gains = vec![vec![0.5; 5]; 15];
    let five = plain("5.0", 8);
    let objects = carrier::with_containers(&five, |g| {
        let spec = PayloadSpec::dense_static(3, &gains, Quant::Coarse, 2, g as u16 + 8);
        let joc = write_joc(&spec);
        Some(carrier::emdf_container(&[
            (PAYLOAD_ID_OAMD, &oamd),
            (PAYLOAD_ID_JOC, &joc),
        ]))
    })
    .unwrap();
    plays_as_rendered("p8b-five", &[&five[..], &objects].concat());
    let (two, ahead) = (plain("2.0", 8), plain("5.1", 8));
    let (end, _) = heard(&[&two[..], &ahead, &objects].concat(), &leading());
    let Ok(ObjectEnd::Stopped { change, .. }) = end else {
        panic!("{end:?}")
    };
    assert_eq!((change.unit, change.reason), (8, ObjectStopReason::Columns));
    let (end, _) = heard(&[&ahead[..], &objects].concat(), &leading());
    assert!(matches!(end, Err(ObjectError::Decode(_))), "{end:?}");
}

/// Metadata of another programme before the first objects says nothing of
/// theirs: they are heard as without it, in a render of the stream too, and of
/// all the payloads it alone is told as damage.
#[test]
fn r21_p8b_metadata_of_others_before_the_objects_shuts_none_out() {
    for (before, other, behind) in [(4, Missing, 0), (3, WrongSize, 3)] {
        let parts = [(Flat, before), (other, 1), (Flat, behind), (Back, 9)];
        let bytes = stream(&runs(&parts));
        let ahead = before + 1 + behind;
        let clean = stream(&runs(&[(Flat, ahead), (Back, 9)]));
        // the rows the frame overlaps
        let own = before * FRAME - DECODER_DELAY..(before + 1) * FRAME;
        let player = plays_as("p8b-others", &bytes, &clean, own);
        assert_eq!(player.begins, [(ahead as u64, (ahead * FRAME) as u64)]);
        assert_eq!(player.matched[..2], [0, 16]);
        let told = |e: &&String| e.contains("OAMD does not match");
        assert_eq!(player.events.iter().filter(told).count(), 1, "{other:?}");
        // beside the payload of JOC that is missing or wrong
        let told = |e: &&String| e.contains("invalid EMDF, OAMD or JOC payload");
        assert_eq!(player.events.iter().filter(told).count(), 1, "{other:?}");
        let loud = |rows: &[Vec<f64>]| {
            let rows = rows[(ahead + 3) * FRAME..].iter().flatten();
            rows.fold(0.0, |loud: f64, v| loud.max(v.abs()))
        };
        assert!(loud(&player.rows) > 0.1);
        let set = render_as_streamed("p8b-shut-out", &bytes);
        assert!(loud(&set.rows) > 0.1);
    }
}

/// A payload of JOC without metadata begins no objects, and none end behind
/// it.
#[test]
fn r21_p8b_matrices_without_metadata_begin_no_objects() {
    let parts = runs(&[(Flat, 4), (Placeless, 2), (Flat, 4), (Back, 6)]);
    let player = plays_as_rendered("p8b-matrices", &stream(&parts));
    assert_eq!(player.begins, [(10, 10 * FRAME as u64)]);
}

/// The objects begin where their container has their metadata in the frame.
#[test]
fn r21_p8b_the_objects_begin_at_the_place_of_their_container() {
    let gains = vec![vec![0.5; 5]; 15];
    let oamd = placed(0, 62, 10);
    let bytes = carrier::with_containers(&stream(&[Back; 6]), |g| {
        let spec = PayloadSpec::dense_static(3, &gains, Quant::Coarse, 2, g as u16 + 8);
        let joc = write_joc(&spec);
        let payloads = [(PAYLOAD_ID_OAMD, &oamd[..]), (PAYLOAD_ID_JOC, &joc)];
        Some(carrier::emdf_container_at(500, &payloads))
    });
    let bytes = [stream(&[Flat; 4]), bytes.unwrap()].concat();
    let player = plays_as_rendered("p8b-offset", &bytes);
    assert_eq!(player.begins, [(4, 4 * FRAME as u64 + 500 + 320)]);
}

/// What is read ahead goes by the same rule for checksums as the delivery:
/// where damaged frames are decoded, the stream begins with their objects.
#[test]
fn r21_p8b_damaged_frames_that_are_decoded_are_read_ahead_so() {
    let bytes = stream(&runs(&[(Damaged, 2), (Flat, 4), (Back, 6)]));
    let of = |on: bool| {
        let mut options = ObjectStreamOptions::default();
        options.leading_channels = on;
        options.on_crc_error = Some(OnCrcError::Decode);
        heard(&bytes, &options)
    };
    let ((end, with), (_, without)) = (of(true), of(false));
    let Ok(ObjectEnd::Stopped { change, .. }) = end else {
        panic!("{end:?}")
    };
    // the scene's own payloads, and those of another programme behind them
    assert_eq!((change.unit, change.reason), (6, ObjectStopReason::Columns));
    assert!(with.events == without.events);
}

/// A delivery is of one part with objects: it ends where they do, as it does
/// where the stream begins with them, and where a channel ahead has no column.
#[test]
fn r21_p8b_a_receiver_of_leading_channels_is_given_one_part() {
    let parts = runs(&[(Flat, 4), (Back, 6), (Flat, 4), (Back, 4)]);
    let back = carrier::fixture("../oadec-eac3/tests/fixtures/eac3-31.ec3");
    let ahead = stream(&[Flat; 6]);
    let scene = stream(&[Back; 6]);
    for (bytes, unit, reason) in [
        (stream(&parts), 10, ObjectStopReason::JocEnded),
        (
            [&ahead[..], &back, &scene].concat(),
            6,
            ObjectStopReason::Columns,
        ),
        (
            stream(&runs(&[(Flat, 4), (Back, 6), (Bedless, 4)])),
            10,
            ObjectStopReason::Columns,
        ),
        (
            stream(&runs(&[(Flat, 4), (Back, 6), (Config, 4)])),
            10,
            ObjectStopReason::JocMapping,
        ),
    ] {
        let (end, player) = heard(&bytes, &leading());
        let Ok(ObjectEnd::Stopped { stats, change, .. }) = end else {
            panic!("{end:?}")
        };
        assert_eq!((change.unit, change.reason), (unit, reason));
        assert_eq!(
            stats.samples as usize,
            unit as usize * FRAME - DECODER_DELAY
        );
        if reason == ObjectStopReason::Columns && player.begins.is_empty() {
            let set = render_as_streamed("p8b-no-place", &bytes);
            assert!(set.partial && set.rows == player.rows);
        } else {
            let whole = render_as_streamed("p8b-part", &frames(&bytes, 0, unit as usize));
            assert!(apart(&player.rows, &whole.rows, 0..whole.rows.len()) < 1e-6);
        }
    }
    // no channel of the first group has a place
    let (end, player) = heard(&[&back[..], &scene].concat(), &leading());
    let Err(ObjectError::Decode(why)) = end else {
        panic!("{end:?}")
    };
    assert_eq!(
        why.to_string(),
        "frame group 0: a channel before the JOC objects has no loudspeaker"
    );
    assert!(player.config.is_none());
}

/// Nothing is another where the option has nothing to do, and a stream of
/// channels alone is refused with it and without it, with the same findings.
/// Without it so is one that begins with channels.
#[test]
fn r21_p8b_the_option_changes_no_other_stream() {
    let mut junk = stream(&[Whole; 6]);
    let third = independent(&junk)[..3].concat().len();
    junk.splice(third..third, [0x55; 333]);
    let mut lost = stream(&[Whole; 6]);
    let third = independent(&lost)[..2].concat().len();
    lost[third + 2] |= 0xC0;
    let hurt = |part, n| stream(&runs(&[(Damaged, n), (part, 6)]));
    for bytes in [
        stream(&[Whole; 8]),
        stream(&runs(&[(Whole, 4), (Flat, 4)])),
        stream(&with(Damaged, [3, 4])),
        hurt(Whole, 3),
        junk,
        lost,
        carrier::fixture(TONES),
        carrier::fixture(DEPENDENT),
        stream(&[Flat; 6]),
        hurt(Flat, 2),
    ] {
        let (without, with) = (
            heard(&bytes, &ObjectStreamOptions::default()),
            heard(&bytes, &leading()),
        );
        assert_eq!(format!("{:?}", without.0), format!("{:?}", with.0));
        assert!(without.1.events == with.1.events);
    }
    for bytes in [stream(&[Flat; 6]), stream(&runs(&[(Flat, 2), (Back, 6)]))] {
        let (end, player) = heard(&bytes, &ObjectStreamOptions::default());
        assert!(matches!(end, Err(ObjectError::NoObjects)), "{end:?}");
        assert!(player.config.is_none());
    }
}

/// Skipped bytes and a syncframe whose header does not read are told of the
/// part that is held too, at their place.
#[test]
fn r21_p8b_what_is_held_of_a_stream_is_told_as_it_came() {
    let mut bytes = stream(&runs(&[(Flat, 6), (Back, 6)]));
    let sizes: Vec<_> = independent(&bytes).iter().map(|f| f.len()).collect();
    let at = |n: usize| sizes[..n].iter().sum::<usize>();
    bytes[at(4) + 2] |= 0xC0;
    bytes.splice(at(2)..at(2), [0x55; 333]);
    let player = plays_as_rendered("p8b-held", &bytes);
    let gaps: Vec<_> = (player.events.iter())
        .filter(|e| e.starts_with("Finding(Gap"))
        .collect();
    let places = [
        (2, at(2), 333, 2 * FRAME),
        (4, at(4) + 333, sizes[4], 4 * FRAME),
    ];
    assert_eq!(gaps.len(), places.len(), "{gaps:?}");
    for (gap, (unit, offset, skipped, at)) in gaps.iter().zip(places) {
        assert!(gap.contains(&format!("unit: {unit},")), "{gap}");
        assert!(
            gap.contains(&format!("offset: {offset}, bytes: {skipped},")),
            "{gap}"
        );
        assert!(gap.contains(&format!("at_sample: {at} ")), "{gap}");
    }
}

/// The first problem that is named is one the verdict rests on: a change of
/// channels that are all heard is none, and what comes behind it is named, of
/// the programme too. One that is not heard whole is named as it was, behind
/// one that is as well.
#[test]
fn r21_p10_the_first_problem_is_no_change_of_channels_that_are_heard() {
    const FIRST: &str = "first problem: ";
    let (objects, five) = (carrier::fixture(DEPENDENT), carrier::fixture(FIVE));
    let bytes = [&five[..], &objects, &[0; 7]].concat();
    let set = render("first-problem", &bytes);
    set.says("7 bytes skipped");
    set.is_silent_about("mid-stream channel layout changes");
    set.is_silent_about("the programme changed");
    // a dependent frame that is there twice, behind the change
    let (head, tail) = objects.split_at(8 * 4608);
    let twice = [&five[..], head, &tail[2304..4608], tail].concat();
    let set = render("first-problem-twice", &twice);
    set.says("1 substream frames repeated within one group");
    set.is_silent_about("the programme changed");
    set.says(&format!("{FIRST}group 19, dependent substream 0:"));
    // two channels among the six are a change, whatever is heard whole
    let two = plain("2.0", 2);
    let cut = [&five[..], &two, &objects].concat();
    let set = render("first-problem-cut", &cut);
    assert!(others_told(&set) > 0, "{}", set.said);
    set.says(&format!("{FIRST}group 12: the programme changed from"));
    let behind = [plain("5.1", 2), two].concat();
    let both = [&five[..], &objects[..4 * 4608], &behind, &objects].concat();
    let set = render("first-problem-both", &both);
    assert!(others_told(&set) > 0, "{}", set.said);
    set.says(&format!("{FIRST}group 18: the programme changed from"));
}

/// What `set` says went wrong first.
fn first_problem(set: &Set) -> Option<&str> {
    let mut lines = set.said.lines();
    lines.find_map(|line| line.strip_prefix("first problem: "))
}

/// A channel that is not heard is named as the first problem though the
/// decoder counts no change there: the output is of others than the programme
/// began with, or its channels have changed among those that are.
#[test]
fn r21_p10_channels_that_are_cut_are_a_first_problem() {
    let layout = layout_named("7.1.4").unwrap();
    let wide = ObjectOptions {
        render: Some(RenderTo::speakers(layout, PcmForm::of(Container::Pcm))),
        ..options()
    };
    let (tones, scene) = (carrier::fixture(TONES), carrier::fixture(SCENE));
    let objects = stream(&[Back; 4]);
    let names = |all: &str| format!("{:?}", all.split(' ').collect::<Vec<_>>());
    let five = names("L C R Ls Rs LFE");
    let seven = names("L C R Ls Rs LFE Lrs Rrs");
    let of_seven =
        format!("group 0: not all of the channels {seven} are heard in an output made of {five}");
    for (what, bytes, told, first) in [
        // the objects are heard whole, or the output ends before a change
        (
            "five",
            [&tones[..], &scene[..5 * BYTES]].concat(),
            40,
            &of_seven,
        ),
        // and the substream that leaves with the channels is no fault
        (
            "six",
            [&tones[..], &scene[..6 * BYTES]].concat(),
            40,
            &of_seven,
        ),
        (
            "alone",
            [&objects[..], &plain("2.0", 2), &plain("5.1", 2)].concat(),
            1,
            &format!("group 6: the channels changed to {five}"),
        ),
    ] {
        for (tag, options) in [("5.1", None), ("7.1.4", Some(&wide))] {
            let tag = format!("cut-{what}-{tag}");
            let set = options.map_or_else(
                || render(&tag, &bytes),
                |options| written(&tag, &bytes, options),
            );
            assert_eq!(others_told(&set), told, "{tag}: {}", set.said);
            assert_eq!(first_problem(&set), Some(&first[..]), "{tag}: {}", set.said);
        }
    }
}

/// A substream that leaves with its part is no fault, and neither named as the
/// first problem nor in the way of one; one that is lost inside a part is named
/// as the decoder says it, behind one that left as well.
#[test]
fn r21_p10_a_substream_that_leaves_is_no_first_problem() {
    let held = |group: u64| {
        format!(
            "group {group}, dependent substream 0: still held back with 6 groups waiting, so the \
             substream was flushed and reset"
        )
    };
    let (high, five) = (carrier::fixture(DEPENDENT), plain("5.1", 10));
    let few = &high[..4 * 4608];
    let junk = [few, &five, &[0; 7]].concat();
    let set = render("leaves", &junk);
    set.says("7 bytes skipped");
    assert_eq!(first_problem(&set), None, "{}", set.said);
    let set = render("leaves-behind", &[&plain("5.1", 2)[..], &junk].concat());
    set.says("7 bytes skipped");
    assert_eq!(first_problem(&set), None, "{}", set.said);
    let parts = [few, &five, few, &[0; 7]].concat();
    let (parts, _) = sets("leaves-split", &parts, &split());
    assert_eq!(first_problem(&parts[0]), None, "{}", parts[0].said);
    let (head, tail) = high.split_at(7 * 4608);
    let twice = [few, &five, head, &tail[2304..4608], tail].concat();
    let set = render("leaves-twice", &twice);
    set.says("1 substream frames repeated within one group");
    let first = first_problem(&set).unwrap_or_default();
    assert!(
        first.starts_with("group 20, dependent substream 0: a second"),
        "{}",
        set.said
    );
    let hurt = three_substreams(true, 5..20);
    for (what, ahead, group) in [
        ("alone", Vec::new(), 4),
        ("behind-channels", five.clone(), 14),
        ("behind-another", [few, &five].concat(), 18),
    ] {
        let set = render(&format!("lost-{what}"), &[&ahead[..], &hurt].concat());
        set.says("1 substreams flushed after they stopped supplying frames");
        assert_eq!(
            first_problem(&set),
            Some(&held(group)[..]),
            "{what}: {}",
            set.said
        );
    }
}

/// What a tap is told of every slot of the stream: its frame, whether that has
/// a payload, how loud its downmix and its objects are, and the matrix of the
/// first object that has one.
#[derive(Default)]
struct Slots(Vec<(u64, bool, f64, f64, Vec<f64>)>);

impl JocTap for Slots {
    fn slot(&mut self, slot: &TapSlot<'_>) {
        if slot.flush {
            return;
        }
        let loud = |of: &[[oadec_joc::Complex; 64]]| -> f64 {
            of.iter().flatten().map(|c| c.re.abs() + c.im.abs()).sum()
        };
        let matrix = slot.matrix(0).unwrap().iter().flatten().copied();
        self.0.push((
            slot.frame,
            slot.payload.is_some(),
            loud(slot.downmix),
            loud(slot.objects),
            matrix.collect(),
        ));
    }
}

fn tapped(source: &Source, leading_channels: bool) -> anyhow::Result<(JocPcm, Slots)> {
    tapped_as(source, leading_channels, JocCompat::Standard)
}

fn tapped_as(
    source: &Source,
    leading_channels: bool,
    compat: JocCompat,
) -> anyhow::Result<(JocPcm, Slots)> {
    let measure = TapOptions {
        leading_channels,
        ..TapOptions::compat(compat)
    };
    let mut slots = Slots::default();
    let pcm = joc_pcm_tapped(source, &options(), measure, &mut slots)?;
    Ok((pcm, slots))
}

/// A tap takes a stream that begins with channels alone from its first frame
/// on where it is asked to: those frames have their downmix and no object, and
/// the objects go on from there as in a render, with their own matrix at once.
#[test]
fn r21_p10_a_tap_can_begin_with_channels_alone() {
    let bytes = stream(&runs(&[(Flat, 4), (Back, 12), (Flat, 3)]));
    let source = Source::memory("tap", bytes.clone());
    let refused = tapped(&source, false).err().expect("refused").to_string();
    assert_eq!(refused, "the first frame carries no JOC payload");
    let (pcm, slots) = tapped(&source, true).unwrap();
    // the objects end the dump, as they do where they begin the stream
    assert_eq!((pcm.frames, pcm.splices, pcm.seq_gaps), (16, 0, 0));
    assert_eq!(slots.0.len(), 16 * 24);
    let (before, behind) = slots.0.split_at(4 * 24);
    for (frame, payload, downmix, objects, matrix) in &before[24..] {
        assert!(!payload && *downmix > 0.0 && *objects == 0.0, "{frame}");
        assert!(matrix.iter().all(|m| *m == 0.0), "{frame}");
    }
    let full = &slots.0[10 * 24].4;
    assert!(full.iter().any(|m| *m != 0.0));
    // past the slots the matrices are held back by
    for (frame, payload, _, _, matrix) in &behind[8..] {
        assert!(*payload && matrix == full, "{frame}");
    }
    // and what is of the objects alone is what a stream of them has
    let whole = joc_pcm(&Source::memory("whole", stream(&[Back; 16])), &options()).unwrap();
    assert_eq!(pcm.objects.len(), whole.objects.len());
    let from = 6 * FRAME;
    for (a, b) in pcm.objects.iter().zip(&whole.objects) {
        assert_eq!(a.len(), b.len());
        assert!(a[..3 * FRAME].iter().all(|v| *v == 0.0));
        let far = a[from..].iter().zip(&b[from..]);
        assert!(far.map(|(a, b)| (a - b).abs()).fold(0.0, f64::max) < 1e-9);
    }
    assert!(pcm.core == whole.core, "the core is that of the frames");
    // a stream that is read once is taken as well
    let (once, _) = tapped(&piped("tap", &bytes), true).unwrap();
    assert!(once.objects == pcm.objects && once.core == pcm.core);
}

/// The channels ahead of the objects can be fewer than those these are made
/// of, and damage can come before them.
#[test]
fn r21_p10_a_tap_of_leading_channels_has_those_of_the_objects() {
    let (objects, five) = (carrier::fixture(DEPENDENT), carrier::fixture(FIVE));
    let bytes = [&five[..], &objects].concat();
    let (pcm, slots) = tapped(&Source::memory("tap-fewer", bytes), true).unwrap();
    let alone = joc_pcm(&Source::memory("tap-alone", objects), &options()).unwrap();
    assert_eq!(pcm.channels, alone.channels);
    assert_eq!(pcm.core.len(), 8);
    let names: Vec<_> = pcm.channels.iter().map(|c| c.name()).collect();
    for (core, name) in pcm.core.iter().zip(&names) {
        let silent = core[..11 * FRAME].iter().all(|v| *v == 0.0);
        let own = ["L", "C", "R", "Ls", "Rs", "LFE"].contains(name);
        assert_eq!(silent, !own, "{name} of {names:?}");
    }
    assert_eq!(slots.0.iter().filter(|slot| slot.1).count(), 24 * 24);
    let hurt = stream(&runs(&[(Damaged, 1), (Flat, 3), (Back, 4)]));
    let (pcm, slots) = tapped(&Source::memory("tap-hurt", hurt), true).unwrap();
    // the damaged frame is silence ahead of the first slot
    assert_eq!((pcm.frames, slots.0.len()), (8, 7 * 24));
    assert_eq!(pcm.objects[0].len(), 8 * FRAME - DECODER_DELAY);
}

/// Asked or not, a stream that begins with objects gives the same dump, and
/// one that has none is refused; the index says where channels were asked for.
#[test]
fn r21_p10_leading_channels_change_no_other_tap() {
    let root = std::env::temp_dir().join(format!("oadec-r21-p10-tap-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let dump = |name: &str, parts: &[Part], leading_channels: bool| {
        let dir = root.join(name);
        let measure = TapOptions {
            leading_channels,
            ..TapOptions::default()
        };
        let source = Source::memory(name, stream(parts));
        tap_to_dir(&source, &dir, &options(), measure)?;
        let read = |name: &str| std::fs::read(dir.join(name)).unwrap();
        let index: serde_json::Value = serde_json::from_slice(&read("index.json")).unwrap();
        let planes = ["downmix", "matrix", "objects", "pcm_objects", "pcm_core"];
        anyhow::Ok((index, planes.map(|plane| read(&format!("{plane}.f64")))))
    };
    let parts = runs(&[(Whole, 4), (Missing, 1), (Whole, 2), (Flat, 2)]);
    let (off, plain) = dump("off", &parts, false).unwrap();
    let (mut on, asked) = dump("on", &parts, true).unwrap();
    assert!(plain == asked);
    assert_eq!(off.get("leading_channels"), None);
    assert_eq!(off.get("frames_before_objects"), None);
    let fields = on.as_object_mut().unwrap();
    assert_eq!(fields.remove("leading_channels"), Some(true.into()));
    assert_eq!(fields.remove("frames_before_objects"), Some(0.into()));
    assert_eq!(on, off);
    let (index, _) = dump("flat", &runs(&[(Flat, 3), (Whole, 2)]), true).unwrap();
    assert_eq!(index["frames_before_objects"], 3);
    assert_eq!(index["first_frame_read"], false);
    let none = dump("none", &[Flat; 4], true).unwrap_err().to_string();
    assert_eq!(none, "the first frame carries no JOC payload");
    std::fs::remove_dir_all(&root).unwrap();
}

/// Payloads that begin no objects leave the channels ahead as they were: a tap
/// takes them, and the first objects behind them, as one of channels alone up
/// to there, and so does a render.
#[test]
fn r21_p10_a_tap_goes_on_with_channels_behind_payloads_that_begin_no_objects() {
    let seven = carrier::groups(&carrier::fixture(TONES)).unwrap().len();
    let seven = &carrier::fixture(TONES)[..3 * carrier::fixture(TONES).len() / seven];
    let ahead =
        |parts: &[(Part, usize)]| [&stream(&runs(parts))[..], seven, &stream(&[Back; 6])].concat();
    // and one whose count goes on elsewhere: behind frames that are gone
    let matrices = |gone| {
        let parts = [
            (Flat, 3),
            (Placeless, 2),
            (Flat, 3),
            (Gone, gone),
            (Back, 6),
        ];
        stream(&runs(&parts))
    };
    let clean = |gone| stream(&runs(&[(Flat, 8), (Gone, gone), (Back, 6)]));
    for (what, bytes, clean, begin) in [
        ("matrices", matrices(0), clean(0), 8),
        ("count", matrices(6), clean(6), 8),
        (
            "seven",
            ahead(&[(Flat, 3), (WrongSize, 1)]),
            ahead(&[(Flat, 4)]),
            7,
        ),
    ] {
        for compat in [JocCompat::Standard, JocCompat::Dolby] {
            let tap = |bytes: &[u8]| {
                let source = Source::memory("tap-ends", bytes.to_vec());
                tapped_as(&source, true, compat).unwrap()
            };
            let ((pcm, slots), (whole, own)) = (tap(&bytes), tap(&clean));
            assert_eq!(
                (whole.splices, whole.seq_gaps),
                (0, 0),
                "{what}, {compat:?}"
            );
            assert_eq!((pcm.splices, pcm.seq_gaps), (0, 0), "{what}, {compat:?}");
            assert!(pcm.core == whole.core, "{what}, {compat:?}");
            let at = begin * 24;
            assert_eq!(slots.0.len(), own.0.len());
            for (a, b) in slots.0[at..].iter().zip(&own.0[at..]).skip(8) {
                assert!(a.4 == b.4, "{what}, {compat:?}, {}", a.0);
            }
            // past what the filter banks hold
            let from = (begin + 1) * FRAME;
            for (a, b) in pcm.objects.iter().zip(&whole.objects) {
                let far = a[from..].iter().zip(&b[from..]).map(|(a, b)| (a - b).abs());
                assert!(far.fold(0.0, f64::max) < 1e-9, "{what}, {compat:?}");
            }
        }
        if what == "seven" {
            // a render takes the metadata of that payload for the programme
            // (docs/streaming.md), and a tap reads none
            continue;
        }
        let tag = format!("tap-ends-{what}");
        let (a, b) = (render(&tag, &bytes).rows, render(&tag, &clean).rows);
        assert!(apart(&a, &b, (begin + 1) * FRAME..a.len()) < 1e-6, "{what}");
    }
}

// What a receiver is told of the groups before the objects (round 22, P2).

/// The damage told of `player`, as unit, count and reason.
fn damage(player: &Player) -> Vec<(u64, u64, &str)> {
    let told = player.events.iter().filter_map(|e| {
        let e = e.strip_prefix("Finding(Damaged { unit: ")?;
        let (unit, e) = e.split_once(", count: ")?;
        let (count, e) = e.split_once(", reason: \"")?;
        let (reason, _) = e.split_once('"')?;
        Some((unit.parse().unwrap(), count.parse().unwrap(), reason))
    });
    told.collect()
}

const PAYLOAD: &str = "invalid EMDF, OAMD or JOC payload";
const SILENCED: &str = "frame groups of channels alone before the first JOC objects, silence in \
                        their place";

/// Damaged payloads before the first objects are told of their own groups, and
/// the channels alone among them, which are not heard, where the objects come
/// in. Payloads that are sound are none, of another programme or not, and
/// channels alone owe no container. An error is counted where a decode to a
/// set has a fault.
#[test]
fn r22_p2_damage_before_the_objects_is_told() {
    for (parts, told) in [
        (vec![(WrongSize, 1)], vec![(0, 1, PAYLOAD)]),
        (
            vec![(WrongSize, 3)],
            vec![(0, 1, PAYLOAD), (1, 1, PAYLOAD), (2, 1, PAYLOAD)],
        ),
        (
            vec![(Damaged, 1), (Shut, 1), (Missing, 1), (Shut, 1)],
            vec![(1, 1, PAYLOAD), (3, 1, PAYLOAD)],
        ),
        (vec![(Damaged, 1), (Missing, 2)], vec![]),
        // one is lost behind a payload that was there
        (
            vec![(WrongSize, 1), (Missing, 1)],
            vec![(0, 1, PAYLOAD), (1, 1, PAYLOAD)],
        ),
        (
            vec![(Damaged, 1), (Flat, 2), (Bare, 2)],
            vec![(5, 4, SILENCED)],
        ),
        (
            vec![(WrongSize, 1), (Bare, 2), (WrongSize, 1), (Flat, 1)],
            vec![(0, 1, PAYLOAD), (3, 1, PAYLOAD), (5, 3, SILENCED)],
        ),
        // behind channels alone one that declares its payload has lost it
        (
            vec![(Damaged, 1), (Missing, 1), (Flat, 1), (Missing, 2)],
            vec![(3, 1, PAYLOAD), (4, 1, PAYLOAD), (5, 1, SILENCED)],
        ),
    ] {
        let bytes = stream(&runs(&[&parts[..], &[(Back, 6)]].concat()));
        let (end, player) = heard(&bytes, &ObjectStreamOptions::default());
        let Ok(ObjectEnd::Complete(stats)) = end else {
            panic!("{parts:?}: {end:?}")
        };
        assert_eq!(damage(&player), told, "{parts:?}");
        let crc = u64::from(parts[0].0 == Damaged);
        let errors = told.iter().map(|told| told.1).sum::<u64>() + crc;
        assert_eq!(stats.errors, errors, "{parts:?}");
        assert_eq!(
            written("p2-before", &bytes, &options()).verdict,
            Verdict::Faulty
        );
        let opened = player.events.iter().position(|e| e.starts_with("Opened"));
        let last = player.events.iter().rposition(|e| e.contains("Damaged"));
        assert!(last < opened, "{parts:?}");
        assert!(player.matched.iter().all(|&n| n == 16), "{parts:?}");
    }
}

/// What is wrong with a group before the objects is told whole: the damage of a
/// substream beside the metadata carrier, and of a carrier that does not
/// decode, as of a group behind them, and once.
#[test]
fn r22_p2_a_damaged_substream_before_the_objects_is_told() {
    const SUBSTREAM: &str = "damaged E-AC-3 substream";
    const UNDECODED: &str = "E-AC-3 dependent frame could not be decoded";
    let clean = carrier::fixture(DEPENDENT);
    let own = |id| carrier::first_payloads(&clean, id);
    let (joc, oamd) = (own(PAYLOAD_ID_JOC), own(PAYLOAD_ID_OAMD));
    // the first `hurt` groups have matrices that are not as long as they say,
    // or, for `placeless`, no metadata
    let of = |hurt: usize, placeless: usize| {
        let bytes = carrier::with_containers(&clean, |g| {
            let (mut joc, oamd) = (joc[g].clone()?, oamd[g].as_deref()?);
            if g < hurt {
                joc.extend([0; 3]);
            }
            let payloads = [(PAYLOAD_ID_OAMD, oamd), (PAYLOAD_ID_JOC, &joc)];
            let from = usize::from(g == placeless);
            Some(carrier::emdf_container(&payloads[from..]))
        });
        bytes.unwrap()
    };
    // the frame of a group, 0 the core and 1 the carrier
    let damaged = |mut bytes: Vec<u8>, group: usize, frame: usize| {
        let (at, header) = carrier::groups(&bytes).unwrap()[group][frame].clone();
        let frame_bytes = &mut bytes[at..at + header.frame_bytes];
        if frame == 0 {
            *frame_bytes.last_mut().unwrap() ^= 1;
        } else {
            // its checksum holds, and it does not decode
            frame_bytes[header.frame_bytes / 4..header.frame_bytes - 2].fill(0xFF);
            oadec_eac3::repair::fix_crcs(frame_bytes).unwrap();
        }
        bytes
    };
    let none = usize::MAX;
    for (what, bytes, told) in [
        ("sound", of(1, 1), vec![(0, 1, PAYLOAD)]),
        (
            "first",
            damaged(of(1, none), 0, 0),
            vec![(0, 1, SUBSTREAM), (0, 1, PAYLOAD)],
        ),
        (
            "second",
            damaged(of(1, 1), 1, 0),
            vec![(0, 1, PAYLOAD), (1, 1, SUBSTREAM)],
        ),
        (
            "undecoded",
            damaged(of(1, none), 1, 1),
            // what it carried is missing too, as behind the opening
            vec![(0, 1, PAYLOAD), (1, 1, UNDECODED), (1, 1, PAYLOAD)],
        ),
        ("refused", damaged(of(0, 0), 0, 0), vec![(0, 1, SUBSTREAM)]),
    ] {
        let (end, player) = heard(&bytes, &ObjectStreamOptions::default());
        assert_eq!(damage(&player), told, "{what}");
        match end {
            Ok(ObjectEnd::Complete(stats)) => {
                assert_eq!(stats.errors, told.len() as u64, "{what}");
                let set = written("p2-substream", &bytes, &options());
                assert_eq!(set.verdict, Verdict::Faulty, "{what}");
            }
            end => assert!(
                what == "refused" && matches!(end, Err(ObjectError::NoObjects)),
                "{what}: {end:?}"
            ),
        }
    }
    // a carrier that is concealed though its checksum holds
    let mut bytes = stream(&runs(&[(WrongSize, 1), (Back, 6)]));
    let (at, header) = carrier::groups(&bytes).unwrap()[1][0].clone();
    let frame = &mut bytes[at..at + header.frame_bytes];
    frame[header.frame_bytes / 4..header.frame_bytes - 2].fill(0xFF);
    oadec_eac3::repair::fix_crcs(frame).unwrap();
    let (end, player) = heard(&bytes, &ObjectStreamOptions::default());
    assert!(matches!(end, Ok(ObjectEnd::Complete(_))), "{end:?}");
    let told = [(0, 1, PAYLOAD), (1, 1, "E-AC-3 carrier concealed")];
    assert_eq!(damage(&player), told);
}

/// A stream that is refused for its first payloads says what was wrong with
/// them, and one that has none says nothing.
#[test]
fn r22_p2_a_refusal_names_the_damage() {
    for (parts, told) in [
        (vec![(Shut, 1), (Back, 2)], vec![(0, 1, PAYLOAD)]),
        (vec![(Flat, 2), (Back, 2)], vec![]),
        (vec![(Bare, 2), (Back, 2)], vec![]),
        // channels behind damage, and nothing else
        (vec![(Damaged, 1), (Flat, 3), (Bare, 2)], vec![]),
    ] {
        let bytes = stream(&runs(&parts));
        let (end, player) = heard(&bytes, &ObjectStreamOptions::default());
        assert!(matches!(end, Err(ObjectError::NoObjects)), "{end:?}");
        assert_eq!(damage(&player), told, "{parts:?}");
    }
}

/// Metadata of another programme that comes before the first of the objects
/// that can be used is told, and shuts out none of theirs.
#[test]
fn r22_p2_metadata_of_others_is_not_the_first() {
    let clean = stream(&[Back; 6]);
    let mut first = described(0, 62, 0, Back);
    first.elements.clear();
    let (first, other) = (first.write().unwrap(), metadata(15));
    // of another programme, and it has no objects to be the first with
    let none = Payload::dynamic(16).write().unwrap();
    let joc = carrier::first_payloads(&clean, PAYLOAD_ID_JOC)[0]
        .clone()
        .unwrap();
    let bytes = carrier::with_containers(&clean, |g| {
        let payloads = [
            (PAYLOAD_ID_OAMD, &first[..]),
            (PAYLOAD_ID_OAMD, &none),
            (PAYLOAD_ID_OAMD, &other),
            (PAYLOAD_ID_JOC, &joc),
        ];
        (g == 0).then(|| carrier::emdf_container(&payloads))
    })
    .unwrap();
    let (end, player) = heard(&bytes, &ObjectStreamOptions::default());
    let Ok(ObjectEnd::Complete(stats)) = end else {
        panic!("{end:?}")
    };
    assert_eq!(player.matched, [16, 0, 0, 16, 16, 16, 16, 16]);
    let told = [
        (0, 1, "incomplete OAMD payload"),
        (0, 1, "incomplete OAMD payload"),
        (0, 1, "OAMD does not match the active metadata programme"),
    ];
    assert_eq!(damage(&player), told);
    assert_eq!(stats.errors, 3);
}

// What a render has before and behind the place its objects begin at again
// (round 22, P3).

/// The objects of a render are those it opened with, whatever metadata of
/// another programme came before them: a receiver that leaves that out hears
/// the same, and that payload alone is refused.
#[test]
fn r22_p3_metadata_of_others_ahead_leaves_a_render_its_objects() {
    for (tag, parts) in [
        ("missing", vec![(Flat, 4), (Missing, 1), (Back, 9)]),
        (
            "size",
            vec![(Flat, 3), (WrongSize, 1), (Flat, 3), (Back, 6)],
        ),
    ] {
        let bytes = stream(&runs(&parts));
        plays_as_rendered(&format!("p3-others-{tag}"), &bytes);
        let set = render_as_streamed(&format!("p3-others-{tag}"), &bytes);
        let objects = set.rows[set.rows.len() - 3 * FRAME..].iter().flatten();
        assert!(objects.fold(0.0, |loud: f64, v| loud.max(v.abs())) > 0.1);
        set.says("1 metadata payload errors");
    }
}

/// The same of every output of objects, where the first payload says what the
/// programme is and has no update, and another programme is behind it: one of
/// other beds, or of the same bed with an object more or less. It is so with
/// channels before the objects and without.
#[test]
fn r22_p3_metadata_of_others_behind_the_first_leaves_an_output_its_objects() {
    // the bed of the scene, and other objects, which are not there
    let counted = |objects: usize| {
        let mut own = described(0, 62, 0, Off);
        let mut other = Payload::dynamic(6 + objects);
        let Program::Mixed(program) = &mut own.program else {
            unreachable!("a bed and objects")
        };
        program.dynamic_objects = objects;
        let ElementBody::Object(element) = &mut own.elements[0].body else {
            unreachable!("the updates")
        };
        element
            .objects
            .resize(6 + objects, vec![InfoBlock::inactive()]);
        (other.program, other.elements) = (own.program, own.elements);
        other.write().unwrap()
    };
    let others = [metadata(15), counted(11), counted(9)];
    for (ahead, (n, other)) in [0, 3]
        .into_iter()
        .flat_map(|a| others.iter().enumerate().map(move |o| (a, o)))
    {
        let clean = stream(&runs(&[(Flat, ahead), (Back, 6)]));
        let mut first = described(0, 62, 0, Back);
        first.elements.clear();
        let first = first.write().unwrap();
        let joc = carrier::first_payloads(&clean, PAYLOAD_ID_JOC)[ahead]
            .clone()
            .unwrap();
        let payloads = [
            (PAYLOAD_ID_OAMD, &first[..]),
            (PAYLOAD_ID_OAMD, other),
            (PAYLOAD_ID_JOC, &joc),
        ];
        let own = carrier::emdf_container(&payloads);
        let frames = independent(&clean);
        let begins = carrier::with_containers(frames[ahead], |_| Some(own.clone())).unwrap();
        let bytes = [&frames[..ahead], &[&begins], &frames[ahead + 1..]]
            .concat()
            .concat();
        // the updates behind the first frame are those of a sound stream
        let updates = |tag: &str, bytes: &[u8]| {
            let set = damf(tag, bytes);
            let lines = set.metadata.lines().filter(|l| !l.contains("samplePos"));
            (lines.map(str::to_string).collect::<Vec<_>>(), set.said)
        };
        let tag = format!("p3-first-{ahead}-{n}");
        let (set, said) = updates(&tag, &bytes);
        assert_eq!(set, updates("p3-first-clean", &clean).0, "{tag}");
        assert!(said.contains("2 metadata payload errors"), "{tag}: {said}");
        // so are the last frames of a render, which are not silent
        let (rows, sound) = (render(&tag, &bytes).rows, render("p3-clean", &clean).rows);
        let last = sound.len() - 3 * FRAME..sound.len();
        assert_eq!(rows.len(), sound.len(), "{tag}");
        assert!(rows[last.clone()] == sound[last.clone()], "{tag}");
        let loud = |rows: &[Vec<f64>]| rows.iter().flatten().fold(0.0, |l: f64, v| l.max(v.abs()));
        assert!(loud(&rows[last]) > 0.1, "{tag}");
    }
}

/// What a render has up to the place where its objects begin again does not
/// go by what comes there. It is that of the stream cut there, but for the
/// samples the filter banks and the decoder make of the frames behind, and up
/// to the place itself that of the same stream with its channels going on; and
/// what comes there does not go by the objects before. The parts lie everywhere
/// about the blocks a render is made in; and where the channels between two
/// parts of objects are shorter than what the filter banks hold, the second is
/// told before a sample of the first has come.
#[test]
fn r22_p3_objects_that_begin_again_leave_the_sound_before_them() {
    let objects = stream(&[Front, Back, Untrimmed]);
    let objects = independent(&objects);
    // the same frames without their objects
    let channels = stream(&[Flat; 3]);
    let channels = independent(&channels);
    let flat = channels[0];
    let short = one_block();
    // the frames of channels that come first, and the short ones between the
    // objects, where there are none a whole one
    let ways = (1..=8).map(|n| (n, 0)).chain((1..=5).map(|n| (2, n)));
    let bad = std::sync::Mutex::new(Vec::new());
    std::thread::scope(|s| {
        for (ahead, between) in ways {
            for (first, second, place) in [(1, 0, 320), (0, 1, 0), (0, 2, 0)] {
                let (bad, short) = (&bad, &short);
                let (first, without) = (objects[first], channels[second]);
                let second = objects[second];
                s.spawn(move || {
                    let (channels, samples) = match between {
                        0 => (flat.to_vec(), FRAME),
                        n => (short.repeat(n), n * 256),
                    };
                    let tag = format!("p3-{ahead}-{between}-{place}-{}", second.len());
                    let render = |first: &[u8], behind: &[&[u8]]| {
                        let ahead = flat.repeat(ahead);
                        let parts = [second, &ahead, first, &channels, &behind.concat()];
                        render(&tag, &parts.concat()).rows
                    };
                    let whole = render(first, &[second; 4]);
                    let on = render(first, &[without; 4]);
                    let cut = render(first, &[]);
                    let other = render(flat, &[second; 4]);
                    let at = (ahead + 2) * FRAME + samples;
                    let begins = whole.iter().zip(&on).position(|(a, b)| a != b);
                    let upto = at - DECODER_DELAY - BANKS - 2;
                    let behind = at + 2 * FRAME..whole.len();
                    let after = apart(&whole, &other, behind);
                    if begins != Some(at + place) || whole[..upto] != cut[..upto] || after > 1e-6 {
                        let what = format!("{tag}: {begins:?} of {}, {after}", at + place);
                        bad.lock().unwrap().push(what);
                    }
                });
            }
        }
    });
    let bad = bad.into_inner().unwrap();
    assert!(bad.is_empty(), "{bad:#?}");
}

/// Metadata can say where the objects are thousands of samples behind its
/// frame. Where they begin again twice before the first of those places has
/// come, and the last of them ahead of both, what was said for the others holds
/// nowhere: the render is that of the stream without them, and no event is late.
#[test]
fn r22_p3_objects_that_begin_ahead_of_what_waits_hold_to_the_end() {
    // one frame, with its objects and without
    let (back, flat) = (&stream(&[Back])[..], &stream(&[Flat])[..]);
    let short = one_block();
    let joc = carrier::first_payloads(back, PAYLOAD_ID_JOC)[0]
        .clone()
        .unwrap();
    let placed_at = |oamd: Vec<u8>, offset: u16| {
        let payloads = [(PAYLOAD_ID_OAMD, &oamd[..]), (PAYLOAD_ID_JOC, &joc)];
        let container = carrier::emdf_container_at(offset, &payloads);
        carrier::with_containers(back, |_| Some(container.clone())).unwrap()
    };
    // the parts begin at 1792, 3584 and 5376, and their places 4063 behind
    let first = placed_at(programme(0, 62, 63, Back), 2047);
    let second = placed_at(programme(62, 62, 63, Untrimmed), 2047);
    for offset in [0, 479] {
        let last = placed_at(placed(0, 0, 0), offset);
        let render = |tag: &str, first: &[u8], second: &[u8]| {
            let parts = [back, &short, first, &short, second, &short, &last.repeat(7)];
            render(&format!("p3-ahead-{offset}-{tag}"), &parts.concat())
        };
        let (whole, without) = (
            render("whole", &first, &second),
            render("without", flat, flat),
        );
        assert!(!whole.said.contains("came after"), "{}", whole.said);
        assert!(whole.rows == without.rows, "{offset}");
    }
}

/// The first frame of the objects behind channels alone, whose checksum fails:
/// no substream is known to have sent it. A receiver is told, as the render of
/// the stream has a fault, and both play the same.
#[test]
fn r22_p6_a_damaged_frame_that_begins_the_objects_is_told() {
    let ahead = carrier::fixture("../oadec-eac3/tests/fixtures/eac3-51-hybrid-coupled.ec3");
    let units = independent(&ahead).len() as u64;
    let mut objects = carrier::fixture(DEPENDENT);
    let (core, carrier) = dependent_groups(&objects)[0];
    let last = core.len() + carrier.len() - 1;
    let sound = plays_as_rendered("p6-sound", &[&ahead[..], &objects].concat());
    objects[last] ^= 1;
    let player = plays_as_rendered("p6-damaged", &[&ahead[..], &objects].concat());
    let failed = |player: &Player| {
        let of = |e: &&String| e.contains("CarrierCrc") && e.contains("Failed");
        let failed: Vec<_> = player.events.iter().filter(of).cloned().collect();
        failed
    };
    assert!(failed(&sound).is_empty());
    let [told] = &failed(&player)[..] else {
        panic!("{:?}", failed(&player))
    };
    assert!(told.contains(&format!("unit: {units},")), "{told}");
}
