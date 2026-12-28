//! Experimental, may change. Read one TrueHD Atmos or E-AC-3 JOC programme
//! as borrowed, interleaved object PCM and typed Object Audio Metadata.
//!
//! The samples are those that were decoded: a burst after missing access
//! units of a TrueHD stream is not muted here, as [`crate::burst`] does in a
//! decode to files.

use std::io::{self, Read};

use oadec_emdf::container::PAYLOAD_ID_OAMD;
use oadec_spatial::program::{Program, Timeline};
use oadec_truehd::{
    AccessUnit, Decoder, Error as TrueHdError, decoder::ConfigChange, state::MAX_CHANNELS,
};

use crate::{
    damf,
    eac3_objects::JocStream,
    pipeline::{Ac3Gap, Codec, Framed, Head, LostFrame, Once, Pass, PassEnd, Stage, UnitRef},
};

pub use crate::stream::SinkResult;
pub use oadec_eac3::OnCrcError;
pub use oadec_emdf::oamd::{BedChannel, Oamd};
pub use oadec_joc::{FirstFrame, GapRule, JocCompat, SpliceRule};
pub use oadec_truehd::timing::{Branch, BranchConditions, TimingShortfall};

/// Options for a single programme (TrueHD presentation 3 or E-AC-3 programme 0).
#[derive(Debug, Clone, Copy, Default)]
#[non_exhaustive]
pub struct ObjectStreamOptions {
    /// JOC reconstruction rules, shared with the file decoder.
    pub joc_compat: JocCompat,
    /// E-AC-3 CRC policy. None uses the library default.
    pub on_crc_error: Option<OnCrcError>,
}

/// The coding of the object programme.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ObjectCodec {
    TrueHd,
    Eac3Joc,
}

/// Identity of a PCM column in programme order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ObjectColumn {
    Bed {
        instance: usize,
        channel: BedChannel,
    },
    Isf {
        format: Option<u8>,
        index: usize,
    },
    Dynamic {
        index: usize,
    },
}

/// Configuration delivered before the first payload or PCM block.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct ObjectConfig {
    pub codec: ObjectCodec,
    pub sample_rate: u32,
    /// Zero in a single-section stream.
    pub section: u64,
    /// Absolute first delivered sample of this section.
    pub first_sample: u64,
    /// Multiply decoded OAMD block offsets and ramp lengths by this factor
    /// to express them in PCM samples.
    pub block_offset_factor: u32,
    /// A row contains one sample for each of these identities, in this order.
    pub columns: Vec<ObjectColumn>,
}

impl ObjectConfig {
    fn columns_for(programme: &Program) -> impl Iterator<Item = ObjectColumn> + '_ {
        programme
            .beds
            .iter()
            .enumerate()
            .flat_map(|(instance, bed)| {
                bed.iter()
                    .map(move |&channel| ObjectColumn::Bed { instance, channel })
            })
            .chain(
                (0..programme.isf_objects).map(move |index| ObjectColumn::Isf {
                    format: programme.isf_index,
                    index,
                }),
            )
            .chain((0..programme.dynamic_objects).map(|index| ObjectColumn::Dynamic { index }))
    }

    fn new(codec: ObjectCodec, sample_rate: u32, programme: &Program) -> Self {
        Self {
            codec,
            sample_rate,
            section: 0,
            first_sample: 0,
            block_offset_factor: if codec == ObjectCodec::TrueHd
                && matches!(sample_rate, 88_200 | 96_000)
            {
                2
            } else {
                1
            },
            columns: Self::columns_for(programme).collect(),
        }
    }
}

/// CRC status of the E-AC-3 syncframe selected to carry object metadata.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum CarrierCrc {
    Valid,
    Failed,
    Concealed,
}

