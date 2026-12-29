//! `--fill-missing` on an E-AC-3 stream: the frame groups the JOC sequence
//! counter shows are missing are silence in every output, and what comes
//! after them is where the sound stream has it. A place whose length the
//! counters beside it do not bear out is left as it is, and why is said.
//!
//! What is expected comes from the sound stream and from the list of the
//! groups that are left, never from the decode under test.

mod support;

use std::io;
use std::ops::Range;

use oadec_eac3::bsi::Bsi;
use oadec_eac3::repair::fix_crcs;
use oadec_eac3::{FrameHeader, OnCrcError};
use oadec_emdf::{PAYLOAD_ID_JOC, PAYLOAD_ID_OAMD};
use oadec_engine::api::{ObjectOptions, PcmBytes, PcmOptions, Source, decode_objects, decode_pcm};
use oadec_engine::integrity::{Missing, Verdict};
use oadec_engine::stream::{
    Every, EverySink, MemberEnd, PcmFrame, StreamEvent, StreamOptions, StreamSink, decode_reader,
    decode_reader_every,
};
use oadec_synth::oamd::{
    BlockTiming, ElementBody, ElementMd, InfoBlock, ObjectElement, Payload, Ramp, SampleOffset,
    Timing,
};
use support::bits::overwrite;
use support::carrier::{self, FIXTURE_512};
use support::joc_writer::{PayloadSpec, Quant, write_joc};

const SCENE: &str = "../oadec-cli/tests/fixtures/authored-scene.ec3";
const TONES_71: &str = "../oadec-eac3/tests/fixtures/eac3-71-tones.ec3";
const PLAIN: &str = "../oadec-eac3/tests/fixtures/eac3-20-48000.ec3";
/// Why a place is left.
const NOT_KNOWN: &str = "its length is not known";
const APART: &str = "frames of another programme or other bytes lie there";
const NOT_BORNE_OUT: &str = "no frame right after it bears the counter out";
const DAMAGED: &str = "a frame beside it fails its checksum or does not decode";
const ANOTHER: &str = "the programme changes beside it";
/// Samples in a frame group.
const GROUP: usize = 1536;
/// Samples a group shares with the one after it.
const OVERLAP: usize = 256;
/// Frame groups after a cut in which the output still holds something of
/// what was before it: the overlap of the core and the filter banks.
const SETTLED: usize = 1;

/// What a decode wrote and said.
struct Written {
    /// The bytes of the samples, and how many of them a sample frame has.
    pcm: Vec<u8>,
    width: usize,
    /// They are floats, and not of 24 bits.
    floats: bool,
    /// The DAMF events, each with its sample.
    events: Vec<(usize, String)>,
    missing: Vec<Missing>,
    verdict: Verdict,
}

impl Written {
    fn len(&self) -> usize {
        assert!(self.pcm.len().is_multiple_of(self.width));
        self.pcm.len() / self.width
    }

    fn groups(&self, groups: Range<usize>) -> &[u8] {
        &self.pcm[groups.start * GROUP * self.width..groups.end * GROUP * self.width]
    }

    /// The first sample of `other` that is another one here, as the group and
    /// the byte in it. A zero has no sign: which one a block of nothing gives
    /// is the transform's.
    fn differs(&self, other: &Self) -> Option<(usize, usize)> {
        assert_eq!((self.pcm.len(), self.width), (other.pcm.len(), other.width));
        let bytes = |pcm: &[u8]| -> Vec<u8> {
            let samples = pcm.as_chunks::<4>().0.iter();
            let unsigned = |s: &[u8; 4]| {
                if *s == (-0.0f32).to_le_bytes() {
                    [0; 4]
                } else {
                    *s
                }
            };
            samples.flat_map(unsigned).collect()
        };
        let at = if self.floats {
            let (one, two) = (bytes(&self.pcm), bytes(&other.pcm));
            one.iter().zip(&two).position(|(a, b)| a != b)
        } else {
            self.pcm.iter().zip(&other.pcm).position(|(a, b)| a != b)
        }?;
        let group = GROUP * self.width;
        Some((at / group, at % group))
    }
}

/// The byte each frame group of `stream` begins at, and its end.
fn bounds(stream: &[u8]) -> Vec<usize> {
    let starts = carrier::groups(stream).unwrap();
    let starts = starts.iter().map(|group| group[0].0);
    starts.chain([stream.len()]).collect()
}

/// The channels of the core, without the dither, whose sequence would run on
/// over a cut.
fn core(bytes: &[u8], fill_missing: bool, on_crc_error: Option<OnCrcError>) -> Written {
    let options = PcmOptions {
        fill_missing,
        on_crc_error,
        dither: false,
        ..PcmOptions::default()
    };
    let source = Source::memory("core", bytes.to_vec());
    let mut sink = PcmBytes::default();
    let decoded = decode_pcm(&source, &options, &mut sink, &mut io::sink()).unwrap();
    let findings = decoded.findings().unwrap();
    Written {
        pcm: sink.bytes,
        width: usize::from(sink.spec.unwrap().channels) * 4,
        floats: true,
        events: Vec::new(),
        missing: findings.missing().to_vec(),
        verdict: findings.verdict(),
    }
}

/// [`core`] of a decode that fills.
fn core_of(bytes: &[u8]) -> Written {
    core(bytes, true, None)
}

