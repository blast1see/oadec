//! One pass over a TrueHD stream collecting what `info` and `verify` report.

use std::collections::BTreeMap;
use std::io::{self, Write};

use anyhow::Result;
use oadec_emdf::container;
use oadec_truehd::damage::{DamageTracker, Region, Scope, scope_of};
use oadec_truehd::sync::{FLAGS_RESERVED, SUBSTREAM_INFO_RESERVED, SYNC_FBB, substream_layout};
use oadec_truehd::{
    AccessUnit, ExtraKind, Gap, Location, MajorSync, ParserState, RestartHeader, RuleId,
    SampleBuffer, Segment, StreamConfig, StreamTiming, Tally, TimingModel, Unit,
};
use serde::Serialize;

use crate::input::{self, PassSummary};
use crate::source::Source;

/// Integrity counters (all should be zero for a conformant stream).
#[derive(Debug, Clone, Copy, Default, Serialize)]
pub struct Failures {
    pub header_parity: u64,
    pub major_sync_crc: u64,
    pub major_sync_signature: u64,
    pub framing_errors: u64,
    pub extra_header_parity: u64,
    pub extra_truncated: u64,
    pub extra_evolution_parity: u64,
    pub extra_padding_nonzero: u64,
    pub evolution_container_errors: u64,
    /// Object Audio Metadata payloads that would not parse.
    ///
    /// The scanner used to count payload ids and bytes and never read one, so
    /// `verify` called a stream clean while `decode --format damf` exited 7 on
    /// the same file and told the reader that `verify` reported the same
    /// faults. Thirteen of 198 library titles carry a truncated element in
    /// their first access unit -- `truehdd` warns about the same one -- and the
    /// two commands disagreed about every one of them.
    pub oamd_errors: u64,
    pub resyncs: u64,
    pub skipped_bytes: u64,
    pub trailing_bytes: u64,
    pub config_changes: u64,
    /// Timing jumps that were not valid seamless branches.
    pub invalid_branches: u64,
    /// Segments that failed to parse (syntax errors, restart header CRC, ranges).
    pub substream_errors: u64,
    /// Blocks whose data bit count differed from `block_data_bits`.
    pub block_data_bits: u64,
    /// Segments whose parity byte did not match.
    pub segment_parity: u64,
    /// Segments whose CRC byte did not match.
    pub segment_crc: u64,
    /// Segments that did not end exactly at their end pointer.
    pub segment_end: u64,
    /// Segments whose blocks did not add up to one access unit of samples.
    pub sample_count: u64,
    /// Directory `restart_nonexistent` flags contradicting the segment.
    pub restart_flag: u64,
    /// Termination words whose last 13 bits were neither `0x1234` nor a zero-sample count.
    pub terminator_tail: u64,
    /// Segments with room for a termination word that held something else.
    pub unexpected_tail: u64,
}

impl Failures {
    /// Adds `magnitude` to the counter of `rule`, if the rule had one before
    /// rules had names (`RuleInfo::legacy_counter`), or, for
    /// `evo.protection_truncated`, the counter of `evo.container`, under
    /// which the frame was counted before round 7 gave it a name of its own
    /// and under which `decode` still counts it. The catalog gives one
    /// counter to one rule, so the second rule of the counter is here.
    pub fn bump(&mut self, rule: RuleId, magnitude: u64) {
        let slot = match rule {
            RuleId::AuHeaderParity => &mut self.header_parity,
            RuleId::SyncCrc => &mut self.major_sync_crc,
            RuleId::SyncSignature => &mut self.major_sync_signature,
            RuleId::AuFraming => &mut self.framing_errors,
            RuleId::ExtraHeaderParity => &mut self.extra_header_parity,
            RuleId::ExtraTruncated => &mut self.extra_truncated,
            RuleId::ExtraParity => &mut self.extra_evolution_parity,
            RuleId::ExtraPadding => &mut self.extra_padding_nonzero,
            RuleId::EvoContainer | RuleId::EvoProtectionTruncated => {
                &mut self.evolution_container_errors
            }
            RuleId::EvoOamd => &mut self.oamd_errors,
            RuleId::SyncResync => &mut self.resyncs,
            RuleId::SyncSkippedBytes => &mut self.skipped_bytes,
            RuleId::SyncTrailingBytes => &mut self.trailing_bytes,
            RuleId::ConfigChanged => &mut self.config_changes,
            RuleId::TimingInvalidBranch => &mut self.invalid_branches,
            RuleId::SegmentSyntax => &mut self.substream_errors,
            RuleId::BlockDataBits => &mut self.block_data_bits,
            RuleId::SegmentParity => &mut self.segment_parity,
            RuleId::SegmentCrc => &mut self.segment_crc,
            RuleId::SegmentEndPointer => &mut self.segment_end,
            RuleId::SegmentSampleCount => &mut self.sample_count,
            RuleId::AuRestartFlag => &mut self.restart_flag,
            RuleId::SegmentTerminator => &mut self.terminator_tail,
            RuleId::SegmentUnexpectedTail => &mut self.unexpected_tail,
            _ => return,
        };
        *slot += magnitude;
    }

    /// Whether every counter is zero.
    #[must_use]
    pub fn is_clean(&self) -> bool {
        self.header_parity == 0
            && self.major_sync_crc == 0
            && self.major_sync_signature == 0
            && self.framing_errors == 0
            && self.extra_header_parity == 0
            && self.extra_truncated == 0
            && self.extra_evolution_parity == 0
            && self.extra_padding_nonzero == 0
            && self.evolution_container_errors == 0
            && self.oamd_errors == 0
            && self.resyncs == 0
            && self.skipped_bytes == 0
            && self.trailing_bytes == 0
            && self.config_changes == 0
            && self.invalid_branches == 0
            && self.substream_errors == 0
            && self.block_data_bits == 0
            && self.segment_parity == 0
            && self.segment_crc == 0
            && self.segment_end == 0
            && self.sample_count == 0
            && self.restart_flag == 0
            && self.terminator_tail == 0
            && self.unexpected_tail == 0
    }
}

/// The line `verify` and `info` print for elements whose declared size is not theirs.
/// Files what an Object Audio Metadata payload that parsed was read on past:
/// a syntax version other than 0, and reserved codes. Both are warnings, and
/// neither is a fault of the stream.
pub(crate) fn note_read_on(diag: &mut Diagnostics, at: Location, oamd: &oadec_emdf::oamd::Oamd) {
    if !oamd.version_is_known() {
        diag.add(RuleId::EvoOamdVersion, at, 1, || {
            format!("oa_md_version_bits {}", oamd.version)
        });
    }
    let reserved = oamd.reserved_values();
    if !reserved.is_empty() {
        diag.add(RuleId::EvoOamdReservedValue, at, 1, || {
            reserved_text(reserved)
        });
    }
    let texts = unread_texts(oamd);
    if let Some(text) = texts.unknown {
        diag.add(RuleId::EvoOamdUnknownElement, at, 1, || text);
    }
    if let Some(text) = texts.unread {
        diag.add(RuleId::EvoOamdUnreadElement, at, 1, || text);
    }
    if let Some(text) = texts.padding {
        diag.add(RuleId::EvoOamdPadding, at, 1, || text);
    }
}

/// What an `evo.oamd_reserved_value` or `oamd.reserved_value` finding says of its payload: the two
/// counts of round 6 always, as they were, and each count round 7 adds
/// when it is not 0.
pub(crate) fn reserved_text(r: oadec_emdf::oamd::ReservedValues) -> String {
    let mut text = format!(
        "{} updates of object_size_idx 3 (table 17), {} blocks of object_div_mode 3 (table 40)",
        r.sizes, r.divergences
    );
    for (n, what) in [
        (
            r.trim_codes,
            "trim values of a reserved code (tables 36 and 37)",
        ),
        (
            r.global_trim_modes,
            "trim elements of global_trim_mode 3 (table 33)",
        ),
        (r.divergence_codes, "blocks of object_div_code 0 (table 42)"),
        (r.zones, "updates of zone_constraints_idx 6 or 7 (table 20)"),
        (
            r.positions,
            "updates of position code 63, read as the wall (clauses 5.6.1.1.8 and 5.6.1.1.9)",
        ),
    ] {
        if n > 0 {
            text.push_str(&format!(", {n} {what}"));
        }
    }
    text
}

/// What the three round 7 findings of a payload say, each when it has
/// something to say, under `evo.oamd_` or `oamd.`: its elements of a reserved
/// id (`unknown_element`), the elements no output reads (`unread_element`),
/// and padding or trim reserved bits that are not zero (`padding`). One finding of
/// each per payload, whatever it carries.
pub(crate) struct UnreadTexts {
    pub unknown: Option<String>,
    pub unread: Option<String>,
    pub padding: Option<String>,
}

/// See [`UnreadTexts`].
pub(crate) fn unread_texts(oamd: &oadec_emdf::oamd::Oamd) -> UnreadTexts {
    use oadec_emdf::oamd::Element;
    let u = oamd.unread_elements();
    let unknown = (!u.unknown.is_empty()).then(|| {
        let ids: Vec<String> = u
            .unknown
            .iter()
            .map(|e| {
                let bytes = if e.size_bytes == 1 { "byte" } else { "bytes" };
                format!(
                    "{} ({} {bytes}, discard {})",
                    e.id,
                    e.size_bytes,
                    u8::from(e.discard_unknown)
                )
            })
            .collect();
        format!(
            "element ids {} kept unread; ETSI TS 103 420 V1.2.1 table 26 reserves them",
            ids.join(", ")
        )
    });
    let mut parts: Vec<(usize, String)> = Vec::new();
    for e in &u.unread_extended {
        let after = oamd.elements[..e.index]
            .iter()
            .any(|x| matches!(x.element, Element::Object(_)));
        parts.push((
            e.index,
            if after {
                "an extended object element after a second object element, kept unread".to_string()
            } else {
                "an extended object element with no object element before it, kept unread"
                    .to_string()
            },
        ));
    }
    for e in &u.repeated {
        parts.push((
            e.index,
            format!("a second element of id {}, kept unread", e.id),
        ));
    }
    for e in &u.alternate_ids {
        parts.push((
            e.index,
            format!(
                "read with alternate_object_data_id_idx {}, which table 27 reserves",
                e.alternate_id.unwrap_or(0)
            ),
        ));
    }
    // each element says whether it was kept unread: one read with a
    // reserved alternate id was read (round 7 fix, P2)
    parts.sort_by_key(|(index, _)| *index);
    let unread = (!parts.is_empty()).then(|| {
        let parts: Vec<String> = parts
            .iter()
            .map(|(index, what)| format!("element {index}: {what}"))
            .collect();
        parts.join("; ")
    });
    let mut fill: Vec<String> = u
        .nonzero_padding
        .iter()
        .map(|e| format!("element {}: padding that is not zero", e.index))
        .collect();
    if u.nonzero_trailing_padding {
        fill.push("padding after the last element that is not zero".to_string());
    }
    if u.nonzero_trim_reserved > 0 {
        fill.push(format!(
            "{} trim elements with reserved bits that are not zero",
            u.nonzero_trim_reserved
        ));
    }
    let padding = (!fill.is_empty()).then(|| {
        format!(
            "{} (clause 5.6.4.14: padding is zero bits)",
            fill.join("; ")
        )
    });
    UnreadTexts {
        unknown,
        unread,
        padding,
    }
}

pub(crate) fn print_stale_sizes(count: u64, out: &mut dyn Write) -> io::Result<()> {
    if count > 0 {
        writeln!(
            out,
            "                   {count} elements declare a size that is not theirs; their content is complete and was read (docs/oamd.md)"
        )?;
    }
    Ok(())
}

/// Timing model statistics.
#[derive(Debug, Clone, Default, Serialize)]
pub struct TimingStats {
    /// Access units whose input timing jumped.
    pub input_jumps: u64,
    /// Restart headers whose output timing was not the expected one.
    pub output_jumps: u64,
    /// Jumps judged to be valid seamless branches.
    pub valid_branches: u64,
    /// Jumps that were not valid branches (the stream restarts there).
    pub invalid_branches: u64,
    /// Restart headers repeating the previous output timing (duplicate candidates).
    pub duplicate_candidates: u64,
    /// Peak data rate changes at major syncs.
    pub peak_rate_changes: u64,
    /// The first jumps: access unit, advance before and after, conditions met.
    pub branches: Vec<BranchReport>,
}

