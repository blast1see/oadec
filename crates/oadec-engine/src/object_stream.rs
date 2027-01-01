//! Experimental, may change. Read one TrueHD Atmos or E-AC-3 JOC programme
//! as borrowed, interleaved object PCM and typed Object Audio Metadata.
//!
//! What a receiver can rely on, each held by a test in
//! `tests/object_stream.rs`; `docs/streaming.md` says it at length, with what
//! is to stay as it is and what can still change:
//!
//! - **Calls.** [`decode_object_reader`] calls the sink on its caller's
//!   thread, one event at a time, and reads on when the call has returned.
//!   What an event borrows is lent for that call. After an error, of the
//!   sink, the reader or the decode, there is no further call.
//! - **Order.** [`ObjectEvent::Opened`] comes once, before any metadata and
//!   PCM. What a unit brings comes in the order of the units, and for each its
//!   findings, then its metadata, then the PCM it releases.
//! - **Time.** Every `first_sample` is on one axis, the samples delivered for
//!   a column since the start of the call. A gap adds none. The container
//!   offset of a payload is already in [`OamdRef::first_sample`]. That of a
//!   finding is how much was delivered when it was told, which for JOC is
//!   behind the place it is about; a gap has its place beside it, as
//!   `at_sample` ([`ObjectFinding::Gap`]).
//! - **Damage.** It is told as an [`ObjectFinding`] and not muted: a burst
//!   after missing access units of a TrueHD stream is delivered, where a
//!   decode to files mutes it ([`crate::burst`]). What is done about it is the
//!   receiver's. The objects that [`ObjectStreamOptions::joc_compat`] has
//!   silent where the JOC sequence counter starts again are silent here too:
//!   that is how they are made, and no damage.
//! - **One section.** Where the configuration changes, the audio of the old
//!   one is delivered to its end and the call returns
//!   [`ObjectEnd::Stopped`]. Reading on into a new section will be an option
//!   that has to be asked for.

#![warn(missing_docs)]

use std::io::{self, Read};

use oadec_emdf::container::PAYLOAD_ID_OAMD;
use oadec_spatial::program::{
    FIRST_OBJECT_ID, Program, ProgramError, bed_channel_id, names_programme,
};
use oadec_truehd::{
    AccessUnit, Decoder, Error as TrueHdError, decoder::ConfigChange, state::MAX_CHANNELS,
};

use crate::{
    damf,
    eac3_objects::{JocStream, Leading},
    pipeline::{Ac3Gap, Codec, Framed, Head, LostFrame, Once, Pass, PassEnd, Stage, UnitRef},
};

pub use crate::stream::SinkResult;
pub use oadec_eac3::OnCrcError;
pub use oadec_emdf::oamd::{BedChannel, Oamd};
pub use oadec_joc::{FirstFrame, GapRule, JocCompat, SpliceRule};
pub use oadec_spatial::program::Timeline;
pub use oadec_truehd::timing::{Branch, BranchConditions, TimingShortfall};

/// Options for a single programme (TrueHD presentation 3 or E-AC-3 programme 0).
///
/// Another crate begins with the default and sets fields. The default of an
/// option added later delivers what was delivered without it.
#[derive(Debug, Clone, Copy, Default)]
#[non_exhaustive]
pub struct ObjectStreamOptions {
    /// JOC reconstruction rules, shared with the file decoder.
    pub joc_compat: JocCompat,
    /// E-AC-3 CRC policy. None uses the library default.
    pub on_crc_error: Option<OnCrcError>,
    /// Play the channels alone that an E-AC-3 stream begins with, before its
    /// first JOC objects, as a render of the stream does. Each has a column
    /// behind those of the programme ([`ObjectColumn::Channel`]), and
    /// [`ObjectFinding::ObjectsBegin`] tells where the objects come in. Until
    /// they are found nothing is delivered of such a stream, and at most
    /// 64 MiB of it are held ([`ObjectError::ObjectsTooFar`]). A stream that
    /// begins with objects is delivered as without the option, and so is
    /// TrueHD.
    ///
    /// Off, the default, a stream that begins with channels alone is refused
    /// with [`ObjectError::NoObjects`].
    pub leading_channels: bool,
}

