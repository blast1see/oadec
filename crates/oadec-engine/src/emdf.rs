//! `oadec emdf`: walk the frames of an E-AC-3 elementary stream, find the EMDF
//! containers in their skip fields and report the Object Audio Metadata timing
//! they carry.
//!
//! The frames are found the way `info` and `verify` find them, by their sync
//! words and their own headers, AC-3 and E-AC-3 alike, and each one is parsed
//! far enough to reach its skip fields, which is where the containers are; no
//! audio comes out. It settles where the encoder places metadata relative to
//! the 1536-sample frames. The walk (`for_each_container`) is shared with
//! `oadec oamd`, which reads the same containers for what the objects carry.

use std::collections::BTreeMap;
use std::io::{self, Write};
use std::time::Instant;

use crate::source::Source;
use anyhow::{Context, Result};
use oadec_eac3::frame::{Frame, Noise, crc_ok};
use oadec_eac3::{FrameHeader, StreamType};
use oadec_emdf::container::{self, PAYLOAD_ID_JOC, PAYLOAD_ID_OAMD};
use oadec_emdf::oamd::Oamd;
use oadec_emdf::programme::{
    LoudnessData, PAYLOAD_ID_LOUDNESS, PAYLOAD_ID_PROGRAMME_INFORMATION, ProgrammeInformation,
};
use serde::Serialize;

/// Options of the command.
#[derive(Debug, Clone)]
pub struct Options {
    pub json: bool,
    pub dump: Option<usize>,
}

/// Samples per E-AC-3 audio block.
const BLOCK_SAMPLES: u64 = 256;

/// Summary of the scan.
#[derive(Debug, Clone, Default, Serialize)]
pub struct EmdfSummary {
    pub frames: u64,
    pub independent_frames: u64,
    pub dependent_frames: u64,
    pub bytes: u64,
    pub sync_errors: u64,
    /// Bytes the framing skipped: before the first syncframe, where sync was
    /// lost, and a last syncframe cut short. `verify` counts them as faults.
    pub skipped_bytes: u64,
    /// Syncframes whose CRC failed; `verify` counts them as faults.
    pub crc_failures: u64,
    /// Frames the parser could not read far enough to reach the skip fields.
    pub unparsed_frames: u64,
    pub frames_with_emdf: u64,
    pub containers: u64,
    pub container_errors: u64,
    pub payload_ids: BTreeMap<u32, u64>,
    pub oamd_payloads: u64,
    pub oamd_errors: u64,
    pub joc_payloads: u64,
    pub oamd_smploffst: BTreeMap<u32, u64>,
    pub oamd_sample_offsets: BTreeMap<u16, u64>,
    pub oamd_block_offsets: BTreeMap<u8, u64>,
    pub oamd_ramps: BTreeMap<u16, u64>,
    /// Derived event start times (frame start + smploffst + sample_offset +
    /// 32 * block_offset_factor) modulo 1536, with counts.
    pub event_times_mod_frame: BTreeMap<u64, u64>,
    pub first_error: Option<String>,
    /// What the programme loudness payloads say.
    pub loudness: LoudnessSummary,
    /// What the programme information payloads say.
    pub programme_information: ProgrammeInformationSummary,
    /// The key identifiers and protection words the containers declare.
    pub protection: crate::protection::ProtectionStats,
    /// Sample position of the frame start of every OAMD-carrying frame that
    /// changes at least one value, in order (first 64 only in text mode).
    #[serde(skip)]
    pub event_times: Vec<u64>,
}

/// The smallest and largest of a value that changes all the time, and how many.
#[derive(Debug, Clone, Copy, Default, Serialize, PartialEq)]
pub struct ValueRange {
    pub count: u64,
    pub min: Option<f32>,
    pub max: Option<f32>,
}

impl ValueRange {
    fn take(&mut self, value: Option<f32>) {
        if let Some(v) = value {
            self.count += 1;
            self.min = Some(self.min.map_or(v, |m| m.min(v)));
            self.max = Some(self.max.map_or(v, |m| m.max(v)));
        }
    }
}

/// `dBFS`-like values as map keys: one decimal, which every scale fits.
fn tenths(value: f32) -> String {
    format!("{value:.1}")
}

fn yes_no(value: bool) -> &'static str {
    if value { "yes" } else { "no" }
}

/// The programme loudness payloads (TS 102 366 clause H.3.1) over the stream.
/// They describe the programme and steer nothing, so none of this enters a verdict.
#[derive(Debug, Clone, Default, Serialize)]
pub struct LoudnessSummary {
    pub payloads: u64,
    pub unreadable: u64,
    pub size_mismatches: u64,
    pub versions: BTreeMap<u8, u64>,
    /// `loudpractyp`, table H.3.2.
    pub practices: BTreeMap<String, u64>,
    pub dialogue_gated_correction: BTreeMap<String, u64>,
    pub relative_gated_lufs: BTreeMap<String, u64>,
    pub speech_gated_lufs: BTreeMap<String, u64>,
    pub downmix_offset_lu: BTreeMap<String, u64>,
    pub true_peak_dbtp: ValueRange,
    pub short_term_lufs: ValueRange,
    pub boundaries: u64,
}

/// `loudpractyp` by name, and by number where table H.3.2 has no name: 229 tracks
/// of a library carry a code the table reserves.
fn practice_name(code: u8) -> String {
    match code {
        0 => "not indicated".to_string(),
        1 => "ATSC A/85".to_string(),
        2 => "EBU R128".to_string(),
        3 => "ARIB TR-B32".to_string(),
        4 => "FreeTV OP-59".to_string(),
        14 => "manual".to_string(),
        15 => "consumer leveller".to_string(),
        other => format!("reserved {other}"),
    }
}

impl LoudnessSummary {
    fn take(&mut self, data: &[u8]) {
        self.payloads += 1;
        let Ok(p) = LoudnessData::parse(data) else {
            self.unreadable += 1;
            return;
        };
        if !p.size_ok {
            self.size_mismatches += 1;
        }
        *self.versions.entry(p.version).or_default() += 1;
        *self.practices.entry(practice_name(p.practice)).or_default() += 1;
        if let Some(c) = p.correction {
            *self
                .dialogue_gated_correction
                .entry(yes_no(c.dialogue_gated).to_string())
                .or_default() += 1;
        }
        for (map, value) in [
            (&mut self.relative_gated_lufs, p.relative_gated_lufs),
            (&mut self.speech_gated_lufs, p.speech_gated_lufs),
            (&mut self.downmix_offset_lu, p.downmix_offset_lu),
        ] {
            if let Some(v) = value {
                *map.entry(tenths(v)).or_default() += 1;
            }
        }
        self.true_peak_dbtp.take(p.true_peak_dbtp);
        self.short_term_lufs.take(p.short_term_lufs);
        if p.boundary.is_some() {
            self.boundaries += 1;
        }
    }
}

