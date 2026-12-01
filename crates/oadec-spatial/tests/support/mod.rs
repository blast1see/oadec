//! Payload bytes for the ledger tests: written by `oadec_synth::oamd` from
//! the syntax of TS 103 420 V1.2.1, read back by `Oamd::parse`, and taken
//! from there through the timeline into a DAMF set and an ADM file, the way
//! `oadec decode` does (the timeline's ledger merged into each writer's).
//!
//! Each test file that includes this module uses part of it.
#![allow(dead_code)]

use oadec_emdf::oamd::Oamd;
use oadec_spatial::{
    AdmOptions, AdmWriter, DamfOptions, DamfWriter, IsfPolicy, LossLedger, Program, Timeline,
};
use oadec_synth::oamd::{
    BasicInfo, Bed, BlockTiming, ElementBody, ElementMd, InfoBlock, MixedProgram, ObjectElement,
    Payload, Program as Assignment, RawBits, RenderInfo, SampleOffset, SizedBlock, Timing,
};

/// `ramp_duration_code` 2: 1536 samples (Table 24).
pub const RAMP_1536: oadec_synth::oamd::Ramp = oadec_synth::oamd::Ramp::Code(2);

/// One bed instance, the LFE alone (element id 3), and one dynamic object
/// (element id 10): `content_description` beds and dynamic objects, one
/// update block of a 1536-sample ramp at sample offset 0, the LFE at unity
/// and the object at the centre.
pub fn lfe_and_object() -> Payload {
    Payload {
        object_count: 2,
        program: Assignment::Mixed(MixedProgram {
            content_description: 0b1010,
            bed_chan_distribute: false,
            beds: vec![Bed::LfeOnly],
            isf_idx: 0,
            dynamic_objects: 1,
            reserved: SizedBlock {
                data: RawBits::default(),
                size: None,
            },
        }),
        elements: vec![ElementMd::new(ElementBody::Object(ObjectElement {
            timing: Timing {
                sample_offset: SampleOffset::Zero,
                blocks: vec![BlockTiming {
                    offset_factor: 0,
                    ramp: RAMP_1536,
                }],
            },
            reserved: None,
            objects: vec![
                vec![InfoBlock::bed(BasicInfo::UNITY)],
                vec![InfoBlock::full(BasicInfo::UNITY, RenderInfo::CENTRE)],
            ],
        }))],
        ..Payload::dynamic(2)
    }
}

/// The mixed programme fields of a payload.
pub fn mixed(p: &mut Payload) -> &mut MixedProgram {
    match &mut p.program {
        Assignment::Mixed(m) => m,
        Assignment::DynamicOnly { .. } => panic!("a mixed programme"),
    }
}

/// The first object element of a payload.
pub fn objects(p: &mut Payload) -> &mut ObjectElement {
    p.elements
        .iter_mut()
        .find_map(|e| match &mut e.body {
            ElementBody::Object(o) => Some(o),
            _ => None,
        })
        .expect("an object element")
}

/// The block `blk` of object `obj` (0 the LFE, 1 the dynamic object).
pub fn block(p: &mut Payload, obj: usize, blk: usize) -> &mut InfoBlock {
    &mut objects(p).objects[obj][blk]
}

/// The payload's bytes, parsed. Both steps have to succeed.
pub fn parsed(p: &Payload) -> Oamd {
    let bytes = p.write().expect("the writer takes the payload");
    Oamd::parse(&bytes).expect("the parser takes the bytes")
}

/// Pushes the payloads, written and parsed, at 0, 1536, 3072 … and gives
/// the timeline.
pub fn run(payloads: &[Payload]) -> Timeline {
    let mut t = Timeline::new(false);
    for (k, p) in payloads.iter().enumerate() {
        t.push(&parsed(p), k as u64 * 1536, 0, |_| {})
            .unwrap_or_else(|e| panic!("payload {k}: {e}"));
    }
    t
}