/// The coding of the object programme.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ObjectCodec {
    /// Presentation 3 of a TrueHD stream: the units are access units.
    TrueHd,
    /// Programme 0 of an E-AC-3 stream with JOC: the units are frame groups,
    /// an independent syncframe and the dependent ones that belong to it.
    Eac3Joc,
}

/// Identity of a PCM column in programme order: the beds, then the objects of
/// an intermediate spatial format, then the dynamic objects.
///
/// The fields of these variants stay as they are, so that a receiver can
/// write an identity down and compare; another kind of column would be
/// another variant.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ObjectColumn {
    /// A channel of a bed.
    Bed {
        /// Zero-based bed of the programme.
        instance: usize,
        /// The loudspeaker the channel is for.
        channel: BedChannel,
    },
    /// An object of an intermediate spatial format.
    Isf {
        /// The format as the stream codes it, `intermediate_spatial_format_idx`.
        format: Option<u8>,
        /// Zero-based object of the format.
        index: usize,
    },
    /// An object with a position of its own.
    Dynamic {
        /// Zero-based among the dynamic objects, beds and ISF not counted.
        index: usize,
    },
    /// A channel of the part without objects that a stream begins with, only
    /// under [`ObjectStreamOptions::leading_channels`]. It is no element of
    /// the programme and has no metadata: it plays at its loudspeaker as it
    /// is, without trim or bed distribution, and is silent once the objects
    /// have come in.
    Channel {
        /// The loudspeaker the channel is for.
        channel: BedChannel,
    },
}

impl ObjectColumn {
    /// The id a [`Timeline`] gives the events of this column: that of the
    /// loudspeaker for a channel of a bed, and for a dynamic object the first
    /// id of the objects and its index. `None` for an object of an
    /// intermediate spatial format and for a [`Self::Channel`], which have no
    /// events, and for an index too large for an id.
    ///
    /// It leads from a column to its events and not back: the same channel of
    /// two beds has one id, and from the 121st dynamic object on an id can be
    /// that of a bed channel outside 7.1.2. The identity of a column is the
    /// [`ObjectColumn`] itself.
    #[must_use]
    pub fn element_id(&self) -> Option<u32> {
        match *self {
            Self::Bed { channel, .. } => Some(bed_channel_id(channel)),
            Self::Isf { .. } | Self::Channel { .. } => None,
            Self::Dynamic { index } => u32::try_from(index).ok()?.checked_add(FIRST_OBJECT_ID),
        }
    }
}

/// Configuration delivered before the first payload or PCM block.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct ObjectConfig {
    /// The coding, which says what a unit is.
    pub codec: ObjectCodec,
    /// Samples a second of every column.
    pub sample_rate: u32,
    /// Zero-based section of the delivery: always zero, as a call delivers
    /// one.
    pub section: u64,
    /// First sample of this section on the delivered PCM axis: always zero, as
    /// a call delivers one.
    pub first_sample: u64,
    /// PCM samples to a sample of the OAMD clock: 2 for TrueHD at 88.2 and
    /// 96 kHz, else 1. Block offsets and ramp lengths of a payload are
    /// multiplied by it. The `block_offset_factor` of an OAMD block is another
    /// number, which counts steps of 32 samples: the block begins at
    /// [`OamdRef::first_sample`] + 32 × the factor of the block × this one, and
    /// its ramp lasts `ramp_duration` × this one.
    pub block_offset_factor: u32,
    /// A row contains one sample for each of these identities, in this order:
    /// the columns of the programme, and behind them those of the channels a
    /// stream begins with ([`ObjectColumn::Channel`]).
    pub columns: Vec<ObjectColumn>,
}

impl ObjectConfig {
    /// A new timeline for the payloads of this programme, each call another:
    /// on the clock of the PCM, and passing over a first payload that is
    /// broken and describes another number of columns
    /// ([`Timeline::set_columns`]).
    ///
    /// [`Timeline::push`] takes a payload with its [`OamdRef::base_sample`]
    /// and its [`OamdRef::container_offset`], two arguments, and adds the
    /// offsets itself. [`OamdRef::first_sample`] has them already: given as
    /// the base, it would place the updates late by every offset. The events
    /// have the ids of [`ObjectColumn::element_id`].
    #[must_use]
    pub fn timeline(&self) -> Timeline {
        let mut timeline = Timeline::new(false);
        if self.codec == ObjectCodec::TrueHd {
            timeline.set_truehd_rate(self.sample_rate);
        }
        timeline.set_columns(self.programme_columns());
        timeline
    }

