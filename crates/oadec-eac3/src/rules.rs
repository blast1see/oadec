//! The catalog of the checks `verify` makes on a stream of the AC-3 family.
//!
//! Every check of the pass over an AC-3 or E-AC-3 stream was a counter, and
//! what a counter meant was said where it was printed. Each is a rule here,
//! as the checks of a TrueHD stream are: a stable name, the severity a
//! failure carries by default, the counter of `verify --json` it is counted
//! under, and the source it rests on. `oadec-diag` holds the catalog to what
//! it holds every catalog to.
//!
//! One thing a rule of this family says that a TrueHD rule does not:
//! whether a failure is a fault of what a decode delivers
//! ([`RuleId::faults_a_delivery`]). `verify` is for conformance, and fails a
//! stream for things that change neither the audio nor the metadata a decode
//! hands over; a decode of the same stream keeps its verdict
//! (`docs/exit-codes.md`).

pub use oadec_diag::{Provenance, RuleInfo};
use oadec_diag::{measured, spec};

/// ETSI TS 102 366 V1.4.1 (AC-3 and E-AC-3).
pub const TS_102_366: &str = "ETSI TS 102 366 V1.4.1";

/// ETSI TS 103 420 V1.2.1 (object audio metadata and joint object coding in
/// E-AC-3).
pub const TS_103_420: &str = "ETSI TS 103 420 V1.2.1";

/// The Blu-ray Disc Association's white paper on the BD-ROM audio visual
/// application format, whose Figure 3-4 bounds a primary audio stream.
pub const BDA: &str =
    "BDA, White Paper BD-ROM Audio Visual Application Format Specifications, version 2.5 (2011)";

/// ATSC A/52:2018 (Digital Audio Compression, AC-3 and E-AC-3), whose
/// Annex G carries E-AC-3 in an MPEG-2 transport stream for ATSC.
pub const A52: &str = "ATSC A/52:2018";

const MATRIX: &str = "docs/audit/conformance-matrix.md";
const PARITY: &str = "docs/audit/evidence/engine-round-2026-11/22-verdict-parity.json";
const CENSUS: &str = "docs/audit/evidence/engine-round-2026-11/31-ac3-census-rules.json";
/// What the rules round 10 adds find in the streams of a library: nothing.
const R10_CENSUS: &str = "docs/audit/evidence/round-10-2026-12/i4-eac3-rule-census.json";
/// What the profiles round 11 adds find in the streams at hand and in the
/// heads of a library's tracks, and why each that fails one fails it.
const R11_PROFILES: &str = "docs/audit/evidence/round-11-2026-12/p5-eac3-profiles.json";