/// Takes what a decode of a stream as it arrives gives, which is nothing.
struct Unheard;

impl StreamSink for Unheard {
    fn event(&mut self, event: &StreamEvent) -> anyhow::Result<()> {
        panic!("{event:?}");
    }

    fn pcm(&mut self, _: PcmFrame<'_>) -> anyhow::Result<()> {
        panic!("samples of a decode that is refused");
    }
}

/// The DAMF set.
fn objects(bytes: &[u8], fill_missing: bool, tag: &str) -> Written {
    let dir = std::env::temp_dir().join(format!("fill-{tag}-{}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    let base = dir.join("set");
    let mut options = ObjectOptions {
        all_events: true,
        fill_missing,
        ..ObjectOptions::default()
    };
    options.core.dither = false;
    let source = Source::memory(tag, bytes.to_vec());
    let written = decode_objects(&source, &base, &options, &mut io::sink()).unwrap();
    let findings = written.findings().unwrap();
    let text = std::fs::read_to_string(base.with_extension("atmos.metadata")).unwrap();
    let audio = std::fs::read(base.with_extension("atmos.audio")).unwrap();
    std::fs::remove_dir_all(dir).unwrap();
    let mut chunks = std::collections::HashMap::new();
    let mut rest = &audio[8..];
    while let Some((head, after)) = rest.split_first_chunk::<12>() {
        let size = u64::from_be_bytes(*head[4..].as_array().unwrap()) as usize;
        chunks.insert(head[..4].to_vec(), &after[..size]);
        rest = &after[size..];
    }
    let columns = u32::from_be_bytes(*chunks[&b"desc"[..]][24..28].as_array().unwrap());
    let events = text
        .split("  - ID: ")
        .skip(1)
        .map(|event| {
            let (id, rest) = event.split_once("samplePos: ").unwrap();
            let (sample, rest) = rest.split_once('\n').unwrap();
            (sample.trim().parse().unwrap(), format!("{id}{rest}"))
        })
        .collect();
    Written {
        pcm: chunks[&b"data"[..]][4..].to_vec(),
        width: columns as usize * 3,
        floats: false,
        events,
        missing: findings.missing().to_vec(),
        verdict: findings.verdict(),
    }
}

/// A metadata payload of `objects` objects.
fn oamd(objects: usize) -> Vec<u8> {
    let mut payload = Payload::dynamic(objects);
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
            objects: vec![vec![InfoBlock::inactive()]; objects],
        })));
    payload.write().unwrap()
}

/// `sound` with the groups `gone` damaged, which a decode makes silence.
fn damaged(sound: &[u8], gone: &[Range<usize>]) -> Vec<u8> {
    let groups = carrier::groups(sound).unwrap();
    let mut bytes = sound.to_vec();
    for group in gone.iter().cloned().flatten() {
        for (at, header) in &groups[group] {
            // in the padding before the checksum
            bytes[at + header.frame_bytes - 3] ^= 1;
        }
    }
    bytes
}

/// `sound` without the groups `gone`.
fn without(sound: &[u8], gone: &[Range<usize>]) -> Vec<u8> {
    let at = bounds(sound);
    (0..at.len() - 1)
        .filter(|group| !gone.iter().any(|range| range.contains(group)))
        .flat_map(|group| &sound[at[group]..at[group + 1]])
        .copied()
        .collect()
}