/// The programme information payloads (TS 102 366 clause H.3.2) over the stream:
/// among other things the DRC profiles, which are written nowhere else.
#[derive(Debug, Clone, Default, Serialize)]
pub struct ProgrammeInformationSummary {
    pub payloads: u64,
    pub unreadable: u64,
    pub size_mismatches: u64,
    /// The profile of `dynrng`, by the name Dolby's encoders take in `drc_profile_line`.
    pub drc_line: BTreeMap<String, u64>,
    /// The profile of `compr`, by the name they take in `drc_profile_rf`.
    pub drc_rf: BTreeMap<String, u64>,
    pub surround_attenuation: BTreeMap<String, u64>,
    pub phase_shift_90: BTreeMap<String, u64>,
    pub lfe_filter: BTreeMap<String, u64>,
    pub lfe_monitor_level: BTreeMap<u8, u64>,
    pub active_channels: BTreeMap<String, u64>,
    pub downmix: BTreeMap<u8, u64>,
    pub upmix: BTreeMap<u8, u64>,
}

impl ProgrammeInformationSummary {
    fn take(&mut self, data: &[u8]) {
        self.payloads += 1;
        let Ok(p) = ProgrammeInformation::parse(data) else {
            self.unreadable += 1;
            return;
        };
        if !p.size_ok {
            self.size_mismatches += 1;
        }
        if let Some(d) = p.drc {
            *self
                .drc_line
                .entry(d.line.encoder_name().to_string())
                .or_default() += 1;
            *self
                .drc_rf
                .entry(d.rf.encoder_name().to_string())
                .or_default() += 1;
        }
        if let Some(x) = p.preprocessing {
            for (map, value) in [
                (&mut self.surround_attenuation, x.surround_attenuation),
                (&mut self.phase_shift_90, x.phase_shift_90),
                (&mut self.lfe_filter, x.lfe_filter),
            ] {
                *map.entry(yes_no(value).to_string()).or_default() += 1;
            }
            *self
                .lfe_monitor_level
                .entry(x.lfe_monitor_level)
                .or_default() += 1;
        }
        if let Some(mask) = p.active_channels {
            *self
                .active_channels
                .entry(format!("{mask:016b}"))
                .or_default() += 1;
        }
        if let Some(v) = p.downmix {
            *self.downmix.entry(v).or_default() += 1;
        }
        if let Some(v) = p.upmix {
            *self.upmix.entry(v).or_default() += 1;
        }
    }
}

/// Files a payload of one of the two descriptive ids; the others pass through.
fn take_programme_payload(s: &mut EmdfSummary, id: u32, data: &[u8]) {
    match id {
        PAYLOAD_ID_LOUDNESS => s.loudness.take(data),
        PAYLOAD_ID_PROGRAMME_INFORMATION => s.programme_information.take(data),
        _ => {}
    }
}

/// The lines the text report adds, once there is something to say.
fn print_programme_payloads(s: &EmdfSummary, out: &mut dyn Write) -> io::Result<()> {
    let l = &s.loudness;
    if l.payloads > 0 {
        writeln!(
            out,
            "Loudness:          {} payloads ({} unreadable, {} of the wrong size), measured by {:?}, relative gated {:?} LUFS, speech gated {:?} LUFS, true peak {:?}..{:?} dBTP",
            l.payloads,
            l.unreadable,
            l.size_mismatches,
            l.practices,
            l.relative_gated_lufs,
            l.speech_gated_lufs,
            l.true_peak_dbtp.min,
            l.true_peak_dbtp.max
        )?;
    }
    let p = &s.programme_information;
    if p.payloads > 0 {
        writeln!(
            out,
            "Programme:         {} payloads ({} unreadable, {} of the wrong size), DRC profile line {:?}, RF {:?}, 90 degree phase shift {:?}, surround attenuation {:?}, LFE filter {:?}",
            p.payloads,
            p.unreadable,
            p.size_mismatches,
            p.drc_line,
            p.drc_rf,
            p.phase_shift_90,
            p.surround_attenuation,
            p.lfe_filter
        )?;
    }
    Ok(())
}

/// A container as the walk found it in a skip field: opened, or the error
/// that kept it closed.
pub(crate) type ContainerResult =
    std::result::Result<container::Container, container::ContainerError>;

/// The EMDF containers of one frame.
///
/// The containers live in the skip fields of the audio blocks, which start at
/// a bit offset the frame's own syntax decides, so hunting for the sync word
/// in the raw frame bytes finds only the containers that happen to land on a
/// byte boundary and calls the rest errors. On the streams here that missed
/// half of them and invented twenty false errors. The frame is parsed instead,
/// and the sync word is looked for in the skip fields, where it is
/// byte-aligned by construction.
/// Returns the containers of the frame and whether its skip fields held any data
/// at all.
fn find_emdf(
    frame: &[u8],
    header: &FrameHeader,
    noise: &mut Noise,
    unparsed: &mut u64,
    crc_failures: &mut u64,
) -> (Vec<(usize, ContainerResult)>, bool, bool) {
    let mut out = Vec::new();
    let Ok(parsed) = Frame::inspect(frame, noise) else {
        *unparsed += 1;
        // the checksum covers the bytes, whatever they say; a frame cut short
        // has none to check
        if frame.len() >= header.frame_bytes && !crc_ok(frame, header) {
            *crc_failures += 1;
        }
        return (out, false, false);
    };
    if !parsed.crc_ok {
        *crc_failures += 1;
    }
    // TS 103 420 clause 8.3.1: the extension is declared in the same substream
    // as the container it rides in
    let declares_joc = parsed
        .bsi
        .joc_extension()
        .is_some_and(|(present, _)| present);
    let data = container::joined(&parsed.skip_fields);
    if data.is_empty() {
        return (out, false, declares_joc);
    }
    let mut read_one = false;
    for (at, candidate) in container::candidates(&data) {
        match candidate {
            Ok((c, _)) => {
                out.push((at, Ok(c)));
                read_one = true;
            }
            // the bytes after the last container are padding and can
            // carry the sync word by chance; only a sync word before any
            // container has been read is a container we failed to open
            Err(e) if !read_one => out.push((at, Err(e))),
            Err(_) => {}
        }
    }
    // A frame carries one container (TS 103 420 clause 8.2): a candidate that
    // failed before one that opened was a false sync, as `verify` reads it, and a
    // frame in which none opened reports its first failure once.
    if read_one {
        out.retain(|(_, c)| c.is_ok());
    } else {
        out.truncate(1);
    }
    (out, true, declares_joc)
}

/// Whether a frame lost the EMDF container it should have carried.
///
/// A substream that declares the JOC extension carries one in every frame (TS
/// 103 420 clauses 8.2 and 8.3.1), so a frame with no skip field at all has lost
/// one there. Asking for skip bytes before asking whether a container opened
/// left that loss uncounted (R7F1); asking only where a container could be keeps
/// the exemption for ordinary frames, which carry no skip field and have lost
/// nothing.
fn frame_lost_container(opened: u64, has_skip: bool, declares_joc: bool) -> bool {
    opened == 0 && (has_skip || declares_joc)
}

/// Where the walk found a container.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Site {
    /// The syncframe, counted from 0 over every substream.
    pub frame_index: u64,
    /// The first sample of the independent frame the syncframe belongs to,
    /// on the clock of its own programme.
    pub sample_pos: u64,
    pub substream_id: u8,
    /// Whether the syncframe belongs to a dependent substream.
    pub dependent: bool,
    /// The byte of the frame's joined skip fields the container starts at.
    pub offset: usize,
}