    fn programme_columns(&self) -> usize {
        let channels = self.columns.iter().rev();
        let channels = channels.take_while(|c| matches!(c, ObjectColumn::Channel { .. }));
        self.columns.len() - channels.count()
    }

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

    fn new(
        codec: ObjectCodec,
        sample_rate: u32,
        programme: &Program,
        channels: &[BedChannel],
    ) -> Self {
        let channels = channels.iter();
        let channels = channels.map(|&channel| ObjectColumn::Channel { channel });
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
            columns: Self::columns_for(programme).chain(channels).collect(),
        }
    }
}

/// CRC status of the E-AC-3 syncframe selected to carry object metadata, the
/// carrier.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum CarrierCrc {
    /// The checksum holds.
    Valid,
    /// The checksum fails and the frame was not concealed.
    Failed,
    /// The checksum fails or the header does not read, and the frame was
    /// concealed ([`OnCrcError::Conceal`]): the group has no metadata.
    Concealed,
}

/// One successfully parsed payload. Repeated and unmatched updates are included.
#[derive(Debug, Clone, Copy)]
#[non_exhaustive]
pub struct OamdRef<'a> {
    /// Zero-based access unit or frame group, as appropriate to the codec.
    pub unit: u64,
    /// Zero-based OAMD payload index in that unit or group, in source order.
    /// A payload that does not parse can leave its number out.
    pub ordinal: usize,
    /// First sample of the unit or group on the delivered PCM axis, before
    /// either metadata offset is applied. For JOC the PCM from there on can
    /// arrive with later groups.
    pub base_sample: u64,
    /// Raw container offset in samples, before any TrueHD double-rate
    /// rounding. It is in `first_sample` already and is not added again.
    pub container_offset: u32,
    /// Effective payload start on the delivered PCM axis: the base with the
    /// container offset and the OAMD sample offset. The offsets of the blocks
    /// of the payload count from here
    /// ([`ObjectConfig::block_offset_factor`]).
    pub first_sample: u64,
    /// The payload as it was parsed, with its own units: positions, gains and
    /// ramps as [`oadec_emdf::oamd`] describes them.
    pub payload: &'a Oamd,
    /// The checksum of the carrier for E-AC-3; `None` for TrueHD.
    pub carrier_crc: Option<CarrierCrc>,
    /// Every element fit within its declared size.
    pub size_ok: bool,
    /// Number of leading programme columns shared with the PCM: that of
    /// [`ObjectConfig::columns`], each [`ObjectColumn::Channel`] left out,
    /// where the payload describes this programme.
    pub matched_columns: usize,
}

/// PCM rows in stream column order, with signed 24-bit values stored in i32:
/// full scale is 8 388 608, and decoded values are clipped to -8 388 608 to
/// 8 388 607. How many rows a block has is not promised.
#[derive(Debug, Clone, Copy)]
#[non_exhaustive]
pub struct ObjectBlock<'a> {
    /// Access unit or JOC group that released this block. The JOC synthesis
    /// delay can cause a group to release rows belonging to earlier groups.
    pub unit: u64,
    /// Absolute sample index on the delivered PCM axis. Gaps do not advance it.
    pub first_sample: u64,
    /// Rows, which are samples of each column. Never zero.
    pub frames: usize,
    /// Samples to a row, one for each of [`ObjectConfig::columns`].
    pub columns: usize,
    /// `frames` × `columns` samples, row after row: that of column `c` in row
    /// `n` is `pcm[n * columns + c]`.
    pub pcm: &'a [i32],
}

/// A configuration change that ended the delivery.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct ObjectStop {
    /// Zero-based access unit or frame group of the change, whose metadata and
    /// PCM are not delivered.
    pub unit: u64,
    /// Its first byte in the input, from zero.
    pub offset: u64,
    /// What changed.
    pub reason: ObjectStopReason,
}