#[test]
#[allow(
    clippy::single_range_in_vec_init,
    reason = "a list of the ranges taken out, often of one"
)]
fn what_follows_missing_groups_is_where_the_sound_stream_has_it() {
    let scene = carrier::fixture(SCENE);
    let fixture = carrier::fixture(FIXTURE_512);
    let cases: &[(&[u8], &[Range<usize>])] = &[
        (&scene, &[10..11]),
        (&scene, &[21..28]),
        // one group is enough before a place, and two between two places
        (&scene, &[1..4]),
        (&scene, &[10..12, 14..19, 40..41]),
        (&fixture, &[9..11]),
    ];
    for (n, &(sound, gone)) in cases.iter().enumerate() {
        let cut = without(sound, gone);
        let at = bounds(&cut);
        let mut before = 0;
        let places: Vec<_> = gone
            .iter()
            .map(|range| {
                let byte = at[range.start - before] as u64;
                before += range.len();
                (
                    byte,
                    (range.end * GROUP) as u64,
                    (range.len() * GROUP) as u64,
                )
            })
            .collect();
        for (kind, whole, left) in [
            ("core", core(sound, true, None), core(&cut, true, None)),
            (
                "objects",
                objects(sound, true, &format!("{n}-sound")),
                objects(&cut, true, &format!("{n}-cut")),
            ),
        ] {
            let label = format!("{kind}, {gone:?}");
            assert_eq!(
                (whole.verdict, whole.missing.len()),
                (Verdict::Clean, 0),
                "{label}"
            );
            assert_eq!(left.verdict, Verdict::Faulty, "{label}");
            assert_eq!(left.len(), whole.len(), "{label}");
            // every sample but those of the silence and of the group in
            // which the decoder settles after it
            let mut from = 0;
            for range in gone {
                // what the first group that is gone overlapped with is not
                // whole either
                let sound = from..range.start - 1;
                assert!(left.groups(sound.clone()) == whole.groups(sound), "{label}");
                // the filter banks of the objects are centred, so the first
                // group after the silence reaches into the last of it
                let reach = usize::from(kind == "objects" && range.len() > 1);
                let silence = range.start + SETTLED..range.end - reach;
                assert!(
                    left.groups(silence).iter().all(|&byte| byte == 0),
                    "{label}"
                );
                from = range.end + SETTLED;
            }
            let end = whole.len() / GROUP;
            assert!(left.groups(from..end) == whole.groups(from..end), "{label}");
            assert!(
                left.groups(from..end).iter().any(|&byte| byte != 0),
                "{label}"
            );

            // the metadata of the groups that are there, and no other
            let within = |sample: usize| {
                gone.iter().any(|range| {
                    (range.start * GROUP..(range.end + SETTLED) * GROUP).contains(&sample)
                })
            };
            let outside = |events: &[(usize, String)]| -> Vec<_> {
                events
                    .iter()
                    .filter(|event| !within(event.0))
                    .cloned()
                    .collect()
            };
            assert_eq!(outside(&left.events), outside(&whole.events), "{label}");
            let invented = left.events.iter().find(|event| {
                gone.iter()
                    .any(|range| (range.start * GROUP..range.end * GROUP).contains(&event.0))
            });
            assert_eq!(invented, None, "{label}");

            let told: Vec<_> = left
                .missing
                .iter()
                .map(|m| (m.byte_offset, m.sample.unwrap(), m.samples.unwrap()))
                .collect();
            assert_eq!(told, places, "{label}");
            let filled = |m: &Missing| m.filled && m.unfilled.is_none();
            assert!(left.missing.iter().all(filled), "{label}");
        }
        // without the option they are told and left
        let left = core(&cut, false, None);
        assert_eq!(left.len(), (at.len() - 1) * GROUP);
        assert!(
            left.missing
                .iter()
                .all(|m| !m.filled && m.unfilled.is_none())
        );
        assert_eq!(left.verdict, Verdict::Clean);
        // and every sample is what it is where the groups came and would not
        // decode: what the last one before them had yet to give is where it
        // belongs, at the start of the silence, and not behind it. The core
        // of the programme of two substreams is AC-3, which is decoded and
        // not concealed where its checksum fails, so nothing is held to that
        // there.
        if carrier::groups(sound).unwrap()[0].len() > 1 {
            continue;
        }
        let concealed = damaged(sound, gone);
        let (a, b) = (core(&cut, true, None), core(&concealed, false, None));
        assert_eq!(a.differs(&b), None, "core, {gone:?}");
        let a = objects(&cut, true, &format!("{n}-filled"));
        let b = objects(&concealed, false, &format!("{n}-concealed"));
        assert_eq!(a.differs(&b), None, "objects, {gone:?}");
    }
}

/// What a stream made for the table below has.
#[derive(Clone, Copy)]
enum Part {
    /// A frame group whose payload has this counter.
    Group(u16),
    /// One of a payload with fewer objects.
    Other(u16),
    /// One whose core has another `dialnorm`.
    Quiet(u16),
    /// One that fails its checksum.
    Damaged(u16),
    /// One with two payloads, each with its counter.
    Two(u16, u16),
    /// One whose payload ends after its counter, under a checksum that holds.
    Broken(u16),
    /// One with two payloads, of which the second ends before its counter.
    Half(u16),
    /// One whose payload has a reserved extension, of which a decode takes
    /// the header and not the counter.
    Extended(u16),
    /// One without a payload.
    Bare,
    /// Bytes of no frame, as many as this many tenths of a frame group.
    Junk(usize),
}