oadec_diag::catalog! {
    /// A check `verify` makes on a stream of the AC-3 family.
    pub enum RuleId;
    /// Bytes that are no syncframe where one has to start.
    FrameSync {
        id: "frame.sync",
        severity: Error,
        legacy: Some("sync_errors"),
        summary: "a place where a syncframe has to start and none does: no sync word, a header that cannot be read, or a frame that the next sync word does not follow",
        provenance: [spec(TS_102_366, "4.3.1, E.1.2.2"), measured(MATRIX)],
    },
    /// Bytes of the stream that belong to no syncframe.
    FrameSkipped {
        id: "frame.skipped",
        severity: Error,
        legacy: Some("skipped_bytes"),
        summary: "bytes of the stream that belong to no syncframe, passed over to find the next or left at the end",
        provenance: [spec(TS_102_366, "4.3.1, E.1.2.2"), measured(MATRIX)],
    },
    /// A frame of the programme's independent substream would not decode.
    FrameDecode {
        id: "frame.decode",
        severity: Error,
        legacy: Some("decode_errors"),
        summary: "a syncframe of the independent substream whose syntax cannot be decoded",
        provenance: [spec(TS_102_366, "4.3, E.1.2"), measured(MATRIX)],
    },
    /// The frame CRC.
    FrameCrc {
        id: "frame.crc",
        severity: Error,
        legacy: Some("crc_failures"),
        summary: "the CRC-16 over a syncframe of the independent substream does not hold",
        provenance: [spec(TS_102_366, "6.10.1"), measured(MATRIX)],
    },
    /// The audio blocks reach into the bits that close the frame.
    FrameTailOverrun {
        id: "frame.tail_overrun",
        severity: Error,
        legacy: Some("tail_overruns"),
        summary: "the audio blocks of a syncframe end inside the eighteen bits that close it; the frame decodes, and a decode keeps its verdict",
        provenance: [spec(TS_102_366, "4.4.4"), measured(MATRIX)],
    },
    /// A frame of a dependent substream would not decode.
    SubstreamDecode {
        id: "substream.decode",
        severity: Error,
        legacy: Some("substream_decode_errors"),
        summary: "a syncframe of a dependent substream whose syntax cannot be decoded",
        provenance: [spec(TS_102_366, "E.1.2, E.1.3.1.2"), measured(MATRIX)],
    },
    /// The frame CRC of a dependent substream.
    SubstreamCrc {
        id: "substream.crc",
        severity: Error,
        legacy: Some("substream_crc_failures"),
        summary: "the CRC-16 over a syncframe of a dependent substream does not hold",
        provenance: [spec(TS_102_366, "6.10.1"), measured(MATRIX)],
    },
    /// The audio blocks of a dependent frame reach into its closing bits.
    SubstreamTailOverrun {
        id: "substream.tail_overrun",
        severity: Error,
        legacy: Some("substream_tail_overruns"),
        summary: "the audio blocks of a syncframe of a dependent substream end inside the eighteen bits that close it; a decode keeps its verdict",
        provenance: [spec(TS_102_366, "4.4.4"), measured(MATRIX)],
    },
    /// A dependent frame whose channels did not reach the programme.
    ProgramDependentDropped {
        id: "program.dependent_dropped",
        severity: Error,
        legacy: Some("dependent_dropped"),
        summary: "a frame of a dependent substream whose channels did not reach the programme, for whatever reason",
        provenance: [spec(TS_102_366, "E.2.8.2"), measured(MATRIX)],
    },
    /// A dependent frame with no independent substream in front of it.
    ProgramOrphanDependent {
        id: "program.orphan_dependent",
        severity: Error,
        legacy: Some("orphan_dependents"),
        summary: "a frame of a dependent substream with no independent substream before it to belong to",
        provenance: [spec(TS_102_366, "E.2.8.2"), measured(MATRIX)],
    },
    /// A dependent frame that does not line up with its independent one.
    ProgramMisaligned {
        id: "program.misaligned",
        severity: Error,
        legacy: Some("misaligned_substreams"),
        summary: "a frame of a dependent substream whose block count or sample rate is not that of its independent substream",
        provenance: [spec(TS_102_366, "E.1.3.1.2"), measured(MATRIX)],
    },
    /// A channel map that cannot be read.
    ProgramLocation {
        id: "program.location",
        severity: Error,
        legacy: Some("location_errors"),
        summary: "a frame of a dependent substream whose custom channel map cannot be read",
        provenance: [spec(TS_102_366, "E.1.3.1.7, E.1.3.1.8, Table E.1.4"), measured(MATRIX)],
    },
    /// More channels than a programme may carry.
    ProgramOverCapacity {
        id: "program.over_capacity",
        severity: Error,
        legacy: Some("channels_over_capacity"),
        summary: "a channel past the sixteen a programme may carry, which was dropped",
        provenance: [spec(TS_102_366, "E.2.8.2"), measured(MATRIX)],
    },
    /// The channels of the programme changed.
    ProgramLayoutChange {
        id: "program.layout_change",
        severity: Error,
        legacy: Some("layout_changes"),
        summary: "a frame group whose channels are not the channels the programme began with",
        provenance: [measured(MATRIX)],
    },
    /// The sampling frequency of the programme changed.
    ProgramRateChange {
        id: "program.rate_change",
        severity: Error,
        legacy: None,
        summary: "a frame group whose sampling frequency is not that of the group before it, said by an independent frame that is sound: no output of one rate holds both, so a decode ends there or begins a new part",
        provenance: [measured("docs/eac3.md")],
    },
    /// Two frames of one substream in one group.
    ProgramDuplicateFrame {
        id: "program.duplicate_frame",
        severity: Error,
        legacy: Some("duplicate_substream_frames"),
        summary: "a frame of a substream that already had a frame in its group; only the first reaches the decoder",
        provenance: [spec(TS_102_366, "E.1.3.1.2"), measured(MATRIX)],
    },
    /// A substream that stopped supplying frames.
    ProgramStalledSubstream {
        id: "program.stalled_substream",
        severity: Error,
        legacy: Some("stalled_substreams"),
        summary: "a substream that stopped supplying frames and was flushed so that the groups after it could be delivered",
        provenance: [spec(TS_102_366, "E.1.3.1.2"), measured(MATRIX)],
    },
    /// A group delivered without one of its frames.
    ProgramMissingFrame {
        id: "program.missing_frame",
        severity: Error,
        legacy: Some("missing_substream_frames"),
        summary: "a frame group delivered without the frame of one of its substreams, which never came out of its decoder",
        provenance: [spec(TS_102_366, "E.1.3.1.2"), measured(MATRIX)],
    },
    /// Silence for damaged frames that a decode left out.
    ProgramSilenceLeftOut {
        id: "program.silence_left_out",
        severity: Error,
        legacy: None,
        summary: "samples of silence for damaged frames that a decode left out, more than 4.002 seconds and 16 samples for each byte of them, and once a frame group; `verify` counts every frame and never fires it",
        provenance: [measured("docs/eac3.md")],
    },
    /// A frame without its EMDF container.
    EmdfMissingContainer {
        id: "emdf.missing_container",
        severity: Error,
        legacy: Some("missing_containers"),
        summary: "in a substream that carries EMDF, a syncframe whose skip fields hold no container that opens: erased, broken, or of a length its syntax disagrees with",
        provenance: [spec(TS_103_420, "8.2, 8.3.1"), spec(TS_102_366, "H.1"), measured(MATRIX)],
    },
    /// A payload configuration outside the table.
    EmdfPayloadConfig {
        id: "emdf.payload_config",
        severity: Error,
        legacy: Some("payload_config_violations"),
        summary: "a field of the configuration of an Object Audio Metadata or JOC payload outside what the table fixes; a decode keeps its verdict",
        provenance: [spec(TS_103_420, "Table 56"), measured(MATRIX)],
    },
    /// The complexity index and the object total disagree.
    BsiComplexityIndex {
        id: "bsi.complexity_index",
        severity: Error,
        legacy: Some("complexity_mismatches"),
        summary: "complexity_index_type_a is not the total of beds and objects the Object Audio Metadata declares, or is more than 16; a decode keeps its verdict",
        provenance: [spec(TS_103_420, "8.3.2.2"), measured(MATRIX)],
    },
    /// An Object Audio Metadata payload that will not parse.
    OamdParse {
        id: "oamd.parse",
        severity: Error,
        legacy: Some("oamd_errors"),
        summary: "an Object Audio Metadata payload that cannot be parsed",
        provenance: [spec(TS_103_420, "clause 5"), measured(MATRIX)],
    },
    /// A payload an object output can make nothing of.
    OamdUnusable {
        id: "oamd.unusable",
        severity: Error,
        legacy: Some("oamd_unusable"),
        summary: "an Object Audio Metadata payload that parses and has no object element, or describes other beds or another number of objects than the first payload that says what the programme of the stream is: an object output can make nothing of it and says so",
        provenance: [measured(PARITY), measured(MATRIX)],
    },
    /// An element whose declared size is not its size.
    OamdStaleSize {
        id: "oamd.stale_size",
        severity: Warning,
        legacy: Some("oamd_stale_sizes"),
        summary: "an element of an Object Audio Metadata payload whose declared size is not the size its syntax takes; counted, and the default verdict does not rest on it",
        provenance: [spec(TS_103_420, "clause 5"), measured(MATRIX)],
    },
    /// An Object Audio Metadata payload of another syntax version.
    OamdVersion {
        id: "oamd.version",
        severity: Warning,
        legacy: None,
        summary: "an Object Audio Metadata payload declares a syntax version other than 0, the only one ETSI TS 103 420 V1.2.1 defines; it is read with that syntax, and its size and object count checks still hold it",
        provenance: [spec(TS_103_420, "5.6.0.1")],
    },
    /// A reserved code an Object Audio Metadata payload is read on past.
    OamdReservedValue {
        id: "oamd.reserved_value",
        severity: Warning,
        legacy: None,
        summary: "an Object Audio Metadata payload codes a value the standard reserves and is read on: object_size_idx 3 as no size, object_div_mode 3 as no divergence; trim_surround and trim_height 0 to 3 as no trim, global_trim_mode 3, object_div_code 0 and zone_constraints_idx 6 and 7 marked; position code 63, past the last value, as the wall",
        provenance: [spec(TS_103_420, "5.5.11, table 17; 5.5.14, table 40; tables 20, 33, 36, 37, 42; 5.6.1.1.8, 5.6.1.1.9")],
    },
    /// An Object Audio Metadata element of a reserved id (round 7).
    OamdUnknownElement {
        id: "oamd.unknown_element",
        severity: Warning,
        legacy: None,
        summary: "an Object Audio Metadata payload carries an element of an id the standard reserves (0, 3, 4, 6 to 15); it is kept as its bytes and nothing reads it",
        provenance: [spec(TS_103_420, "5.6.4.2, table 26")],
    },
    /// An Object Audio Metadata element nothing reads (round 7).
    OamdUnreadElement {
        id: "oamd.unread_element",
        severity: Warning,
        legacy: None,
        summary: "an Object Audio Metadata payload carries an element no output reads: an extended object element with no object element to read it against, a second element of an id, or an element read with an alternate_object_data_id_idx the standard reserves",
        provenance: [spec(TS_103_420, "5.5.13; 5.6.4.4, table 27")],
    },
    /// Object Audio Metadata padding that is not zero (round 7).
    OamdPadding {
        id: "oamd.padding",
        severity: Warning,
        legacy: None,
        summary: "an Object Audio Metadata payload has padding, or reserved bits of its trim element, that are not zero bits",
        provenance: [spec(TS_103_420, "5.6.4.14; 5.5.12")],
    },
    /// A JOC payload that will not parse.
    JocParse {
        id: "joc.parse",
        severity: Error,
        legacy: Some("joc_errors"),
        summary: "a JOC payload that cannot be parsed",
        provenance: [spec(TS_103_420, "clause 6"), measured(MATRIX)],
    },
    /// A reserved extension configuration.
    JocReservedExtConfig {
        id: "joc.reserved_ext_config",
        severity: Error,
        legacy: Some("joc_reserved_ext_config"),
        summary: "a JOC payload whose joc_ext_config_idx is reserved: what follows cannot be read, and the matrices of the frame before are held in its place",
        provenance: [spec(TS_103_420, "Table 49"), measured(MATRIX)],
    },
    /// A JOC payload of another size than it declares.
    JocSizeMismatch {
        id: "joc.size_mismatch",
        severity: Error,
        legacy: Some("joc_size_mismatches"),
        summary: "a JOC payload whose declared size is not the size its syntax takes",
        provenance: [spec(TS_103_420, "clause 6"), measured(MATRIX)],
    },
    /// A container of another syntax version.
    EmdfSyntaxVersion {
        id: "emdf.syntax_version",
        severity: Info,
        legacy: None,
        summary: "an EMDF container declares a syntax version other than 0, the version of the syntax it is read by",
        provenance: [spec(TS_102_366, "H.2.2.2.2"), measured(CENSUS)],
    },
    /// The reserved primary protection length.
    EmdfProtectionReserved {
        id: "emdf.protection_reserved",
        severity: Info,
        legacy: None,
        summary: "an EMDF container codes its primary protection length as 00, which the table reserves",
        provenance: [spec(TS_102_366, "H.2.2.4.1, Table H.2.5"), measured(CENSUS)],
    },
    /// A container that declares another protection than the one before it.
    EmdfProtectionChanged {
        id: "emdf.protection_changed",
        severity: Info,
        legacy: None,
        summary: "an EMDF container declares another key identifier, or another length of a protection word, than the container before it: what is counted is what is declared, and no word is read",
        provenance: [spec(TS_102_366, "H.2.2.2.3, H.2.2.4"), measured(CENSUS)],
    },
    /// A payload duration of more groups than the clause allows.
    EmdfDurationGroups {
        id: "emdf.duration_groups",
        severity: Warning,
        legacy: None,
        summary: "a payload of an EMDF container codes its duration in more than the two groups of eleven bits the clause allows; the field is read on, and a value past 32 bits breaks the container",
        provenance: [spec(TS_102_366, "H.2.2.3.4")],
    },
    /// The reserved bit after the sample offset.
    EmdfReservedBit {
        id: "emdf.reserved_bit",
        severity: Info,
        legacy: None,
        summary: "a payload of an EMDF container sets the reserved bit that follows its sample offset",
        provenance: [spec(TS_102_366, "H.2.1.3")],
    },
    /// Fill after a container that is not zero.
    EmdfContainerPadding {
        id: "emdf.container_padding",
        severity: Info,
        legacy: None,
        summary: "a bit between the end of an EMDF container's syntax and the byte its length names is not zero",
        provenance: [spec(TS_102_366, "H.2.2.1.2")],
    },
    /// A payload id no table defines.
    EmdfPayloadUnknown {
        id: "emdf.payload_unknown",
        severity: Info,
        legacy: None,
        summary: "a payload whose id neither ETSI TS 102 366 Table H.2.3 nor ETSI TS 103 420 Table 55 defines; it is stepped over by its size, once a payload",
        provenance: [spec(TS_102_366, "H.2.2.2.4, Table H.2.3"), spec(TS_103_420, "Table 55")],
    },
    /// A defined payload oadec does not read.
    EmdfPayloadUnparsed {
        id: "emdf.payload_unparsed",
        severity: Info,
        legacy: None,
        summary: "a payload of id 3 to 7, which Table H.2.3 defines and oadec does not read; it is stepped over by its size, once a payload",
        provenance: [spec(TS_102_366, "H.2.2.2.4, Table H.2.3")],
    },
    /// A container whose length ends inside its protection block.
    EmdfProtectionTruncated {
        id: "emdf.protection_truncated",
        severity: Error,
        legacy: None,
        summary: "an EMDF container whose declared length ends inside its protection block, every payload before it whole: it is named for what is cut and not counted as a missing container, its payloads are not used, as those of a container that does not open, and the words are not read",
        provenance: [spec(TS_102_366, "H.2.1.1, H.2.1.4, H.2.2.1.2")],
    },
    /// The JOC sequence counter starts again.
    JocSequenceRestart {
        id: "joc.sequence_restart",
        severity: Info,
        legacy: None,
        summary: "a JOC payload after the first whose sequence counter is 0: the first frame after a splice",
        provenance: [spec(TS_103_420, "6.3.3.3"), measured(CENSUS)],
    },
    /// The JOC sequence counter does not follow.
    JocSequenceGap {
        id: "joc.sequence_gap",
        severity: Info,
        legacy: None,
        summary: "a JOC payload whose sequence counter is neither 0 nor the one after the counter of the payload before it: frames are missing, repeated or out of order",
        provenance: [spec(TS_103_420, "6.3.3.3"), measured(CENSUS)],
    },
    /// A frame that should carry a JOC payload and does not.
    JocMissingPayload {
        id: "joc.missing_payload",
        severity: Error,
        legacy: None,
        summary: "a syncframe of an object programme with an EMDF container and no JOC payload in it, where the stream has not ended its objects: the matrices of the frame before are held in its place",
        provenance: [spec(TS_103_420, "8.2, Table 55")],
    },
    /// The objects end or begin inside the stream, or are laid out anew.
    JocProgramChange {
        id: "joc.program_change",
        severity: Error,
        legacy: None,
        summary: "the JOC objects end or begin inside the stream, or the downmix configuration, the channels or the number of objects of the payloads change: a file of objects ends there, and a render plays the channels where the objects end; a decode of the channels keeps its verdict",
        provenance: [spec(TS_103_420, "6.3.2, 8.3")],
    },
    /// JOC in a stream that does not declare it.
    JocUndeclared {
        id: "joc.undeclared",
        severity: Error,
        legacy: None,
        summary: "a JOC payload in a syncframe whose addbsi does not declare the JOC extension: a player that goes by the declaration plays the channels alone; a decode keeps its verdict",
        provenance: [spec(TS_103_420, "8.3.1, 8.3.2.1")],
    },
    /// A second container that does not open.
    EmdfBrokenContainer {
        id: "emdf.broken_container",
        severity: Error,
        legacy: None,
        summary: "a place in the skip fields where a container stands and does not open, beside one that does: whatever it carried is lost",
        provenance: [spec(TS_102_366, "H.2.1.1, H.2.2.1")],
    },
    /// An exponent strategy of reuse with nothing to reuse (round 10).
    AudblkExponentReuse {
        id: "audblk.exponent_reuse",
        severity: Warning,
        legacy: None,
        summary: "an exponent strategy says reuse where there are no exponents before it: a channel's or the LFE channel's in block 0, the coupling channel's in block 0 or in the block coupling begins in; the exponents left from before are used",
        provenance: [spec(TS_102_366, "4.4.3.21, 4.4.3.22, 4.4.3.23; 4.5, items 3 and 4"), measured(R10_CENSUS)],
    },
    /// Another element that says reuse with nothing before it (round 10).
    AudblkParameterReuse {
        id: "audblk.parameter_reuse",
        severity: Warning,
        legacy: None,
        summary: "an element says reuse where the standard forbids it: cplstre, rematstr, baie, snroffste or deltbae in block 0, cplleake, cplcoe or cpldeltbae in the block coupling, or the channel's coupling, begins in; what was left from before is used",
        provenance: [spec(TS_102_366, "4.4.3.7, 4.4.3.14, 4.4.3.19, 4.4.3.30, 4.4.3.36, 4.4.3.44, 4.4.3.48, 4.4.3.49"), measured(R10_CENSUS)],
    },
    /// An element reused although its size changed (round 10).
    AudblkReuseAfterChange {
        id: "audblk.reuse_after_change",
        severity: Warning,
        legacy: None,
        summary: "an element is reused from the block before although what its size depends on changed: a channel's exponents after its end mantissa moved, the coupling channel's after the coupling range moved, the rematrixing flags after their number changed",
        provenance: [spec(TS_102_366, "4.5, item 6"), measured(R10_CENSUS)],
    },
    /// Coupling of one channel, or in a frame of one (round 10).
    AudblkCouplingChannels {
        id: "audblk.coupling_channels",
        severity: Warning,
        legacy: None,
        summary: "a block uses coupling in a 1/0 or 1+1 frame, or with fewer than two channels in coupling",
        provenance: [spec(TS_102_366, "4.5, item 5"), measured(R10_CENSUS)],
    },
    /// Spectral extension with an empty region (round 10).
    AudblkSpxRegion {
        id: "audblk.spx_region",
        severity: Warning,
        legacy: None,
        summary: "spectral extension with no region to copy from, its copy start at or above its begin, or none to fill, its end at or below its begin",
        provenance: [spec(TS_102_366, "E.1.3.3.4, E.1.3.3.5, E.1.3.3.6, E.2.6.4.1"), measured(R10_CENSUS)],
    },
    /// The reserved delta bit allocation code (round 10).
    AudblkDeltaReserved {
        id: "audblk.delta_reserved",
        severity: Warning,
        legacy: None,
        summary: "a delta bit allocation code (cpldeltbae or deltbae) of 3, which the table reserves and after which a decoder should mute; it is read as no delta",
        provenance: [spec(TS_102_366, "4.4.3.48, 4.4.3.49, Table 4.11"), measured(R10_CENSUS)],
    },
    /// Delta bit allocation past the fifty bands (round 10).
    AudblkDeltaRange {
        id: "audblk.delta_range",
        severity: Warning,
        legacy: None,
        summary: "delta bit allocation segments (cpldeltoffst and cpldeltlen, or deltoffst and deltlen) that add up past the fifty bands of the masking curve; the bands past it are left as they are",
        provenance: [spec(TS_102_366, "6.2.2.6; 6.10.2, items 15 and 16"), measured(R10_CENSUS)],
    },
    /// The reserved dialogue level (round 10).
    BsiDialnormReserved {
        id: "bsi.dialnorm_reserved",
        severity: Warning,
        legacy: None,
        summary: "a frame codes dialnorm, or dialnorm2, as 0, which the clause reserves and a decoder takes as -31 dB",
        provenance: [spec(TS_102_366, "4.4.2.8, 4.4.2.16"), measured(R10_CENSUS)],
    },
    /// A frame-level enable flag for a tool the frame does not use (round 10).
    AudfrmUnusedFlag {
        id: "audfrm.unused_flag",
        severity: Info,
        legacy: None,
        summary: "an E-AC-3 frame sets an enable flag for a tool it then does not use: ahte with no channel coded with the hybrid transform, transproce with no channel in transient pre-noise processing, spxattene with no channel attenuated, frmfgaincode with no fast gain codes sent",
        provenance: [spec(TS_102_366, "E.1.3.2.2, E.1.3.2.4, E.1.3.2.8, E.1.3.2.11"), measured(R10_CENSUS)],
    },
    /// AC-3 blocks 0 and 1 past five eighths of the frame (round 10).
    FrameFiveEighths {
        id: "frame.five_eighths",
        severity: Warning,
        legacy: None,
        summary: "an AC-3 frame's syncinfo, bsi and blocks 0 and 1 run past the first five eighths of the frame, which crc1 covers, or the mantissas of block 5, the declared auxiliary data and the error check take more than the last three eighths: a decoder that starts at that point reads what it has not checked",
        provenance: [spec(TS_102_366, "4.5, items 1 and 2; 6.10.1, Table 6.34"), measured(R10_CENSUS)],
    },
    /// Substreams out of their order (round 10).
    SubstreamOrder {
        id: "substream.order",
        severity: Warning,
        legacy: None,
        summary: "a syncframe out of the order of substreams: an independent substream whose id is neither 0 nor the one after the independent substream before it, a dependent substream whose id is not the one after the dependent substream before it in its group, or one after an independent substream converted from AC-3, which has none",
        provenance: [spec(TS_102_366, "E.1.3.1.1, E.1.3.1.2"), measured(R10_CENSUS)],
    },
    /// An independent substream that does not line up with substream 0
    /// (round 10).
    SubstreamAlignment {
        id: "substream.alignment",
        severity: Warning,
        legacy: None,
        summary: "an independent substream other than 0 whose block count or sample rate is not that of independent substream 0",
        provenance: [spec(TS_102_366, "E.1.3.1.2"), measured(R10_CENSUS)],
    },
    /// An Object Audio Metadata or JOC payload more than once in a frame
    /// (round 10).
    EmdfPayloadFrequency {
        id: "emdf.payload_frequency",
        severity: Warning,
        legacy: None,
        summary: "a syncframe whose EMDF containers carry the Object Audio Metadata payload, or the JOC payload, more than once, where the table allows one a frame; every OAMD payload is read, and the first JOC payload that can be",
        provenance: [spec(TS_103_420, "8.2, Table 55"), measured(R10_CENSUS)],
    },
    /// `verify --require-disc bd`: a stream Blu-ray Disc does not take as
    /// primary audio (round 10).
    DiscBdPrimary {
        id: "disc.bd_primary",
        severity: Error,
        legacy: None,
        summary: "verify --require-disc bd: the stream is no primary audio stream of a Blu-ray Disc, which takes Dolby Digital to 640 kbit/s and 5.1 and Dolby Digital Plus to 4.736 Mbit/s and 7.1, at 48 kHz",
        provenance: [spec(BDA, "3.4.1, Figure 3-4"), measured(R10_CENSUS)],
    },
    /// `verify --require-profile bd-secondary`: a stream Blu-ray Disc does
    /// not take as secondary audio (round 11).
    DiscBdSecondary {
        id: "disc.bd_secondary",
        severity: Error,
        legacy: None,
        summary: "verify --require-profile bd-secondary: the stream is no secondary audio stream of a Blu-ray Disc, which takes Dolby Digital Plus to 256 kbit/s and 5.1, at 48 kHz, and no Dolby Digital",
        provenance: [spec(BDA, "3.4.2, Figure 3-5"), measured(R11_PROFILES)],
    },
    /// `verify --require-profile atsc`: an E-AC-3 stream an ATSC transport
    /// stream cannot carry in access units as Annex G of A/52 builds them
    /// (round 11).
    ProfileAtsc {
        id: "profile.atsc",
        severity: Error,
        legacy: None,
        summary: "verify --require-profile atsc: the stream breaks what A/52 Annex G asks of an E-AC-3 access unit: six blocks of every substream present, beginning with independent substream 0 of stream type 0, counted, in frames of fewer than six blocks, from a first that begins with convsync set",
        provenance: [spec(A52, "Annex G, 3.3"), measured(R11_PROFILES)],
    },
    /// `verify --require-profile cmaf`: a stream a CMAF track of the Core
    /// Audio Media Profile cannot carry (round 11).
    ProfileCmaf {
        id: "profile.cmaf",
        severity: Error,
        legacy: None,
        summary: "verify --require-profile cmaf: the stream breaks a constraint TS 102 366 Annex J puts on a CMAF track of the Core Audio Media Profile: a track that begins with its first sample, samples of six blocks of every substream, each opening with convsync set where frames have fewer, parameters that stay constant, one independent and at most one dependent substream, 48 kHz, 3024 kbit/s at most",
        provenance: [spec(TS_102_366, "J.1.4.1, J.1.5, J.3, F.1"), measured(R11_PROFILES)],
    },
}