/// One judged jump.
#[derive(Debug, Clone, Serialize)]
pub struct BranchReport {
    pub unit: u64,
    pub input_jump: bool,
    pub output_jump: bool,
    /// The major sync of that access unit declared a new peak data rate, which
    /// a stream may do at a branch and nowhere else.
    pub rate_change: bool,
    pub prev_advance: u32,
    pub advance: u32,
    pub valid: bool,
    pub advance_step: bool,
    pub fifo_duration: bool,
    pub within_75ms: bool,
    pub data_rate: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub first_suspect_unit: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shortfall_samples: Option<u32>,
}

/// Extra-data statistics.
#[derive(Debug, Clone, Default, Serialize)]
pub struct ExtraStats {
    pub units_with_extra: u64,
    pub padding_blocks: u64,
    pub opaque_blocks: u64,
    pub evolution_blocks: u64,
    pub evolution_frames: u64,
    /// Object Audio Metadata payloads that parsed, and the two fields of them
    /// that no real stream has ever been seen to carry: gains other than unity
    /// by decibel value, mutes counted apart because an inactive object's
    /// default *is* a mute, and updates with a non-zero size.
    pub oamd_ok: u64,
    /// Elements whose declared size is not theirs: read all the same, because the
    /// content is complete, and said here because it is not what the size claims.
    pub oamd_stale_sizes: u64,
    pub oamd_gains_db: BTreeMap<String, u64>,
    pub oamd_muted_updates: u64,
    pub oamd_sized_updates: u64,
    /// Payload id -> occurrences.
    pub payload_ids: BTreeMap<u32, u64>,
    /// Payload id -> total bytes.
    pub payload_bytes: BTreeMap<u32, u64>,
    pub protected_frames: u64,
    /// The key identifiers and protection words the Evolution frames declare.
    pub protection: crate::protection::ProtectionStats,
}

/// What the first restart header of a substream declared.
#[derive(Debug, Clone, Serialize)]
pub struct RestartSummary {
    pub sync_word: String,
    pub min_chan: u8,
    pub max_chan: u8,
    pub max_matrix_chan: u8,
    pub error_protect: bool,
}

/// Per-substream statistics.
#[derive(Debug, Clone, Default, Serialize)]
pub struct SubstreamStats {
    pub segments: u64,
    /// Segments skipped because no restart header had been seen yet (or since an error).
    pub skipped: u64,
    pub restart_headers: u64,
    /// Restart sync word -> occurrences.
    pub sync_words: BTreeMap<String, u64>,
    pub first_restart: Option<RestartSummary>,
    pub blocks: u64,
    pub max_blocks_per_segment: u64,
    pub protected_blocks: u64,
    pub matrixing_blocks: u64,
    pub interpolated_blocks: u64,
    pub max_primitive_matrices: u64,
    pub terminated_segments: u64,
    pub zero_sample_segments: u64,
    pub crc_segments: u64,
}

/// Everything learned in one pass.
#[derive(Debug, Clone, Serialize)]
pub struct Scan {
    pub file: String,
    pub file_bytes: u64,
    pub units: u64,
    pub major_syncs: u64,
    pub max_major_sync_interval: u64,
    pub min_unit_bytes: usize,
    pub max_unit_bytes: usize,
    pub total_unit_bytes: u64,
    pub first_input_timing: Option<u16>,
    pub last_input_timing: Option<u16>,
    pub first_unit_offset: Option<u64>,
    #[serde(skip)]
    pub first_major_sync: Option<MajorSync>,
    /// The last major sync, which says which channels the channels of each
    /// presentation are (round 8, K10).
    #[serde(skip)]
    last_major_sync: Option<MajorSync>,
    /// `max_matrix_chan` of the last restart header of each substream.
    #[serde(skip)]
    matrix_chans: [Option<u8>; 4],
    /// The access unit `config.changed` was last filed at: one finding a
    /// unit, whatever changed in it.
    #[serde(skip)]
    changed_at: Option<u64>,
    /// Whether the first major sync of the stream begins with the sync word
    /// of the FBB syntax, whatever follows the word and whether or not it
    /// could be read: the word is what says which of the two syntaxes a
    /// stream is of. `None` before a major sync was met.
    #[serde(skip)]
    pub first_sync_is_fbb: Option<bool>,
    #[serde(skip)]
    pub config: Option<StreamConfig>,
    #[serde(skip)]
    parser: Option<ParserState>,
    #[serde(skip)]
    buffer: Box<SampleBuffer>,
    #[serde(skip)]
    timing: Option<TimingModel>,
    /// How far the output timing of the last restart header of the unit
    /// being read is from the one the units before it imply.
    #[serde(skip)]
    output_delta: Option<u16>,
    /// Access units since the last restart header that could not be read,
    /// which the timing model was not given.
    #[serde(skip)]
    unread_units: u16,
    /// Where access units are missing.
    #[serde(skip)]
    pub missing: crate::missing::MissingList,
    /// The places at which access units are missing right before one that has
    /// no restart header, and what rests on them.
    #[serde(skip)]
    pub(crate) suspect: crate::burst::Places,
    pub timing_stats: TimingStats,
    pub crc_present_units: [u64; 4],
    pub drc_updates: [u64; 4],
    pub substreams: [SubstreamStats; 4],
    pub extra: ExtraStats,
    pub failures: Failures,
    pub first_error: Option<String>,
    /// DVD-Audio (FBB) sync patterns met inside this TrueHD stream and passed
    /// over. Not a fault by itself: the damage that exposed one is counted
    /// where it was found.
    pub foreign_syncs: u64,
    /// The parts of the syntax the stream is coded with, by name: what
    /// [`oadec_truehd::Census::tools`] makes of the census below.
    pub coverage: Vec<&'static str>,
    /// How often each element of the syntax occurs, and with which values.
    /// `verify --census` prints it.
    #[serde(skip)]
    pub census: oadec_truehd::Census,
    /// Every finding of the pass, by rule, with where each rule fired, and
    /// the damage regions they add up to.
    #[serde(skip)]
    pub diag: Diagnostics,
    /// The object programme the first major sync declares, for the metadata
    /// to be held to.
    #[serde(skip)]
    program_from_sync: Option<oadec_spatial::Program>,
    /// What an object decode asks of every payload, asked here too.
    #[serde(skip)]
    payloads: oadec_spatial::PayloadCheck,
    /// What each unit puts into the decoder buffer, kept when asked for.
    #[serde(skip)]
    pub layouts: Option<Vec<oadec_truehd::buffer::UnitLayout>>,
    /// The decoder buffer, unit by unit.
    #[serde(skip)]
    pub fifo: Option<oadec_truehd::buffer::BufferModel>,
}

/// The findings of a pass and the damage they describe.
#[derive(Debug, Clone, Default)]
pub struct Diagnostics {
    /// Every finding, by rule.
    pub tally: Tally,
    /// The stretches the findings made untrustworthy (after the pass).
    pub regions: Vec<Region>,
    /// Regions beyond the ones kept, counted only.
    pub regions_overflow: u64,
    damage: DamageTracker,
    /// Substreams of the stream, for faults that damage all of them.
    substreams: u8,
}

impl Diagnostics {
    fn new(max_per_rule: usize) -> Self {
        Self {
            tally: Tally::new(max_per_rule),
            ..Self::default()
        }
    }

    /// Records a finding, and the damage it does if it does any.
    fn add(
        &mut self,
        rule: RuleId,
        at: Location,
        magnitude: u64,
        message: impl FnOnce() -> String,
    ) {
        if let Some(unit) = at.unit {
            self.damage
                .fault(unit, scope_of(rule, &at, self.substreams), rule);
        }
        self.tally.add(rule, at, magnitude, message);
    }
}

/// Counts a fault under the counter its rule had before rules had names, and
/// records it as a finding: one call, so the two cannot drift apart.
fn fault(
    failures: &mut Failures,
    diag: &mut Diagnostics,
    rule: RuleId,
    at: Location,
    message: impl FnOnce() -> String,
) {
    failures.bump(rule, 1);
    diag.add(rule, at, 1, message);
}

/// The rule a finding of the buffer model falls under.
fn excess_rule(excess: &oadec_truehd::buffer::Excess) -> RuleId {
    use oadec_truehd::buffer::Excess;
    match excess {
        Excess::SubstreamDepth { .. } => RuleId::BufferSubstreamDepth,
        Excess::StreamDepth { .. } => RuleId::BufferStreamDepth,
        Excess::LatencyOver75ms { .. } => RuleId::BufferLatencyOver75ms,
        Excess::LatencyUnderFrame { .. } => RuleId::BufferLatencyUnderFrame,
        Excess::RateOverDeclared { .. } => RuleId::RateOverDeclaredPeak,
        Excess::RateOverCeiling { .. } => RuleId::RateOverCeiling,
        Excess::LatencyNotConstant { .. } => RuleId::BufferLatencyNotConstant,
    }
}

/// A finding of the buffer model, in words.
fn excess_text(excess: &oadec_truehd::buffer::Excess, fs: u32) -> String {
    use oadec_truehd::buffer::Excess;
    let ms = |samples: u64| samples as f64 * 1000.0 / f64::from(fs);
    match *excess {
        Excess::SubstreamDepth {
            substream,
            depth,
            allowed,
        } => format!("substream {substream} holds {depth} bytes, {allowed} allowed"),
        Excess::StreamDepth { depth } => {
            format!("the stream holds {depth} bytes, the buffer every decoder has is 120000")
        }
        Excess::LatencyOver75ms { samples } => {
            format!("{samples} samples ({:.1} ms) in the buffer", ms(samples))
        }
        Excess::LatencyUnderFrame { samples } => {
            format!("{samples} samples in the buffer, less than one frame")
        }
        Excess::RateOverDeclared { bps, declared } => {
            format!("delivered at {bps} bit/s, {declared} declared")
        }
        Excess::RateOverCeiling { bps } => format!("delivered at {bps} bit/s"),
        Excess::LatencyNotConstant { before, samples } => {
            format!("{samples} samples in the buffer, {before} the unit before")
        }
    }
}

/// The first presentation, carried under major sync `new`, whose channels
/// `new` assigns otherwise than `old` did (round 8, K10): its six, its eight,
/// the bed and the intermediate spatial format of its sixteen, or a
/// DVD-Audio assignment, read from the presentation whose substream makes
/// it, as the decoder reads them.
fn assignment_change(old: &MajorSync, new: &MajorSync) -> Option<usize> {
    let config = oadec_truehd::StreamConfig::from_major_sync(new).ok()?;
    (0..oadec_truehd::MAX_PRESENTATIONS).find(|&p| {
        let source = match config.presentations.kind(p) {
            oadec_truehd::PresentationKind::CopyOf(i) => i,
            _ => p,
        };
        config.presentations.is_carried(p)
            && oadec_truehd::ChannelLabel::presentation(old, source)
                != oadec_truehd::ChannelLabel::presentation(new, source)
    })
}

/// The place of access unit `index`, which begins at the offset of `unit`.
fn at_unit_of(index: u64, unit: &Unit) -> Location {
    Location::unit(index, unit.offset)
}

/// Whether a major sync at access unit `index` is one of the two a bitstream
/// may open with (Dolby, section 2.5): the first two units of the stream, or
/// the unit a branch joins a clip at and the one after it.
fn opens_a_bitstream(index: u64, mut branch_units: impl Iterator<Item = u64>) -> bool {
    index <= 1 || branch_units.any(|b| b == index || b + 1 == index)
}

/// What a later major sync changes of the first one, if anything `verify`
/// counts as a configuration change. The bits the description reserves are
/// no part of a configuration: the two low ones of `substream_info`, the two
/// before `extended_substream_info`, and the two of `format_info`.
fn config_change(first: &MajorSync, ms: &MajorSync) -> Option<String> {
    substream_change(first, ms).or_else(|| format_change(first, ms))
}

