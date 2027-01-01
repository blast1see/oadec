//! `oadec decode --format damf|adm`: the object presentation and its metadata
//! as a Dolby Atmos Master Format set or an ADM BWF file.

use std::borrow::Cow;
use std::cell::Cell;
use std::collections::BTreeSet;
use std::fmt;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::Instant;

use anyhow::{Context, Result, bail};
use oadec_emdf::container::{self, PAYLOAD_ID_OAMD};
use oadec_emdf::oamd::{BedChannel, Oamd, TRIM_CONFIGS, TrimConfig};
use oadec_render::{Element, ElementSpec, program_elements};
use oadec_spatial::program::{ISF_TYPES, names_programme};
use oadec_spatial::staged::Closed;
use oadec_spatial::{
    AdmError, AdmOptions, AdmWriter, DamfError, DamfOptions, DamfWriter, Event, Interpolation,
    IsfPolicy, LossLedger, PayloadCheck, Program, Timeline, WarpMode, declared_trim, declared_warp,
};
use oadec_truehd::channel::ExtraChannelMeaning;
use oadec_truehd::{
    AccessUnit, ChannelLabel, ExtraKind, MajorSync, RestartHeader, StreamConfig,
    sixteen_channel_isf,
};
use serde_json::json;

use crate::behind::{Behind, Joined};
use crate::decode::{ConfigStop, Format, Order, Session, format_duration, print_summary};
use crate::input;
use crate::integrity::{Reason, Verdict, WrittenOutput};
use crate::render::{Level, RenderTiming};
use crate::source::Source;
use crate::spool::EventSpool;
use crate::threads::Sections;
use crate::vouch::{Ear, Lookout};

#[path = "damf_clock.rs"]
mod clock;

/// The object formats always decode the object presentation (3); a
/// `--presentation` that says otherwise used to be accepted and ignored.
pub fn check_presentation(format: Format, presentation: Option<usize>) -> Result<()> {
    let name = match format {
        Format::Damf => "damf",
        Format::Adm => "adm",
        Format::Pcm | Format::Wav | Format::Caf | Format::W64 => return Ok(()),
    };
    match presentation {
        Some(p) if p != 3 => Err(crate::calls::refusal(format!(
            "--presentation {p} does not apply to --format {name}: the object formats always decode the object presentation (3)"
        ))),
        _ => Ok(()),
    }
}

/// A file with the source ramps is outside the Dolby profile and cannot claim
/// Dolby authorship.
pub fn check_interpolation(interpolation: Interpolation, dolby_origin_tag: bool) -> Result<()> {
    if interpolation == Interpolation::Real && dolby_origin_tag {
        return Err(crate::calls::refusal(
            "--adm-interpolation real writes a file outside the Dolby Atmos master ADM profile and cannot carry the Dolby origin tag; drop --dolby-origin-tag",
        ));
    }
    Ok(())
}

/// Says on stderr when the ADM file is outside the profile.
pub(crate) fn note_non_profile(opts: &Options, err: &mut dyn Write) -> io::Result<()> {
    if opts.adm && opts.interpolation == Interpolation::Real {
        writeln!(
            err,
            "ADM BWF written outside the Dolby Atmos master ADM profile: interpolation lengths are the source ramps"
        )?;
    }
    Ok(())
}

/// The warp mode an object output names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Warp {
    /// The one the stream declares: that of its first Object Audio
    /// Metadata payload (of a TrueHD stream, the first whose elements fit
    /// their sizes, read before the output opens).
    Stream,
    /// Direct render.
    Normal,
    /// Direct render with room balance, which is what an encoder assumes when
    /// the output names none.
    Warping,
    /// Dolby Pro Logic IIx.
    ProLogicIix,
    /// Standard Lo/Ro.
    LoRo,
    /// None named: an encoder assumes warping. What an object output wrote
    /// without `--warp-mode` before round 10.
    None,
}

impl Warp {
    /// The mode to write, given what the stream declares.
    fn resolve(self, declared: Option<WarpMode>) -> Option<WarpMode> {
        match self {
            Self::Stream => declared,
            Self::Normal => Some(WarpMode::Normal),
            Self::Warping => Some(WarpMode::Warping),
            Self::ProLogicIix => Some(WarpMode::ProLogicIIx),
            Self::LoRo => Some(WarpMode::LoRo),
            Self::None => None,
        }
    }
}

/// What `--warp-mode stream` does when it has no mode to keep, in a line to
/// `remarks`.
pub(crate) fn note_no_warp_mode(why: &str, remarks: &mut dyn Write) -> io::Result<()> {
    writeln!(
        remarks,
        "note: {why}, so the output names none and an encoder will assume warping; give --warp-mode a mode to choose"
    )
}

/// [`note_no_warp_mode`] for the output `opts` asks for: a render follows
/// warping itself, and says so only where it follows a mode (5.1, 2.0, 5.1.2
/// and 5.1.4).
pub(crate) fn note_no_warp_mode_for(
    opts: &Options,
    why: &str,
    remarks: &mut dyn Write,
) -> io::Result<()> {
    match &opts.render {
        None => note_no_warp_mode(why, remarks),
        Some(to) if to.follows_warp() => writeln!(
            remarks,
            "note: {why}, so the render reads it as warping; give --warp-mode a mode to choose"
        ),
        Some(_) => Ok(()),
    }
}

/// The trim configurations an object output writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrimMode {
    /// The ones the first payload declares, when its trim element is of
    /// `global_trim_mode` 1 or 2, as a `trimMode` block of a DAMF set
    /// (`oadec_spatial::program::written_trim`); of a TrueHD stream, the
    /// first whole payload (round 10).
    Stream,
    /// None: the set has no `trimMode`, and a stream's configurations are
    /// counted as dropped. What a DAMF set wrote without `--trim-mode`
    /// before round 10.
    None,
}

/// What `--trim-mode` with an ADM BWF file is told.
pub const TRIM_MODE_IS_DAMF: &str = "--trim-mode writes trim configurations into the header of a \
     DAMF set: it applies to --format damf";

/// What `--trim-mode stream` does when it has no configurations to keep, in
/// a line to `remarks`.
pub(crate) fn note_no_trim(why: &str, remarks: &mut dyn Write) -> io::Result<()> {
    writeln!(
        remarks,
        "note: {why}, so the output writes no trim configurations; a stream's are counted as dropped"
    )
}

/// Opens the output for a stream whose first payload is `first` (`None`
/// when the output opens before it reads one), with the warp mode and the
/// trim configurations the options ask for, and tells the timeline what the
/// output will read as. `input` is what the output is a decode of: an output
/// of one that ends inside a unit is partial, and none takes its name.
#[allow(clippy::too_many_arguments)]
pub(crate) fn open_sink_for(
    dir: &Path,
    name: &str,
    program: &Program,
    rate: u32,
    opts: &Options,
    first: Option<&Oamd>,
    timeline: &mut Timeline,
    input: &crate::output::OutputGuard,
) -> Result<Sink> {
    let mut sink = open(
        dir,
        name,
        program,
        rate,
        opts,
        first.and_then(declared_warp),
        first.and_then(declared_trim),
        timeline,
    )?;
    sink.of_input(input);
    if opts.trim_mode == Some(TrimMode::Stream)
        && first.is_some()
        && timeline.signalled_trim.is_none()
    {
        // The first payload declares no configurations, so the header writes
        // none, which says the defaults: what a later payload declares is
        // held against that.
        timeline.signalled_trim = Some(vec![
            TrimConfig {
                default_trim: true,
                ..TrimConfig::default()
            };
            TRIM_CONFIGS
        ]);
    }
    Ok(sink)
}

/// Checks the files of an object job, including its loss report, before
/// any of them is opened for writing.
///
/// # Errors
/// When a destination would overwrite the input, or a report cannot be
/// written.
pub fn check_object_output(
    input: &crate::output::OutputGuard,
    base: &Path,
    opts: &Options,
) -> Result<()> {
    check_object_files(input, base, opts)?;
    check_loss_report(input, opts.loss_report.as_deref())?;
    Ok(())
}

pub(crate) fn check_object_files(
    input: &crate::output::OutputGuard,
    base: &Path,
    opts: &Options,
) -> Result<()> {
    if let Some(to) = &opts.render {
        let target = if to.binaural.is_some() {
            crate::render::Target::Binaural
        } else {
            crate::render::Target::Speakers(to.layout)
        };
        for path in crate::render::output_paths(base, target, to.form.split) {
            input.check(&path)?;
        }
    } else {
        for path in object_paths(base, opts.adm, opts.metadata_only)? {
            input.check(&path)?;
        }
    }
    Ok(())
}

/// The files of a DAMF set or ADM file, before splitting into further sets.
///
/// # Errors
/// An output base with no valid file name.
pub fn object_paths(base: &Path, adm: bool, metadata_only: bool) -> Result<Vec<PathBuf>> {
    base.file_name()
        .and_then(|n| n.to_str())
        .map(|name| {
            let suffixes: &[&str] = if adm {
                &["wav"]
            } else if metadata_only {
                &["atmos", "atmos.metadata"]
            } else {
                &["atmos", "atmos.metadata", "atmos.audio"]
            };
            suffixes
                .iter()
                .map(|suffix| base.with_file_name(format!("{name}.{suffix}")))
                .collect()
        })
        .context("output base name")
}

pub(crate) fn check_loss_report(
    input: &crate::output::OutputGuard,
    report: Option<&Path>,
) -> Result<()> {
    if let Some(path) = report {
        input
            .check_new_file(path)
            .with_context(|| format!("writing {}", path.display()))?;
    }
    Ok(())
}

/// Opens the output of a TrueHD stream whose first whole payload is
/// `first` (see [`read_ahead`]; `None` when it has none or the
/// options do not ask for it): its warp mode and its trim configurations,
/// as the E-AC-3 output takes them from its first payload. Dolby's TrueHD
/// encoder writes both into every payload (M8.3 and M9.20); round 10 took a
/// TrueHD stream's configurations through a DAMF set and the encoder again
/// (`docs/oamd.md`, *Trim configurations on request*). A stream without a
/// whole payload opens as one whose first payload declares nothing.
#[allow(clippy::too_many_arguments)]
fn open_truehd_sink(
    dir: &Path,
    name: &str,
    program: &Program,
    rate: u32,
    opts: &Options,
    first: Option<&Oamd>,
    timeline: &mut Timeline,
    input: &crate::output::OutputGuard,
) -> Result<Sink> {
    timeline.set_truehd_rate(rate);
    timeline.set_columns(program.elements());
    open_sink_for(dir, name, program, rate, opts, first, timeline, input)
}

/// The first sample of `oamd`, a payload whose container is at `at` with
/// `offset` (what the timeline is given): there its first update is, after
/// its object element's `sample_offset`, and from there its trims hold.
pub(crate) fn payload_start(at: u64, offset: u64, oamd: &Oamd) -> u64 {
    at + offset
        + oamd
            .object_element()
            .map_or(0, |o| u64::from(o.timing.sample_offset))
}

/// An OAMD update placed on the output's sample clock, before its own
/// internal event offsets. The E-AC-3 decoder supplies this position on
/// the PCM clock.
pub(crate) struct TimedOamd<'a> {
    pub(crate) payload: &'a Oamd,
    pub(crate) sample: u64,
}

impl TimedOamd<'_> {
    pub(crate) fn push(
        self,
        timeline: &mut Timeline,
        sink: &mut Behind,
    ) -> Result<usize, oadec_spatial::program::ProgramError> {
        timeline.push(self.payload, self.sample, 0, |event| sink.push_event(event))
    }
}

/// Whether every element of `oamd` fits the size it declares. An encoder
/// writes the first payload of a segment with another payload's size, and
/// `Oamd::parse` reads it anyway (`ElementMd::size_ok`); a stream's
/// declarations are not read from such a payload.
pub(crate) fn is_whole(oamd: &Oamd) -> bool {
    oamd.elements.iter().all(|e| e.size_ok)
}

pub(crate) fn evolution(
    au: &AccessUnit,
) -> Result<Option<container::Container>, container::ContainerError> {
    match au.extra.as_ref().map(|extra| &extra.kind) {
        Some(ExtraKind::Evolution { frame, .. }) if !frame.is_empty() => {
            container::parse_evolution(frame).map(Some)
        }
        _ => Ok(None),
    }
}

pub(crate) fn pcm_rows(pcm: &[[i32; 16]], channels: usize) -> impl Iterator<Item = &[i32]> {
    pcm.iter().map(move |row| &row[..channels])
}

/// The first of `payloads`, Object Audio Metadata payloads in stream order,
/// that parses and is whole ([`is_whole`]), as the pass ahead takes it
/// ([`read_ahead`]).
#[cfg(test)]
fn first_whole<'a>(payloads: impl IntoIterator<Item = &'a [u8]>) -> Option<Oamd> {
    payloads
        .into_iter()
        .filter_map(|p| Oamd::parse(p).ok())
        .find(is_whole)
}

/// An element as a run names it.
fn element_name(e: &ElementSpec) -> String {
    match (e.kind, e.id) {
        (Element::Bed(ch), _) => format!("bed channel {ch:?}"),
        (Element::Object, Some(id)) => format!("object {id}"),
        (Element::Object, None) => "an object".to_string(),
        (Element::Silent, _) => "an intermediate-spatial-format object".to_string(),
    }
}

/// Whether the elements of `first`, the programme of the first Object Audio
/// Metadata of a TrueHD stream, are those of `sync`, the programme of its
/// major sync, at the same columns.
///
/// The audio of an object output, and of a render, is laid out as the major
/// sync says, a column an element, and the events find their element by id.
/// Where the two agree column for column, and `first` has more elements or
/// fewer at the end, every event finds the audio of its element, or none.
/// Where an element moves, the metadata of an element would go with the
/// audio of another: the stream is refused, by DAMF and ADM as by a render
/// (`render`), before anything is written.
///
/// # Errors
/// The first column at which the two programmes place different elements
/// ([`Moved`]).
pub(crate) fn same_columns(sync: &Program, first: &Program, render: bool) -> Result<()> {
    let (a, b) = (program_elements(sync), program_elements(first));
    if let Some(i) = a.iter().zip(&b).position(|(x, y)| x != y) {
        return Err(Moved(format!(
            "{}the major sync puts {} in column {i} of the audio and the first Object Audio Metadata puts {} there ({} elements and {}); {}",
            if render { "render: " } else { "" },
            element_name(&a[i]),
            element_name(&b[i]),
            a.len(),
            b.len(),
            if render {
                "the events would reach the audio of other elements, so the stream is not rendered"
            } else {
                "the metadata of an element would be written for the audio of another, so nothing is written"
            }
        ))
        .into());
    }
    Ok(())
}

/// The refusal of [`same_columns`]. A pass that meets it after the output
/// opened takes the output away ([`Sink::discard`]).
#[derive(Debug)]
struct Moved(String);

impl fmt::Display for Moved {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Moved {}

/// How many access units the pass that reads the first payloads ahead
/// ([`AheadPass`]) decodes at most: a second of a TrueHD stream, which has
/// 1200 access units a second at 48 and 96 kHz. Dolby's encoder writes a
/// payload in the first access unit and in about every 38th after it
/// (round 10, V7: the 127 streams of the corpus, 18 of the library), so a
/// stream with metadata shows its first long before. One whose first comes
/// later is judged where the decode meets it ([`write`]); the pass, which
/// decodes what it reads to stop where the decode stops, costs a second of
/// decoding at most, however long the stream and whether or not it has any.
const AHEAD_UNITS: u64 = 1200;

/// The read buffer of that pass over a file. The payloads it is after ride
/// in the first access units; the buffer of a whole pass (4 MiB) would be
/// filled for a few kilobytes.
const AHEAD_CHUNK: usize = 64 << 10;

/// The first payloads of a TrueHD stream, read before the output opens.
#[derive(Debug, Default)]
struct Ahead {
    /// The first payload the timeline takes, whole or not: the one the
    /// programme is that of ([`names_programme`]).
    first: Option<Oamd>,
    /// The first whole one ([`is_whole`]) of those it takes, whose warp mode
    /// and trim configurations the output declares ([`wants_whole`]).
    whole: Option<Oamd>,
    /// The access units the pass read.
    units: u64,
    /// The look for the whole one gave up at [`HOLD_BYTES`] of a stream
    /// read once ([`Hold`]).
    capped: bool,
    /// No pass ahead read the set's units: it opens at a change the decode
    /// alone found ([`unread_ahead`]).
    unread: bool,
}

/// What a set that opens at a change the decode followed and the watch did
/// not see (the channels of a later block of a unit) has of a pass ahead:
/// none read it. The watch is told, so that it takes the channel count of
/// the next restart header it reads as the one in force, as the decode
/// does, and not as another change ([`Feed::give`]; review B2).
fn unread_ahead(unseen: &Cell<bool>) -> Box<Ahead> {
    unseen.set(true);
    Box::new(Ahead {
        unread: true,
        ..Ahead::default()
    })
}

/// Why a set that wants its first whole payload `ahead` has none to declare
/// a warp mode or trim configurations from; `None` where it has one.
fn no_whole_payload(ahead: &Ahead) -> Option<&'static str> {
    if ahead.unread {
        Some(OPENED_UNREAD)
    } else {
        truehd_warp_note(ahead.whole.as_ref())
    }
}

/// Whether the output declares what the first whole payload does: its warp
/// mode under `--warp-mode stream`, and in a DAMF set its trim
/// configurations under `--trim-mode stream` (both the default since round
/// 10).
fn wants_whole(opts: &Options) -> bool {
    opts.warp == Some(Warp::Stream) || (opts.trim_mode == Some(TrimMode::Stream) && !opts.adm)
}

/// What stops [`read_ahead`]'s pass before the end of the stream.
#[derive(Debug)]
struct Enough;

impl fmt::Display for Enough {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("the pass ahead has read what it reads")
    }
}

impl std::error::Error for Enough {}

/// The pass that reads the first payloads of a TrueHD stream ([`Ahead`])
/// before the output opens, a unit at a time, so that the output, which
/// opens at the first access unit, is refused before it opens where the
/// first moves an element ([`same_columns`]), and can name what the first
/// whole one declares. Over a file it reads in a pass of its own
/// ([`read_ahead`]); over a stream read once it reads the units the decode
/// is held back from ([`Hold`]), which the decode then takes: the same units
/// in the same way, so the same payloads.
///
/// The pass reads the units as the decode does: it decodes them, in a
/// session of its own set as the decode's, so it stops where the decode
/// stops (a change of the configuration, of the channel count or of the
/// channel assignment, or a unit it will not conceal); it passes over the
/// metadata of a unit the decode drops as a repeat; and it reads the
/// payloads of a unit once the unit is decoded, as the decode does. It
/// stops at the first payload (where the first whole one is wanted, at the
/// first whole one), and after [`AHEAD_UNITS`] units. Past those, the look
/// for the first whole payload alone goes on where it is wanted: to the end
/// of a file, as the pass of 0.12.0 did, and to [`HOLD_BYTES`] of a stream
/// read once; it parses the units without decoding them and stops at a
/// change to another layout, and at a change of the presentation's channels
/// the decode stops at as well: a restart header of its top substream that
/// declares another channel count, or a major sync that assigns its
/// channels otherwise ([`Channels`], round 11). The first payload is not taken there; the
/// column check judges it where the decode meets it. A first payload that
/// moves an element ends the pass where it is read: the stream is refused
/// there, and the first whole payload would name nothing (round 10, G8c R1).
struct AheadPass {
    /// The first whole payload is wanted ([`wants_whole`]).
    whole_too: bool,
    session: Option<Session>,
    clock: Option<(clock::Clock, bool)>,
    config: Option<StreamConfig>,
    /// The programme of the first major sync that declares one, which the
    /// output is laid out by; `None` up to it.
    sync: Option<Program>,
    /// Judges the payloads as the timeline does.
    payloads: PayloadCheck,
    /// The first payload moves an element of `sync` ([`same_columns`]).
    refused: bool,
    /// The channels of the presentation as the units read so far left them.
    channels: Channels,
    ahead: Ahead,
}

/// The channels of the object presentation as the decode reads them, so
/// that the pass ahead stops where the decode stops without decoding: the
/// channel count the restart headers of its top substream declare, and the
/// labels the major syncs give its channels. The decode stops at a unit that
/// changes either under one configuration, as it does at a change of the
/// configuration (round 8, K10).
#[derive(Debug, Default)]
struct Channels {
    count: Option<u8>,
    labels: Option<Vec<ChannelLabel>>,
}

impl Channels {
    /// Reads `au`, a unit of `bytes` under `config`; whether it changes the
    /// channels of presentation 3 from those of the units before it.
    fn changed_by(&mut self, au: &AccessUnit, bytes: &[u8], config: &StreamConfig) -> bool {
        self.change(au, bytes, config).is_some()
    }

    fn change(
        &mut self,
        au: &AccessUnit,
        bytes: &[u8],
        config: &StreamConfig,
    ) -> Option<&'static str> {
        let top = crate::decode::source_of(config, 3);
        let mut changed = None;
        if let Some(ms) = &au.major_sync {
            let labels = ChannelLabel::presentation(ms, top);
            if self.labels.as_ref().is_some_and(|old| *old != labels) {
                changed = Some(oadec_truehd::ConfigChange::CHANNEL_ASSIGNMENT);
            }
            self.labels = Some(labels);
        }
        // a configuration without the presentation has no segment of it
        if top < au.directory.len()
            && let Some(rh) = bytes
                .get(au.segment_range(top))
                .and_then(|segment| RestartHeader::peek(segment, config, top))
        {
            if self.count.is_some_and(|old| old != rh.max_matrix_chan) {
                changed = Some(oadec_truehd::ConfigChange::CHANNEL_COUNT);
            }
            self.count = Some(rh.max_matrix_chan);
        }
        changed
    }
}

impl AheadPass {
    fn new(opts: &Options, whole_too: bool) -> Self {
        let mut session = Session::new(3, opts.keep_duplicates, Order::Stream);
        session.on_error(opts.on_error.unwrap_or(crate::decode::OnError::Conceal));
        Self {
            whole_too,
            session: (!opts.metadata_only).then_some(session),
            clock: opts
                .metadata_only
                .then(|| (clock::Clock::default(), opts.keep_duplicates)),
            config: None,
            sync: None,
            payloads: PayloadCheck::default(),
            refused: false,
            channels: Channels::default(),
            ahead: Ahead::default(),
        }
    }

    /// Reads `unit`, the next of the stream; `false` once the pass has read
    /// what it reads, which the units after it are not.
    fn take(&mut self, unit: &oadec_truehd::Unit) -> bool {
        let past = self.ahead.units >= AHEAD_UNITS;
        self.ahead.units += 1;
        let au = match AccessUnit::parse(&unit.bytes, self.config.as_ref()) {
            Ok((au, cfg)) => {
                let changed = self.channels.changed_by(&au, &unit.bytes, &cfg);
                if (past || self.clock.is_some())
                    && (changed
                        || self
                            .config
                            .as_ref()
                            .is_some_and(|c| c.incompatible_with(&cfg).is_some()))
                {
                    return false;
                }
                self.config = Some(cfg);
                Some(au)
            }
            Err(_) => None,
        };
        if self.sync.is_none() {
            self.sync = au
                .as_ref()
                .and_then(|au| au.major_sync.as_ref())
                .and_then(|ms| program_from_major_sync(ms).ok());
        }
        if !past && let Some(session) = &mut self.session {
            match session.decode(unit, &mut io::sink()) {
                Ok(Some(_)) => {}
                Ok(None) => return self.reads_on(),
                Err(_) => return false,
            }
        }
        if !past && let Some((clock, keep_duplicates)) = &mut self.clock {
            let Some((au, config)) = au.as_ref().zip(self.config.as_ref()) else {
                clock.lost(unit);
                return self.reads_on();
            };
            match clock.take(unit, au, config, *keep_duplicates) {
                Ok(Some(span)) if !span.late_channel_change => {}
                Ok(Some(_)) => return false,
                Ok(None) => return self.reads_on(),
                Err(_) => return false,
            }
        }
        if let Some(extra) = au.as_ref().and_then(|au| au.extra.as_ref())
            && let ExtraKind::Evolution { frame: evo, .. } = &extra.kind
            && !evo.is_empty()
            && let Ok(c) = container::parse_evolution(evo)
        {
            for p in c.payloads.iter().filter(|p| p.id == PAYLOAD_ID_OAMD) {
                if let Ok(oamd) = Oamd::parse(&p.data) {
                    self.met(oamd, past);
                }
            }
        }
        self.reads_on()
    }

    /// Takes `oamd`, a payload of the stream, read past [`AHEAD_UNITS`]
    /// (`past`) or not: the first whole one, and the first one in the first
    /// second, judged against the major sync as it is taken. One the timeline
    /// refuses is neither, and moves no element. Before a major sync nothing
    /// says how many columns there are, and only a whole one is taken.
    fn met(&mut self, oamd: Oamd, past: bool) {
        match &self.sync {
            Some(sync) => self.payloads.set_columns(sync.elements()),
            None if !is_whole(&oamd) => return,
            None => {}
        }
        if self.payloads.take(&oamd).is_err() {
            return;
        }
        if self.ahead.whole.is_none() && is_whole(&oamd) {
            self.ahead.whole = Some(oamd.clone());
        }
        if self.ahead.first.is_none() && !past {
            self.refused = self
                .sync
                .as_ref()
                .is_some_and(|s| same_columns(s, &Program::from_oamd(&oamd), false).is_err());
            self.ahead.first = Some(oamd);
        }
    }

    /// Whether the pass reads another unit: within [`AHEAD_UNITS`], until
    /// the first payload and the first whole one where it is wanted; past
    /// them, until the first whole one where it is wanted; none after a
    /// first payload that moves an element.
    fn reads_on(&self) -> bool {
        if self.refused {
            return false;
        }
        let wanting = self.whole_too && self.ahead.whole.is_none();
        if self.ahead.units >= AHEAD_UNITS {
            wanting
        } else {
            self.ahead.first.is_none() || wanting
        }
    }
}

