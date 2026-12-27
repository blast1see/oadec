//! Round 11: `--on-layout-change split` with an object output, and the
//! pass ahead of a DAMF set past its first second.
//!
//! A stream of four substreams goes from twelve channels in the object
//! presentation to ten at a major sync, as two encodes of one layout laid
//! end to end do (the streams of `truehd_program_change.rs`, written the
//! same way): one configuration, and the channels of the presentation
//! change. Under split each part is a set of its own, the set the part
//! alone makes; without it the output ends at the change, as it did.
//!
//! The streams are written by `oadec-synth`, each unit with an Evolution
//! frame of one payload written by `oadec_synth::oamd`, every checksum the
//! frame reaches written again by [`oadec_truehd::repair_stream`]. Nothing
//! is a real stream.

use std::path::{Path, PathBuf};

use oadec_engine::api::Source;
use oadec_engine::damf::{self, Options, Warp};
use oadec_engine::output::{Container, PcmForm};
use oadec_engine::render::{RenderTiming, RenderTo, layout_named};
use oadec_synth::bits::BitWriter;
use oadec_synth::oamd::{
    BasicInfo, BlockTiming, Coords, ElementBody, ElementMd, InfoBlock, ObjectElement, Payload,
    Position, Program, Ramp, RawBits, RenderInfo, SampleOffset, SizedBlock, Timing, TrimConfig,
    TrimElement, TrimValues, put_variable_bits,
};
use oadec_synth::recipe::Made;
use oadec_synth::signal::noise;
use oadec_synth::{Above, Coding, Family, Layout, Sixteen, Stream, UnitPlan};
use oadec_truehd::{AccessUnit, MajorSync, StreamConfig};

/// Samples in an access unit of every stream here (48 kHz).
const SPA: usize = 40;

/// Units of each part of the split streams.
const PART: usize = 32;

/// `FLAG_EVOLUTION_IN_EXTRA_DATA` of the major sync's `flags`.
const EVOLUTION: u16 = 0x1000;

/// The byte of an access unit at which the `flags` of its major sync begin.
const FLAGS_BYTE: usize = 4 + 4 + 4 + 2;

/// The access units of a written stream.
fn units(stream: &Stream) -> Vec<Vec<u8>> {
    cut(&stream.bytes, &stream.unit_offsets)
}

/// `bytes` cut where each access unit starts.
fn cut(bytes: &[u8], offsets: &[usize]) -> Vec<Vec<u8>> {
    let ends = offsets.iter().skip(1).copied().chain([bytes.len()]);
    offsets
        .iter()
        .zip(ends)
        .map(|(&start, end)| bytes[start..end].to_vec())
        .collect()
}

/// A stream of `units` access units of four substreams, 2 + 4 + 2 +
/// `objects` channels, whose major sync says that the 16-channel
/// presentation is of dynamic objects, and how many.
fn with_objects(objects: usize, seed: u64, units: usize) -> Made {
    with_objects_at(48_000, objects, seed, units)
}

/// [`with_objects`] at sampling frequency `rate`.
fn with_objects_at(rate: u32, objects: usize, seed: u64, units: usize) -> Made {
    let mut layout = Layout::new(Family::TrueHd, rate, 2);
    layout.above = vec![Above::new(4), Above::new(2), Above::objects(objects)];
    let channels = 8 + objects;
    layout.sixteen = Some(Sixteen {
        channel_count: None,
        content_description: 0b100,
        lfe_only: false,
        assignment: 0,
        isf: 0,
        dynamic_object_count: (channels - 1) as u8,
    });
    let plain = |n: usize| vec![Coding::default(); n];
    let samples = if rate >= 88_200 { 2 * SPA } else { SPA };
    let plan = UnitPlan::uniform(&[samples], &plain(2))
        .over(UnitPlan::uniform(&[samples], &plain(4)))
        .over(UnitPlan::uniform(&[samples], &plain(2)))
        .over(UnitPlan::uniform(&[samples], &plain(objects)));
    let n = units * samples;
    Made {
        layout,
        plans: vec![plan; units],
        pcm: (0..channels as u64)
            .map(|ch| noise(n, 16, seed + ch))
            .collect(),
    }
}

/// The major sync of a unit, if it carries one.
fn sync_of(unit: &[u8]) -> Option<MajorSync> {
    AccessUnit::parse(unit, None).ok()?.0.major_sync
}

/// The dynamic objects the major sync of `unit` declares for the object
/// presentation.
fn declared_objects(unit: &[u8]) -> usize {
    let ms = sync_of(unit).expect("a major sync");
    let extra = ms.channel_meaning.extra.expect("a 16-channel presentation");
    assert!(!extra.has_isf());
    usize::from(extra.dynamic_objects())
}

