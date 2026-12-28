//! TrueHD splices through the command line. Sample identities come from the
//! authored PCM and from the ordered list of AUs that survive each edit.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use oadec_engine::object_stream::{
    ObjectEvent, ObjectFinding, ObjectSink, ObjectStreamOptions, SinkResult, decode_object_reader,
};
use oadec_synth::bits::BitWriter;
use oadec_synth::oamd::{
    BasicInfo, BlockTiming, Coords, ElementBody, ElementMd, InfoBlock, ObjectElement, Payload,
    Position, Ramp, RenderInfo, SampleOffset, Timing, put_variable_bits,
};
use oadec_synth::recipe::{Made, pcm_bytes};
use oadec_synth::{Above, Coding, Family, Layout, Sixteen, Stream, UnitPlan};
use oadec_truehd::{AccessUnit, Repairer};
use serde_json::Value;

// The decoder hands work to its threads after 5120 samples, 128 units at
// 48 kHz: what an edit leaves of either length has to be longer than that.
const SHORT: usize = 152;
const LONG: usize = 240;
const RESTART: usize = 8;
const OBJECTS: usize = 9;
/// Stands in an order of units for one of silence. The complement of a unit
/// other than the first stands for that one concealed: it is silent, and its
/// metadata are as written.
const SILENT: usize = usize::MAX;

/// Whether `unit` of an order is silence, and the unit whose metadata it has.
fn silent(unit: usize) -> (bool, usize) {
    if unit > SILENT / 2 {
        (true, !unit)
    } else {
        (false, unit)
    }
}

struct Scene {
    stream: Stream,
    presentations: Vec<Vec<Vec<i32>>>,
    spa: usize,
    advance: u16,
}

impl Scene {
    fn new(rate: u32, units: usize) -> Self {
        let mut layout = Layout::new(Family::TrueHd, rate, 2);
        layout.sync_interval = RESTART;
        layout.above = vec![Above::new(4), Above::new(2), Above::objects(1)];
        layout.sixteen = Some(Sixteen {
            channel_count: None,
            content_description: 4,
            lfe_only: false,
            assignment: 0,
            isf: 0,
            dynamic_object_count: (OBJECTS - 1) as u8,
        });
        let spa = layout.samples_per_unit();
        let plain = |n| UnitPlan::uniform(&[spa], &vec![Coding::default(); n]);
        let plan = plain(2).over(plain(4)).over(plain(2)).over(plain(1));
        let mut pcm = vec![vec![0; units * spa]; OBJECTS];
        for (channel, samples) in pcm.iter_mut().enumerate() {
            for (unit, frame) in samples.chunks_exact_mut(spa).enumerate() {
                frame[spa / 2] = (10_000 + 100 * unit + channel) as i32;
            }
        }
        // This object also carries a constant signal so a change in the
        // render's gain can be located between the PCM markers.
        for sample in &mut pcm[0] {
            *sample += 8_000;
        }
        let made = Made {
            layout,
            plans: vec![plan; units],
            pcm,
        };
        let stream = made.stream().unwrap();
        let presentations = made.presentations(&stream);
        Self {
            stream,
            presentations,
            spa,
            advance: 3 * spa as u16,
        }
    }

    fn au(&self, unit: usize) -> &[u8] {
        let offsets = &self.stream.unit_offsets;
        let end = offsets
            .get(unit + 1)
            .copied()
            .unwrap_or(self.stream.bytes.len());
        &self.stream.bytes[offsets[unit]..end]
    }

    fn expected_pcm(&self, order: &[usize], p: usize) -> Vec<u8> {
        let pcm: Vec<Vec<i32>> = self.presentations[p]
            .iter()
            .map(|channel| {
                order
                    .iter()
                    .flat_map(|&u| match u {
                        u if silent(u).0 => vec![0; self.spa],
                        u => channel[u * self.spa..(u + 1) * self.spa].to_vec(),
                    })
                    .collect()
            })
            .collect();
        pcm_bytes(&pcm)
    }
}

/// One position update. The test uses a 17-sample offset in the 48 kHz
/// metadata clock and a step, with no interpolation ramp.
fn object_update(right: bool) -> Vec<u8> {
    let mut objects = vec![vec![InfoBlock::inactive()]; OBJECTS];
    objects[0][0] = InfoBlock::full(
        BasicInfo::UNITY,
        RenderInfo {
            position: Some(Position {
                coords: Coords::Absolute {
                    x: if right { 62 } else { 0 },
                    y: 63,
                    z_positive: true,
                    z: 0,
                },
                distance: None,
            }),
            ..RenderInfo::CENTRE
        },
    );
    let mut payload = Payload::dynamic(OBJECTS);
    payload
        .elements
        .push(ElementMd::new(ElementBody::Object(ObjectElement {
            timing: Timing {
                sample_offset: SampleOffset::Bits(17),
                blocks: vec![BlockTiming {
                    offset_factor: 0,
                    ramp: Ramp::Bits(0),
                }],
            },
            reserved: None,
            objects,
        })));
    payload.write().unwrap()
}

/// Wrap an authored payload in extra data. The protection field is empty
/// data and the repairer writes the outer parity and the check nibble.
fn add_update(unit: &mut Vec<u8>, payload: &[u8]) {
    let mut w = BitWriter::new();
    w.put(5, 0); // Evolution version and key ID
    w.put(5, 11); // OAMD
    w.put(5, 1); // only the discard flag
    put_variable_bits(&mut w, 8, 16, payload.len() as u64).unwrap();
    w.put_bytes(payload);
    w.put(5, 0); // end of payloads
    w.put(2, 1);
    w.put(2, 0);
    w.put(8, 0);
    w.align(8);
    let frame = w.into_bytes();
    let words = (frame.len() + 3).div_ceil(2);
    let start = unit.len();
    unit.extend_from_slice(&(words as u16).to_be_bytes());
    unit.extend_from_slice(&(frame.len() as u16).to_be_bytes());
    unit.extend_from_slice(&frame);
    unit.resize(start + 2 + 2 * words, 0);
    let len = (unit.len() / 2) as u16;
    unit[..2].copy_from_slice(&len.to_be_bytes());
}

/// The restart clock follows the two block flags and the 14-bit sync.
fn set_restart_time(unit: &mut [u8], segment: usize, time: u16) {
    unit[segment + 2..segment + 4].copy_from_slice(&time.to_be_bytes());
}

#[derive(Clone, Copy)]
enum Edit {
    Splice(bool),
    ShortWaitSplice,
    LateCancelled,
    /// A branch at the fourth restart header that no new peak rate announces.
    LaterSplice,
    /// Two units cut out, and a new peak data rate at the next restart.
    PeakCut,
    Cut {
        keep: usize,
        resume: usize,
        input_units: i16,
    },
    Wrap,
    Repeat,
    Part,
    ToolJoin,
    ByteJoin,
}

impl Edit {
    fn retained(self, units: usize) -> Vec<usize> {
        match self {
            Self::Cut { keep, resume, .. } => (0..keep).chain(resume..units).collect(),
            Self::LateCancelled | Self::PeakCut => (0..10).chain(12..units).collect(),
            Self::Repeat => (0..32).chain(8..units).collect(),
            Self::Part => (16..units).collect(),
            Self::ToolJoin => (0..11).chain(16..units).collect(),
            _ => (0..units).collect(),
        }
    }

    fn bytes(self, scene: &Scene) -> Vec<u8> {
        let updates = [object_update(false), object_update(true)];
        let mut repairer = Repairer::new();
        let mut authored = Vec::new();
        let spa = scene.spa as u16;
        let units = scene.stream.unit_offsets.len();
        for k in 0..units {
            let mut unit = scene.au(k).to_vec();
            let (input_bias, output_bias) = match self {
                Self::Splice(_) | Self::ShortWaitSplice if k >= RESTART => (8, 8),
                Self::LateCancelled if k >= 2 * RESTART => (-2, -2),
                Self::LaterSplice if k >= 3 * RESTART => (8, 8),
                Self::Cut {
                    resume,
                    input_units,
                    ..
                } if k >= resume => (input_units, 0),
                Self::Wrap => (-12, -12),
                _ => (0, 0),
            };
            let input = (k as u16)
                .wrapping_sub(1)
                .wrapping_add_signed(input_bias)
                .wrapping_mul(spa)
                .wrapping_sub(scene.advance)
                .wrapping_add(u16::from(matches!(self, Self::ShortWaitSplice) && k == 5));
            let output = (k as u16)
                .wrapping_add_signed(output_bias)
                .wrapping_mul(spa);
            unit[2..4].copy_from_slice(&input.to_be_bytes());
            if k.is_multiple_of(RESTART) {
                let (au, _) = AccessUnit::parse(scene.au(k), None).unwrap();
                for sub in 0..au.directory.len() {
                    set_restart_time(&mut unit, au.segment_range(sub).start, output);
                }
                unit[14] |= 0x10; // Evolution in extra data
                // Keep the peak over the bitrate of the authored AUs,
                // including the bytes added by the OAMD carrier.
                let peak = if spa == 40 { 0x9000u16 } else { 0x9200 };
                let peak = peak
                    + if matches!(self, Self::Splice(true)) && k >= RESTART
                        || matches!(self, Self::PeakCut) && k >= 2 * RESTART
                    {
                        0x100
                    } else {
                        0
                    };
                unit[18..20].copy_from_slice(&peak.to_be_bytes());
            }
            if has_update(k) {
                add_update(&mut unit, &updates[(k / 4) % 2]);
            }
            repairer.repair(&mut unit);
            authored.push(unit);
        }
        match self {
            Self::Part => authored[11..].concat(),
            Self::ByteJoin => [authored[..11].concat(), authored[11..].concat()].concat(),
            _ => self
                .retained(units)
                .iter()
                .flat_map(|&u| authored[u].iter().copied())
                .collect(),
        }
    }
}