/// The first payloads of a file of a TrueHD stream ([`AheadPass`]), read in
/// a pass of its own; `whole_too`: the first whole one is wanted
/// ([`wants_whole`]).
fn read_ahead(source: &Source, opts: &Options, whole_too: bool) -> Ahead {
    let mut pass = AheadPass::new(opts, whole_too);
    let _ = input::for_each_unit_with(source, AHEAD_CHUNK, |unit| {
        if pass.take(&unit) {
            Ok(())
        } else {
            Err(Enough.into())
        }
    });
    pass.ahead
}

/// What an object output that splits stops at where the decode follows a
/// change to a presentation whose major sync declares a programme no set
/// can be laid out by ([`ConfigStop`]; review R2).
const PROGRAMME_UNREADABLE: &str = "the programme of the object presentation";

/// Why a set says nothing of the first whole payload of its part where it
/// opens at a change the decode found in a later block of a unit, which no
/// pass ahead looks for (review B2).
const OPENED_UNREAD: &str =
    "the set begins at a change found in a later block of a unit, which no pass ahead reads";

/// Why a TrueHD stream has no first whole payload, where a pass ahead read it.
const NO_PAYLOAD_FITS: &str =
    "no Object Audio Metadata payload of this stream fits its declared size";

/// `summary` of a decode as it was before its last unit, of `samples`
/// samples, which is not written: its counts without the unit, and the
/// channels `shown` of the units written where they are known (review R2).
fn before_unit(
    mut summary: crate::decode::Summary,
    samples: u64,
    shown: Option<&[String]>,
) -> crate::decode::Summary {
    if let Some(stats) = summary.stats.as_mut() {
        stats.units = stats.units.saturating_sub(1);
        stats.samples = stats.samples.saturating_sub(samples);
    }
    if let Some(labels) = shown {
        summary.channels = labels.len();
        summary.labels = labels.to_vec();
    }
    summary
}

/// Why `--warp-mode stream` has no mode to keep for a TrueHD stream whose
/// first whole payload is `first`; `None` when it has one.
fn truehd_warp_note(first: Option<&Oamd>) -> Option<&'static str> {
    match first {
        None => Some(NO_PAYLOAD_FITS),
        Some(o) if declared_warp(o).is_none() => {
            Some("the first payload of this stream declares no warp mode")
        }
        Some(_) => None,
    }
}

#[allow(clippy::too_many_arguments)]
fn open(
    dir: &Path,
    name: &str,
    program: &Program,
    rate: u32,
    opts: &Options,
    declared_warp: Option<WarpMode>,
    declared_trim: Option<Vec<TrimConfig>>,
    timeline: &mut Timeline,
) -> Result<Sink> {
    if opts.adm && opts.trim_mode.is_some() {
        return Err(crate::calls::refusal(TRIM_MODE_IS_DAMF));
    }
    let warp = opts.warp.and_then(|w| w.resolve(declared_warp));
    timeline.signalled_warp = warp;
    let trim = match opts.trim_mode {
        Some(TrimMode::Stream) => declared_trim,
        Some(TrimMode::None) | None => None,
    };
    timeline.signalled_trim.clone_from(&trim);
    Sink::create(dir, name, program, rate, opts, warp, trim)
}

/// Options of the object output.
#[derive(Debug, Clone)]
pub struct Options {
    /// Write the DAMF header and events without producing audio samples.
    pub metadata_only: bool,
    /// E-AC-3 JOC: restore the level the encoder took off the downmix to keep
    /// it from clipping (`joc_clipgain`, clause 6.3.3.2).
    pub clip_gain: bool,
    /// E-AC-3 JOC: take the 90-degree phase shift of downmix configurations
    /// 3 and 4 back out with a plain rotation in every subband, the lowest
    /// one included, instead of the low-band filter the Dolby decoder uses.
    pub flat_quadrature: bool,
    /// JOC: read a sparse matrix exactly as clause 6.6.2 prints it, rather
    /// than as Dolby's decoder reads it. For measuring the difference.
    pub sparse_as_printed: bool,
    /// JOC: put the steep switch of clause 6.6.5 where the printed
    /// pseudo-code puts it, one slot after the offset names, rather than
    /// where Dolby's decoder puts it. For measuring the difference.
    pub steep_as_printed: bool,
    /// E-AC-3 only: how the core is decoded. `decode --format damf` on an
    /// E-AC-3 stream used to ignore `--no-dither`, `--no-tpnp` and
    /// `--ecpl-spec` entirely, which made three measurement flags read as
    /// applied while the object path decoded with the defaults.
    pub core: oadec_eac3::Options,
    /// E-AC-3 only: what the coefficients without bits of a coupling channel
    /// of the core coded with the hybrid transform give
    /// ([`oadec_eac3::frame::AhtCouplingFill`]); Dolby's dither by default.
    pub aht_coupling_fill: oadec_eac3::frame::AhtCouplingFill,
    /// E-AC-3 JOC: the hidden measurement overrides (`--joc-lag`,
    /// `--joc-low-band`, `--joc-phase`), none by default.
    pub joc: crate::eac3_objects::JocOverrides,
    pub keep_duplicates: bool,
    pub bed_conform: bool,
    pub all_events: bool,
    /// Write an ADM BWF file instead of a DAMF set.
    pub adm: bool,
    /// Write the creator string the Dolby validators require in ADM files.
    pub dolby_origin_tag: bool,
    /// Where to write the loss ledger as JSON, if anywhere.
    pub loss_report: Option<PathBuf>,
    /// Intermediate-spatial-format elements: refuse or drop.
    pub isf: IsfPolicy,
    /// ADM: write a programme that is not at 48 kHz (outside the profile).
    pub allow_non_profile_rate: bool,
    /// DAMF: the frame rate of the `.atmos` header.
    pub fps: String,
    /// ADM: how interpolation lengths are written.
    pub interpolation: Interpolation,
    /// The warp mode the output names. `None`, the default, is
    /// [`Warp::Stream`] (round 10; [`Warp::None`] before), but in a render
    /// to a layout that has no use for one ([`RenderTo::follows_warp`],
    /// round 11), which then reads none.
    ///
    /// [`RenderTo::follows_warp`]: crate::render::RenderTo::follows_warp
    pub warp: Option<Warp>,
    /// DAMF: the trim configurations the set writes. `None`, the default,
    /// is [`TrimMode::Stream`] (round 10; [`TrimMode::None`] before, and
    /// `Stream` opt-in since round 8).
    pub trim_mode: Option<TrimMode>,
    /// TrueHD: what to do with an access unit that cannot be read; `None`
    /// for the default, which is to conceal it. An E-AC-3 decode has its own
    /// way with a bad frame, and is not to be handed one.
    pub on_error: Option<crate::decode::OnError>,
    /// TrueHD: what to do with a burst after access units that are missing;
    /// `None` for the default, which is to mute the object or the channel of
    /// the bed it is in. Not for an E-AC-3 decode either.
    pub on_burst: Option<crate::burst::OnBurst>,
    /// Write silence where the stream shows how much of it is missing
    /// (`--fill-missing`; `docs/truehd.md`, *Filling what is missing*).
    pub fill_missing: bool,
    /// Render the programme to a loudspeaker layout instead of writing it
    /// (`--render`); `None`, the default, writes the object output.
    pub render: Option<crate::render::RenderTo>,
    /// Follow a change and write what comes after it to a set of its own
    /// (`--on-layout-change split`; `Sets`): of TrueHD, a change of the
    /// configuration or of the channels of the presentation; of E-AC-3, one
    /// of the objects, whose parts of channels alone are in no set. `false`,
    /// the default, ends the output at the change. A render refuses it.
    pub split: bool,
    /// TrueHD: the threads the decode runs on, the calling one among them
    /// ([`crate::threads`]); `None`, the default, for that one alone. An
    /// E-AC-3 decode says that they change nothing.
    pub threads: Option<usize>,
}

impl Options {
    /// The options an object output is written with: the warp mode and, in
    /// a DAMF set, the trim configurations the stream declares where none
    /// were asked for (round 10, of every codec). An ADM BWF file has no
    /// place for the configurations, and a render is no DAMF set: it takes
    /// no `--trim-mode` and applies the stream's trims itself
    /// ([`Sink::note_payload`]). A render to a layout rendered as it is
    /// (7.1.4, binaural) uses no warp mode, and asks for none (round 11):
    /// the decode then neither reads ahead for the first whole payload nor
    /// counts the stream's mode, which the render would forget
    /// (`render::forget_unused`).
    pub(crate) fn with_stream_defaults(&self) -> Self {
        let mut o = self.clone();
        if o.render
            .as_ref()
            .is_none_or(crate::render::RenderTo::follows_warp)
        {
            o.warp.get_or_insert(Warp::Stream);
        }
        if !o.adm && o.render.is_none() {
            o.trim_mode.get_or_insert(TrimMode::Stream);
        }
        o
    }
}

impl Default for Options {
    /// What `decode --format damf` does when it is given no option.
    fn default() -> Self {
        Self {
            metadata_only: false,
            clip_gain: true,
            flat_quadrature: false,
            sparse_as_printed: false,
            steep_as_printed: false,
            core: oadec_eac3::Options::default(),
            aht_coupling_fill: oadec_eac3::frame::AhtCouplingFill::default(),
            joc: crate::eac3_objects::JocOverrides::default(),
            keep_duplicates: false,
            bed_conform: true,
            all_events: false,
            adm: false,
            dolby_origin_tag: false,
            loss_report: None,
            isf: IsfPolicy::Error,
            allow_non_profile_rate: false,
            fps: "24".to_string(),
            interpolation: Interpolation::Profile,
            warp: None,
            trim_mode: None,
            on_error: None,
            on_burst: None,
            fill_missing: false,
            render: None,
            split: false,
            threads: None,
        }
    }
}

pub(crate) fn check_metadata_options(opts: &Options) -> Result<()> {
    if opts.fill_missing
        && (opts.metadata_only || opts.on_error == Some(crate::decode::OnError::Stop))
    {
        return Err(crate::calls::refusal(crate::api::FILL_KEEPS_THE_TIME));
    }
    if opts.metadata_only {
        if opts.adm || opts.render.is_some() {
            return Err(crate::calls::refusal(
                "--metadata-only requires --format damf without --render",
            ));
        }
        if opts.loss_report.is_some() {
            return Err(crate::calls::refusal(
                "--metadata-only cannot be combined with --loss-report",
            ));
        }
        if opts.threads.is_some() || opts.on_error.is_some() || opts.on_burst.is_some() {
            return Err(crate::calls::refusal(
                "--metadata-only cannot be combined with --on-error, --on-burst or --threads",
            ));
        }
        let flags = [
            (!opts.clip_gain, "--no-clip-gain"),
            (opts.flat_quadrature, "--flat-quadrature"),
            (opts.steep_as_printed, "--steep-as-printed"),
            (!opts.core.dither, "--no-dither"),
            (!opts.core.tpnp, "--no-tpnp"),
            (opts.core.ecpl_full, "--ecpl-spec"),
            (opts.core.block_info, "core.block_info"),
            (
                opts.aht_coupling_fill != Default::default(),
                "--aht-coupling-fill",
            ),
            (opts.joc.lag.is_some(), "--joc-lag"),
            (opts.joc.low_band.is_some(), "--joc-low-band"),
            (opts.joc.phase.is_some(), "--joc-phase"),
            (opts.joc.low_fir.is_some(), "--joc-low-fir"),
        ];
        if let Some((_, flag)) = flags.into_iter().find(|(set, _)| *set) {
            return Err(crate::calls::refusal(format!(
                "--metadata-only cannot be combined with {flag}"
            )));
        }
    }
    Ok(())
}

/// The message of a refused ISF programme, with the way out.
fn isf_hint(count: usize, isf_type: &str) -> String {
    format!(
        "the programme carries {count} intermediate-spatial-format objects ({isf_type}), which DAMF and the Dolby Atmos master ADM profile cannot represent; pass --isf drop to write the beds and dynamic objects without them"
    )
}

/// Prints the loss ledger of an output on stderr, one line per class. Quiet
/// when nothing was lost.
pub(crate) fn print_losses(
    target: &str,
    losses: &LossLedger,
    err: &mut dyn Write,
) -> io::Result<()> {
    for line in losses.lines(target) {
        writeln!(err, "{line}")?;
    }
    Ok(())
}

/// Prints what the ADM profile guard found in the file, one line each, after
/// the loss lines. A finding is said; it changes neither the file nor the
/// exit code. Quiet when there is none, which is every file written today.
pub(crate) fn print_profile(sink: &SinkSummary, err: &mut dyn Write) -> io::Result<()> {
    for line in &sink.profile {
        writeln!(err, "{line}")?;
    }
    Ok(())
}

/// Gives the loss reports of a run their names once every one of them is
/// written: where one cannot be, the files that were there all stay. One that
/// cannot have its name does not keep the others from theirs. Where they were
/// not all `made`, none has its name. The error carries a line for each that
/// could not be removed.
pub(crate) fn finish_loss_reports(
    made: Result<()>,
    mut reports: Vec<(PathBuf, crate::output::NewFile)>,
) -> Result<()> {
    // the errors of a report name its file already
    let mut held = made;
    for (_, report) in &mut reports {
        held = held.and_then(|()| Ok(report.ready(None)?));
    }
    if held.is_ok() {
        for (_, report) in &mut reports {
            held = held.and(report.finish(None).map(|_| ()).map_err(Into::into));
        }
    }
    held.map_err(|e| {
        let left = reports.iter_mut().flat_map(|(_, r)| r.given_up());
        crate::output::carrying(e, left.collect())
    })
}

/// The loss ledger of an output as JSON when a path was given, in a file that
/// has yet to take its name ([`finish_loss_reports`]). `overrides` are the
/// measurement overrides the run was given (see
/// `eac3_objects::JocOverrides`); the report always carries the list, empty
/// when there were none. `policy` is written only when given
/// (`--joc-compat dolby`). `input` is what the output is a decode of, which
/// the report is not written over.
pub(crate) fn loss_report(
    target: &str,
    losses: &LossLedger,
    path: Option<&Path>,
    overrides: &[serde_json::Value],
    policy: Option<&serde_json::Value>,
    input: &crate::output::OutputGuard,
) -> Result<Option<(PathBuf, crate::output::NewFile)>> {
    if let Some(p) = path {
        let kinds: Vec<serde_json::Value> = losses
            .iter()
            .map(|(kind, count)| {
                json!({
                    "kind": kind.name(),
                    "class": kind.class().name(),
                    "count": count,
                    "examples": losses
                        .examples(kind)
                        .iter()
                        .map(|(element, sample)| json!({"element": element, "sample": sample}))
                        .collect::<Vec<_>>(),
                })
            })
            .collect();
        let ramps: serde_json::Map<String, serde_json::Value> = losses
            .ramp_sources()
            .iter()
            .map(|(ramp, n)| (ramp.to_string(), json!(n)))
            .collect();
        let mut doc = json!({
            "schema": oadec_spatial::loss::REPORT_SCHEMA,
            "target": target,
            "declared_loss": losses.declared_loss(),
            "losses": kinds,
            "ramp_sources": ramps,
            "overrides": overrides,
        });
        if let (Some(policy), Some(fields)) = (policy, doc.as_object_mut()) {
            fields.insert("policy".to_string(), policy.clone());
        }
        let mut text = serde_json::to_string_pretty(&doc)?;
        text.push('\n');
        let file = crate::output::NewFile::create(p, input.clone())
            .and_then(|mut file| file.write_all(text.as_bytes()).map(|()| file))
            .with_context(|| format!("writing {}", p.display()))?;
        return Ok(Some((p.to_path_buf(), file)));
    }
    Ok(None)
}

fn bed_channel(label: ChannelLabel) -> Result<BedChannel> {
    Ok(match label {
        ChannelLabel::L => BedChannel::L,
        ChannelLabel::R => BedChannel::R,
        ChannelLabel::C => BedChannel::C,
        ChannelLabel::LFE => BedChannel::LFE,
        ChannelLabel::Ls => BedChannel::Ls,
        ChannelLabel::Rs => BedChannel::Rs,
        ChannelLabel::Lb => BedChannel::Lb,
        ChannelLabel::Rb => BedChannel::Rb,
        ChannelLabel::Tfl => BedChannel::Tfl,
        ChannelLabel::Tfr => BedChannel::Tfr,
        ChannelLabel::Tsl => BedChannel::Tsl,
        ChannelLabel::Tsr => BedChannel::Tsr,
        ChannelLabel::Tbl => BedChannel::Tbl,
        ChannelLabel::Tbr => BedChannel::Tbr,
        ChannelLabel::Lw => BedChannel::Lw,
        ChannelLabel::Rw => BedChannel::Rw,
        ChannelLabel::LFE2 => BedChannel::LFE2,
        other => bail!("{other:?} is not a bed channel of the object presentation"),
    })
}

/// The program the extra channel meaning of a major sync declares: bed
/// channels, then the ISF objects of the declared format, then the dynamic
/// objects. The format is one of the three table 19 of the TrueHD description
/// gives `16ch_intermediate_spatial_format` (the other values are reserved,
/// those TS 103 420 table 11b gives four, eight and thirty objects
/// included), and the three add up to the channels of the presentation
/// (section 4.4).
fn program_from_extra(extra: &ExtraChannelMeaning) -> Result<Program> {
    let bed: Vec<BedChannel> = ChannelLabel::sixteen_channel(extra)
        .into_iter()
        .map(bed_channel)
        .collect::<Result<_>>()?;
    let (isf_index, isf_objects) = if extra.has_isf() {
        let index = extra.isf_index & 7;
        match sixteen_channel_isf(index) {
            Some(format) => (Some(index), format.channels()),
            None => bail!(
                "the 16-channel presentation declares the reserved 16ch_intermediate_spatial_format {index}{}",
                ISF_TYPES
                    .get(usize::from(index))
                    .map(|name| format!(
                        " (TS 103 420 names {name} by this index; the TrueHD description gives the major sync SR7.3.0.0, SR9.5.0.0 and SR7.5.3.0 only)"
                    ))
                    .unwrap_or_default()
            ),
        }
    } else {
        (None, 0)
    };
    let dynamic = usize::from(extra.dynamic_objects());
    let declared = usize::from(extra.channels());
    let programme = bed.len() + isf_objects + dynamic;
    if programme != declared {
        bail!(
            "the 16-channel presentation declares {declared} channels (16ch_channel_count) and its bed, ISF and dynamic objects come to {programme} ({} + {isf_objects} + {dynamic})",
            bed.len()
        );
    }
    Ok(Program {
        beds: if bed.is_empty() {
            Vec::new()
        } else {
            vec![bed]
        },
        isf_index,
        isf_objects,
        dynamic_objects: dynamic,
    })
}

/// The program the major sync declares for the object presentation.
pub(crate) fn program_from_major_sync(ms: &MajorSync) -> Result<Program> {
    let Some(extra) = &ms.channel_meaning.extra else {
        bail!("the stream has no 16-channel presentation (no extra channel meaning)");
    };
    program_from_extra(extra)
}

/// The two object containers behind one interface.
///
/// A sink dropped without `finish` -- an error, or a decode that stopped part
/// way -- finishes its files anyway, so that they declare the samples they
/// hold. An ADM file used to be left with a RIFF size and a `data` size of
/// zero, and the CAF audio of a DAMF set with the size of a file still being
/// streamed.
///
/// The audio of a DAMF or ADM output has a column for each element of the
/// programme it was opened with, and an event finds its element by id. An
/// event of an element the programme does not have (a TrueHD stream whose
/// metadata has more elements than its major sync) has no column: it is
/// counted and left out, as a render leaves it out, and the run says how
/// many.
pub(crate) struct Sink {
    writer: Option<Writer>,
    ids: BTreeSet<u32>,
    left_out: u64,
    left_out_ids: BTreeSet<u32>,
    rate: u32,
    input_bed_channels: usize,
    /// What the output is a decode of.
    input: crate::output::OutputGuard,
    /// Why the output is not the whole of it, where the decode knows.
    cut: Option<crate::output::Cut>,
}

enum Writer {
    Damf(DamfWriter),
    Adm(AdmWriter<EventSpool>),
    Render(Box<crate::render::RenderWriter>),
}

impl Drop for Sink {
    #[allow(
        clippy::print_stderr,
        reason = "a file left behind is said, and a drop has no caller to tell"
    )]
    fn drop(&mut self) {
        // the run is already failing: what was written is kept as partial, and
        // that is said here, where no one is left to hand it to
        for line in self.given_up() {
            eprintln!("{line}");
        }
    }
}

/// What a closed sink reports.
#[derive(Debug)]
pub(crate) struct SinkSummary {
    pub(crate) frames: u64,
    pub(crate) channels: usize,
    pub(crate) events: u64,
    files: Vec<PathBuf>,
    /// The files, closed and not yet under their names ([`deliver`]).
    closed: Option<Closed>,
    rate: u32,
    input_bed_channels: usize,
    /// What the summary line names the output by: its last file, or the
    /// pattern of a render's mono files, which is no file (the files a
    /// refused stream takes away are the writer's own, [`Sink::discard`]).
    pub(crate) shown: PathBuf,
    pub(crate) note: String,
    pub(crate) losses: LossLedger,
    /// What an ADM file has more of than the profile allows, as stderr says
    /// it; empty for DAMF and for every file the writer makes today.
    pub(crate) profile: Vec<String>,
    /// What a render has to say after the line of what it wrote; empty for
    /// the object outputs.
    pub(crate) said: Vec<String>,
    /// The measured direction each virtual loudspeaker of a binaural render
    /// took; empty for every other output.
    pub(crate) directions: Vec<oadec_render::binaural::Choice>,
    /// How far a render went over full scale.
    level: Option<crate::render::Level>,
    /// The dialogue level a render states and does not apply.
    dialogue_level: Option<i32>,
}

impl Sink {
    fn new(writer: Writer, program: &Program, rate: u32) -> Self {
        Self {
            writer: Some(writer),
            ids: program_elements(program)
                .iter()
                .filter_map(|e| e.id)
                .collect(),
            left_out: 0,
            left_out_ids: BTreeSet::new(),
            rate,
            input_bed_channels: program.beds.iter().map(Vec::len).sum(),
            input: crate::output::OutputGuard::default(),
            cut: None,
        }
    }

    pub(crate) fn create(
        dir: &Path,
        name: &str,
        program: &Program,
        rate: u32,
        opts: &Options,
        warp: Option<WarpMode>,
        trim: Option<Vec<TrimConfig>>,
    ) -> Result<Self> {
        if let Some(to) = &opts.render {
            let w = crate::render::RenderWriter::create(&dir.join(name), program, rate, to, warp)?;
            return Ok(Self::new(Writer::Render(Box::new(w)), program, rate));
        }
        if opts.adm {
            let mut options = AdmOptions {
                bed_conform: opts.bed_conform,
                isf: opts.isf,
                allow_non_profile_rate: opts.allow_non_profile_rate,
                interpolation: opts.interpolation,
                warp_mode: warp,
                ..AdmOptions::default()
            };
            if opts.dolby_origin_tag {
                options.creator = "Created using Dolby equipment".to_string();
            }
            let path = dir.join(format!("{name}.wav"));
            let events = EventSpool::beside(&path);
            match AdmWriter::create_with(&path, program, rate, &options, events) {
                Ok(w) => Ok(Self::new(Writer::Adm(w), program, rate)),
                Err(AdmError::IsfNotRepresentable { count, isf_type }) => {
                    bail!("{}", isf_hint(count, &isf_type))
                }
                Err(AdmError::NonProfileSampleRate(rate)) => bail!(
                    "the Dolby Atmos master ADM profile requires 48 000 Hz and this programme is {rate} Hz; pass --adm-allow-non-profile-rate to write it anyway, declared outside the profile (exit 4)"
                ),
                // a file that could not be made is a failed write
                // ([`is_failed_write`])
                Err(AdmError::Io(e)) => Err(e.into()),
                Err(e) => Err(e.into()),
            }
        } else {
            let options = DamfOptions {
                bed_conform: opts.bed_conform,
                isf: opts.isf,
                fps: opts.fps.clone(),
                warp_mode: warp,
                trim,
                ..DamfOptions::default()
            };
            let create = if opts.metadata_only {
                DamfWriter::create_metadata
            } else {
                DamfWriter::create
            };
            match create(dir, name, program, rate, &options) {
                Ok(w) => Ok(Self::new(Writer::Damf(w), program, rate)),
                Err(DamfError::IsfNotRepresentable { count, isf_type }) => {
                    bail!("{}", isf_hint(count, &isf_type))
                }
                Err(DamfError::Io(e)) => Err(e.into()),
                // and a file made before it that could not be taken back is
                // said before the error
                Err(DamfError::NotTakenBack { error, lines }) => {
                    Err(crate::output::carrying(error.into(), lines))
                }
                Err(e) => Err(e.into()),
            }
        }
    }

    fn writer(&mut self) -> &mut Writer {
        self.writer
            .as_mut()
            .expect("a sink is open until it is finished")
    }

    /// Whether the sink is a render, which takes the payloads
    /// ([`Sink::note_payload`]).
    pub(crate) fn is_render(&self) -> bool {
        matches!(self.writer, Some(Writer::Render(_)))
    }

    /// Tells a render the trims of a payload the timeline has taken, from
    /// `at`, its first sample. The object outputs carry the trim element
    /// through the timeline and take nothing here.
    pub(crate) fn note_payload(&mut self, oamd: &Oamd, at: crate::render::PayloadTime) {
        if let Writer::Render(w) = self.writer() {
            w.note_payload(oamd, at);
        }
    }

    /// Tells a render the dialogue level its presentation states, as the
    /// stream codes it.
    pub(crate) fn dialogue_level(&mut self, code: u8) {
        if let Writer::Render(w) = self.writer() {
            w.dialogue_level(code);
        }
    }