/// Which part of a programme would have to be reconfigured to continue.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ObjectStopReason {
    /// The sampling frequency.
    SampleRate,
    /// The number, the kind or the order of the columns.
    Columns,
    /// The channels the JOC objects are made of, or how many objects there
    /// are.
    JocMapping,
    /// The JOC objects of an E-AC-3 programme end, and its channels go on
    /// alone.
    JocEnded,
    /// Another part of the configuration of a TrueHD stream that a decoder has
    /// to start again for.
    TrueHdConfiguration,
    /// The TrueHD stream goes on without presentation 3.
    TrueHdPresentationGone,
}

/// Timing, integrity and configuration reports.
///
/// A `unit` is the zero-based access unit or frame group the finding is about,
/// one past the last for what follows the last. A `first_sample` is the
/// samples delivered when it is told. A variant with fields can gain some, so
/// another crate matches it with `..`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ObjectFinding<'a> {
    /// The clocks of a TrueHD stream jump at this access unit, at a seamless
    /// branch or at a place that is none.
    #[non_exhaustive]
    Branch {
        /// The access unit after the jump.
        unit: u64,
        /// Its place on the delivered PCM axis.
        first_sample: u64,
        /// The jump and how it was judged.
        branch: Branch,
    },
    /// A TrueHD access unit that repeats the one before it, as at a seamless
    /// branch. It delivers neither metadata nor PCM.
    #[non_exhaustive]
    Duplicate {
        /// The repeated access unit.
        unit: u64,
        /// Where it would have been on the delivered PCM axis.
        first_sample: u64,
    },
    /// A late access unit in the interval closed by a restart, stop or EOF. One
    /// that is told as the [`Branch::delivery_shortfall`] of the jump at that
    /// restart is not told here as well.
    #[non_exhaustive]
    MissedOutput {
        /// The samples delivered when this is told, which is not where the
        /// late unit is.
        first_sample: u64,
        /// The late unit, and by how many samples it was late.
        shortfall: TimingShortfall,
    },
    /// Skipped bytes and the known duration of the gap, if available. Zero
    /// bytes denotes a discontinuity that the TrueHD clocks or the sequence
    /// counter of the JOC payloads show.
    #[non_exhaustive]
    Gap {
        /// The unit after the gap.
        unit: u64,
        /// The samples delivered when this is told; the axis goes on without
        /// the gap. For TrueHD that is the place of the gap. For JOC it is
        /// behind the place, which is `at_sample`, as the synthesis still
        /// holds samples of the groups before it and the silence a stream
        /// begins with may not be delivered yet.
        first_sample: u64,
        /// The first byte skipped, or of the unit after the gap where no
        /// bytes were.
        offset: u64,
        /// Bytes skipped.
        bytes: u64,
        /// Samples of each column that are missing, at the rate of the
        /// stream; `None` where that is not known.
        samples: Option<u32>,
        /// The place of the gap on the delivered PCM axis: the first sample of
        /// `unit`, which is the [`OamdRef::base_sample`] of its metadata where
        /// it brings any. Behind the last unit it is the samples delivered,
        /// none where no programme was opened. At
        /// the unit a JOC delivery stops before, the axis ends 256 samples
        /// short of it, the delay of the decoder.
        at_sample: u64,
    },
    /// The carrier of an E-AC-3 frame group, told for every group, the sound
    /// ones too.
    #[non_exhaustive]
    CarrierCrc {
        /// The frame group.
        unit: u64,
        /// Its checksum, and what was done about it.
        status: CarrierCrc,
    },
    /// The first objects behind the channels alone a stream begins with
    /// ([`ObjectStreamOptions::leading_channels`]), told before the metadata
    /// that places them. It is told once, but for damaged payloads with more
    /// channels alone behind them: the objects then begin again after those.
    /// The columns cross over by themselves, in 256 samples from here on. The
    /// objects have been silent and nowhere: their first states hold at once,
    /// without the ramp a renderer begins with, and nothing said of the
    /// elements before this holds, their trims and bed distribution among it.
    /// A [`Timeline`] forgets what it had with `timeline.current.clear()`.
    #[non_exhaustive]
    ObjectsBegin {
        /// The frame group with that metadata.
        unit: u64,
        /// Where the objects begin on the delivered PCM axis: the first block
        /// of that metadata.
        at_sample: u64,
    },
    /// Damage that was decoded around or concealed. Its samples are delivered
    /// as the decoder gives them. Groups of channels alone that the delivery
    /// has as silence, behind damage before the first objects, are told so too,
    /// once and of the group the objects come in with.
    #[non_exhaustive]
    Damaged {
        /// The damaged access unit or frame group.
        unit: u64,
        /// Units, frames or payloads with this damage. Never zero.
        count: u64,
        /// The damage in words, for a person: the wording can change.
        reason: &'static str,
    },
    /// The change that ends the delivery, the last event of all.
    ConfigChange(&'a ObjectStop),
}