fn has_update(unit: usize) -> bool {
    unit != SILENT && silent(unit).1.is_multiple_of(4)
}

/// The access units of `stream`, by the lengths their headers give.
fn units_of(stream: &[u8]) -> Vec<Vec<u8>> {
    let mut rest = stream;
    let mut units = Vec::new();
    while let Some(head) = rest.first_chunk::<2>() {
        let len = usize::from(u16::from_be_bytes(*head) & 0xfff) * 2;
        let (unit, after) = rest.split_at(len);
        units.push(unit.to_vec());
        rest = after;
    }
    units
}

/// Where units are missing by `verify --json`: the byte of the unit after
/// them, how many samples, and what shows it.
fn missing(report: &Value) -> Vec<(u64, Option<u64>, &str)> {
    let places = report["missing"].as_array().unwrap();
    assert_eq!(report["missing_count"], places.len(), "{report}");
    places
        .iter()
        .map(|place| {
            assert_eq!(place["filled"], false, "{report}");
            assert!(place["sample"].is_null(), "{report}");
            (
                place["byte_offset"].as_u64().unwrap(),
                place["samples"].as_u64(),
                place["basis"].as_str().unwrap(),
            )
        })
        .collect()
}

/// The gaps the object reader names after the first unit: the samples lost,
/// where it says how many.
#[derive(Default)]
struct Gaps(Vec<Option<u64>>);

impl ObjectSink for Gaps {
    fn on_event(&mut self, event: ObjectEvent<'_>) -> SinkResult {
        if let ObjectEvent::Finding(ObjectFinding::Gap { unit, samples, .. }) = event
            && unit > 0
        {
            self.0.push(samples.map(u64::from));
        }
        Ok(())
    }
}

/// Holds the gaps of the object reader to the places `verify` names.
fn check_gaps(input: &Input<'_>, report: &Value) {
    let mut gaps = Gaps::default();
    decode_object_reader(input.bytes, &ObjectStreamOptions::default(), &mut gaps).unwrap();
    let places: Vec<_> = missing(report).iter().map(|place| place.1).collect();
    assert_eq!(gaps.0, places, "{}: the object reader", input.label);
}

fn run(command: &str, input: &Path, pipe: Option<&[u8]>, args: &[&str]) -> Output {
    let mut process = Command::new(env!("CARGO_BIN_EXE_oadec"));
    process.arg(command).arg(if pipe.is_some() {
        "-"
    } else {
        input.to_str().unwrap()
    });
    process.args(args);
    if let Some(bytes) = pipe {
        let mut child = process
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        std::thread::scope(|scope| {
            let writer = scope.spawn(move || stdin.write_all(bytes));
            let output = child.wait_with_output().unwrap();
            if let Err(err) = writer.join().unwrap() {
                assert_eq!(err.kind(), std::io::ErrorKind::BrokenPipe);
            }
            output
        })
    } else {
        process.output().unwrap()
    }
}

fn temp(tag: &str) -> PathBuf {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir =
        std::env::temp_dir().join(format!("oadec-branches-{tag}-{}-{now}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    dir
}

const CASES: &[(&str, Edit)] = &[
    ("announced", Edit::Splice(true)),
    ("unannounced", Edit::Splice(false)),
    (
        "one-au",
        Edit::Cut {
            keep: 10,
            resume: 11,
            input_units: 0,
        },
    ),
    (
        "advance-short",
        Edit::Cut {
            keep: 10,
            resume: 12,
            input_units: 0,
        },
    ),
    (
        "advance-equal",
        Edit::Cut {
            keep: 10,
            resume: 13,
            input_units: 0,
        },
    ),
    (
        "advance-long",
        Edit::Cut {
            keep: 10,
            resume: 14,
            input_units: 0,
        },
    ),
    (
        "under-75ms",
        Edit::Cut {
            keep: 15,
            resume: 104,
            input_units: -1,
        },
    ),
    (
        "over-75ms",
        Edit::Cut {
            keep: 13,
            resume: 104,
            input_units: -1,
        },
    ),
    (
        "long-restart",
        Edit::Cut {
            keep: 12,
            resume: 104,
            input_units: 0,
        },
    ),
    ("wrap", Edit::Wrap),
    (
        "clock-conflict",
        Edit::Cut {
            keep: 12,
            resume: 24,
            input_units: 203,
        },
    ),
    ("repeat-24", Edit::Repeat),
    ("bare-part", Edit::Part),
    ("tool-join", Edit::ToolJoin),
    ("byte-join", Edit::ByteJoin),
];

fn findings(report: &Value, id: &str) -> Vec<(u64, u64)> {
    report["diagnostics"]["rules"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|finding| finding["id"] == id)
        .map(|finding| {
            (
                finding["first"]["unit"].as_u64().unwrap_or_default(),
                finding["magnitude"].as_u64().unwrap_or_default(),
            )
        })
        .collect()
}

struct Input<'a> {
    path: PathBuf,
    bytes: &'a [u8],
    label: String,
    /// Whether the decodes are given `--fill-missing`.
    fill: bool,
}

impl Input<'_> {
    fn verify(&self) -> (i32, Value) {
        let verify = |pipe| {
            let out = run("verify", &self.path, pipe, &["--json"]);
            let mut json: Value = serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
                panic!(
                    "{}: {e}: {}",
                    self.label,
                    String::from_utf8_lossy(&out.stderr)
                )
            });
            for key in ["file", "seconds", "realtime_factor"] {
                json.as_object_mut().unwrap().remove(key);
            }
            (out.status.code().unwrap(), json)
        };
        let file = verify(None);
        assert_eq!(file, verify(Some(self.bytes)), "{}", self.label);
        file
    }

    fn decode(&self, target: &Path, pipe: bool, args: &[&str]) -> i32 {
        let mut options = args.to_vec();
        options.extend(["-o", target.to_str().unwrap()]);
        options.extend(self.fill.then_some("--fill-missing"));
        let out = run("decode", &self.path, pipe.then_some(self.bytes), &options);
        let code = out.status.code().unwrap();
        assert!(
            matches!(code, 0 | 4 | 7),
            "{} {options:?}, exit {code}: {}",
            self.label,
            String::from_utf8_lossy(&out.stderr)
        );
        code
    }
}

fn verify_edit(edit: Edit, input: &Input<'_>, scene: &Scene) {
    let (code, report) = input.verify();
    let branches = report["timing_stats"]["branches"].as_array().unwrap();
    let (unit, valid, gap) = match edit {
        Edit::Splice(changed) => {
            assert_eq!(branches[0]["rate_change"], changed, "{}", input.label);
            (Some(RESTART), Some(true), 0)
        }
        Edit::Cut {
            keep,
            resume: 104,
            input_units,
        } => {
            let gap = if keep == 13 {
                (104 - keep) * scene.spa
            } else {
                0
            };
            (Some(keep), Some(input_units == 0), gap)
        }
        Edit::Cut {
            keep, resume: 24, ..
        } => (Some(keep), Some(false), 12 * scene.spa),
        Edit::Cut { resume: 14, .. } => (Some(12), None, 0),
        Edit::Cut { resume, .. } => (Some(16 - (resume - 10)), Some(false), 0),
        Edit::Repeat => (Some(32), Some(true), 0),
        Edit::ToolJoin => (Some(11), Some(true), 0),
        Edit::Wrap | Edit::Part | Edit::ByteJoin => (None, None, 0),
        Edit::ShortWaitSplice | Edit::LateCancelled | Edit::LaterSplice | Edit::PeakCut => {
            unreachable!("tested separately")
        }
    };
    assert_eq!(
        branches.len(),
        usize::from(unit.is_some()),
        "{}",
        input.label
    );
    if let Some(unit) = unit {
        assert_eq!(branches[0]["unit"], unit, "{}", input.label);
    }
    if let Some(valid) = valid {
        assert_eq!(branches[0]["valid"], valid, "{}", input.label);
        let rule = findings(&report, "timing.invalid_branch");
        let expected: Vec<_> = (!valid)
            .then(|| (unit.unwrap() as u64, 1))
            .into_iter()
            .collect();
        assert_eq!(rule, expected, "{}", input.label);
    }
    if !matches!(edit, Edit::Cut { resume: 14, .. }) {
        assert_eq!(
            code,
            if valid == Some(false) || matches!(edit, Edit::Part) {
                7
            } else {
                0
            },
            "{}",
            input.label
        );
    }
    let named = findings(&report, "timing.gap");
    let expected: Vec<_> = (gap > 0)
        .then(|| (unit.unwrap() as u64, gap as u64))
        .into_iter()
        .collect();
    assert_eq!(named, expected, "{}", input.label);
    // the unit after the cut that restarts, and how many units are gone; a
    // cut right before a restart whose clocks fit is a valid branch
    let gone = match edit {
        Edit::Cut {
            keep: 10, resume, ..
        } => Some((16 - (resume - 10), Some(resume - 10))),
        Edit::Cut { keep: 15, .. } => Some((15, Some(89))),
        Edit::Cut { keep: 13, .. } => Some((13, None)),
        Edit::Cut { resume: 24, .. } => Some((12, None)),
        _ => None,
    };
    let places: Vec<_> = gone
        .map(|(unit, units)| {
            let byte: usize = units_of(input.bytes)[..unit].iter().map(Vec::len).sum();
            let samples = units.map(|n| (n * scene.spa) as u64);
            (byte as u64, samples, "output_timing")
        })
        .into_iter()
        .collect();
    assert_eq!(missing(&report), places, "{}", input.label);
    check_gaps(input, &report);
    let skipped = findings(&report, "sync.skipped_bytes");
    assert_eq!(
        skipped.len(),
        usize::from(matches!(edit, Edit::Part)),
        "{}",
        input.label
    );
}