#[test]
fn a_place_is_filled_only_where_the_groups_beside_it_bear_it_out() {
    use Part::{Bare, Broken, Damaged, Extended, Group, Half, Junk, Other, Quiet, Two};
    let fixture = carrier::fixture(FIXTURE_512);
    let at = bounds(&fixture);
    // the frame group `n` with a payload for each counter, of so many
    // objects, with this `joc_ext_config_idx`, and the last no longer than
    // `len`
    let made = |n: usize, counters: &[u16], objects: usize, ext_config: u8, len: usize| {
        let mut joc = PayloadSpec::selection(4, Quant::Coarse, 0, 0);
        joc.ext_config = ext_config;
        joc.objects.truncate(objects);
        let oamd = oamd(joc.objects.len());
        let payloads: Vec<_> = counters
            .iter()
            .enumerate()
            .map(|(k, &seq_count)| {
                let mut payload = write_joc(&PayloadSpec {
                    seq_count,
                    ..joc.clone()
                });
                if k + 1 == counters.len() {
                    payload.truncate(len);
                }
                payload
            })
            .collect();
        let mut all = vec![(PAYLOAD_ID_OAMD, &oamd[..])];
        all.extend(payloads.iter().map(|joc| (PAYLOAD_ID_JOC, &joc[..])));
        let container = carrier::emdf_container(&all);
        carrier::with_containers(&fixture[at[n]..at[n + 1]], |_| Some(container.clone())).unwrap()
    };
    let all = usize::MAX;
    let group = |n: usize, counters: &[u16]| made(n, counters, all, 0, all);
    let a_group = group(0, &[0]).len();
    let (not_known, not_borne_out, another) = (NOT_KNOWN, NOT_BORNE_OUT, ANOTHER);
    let unsteady = "the counter did not follow on right before it either";
    let too_much = "there would be more silence than sound";
    // the parts, and what is made of each place: the groups filled, or why
    // none are
    type Case<'a> = (&'a [Part], &'a [Result<u64, &'a str>]);
    let cases: &[Case<'_>] = &[
        (&[Group(5), Group(6), Group(7), Group(8)], &[]),
        (&[Group(5), Group(6), Group(9), Group(10)], &[Ok(2)]),
        // over the turn of the counter, which leaves 0 out
        (&[Group(1021), Group(1022), Group(2), Group(3)], &[Ok(2)]),
        // half a turn, and one more, which could be a step back
        (&[Group(5), Group(6), Group(518), Group(519)], &[Ok(511)]),
        (
            &[Group(5), Group(6), Group(519), Group(520)],
            &[Err(not_known)],
        ),
        // a stream that begins, and one that was joined to it
        (&[Group(5), Group(6), Group(0), Group(1)], &[]),
        (&[Group(5), Group(6), Group(2), Group(3)], &[Err(not_known)]),
        // nothing after the place, or not the next
        (&[Group(5), Group(6), Group(9)], &[Err(not_borne_out)]),
        (
            &[Group(5), Group(6), Group(9), Group(0), Group(1)],
            &[Err(not_borne_out)],
        ),
        (
            &[Group(5), Group(6), Group(9), Group(12), Group(13)],
            &[Err(not_borne_out), Err(unsteady)],
        ),
        // one group out of its order moves nothing
        (
            &[Group(5), Group(6), Group(9), Group(7), Group(8)],
            &[Err(not_borne_out), Err(not_known)],
        ),
        (
            &[Group(5), Group(6), Group(3), Group(7), Group(8)],
            &[Err(not_known), Err(unsteady)],
        ),
        // two that came in the wrong order are both there
        (
            &[Group(1), Group(2), Group(4), Group(3), Group(5), Group(6)],
            &[Err(not_borne_out), Err(not_known), Err(unsteady)],
        ),
        // the length is not known where the two groups do not touch, or one
        // of them does not vouch for its counter, and none is guessed
        (
            &[Group(5), Group(6), Junk(5), Group(8), Group(9)],
            &[Err(APART)],
        ),
        (
            &[Group(5), Group(6), Bare, Group(9), Group(10)],
            &[Err(not_known)],
        ),
        (
            &[Group(5), Damaged(6), Group(9), Group(10)],
            &[Err(not_known)],
        ),
        (
            &[Group(5), Group(6), Damaged(9), Group(10)],
            &[Err(not_known)],
        ),
        (
            &[Group(5), Group(6), Extended(9), Group(10), Group(11)],
            &[Err(not_known)],
        ),
        (
            &[Group(5), Group(6), Broken(9), Group(10)],
            &[Err(not_known)],
        ),
        (
            &[Group(5), Group(6), Half(9), Group(10), Group(11)],
            &[Err(not_known)],
        ),
        (
            &[Group(4), Group(5), Broken(6), Group(9), Group(10)],
            &[Err("a payload beside it does not read")],
        ),
        // nor where a counter counts payloads and not groups
        (
            &[Two(1, 2), Two(3, 4), Two(7, 8), Two(9, 10)],
            &[Err(not_known)],
        ),
        // bytes at another place have no part in it
        (
            &[
                Group(5),
                Group(6),
                Junk(50),
                Group(7),
                Group(8),
                Group(10),
                Group(11),
            ],
            &[Ok(1)],
        ),
        // the group after the place does not vouch for its own
        (
            &[Group(5), Group(6), Group(9), Damaged(10), Group(11)],
            &[Err(not_borne_out)],
        ),
        (
            &[Group(5), Group(6), Group(9), Broken(10), Group(11)],
            &[Err(not_borne_out)],
        ),
        (
            &[Group(5), Group(6), Group(9), Half(10), Group(11)],
            &[Err(not_borne_out)],
        ),
        (
            &[Group(1), Group(2), Group(5), Two(6, 7), Group(8)],
            &[Err(not_borne_out)],
        ),
        (&[Group(5), Group(6), Other(9), Other(10)], &[Err(another)]),
        (&[Group(5), Group(6), Quiet(9), Quiet(10)], &[Err(another)]),
        // the group that bears it out is of the same programme and touches
        (
            &[Group(5), Group(6), Group(9), Other(10)],
            &[Err(not_borne_out)],
        ),
        (
            &[Group(5), Group(6), Group(9), Quiet(10)],
            &[Err(not_borne_out)],
        ),
        (
            &[Group(5), Group(6), Group(9), Junk(5), Group(10)],
            &[Err(not_borne_out)],
        ),
        // a few groups do not ask for more silence than was read and the
        // longest place: the first takes that, and what is read makes room
        (
            &[
                Group(1),
                Group(2),
                Group(514),
                Group(515),
                Group(4),
                Group(5),
                Group(517),
                Group(518),
            ],
            &[Ok(511), Err(too_much), Err(too_much)],
        ),
        (
            &[
                Group(1),
                Group(2),
                Group(514),
                Group(515),
                Group(522),
                Group(523),
            ],
            &[Ok(511), Ok(6)],
        ),
        (
            &[
                Group(1),
                Group(2),
                Group(514),
                Group(515),
                Group(523),
                Group(524),
            ],
            &[Ok(511), Err(too_much)],
        ),
        // two parts of one programme, neither of them from its beginning:
        // nothing in the stream tells this from a loss
        (
            &[Group(105), Group(106), Group(305), Group(306)],
            &[Ok(198)],
        ),
    ];
    for (n, (parts, places)) in cases.iter().enumerate() {
        let mut bytes = Vec::new();
        let mut groups = 0;
        for part in *parts {
            let mut one = match *part {
                Junk(tenths) => {
                    let len = tenths * a_group / 10;
                    bytes.extend(std::iter::repeat_n(0x55, len));
                    continue;
                }
                Group(seq) | Damaged(seq) | Quiet(seq) => group(groups, &[seq]),
                Broken(seq) => made(groups, &[seq], all, 0, 5),
                Other(seq) => made(groups, &[seq], 3, 0, all),
                Half(seq) => made(groups, &[seq, seq + 1], all, 0, 1),
                Two(first, last) => group(groups, &[first, last]),
                Extended(seq) => made(groups, &[seq], all, 1, all),
                Bare => group(groups, &[]),
            };
            if matches!(part, Damaged(_)) {
                // in the padding before the checksum
                let len = one.len();
                one[len - 3] ^= 1;
            }
            if matches!(part, Quiet(_)) {
                let header = FrameHeader::parse(&one).unwrap();
                let (at, _) = Bsi::parse(&one, &header).unwrap().dialnorm_bits;
                overwrite(&mut one, at, 5, 3);
                fix_crcs(&mut one).unwrap();
            }
            bytes.extend(one);
            groups += 1;
        }
        // a frame that fails its checksum has a counter only where it is read
        let damaged = parts.iter().any(|part| matches!(part, Damaged(_)));
        let left = core(&bytes, true, damaged.then_some(OnCrcError::Decode));
        let made: Vec<_> = left
            .missing
            .iter()
            .map(|m| match m.unfilled {
                Some(why) => {
                    assert!(!m.filled, "case {n}: {m}");
                    Err(why)
                }
                None => Ok(m.samples.filter(|_| m.filled).unwrap() / GROUP as u64),
            })
            .collect();
        assert_eq!(made, *places, "case {n}");
        let filled: u64 = places.iter().flatten().sum();
        assert_eq!(left.len(), (groups + filled as usize) * GROUP, "case {n}");
        if parts
            .iter()
            .any(|part| matches!(part, Damaged(_) | Other(_) | Quiet(_)))
        {
            continue;
        }
        let objects = objects(&bytes, true, &format!("case-{n}"));
        assert_eq!(objects.missing, left.missing, "case {n}");
        // the end of the last group is held by the filter banks
        assert_eq!(objects.len(), left.len() - 256, "case {n}");
    }
}

