//! The example `object_render`, which has the public API alone, against the
//! render of the engine: what the reader tells is enough to place every
//! column, update and sample. The bounds were set before the example was
//! written.

use std::io::Write;

use oadec_emdf::oamd::Element;
use oadec_engine::{
    output::{Container, PcmForm},
    render::{RenderTiming, RenderTo},
};
use oadec_render::layout;
use oadec_synth::{
    oamd::{
        BasicInfo, Bed, Coords, GainCode, MixedProgram, Position, PriorityCode, Program, RawBits,
        RenderInfo, SizedBlock, TrimConfig, TrimElement, TrimValues,
    },
    signal::noise,
};

use super::{object_render::Speakers, *};

/// The loudspeakers of 7.1.4.
const SPEAKERS: usize = 12;
/// The largest difference of a sample, of full scale.
const PEAK: f64 = 1.0 / (1 << 20) as f64;
/// The largest RMS of the differences of a loudspeaker, of full scale.
const RMS: f64 = 1.0 / (1 << 23) as f64;

/// An update of a 5.1 bed and `objects` objects: two blocks, in which all of
/// them move, change their gain or fall silent, with another trim and another
/// distribution of the bed from time to time. Every fifth says again what the
/// one before said.
fn update(step: usize, objects: usize) -> Vec<u8> {
    update_spec(step, objects).write().unwrap()
}

fn update_spec(step: usize, objects: usize) -> Payload {
    let k = if step % 5 == 4 { step - 1 } else { step };
    let basic = |column: usize| BasicInfo {
        gain: Some(match (k + column) % 4 {
            0 => GainCode::ZeroDb,
            _ => GainCode::Bits(((k * 7 + column * 5) % 40) as u8),
        }),
        priority: Some(PriorityCode::Default),
    };
    let object = |object: usize, block: usize| {
        let turn = 2 * k + block;
        let coords = Coords::Absolute {
            x: ((turn * 13 + object * 17) % 63) as u8,
            y: ((turn * 29 + object * 11) % 63) as u8,
            z_positive: true,
            z: ((turn * 5 + object * 3) % 16) as u8,
        };
        let position = Some(Position {
            coords,
            distance: None,
        });
        InfoBlock::full(
            basic(object + block),
            RenderInfo {
                position,
                ..RenderInfo::CENTRE
            },
        )
    };
    let mut columns: Vec<_> = (0..6)
        .map(|column| vec![InfoBlock::bed(basic(column)), InfoBlock::bed(basic(k))])
        .collect();
    columns.extend((0..objects).map(|o| {
        if (k + o) % 7 == 3 {
            vec![InfoBlock::inactive(); 2]
        } else {
            vec![object(o, 0), object(o, 1)]
        }
    }));
    let ramp = |of: usize| Ramp::Bits([1000, 37, 300, 2047][of % 4]);
    let blocks = [(0, ramp(k)), (3, ramp(k / 2))]
        .map(|(offset_factor, ramp)| BlockTiming {
            offset_factor,
            ramp,
        })
        .to_vec();
    let trim = TrimElement {
        warp_mode: 1,
        reserved: 0,
        global_trim_mode: (k % 3) as u8,
        configs: if k % 3 == 2 {
            let values = TrimValues {
                surround: Some(5),
                height: Some(7),
                ..TrimValues::default()
            };
            vec![TrimConfig::Custom(values); 9]
        } else {
            Vec::new()
        },
        disable_per_object: (k % 4 == 1).then(|| (0..6 + objects).map(|c| c % 2 == 0).collect()),
    };
    Payload {
        program: Program::Mixed(MixedProgram {
            content_description: 0b1010,
            bed_chan_distribute: k % 6 > 2,
            beds: vec![Bed::Standard(0b11_1100_0000)],
            isf_idx: 0,
            dynamic_objects: objects,
            reserved: SizedBlock {
                data: RawBits::default(),
                size: None,
            },
        }),
        elements: vec![
            ElementMd::new(ElementBody::Object(ObjectElement {
                timing: Timing {
                    sample_offset: SampleOffset::Bits((k % 32) as u8),
                    blocks,
                },
                reserved: None,
                objects: columns,
            })),
            ElementMd::new(ElementBody::Trim(trim)),
        ],
        ..Payload::dynamic(6 + objects)
    }
}

