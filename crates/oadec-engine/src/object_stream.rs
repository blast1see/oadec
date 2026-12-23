//! Experimental, may change. Read one TrueHD Atmos or E-AC-3 JOC programme
//! as borrowed, interleaved object PCM and typed Object Audio Metadata.

use std::io::{self, Read};

use oadec_emdf::{
    container::PAYLOAD_ID_OAMD,
    oamd::{BedChannel, Oamd},
};
use oadec_spatial::program::{Program, Timeline};
use oadec_truehd::{
    AccessUnit, Decoder, Error as TrueHdError,
    timing::{Branch, TimingShortfall},
};

use crate::{
    damf, decode,
    eac3_objects::{JocCompat, JocStream},
    pipeline::{Ac3Gap, Codec, Framed, Head, Once, Pass, PassEnd, Stage, UnitRef},
};

pub use crate::stream::SinkResult;
pub use oadec_eac3::OnCrcError;

/// Options for a single programme (TrueHD presentation 3 or E-AC-3 programme 0).
#[derive(Debug, Clone, Copy, Default)]
pub struct ObjectStreamOptions {
    /// JOC reconstruction rules, shared with the file decoder.
    pub joc_compat: JocCompat,
    /// E-AC-3 CRC policy. None uses the library default.
    pub on_crc_error: Option<OnCrcError>,
}

/// The coding of the object programme.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ObjectCodec {
    TrueHd,
    Eac3Joc,
}

/// Identity of a PCM column in programme order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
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
pub struct ObjectConfig {
    pub codec: ObjectCodec,
    pub sample_rate: u32,
    /// Zero in a single-section stream.
    pub section: u64,
    /// Absolute first delivered sample of this section.
    pub first_sample: u64,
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
            columns: Self::columns_for(programme).collect(),
        }
    }
}

/// CRC status of the E-AC-3 syncframe selected to carry object metadata.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CarrierCrc {
    Valid,
    Failed,
    Concealed,
}

/// One successfully parsed payload. Repeated and unmatched updates are included.
#[derive(Debug, Clone, Copy)]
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
    /// The payload arrived after its effective first sample had been delivered.
    pub late: bool,
}

/// PCM rows in stream column order, with signed 24-bit values stored in i32.
#[derive(Debug, Clone, Copy)]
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
pub struct ObjectStop {
    pub unit: u64,
    pub offset: u64,
    pub reason: &'static str,
}

/// Timing, integrity and configuration reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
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
    /// A late access unit in the interval closed by a stop or by EOF.
    MissedOutput {
        first_sample: u64,
        shortfall: TimingShortfall,
    },
    /// Skipped bytes and the known duration of the gap, if available. Zero
    /// bytes denotes a discontinuity reported by the TrueHD clocks.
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
    Late {
        unit: u64,
        ordinal: usize,
        first_sample: u64,
    },
    ConfigChange(&'a ObjectStop),
}

/// An event borrowed for the duration of the callback.
#[derive(Debug, Clone, Copy)]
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
pub struct ObjectStats {
    /// Delivered samples per column.
    pub samples: u64,
    /// Successfully parsed payloads delivered to the receiver.
    pub payloads: u64,
    /// Damaged units and payloads, gaps, and failed carrier checks.
    pub errors: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ObjectEnd {
    Complete(ObjectStats),
    Stopped {
        stats: ObjectStats,
        change: ObjectStop,
    },
}

#[derive(Debug, thiserror::Error)]
pub enum ObjectError {
    #[error("the input has no decodable object programme")]
    NoObjects,
    #[error("the object metadata and PCM column assignments differ")]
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
    let input = Once::new(ObjectInput(reader)).map_err(ObjectError::Io)?;
    let decoder = match input.codec() {
        Codec::TrueHd => ObjectDecoder::TrueHd(Box::default()),
        Codec::Ac3 => ObjectDecoder::Joc(Box::new(JocStream::new(options))),
    };
    let mut stage = ObjectStage {
        decoder,
        delivery: Delivery {
            sink,
            config: None,
            programme: None,
            timeline: Timeline::default(),
            stats: ObjectStats::default(),
            change: None,
        },
        ac3_gap: None,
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

impl Delivery<'_> {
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
        reason: &'static str,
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
            if !size_ok || p.oamd.object_element().is_none() {
                self.damaged(unit, 1, "incomplete OAMD payload")?;
            } else if self
                .timeline
                .push(&p.oamd, base, u64::from(p.offset), |_| {})
                .is_err()
            {
                self.damaged(unit, 1, "OAMD does not match the active metadata programme")?;
            }
            let late = first_sample < self.samples();
            if late {
                self.finding(ObjectFinding::Late {
                    unit,
                    ordinal: p.ordinal,
                    first_sample,
                })?;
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
                late,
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
    ac3_gap: Option<Ac3Gap>,
}

impl ObjectStage<'_> {
    fn tell_gap(&mut self, unit: u64) -> anyhow::Result<()> {
        if let Some(gap) = self.ac3_gap.take() {
            self.delivery.gap(unit, gap.offset, gap.bytes, None)?;
        }
        Ok(())
    }
}

impl Stage for ObjectStage<'_> {
    fn unit(&mut self, unit: &UnitRef<'_>) -> anyhow::Result<()> {
        self.tell_gap(unit.index)?;
        match (&mut self.decoder, unit.head) {
            (ObjectDecoder::TrueHd(stream), Head::TrueHd(au)) => {
                stream.take(unit.index, au, &mut self.delivery)
            }
            (ObjectDecoder::Joc(stream), Head::Ac3(header)) => {
                stream.take(unit, header, &mut self.delivery)
            }
            _ => unreachable!("the stage and framer follow the same codec"),
        }
    }