    /// Adds `channels` behind the elements of a render: the rows of a part
    /// without objects have them.
    pub(crate) fn add_channels(&mut self, channels: &[BedChannel]) -> io::Result<()> {
        match self.writer() {
            Writer::Render(w) => w.add_channels(channels),
            Writer::Damf(_) | Writer::Adm(_) => Ok(()),
        }
    }

    /// Tells a render that its objects are those of another programme from
    /// sample `from` on. The object outputs end before one.
    pub(crate) fn begin_anew(&mut self, from: u64) {
        if let Writer::Render(w) = self.writer() {
            w.begin_anew(from);
        }
    }

    #[cfg(test)]
    pub(crate) fn push_event(&mut self, event: &Event) -> io::Result<()> {
        self.push_event_at(event, None)
    }

    pub(crate) fn push_event_at(
        &mut self,
        event: &Event,
        truehd: Option<crate::render::TrueHdEventTime>,
    ) -> io::Result<()> {
        // a render counts the events it has no element for itself
        if !matches!(self.writer, Some(Writer::Render(_))) && !self.ids.contains(&event.id) {
            self.left_out += 1;
            self.left_out_ids.insert(event.id);
            return Ok(());
        }
        match self.writer() {
            Writer::Damf(w) => w.push_event(event),
            Writer::Adm(w) => {
                w.push_event(event);
                // an event that is not kept fails the run here, not at its end
                w.events_error().map_or(Ok(()), |e| {
                    let said = format!("writing {}: {e}", w.path().display());
                    Err(io::Error::new(e.kind(), said))
                })
            }
            Writer::Render(w) => w.push_event(event, truehd),
        }
    }

    pub(crate) fn write_frames<'a>(
        &mut self,
        rows: impl Iterator<Item = &'a [i32]>,
        elements: usize,
    ) -> io::Result<()> {
        match self.writer() {
            Writer::Damf(w) => w.write_frames(rows, elements),
            Writer::Adm(w) => w.write_frames(rows, elements),
            Writer::Render(w) => w.write_frames(rows, elements),
        }
    }

    /// The input the sink is a decode of: an output of one that ends inside a
    /// unit is partial.
    fn of_input(&mut self, input: &crate::output::OutputGuard) {
        self.input = input.clone();
        if let Some(Writer::Render(w)) = &mut self.writer {
            w.of_input(input);
        }
    }

    /// The decode ends before the stream does, and `why`: the output is
    /// partial.
    pub(crate) fn ends_early(&mut self, why: crate::output::Cut) {
        self.cut.get_or_insert(why);
        if let Some(Writer::Render(w)) = &mut self.writer {
            w.ends_early(why);
        }
    }

    /// Closes the files of the sink and takes them away: a stream refused
    /// after the output opened leaves nothing written, and neither does a
    /// write that failed (docs/output.md). Returns a line for each file
    /// that could not be removed, for the error it goes with
    /// ([`crate::output::carrying`]).
    pub(crate) fn discard(mut self) -> Vec<String> {
        match self.writer.take() {
            Some(Writer::Damf(w)) => w.discard(),
            Some(Writer::Adm(w)) => w.discard(),
            Some(Writer::Render(w)) => w.discard(),
            None => Vec::new(),
        }
    }

    /// Gives the output up, as a decode that cannot go on does: what holds
    /// samples is kept as partial. Returns the lines that say so, and those
    /// of files that could not be removed.
    pub(crate) fn given_up(&mut self) -> Vec<String> {
        let input = std::mem::take(&mut self.input);
        match self.writer.take() {
            Some(Writer::Render(w)) => w.given_up(),
            Some(w) => match Self::close(w, 0, None) {
                Ok(mut summary) => {
                    summary.rate = self.rate;
                    let why = self.cut.unwrap_or(crate::output::Cut::Decode);
                    give_up(&mut [&mut summary], why, &input)
                }
                Err(e) => crate::output::not_taken_back(&e),
            },
            None => Vec::new(),
        }
    }

    /// Closes the files and gives them their names ([`deliver`]).
    #[cfg(test)]
    pub(crate) fn finish(self, events: u64) -> Result<SinkSummary> {
        self.finish_of(events, None)
    }

    /// [`Sink::finish`] of an output without audio, which stands for `frames`.
    #[cfg(test)]
    pub(crate) fn finish_metadata(self, events: u64, frames: u64) -> Result<SinkSummary> {
        self.finish_of(events, Some(frames))
    }

    #[cfg(test)]
    fn finish_of(mut self, events: u64, frames: Option<u64>) -> Result<SinkSummary> {
        let (input, cut) = (std::mem::take(&mut self.input), self.cut);
        let mut summary = self.seal(events, frames)?;
        deliver(&mut [&mut summary], cut, &input)?;
        Ok(summary)
    }

    /// Closes the files, which are whole then and not yet under their names;
    /// those of a render, which has no set after it, are. Files that cannot be
    /// closed are taken back.
    fn seal(mut self, events: u64, frames: Option<u64>) -> Result<SinkSummary> {
        let mut w = self.writer.take().expect("a sink is finished once");
        // A set without audio does not see its end: told it, it drops and
        // counts the events the set with audio does.
        if let (Writer::Damf(w), Some(frames)) = (&mut w, frames) {
            w.ends_at(frames);
        }
        let left_out = (self.left_out > 0).then(|| {
            let ids: Vec<String> = self.left_out_ids.iter().map(u32::to_string).collect();
            (
                self.left_out,
                format!(
                    "warning: {} events of elements the programme of the audio does not have (id {}) \
                     were left out: no column of the audio is theirs",
                    self.left_out,
                    ids.join(", ")
                ),
            )
        });
        let mut summary = Self::close(w, events, left_out)?;
        summary.rate = self.rate;
        summary.input_bed_channels = self.input_bed_channels;
        summary.frames = frames.unwrap_or(summary.frames);
        Ok(summary)
    }

    /// `left_out`: how many events of elements the audio has no column of
    /// were left out, and the line that says so.
    fn close(w: Writer, events: u64, left_out: Option<(u64, String)>) -> Result<SinkSummary> {
        let (skipped, said) = left_out.map_or((0, Vec::new()), |(n, line)| (n, vec![line]));
        match w {
            Writer::Damf(w) => {
                let files = w.written_paths().to_vec();
                let (s, closed) = w.seal().map_err(|e| match e {
                    DamfError::NotTakenBack { error, lines } => {
                        crate::output::carrying(error.into(), lines)
                    }
                    e => e.into(),
                })?;
                Ok(SinkSummary {
                    shown: files.last().cloned().unwrap_or_default(),
                    files,
                    closed: Some(closed),
                    rate: 0,
                    input_bed_channels: 0,
                    frames: s.frames,
                    channels: s.channels,
                    events: s.events,
                    note: String::new(),
                    losses: s.losses,
                    profile: Vec::new(),
                    said,
                    directions: Vec::new(),
                    level: None,
                    dialogue_level: None,
                })
            }
            Writer::Adm(w) => {
                let path = w.path().to_path_buf();
                let (s, closed) = w.seal().map_err(|e| match e {
                    AdmError::NotTakenBack { error, lines } => {
                        crate::output::carrying(error.into(), lines)
                    }
                    e => e.into(),
                })?;
                Ok(SinkSummary {
                    files: vec![path.clone()],
                    closed: Some(closed),
                    rate: 0,
                    input_bed_channels: 0,
                    frames: s.frames,
                    channels: s.channels,
                    events: events - skipped,
                    shown: path,
                    note: format!(
                        ", {} object blocks, {} bytes{}",
                        s.blocks,
                        s.bytes,
                        if s.rf64 { ", RF64" } else { "" }
                    ),
                    losses: s.losses,
                    profile: s.profile,
                    said,
                    directions: Vec::new(),
                    level: None,
                    dialogue_level: None,
                })
            }
            Writer::Render(w) => {
                let s = (*w).finish()?;
                let shown = s.path;
                Ok(SinkSummary {
                    files: s.paths,
                    closed: None,
                    rate: 0,
                    input_bed_channels: 0,
                    frames: s.frames,
                    channels: s.channels,
                    events: s.events,
                    shown,
                    note: format!(
                        "{}{}",
                        s.files
                            .map_or_else(String::new, |n| format!(" ({n} mono files)")),
                        if s.rf64 { ", RF64" } else { "" }
                    ),
                    losses: s.losses,
                    profile: Vec::new(),
                    said: s.said,
                    directions: s.directions,
                    level: s.level,
                    dialogue_level: s.dialogue_level,
                })
            }
        }
    }
}

/// Gives the files of the `sets` of one object output, closed, the names asked
/// for, all together, or keeps every set beside them where the output is `cut`
/// or its input ends inside a unit, as the files of a decode to samples are
/// ([`crate::output::PcmFile::finish_together`]). Each set then says where its
/// files are. A render has its names already.
///
/// # Errors
/// When a name cannot be had: the sets are kept beside their names, and the
/// error says where.
pub(crate) fn deliver(
    sets: &mut [&mut SinkSummary],
    cut: Option<crate::output::Cut>,
    input: &crate::output::OutputGuard,
) -> Result<()> {
    let closed: Vec<Closed> = sets.iter_mut().filter_map(|s| s.closed.take()).collect();
    if closed.is_empty() {
        return Ok(());
    }
    let cut = input.cut(cut, &closed);
    if cut.is_some() && sets.iter().all(|set| set.frames == 0) {
        // nothing of the decode is in them
        sets[0]
            .said
            .extend(closed.into_iter().flat_map(Closed::discard));
        for set in sets {
            set.files.clear();
        }
        return Ok(());
    }
    // what is written in place, as a data stream is, has no other name to take
    let why = cut.or_else(|| input.input_is_cut().then_some(crate::output::Cut::Input));
    let settled = input.settle(closed, cut);
    let mut delivered = settled.delivered.into_iter();
    for set in sets.iter_mut() {
        let files: Vec<_> = delivered.by_ref().take(set.files.len()).collect();
        // what is left of a run that fails is in its report too
        input.record().written(
            None,
            WrittenOutput {
                files: files.iter().map(Into::into).collect(),
                samples: set.frames,
                rate: set.rate,
                cut: why.map(Reason::Cut),
            },
        );
        set.said.extend(crate::output::partial_said(&files));
        set.files = files.into_iter().map(|file| file.path).collect();
        set.shown = set.files.last().cloned().unwrap_or_default();
    }
    if let Some(e) = settled.error {
        return Err(crate::output::carrying(e.into(), settled.lines));
    }
    sets[0].said.extend(settled.lines);
    Ok(())
}

/// [`deliver`] of an output that is given up for `why`, with the lines that
/// say what became of it.
fn give_up(
    sets: &mut [&mut SinkSummary],
    why: crate::output::Cut,
    input: &crate::output::OutputGuard,
) -> Vec<String> {
    for set in sets.iter_mut() {
        set.said.clear();
    }
    match deliver(sets, Some(why), input) {
        Ok(()) => sets.iter_mut().flat_map(|set| set.said.drain(..)).collect(),
        Err(e) => crate::output::not_taken_back(&e),
    }
}

/// What a decode of the object presentation of a TrueHD stream wrote, with
/// the checks of `verify` that ran beside it still to be heard.
#[derive(Debug)]
pub struct Written {
    opts: Options,
    input: crate::output::OutputGuard,
    stopped: Option<ConfigStop>,
    emitted: u64,
    session: crate::decode::Summary,
    elapsed: f64,
    sink: SinkSummary,
    payloads: u64,
    restatements: u64,
    out_of_order: u64,
    units_with_payloads: u64,
    payload_errors: u64,
    first_payload_error: Option<String>,
    losses: LossLedger,
    pass: input::PassSummary,
    check: Result<crate::verify::TimingVerdict>,
    segment_checksum_faults: u64,
    /// Those of an output without audio, which no other pass checks.
    invalid_branches: u64,
    /// Under `--on-layout-change split`, the sets before the last, whose
    /// summary is `sink` and whose losses are `losses`; and where each
    /// ended.
    earlier: Vec<SetDone>,
    splits: Vec<Split>,
    /// The track of a Matroska file the stream was read from.
    pub(crate) track: Option<crate::source::MkvTrack>,
}

/// The checks of `verify` beside an object decode of a TrueHD stream: on a
/// thread of their own over a stream that can be read again, or done in the
/// one pass over a stream read once.
#[derive(Debug)]
enum Checked {
    Thread(crate::verify::StreamChecking),
    Done(Box<Result<crate::verify::TimingVerdict>>),
    Metadata,
}

impl Checked {
    fn verdict(self) -> Result<crate::verify::TimingVerdict> {
        match self {
            Self::Thread(check) => {
                let check = crate::verify::join_delivery_check(check)?;
                Ok((check.verdict, check.timing_warnings))
            }
            Self::Done(verdict) => *verdict,
            Self::Metadata => Ok((
                crate::verify::StreamCheck {
                    clean: true,
                    first_problem: None,
                },
                crate::verify::TimingWarnings::default(),
            )),
        }
    }
}

/// How much of a stream read once, as it arrives, the object output of a
/// TrueHD stream holds back while the pass ahead reads it ([`AheadPass`]),
/// which over a file reads in a pass of its own ([`read_ahead`]) before the
/// output opens. The first payload is in the first second; the first whole
/// one, wanted under `--warp-mode stream` or `--trim-mode stream` (the
/// default since round 10), is looked for to here, and a stream whose first
/// whole payload comes later is written as one without (a note says so).
/// What is counted against it is the memory the units held take: their
/// bytes, and [`UNIT_COST`] for each.
const HOLD_BYTES: usize = 64 << 20;

/// What a unit held costs besides its bytes: its [`oadec_truehd::Unit`] in
/// the vector that holds them, twice, since the vector grows by doubling
/// and can have as much again to spare, and the 16 bytes the allocator
/// keeps for the block its bytes are in. Counted with the bytes, it keeps a
/// hold of units of a few bytes each within [`HOLD_BYTES`], which the bytes
/// alone let grow to many times that.
const UNIT_COST: usize = 2 * std::mem::size_of::<oadec_truehd::Unit>() + 16;

/// What [`Hold::take`] says of the unit it was given.
enum Held {
    /// The pass ahead reads on: the unit is held.
    Waiting,
    /// The pass ahead is over: what it gives a file of the same bytes,
    /// unless `capped`.
    Over(Box<Ahead>),
}

/// The units of a TrueHD stream read once, held while the pass ahead reads
/// them ([`AheadPass`]), and then given to the decode, which reads them
/// after it: a stream read once is not read again.
struct Hold {
    units: Vec<oadec_truehd::Unit>,
    /// The bytes of the units held.
    bytes: usize,
    pass: AheadPass,
    /// How much memory of units it holds before it gives up: their bytes,
    /// and [`UNIT_COST`] a unit.
    cap: usize,
}

impl Hold {
    fn new(pass: AheadPass, cap: usize) -> Self {
        Self {
            units: Vec::new(),
            bytes: 0,
            pass,
            cap,
        }
    }

    fn take(&mut self, unit: &oadec_truehd::Unit) -> Held {
        self.units.push(unit.clone());
        self.bytes += unit.bytes.len();
        if !self.pass.take(unit) {
            return Held::Over(Box::new(std::mem::take(&mut self.pass.ahead)));
        }
        if self.bytes + self.units.len() * UNIT_COST > self.cap {
            let mut ahead = std::mem::take(&mut self.pass.ahead);
            ahead.capped = true;
            return Held::Over(Box::new(ahead));
        }
        Held::Waiting
    }
}

/// What the object path wrote, as the summary names it.
pub(crate) fn output_name(opts: &Options) -> String {
    match &opts.render {
        Some(to) => format!("render {}", to.name()),
        None if opts.adm => "ADM BWF".to_string(),
        None if opts.metadata_only => "DAMF metadata".to_string(),
        None => "DAMF".to_string(),
    }
}

/// What the loss lines and the loss report call the output.
pub(crate) const fn target(opts: &Options) -> &'static str {
    if opts.render.is_some() {
        "render"
    } else if opts.adm {
        "adm"
    } else {
        "damf"
    }
}

/// Prints what a render has to say, after the line of what was written.
pub(crate) fn print_said(sink: &SinkSummary, err: &mut dyn Write) -> io::Result<()> {
    for line in &sink.said {
        writeln!(err, "{line}")?;
    }
    Ok(())
}

impl Written {
    /// Machine-readable details of the output, before the integrity verdict.
    #[must_use]
    pub fn output_report(&self) -> serde_json::Value {
        let mut report = output_report(&self.opts, self.sets(), &self.all_losses());
        report["units"] = serde_json::json!(self.pass.stats.units);
        report["bytes"] = serde_json::json!(self.pass.file_bytes);
        report["format"] = serde_json::json!("TrueHD");
        if let Some(to) = &self.opts.render {
            report["object_output"]["render_timing"] = serde_json::json!(to.timing.name());
        }
        if let Ok((_, warnings)) = &self.check {
            let warnings: Vec<_> = warnings.entries().map(|(rule, count)| {
                serde_json::json!({"rule": rule, "severity": "warning", "count": count})
            }).collect();
            if !warnings.is_empty() {
                report["timing_warnings"] = serde_json::json!(warnings);
            }
        }
        report
    }

    fn target(&self) -> &'static str {
        target(&self.opts)
    }

    /// Says on stderr what was decoded and written, and what the output
    /// could not carry.
    pub fn print_summary(&self, err: &mut dyn Write) -> io::Result<()> {
        if let Ok((_, warnings)) = &self.check {
            crate::decode::print_timing_warnings(*warnings, err)?;
        }
        if let Some(stop) = &self.stopped {
            // under split the sets before the one stopped were written too
            let written = if self.opts.split {
                self.sets().map(|s| s.frames).sum()
            } else {
                self.emitted
            };
            stop.print(written, err)?;
        }
        if !self.opts.metadata_only {
            print_summary(&self.session, self.elapsed, err)?;
        }
        let rate = f64::from(self.session.sampling_frequency.max(1));
        for (k, sink) in self.sets().enumerate() {
            writeln!(
                err,
                "{}: {} frames x {} channels ({}) in {}{}",
                output_name(&self.opts),
                sink.frames,
                sink.channels,
                format_duration(sink.frames as f64 / rate),
                sink.shown.display(),
                sink.note
            )?;
            print_said(sink, err)?;
            if let Some(split) = self.splits.get(k) {
                writeln!(
                    err,
                    "split at access unit {} (byte {}): {}",
                    split.unit,
                    split.byte,
                    if split.gone {
                        "the presentation is not in the configuration from there; the next set begins where a change brings it back"
                    } else {
                        "the configuration or the channels of the presentation change, and the next set begins there"
                    }
                )?;
            }
        }
        note_non_profile(&self.opts, err)?;
        writeln!(
            err,
            "metadata: {} payloads in {} access units, {} events ({} restating payloads, {} out-of-order events), {} payload errors",
            self.payloads,
            self.units_with_payloads,
            self.sets().map(|s| s.events).sum::<u64>(),
            self.restatements,
            self.out_of_order,
            self.payload_errors
        )?;
        if let Some(e) = &self.first_payload_error {
            writeln!(err, "first payload error: {e}")?;
        }
        if let Some(s) = &self.session.stats
            && s.valid_branches + s.invalid_branches + s.duplicates > 0
        {
            writeln!(
                err,
                "timing: {} input timing jumps, {} seamless branches, {} restarts, {} duplicates dropped",
                s.input_jumps, s.valid_branches, s.invalid_branches, s.duplicates
            )?;
        }
        print_losses(self.target(), &self.all_losses(), err)?;
        for sink in self.sets() {
            print_profile(sink, err)?;
        }
        Ok(())
    }

    /// What each set wrote, in order: one, or more under
    /// `--on-layout-change split`.
    fn sets(&self) -> impl Iterator<Item = &SinkSummary> {
        self.earlier.iter().map(|s| &s.summary).chain([&self.sink])
    }

    /// What every set lost.
    fn all_losses(&self) -> LossLedger {
        let mut all = self.losses.clone();
        for s in &self.earlier {
            all.merge(&s.losses);
        }
        all
    }

    /// Writes the loss ledger as JSON where the options ask for it: of each
    /// set, under `--on-layout-change split`, to a file named as the set is
    /// (`losses.json`, `losses.002.json`), its samples counted from the start
    /// of the set.
    ///
    /// # Errors
    /// When the file cannot be written.
    pub fn write_loss_report(&self) -> Result<()> {
        let ledgers = self.earlier.iter().map(|s| &s.losses).chain([&self.losses]);
        let mut reports = Vec::new();
        let made = ledgers.enumerate().try_for_each(|(k, losses)| {
            let path = self.opts.loss_report.as_deref().map(|p| set_path(p, k + 1));
            reports.extend(loss_report(
                self.target(),
                losses,
                path.as_deref(),
                &[],
                None,
                &self.input,
            )?);
            Ok(())
        });
        finish_loss_reports(made, reports)
    }

    /// Waits for the checks of `verify` and gives everything that was found
    /// wrong or lost, by them and by the decode.
    ///
    /// # Errors
    /// When the checks could not read the stream.
    pub fn findings(self) -> Result<crate::integrity::Findings> {
        let losses = self.all_losses();
        let (stream, _) = self.check?;
        let mut f =
            crate::decode::truehd_findings(&self.pass, self.session.stats.as_ref(), &stream);
        f.note(self.payload_errors, "metadata payload errors");
        f.note(
            self.segment_checksum_faults,
            "segment parity or CRC failures",
        );
        f.note(self.invalid_branches, "invalid seamless branches");
        crate::decode::note_concealment(&self.session.concealment, &mut f);
        if let Some(stop) = &self.stopped {
            stop.note(&mut f);
        }
        f.first_problem(self.first_payload_error.as_deref());
        f.note_losses(&losses);
        Ok(f)
    }
}

pub(crate) fn output_report<'a>(
    opts: &Options,
    sets: impl Iterator<Item = &'a SinkSummary>,
    losses: &LossLedger,
) -> serde_json::Value {
    use serde_json::{Map, Value, json};

    let mut parts = Vec::new();
    let mut samples = 0;
    let mut metadata_events = 0;
    let mut channels = Vec::new();
    let mut rates = Vec::new();
    let mut written_sets = Vec::new();
    let mut duration_seconds = 0.0;
    let mut bed_channels = Vec::new();
    let mut directions: Vec<oadec_render::binaural::Choice> = Vec::new();
    let mut level = None;
    let mut dialogue_level = None;
    let mut adm_outside_profile = opts.interpolation == Interpolation::Real;
    for sink in sets {
        channels.push(sink.channels);
        rates.push(sink.rate);
        samples += sink.frames;
        metadata_events += sink.events;
        parts.extend(sink.files.iter().map(|path| path.to_string_lossy()));
        duration_seconds += sink.frames as f64 / f64::from(sink.rate.max(1));
        bed_channels.push(sink.input_bed_channels);
        directions.extend(&sink.directions);
        level = level.or(sink.level);
        dialogue_level = dialogue_level.or(sink.dialogue_level);
        written_sets.push(json!({
            "parts": sink.files.iter().map(|path| path.to_string_lossy()).collect::<Vec<_>>(),
            "samples": sink.frames,
            "channels": sink.channels,
            "rate": sink.rate,
        }));
        adm_outside_profile |=
            sink.rate != oadec_spatial::adm::PROFILE_SAMPLE_RATE || !sink.profile.is_empty();
    }
    let losses: Map<String, Value> = losses
        .iter()
        .map(|(kind, count)| (kind.name().to_owned(), json!(count)))
        .collect();
    let mut report = json!({
        "schema": 1,
        "output": {
            "format": opts.render.as_ref().map_or_else(|| target(opts), |to| to.form.container.name()),
            "channels": channels.first().filter(|&value| channels.iter().all(|n| n == value)),
            "rate": rates.first().filter(|&value| rates.iter().all(|n| n == value)),
        },
        "samples": samples,
        "parts": parts,
        "events": [],
        "object_output": {
            "target": target(opts),
            "render_layout": opts.render.as_ref().map(crate::render::RenderTo::name),
            // of a TrueHD render what was asked for; JOC has the one
            "render_timing": opts.render.as_ref().map(|_| RenderTiming::Stream.name()),
            "audio_written": !opts.metadata_only,
            "bed_conform": (opts.render.is_none()).then_some(opts.bed_conform),
            "adm_profile": opts.adm.then_some(if adm_outside_profile {
                "outside_profile"
            } else {
                "dolby_atmos"
            }),
            "duration_seconds": duration_seconds,
            "input_bed_channels": bed_channels,
            "sets": written_sets,
            "metadata_events": metadata_events,
            "losses": losses,
        },
    });
    match level {
        Some(Level::Clipped(c)) => report["clipped"] = c.to_json(),
        Some(Level::AboveFullScale(c)) => report["above_full_scale"] = c.to_json(),
        None => {}
    }
    if let Some(db) = dialogue_level {
        report["object_output"]["dialogue_level"] = json!({"db": db, "applied": false});
    }
    if !directions.is_empty() {
        report["hrir_directions"] = crate::render::directions_report(&directions);
    }
    report
}

/// The name of set `k`, counted from 1, of a file named `path`: the name
/// itself for the first set, and for the others the set's number in three
/// digits before the extension, or after the name where it has none, as the
/// parts of a decode to samples are named.
pub(crate) fn set_path(path: &Path, k: usize) -> PathBuf {
    if k <= 1 {
        return path.to_path_buf();
    }
    match (path.file_stem(), path.extension()) {
        (Some(stem), Some(ext)) => {
            let mut file = stem.to_os_string();
            file.push(format!(".{k:03}."));
            file.push(ext);
            path.with_file_name(file)
        }
        _ => {
            let mut file = path.as_os_str().to_os_string();
            file.push(format!(".{k:03}"));
            PathBuf::from(file)
        }
    }
}

/// What a render is told when `--on-layout-change split` is asked of it.
pub const SPLIT_IS_OBJECTS: &str = "--on-layout-change split writes a DAMF set or an ADM BWF file \
     for each configuration of a TrueHD stream or each part of an E-AC-3 programme that has \
     objects; a render takes no --on-layout-change";