impl RuleId {
    /// The rule a [`crate::Breach`] of the syntax of a frame breaks.
    #[must_use]
    pub fn of_breach(kind: crate::BreachKind) -> Self {
        use crate::BreachKind as K;
        match kind {
            K::ExponentReuse => Self::AudblkExponentReuse,
            K::ParameterReuse => Self::AudblkParameterReuse,
            K::ReuseAfterChange => Self::AudblkReuseAfterChange,
            K::CouplingChannels => Self::AudblkCouplingChannels,
            K::SpxRegion => Self::AudblkSpxRegion,
            K::DeltaReserved => Self::AudblkDeltaReserved,
            K::DeltaRange => Self::AudblkDeltaRange,
            K::DialnormReserved => Self::BsiDialnormReserved,
            K::UnusedFrameFlag => Self::AudfrmUnusedFlag,
            K::FiveEighths => Self::FrameFiveEighths,
        }
    }
}

impl RuleId {
    /// Whether a failure of this rule is a fault of what a decode delivers.
    ///
    /// A frame that ends inside its own tail decodes to audio three decoders
    /// agree on; a payload configuration outside the table and a complexity
    /// index that disagrees with the object total change neither the audio
    /// nor the metadata; nor does JOC that no `addbsi` declares, and where the
    /// objects of a programme end or change, an output of them says so itself.
    /// `verify` counts them and exits 7, and a decode of
    /// the same stream keeps its verdict (`docs/exit-codes.md`). A rule that
    /// fails no stream by default is no fault of a delivery either, and nor
    /// is a disc format the run asked the stream to fit.
    #[must_use]
    pub fn faults_a_delivery(self) -> bool {
        !matches!(
            self,
            Self::FrameTailOverrun
                | Self::SubstreamTailOverrun
                | Self::EmdfPayloadConfig
                | Self::BsiComplexityIndex
                | Self::JocProgramChange
                | Self::JocUndeclared
                | Self::DiscBdPrimary
                | Self::DiscBdSecondary
                | Self::ProfileAtsc
                | Self::ProfileCmaf
        ) && self.info().severity >= oadec_diag::Severity::Error
    }
}