/// A programme of two substreams, of which the dependent one has the counter
/// and the surrounds: each side of the place is what it is alone, and what
/// the two shared is parted between them.
#[test]
fn both_substreams_are_parted_at_a_place() {
    let tones = carrier::fixture(TONES_71);
    let at = bounds(&tones);
    let groups = at.len() - 1;
    let joc = PayloadSpec::selection(4, Quant::Coarse, 0, 0);
    let oamd = oamd(joc.objects.len());
    let sound = carrier::with_containers(&tones, |group| {
        let payload = write_joc(&PayloadSpec {
            seq_count: group as u16 + 1,
            ..joc.clone()
        });
        Some(carrier::emdf_container(&[
            (PAYLOAD_ID_OAMD, &oamd[..]),
            (PAYLOAD_ID_JOC, &payload[..]),
        ]))
    })
    .unwrap();
    let gone = 3..5;
    let cut = without(&sound, std::slice::from_ref(&gone));
    let at = bounds(&cut);
    assert!(groups > gone.end + 2, "{groups}");
    let left = core(&cut, true, None);
    assert_eq!(left.len(), groups * GROUP);
    let before = core(&cut[..at[gone.start]], false, None);
    let after = core(&cut[at[gone.start]..], false, None);
    assert!(left.groups(0..gone.start) == before.pcm);
    assert!(left.groups(gone.end..groups) == after.pcm);
    // what the two shared is the sum of the two, and silence follows the one
    let floats = |bytes: &[u8]| -> Vec<f32> {
        let samples = bytes.as_chunks::<4>().0;
        samples.iter().map(|&s| f32::from_le_bytes(s)).collect()
    };
    let shared = OVERLAP * left.width / 4;
    let silence = floats(left.groups(gone.clone()));
    let joined = floats(core(&cut, false, None).groups(gone.start..gone.start + 1));
    let begins = floats(after.groups(0..1));
    let loudest = silence[..shared].iter().fold(0.0f32, |a, s| a.max(s.abs()));
    assert!(loudest > 0.01, "{loudest}");
    for n in 0..shared {
        let sum = silence[n] + begins[n];
        assert!((sum - joined[n]).abs() < 1e-6, "{n}: {sum}, {}", joined[n]);
    }
    assert!(silence[shared..].iter().all(|&s| s == 0.0));

    // The core of a group beside the place is damaged, and its counter, in
    // the other substream, is not: the length is known on either side of the
    // place, whether the damaged core is silenced or decoded all the same.
    let decode = Some(OnCrcError::Decode);
    for (group, policy) in [
        (gone.start - 1, None),
        (gone.start, None),
        (gone.start - 1, decode),
        (gone.start, decode),
    ] {
        let mut bytes = cut.clone();
        let core_ends = carrier::groups(&cut).unwrap()[group][1].0;
        bytes[core_ends - 3] ^= 1;
        let left = core(&bytes, true, policy);
        let why: Vec<_> = left.missing.iter().map(|m| m.unfilled).collect();
        assert_eq!(why, [Some(DAMAGED)], "{group}: {:?}", left.missing);
        let samples = Some((gone.len() * GROUP) as u64);
        assert_eq!(left.missing[0].samples, samples, "{group}");
        assert_eq!(left.len(), (groups - gone.len()) * GROUP, "{group}");
    }
}