/// One set of an object output, closed: what its sink and its timeline
/// came to.
#[derive(Debug)]
pub(crate) struct SetDone {
    pub(crate) summary: SinkSummary,
    pub(crate) losses: LossLedger,
    pub(crate) payloads: u64,
    pub(crate) restatements: u64,
    pub(crate) out_of_order: u64,
}

/// Where a set ended under `--on-layout-change split`, and why.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Split {
    unit: u64,
    byte: u64,
    /// The presentation is not in the configuration from there: the next
    /// set begins where a change brings it back, if one does.
    gone: bool,
}

/// What the sets of an object output are made with.
struct SetPlace<'a> {
    dir: &'a Path,
    name: &'a str,
    rate: u32,
    opts: &'a Options,
    input: &'a crate::output::OutputGuard,
    asked_warp: Option<Warp>,
    asked_trim: Option<TrimMode>,
    /// The dialogue level the presentation states, as the stream codes it.
    dialogue_level: Option<u8>,
}

/// The sets of an object output. Without `--on-layout-change split` there
/// is one; with it (round 11), each change of the configuration or of the
/// channels of the presentation that the decode follows ends the set being
/// written and begins the next, named as the parts of a decode to samples
/// are: `OUT.atmos`, `OUT.002.atmos`, `OUT.003.atmos` (`OUT.wav`,
/// `OUT.002.wav` for ADM). A change that takes the presentation away ends
/// the set, and the change that brings it back begins the next.
#[derive(Debug, Default)]
pub(crate) struct Sets {
    /// What the set closed next stands for, where it has no audio.
    pub(crate) metadata_frames: Option<u64>,
    all_events: bool,
    /// The sets closed, in order. Their files take their names when the output
    /// ends: until then a refusal takes them away, and a failed write takes
    /// them back.
    pub(crate) done: Vec<SetDone>,
    /// The sets opened.
    pub(crate) opened: usize,
    /// A change took the presentation away after the last set, and none has
    /// brought it back.
    between: bool,
    splits: Vec<Split>,
    /// The writing of a set failed: making its files, a write to them, or
    /// their closing. Every set goes, the ones closed before too
    /// (docs/output.md, *When writing fails*).
    pub(crate) failed: bool,
}

impl Sets {
    pub(crate) fn new(all_events: bool) -> Self {
        Self {
            all_events,
            ..Self::default()
        }
    }

    /// The name of the set opened last, the output's for the first.
    pub(crate) fn name(&self, base: &str) -> String {
        if self.opened <= 1 {
            base.to_string()
        } else {
            format!("{base}.{:03}", self.opened)
        }
    }

    /// Closes the set `w` writes at access unit `unit` (`byte`), which is
    /// not in it, and starts `timeline` again for the next. Whether the
    /// presentation is gone from there is known once the next set fails to
    /// open ([`Split::gone`]).
    pub(crate) fn close(
        &mut self,
        w: Behind,
        unit: u64,
        byte: u64,
        timeline: &mut Timeline,
        remarks: &mut dyn Write,
    ) -> Result<()> {
        // what the writer failed with comes first (`Behind::join`)
        let joined = w.join(remarks).inspect_err(|_| self.failed = true)?;
        let sink = match joined {
            Joined::Sink(sink) => sink,
            Joined::Discarded(lines) => {
                // a writer that failed took its files away, and its error
                // was handed out already, which ends the decode before a
                // set closes
                self.failed = true;
                return Err(crate::output::carrying(
                    anyhow::anyhow!("the writer of an object set failed"),
                    lines,
                ));
            }
        };
        // a set whose closing fails is taken back by it, and the sets
        // before it with it
        let done = self
            .finish(sink, timeline)
            .inspect_err(|_| self.failed = true)?;
        self.done.push(done);
        self.splits.push(Split {
            unit,
            byte,
            gone: false,
        });
        Ok(())
    }

    /// Closes the files of `sink` with what `timeline` holds, and starts the
    /// timeline again.
    pub(crate) fn finish(&self, sink: Sink, timeline: &mut Timeline) -> Result<SetDone> {
        let t = std::mem::replace(timeline, Timeline::new(self.all_events));
        let summary = sink.seal(t.events, self.metadata_frames)?;
        let mut losses = t.losses.clone();
        losses.merge(&summary.losses);
        Ok(SetDone {
            summary,
            losses,
            payloads: t.payloads,
            restatements: t.restatements,
            out_of_order: t.out_of_order,
        })
    }

    /// Takes away the files of the sets closed, and gives a line for each that
    /// cannot be removed, for the error the run ends on.
    pub(crate) fn discard(&mut self) -> Vec<String> {
        self.done
            .iter_mut()
            .filter_map(|set| set.summary.closed.take())
            .flat_map(Closed::discard)
            .collect()
    }

    /// Ends the output of a decode that could not go on, whose last set
    /// `sink` writes: every set is kept as partial, or, where the writing of
    /// one failed ([`Sets::failed`]), taken back. Returns the lines that say
    /// so, for the error the run ends on.
    pub(crate) fn given_up(
        &mut self,
        sink: Option<Sink>,
        timeline: &mut Timeline,
        input: &crate::output::OutputGuard,
    ) -> Vec<String> {
        let mut lines = Vec::new();
        if let Some(sink) = sink.filter(|_| !self.failed) {
            match self.finish(sink, timeline) {
                Ok(done) => self.done.push(done),
                Err(e) => {
                    self.failed = true;
                    lines = crate::output::not_taken_back(&e);
                }
            }
        }
        if self.failed {
            lines.extend(self.discard());
        } else if !self.done.is_empty() {
            let mut sets: Vec<_> = self.done.iter_mut().map(|set| &mut set.summary).collect();
            lines.extend(give_up(&mut sets, crate::output::Cut::Decode, input));
        }
        lines
    }
}

/// Whether `e` is a failed write: what the system refused, making a file,
/// writing to it or closing it. Refusals of the stream and of the options
/// are not.
pub(crate) fn is_failed_write(e: &anyhow::Error) -> bool {
    crate::output::causes(e).any(|c| c.is::<io::Error>())
}

/// Opens the next set of an object output for `program` at a unit whose
/// pass ahead read `given` (`None`: the first set over a file, which has it
/// read in a pass of its own), and says what it has to on `remarks`; what a
/// set after the first says is prefixed with its name.
#[allow(clippy::too_many_arguments)]
fn open_set(
    sets: &mut Sets,
    place: &SetPlace<'_>,
    program: &Program,
    given: Option<Box<Ahead>>,
    source: &Source,
    timeline: &mut Timeline,
    remarks: &mut dyn Write,
) -> Result<Behind> {
    let opts = place.opts;
    let looked = wants_whole(opts);
    // boxed: a payload is large, and the frames it would be copied
    // through are on the stack of the decode
    let ahead = match given {
        Some(ahead) => ahead,
        None => Box::new(read_ahead(source, opts, looked)),
    };
    sets.opened += 1;
    sets.between = false;
    let later = sets.opened > 1;
    let set_name = sets.name(place.name);
    // The events go to the audio of the major sync's programme: the
    // stream is refused, before anything is written, where the first
    // payload moves an element to another column. One the pass does
    // not reach is judged below, where it comes. A refused stream
    // says nothing of what the output would have declared.
    if let Some(o) = ahead.first.as_ref() {
        same_columns(program, &Program::from_oamd(o), opts.render.is_some())?;
    }
    check_object_files(place.input, &place.dir.join(&set_name), opts)?;
    let loss_report = opts
        .loss_report
        .as_deref()
        .map(|p| set_path(p, sets.opened));
    check_loss_report(place.input, loss_report.as_deref())?;
    let mut said = Vec::new();
    {
        let out: &mut dyn Write = if later { &mut said } else { &mut *remarks };
        if ahead.capped {
            if later {
                writeln!(
                    out,
                    "note: no whole Object Audio Metadata payload in the first {} MiB of the set",
                    HOLD_BYTES >> 20
                )?;
            } else {
                writeln!(
                    out,
                    "note: no whole Object Audio Metadata payload in the first {} MiB of a stream read as it arrives",
                    HOLD_BYTES >> 20
                )?;
            }
        }
        // a set that opens at a change the decode alone found has had no
        // pass ahead read it: it says that, and not that no payload fits
        let why = no_whole_payload(&ahead);
        if place.asked_warp == Some(Warp::Stream)
            && let Some(why) = why
        {
            note_no_warp_mode_for(opts, why, out)?;
        }
        if place.asked_trim == Some(TrimMode::Stream) && !opts.adm && ahead.whole.is_none() {
            note_no_trim(why.unwrap_or(NO_PAYLOAD_FITS), out)?;
        }
    }
    for line in String::from_utf8_lossy(&said).lines() {
        writeln!(remarks, "set {set_name}: {line}")?;
    }
    let first = ahead.whole.as_ref().filter(|_| looked);
    // a set whose files cannot be made fails the write, which takes back
    // the sets before it
    let mut sink = open_truehd_sink(
        place.dir,
        &set_name,
        program,
        place.rate,
        opts,
        first,
        timeline,
        place.input,
    )
    .inspect_err(|e| sets.failed |= is_failed_write(e))?;
    if let Some(code) = place.dialogue_level {
        sink.dialogue_level(code);
    }
    // written on a thread of its own, a batch of units at a time
    Ok(Behind::start(sink, UNITS_PER_BATCH))
}

/// Says, under `--on-layout-change split`, of each unit of a TrueHD stream
/// whether it changes what the decode of the object presentation follows:
/// the configuration ([`StreamConfig::incompatible_with`]), or the channels
/// of the presentation under one configuration ([`Channels`]). The decode
/// finds the same changes as it decodes; this finds them before, so that
/// the units from a change can be held while a pass ahead reads them for the
/// set the change begins.
#[derive(Debug, Default)]
struct Watch {
    config: Option<StreamConfig>,
    channels: Channels,
}

impl Watch {
    fn changed_by(&mut self, bytes: &[u8]) -> bool {
        let Ok((au, cfg)) = AccessUnit::parse(bytes, self.config.as_ref()) else {
            return false;
        };
        let other = self
            .config
            .as_ref()
            .is_some_and(|c| c.incompatible_with(&cfg).is_some());
        let channels = self.channels.changed_by(&au, bytes, &cfg);
        self.config = Some(cfg);
        other || channels
    }
}

/// What the units of a TrueHD stream go through on their way to the object
/// decode: a [`Hold`] while a pass ahead reads them (the first set's over a
/// stream read once; under split, each later set's from the change that
/// begins it), and the decode after it.
struct Feed<'o> {
    /// The units held, and whether the first of them begins a set after
    /// the first.
    hold: Option<(Box<Hold>, bool)>,
    /// Under split, what tells a change ahead of the decode.
    watch: Option<Watch>,
    whole_too: bool,
    opts: &'o Options,
    /// Set by the decode where it followed a change the watch did not see
    /// ahead of it: the channel count of a restart header in a later block
    /// of a unit (review B2). The watch then takes the count of the next
    /// restart header it reads as the one in force, as the decode does,
    /// and does not read it as another change.
    unseen: &'o Cell<bool>,
}

/// A [`Hold`] of a pass ahead, made on the heap: the pass is large, and
/// the frames of the feed are on the stack of every unit's decode.
#[inline(never)]
fn held(opts: &Options, whole_too: bool) -> Box<Hold> {
    Box::new(Hold::new(AheadPass::new(opts, whole_too), HOLD_BYTES))
}

/// What the object decode does with a unit: given what the pass ahead read
/// where the set opens at it, and whether it begins a set after the first.
type OnUnit<'a> = dyn FnMut(&oadec_truehd::Unit, Option<Box<Ahead>>, bool) -> Result<()> + 'a;

impl Feed<'_> {
    /// Gives `unit` to the decode, and puts the watch right where the
    /// decode followed a change it did not see.
    fn give(
        &mut self,
        unit: &oadec_truehd::Unit,
        ahead: Option<Box<Ahead>>,
        begins: bool,
        on_unit: &mut OnUnit<'_>,
    ) -> Result<()> {
        let done = on_unit(unit, ahead, begins);
        if self.unseen.take()
            && let Some(w) = self.watch.as_mut()
        {
            w.channels.count = None;
        }
        done
    }

    fn take(&mut self, unit: &oadec_truehd::Unit, on_unit: &mut OnUnit<'_>) -> Result<()> {
        if let Some((h, _)) = self.hold.as_mut() {
            if let Held::Over(ahead) = h.take(unit) {
                let (h, begins) = self.hold.take().expect("held above");
                return self.replay(h.units, ahead, begins, on_unit);
            }
            return Ok(());
        }
        let changes = self
            .watch
            .as_mut()
            .is_some_and(|w| w.changed_by(&unit.bytes));
        if changes {
            let mut h = held(self.opts, self.whole_too);
            if let Held::Over(ahead) = h.take(unit) {
                return self.replay(std::mem::take(&mut h.units), ahead, true, on_unit);
            }
            self.hold = Some((h, true));
            return Ok(());
        }
        self.give(unit, None, false, on_unit)
    }

    /// Gives `units`, held, to the decode: the first with what the pass
    /// ahead read of them, the others as they come.
    fn replay(
        &mut self,
        units: Vec<oadec_truehd::Unit>,
        ahead: Box<Ahead>,
        begins: bool,
        on_unit: &mut OnUnit<'_>,
    ) -> Result<()> {
        let mut given = Some(ahead);
        for u in &units {
            match given.take() {
                Some(ahead) => {
                    // the first unit of a stream read once was held before
                    // the watch saw it
                    if !begins && let Some(w) = self.watch.as_mut() {
                        w.changed_by(&u.bytes);
                    }
                    self.give(u, Some(ahead), begins, on_unit)?;
                }
                None => self.take(u, on_unit)?,
            }
        }
        Ok(())
    }

    /// The end of the stream: the units still held, with what the pass
    /// ahead read of them, which is what it reads of a file of them.
    fn end(&mut self, on_unit: &mut OnUnit<'_>) -> Result<()> {
        if let Some((h, begins)) = self.hold.take() {
            let mut h = h;
            let ahead = Box::new(std::mem::take(&mut h.pass.ahead));
            self.replay(std::mem::take(&mut h.units), ahead, begins, on_unit)?;
        }
        Ok(())
    }
}

/// Access units the writer of the object output is handed at a time.
const UNITS_PER_BATCH: usize = 32;

/// Runs the object output; `base` is the output path without extension.
pub fn run(source: &Source, base: &Path, opts: &Options, err: &mut dyn Write) -> Result<Verdict> {
    let written = write(source, base, opts, err)?;
    written.print_summary(err)?;
    written.write_loss_report()?;
    Ok(written.findings()?.report(err)?)
}