/// 128 access units of a 5.1 bed, its LFE silent, and four objects. The sound
/// begins in the third unit and the metadata in the fourth. Every fourth unit
/// has an update from there to the last, so that most ramps are broken off by
/// the next and the last ones by the end.
fn moving_truehd(rate: u32) -> Vec<u8> {
    truehd_with(rate, |unit| {
        let step = unit.checked_sub(3).filter(|unit| unit % 4 == 0);
        step.map(|unit| update(unit / 4, 4)).into_iter().collect()
    })
}

/// The sound of [`moving_truehd`] with other payloads.
fn truehd_with(rate: u32, payloads_of: impl Fn(usize) -> Vec<Vec<u8>>) -> Vec<u8> {
    let unit = rate as usize / 1200;
    let sixteen = Sixteen {
        channel_count: None,
        content_description: 0b101,
        lfe_only: false,
        assignment: 0b1111,
        isf: 0,
        dynamic_object_count: 3,
    };
    let pcm: Vec<_> = (0..10)
        .map(|column| {
            let mut samples = noise(128 * unit, 20, column + 1);
            let silent = if column == 3 { 128 } else { 2 };
            samples[..silent * unit].fill(0);
            samples
        })
        .collect();
    truehd_of(rate, sixteen, &pcm, payloads_of)
}

/// The JOC stream of the authored scene with the updates of a 5.1 bed and ten
/// objects, one to a group.
fn moving_joc() -> Vec<u8> {
    let bytes = fixture_of_other_objects();
    let joc = carrier::joc_payloads(&bytes);
    carrier::with_containers(&bytes, |group| {
        Some(carrier::emdf_container(&[
            (PAYLOAD_ID_OAMD, &update(group, 10)),
            (PAYLOAD_ID_JOC, joc[group].as_ref().unwrap()),
        ]))
    })
    .unwrap()
}

fn floats(bytes: &[u8]) -> Vec<f32> {
    let (samples, rest) = bytes.as_chunks::<4>();
    assert!(rest.is_empty());
    samples.iter().map(|s| f32::from_le_bytes(*s)).collect()
}