/// A place is left where the channels change in a group beside it, and so is
/// one beside a dependent frame that does not decode though its checksum
/// holds: neither is a failed checksum, and why is said as it is.
#[test]
fn a_change_of_channels_and_a_frame_that_does_not_decode_are_told_apart() {
    let tones = carrier::fixture(TONES_71);
    let groups = carrier::groups(&tones).unwrap();
    let joc = PayloadSpec::selection(4, Quant::Coarse, 0, 0);
    let oamd = oamd(joc.objects.len());
    let counted = |bytes: &[u8], seq_count: u16| {
        let payload = write_joc(&PayloadSpec {
            seq_count,
            ..joc.clone()
        });
        let container = carrier::emdf_container(&[
            (PAYLOAD_ID_OAMD, &oamd[..]),
            (PAYLOAD_ID_JOC, &payload[..]),
        ]);
        carrier::with_containers(bytes, |_| Some(container.clone())).unwrap()
    };
    // the dependent frame of group `n`, numbered `id`
    let dependent = |n: usize, id: u8| {
        let (at, header) = &groups[n][1];
        let mut frame = tones[*at..at + header.frame_bytes].to_vec();
        frame[2] = frame[2] & !0x38 | id << 3;
        fix_crcs(&mut frame).unwrap();
        frame
    };
    let core = |n: usize| tones[groups[n][0].0..groups[n][1].0].to_vec();
    let reasons = |parts: &[Vec<u8>]| -> Vec<Option<&str>> {
        let left = core_of(&parts.concat());
        left.missing.iter().map(|m| m.unfilled).collect()
    };
    // `false` is a group of the core alone
    let of = |parts: &[(u16, bool)]| -> Vec<Vec<u8>> {
        let parts = parts.iter().enumerate();
        parts
            .map(|(n, &(seq, whole))| {
                let dependent = if whole { dependent(n, 0) } else { Vec::new() };
                counted(&[core(n), dependent].concat(), seq)
            })
            .collect()
    };
    for (parts, reason) in [
        (&[(5, true), (6, true), (9, true), (10, true)], None),
        (
            &[(5, true), (6, true), (9, false), (10, false)],
            Some(ANOTHER),
        ),
        (
            &[(5, true), (6, false), (9, true), (10, true)],
            Some(ANOTHER),
        ),
        (
            &[(5, true), (6, true), (9, true), (10, false)],
            Some(NOT_BORNE_OUT),
        ),
    ] {
        assert_eq!(reasons(&of(parts)), [reason], "{parts:?}");
    }

    // the same channels, each in the substream it was in before the place or
    // in the other one
    let height = |n: usize, id: u8| {
        let mut frame = dependent(n, id);
        let header = FrameHeader::parse(&frame).unwrap();
        let (at, _) = Bsi::parse(&frame, &header).unwrap().dialnorm_bits;
        // the map is behind dialnorm, compre, compr and chanmape
        let compr = usize::from(frame[(at + 5) / 8] >> (7 - (at + 5) % 8) & 1) * 8;
        overwrite(&mut frame, at + 5 + 1 + compr + 1, 16, 0x0014);
        fix_crcs(&mut frame).unwrap();
        frame
    };
    for (moved, reason) in [(false, None), (true, Some(ANOTHER))] {
        let parts: Vec<_> = [5, 6, 9, 10]
            .into_iter()
            .enumerate()
            .map(|(n, seq)| {
                let two = if moved && n >= 2 {
                    [height(n, 0), dependent(n, 1)]
                } else {
                    [dependent(n, 0), height(n, 1)]
                };
                counted(&[core(n), two.concat()].concat(), seq)
            })
            .collect();
        assert_eq!(reasons(&parts), [reason], "moved {moved}");
    }

    // two dependent frames a group, and the first of one of them is a frame
    // of ones under a checksum that holds
    for (broken, reason) in [
        (None, None),
        (Some(2), Some(DAMAGED)),
        (Some(3), Some(NOT_BORNE_OUT)),
        // where this one ends is not known, and so not whether the two touch
        (Some(1), Some(NOT_KNOWN)),
    ] {
        let parts: Vec<_> = [5, 6, 9, 10]
            .into_iter()
            .enumerate()
            .map(|(n, seq)| {
                let mut first = dependent(n, 0);
                if broken == Some(n) {
                    let end = first.len() - 4;
                    first[40..end].fill(0xFF);
                    fix_crcs(&mut first).unwrap();
                }
                counted(&[core(n), first, dependent(n, 1)].concat(), seq)
            })
            .collect();
        assert_eq!(reasons(&parts), [reason], "{broken:?}");
    }
}