/// What a payload of [`payload_of`] carries besides its objects.
#[derive(Clone, Copy)]
enum Kind {
    /// Nothing: every object inactive in its one block, an object element
    /// the programme takes.
    Plain,
    /// Its first object active, with additional table data, which an object
    /// output drops and counts (`additional-table-data-dropped`).
    Table,
    /// An active update with both kinds of payload offset and a ramp.
    Timed,
    /// As Timed, but with a custom trim.
    Trim,
    /// A first access unit with an update in each of two blocks.
    Later,
    /// As Timed, but 50 samples after the unit, and in the third unit far past
    /// the end of the stream where `far`.
    Ending { far: bool },
    /// An LFE before its objects, where the major sync declares objects
    /// alone: the first column moves to another element.
    Lfe,
}

/// A payload of `objects` dynamic objects, as `kind` says.
fn payload_of(objects: usize, kind: Kind) -> Vec<u8> {
    let mut blocks = vec![vec![InfoBlock::inactive()]; objects];
    if let Kind::Table = kind {
        blocks[0] = vec![InfoBlock {
            additional: Some(SizedBlock {
                data: RawBits::bytes(&[0xA5]),
                size: None,
            }),
            ..InfoBlock::full(BasicInfo::UNITY, RenderInfo::CENTRE)
        }];
    }
    let timing = if matches!(kind, Kind::Timed | Kind::Trim | Kind::Ending { .. }) {
        blocks[0] = vec![InfoBlock::full(
            BasicInfo::UNITY,
            RenderInfo {
                position: Some(Position {
                    coords: Coords::Absolute {
                        x: 0,
                        y: 63,
                        z_positive: true,
                        z: 0,
                    },
                    distance: None,
                }),
                ..RenderInfo::CENTRE
            },
        )];
        Timing {
            sample_offset: SampleOffset::Bits(17),
            blocks: vec![BlockTiming {
                offset_factor: 1,
                ramp: Ramp::Bits(71),
            }],
        }
    } else if matches!(kind, Kind::Later) {
        for object in &mut blocks[1..] {
            object.push(InfoBlock::inactive());
        }
        blocks[0] = [0, 62]
            .map(|x| {
                InfoBlock::full(
                    BasicInfo::UNITY,
                    RenderInfo {
                        position: Some(Position {
                            coords: Coords::Absolute {
                                x,
                                y: 63,
                                z_positive: true,
                                z: 0,
                            },
                            distance: None,
                        }),
                        ..RenderInfo::CENTRE
                    },
                )
            })
            .into();
        Timing {
            sample_offset: SampleOffset::Zero,
            blocks: [0, 1]
                .map(|offset_factor| BlockTiming {
                    offset_factor,
                    ramp: Ramp::Code(0),
                })
                .into(),
        }
    } else {
        Timing {
            sample_offset: SampleOffset::Zero,
            blocks: vec![BlockTiming {
                offset_factor: 0,
                ramp: Ramp::Code(0),
            }],
        }
    };
    let element = ObjectElement {
        timing,
        reserved: None,
        objects: blocks,
    };
    let program = Program::DynamicOnly {
        lfe_present: matches!(kind, Kind::Lfe),
    };
    let mut elements = vec![ElementMd::new(ElementBody::Object(element))];
    if matches!(kind, Kind::Trim) {
        elements.push(ElementMd::new(ElementBody::Trim(TrimElement {
            warp_mode: 1,
            reserved: 0,
            global_trim_mode: 2,
            configs: vec![
                TrimConfig::Custom(TrimValues {
                    centre: Some(14),
                    surround: Some(14),
                    height: Some(14),
                    ..TrimValues::default()
                });
                9
            ],
            disable_per_object: None,
        })));
    }
    Payload {
        elements,
        program,
        ..Payload::dynamic(objects)
    }
    .write()
    .expect("the payload writes")
}

/// An Evolution frame of one Object Audio Metadata payload: version 0, key
/// 0, payload id 11 with an optional sample offset, no duration, group or codec data
/// and the discard flag set, the end of the payloads, and a protection
/// word of one byte (TS 103 420 clause 8.2, the container of TS 102 366
/// Annex H).
fn evolution_frame(payload: &[u8], offset: Option<u64>) -> Vec<u8> {
    let mut w = BitWriter::new();
    w.put(2, 0);
    w.put(3, 0);
    w.put(5, 11);
    w.put_bool(offset.is_some());
    if let Some(offset) = offset {
        put_variable_bits(&mut w, 11, 2, offset).expect("the offset writes");
    }
    for _ in 0..3 {
        w.put_bool(false);
    }
    w.put_bool(true);
    put_variable_bits(&mut w, 8, 16, payload.len() as u64).expect("the size writes");
    w.put_bytes(payload);
    w.put(5, 0);
    w.put(2, 1);
    w.put(2, 0);
    w.put(8, 0);
    w.align(8);
    w.into_bytes()
}