/// `oadec decode --render 7.1.4 --render-timing stream`.
fn reference(key: &str, bytes: &[u8]) -> Vec<f32> {
    let dir = std::env::temp_dir().join(format!("object-render-{key}-{}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    let mut to = RenderTo::speakers(layout("7.1.4").unwrap(), PcmForm::of(Container::Pcm));
    to.timing = RenderTiming::Stream;
    let options = ObjectOptions {
        render: Some(to),
        ..ObjectOptions::default()
    };
    let source = Source::memory(key, bytes.to_vec());
    let output = dir.join("out.pcm");
    decode_objects(&source, &output, &options, &mut io::sink()).unwrap();
    let samples = floats(&std::fs::read(&output).unwrap());
    std::fs::remove_dir_all(dir).unwrap();
    samples
}

/// Holds a render to the bounds: as many samples, each a number, none of a
/// loudspeaker the reference has silent, and the differences within
/// [`PEAK`] and [`RMS`].
fn judge(reference: &[f32], render: &[f32]) -> Result<(), String> {
    if render.len() != reference.len() {
        return Err(format!("{} for {}", render.len(), reference.len()));
    }
    for speaker in 0..SPEAKERS {
        let of = |all: &[f32]| -> Vec<f64> {
            let samples = all.iter().skip(speaker).step_by(SPEAKERS);
            samples.map(|&v| f64::from(v)).collect()
        };
        let (wanted, got) = (of(reference), of(render));
        if !got.iter().all(|v| v.is_finite()) {
            return Err(format!("loudspeaker {speaker}: not a number"));
        }
        if wanted.iter().all(|&v| v == 0.0) && got.iter().any(|&v| v != 0.0) {
            return Err(format!("loudspeaker {speaker}: sound for silence"));
        }
        let apart = wanted.iter().zip(&got).map(|(a, b)| (a - b).abs());
        let peak = apart.clone().fold(0.0, f64::max);
        let rms = (apart.map(|d| d * d).sum::<f64>() / got.len() as f64).sqrt();
        if peak > PEAK || rms > RMS {
            return Err(format!("loudspeaker {speaker}: peak {peak}, RMS {rms}"));
        }
    }
    Ok(())
}

/// What is told the renderer wrongly, to see that the bounds show it.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Wrong {
    Nothing,
    /// Every update a sample late.
    Late,
    /// A column and the one after it in each other's place.
    Swapped(usize),
    /// Every ramp twice as long.
    LongRamps,
}

/// The example behind a [`Capture`], which holds the events to their order.
struct Through<W> {
    seen: Capture,
    speakers: Speakers<W>,
    wrong: Wrong,
}

impl<W: Write> ObjectSink for Through<W> {
    fn on_event(&mut self, event: ObjectEvent<'_>) -> SinkResult {
        self.seen.on_event(event)?;
        if let (ObjectEvent::Metadata(update), Some(config)) = (&event, &self.seen.configuration) {
            // nothing it is about is rendered yet
            let delivered = self.seen.pcm.len() / config.columns.len();
            assert!(update.base_sample >= delivered as u64, "{update:?}");
        }
        match (self.wrong, event) {
            (Wrong::Swapped(column), ObjectEvent::Opened(config)) => {
                let mut config = config.clone();
                config.columns.swap(column, column + 1);
                self.speakers.on_event(ObjectEvent::Opened(&config))
            }
            (Wrong::Late, ObjectEvent::Metadata(mut update)) => {
                update.base_sample += 1;
                update.first_sample += 1;
                self.speakers.on_event(ObjectEvent::Metadata(update))
            }
            (Wrong::LongRamps, ObjectEvent::Metadata(mut update)) => {
                let mut payload = update.payload.clone();
                for md in &mut payload.elements {
                    if let Element::Object(object) = &mut md.element {
                        for block in &mut object.timing.blocks {
                            block.ramp_duration *= 2;
                        }
                    }
                }
                update.payload = &payload;
                self.speakers.on_event(ObjectEvent::Metadata(update))
            }
            _ => self.speakers.on_event(event),
        }
    }
}

/// What the example makes of `bytes`, read in pieces of `piece` bytes.
fn rendered(bytes: &[u8], piece: usize, wrong: Wrong) -> (ObjectEnd, Vec<f32>) {
    let mut out = Vec::new();
    let mut sink = Through {
        seen: Capture::default(),
        speakers: Speakers::new(&mut out),
        wrong,
    };
    let reader = Cut {
        bytes,
        chunks: &[piece],
        index: 0,
    };
    let end = decode_object_reader(reader, &ObjectStreamOptions::default(), &mut sink).unwrap();
    sink.seen.ended_as_told(&end);
    (end, floats(&out))
}

/// The bounds hold for a stream however it arrives, and do not for one of
/// which a thing is told wrongly.
fn examine(key: &str, bytes: &[u8]) -> Vec<f32> {
    let reference = reference(key, bytes);
    for piece in [1, 257, 65536] {
        let (end, render) = rendered(bytes, piece, Wrong::Nothing);
        let ObjectEnd::Complete(stats) = end else {
            panic!("{key}: {end:?}")
        };
        assert_eq!(stats.errors, 0);
        assert_eq!(stats.samples as usize * SPEAKERS, render.len());
        assert_eq!(judge(&reference, &render), Ok(()), "{key}, {piece}");
    }
    // the sixth and the seventh column sound in each of the streams, and are the
    // last of the bed and the first of the objects where there is a 5.1 bed
    for wrong in [
        Wrong::Late,
        Wrong::Swapped(0),
        Wrong::Swapped(5),
        Wrong::LongRamps,
    ] {
        let render = rendered(bytes, 65536, wrong).1;
        assert_eq!(render.len(), reference.len());
        assert!(judge(&reference, &render).is_err(), "{key}, {wrong:?}");
    }
    reference
}

/// The loudspeakers of `render` without a sound.
fn silent(render: &[f32]) -> Vec<usize> {
    let sounds = |speaker: &usize| {
        let mut samples = render.iter().skip(*speaker).step_by(SPEAKERS);
        samples.any(|&v| v != 0.0)
    };
    (0..SPEAKERS).filter(|s| !sounds(s)).collect()
}

fn examine_truehd(rate: u32) {
    let render = examine(&format!("truehd-{rate}"), &moving_truehd(rate));
    // the LFE has no sound, and nothing has before the first update
    assert_eq!(silent(&render), [3]);
    let first = render.iter().position(|&v| v != 0.0).unwrap() / SPEAKERS;
    let unit = rate as usize / 1200;
    assert!((3 * unit..4 * unit).contains(&first), "{first}");
}

#[test]
fn the_example_renders_truehd_as_the_engine_does() {
    examine_truehd(48_000);
}

#[test]
fn the_example_renders_truehd_at_96_khz_as_the_engine_does() {
    examine_truehd(96_000);
}

#[test]
fn the_example_renders_the_truehd_scene_as_the_engine_does() {
    let scene = carrier::fixture("../oadec-cli/tests/fixtures/authored-scene.mlp");
    examine("truehd-scene", &scene);
}

#[test]
fn the_example_renders_joc_as_the_engine_does() {
    let render = examine("joc", &moving_joc());
    assert_eq!(silent(&render), [3]);
}

#[test]
fn the_example_renders_the_joc_scene_as_the_engine_does() {
    examine("joc-scene", &fixture_of_other_objects());
}

/// Updates of an object there is no column of are passed over, and so is all
/// of a payload without updates, its trims too.
#[test]
fn the_example_passes_over_what_has_no_column_and_no_update() {
    let trims_alone = |step| {
        let mut payload = update_spec(step, 5);
        payload.elements.remove(0);
        payload.write().unwrap()
    };
    let bytes = truehd_with(48_000, |unit| match unit % 8 {
        3 => vec![update(unit / 8, 5)],
        5 => vec![trims_alone(unit / 8 + 1)],
        _ => Vec::new(),
    });
    let (end, render) = rendered(&bytes, 257, Wrong::Nothing);
    let ObjectEnd::Complete(stats) = end else {
        panic!("{end:?}")
    };
    assert_eq!((stats.payloads, stats.errors), (32, 16));
    assert_eq!(judge(&reference("passed-over", &bytes), &render), Ok(()));
}

/// `payload` with its last element declared longer than it is, as an encoder
/// does of the first of a segment: it parses, and is not whole.
fn not_whole(mut payload: Payload) -> Vec<u8> {
    let whole = payload.write().unwrap().len();
    // a size too large for what is read, and not past the payload
    let broken = [16, 24].into_iter().find_map(|size| {
        payload.elements.last_mut().unwrap().size = ElementSize::Bytes(size);
        let mut bytes = payload.write().ok()?;
        bytes.truncate(whole);
        let parsed = oadec_emdf::oamd::Oamd::parse(&bytes).ok()?;
        (!parsed.elements.last().unwrap().size_ok).then_some(bytes)
    });
    broken.expect("a payload that parses and is not whole")
}

/// A 5.1 bed and four objects, `first` in the first unit and an update of
/// them in every fourth after it.
fn with_first(first: Option<Vec<u8>>) -> Vec<u8> {
    truehd_with(48_000, |unit| match unit {
        0 => first.clone().into_iter().collect(),
        _ if unit % 4 == 0 => vec![update(unit / 4, 4)],
        _ => Vec::new(),
    })
}

/// A payload that is not whole is delivered, whatever it says of the columns.
/// First of a stream, one of other columns is left out and shuts out none of
/// those after it; one of the columns there are is rendered as the engine does.
#[test]
fn the_example_leaves_out_a_first_payload_of_other_columns() {
    let render = |bytes: &[u8]| {
        let (end, render) = rendered(bytes, 257, Wrong::Nothing);
        let ObjectEnd::Complete(stats) = end else {
            panic!("{end:?}")
        };
        assert_eq!(stats.errors, 0);
        render
    };
    let without = render(&with_first(None));
    assert_eq!(silent(&without), [3]);
    let other = with_first(Some(not_whole(payload_spec(10))));
    assert!(render(&other) == without);

    let fitting = with_first(Some(not_whole(update_spec(0, 4))));
    let fitting_render = render(&fitting);
    assert!(fitting_render != without);
    assert_eq!(
        judge(&reference("not-whole", &fitting), &fitting_render),
        Ok(())
    );
}

/// First payloads that are not whole and describe the columns there are but
/// for one object fewer or more, with trims and a distribution of the bed of
/// their own; and one that has no updates beside them.
fn broken_firsts() -> Vec<(&'static str, Vec<u8>)> {
    let mut bare = update_spec(5, 3);
    bare.elements.remove(0);
    vec![
        ("fewer", not_whole(update_spec(5, 3))),
        ("more", not_whole(update_spec(5, 5))),
        ("bare", bare.write().unwrap()),
    ]
}

/// What such a payload says of the programme holds for none after it: the
/// example renders the stream as if it were not there, and is told of it.
#[test]
fn the_example_is_not_held_to_a_broken_first_payload() {
    let of = |bytes: &[u8]| match rendered(bytes, 257, Wrong::Nothing) {
        (ObjectEnd::Complete(stats), render) => (stats.payloads, render),
        (end, _) => panic!("{end:?}"),
    };
    let (payloads, without) = of(&with_first(None));
    assert_eq!(silent(&without), [3]);
    for (name, first) in broken_firsts() {
        let (told, render) = of(&with_first(Some(first)));
        assert_eq!(told, payloads + 1, "{name}");
        assert!(render == without, "{name}");
    }
}

/// The files the engine writes of `bytes` and how many metadata payloads it
/// counts as errors.
fn written(key: &str, bytes: &[u8], options: &ObjectOptions) -> (Vec<Vec<u8>>, u64) {
    let dir = std::env::temp_dir().join(format!("object-first-{key}-{}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    let source = Source::memory(key, bytes.to_vec());
    let done = decode_objects(&source, &dir.join("out.pcm"), options, &mut io::sink()).unwrap();
    let mut paths: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    paths.sort();
    let files = paths.iter().map(|p| std::fs::read(p).unwrap()).collect();
    std::fs::remove_dir_all(dir).unwrap();
    let findings = done.findings().unwrap();
    let errors = findings.entries().iter().find_map(|line| {
        line.strip_suffix(" metadata payload errors")
            .map(|n| n.parse().unwrap())
    });
    (files, errors.unwrap_or(0))
}

/// The engine does as the example, in a render of either timing and in a
/// DAMF set, and counts the payload it can make nothing of, alone.
#[test]
fn the_engine_is_not_held_to_a_broken_first_payload() {
    let render = |timing| {
        let mut to = RenderTo::speakers(layout("7.1.4").unwrap(), PcmForm::of(Container::Pcm));
        to.timing = timing;
        ObjectOptions {
            render: Some(to),
            ..ObjectOptions::default()
        }
    };
    let outputs = [
        ("stream", render(RenderTiming::Stream)),
        ("player", render(RenderTiming::Player)),
        ("damf", ObjectOptions::default()),
    ];
    for (output, options) in outputs {
        let (without, errors) = written(output, &with_first(None), &options);
        assert_eq!(errors, 0);
        for (name, first) in broken_firsts() {
            let (files, errors) = written(output, &with_first(Some(first)), &options);
            assert_eq!(errors, 1, "{output}, {name}");
            assert!(files == without, "{output}, {name}");
        }
    }
}

/// A sound first payload says what the programme is, also with an object more
/// or fewer than the PCM has columns: those it shares with the PCM play.
#[test]
fn a_sound_first_payload_of_another_count_is_taken() {
    for objects in [3, 5] {
        let bytes = truehd_with(48_000, |unit| match unit % 4 {
            0 => vec![update(unit / 4, objects)],
            _ => Vec::new(),
        });
        let (_, render) = rendered(&bytes, 257, Wrong::Nothing);
        let quiet = silent(&render);
        assert_eq!(quiet, [3], "{objects}");
        let reference = reference(&format!("sound-{objects}"), &bytes);
        assert_eq!(judge(&reference, &render), Ok(()), "{objects}");
    }
}

/// Damage and a change are told, and what was delivered is rendered to the
/// last sample.
#[test]
fn the_example_renders_what_is_delivered_of_a_damaged_and_a_changing_stream() {
    let mut damaged = moving_joc();
    let groups = carrier::groups(&damaged).unwrap();
    let last = groups[20].last().unwrap();
    damaged[last.0 + last.1.frame_bytes - 1] ^= 1;
    let (end, render) = rendered(&damaged, 257, Wrong::Nothing);
    let ObjectEnd::Complete(stats) = end else {
        panic!("{end:?}")
    };
    assert!(stats.errors > 0);
    assert_eq!(stats.payloads as usize, groups.len() - 1);
    assert_eq!(stats.samples as usize * SPEAKERS, render.len());

    let first = moving_truehd(48_000);
    let changing = [&first[..], &moving_truehd(96_000)].concat();
    let (end, render) = rendered(&changing, 257, Wrong::Nothing);
    let ObjectEnd::Stopped { stats, change, .. } = end else {
        panic!("{end:?}")
    };
    assert_eq!((stats.samples, change.unit), (128 * 40, 128));
    assert_eq!(change.reason, ObjectStopReason::SampleRate);
    assert!(render == rendered(&first, 257, Wrong::Nothing).1);
}

/// A stream that begins with channels alone is refused, though the engine
/// plays it: the reader opens at objects only.
#[test]
fn the_example_refuses_a_stream_that_begins_with_channels_alone() {
    let channels = carrier::fixture("../oadec-eac3/tests/fixtures/eac3-51-hybrid-coupled.ec3");
    let bytes = [channels, fixture_of_other_objects()].concat();
    assert!(
        reference("channels-first", &bytes)
            .iter()
            .any(|&v| v != 0.0)
    );
    let mut out = Vec::new();
    let error = object_render::render(&bytes[..], &mut out).unwrap_err();
    assert!(
        matches!(error.downcast_ref(), Some(ObjectError::NoObjects)),
        "{error:?}"
    );
    assert!(out.is_empty());
}

/// An output that fails ends the render at once, with its own error.
#[test]
fn the_example_stops_where_its_output_fails() {
    struct Full(usize);
    impl Write for Full {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            assert!(self.0 > 0, "written to after it failed");
            self.0 -= 1;
            if self.0 == 0 {
                return Err(io::Error::other("the disk is full"));
            }
            Ok(bytes.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            assert!(self.0 > 0, "flushed after it failed");
            Err(io::Error::other("the disk is full"))
        }
    }
    for bytes in [moving_truehd(48_000), moving_joc()] {
        let error = object_render::render(&bytes[..], Full(1000)).unwrap_err();
        let Some(ObjectError::Sink(error)) = error.downcast_ref() else {
            panic!("{error:?}")
        };
        assert_eq!(error.to_string(), "the disk is full");
        // what a buffer could not write is known once it is flushed
        let error = object_render::render(&bytes[..], Full(usize::MAX)).unwrap_err();
        assert_eq!(error.to_string(), "the disk is full");
    }
}