/// Takes the output `path` of a decode, which is partial where the decode
/// `stops` before the stream ends, and is then not under its name.
fn take_written(path: &Path, stops: bool) -> Vec<u8> {
    let partial = path.with_extension("partial.pcm");
    let (there, not) = if stops {
        (&*partial, path)
    } else {
        (path, &*partial)
    };
    assert!(!not.exists(), "{}", not.display());
    let bytes = std::fs::read(there).unwrap();
    std::fs::remove_file(there).unwrap();
    bytes
}

fn check_pcm(dir: &Path, input: &Input<'_>, scene: &Scene, order: &[usize], stops: bool) {
    let all = dir.join("all.pcm");
    let format = ["--format", "pcm", "--order", "stream"];
    let all_args = ["-p", "all", format[0], format[1], format[2], format[3]];
    let file_code = input.decode(&all, false, &all_args);
    let pipe_code = input.decode(&dir.join("pipe-all.pcm"), true, &all_args);
    assert_eq!(file_code, pipe_code, "{}", input.label);
    let mut worst = 0;
    for p in 0..4 {
        let expected = scene.expected_pcm(order, p);
        for prefix in ["all", "pipe-all"] {
            let pcm = take_written(&dir.join(format!("{prefix}.p{p}.pcm")), stops);
            assert!(pcm == expected, "{} {prefix} p{p}", input.label);
        }
        let p = p.to_string();
        let target = dir.join("one.pcm");
        let mut codes = Vec::new();
        for (pipe, threads) in [(false, "1"), (false, "4"), (true, "4")] {
            let mut args = vec!["-p", &p, "--threads", threads];
            args.extend(format);
            codes.push(input.decode(&target, pipe, &args));
            let pcm = take_written(&target, stops);
            assert!(pcm == expected, "{} p{p} threads={threads}", input.label);
        }
        assert_eq!(codes, [codes[0]; 3], "{} p{p}", input.label);
        worst = worst.max(codes[0]);
    }
    assert_eq!(file_code, worst, "{}", input.label);
    assert_eq!(file_code, input.verify().0, "{}", input.label);
}

fn chunk(data: &[u8], wanted: &[u8; 4], caf: bool) -> Vec<u8> {
    let mut at = if caf { 8 } else { 12 };
    while at < data.len() {
        let tag = &data[at..at + 4];
        let size = if caf {
            u64::from_be_bytes(data[at + 4..at + 12].try_into().unwrap()) as usize
        } else {
            u32::from_le_bytes(data[at + 4..at + 8].try_into().unwrap()) as usize
        };
        at += if caf { 12 } else { 8 };
        if tag == wanted {
            return data[at..at + size].to_vec();
        }
        at += size + if caf { 0 } else { size % 2 };
    }
    panic!("missing chunk {wanted:?}");
}

/// Object audio follows the ten conformed bed columns in both formats.
fn object_pcm(data: &[u8], caf: bool) -> Vec<u8> {
    let chunk = chunk(data, b"data", caf);
    let data = if caf { &chunk[4..] } else { &chunk[..] };
    let mut output = Vec::new();
    let width = (10 + OBJECTS) * 3;
    assert!(data.len().is_multiple_of(width));
    for row in data.chunks_exact(width) {
        assert!(row[..30].iter().all(|&byte| byte == 0));
        for sample in row[30..].as_chunks::<3>().0 {
            if caf {
                output.extend(sample.iter().rev());
            } else {
                output.extend_from_slice(sample);
            }
        }
    }
    output
}

fn object_events(order: &[usize], spa: usize) -> Vec<(usize, bool)> {
    order
        .iter()
        .enumerate()
        .filter(|&(_, &k)| has_update(k))
        .map(|(u, &k)| (u * spa + 17 * (spa / 40), silent(k).1 / 4 % 2 == 1))
        .collect()
}

fn check_damf_events(metadata: &str, expected: &[(usize, bool)]) {
    let mut right = None;
    let events: Vec<_> = metadata
        .split("  - ID: 10\n")
        .skip(1)
        .map(|block| {
            let mut lines = block.lines();
            let sample = lines
                .next()
                .unwrap()
                .trim()
                .strip_prefix("samplePos: ")
                .unwrap()
                .parse::<usize>()
                .unwrap();
            if let Some(position) = lines
                .take_while(|line| !line.starts_with("  - ID:"))
                .find_map(|line| line.strip_prefix("    pos: ["))
            {
                right = Some(!position.starts_with('-'));
            }
            (sample, right.unwrap())
        })
        .collect();
    assert_eq!(events, expected);
}

fn check_adm_events(wav: &[u8], expected: &[(usize, bool)], rate: u32) {
    let xml = String::from_utf8(chunk(wav, b"axml", false)).unwrap();
    let events: Vec<_> = xml
        .split("audioBlockFormatID=\"AB_00031001_")
        .skip(1)
        .map(|block| {
            let (_, rest) = block.split_once("rtime=\"").unwrap();
            let (time, _) = rest.split_once('"').unwrap();
            let (_, position) = block.split_once("<position coordinate=\"X\">").unwrap();
            (time, !position.starts_with('-'))
        })
        .collect();
    // ADM holds the first state from sample zero. At these rates its five
    // fractional digits uniquely encode the nearest PCM sample.
    let mut expected = expected.to_vec();
    expected.insert(0, (0, expected[0].1));
    while expected.len() > 2 && expected[expected.len() - 2].1 == expected.last().unwrap().1 {
        expected.pop();
    }
    assert_eq!(events.len(), expected.len(), "{events:?}");
    for ((time, right), (sample, expected_right)) in events.into_iter().zip(expected) {
        let digits = (sample * 100_000 + rate as usize / 2) / rate as usize;
        assert_eq!(time, format!("00:00:00.{digits:05}"), "sample {sample}");
        assert_eq!(right, expected_right, "sample {sample}");
    }
}

fn check_objects(
    dir: &Path,
    input: &Input<'_>,
    scene: &Scene,
    order: &[usize],
    rate: u32,
    stops: bool,
) {
    let mark = if stops { ".partial" } else { "" };
    let written = |base: &str, end: &str| dir.join(format!("{base}{mark}{end}"));
    let expected_pcm = scene.expected_pcm(order, 3);
    let events = object_events(order, scene.spa);
    let mut previous = None;
    for (pipe, threads) in [(false, "1"), (true, "4")] {
        let damf = input.decode(
            &dir.join("objects"),
            pipe,
            &["--format", "damf", "--all-events", "--threads", threads],
        );
        let adm = input.decode(
            &dir.join("adm"),
            pipe,
            &[
                "--format",
                "adm",
                "--all-events",
                "--adm-interpolation",
                "real",
                "--adm-allow-non-profile-rate",
                "--threads",
                threads,
            ],
        );
        // the metadata alone is not written with silence in it
        let alone = !input.fill;
        let meta = alone.then(|| {
            input.decode(
                &dir.join("meta"),
                pipe,
                &["--format", "damf", "--all-events", "--metadata-only"],
            )
        });
        let statuses = (damf, adm, meta);
        assert_eq!(
            *previous.get_or_insert(statuses),
            statuses,
            "{}",
            input.label
        );
        let caf = std::fs::read(written("objects", ".atmos.audio")).unwrap();
        let wav = std::fs::read(written("adm", ".wav")).unwrap();
        assert!(
            object_pcm(&caf, true) == expected_pcm,
            "{} DAMF",
            input.label
        );
        assert!(
            object_pcm(&wav, false) == expected_pcm,
            "{} ADM",
            input.label
        );
        assert!(!written("meta", ".atmos.audio").exists());
        let metadata = std::fs::read_to_string(written("objects", ".atmos.metadata")).unwrap();
        check_damf_events(&metadata, &events);
        if alone {
            let alone = std::fs::read_to_string(written("meta", ".atmos.metadata")).unwrap();
            check_damf_events(&alone, &events);
        }
        check_adm_events(&wav, &events, rate);
    }
}