/// The library refuses beside the option what the command does.
#[test]
fn options_that_break_the_time_are_refused() {
    use oadec_engine::api::{FILL_KEEPS_THE_TIME, OnError};
    let source = Source::memory("sound", carrier::fixture(SCENE));
    let pcm = |options: PcmOptions| {
        let mut sink = PcmBytes::default();
        let error = decode_pcm(&source, &options, &mut sink, &mut io::sink()).unwrap_err();
        assert_eq!(error.to_string(), FILL_KEEPS_THE_TIME);
        assert!(sink.bytes.is_empty());
    };
    for options in [
        PcmOptions {
            fill_missing: true,
            start: Some(0.5),
            ..PcmOptions::default()
        },
        PcmOptions {
            fill_missing: true,
            on_error: Some(OnError::Stop),
            ..PcmOptions::default()
        },
    ] {
        // and as the bytes arrive, of a stream those options apply to
        let mut arriving = StreamOptions::new("sound");
        arriving.pcm = options.clone();
        let truehd = carrier::fixture("../oadec-cli/tests/fixtures/authored-scene.mlp");
        let from = Box::new(io::Cursor::new(truehd));
        let error = decode_reader(from, arriving, &mut Unheard).unwrap_err();
        assert_eq!(error.to_string(), FILL_KEEPS_THE_TIME);
        pcm(options);
    }
    let base = std::env::temp_dir().join(format!("fill-refused-{}", std::process::id()));
    for (metadata_only, on_error) in [(true, None), (false, Some(OnError::Stop))] {
        let options = ObjectOptions {
            fill_missing: true,
            metadata_only,
            on_error,
            ..ObjectOptions::default()
        };
        let error = decode_objects(&source, &base, &options, &mut io::sink()).unwrap_err();
        assert_eq!(error.to_string(), FILL_KEEPS_THE_TIME);
    }
}

/// Nothing counts the frames of a stream without JOC.
#[test]
#[allow(
    clippy::single_range_in_vec_init,
    reason = "a list of the ranges taken out, often of one"
)]
fn a_stream_without_a_counter_is_never_filled() {
    let sound = carrier::fixture(PLAIN);
    let at = bounds(&sound);
    let cut = without(&sound, &[2..3]);
    let left = core(&cut, true, None);
    assert_eq!(
        (left.missing.len(), left.len()),
        (0, (at.len() - 2) * GROUP)
    );
    let junk = [&sound[..at[3]], &[0x55; 90], &sound[at[4]..]].concat();
    let left = core(&junk, true, None);
    assert_eq!(left.len(), (at.len() - 2) * GROUP);
    let why: Vec<_> = left
        .missing
        .iter()
        .map(|m| (m.filled, m.unfilled))
        .collect();
    assert_eq!(why, [(false, Some(NOT_KNOWN))]);
}

/// Where the sampling frequency changes the output ends, with the last group
/// before the change in it, and the counter of what follows says nothing of
/// what came before.
#[test]
fn a_place_at_the_end_of_a_sampling_frequency_is_left() {
    let fixture = carrier::fixture(FIXTURE_512);
    let at = bounds(&fixture);
    let other = carrier::fixture("../oadec-eac3/tests/fixtures/eac3-20-44100.ec3");
    let counted = |stream: &[u8], counters: &[u16]| {
        carrier::with_containers(stream, |n| {
            let joc = write_joc(&PayloadSpec::selection(4, Quant::Coarse, 0, counters[n]));
            Some(carrier::emdf_container(&[(PAYLOAD_ID_JOC, &joc)]))
        })
        .unwrap()
    };
    let later = &other[..bounds(&other)[3]];
    let bytes = [
        counted(&fixture[..at[3]], &[5, 6, 9]),
        counted(later, &[10, 11, 12]),
    ]
    .concat();
    let left = core(&bytes, true, None);
    assert_eq!(left.len(), 3 * GROUP);
    assert_eq!(left.missing[0].sample, Some(2 * GROUP as u64));
    assert!(left.missing.iter().all(|m| !m.filled));
    assert!(left.missing.iter().all(|m| m.unfilled.is_some()));
}

/// Groups of the scene as programme `id`, with these sequence counters.
fn programme(id: u8, counters: &[u16]) -> Vec<u8> {
    let fixture = carrier::fixture(SCENE);
    let at = bounds(&fixture);
    let one = |(n, &seq): (usize, &u16)| {
        let joc = write_joc(&PayloadSpec::selection(4, Quant::Coarse, 0, seq));
        let container = carrier::emdf_container(&[(PAYLOAD_ID_JOC, &joc)]);
        let group = &fixture[at[n]..at[n + 1]];
        let mut group = carrier::with_containers(group, |_| Some(container.clone())).unwrap();
        group[2] = group[2] & !0x38 | id << 3;
        fix_crcs(&mut group).unwrap();
        group
    };
    counters.iter().enumerate().flat_map(one).collect()
}

/// Keeps the bytes of each programme.
#[derive(Default)]
struct Lengths(std::collections::BTreeMap<u8, u64>);

impl EverySink for Lengths {
    fn open(&mut self, id: u8) -> anyhow::Result<()> {
        self.0.insert(id, 0);
        Ok(())
    }

    fn event(&mut self, _: u8, _: &StreamEvent) -> anyhow::Result<()> {
        Ok(())
    }