/// How the outputs are written.
#[derive(Debug, Clone)]
pub struct Outputs {
    /// Frames of audio written (the programme end).
    pub frames: usize,
    /// Sample rate.
    pub rate: u32,
    /// `--isf drop`.
    pub isf_drop: bool,
    /// `--adm-allow-non-profile-rate`.
    pub allow_non_profile_rate: bool,
}

impl Default for Outputs {
    fn default() -> Self {
        Self {
            frames: 4 * 1536,
            rate: 48_000,
            isf_drop: false,
            allow_non_profile_rate: false,
        }
    }
}

/// The ledgers of the two outputs, each the timeline's and its writer's.
#[derive(Debug)]
pub struct Ledgers {
    pub damf: LossLedger,
    pub adm: LossLedger,
}

/// Writes `payloads`, each at its own first sample, through the timeline
/// into a DAMF set and an ADM file in a directory of their own.
pub fn outputs(tag: &str, payloads: &[(Payload, u64)], how: &Outputs) -> Ledgers {
    let parsed: Vec<(Oamd, u64)> = payloads.iter().map(|(p, at)| (parsed(p), *at)).collect();
    outputs_of_parsed(tag, &parsed, how)
}

/// [`outputs`] for payloads that are already parsed (bytes written by hand
/// and read by `Oamd::parse`).
pub fn outputs_of_parsed(tag: &str, parsed: &[(Oamd, u64)], how: &Outputs) -> Ledgers {
    let dir = std::env::temp_dir().join(format!("oadec-ledger-bytes-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let program = Program::from_oamd(&parsed[0].0);
    let isf = if how.isf_drop {
        IsfPolicy::Drop
    } else {
        IsfPolicy::Error
    };
    let mut damf = DamfWriter::create(
        &dir,
        "d",
        &program,
        how.rate,
        &DamfOptions {
            isf,
            ..DamfOptions::default()
        },
    )
    .expect("a DAMF set");
    let mut adm = AdmWriter::create(
        &dir.join("a.wav"),
        &program,
        how.rate,
        &AdmOptions {
            isf,
            allow_non_profile_rate: how.allow_non_profile_rate,
            ..AdmOptions::default()
        },
    )
    .expect("an ADM file");
    let mut t = Timeline::new(false);
    for (k, (p, at)) in parsed.iter().enumerate() {
        t.push(p, *at, 0, |e| {
            damf.push_event(e).unwrap();
            adm.push_event(e);
        })
        .unwrap_or_else(|e| panic!("payload {k}: {e}"));
    }
    let elements = program.elements();
    let rows = vec![vec![0i32; elements]; how.frames];
    damf.write_frames(rows.iter().map(Vec::as_slice), elements)
        .unwrap();
    adm.write_frames(rows.iter().map(Vec::as_slice), elements)
        .unwrap();
    let damf = damf.finish().unwrap();
    let adm = adm.finish().unwrap();
    std::fs::remove_dir_all(&dir).ok();
    let mut d = t.losses.clone();
    d.merge(&damf.losses);
    let mut a = t.losses.clone();
    a.merge(&adm.losses);
    Ledgers { damf: d, adm: a }
}

/// The payloads at 0, 1536, 3072 …, written with the defaults.
pub fn plain(tag: &str, payloads: &[Payload]) -> Ledgers {
    let at: Vec<(Payload, u64)> = payloads
        .iter()
        .cloned()
        .enumerate()
        .map(|(k, p)| (p, k as u64 * 1536))
        .collect();
    outputs(tag, &at, &Outputs::default())
}

/// The ledger as (report name, count), in reporting order.
pub fn kinds(ledger: &LossLedger) -> Vec<(&'static str, u64)> {
    ledger.iter().map(|(k, n)| (k.name(), n)).collect()
}

/// The count of the kind reported as `name`; 0 when it is not there.
pub fn count(ledger: &LossLedger, name: &str) -> u64 {
    ledger
        .iter()
        .find(|(kind, _)| kind.name() == name)
        .map_or(0, |(_, n)| n)
}