fn check_render(dir: &Path, input: &Input<'_>, scene: &Scene, order: &[usize], stops: bool) {
    for timing in ["stream", "player"] {
        let mut events = object_events(order, scene.spa);
        if timing == "player" {
            let offset = 17 * scene.spa / 40;
            for (sample, _) in &mut events {
                // Both offsets (17 and 34) round to 32. Each AU has one
                // zero-length ramp, so it cannot start again at the delay.
                *sample = (*sample - offset) / 32 * 32 + 32;
            }
        }
        let target = dir.join("render.pcm");
        let mut previous = None;
        for (pipe, threads) in [(false, "1"), (true, "4")] {
            let code = input.decode(
                &target,
                pipe,
                &[
                    "--render",
                    "2.0",
                    "--render-timing",
                    timing,
                    "--format",
                    "pcm",
                    "--threads",
                    threads,
                ],
            );
            assert_eq!(
                *previous.get_or_insert(code),
                code,
                "{} {timing}",
                input.label
            );
            let pcm = take_written(&target, stops);
            assert_eq!(
                pcm.len(),
                order.len() * scene.spa * 8,
                "{} {timing}",
                input.label
            );
            let mut events = events.iter().peekable();
            let mut side = None;
            for (sample, row) in pcm.as_chunks::<8>().0.iter().enumerate() {
                if let Some(&&(when, right)) = events.peek()
                    && sample == when
                {
                    side = Some(usize::from(right));
                    events.next();
                }
                let marker = match order[sample / scene.spa] {
                    u if silent(u).0 => 0,
                    u => scene.presentations[3][0][u * scene.spa + sample % scene.spa],
                };
                for (channel, &bytes) in row.as_chunks::<4>().0.iter().enumerate() {
                    let gain = if side == Some(channel) {
                        10f32.powf(-6.0 / 20.0)
                    } else {
                        0.0
                    };
                    let expect = gain * (marker as f32 / 8_388_608.0);
                    let heard = f32::from_le_bytes(bytes);
                    assert!(
                        (heard - expect).abs() < 2e-8,
                        "{} {timing} sample {sample} channel {channel}: {heard} != {expect}",
                        input.label
                    );
                }
            }
        }
    }
}