/// What the walk counted besides the containers it handed out.
#[derive(Debug, Clone, Default)]
pub(crate) struct Walk {
    pub frames: u64,
    pub independent_frames: u64,
    pub dependent_frames: u64,
    pub bytes: u64,
    pub sync_errors: u64,
    /// Frames the parser could not read far enough to reach the skip fields.
    pub unparsed_frames: u64,
    /// Bytes the framing skipped, a last syncframe cut short included.
    pub skipped_bytes: u64,
    /// Whole syncframes whose CRC failed, whether or not they parsed.
    pub crc_failures: u64,
    /// Frames holding at least one container, opened or not.
    pub frames_with_emdf: u64,
    /// Containers that opened.
    pub containers: u64,
    /// Frames whose skip fields held data and no container that opens, erased
    /// or broken, in a substream in which containers do open: those frames lost
    /// their metadata. Skip fields may carry other data, so a substream that
    /// carries no EMDF at all adds nothing; the AC-3 core of a configuration 4
    /// stream fills them while its dependent substream carries the containers.
    /// A substream whose frames declare a JOC extension carries EMDF as well,
    /// even when not one of its containers opens.
    pub missing_containers: u64,
    /// The first of them, in the words the reports use.
    pub first_missing: Option<String>,
}

/// What the walk saw of the containers of one substream.
#[derive(Debug, Default)]
struct SubstreamContainers {
    /// Containers that opened.
    opened: u64,
    /// Frames with skip data and no container that opens.
    without: u64,
    /// The first of those frames, and the words that name it.
    first_without: Option<(u64, String)>,
    /// A frame of the substream declared a JOC extension in its `addbsi`. That
    /// extension rides in an EMDF container (TS 103 420 clause 8.3.1), so the
    /// substream carries EMDF even when not one container opens.
    declares_joc: bool,
}

/// Walks the syncframes of the AC-3 or E-AC-3 stream at `path` and hands
/// `on_container` every EMDF container of their skip fields, opened or not,
/// in stream order.
///
/// `emdf` reads the containers for when their metadata applies and `oamd` for
/// what the objects carry. Both walk the stream here, so the two commands
/// count the same frames and see the same payloads.
///
/// The syncframes are the ones `info` and `verify` decode, framed by
/// [`crate::eac3::for_each_frame`] with the decoder's own header, so the frame
/// count and the sync errors are theirs as well. The walk used to read the
/// headers with a parser of its own that knew only E-AC-3, and an AC-3
/// syncframe has its CRC where E-AC-3 has the frame size: on a 5.1 AC-3 clip
/// in which `info` decodes 1171 frames and finds no sync error, it counted 902
/// frames and 902 sync errors.
pub(crate) fn for_each_container(
    source: &Source,
    on_container: impl FnMut(&Site, ContainerResult),
) -> Result<Walk> {
    let bytes = source
        .size()
        .with_context(|| format!("opening {}", source.name()))?;
    let mut walk = containers_by(
        |frame| {
            crate::eac3::for_each_frame(source, frame)
                .with_context(|| format!("reading {}", source.name()))
        },
        on_container,
    )?;
    walk.bytes = bytes;
    Ok(walk)
}

pub(crate) use crate::pipeline::{FrameFn, UnitFn};