/// What a later major sync changes of the substreams of an earlier one: their
/// count, which presentation reads which, and the extended substream info.
fn substream_change(first: &MajorSync, ms: &MajorSync) -> Option<String> {
    if first.substreams != ms.substreams {
        Some(format!(
            "substreams {} -> {}",
            first.substreams, ms.substreams
        ))
    } else if substream_layout(first.substream_info, first.fbb.is_some())
        != substream_layout(ms.substream_info, ms.fbb.is_some())
    {
        Some(format!(
            "substream_info {:#04X} -> {:#04X}",
            first.substream_info, ms.substream_info
        ))
    } else if first.extended_substream_info & 3 != ms.extended_substream_info & 3 {
        Some(format!(
            "extended_substream_info {} -> {}",
            first.extended_substream_info, ms.extended_substream_info
        ))
    } else {
        None
    }
}

/// What a later major sync changes of the `format_info` of an earlier one.
fn format_change(first: &MajorSync, ms: &MajorSync) -> Option<String> {
    (read_of(&first.format_info) != read_of(&ms.format_info)).then(|| {
        format!(
            "format_info changed (rate code {} -> {})",
            first.format_info.sampling_frequency_code, ms.format_info.sampling_frequency_code
        )
    })
}

/// What a major sync that configures the stream as its first one did
/// changes of the major sync before it (round 10, I1). The configuration it
/// comes back from is named the way the change away from the first was: the
/// substreams first, then the channels of a presentation, then the format.
/// Either major sync failing its CRC, the substreams and the format name
/// nothing: what a broken major sync says is not a configuration to come
/// back from.
fn change_back(last: &MajorSync, ms: &MajorSync) -> Option<String> {
    let sound = last.crc_ok && ms.crc_ok;
    let back = |what: String| format!("{what}, back to the first major sync's");
    if sound && let Some(what) = substream_change(last, ms) {
        Some(back(what))
    } else if let Some(p) = assignment_change(last, ms) {
        Some(format!("presentation {p}: the channel assignment changes"))
    } else if sound {
        format_change(last, ms).map(back)
    } else {
        None
    }
}

/// `format_info` without the two bits the description reserves, which a
/// parser ignores: a major sync that differs from the first in them alone
/// configures nothing differently.
fn read_of(info: &oadec_truehd::sync::FormatInfo) -> oadec_truehd::sync::FormatInfo {
    oadec_truehd::sync::FormatInfo {
        reserved_bits: 0,
        ..*info
    }
}

fn note_first(slot: &mut Option<String>, message: impl FnOnce() -> String) {
    if slot.is_none() {
        *slot = Some(message());
    }
}

impl Scan {
    /// Follows the object programme the major sync `ms` declares, the one the
    /// payloads are held to (round 10, I1). The first major sync that
    /// declares one sets it, as it always did. A later one whose CRC holds
    /// and that declares another changes it: the payloads from there on are
    /// judged against that programme and against the first of them, and not
    /// against the payloads before it. A programme the payloads change while
    /// the major syncs declare the same one is still one an object output
    /// cannot take.
    fn follow_programme(&mut self, ms: &MajorSync) {
        if !ms.has_16ch_presentation() {
            return;
        }
        let Ok(declared) = crate::damf::program_from_major_sync(ms) else {
            return;
        };
        match &self.program_from_sync {
            None => {}
            Some(program) if ms.crc_ok && *program != declared => {
                self.payloads = oadec_spatial::PayloadCheck::default();
            }
            Some(_) => return,
        }
        self.payloads.set_columns(declared.elements());
        self.program_from_sync = Some(declared);
    }

    /// Whether the stream is of the FBB syntax, Meridian Lossless Packing as
    /// DVD-Audio carries it, and not Dolby TrueHD: what the sync word of its
    /// first major sync says, read or not.
    #[must_use]
    pub fn is_fbb(&self) -> bool {
        self.first_sync_is_fbb == Some(true)
    }

    fn new(source: &Source, max_per_rule: usize) -> Self {
        Self::named(source.name(), max_per_rule)
    }

    /// A scan of nothing yet, of the stream reports call `name`.
    pub(crate) fn named(name: &str, max_per_rule: usize) -> Self {
        Self {
            file: name.to_string(),
            file_bytes: 0,
            units: 0,
            major_syncs: 0,
            max_major_sync_interval: 0,
            min_unit_bytes: usize::MAX,
            max_unit_bytes: 0,
            total_unit_bytes: 0,
            first_input_timing: None,
            last_input_timing: None,
            first_unit_offset: None,
            first_major_sync: None,
            last_major_sync: None,
            matrix_chans: [None; 4],
            changed_at: None,
            first_sync_is_fbb: None,
            config: None,
            parser: None,
            buffer: Box::default(),
            timing: None,
            output_delta: None,
            unread_units: 0,
            missing: crate::missing::MissingList::default(),
            suspect: crate::burst::Places::default(),
            timing_stats: TimingStats::default(),
            crc_present_units: [0; 4],
            drc_updates: [0; 4],
            substreams: core::array::from_fn(|_| SubstreamStats::default()),
            extra: ExtraStats::default(),
            failures: Failures::default(),
            first_error: None,
            foreign_syncs: 0,
            coverage: Vec::new(),
            census: oadec_truehd::Census::default(),
            diag: Diagnostics::new(max_per_rule),
            program_from_sync: None,
            payloads: oadec_spatial::PayloadCheck::default(),
            layouts: None,
            fifo: None,
        }
    }

    fn note_error(&mut self, unit_index: u64, offset: u64, what: &str) {
        fault(
            &mut self.failures,
            &mut self.diag,
            RuleId::AuFraming,
            Location::unit(unit_index, offset),
            || what.to_string(),
        );
        note_first(&mut self.first_error, || {
            format!("access unit {unit_index} at byte {offset}: {what}")
        });
    }

    /// What the extractor passed over before a unit, or at the end of the
    /// stream: counted by `finish` from the extractor's totals, so recorded
    /// here without a counter.
    fn take_gap(&mut self, gap: Gap, before_unit: Option<u64>) {
        // the unit sync was found again at, so a report can say when
        let at = Location {
            unit: before_unit,
            ..Location::byte(gap.offset)
        };
        let before = before_unit.map_or_else(
            || "at the end of the stream".to_string(),
            |u| format!("before access unit {u}"),
        );
        if let Some(unit) = before_unit {
            self.diag
                .damage
                .fault(unit, Scope::Lost(gap.bytes), RuleId::SyncSkippedBytes);
        }
        let tally = &mut self.diag.tally;
        if gap.bytes > 0 {
            tally.add(RuleId::SyncSkippedBytes, at, gap.bytes, || {
                format!("{} bytes skipped {before}", gap.bytes)
            });
        }
        if gap.major_sync_crc_failures > 0 {
            tally.add(RuleId::SyncCrc, at, gap.major_sync_crc_failures, || {
                format!(
                    "{} major syncs with a failed CRC-16 among the bytes skipped {before}",
                    gap.major_sync_crc_failures
                )
            });
        }
        if gap.resyncs > 0 {
            tally.add(RuleId::SyncResync, at, gap.resyncs, || {
                format!("sync lost here and found again {before}")
            });
        }
        if gap.foreign_syncs > 0 {
            tally.add(RuleId::SyncForeignPattern, at, gap.foreign_syncs, || {
                format!(
                    "{} DVD-Audio sync patterns among the bytes skipped {before}",
                    gap.foreign_syncs
                )
            });
        }
    }