    fn pcm(&mut self, id: u8, frame: PcmFrame<'_>) -> anyhow::Result<()> {
        *self.0.get_mut(&id).unwrap() += frame.bytes.len() as u64;
        Ok(())
    }
}

/// The silence of all the programmes of one decode is held to what was read
/// of them all and one longest place, however many there are: a place that
/// would be filled in a programme alone is left behind that of another. It
/// makes no difference whether a place is come to in the stream or at its end.
#[test]
fn r20_p8_every_programme_draws_on_one_budget_of_silence() {
    let too_much = "there would be more silence than sound";
    let ends: &[u16] = &[1, 2, 514, 515];
    let goes_on: &[u16] = &[1, 2, 514, 515, 516, 517, 518, 519];
    let short: &[u16] = &[1, 2, 9, 10];
    // the counters of each programme, one programme after the other, and the
    // groups filled in it
    type Case<'a> = (&'a [&'a [u16]], &'a [Option<u64>]);
    let cases: &[Case<'_>] = &[
        (&[ends], &[Some(511)]),
        (&[ends, ends, ends], &[Some(511), None, None]),
        (&[goes_on, goes_on, goes_on], &[Some(511), None, None]),
        (&[goes_on, short, ends], &[Some(511), Some(6), None]),
    ];
    for (n, (programmes, filled)) in cases.iter().enumerate() {
        let stream: Vec<u8> = programmes
            .iter()
            .enumerate()
            .flat_map(|(id, counters)| programme(id as u8, counters))
            .collect();
        let mut options = StreamOptions::new("programmes");
        options.pcm.fill_missing = true;
        let mut lengths = Lengths::default();
        let from = Box::new(io::Cursor::new(stream));
        let end = decode_reader_every(from, options, Every::Programmes, &mut lengths).unwrap();
        assert_eq!(end.members.len(), programmes.len(), "case {n}");
        for ((id, member), filled) in end.members.iter().zip(*filled) {
            let MemberEnd::Ended(member) = member else {
                panic!("case {n}: {member:?}");
            };
            let [place] = member.findings.missing() else {
                panic!("case {n}, {id}: {:?}", member.findings.missing());
            };
            let read = programmes[usize::from(*id)].len() as u64;
            assert_eq!(place.filled, filled.is_some(), "case {n}, {id}: {place}");
            let why = filled.is_none().then_some(too_much);
            assert_eq!(place.unfilled, why, "case {n}, {id}");
            let length = (read + filled.unwrap_or(0)) * GROUP as u64;
            assert_eq!(
                (member.samples, lengths.0[id]),
                (length, length * 6 * 4),
                "case {n}, {id}"
            );
        }
    }
}

/// [`Lengths`] of which programme 0 fails at call `at` of its own.
struct FailsAt {
    lengths: Lengths,
    calls: usize,
    at: usize,
}

impl FailsAt {
    fn call(&mut self, id: u8) -> anyhow::Result<()> {
        self.calls += usize::from(id == 0);
        anyhow::ensure!(id != 0 || self.calls != self.at, "no room");
        Ok(())
    }
}

impl EverySink for FailsAt {
    fn open(&mut self, id: u8) -> anyhow::Result<()> {
        self.lengths.open(id)
    }

    fn event(&mut self, id: u8, _: &StreamEvent) -> anyhow::Result<()> {
        self.call(id)
    }

    fn pcm(&mut self, id: u8, frame: PcmFrame<'_>) -> anyhow::Result<()> {
        self.call(id)?;
        self.lengths.pcm(id, frame)
    }
}

/// A programme whose output fails has spent what it filled, and those that
/// are ended behind it have the rest: also where the place is filled only at
/// the end of the stream, whether its silence or what is behind it fails.
#[test]
fn r20_p8_a_programme_that_fails_at_the_end_has_spent_its_silence() {
    for counters in [&[1, 2, 514, 515][..], &[1, 2, 514, 515, 516]] {
        let stream = [programme(1, &[1, 2, 514, 515]), programme(0, counters)].concat();
        let run = |at: usize| {
            let mut options = StreamOptions::new("programmes");
            options.pcm.fill_missing = true;
            options.pcm.decorrelate = true;
            let mut sink = FailsAt {
                lengths: Lengths::default(),
                calls: 0,
                at,
            };
            let from = Box::new(io::Cursor::new(stream.clone()));
            let end = decode_reader_every(from, options, Every::Programmes, &mut sink).unwrap();
            (end, sink)
        };
        let (end, sink) = run(usize::MAX);
        assert_eq!(end.members.len(), 2);
        assert!(matches!(end.members[0], (0, MemberEnd::Ended(_))));
        // in the middle of the silence, and at the group behind it
        let calls = sink.calls;
        for at in [calls / 2, calls] {
            let (end, sink) = run(at);
            let whole = (counters.len() - 1 + 511) * GROUP * 6 * 4;
            assert_eq!(sink.lengths.0[&0] == whole as u64, at == calls);
            let [(0, MemberEnd::Failed { .. }), (1, MemberEnd::Ended(other))] = &end.members[..]
            else {
                panic!("{:?}", end.members);
            };
            let [place] = other.findings.missing() else {
                panic!("{:?}", other.findings.missing());
            };
            let too_much = "there would be more silence than sound";
            assert_eq!(place.unfilled, Some(too_much), "{at}: {place}");
            assert_eq!(other.samples, 4 * GROUP as u64);
        }
    }
}