#[test]
fn truehd_object_outputs_place_events_at_the_stream_rate() {
    let dir = temp("stream-rate");
    for (rate, step, first, ramp) in [(48_000, 40, 56, 71), (96_000, 80, 104, 142)] {
        let audio = with_objects_at(rate, 4, 1, PART)
            .stream()
            .expect("it writes");
        let source = with_payloads_of(&units(&audio), |_| None, Kind::Timed).concat();
        for metadata_only in [false, true] {
            let name = format!("{rate}-{metadata_only}");
            let opts = Options {
                all_events: true,
                metadata_only,
                ..Options::default()
            };
            let (said, code) = write(&dir, &name, &source, &opts, false);
            assert_eq!(code, 0, "{said}");
            let metadata =
                std::fs::read_to_string(dir.join(format!("{name}.atmos.metadata"))).unwrap();
            assert!(metadata.contains(&format!("    rampLength: {ramp}\n")));
            for sample in [first, first + step, first + 2 * step] {
                assert!(metadata.contains(&format!("    samplePos: {sample}\n")));
            }
        }
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A set without audio is the set with audio without it: it drops and counts
/// the events at and after the end of the stream, whether or not one that
/// came long before the end is held in front of them.
#[test]
fn metadata_only_drops_the_events_past_the_end_of_the_stream() {
    for far in [false, true] {
        check_the_end(far);
    }
}

fn check_the_end(far: bool) {
    let dir = temp(&format!("past-the-end-{far}"));
    let audio = with_objects(4, 1, PART).stream().expect("it writes");
    let source = with_payloads_of(&units(&audio), |_| None, Kind::Ending { far }).concat();
    let sets = [false, true].map(|metadata_only| {
        let name = format!("set-{metadata_only}");
        let opts = Options {
            all_events: true,
            metadata_only,
            ..Options::default()
        };
        let (said, _) = write(&dir, &name, &source, &opts, false);
        assert!(
            said.contains(&format!("{} frames x ", PART * SPA)),
            "{said}"
        );
        let dropped = said
            .lines()
            .find(|l| l.contains("at or after the programme end"));
        let dropped = dropped.expect("the events past the end are counted");
        let metadata = std::fs::read_to_string(dir.join(format!("{name}.atmos.metadata"))).unwrap();
        (metadata, String::from(dropped))
    });
    assert!(sets[0] == sets[1], "{sets:?}");
    let [(metadata, dropped), _] = sets;
    // the last unit takes effect past the end, and the third where `far`
    let end = (PART * SPA) as u64;
    let first_object = |text: &str| {
        text.split("  - ID: ")
            .filter_map(|e| e.strip_prefix("10\n    samplePos: "))
            .map(|e| e.lines().next().unwrap().parse::<u64>().unwrap())
            .collect::<Vec<_>>()
    };
    let expected: Vec<u64> = (0..PART as u64)
        .filter(|k| !far || *k != 2)
        .map(|k| k * SPA as u64 + 50)
        .filter(|at| *at < end)
        .collect();
    assert_eq!(first_object(&metadata), expected);
    // twelve elements a unit
    let (count, first) = if far { (24, 100_129) } else { (12, 1290) };
    assert!(
        dropped.contains(&format!("{count} events"))
            && dropped.contains(&format!("element 10 at {first}")),
        "{dropped}"
    );
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn truehd_trim_uses_the_render_grid_and_adm_keeps_the_pcm_clock() {
    let dir = temp("trim-clock");
    let audio = with_objects_at(96_000, 4, 1, PART)
        .stream()
        .expect("it writes");
    let audio = units(&audio);
    let trim = with_payloads_of(&audio, |_| None, Kind::Trim).concat();
    let plain = with_payloads_of(&audio, |_| None, Kind::Timed).concat();
    let pcm_sample = 4 * 80 + 6 + 2 * 17;

    let report = dir.join("adm.json");
    let opts = Options {
        adm: true,
        allow_non_profile_rate: true,
        loss_report: Some(report.clone()),
        ..Options::default()
    };
    let (said, code) = write(&dir, "adm", &trim, &opts, false);
    assert_eq!(code, 4, "{said}");
    let ledger: serde_json::Value = serde_json::from_slice(&read(&report)).unwrap();
    let config = ledger["losses"]
        .as_array()
        .unwrap()
        .iter()
        .find(|loss| loss["kind"] == "trim-config-dropped")
        .expect("ADM counts the trim configuration as dropped");
    assert_eq!(config["count"], 1);
    assert_eq!(config["examples"][0]["sample"], pcm_sample);

    let mut opts = Options {
        render: Some(RenderTo::speakers(
            layout_named("5.1").unwrap(),
            PcmForm::of(Container::Pcm),
        )),
        ..Options::default()
    };
    assert_eq!(opts.render.as_ref().unwrap().timing, RenderTiming::Player);
    for (timing, trim_start) in [
        (RenderTiming::Stream, pcm_sample),
        (RenderTiming::Player, 4 * 80 + 32),
    ] {
        opts.render.as_mut().unwrap().timing = timing;
        for (name, input) in [("plain.pcm", &plain), ("trim.pcm", &trim)] {
            let (said, code) = write(&dir, name, input, &opts, false);
            assert_eq!(code, 0, "{said}");
        }
        let plain = read(&dir.join("plain.pcm"));
        let trim = read(&dir.join("trim.pcm"));
        assert_eq!(plain.len(), trim.len());
        let plain_frames = plain.as_chunks::<{ 6 * 4 }>().0;
        if timing == RenderTiming::Stream {
            let onset = plain_frames.iter().position(|frame| *frame != [0; 6 * 4]);
            assert_eq!(onset, Some(105));
        }
        let first = plain_frames
            .iter()
            .zip(trim.as_chunks::<{ 6 * 4 }>().0)
            .position(|(a, b)| a != b)
            .expect("the payload trim changes the render");
        // The first sample of the gain ramp still has the previous gains.
        assert_eq!(first, trim_start + 1, "{timing:?}");
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn player_render_delays_later_blocks_of_a_decoded_payload() {
    let dir = temp("later-block");
    let audio = with_objects(4, 1, PART).stream().expect("it writes");
    let source = with_payloads_of(&units(&audio), |_| None, Kind::Later).concat();
    let mut to = RenderTo::speakers(layout_named("2.0").unwrap(), PcmForm::of(Container::Pcm));
    to.timing = RenderTiming::Player;
    let opts = Options {
        render: Some(to),
        ..Options::default()
    };
    let (said, code) = write(&dir, "later.pcm", &source, &opts, false);
    assert_eq!(code, 0, "{said}");
    let pcm = read(&dir.join("later.pcm"));
    let (frames, _) = pcm.as_chunks::<8>();
    let first_right = frames
        .iter()
        .position(|frame| f32::from_le_bytes(frame[4..].try_into().unwrap()) != 0.0);
    assert_eq!(first_right, Some(64));
    std::fs::remove_dir_all(&dir).unwrap();
}

/// The extra data that carries `frame` (TrueHD description section 4.8):
/// the header word, the frame's length word and the frame, zero padding to
/// a whole word, and the parity byte. The check nibble and the parity are
/// left for the repair.
fn extra_data(frame: &[u8]) -> Vec<u8> {
    let mut body = Vec::with_capacity(frame.len() + 4);
    body.extend_from_slice(&(frame.len() as u16).to_be_bytes());
    body.extend_from_slice(frame);
    if (body.len() + 1) % 2 == 1 {
        body.push(0);
    }
    body.push(0);
    let mut extra = ((body.len() / 2) as u16).to_be_bytes().to_vec();
    extra.extend_from_slice(&body);
    extra
}

/// `units` with the Evolution flag set in every major sync and, in every
/// unit, an Evolution frame of one payload of the objects the major sync in
/// force declares, or of `objects(k)` where that gives a count for unit
/// `k`; every checksum written again.
fn with_payloads(units: &[Vec<u8>], objects: impl Fn(usize) -> Option<usize>) -> Vec<Vec<u8>> {
    with_payloads_of(units, objects, Kind::Plain)
}

/// [`with_payloads`], each payload as `kind` says ([`payload_of`]).
fn with_payloads_of(
    units: &[Vec<u8>],
    objects: impl Fn(usize) -> Option<usize>,
    kind: Kind,
) -> Vec<Vec<u8>> {
    let mut declared = 0;
    let carried: Vec<Vec<u8>> = units
        .iter()
        .enumerate()
        .map(|(k, unit)| {
            let mut unit = unit.clone();
            if sync_of(&unit).is_some() {
                declared = declared_objects(&unit);
                let flags = u16::from_be_bytes([unit[FLAGS_BYTE], unit[FLAGS_BYTE + 1]]);
                unit[FLAGS_BYTE..FLAGS_BYTE + 2]
                    .copy_from_slice(&(flags | EVOLUTION).to_be_bytes());
            }
            if matches!(kind, Kind::Later) && k != 0 {
                return unit;
            }
            let n = objects(k).unwrap_or(declared);
            let kind = if matches!(kind, Kind::Trim) && k < 4 {
                Kind::Timed
            } else {
                kind
            };
            let offset = match kind {
                Kind::Timed | Kind::Trim => Some(7),
                // 49 samples are the payload's own
                Kind::Ending { far: true } if k == 2 => Some(100_000),
                Kind::Ending { .. } => Some(1),
                _ => None,
            };
            unit.extend_from_slice(&extra_data(&evolution_frame(&payload_of(n, kind), offset)));
            let words = (unit.len() / 2) as u16;
            assert!(words < 0x1000, "unit {k} is too long");
            let head = u16::from_be_bytes([unit[0], unit[1]]) & 0xF000;
            unit[..2].copy_from_slice(&(head | words).to_be_bytes());
            unit
        })
        .collect();
    let mut bytes = carried.concat();
    let (_, count) = oadec_truehd::repair_stream(&mut bytes);
    assert_eq!(count, carried.len(), "every unit repaired");
    let mut out = Vec::with_capacity(carried.len());
    let mut at = 0;
    for unit in &carried {
        out.push(bytes[at..at + unit.len()].to_vec());
        at += unit.len();
    }
    out
}

/// Twelve channels in the object presentation for `first` units, then ten
/// for `second`, each part a stream of its own and with payloads where
/// asked; one configuration, and the 16-channel presentation otherwise.
fn twelve_then_ten(
    first: usize,
    second: usize,
    payloads_first: bool,
) -> (Vec<Vec<u8>>, Vec<Vec<u8>>) {
    let twelve = units(&with_objects(4, 1, first).stream().expect("it writes"));
    let ten = units(&with_objects(2, 101, second).stream().expect("it writes"));
    let (a, b) = (sync_of(&twelve[0]).unwrap(), sync_of(&ten[0]).unwrap());
    let (a, b) = (
        StreamConfig::from_major_sync(&a).unwrap(),
        StreamConfig::from_major_sync(&b).unwrap(),
    );
    assert_eq!(a.incompatible_with(&b), None, "one configuration");
    assert_ne!(declared_objects(&twelve[0]), declared_objects(&ten[0]));
    let twelve = if payloads_first {
        with_payloads(&twelve, |_| None)
    } else {
        twelve
    };
    (twelve, with_payloads(&ten, |_| None))
}

fn temp(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("oadec-object-split-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// What `damf::write` of `bytes` (read once where `once`) to `dir/name`
/// says and returns, and the exit code of its verdict.
fn write(dir: &Path, name: &str, bytes: &[u8], opts: &Options, once: bool) -> (String, u8) {
    let source = if once {
        Source::once(name, std::io::Cursor::new(bytes.to_vec())).unwrap()
    } else {
        let path = dir.join(format!("{name}.thd"));
        std::fs::write(&path, bytes).unwrap();
        Source::file(&path)
    };
    let mut said = Vec::new();
    let written = damf::write(&source, &dir.join(name), opts, &mut said).expect("written");
    written.print_summary(&mut said).unwrap();
    written.write_loss_report().unwrap();
    let code = written
        .findings()
        .unwrap()
        .report(&mut said)
        .unwrap()
        .exit_code();
    (String::from_utf8(said).unwrap(), code)
}

fn read(path: &Path) -> Vec<u8> {
    std::fs::read(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

/// The `.atmos` file of a set with the name of the set taken out: the
/// header names the set's own files.
fn header(dir: &Path, name: &str) -> String {
    String::from_utf8(read(&dir.join(format!("{name}.atmos"))))
        .unwrap()
        .replace(&format!("{name}.atmos"), "NAME.atmos")
}

/// The files of DAMF set `name` but its header, which names them.
fn set_bytes(dir: &Path, name: &str) -> (Vec<u8>, Vec<u8>) {
    (
        read(&dir.join(format!("{name}.atmos.audio"))),
        read(&dir.join(format!("{name}.atmos.metadata"))),
    )
}

/// Under split, each programme is a set of its own: the set that part of
/// the stream alone makes, its events from its own start, and its own loss
/// report; over a file and over a stream read once alike. The change
/// followed is no fault.
#[test]
fn each_programme_is_a_set_of_its_own() {
    let dir = temp("sets");
    let (twelve, ten) = twelve_then_ten(PART, PART, true);
    let both = [twelve.concat(), ten.concat()].concat();
    let plain = Options::default();
    let (_, code) = write(&dir, "a", &twelve.concat(), &plain, false);
    assert_eq!(code, 0);
    let (_, code) = write(&dir, "b", &ten.concat(), &plain, false);
    assert_eq!(code, 0);
    let split = Options {
        split: true,
        loss_report: Some(dir.join("losses.json")),
        ..Options::default()
    };
    for once in [false, true] {
        let name = if once { "once" } else { "file" };
        let (said, code) = write(&dir, name, &both, &split, once);
        assert_eq!(code, 0, "{name}: {said}");
        assert!(
            said.contains(&format!(
                "split at access unit {PART} (byte {}): the configuration or the channels",
                twelve.concat().len()
            )),
            "{name}: {said}"
        );
        assert_eq!(
            set_bytes(&dir, name),
            set_bytes(&dir, "a"),
            "{name}: the first set"
        );
        assert_eq!(header(&dir, name), header(&dir, "a"), "{name}");
        let second = format!("{name}.002");
        assert_eq!(
            set_bytes(&dir, &second),
            set_bytes(&dir, "b"),
            "{name}: the second set"
        );
        assert_eq!(header(&dir, &second), header(&dir, "b"), "{name}");
        assert!(!dir.join(format!("{name}.003.atmos")).exists());
        assert!(dir.join("losses.json").exists() && dir.join("losses.002.json").exists());
        assert!(!dir.join("losses.003.json").exists());
        std::fs::remove_file(dir.join("losses.002.json")).unwrap();
    }
    // ADM: a file of each set, as each part alone writes it
    let adm = Options {
        adm: true,
        ..Options::default()
    };
    write(&dir, "adm-a", &twelve.concat(), &adm, false);
    write(&dir, "adm-b", &ten.concat(), &adm, false);
    let (said, code) = write(&dir, "adm", &both, &Options { split: true, ..adm }, false);
    assert_eq!(code, 0, "{said}");
    let wav = |n: &str| read(&dir.join(format!("{n}.wav")));
    assert!(wav("adm") == wav("adm-a"), "the first file");
    assert!(wav("adm.002") == wav("adm-b"), "the second file");
    assert!(!dir.join("adm.003.wav").exists());
    std::fs::remove_dir_all(&dir).ok();
}

/// The loss report of each set is the one its part alone writes: its own
/// counts, its samples counted from the start of the set. Each part has
/// additional table data in its first object, which an object output drops
/// and counts where it first comes: the first part from its start, the
/// second from its middle on.
#[test]
fn each_set_has_the_loss_report_of_its_part() {
    let dir = temp("losses");
    let twelve = units(&with_objects(4, 1, PART).stream().expect("it writes"));
    let ten = units(&with_objects(2, 101, PART).stream().expect("it writes"));
    let twelve = with_payloads_of(&twelve, |_| None, Kind::Table).concat();
    let (plain, table) = ten.split_at(PART / 2);
    let ten = [
        with_payloads_of(plain, |_| None, Kind::Plain).concat(),
        with_payloads_of(table, |_| None, Kind::Table).concat(),
    ]
    .concat();
    let report = |name: &str| Options {
        loss_report: Some(dir.join(format!("{name}.json"))),
        ..Options::default()
    };
    write(&dir, "a", &twelve, &report("a"), false);
    write(&dir, "b", &ten, &report("b"), false);
    let alone = |name: &str| read(&dir.join(format!("{name}.json")));
    for name in ["a", "b"] {
        assert!(
            String::from_utf8(alone(name))
                .unwrap()
                .contains("additional-table-data-dropped"),
            "{name}: a part has a loss to count"
        );
    }
    // The second part loses from its middle on, the first from its start,
    // so a set given the other's report is told apart from its own.
    assert!(alone("a") != alone("b"), "the parts lose differently");
    let both = [twelve, ten].concat();
    for once in [false, true] {
        let name = if once { "once" } else { "file" };
        let split = Options {
            split: true,
            ..report(name)
        };
        let (said, _) = write(&dir, name, &both, &split, once);
        assert!(alone(name) == alone("a"), "{name}: the first set's\n{said}");
        assert!(
            alone(&format!("{name}.002")) == alone("b"),
            "{name}: the second set's\n{said}"
        );
        assert!(!dir.join(format!("{name}.003.json")).exists(), "{name}");
    }
    std::fs::remove_dir_all(&dir).ok();
}

/// A set after the first whose first payload moves an element to another
/// column refuses the stream, as the first set's does: nothing is left
/// written, the sets before it taken away too (exit 2).
#[test]
fn a_later_set_that_moves_an_element_takes_the_sets_before_it_away() {
    let dir = temp("discard");
    let twelve = units(&with_objects(4, 1, PART).stream().expect("it writes"));
    let ten = units(&with_objects(2, 101, PART).stream().expect("it writes"));
    let both = [
        with_payloads(&twelve, |_| None).concat(),
        with_payloads_of(&ten, |_| None, Kind::Lfe).concat(),
    ]
    .concat();
    let split = Options {
        split: true,
        ..Options::default()
    };
    for once in [false, true] {
        let name = if once { "once" } else { "file" };
        let source = if once {
            Source::once(name, std::io::Cursor::new(both.clone())).unwrap()
        } else {
            let path = dir.join(format!("{name}.thd"));
            std::fs::write(&path, &both).unwrap();
            Source::file(&path)
        };
        let e = damf::write(&source, &dir.join(name), &split, &mut Vec::new())
            .err()
            .unwrap_or_else(|| panic!("{name}: refused"));
        assert!(format!("{e:#}").contains("in column 0"), "{name}: {e:#}");
        let left: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .filter(|f| f.starts_with(&format!("{name}.")) && !f.ends_with(".thd"))
            .collect();
        assert!(left.is_empty(), "{name}: {left:?}");
    }
    std::fs::remove_dir_all(&dir).ok();
}

/// A later set whose file cannot be made, its name being a directory, fails
/// the write (docs/output.md, *When writing fails*): the error names the
/// file, and the set before it goes too, over a file and over a stream read
/// once, DAMF and ADM alike. The directory stands as it was.
#[test]
fn a_later_set_that_cannot_be_made_takes_the_sets_before_it_back() {
    let dir = temp("unmade");
    let (twelve, ten) = twelve_then_ten(PART, PART, true);
    let both = [twelve.concat(), ten.concat()].concat();
    for adm in [false, true] {
        for once in [false, true] {
            let name = format!(
                "{}-{}",
                if adm { "adm" } else { "damf" },
                if once { "once" } else { "file" }
            );
            let opts = Options {
                split: true,
                adm,
                ..Options::default()
            };
            // the run makes both sets where nothing stands in the way
            let (said, code) = write(&dir, &format!("{name}-free"), &both, &opts, once);
            assert_eq!(code, 0, "{name}: {said}");
            let free = format!("{name}-free.002.{}", if adm { "wav" } else { "atmos" });
            assert!(dir.join(free).is_file(), "{name}");
            let wall = format!("{name}.002.{}", if adm { "wav" } else { "atmos" });
            std::fs::create_dir_all(dir.join(&wall).join("inside")).unwrap();
            let source = if once {
                Source::once(&name, std::io::Cursor::new(both.clone())).unwrap()
            } else {
                let path = dir.join(format!("{name}.thd"));
                std::fs::write(&path, &both).unwrap();
                Source::file(&path)
            };
            let e = damf::write(&source, &dir.join(&name), &opts, &mut Vec::new())
                .err()
                .unwrap_or_else(|| panic!("{name}: the write fails"));
            let said = format!("{e:#}");
            assert!(
                said.contains(&dir.join(&wall).display().to_string()),
                "{name}: {said}"
            );
            let left: Vec<String> = std::fs::read_dir(&dir)
                .unwrap()
                .map(|e| e.unwrap().file_name().into_string().unwrap())
                .filter(|f| f.starts_with(&format!("{name}.")) && !f.ends_with(".thd"))
                .collect();
            assert_eq!(left, std::slice::from_ref(&wall), "{name}");
            assert!(dir.join(&wall).join("inside").is_dir(), "{name}");
        }
    }
    std::fs::remove_dir_all(&dir).ok();
}

/// Without split the output ends at the change, as it always did: one set,
/// the first part's, partial, and the change is a fault (exit 7).
#[test]
fn without_split_the_output_ends_at_the_change() {
    let dir = temp("stop");
    let (twelve, ten) = twelve_then_ten(PART, PART, true);
    let both = [twelve.concat(), ten.concat()].concat();
    write(&dir, "a", &twelve.concat(), &Options::default(), false);
    let (said, code) = write(&dir, "both", &both, &Options::default(), false);
    assert_eq!(code, 7, "{said}");
    assert!(
        said.contains(&format!("stopped at access unit {PART}")),
        "{said}"
    );
    assert!(!said.contains("split at"), "{said}");
    assert_eq!(set_bytes(&dir, "both.partial"), set_bytes(&dir, "a"));
    assert_eq!(header(&dir, "both.partial"), header(&dir, "a"));
    assert!(!dir.join("both.atmos").exists());
    assert!(!dir.join("both.002.partial.atmos").exists());
    std::fs::remove_dir_all(&dir).ok();
}

/// The first whole payload is looked for past the first second by parsing
/// alone, and the look ends where the decode does: at the change of the
/// presentation's channels under one configuration (round 11; before, it
/// read on and took a payload of the part after the change, which the
/// output never reaches). Under split, the second set's pass ahead finds
/// that payload for the second set.
#[test]
fn the_look_for_a_whole_payload_ends_at_a_change_of_the_channels() {
    let dir = temp("ahead");
    // more than the second the pass decodes, and no payload in it
    let (twelve, ten) = twelve_then_ten(1250, PART, false);
    let both = [twelve.concat(), ten.concat()].concat();
    let warp = Options {
        warp: Some(Warp::Stream),
        ..Options::default()
    };
    let (said, _) = write(&dir, "stop", &both, &warp, false);
    assert!(
        said.contains("no Object Audio Metadata payload of this stream fits its declared size"),
        "{said}"
    );
    let (said, code) = write(
        &dir,
        "split",
        &both,
        &Options {
            split: true,
            ..warp
        },
        false,
    );
    assert_eq!(code, 0, "{said}");
    let lines: Vec<&str> = said.lines().filter(|l| l.contains("--warp-mode")).collect();
    assert_eq!(lines.len(), 2, "{said}");
    assert!(lines[0].starts_with("note: ") && lines[0].contains("fits its declared size"));
    assert!(
        lines[1].starts_with("set split.002: note: ") && lines[1].contains("declares no warp mode"),
        "{said}"
    );
    std::fs::remove_dir_all(&dir).ok();
}

/// Review R2: a change to a presentation the decode has, whose major sync
/// declares a programme no set can be laid out by (its `16ch_channel_count`
/// says one channel more than its objects come to), ends the output at the
/// change under split as it does without: the first set as the first part
/// alone writes it, a note that says why, no set after it and no split said,
/// a summary of what was written (not of the unit decoded at the change, as
/// the decode without split says), and exit 7, over a file and over a stream read once.
#[test]
fn a_change_to_a_programme_no_set_can_be_laid_out_by_ends_the_output() {
    let dir = temp("unreadable");
    let twelve = units(&with_objects(4, 1, PART).stream().expect("it writes"));
    let mut made = with_objects(2, 101, PART);
    let sixteen = made.layout.sixteen.as_mut().unwrap();
    sixteen.channel_count = Some(sixteen.dynamic_object_count + 1);
    let ten = units(&made.stream().expect("it writes"));
    let twelve = with_payloads(&twelve, |_| None);
    let both = [twelve.concat(), with_payloads(&ten, |_| None).concat()].concat();
    write(&dir, "a", &twelve.concat(), &Options::default(), false);
    // without split the decode stops at the change: what it says it wrote
    let (whole, code) = write(&dir, "whole", &both, &Options::default(), false);
    assert_eq!(code, 7, "{whole}");
    let line = |said: &str, head: &str| {
        said.lines()
            .find(|l| l.starts_with(head))
            .unwrap_or_else(|| panic!("no {head:?} in\n{said}"))
            .to_owned()
    };
    let samples = |said: &str| {
        let stop = line(said, "stopped at access unit");
        let n = stop.rsplit("; ").next().unwrap();
        n.trim_end_matches(" samples written").to_owned()
    };
    assert_eq!(samples(&whole), (PART * SPA).to_string(), "{whole}");
    let split = Options {
        split: true,
        ..Options::default()
    };
    for once in [false, true] {
        let name = if once { "once" } else { "file" };
        let (said, code) = write(&dir, name, &both, &split, once);
        assert_eq!(code, 7, "{name}: {said}");
        // the summary says what was written, as the decode without split
        // does: not the unit after it, which is decoded and not written
        assert_eq!(samples(&said), samples(&whole), "{name}: {said}");
        for head in ["decoded ", "channels: "] {
            assert_eq!(line(&said, head), line(&whole, head), "{name}: {said}");
        }
        assert!(
            said.contains(&format!("note: access unit {PART}: the 16-channel presentation declares 11 channels (16ch_channel_count)"))
                && said.contains("; the output ends at the change"),
            "{name}: {said}"
        );
        assert!(
            said.contains(&format!("stopped at access unit {PART}")),
            "{name}: {said}"
        );
        assert!(!said.contains("split at"), "{name}: {said}");
        assert_eq!(
            set_bytes(&dir, &format!("{name}.partial")),
            set_bytes(&dir, "a"),
            "{name}"
        );
        assert!(
            !dir.join(format!("{name}.002.partial.atmos")).exists(),
            "{name}"
        );
    }
    std::fs::remove_dir_all(&dir).ok();
}

/// The look for a whole payload past the first second ends at a change of
/// the configuration as well, where the channels of the presentation stay
/// as they were: here the sampling frequency alone changes, 48 to 44.1 kHz.
/// The payload after it is not this output's.
#[test]
fn the_look_for_a_whole_payload_ends_at_a_change_of_the_configuration() {
    let dir = temp("rate");
    let first = units(&with_objects(4, 1, 1250).stream().expect("it writes"));
    let second = units(
        &with_objects_at(44_100, 4, 101, PART)
            .stream()
            .expect("it writes"),
    );
    let (a, b) = (sync_of(&first[0]).unwrap(), sync_of(&second[0]).unwrap());
    let (a, b) = (
        StreamConfig::from_major_sync(&a).unwrap(),
        StreamConfig::from_major_sync(&b).unwrap(),
    );
    assert_eq!(a.incompatible_with(&b), Some("the sampling frequency"));
    assert_eq!(declared_objects(&first[0]), declared_objects(&second[0]));
    let both = [first.concat(), with_payloads(&second, |_| None).concat()].concat();
    let warp = Options {
        warp: Some(Warp::Stream),
        ..Options::default()
    };
    let (said, _) = write(&dir, "rate", &both, &warp, false);
    assert!(
        said.contains("no Object Audio Metadata payload of this stream fits its declared size"),
        "{said}"
    );
    std::fs::remove_dir_all(&dir).ok();
}