/// The catalog as the part of `docs/conformance-rules.md` that is about the
/// AC-3 family.
#[must_use]
pub fn markdown() -> String {
    let mut out = String::from(
        "\n## AC-3 and E-AC-3\n\
         \n\
         Every check `oadec verify` makes on an AC-3 or E-AC-3 stream. This part is\n\
         generated from `crates/oadec-eac3/src/rules.rs`. The last column says\n\
         whether a failure is a fault of what a decode delivers: `verify` fails a\n\
         stream for the others too, and a decode of the same stream keeps its\n\
         verdict (`docs/exit-codes.md`).\n\
         \n\
         | Rule | Default | What a failure means | Source | Counter | A fault of a delivery |\n\
         |---|---|---|---|---|---|\n",
    );
    let rows = oadec_diag::markdown_rows::<RuleId>();
    for (rule, row) in RuleId::ALL.iter().zip(rows.lines()) {
        let delivery = if rule.faults_a_delivery() {
            "yes"
        } else {
            "no"
        };
        out.push_str(row);
        out.push_str(&format!(" {delivery} |\n"));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use oadec_diag::Severity;
    use std::path::Path;

    fn repo_root() -> &'static Path {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(Path::parent)
            .unwrap()
    }

    /// What `oadec-diag` holds every catalog to: a name used once and well
    /// formed, a counter for one rule, no rule heavier than its source
    /// carries.
    #[test]
    fn the_catalog_has_none_of_the_faults_of_a_catalog() {
        assert_eq!(oadec_diag::faults::<RuleId>(), Vec::<String>::new());
        let mut named_first = Vec::new();
        for rule in RuleId::ALL {
            assert_eq!(RuleId::from_id(rule.info().id), Some(*rule));
            match rule.info().legacy_counter {
                // a check that was a counter before it had a name
                Some(counter) => assert_eq!(RuleId::from_legacy_counter(counter), Some(*rule)),
                None => named_first.push(rule.info().id),
            }
        }
        // the ones that came with their names: a sampling frequency that
        // changes (round 19), silence a decode left out (round 21), what an
        // Object Audio Metadata
        // payload is read on past, what a container declares of its
        // protection, what round 7 holds a container's syntax to, and the
        // sequence counter of the JOC payloads
        assert_eq!(
            named_first,
            [
                "program.rate_change",
                "program.silence_left_out",
                "oamd.version",
                "oamd.reserved_value",
                "oamd.unknown_element",
                "oamd.unread_element",
                "oamd.padding",
                "emdf.syntax_version",
                "emdf.protection_reserved",
                "emdf.protection_changed",
                "emdf.duration_groups",
                "emdf.reserved_bit",
                "emdf.container_padding",
                "emdf.payload_unknown",
                "emdf.payload_unparsed",
                "emdf.protection_truncated",
                "joc.sequence_restart",
                "joc.sequence_gap",
                "joc.missing_payload",
                "joc.program_change",
                "joc.undeclared",
                "emdf.broken_container",
                "audblk.exponent_reuse",
                "audblk.parameter_reuse",
                "audblk.reuse_after_change",
                "audblk.coupling_channels",
                "audblk.spx_region",
                "audblk.delta_reserved",
                "audblk.delta_range",
                "bsi.dialnorm_reserved",
                "audfrm.unused_flag",
                "frame.five_eighths",
                "substream.order",
                "substream.alignment",
                "emdf.payload_frequency",
                "disc.bd_primary",
                "disc.bd_secondary",
                "profile.atsc",
                "profile.cmaf",
            ]
        );
    }

    /// They count what a stream is, and judge nothing until a count of
    /// streams says what each is worth: none fails a stream by default, and
    /// none is a warning yet.
    ///
    /// Two exceptions, decided in round 6 and no others: what an Object Audio
    /// Metadata payload is read on past, a syntax version the standard does
    /// not define (`oamd.version`) and a code it reserves (`oamd.reserved_value`).
    /// Their TrueHD counterparts, `evo.oamd_version` and
    /// `evo.oamd_reserved_value`, are warnings, and what they say is the same
    /// in both formats: the payload was read with a syntax or past a value no
    /// table defines. Neither fails a stream by default.
    ///
    /// Two more, decided in round 7 (plan K6): a payload duration of more
    /// groups than clause H.2.2.3.4 allows is a warning, as the two above,
    /// and a container whose length ends inside its protection block is an
    /// error, as the missing container it was counted as before.
    ///
    /// Three more, decided in round 7 (K6, K9): what an Object Audio
    /// Metadata payload carries that nothing reads, an element of a reserved
    /// id (`oamd.unknown_element`) or one no output reads
    /// (`oamd.unread_element`), and padding that is not zero
    /// (`oamd.padding`), are warnings, as `oamd.reserved_value` is. The list
    /// is exactly these seven: one that leaves the catalog, or an eighth that
    /// joins the list, fails this test.
    ///
    /// Round 10 (I4) adds the constraints TS 102 366 puts on the syntax of a
    /// frame and on the order of its substreams, and the frequency Table 55
    /// of TS 103 420 gives the object payloads. Each is a "shall" of the
    /// standard and none fired on a library (`R10_CENSUS`); they are
    /// warnings, as the TrueHD rules of the same kind are
    /// (`segment.block_count`, `au.sync_emulation`), and fail no stream by
    /// default. One is information: an enable flag set for a tool the frame
    /// does not use (`audfrm.unused_flag`), which changes nothing decoded.
    /// And one is an error that only a run asks for, as the TrueHD rule of
    /// a disc is: a stream no Blu-ray Disc takes as primary audio, under
    /// `--require-disc bd` (`disc.bd_primary`). Round 11 adds three more of
    /// that kind, each asked for by `--require-profile`: Blu-ray Disc's
    /// secondary audio, an ATSC access unit and a CMAF track.
    ///
    /// Round 19 adds a sampling frequency that changes in the middle of the
    /// stream (`program.rate_change`), an error as a change of its channels
    /// (`program.layout_change`) is, and round 21 the silence for damaged
    /// frames a decode left out (`program.silence_left_out`), an error as a
    /// frame that is missing is.
    #[test]
    fn a_rule_that_came_with_its_name_is_information() {
        const EXCEPTIONS: [(&str, Severity); 29] = [
            ("program.rate_change", Severity::Error),
            ("program.silence_left_out", Severity::Error),
            ("oamd.version", Severity::Warning),
            ("oamd.reserved_value", Severity::Warning),
            ("oamd.unknown_element", Severity::Warning),
            ("oamd.unread_element", Severity::Warning),
            ("oamd.padding", Severity::Warning),
            ("emdf.duration_groups", Severity::Warning),
            ("emdf.protection_truncated", Severity::Error),
            ("joc.missing_payload", Severity::Error),
            ("joc.program_change", Severity::Error),
            ("joc.undeclared", Severity::Error),
            ("emdf.broken_container", Severity::Error),
            ("audblk.exponent_reuse", Severity::Warning),
            ("audblk.parameter_reuse", Severity::Warning),
            ("audblk.reuse_after_change", Severity::Warning),
            ("audblk.coupling_channels", Severity::Warning),
            ("audblk.spx_region", Severity::Warning),
            ("audblk.delta_reserved", Severity::Warning),
            ("audblk.delta_range", Severity::Warning),
            ("bsi.dialnorm_reserved", Severity::Warning),
            ("frame.five_eighths", Severity::Warning),
            ("substream.order", Severity::Warning),
            ("substream.alignment", Severity::Warning),
            ("emdf.payload_frequency", Severity::Warning),
            ("disc.bd_primary", Severity::Error),
            ("disc.bd_secondary", Severity::Error),
            ("profile.atsc", Severity::Error),
            ("profile.cmaf", Severity::Error),
        ];
        let mut excepted = Vec::new();
        for rule in RuleId::ALL {
            let info = rule.info();
            if info.legacy_counter.is_none() {
                match EXCEPTIONS.iter().find(|(id, _)| *id == info.id) {
                    Some(&(_, severity)) => {
                        assert_eq!(info.severity, severity, "{}", info.id);
                        excepted.push(info.id);
                    }
                    None => assert_eq!(info.severity, Severity::Info, "{}", info.id),
                }
            }
        }
        assert_eq!(
            excepted,
            [
                "program.rate_change",
                "program.silence_left_out",
                "oamd.version",
                "oamd.reserved_value",
                "oamd.unknown_element",
                "oamd.unread_element",
                "oamd.padding",
                "emdf.duration_groups",
                "emdf.protection_truncated",
                "joc.missing_payload",
                "joc.program_change",
                "joc.undeclared",
                "emdf.broken_container",
                "audblk.exponent_reuse",
                "audblk.parameter_reuse",
                "audblk.reuse_after_change",
                "audblk.coupling_channels",
                "audblk.spx_region",
                "audblk.delta_reserved",
                "audblk.delta_range",
                "bsi.dialnorm_reserved",
                "frame.five_eighths",
                "substream.order",
                "substream.alignment",
                "emdf.payload_frequency",
                "disc.bd_primary",
                "disc.bd_secondary",
                "profile.atsc",
                "profile.cmaf",
            ],
            "the exceptions are these twenty-eight, and all are in the catalog"
        );
    }

    #[test]
    fn every_measured_source_is_in_the_repository() {
        for rule in RuleId::ALL {
            for p in rule.info().provenance {
                if let Provenance::Measured { evidence } = p {
                    assert!(
                        repo_root().join(evidence).is_file(),
                        "{}: {evidence} is not in the repository",
                        rule.info().id
                    );
                }
            }
        }
    }

    /// The things `verify` counts and a delivery does not, and the rules that
    /// fail no stream.
    #[test]
    fn what_is_no_fault_of_a_delivery_is_these_and_no_other() {
        let not: Vec<&str> = RuleId::ALL
            .iter()
            .filter(|r| !r.faults_a_delivery())
            .map(|r| r.info().id)
            .collect();
        assert_eq!(
            not,
            [
                "frame.tail_overrun",
                "substream.tail_overrun",
                "emdf.payload_config",
                "bsi.complexity_index",
                "oamd.stale_size",
                "oamd.version",
                "oamd.reserved_value",
                "oamd.unknown_element",
                "oamd.unread_element",
                "oamd.padding",
                "emdf.syntax_version",
                "emdf.protection_reserved",
                "emdf.protection_changed",
                "emdf.duration_groups",
                "emdf.reserved_bit",
                "emdf.container_padding",
                "emdf.payload_unknown",
                "emdf.payload_unparsed",
                "joc.sequence_restart",
                "joc.sequence_gap",
                "joc.program_change",
                "joc.undeclared",
                "audblk.exponent_reuse",
                "audblk.parameter_reuse",
                "audblk.reuse_after_change",
                "audblk.coupling_channels",
                "audblk.spx_region",
                "audblk.delta_reserved",
                "audblk.delta_range",
                "bsi.dialnorm_reserved",
                "audfrm.unused_flag",
                "frame.five_eighths",
                "substream.order",
                "substream.alignment",
                "emdf.payload_frequency",
                "disc.bd_primary",
                "disc.bd_secondary",
                "profile.atsc",
                "profile.cmaf",
            ]
        );
        for rule in RuleId::ALL {
            if rule.info().severity < Severity::Error {
                assert!(!rule.faults_a_delivery(), "{}", rule.info().id);
            }
        }
    }

    /// The rules round 7 adds are in the catalog, each with the severity
    /// plan K6 gives it, and with no counter of the time before rules had
    /// names.
    #[test]
    fn the_round_7_rules_are_in_the_catalog() {
        for (id, severity) in [
            ("emdf.duration_groups", Severity::Warning),
            ("emdf.reserved_bit", Severity::Info),
            ("emdf.container_padding", Severity::Info),
            ("emdf.payload_unknown", Severity::Info),
            ("emdf.payload_unparsed", Severity::Info),
            ("emdf.protection_truncated", Severity::Error),
        ] {
            let rule = RuleId::from_id(id).unwrap_or_else(|| panic!("{id} is not in the catalog"));
            assert_eq!(rule.info().severity, severity, "{id}");
            assert!(rule.info().legacy_counter.is_none(), "{id}");
        }
    }

    /// Every kind of breach the parser records is filed under a rule of its
    /// own, and each of those rules rests on the standard.
    #[test]
    fn every_breach_has_a_rule_of_its_own() {
        use crate::BreachKind as K;
        let kinds = [
            K::ExponentReuse,
            K::ParameterReuse,
            K::ReuseAfterChange,
            K::CouplingChannels,
            K::FiveEighths,
            K::SpxRegion,
            K::DeltaReserved,
            K::DeltaRange,
            K::DialnormReserved,
            K::UnusedFrameFlag,
        ];
        let mut rules: Vec<RuleId> = kinds.iter().map(|&k| RuleId::of_breach(k)).collect();
        for rule in &rules {
            assert!(
                rule.info()
                    .provenance
                    .iter()
                    .any(|p| matches!(p, Provenance::Spec { .. })),
                "{}",
                rule.info().id
            );
        }
        rules.sort_by_key(|r| r.info().id);
        rules.dedup();
        assert_eq!(rules.len(), kinds.len());
    }

    /// The part of `docs/conformance-rules.md` about this family is the
    /// catalog rendered: the document ends with it. `oadec rules --markdown`
    /// writes the whole document.
    #[test]
    fn the_rules_document_ends_with_the_catalog() {
        let path = repo_root().join("docs").join("conformance-rules.md");
        let on_disk = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("{}: {e}", path.display()))
            .replace("\r\n", "\n");
        assert!(
            on_disk.ends_with(&markdown()),
            "docs/conformance-rules.md is not the catalog: write it again with `oadec rules --markdown`"
        );
        assert_eq!(
            markdown().lines().filter(|l| l.starts_with("| `")).count(),
            RuleId::ALL.len()
        );
    }
}