    pub(crate) fn take_unit(&mut self, unit: &Unit, since_major_sync: &mut u64) {
        let index = self.units;
        self.units += 1;
        let at_unit = Location::unit(index, unit.offset);
        if let Some(gap) = unit.gap_before {
            self.take_gap(gap, Some(index));
        }
        if !unit.has_major_sync && unit.bytes.get(4..8) == Some(&SYNC_FBB.to_be_bytes()[..]) {
            self.diag
                .tally
                .add(RuleId::SyncForeignPattern, at_unit, 1, || {
                    "the directory of this minor-sync unit spells the DVD-Audio sync pattern"
                        .to_string()
                });
        }
        self.min_unit_bytes = self.min_unit_bytes.min(unit.bytes.len());
        self.max_unit_bytes = self.max_unit_bytes.max(unit.bytes.len());
        let average_unit_bytes = self.total_unit_bytes as f64 / index as f64;
        self.total_unit_bytes += unit.bytes.len() as u64;
        if self.first_unit_offset.is_none() {
            self.first_unit_offset = Some(unit.offset);
        }
        if !unit.has_major_sync && unit.bytes.get(4..6) == Some(&[0xF8, 0x72][..]) {
            self.diag
                .tally
                .add(RuleId::AuSyncEmulation, at_unit, 1, || {
                    "the directory of this minor-sync unit begins with 0xF872".to_string()
                });
        }
        // A major sync interval is judged where both ends were delivered: after
        // a gap the units between are not all here to count.
        let mut spacing = None;
        if unit.has_major_sync {
            if self.first_sync_is_fbb.is_none() {
                self.first_sync_is_fbb =
                    Some(unit.bytes.get(4..8) == Some(&SYNC_FBB.to_be_bytes()[..]));
            }
            let interval = *since_major_sync;
            if self.major_syncs > 0 && unit.gap_before.is_none() {
                if interval > 128 {
                    self.diag
                        .tally
                        .add(RuleId::SyncMajorSyncInterval, at_unit, 1, || {
                            format!(
                                "{interval} access unit{} since the last major sync",
                                if interval == 1 { "" } else { "s" }
                            )
                        });
                }
                if interval < 8 {
                    spacing = Some(interval);
                }
            }
            self.major_syncs += 1;
            self.max_major_sync_interval = self.max_major_sync_interval.max(*since_major_sync);
            *since_major_sync = 0;
        }
        *since_major_sync += 1;

        let (au, config) = match AccessUnit::parse(&unit.bytes, self.config.as_ref()) {
            Ok(x) => x,
            Err(e) => {
                self.note_error(index, unit.offset, &e.to_string());
                // before the first major sync there is no clock to hold it to
                if self.timing.is_some() {
                    self.unread_units = self.unread_units.wrapping_add(1);
                }
                if let Some(model) = &mut self.timing {
                    model.pass_unread_unit();
                }
                self.suspect
                    .pass(self.config.as_ref().map_or(0, |c| c.samples_per_au as u64));
                if index > 0 && unit.gap_before.is_some() {
                    // it has no restart header that says what was in the bytes
                    self.missing.push(crate::integrity::Missing {
                        byte_offset: unit.offset,
                        sample: None,
                        samples: None,
                        filled: false,
                        unfilled: None,
                        basis: crate::integrity::MissingBasis::SkippedBytes,
                    });
                }
                return;
            }
        };
        self.diag.substreams = config.substreams;
        self.census.take_unit(&au);
        if self.first_input_timing.is_none() {
            self.first_input_timing = Some(au.header.input_timing);
        }
        self.last_input_timing = Some(au.header.input_timing);
        if !au.header_parity_ok {
            fault(
                &mut self.failures,
                &mut self.diag,
                RuleId::AuHeaderParity,
                at_unit,
                || "the check nibble does not fold the header and directory to 0xF".to_string(),
            );
        }
        if let Some(ms) = &au.major_sync {
            if !ms.crc_ok {
                fault(
                    &mut self.failures,
                    &mut self.diag,
                    RuleId::SyncCrc,
                    at_unit,
                    || "major sync CRC-16 mismatch".to_string(),
                );
            }
            if ms.signature != oadec_truehd::sync::SIGNATURE {
                let signature = ms.signature;
                fault(
                    &mut self.failures,
                    &mut self.diag,
                    RuleId::SyncSignature,
                    at_unit,
                    || format!("signature {signature:#06X}, not 0xB752"),
                );
            }
            // Bits the description reserves. A parser ignores them, as the
            // description says it should, and they are said: a stream that
            // sets one was written by something that reads the syntax another
            // way.
            if let Some(said) = reserved_of_sync(ms) {
                self.diag.add(RuleId::SyncReservedBits, at_unit, 1, || said);
            }
            if let Some(said) = reserved_of_channel_meaning(ms) {
                self.diag
                    .add(RuleId::SyncChannelMeaningReserved, at_unit, 1, || said);
            }
            self.follow_programme(ms);
            match &self.first_major_sync {
                None => self.first_major_sync = Some(ms.clone()),
                Some(first) => {
                    if let Some(what) = config_change(first, ms) {
                        fault(
                            &mut self.failures,
                            &mut self.diag,
                            RuleId::ConfigChanged,
                            at_unit,
                            || what,
                        );
                        self.changed_at = Some(index);
                        // the channels of another configuration are not
                        // a change of those of this one; a major sync that
                        // repeats the configuration of the one before, which
                        // is named here as a change of the first all the
                        // same, brings no other, and a restart header it
                        // does not carry leaves the count to compare with
                        if self
                            .last_major_sync
                            .as_ref()
                            .is_none_or(|last| config_change(last, ms).is_some())
                        {
                            self.matrix_chans = [None; 4];
                        }
                    } else if let Some(last) = &self.last_major_sync
                        && let Some(what) = change_back(last, ms)
                    {
                        fault(
                            &mut self.failures,
                            &mut self.diag,
                            RuleId::ConfigChanged,
                            at_unit,
                            || what,
                        );
                        self.changed_at = Some(index);
                    }
                }
            }
            self.last_major_sync = Some(ms.clone());
        }
        for (i, entry) in au.directory.iter().enumerate().take(4) {
            if entry.crc_present {
                self.crc_present_units[i] += 1;
            }
            if entry.extra_word {
                self.drc_updates[i] += 1;
            }
        }
        if let Some(extra) = &au.extra {
            self.extra.units_with_extra += 1;
            let at_extra = Location::unit(index, unit.offset + au.segments_end() as u64);
            if !extra.header_parity_ok {
                fault(
                    &mut self.failures,
                    &mut self.diag,
                    RuleId::ExtraHeaderParity,
                    at_extra,
                    || "the length check nibble does not fold to 0xF".to_string(),
                );
            }
            if !extra.padding_zero {
                fault(
                    &mut self.failures,
                    &mut self.diag,
                    RuleId::ExtraPadding,
                    at_extra,
                    || "padding that is not zero".to_string(),
                );
            }
            if extra.trailing_bytes > 0 {
                let n = extra.trailing_bytes;
                self.diag.add(RuleId::ExtraTrailingBytes, at_extra, 1, || {
                    format!("{n} bytes after the block, before the end of the unit")
                });
            }
            match &extra.kind {
                ExtraKind::Padding => self.extra.padding_blocks += 1,
                ExtraKind::Opaque(_) => self.extra.opaque_blocks += 1,
                ExtraKind::Truncated => {
                    let words = extra.length_words;
                    fault(
                        &mut self.failures,
                        &mut self.diag,
                        RuleId::ExtraTruncated,
                        at_extra,
                        || format!("{words} words declared; the access unit ends first"),
                    );
                }
                ExtraKind::Evolution { frame, .. } => {
                    self.extra.evolution_blocks += 1;
                    if extra.parity_ok == Some(false) {
                        fault(
                            &mut self.failures,
                            &mut self.diag,
                            RuleId::ExtraParity,
                            at_extra,
                            || "parity byte mismatch".to_string(),
                        );
                    }
                    if !frame.is_empty() {
                        self.extra.evolution_frames += 1;
                        match container::parse_evolution(frame) {
                            Ok(c) => {
                                if c.len_bits.div_ceil(8) != frame.len() {
                                    let (syntax, declared) = (c.len_bits.div_ceil(8), frame.len());
                                    self.diag.add(RuleId::EvoLengthMismatch, at_extra, 1, || {
                                        format!(
                                            "the frame declares {declared} bytes, its container takes {syntax}"
                                        )
                                    });
                                }
                                if !c.protection.primary.is_empty() {
                                    self.extra.protected_frames += 1;
                                }
                                // What the container declares of itself, as the
                                // pass over an AC-3 family stream files it for the
                                // containers of its skip fields. The words are not
                                // read.
                                let changed = self.extra.protection.take(&c);
                                if c.version != 0 {
                                    self.diag.add(RuleId::EvoSyntaxVersion, at_extra, 1, || {
                                        format!("evo_version {}", c.version)
                                    });
                                }
                                if c.protection.primary_code == 0 {
                                    self.diag.add(
                                        RuleId::EvoProtectionReserved,
                                        at_extra,
                                        1,
                                        || "primary protection length coded 00".to_string(),
                                    );
                                }
                                if changed {
                                    self.diag.add(
                                        RuleId::EvoProtectionChanged,
                                        at_extra,
                                        1,
                                        || {
                                            format!(
                                                "key_id {}, protection words of {} and {} bytes",
                                                c.key_id,
                                                c.protection.primary.len(),
                                                c.protection.secondary.len()
                                            )
                                        },
                                    );
                                }
                                for p in &c.payloads {
                                    *self.extra.payload_ids.entry(p.id).or_default() += 1;
                                    *self.extra.payload_bytes.entry(p.id).or_default() +=
                                        p.data.len() as u64;
                                    if p.id == oadec_emdf::container::PAYLOAD_ID_OAMD {
                                        match oadec_emdf::oamd::Oamd::parse(&p.data) {
                                            Ok(oamd) => {
                                                self.extra.oamd_ok += 1;
                                                // A payload that parses is not yet one an
                                                // object output can use, and what it cannot
                                                // use it counts against what it delivers.
                                                if let Err(e) = self.payloads.take(&oamd) {
                                                    self.diag.add(
                                                        RuleId::EvoOamdUnusable,
                                                        at_extra,
                                                        1,
                                                        || e.to_string(),
                                                    );
                                                    note_first(&mut self.first_error, || {
                                                        format!("access unit {index}: {e}")
                                                    });
                                                }
                                                if let Some(ps) = &self.program_from_sync {
                                                    let from_oamd =
                                                        oadec_spatial::Program::from_oamd(&oamd);
                                                    if from_oamd != *ps {
                                                        let said = format!(
                                                            "{} bed channels and {} objects in the metadata, {} and {} in the major sync",
                                                            from_oamd.bed_channels().len(),
                                                            oamd.program.dynamic_objects,
                                                            ps.bed_channels().len(),
                                                            ps.dynamic_objects
                                                        );
                                                        self.diag.add(
                                                            RuleId::EvoProgramMismatch,
                                                            at_extra,
                                                            1,
                                                            || said,
                                                        );
                                                    }
                                                }
                                                self.extra.oamd_stale_sizes += oamd
                                                    .elements
                                                    .iter()
                                                    .filter(|e| !e.size_ok)
                                                    .count()
                                                    as u64;
                                                note_read_on(&mut self.diag, at_extra, &oamd);
                                                let c = oamd.gain_and_size_counts();
                                                for (db, n) in &c.gains_db {
                                                    *self
                                                        .extra
                                                        .oamd_gains_db
                                                        .entry(db.to_string())
                                                        .or_default() += n;
                                                }
                                                self.extra.oamd_muted_updates += c.muted;
                                                self.extra.oamd_sized_updates += c.sized;
                                            }
                                            Err(e) => {
                                                fault(
                                                    &mut self.failures,
                                                    &mut self.diag,
                                                    RuleId::EvoOamd,
                                                    at_extra,
                                                    || e.to_string(),
                                                );
                                                note_first(&mut self.first_error, || {
                                                    format!("access unit {index}: OAMD: {e}")
                                                });
                                            }
                                        }
                                    }
                                }
                            }
                            // Every payload whole and the frame ends inside
                            // the protection: named as such, and its payloads
                            // are not used, as those of a frame that does not
                            // open (round 7, P2).
                            Err(e @ container::ContainerError::ProtectionTruncated(_)) => {
                                fault(
                                    &mut self.failures,
                                    &mut self.diag,
                                    RuleId::EvoProtectionTruncated,
                                    at_extra,
                                    || e.to_string(),
                                );
                                note_first(&mut self.first_error, || {
                                    format!("access unit {index}: evolution frame: {e}")
                                });
                            }
                            Err(e) => {
                                fault(
                                    &mut self.failures,
                                    &mut self.diag,
                                    RuleId::EvoContainer,
                                    at_extra,
                                    || e.to_string(),
                                );
                                note_first(&mut self.first_error, || {
                                    format!("access unit {index}: evolution frame: {e}")
                                });
                            }
                        }
                    }
                }
            }
        }

        if au.major_sync.is_some() || self.parser.is_none() {
            match &mut self.parser {
                Some(parser) => parser.update(&config),
                None => self.parser = Some(ParserState::new(&config)),
            }
        }
        if let Some(ms) = &au.major_sync {
            if let Some(parser) = &mut self.parser {
                parser.set_channel_meaning(ms);
            }
            let was = self.config.as_ref();
            if was.is_some_and(|was| was.incompatible_with(&config).is_some()) {
                self.suspect.close();
            }
            let timing = StreamTiming::new(ms, &config);
            match &mut self.timing {
                Some(model)
                    if model.config().sampling_frequency != timing.sampling_frequency
                        || model.config().samples_per_au != timing.samples_per_au =>
                {
                    // The restart that would have judged a late unit belongs
                    // to another clock, as if the stream had ended here.
                    if let Some(late) = model.pending_missed_output() {
                        note_missed_output(&mut self.diag.tally, late);
                    }
                    model.begin_again(timing);
                    self.unread_units = 0;
                }
                Some(model) => model.update_config(timing),
                None => self.timing = Some(TimingModel::new(timing)),
            }
        }
        self.output_delta = None;
        if let Some(model) = &mut self.timing {
            model.begin_unit(au.header.input_timing, u32::from(au.header.length_words));
            self.suspect.take(
                model.late_arrival().is_some(),
                crate::burst::restarts_of(&au),
                !(u8::MAX << au.directory.len()),
                (unit.offset, None),
                u64::from(model.config().samples_per_au),
            );
        }
        let mut layout = oadec_truehd::buffer::UnitLayout {
            index,
            offset: unit.offset,
            len_bytes: unit.bytes.len() as u32,
            input_timing: au.header.input_timing,
            major_sync_bytes: au.major_sync.as_ref().map_or(0, |m| m.len_bytes as u32),
            extra_bytes: (unit.bytes.len() - au.segments_end()) as u32,
            substreams: config.substreams,
            ..Default::default()
        };
        for (i, e) in au.directory.iter().enumerate().take(4) {
            layout.directory_bytes[i] = if e.extra_word { 4 } else { 2 };
            layout.substream_bytes[i] = au.segment_range(i).len() as u32;
        }
        self.take_segments(&au, unit, index, &mut layout);
        if let Some(ms) = &au.major_sync {
            let peak = ms.peak_bit_rate().unwrap_or(0);
            // a copied presentation has a decoder too: it reads the
            // substreams of the presentation it copies, as the
            // verification report of Dolby's encoder counts it
            let masks = core::array::from_fn(|p| match config.presentations.kind(p) {
                oadec_truehd::presentation::PresentationKind::Invalid => 0,
                _ => config.presentations.mask(p),
            });
            let (rate, samples) = (config.sampling_frequency, config.samples_per_au);
            self.fifo
                .get_or_insert_with(|| {
                    oadec_truehd::buffer::BufferModel::new(rate, samples, peak, masks)
                })
                .follow(rate, samples, peak, masks);
        }
        if let Some(model) = &mut self.fifo {
            if let Some(ms) = &au.major_sync {
                model.set_constant_delay(ms.says_constant_delay());
            }
            for excess in model.take(&layout) {
                self.diag.tally.add(excess_rule(&excess), at_unit, 1, || {
                    excess_text(&excess, config.sampling_frequency)
                });
            }
        }
        if let Some(layouts) = &mut self.layouts {
            layouts.push(layout);
        }
        if let Some(model) = &mut self.timing {
            model.end_unit();
            let stats = &mut self.timing_stats;
            stats.input_jumps = model.input_jumps;
            stats.output_jumps = model.output_jumps;
            stats.peak_rate_changes = model.peak_rate_changes;
            stats.valid_branches = model.valid_branches() as u64;
            stats.invalid_branches = model.invalid_branches() as u64;
            self.failures.invalid_branches = stats.invalid_branches;
            // At most one jump is judged an access unit, and it is named here,
            // at its unit: the model keeps the first jumps and counts the
            // rest, so a jump past those it keeps is named all the same
            // (round 8, P2).
            let branch = model.unit_branch();
            let samples_per_unit = model.config().samples_per_au;
            // the units that could not be read are there all the same
            let unread = self.unread_units.wrapping_mul(samples_per_unit as u16);
            let delta = self.output_delta.map(|d| d.wrapping_sub(unread));
            if delta.is_some() {
                self.unread_units = 0;
            }
            if index > 0
                && let Some((samples, basis)) = crate::missing::before_unit(
                    unit.gap_before.map(|gap| gap.bytes),
                    delta,
                    branch,
                    average_unit_bytes,
                    samples_per_unit,
                )
            {
                self.missing.push(crate::integrity::Missing {
                    byte_offset: unit.offset,
                    sample: None,
                    samples,
                    filled: false,
                    unfilled: None,
                    basis,
                });
            }
            if let Some(b) = branch
                && !b.is_valid()
            {
                let c = b.conditions;
                let failed = [
                    (!c.advance_step, "advance step"),
                    (!c.fifo_duration, "FIFO duration"),
                    (!c.within_75ms, "75 ms"),
                    (!c.data_rate, "data rate"),
                ]
                .iter()
                .filter(|(f, _)| *f)
                .map(|(_, n)| *n)
                .collect::<Vec<_>>()
                .join(", ");
                let at = if b.unit == index {
                    at_unit
                } else {
                    Location {
                        unit: Some(b.unit),
                        ..Location::default()
                    }
                };
                // counted above from the model, as before rules had names
                let failed = if failed.is_empty() {
                    String::new()
                } else {
                    format!("; failed: {failed}")
                };
                let shortfall = b.delivery_shortfall.map_or_else(String::new, |s| {
                    format!(
                        ". First delivery shortfall at access unit {}: {} samples short",
                        s.unit, s.samples
                    )
                });
                self.diag.tally.add(RuleId::TimingInvalidBranch, at, 1, || {
                    format!(
                        "advance {} -> {}{failed}{shortfall}",
                        b.prev_advance, b.advance
                    )
                });
                note_first(&mut self.first_error, || {
                    format!(
                        "access unit {}: timing jump that is not a valid seamless branch (advance {} -> {}){shortfall}",
                        b.unit, b.prev_advance, b.advance
                    )
                });
            }
            if let Some(b) = branch
                && b.is_same_rate_jump()
            {
                let delta = b.output_delta;
                self.diag.tally.add(
                    RuleId::TimingSameRateJump,
                    at_unit,
                    u64::from(delta),
                    || {
                        let backwards = if delta >= 0x8000 {
                            format!(" or {} samples back", 65_536 - u32::from(delta))
                        } else {
                            String::new()
                        };
                        format!("peak data rate stayed the same. Output timing modulo 65536 reads as {delta} samples forward{backwards}. A splice, repetition or missing units could explain the jump. The clocks do not distinguish these cases")
                    },
                );
            }
            // A gap is named at the unit of its jump, one that is not a valid
            // branch, and judges nothing by default (round 11). The 16 bits
            // of the clocks read the same had both gone back the rest of
            // their range together, and the message says both readings.
            if let Some(gap) = model.unit_gap()
                && let Some(b) = model.unit_branch()
            {
                let at = if b.unit == index {
                    at_unit
                } else {
                    Location {
                        unit: Some(b.unit),
                        ..Location::default()
                    }
                };
                let rate = f64::from(model.config().sampling_frequency.max(1));
                let back = 0x1_0000 - gap;
                self.diag
                    .tally
                    .add(RuleId::TimingGap, at, u64::from(gap), || {
                        format!(
                            "a gap of {gap} samples ({:.1} ms), or the clocks went back {back} samples ({:.1} ms)",
                            f64::from(gap) * 1000.0 / rate,
                            f64::from(back) * 1000.0 / rate,
                        )
                    });
            }
            if let Some(interval) = spacing
                && !opens_a_bitstream(index, model.recent_branch_units())
            {
                self.diag
                    .tally
                    .add(RuleId::SyncMajorSyncSpacing, at_unit, 1, || {
                        format!(
                            "{interval} access unit{} since the last major sync",
                            if interval == 1 { "" } else { "s" }
                        )
                    });
            }
            while stats.branches.len() < model.branches.len() {
                let b = model.branches[stats.branches.len()];
                stats.branches.push(BranchReport {
                    unit: b.unit,
                    input_jump: b.input_jump,
                    output_jump: b.output_jump,
                    rate_change: b.rate_change,
                    prev_advance: b.prev_advance,
                    advance: b.advance,
                    valid: b.is_valid(),
                    advance_step: b.conditions.advance_step,
                    fifo_duration: b.conditions.fifo_duration,
                    within_75ms: b.conditions.within_75ms,
                    data_rate: b.conditions.data_rate,
                    first_suspect_unit: b.delivery_shortfall.map(|s| s.unit),
                    shortfall_samples: b.delivery_shortfall.map(|s| s.samples),
                });
            }
        }
        self.config = Some(config);
    }