    fn gap(&mut self, gap: &Ac3Gap) {
        if let Some(pending) = self.ac3_gap.as_mut() {
            pending.bytes += gap.bytes;
        } else {
            self.ac3_gap = Some(*gap);
        }
    }

    fn finish(&mut self, end: &PassEnd) -> anyhow::Result<()> {
        self.tell_gap(end.units)?;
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
            return out.stop(
                index,
                unit.offset,
                "TrueHD object column assignment changed",
            );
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
                out.missed_output(pending)?;
                return out.stop(index, unit.offset, what);
            }
            Err(TrueHdError::PresentationGone { .. }) if out.config.is_some() => {
                out.missed_output(pending)?;
                return out.stop(index, unit.offset, "TrueHD object presentation disappeared");
            }
            Err(e) => return Err(e.into()),
        };
        let decoded = following.decoded;
        let damaged = decoded.concealed || following.fault.is_some() || parsed.is_err();
        let duplicate = decoded.duplicate;
        let delta = decoded.output_delta;
        let columns = decoded.channels;
        self.rows.clear();
        if !duplicate {
            self.rows.extend(
                damf::pcm_rows(decoded.pcm, columns)
                    .flatten()
                    .map(|&sample| oadec_spatial::clamp_i24(sample).0),
            );
        }
        let mut payloads = Vec::new();
        let mut errors = 0;
        if let Ok((au, _)) = parsed.as_ref() {
            if let Some(extra) = &au.extra {
                errors += u64::from(!extra.header_parity_ok)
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
        let programme = sync_program.and_then(Result::ok);
        let active = out
            .programme
            .as_ref()
            .or(programme.as_ref())
            .expect("major sync read above");
        if active.elements() != columns {
            return if out.config.is_some() {
                out.missed_output(pending)?;
                out.stop(index, unit.offset, "TrueHD PCM column count changed")
            } else {
                Err(ObjectError::ColumnMismatch.into())
            };
        }
        for p in payloads
            .iter()
            .filter(|p| damf::is_whole(&p.oamd) && p.oamd.object_element().is_some())
        {
            let current = Program::from_oamd(&p.oamd);
            if damf::same_columns(active, &current, false).is_err() {
                return if self.saw_metadata && out.config.is_some() {
                    out.missed_output(pending)?;
                    out.stop(index, unit.offset, "TrueHD OAMD column assignment changed")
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
        let first_sample = out.samples();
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
        if let Some(gap) = unit.gap_before {
            let average = self.good_bytes as f64 / self.good_units as f64;
            let samples = clock_gap.or_else(|| {
                delta
                    .and_then(|d| decode::gap_samples(d, gap.bytes, average, samples_per_unit))
                    .map(|n| n as u32)
            });
            out.gap(index, gap.offset, gap.bytes, samples)?;
        } else if let Some(samples) = clock_gap {
            out.gap(index, unit.offset, 0, Some(samples))?;
        }
        if !damaged {
            self.good_units += 1;
            self.good_bytes += unit.bytes.len() as u64;
        }
        out.damaged(index, u64::from(damaged), "TrueHD access unit concealed")?;
        out.damaged(index, errors, "invalid TrueHD OAMD or Evolution container")?;
        out.metadata(index, first_sample, &payloads, None)?;
        out.pcm(index, &self.rows)
    }
}
