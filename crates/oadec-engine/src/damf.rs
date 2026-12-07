//! `oadec decode --format damf|adm`: the object presentation and its metadata
//! as a Dolby Atmos Master Format set or an ADM BWF file.

use std::fmt;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::Instant;

use anyhow::{Context, Result, bail};
use oadec_emdf::container::{self, PAYLOAD_ID_OAMD};
use oadec_emdf::oamd::{BedChannel, Oamd, TRIM_CONFIGS, TrimConfig};
use oadec_spatial::program::ISF_TYPES;
use oadec_spatial::{
    AdmError, AdmOptions, AdmWriter, DamfError, DamfOptions, DamfWriter, Event, Interpolation,
    IsfPolicy, LossLedger, Program, Timeline, WarpMode, declared_trim, declared_warp,
};
use oadec_truehd::channel::ExtraChannelMeaning;
use oadec_truehd::{
    AccessUnit, ChannelLabel, ExtraKind, MajorSync, StreamConfig, sixteen_channel_isf,
};
use serde_json::json;

use crate::behind::Behind;
use crate::decode::{ConfigStop, Format, Order, Session, format_duration, print_summary};
use crate::input;
use crate::integrity::Verdict;
use crate::source::Source;

/// The object formats always decode the object presentation (3); a
/// `--presentation` that says otherwise used to be accepted and ignored.
pub fn check_presentation(format: Format, presentation: Option<usize>) -> Result<()> {
    let name = match format {
        Format::Damf => "damf",
        Format::Adm => "adm",
        Format::Pcm | Format::Wav => return Ok(()),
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
/// warping itself, and says so only where it downmixes (5.1 and 2.0).
pub(crate) fn note_no_warp_mode_for(
    opts: &Options,
    why: &str,
    remarks: &mut dyn Write,
) -> io::Result<()> {
    match &opts.render {
        None => note_no_warp_mode(why, remarks),
        Some(to) if matches!(to.layout.name, "2.0" | "5.1") => writeln!(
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
/// output will read as.
pub(crate) fn open_sink_for(
    dir: &Path,
    name: &str,
    program: &Program,
    rate: u32,
    opts: &Options,
    first: Option<&Oamd>,
    timeline: &mut Timeline,
) -> Result<Sink> {
    let sink = open(
        dir,
        name,
        program,
        rate,
        opts,
        first.and_then(declared_warp),
        first.and_then(declared_trim),
        timeline,
    )?;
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

/// Opens the output of a TrueHD stream whose first whole payload is
/// `first` (see [`first_truehd_payload`]; `None` when it has none or the
/// options do not ask for it): its warp mode and its trim configurations,
/// as the E-AC-3 output takes them from its first payload. Dolby's TrueHD
/// encoder writes both into every payload (M8.3 and M9.20); round 10 took a
/// TrueHD stream's configurations through a DAMF set and the encoder again
/// (`docs/oamd.md`, *Trim configurations on request*). A stream without a
/// whole payload opens as one whose first payload declares nothing.
fn open_truehd_sink(
    dir: &Path,
    name: &str,
    program: &Program,
    rate: u32,
    opts: &Options,
    first: Option<&Oamd>,
    timeline: &mut Timeline,
) -> Result<Sink> {
    open_sink_for(dir, name, program, rate, opts, first, timeline)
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

/// Whether every element of `oamd` fits the size it declares. An encoder
/// writes the first payload of a segment with another payload's size, and
/// `Oamd::parse` reads it anyway (`ElementMd::size_ok`); a stream's
/// declarations are not read from such a payload.
fn is_whole(oamd: &Oamd) -> bool {
    oamd.elements.iter().all(|e| e.size_ok)
}

/// The first of `payloads`, Object Audio Metadata payloads in stream order,
/// that parses and is whole ([`is_whole`]).
fn first_whole<'a>(payloads: impl IntoIterator<Item = &'a [u8]>) -> Option<Oamd> {
    payloads
        .into_iter()
        .filter_map(|p| Oamd::parse(p).ok())
        .find(is_whole)
}

/// What stops [`first_truehd_payload`]'s pass: the payload it was after, or
/// `None` at a change of configuration the decode stops at too.
#[derive(Debug)]
struct Found(Option<Oamd>);

impl fmt::Display for Found {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self.0 {
            Some(_) => "the first whole payload",
            None => "no whole payload before a change of configuration",
        })
    }
}

impl std::error::Error for Found {}

/// The first whole Object Audio Metadata payload of a TrueHD stream
/// ([`first_whole`]), read in a pass of its own that stops there, so that
/// the output, which opens at the first access unit, can name what it
/// declares. A unit that does not parse is passed over, as the decode
/// conceals it, and the pass ends where the decode does, at a change to
/// another layout. `None` when there is no whole payload before that.
fn first_truehd_payload(source: &Source) -> Option<Oamd> {
    let mut config: Option<StreamConfig> = None;
    let pass = input::for_each_unit(source, |unit| {
        let Ok((au, cfg)) = AccessUnit::parse(&unit.bytes, config.as_ref()) else {
            return Ok(());
        };
        if config
            .as_ref()
            .is_some_and(|c| c.incompatible_with(&cfg).is_some())
        {
            return Err(Found(None).into());
        }
        config = Some(cfg);
        if let Some(first) = first_of_unit(&au) {
            return Err(Found(Some(first)).into());
        }
        Ok(())
    });
    pass.err()
        .and_then(|e| e.downcast::<Found>().ok())
        .and_then(|found| found.0)
}

/// The first whole Object Audio Metadata payload ([`first_whole`]) of the
/// Evolution frame of one access unit, if it has one.
fn first_of_unit(au: &AccessUnit) -> Option<Oamd> {
    let extra = au.extra.as_ref()?;
    let ExtraKind::Evolution { frame: evo, .. } = &extra.kind else {
        return None;
    };
    if evo.is_empty() {
        return None;
    }
    let c = container::parse_evolution(evo).ok()?;
    first_whole(
        c.payloads
            .iter()
            .filter(|p| p.id == PAYLOAD_ID_OAMD)
            .map(|p| &p.data[..]),
    )
}

/// Why `--warp-mode stream` has no mode to keep for a TrueHD stream whose
/// first whole payload is `first`; `None` when it has one.
fn truehd_warp_note(first: Option<&Oamd>) -> Option<&'static str> {
    match first {
        None => Some("no Object Audio Metadata payload of this stream fits its declared size"),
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
    /// ([`oadec_eac3::frame::AhtCouplingFill`]); zero by default.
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
    /// [`Warp::Stream`] (round 10; [`Warp::None`] before).
    pub warp: Option<Warp>,
    /// DAMF: the trim configurations the set writes. `None`, the default,
    /// is [`TrimMode::Stream`] (round 10; [`TrimMode::None`] before, and
    /// `Stream` opt-in since round 8).
    pub trim_mode: Option<TrimMode>,
    /// TrueHD: what to do with an access unit that cannot be read; `None`
    /// for the default, which is to conceal it. An E-AC-3 decode has its own
    /// way with a bad frame, and is not to be handed one.
    pub on_error: Option<crate::decode::OnError>,
    /// Render the programme to a loudspeaker layout instead of writing it
    /// (`--render`); `None`, the default, writes the object output.
    pub render: Option<crate::render::RenderTo>,
}

impl Options {
    /// The options an object output is written with: the warp mode and, in
    /// a DAMF set, the trim configurations the stream declares where none
    /// were asked for (round 10, of every codec). An ADM BWF file has no
    /// place for the configurations, and a render is no DAMF set: it takes
    /// no `--trim-mode` and applies the stream's trims itself
    /// ([`Sink::note_payload`]).
    pub(crate) fn with_stream_defaults(&self) -> Self {
        let mut o = self.clone();
        o.warp.get_or_insert(Warp::Stream);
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
            clip_gain: true,
            flat_quadrature: false,
            sparse_as_printed: false,
            steep_as_printed: false,
            core: oadec_eac3::Options::default(),
            aht_coupling_fill: oadec_eac3::frame::AhtCouplingFill::None,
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
            render: None,
        }
    }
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

/// Writes the loss ledger of an output as JSON when a path was given.
/// `overrides` are the measurement overrides the run was given (see
/// `eac3_objects::JocOverrides`); the report always carries the list, empty
/// when there were none. `policy` is written only when given
/// (`--joc-compat dolby`).
pub(crate) fn write_loss_report(
    target: &str,
    losses: &LossLedger,
    path: Option<&Path>,
    overrides: &[serde_json::Value],
    policy: Option<&serde_json::Value>,
) -> Result<()> {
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
        std::fs::write(p, text).with_context(|| format!("writing {}", p.display()))?;
    }
    Ok(())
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
pub(crate) struct Sink(Option<Writer>);

enum Writer {
    Damf(DamfWriter),
    Adm(AdmWriter),
    Render(Box<crate::render::RenderWriter>),
}

impl Drop for Sink {
    fn drop(&mut self) {
        if let Some(w) = self.0.take() {
            // nothing to report an error to; the run is already failing
            let _ = Sink::close(w, 0);
        }
    }
}

/// What a closed sink reports.
#[derive(Debug)]
pub(crate) struct SinkSummary {
    pub(crate) frames: u64,
    pub(crate) channels: usize,
    pub(crate) events: u64,
    pub(crate) paths: Vec<PathBuf>,
    pub(crate) note: String,
    pub(crate) losses: LossLedger,
    /// What an ADM file has more of than the profile allows, as stderr says
    /// it; empty for DAMF and for every file the writer makes today.
    pub(crate) profile: Vec<String>,
    /// What a render has to say after the line of what it wrote; empty for
    /// the object outputs.
    pub(crate) said: Vec<String>,
}

impl Sink {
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
            return Ok(Self(Some(Writer::Render(Box::new(w)))));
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
            match AdmWriter::create(&path, program, rate, &options) {
                Ok(w) => Ok(Self(Some(Writer::Adm(w)))),
                Err(AdmError::IsfNotRepresentable { count, isf_type }) => {
                    bail!("{}", isf_hint(count, &isf_type))
                }
                Err(AdmError::NonProfileSampleRate(rate)) => bail!(
                    "the Dolby Atmos master ADM profile requires 48 000 Hz and this programme is {rate} Hz; pass --adm-allow-non-profile-rate to write it anyway, declared outside the profile (exit 4)"
                ),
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
            match DamfWriter::create(dir, name, program, rate, &options) {
                Ok(w) => Ok(Self(Some(Writer::Damf(w)))),
                Err(DamfError::IsfNotRepresentable { count, isf_type }) => {
                    bail!("{}", isf_hint(count, &isf_type))
                }
                Err(e) => Err(e.into()),
            }
        }
    }

    fn writer(&mut self) -> &mut Writer {
        self.0
            .as_mut()
            .expect("a sink is open until it is finished")
    }

    /// Whether the sink is a render, which takes the payloads
    /// ([`Sink::note_payload`]).
    pub(crate) fn is_render(&self) -> bool {
        matches!(self.0, Some(Writer::Render(_)))
    }

    /// Tells a render the trims of a payload the timeline has taken, from
    /// `at`, its first sample. The object outputs carry the trim element
    /// through the timeline and take nothing here.
    pub(crate) fn note_payload(&mut self, oamd: &Oamd, at: u64) {
        if let Writer::Render(w) = self.writer() {
            w.note_payload(oamd, at);
        }
    }

    pub(crate) fn push_event(&mut self, event: &Event) -> io::Result<()> {
        match self.writer() {
            Writer::Damf(w) => w.push_event(event),
            Writer::Adm(w) => {
                w.push_event(event);
                Ok(())
            }
            Writer::Render(w) => w.push_event(event),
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

    pub(crate) fn finish(mut self, events: u64) -> Result<SinkSummary> {
        let w = self.0.take().expect("a sink is finished once");
        Self::close(w, events)
    }

    fn close(w: Writer, events: u64) -> Result<SinkSummary> {
        match w {
            Writer::Damf(w) => {
                let paths = w.paths().to_vec();
                let s = w.finish()?;
                Ok(SinkSummary {
                    frames: s.frames,
                    channels: s.channels,
                    events: s.events,
                    paths,
                    note: String::new(),
                    losses: s.losses,
                    profile: Vec::new(),
                    said: Vec::new(),
                })
            }
            Writer::Adm(w) => {
                let path = w.path().to_path_buf();
                let s = w.finish()?;
                Ok(SinkSummary {
                    frames: s.frames,
                    channels: s.channels,
                    events,
                    paths: vec![path],
                    note: format!(
                        ", {} object blocks, {} bytes{}",
                        s.blocks,
                        s.bytes,
                        if s.rf64 { ", RF64" } else { "" }
                    ),
                    losses: s.losses,
                    profile: s.profile,
                    said: Vec::new(),
                })
            }
            Writer::Render(w) => {
                let path = w.path().to_path_buf();
                let s = (*w).finish()?;
                Ok(SinkSummary {
                    frames: s.frames,
                    channels: s.channels,
                    events: s.events,
                    paths: vec![path],
                    note: if s.rf64 { ", RF64" } else { "" }.to_string(),
                    losses: LossLedger::default(),
                    profile: Vec::new(),
                    said: s.said,
                })
            }
        }
    }
}

/// What a decode of the object presentation of a TrueHD stream wrote, with
/// the checks of `verify` that ran beside it still to be heard.
#[derive(Debug)]
pub struct Written {
    opts: Options,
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
    check: Checked,
}

/// The checks of `verify` beside an object decode of a TrueHD stream: on a
/// thread of their own over a stream that can be read again, or done in the
/// one pass over a stream read once.
#[derive(Debug)]
enum Checked {
    Thread(crate::verify::StreamChecking),
    Done(Box<Result<crate::verify::StreamCheck>>),
}

impl Checked {
    fn verdict(self) -> Result<crate::verify::StreamCheck> {
        match self {
            Self::Thread(check) => crate::verify::join_stream_check(check),
            Self::Done(verdict) => *verdict,
        }
    }
}

/// How much of a stream read once, as it arrives, the object output of a
/// TrueHD stream holds back under `--warp-mode stream` or `--trim-mode
/// stream` (the default since round 10) while it looks for the first whole
/// payload, which a decode of a
/// file reads in a pass of its own (`first_truehd_payload`) before the output
/// opens.
const HOLD_BYTES: usize = 64 << 20;

/// What [`Hold::take`] says of the unit it was given.
enum Held {
    /// Still looking: the unit is held.
    Waiting,
    /// The look is over: what `first_truehd_payload` gives a file of the
    /// same bytes, unless `capped`.
    Over { first: Option<Oamd>, capped: bool },
}

/// The units of a TrueHD stream read once, held until the first whole
/// payload says what the output names: what `first_truehd_payload` looks
/// for, looked for in the same way, unit by unit.
struct Hold {
    units: Vec<oadec_truehd::Unit>,
    bytes: usize,
    config: Option<StreamConfig>,
    /// How many bytes of units it holds before it gives up.
    cap: usize,
}

impl Hold {
    fn new(cap: usize) -> Self {
        Self {
            units: Vec::new(),
            bytes: 0,
            config: None,
            cap,
        }
    }

    fn take(&mut self, unit: &oadec_truehd::Unit) -> Held {
        self.units.push(unit.clone());
        self.bytes += unit.bytes.len();
        if let Ok((au, cfg)) = AccessUnit::parse(&unit.bytes, self.config.as_ref()) {
            if self
                .config
                .as_ref()
                .is_some_and(|c| c.incompatible_with(&cfg).is_some())
            {
                return Held::Over {
                    first: None,
                    capped: false,
                };
            }
            self.config = Some(cfg);
            if let Some(first) = first_of_unit(&au) {
                return Held::Over {
                    first: Some(first),
                    capped: false,
                };
            }
        }
        if self.bytes > self.cap {
            return Held::Over {
                first: None,
                capped: true,
            };
        }
        Held::Waiting
    }
}

/// What the object path wrote, as the summary names it.
pub(crate) fn output_name(opts: &Options) -> String {
    match &opts.render {
        Some(to) => format!("render {}", to.name()),
        None if opts.adm => "ADM BWF".to_string(),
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
    fn target(&self) -> &'static str {
        target(&self.opts)
    }

    /// Says on stderr what was decoded and written, and what the output
    /// could not carry.
    pub fn print_summary(&self, err: &mut dyn Write) -> io::Result<()> {
        if let Some(stop) = &self.stopped {
            stop.print(self.emitted, err)?;
        }
        print_summary(&self.session, self.elapsed, err)?;
        writeln!(
            err,
            "{}: {} frames x {} channels ({}) in {}{}",
            output_name(&self.opts),
            self.sink.frames,
            self.sink.channels,
            format_duration(
                self.sink.frames as f64 / f64::from(self.session.sampling_frequency.max(1))
            ),
            self.sink
                .paths
                .last()
                .map_or_else(String::new, |p| p.display().to_string()),
            self.sink.note
        )?;
        print_said(&self.sink, err)?;
        note_non_profile(&self.opts, err)?;
        writeln!(
            err,
            "metadata: {} payloads in {} access units, {} events ({} restating payloads, {} out-of-order events), {} payload errors",
            self.payloads,
            self.units_with_payloads,
            self.sink.events,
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
        print_losses(self.target(), &self.losses, err)?;
        print_profile(&self.sink, err)?;
        Ok(())
    }

    /// Writes the loss ledger as JSON where the options ask for it.
    ///
    /// # Errors
    /// When the file cannot be written.
    pub fn write_loss_report(&self) -> Result<()> {
        write_loss_report(
            self.target(),
            &self.losses,
            self.opts.loss_report.as_deref(),
            &[],
            None,
        )
    }

    /// Waits for the checks of `verify` and gives everything that was found
    /// wrong or lost, by them and by the decode.
    ///
    /// # Errors
    /// When the checks could not read the stream.
    pub fn findings(self) -> Result<crate::integrity::Findings> {
        let stream = self.check.verdict()?;
        let mut f =
            crate::decode::truehd_findings(&self.pass, self.session.stats.as_ref(), &stream);
        f.note(self.payload_errors, "metadata payload errors");
        crate::decode::note_concealment(&self.session.concealment, &mut f);
        if let Some(stop) = &self.stopped {
            stop.note(&mut f);
        }
        f.first_problem(self.first_payload_error.as_deref());
        f.note_losses(&self.losses);
        Ok(f)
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
    // refused before anything is read or made, as the sink would refuse it
    if opts.adm && opts.trim_mode.is_some() {
        return Err(crate::calls::refusal(TRIM_MODE_IS_DAMF));
    }
    // the stream's warp mode and trim configurations unless others were
    // asked for (round 10); only `stream` asked says when the stream has
    // none to keep, the output then being what it was before
    let asked_warp = opts.warp;
    let asked_trim = opts.trim_mode;
    let opts = &opts.with_stream_defaults();
    let started = Instant::now();
    // the checks of `verify` read the stream in a pass of their own, beside the
    // decode: a presentation reads only its substreams, and only some outputs
    // parse the object metadata. A stream read once, as it arrives, is read
    // in one pass, which lends every unit to the checks and then to the decode.
    let streamed = source.is_once();
    let check = (!streamed).then(|| crate::verify::spawn_stream_check(source));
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
    let mut timeline = Timeline::new(opts.all_events);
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

    // `given` is the first whole payload where the caller has looked for it
    // already (a stream read once, held until it was found), with whether
    // the look gave up at `HOLD_BYTES`; `None` has it read in a pass of its
    // own when the output opens.
    let mut on_unit = |unit: &oadec_truehd::Unit,
                       given: Option<(Option<Oamd>, bool)>|
     -> Result<()> {
        if stopped.is_some() {
            // the rest is still framed, so the verdict covers the whole file
            return Ok(());
        }
        let unit_index = index;
        index += 1;
        // A unit that will not parse is concealed by the decode below once
        // the output has begun; its metadata, if it had any, is lost with it.
        let au = match AccessUnit::parse(&unit.bytes, config.as_ref()) {
            Ok((au, cfg)) => {
                config = Some(cfg);
                Some(au)
            }
            Err(_) if sink.is_some() && on_error == crate::decode::OnError::Conceal => None,
            Err(e) => return Err(e.into()),
        };
        let rate = config.as_ref().map_or(0, |c| c.sampling_frequency);
        if sink.is_none() {
            let Some(ms) = au.as_ref().and_then(|au| au.major_sync.as_ref()) else {
                bail!("the stream does not start with a major sync");
            };
            let program = program_from_major_sync(ms).map_err(|e| {
                if opts.render.is_some() {
                    e.context(crate::render::NO_OBJECTS)
                } else {
                    e
                }
            })?;
            // The output opens here, before this unit's payloads are read.
            // Dolby's TrueHD encoder writes a trim element with the master's
            // warp mode in every payload (round 8, M9.20: all four modes, 63
            // payloads of 63) and the trim configurations too (round 7, M8.3).
            // Under `--warp-mode stream` the mode is that of the first whole
            // payload, read in a pass of its own, and under `--trim-mode
            // stream` its trim configurations (round 10); the payloads before
            // it, if any, are counted against them as every later one is.
            let looked = opts.warp == Some(Warp::Stream)
                || (opts.trim_mode == Some(TrimMode::Stream) && !opts.adm);
            let first = if looked {
                let first = match given {
                    Some((first, capped)) => {
                        if capped {
                            writeln!(
                                remarks,
                                "note: no whole Object Audio Metadata payload in the first {} MiB of a stream read as it arrives",
                                HOLD_BYTES >> 20
                            )?;
                        }
                        first
                    }
                    None => first_truehd_payload(source),
                };
                if asked_warp == Some(Warp::Stream)
                    && let Some(why) = truehd_warp_note(first.as_ref())
                {
                    note_no_warp_mode_for(opts, why, remarks)?;
                }
                if asked_trim == Some(TrimMode::Stream) && !opts.adm && first.is_none() {
                    note_no_trim(
                        "no Object Audio Metadata payload of this stream fits its declared size",
                        remarks,
                    )?;
                }
                first
            } else {
                None
            };
            // A render places events on the audio of the major sync's
            // programme: it is refused, before anything is written, where the
            // first payload moves an element to another column.
            if opts.render.is_some()
                && let Some(o) = first.as_ref()
            {
                crate::render::same_columns(&program, &Program::from_oamd(o))?;
            }
            // written on a thread of its own, a batch of units at a time
            sink = Some(Behind::start(
                open_truehd_sink(
                    dir,
                    &name,
                    &program,
                    rate,
                    opts,
                    first.as_ref(),
                    &mut timeline,
                )?,
                UNITS_PER_BATCH,
            ));
            program_from_sync = Some(program);
        }
        let w = sink.as_mut().expect("sink created above");

        let frame = match session.decode(unit, &mut w.remarks()) {
            Ok(Some(frame)) => frame,
            Ok(None) => return Ok(()), // duplicate: its audio and metadata are dropped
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

        // A gap before this unit is filled with the silence it took, so the
        // unit's metadata lands where its audio does.
        if frame.lead_silence > 0 {
            let zeros = [0i32; 16];
            w.write_frames(
                std::iter::repeat_n(&zeros[..frame.channels], frame.lead_silence),
                frame.channels,
            );
            emitted += frame.lead_silence as u64;
        }

        // Metadata of this access unit applies from its first emitted sample.
        // A frame whose container does not parse carries none; the decoder
        // counts it with the extra-data checks `verify` uses, and the verdict
        // below notes it.
        if let Some(extra) = au.as_ref().and_then(|au| au.extra.as_ref())
            && let ExtraKind::Evolution { frame: evo, .. } = &extra.kind
            && !evo.is_empty()
            && let Ok(c) = container::parse_evolution(evo)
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
                        // the payload the timeline takes the programme of, if
                        // the pass before did not read it
                        if opts.render.is_some()
                            && timeline.program.is_none()
                            && let Some(ps) = &program_from_sync
                        {
                            crate::render::same_columns(ps, &Program::from_oamd(&oamd))?;
                        }
                        let offset = u64::from(p.config.sample_offset.unwrap_or(0));
                        let result =
                            timeline.push(&oamd, emitted, offset, |event| w.push_event(event));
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

        w.write_frames(
            frame.pcm.iter().map(|row| &row[..frame.channels]),
            frame.channels,
        );
        emitted += frame.pcm.len() as u64;
        w.end_unit(remarks)
    };

    let passed = if streamed {
        let mut run = || -> Result<_> {
            let looked = opts.warp == Some(Warp::Stream)
                || (opts.trim_mode == Some(TrimMode::Stream) && !opts.adm);
            let mut hold = looked.then(|| Hold::new(HOLD_BYTES));
            let mut walk = |unit: &oadec_truehd::Unit| -> Result<()> {
                let Some(h) = hold.as_mut() else {
                    return on_unit(unit, None);
                };
                if let Held::Over { first, capped } = h.take(unit) {
                    let units = std::mem::take(&mut h.units);
                    hold = None;
                    let mut given = Some((first, capped));
                    for u in &units {
                        on_unit(u, given.take())?;
                    }
                }
                Ok(())
            };
            let mut checking = crate::verify::CheckingThread::spawn(source.name());
            let reader = source
                .open()
                .with_context(|| format!("opening {}", source.name()))?;
            let once = crate::pipeline::Once::new(reader)
                .map_err(|e| crate::pipeline::read_error(source.name(), e))?
                .framed_as(crate::pipeline::Codec::TrueHd);
            let end = crate::pipeline::Pass::run(
                once,
                source.name(),
                source.watcher(),
                &mut [&mut checking, &mut crate::pipeline::OnUnit(&mut walk)],
            )?;
            // a stream that ended while it was held: no whole payload in all
            // of it, which is what a pass over a file of it finds
            if let Some(h) = hold.take() {
                let mut given = Some((None, false));
                for u in &h.units {
                    on_unit(u, given.take())?;
                }
            }
            Ok((
                crate::pipeline::truehd_summary(&end),
                Checked::Done(Box::new(checking.verdict())),
            ))
        };
        run()
    } else {
        input::for_each_unit(source, |unit| on_unit(&unit, None)).map(|pass| {
            (
                pass,
                Checked::Thread(check.expect("a stream read again has its checks on a thread")),
            )
        })
    };
    // the writes the writer still holds come before whatever the pass
    // failed on after them
    let sink = match sink.map(|w| w.join(remarks)) {
        Some(Err(e)) => return Err(e),
        Some(Ok(sink)) => Some(sink),
        None => None,
    };
    let (pass, check) = passed?;

    let Some(sink) = sink else {
        bail!("no access units found");
    };
    let summary = sink.finish(timeline.events)?;
    let mut losses = timeline.losses.clone();
    losses.merge(&summary.losses);
    if let Some(to) = &opts.render {
        crate::render::forget_unused(to, &mut losses);
    }
    Ok(Written {
        opts: opts.clone(),
        stopped,
        emitted,
        session: session.summary(),
        elapsed: started.elapsed().as_secs_f64(),
        sink: summary,
        payloads: timeline.payloads,
        restatements: timeline.restatements,
        out_of_order: timeline.out_of_order,
        units_with_payloads,
        payload_errors,
        first_payload_error,
        losses,
        pass,
        check,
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
            frames: 0,
            channels: 0,
            events: 0,
            paths: Vec::new(),
            note: String::new(),
            losses: LossLedger::default(),
            profile: vec![line.to_string()],
            said: Vec::new(),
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
            render: None,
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
        let mut sink =
            open_truehd_sink(&dir, "s", &program, 48_000, &opts, None, &mut timeline).unwrap();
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
            let _sink = open_sink_for(&dir, "s", &program, 48_000, &opts, first, &mut timeline);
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

    /// The pass that looks for the first whole payload ends where the decode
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
        assert!(first_truehd_payload(&Source::file(&path)).is_some());
        std::fs::write(&path, [read("truehd-51-88k.thd"), objects].concat()).unwrap();
        assert!(first_truehd_payload(&Source::file(&path)).is_none());
        std::fs::remove_file(&path).unwrap();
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

    /// The trim configurations an object output keeps by default are of a
    /// DAMF set: an ADM file and a render are given none (a render applies
    /// the stream's trims itself and takes no `--trim-mode`), and all three
    /// take the stream's warp mode.
    #[test]
    fn the_stream_defaults_keep_the_trim_configurations_for_a_damf_set_only() {
        let five = crate::render::RenderTo::speakers(oadec_render::layout("5.1").unwrap(), false);
        for (adm, render, trim) in [
            (false, None, Some(TrimMode::Stream)),
            (true, None, None),
            (false, Some(five), None),
        ] {
            let o = Options {
                adm,
                render,
                ..Options::default()
            }
            .with_stream_defaults();
            assert_eq!(o.trim_mode, trim, "adm {adm}");
            assert_eq!(o.warp, Some(Warp::Stream), "adm {adm}");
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
        let caf = std::fs::read(dir.join("d.atmos.audio")).unwrap();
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
        let wav = std::fs::read(dir.join("a.wav")).unwrap();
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

    /// The units of the fixture `name`, as a walk over its file hands them out.
    fn units_of(name: &str) -> Vec<oadec_truehd::Unit> {
        let source = Source::file(
            &Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../oadec-cli/tests/fixtures")
                .join(name),
        );
        let mut units = Vec::new();
        input::for_each_unit(&source, |unit| {
            units.push(unit);
            Ok(())
        })
        .unwrap();
        units
    }

    /// Round 10: a stream read once holds its units until it finds the
    /// payload a pass over its file finds first, and the same one.
    #[test]
    fn the_hold_finds_the_first_payload_a_pass_over_the_file_finds() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../oadec-cli/tests/fixtures/authored-scene.mlp");
        let expected = first_truehd_payload(&Source::file(&path)).expect("a whole payload");
        let mut hold = Hold::new(HOLD_BYTES);
        let mut found = None;
        for (i, unit) in units_of("authored-scene.mlp").iter().enumerate() {
            match hold.take(unit) {
                Held::Waiting => {}
                Held::Over { first, capped } => {
                    assert!(!capped);
                    found = Some((i, first));
                    break;
                }
            }
        }
        let (at, first) = found.expect("the look ended");
        assert_eq!(first.as_ref(), Some(&expected));
        // every unit up to and with the one it was found in is held, to be decoded
        assert_eq!(hold.units.len(), at + 1);
        assert_eq!(
            hold.bytes,
            hold.units.iter().map(|u| u.bytes.len()).sum::<usize>()
        );
    }

    /// A stream with no payload is held until the cap, and then given up
    /// on, said as such; under the cap it is held to its end.
    #[test]
    fn the_hold_gives_up_past_its_cap() {
        let units = units_of("truehd-20-44k.thd");
        let total: usize = units.iter().map(|u| u.bytes.len()).sum();
        let mut hold = Hold::new(total);
        assert!(units.iter().all(|u| matches!(hold.take(u), Held::Waiting)));
        assert_eq!(hold.units.len(), units.len());
        let cap = units[0].bytes.len() + units[1].bytes.len();
        let mut hold = Hold::new(cap);
        let ended: Vec<bool> = units
            .iter()
            .take(3)
            .map(|u| {
                matches!(
                    hold.take(u),
                    Held::Over {
                        first: None,
                        capped: true
                    }
                )
            })
            .collect();
        // two units are the cap, the third is past it
        assert_eq!(ended, [false, false, true]);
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