    /// Parses every substream segment of one access unit and tallies the results.
    fn take_segments(
        &mut self,
        au: &AccessUnit,
        unit: &Unit,
        index: u64,
        layout: &mut oadec_truehd::buffer::UnitLayout,
    ) {
        let Some(parser) = self.parser.as_mut() else {
            return;
        };
        let count = parser.substreams.min(au.directory.len()).min(4);
        let mut unit_output_timing: Option<u16> = None;
        let mut timing_disagrees = false;
        for i in 0..count {
            let entry = &au.directory[i];
            let range = au.segment_range(i);
            let at_seg = Location::unit(index, unit.offset + range.start as u64).in_substream(i);
            let Some(bytes) = unit.bytes.get(range.clone()) else {
                fault(
                    &mut self.failures,
                    &mut self.diag,
                    RuleId::AuFraming,
                    at_seg,
                    || "the substream's range lies outside the unit".to_string(),
                );
                note_first(&mut self.first_error, || {
                    format!("access unit {index}: substream {i} range outside the unit")
                });
                continue;
            };
            if !parser.substream[i].restart_seen && entry.restart_nonexistent {
                self.substreams[i].skipped += 1;
                continue;
            }
            let census = &mut self.census;
            let diag = &mut self.diag;
            let seg = match Segment::parse_located_with(
                bytes,
                parser,
                i,
                entry.crc_present,
                &mut self.buffer,
                |block, state, _| {
                    census.take_block(i, block, &state.substream[i]);
                    // filed where the census counts it, so that the two
                    // agree on a segment that stops parsing further on
                    if let Some(said) = block.restart.as_ref().and_then(reserved_of_restart) {
                        diag.add(RuleId::RestartReservedBits, at_seg, 1, || said);
                    }
                    Ok(())
                },
            ) {
                Ok(seg) => seg,
                Err((e, bit)) => {
                    fault(
                        &mut self.failures,
                        &mut self.diag,
                        RuleId::SegmentSyntax,
                        at_seg.at_bit(unit.offset + range.start as u64, bit),
                        || e.to_string(),
                    );
                    note_first(&mut self.first_error, || {
                        format!(
                            "access unit {index} at byte {}: substream {i}: {e}",
                            unit.offset
                        )
                    });
                    parser.substream[i].restart_seen = false;
                    continue;
                }
            };
            // in whichever block of the segment each stands
            let restarts = || seg.blocks.iter().filter_map(|b| b.restart.as_ref());
            for (n, rh) in restarts().enumerate() {
                let Some(model) = self.timing.as_mut() else {
                    break;
                };
                let r = model.restart_header(i, rh.output_timing);
                // the first is the one the jump of the unit is judged at
                self.output_delta = self.output_delta.or(r.output_delta);
                if let Some(late) = r.missed_output {
                    note_missed_output(&mut self.diag.tally, late);
                }
                // a second one of the unit repeats the time the first gave
                if r.duplicate_timing && n == 0 {
                    self.timing_stats.duplicate_candidates += 1;
                }
            }
            let ss = &parser.substream[i];
            let st = &mut self.substreams[i];
            let f = &mut self.failures;
            let d = &mut self.diag;
            // A restart header that changes the channels of its substream,
            // which are those of the presentation it tops, under one
            // configuration (round 8, K10), in whichever block of the
            // segment it stands.
            for rh in restarts() {
                let before = self.matrix_chans[i].replace(rh.max_matrix_chan);
                if let Some(before) = before
                    && before != rh.max_matrix_chan
                    && self.changed_at != Some(index)
                {
                    let after = rh.max_matrix_chan;
                    fault(f, d, RuleId::ConfigChanged, at_unit_of(index, unit), || {
                        format!(
                            "substream {i}: the channel count changes (max_matrix_chan {before} -> {after})"
                        )
                    });
                    self.changed_at = Some(index);
                }
            }
            if let Some(rh) = restarts().next() {
                layout.output_timing[i] = Some(rh.output_timing);
                layout.restart_channels[i] = Some(rh.coded_channels());
                match unit_output_timing {
                    Some(first) if first != rh.output_timing && !timing_disagrees => {
                        timing_disagrees = true;
                        let other = rh.output_timing;
                        d.add(RuleId::TimingOutputTimingDisagree, at_seg, 1, || {
                            format!("output_timing {other} here, {first} in an earlier substream")
                        });
                    }
                    None => unit_output_timing = Some(rh.output_timing),
                    _ => {}
                }
            }
            let block_limit = if ss.sync_word == 0x31EA { 4 } else { 2 };
            if seg.blocks.len() > block_limit {
                let (n, word) = (seg.blocks.len(), ss.sync_word);
                d.add(RuleId::SegmentBlockCount, at_seg, 1, || {
                    format!("{n} blocks; a {word:#06X} segment carries at most {block_limit}")
                });
            }
            st.segments += 1;
            st.blocks += seg.blocks.len() as u64;
            st.max_blocks_per_segment = st.max_blocks_per_segment.max(seg.blocks.len() as u64);
            st.max_primitive_matrices = st.max_primitive_matrices.max(ss.primitive_matrices as u64);
            if entry.crc_present {
                st.crc_segments += 1;
            }
            if seg.has_restart {
                st.restart_headers += 1;
                *st.sync_words
                    .entry(format!("{:#06X}", ss.sync_word))
                    .or_default() += 1;
                if st.first_restart.is_none() {
                    st.first_restart = Some(RestartSummary {
                        sync_word: format!("{:#06X}", ss.sync_word),
                        min_chan: ss.min_chan as u8,
                        max_chan: ss.max_chan as u8,
                        max_matrix_chan: ss.max_matrix_chan as u8,
                        error_protect: ss.error_protect,
                    });
                }
            }
            if entry.restart_nonexistent == seg.has_restart {
                let has = seg.has_restart;
                fault(f, d, RuleId::AuRestartFlag, at_seg, || {
                    format!(
                        "restart_nonexistent says {}, the segment {} a restart header",
                        if has { "none" } else { "one" },
                        if has { "has" } else { "has no" }
                    )
                });
                note_first(&mut self.first_error, || {
                    format!(
                        "access unit {index}: substream {i}: restart_nonexistent flag contradicts the segment"
                    )
                });
            }
            for b in &seg.blocks {
                if b.block_data_bits.is_some() {
                    st.protected_blocks += 1;
                }
                if !b.block_data_bits_ok {
                    fault(f, d, RuleId::BlockDataBits, at_seg, || {
                        "block data bit count mismatch".to_string()
                    });
                    note_first(&mut self.first_error, || {
                        format!("access unit {index}: substream {i}: block data bit count mismatch")
                    });
                }
                if !b.block_header_crc_ok() {
                    fault(f, d, RuleId::BlockHeaderCrc, at_seg, || {
                        format!(
                            "block_header_crc 0x{:02X}, the block header's CRC-8 0x{:02X}",
                            b.block_header_crc.unwrap_or(0),
                            b.block_header_crc_expected.unwrap_or(0)
                        )
                    });
                    note_first(&mut self.first_error, || {
                        format!("access unit {index}: substream {i}: block header check mismatch")
                    });
                }
                if let Some(m) = b.header.and_then(|h| h.matrixing) {
                    st.matrixing_blocks += 1;
                    if m.interpolation_used {
                        st.interpolated_blocks += 1;
                    }
                }
            }
            if !seg.sample_count_ok {
                let samples = seg.samples;
                fault(f, d, RuleId::SegmentSampleCount, at_seg, || {
                    format!("{samples} samples in the segment")
                });
                note_first(&mut self.first_error, || {
                    format!(
                        "access unit {index}: substream {i}: {} samples in the segment",
                        seg.samples
                    )
                });
            }
            if let Some(t) = seg.terminator {
                st.terminated_segments += 1;
                if t.zero_samples_indicated {
                    st.zero_sample_segments += 1;
                    let spa = parser.samples_per_au;
                    if usize::from(t.zero_samples) >= spa {
                        let n = t.zero_samples;
                        d.add(RuleId::SegmentZeroSamples, at_seg, 1, || {
                            format!("{n} added samples in a unit of {spa}")
                        });
                    }
                }
                if !t.tail_ok {
                    fault(f, d, RuleId::SegmentTerminator, at_seg, || {
                        "the termination word ends in neither 0x1234 nor a zero-sample count"
                            .to_string()
                    });
                }
            }
            if seg.unexpected_tail {
                fault(f, d, RuleId::SegmentUnexpectedTail, at_seg, || {
                    "data where a termination word would fit".to_string()
                });
                note_first(&mut self.first_error, || {
                    format!(
                        "access unit {index}: substream {i}: unexpected data before the end pointer"
                    )
                });
            }
            if !seg.parity_ok {
                fault(f, d, RuleId::SegmentParity, at_seg, || {
                    "parity mismatch".to_string()
                });
                note_first(&mut self.first_error, || {
                    format!("access unit {index}: substream {i}: parity mismatch")
                });
            }
            if !seg.crc_ok {
                fault(f, d, RuleId::SegmentCrc, at_seg, || {
                    "CRC mismatch".to_string()
                });
                note_first(&mut self.first_error, || {
                    format!("access unit {index}: substream {i}: CRC mismatch")
                });
            }
            if !seg.end_ok {
                let (len, total) = (seg.len_bits, bytes.len() * 8);
                fault(f, d, RuleId::SegmentEndPointer, at_seg, || {
                    format!("segment ended at bit {len} of {total}")
                });
                note_first(&mut self.first_error, || {
                    format!(
                        "access unit {index}: substream {i}: segment ended at bit {} of {}",
                        seg.len_bits,
                        bytes.len() * 8
                    )
                });
            }
            let clean_segment = seg.parity_ok
                && seg.crc_ok
                && seg.end_ok
                && seg.sample_count_ok
                && !seg.unexpected_tail
                && seg.terminator.is_none_or(|t| t.tail_ok)
                && seg
                    .blocks
                    .iter()
                    .all(|b| b.block_data_bits_ok && b.block_header_crc_ok())
                && entry.restart_nonexistent != seg.has_restart;
            if seg.has_restart && clean_segment {
                self.diag.damage.restart(index, i);
            }
        }
    }