/// An event borrowed for the duration of the callback.
#[derive(Debug, Clone, Copy)]
#[non_exhaustive]
pub enum ObjectEvent<'a> {
    /// The columns and the rate, once, before any metadata and PCM.
    Opened(&'a ObjectConfig),
    /// Something about the stream that is no metadata and no sound. It can
    /// come before `Opened`, also where there turns out to be no programme.
    Finding(ObjectFinding<'a>),
    /// An OAMD payload.
    Metadata(OamdRef<'a>),
    /// Samples of every column.
    Pcm(ObjectBlock<'a>),
}

/// Receives one programme synchronously. Returning an error stops all callbacks.
///
/// A method added later has a body of its own, so a sink goes on compiling.
pub trait ObjectSink {
    /// Takes one event, on the thread that called [`decode_object_reader`].
    /// The next bytes are read once this returns, and what the event borrows
    /// is not there any more: a sink copies what it keeps.
    ///
    /// # Errors
    /// Whatever ends the delivery for the receiver. It comes back as
    /// [`ObjectError::Sink`].
    fn on_event(&mut self, event: ObjectEvent<'_>) -> SinkResult;
}

/// Totals for the portion of the programme delivered.
///
/// `samples` and `payloads` count what the sink was given.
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

/// How a delivery without an error ended.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum ObjectEnd {
    /// The input was read to its end. That says nothing of its conformance:
    /// [`ObjectStats::errors`] counts what was found.
    Complete(ObjectStats),
    /// The configuration changed. All metadata and PCM before the change
    /// were delivered, and none of the unit of the change or after it. The
    /// variant can gain fields, so another crate matches it with `..`.
    #[non_exhaustive]
    Stopped {
        /// Totals up to the change.
        stats: ObjectStats,
        /// The change, as [`ObjectFinding::ConfigChange`] told it.
        change: ObjectStop,
    },
}

/// Why a delivery failed. What was delivered before stands; what the decoder
/// still held is not delivered.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum ObjectError {
    /// The input has no object programme, or begins without one.
    #[error("the input has no decodable object programme")]
    NoObjects,
    /// Under [`ObjectStreamOptions::leading_channels`]: the stream begins with
    /// channels alone, and no objects have come in what is held of it.
    #[error("no objects come in the first 64 MiB of a stream that begins with channels alone")]
    ObjectsTooFar,
    /// The start of the stream contradicts itself on its columns.
    #[error("the object PCM width or metadata column assignments disagree with the programme")]
    ColumnMismatch,
    /// The reader failed.
    #[error("object stream I/O: {0}")]
    Io(#[source] io::Error),
    /// The error the sink returned.
    #[error("the object sink stopped: {0:#}")]
    Sink(#[source] anyhow::Error),
    /// The stream cannot be decoded on.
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
    let leading = options.leading_channels && input.codec() == Codec::Ac3;
    let leading = leading.then(|| Box::new(Leading::new(options.on_crc_error.unwrap_or_default())));
    let mut stage = ObjectStage {
        decoder,
        leading,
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

    pub(crate) fn programme(&self) -> Option<&Program> {
        self.programme.as_ref()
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

    /// Tells a gap whose place is where the delivery is.
    pub(crate) fn gap(
        &mut self,
        unit: u64,
        offset: u64,
        bytes: u64,
        samples: Option<u32>,
    ) -> anyhow::Result<()> {
        self.gap_at(self.samples(), unit, offset, bytes, samples)
    }

    pub(crate) fn gap_at(
        &mut self,
        at_sample: u64,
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
            at_sample,
        })
    }

    pub(crate) fn open(
        &mut self,
        codec: ObjectCodec,
        rate: u32,
        programme: Program,
        channels: &[BedChannel],
    ) -> anyhow::Result<()> {
        let config = ObjectConfig::new(codec, rate, &programme, channels);
        if config.programme_columns() == 0 {
            return Err(ObjectError::NoObjects.into());
        }
        self.timeline = config.timeline();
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
            // one of another programme says nothing of this one, and is not
            // the first the timeline takes; for TrueHD a sound one can have
            // more elements or fewer behind the columns
            let own = self.programme.as_ref().expect("configuration opened");
            let others = names_programme(&p.oamd, pcm.programme_columns())
                && match pcm.codec {
                    ObjectCodec::TrueHd => damf::same_columns(own, &programme, false).is_err(),
                    ObjectCodec::Eac3Joc => !own.is_of(&p.oamd.program),
                };
            // every payload an object decode counts as an error, once
            let pushed = if others {
                Err(ProgramError::ProgramChanged(String::new()))
            } else {
                self.timeline
                    .push(&p.oamd, base, u64::from(p.offset), |_| {})
            };
            if let Err(e) = pushed {
                let reason = match e {
                    ProgramError::NoObjectElement => "incomplete OAMD payload",
                    ProgramError::BrokenFirst { .. } => {
                        "damaged OAMD payload before the first of the programme"
                    }
                    ProgramError::ProgramChanged(_) => {
                        "OAMD does not match the active metadata programme"
                    }
                };
                self.damaged(unit, 1, reason)?;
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
    /// Holds an E-AC-3 stream until it is known how it begins.
    leading: Option<Box<Leading>>,
    delivery: Delivery<'a>,
}

impl ObjectStage<'_> {
    /// Delivers what was held of the stream.
    fn play_leading(&mut self) -> anyhow::Result<()> {
        match (self.leading.take(), &mut self.decoder) {
            (Some(leading), ObjectDecoder::Joc(stream)) => leading.play(stream, &mut self.delivery),
            _ => Ok(()),
        }
    }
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
                if let Some(leading) = &mut self.leading {
                    return match leading.frame(&input, unit.crc)? {
                        true => self.play_leading(),
                        false => Ok(()),
                    };
                }
                stream.take(&input, &mut self.delivery)
            }
            _ => unreachable!("the stage and framer follow the same codec"),
        }
    }

    fn lost(&mut self, frame: &LostFrame<'_>) -> anyhow::Result<()> {
        if let Some(leading) = &mut self.leading {
            return match leading.lost(frame)? {
                true => self.play_leading(),
                false => Ok(()),
            };
        }
        if let ObjectDecoder::Joc(stream) = &mut self.decoder {
            stream.lost(&frame.input(), &mut self.delivery)?;
        }
        Ok(())
    }

    fn gap(&mut self, gap: &Ac3Gap) {
        if let Some(leading) = &mut self.leading {
            return leading.gap(*gap);
        }
        if let ObjectDecoder::Joc(stream) = &mut self.decoder {
            stream.gap(*gap);
        }
    }

    fn finish(&mut self, end: &PassEnd) -> anyhow::Result<()> {
        if let Some(leading) = &mut self.leading {
            leading.finish()?;
            self.play_leading()?;
        }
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
        // the receiver, but cannot establish a new column assignment. The
        // first can where the timeline takes the programme of it; behind it,
        // one that is whole.
        for p in payloads.iter().filter(|_| extra_errors == 0) {
            let establishes = if self.saw_metadata {
                damf::is_whole(&p.oamd) && p.oamd.object_element().is_some()
            } else {
                names_programme(&p.oamd, active.elements())
            };
            if !establishes {
                continue;
            }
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
                &[],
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

    /// The channels ahead of the objects are no programme: without an element
    /// there is nothing to open.
    #[test]
    fn r21_p8b_channels_ahead_are_no_programme() {
        struct Unopened;
        impl ObjectSink for Unopened {
            fn on_event(&mut self, event: ObjectEvent<'_>) -> SinkResult {
                panic!("{event:?}")
            }
        }
        let none = Program {
            beds: Vec::new(),
            isf_index: None,
            isf_objects: 0,
            dynamic_objects: 0,
        };
        let mut sink = Unopened;
        let mut delivery = Delivery::new(&mut sink);
        let end = delivery.open(ObjectCodec::Eac3Joc, 48_000, none, &[BedChannel::L]);
        let end = end.unwrap_err().downcast::<ObjectError>();
        assert!(matches!(end, Ok(ObjectError::NoObjects)), "{end:?}");
    }
}