/// [`for_each_container`] of the syncframes `drive` hands over, as a walk over
/// a file or a pass over a stream read once does; the walk it returns says
/// nothing of the length of the stream (`bytes` is 0).
pub(crate) fn containers_by(
    drive: impl FnOnce(FrameFn<'_>) -> Result<(u64, u64, u64)>,
    mut on_container: impl FnMut(&Site, ContainerResult),
) -> Result<Walk> {
    let mut walk = Walk::default();
    let mut noise = Noise::default();
    let mut sample_pos: u64 = 0; // first sample of the current independent frame
    // where the next independent frame of each programme begins: a programme
    // is an independent substream and the dependent ones that follow it
    let mut clocks: BTreeMap<u8, u64> = BTreeMap::new();
    let mut substreams: BTreeMap<(bool, u8), SubstreamContainers> = BTreeMap::new();
    let (_, sync_errors, skipped) = drive(&mut |_, frame, header| {
        walk.frames += 1;
        let dependent = header.stream_type == StreamType::Dependent;
        if dependent {
            walk.dependent_frames += 1;
        } else {
            walk.independent_frames += 1;
            let clock = clocks.entry(header.substream_id).or_default();
            sample_pos = *clock;
            *clock += u64::from(header.blocks) * BLOCK_SAMPLES;
        }
        let (containers, has_skip, declares_joc) = find_emdf(
            frame,
            header,
            &mut noise,
            &mut walk.unparsed_frames,
            &mut walk.crc_failures,
        );
        if !containers.is_empty() {
            walk.frames_with_emdf += 1;
        }
        let opened = containers.iter().filter(|(_, c)| c.is_ok()).count() as u64;
        walk.containers += opened;
        let substream = substreams
            .entry((dependent, header.substream_id))
            .or_default();
        substream.opened += opened;
        substream.declares_joc |= declares_joc;
        if frame_lost_container(opened, has_skip, substream.declares_joc) {
            substream.without += 1;
            if substream.first_without.is_none() {
                let index = walk.frames - 1;
                let words = match containers.first() {
                    Some((offset, Err(e))) => {
                        format!("frame {index}, skip-field byte {offset}: {e}")
                    }
                    _ if has_skip => {
                        format!("frame {index}: no EMDF container in the skip fields")
                    }
                    _ => format!(
                        "frame {index}: the substream declares a JOC extension and the frame carries no skip field"
                    ),
                };
                substream.first_without = Some((index, words));
            }
        }
        for (offset, c) in containers {
            let site = Site {
                frame_index: walk.frames - 1,
                sample_pos,
                substream_id: header.substream_id,
                dependent,
                offset,
            };
            on_container(&site, c);
        }
        Ok(())
    })?;
    walk.sync_errors = sync_errors;
    walk.skipped_bytes = skipped;
    // A substream carries EMDF when a container opens in it, or when its frames
    // declare a JOC extension, which rides in one: the metadata of a programme
    // rides in one substream (TS 103 420 clauses 8.2 and 8.3.1), and the skip
    // fields of the others may carry anything. Without the second evidence a
    // substream whose containers are all broken read like one that carries none.
    let mut first: Option<(u64, String)> = None;
    for substream in substreams
        .into_values()
        .filter(|s| s.opened > 0 || s.declares_joc)
    {
        walk.missing_containers += substream.without;
        if let Some((index, words)) = substream.first_without
            && first.as_ref().is_none_or(|(earliest, _)| index < *earliest)
        {
            first = Some((index, words));
        }
    }
    walk.first_missing = first.map(|(_, words)| words);
    Ok(walk)
}

/// Counts what an Object Audio Metadata element says about its timing.
///
/// Both walks record the same things here -- the E-AC-3 skip fields and the
/// TrueHD extra data -- so they record them in one place. `sample_pos` is the
/// first sample of the frame that carries the payload, which the event time is
/// derived from; the TrueHD walk has no frame start to offer and passes `None`,
/// and no event time is recorded for it.
fn take_oamd_timing(
    s: &mut EmdfSummary,
    o: &oadec_emdf::oamd::ObjectElement,
    smploffst: u32,
    sample_pos: Option<u64>,
) {
    *s.oamd_sample_offsets
        .entry(o.timing.sample_offset)
        .or_default() += 1;
    for b in &o.timing.blocks {
        *s.oamd_block_offsets
            .entry(b.block_offset_factor)
            .or_default() += 1;
        *s.oamd_ramps.entry(b.ramp_duration).or_default() += 1;
        if let Some(pos) = sample_pos {
            let t = pos
                + u64::from(smploffst)
                + u64::from(o.timing.sample_offset)
                + u64::from(b.block_offset_factor) * 32;
            *s.event_times_mod_frame.entry(t % 1536).or_default() += 1;
            s.event_times.push(t);
        }
    }
}

/// Walks a TrueHD stream: the EMDF containers are in the extra data at the end
/// of an access unit, inside an Evolution frame.
///
/// The frame is found from the access unit's own syntax, not by hunting for the
/// sync word: compressed audio carries that pattern by chance, often enough to
/// drown the real containers. With `--dump` the block around the container is
/// printed as well -- its header, the parity of the header and of the Evolution
/// frame, and the frame bytes -- because that layer is what a decoder validates
/// before it reads anything inside it, and nothing here showed it before.
///
/// Event times are not derived here. They are the position of a frame start
/// plus the offsets inside the payload, and an access unit's sample position is
/// what `oadec oamd` reports for a TrueHD stream.
fn report_truehd(source: &Source, opts: &Options, out: &mut dyn Write) -> Result<Report> {
    let started = Instant::now();
    // the checks of `verify` read the stream in a pass of their own; run it
    // beside the walk instead of after it
    let check = crate::verify::spawn_stream_check(source);
    truehd_by(
        source.name(),
        opts,
        out,
        started,
        |walk| crate::input::for_each_unit(source, |unit| walk(&unit)),
        |_| source.size().unwrap_or(0),
        || crate::verify::join_stream_check(check),
    )
}

/// [`report_truehd`] of the access units `drive` hands over, of a stream
/// reports call `name` and whose length `bytes` says once it has been read;
/// `verdict` is what `verify`'s checks came to.
fn truehd_by(
    name: &str,
    opts: &Options,
    out: &mut dyn Write,
    started: Instant,
    drive: impl FnOnce(UnitFn<'_>) -> Result<crate::input::PassSummary>,
    bytes: impl FnOnce(&crate::input::PassSummary) -> u64,
    verdict: impl FnOnce() -> Result<crate::verify::StreamCheck>,
) -> Result<Report> {
    let mut s = EmdfSummary::default();
    let mut dumped = 0usize;
    let mut config: Option<oadec_truehd::StreamConfig> = None;
    let pass = drive(&mut |unit| {
        let index = s.frames;
        s.frames += 1;
        let (au, cfg) = match oadec_truehd::AccessUnit::parse(&unit.bytes, config.as_ref()) {
            Ok(x) => x,
            Err(e) => {
                s.unparsed_frames += 1;
                if s.first_error.is_none() {
                    s.first_error = Some(format!("access unit {index}: {e}"));
                }
                return Ok(());
            }
        };
        config = Some(cfg);
        let Some(extra) = &au.extra else {
            return Ok(());
        };
        let note = |s: &mut EmdfSummary, what: &str| {
            s.container_errors += 1;
            if s.first_error.is_none() {
                s.first_error = Some(format!("access unit {index}: {what}"));
            }
        };
        if !extra.header_parity_ok {
            note(&mut s, "extra data header parity mismatch");
        }
        if !extra.padding_zero {
            note(&mut s, "non-zero extra data padding");
        }
        let (reserved, frame) = match &extra.kind {
            oadec_truehd::ExtraKind::Evolution { reserved, frame } => (*reserved, frame),
            oadec_truehd::ExtraKind::Truncated => {
                note(&mut s, "extra data runs past the access unit");
                return Ok(());
            }
            oadec_truehd::ExtraKind::Padding | oadec_truehd::ExtraKind::Opaque(_) => {
                return Ok(());
            }
        };
        if extra.parity_ok == Some(false) {
            note(&mut s, "Evolution parity mismatch");
        }
        if frame.is_empty() {
            return Ok(());
        }
        let container = match container::parse_evolution(frame) {
            Ok(c) => c,
            Err(e) => {
                note(&mut s, &format!("evolution frame: {e}"));
                return Ok(());
            }
        };
        s.containers += 1;
        s.protection.take(&container);
        s.frames_with_emdf += 1;
        let dumping = opts.dump.is_some_and(|n| dumped < n);
        if dumping {
            dumped += 1;
            writeln!(
                out,
                "access unit {index}: extra data: header nibble {:#X}, {} words, header parity {}, evolution frame {} bytes, reserved {:#X}, frame parity {}, padding {}",
                extra.header_nibble,
                extra.length_words,
                if extra.header_parity_ok {
                    "ok"
                } else {
                    "MISMATCH"
                },
                frame.len(),
                reserved,
                match extra.parity_ok {
                    Some(true) => "ok",
                    Some(false) => "MISMATCH",
                    None => "absent",
                },
                if extra.padding_zero {
                    "zero"
                } else {
                    "NON-ZERO"
                }
            )?;
            writeln!(out, "  evolution bytes: {}", hex(frame))?;
            writeln!(
                out,
                "  container: version {}, key_id {}, protection {:?}, {} payloads {:?}",
                container.version,
                container.key_id,
                container.protection,
                container.payloads.len(),
                container
                    .payloads
                    .iter()
                    .map(|p| (
                        p.id,
                        p.data.len(),
                        p.config.sample_offset,
                        p.config.duration,
                        p.config.group_id,
                    ))
                    .collect::<Vec<_>>()
            )?;
        }
        for p in &container.payloads {
            *s.payload_ids.entry(p.id).or_default() += 1;
            take_programme_payload(&mut s, p.id, &p.data);
            if p.id == PAYLOAD_ID_JOC {
                s.joc_payloads += 1;
            }
            if dumping {
                writeln!(out, "    payload {} = {}", p.id, hex(&p.data))?;
            }
            if p.id != PAYLOAD_ID_OAMD {
                continue;
            }
            let smploffst = p.config.sample_offset.unwrap_or(0);
            *s.oamd_smploffst.entry(smploffst).or_default() += 1;
            match Oamd::parse(&p.data) {
                Ok(oamd) => {
                    s.oamd_payloads += 1;
                    if let Some(o) = oamd.object_element() {
                        take_oamd_timing(&mut s, o, smploffst, None);
                    }
                }
                Err(e) => {
                    s.oamd_errors += 1;
                    if s.first_error.is_none() {
                        s.first_error = Some(format!("access unit {index}: OAMD: {e}"));
                    }
                }
            }
        }
        Ok(())
    })?;
    if s.frames == 0 {
        return Err(crate::info::no_stream_named(name));
    }
    s.bytes = bytes(&pass);
    s.sync_errors = pass.stats.resyncs;
    s.skipped_bytes = pass.stats.skipped_bytes;
    if s.first_error.is_none() && s.skipped_bytes > 0 {
        s.first_error = Some(format!(
            "{} bytes skipped while framing the stream",
            s.skipped_bytes
        ));
    }
    // what the walk does not read -- the audio, the timing, the lossless checks
    // -- `verify` checks: take its verdict rather than re-derive a part of it
    let stream = verdict()?;
    if s.first_error.is_none() && !stream.clean {
        s.first_error = stream.first_problem.clone();
    }
    let elapsed = started.elapsed().as_secs_f64();
    let clean = stream.clean
        && s.sync_errors == 0
        && s.skipped_bytes == 0
        && s.unparsed_frames == 0
        && s.container_errors == 0
        && s.oamd_errors == 0;
    Ok(Report {
        summary: s,
        stream,
        elapsed,
        clean,
        truehd: true,
    })
}

/// Bytes as hex, for a dump that is read by eye and diffed between streams.
fn hex(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(|b| format!("{b:02X}"))
        .collect::<Vec<_>>()
        .join(" ")
}

/// What `emdf` found: the summary of its walk, the verdict of `verify` on the
/// same stream, and its own.
#[derive(Debug)]
pub struct Report {
    summary: EmdfSummary,
    stream: crate::verify::StreamCheck,
    elapsed: f64,
    clean: bool,
    /// The containers were in the extra data of TrueHD access units, and not
    /// in the skip fields of syncframes.
    truehd: bool,
}

/// Runs the command; returns `true` when every container and payload parsed.
pub fn run(source: &Source, opts: &Options, out: &mut dyn Write) -> Result<bool> {
    let report = report(source, opts, out)?;
    report.print(opts.json, out)?;
    Ok(report.clean())
}

/// Keeps the first thing that went wrong in writing what `--dump` lists while
/// a walk goes on: the walk cannot stop for it, and the call ends with it.
pub(crate) fn keep(first: &mut io::Result<()>, wrote: io::Result<()>) {
    if first.is_ok() {
        *first = wrote;
    }
}

/// [`run`] of a stream read once from `reader`, which reports call `name`.
///
/// # Errors
/// As [`report_from`], and what writing the report gives.
pub fn run_from(
    name: &str,
    reader: impl std::io::Read,
    watcher: Option<std::sync::Arc<dyn crate::source::Watcher>>,
    opts: &Options,
    out: &mut dyn Write,
) -> Result<bool> {
    let report = report_from(name, reader, watcher, opts, out)?;
    report.print(opts.json, out)?;
    Ok(report.clean())
}

/// [`report`] of a stream read once from `reader`, which reports call
/// `name`: the walk and the checks of `verify` are lent the same units.
///
/// # Errors
/// As [`report`], and what reading gives.
pub fn report_from(
    name: &str,
    reader: impl std::io::Read,
    watcher: Option<std::sync::Arc<dyn crate::source::Watcher>>,
    opts: &Options,
    out: &mut dyn Write,
) -> Result<Report> {
    use crate::pipeline::{OnFrame, OnUnit, Pass, ac3_totals};
    let input = crate::api::head_of(name, reader)?;
    let codec = input.codec();
    let watcher = watcher.as_ref();
    let started = Instant::now();
    let check = std::cell::RefCell::new(Some(crate::verify::Checking::new(name, codec)));
    let verdict = || {
        check.borrow_mut().take().map_or_else(
            || Err(anyhow::anyhow!("the checks were not made")),
            |c| c.verdict(),
        )
    };
    match codec {
        crate::pipeline::Codec::TrueHd => truehd_by(
            name,
            opts,
            out,
            started,
            |walk| {
                let mut on = OnUnit(walk);
                let end = Pass::run(
                    input,
                    name,
                    watcher,
                    &mut [&mut on, checking(&mut check.borrow_mut())?],
                )?;
                Ok(crate::pipeline::truehd_summary(&end))
            },
            |pass| pass.file_bytes,
            verdict,
        ),
        crate::pipeline::Codec::Ac3 => ac3_by(
            name,
            opts,
            out,
            started,
            |on_container| {
                let mut bytes = 0;
                let mut walk = containers_by(
                    |frame| {
                        let mut on = OnFrame(frame);
                        let end = Pass::run(
                            input,
                            name,
                            watcher,
                            &mut [&mut on, checking(&mut check.borrow_mut())?],
                        )?;
                        bytes = end.bytes;
                        Ok(ac3_totals(&end))
                    },
                    on_container,
                )?;
                walk.bytes = bytes;
                Ok(walk)
            },
            verdict,
        ),
    }
}

/// The checks of `verify` a pass is to lend its units to, while they are
/// there to be lent.
pub(crate) fn checking(
    held: &mut Option<crate::verify::Checking>,
) -> Result<&mut dyn crate::pipeline::Stage> {
    held.as_mut()
        .map(|c| c as &mut dyn crate::pipeline::Stage)
        .ok_or_else(|| anyhow::anyhow!("the checks were taken before the pass"))
}

/// Walks the stream and judges it. Nothing is printed, but for what `--dump`
/// asks to see while the walk goes.
pub fn report(source: &Source, opts: &Options, out: &mut dyn Write) -> Result<Report> {
    // The containers are in the skip fields of an E-AC-3 frame and in the extra
    // data of a TrueHD access unit. Both walks find the same containers and
    // report the same things about them; only the place differs.
    if !crate::eac3::is_eac3(source).unwrap_or(false) {
        return report_truehd(source, opts, out);
    }
    let started = Instant::now();
    // the checks of `verify` read the stream in a pass of their own; run it
    // beside the walk instead of after it
    let check = crate::verify::spawn_stream_check(source);
    ac3_by(
        source.name(),
        opts,
        out,
        started,
        |on_container| for_each_container(source, on_container),
        || crate::verify::join_stream_check(check),
    )
}

/// What the walk over the containers hands each of them to.
pub(crate) type ContainerFn<'f> = &'f mut dyn FnMut(&Site, ContainerResult);

/// [`report`] of an AC-3 family stream whose containers `walk` hands over,
/// of a stream reports call `name`; `verdict` is what `verify`'s checks came
/// to.
fn ac3_by(
    name: &str,
    opts: &Options,
    out: &mut dyn Write,
    started: Instant,
    walk: impl FnOnce(ContainerFn<'_>) -> Result<Walk>,
    verdict: impl FnOnce() -> Result<crate::verify::StreamCheck>,
) -> Result<Report> {
    let mut s = EmdfSummary::default();
    let mut dumped = 0usize;
    // what a listing in full could not be written for: the walk goes on and
    // the call ends with it
    let mut wrote: io::Result<()> = Ok(());
    let walk = walk(&mut |site, c| {
        let &Site {
            frame_index,
            sample_pos,
            substream_id,
            dependent,
            offset,
        } = site;
        match c {
            // counted once per frame by the walk, and only in a stream that
            // carries EMDF
            Err(_) => {}
            Ok(c) => {
                s.containers += 1;
                s.protection.take(&c);
                if opts.dump.is_some_and(|n| dumped < n) {
                    // the container's own header, which nothing else
                    // reports and which two streams can differ in while
                    // every field above them matches
                    keep(
                        &mut wrote,
                        writeln!(
                            out,
                            "  container: version {}, key_id {}, protection {:?}, {} payloads {:?}",
                            c.version,
                            c.key_id,
                            c.protection,
                            c.payloads.len(),
                            c.payloads
                                .iter()
                                .map(|p| (
                                    p.id,
                                    p.data.len(),
                                    p.config.sample_offset,
                                    p.config.duration,
                                    p.config.group_id,
                                    p.config.discard_unknown_payload,
                                    p.config.payload_frame_aligned,
                                    p.config.create_duplicate,
                                ))
                                .collect::<Vec<_>>()
                        ),
                    );
                    for p in &c.payloads {
                        if p.data.len() <= 8 {
                            keep(
                                &mut wrote,
                                writeln!(out, "    payload {} = {:02x?}", p.id, p.data),
                            );
                        }
                    }
                }
                for p in &c.payloads {
                    *s.payload_ids.entry(p.id).or_default() += 1;
                    take_programme_payload(&mut s, p.id, &p.data);
                    if p.id == PAYLOAD_ID_JOC {
                        s.joc_payloads += 1;
                    }
                    if p.id != PAYLOAD_ID_OAMD {
                        continue;
                    }
                    let smploffst = p.config.sample_offset.unwrap_or(0);
                    *s.oamd_smploffst.entry(smploffst).or_default() += 1;
                    match Oamd::parse(&p.data) {
                        Ok(oamd) => {
                            s.oamd_payloads += 1;
                            if let Some(o) = oamd.object_element() {
                                take_oamd_timing(&mut s, o, smploffst, Some(sample_pos));
                                if opts.dump.is_some_and(|n| dumped < n) {
                                    dumped += 1;
                                    keep(
                                        &mut wrote,
                                        writeln!(
                                            out,
                                            "frame {frame_index} (sample {sample_pos}, substream {substream_id}{}): EMDF at byte {offset}, smploffst {smploffst}, OAMD {} objects, sample_offset {}, blocks {:?}",
                                            if dependent { " dependent" } else { "" },
                                            oamd.object_count,
                                            o.timing.sample_offset,
                                            o.timing
                                                .blocks
                                                .iter()
                                                .map(|b| (b.block_offset_factor, b.ramp_duration))
                                                .collect::<Vec<_>>()
                                        ),
                                    );
                                    for (i, updates) in o.objects.iter().enumerate() {
                                        let u = &updates[0];
                                        let p = u.render.position([0; 3]);
                                        keep(
                                            &mut wrote,
                                            writeln!(
                                                out,
                                                "    obj {i}: {}gain {:?} pos ({:.3}, {:.3}, {:.3}) size {:.2}",
                                                crate::oamd::object_class(
                                                    &oamd.program,
                                                    i,
                                                    u.in_bed_or_isf
                                                ),
                                                u.basic.gain,
                                                p[0],
                                                p[1],
                                                p[2],
                                                u.render.size[0]
                                            ),
                                        );
                                    }
                                }
                            }
                        }
                        Err(e) => {
                            s.oamd_errors += 1;
                            if s.first_error.is_none() {
                                s.first_error = Some(format!("frame {frame_index}: OAMD: {e}"));
                            }
                        }
                    }
                }
            }
        }
    })?;
    wrote?;
    if walk.frames == 0 {
        return Err(crate::info::no_stream_named(name));
    }
    s.frames = walk.frames;
    s.independent_frames = walk.independent_frames;
    s.dependent_frames = walk.dependent_frames;
    s.bytes = walk.bytes;
    s.sync_errors = walk.sync_errors;
    s.skipped_bytes = walk.skipped_bytes;
    s.crc_failures = walk.crc_failures;
    s.unparsed_frames = walk.unparsed_frames;
    s.container_errors = walk.missing_containers;
    if s.first_error.is_none() {
        s.first_error = walk.first_missing.clone();
    }
    // what the walk does not read, a JOC payload, the payload configuration, the
    // complexity index or the audio, `verify` checks: take its verdict rather
    // than re-derive a part of it
    let stream = verdict()?;
    if s.first_error.is_none() && walk.crc_failures > 0 {
        // the walk only counts them; `verify` says where the first problem is
        s.first_error = stream
            .first_problem
            .clone()
            .or_else(|| Some(format!("{} syncframes whose CRC failed", walk.crc_failures)));
    }
    if s.first_error.is_none() && walk.skipped_bytes > 0 {
        s.first_error = Some(format!(
            "{} bytes skipped while framing the stream",
            walk.skipped_bytes
        ));
    }
    s.frames_with_emdf = walk.frames_with_emdf;
    if s.first_error.is_none() && !stream.clean {
        s.first_error = stream.first_problem.clone();
    }
    let elapsed = started.elapsed().as_secs_f64();
    let clean = stream.clean
        && s.sync_errors == 0
        && s.skipped_bytes == 0
        && s.crc_failures == 0
        && s.unparsed_frames == 0
        && s.container_errors == 0
        && s.oamd_errors == 0;
    Ok(Report {
        summary: s,
        stream,
        elapsed,
        clean,
        truehd: false,
    })
}

impl Report {
    /// Whether every container and payload parsed and `verify` calls the
    /// stream clean.
    #[must_use]
    pub fn clean(&self) -> bool {
        self.clean
    }

    /// The report as `emdf --json` prints it.
    ///
    /// # Errors
    /// When a part of the report does not serialise, which none does.
    pub fn json(&self) -> Result<serde_json::Value> {
        let mut value = serde_json::to_value(&self.summary)?;
        value["verify"] = serde_json::to_value(&self.stream)?;
        value["clean"] = serde_json::json!(self.clean);
        value["seconds"] = serde_json::json!(self.elapsed);
        Ok(value)
    }

    /// Prints the report on stdout, as JSON or as text.
    ///
    /// # Errors
    /// As [`Report::json`].
    pub fn print(&self, json: bool, out: &mut dyn Write) -> Result<()> {
        if json {
            writeln!(out, "{}", serde_json::to_string_pretty(&self.json()?)?)?;
        } else if self.truehd {
            self.print_truehd(out)?;
        } else {
            self.print_syncframes(out)?;
        }
        Ok(())
    }

    /// The text of a walk over the skip fields of syncframes.
    fn print_syncframes(&self, out: &mut dyn Write) -> io::Result<()> {
        let (s, stream) = (&self.summary, &self.stream);
        let (elapsed, clean) = (self.elapsed, self.clean);
        writeln!(
            out,
            "Frames:            {} ({} independent, {} dependent), {} bytes, {} sync errors, {} bytes skipped, {} CRC failures, {} unparsed",
            s.frames,
            s.independent_frames,
            s.dependent_frames,
            s.bytes,
            s.sync_errors,
            s.skipped_bytes,
            s.crc_failures,
            s.unparsed_frames
        )?;
        writeln!(
            out,
            "EMDF:              {} frames with containers, {} containers, {} container errors, payload ids {:?}",
            s.frames_with_emdf, s.containers, s.container_errors, s.payload_ids
        )?;
        print_programme_payloads(s, out)?;
        writeln!(
            out,
            "OAMD:              {} payloads ({} errors), {} JOC payloads",
            s.oamd_payloads, s.oamd_errors, s.joc_payloads
        )?;
        writeln!(out, "smploffst:         {:?}", s.oamd_smploffst)?;
        writeln!(out, "Sample offsets:    {:?}", s.oamd_sample_offsets)?;
        writeln!(out, "Block offsets:     {:?}", s.oamd_block_offsets)?;
        writeln!(out, "Ramp durations:    {:?}", s.oamd_ramps)?;
        writeln!(out, "Event time mod 1536: {:?}", s.event_times_mod_frame)?;
        writeln!(
            out,
            "Event times:       {:?}{}",
            &s.event_times[..s.event_times.len().min(24)],
            if s.event_times.len() > 24 { " ..." } else { "" }
        )?;
        writeln!(
            out,
            "Verify:            {}",
            if stream.clean {
                "clean"
            } else {
                "non-conformant"
            }
        )?;
        if let Some(e) = &s.first_error {
            writeln!(out, "First problem:     {e}")?;
        }
        writeln!(out, "Speed:             {elapsed:.2} s")?;
        writeln!(
            out,
            "Result:            {}",
            if clean { "CLEAN" } else { "PROBLEMS" }
        )?;
        Ok(())
    }

    /// The text of a walk over the extra data of TrueHD access units.
    fn print_truehd(&self, out: &mut dyn Write) -> io::Result<()> {
        let (s, stream) = (&self.summary, &self.stream);
        let (elapsed, clean) = (self.elapsed, self.clean);
        writeln!(
            out,
            "Access units:      {}, {} bytes, {} sync errors, {} bytes skipped, {} unparsed",
            s.frames, s.bytes, s.sync_errors, s.skipped_bytes, s.unparsed_frames
        )?;
        writeln!(
            out,
            "EMDF:              {} access units with containers, {} containers, {} container errors, payload ids {:?}",
            s.frames_with_emdf, s.containers, s.container_errors, s.payload_ids
        )?;
        print_programme_payloads(s, out)?;
        writeln!(
            out,
            "OAMD:              {} payloads ({} errors), {} JOC payloads",
            s.oamd_payloads, s.oamd_errors, s.joc_payloads
        )?;
        writeln!(out, "smploffst:         {:?}", s.oamd_smploffst)?;
        writeln!(out, "Sample offsets:    {:?}", s.oamd_sample_offsets)?;
        writeln!(out, "Block offsets:     {:?}", s.oamd_block_offsets)?;
        writeln!(out, "Ramp durations:    {:?}", s.oamd_ramps)?;
        writeln!(
            out,
            "Verify:            {}",
            if stream.clean {
                "clean"
            } else {
                "non-conformant"
            }
        )?;
        if let Some(e) = &s.first_error {
            writeln!(out, "First problem:     {e}")?;
        }
        writeln!(out, "Speed:             {elapsed:.2} s")?;
        writeln!(
            out,
            "Result:            {}",
            if clean { "CLEAN" } else { "PROBLEMS" }
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use oadec_eac3::frame::CRC16;

    /// The three cases of the rule the walk reads. A mutation round found this
    /// arm untested: the media suite held it and nothing else did, so a copy of
    /// the old rule survived every test that runs without the corpus.
    #[test]
    fn a_frame_loses_its_container_where_one_should_be() {
        // a substream that declares the JOC extension: a frame with no skip
        // field at all has lost the container it should have carried
        assert!(frame_lost_container(0, false, true));
        // and so has one whose skip fields hold nothing that opens
        assert!(frame_lost_container(0, true, true));
        // an ordinary frame of a stream that carries no EMDF has lost nothing,
        // which is what keeps two AC-3 clips of the corpus clean
        assert!(!frame_lost_container(0, false, false));
        // a frame whose skip fields carry something that is not EMDF is a loss
        // only in a substream that carries EMDF, which the walk decides at the
        // end of the pass
        assert!(frame_lost_container(0, true, false));
        // and a frame whose container opened has lost nothing, whatever else
        for has_skip in [false, true] {
            for declares in [false, true] {
                assert!(!frame_lost_container(1, has_skip, declares));
            }
        }
    }

    /// One AC-3 syncframe of 1792 bytes (bsid 8, 448 kbit/s at 48 kHz, 3/2 with
    /// LFE): the header, then zeros. Its CRC is 0xFFFF, which read as an
    /// E-AC-3 frame size makes a frame of 4096 bytes.
    fn ac3_frame() -> Vec<u8> {
        let mut frame = vec![0u8; 1792];
        frame[..7].copy_from_slice(&[0x0B, 0x77, 0xFF, 0xFF, 0x1E, 0x40, 0xE1]);
        frame
    }

    /// Walks `bytes` as a stream, and frames the same stream the way `info`
    /// and `verify` do: (frames, sync errors, skipped bytes).
    fn walk_and_verify(tag: &str, bytes: &[u8]) -> (Walk, (u64, u64, u64)) {
        let source = Source::memory(tag, bytes.to_vec());
        let walk = for_each_container(&source, |_, _| {}).unwrap();
        let verifier = crate::eac3::for_each_frame(&source, |_, _, _| Ok(())).unwrap();
        (walk, verifier)
    }

    /// The walk frames AC-3 by the decoder's own header. It read every frame as
    /// E-AC-3 and took the CRC for the frame size, which made three frames one
    /// frame of 4096 bytes and a sync error.
    #[test]
    fn the_walk_frames_ac3_by_its_own_header() {
        let (walk, (frames, sync_errors, _)) = walk_and_verify("clean", &ac3_frame().repeat(3));
        assert_eq!(
            (walk.frames, walk.independent_frames, walk.sync_errors),
            (3, 3, 0)
        );
        assert_eq!((walk.frames, walk.sync_errors), (frames, sync_errors));
    }

    /// Where a stream is damaged, the walk resynchronises where the verifier
    /// does and counts the frames and sync errors it counts, so `emdf` reports
    /// no fault `verify` does not find.
    #[test]
    fn the_walk_resynchronises_where_the_verifier_does() {
        let frame = ac3_frame();
        let stream = [
            &frame[..],
            &frame[..],
            &[1, 2, 3][..],
            &frame[..],
            &frame[..1000],
        ]
        .concat();
        let (walk, (frames, sync_errors, _)) = walk_and_verify("damaged", &stream);
        assert!(walk.sync_errors > 0, "the damage is noticed");
        assert_eq!((walk.frames, walk.sync_errors), (frames, sync_errors));
    }

    /// The checksum of a frame is counted whether or not the frame parses, in
    /// both reports that read this walk and in either kind of substream: a
    /// frame that breaks both is unparsed and a failed checksum, and one whose
    /// checksum holds is unparsed alone.
    #[test]
    fn r18_p1b_a_frame_that_does_not_parse_still_says_its_checksum_fails() {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../oadec-eac3/tests/fixtures/eac3-71-tones.ec3"
        );
        let whole = std::fs::read(path).expect("the fixture");
        let core = FrameHeader::parse(&whole).expect("a core").frame_bytes;
        let dependent = FrameHeader::parse(&whole[core..]).expect("a dependent frame");
        assert_eq!(dependent.stream_type, StreamType::Dependent);
        let group = core + dependent.frame_bytes;
        for (at, len) in [(group, core), (group + core, dependent.frame_bytes)] {
            for (unparsed, failing) in [(true, true), (true, false), (false, true), (false, false)]
            {
                let what = format!("byte {at}, unparsed {unparsed}, failing {failing}");
                let mut stream = whole[..4 * group].to_vec();
                let frame = &mut stream[at..at + len];
                if unparsed {
                    frame[len / 4..len - 2].fill(0xFF);
                    oadec_eac3::repair::fix_crcs(frame).expect("a whole syncframe");
                }
                if failing {
                    *frame.last_mut().expect("a byte") ^= 1;
                }
                let source = Source::memory("damaged", stream);
                let opts = Options {
                    json: true,
                    dump: None,
                };
                let emdf = report(&source, &opts, &mut io::sink()).expect("a report");
                let opts = crate::oamd::Options {
                    json: true,
                    dump: None,
                };
                let oamd = crate::oamd::report(&source, &opts, &mut io::sink()).expect("a report");
                assert_eq!(emdf.clean(), !unparsed && !failing, "{what}");
                assert_eq!(oamd.clean(), !unparsed && !failing, "{what}");
                let want = (u64::from(unparsed), u64::from(failing));
                let (emdf, oamd) = (emdf.json().unwrap(), oamd.json().unwrap());
                for (json, key) in [(&emdf, "unparsed_frames"), (&oamd, "unparsed_units")] {
                    let got = (json[key].as_u64(), json["crc_failures"].as_u64());
                    assert_eq!(got, (Some(want.0), Some(want.1)), "{what}: {key}");
                }
            }
        }
    }

    /// An AC-3 frame has two checksums, and either one failing is one failed
    /// checksum, whether or not the frame parses.
    #[test]
    fn r18_an_unparsed_ac3_frame_says_that_either_checksum_fails() {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../oadec-eac3/tests/fixtures/ac3-20-coupled.ac3"
        );
        let whole = std::fs::read(path).expect("the fixture");
        let len = FrameHeader::parse(&whole).expect("a frame").frame_bytes;
        for unparsed in [true, false] {
            for (crc1, crc2) in [(false, false), (true, false), (false, true), (true, true)] {
                let what = format!("unparsed {unparsed}, crc1 {crc1}, crc2 {crc2}");
                let mut stream = whole[..4 * len].to_vec();
                let frame = &mut stream[len..2 * len];
                if unparsed {
                    frame[len / 4..len - 2].fill(0xFF);
                    oadec_eac3::repair::fix_crcs(frame).expect("a whole syncframe");
                }
                if crc1 {
                    // crc1 lies under crc2, which is closed again behind it
                    frame[2] ^= 1;
                    let register = CRC16.update_bytes(0, &frame[2..len - 2]);
                    let word = CRC16.update_bytes(register, &[0, 0]);
                    frame[len - 2..].copy_from_slice(&word.to_be_bytes());
                    assert_eq!(CRC16.update_bytes(0, &frame[2..]), 0, "{what}");
                }
                if crc2 {
                    frame[len - 1] ^= 1;
                }
                let source = Source::memory("damaged", stream);
                let opts = Options {
                    json: true,
                    dump: None,
                };
                let emdf = report(&source, &opts, &mut io::sink()).expect("a report");
                let opts = crate::oamd::Options {
                    json: true,
                    dump: None,
                };
                let oamd = crate::oamd::report(&source, &opts, &mut io::sink()).expect("a report");
                let want = (Some(u64::from(unparsed)), Some(u64::from(crc1 || crc2)));
                let (emdf, oamd) = (emdf.json().unwrap(), oamd.json().unwrap());
                for (json, key) in [(&emdf, "unparsed_frames"), (&oamd, "unparsed_units")] {
                    let got = (json[key].as_u64(), json["crc_failures"].as_u64());
                    assert_eq!(got, want, "{what}: {key}");
                }
            }
        }
    }

    /// A frame cut short has no checksum to read: it is unparsed and nothing
    /// else, in either syntax.
    #[test]
    fn r18_p1b_a_frame_cut_short_is_not_a_failed_checksum() {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../oadec-eac3/tests/fixtures/eac3-71-tones.ec3"
        );
        let eac3 = std::fs::read(path).expect("the fixture");
        for whole in [ac3_frame(), eac3] {
            let header = FrameHeader::parse(&whole).expect("a header");
            for len in [8, header.frame_bytes - 1] {
                let (mut unparsed, mut crc_failures) = (0, 0);
                let mut noise = Noise::default();
                find_emdf(
                    &whole[..len],
                    &header,
                    &mut noise,
                    &mut unparsed,
                    &mut crc_failures,
                );
                assert_eq!((unparsed, crc_failures), (1, 0), "{len} bytes");
            }
        }
    }

    /// The first problem of a stream with a failed checksum is the one
    /// `verify` places, and not only how many there are.
    #[test]
    fn r19_a_failed_checksum_is_named_by_its_frame() {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../oadec-eac3/tests/fixtures/eac3-20-coupled.ec3"
        );
        let mut stream = std::fs::read(path).expect("the fixture");
        let len = FrameHeader::parse(&stream).expect("a frame").frame_bytes;
        for frame in [2, 3] {
            stream[(frame + 1) * len - 1] ^= 1;
        }
        let opts = Options {
            json: false,
            dump: None,
        };
        let source = Source::memory("damaged", stream);
        let report = report(&source, &opts, &mut io::sink()).expect("a report");
        assert!(!report.clean());
        let json = report.json().unwrap();
        assert_eq!(json["crc_failures"], 2);
        assert_eq!(json["first_error"], "frame 2: CRC failure");
        assert_eq!(json["first_error"], json["verify"]["first_problem"]);
        let mut text = Vec::new();
        report.print(false, &mut text).unwrap();
        let text = String::from_utf8(text).unwrap();
        assert!(
            text.contains("First problem:     frame 2: CRC failure\n"),
            "{text}"
        );
    }

    /// Every programme has a clock of its own: the frames of another take no
    /// time on it, and a dependent frame has the time of the independent
    /// frame it follows. Programme 0 has two frames here for each of
    /// programme 1, whose dependent substream has the number 0 as well.
    #[test]
    fn r19_each_programme_keeps_its_own_clock() {
        let frames = |path: &str, dependent: bool| {
            let whole = std::fs::read(format!("{}/../{path}", env!("CARGO_MANIFEST_DIR")))
                .expect("the fixture");
            let mut frames = Vec::new();
            let mut at = 0;
            while at < whole.len() {
                let header = FrameHeader::parse(&whole[at..]).expect("whole frames");
                assert_eq!(header.blocks, 6);
                if (header.stream_type == StreamType::Dependent) == dependent {
                    frames.push(whole[at..at + header.frame_bytes].to_vec());
                }
                at += header.frame_bytes;
            }
            frames
        };
        let zero = frames("oadec-cli/tests/fixtures/authored-scene.ec3", false);
        let dependent = frames("oadec-eac3/tests/fixtures/joc-512-tones.ec3", true);
        let mut stream = Vec::new();
        let mut want = Vec::new();
        for (i, (zero, dependent)) in zero
            .as_chunks::<2>()
            .0
            .iter()
            .zip(&dependent)
            .take(5)
            .enumerate()
        {
            let mut one = zero[0].clone();
            one[2] = (one[2] & !0x38) | (1 << 3);
            oadec_eac3::repair::fix_crcs(&mut one).expect("a whole syncframe");
            stream.extend([&zero[0][..], &zero[1], &one, dependent].concat());
            let now = i as u64 * 1536;
            want.extend([(0, false, 2 * now), (0, false, 2 * now + 1536)]);
            want.extend([(1, false, now), (0, true, now)]);
        }
        let mut sites = Vec::new();
        for_each_container(&Source::memory("two programmes", stream), |site, c| {
            assert!(c.is_ok());
            sites.push((site.substream_id, site.dependent, site.sample_pos));
        })
        .unwrap();
        assert_eq!(sites, want);
    }
}