    pub(crate) fn finish(&mut self, summary: PassSummary) {
        if let Some(late) = self
            .timing
            .as_ref()
            .and_then(TimingModel::pending_missed_output)
        {
            note_missed_output(&mut self.diag.tally, late);
        }
        if let Some(gap) = summary.final_gap {
            self.take_gap(gap, None);
        }
        if summary.trailing_bytes > 0 {
            let n = summary.trailing_bytes;
            self.diag.tally.add(
                RuleId::SyncTrailingBytes,
                Location::byte(summary.file_bytes.saturating_sub(n)),
                n,
                || format!("{n} bytes after the last access unit do not make one"),
            );
        }
        let damage = std::mem::take(&mut self.diag.damage);
        let (regions, overflow) = damage.finish(self.units.saturating_sub(1));
        self.diag.regions = regions;
        self.diag.regions_overflow = overflow;
        self.file_bytes = summary.file_bytes;
        self.failures.resyncs = summary.stats.resyncs;
        self.failures.skipped_bytes = summary.stats.skipped_bytes;
        self.failures.trailing_bytes = summary.trailing_bytes;
        self.failures.major_sync_crc += summary.stats.major_sync_crc_failures;
        self.foreign_syncs = summary.stats.foreign_syncs;
        self.coverage = self.census.tools();
        if self.min_unit_bytes == usize::MAX {
            self.min_unit_bytes = 0;
        }
    }

    /// Duration in seconds implied by the access-unit count.
    #[must_use]
    pub fn duration_seconds(&self) -> Option<f64> {
        let cfg = self.config.as_ref()?;
        Some(self.units as f64 * f64::from(cfg.samples_per_au) / f64::from(cfg.sampling_frequency))
    }

    /// Average bit rate in bits per second.
    #[must_use]
    pub fn average_bit_rate(&self) -> Option<f64> {
        let secs = self.duration_seconds()?;
        (secs > 0.0).then(|| self.total_unit_bytes as f64 * 8.0 / secs)
    }
}

fn note_missed_output(tally: &mut Tally, late: oadec_truehd::timing::TimingShortfall) {
    let at = Location {
        unit: Some(late.unit),
        ..Location::default()
    };
    tally.add(
        RuleId::TimingMissedOutput,
        at,
        u64::from(late.samples),
        || {
            format!(
                "access unit arrived {} samples after its expected output time",
                late.samples
            )
        },
    );
}

/// Scans a whole file, listing up to [`Tally::DEFAULT_MAX_PER_RULE`] findings
/// of each rule in full.
pub fn scan(source: &Source) -> Result<Scan> {
    scan_with(source, Tally::DEFAULT_MAX_PER_RULE)
}

/// Scans a whole file, listing up to `max_per_rule` findings of each rule in
/// full (0 lists all). The limit never changes a count or a verdict.
pub fn scan_with(source: &Source, max_per_rule: usize) -> Result<Scan> {
    scan_keeping(source, max_per_rule, false)
}

/// Like [`scan_with`], also keeping what every unit puts into the decoder
/// buffer when `keep_layouts` is set.
pub fn scan_keeping(source: &Source, max_per_rule: usize, keep_layouts: bool) -> Result<Scan> {
    scan_while(source, max_per_rule, keep_layouts, &|| true)
}

/// [`scan_keeping`], given up with an error at the first access unit at which
/// `go_on` says no.
pub fn scan_while(
    source: &Source,
    max_per_rule: usize,
    keep_layouts: bool,
    go_on: &dyn Fn() -> bool,
) -> Result<Scan> {
    scan_announcing(source, max_per_rule, keep_layouts, go_on, &|_| {})
}

/// [`scan_while`], telling `first` the first major sync of the stream as soon
/// as the scan has it: once, when the unit that carries it has been taken.
/// It is the one the scan keeps as [`Scan::first_major_sync`]. A stream
/// without one is told nothing.
pub fn scan_announcing(
    source: &Source,
    max_per_rule: usize,
    keep_layouts: bool,
    go_on: &dyn Fn() -> bool,
    first: &dyn Fn(&MajorSync),
) -> Result<Scan> {
    let mut scan = Scan::new(source, max_per_rule);
    if keep_layouts {
        scan.layouts = Some(Vec::new());
    }
    let mut since_major_sync = 0u64;
    let mut told = false;
    let summary = input::for_each_unit(source, |unit| {
        if !go_on() {
            anyhow::bail!("the scan was given up");
        }
        scan.take_unit(&unit, &mut since_major_sync);
        if !told && let Some(sync) = &scan.first_major_sync {
            first(sync);
            told = true;
        }
        Ok(())
    })?;
    scan.finish(summary);
    Ok(scan)
}

/// A scan lent the access units of a pass over a stream read once: what
/// [`scan_keeping`] does with the units it reads itself.
#[derive(Debug)]
pub(crate) struct Scanning {
    pub(crate) scan: Box<Scan>,
    since_major_sync: u64,
}

impl Scanning {
    /// A scan of the stream reports call `name`, as [`scan_keeping`] makes
    /// it.
    pub(crate) fn new(name: &str, max_per_rule: usize, keep_layouts: bool) -> Self {
        let mut scan = Box::new(Scan::named(name, max_per_rule));
        if keep_layouts {
            scan.layouts = Some(Vec::new());
        }
        Self {
            scan,
            since_major_sync: 0,
        }
    }

    /// The next access unit.
    pub(crate) fn take(&mut self, unit: &oadec_truehd::Unit) {
        self.scan.take_unit(unit, &mut self.since_major_sync);
    }
}

impl crate::pipeline::Stage for Scanning {
    fn unit(&mut self, unit: &crate::pipeline::UnitRef<'_>) -> Result<()> {
        if let Some(unit) = unit.truehd() {
            self.take(unit);
        }
        Ok(())
    }

    fn finish(&mut self, end: &crate::pipeline::PassEnd) -> Result<()> {
        self.scan.finish(crate::pipeline::truehd_summary(end));
        Ok(())
    }
}

/// The bits of a major sync that the description reserves and this one
/// sets, in words; `None` for a major sync that sets none. They are the
/// fields the census counts as `reserved_nonzero`,
/// `format_info_reserved_nonzero`, `extended_substream_info_upper` and
/// `substream_info_reserved_nonzero`, and the bits of `flags` without a
/// meaning, which it counts one by one in `flag_bits`: all but the first are
/// of the FBA syntax alone.
fn reserved_of_sync(sync: &MajorSync) -> Option<String> {
    let mut said = Vec::new();
    if sync.reserved != 0 {
        said.push(format!("reserved {:#06x}", sync.reserved));
    }
    if sync.fbb.is_none() {
        if sync.format_info.reserved_bits != 0 {
            said.push(format!(
                "format_info {:#04b}",
                sync.format_info.reserved_bits
            ));
        }
        if sync.extended_substream_info >> 2 != 0 {
            said.push(format!(
                "extended_substream_info {:#04b}",
                sync.extended_substream_info >> 2
            ));
        }
        if sync.substream_info & SUBSTREAM_INFO_RESERVED != 0 {
            said.push(format!(
                "substream_info {:#04b}",
                sync.substream_info & SUBSTREAM_INFO_RESERVED
            ));
        }
        if sync.flags & FLAGS_RESERVED != 0 {
            said.push(format!("flags {:#06x}", sync.flags & FLAGS_RESERVED));
        }
    }
    (!said.is_empty()).then(|| said.join("; "))
}

/// The reserved bits of the channel meaning that a major sync of the FBA
/// syntax sets, by where they stand; the census counts them as
/// `channel_meaning_reserved`.
fn reserved_of_channel_meaning(sync: &MajorSync) -> Option<String> {
    if sync.fbb.is_some() {
        return None;
    }
    let mut said = Vec::new();
    if sync.channel_meaning.reserved1 {
        said.push("the bit after 8ch_control_enabled");
    }
    if sync.channel_meaning.reserved2 {
        said.push("the bit before extra_channel_meaning_present");
    }
    (!said.is_empty()).then(|| said.join("; "))
}

/// The bits of a restart header that have no meaning and are set, in words:
/// what the census counts as `reserved_nonzero`, `unannounced_heavy_drc_bit`
/// and `heavy_drc_unused_nonzero`.
fn reserved_of_restart(header: &RestartHeader) -> Option<String> {
    let mut said = Vec::new();
    if header.reserved_bits != 0 {
        said.push(format!("reserved {:#04b}", header.reserved_bits));
    }
    if header.unannounced_heavy_drc_bit {
        said.push("heavy_drc_present without flag 13".to_string());
    }
    if header.heavy_drc_unused != 0 {
        said.push(format!(
            "{:#05x} where a heavy DRC update would stand",
            header.heavy_drc_unused
        ));
    }
    (!said.is_empty()).then(|| said.join("; "))
}

#[cfg(test)]
mod tests {
    use super::*;
    use oadec_diag::Severity;