/// Decodes the object presentation of a TrueHD stream into a DAMF set or an
/// ADM BWF file at `base`, the output path without extension, and prints
/// nothing. What the decode has to say while it runs goes to `remarks`, a
/// line at a time.
pub fn write(
    source: &Source,
    base: &Path,
    opts: &Options,
    remarks: &mut dyn Write,
) -> Result<Written> {
    check_metadata_options(opts)?;
    // refused before anything is read or made, as the sink would refuse it
    if opts.adm && opts.trim_mode.is_some() {
        return Err(crate::calls::refusal(TRIM_MODE_IS_DAMF));
    }
    if opts.split && opts.render.is_some() {
        return Err(crate::calls::refusal(SPLIT_IS_OBJECTS));
    }
    // the stream's warp mode and trim configurations unless others were
    // asked for (round 10); only `stream` asked says when the stream has
    // none to keep, the output then being what it was before
    let asked_warp = opts.warp;
    let asked_trim = opts.trim_mode;
    let opts = &opts.with_stream_defaults();
    let started = Instant::now();
    let input_guard = source
        .output_guard()
        .with_context(|| format!("opening {}", source.name()))?;
    // the checks of `verify` read the stream in a pass of their own, beside the
    // decode: a presentation reads only its substreams, and only some outputs
    // parse the object metadata. A stream read once, as it arrives, is read
    // once: the checks are handed the bytes the decode's pass reads.
    let streamed = source.is_once();
    let check = (!streamed && !opts.metadata_only)
        .then(|| crate::verify::spawn_stream_check_of(source, opts.split))
        .transpose()?;
    let dir = base
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let name = base
        .file_name()
        .and_then(|n| n.to_str())
        .context("output base name")?
        .to_string();
    std::fs::create_dir_all(dir)?;

    let mut session = Session::new(3, opts.keep_duplicates, Order::Stream);
    let on_error = opts.on_error.unwrap_or(crate::decode::OnError::Conceal);
    session.on_error(on_error);
    session.on_burst(opts.on_burst.unwrap_or_default());
    session.fill_missing(opts.fill_missing);
    if opts.split {
        session.follow_changes();
    }
    let sections = Sections::new(opts.threads.unwrap_or(1), 3);
    if let Some(sections) = &sections {
        session.take_from(sections.ahead());
    }
    let mut timeline = Timeline::new(opts.all_events);
    let player_timing = opts
        .render
        .as_ref()
        .is_some_and(|to| to.timing == crate::render::RenderTiming::Player);
    let mut sink: Option<Behind> = None;
    let mut config: Option<StreamConfig> = None;
    let mut emitted: u64 = 0;
    let mut payload_errors: u64 = 0;
    let mut first_payload_error: Option<String> = None;
    let mut units_with_payloads: u64 = 0;
    let mut program_from_sync: Option<Program> = None;
    let mut program_mismatch = false;
    let mut index: u64 = 0;

    let mut stopped: Option<ConfigStop> = None;
    // `--on-layout-change split` (round 11): the sets written before the one
    // being written, and what is known of the stream between them.
    let mut sets = Sets::new(opts.all_events);
    let mut last_sync: Option<MajorSync> = None;
    // a change the decode followed that the watch did not see ([`Feed`])
    let unseen = Cell::new(false);
    // under split: the output channels of the units written, and the summary
    // of the decode up to the last of them where a unit decoded after it is
    // not written (review R2)
    let mut shown: Option<Vec<String>> = None;
    let mut summary: Option<crate::decode::Summary> = None;
    let mut metadata_clock = clock::Clock::default();
    let mut metadata_channels = Channels::default();
    let mut metadata_rate = 0;

    // `given` is what the pass ahead read where the caller ran it already
    // (a stream read once, held while it read, or the units from a change
    // that begins another set); `None` has it read in a pass of its own when
    // the first set opens. `begins`: the unit begins another set, and the
    // set being written ends before it.
    let mut decode = |session: &mut Session,
                      unit: &oadec_truehd::Unit,
                      given: Option<Box<Ahead>>,
                      begins: bool|
     -> Result<()> {
        if stopped.is_some() {
            // the rest is still framed, so the verdict covers the whole file
            return Ok(());
        }
        let unit_index = index;
        index += 1;
        let mut metadata_change = None;
        // A unit that will not parse is concealed by the decode below once
        // the output has begun; its metadata, if it had any, is lost with it.
        let au = match AccessUnit::parse(&unit.bytes, config.as_ref()) {
            Ok((au, cfg)) => {
                if opts.metadata_only {
                    let changed = config.as_ref().and_then(|old| old.incompatible_with(&cfg));
                    if opts.split {
                        if changed.is_some() {
                            metadata_clock.begin_again();
                        }
                    } else {
                        metadata_change =
                            changed.or(metadata_channels.change(&au, &unit.bytes, &cfg));
                    }
                }
                config = Some(cfg);
                Some(au)
            }
            Err(_)
                if (sink.is_some() || sets.between)
                    && on_error == crate::decode::OnError::Conceal =>
            {
                None
            }
            Err(e) => return Err(e.into()),
        };
        let rate = config.as_ref().map_or(0, |c| c.sampling_frequency);
        if let Some(what) = metadata_change {
            stopped = Some(ConfigStop {
                unit: unit_index,
                offset: unit.offset,
                what,
            });
            return Ok(());
        }
        if opts.split
            && let Some(ms) = au.as_ref().and_then(|au| au.major_sync.as_ref())
        {
            last_sync = Some(ms.clone());
        }
        if begins && let Some(w) = sink.take() {
            sets.close(w, unit_index, unit.offset, &mut timeline, remarks)?;
            (emitted, program_from_sync, program_mismatch) = (0, None, false);
            if opts.metadata_only {
                sets.metadata_frames = Some(0);
            }
        }
        // between two sets: nothing is written until a change brings the
        // presentation back, which begins the next set
        let mut opened_now = false;
        if sink.is_none() && !(sets.between && given.is_none()) {
            let ms = match au.as_ref().and_then(|au| au.major_sync.as_ref()) {
                Some(ms) => ms,
                None if sets.opened > 0 => {
                    last_sync.as_ref().context("no major sync before the set")?
                }
                None => bail!("the stream does not start with a major sync"),
            };
            match program_from_major_sync(ms) {
                // a change to a configuration without the presentation:
                // the set waits for the change that brings it back
                Err(_) if sets.opened > 0 => {
                    sets.between = true;
                    if let Some(split) = sets.splits.last_mut()
                        && split.unit == unit_index
                    {
                        split.gone = true;
                    }
                }
                Err(e) => {
                    return Err(if opts.render.is_some() {
                        e.context(crate::render::NO_OBJECTS)
                    } else {
                        e
                    });
                }
                Ok(program) => {
                    let extra = ms.channel_meaning.extra.as_ref();
                    sink = Some(open_set(
                        &mut sets,
                        &SetPlace {
                            dir,
                            name: &name,
                            rate,
                            opts,
                            input: &input_guard,
                            asked_warp,
                            asked_trim,
                            dialogue_level: extra.map(|x| x.sixteench_dialogue_norm),
                        },
                        &program,
                        given,
                        source,
                        &mut timeline,
                        remarks,
                    )?);
                    program_from_sync = Some(program);
                    opened_now = true;
                }
            }
        }

        let (frame, before, samples, late_channel_change) = if opts.metadata_only {
            let cfg = config.as_ref().context("no stream configuration")?;
            if sets.between {
                // nothing is written here, and the verdict still covers it
                match au.as_ref() {
                    Some(au) => metadata_clock.check_segments(unit, au),
                    None => {
                        payload_errors += 1;
                        first_payload_error.get_or_insert_with(|| {
                            format!("access unit {unit_index} could not be parsed")
                        });
                    }
                }
                return Ok(());
            }
            let span = match au.as_ref() {
                Some(au) => match metadata_clock.take(unit, au, cfg, opts.keep_duplicates)? {
                    Some(span) => span,
                    None => return Ok(()),
                },
                None => {
                    metadata_clock.lost(unit);
                    payload_errors += 1;
                    first_payload_error.get_or_insert_with(|| {
                        format!("access unit {unit_index} could not be parsed")
                    });
                    clock::Span {
                        before: 0,
                        samples: u64::from(cfg.samples_per_au),
                        late_channel_change: false,
                    }
                }
            };
            metadata_rate = rate;
            (None, span.before, span.samples, span.late_channel_change)
        } else {
            let decoded = match sink.as_mut() {
                Some(w) => session.decode(unit, &mut w.remarks()),
                None => session.decode(unit, remarks),
            };
            let frame = match decoded {
                Ok(Some(frame)) => frame,
                Ok(None) => return Ok(()),
                Err(e) => {
                    return match ConfigStop::from_error(&e, unit_index, unit.offset) {
                        Some(stop) if emitted > 0 => {
                            stopped = Some(stop);
                            Ok(())
                        }
                        _ => Err(e),
                    };
                }
            };
            let (before, samples) = (frame.lead_silence as u64, frame.pcm.len() as u64);
            (Some(frame), before, samples, false)
        };
        // a change the decode followed that was not seen ahead of it (the
        // channels of a later block): the set ends here all the same, and
        // the next one opens without a pass ahead
        if late_channel_change && !opts.split {
            stopped = Some(ConfigStop {
                unit: unit_index,
                offset: unit.offset,
                what: oadec_truehd::ConfigChange::CHANNEL_COUNT,
            });
            return Ok(());
        }
        if opts.split
            && !opened_now
            && (late_channel_change || frame.as_ref().is_some_and(|f| f.changed))
        {
            if let Some(w) = sink.take() {
                sets.close(w, unit_index, unit.offset, &mut timeline, remarks)?;
                (emitted, program_mismatch) = (0, false);
                if opts.metadata_only {
                    sets.metadata_frames = Some(0);
                }
            }
            let program = match au
                .as_ref()
                .and_then(|au| au.major_sync.as_ref())
                .or(last_sync.as_ref())
            {
                Some(ms) => match program_from_major_sync(ms) {
                    Ok(program) => program,
                    // The decode has the presentation, and its major sync
                    // declares a programme no set can be laid out by: the
                    // output ends at the change, as it does without split
                    // (review R2). No set begins there, so none is said to.
                    Err(e) => {
                        writeln!(
                            remarks,
                            "note: access unit {unit_index}: {e:#}; the output ends at the change"
                        )?;
                        sets.between = false;
                        if sets.splits.last().is_some_and(|s| s.unit == unit_index) {
                            sets.splits.pop();
                        }
                        if let Some(frame) = &frame {
                            let samples = frame.pcm.len() as u64;
                            summary =
                                Some(before_unit(session.summary(), samples, shown.as_deref()));
                        }
                        session.over = true;
                        stopped = Some(ConfigStop {
                            unit: unit_index,
                            offset: unit.offset,
                            what: PROGRAMME_UNREADABLE,
                        });
                        return Ok(());
                    }
                },
                None => bail!("the stream does not start with a major sync"),
            };
            sink = Some(open_set(
                &mut sets,
                &SetPlace {
                    dir,
                    name: &name,
                    rate,
                    opts,
                    input: &input_guard,
                    asked_warp,
                    asked_trim,
                    // a render is one set, opened at the first major sync
                    dialogue_level: None,
                },
                &program,
                Some(unread_ahead(&unseen)),
                source,
                &mut timeline,
                remarks,
            )?);
            program_from_sync = Some(program);
        }
        let Some(w) = sink.as_mut() else {
            bail!(
                "access unit {unit_index}: the presentation came back without a change of configuration"
            );
        };

        // A gap before this unit is filled with the silence it took, so the
        // unit's metadata lands where its audio does.
        if let Some(frame) = &frame
            && frame.lead_silence > 0
        {
            let zeros = [0i32; 16];
            w.write_frames(
                std::iter::repeat_n(&zeros[..frame.channels], frame.lead_silence),
                frame.channels,
            );
        }
        emitted += before;

        if opts.metadata_only
            && let Some(extra) = au.as_ref().and_then(|au| au.extra.as_ref())
        {
            let problems = [
                (!extra.header_parity_ok, "extra-data header parity mismatch"),
                (!extra.padding_zero, "non-zero extra-data padding"),
                (extra.parity_ok == Some(false), "Evolution parity mismatch"),
                (
                    matches!(extra.kind, ExtraKind::Truncated),
                    "truncated extra data",
                ),
            ];
            for (bad, problem) in problems {
                if bad {
                    payload_errors += 1;
                    first_payload_error
                        .get_or_insert_with(|| format!("access unit {unit_index}: {problem}"));
                }
            }
        }

        // Metadata of this access unit applies from its first emitted sample.
        // A frame whose container does not parse carries none; the decoder
        // counts it with the extra-data checks `verify` uses, and the verdict
        // below notes it.
        if let Some(au) = au.as_ref()
            && let Ok(Some(c)) = evolution(au).inspect_err(|error| {
                if opts.metadata_only {
                    payload_errors += 1;
                    first_payload_error.get_or_insert_with(|| {
                        format!("access unit {unit_index}: Evolution frame: {error}")
                    });
                }
            })
        {
            let mut any = false;
            for p in c.payloads.iter().filter(|p| p.id == PAYLOAD_ID_OAMD) {
                any = true;
                match Oamd::parse(&p.data) {
                    Ok(oamd) => {
                        if !program_mismatch
                            && let Some(ps) = &program_from_sync
                            && Program::from_oamd(&oamd) != *ps
                        {
                            program_mismatch = true;
                            writeln!(
                                w.remarks(),
                                "warning: access unit {unit_index}: the OAMD program ({} bed channels, {} objects) differs from the major sync ({} bed channels, {} objects)",
                                Program::from_oamd(&oamd).bed_channels().len(),
                                oamd.program.dynamic_objects,
                                ps.bed_channels().len(),
                                ps.dynamic_objects
                            )?;
                        }
                        // the payload the timeline takes the programme of,
                        // if the pass ahead did not reach it: a refusal here
                        // takes away what was written (below)
                        if timeline.program.is_none()
                            && let Some(ps) = &program_from_sync
                            && names_programme(&oamd, ps.elements())
                        {
                            same_columns(ps, &Program::from_oamd(&oamd), opts.render.is_some())?;
                        }
                        let offset = u64::from(p.config.sample_offset.unwrap_or(0));
                        let result = if player_timing {
                            timeline.push_with_block(
                                &oamd,
                                emitted,
                                offset,
                                true,
                                |event, block, counted| {
                                    w.push_event_at(
                                        event,
                                        Some(crate::render::TrueHdEventTime {
                                            au_start: emitted,
                                            first_block: block == 0,
                                            counted,
                                        }),
                                    );
                                },
                            )
                        } else {
                            timeline.push(&oamd, emitted, offset, |event| w.push_event(event))
                        };
                        let payload_start = |at, offset, oamd| crate::render::PayloadTime {
                            sample: timeline.payload_start(at, offset, oamd),
                            au_start: player_timing.then_some(at),
                        };
                        if result.is_ok() {
                            w.note_payload(&oamd, payload_start(emitted, offset, &oamd));
                        }
                        if let Err(e) = result {
                            payload_errors += 1;
                            if first_payload_error.is_none() {
                                first_payload_error =
                                    Some(format!("access unit {unit_index}: {e}"));
                            }
                        }
                    }
                    Err(e) => {
                        payload_errors += 1;
                        if first_payload_error.is_none() {
                            first_payload_error = Some(format!("access unit {unit_index}: {e}"));
                        }
                    }
                }
            }
            if any {
                units_with_payloads += 1;
            }
        }

        if let Some(frame) = frame {
            w.write_frames(pcm_rows(frame.pcm, frame.channels), frame.channels);
            if opts.split && (frame.changed || shown.is_none()) {
                shown = Some(session.output_labels());
            }
        }
        emitted += samples;
        if opts.metadata_only {
            w.pass_frames(before + samples);
            sets.metadata_frames = Some(emitted);
        }
        w.end_unit(remarks)
    };
    // the last before the decode, behind the units the feed below holds
    let mut lookout = Lookout::default();
    let mut on_unit =
        |unit: &oadec_truehd::Unit, mut given: Option<Box<Ahead>>, begins: bool| -> Result<()> {
            let ear = || Ear::of(vec![session.copy()]);
            let Some(ready) = lookout.hear(unit, session.is_late(unit), ear) else {
                session.shaper.sound = false;
                return decode(&mut session, unit, given, begins);
            };
            // the change that begins a set ends the stretch it comes in
            debug_assert!(!(begins || given.is_some()) || !ready.is_empty());
            for (held, sound) in &ready {
                session.shaper.sound = *sound != 0;
                let this = held.offset == unit.offset;
                let given = given.take_if(|_| this);
                decode(&mut session, held, given, this && begins)?;
            }
            Ok(())
        };

    // Under `--on-layout-change split` a unit that changes the configuration
    // or the channels of the presentation begins another set, and the units
    // from it are held while a pass ahead of their own reads them, as the
    // first set's are over a stream read once.
    let mut feed = Feed {
        hold: None,
        watch: opts.split.then(Watch::default),
        whole_too: wants_whole(opts),
        opts,
        unseen: &unseen,
    };
    let passed = if opts.metadata_only {
        if streamed {
            feed.hold = Some((held(opts, feed.whole_too), false));
        }
        input::for_each_unit(source, |unit| feed.take(&unit, &mut on_unit)).and_then(|pass| {
            feed.end(&mut on_unit)?;
            Ok((pass, Checked::Metadata))
        })
    } else if streamed {
        let run = || -> Result<_> {
            // A stream read once is read once: the pass ahead reads the
            // units the decode is held back from, and the decode takes them
            // after it (round 10, R2).
            feed.hold = Some((held(opts, feed.whole_too), false));
            let reader = source
                .open()
                .with_context(|| format!("opening {}", source.name()))?;
            // the checks read what the pass reads, on a thread of their own
            let (reader, checking) =
                crate::verify::CheckingThread::tee(reader, source.name(), opts.split);
            let once = crate::pipeline::Once::new(reader)
                .map_err(|e| crate::pipeline::read_error(source.name(), e))?
                .framed_as(crate::pipeline::Codec::TrueHd);
            let end = crate::threads::walk(
                sections,
                |unit| feed.take(unit, &mut on_unit),
                |each| {
                    let mut walk = |unit: &oadec_truehd::Unit| each(Cow::Borrowed(unit));
                    crate::pipeline::Pass::run(
                        once,
                        source.name(),
                        source.watcher(),
                        &mut [&mut crate::pipeline::OnUnit(&mut walk)],
                    )
                },
            )?;
            // a stream that ended while it was held: what the pass ahead
            // read of all of it, which is what it reads of a file of it
            feed.end(&mut on_unit)?;
            Ok((
                crate::pipeline::truehd_summary(&end),
                Checked::Done(Box::new(checking.timing_verdict())),
            ))
        };
        run()
    } else {
        crate::threads::walk(
            sections,
            |unit| feed.take(unit, &mut on_unit),
            |each| input::for_each_unit(source, |unit| each(Cow::Owned(unit))),
        )
        .and_then(|pass| feed.end(&mut on_unit).map(|()| pass))
        .map(|pass| {
            (
                pass,
                Checked::Thread(check.expect("a stream read again has its checks on a thread")),
            )
        })
    };
    // the stream ended, or could not be read on, with units held back
    let held = lookout.end().into_iter().try_for_each(|(unit, sound)| {
        session.shaper.sound = sound != 0;
        decode(&mut session, &unit, None, false)
    });
    let passed = held.and(passed);
    // the writes the writer still holds come before whatever the pass
    // failed on after them
    // A writer that failed took its files away, and a failed write takes
    // back the sets before too, under split (docs/output.md).
    // What could not be removed goes with the error the run ends on, in
    // the order the files were taken back.
    let mut lines = Vec::new();
    let sink = match sink.map(|w| w.join(remarks)) {
        Some(Err(e)) => {
            sets.failed = true;
            return Err(crate::output::carrying(e, sets.discard()));
        }
        Some(Ok(Joined::Sink(sink))) => Some(sink),
        Some(Ok(Joined::Discarded(discarded))) => {
            sets.failed = true;
            lines = discarded;
            None
        }
        None => None,
    };
    // a stream refused where its first payload comes, after the output
    // opened, leaves nothing written: nor do the sets before, under split
    let (pass, check) = match passed {
        Ok(passed) => passed,
        Err(e) => {
            if e.is::<Moved>() || opts.metadata_only {
                if let Some(s) = sink {
                    lines.extend(s.discard());
                }
                lines.extend(sets.discard());
            } else if opts.render.is_some() {
                // a render takes its name as it is closed, which a set does
                // not: it is told that it is partial before
                lines.extend(sink.into_iter().flat_map(|mut s| s.given_up()));
            } else {
                lines.extend(sets.given_up(sink, &mut timeline, &input_guard));
            }
            return Err(crate::output::carrying(e, lines));
        }
    };

    // the last set: the one still open, or, where the presentation went
    // away after it and did not come back, the last one closed. Its closing
    // that fails takes it back, and the sets before it with it.
    let mut last = match sink {
        Some(mut sink) => {
            if stopped.is_some() {
                sink.ends_early(crate::output::Cut::Layout);
            }
            match sets.finish(sink, &mut timeline) {
                Ok(last) => last,
                Err(e) => {
                    return Err(crate::output::carrying(e, sets.discard()));
                }
            }
        }
        None => match sets.done.pop() {
            Some(last) => last,
            None => {
                return Err(crate::output::carrying(
                    anyhow::anyhow!("no access units found"),
                    lines,
                ));
            }
        },
    };
    // the sets take their names together, or none of them does
    let mut closed: Vec<_> = sets.done.iter_mut().map(|set| &mut set.summary).collect();
    closed.push(&mut last.summary);
    let cut = stopped.is_some().then_some(crate::output::Cut::Layout);
    deliver(&mut closed, cut, &input_guard)?;
    let mut losses = last.losses.clone();
    if let Some(to) = &opts.render {
        crate::render::forget_unused(to, &mut losses);
    }
    let earlier = std::mem::take(&mut sets.done);
    let total = |f: fn(&SetDone) -> u64| earlier.iter().map(f).sum::<u64>() + f(&last);
    let invalid_branches = metadata_clock.invalid_branches();
    if opts.metadata_only {
        let mut header_summary = session.summary();
        header_summary.sampling_frequency = metadata_rate;
        header_summary.concealment.units = metadata_clock.concealed;
        header_summary.concealment.missing = metadata_clock.missing;
        header_summary.concealment.suspect = metadata_clock.suspect.end();
        summary = Some(header_summary);
    }
    Ok(Written {
        opts: opts.clone(),
        input: if opts.loss_report.is_some() {
            input_guard
        } else {
            Default::default()
        },
        stopped,
        emitted,
        session: summary.unwrap_or_else(|| session.summary()),
        elapsed: started.elapsed().as_secs_f64(),
        payloads: total(|s| s.payloads),
        restatements: total(|s| s.restatements),
        out_of_order: total(|s| s.out_of_order),
        sink: last.summary,
        units_with_payloads,
        payload_errors,
        first_payload_error,
        losses,
        pass,
        check: check.verdict(),
        segment_checksum_faults: metadata_clock.checksum_faults,
        invalid_branches,
        track: source.track().cloned(),
        earlier,
        splits: sets.splits,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The profile guard's lines are printed as the sink has them, after the
    /// loss lines, and nothing else reads them: the verdict and with it the
    /// exit code come from `findings`, which never sees `profile`. A file
    /// the writer makes cannot have such a line (it refuses more objects or
    /// tracks than the profile allows before it writes), so the CLI cannot
    /// show one; a sink that had them is built here.
    #[test]
    fn the_profile_guard_is_printed_and_read_by_nothing_else() {
        let line = "adm: profile limit: 124 audioObject elements, more than the 123 the profile allows (MAX_ELEMENT_COUNT)";
        let sink = SinkSummary {
            files: Vec::new(),
            closed: None,
            rate: 0,
            input_bed_channels: 0,
            frames: 0,
            channels: 0,
            events: 0,
            shown: PathBuf::new(),
            note: String::new(),
            losses: LossLedger::default(),
            profile: vec![line.to_string()],
            said: Vec::new(),
            directions: Vec::new(),
            level: None,
            dialogue_level: None,
        };
        let mut err = Vec::new();
        print_profile(&sink, &mut err).unwrap();
        assert_eq!(String::from_utf8(err).unwrap(), format!("{line}\n"));
        let quiet = SinkSummary {
            profile: Vec::new(),
            ..sink
        };
        let mut err = Vec::new();
        print_profile(&quiet, &mut err).unwrap();
        assert!(err.is_empty());
        // the one reader of the field besides the printer would be the
        // verdict; it is built from the ledger alone
        let source = include_str!("damf.rs");
        let findings = &source[source.find("pub fn findings(self)").unwrap()..];
        let findings = &findings[..findings.find("\n    }\n").unwrap()];
        assert!(!findings.contains("profile"), "{findings}");
    }

    /// A file with the source ramps is outside the Dolby profile and must not
    /// claim Dolby authorship.
    #[test]
    fn real_interpolation_refuses_the_dolby_origin_tag() {
        assert!(check_interpolation(Interpolation::Profile, true).is_ok());
        assert!(check_interpolation(Interpolation::Real, false).is_ok());
        let err = check_interpolation(Interpolation::Real, true)
            .unwrap_err()
            .to_string();
        assert!(err.contains("--adm-interpolation real"), "{err}");
        assert!(err.contains("--dolby-origin-tag"), "{err}");
    }

    /// `--presentation` used to be accepted and ignored with the object
    /// formats, which always decode the object presentation (3).
    #[test]
    fn the_object_formats_refuse_a_presentation_other_than_three() {
        assert!(check_presentation(Format::Adm, None).is_ok());
        assert!(check_presentation(Format::Damf, Some(3)).is_ok());
        assert!(check_presentation(Format::Wav, Some(2)).is_ok());
        let err = check_presentation(Format::Adm, Some(2))
            .unwrap_err()
            .to_string();
        assert!(err.contains("--presentation 2"), "{err}");
        assert!(err.contains("--format adm"), "{err}");
        assert!(check_presentation(Format::Damf, Some(0)).is_err());
    }

    /// The 16-channel presentation declares its ISF type in the major sync;
    /// the count used to be hardcoded to zero, which would have shifted every
    /// element after the bed on a stream that carries ISF objects.
    #[test]
    fn the_isf_count_comes_from_the_major_sync() {
        let extra = ExtraChannelMeaning {
            sixteench_channel_count: 11,
            content_description: 0b110, // ISF and dynamic objects, no bed
            isf_index: 2,
            dynamic_object_count: 1,
            ..ExtraChannelMeaning::default()
        };
        let p = program_from_extra(&extra).unwrap();
        assert_eq!(p.isf_objects, 10, "SR7.3.0.0 has ten objects");
        assert_eq!(p.isf_index, Some(2));
        assert_eq!(p.dynamic_objects, 2);
        assert!(p.beds.is_empty());
        let reserved = ExtraChannelMeaning {
            isf_index: 6,
            ..extra
        };
        assert!(program_from_extra(&reserved).is_err());
        let none = ExtraChannelMeaning {
            sixteench_channel_count: 1,
            content_description: 0b100,
            ..reserved
        };
        let p = program_from_extra(&none).unwrap();
        assert_eq!((p.isf_objects, p.isf_index), (0, None));
    }

    /// Table 19 of the TrueHD description: the major sync declares SR7.3.0.0
    /// (010b), SR9.5.0.0 (011b) and SR7.5.3.0 (100b), and nothing else. The
    /// four- and eight-object formats and the one of thirty, which TS 103 420
    /// table 11b gives indices 0, 1 and 5, are reserved values here.
    ///
    #[test]
    fn the_major_sync_declares_only_the_formats_of_table_19() {
        for (index, objects) in [(2u8, 10usize), (3, 14), (4, 15)] {
            let extra = ExtraChannelMeaning {
                sixteench_channel_count: objects as u8, // LFE + ISF
                content_description: 0b011,
                lfe_only: true,
                isf_index: index,
                ..ExtraChannelMeaning::default()
            };
            let p = program_from_extra(&extra).unwrap_or_else(|e| panic!("{index}: {e}"));
            assert_eq!((p.isf_index, p.isf_objects), (Some(index), objects));
        }
        for index in [0u8, 1, 5, 6, 7] {
            let extra = ExtraChannelMeaning {
                sixteench_channel_count: 15,
                content_description: 0b010,
                isf_index: index,
                ..ExtraChannelMeaning::default()
            };
            let err = program_from_extra(&extra).unwrap_err().to_string();
            assert!(err.contains("reserved"), "{index}: {err}");
            assert!(
                err.contains(&format!("16ch_intermediate_spatial_format {index}")),
                "{index}: {err}"
            );
        }
    }

    /// The bed, the ISF channels and the dynamic objects are the channels of
    /// the presentation, no more and no fewer (section 4.4: "equal to the
    /// number of channels specified by the value of 16ch_channel_count").
    #[test]
    fn a_programme_that_is_not_its_presentation_is_refused_by_name() {
        // C, LFE, SR7.5.3.0 and one object: 18 in a presentation of 16
        let over = ExtraChannelMeaning {
            sixteench_channel_count: 15,
            content_description: 0b111,
            sixteench_channel_assignment: 0b00_0000_0110,
            isf_index: 4,
            dynamic_object_count: 0,
            ..ExtraChannelMeaning::default()
        };
        let err = program_from_extra(&over).unwrap_err().to_string();
        assert!(err.contains("18") && err.contains("16"), "{err}");
        assert!(err.contains("16ch_channel_count"), "{err}");
        // the same in 14 channels: two short
        let short = ExtraChannelMeaning {
            sixteench_channel_count: 13,
            content_description: 0b011,
            lfe_only: true,
            isf_index: 4,
            ..ExtraChannelMeaning::default()
        };
        let err = program_from_extra(&short).unwrap_err().to_string();
        assert!(err.contains("16") && err.contains("14"), "{err}");
        // LFE and SR7.5.3.0: exactly 16
        let fits = ExtraChannelMeaning {
            sixteench_channel_count: 15,
            ..short
        };
        let p = program_from_extra(&fits).unwrap();
        assert_eq!(p.elements(), 16);
    }

    fn sink_options(adm: bool) -> Options {
        Options {
            metadata_only: false,
            joc: crate::eac3_objects::JocOverrides::default(),
            clip_gain: false,
            flat_quadrature: false,
            sparse_as_printed: false,
            steep_as_printed: false,
            core: oadec_eac3::Options::default(),
            aht_coupling_fill: oadec_eac3::frame::AhtCouplingFill::None,
            keep_duplicates: false,
            bed_conform: false,
            all_events: false,
            adm,
            dolby_origin_tag: false,
            loss_report: None,
            isf: IsfPolicy::Error,
            allow_non_profile_rate: false,
            fps: "24".to_string(),
            interpolation: Interpolation::Profile,
            warp: None,
            trim_mode: None,
            on_error: Some(crate::decode::OnError::Stop),
            on_burst: None,
            fill_missing: false,
            render: None,
            split: false,
            threads: None,
        }
    }

    /// Round 8, WP4 (D3): under `--warp-mode stream` the TrueHD object
    /// output names the warp mode of the first whole payload (KA-10 below).
    /// The fixture's payloads carry no trim element, so there is none to
    /// name: the note says so, as the E-AC-3 output's does, and the set names
    /// no `warpMode`, which an encoder reads as warping. A mode given by name
    /// is written.
    #[test]
    fn truehd_warp_mode_stream_says_when_the_first_payload_declares_none() {
        let dir = std::env::temp_dir().join(format!("oadec-thd-warp-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let source = Source::file(
            &Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../oadec-cli/tests/fixtures/authored-scene.mlp"),
        );
        let run = |name: &str, warp: Warp| {
            let opts = Options {
                warp: Some(warp),
                ..Options::default()
            };
            let mut remarks = Vec::new();
            let written = write(&source, &dir.join(name), &opts, &mut remarks).unwrap();
            let warp_dropped = written
                .losses
                .count(oadec_spatial::LossKind::WarpModeDropped);
            written.findings().unwrap();
            let atmos = std::fs::read_to_string(dir.join(format!("{name}.atmos"))).unwrap();
            (String::from_utf8(remarks).unwrap(), atmos, warp_dropped)
        };
        let (remarks, atmos, dropped) = run("stream", Warp::Stream);
        let mut note = Vec::new();
        note_no_warp_mode(
            "the first payload of this stream declares no warp mode",
            &mut note,
        )
        .unwrap();
        assert!(
            remarks.contains(std::str::from_utf8(&note).unwrap()),
            "{remarks}"
        );
        assert!(!atmos.contains("warpMode"), "{atmos}");
        // the fixture carries no trim element: nothing to drop
        assert_eq!(dropped, 0);
        let (remarks, atmos, _) = run("normal", Warp::Normal);
        assert!(!remarks.contains("warp mode"), "{remarks}");
        assert!(
            atmos.contains(&format!("    warpMode: {}\n", WarpMode::Normal.damf_name())),
            "{atmos}"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The same, a payload further: a sink opened as the TrueHD output
    /// opens it under `--warp-mode stream` when the stream has no whole
    /// payload (no declared mode) tells the timeline that the output reads as
    /// warping, so a payload that declares another mode -- Lo/Ro, code 3 --
    /// has it counted as dropped, once.
    #[test]
    fn a_sink_opened_without_a_declared_mode_counts_the_mode_a_payload_declares() {
        use crate::oamd::vectors as V;
        use oadec_emdf::oamd::Element;
        let dir = std::env::temp_dir().join(format!("oadec-thd-warp-sink-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let bytes = V::payload(
            false,
            &[V::el(1, V::object(0)), V::el(2, V::trim(0, 0, 0, 0))],
            &V::Bits::default(),
        );
        let mut oamd = Oamd::parse(&bytes).unwrap();
        for e in &mut oamd.elements {
            if let Element::Trim(t) = &mut e.element {
                t.warp_mode = WarpMode::LoRo.code();
            }
        }
        let program = Program::from_oamd(&oamd);
        let opts = Options {
            warp: Some(Warp::Stream),
            ..sink_options(false)
        };
        let mut timeline = Timeline::new(false);
        let mut sink = open_truehd_sink(
            &dir,
            "s",
            &program,
            48_000,
            &opts,
            None,
            &mut timeline,
            &Default::default(),
        )
        .unwrap();
        assert_eq!(timeline.signalled_warp, None);
        for at in [0, 1536] {
            timeline
                .push(&oamd, at, 0, |e| sink.push_event(e).unwrap())
                .unwrap();
        }
        let rows = [[0i32; 1]; 3072];
        sink.write_frames(rows.iter().map(|r| &r[..]), 1).unwrap();
        sink.finish(timeline.events).unwrap();
        assert_eq!(
            timeline
                .losses
                .count(oadec_spatial::LossKind::WarpModeDropped),
            1
        );
        let atmos = std::fs::read_to_string(dir.join("s.atmos")).unwrap();
        assert!(!atmos.contains("warpMode"), "{atmos}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// KA-10's payloads: the object element and a trim element of
    /// `warp_mode` `warp` (`global_trim_mode` 0). `stale` declares the trim
    /// element two bytes longer than the payload holds, as the first payload
    /// of a segment can (`Oamd::parse` reads it; its `size_ok` is false):
    /// the element is written with 16 bits of zero padding inside its size
    /// and the payload cut by those two bytes, which leaves the element
    /// whole and less than a byte of zero fill after it.
    fn ka10_payload(warp: u64, stale: bool) -> Vec<u8> {
        use crate::oamd::vectors as V;
        let mut trim = V::el(2, V::warp(warp));
        if stale {
            trim.padding.push(16, 0);
        }
        let mut bytes = V::payload(false, &[V::el(1, V::object(0)), trim], &V::Bits::default());
        if stale {
            bytes.truncate(bytes.len() - 2);
        }
        bytes
    }

    fn trim_of(oamd: &Oamd) -> (u8, bool) {
        oamd.elements
            .iter()
            .find_map(|e| match &e.element {
                oadec_emdf::oamd::Element::Trim(t) => Some((t.warp_mode, e.size_ok)),
                _ => None,
            })
            .expect("a trim element")
    }

    /// KA-10 (round 8, D3; M9.20 measured Dolby's TrueHD encoder writing
    /// each of the four warp modes into every payload): the mode a TrueHD
    /// stream declares is that of its first whole payload. A first payload
    /// whose trim element runs past its declared size (`warp_mode` 1 here)
    /// is passed over for the next whole one (`warp_mode` 3, Lo/Ro).
    ///
    /// | payloads                      | first whole | declared   | note                        |
    /// |-------------------------------|-------------|------------|-----------------------------|
    /// | stale (warp 1), whole (warp 3) | the second  | Lo/Ro      | none                        |
    /// | stale (warp 1)                | none        | none       | no payload fits its size    |
    /// | whole, no trim element        | it          | none       | first payload declares none |
    #[test]
    fn ka10_the_first_whole_payload_declares_the_warp_mode() {
        use crate::oamd::vectors as V;
        let stale = ka10_payload(1, true);
        let whole = ka10_payload(3, false);
        // what the two payloads are
        assert_eq!(trim_of(&Oamd::parse(&stale).unwrap()), (1, false));
        assert_eq!(trim_of(&Oamd::parse(&whole).unwrap()), (3, true));
        assert!(!is_whole(&Oamd::parse(&stale).unwrap()));

        let first = first_whole([&stale[..], &whole[..]]).expect("a whole payload");
        assert_eq!(declared_warp(&first), Some(WarpMode::LoRo));
        assert_eq!(truehd_warp_note(Some(&first)), None);

        assert!(first_whole([&stale[..]]).is_none());
        assert!(first_whole(std::iter::empty()).is_none());
        assert_eq!(
            truehd_warp_note(None),
            Some("no Object Audio Metadata payload of this stream fits its declared size")
        );

        let plain = V::clean();
        let first = first_whole([&plain[..], &whole[..]]).expect("a whole payload");
        assert_eq!(declared_warp(&first), None);
        assert_eq!(
            truehd_warp_note(Some(&first)),
            Some("the first payload of this stream declares no warp mode")
        );
    }

    /// KA-10, the output: a TrueHD sink opened under `--warp-mode stream`
    /// for that first whole payload names Lo/Ro, `warpMode: LoRo` in a DAMF
    /// set and byte 152 of `dbmd` segment 9 at 0x83 (0x80 plus the code,
    /// `dbmd.rs`) in an ADM BWF file, and the timeline reads it so: the
    /// payloads that declare Lo/Ro lose nothing, and the stale one before
    /// them (warping) is counted once.
    #[test]
    fn ka10_a_truehd_sink_names_the_warp_mode_of_the_first_whole_payload() {
        /// Byte 152 of segment 9: after the chunk version (4 bytes), segment
        /// 7 (100) and the id and size of segment 9 (3).
        const WARP: usize = 4 + 100 + 3 + 152;
        let dir = std::env::temp_dir().join(format!("oadec-thd-ka10-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let stale = Oamd::parse(&ka10_payload(1, true)).unwrap();
        let whole = Oamd::parse(&ka10_payload(3, false)).unwrap();
        let program = Program::from_oamd(&whole);
        for adm in [false, true] {
            let opts = Options {
                warp: Some(Warp::Stream),
                ..sink_options(adm)
            };
            let mut timeline = Timeline::new(false);
            let mut sink = open_truehd_sink(
                &dir,
                "k",
                &program,
                48_000,
                &opts,
                Some(&whole),
                &mut timeline,
                &Default::default(),
            )
            .unwrap();
            assert_eq!(timeline.signalled_warp, Some(WarpMode::LoRo));
            assert_eq!(timeline.signalled_trim, None);
            for (oamd, at) in [(&stale, 0), (&whole, 1536), (&whole, 3072)] {
                timeline
                    .push(oamd, at, 0, |e| sink.push_event(e).unwrap())
                    .unwrap();
            }
            let rows = [[0i32; 1]; 4608];
            sink.write_frames(rows.iter().map(|r| &r[..]), 1).unwrap();
            sink.finish(timeline.events).unwrap();
            assert_eq!(
                timeline
                    .losses
                    .examples(oadec_spatial::LossKind::WarpModeDropped),
                &[(0, 0)],
                "the stale payload, once"
            );
            if adm {
                let wav = std::fs::read(dir.join("k.wav")).unwrap();
                let at = wav
                    .windows(4)
                    .position(|w| w == b"dbmd")
                    .expect("a dbmd chunk");
                assert_eq!(wav[at + 8 + WARP], 0x80 | WarpMode::LoRo.code());
                assert_eq!(wav[at + 8 + WARP], 0x83);
            } else {
                let atmos = std::fs::read_to_string(dir.join("k.atmos")).unwrap();
                assert!(
                    atmos.contains(&format!("    warpMode: {}\n", WarpMode::LoRo.damf_name())),
                    "{atmos}"
                );
                assert!(atmos.contains("    warpMode: LoRo\n"), "{atmos}");
            }
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// `--trim-mode stream` under a first payload that declares no trim
    /// configurations: the header writes none, and a later payload that
    /// declares some is counted by the option's own rule, each time the
    /// declaration changes to one the header does not carry. A set of nine
    /// default configurations is what a header without a block says.
    #[test]
    fn trim_mode_stream_counts_against_a_first_payload_without_configurations() {
        use crate::oamd::vectors as V;
        use oadec_emdf::oamd::Element;
        let dir = std::env::temp_dir().join(format!("oadec-trim-none-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let b = Oamd::parse(&V::trim_surround(6)).unwrap();
        let with = |edit: &dyn Fn(&mut oadec_emdf::oamd::TrimElement)| {
            let mut oamd = b.clone();
            for e in &mut oamd.elements {
                if let Element::Trim(t) = &mut e.element {
                    edit(t);
                }
            }
            oamd
        };
        let none = with(&|t| t.global_trim_mode = 0);
        let off = with(&|t| t.global_trim_mode = 1);
        let defaults = with(&|t| {
            for c in &mut t.configs {
                *c = TrimConfig {
                    default_trim: true,
                    ..TrimConfig::default()
                };
            }
        });
        let program = Program::from_oamd(&none);
        let opts = Options {
            trim_mode: Some(TrimMode::Stream),
            ..sink_options(false)
        };
        for (what, payloads, dropped) in [
            ("trims off", vec![&none, &off], 1),
            ("B twice", vec![&none, &b, &none, &b], 2),
            ("the defaults", vec![&none, &defaults], 0),
        ] {
            let mut timeline = Timeline::new(false);
            let first = Some(payloads[0]);
            let _sink = open_sink_for(
                &dir,
                "s",
                &program,
                48_000,
                &opts,
                first,
                &mut timeline,
                &Default::default(),
            );
            for (i, oamd) in payloads.iter().enumerate() {
                timeline.push(oamd, 1536 * i as u64, 0, |_| {}).unwrap();
            }
            let counted = timeline
                .losses
                .count(oadec_spatial::LossKind::TrimConfigDropped);
            assert_eq!(counted, dropped, "{what}");
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The pass that looks for the first payload ends where the decode
    /// ends: at a major sync of another layout. What comes after it is not
    /// in the output, so its warp mode is not this output's.
    #[test]
    fn the_first_payload_is_not_looked_for_past_an_incompatible_change() {
        let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("../oadec-cli/tests/fixtures");
        let read = |name: &str| std::fs::read(fixtures.join(name)).unwrap();
        let path =
            std::env::temp_dir().join(format!("oadec-first-payload-{}.thd", std::process::id()));
        let objects = read("authored-scene.mlp");
        std::fs::write(&path, &objects).unwrap();
        let ahead = read_ahead_of(&Source::file(&path), &sink_options(false));
        assert!(ahead.first.is_some() && ahead.whole.is_some());
        std::fs::write(&path, [read("truehd-51-88k.thd"), objects].concat()).unwrap();
        let ahead = read_ahead_of(&Source::file(&path), &sink_options(false));
        assert!(ahead.first.is_none() && ahead.whole.is_none());
        std::fs::remove_file(&path).unwrap();
    }

    /// Past the second the pass decodes, the search for the first whole
    /// payload only parses the units, and ends where they change to a
    /// layout of another output: a whole payload after a stream of another
    /// layout is not this output's. Without the change, it is found.
    #[test]
    fn the_whole_payload_is_not_looked_for_past_an_incompatible_change_after_the_first_second() {
        let objects = fixture_bytes("authored-scene.mlp");
        let bare = without_metadata(&objects);
        let warp = Options {
            warp: Some(Warp::Stream),
            ..sink_options(false)
        };
        let same = [bare.clone(), objects.clone()].concat();
        let ahead = read_ahead_of(&Source::memory("s", same), &warp);
        assert!(ahead.units > AHEAD_UNITS);
        assert!(ahead.first.is_none() && ahead.whole.is_some());
        let other = [bare, fixture_bytes("truehd-51-88k.thd"), objects].concat();
        let ahead = read_ahead_of(&Source::memory("s", other), &warp);
        assert!(ahead.units > AHEAD_UNITS);
        assert!(ahead.first.is_none() && ahead.whole.is_none());
    }

    /// The pass ahead reads no further than it needs: one access unit where
    /// the first carries a payload, and [`AHEAD_UNITS`] where none of them
    /// does, however long the stream; under `--warp-mode stream`, the whole
    /// stream where none does.
    #[test]
    fn the_pass_ahead_reads_a_second_at_most() {
        let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("../oadec-cli/tests/fixtures");
        let stream = std::fs::read(fixtures.join("authored-scene.mlp")).unwrap();
        let ahead = read_ahead_of(&Source::memory("s", stream.clone()), &sink_options(false));
        assert_eq!(ahead.units, 1);
        assert!(ahead.first.is_some());
        // the same stream with the extra data of every unit, where the
        // metadata rides, made padding
        let mut bare = stream.clone();
        let mut x = oadec_truehd::Extractor::new();
        x.push(&stream);
        let mut config = None;
        let mut units = 0;
        while let Some(u) = x.next_unit().unwrap() {
            let (au, cfg) = AccessUnit::parse(&u.bytes, config.as_ref()).unwrap();
            config = Some(cfg);
            let at = usize::try_from(u.offset).unwrap();
            bare[at + au.segments_end()..at + u.bytes.len()].fill(0);
            units += 1;
        }
        assert!(units > AHEAD_UNITS);
        let ahead = read_ahead_of(&Source::memory("s", bare.clone()), &sink_options(false));
        assert_eq!(ahead.units, AHEAD_UNITS);
        assert!(ahead.first.is_none());
        // under --warp-mode stream, the search for a whole payload alone
        // goes on, to the end
        let warp = Options {
            warp: Some(Warp::Stream),
            ..sink_options(false)
        };
        let ahead = read_ahead_of(&Source::memory("s", bare.clone()), &warp);
        assert_eq!(ahead.units, units);
        assert!(ahead.first.is_none() && ahead.whole.is_none());
        // and under --trim-mode stream of a DAMF set (round 10)
        let trim = Options {
            trim_mode: Some(TrimMode::Stream),
            ..sink_options(false)
        };
        assert_eq!(
            read_ahead_of(&Source::memory("s", bare), &trim).units,
            units
        );
    }

    /// What the pass ahead reads of `source` under `opts`.
    fn read_ahead_of(source: &Source, opts: &Options) -> Ahead {
        read_ahead(source, opts, wants_whole(opts))
    }

    /// `stream` with the extra data of every unit, where the metadata
    /// rides, made padding.
    fn without_metadata(stream: &[u8]) -> Vec<u8> {
        let mut bare = stream.to_vec();
        let mut x = oadec_truehd::Extractor::new();
        x.push(stream);
        let mut config = None;
        while let Some(u) = x.next_unit().unwrap() {
            let (au, cfg) = AccessUnit::parse(&u.bytes, config.as_ref()).unwrap();
            config = Some(cfg);
            let at = usize::try_from(u.offset).unwrap();
            bare[at + au.segments_end()..at + u.bytes.len()].fill(0);
        }
        bare
    }

    /// `--trim-mode stream`: a sink opened for a first payload whose trim
    /// element is of `global_trim_mode` 2 writes its configurations and tells
    /// the timeline, so the payloads that declare them have lost nothing.
    /// Configuration 0 (`NoSurroundsNoHeights`) carries a surround trim of
    /// code 6, -3 dB (table 36). Without the option the set has no
    /// `trimMode` and the configurations are counted as dropped, once.
    #[test]
    fn trim_mode_stream_keeps_the_configurations_of_the_first_payload() {
        use crate::oamd::vectors as V;
        let dir = std::env::temp_dir().join(format!("oadec-trim-sink-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let oamd = Oamd::parse(&V::trim_surround(6)).unwrap();
        let program = Program::from_oamd(&oamd);
        let run = |name: &str, trim_mode: Option<TrimMode>| {
            let opts = Options {
                trim_mode,
                ..sink_options(false)
            };
            let mut timeline = Timeline::new(false);
            let mut sink = open_sink_for(
                &dir,
                name,
                &program,
                48_000,
                &opts,
                Some(&oamd),
                &mut timeline,
                &Default::default(),
            )
            .unwrap();
            for at in [0, 1536] {
                timeline
                    .push(&oamd, at, 0, |e| sink.push_event(e).unwrap())
                    .unwrap();
            }
            let rows = [[0i32; 1]; 3072];
            sink.write_frames(rows.iter().map(|r| &r[..]), 1).unwrap();
            sink.finish(timeline.events).unwrap();
            let dropped = timeline
                .losses
                .count(oadec_spatial::LossKind::TrimConfigDropped);
            let atmos = std::fs::read_to_string(dir.join(format!("{name}.atmos"))).unwrap();
            (atmos, dropped, timeline.signalled_trim)
        };
        let block: String = [
            "    trimMode:",
            "      NoSurroundsNoHeights:",
            "        surroundTrim: -3",
        ]
        .map(|line| format!("{line}\n"))
        .concat();
        let block = block.as_str();
        let (atmos, dropped, signalled) = run("kept", Some(TrimMode::Stream));
        assert!(atmos.contains(block), "{atmos}");
        assert_eq!(dropped, 0);
        assert_eq!(signalled, declared_trim(&oamd));
        let (default, dropped, signalled) = run("default", None);
        assert!(!default.contains("trimMode"), "{default}");
        assert_eq!(dropped, 1);
        assert_eq!(signalled, None);
        assert_eq!(
            atmos.replace(block, "").replace("kept.", "default."),
            default
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// That a stream declares no warp mode is said by an object output, and
    /// by a render where it follows one (5.1, 2.0, 5.1.2, 5.1.4) that it
    /// reads the stream as warping; a render to a layout rendered as it is
    /// (7.1.4, 9.1.6, binaural) has no use for a mode and says nothing of it.
    /// The command line asks such a render for no mode since round 11, so
    /// only a caller of the library that asks for `stream` reaches the last
    /// case.
    #[test]
    fn only_an_output_that_uses_a_warp_mode_says_the_stream_has_none() {
        let said = |render: Option<&str>| {
            let opts = Options {
                render: render.map(|name| {
                    crate::render::RenderTo::speakers(
                        if name == "binaural" {
                            crate::render::virtual_layout()
                        } else {
                            oadec_render::layout(name).unwrap()
                        },
                        crate::output::PcmForm::of(crate::output::Container::Pcm),
                    )
                }),
                ..Options::default()
            };
            let mut out = Vec::new();
            note_no_warp_mode_for(&opts, "why", &mut out).unwrap();
            String::from_utf8(out).unwrap()
        };
        assert!(said(None).contains("an encoder will assume warping"));
        for name in ["5.1", "2.0", "5.1.2", "5.1.4"] {
            assert_eq!(
                said(Some(name)),
                "note: why, so the render reads it as warping; give --warp-mode a mode to choose\n",
                "{name}"
            );
        }
        for name in ["7.1.4", "9.1.6", "binaural"] {
            assert_eq!(said(Some(name)), "", "{name}");
        }
    }

    /// A render takes no split: it is refused before anything is read or
    /// made, as the CLI refuses it.
    #[test]
    fn a_render_takes_no_split() {
        let render = crate::render::RenderTo::speakers(
            oadec_render::layout("2.0").unwrap(),
            crate::output::PcmForm::of(crate::output::Container::Pcm),
        );
        let dir =
            std::env::temp_dir().join(format!("oadec-damf-split-render-{}", std::process::id()));
        let opts = Options {
            split: true,
            render: Some(render),
            ..Options::default()
        };
        let source = Source::file(&dir.join("absent.thd"));
        let e = write(&source, &dir.join("out"), &opts, &mut Vec::new()).unwrap_err();
        assert!(e.to_string().contains(SPLIT_IS_OBJECTS), "{e:#}");
        assert!(!dir.exists(), "nothing made");
    }

    /// The trim configurations an object output keeps by default are of a
    /// DAMF set: an ADM file and a render are given none (a render applies
    /// the stream's trims itself and takes no `--trim-mode`). The stream's
    /// warp mode is taken by the three where they use one: by a DAMF set,
    /// an ADM file and a render to 5.1, 2.0, 5.1.2 or 5.1.4, and not by one
    /// to a layout that follows none, 7.1.4 or binaural (round 11).
    #[test]
    fn the_stream_defaults_keep_the_trim_configurations_for_a_damf_set_only() {
        let speakers = |name: &str| {
            crate::render::RenderTo::speakers(
                oadec_render::layout(name).unwrap(),
                crate::output::PcmForm::of(crate::output::Container::Pcm),
            )
        };
        // what decides is the layout, and a binaural render's is this one
        let binaural = crate::render::RenderTo::speakers(
            crate::render::virtual_layout(),
            crate::output::PcmForm::of(crate::output::Container::Pcm),
        );
        for (adm, render, trim, warp) in [
            (false, None, Some(TrimMode::Stream), Some(Warp::Stream)),
            (true, None, None, Some(Warp::Stream)),
            (false, Some(speakers("5.1")), None, Some(Warp::Stream)),
            (false, Some(speakers("2.0")), None, Some(Warp::Stream)),
            (false, Some(speakers("5.1.2")), None, Some(Warp::Stream)),
            (false, Some(speakers("5.1.4")), None, Some(Warp::Stream)),
            (false, Some(speakers("7.1.4")), None, None),
            (false, Some(speakers("9.1.6")), None, None),
            (false, Some(binaural), None, None),
        ] {
            let at = format!("adm {adm}, {:?}", render.as_ref().map(|r| r.layout.name));
            let o = Options {
                adm,
                render,
                ..Options::default()
            }
            .with_stream_defaults();
            assert_eq!(o.trim_mode, trim, "{at}");
            assert_eq!(o.warp, warp, "{at}");
            // what the pass ahead of a TrueHD stream looks for
            assert_eq!(wants_whole(&o), warp.is_some(), "{at}");
            // a mode given is kept, by every output
            for given in [Warp::Normal, Warp::Stream] {
                let o = Options {
                    warp: Some(given),
                    ..o.clone()
                }
                .with_stream_defaults();
                assert_eq!(o.warp, Some(given), "{at}");
            }
        }
    }

    /// `--trim-mode` with an ADM BWF file is refused before a file is made:
    /// the ADM profile has no trim configurations to write them in.
    #[test]
    fn trim_mode_with_an_adm_file_is_refused() {
        use crate::oamd::vectors as V;
        let dir = std::env::temp_dir().join(format!("oadec-trim-adm-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let oamd = Oamd::parse(&V::trim_surround(6)).unwrap();
        let opts = Options {
            trim_mode: Some(TrimMode::Stream),
            ..sink_options(true)
        };
        let mut timeline = Timeline::new(false);
        let refused = open_sink_for(
            &dir,
            "a",
            &Program::from_oamd(&oamd),
            48_000,
            &opts,
            Some(&oamd),
            &mut timeline,
            &Default::default(),
        )
        .err()
        .expect("refused");
        assert_eq!(refused.to_string(), TRIM_MODE_IS_DAMF);
        assert!(!dir.join("a.wav").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// An ADM output asked for `--trim-mode` is refused before anything is
    /// read or made (round 8, review of stop 2, B4): by `write` for a TrueHD
    /// stream, and by `decode_objects` for either kind, so the directory of
    /// the output is not made.
    #[test]
    fn trim_mode_with_an_adm_file_is_refused_before_a_directory_is_made() {
        let dir = std::env::temp_dir().join(format!("oadec-trim-adm-dir-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("../oadec-cli/tests/fixtures");
        let opts = Options {
            adm: true,
            trim_mode: Some(TrimMode::Stream),
            ..Options::default()
        };
        let truehd = Source::file(&fixtures.join("authored-scene.mlp"));
        let refused = write(&truehd, &dir.join("x"), &opts, &mut Vec::new()).expect_err("refused");
        assert_eq!(refused.to_string(), TRIM_MODE_IS_DAMF);
        assert!(!dir.exists());
        for name in ["authored-scene.mlp", "authored-scene.ec3"] {
            let source = Source::file(&fixtures.join(name));
            let refused =
                crate::api::decode_objects(&source, &dir.join("x"), &opts, &mut Vec::new())
                    .expect_err("refused");
            assert_eq!(refused.to_string(), TRIM_MODE_IS_DAMF, "{name}");
            assert!(!dir.exists(), "{name}");
        }
    }

    /// The TrueHD object output under `--trim-mode stream` writes what the
    /// first whole payload declares (round 10; round 8 read the warp mode
    /// alone of it). The fixture's payloads carry no trim element: the set
    /// is the one written without the option, byte for byte, and nothing is
    /// said, as of an E-AC-3 stream whose first payload declares none.
    #[test]
    fn truehd_trim_mode_stream_of_a_stream_without_trims_writes_none() {
        let dir = std::env::temp_dir().join(format!("oadec-thd-trim-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let source = Source::file(
            &Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../oadec-cli/tests/fixtures/authored-scene.mlp"),
        );
        let run = |name: &str, trim_mode: Option<TrimMode>| {
            let opts = Options {
                trim_mode,
                ..Options::default()
            };
            let mut remarks = Vec::new();
            let written = write(&source, &dir.join(name), &opts, &mut remarks).unwrap();
            written.findings().unwrap();
            let atmos = std::fs::read_to_string(dir.join(format!("{name}.atmos"))).unwrap();
            let metadata = std::fs::read(dir.join(format!("{name}.atmos.metadata"))).unwrap();
            (String::from_utf8(remarks).unwrap(), atmos, metadata)
        };
        let (remarks, atmos, metadata) = run("stream", Some(TrimMode::Stream));
        assert!(!remarks.contains("trim configurations"), "{remarks}");
        assert!(!atmos.contains("trimMode"), "{atmos}");
        let (remarks, default, default_metadata) = run("default", None);
        assert!(!remarks.contains("trim configurations"), "{remarks}");
        assert_eq!(atmos.replace("stream.", "default."), default);
        assert_eq!(metadata, default_metadata);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A render whose write fails, or whose files fail to close, leaves no
    /// file: the one file or the mono file of each loudspeaker, failing as
    /// the system fails them, at a write once the buffer is full or at the
    /// close; whether the sink is finished, discarded or dropped.
    #[test]
    fn a_render_whose_write_fails_leaves_no_file() {
        let dir = std::env::temp_dir().join(format!("oadec-sink-fails-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let program = Program {
            beds: vec![vec![BedChannel::LFE]],
            isf_index: None,
            isf_objects: 0,
            dynamic_objects: 1,
        };
        let layout = crate::render::layout_named("2.0").unwrap();
        for split in [false, true] {
            for frames in [10, 400_000] {
                for end in ["finish", "drop"] {
                    let mut opts = sink_options(false);
                    opts.render = Some(crate::render::RenderTo::speakers(
                        layout,
                        crate::output::PcmForm {
                            split,
                            ..crate::output::PcmForm::of(crate::output::Container::Wav)
                        },
                    ));
                    let name = crate::output::FAILS_TO_WRITE;
                    let mut sink =
                        Sink::create(&dir, name, &program, 48_000, &opts, None, None).unwrap();
                    let rows = vec![[1000i32, -1000]; frames];
                    let wrote = sink.write_frames(rows.iter().map(|r| &r[..]), 2);
                    match (wrote.is_ok(), end) {
                        (true, "finish") => assert!(sink.finish(0).is_err()),
                        (true, _) => drop(sink),
                        (false, _) => assert_eq!(sink.discard(), Vec::<String>::new()),
                    }
                    let left: Vec<_> = std::fs::read_dir(&dir).unwrap().collect();
                    assert!(left.is_empty(), "{split} {frames} {end}: {left:?}");
                }
            }
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A DAMF set or an ADM file whose write fails, or whose closing does,
    /// leaves none of its files: the files fail as the system fails them,
    /// at a write once the buffer is full or at the close; whether the sink
    /// is finished, discarded or dropped.
    #[test]
    fn r11_p4_a_damf_or_adm_output_whose_write_fails_leaves_no_file() {
        let dir = std::env::temp_dir().join(format!("oadec-sink-objfails-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let program = Program {
            beds: vec![vec![BedChannel::LFE]],
            isf_index: None,
            isf_objects: 0,
            dynamic_objects: 1,
        };
        for adm in [false, true] {
            for frames in [10, 1_000_000] {
                for end in ["finish", "drop"] {
                    let opts = sink_options(adm);
                    let name = crate::output::FAILS_TO_WRITE;
                    let mut sink =
                        Sink::create(&dir, name, &program, 48_000, &opts, None, None).unwrap();
                    let rows = vec![[1000i32, -1000]; frames];
                    let wrote = sink.write_frames(rows.iter().map(|r| &r[..]), 2);
                    match (wrote.is_ok(), end) {
                        (true, "finish") => assert!(sink.finish(0).is_err()),
                        (true, _) => drop(sink),
                        (false, _) => assert_eq!(sink.discard(), Vec::<String>::new()),
                    }
                    let left: Vec<_> = std::fs::read_dir(&dir).unwrap().collect();
                    assert!(left.is_empty(), "adm {adm} {frames} {end}: {left:?}");
                }
            }
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// What a sink could not remove is handed over: by `discard`, of a DAMF
    /// set or an ADM file whose files it removes itself, and in the error
    /// of a `finish` whose close fails. A sink dropped says it on standard
    /// error, where no one could be told; the test runs itself in a process
    /// of its own to read what it says there.
    #[cfg(windows)]
    #[test]
    fn r12_p5_a_sink_hands_over_what_it_could_not_remove() {
        use crate::output::{held, not_taken_back_line};
        const CHILD: &str = "OADEC_R12_P5_SINK_DROPPED";
        let program = Program {
            beds: vec![vec![BedChannel::LFE]],
            isf_index: None,
            isf_objects: 0,
            dynamic_objects: 1,
        };
        let name = crate::output::FAILS_TO_WRITE;
        // the file held is one the sink made, beside the name it is for
        let open = |dir: &Path, kind: &str| {
            let opts = sink_options(kind == "adm");
            let sink = Sink::create(dir, name, &program, 48_000, &opts, None, None).unwrap();
            let kept = made_beside(dir).remove(0);
            let hold = held(&kept);
            (sink, kept, hold)
        };
        if let Some(dir) = std::env::var_os(CHILD) {
            let dir = PathBuf::from(dir);
            for kind in ["damf", "adm"] {
                let (mut sink, _kept, hold) = open(&dir.join(kind), kind);
                let rows = [[1000i32, -1000]; 10];
                sink.write_frames(rows.iter().map(|r| &r[..]), 2).unwrap();
                drop(sink);
                drop(hold);
            }
            return;
        }
        let dir = std::env::temp_dir().join(format!("oadec-sink-handed-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for (kind, frames) in [
            ("damf", 1_000_000),
            ("adm", 1_000_000),
            ("damf", 10),
            ("adm", 10),
        ] {
            let sub = dir.join(format!("{kind}{frames}"));
            std::fs::create_dir_all(&sub).unwrap();
            let (mut sink, kept, hold) = open(&sub, kind);
            let rows = vec![[1000i32, -1000]; frames];
            let lines = match sink.write_frames(rows.iter().map(|r| &r[..]), 2) {
                Err(_) => sink.discard(),
                Ok(()) => crate::output::not_taken_back(&sink.finish(0).unwrap_err()),
            };
            assert_eq!(lines.len(), 1, "{kind} {frames}: {lines:?}");
            for line in &lines {
                assert!(line.starts_with(&not_taken_back_line(&kept)), "{lines:?}");
            }
            drop(hold);
            assert!(kept.exists());
        }
        std::fs::remove_dir_all(&dir).unwrap();
        // dropped
        std::fs::create_dir_all(dir.join("damf")).unwrap();
        std::fs::create_dir_all(dir.join("adm")).unwrap();
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "damf::tests::r12_p5_a_sink_hands_over_what_it_could_not_remove",
                "--nocapture",
                "--test-threads=1",
            ])
            .env(CHILD, &dir)
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "{said}");
        for kind in ["damf", "adm"] {
            let left = made_beside(&dir.join(kind));
            let [kept] = &left[..] else {
                panic!("{kind}: {left:?}");
            };
            assert_eq!(
                said.matches(&not_taken_back_line(kept)).count(),
                1,
                "{kind}: {said}"
            );
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The files a sink made in `dir` that do not have their names yet.
    fn made_beside(dir: &Path) -> Vec<PathBuf> {
        let mut made: Vec<PathBuf> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| {
                let name = p.file_name().unwrap().to_string_lossy();
                name.starts_with(".oadec-") && !name.contains("-old-")
            })
            .collect();
        made.sort();
        made
    }

    /// The sets that a refused stream or a failed write takes away go with
    /// the files made for them and with nothing else: what is at their names,
    /// put there before or meanwhile, stays, and nothing is taken twice.
    #[test]
    fn r14_p1_rollback_does_not_remove_what_is_at_the_names_of_the_sets() {
        let dir = std::env::temp_dir().join(format!("oadec-set-replaced-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir(&dir).unwrap();
        let program = Program {
            beds: vec![vec![BedChannel::LFE]],
            isf_index: None,
            isf_objects: 0,
            dynamic_objects: 1,
        };
        for failed in [false, true] {
            let mut sets = Sets::new(false);
            for name in ["a", "a.002"] {
                let opts = sink_options(false);
                let mut sink =
                    Sink::create(&dir, name, &program, 48_000, &opts, None, None).unwrap();
                sink.write_frames([[1i32, 2]].iter().map(|r| &r[..]), 2)
                    .unwrap();
                let done = sets.finish(sink, &mut Timeline::new(false)).unwrap();
                sets.done.push(done);
            }
            sets.failed = failed;
            assert_eq!(made_beside(&dir).len(), 6);
            std::fs::write(dir.join("a.atmos"), b"another").unwrap();
            let lines = if failed {
                let guard = crate::output::OutputGuard::default();
                sets.given_up(None, &mut Timeline::new(false), &guard)
            } else {
                sets.discard()
            };
            assert_eq!(lines, Vec::<String>::new());
            assert_eq!(sets.discard(), Vec::<String>::new());
            assert_eq!(std::fs::read(dir.join("a.atmos")).unwrap(), b"another");
            assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// A set of which a file cannot be written as it is closed takes the sets
    /// closed before it away with it: none is kept as partial, as they are
    /// where the input fails. A file that cannot be removed is said.
    #[test]
    fn r19_p2_a_set_that_cannot_be_closed_takes_the_sets_before_it_away() {
        let dir = std::env::temp_dir().join(format!("oadec-set-unclosed-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir(&dir).unwrap();
        let program = Program {
            beds: vec![vec![BedChannel::LFE]],
            isf_index: None,
            isf_objects: 0,
            dynamic_objects: 1,
        };
        let sink = |name: &str| {
            let opts = sink_options(false);
            let mut sink = Sink::create(&dir, name, &program, 48_000, &opts, None, None).unwrap();
            sink.write_frames([[1i32, 2]].iter().map(|r| &r[..]), 2)
                .unwrap();
            sink
        };
        for held in [false, cfg!(windows)] {
            let mut sets = Sets::new(false);
            let done = sets.finish(sink("a"), &mut Timeline::new(false)).unwrap();
            sets.done.push(done);
            let first = made_beside(&dir).remove(0);
            #[cfg(windows)]
            let hold = held.then(|| crate::output::held(&first));
            let failing = sink(&format!("a.002.{}", crate::output::FAILS_TO_WRITE));
            let guard = crate::output::OutputGuard::default();
            let lines = sets.given_up(Some(failing), &mut Timeline::new(false), &guard);
            #[cfg(windows)]
            drop(hold);
            let left: Vec<_> = std::fs::read_dir(&dir)
                .unwrap()
                .map(|e| e.unwrap().path())
                .collect();
            if held {
                assert_eq!(left, std::slice::from_ref(&first), "{lines:?}");
                let said = format!("warning: {} could not be taken back", first.display());
                assert_eq!(lines.len(), 1, "{lines:?}");
                assert!(lines[0].starts_with(&said), "{lines:?}");
                std::fs::remove_file(first).unwrap();
            } else {
                assert!(left.is_empty(), "{left:?}");
                assert_eq!(lines, Vec::<String>::new());
            }
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// A DAMF set, an ADM file or a render whose write fails, or whose
    /// closing does, names the file in the error, as a file that cannot be
    /// made is named: the audio file of a DAMF set, the ADM file, the file
    /// of the render (named as given).
    #[test]
    fn r11_p9_a_failed_write_of_an_object_output_names_its_file() {
        let dir = std::env::temp_dir().join(format!("oadec-sink-named-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let program = Program {
            beds: vec![vec![BedChannel::LFE]],
            isf_index: None,
            isf_objects: 0,
            dynamic_objects: 1,
        };
        let name = crate::output::FAILS_TO_WRITE;
        let layout = crate::render::layout_named("2.0").unwrap();
        for (kind, file) in [
            ("damf", format!("{name}.atmos.audio")),
            ("adm", format!("{name}.wav")),
            ("render", name.to_string()),
        ] {
            for frames in [10, 1_000_000] {
                let mut opts = sink_options(kind == "adm");
                if kind == "render" {
                    opts.render = Some(crate::render::RenderTo::speakers(
                        layout,
                        crate::output::PcmForm::of(crate::output::Container::Wav),
                    ));
                }
                let mut sink =
                    Sink::create(&dir, name, &program, 48_000, &opts, None, None).unwrap();
                let rows = vec![[1000i32, -1000]; frames];
                let said = match sink.write_frames(rows.iter().map(|r| &r[..]), 2) {
                    Err(e) => {
                        sink.discard();
                        e.to_string()
                    }
                    Ok(()) => format!("{:#}", sink.finish(0).unwrap_err()),
                };
                let want = format!("writing {}: ", dir.join(&file).display());
                assert!(said.contains(&want), "{kind} {frames}: {said}");
                let left: Vec<_> = std::fs::read_dir(&dir).unwrap().collect();
                assert!(left.is_empty(), "{kind} {frames}: {left:?}");
            }
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A render that is refused after samples were written leaves the file
    /// that was there and nothing beside it; one dropped, as a decode that
    /// could not go on drops it, is kept as partial; one of a decode that
    /// stopped is partial and says so; one that is finished takes the name.
    #[test]
    fn r19_p1_a_render_takes_its_name_only_when_it_is_whole() {
        let dir = std::env::temp_dir().join(format!("oadec-sink-staged-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let program = Program {
            beds: vec![vec![BedChannel::LFE]],
            isf_index: None,
            isf_objects: 0,
            dynamic_objects: 1,
        };
        let layout = crate::render::layout_named("2.0").unwrap();
        let (path, partial) = (dir.join("r.wav"), dir.join("r.partial.wav"));
        for (frames, end, whole, kept) in [
            (5000, "discard", false, false),
            (5000, "drop", false, true),
            (0, "drop", false, false),
            (5000, "stop", false, true),
            (5000, "finish", true, false),
        ] {
            std::fs::write(&path, b"old").unwrap();
            let mut opts = sink_options(false);
            opts.render = Some(crate::render::RenderTo::speakers(
                layout,
                crate::output::PcmForm::of(crate::output::Container::Wav),
            ));
            let mut sink =
                Sink::create(&dir, "r.wav", &program, 48_000, &opts, None, None).unwrap();
            let rows = vec![[1000i32, -1000]; frames];
            sink.write_frames(rows.iter().map(|r| &r[..]), 2).unwrap();
            match end {
                "discard" => assert_eq!(sink.discard(), Vec::<String>::new()),
                "drop" => drop(sink),
                _ => {
                    if end == "stop" {
                        sink.ends_early(crate::output::Cut::Layout);
                    }
                    let done = sink.finish(0).unwrap();
                    let at = if whole { &path } else { &partial };
                    assert_eq!((&done.shown, &done.files[..]), (at, &[at.clone()][..]));
                    let said = done.said.iter().any(|line| line.contains("r.partial.wav"));
                    assert_eq!(said, !whole, "{:?}", done.said);
                }
            }
            let at = format!("{end} after {frames}");
            assert_eq!(std::fs::read(&path).unwrap() != b"old", whole, "{at}");
            assert_eq!(partial.exists(), kept, "{at}");
            let _ = std::fs::remove_file(&partial);
            assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1, "{at}");
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A render of a stream read as it arrives that cannot be read further is
    /// kept as partial, and the file that was there stays, whichever codec the
    /// objects come in.
    #[test]
    fn r19_p1_a_render_of_input_that_breaks_off_is_partial() {
        struct Breaks(std::io::Cursor<Vec<u8>>);
        impl std::io::Read for Breaks {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                match self.0.read(buf)? {
                    0 => Err(io::Error::other("the line is gone")),
                    n => Ok(n),
                }
            }
        }
        for name in ["authored-scene.mlp", "authored-scene.ec3"] {
            let dir = std::env::temp_dir().join(format!("oadec-breaks-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let scene = std::fs::read(
                Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("../oadec-cli/tests/fixtures")
                    .join(name),
            )
            .unwrap();
            // more than the head of a stream, which is read before the output
            // is opened
            let input = Breaks(std::io::Cursor::new(scene));
            let source = Source::once("a pipe", input).unwrap();
            let out = dir.join("r.wav");
            std::fs::write(&out, b"old").unwrap();
            let mut opts = sink_options(false);
            opts.render = Some(crate::render::RenderTo::speakers(
                crate::render::layout_named("2.0").unwrap(),
                crate::output::PcmForm::of(crate::output::Container::Wav),
            ));
            let e = if name.ends_with("ec3") {
                crate::eac3_objects::write(&source, &out, &opts, &mut io::sink()).err()
            } else {
                write(&source, &out, &opts, &mut io::sink()).err()
            };
            let e = e.unwrap_or_else(|| panic!("{name}: it ended well"));
            assert!(
                format!("{e:#}").contains("the line is gone"),
                "{name}: {e:#}"
            );
            assert_eq!(std::fs::read(&out).unwrap(), b"old", "{name}");
            let kept = dir.join("r.partial.wav");
            assert!(kept.metadata().unwrap().len() > 100_000, "{name}");
            // and the error says where
            let line = partial_line(&[&kept]);
            assert_eq!(crate::output::not_taken_back(&e), [line], "{name}");
            assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2, "{name}");
            std::fs::remove_dir_all(&dir).unwrap();
        }
    }

    /// Loss reports that fail together are said in the error, each that stays:
    /// where one cannot be written or made, and where one cannot have its name.
    /// Only Windows keeps a file that is open.
    #[cfg(windows)]
    #[test]
    fn r19_loss_reports_that_stay_are_said_in_the_error() {
        use crate::output::{FAILS_TO_WRITE, NewFile, OutputGuard, held, not_taken_back_line};
        for bad in [FAILS_TO_WRITE, "a folder", "unmade"] {
            let dir = temp_dir("loss-stays");
            let mut stay = Vec::new();
            let reports: Vec<_> = [bad, "good"]
                .map(|name| {
                    let path = dir.join(name);
                    let mut file = NewFile::create(&path, OutputGuard::default()).unwrap();
                    let _ = file.write_all(b"a report");
                    (path, file)
                })
                .into();
            if bad != "a folder" {
                for new in std::fs::read_dir(&dir).unwrap() {
                    let new = new.unwrap().path();
                    stay.push((held(&new), not_taken_back_line(&new)));
                }
            } else {
                std::fs::create_dir(dir.join(bad)).unwrap();
            }
            let made = match bad {
                "unmade" => Err(anyhow::anyhow!("the third was not made")),
                _ => Ok(()),
            };
            let e = finish_loss_reports(made, reports).unwrap_err();
            let lines = crate::output::not_taken_back(&e);
            assert_eq!(lines.len(), stay.len(), "{lines:?}");
            for (_, line) in &stay {
                let said = lines.iter().filter(|l| l.starts_with(line)).count();
                assert_eq!(said, 1, "{line}: {lines:?}");
            }
            assert_eq!(dir.join("good").exists(), stay.is_empty());
            drop(stay);
            std::fs::remove_dir_all(&dir).unwrap();
        }
    }

    /// The line of an output of a decode that could not go on, kept as `files`.
    fn partial_line(files: &[impl AsRef<Path>]) -> String {
        let names: Vec<_> = files
            .iter()
            .map(|f| f.as_ref().display().to_string())
            .collect();
        format!(
            "warning: the output is partial (the decode could not go on): {}",
            names.join(" ")
        )
    }

    /// The names of the files of `dir` that hold anything but `old`.
    fn new_files(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|f| f.unwrap().path())
            .filter(|path| std::fs::read(path).unwrap() != b"old")
            .map(|path| path.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    /// An ADM file and a DAMF set take their names as a render does: a
    /// refused one leaves the old files alone, one that could not go on or
    /// that stopped is beside them, and one that is finished replaces them. A
    /// set without its audio that could not go on is not kept.
    #[test]
    fn r19_p2_an_object_output_takes_its_names_only_when_it_is_whole() {
        let program = Program {
            beds: vec![vec![BedChannel::LFE]],
            isf_index: None,
            isf_objects: 0,
            dynamic_objects: 1,
        };
        let set = ["", ".audio", ".metadata"];
        for (kind, whole) in [
            ("adm", vec!["o.wav".to_string()]),
            ("damf", set.map(|end| format!("o.atmos{end}")).to_vec()),
            (
                "metadata",
                vec!["o.atmos".into(), "o.atmos.metadata".into()],
            ),
        ] {
            let partial: Vec<String> = whole
                .iter()
                .map(|n| n.replacen("o.", "o.partial.", 1))
                .collect();
            for (frames, end, want) in [
                (5000, "discard", &[][..]),
                (5000, "drop", &partial[..]),
                (0, "drop", &[]),
                (5000, "stop", &partial),
                (0, "stop", &[]),
                (5000, "finish", &whole),
                (0, "finish", &whole),
            ] {
                let at = format!("{kind}: {end} after {frames}");
                let dir = temp_dir("sink-objects");
                for name in ["o.wav", "o.atmos", "o.atmos.audio", "o.atmos.metadata"] {
                    std::fs::write(dir.join(name), b"old").unwrap();
                }
                let opts = Options {
                    metadata_only: kind == "metadata",
                    ..sink_options(kind == "adm")
                };
                let mut sink =
                    Sink::create(&dir, "o", &program, 48_000, &opts, None, None).unwrap();
                let rows = vec![[1000i32, -1000]; frames];
                if kind != "metadata" {
                    sink.write_frames(rows.iter().map(|r| &r[..]), 2).unwrap();
                }
                assert!(
                    new_files(&dir).iter().all(|n| n.starts_with(".oadec-")),
                    "{at}"
                );
                let mut want = want.to_vec();
                match end {
                    "discard" => assert_eq!(sink.discard(), Vec::<String>::new()),
                    "drop" => {
                        drop(sink);
                        if kind == "metadata" {
                            want.clear();
                        }
                    }
                    _ => {
                        if end == "stop" {
                            sink.ends_early(crate::output::Cut::Layout);
                        }
                        let done = if kind == "metadata" {
                            sink.finish_metadata(0, frames as u64).unwrap()
                        } else {
                            sink.finish(0).unwrap()
                        };
                        let files: Vec<PathBuf> = done.files.clone();
                        let mut names: Vec<String> = files
                            .iter()
                            .map(|f| f.file_name().unwrap().to_string_lossy().into_owned())
                            .collect();
                        names.sort();
                        assert_eq!(names, want, "{at}");
                        for name in &want {
                            let said = done.said.iter().any(|line| line.contains(name.as_str()));
                            assert_eq!(said, end == "stop", "{at}: {:?}", done.said);
                        }
                    }
                }
                assert_eq!(new_files(&dir), want, "{at}");
                std::fs::remove_dir_all(&dir).unwrap();
            }
        }
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("oadec-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// The object state and place of the `k`th event of the sink tests.
    fn spooled_event(k: u64, x: f32) -> Event {
        Event {
            id: 10,
            sample_pos: k * 100,
            state: oadec_spatial::ElementState::Object(oadec_spatial::program::ObjectState {
                active: true,
                pos: [x, k as f32 / 100.0, 0.0],
                snap: false,
                elevation: true,
                zones: 0,
                size: [0.0; 3],
                importance: 1.0,
                gain: oadec_emdf::oamd::Gain::Db(0),
                ramp: 250,
                trim_bypass: false,
                screen_factor: 0.0,
                depth_factor: 0.25,
            }),
            previous: None,
        }
    }

    /// An ADM file whose events the system will not keep fails as a file that
    /// cannot be written does, names the file and leaves nothing: at the event
    /// where the spool cannot be made or written, and as the file is closed
    /// where it cannot be read.
    #[test]
    fn r21_p2_an_adm_file_whose_events_are_not_kept_leaves_no_file() {
        let dir = temp_dir("sink-spool-refused");
        let program = Program {
            beds: vec![vec![BedChannel::LFE]],
            isf_index: None,
            isf_objects: 0,
            dynamic_objects: 1,
        };
        for (name, doing, at_once) in [
            ("spool-not-made", "making a spool file in ", true),
            ("spool-not-written", "writing the spool file ", true),
            ("spool-not-read", "reading the spool file ", false),
        ] {
            for end in ["finish", "drop"] {
                let opts = sink_options(true);
                let mut sink =
                    Sink::create(&dir, name, &program, 48_000, &opts, None, None).unwrap();
                sink.write_frames([[1i32, 2]; 500].iter().map(|r| &r[..]), 2)
                    .unwrap();
                let pushed = (0..4000).try_for_each(|k| sink.push_event(&spooled_event(k, 0.5)));
                assert_eq!(pushed.is_err(), at_once, "{name}");
                let said = match (pushed, end) {
                    (_, "drop") => {
                        // not whole, and not kept as partial either
                        drop(sink);
                        None
                    }
                    (Err(e), _) => {
                        assert_eq!(sink.discard(), Vec::<String>::new());
                        let e = anyhow::Error::from(e);
                        assert!(is_failed_write(&e), "{e:#}");
                        Some(e)
                    }
                    (Ok(()), _) => Some(sink.finish(4000).unwrap_err()),
                };
                if let Some(e) = said {
                    let said = format!("{e:#}");
                    let file = dir.join(format!("{name}.wav"));
                    assert!(
                        said.contains(&format!("writing {}: {doing}", file.display())),
                        "{said}"
                    );
                }
                assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0, "{name} {end}");
            }
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The parts of a split output are written side by side with the same
    /// element ids, and each has its own events and no others.
    #[test]
    fn r21_p2_the_parts_of_an_adm_output_have_events_of_their_own() {
        let dir = temp_dir("sink-spool-parts");
        let program = Program {
            beds: vec![vec![BedChannel::LFE]],
            isf_index: None,
            isf_objects: 0,
            dynamic_objects: 1,
        };
        let write = |names: &[&str]| {
            let mut sinks: Vec<(f32, Sink)> = names
                .iter()
                .map(|name| {
                    let opts = sink_options(true);
                    let sink =
                        Sink::create(&dir, name, &program, 48_000, &opts, None, None).unwrap();
                    (if name.starts_with('a') { -0.25 } else { 0.75 }, sink)
                })
                .collect();
            for k in 0..40 {
                for (x, sink) in &mut sinks {
                    sink.push_event(&spooled_event(k, *x)).unwrap();
                    sink.write_frames([[1i32, 2]; 100].iter().map(|r| &r[..]), 2)
                        .unwrap();
                }
            }
            let written = sinks.into_iter().map(|(_, sink)| {
                let path = sink.finish(40).unwrap().shown;
                let bytes = std::fs::read(&path).unwrap();
                std::fs::remove_file(path).unwrap();
                bytes
            });
            written.collect::<Vec<_>>()
        };
        let parts = write(&["a.spool-at-once", "b.spool-at-once"]);
        assert!(parts[0] != parts[1]);
        // the same as each alone, its events in memory
        assert!(parts[0] == write(&["a"])[0]);
        assert!(parts[1] == write(&["b"])[0]);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// An object output of a stream that cannot be read further is partial,
    /// as a render is: every set of it, whichever codec the objects come in;
    /// one without its audio is not kept. The files that were there stay.
    #[test]
    fn r19_p2_an_object_output_of_input_that_breaks_off_is_partial() {
        struct Breaks(std::io::Cursor<Vec<u8>>);
        impl std::io::Read for Breaks {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                match self.0.read(buf)? {
                    0 => Err(io::Error::other("the line is gone")),
                    n => Ok(n),
                }
            }
        }
        let gap = [
            "authored-scene.mlp",
            "truehd-20-44k.thd",
            "authored-scene.mlp",
        ];
        for (stream, kind) in [
            (&gap[..1], "damf"),
            (&gap[..1], "coded bed"),
            (&gap[..1], "adm"),
            (&gap[..1], "metadata"),
            (&gap[..], "split"),
            (&["authored-scene.ec3"], "damf"),
            (&["authored-scene.ec3"], "coded bed"),
            (&["authored-scene.ec3"], "adm"),
        ] {
            let at = format!("{stream:?} {kind}");
            let dir = temp_dir("objects-break");
            let old = ["o.wav", "o.atmos", "o.atmos.audio", "o.atmos.metadata"];
            for name in old {
                std::fs::write(dir.join(name), b"old").unwrap();
            }
            let bytes: Vec<u8> = stream.iter().flat_map(|name| fixture_bytes(name)).collect();
            let source = Source::once("a pipe", Breaks(std::io::Cursor::new(bytes))).unwrap();
            let opts = Options {
                metadata_only: kind == "metadata",
                bed_conform: kind != "coded bed",
                split: kind == "split",
                adm: kind == "adm",
                ..Options::default()
            };
            let out = dir.join("o");
            let e = if stream[0].ends_with("ec3") {
                crate::eac3_objects::write(&source, &out, &opts, &mut io::sink()).err()
            } else {
                write(&source, &out, &opts, &mut io::sink()).err()
            };
            let e = e.unwrap_or_else(|| panic!("{at}: it ended well"));
            assert!(format!("{e:#}").contains("the line is gone"), "{at}: {e:#}");
            let mut want = match kind {
                "adm" => vec!["o.partial.wav"],
                "metadata" => vec![],
                _ => vec![
                    "o.partial.atmos",
                    "o.partial.atmos.audio",
                    "o.partial.atmos.metadata",
                ],
            };
            if kind == "split" {
                want.extend([
                    "o.002.partial.atmos",
                    "o.002.partial.atmos.audio",
                    "o.002.partial.atmos.metadata",
                ]);
            }
            // the error says where each set is, its header first
            let sets: Vec<String> = want
                .chunks(3)
                .map(|set| {
                    let order = [0, 2, 1].into_iter().filter_map(|k| set.get(k));
                    partial_line(&order.map(|name| dir.join(name)).collect::<Vec<_>>())
                })
                .collect();
            assert_eq!(crate::output::not_taken_back(&e), sets, "{at}");
            want.sort_unstable();
            assert_eq!(new_files(&dir), want, "{at}: {e:#}");
            // and the record of the run has them, with their length in seconds
            let told = source.record().delivery();
            let status = if want.is_empty() {
                crate::integrity::DeliveryStatus::Failed
            } else {
                crate::integrity::DeliveryStatus::Partial
            };
            assert_eq!(told.status, status, "{at}");
            assert_eq!(told.files.len(), want.len(), "{at}");
            assert_eq!(told.samples > 0, !want.is_empty(), "{at}");
            let seconds = told.samples as f64 / 48_000.0;
            assert!((told.seconds - seconds).abs() < 1e-9, "{at}: {told:?}");
            for name in old {
                assert_eq!(
                    std::fs::read(dir.join(name)).unwrap(),
                    b"old",
                    "{at}: {name}"
                );
            }
            for name in want.iter().filter(|name| name.ends_with(".atmos")) {
                let header = std::fs::read_to_string(dir.join(name)).unwrap();
                assert!(
                    header.contains(&format!(" metadata: {name}.metadata\n")),
                    "{header}"
                );
                assert!(
                    header.contains(&format!(" audio: {name}.audio\n")),
                    "{header}"
                );
            }
            std::fs::remove_dir_all(&dir).unwrap();
        }
    }

    /// A sink dropped before `finish` -- an error, or a decode that stopped
    /// part way -- finishes its files, so they describe the samples they hold.
    /// An ADM file used to be left with a RIFF size and a `data` size of zero
    /// over every sample written, and the CAF of a DAMF set with the "size
    /// unknown" of a file still being streamed.
    #[test]
    fn a_dropped_sink_finishes_its_files() {
        let dir = std::env::temp_dir().join(format!("oadec-sink-drop-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let program = Program {
            beds: vec![vec![BedChannel::LFE]],
            isf_index: None,
            isf_objects: 0,
            dynamic_objects: 1,
        };
        let rows = [[1i32, -1]; 5];
        let pcm_bytes = 5 * 2 * 3;

        let mut sink = Sink::create(
            &dir,
            "d",
            &program,
            48_000,
            &sink_options(false),
            None,
            None,
        )
        .unwrap();
        sink.write_frames(rows.iter().map(|r| &r[..]), 2).unwrap();
        drop(sink);
        let caf = std::fs::read(dir.join("d.partial.atmos.audio")).unwrap();
        assert_eq!(&caf[52..56], b"data");
        assert_eq!(
            i64::from_be_bytes(caf[56..64].try_into().unwrap()),
            4 + pcm_bytes,
            "the CAF data size covers the edit count and the samples"
        );

        let mut sink =
            Sink::create(&dir, "a", &program, 48_000, &sink_options(true), None, None).unwrap();
        sink.write_frames(rows.iter().map(|r| &r[..]), 2).unwrap();
        drop(sink);
        let wav = std::fs::read(dir.join("a.partial.wav")).unwrap();
        assert_eq!(
            u64::from(u32::from_le_bytes(wav[4..8].try_into().unwrap())),
            wav.len() as u64 - 8,
            "the RIFF size covers the file"
        );
        let data = wav
            .windows(4)
            .position(|w| w == b"data")
            .expect("a data chunk");
        assert_eq!(
            i64::from(u32::from_le_bytes(
                wav[data + 4..data + 8].try_into().unwrap()
            )),
            pcm_bytes,
            "the data size covers the samples"
        );
        assert!(
            wav.windows(4).any(|w| w == b"axml"),
            "the metadata chunks were written"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The units of `stream`, as a walk over it hands them out.
    fn units_in(stream: Vec<u8>) -> Vec<oadec_truehd::Unit> {
        let mut units = Vec::new();
        input::for_each_unit(&Source::memory("s", stream), |unit| {
            units.push(unit);
            Ok(())
        })
        .unwrap();
        units
    }

    /// The bytes of the fixture `name`.
    fn fixture_bytes(name: &str) -> Vec<u8> {
        std::fs::read(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../oadec-cli/tests/fixtures")
                .join(name),
        )
        .unwrap()
    }

    /// Round 10 (R2): a stream read once holds its units while the pass
    /// ahead reads them, and the pass reads what it reads of a file of the
    /// same bytes, as many units: of a stream with metadata, and of one
    /// without, which it reads for a second, and to the end where the first
    /// whole payload is wanted. Every unit it read is held, to be decoded.
    #[test]
    fn the_hold_reads_what_a_pass_over_the_file_reads() {
        let stream = fixture_bytes("authored-scene.mlp");
        let bare = without_metadata(&stream);
        let warp = Options {
            warp: Some(Warp::Stream),
            ..sink_options(false)
        };
        for (name, bytes, opts) in [
            ("metadata", &stream, &sink_options(false)),
            ("metadata, warp", &stream, &warp),
            ("none", &bare, &sink_options(false)),
            ("none, warp", &bare, &warp),
        ] {
            let expected = read_ahead_of(&Source::memory("s", bytes.clone()), opts);
            let units = units_in(bytes.clone());
            let mut hold = Hold::new(AheadPass::new(opts, wants_whole(opts)), HOLD_BYTES);
            let mut over = None;
            for unit in &units {
                if let Held::Over(ahead) = hold.take(unit) {
                    over = Some(*ahead);
                    break;
                }
            }
            // a pass that reads to the end is over where the stream ends
            let got = over.unwrap_or_else(|| std::mem::take(&mut hold.pass.ahead));
            assert_eq!(got.first, expected.first, "{name}");
            assert_eq!(got.whole, expected.whole, "{name}");
            assert_eq!(got.units, expected.units, "{name}");
            assert!(!got.capped, "{name}");
            assert_eq!(hold.units.len() as u64, got.units, "{name}");
            assert_eq!(
                hold.bytes,
                hold.units.iter().map(|u| u.bytes.len()).sum::<usize>(),
                "{name}"
            );
        }
    }

    /// Round 10 (G8c R1): a first payload that moves an element of the
    /// programme of the major sync ends the pass ahead where it is read, whole
    /// or of as many elements: the stream is refused there, and the first whole
    /// payload, wanted here, would name nothing. One that agrees and is not
    /// whole leaves the pass looking for the first whole one. One that is not
    /// whole and of another number of elements says nothing of the programme
    /// (round 21, P8a), and moves none.
    #[test]
    fn a_first_payload_that_moves_an_element_ends_the_pass_ahead() {
        let stale = Oamd::parse(&ka10_payload(1, true)).unwrap();
        let whole = Oamd::parse(&ka10_payload(1, false)).unwrap();
        assert!(!is_whole(&stale) && is_whole(&whole));
        let agrees = Program::from_oamd(&stale);
        let more = Program {
            beds: vec![vec![BedChannel::LFE]],
            ..agrees.clone()
        };
        let mut moved = more.clone();
        moved.dynamic_objects -= 1;
        assert_eq!(moved.elements(), agrees.elements());
        let warp = Options {
            warp: Some(Warp::Stream),
            ..sink_options(false)
        };
        for (first, sync, taken, refused) in [
            (&stale, &agrees, true, false),
            (&stale, &moved, true, true),
            (&stale, &more, false, false),
            (&whole, &more, true, true),
        ] {
            let mut pass = AheadPass::new(&warp, wants_whole(&warp));
            pass.sync = Some(sync.clone());
            pass.met(first.clone(), false);
            assert_eq!(pass.ahead.first.is_some(), taken, "{sync:?}");
            assert_eq!(pass.reads_on(), !refused, "{sync:?}");
        }
    }

    /// The pass ahead takes for the first payload the one the timeline does,
    /// and for the first whole one the first of that programme: what is
    /// refused is neither, however whole it is.
    #[test]
    fn r21_p8a_the_pass_ahead_takes_the_payloads_the_timeline_does() {
        let of = |stale: bool, more: usize, objects: bool| {
            let mut oamd = Oamd::parse(&ka10_payload(1, stale)).unwrap();
            oamd.program.dynamic_objects += more;
            if !objects {
                oamd.elements.remove(0);
            }
            oamd
        };
        let next = of(false, 0, true);
        let warp = Options {
            warp: Some(Warp::Stream),
            ..sink_options(false)
        };
        let begun = || {
            let mut pass = AheadPass::new(&warp, true);
            pass.sync = Some(Program::from_oamd(&next));
            pass
        };
        for broken in [of(true, 1, true), of(false, 1, false), of(false, 0, false)] {
            let mut pass = begun();
            pass.met(broken, false);
            assert!(pass.ahead.first.is_none() && pass.ahead.whole.is_none());
            assert!(!pass.refused && pass.reads_on());
            pass.met(next.clone(), false);
            assert_eq!(pass.ahead.first, Some(next.clone()));
            assert_eq!(pass.ahead.whole, Some(next.clone()));
            assert!(!pass.reads_on());
        }
        // the first of the programme is not whole, and the first whole one is
        // of another: the one after it is looked for, past the first second too
        for past in [false, true] {
            let mut pass = begun();
            pass.met(of(true, 0, true), false);
            pass.met(of(false, 1, true), past);
            assert!(pass.ahead.first.is_some() && pass.ahead.whole.is_none());
            pass.met(next.clone(), past);
            assert_eq!(pass.ahead.whole, Some(next.clone()));
        }
    }

    /// A set can begin at a unit without a major sync, where the clock alone is
    /// followed: the programme is that of the first that comes, and up to it a
    /// payload is taken where it is whole.
    #[test]
    fn r21_p8a_the_pass_ahead_looks_for_the_first_major_sync() {
        let units = units_in(fixture_bytes("authored-scene.mlp"));
        let begins = |unit: &oadec_truehd::Unit| {
            let parsed = AccessUnit::parse(&unit.bytes, None).ok();
            parsed.and_then(|(au, _)| au.major_sync)
        };
        let later = (units.iter().skip(1))
            .position(|unit| begins(unit).is_some())
            .unwrap()
            + 1;
        let sync = begins(&units[later]).unwrap();
        let options = Options {
            metadata_only: true,
            ..sink_options(false)
        };
        let mut pass = AheadPass::new(&options, true);
        for unit in &units[1..later] {
            assert!(pass.take(unit) && pass.sync.is_none());
        }
        let mut stale = Oamd::parse(&ka10_payload(1, true)).unwrap();
        pass.met(stale.clone(), false);
        assert!(pass.ahead.first.is_none());
        pass.take(&units[later]);
        assert_eq!(pass.sync, program_from_major_sync(&sync).ok());
        // and with it, one of another count that is not whole is none
        let mut pass = AheadPass::new(&options, true);
        pass.sync = program_from_major_sync(&sync).ok();
        stale.program.dynamic_objects = pass.sync.as_ref().unwrap().elements() + 1;
        pass.met(stale, false);
        assert!(pass.ahead.first.is_none());
    }

    /// The programme the pass ahead judges the first payload by is that of
    /// the first major sync of the stream, which the output is laid out by;
    /// the fixture's first payload agrees with it.
    #[test]
    fn the_pass_ahead_judges_by_the_first_major_sync() {
        let units = units_in(fixture_bytes("authored-scene.mlp"));
        let mut pass = AheadPass::new(&sink_options(false), false);
        assert!(
            !pass.take(&units[0]),
            "the first unit has the first payload"
        );
        let (au, _) = AccessUnit::parse(&units[0].bytes, None).unwrap();
        let sync = program_from_major_sync(au.major_sync.as_ref().unwrap()).unwrap();
        assert_eq!(pass.sync, Some(sync));
        assert!(pass.ahead.first.is_some() && !pass.refused);
    }

    /// Where the first whole payload is wanted and none comes, a stream read
    /// once is held to the cap, and then given up on, said as such; under
    /// the cap it is held to its end. The cap counts the units' bytes and
    /// [`UNIT_COST`] for each (round 11, review İ7b R3).
    #[test]
    fn the_hold_gives_up_past_its_cap() {
        let units = units_in(without_metadata(&fixture_bytes("authored-scene.mlp")));
        let warp = Options {
            warp: Some(Warp::Stream),
            ..sink_options(false)
        };
        let total: usize =
            units.iter().map(|u| u.bytes.len()).sum::<usize>() + units.len() * UNIT_COST;
        let mut hold = Hold::new(AheadPass::new(&warp, true), total);
        assert!(units.iter().all(|u| matches!(hold.take(u), Held::Waiting)));
        assert_eq!(hold.units.len(), units.len());
        let two = units[0].bytes.len() + units[1].bytes.len() + 2 * UNIT_COST;
        // two units are the cap, the third is past it; a byte less, the
        // second is
        for (cap, want) in [(two, [false, false, true]), (two - 1, [false, true, false])] {
            let mut hold = Hold::new(AheadPass::new(&warp, true), cap);
            let mut over = false;
            let ended: Vec<bool> = units
                .iter()
                .take(3)
                .map(|u| {
                    !over && {
                        over = matches!(
                            hold.take(u),
                            Held::Over(a) if a.first.is_none() && a.whole.is_none() && a.capped
                        );
                        over
                    }
                })
                .collect();
            assert_eq!(ended, want, "cap {cap}");
        }
    }

    /// A unit held costs its bytes and its place, which the bytes alone
    /// leave out: the slot of a [`oadec_truehd::Unit`], counted twice for
    /// the vector's growth, and the allocator's bookkeeping of its bytes. A
    /// hold of units of 8 bytes stops at a few hundred thousand of them,
    /// not at the eight million its bytes alone would take.
    #[test]
    fn r11_p9_a_hold_of_small_units_counts_what_each_costs() {
        assert_eq!(
            UNIT_COST,
            2 * std::mem::size_of::<oadec_truehd::Unit>() + 16
        );
        const { assert!(UNIT_COST >= 64 + 16) };
        let units = HOLD_BYTES / (8 + UNIT_COST);
        assert!(units < 600_000, "{units}");
    }

    /// Round 10: the object output of a TrueHD stream read once, as it
    /// arrives, is the output of its file: the same files, the same ledger,
    /// the same remarks and the same findings, with the warp mode looked for
    /// in a pass of its own over the file and in the units held back over the
    /// stream.
    #[test]
    fn a_truehd_stream_read_once_writes_what_its_file_writes() {
        let dir = std::env::temp_dir().join(format!("oadec-thd-once-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../oadec-cli/tests/fixtures/authored-scene.mlp");
        let bytes = std::fs::read(&path).unwrap();
        for adm in [false, true] {
            for warp in [None, Some(Warp::Stream), Some(Warp::Normal)] {
                let opts = Options {
                    adm,
                    warp,
                    ..Options::default()
                };
                let run = |source: &Source, side: &str| {
                    let base = dir.join(side).join("out");
                    let mut remarks = Vec::new();
                    let written = write(source, &base, &opts, &mut remarks).unwrap();
                    let losses = written.losses.clone();
                    let mut said = Vec::new();
                    written.print_summary(&mut said).unwrap();
                    let said: Vec<String> = String::from_utf8(said)
                        .unwrap()
                        .lines()
                        .filter(|l| !l.starts_with("speed:"))
                        .map(|l| l.replace(&dir.join(side).display().to_string(), ""))
                        .collect();
                    let findings = format!("{:?}", written.findings().unwrap());
                    let mut files: Vec<(String, Vec<u8>)> = std::fs::read_dir(dir.join(side))
                        .unwrap()
                        .map(|e| {
                            let e = e.unwrap();
                            (
                                e.file_name().into_string().unwrap(),
                                std::fs::read(e.path()).unwrap(),
                            )
                        })
                        .collect();
                    files.sort();
                    (
                        String::from_utf8(remarks).unwrap(),
                        losses,
                        said,
                        findings,
                        files,
                    )
                };
                let file = run(&Source::file(&path), "file");
                let once = run(
                    &Source::once(
                        crate::source::STDIN_NAME,
                        std::io::Cursor::new(bytes.clone()),
                    )
                    .unwrap(),
                    "once",
                );
                let at = format!("adm {adm}, warp {warp:?}");
                assert!(!file.4.is_empty(), "{at}");
                assert_eq!(file.0, once.0, "{at}: remarks");
                assert_eq!(file.1, once.1, "{at}: ledger");
                assert_eq!(file.2, once.2, "{at}: summary");
                assert_eq!(file.3, once.3, "{at}: findings");
                assert!(file.4 == once.4, "{at}: files");
                let _ = std::fs::remove_dir_all(&dir);
            }
        }
    }

    /// A stream read once that ends while its units are held, its objects
    /// declared and no payload in it to end the look for a whole one, has
    /// every unit written at its end, as its file has (round 11: a stream
    /// without objects is refused at its first unit and is never held).
    #[test]
    fn a_stream_held_to_its_end_is_written_whole() {
        let dir = std::env::temp_dir().join(format!("oadec-held-whole-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let bare = without_metadata(&fixture_bytes("authored-scene.mlp"));
        let path = dir.join("bare.thd");
        std::fs::write(&path, &bare).unwrap();
        let opts = Options {
            warp: Some(Warp::Stream),
            ..Options::default()
        };
        let base = |side: &str| dir.join(side).join("out");
        let mut said_file = Vec::new();
        write(&Source::file(&path), &base("file"), &opts, &mut said_file).unwrap();
        let once = Source::once(crate::source::STDIN_NAME, std::io::Cursor::new(bare)).unwrap();
        let mut said_once = Vec::new();
        write(&once, &base("once"), &opts, &mut said_once).unwrap();
        let audio = |side: &str| std::fs::read(dir.join(side).join("out.atmos.audio")).unwrap();
        assert_eq!(audio("file").len(), audio("once").len());
        assert!(audio("file") == audio("once") && audio("file").len() > 1 << 20);
        // what the pass read of the units held is what it reads of the file:
        // no whole payload in it, said in the same words
        let (said_file, said_once) = (
            String::from_utf8(said_file).unwrap(),
            String::from_utf8(said_once).unwrap(),
        );
        assert!(said_file.contains("fits its declared size"), "{said_file}");
        assert_eq!(said_file, said_once);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `stream` with the last element of every Object Audio Metadata payload
    /// declared longer than its payload, as an encoder does of the first of a
    /// segment: every payload parses as it did, and none is whole
    /// ([`is_whole`]). One bit of the size is set, and the parity byte of the
    /// extra data made right again. Also how many payloads there are.
    fn with_no_whole_payload(stream: &[u8]) -> (Vec<u8>, usize) {
        let mut out = stream.to_vec();
        let mut payloads = 0;
        let mut config = None;
        for unit in units_in(stream.to_vec()) {
            let (au, cfg) = AccessUnit::parse(&unit.bytes, config.as_ref()).unwrap();
            config = Some(cfg);
            let Some(extra) = au.extra.as_ref() else {
                continue;
            };
            let ExtraKind::Evolution { frame: evo, .. } = &extra.kind else {
                continue;
            };
            let Ok(c) = container::parse_evolution(evo) else {
                continue;
            };
            let block = usize::try_from(unit.offset).unwrap() + au.segments_end();
            // the header of the block and of the frame, 16 bits each, are
            // before the frame, and the parity byte ends the block
            let frame_bit = (block + 4) * 8;
            let parity =
                usize::try_from(unit.offset).unwrap() + unit.bytes.len() - extra.trailing_bytes - 1;
            for p in c.payloads.iter().filter(|p| p.id == PAYLOAD_ID_OAMD) {
                let whole = Oamd::parse(&p.data).unwrap();
                let bit = (0..p.data.len() * 8)
                    .find(|&k| {
                        let mut d = p.data.clone();
                        d[k / 8] ^= 0x80 >> (k % 8);
                        Oamd::parse(&d).is_ok_and(|o| {
                            !is_whole(&o)
                                && o.program == whole.program
                                && o.elements.len() == whole.elements.len()
                                && o.elements
                                    .iter()
                                    .zip(&whole.elements)
                                    .all(|(a, b)| a.element == b.element)
                        })
                    })
                    .expect("a bit of the size of the last element");
                let at = frame_bit + p.data_bit + bit;
                out[at / 8] ^= 0x80 >> (at % 8);
                out[parity] ^= 0x80 >> (at % 8);
                payloads += 1;
            }
        }
        (out, payloads)
    }

    /// A stream read once whose payloads parse and none of which is whole is
    /// held to its end where the first whole one is wanted, and its output
    /// is that of its file: the same files, ledger, remarks and findings.
    /// The decode is given what the pass ahead read of the units held: the
    /// first payload, which a pass over the file reads too.
    #[test]
    fn r11_p7_a_stream_held_to_its_end_gives_the_first_payload_it_read() {
        let (stream, payloads) = with_no_whole_payload(&fixture_bytes("authored-scene.mlp"));
        assert!(payloads > 10, "{payloads}");
        let opts = Options {
            warp: Some(Warp::Stream),
            ..Options::default()
        };
        let of_file = read_ahead_of(&Source::memory("s", stream.clone()), &opts);
        let units = units_in(stream.clone());
        assert!(of_file.first.is_some() && of_file.whole.is_none());
        assert_eq!(of_file.units, units.len() as u64, "read to the end");

        let dir = std::env::temp_dir().join(format!("oadec-held-first-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("stale.thd");
        std::fs::write(&path, &stream).unwrap();
        let run = |source: &Source, side: &str| {
            let mut remarks = Vec::new();
            let written = write(source, &dir.join(side).join("out"), &opts, &mut remarks).unwrap();
            let losses = written.losses.clone();
            let findings = format!("{:?}", written.findings().unwrap());
            let mut files: Vec<(String, Vec<u8>)> = std::fs::read_dir(dir.join(side))
                .unwrap()
                .map(|e| {
                    let e = e.unwrap();
                    let name = e.file_name().into_string().unwrap();
                    (name, std::fs::read(e.path()).unwrap())
                })
                .collect();
            files.sort();
            (String::from_utf8(remarks).unwrap(), losses, findings, files)
        };
        let file = run(&Source::file(&path), "file");
        let cursor = std::io::Cursor::new(stream);
        let once = run(
            &Source::once(crate::source::STDIN_NAME, cursor).unwrap(),
            "once",
        );
        assert!(file.0.contains(NO_PAYLOAD_FITS), "{}", file.0);
        assert_eq!(file.0, once.0, "remarks");
        assert_eq!(file.1, once.1, "ledger");
        assert_eq!(file.2, once.2, "findings");
        assert_eq!(file.3.len(), 3, "a DAMF set");
        assert!(file.3 == once.3, "files");
        let _ = std::fs::remove_dir_all(&dir);

        let unseen = Cell::new(false);
        let mut feed = Feed {
            hold: Some((held(&opts, wants_whole(&opts)), false)),
            watch: None,
            whole_too: wants_whole(&opts),
            opts: &opts,
            unseen: &unseen,
        };
        let mut given = Vec::new();
        {
            let mut on_unit =
                |_: &oadec_truehd::Unit, ahead: Option<Box<Ahead>>, _: bool| -> Result<()> {
                    given.push(ahead);
                    Ok(())
                };
            for unit in &units {
                feed.take(unit, &mut on_unit).unwrap();
            }
            assert!(feed.hold.is_some(), "held to the end");
            feed.end(&mut on_unit).unwrap();
        }
        assert_eq!(given.len(), units.len());
        assert!(given[1..].iter().all(Option::is_none));
        let ahead = given[0].as_ref().expect("with the first unit");
        assert_eq!(ahead.first, of_file.first);
        assert_eq!(ahead.units, of_file.units);
        assert!(ahead.whole.is_none() && !ahead.capped && !ahead.unread);
    }

    /// Review B2: where the decode follows a change of the channel count the
    /// watch did not see ahead of it (a restart header in a later block of a
    /// unit), the watch takes the count of the next restart header it reads
    /// as the one in force, as the decode does, and that header begins no
    /// set. The count the watch is given before the change stands in for the
    /// stream's before it; the fixture's restart headers declare the one
    /// after. Where the decode found nothing, the same header is a change.
    /// Either way the watch goes on watching: a change after it, here a
    /// count given again from unit 150, begins a set at the next header
    /// (the fixture's restart headers come every 125 units).
    #[test]
    fn a_change_the_decode_found_alone_moves_the_watch_on() {
        let units = units_in(fixture_bytes("authored-scene.mlp"));
        let opts = Options {
            split: true,
            ..sink_options(false)
        };
        for found in [false, true] {
            let unseen = Cell::new(false);
            let mut feed = Feed {
                hold: None,
                watch: Some(Watch::default()),
                whole_too: false,
                opts: &opts,
                unseen: &unseen,
            };
            let mut begun = Vec::new();
            {
                let mut on_unit =
                    |_: &oadec_truehd::Unit, _: Option<Box<Ahead>>, begins: bool| -> Result<()> {
                        begun.push(begins);
                        if found && begun.len() == 2 {
                            unseen.set(true);
                        }
                        Ok(())
                    };
                feed.take(&units[0], &mut on_unit).unwrap();
                let w = feed.watch.as_mut().unwrap();
                let count = w.channels.count.expect("the first unit declares one");
                w.channels.count = Some(count + 1);
                for u in &units[1..150] {
                    feed.take(u, &mut on_unit).unwrap();
                }
                let w = feed.watch.as_mut().expect("the watch goes on");
                let count = w.channels.count.expect("it has read a header since");
                w.channels.count = Some(count + 1);
                for u in &units[150..400] {
                    feed.take(u, &mut on_unit).unwrap();
                }
                feed.end(&mut on_unit).unwrap();
            }
            assert_eq!(begun.len(), 400, "found {found}");
            let at: Vec<usize> = (0..begun.len()).filter(|&k| begun[k]).collect();
            let (before, after) = at.iter().partition::<Vec<usize>, _>(|&&k| k < 150);
            assert_eq!(before.len(), usize::from(!found), "found {found}: {at:?}");
            assert_eq!(after.len(), 1, "found {found}: {at:?}");
            assert!(!unseen.get());
        }
    }

    /// A set the decode alone opened (review B2) has had no pass ahead: the
    /// watch is told, and the set says so where it would have said that no
    /// payload fits, or what the first whole one lacks.
    #[test]
    fn a_set_the_decode_alone_opens_is_said_unread() {
        let unseen = Cell::new(false);
        let ahead = unread_ahead(&unseen);
        assert!(unseen.get(), "the watch is told");
        assert_eq!(ahead.units, 0);
        assert_eq!(no_whole_payload(&ahead), Some(OPENED_UNREAD));
        assert_eq!(
            no_whole_payload(&Ahead::default()),
            Some("no Object Audio Metadata payload of this stream fits its declared size")
        );
    }

    /// A stream read once that ends while its units are held, with no whole
    /// payload in it, has them decoded at its end, as its file is: here a
    /// TrueHD stream without objects, refused by both in the same words.
    #[test]
    fn a_truehd_stream_held_to_its_end_is_decoded_as_its_file_is() {
        let dir = std::env::temp_dir().join(format!("oadec-thd-held-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../oadec-cli/tests/fixtures/truehd-20-44k.thd");
        let bytes = std::fs::read(&path).unwrap();
        let opts = Options {
            warp: Some(Warp::Stream),
            ..Options::default()
        };
        let refused = |source: &Source, side: &str| {
            let base = dir.join(side).join("out");
            let e = write(source, &base, &opts, &mut Vec::new()).expect_err("no objects");
            format!("{e:#}")
        };
        let file = refused(&Source::file(&path), "file");
        let once = refused(
            &Source::once(crate::source::STDIN_NAME, std::io::Cursor::new(bytes)).unwrap(),
            "once",
        );
        assert_eq!(
            file.replace(&path.display().to_string(), "NAME"),
            once.replace(crate::source::STDIN_NAME, "NAME")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