/// One successfully parsed payload. Repeated and unmatched updates are included.
#[derive(Debug, Clone, Copy)]
#[non_exhaustive]
pub struct OamdRef<'a> {
    /// Zero-based access unit or frame group, as appropriate to the codec.
    pub unit: u64,
    /// Zero-based OAMD payload index in that unit or group, in source order.
    pub ordinal: usize,
    /// Sample of the unit or group before either metadata offset is applied.
    pub base_sample: u64,
    /// Raw container offset in samples, before any TrueHD double-rate rounding.
    pub container_offset: u32,
    /// Effective payload start on the delivered PCM axis.
    pub first_sample: u64,
    pub payload: &'a Oamd,
    pub carrier_crc: Option<CarrierCrc>,
    /// Every element fit within its declared size.
    pub size_ok: bool,
    /// Number of leading programme columns shared with the PCM.
    pub matched_columns: usize,
}

/// PCM rows in stream column order, with signed 24-bit values stored in i32.
#[derive(Debug, Clone, Copy)]
#[non_exhaustive]
pub struct ObjectBlock<'a> {
    /// Access unit or JOC group that released this block. The JOC synthesis
    /// delay can cause a group to release rows belonging to earlier groups.
    pub unit: u64,
    /// Absolute sample index on the delivered PCM axis. Gaps do not advance it.
    pub first_sample: u64,
    pub frames: usize,
    pub columns: usize,
    pub pcm: &'a [i32],
}

/// A configuration change that ended the delivery.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct ObjectStop {
    pub unit: u64,
    pub offset: u64,
    pub reason: ObjectStopReason,
}

/// Which part of a programme would have to be reconfigured to continue.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ObjectStopReason {
    SampleRate,
    Columns,
    JocMapping,
    /// The JOC objects of an E-AC-3 programme end, and its channels go on
    /// alone.
    JocEnded,
    TrueHdConfiguration,
    TrueHdPresentationGone,
}

/// Timing, integrity and configuration reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ObjectFinding<'a> {
    Branch {
        unit: u64,
        first_sample: u64,
        branch: Branch,
    },
    Duplicate {
        unit: u64,
        first_sample: u64,
    },
    /// A late access unit in the interval closed by a restart, stop or EOF.
    MissedOutput {
        first_sample: u64,
        shortfall: TimingShortfall,
    },
    /// Skipped bytes and the known duration of the gap, if available. Zero
    /// bytes denotes a discontinuity that the TrueHD clocks or the sequence
    /// counter of the JOC payloads show.
    Gap {
        unit: u64,
        first_sample: u64,
        offset: u64,
        bytes: u64,
        samples: Option<u32>,
    },
    CarrierCrc {
        unit: u64,
        status: CarrierCrc,
    },
    Damaged {
        unit: u64,
        count: u64,
        reason: &'static str,
    },
    ConfigChange(&'a ObjectStop),
}