    /// A one-object Object Audio Metadata payload (TS 103 420 clause 5.5):
    /// `version`, a dynamic object without an LFE, one object element of
    /// one block whose full update codes `object_size_idx` `size_idx`, and,
    /// with `div_mode`, an extended object element whose one block codes
    /// that divergence mode and code 26.
    fn oamd_payload(version: u64, size_idx: u64, div_mode: Option<u64>) -> Vec<u8> {
        #[derive(Default)]
        struct W(Vec<bool>);
        impl W {
            fn push(&mut self, n: u32, v: u64) {
                for i in (0..n).rev() {
                    self.0.push((v >> i) & 1 == 1);
                }
            }
            fn element(&mut self, id: u64, body: &W) {
                let size = (1 + body.0.len()).div_ceil(8);
                self.push(4, id);
                self.push(4, size as u64 - 1);
                self.push(1, 0); // no more size groups
                self.push(1, 0); // b_discard_unknown_element
                self.0.extend(&body.0);
                for _ in 1 + body.0.len()..size * 8 {
                    self.0.push(false);
                }
            }
        }
        let mut o = W::default();
        o.push(2, 0); // sample_offset_code
        o.push(3, 0); // one block
        o.push(6, 0); // block_offset_factor
        o.push(2, 0); // ramp_duration_code
        o.push(1, 1); // b_reserved_data_not_present
        o.push(1, 0); // b_object_not_active
        o.push(2, 0); // object_gain_idx: 0 dB
        o.push(1, 1); // b_default_object_priority
        o.push(6, 31); // pos3D_X_bits
        o.push(6, 31); // pos3D_Y_bits
        o.push(1, 1); // pos3D_Z_sign_bits
        o.push(4, 0); // pos3D_Z_bits
        o.push(1, 0); // b_object_distance_specified
        o.push(3, 0); // zone_constraints_idx
        o.push(1, 1); // b_enable_elevation
        o.push(2, size_idx); // object_size_idx: 0 and 3 read no more bits
        o.push(1, 0); // b_object_use_screen_ref
        o.push(1, 0); // b_object_snap
        o.push(1, 0); // b_additional_table_data_exists
        let mut w = W::default();
        w.push(2, version); // oa_md_version_bits
        w.push(5, 0); // one object
        w.push(1, 1); // b_dyn_object_only_program
        w.push(1, 0); // b_lfe_present
        w.push(1, 0); // b_alternate_object_data_present
        w.push(4, 1 + u64::from(div_mode.is_some())); // oa_element_count_bits
        w.element(1, &o);
        if let Some(mode) = div_mode {
            let mut x = W::default();
            x.push(1, 1); // b_obj_div_block
            x.push(1, 1); // b_object_divergence
            x.push(2, mode); // object_div_mode
            if mode == 0 {
                x.push(2, 0); // object_div_table
            }
            if mode >= 2 {
                x.push(6, 26); // object_div_code
            }
            x.push(1, 0); // b_ext_prec_pos_block
            w.element(5, &x);
        }
        while w.0.len() % 8 != 0 {
            w.0.push(false);
        }
        w.0.chunks(8)
            .map(|b| b.iter().fold(0u8, |a, &bit| (a << 1) | u8::from(bit)))
            .collect()
    }

    /// What `note_read_on` files for a payload, by rule.
    fn read_on(bytes: &[u8]) -> Vec<(RuleId, u64)> {
        let oamd = oadec_emdf::oamd::Oamd::parse(bytes).expect("the payload parses");
        let mut diag = Diagnostics::new(8);
        note_read_on(&mut diag, Location::unit(3, 0), &oamd);
        [RuleId::EvoOamdVersion, RuleId::EvoOamdReservedValue]
            .into_iter()
            .filter_map(|r| diag.tally.get(r).map(|t| (r, t.count)))
            .collect()
    }

    /// `evo.oamd_version` and `evo.oamd_reserved_value`, from the bytes of a
    /// payload: each fires on its own code, neither on a clean payload or on
    /// a defined code beside the reserved one, and both are warnings that no
    /// verdict rests on.
    #[test]
    fn a_payload_read_on_past_another_version_or_a_reserved_code_is_said() {
        assert_eq!(read_on(&oamd_payload(0, 0, None)), [], "clean");
        assert_eq!(
            read_on(&oamd_payload(0, 0, Some(2))),
            [],
            "mode 2 is defined"
        );
        assert_eq!(
            read_on(&oamd_payload(1, 0, None)),
            [(RuleId::EvoOamdVersion, 1)]
        );
        assert_eq!(
            read_on(&oamd_payload(0, 3, None)),
            [(RuleId::EvoOamdReservedValue, 1)],
            "object_size_idx 3"
        );
        assert_eq!(
            read_on(&oamd_payload(0, 0, Some(3))),
            [(RuleId::EvoOamdReservedValue, 1)],
            "object_div_mode 3"
        );
        assert_eq!(
            read_on(&oamd_payload(2, 3, Some(3))),
            [
                (RuleId::EvoOamdVersion, 1),
                (RuleId::EvoOamdReservedValue, 1)
            ]
        );
        for rule in [RuleId::EvoOamdVersion, RuleId::EvoOamdReservedValue] {
            assert_eq!(rule.info().severity, Severity::Warning);
            assert_eq!(rule.info().legacy_counter, None);
        }
        // a warning damages nothing, bumps no counter of the verdict, and
        // fails a stream only at --fail-on warning or info
        let mut diag = Diagnostics::new(8);
        let oamd = oadec_emdf::oamd::Oamd::parse(&oamd_payload(1, 3, Some(3))).unwrap();
        note_read_on(&mut diag, Location::unit(3, 0), &oamd);
        assert!(diag.tally.passes(Severity::Error));
        assert!(!diag.tally.passes(Severity::Warning));
        assert!(diag.regions.is_empty());
        let mut failures = Failures::default();
        for rule in [RuleId::EvoOamdVersion, RuleId::EvoOamdReservedValue] {
            failures.bump(rule, 1);
        }
        assert!(failures.is_clean(), "no counter of the verdict moved");
    }

    /// The first major sync of a stream is told as soon as the scan has it:
    /// once, when the unit that carries it has been taken and before the
    /// next is asked for, and it is the one the scan keeps. What decodes the
    /// stream beside the scan is configured from it and does not wait for
    /// the scan to end.
    #[test]
    fn the_first_major_sync_is_told_as_soon_as_the_scan_has_it() {
        for name in ["truehd-20-44k.thd", "mlp-51-96k.mlp", "authored-scene.mlp"] {
            let source = Source::file(
                &std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("../oadec-cli/tests/fixtures")
                    .join(name),
            );
            let asked = std::cell::Cell::new(0u64);
            let told = std::cell::RefCell::new(Vec::new());
            let scan = scan_announcing(
                &source,
                Tally::DEFAULT_MAX_PER_RULE,
                false,
                &|| {
                    asked.set(asked.get() + 1);
                    true
                },
                &|sync| told.borrow_mut().push((asked.get(), sync.clone())),
            )
            .expect("scanned");
            let told = told.into_inner();
            assert_eq!(told.len(), 1, "{name}");
            let (units_asked_for, sync) = &told[0];
            assert_eq!(*units_asked_for, 1, "{name}");
            assert_eq!(Some(sync), scan.first_major_sync.as_ref(), "{name}");
            assert!(scan.units > 1, "{name}");
        }
        // a file that holds no stream has none to tell
        let nothing = Source::memory("no stream", vec![0u8; 1 << 16]);
        let told = std::cell::Cell::new(0u32);
        let scan = scan_announcing(
            &nothing,
            Tally::DEFAULT_MAX_PER_RULE,
            false,
            &|| true,
            &|_| told.set(told.get() + 1),
        )
        .expect("scanned");
        assert_eq!((scan.units, told.get()), (0, 0));
        assert!(scan.first_major_sync.is_none());
    }

    /// A bitstream may open with two major syncs in a row: at the start of the
    /// stream and at every clip a branch joins, as every branch of a full
    /// title on disc does; nowhere else.
    #[test]
    fn two_major_syncs_in_a_row_open_a_bitstream_and_nothing_else() {
        let none = || std::iter::empty();
        assert!(opens_a_bitstream(0, none()));
        assert!(opens_a_bitstream(1, none()));
        assert!(!opens_a_bitstream(2, none()));
        assert!(opens_a_bitstream(54_205, [54_205].into_iter()));
        assert!(opens_a_bitstream(54_206, [54_205].into_iter()));
        assert!(!opens_a_bitstream(54_207, [54_205].into_iter()));
        assert!(!opens_a_bitstream(54_204, [54_205].into_iter()));
    }

    /// A rule bumps the counter its catalog entry names, by the magnitude, and
    /// no other; a rule without a counter bumps none, but for
    /// `evo.protection_truncated`, which bumps the counter of `evo.container`
    /// (round 7 fix, P2).
    #[test]
    fn every_rule_bumps_the_counter_the_catalog_names() {
        for rule in RuleId::ALL {
            let mut f = Failures::default();
            f.bump(*rule, 3);
            let value = serde_json::to_value(f).unwrap();
            let fields = value.as_object().unwrap();
            let total: u64 = fields.values().map(|v| v.as_u64().unwrap()).sum();
            let counter = match rule {
                RuleId::EvoProtectionTruncated => {
                    assert_eq!(rule.info().legacy_counter, None);
                    RuleId::EvoContainer.info().legacy_counter
                }
                _ => rule.info().legacy_counter,
            };
            match counter {
                Some(name) => {
                    assert_eq!(fields[name], 3, "{} -> {name}", rule.info().id);
                    assert_eq!(total, 3, "{} bumped more than its counter", rule.info().id);
                }
                None => assert_eq!(total, 0, "{} has no counter", rule.info().id),
            }
        }
    }

    /// Every counter the TrueHD verdict reads, one at a time.
    ///
    /// This is the twin of `is_clean` on the E-AC-3 side, which a mutation pass
    /// short-circuited to `true` with nothing failing because the file had no
    /// test module. Neither did this one, and it decides the exit code of
    /// `verify` for every TrueHD stream. The list is the whole content, so the
    /// list is what is pinned -- and the count is asserted too, so a counter
    /// added to the struct and forgotten in the verdict fails here rather than
    /// passing quietly.
    #[test]
    fn every_counter_in_the_truehd_verdict_can_make_a_stream_unclean() {
        assert!(Failures::default().is_clean(), "an empty pass is clean");

        type Set = fn(&mut Failures);
        let counters: [(&str, Set); 24] = [
            ("header_parity", |s| s.header_parity = 1),
            ("major_sync_crc", |s| s.major_sync_crc = 1),
            ("major_sync_signature", |s| s.major_sync_signature = 1),
            ("framing_errors", |s| s.framing_errors = 1),
            ("extra_header_parity", |s| s.extra_header_parity = 1),
            ("extra_truncated", |s| s.extra_truncated = 1),
            ("extra_evolution_parity", |s| s.extra_evolution_parity = 1),
            ("extra_padding_nonzero", |s| s.extra_padding_nonzero = 1),
            ("evolution_container_errors", |s| {
                s.evolution_container_errors = 1
            }),
            ("oamd_errors", |s| s.oamd_errors = 1),
            ("resyncs", |s| s.resyncs = 1),
            ("skipped_bytes", |s| s.skipped_bytes = 1),
            ("trailing_bytes", |s| s.trailing_bytes = 1),
            ("config_changes", |s| s.config_changes = 1),
            ("invalid_branches", |s| s.invalid_branches = 1),
            ("substream_errors", |s| s.substream_errors = 1),
            ("block_data_bits", |s| s.block_data_bits = 1),
            ("segment_parity", |s| s.segment_parity = 1),
            ("segment_crc", |s| s.segment_crc = 1),
            ("segment_end", |s| s.segment_end = 1),
            ("sample_count", |s| s.sample_count = 1),
            ("restart_flag", |s| s.restart_flag = 1),
            ("terminator_tail", |s| s.terminator_tail = 1),
            ("unexpected_tail", |s| s.unexpected_tail = 1),
        ];
        for (name, set) in counters {
            let mut f = Failures::default();
            set(&mut f);
            assert!(!f.is_clean(), "{name} left the stream looking clean");
        }

        // and every `u64` of the struct is in that list, so a counter added
        // later cannot sit outside the verdict unnoticed: the serialized
        // struct has exactly the listed keys, each of them set by its entry
        let mut all = Failures::default();
        for (_, set) in counters {
            set(&mut all);
        }
        assert!(!all.is_clean());
        let value = serde_json::to_value(all).unwrap();
        let keys = value.as_object().unwrap();
        assert_eq!(
            keys.len(),
            counters.len(),
            "a counter is missing from the list"
        );
        for (name, _) in counters {
            assert_eq!(keys[name], 1, "{name} is not the field its entry sets");
        }
    }
}

/// Round 7, P3: the rules of what an Object Audio Metadata payload carries
/// that nothing reads, and of the reserved values round 7 adds, on TrueHD:
/// what `note_read_on` files for payloads written bit by bit
/// (`crate::oamd::vectors`). A finding is looked for by the name of its
/// rule, as the tests were written before the rules were in the catalog.
#[cfg(test)]
mod r7_oamd {
    use super::*;
    use crate::oamd::vectors as V;
    use oadec_diag::Severity;