fn check_rate(rate: u32) {
    let dir = temp(&rate.to_string());
    let short = Scene::new(rate, SHORT);
    let long = Scene::new(rate, LONG);
    for &(name, edit) in CASES {
        let (scene, units) = if matches!(edit, Edit::Cut { resume: 104, .. }) {
            (&long, LONG)
        } else {
            (&short, SHORT)
        };
        let bytes = edit.bytes(scene);
        let input = Input {
            path: dir.join("input.thd"),
            bytes: &bytes,
            label: format!("{rate} {name}"),
            fill: false,
        };
        std::fs::write(&input.path, &bytes).unwrap();
        let order = edit.retained(units);
        verify_edit(edit, &input, scene);
        check_pcm(&dir, &input, scene, &order, false);
        check_objects(&dir, &input, scene, &order, rate, false);
        check_render(&dir, &input, scene, &order, false);
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn edited_truehd_keeps_48_khz_samples_and_events_in_order() {
    check_rate(48_000);
}

#[test]
fn edited_truehd_keeps_96_khz_samples_and_events_in_order() {
    check_rate(96_000);
}

#[test]
fn a_rate_change_leaves_the_prefix_on_its_own_sample_clock() {
    let dir = temp("rate");
    let before = Scene::new(48_000, 16);
    let mut after = Scene::new(96_000, 16);
    // Keep the advance across the announced rate change so the timing
    // branch and the layout-following decision can be judged separately.
    after.advance = before.advance;
    let bytes = [Edit::ByteJoin.bytes(&before), Edit::ByteJoin.bytes(&after)].concat();
    let input = Input {
        path: dir.join("change.thd"),
        bytes: &bytes,
        label: "rate change".into(),
        fill: false,
    };
    std::fs::write(&input.path, &bytes).unwrap();
    let (code, report) = input.verify();
    assert_eq!(code, 7, "{report}");
    assert_eq!(findings(&report, "config.changed"), [(16, 2)], "{report}");
    let order: Vec<_> = (0..16).collect();
    check_pcm(&dir, &input, &before, &order, true);
    check_objects(&dir, &input, &before, &order, 48_000, true);
    check_render(&dir, &input, &before, &order, true);
    let split = input.decode(
        &dir.join("split.pcm"),
        false,
        &["-p", "3", "--format", "pcm", "--on-layout-change", "split"],
    );
    assert_eq!(split, 0);
    assert!(std::fs::read(dir.join("split.pcm")).unwrap() == before.expected_pcm(&order, 3));
    assert!(std::fs::read(dir.join("split.002.pcm")).unwrap() == after.expected_pcm(&order, 3));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn missed_units_and_unannounced_splices_get_the_p1_verdict() {
    let dir = temp("p1");
    for rate in [48_000, 96_000] {
        let short = Scene::new(rate, SHORT);
        let long = Scene::new(rate, LONG);
        for &(name, edit) in CASES {
            let (scene, code, rule, severity) = match name {
                "advance-long" => (&short, 7, "timing.invalid_branch", "error"),
                "long-restart" => (&long, 0, "timing.same_rate_jump", "warning"),
                "unannounced" | "repeat-24" | "tool-join" => {
                    (&short, 0, "timing.same_rate_jump", "warning")
                }
                _ => continue,
            };
            let bytes = edit.bytes(scene);
            let input = Input {
                path: dir.join("input.thd"),
                bytes: &bytes,
                label: format!("{rate} {name}"),
                fill: false,
            };
            std::fs::write(&input.path, &bytes).unwrap();
            let (actual, report) = input.verify();
            assert_eq!(actual, code, "{}: {report}", input.label);
            let findings: Vec<_> = report["diagnostics"]["rules"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|finding| finding["id"] == rule)
                .collect();
            assert_eq!(findings.len(), 1, "{}: {report}", input.label);
            assert_eq!(findings[0]["severity"], severity, "{}", input.label);
            // a set without audio is judged as one with it
            for more in [&[][..], &["--metadata-only"][..]] {
                let set = dir.join("set");
                let asked = ["--format", "damf", "-o", set.to_str().unwrap()];
                let args = [&asked[..], more].concat();
                let made = run("decode", &input.path, None, &args);
                assert_eq!(made.status.code(), Some(code), "{} {more:?}", input.label);
                let said = String::from_utf8_lossy(&made.stderr).into_owned();
                let told = said.contains("invalid seamless branches");
                assert_eq!(told, code == 7, "{} {more:?}: {said}", input.label);
            }
            if severity == "warning" {
                let strict = run("verify", &input.path, None, &["--fail-on", "warning"]);
                assert_eq!(strict.status.code(), Some(7), "{}", input.label);
            }
        }
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_short_wait_can_splice_and_a_missed_output_can_warn_without_a_jump_or_restart() {
    let dir = temp("p1-short-wait");
    for rate in [48_000, 96_000] {
        let mut regular = Scene::new(rate, SHORT);
        let mut last = Scene::new(rate, 2 * RESTART);
        regular.advance = 0;
        last.advance = 0;
        for (scene, edit, suspect, jump) in [
            (&regular, Edit::ShortWaitSplice, None, true),
            (&regular, Edit::LateCancelled, Some(10), false),
            (
                &last,
                Edit::Cut {
                    keep: 10,
                    resume: 12,
                    input_units: 0,
                },
                Some(10),
                false,
            ),
        ] {
            let bytes = edit.bytes(scene);
            let input = Input {
                path: dir.join("input.thd"),
                bytes: &bytes,
                label: rate.to_string(),
                fill: false,
            };
            std::fs::write(&input.path, &bytes).unwrap();
            let (code, report) = input.verify();
            assert_eq!(code, 0, "{report}");
            assert!(
                findings(&report, "timing.invalid_branch").is_empty(),
                "{report}"
            );
            assert_eq!(
                !findings(&report, "timing.same_rate_jump").is_empty(),
                jump,
                "{report}"
            );
            let late = findings(&report, "timing.missed_output");
            assert_eq!(late.first().map(|(unit, _)| *unit), suspect, "{report}");
            assert_eq!(late.len(), usize::from(suspect.is_some()), "{report}");
            let decoded = run(
                "decode",
                &input.path,
                None,
                &[
                    "-p",
                    "0",
                    "--format",
                    "pcm",
                    "--order",
                    "stream",
                    "-o",
                    dir.join("out.pcm").to_str().unwrap(),
                ],
            );
            assert_eq!(decoded.status.code(), Some(0));
            let pcm = std::fs::read(dir.join("out.pcm")).unwrap();
            assert!(pcm == scene.expected_pcm(&edit.retained(scene.stream.unit_offsets.len()), 0));
        }
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn same_rate_jump_reaches_pcm_object_and_render_deliveries() {
    let dir = temp("p1-decode-warning");
    let scene = Scene::new(48_000, SHORT);
    let bytes = Edit::Splice(false).bytes(&scene);
    let path = dir.join("input.thd");
    std::fs::write(&path, &bytes).unwrap();
    let output = dir.join("out.pcm");
    let object = dir.join("object");
    let render = dir.join("render.wav");
    for (args, pipe, json) in [
        (
            vec![
                "-p",
                "all",
                "--format",
                "pcm",
                "-o",
                output.to_str().unwrap(),
            ],
            false,
            false,
        ),
        (vec!["-p", "0", "--format", "pcm", "-o", "-"], false, false),
        (
            vec![
                "-p",
                "0",
                "--format",
                "pcm",
                "--json",
                "--on-layout-change",
                "split",
                "-o",
                output.to_str().unwrap(),
            ],
            true,
            true,
        ),
        (
            vec!["--format", "damf", "--json", "-o", object.to_str().unwrap()],
            false,
            true,
        ),
        (
            vec!["--format", "adm", "--json", "-o", object.to_str().unwrap()],
            true,
            true,
        ),
        (
            vec![
                "--render",
                "7.1.4",
                "--json",
                "-o",
                render.to_str().unwrap(),
            ],
            false,
            true,
        ),
    ] {
        let result = run("decode", &path, pipe.then_some(bytes.as_slice()), &args);
        let err = String::from_utf8_lossy(&result.stderr);
        assert_eq!(result.status.code(), Some(0), "{args:?}: {err}");
        assert_eq!(
            err.lines()
                .filter(|l| l.contains("warning: 1 timing.same_rate_jump finding"))
                .count(),
            1,
            "{args:?}: {err}"
        );
        if json {
            let report = String::from_utf8_lossy(&result.stdout);
            assert!(report.contains("timing.same_rate_jump"), "{args:?}");
            // An object or render report has a field for it, a PCM report
            // lists it with the events.
            assert_eq!(
                report.contains("\"timing_warnings\""),
                !args.contains(&"pcm"),
                "{args:?}: {report}"
            );
        }
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_late_unit_is_told_at_a_new_sampling_rate_and_not_at_a_new_peak_rate() {
    let dir = temp("p1-late-end");
    let mut first = Scene::new(48_000, 2 * RESTART);
    let mut second = Scene::new(96_000, SHORT);
    first.advance = 0;
    second.advance = 0;
    let cut = Edit::Cut {
        keep: 10,
        resume: 12,
        input_units: 0,
    };
    let none = Edit::ByteJoin;
    for (label, bytes, late) in [
        (
            "sound, then a new sampling rate",
            [none.bytes(&first), none.bytes(&second)].concat(),
            vec![],
        ),
        (
            "cut, then a new sampling rate",
            [cut.bytes(&first), none.bytes(&second)].concat(),
            vec![10],
        ),
        (
            "cut, then a new peak rate",
            Edit::PeakCut.bytes(&Scene {
                advance: 0,
                ..Scene::new(48_000, SHORT)
            }),
            vec![],
        ),
    ] {
        let input = Input {
            path: dir.join("input.thd"),
            bytes: &bytes,
            label: label.into(),
            fill: false,
        };
        std::fs::write(&input.path, &bytes).unwrap();
        let (_, report) = input.verify();
        let units: Vec<u64> = findings(&report, "timing.missed_output")
            .into_iter()
            .map(|(unit, _)| unit)
            .collect();
        assert_eq!(units, late, "{label}: {report}");
        for rule in ["timing.invalid_branch", "timing.same_rate_jump"] {
            assert!(findings(&report, rule).is_empty(), "{label}: {report}");
        }
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_jump_back_is_read_both_ways() {
    let dir = temp("p1-backwards");
    let bytes = Edit::Repeat.bytes(&Scene::new(48_000, SHORT));
    let input = Input {
        path: dir.join("input.thd"),
        bytes: &bytes,
        label: "repeat".into(),
        fill: false,
    };
    std::fs::write(&input.path, &bytes).unwrap();
    let (_, report) = input.verify();
    let report = report.to_string();
    // 24 units of 40 samples come again.
    assert!(
        report.contains("64576 samples forward or 960 samples back"),
        "{report}"
    );
    std::fs::remove_dir_all(dir).unwrap();
}

/// What becomes of one unit beside a seamless branch.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Harm {
    /// It is not there.
    Gone,
    /// Its length does not read, so the units up to the next major sync are
    /// passed over with it.
    Unframed,
    /// A byte of each of its segments is not what was written, so that it is
    /// silence with all behind it up to the next restart header.
    Spoiled,
}

/// Units missing right before a seamless branch, on it and right after it.
/// The samples and the metadata of every unit that is there stay together in
/// every output, and no more is said to be missing than the clock shows: a
/// branch by itself is none.
#[test]
fn units_missing_beside_a_seamless_branch_keep_samples_and_events_together() {
    let dir = temp("corners");
    let scene = Scene::new(48_000, SHORT);
    let clock = "output_timing";
    for announced in [true, false] {
        let sound = units_of(&Edit::Splice(announced).bytes(&scene));
        for (harm, at, place) in [
            (None, 0, None),
            // the clock moves at the restart as it does at a branch
            (Some(Harm::Gone), RESTART - 1, None),
            // the unit that opened the branch is not there to say so: at a new
            // peak rate the next restart is the branch, and without one the
            // eight units the branch moved the clock on read as missing too
            (
                Some(Harm::Gone),
                RESTART,
                (!announced).then_some((2 * RESTART, Some(9), clock)),
            ),
            (
                Some(Harm::Gone),
                RESTART + 1,
                Some((2 * RESTART, Some(1), clock)),
            ),
            // one unit of bytes and nine of clock do not agree
            (
                Some(Harm::Unframed),
                RESTART - 1,
                Some((RESTART, None, "skipped_bytes")),
            ),
            // the branch is in the bytes, and its eight units are in the
            // silence with the eight that were lost: a new peak rate says so
            (
                Some(Harm::Unframed),
                RESTART,
                Some(if announced {
                    (2 * RESTART, None, "skipped_bytes")
                } else {
                    (2 * RESTART, Some(16), clock)
                }),
            ),
            (
                Some(Harm::Unframed),
                RESTART + 1,
                Some((2 * RESTART, Some(7), clock)),
            ),
            // a unit that is concealed is there
            (Some(Harm::Spoiled), RESTART - 1, None),
            (Some(Harm::Spoiled), RESTART, None),
            (Some(Harm::Spoiled), RESTART + 1, None),
        ] {
            let mut units = sound.clone();
            let mut order: Vec<usize> = (0..SHORT).collect();
            match harm {
                Some(Harm::Gone) => {
                    units[at].clear();
                    order.remove(at);
                }
                Some(Harm::Unframed) => {
                    units[at][..2].fill(0);
                    let end = (at + 1).next_multiple_of(RESTART);
                    match place {
                        _ if at == RESTART => {
                            drop(order.splice(at..end, [SILENT; 2 * RESTART]));
                        }
                        // filled with the silence it took
                        Some((_, Some(n), _)) => {
                            assert_eq!(n, end - at);
                            order[at..end].fill(SILENT);
                        }
                        _ => drop(order.drain(at..end)),
                    }
                }
                Some(Harm::Spoiled) => {
                    let restart = &units[at - at % RESTART];
                    let (_, config) = AccessUnit::parse(restart, None).unwrap();
                    let (unit, _) = AccessUnit::parse(&units[at], Some(&config)).unwrap();
                    for segment in 0..unit.directory.len() {
                        let bytes = unit.segment_range(segment);
                        units[at][bytes.start + bytes.len() / 2] ^= 0x55;
                    }
                    for unit in &mut order[at..(at + 1).next_multiple_of(RESTART)] {
                        *unit = !*unit;
                    }
                }
                None => {}
            }
            let bytes = units.concat();
            let input = Input {
                path: dir.join("input.thd"),
                bytes: &bytes,
                label: format!("announced={announced} {harm:?} at {at}"),
                fill: false,
            };
            std::fs::write(&input.path, &bytes).unwrap();
            let (_, report) = input.verify();
            let byte = |unit: usize| units[..unit].iter().map(Vec::len).sum::<usize>() as u64;
            let expected: Vec<_> = place
                .map(|(unit, n, basis)| (byte(unit), n.map(|n| (n * scene.spa) as u64), basis))
                .into_iter()
                .collect();
            assert_eq!(missing(&report), expected, "{}: {report}", input.label);
            check_gaps(&input, &report);
            check_pcm(&dir, &input, &scene, &order, false);
            check_objects(&dir, &input, &scene, &order, 48_000, false);
            check_render(&dir, &input, &scene, &order, false);
            if announced && harm == Some(Harm::Unframed) && at == RESTART {
                let out = dir.join("said.pcm");
                let args = ["-p", "2", "--format", "pcm", "-o", out.to_str().unwrap()];
                let said = run("decode", &input.path, None, &args).stderr;
                let said = String::from_utf8_lossy(&said);
                let line = "an unknown length before byte 11652 (output sample 960): bytes were \
                            skipped, and nothing says what they held\n";
                assert!(said.contains(line), "{said}");
            }
        }
    }
    std::fs::remove_dir_all(dir).unwrap();
}

/// `--fill-missing` writes silence for the units the clock misses where the
/// distance between the restart headers bears their number out, so that every
/// unit after them, its samples and its metadata, is where the sound stream
/// has it. Where a restart header may have gone with them, and a branch with
/// it, nothing is filled and the decode says so.
#[test]
#[allow(
    clippy::single_range_in_vec_init,
    reason = "a list of the ranges taken out, often of one"
)]
fn units_are_filled_in_where_no_restart_header_went_with_them() {
    let dir = temp("fill");
    let scene = Scene::new(48_000, SHORT);
    let sound = units_of(&Edit::ByteJoin.bytes(&scene));
    let branch = units_of(&Edit::LaterSplice.bytes(&scene));
    let at = 3 * RESTART;
    let why = "a restart header may be missing with it";
    // the units taken out, the places filled (the unit after each, and the
    // units of silence), and the place that is left with its length
    type Case<'a> = (
        &'a [Vec<u8>],
        &'a [std::ops::Range<usize>],
        &'a [(usize, usize)],
        Option<(usize, usize)>,
    );
    let cases: &[Case<'_>] = &[
        (&sound, &[at - 5..at - 4], &[(at, 1)], None),
        (&sound, &[at - 6..at - 1], &[(at, 5)], None),
        // right before a restart header the clocks fit, as at a branch
        (&sound, &[at - 1..at], &[], None),
        // right after one, and in two distances one after the other
        (&sound, &[at + 1..at + 2], &[(at + RESTART, 1)], None),
        (
            &sound,
            &[at - 3..at - 1, at + 3..at + 4],
            &[(at, 2), (at + RESTART, 1)],
            None,
        ),
        // no distance came before the first
        (&sound, &[3..4], &[], Some((RESTART, 1))),
        // a restart header went as well
        (&sound, &[at..at + 1], &[], Some((at + RESTART, 1))),
        (&sound, &[at - 2..at + 2], &[], Some((at + RESTART, 4))),
        // a branch is nothing missing
        (&branch, &[], &[], None),
        (&branch, &[at - 1..at], &[], None),
        // with the unit that opened it gone, the eight units it moved the
        // clock on read as missing with the one that is
        (&branch, &[at..at + 1], &[], Some((at + RESTART, 9))),
        // the distance is that of the stream before it, and is not known
        // until the next header
        (&branch, &[at + 1..at + 2], &[], Some((at + RESTART, 1))),
        (
            &branch,
            &[at + RESTART + 1..at + RESTART + 2],
            &[(at + 2 * RESTART, 1)],
            None,
        ),
    ];
    std::thread::scope(|scope| {
        for (n, (units, gone, filled, left)) in cases.iter().enumerate() {
            let (dir, scene) = (dir.join(n.to_string()), &scene);
            scope.spawn(move || {
                std::fs::create_dir(&dir).unwrap();
                let kept = |unit: &usize| !gone.iter().any(|range| range.contains(unit));
                let bytes: Vec<u8> = (0..SHORT)
                    .filter(kept)
                    .flat_map(|unit| units[unit].iter().copied())
                    .collect();
                let order: Vec<usize> = (0..SHORT)
                    .flat_map(|unit| {
                        let silence = filled.iter().find(|place| place.0 == unit);
                        let silence = silence.map_or(0, |place| place.1);
                        let unit = Some(unit).filter(kept);
                        std::iter::repeat_n(SILENT, silence).chain(unit)
                    })
                    .collect();
                let input = Input {
                    path: dir.join("input.thd"),
                    bytes: &bytes,
                    label: format!("case {n}: {gone:?}"),
                    fill: true,
                };
                std::fs::write(&input.path, &bytes).unwrap();
                check_pcm(&dir, &input, scene, &order, false);
                check_objects(&dir, &input, scene, &order, 48_000, false);
                check_render(&dir, &input, scene, &order, false);

                let out = dir.join("said.pcm");
                let args = ["-p", "2", "--fill-missing", "-o", out.to_str().unwrap()];
                let said = run("decode", &input.path, None, &args).stderr;
                let said = String::from_utf8_lossy(&said);
                let label = &input.label;
                let places: Vec<&str> = said
                    .lines()
                    .filter(|l| l.starts_with("missing: "))
                    .collect();
                assert_eq!(
                    places.len(),
                    filled.len() + left.iter().count(),
                    "{label}: {said}"
                );
                for (line, (unit, count)) in places.iter().zip(filled.iter().chain(left)) {
                    let sample = order.iter().position(|u| u == unit).unwrap() * scene.spa;
                    let samples = count * scene.spa;
                    assert!(
                        line.contains(&format!("missing: {samples} samples")),
                        "{label}: {line}"
                    );
                    assert!(
                        line.contains(&format!("(output sample {sample})")),
                        "{label}: {line}"
                    );
                    let end = if left.is_some() {
                        why
                    } else {
                        "; filled with silence"
                    };
                    assert!(line.contains(end), "{label}: {line}");
                }
                let gaps = format!("{} gaps filled with silence", filled.len());
                assert_eq!(said.contains(&gaps), !filled.is_empty(), "{label}: {said}");
            });
        }
    });
    std::fs::remove_dir_all(dir).unwrap();
}

/// A restart header alone says how much is missing before it, so a stream of
/// little else could ask for any length of silence. Units further apart than
/// restart headers are fill nothing, and all the silence together is held to
/// the sound that was read.
#[test]
fn a_few_bytes_do_not_make_hours_of_silence() {
    let dir = temp("fill-bomb");
    let scene = Scene::new(48_000, 2 * RESTART);
    let units = units_of(&Edit::ByteJoin.bytes(&scene));
    let mut repairer = Repairer::new();
    for (apart, filled, why) in [
        (819, 0, "a restart header may be missing with it"),
        (128, 2, "there would be more silence than sound"),
    ] {
        let headers = 20;
        // an interval that is whole, and then its headers alone
        let mut bytes = Vec::new();
        for n in 0..apart + headers {
            let time = |n: usize| (n as u16).wrapping_mul(scene.spa as u16);
            let header = n == 0 || n >= apart;
            let from = match n {
                0 => 0,
                _ if header => RESTART,
                _ => 1 + (n - 1) % (RESTART - 1),
            };
            let mut unit = units[from].clone();
            let input = time(n).wrapping_sub(time(1)).wrapping_sub(scene.advance);
            unit[2..4].copy_from_slice(&input.to_be_bytes());
            if header {
                let output = if n == 0 { 0 } else { (n - apart + 1) * apart };
                let (au, _) = AccessUnit::parse(scene.au(from), None).unwrap();
                for sub in 0..au.directory.len() {
                    set_restart_time(&mut unit, au.segment_range(sub).start, time(output));
                }
            }
            repairer.repair(&mut unit);
            bytes.extend(unit);
        }
        let path = dir.join("bomb.thd");
        std::fs::write(&path, bytes).unwrap();
        let out = dir.join("out.pcm");
        let args = ["-p", "2", "--format", "pcm", "--fill-missing"];
        let args = [&args[..], &["-o", out.to_str().unwrap()]].concat();
        let ran = run("decode", &path, None, &args);
        let said = String::from_utf8_lossy(&ran.stderr);
        let lines = said.lines().filter(|line| line.starts_with("missing: "));
        let places: Vec<bool> = lines
            .map(|line| {
                let samples = (apart - 1) * scene.spa;
                assert!(line.contains(&format!("{samples} samples")), "{line}");
                let left = line.contains("; not filled: ");
                assert_ne!(left, line.contains("; filled with silence"), "{line}");
                !left
            })
            .collect();
        // the first header behind the interval lacks nothing, and where the
        // clock has turned one may read as a branch
        assert!(places.len() >= headers - 2, "{apart}: {said}");
        assert!(said.contains(&format!("; not filled: {why}")), "{said}");
        let first = places.iter().take_while(|&&filled| filled).count();
        let all = places.iter().filter(|&&filled| filled).count();
        assert_eq!((first, all), (filled, filled), "{apart}: {said}");
        let decoded = scene.expected_pcm(&[0], 2).len();
        let units = apart + headers + filled * (apart - 1);
        let written = std::fs::metadata(&out).unwrap().len();
        assert_eq!(written, (units * decoded) as u64, "{apart}");
    }
    std::fs::remove_dir_all(dir).unwrap();
}

/// Every presentation of a decode that reports is filled as in one that does
/// not, and the report says of each what was made of a place.
#[test]
fn every_presentation_is_filled_beside_a_report() {
    let dir = temp("fill-every-report");
    let scene = Scene::new(48_000, SHORT);
    let units = units_of(&Edit::ByteJoin.bytes(&scene));
    let at = 3 * RESTART;
    for (gone, filled) in [(at - 5, true), (3, false)] {
        let mut order: Vec<usize> = (0..SHORT).filter(|&unit| unit != gone).collect();
        let bytes: Vec<u8> = order.iter().flat_map(|&u| units[u].clone()).collect();
        let path = dir.join("input.thd");
        std::fs::write(&path, &bytes).unwrap();
        if filled {
            order.insert(at - 1, SILENT);
        }
        let out = dir.join("all.pcm");
        let args = ["-p", "all", "--format", "pcm", "--order", "stream"];
        let more = ["--fill-missing", "--json", "-o", out.to_str().unwrap()];
        let ran = run("decode", &path, None, &[&args[..], &more].concat());
        let report: Value = serde_json::from_slice(&ran.stdout).unwrap();
        for p in 0..4 {
            let pcm = std::fs::read(dir.join(format!("all.p{p}.pcm"))).unwrap();
            assert!(pcm == scene.expected_pcm(&order, p), "p{p}, {gone} gone");
            let place = &report["presentations"][p]["delivery"]["length"]["missing"][0];
            assert_eq!(place["filled"], filled, "{report}");
            let why = place.get("unfilled").map(|why| why.as_str().unwrap());
            let left = "a restart header may be missing with it";
            assert_eq!(why.is_none(), filled, "{report}");
            assert!(why.is_none_or(|why| why.starts_with(left)), "{why:?}");
        }
    }
    std::fs::remove_dir_all(dir).unwrap();
}

/// The distance between restart headers is one of a configuration: after a
/// change the first is not there to hold a place to.
#[test]
fn the_first_restart_after_a_change_has_no_distance_before_it() {
    let dir = temp("fill-change");
    let before = Scene::new(48_000, 16);
    let after = Scene::new(96_000, 24);
    let mut units = units_of(&Edit::ByteJoin.bytes(&after));
    let spa = after.spa;
    for (gone, filled) in [(3, false), (RESTART + 3, true)] {
        let one = units.remove(gone);
        let path = dir.join("change.thd");
        let bytes = [Edit::ByteJoin.bytes(&before), units.concat()].concat();
        std::fs::write(&path, bytes).unwrap();
        let out = dir.join("split.pcm");
        let args = ["-p", "3", "--on-layout-change", "split", "--format", "pcm"];
        let args = [&args[..], &["--fill-missing", "-o", out.to_str().unwrap()]].concat();
        let said = run("decode", &path, None, &args).stderr;
        let said = String::from_utf8_lossy(&said);
        let mut order: Vec<usize> = (0..24).filter(|&unit| unit != gone).collect();
        if filled {
            order.insert(2 * RESTART - 1, SILENT);
        }
        assert!(said.contains(&format!("missing: {spa} samples")), "{said}");
        let pcm = std::fs::read(dir.join("split.002.pcm")).unwrap();
        assert!(pcm == after.expected_pcm(&order, 3), "{gone}: {said}");
        units.insert(gone, one);
    }
    std::fs::remove_dir_all(dir).unwrap();
}

/// What bytes were skipped for is filled as it always was, and once.
#[test]
fn a_gap_in_the_bytes_is_not_filled_twice() {
    let dir = temp("fill-once");
    let scene = Scene::new(48_000, SHORT);
    let mut units = units_of(&Edit::ByteJoin.bytes(&scene));
    let gap = 2 * RESTART + 3..3 * RESTART;
    for unit in &mut units[gap.clone()] {
        unit.fill(0);
    }
    let bytes = units.concat();
    let mut order: Vec<usize> = (0..SHORT).collect();
    order[gap].fill(SILENT);
    let mut said = Vec::new();
    for fill in [false, true] {
        let input = Input {
            path: dir.join("input.thd"),
            bytes: &bytes,
            label: format!("fill={fill}"),
            fill,
        };
        std::fs::write(&input.path, &bytes).unwrap();
        check_pcm(&dir, &input, &scene, &order, false);
        check_objects(&dir, &input, &scene, &order, 48_000, false);
        let target = dir.join("said.wav");
        let mut options = vec!["-o", target.to_str().unwrap()];
        options.extend(fill.then_some("--fill-missing"));
        let out = run("decode", &input.path, None, &options);
        let told = String::from_utf8(out.stderr).unwrap();
        let line = told.lines().find(|line| line.starts_with("filled "));
        said.push(line.expect("the gap is told").to_string());
    }
    assert!(said[0].starts_with("filled 1 gap with"), "{}", said[0]);
    assert_eq!(said[0], said[1]);
    std::fs::remove_dir_all(dir).unwrap();
}

/// Every delivery says where units are missing, how many samples and by
/// what, in one line, and ends with the exit code it had.
#[test]
fn every_delivery_says_what_is_missing() {
    let dir = temp("missing-text");
    let scene = Scene::new(48_000, SHORT);
    let mut units = units_of(&Edit::ByteJoin.bytes(&scene));
    units.remove(10);
    let bytes = units.concat();
    let path = dir.join("input.thd");
    std::fs::write(&path, &bytes).unwrap();
    let byte: usize = units[..15].iter().map(Vec::len).sum();
    let line = format!(
        "missing: 40 samples before byte {byte} (output sample 600), by the output timing, modulo 65536 samples"
    );
    let target = dir.join("out");
    let target = target.to_str().unwrap();
    for (args, times) in [
        (vec!["-p", "2", "--format", "pcm"], 1),
        (vec!["-p", "all", "--format", "pcm"], 4),
        (vec!["--format", "damf"], 1),
        (vec!["--format", "adm"], 1),
        (vec!["--render", "5.1.4", "--format", "pcm"], 1),
    ] {
        for pipe in [None, Some(bytes.as_slice())] {
            let args = [&args[..], &["-o", target]].concat();
            let result = run("decode", &path, pipe, &args);
            let err = String::from_utf8_lossy(&result.stderr);
            assert_eq!(result.status.code(), Some(7), "{args:?}: {err}");
            let said = err.lines().filter(|l| l.contains(&line)).count();
            assert_eq!(said, times, "{args:?}: {err}");
            // the place is where the loss shows, and the check word that
            // spans it is counted as one not made
            assert_eq!(
                err.matches("note: a missing part is told of").count(),
                times
            );
            let skipped = err.matches(" performed, 0 failed, 1 skipped; ").count();
            assert_eq!(skipped, times, "{args:?}: {err}");
        }
    }
    for pipe in [None, Some(bytes.as_slice())] {
        let args = ["--format", "damf", "--metadata-only", "-o", target];
        let err = run("decode", &path, pipe, &args).stderr;
        let err = String::from_utf8_lossy(&err);
        assert_eq!(err.matches(&line).count(), 1, "metadata only: {err}");
    }
    let verify = run("verify", &path, None, &[]);
    let text = String::from_utf8_lossy(&verify.stdout);
    assert!(
        text.contains(&line.replace(" (output sample 600)", "")),
        "{text}"
    );
    assert_eq!(text.matches("note: a missing part is told of").count(), 1);
    let checks = run("verify", &path, None, &["--decode", "--json"]).stdout;
    let checks: serde_json::Value = serde_json::from_slice(&checks).unwrap();
    let checks = &checks["lossless_checks"];
    assert_eq!(checks["skipped"], 4, "one of each presentation: {checks}");
    std::fs::write(&path, &scene.stream.bytes).unwrap();
    let sound = run(
        "decode",
        &path,
        None,
        &["-p", "2", "--format", "pcm", "-o", target],
    );
    let sound = String::from_utf8_lossy(&sound.stderr);
    assert!(sound.contains(" performed, 0 failed; max_bits"), "{sound}");
    std::fs::remove_dir_all(dir).unwrap();
}

/// Units whose bytes are wiped leave a gap that the clock and the bytes give
/// the length of: a decode fills it, and the place it names is that of the
/// first unit after the silence, as in the sound stream.
#[test]
fn a_gap_filled_with_silence_is_said_where_the_sound_goes_on() {
    let dir = temp("missing-filled");
    let scene = Scene::new(48_000, SHORT);
    let mut units = units_of(&Edit::ByteJoin.bytes(&scene));
    let byte: usize = units[..16].iter().map(Vec::len).sum();
    for unit in &mut units[9..16] {
        unit.fill(0);
    }
    let path = dir.join("input.thd");
    std::fs::write(&path, units.concat()).unwrap();
    let place = format!("missing: 280 samples before byte {byte}");
    let how = "by the output timing, modulo 65536 samples";
    let target = dir.join("out");
    let args = ["-p", "2", "-o", target.to_str().unwrap()];
    let decode = run("decode", &path, None, &args);
    let err = String::from_utf8_lossy(&decode.stderr);
    let line = format!("{place} (output sample 640), {how}; filled with silence\n");
    assert!(err.contains(&line), "{err}");
    let verify = run("verify", &path, None, &[]);
    let text = String::from_utf8_lossy(&verify.stdout);
    assert!(text.contains(&format!("{place}, {how}\n")), "{text}");

    // and so without the samples, the silence counted for a place after it
    for unit in &mut units[20..24] {
        unit.fill(0);
    }
    std::fs::write(&path, units.concat()).unwrap();
    let damf = ["--format", "damf", "-o", target.to_str().unwrap()];
    for more in [&[][..], &["--metadata-only"]] {
        let out = run("decode", &path, None, &[&damf, more].concat());
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(err.contains(&line), "{more:?}: {err}");
        let next = "(output sample 960), by the output timing, modulo 65536 samples; filled";
        assert!(err.contains(next), "{more:?}: {err}");
    }
    std::fs::remove_dir_all(dir).unwrap();
}

/// A unit whose directory does not read is there all the same: `verify` does
/// not count it among those missing, and says how many are behind it.
#[test]
fn a_unit_that_does_not_read_is_not_missing() {
    let dir = temp("missing-unread");
    let scene = Scene::new(48_000, SHORT);
    let mut units = units_of(&Edit::ByteJoin.bytes(&scene));
    // segments that end past the unit, and a check nibble that holds, or the
    // units up to the next major sync are skipped with it
    let unit = &mut units[10];
    unit[4..].fill(0xFF);
    unit[0] &= 0x0F;
    let fold = unit[..4].iter().fold(0, |x, b| x ^ (b >> 4) ^ (b & 0x0F));
    unit[0] |= (fold ^ 0x0F) << 4;
    let path = dir.join("input.thd");
    let verify = |units: &[Vec<u8>]| -> Value {
        std::fs::write(&path, units.concat()).unwrap();
        let out = run("verify", &path, None, &["--json"]);
        serde_json::from_slice(&out.stdout).unwrap()
    };
    let report = verify(&units);
    assert_eq!(report["clean"], false, "{report}");
    assert_eq!(missing(&report), []);
    units.remove(20);
    let byte: usize = units[..23].iter().map(Vec::len).sum();
    let place = (byte as u64, Some(40), "output_timing");
    assert_eq!(missing(&verify(&units)), [place]);

    // nor does it stand for one that is missing at another sampling rate
    units.truncate(15);
    let before = units.len();
    let mut after = units_of(&Edit::ByteJoin.bytes(&Scene::new(96_000, SHORT)));
    after.remove(3);
    units.extend(after);
    let byte: usize = units[..before + 7].iter().map(Vec::len).sum();
    let place = (byte as u64, Some(80), "output_timing");
    assert_eq!(missing(&verify(&units)), [place]);
    std::fs::remove_dir_all(dir).unwrap();
}

/// The jump of a unit is judged at the first substream that restarts in it,
/// and `verify` takes the length from there: one behind it whose clock is
/// off says nothing of what is missing.
#[test]
fn the_first_substream_that_restarts_says_what_is_missing() {
    let dir = temp("missing-substream");
    let scene = Scene::new(48_000, SHORT);
    let mut units = units_of(&Edit::ByteJoin.bytes(&scene));
    let (unit, _) = AccessUnit::parse(&units[16], None).unwrap();
    // the output timing is behind two flags and a sync word of 14 bits
    let at = unit.segment_range(unit.directory.len() - 1).start + 2;
    let timing = &mut units[16][at..at + 2];
    let late = u16::from_be_bytes([timing[0], timing[1]]).wrapping_add(80);
    timing.copy_from_slice(&late.to_be_bytes());
    units.remove(10);
    let mut bytes = units.concat();
    oadec_truehd::repair::repair_stream(&mut bytes);
    let path = dir.join("input.thd");
    std::fs::write(&path, &bytes).unwrap();
    let out = run("verify", &path, None, &["--json"]);
    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    let byte: usize = units[..15].iter().map(Vec::len).sum();
    assert_eq!(missing(&report), [(byte as u64, Some(40), "output_timing")]);
    std::fs::remove_dir_all(dir).unwrap();
}

/// Bytes skipped right before a unit whose directory does not read are a
/// place of no known length, with the samples and without.
#[test]
fn skipped_bytes_before_a_unit_that_does_not_read_are_told_without_samples() {
    let dir = temp("missing-lost");
    let scene = Scene::new(48_000, SHORT);
    let mut units = units_of(&Edit::ByteJoin.bytes(&scene));
    for unit in &mut units[9..16] {
        unit.fill(0);
    }
    // segments that end past the unit, behind a sound major sync
    let unit = &mut units[16];
    let au = AccessUnit::parse(unit, None).unwrap().0;
    let directory = au.segments_start - 2 * au.directory.len()..au.segments_start;
    for entry in unit[directory.clone()].as_chunks_mut::<2>().0 {
        *entry = [entry[0] | 0x0F, 0xFF];
    }
    unit[0] &= 0x0F;
    let fold = unit[..4].iter().chain(&unit[directory]);
    let fold = fold.fold(0, |x, b| x ^ (b >> 4) ^ (b & 0x0F));
    unit[0] |= (fold ^ 0x0F) << 4;
    let path = dir.join("input.thd");
    std::fs::write(&path, units.concat()).unwrap();
    let byte: usize = units[..16].iter().map(Vec::len).sum();
    let target = dir.join("out");
    let said = |more: &[&str]| -> Vec<String> {
        let args = ["--format", "damf", "-o", target.to_str().unwrap()];
        let out = run("decode", &path, None, &[&args, more].concat());
        let err = String::from_utf8_lossy(&out.stderr);
        let lines = err.lines().filter(|l| l.starts_with("missing: "));
        lines.map(str::to_string).collect()
    };
    let with_samples = said(&[]);
    let place = format!("missing: an unknown length before byte {byte} (output sample 360): bytes");
    assert!(with_samples[0].starts_with(&place), "{with_samples:?}");
    assert_eq!(said(&["--metadata-only"]), with_samples);
    std::fs::remove_dir_all(dir).unwrap();
}

/// A decode that starts part way names the sample its output begins at in
/// the output of a whole decode, which drops a unit that repeats the one
/// before it, unless it was told to keep it.
#[test]
fn a_start_behind_repeated_units_is_named_where_the_whole_decode_has_it() {
    let dir = temp("start-repeats");
    let scene = Scene::new(48_000, SHORT);
    let mut units = units_of(&Edit::ByteJoin.bytes(&scene));
    // the start of two restart intervals comes twice, and the one a decode
    // from 0.0195 s would begin at
    for unit in [24, 16, 8] {
        units.insert(unit, units[unit].clone());
    }
    let bytes = units.concat();
    let path = dir.join("input.thd");
    std::fs::write(&path, &bytes).unwrap();
    let target = dir.join("out.pcm");
    let decode = |more: &[&str], pipe: bool| {
        let mut args = vec!["-p", "2", "--format", "pcm"];
        args.extend(more);
        args.extend(["-o", target.to_str().unwrap()]);
        let out = run("decode", &path, pipe.then_some(bytes.as_slice()), &args);
        let err = String::from_utf8_lossy(&out.stderr).into_owned();
        (std::fs::read(&target).unwrap(), err)
    };
    for (keep, seconds, sample) in [
        (None, "0.0195", 24 * 40),
        (None, "0.0215", 32 * 40),
        (Some("--keep-duplicates"), "0.0215", 26 * 40),
    ] {
        let more: Vec<&str> = keep.into_iter().collect();
        let (whole, _) = decode(&more, false);
        let more = [&more[..], &["--start", seconds]].concat();
        for pipe in [false, true] {
            let (tail, err) = decode(&more, pipe);
            let line = format!("starting at sample {sample} (");
            assert!(err.contains(&line), "{more:?}: {err}");
            let frame = whole.len() / (units.len() - if keep.is_some() { 0 } else { 3 }) / 40;
            assert!(whole[sample * frame..] == tail, "{more:?} pipe={pipe}");
        }
    }
    // a repeated unit that is damaged is silence, and not dropped
    let mut units = units_of(&Edit::ByteJoin.bytes(&scene));
    let (unit, _) = AccessUnit::parse(&units[16], None).unwrap();
    let segment = unit.segment_range(2);
    units[16][segment.start + segment.len() / 2] ^= 0x55;
    units.insert(16, units[16].clone());
    std::fs::write(&path, units.concat()).unwrap();
    for (presentation, sample) in [("2", 25 * 40), ("1", 24 * 40)] {
        let (_, err) = {
            let args = ["-p", presentation, "--start", "0.0195", "--format", "pcm"];
            let args = [&args[..], &["-o", target.to_str().unwrap()]].concat();
            let out = run("decode", &path, None, &args);
            (0, String::from_utf8_lossy(&out.stderr).into_owned())
        };
        let line = format!("starting at sample {sample} (");
        assert!(err.contains(&line), "-p {presentation}: {err}");
    }
    // nor is one that begins no restart interval of the presentation, though
    // the directory gives one to another substream
    let mut units = units_of(&Edit::ByteJoin.bytes(&scene));
    let (unit, _) = AccessUnit::parse(&units[16], None).unwrap();
    let config = oadec_truehd::StreamConfig::from_major_sync(&unit.major_sync.unwrap()).unwrap();
    let (unit, _) = AccessUnit::parse(&units[20], Some(&config)).unwrap();
    assert!(unit.directory.iter().all(|entry| entry.restart_nonexistent));
    units[20][4] ^= 0x40;
    units[20][0] ^= 0x40;
    units.insert(20, units[20].clone());
    std::fs::write(&path, units.concat()).unwrap();
    let args = ["-p", "2", "--start", "0.0195", "--format", "pcm"];
    let args = [&args[..], &["-o", target.to_str().unwrap()]].concat();
    let out = run("decode", &path, None, &args);
    let err = String::from_utf8_lossy(&out.stderr);
    let line = format!("starting at sample {} (", 25 * 40);
    assert!(err.contains(&line), "{err}");
    std::fs::write(&path, &bytes).unwrap();
    // a start past the end tells how long the output is
    let (code, err) = {
        let args = ["-p", "2", "--start", "9", "-o", target.to_str().unwrap()];
        let out = run("decode", &path, None, &args);
        (
            out.status.code(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    };
    assert_ne!(code, Some(0));
    assert!(err.contains(&format!("{} samples)", SHORT * 40)), "{err}");
    std::fs::remove_dir_all(dir).unwrap();
}