/// An event borrowed for the duration of the callback.
#[derive(Debug, Clone, Copy)]
#[non_exhaustive]
pub enum ObjectEvent<'a> {
    Opened(&'a ObjectConfig),
    Finding(ObjectFinding<'a>),
    Metadata(OamdRef<'a>),
    Pcm(ObjectBlock<'a>),
}

/// Receives one programme synchronously. Returning an error stops all callbacks.
pub trait ObjectSink {
    fn on_event(&mut self, event: ObjectEvent<'_>) -> SinkResult;
}

/// Totals for the portion of the programme delivered.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct ObjectStats {
    /// Delivered samples per column.
    pub samples: u64,
    /// Successfully parsed payloads delivered to the receiver.
    pub payloads: u64,
    /// Damaged units and payloads, gaps, and failed carrier checks.
    pub errors: u64,
    /// TrueHD restart checks whose lossless check word did not match.
    pub truehd_lossless_mismatches: u64,
    /// TrueHD units with sample magnitudes above the declared bit width.
    pub truehd_max_bits_violations: u64,
    /// E-AC-3 dependent syncframes arriving without an independent frame.
    pub eac3_orphan_dependents: u64,
    /// Extra syncframes for an E-AC-3 substream already in its group.
    pub eac3_duplicate_substream_frames: u64,
    /// Unexpected nonzero JOC sequence counters.
    pub joc_sequence_gaps: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum ObjectEnd {
    Complete(ObjectStats),
    Stopped {
        stats: ObjectStats,
        change: ObjectStop,
    },
}

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum ObjectError {
    #[error("the input has no decodable object programme")]
    NoObjects,
    #[error("the object PCM width or metadata column assignments disagree with the programme")]
    ColumnMismatch,
    #[error("object stream I/O: {0}")]
    Io(#[source] io::Error),
    #[error("the object sink stopped: {0:#}")]
    Sink(#[source] anyhow::Error),
    #[error("decoding the object stream: {0:#}")]
    Decode(#[source] anyhow::Error),
}

#[derive(Debug, thiserror::Error)]
#[error("object stream configuration changed")]
struct Stop;

/// Feed the framer in small reads. One retained syncframe can double the
/// splitter's capacity when the next read takes up an entire pass buffer.
struct ObjectInput<R>(R);

impl<R: Read> Read for ObjectInput<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = buf.len().min(64 << 10);
        self.0.read(&mut buf[..n])
    }
}

/// Decodes raw TrueHD Atmos or E-AC-3 JOC once from a reader. The receiver
/// owns any copies it needs after its callback returns.
///
/// # Errors
/// The input has no object programme, its first PCM and metadata assignments
/// disagree, reading or decoding fails, or the receiver returns an error.
pub fn decode_object_reader<R: Read>(
    reader: R,
    options: &ObjectStreamOptions,
    sink: &mut dyn ObjectSink,
) -> Result<ObjectEnd, ObjectError> {
    let input = Once::new(ObjectInput(reader))
        .map_err(ObjectError::Io)?
        .concealing(options.on_crc_error.unwrap_or_default() == OnCrcError::Conceal);
    let decoder = match input.codec() {
        Codec::TrueHd => ObjectDecoder::TrueHd(Box::default()),
        Codec::Ac3 => ObjectDecoder::Joc(Box::new(JocStream::new(options))),
    };
    let mut stage = ObjectStage {
        decoder,
        delivery: Delivery::new(sink),
    };
    match Pass::run(input, "object stream", None, &mut [&mut stage]) {
        Ok(_) => Ok(ObjectEnd::Complete(stage.delivery.stats)),
        Err(e) if e.is::<Stop>() => Ok(ObjectEnd::Stopped {
            stats: stage.delivery.stats,
            change: stage
                .delivery
                .change
                .expect("configuration change recorded"),
        }),
        Err(e) => match e.downcast::<ObjectError>() {
            Ok(e) => Err(e),
            Err(e) => match e.downcast::<io::Error>() {
                Ok(e) => Err(ObjectError::Io(e)),
                Err(e) => Err(ObjectError::Decode(e)),
            },
        },
    }
}

pub(crate) struct Delivery<'a> {
    sink: &'a mut dyn ObjectSink,
    config: Option<ObjectConfig>,
    programme: Option<Program>,
    timeline: Timeline,
    stats: ObjectStats,
    change: Option<ObjectStop>,
}

#[derive(Debug)]
pub(crate) struct Payload {
    pub(crate) ordinal: usize,
    pub(crate) oamd: Oamd,
    pub(crate) offset: u32,
}

impl<'a> Delivery<'a> {
    pub(crate) fn new(sink: &'a mut dyn ObjectSink) -> Self {
        Self {
            sink,
            config: None,
            programme: None,
            timeline: Timeline::default(),
            stats: ObjectStats::default(),
            change: None,
        }
    }

    pub(crate) fn samples(&self) -> u64 {
        self.stats.samples
    }

    pub(crate) fn event(&mut self, event: ObjectEvent<'_>) -> anyhow::Result<()> {
        self.sink.on_event(event).map_err(ObjectError::Sink)?;
        Ok(())
    }

    pub(crate) fn finding(&mut self, finding: ObjectFinding<'_>) -> anyhow::Result<()> {
        self.stats.errors += match finding {
            ObjectFinding::Damaged { count, .. } => count,
            ObjectFinding::CarrierCrc {
                status: CarrierCrc::Failed | CarrierCrc::Concealed,
                ..
            } => 1,
            ObjectFinding::Gap { .. } => 1,
            _ => 0,
        };
        self.event(ObjectEvent::Finding(finding))
    }

    pub(crate) fn damaged(
        &mut self,
        unit: u64,
        count: u64,
        reason: &'static str,
    ) -> anyhow::Result<()> {
        if count > 0 {
            self.finding(ObjectFinding::Damaged {
                unit,
                count,
                reason,
            })?;
        }
        Ok(())
    }

    pub(crate) fn gap(
        &mut self,
        unit: u64,
        offset: u64,
        bytes: u64,
        samples: Option<u32>,
    ) -> anyhow::Result<()> {
        self.finding(ObjectFinding::Gap {
            unit,
            first_sample: self.samples(),
            offset,
            bytes,
            samples,
        })
    }

    pub(crate) fn open(
        &mut self,
        codec: ObjectCodec,
        rate: u32,
        programme: Program,
    ) -> anyhow::Result<()> {
        let config = ObjectConfig::new(codec, rate, &programme);
        if config.columns.is_empty() {
            return Err(ObjectError::NoObjects.into());
        }
        if codec == ObjectCodec::TrueHd {
            self.timeline.set_truehd_rate(rate);
        }
        self.event(ObjectEvent::Opened(&config))?;
        self.config = Some(config);
        self.programme = Some(programme);
        Ok(())
    }

    pub(crate) fn stop(
        &mut self,
        unit: u64,
        offset: u64,
        reason: ObjectStopReason,
    ) -> anyhow::Result<()> {
        let change = ObjectStop {
            unit,
            offset,
            reason,
        };
        self.finding(ObjectFinding::ConfigChange(&change))?;
        self.change = Some(change);
        Err(Stop.into())
    }

    fn missed_output(&mut self, shortfall: Option<TimingShortfall>) -> anyhow::Result<()> {
        if let Some(shortfall) = shortfall {
            self.finding(ObjectFinding::MissedOutput {
                first_sample: self.samples(),
                shortfall,
            })?;
        }
        Ok(())
    }

    pub(crate) fn joc_counters(&mut self, orphan: u64, duplicate: u64, seq_gaps: u64) {
        self.stats.eac3_orphan_dependents = orphan;
        self.stats.eac3_duplicate_substream_frames = duplicate;
        self.stats.joc_sequence_gaps = seq_gaps;
    }

    pub(crate) fn metadata(
        &mut self,
        unit: u64,
        base: u64,
        payloads: &[Payload],
        crc: Option<CarrierCrc>,
    ) -> anyhow::Result<()> {
        // Findings from a unit precede all of its typed payloads.
        let mut refs = Vec::with_capacity(payloads.len());
        for p in payloads {
            let programme = Program::from_oamd(&p.oamd);
            let pcm = self.config.as_ref().expect("configuration opened");
            let matched_columns = pcm
                .columns
                .iter()
                .copied()
                .zip(ObjectConfig::columns_for(&programme))
                .take_while(|(a, b)| a == b)
                .count();
            let first_sample = self
                .timeline
                .payload_start(base, u64::from(p.offset), &p.oamd);
            let size_ok = damf::is_whole(&p.oamd);
            if p.oamd.object_element().is_none() {
                self.damaged(unit, 1, "incomplete OAMD payload")?;
            } else if size_ok
                && self
                    .timeline
                    .push(&p.oamd, base, u64::from(p.offset), |_| {})
                    .is_err()
            {
                self.damaged(unit, 1, "OAMD does not match the active metadata programme")?;
            }
            refs.push(OamdRef {
                unit,
                ordinal: p.ordinal,
                base_sample: base,
                container_offset: p.offset,
                first_sample,
                payload: &p.oamd,
                carrier_crc: crc,
                size_ok,
                matched_columns,
            });
        }
        for payload in refs {
            self.event(ObjectEvent::Metadata(payload))?;
            self.stats.payloads += 1;
        }
        Ok(())
    }

    pub(crate) fn pcm(&mut self, unit: u64, pcm: &[i32]) -> anyhow::Result<()> {
        if pcm.is_empty() {
            return Ok(());
        }
        let columns = self
            .config
            .as_ref()
            .expect("configuration opened")
            .columns
            .len();
        let frames = pcm.len() / columns;
        self.event(ObjectEvent::Pcm(ObjectBlock {
            unit,
            first_sample: self.samples(),
            frames,
            columns,
            pcm,
        }))?;
        self.stats.samples += frames as u64;
        Ok(())
    }
}

enum ObjectDecoder {
    TrueHd(Box<TrueHdStream>),
    Joc(Box<JocStream>),
}

struct ObjectStage<'a> {
    decoder: ObjectDecoder,
    delivery: Delivery<'a>,
}

impl Stage for ObjectStage<'_> {
    fn unit(&mut self, unit: &UnitRef<'_>) -> anyhow::Result<()> {
        match (&mut self.decoder, unit.head) {
            (ObjectDecoder::TrueHd(stream), Head::TrueHd(au)) => {
                stream.take(unit.index, au, &mut self.delivery)
            }
            (ObjectDecoder::Joc(stream), Head::Ac3(header)) => {
                let input = oadec_eac3::FrameInput::new(unit.bytes, header)
                    .at(unit.offset)
                    .with_crc(unit.crc);
                stream.take(&input, &mut self.delivery)
            }
            _ => unreachable!("the stage and framer follow the same codec"),
        }
    }

    fn lost(&mut self, frame: &LostFrame<'_>) -> anyhow::Result<()> {
        if let ObjectDecoder::Joc(stream) = &mut self.decoder {
            stream.lost(&frame.input(), &mut self.delivery)?;
        }
        Ok(())
    }

    fn gap(&mut self, gap: &Ac3Gap) {
        if let ObjectDecoder::Joc(stream) = &mut self.decoder {
            stream.gap(*gap);
        }
    }

    fn finish(&mut self, end: &PassEnd) -> anyhow::Result<()> {
        match &mut self.decoder {
            ObjectDecoder::Joc(stream) => stream.finish(&mut self.delivery)?,
            ObjectDecoder::TrueHd(stream) => {
                self.delivery
                    .missed_output(stream.pending_missed_output())?;
            }
        }
        if let Framed::TrueHd(summary) = end.framed {
            if let Some(gap) = summary.final_gap {
                self.delivery.gap(end.units, gap.offset, gap.bytes, None)?;
            }
            if summary.trailing_bytes > 0 {
                self.delivery
                    .damaged(end.units, 1, "trailing TrueHD bytes")?;
            }
        }
        if self.delivery.config.is_none() {
            return Err(ObjectError::NoObjects.into());
        }
        Ok(())
    }
}

#[derive(Default)]
struct TrueHdStream {
    decoder: Option<Decoder>,
    rows: Vec<i32>,
    good_units: u64,
    good_bytes: u64,
    saw_metadata: bool,
}

impl TrueHdStream {
    fn pending_missed_output(&self) -> Option<TimingShortfall> {
        self.decoder.as_ref()?.timing().pending_missed_output()
    }

    fn take(
        &mut self,
        index: u64,
        unit: &oadec_truehd::Unit,
        out: &mut Delivery<'_>,
    ) -> anyhow::Result<()> {
        let pending = self.pending_missed_output();
        let parsed = AccessUnit::parse(&unit.bytes, self.decoder.as_ref().map(Decoder::config));
        let sync_program = parsed
            .as_ref()
            .ok()
            .and_then(|(au, _)| au.major_sync.as_ref())
            .map(damf::program_from_major_sync);
        if let Some(current) = &out.programme
            && sync_program
                .as_ref()
                .is_some_and(|program| program.as_ref().ok() != Some(current))
        {
            out.missed_output(pending)?;
            return out.stop(index, unit.offset, ObjectStopReason::Columns);
        }
        if self.decoder.is_none() {
            let sync = parsed
                .as_ref()
                .ok()
                .and_then(|(au, _)| au.major_sync.as_ref())
                .ok_or(ObjectError::NoObjects)?;
            if sync_program.as_ref().is_none_or(Result::is_err) {
                return Err(ObjectError::NoObjects.into());
            }
            self.decoder = Some(Decoder::new(sync, 3)?);
        }
        let decoder = self.decoder.as_mut().expect("decoder created above");
        let rate = decoder.config().sampling_frequency;
        let samples_per_unit = u32::from(decoder.config().samples_per_au);
        let following = match decoder.decode_following(&unit.bytes) {
            Ok(following) => following,
            Err(TrueHdError::ConfigChanged { what, .. }) if out.config.is_some() => {
                let reason = if parsed
                    .as_ref()
                    .is_ok_and(|(_, config)| config.sampling_frequency != rate)
                {
                    ObjectStopReason::SampleRate
                } else if matches!(
                    what,
                    ConfigChange::CHANNEL_COUNT | ConfigChange::CHANNEL_ASSIGNMENT
                ) {
                    ObjectStopReason::Columns
                } else {
                    ObjectStopReason::TrueHdConfiguration
                };
                out.missed_output(pending)?;
                return out.stop(index, unit.offset, reason);
            }
            Err(TrueHdError::PresentationGone { .. }) if out.config.is_some() => {
                out.missed_output(pending)?;
                return out.stop(index, unit.offset, ObjectStopReason::TrueHdPresentationGone);
            }
            Err(e) => return Err(e.into()),
        };
        let decoded = following.decoded;
        let damaged = decoded.concealed || following.fault.is_some() || parsed.is_err();
        let duplicate = decoded.duplicate;
        let delta = decoded.output_delta;
        let judged = decoded.branch;
        let programme = sync_program.and_then(Result::ok);
        let active = out
            .programme
            .as_ref()
            .or(programme.as_ref())
            .expect("major sync read above");
        // A concealed unit before the first usable restart has no width of
        // its own. The decoder's rows are already silent. A wider declaration
        // still fails the width check below.
        let columns = if decoded.concealed {
            active.elements().min(MAX_CHANNELS)
        } else {
            decoded.channels
        };
        if active.elements() != columns {
            return if out.config.is_some() {
                out.missed_output(pending)?;
                out.stop(index, unit.offset, ObjectStopReason::Columns)
            } else {
                Err(ObjectError::ColumnMismatch.into())
            };
        }
        prepare_truehd_rows(&mut self.rows, decoded.pcm, columns, duplicate);
        let mut payloads = Vec::new();
        let mut errors = 0;
        let mut extra_errors = 0;
        if !duplicate && let Ok((au, _)) = parsed.as_ref() {
            if let Some(extra) = &au.extra {
                extra_errors = u64::from(!extra.header_parity_ok)
                    + u64::from(!extra.padding_zero)
                    + u64::from(extra.parity_ok == Some(false))
                    + u64::from(matches!(extra.kind, oadec_truehd::ExtraKind::Truncated));
            }
            match damf::evolution(au) {
                Ok(Some(c)) => {
                    for (ordinal, p) in c.payloads_with_id(PAYLOAD_ID_OAMD).enumerate() {
                        match Oamd::parse(&p.data) {
                            Ok(oamd) => payloads.push(Payload {
                                ordinal,
                                oamd,
                                offset: p.config.sample_offset.unwrap_or(0),
                            }),
                            Err(_) => errors += 1,
                        }
                    }
                }
                Ok(None) => {}
                Err(_) => errors += 1,
            }
        }
        // A parsed payload from a damaged extension can still be useful to
        // the receiver, but cannot establish a new column assignment.
        for p in payloads.iter().filter(|p| {
            extra_errors == 0 && damf::is_whole(&p.oamd) && p.oamd.object_element().is_some()
        }) {
            let current = Program::from_oamd(&p.oamd);
            if damf::same_columns(active, &current, false).is_err() {
                return if self.saw_metadata && out.config.is_some() {
                    out.missed_output(pending)?;
                    out.stop(index, unit.offset, ObjectStopReason::Columns)
                } else {
                    Err(ObjectError::ColumnMismatch.into())
                };
            }
            self.saw_metadata = true;
        }
        if out.config.is_none() {
            out.open(
                ObjectCodec::TrueHd,
                rate,
                programme.expect("first unit carries a major sync"),
            )?;
        }
        let timing = decoder.timing();
        let stats = decoder.stats();
        out.stats.truehd_lossless_mismatches = stats.lossless_mismatches;
        out.stats.truehd_max_bits_violations = stats.max_bits_violations;
        let first_sample = out.samples();
        out.missed_output(timing.unit_missed_output().filter(|_| parsed.is_ok()))?;
        if let Some(branch) = timing.unit_branch().filter(|_| parsed.is_ok()) {
            out.finding(ObjectFinding::Branch {
                unit: index,
                first_sample,
                branch,
            })?;
        }
        if duplicate {
            out.finding(ObjectFinding::Duplicate {
                unit: index,
                first_sample,
            })?;
        }
        let clock_gap = timing.unit_gap().filter(|_| parsed.is_ok());
        let lack = crate::missing::before_unit(
            unit.gap_before.map(|gap| gap.bytes),
            delta,
            judged,
            self.good_bytes as f64 / self.good_units as f64,
            samples_per_unit,
        );
        let samples = lack.map(|(samples, _)| samples.map(|n| n as u32));
        if let Some(gap) = unit.gap_before {
            // the clock follows on where the bytes held nothing
            out.gap(index, gap.offset, gap.bytes, samples.unwrap_or(Some(0)))?;
        } else if samples.is_some() || clock_gap.is_some() {
            out.gap(index, unit.offset, 0, samples.flatten())?;
        }
        if !damaged {
            self.good_units += 1;
            self.good_bytes += unit.bytes.len() as u64;
        }
        out.damaged(index, u64::from(damaged), "TrueHD access unit concealed")?;
        out.damaged(
            index,
            errors + extra_errors,
            "invalid TrueHD OAMD or Evolution container",
        )?;
        out.metadata(index, first_sample, &payloads, None)?;
        out.pcm(index, &self.rows)
    }
}

fn prepare_truehd_rows(rows: &mut Vec<i32>, pcm: &[[i32; 16]], columns: usize, duplicate: bool) {
    rows.clear();
    if !duplicate {
        rows.extend(
            damf::pcm_rows(pcm, columns)
                .flatten()
                .map(|&sample| oadec_spatial::clamp_i24(sample).0),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truehd_saturates_pcm_to_i24() {
        let mut pcm = [[0; 16]; 1];
        pcm[0][..3].copy_from_slice(&[0x80_0000, -0x80_0001, 9]);
        let mut rows = Vec::new();
        prepare_truehd_rows(&mut rows, &pcm, 3, false);
        assert_eq!(rows, [0x7f_ffff, -0x80_0000, 9]);
    }
}