    /// A rule of the TrueHD family by its suffix.
    fn id(suffix: &str) -> &'static str {
        match suffix {
            "unknown_element" => "evo.oamd_unknown_element",
            "unread_element" => "evo.oamd_unread_element",
            "padding" => "evo.oamd_padding",
            "reserved_value" => "evo.oamd_reserved_value",
            _ => unreachable!("{suffix}"),
        }
    }

    /// What `note_read_on` files for each payload, one access unit each:
    /// (rule, count, first message).
    fn filed(payloads: &[Vec<u8>]) -> Vec<(&'static str, u64, String)> {
        let mut diag = Diagnostics::new(8);
        for (unit, bytes) in payloads.iter().enumerate() {
            let oamd = oadec_emdf::oamd::Oamd::parse(bytes).expect("the payload parses");
            note_read_on(&mut diag, Location::unit(unit as u64, 0), &oamd);
        }
        diag.tally
            .iter()
            .map(|(rule, t)| (rule.info().id, t.count, t.first.message.clone()))
            .collect()
    }

    fn counts(found: &[(&'static str, u64, String)]) -> Vec<(&'static str, u64)> {
        found.iter().map(|(r, n, _)| (*r, *n)).collect()
    }

    fn message(found: &[(&'static str, u64, String)], suffix: &str) -> String {
        found
            .iter()
            .find(|(r, ..)| *r == id(suffix))
            .map(|(.., m)| m.clone())
            .unwrap_or_default()
    }

    /// Table 26 reserves id 3. One finding per payload that carries one:
    /// two payloads, two findings, the id, size and discard flag in the
    /// message; the payload without one files nothing.
    #[test]
    fn unknown_element_id_3_fires_the_rule_once_per_payload() {
        let found = filed(&[V::unknown_id_3(), V::clean(), V::unknown_id_3()]);
        assert_eq!(counts(&found), [(id("unknown_element"), 2)], "{found:?}");
        let text = message(&found, "unknown_element");
        assert!(
            text.contains("element ids 3 (2 bytes, discard 1)"),
            "{text}"
        );
        assert!(text.contains("table 26"), "{text}");
        assert_eq!(filed(&[V::clean()]), []);
    }

    /// Every other id table 26 reserves, each alone.
    #[test]
    fn unknown_ids_0_4_6_and_15_each_fire() {
        for element in [0, 4, 6, 15] {
            let found = filed(&[V::unknown_id(element)]);
            assert_eq!(counts(&found), [(id("unknown_element"), 1)], "id {element}");
            let text = message(&found, "unknown_element");
            assert!(
                text.contains(&format!("element ids {element} (1 byte, discard 0)")),
                "{text}"
            );
        }
    }

    /// An extended object element with no object element before it.
    #[test]
    fn extended_before_object_fires_unread_element() {
        let found = filed(&[V::extended_before_object()]);
        assert_eq!(counts(&found), [(id("unread_element"), 1)], "{found:?}");
        let text = message(&found, "unread_element");
        assert!(
            text.contains("element 0: an extended object element with no object element before it"),
            "{text}"
        );
    }

    /// Two object elements and an extended object element after them: the
    /// second object element and the extended one, in one finding.
    #[test]
    fn extended_after_second_object_fires_unread_element() {
        let found = filed(&[V::extended_after_second_object()]);
        assert_eq!(counts(&found), [(id("unread_element"), 1)], "{found:?}");
        let text = message(&found, "unread_element");
        assert!(
            text.contains("element 1: a second element of id 1"),
            "{text}"
        );
        assert!(
            text.contains("element 2: an extended object element after a second object element"),
            "{text}"
        );
    }

    /// A second trim element.
    #[test]
    fn second_trim_element_fires_unread_element() {
        let found = filed(&[V::second_trim()]);
        assert_eq!(counts(&found), [(id("unread_element"), 1)], "{found:?}");
        let text = message(&found, "unread_element");
        assert!(
            text.contains("element 2: a second element of id 2"),
            "{text}"
        );
    }

    /// Table 27 reserves `alternate_object_data_id_idx` 1 to 15.
    #[test]
    fn alternate_id_1_on_the_first_object_element_fires() {
        let found = filed(&[V::alternate_id_1()]);
        assert_eq!(counts(&found), [(id("unread_element"), 1)], "{found:?}");
        let text = message(&found, "unread_element");
        assert!(
            text.contains(
                "element 0: read with alternate_object_data_id_idx 1, which table 27 reserves"
            ),
            "{text}"
        );
    }

    /// The message says "kept unread" of the elements that are, each, and
    /// not of an element that is read: the alternate set is read, its
    /// `alternate_object_data_id_idx` is what is reserved (round 7 fix, P2).
    #[test]
    fn kept_unread_is_said_only_of_what_is_kept_unread() {
        let read = message(&filed(&[V::alternate_id_1()]), "unread_element");
        assert_eq!(
            read,
            "element 0: read with alternate_object_data_id_idx 1, which table 27 reserves"
        );
        let unread = message(
            &filed(&[V::extended_after_second_object()]),
            "unread_element",
        );
        assert_eq!(
            unread,
            "element 1: a second element of id 1, kept unread; element 2: an extended object element after a second object element, kept unread"
        );
        let trim = message(&filed(&[V::second_trim()]), "unread_element");
        assert_eq!(trim, "element 2: a second element of id 2, kept unread");
        let before = message(&filed(&[V::extended_before_object()]), "unread_element");
        assert_eq!(
            before,
            "element 0: an extended object element with no object element before it, kept unread"
        );
    }

    /// Table 36 reserves `trim_surround` 0 to 3; code 5 is -1.5 dB.
    #[test]
    fn reserved_trim_surround_code_2_counts_as_reserved_value() {
        let found = filed(&[V::trim_surround(2)]);
        assert_eq!(counts(&found), [(id("reserved_value"), 1)], "{found:?}");
        let text = message(&found, "reserved_value");
        assert!(
            text.contains("1 trim values of a reserved code (tables 36 and 37)"),
            "{text}"
        );
        assert_eq!(filed(&[V::trim_surround(5)]), []);
    }

    /// Table 33 reserves `global_trim_mode` 3.
    #[test]
    fn global_trim_mode_3_counts_as_reserved_value() {
        let found = filed(&[V::global_trim_mode_3()]);
        assert_eq!(counts(&found), [(id("reserved_value"), 1)], "{found:?}");
        let text = message(&found, "reserved_value");
        assert!(
            text.contains("1 trim elements of global_trim_mode 3 (table 33)"),
            "{text}"
        );
    }

    /// Table 42 reserves `object_div_code` 0; code 2 is 0.004026.
    #[test]
    fn object_div_code_0_counts_as_reserved_value() {
        let found = filed(&[V::divergence_code(0)]);
        assert_eq!(counts(&found), [(id("reserved_value"), 1)], "{found:?}");
        let text = message(&found, "reserved_value");
        assert!(
            text.contains("1 blocks of object_div_code 0 (table 42)"),
            "{text}"
        );
        assert_eq!(filed(&[V::divergence_code(2)]), []);
    }

    /// Table 20 reserves `zone_constraints_idx` 6 and 7.
    #[test]
    fn zone_6_counts_as_reserved_value() {
        for zone in [6, 7] {
            let found = filed(&[V::zone(zone)]);
            assert_eq!(counts(&found), [(id("reserved_value"), 1)], "zone {zone}");
            let text = message(&found, "reserved_value");
            assert!(
                text.contains("1 updates of zone_constraints_idx 6 or 7 (table 20)"),
                "{text}"
            );
        }
        assert_eq!(filed(&[V::zone(5)]), []);
    }

    /// Clause 5.6.4.14: padding is zero bits. A byte 0x01 inside the object
    /// element's size, and the trim element's two reserved bits 0b01.
    #[test]
    fn non_zero_element_padding_is_a_warning() {
        let found = filed(&[V::element_padding()]);
        assert_eq!(counts(&found), [(id("padding"), 1)], "{found:?}");
        let text = message(&found, "padding");
        assert!(
            text.contains("element 0: padding that is not zero"),
            "{text}"
        );
        let found = filed(&[V::trim_reserved_bits()]);
        assert_eq!(counts(&found), [(id("padding"), 1)], "{found:?}");
        let text = message(&found, "padding");
        assert!(
            text.contains("1 trim elements with reserved bits that are not zero"),
            "{text}"
        );
    }

    /// A byte 0x80 after the last element.
    #[test]
    fn non_zero_trailing_padding_is_a_warning() {
        let found = filed(&[V::trailing_padding()]);
        assert_eq!(counts(&found), [(id("padding"), 1)], "{found:?}");
        let text = message(&found, "padding");
        assert!(
            text.contains("padding after the last element that is not zero"),
            "{text}"
        );
    }

    /// The four are warnings with no counter of the time before rules had
    /// names: none fails a stream unless asked to.
    #[test]
    fn the_round_7_oamd_rules_are_warnings() {
        for suffix in [
            "unknown_element",
            "unread_element",
            "padding",
            "reserved_value",
        ] {
            let rule = RuleId::from_id(id(suffix)).unwrap_or_else(|| panic!("{}", id(suffix)));
            assert_eq!(rule.info().severity, Severity::Warning, "{suffix}");
            assert_eq!(rule.info().legacy_counter, None, "{suffix}");
        }
    }
}

/// Round 10, I1: a major sync that fails its CRC. The extractor passes over
/// the unit that carries one, so a scan of a stream never meets it; the scan
/// holds to the same for whatever hands it units: what such a major sync
/// says is no programme and no configuration to come back from or to.
#[cfg(test)]
mod r10_broken_major_sync {
    use super::*;
    use oadec_synth::recipe::{Made, find};
    use oadec_synth::signal::noise;
    use oadec_synth::{Above, Coding, Family, Layout, Sixteen, UnitPlan};

    fn first_sync(made: &Made) -> MajorSync {
        let stream = made.stream().expect("the stream writes");
        AccessUnit::parse(&stream.bytes, None)
            .expect("the first unit parses")
            .0
            .major_sync
            .expect("a major sync")
    }

    fn broken(ms: &MajorSync) -> MajorSync {
        MajorSync {
            crc_ok: false,
            ..ms.clone()
        }
    }

    /// The major sync of a stream of four substreams, 2 + 4 + 2 + `objects`
    /// channels, whose object presentation is of dynamic objects.
    fn with_objects(objects: usize) -> MajorSync {
        let mut layout = Layout::new(Family::TrueHd, 48_000, 2);
        layout.above = vec![Above::new(4), Above::new(2), Above::objects(objects)];
        layout.sixteen = Some(Sixteen {
            channel_count: None,
            content_description: 0b100,
            lfe_only: false,
            assignment: 0,
            isf: 0,
            dynamic_object_count: (7 + objects) as u8,
        });
        let plain = |n: usize| vec![Coding::default(); n];
        let plan = UnitPlan::uniform(&[40], &plain(2))
            .over(UnitPlan::uniform(&[40], &plain(4)))
            .over(UnitPlan::uniform(&[40], &plain(2)))
            .over(UnitPlan::uniform(&[40], &plain(objects)));
        first_sync(&Made {
            layout,
            plans: vec![plan; 2],
            pcm: (0..8 + objects as u64)
                .map(|ch| noise(80, 16, ch))
                .collect(),
        })
    }

    #[test]
    fn a_major_sync_that_fails_its_crc_changes_no_programme() {
        let (twelve, ten) = (with_objects(4), with_objects(2));
        let mut scan = Scan::named("broken", 0);
        scan.follow_programme(&twelve);
        let first = scan.program_from_sync.clone();
        assert!(first.is_some());
        scan.follow_programme(&broken(&ten));
        assert_eq!(scan.program_from_sync, first);
        scan.follow_programme(&ten);
        assert!(scan.program_from_sync.is_some());
        assert_ne!(scan.program_from_sync, first);
    }

    #[test]
    fn a_major_sync_that_fails_its_crc_is_no_configuration_to_come_back_from_or_to() {
        let recipe = |name: &str| first_sync(&find(name).expect("a recipe").make());
        let (a, b) = (recipe("plain"), recipe("rate-44100"));
        let back = change_back(&b, &a).expect("the rate comes back");
        assert!(back.contains("back to the first major sync's"), "{back}");
        assert_eq!(change_back(&broken(&b), &a), None);
        assert_eq!(change_back(&b, &broken(&a)), None);
    }
}
