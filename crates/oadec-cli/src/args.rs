//! The values an option of the command line takes by name.
//!
//! They are the command line's own. What a command runs takes the types of
//! the modules that do the work, which know nothing of how they were asked
//! for: each enum here has the words its values are helped with and turns
//! into the type the work takes.

use clap::ValueEnum;
use oadec_spatial::{Interpolation, IsfPolicy};

use oadec_engine::damf::TrimMode;
use oadec_engine::damf::Warp;
use oadec_engine::decode::{Format, OnError, Order, WavSample};
use oadec_engine::eac3_objects::{JocCompat, JocLowBand};
use oadec_engine::stream::LayoutChange;

/// `--format`: the output container.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub(crate) enum FormatArg {
    /// Headerless interleaved little-endian samples.
    Pcm,
    /// WAVE (format extensible, with the channel mask); RF64 once it passes 4 GiB.
    Wav,
    /// Dolby Atmos Master Format set (`.atmos`, `.atmos.metadata`, `.atmos.audio`),
    /// object presentation only; the output path is the base name.
    Damf,
    /// ADM BWF (Broadcast Wave with axml/chna/dbmd chunks), object presentation
    /// only; the output path is the base name (`.wav` is appended).
    Adm,
    /// Core Audio Format: little-endian samples, the channel mask as a layout
    /// bitmap, 64-bit sizes; to a file only.
    Caf,
    /// Sony Wave64: WAVE's format with 64-bit sizes, for programs that read
    /// no RF64; to a file only.
    W64,
}

impl From<FormatArg> for Format {
    fn from(arg: FormatArg) -> Self {
        match arg {
            FormatArg::Pcm => Self::Pcm,
            FormatArg::Wav => Self::Wav,
            FormatArg::Damf => Self::Damf,
            FormatArg::Adm => Self::Adm,
            FormatArg::Caf => Self::Caf,
            FormatArg::W64 => Self::W64,
        }
    }
}

/// `--sample-format`: the samples written.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub(crate) enum SampleFormatArg {
    /// 24-bit integers.
    S24,
    /// 32-bit integers.
    S32,
    /// 32-bit IEEE floats.
    F32,
}

impl From<SampleFormatArg> for WavSample {
    fn from(arg: SampleFormatArg) -> Self {
        match arg {
            SampleFormatArg::S24 => Self::Int24,
            SampleFormatArg::S32 => Self::Int32,
            SampleFormatArg::F32 => Self::Float32,
        }
    }
}

/// `-p`, `--presentation` of `decode`: one presentation by its number, or
/// every one the stream carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PresentationArg {
    One(usize),
    All,
}

impl std::str::FromStr for PresentationArg {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        if s == "all" {
            return Ok(Self::All);
        }
        s.parse()
            .map(Self::One)
            .map_err(|_| format!("a presentation is a number, 0 to 3, or all: not {s}"))
    }
}

/// `--on-error`: what a TrueHD decode does with an access unit it cannot read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub(crate) enum OnErrorArg {
    /// Write a unit of silence in its place and go on: the substreams it
    /// damaged stay silent until their next restart header, and a stretch
    /// the extractor passed over is filled with the silence it lost, so
    /// everything after it stays where it belongs in time.
    Conceal,
    /// End the decode there (exit 2), and pass over a gap, which leaves the
    /// output that much shorter.
    Stop,
}

impl From<OnErrorArg> for OnError {
    fn from(arg: OnErrorArg) -> Self {
        match arg {
            OnErrorArg::Conceal => Self::Conceal,
            OnErrorArg::Stop => Self::Stop,
        }
    }
}

/// `--on-burst`: what a TrueHD decode does with a burst after access units
/// that are missing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub(crate) enum OnBurstArg {
    /// Silence from the burst to the next restart header.
    Mute,
    /// Write what was decoded.
    Keep,
}

impl From<OnBurstArg> for oadec_engine::burst::OnBurst {
    fn from(arg: OnBurstArg) -> Self {
        match arg {
            OnBurstArg::Mute => Self::Mute,
            OnBurstArg::Keep => Self::Keep,
        }
    }
}

/// `--on-crc-error`: what an E-AC-3 decode does with a failed checksum.
#[derive(Debug, Clone, Copy, ValueEnum)]
pub(crate) enum OnCrcErrorArg {
    Conceal,
    Decode,
}

impl From<OnCrcErrorArg> for oadec_eac3::OnCrcError {
    fn from(arg: OnCrcErrorArg) -> Self {
        match arg {
            OnCrcErrorArg::Conceal => Self::Conceal,
            OnCrcErrorArg::Decode => Self::Decode,
        }
    }
}

/// `--order`: the channel order of the output.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub(crate) enum OrderArg {
    /// WAVE / FFmpeg order (front pair, centre, LFE, back pair, side pair, ...).
    Interchange,
    /// The order of the stream itself (front pair, centre, LFE, side pair, ...).
    Stream,
}

impl From<OrderArg> for Order {
    fn from(arg: OrderArg) -> Self {
        match arg {
            OrderArg::Interchange => Self::Interchange,
            OrderArg::Stream => Self::Stream,
        }
    }
}

/// `--isf`: what to do with intermediate-spatial-format elements.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub(crate) enum IsfArg {
    /// Refuse the decode: DAMF and the ADM profile cannot represent them.
    Error,
    /// Write the beds and dynamic objects without them (a declared loss, exit 4).
    Drop,
}

impl From<IsfArg> for IsfPolicy {
    fn from(arg: IsfArg) -> Self {
        match arg {
            IsfArg::Error => Self::Error,
            IsfArg::Drop => Self::Drop,
        }
    }
}

/// `--adm-interpolation`: how ADM interpolation lengths are written.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub(crate) enum InterpolationArg {
    /// The Dolby Atmos master ADM profile: 0 then 250 samples (the default).
    Profile,
    /// The source ramps (BS.2076, outside the profile; refuses the Dolby origin tag).
    Real,
}

impl From<InterpolationArg> for Interpolation {
    fn from(arg: InterpolationArg) -> Self {
        match arg {
            InterpolationArg::Profile => Self::Profile,
            InterpolationArg::Real => Self::Real,
        }
    }
}

/// `--warp-mode`: the warp mode an object output names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub(crate) enum WarpArg {
    /// The one the stream declares; of a TrueHD stream, that of its first
    /// whole payload.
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
    /// None: the output names no warp mode and an encoder assumes warping;
    /// the output of 0.12.0 without the option.
    None,
}

impl From<WarpArg> for Warp {
    fn from(arg: WarpArg) -> Self {
        match arg {
            WarpArg::Stream => Self::Stream,
            WarpArg::Normal => Self::Normal,
            WarpArg::Warping => Self::Warping,
            WarpArg::ProLogicIix => Self::ProLogicIix,
            WarpArg::LoRo => Self::LoRo,
            WarpArg::None => Self::None,
        }
    }
}

/// `--binaural-lfe`: the level of the LFE in both ears of a binaural render,
/// in dB, or `off`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct LfeArg(pub(crate) Option<f64>);

impl LfeArg {
    /// `off`, or a finite number of dB whose gain a 32-bit float holds.
    pub(crate) fn parse(s: &str) -> Result<Self, String> {
        if s == "off" {
            return Ok(Self(None));
        }
        match s.parse::<f64>() {
            Ok(db) if db.is_finite() => oadec_engine::render::lfe_gain(db)
                .map(|_| Self(Some(db)))
                .map_err(|e| e.to_string()),
            _ => Err(format!("{s:?} is neither a level in dB (5.5, -3) nor off")),
        }
    }
}

/// `--render-timing`: which clock to use for a TrueHD render.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub(crate) enum RenderTimingArg {
    Stream,
    Player,
}

impl From<RenderTimingArg> for oadec_engine::render::RenderTiming {
    fn from(arg: RenderTimingArg) -> Self {
        match arg {
            RenderTimingArg::Stream => Self::Stream,
            RenderTimingArg::Player => Self::Player,
        }
    }
}

/// `--trim-mode`: the trim configurations a DAMF set writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub(crate) enum TrimModeArg {
    /// The ones the first payload declares; of a TrueHD stream, the first
    /// whole payload.
    Stream,
    /// None: the set writes no trim configurations and a stream's are counted
    /// as dropped; the output of 0.12.0 without the option.
    None,
}

impl From<TrimModeArg> for TrimMode {
    fn from(arg: TrimModeArg) -> Self {
        match arg {
            TrimModeArg::Stream => Self::Stream,
            TrimModeArg::None => Self::None,
        }
    }
}

/// `--joc-low-band`: how the lowest subband of a channel that carries the
/// 90-degree phase shift is treated.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub(crate) enum JocLowBandArg {
    /// Corrected the way the Dolby decoder corrects it, or rotated with the
    /// other subbands under `--flat-quadrature` (the default).
    Filtered,
    /// Left alone while every other subband is rotated: the other end of the
    /// measurement the correction was fitted between.
    Untouched,
}

impl From<JocLowBandArg> for JocLowBand {
    fn from(arg: JocLowBandArg) -> Self {
        match arg {
            JocLowBandArg::Filtered => Self::Filtered,
            JocLowBandArg::Untouched => Self::Untouched,
        }
    }
}

/// `--joc-compat`: which decoder the JOC object reconstruction follows where
/// the standard prints no rule or one Dolby's decoder does not keep.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub(crate) enum JocCompatArg {
    /// Clause 6.6.5 as printed: the default of 0.12.0 and earlier.
    Standard,
    /// As Dolby Reference Player 4.3, where it was measured (docs/joc.md says
    /// which rules were): the first frame from its own matrix, every frame
    /// that restarts the sequence counter muted, a gap in the counter ramped
    /// from zero. The default.
    Dolby,
    /// As `dolby` for the first frame and a gap; a splice as `standard` has
    /// it, so the objects are not muted there.
    DolbyUnmuted,
}

impl From<JocCompatArg> for JocCompat {
    fn from(arg: JocCompatArg) -> Self {
        match arg {
            JocCompatArg::Standard => Self::Standard,
            JocCompatArg::Dolby => Self::Dolby,
            JocCompatArg::DolbyUnmuted => Self::DolbyUnmuted,
        }
    }
}

/// `--on-layout-change`: what a decode to samples does when the channels or
/// the sampling frequency change in the middle of the stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub(crate) enum LayoutChangeArg {
    /// End the output at the unit that changed (exit 7). What a decode to
    /// standard output does when this is absent: a receiver of headerless
    /// samples cannot be told that their width changed.
    Stop,
    /// Keep the layout of the first unit where the codec offers it: an
    /// E-AC-3 programme writes silence in the channels a frame group does
    /// not carry (exit 7). A TrueHD stream refuses it. At a change of the
    /// sampling frequency an AC-3 or E-AC-3 stream ends as under stop.
    Fixed,
    /// Go on in the new layout in a file of its own: the samples after the
    /// change are written to the next part, `NAME.002.wav`, `NAME.003.wav`,
    /// each with its own header; the object output of a TrueHD stream, to
    /// the next set (`OUT.002.atmos`; `OUT.002.wav` for ADM). A change the
    /// stream signals and the decode followed is not a fault by itself.
    /// Refused with -o - and --render.
    Split,
}

impl From<LayoutChangeArg> for LayoutChange {
    fn from(arg: LayoutChangeArg) -> Self {
        match arg {
            LayoutChangeArg::Stop => Self::Stop,
            LayoutChangeArg::Fixed => Self::Fixed,
            LayoutChangeArg::Split => Self::Split,
        }
    }
}

/// `--aht-coupling-fill`: what the coefficients without bits of an E-AC-3
/// coupling channel coded with the hybrid transform give the coupled
/// channels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub(crate) enum AhtCouplingFillArg {
    /// Zero, as the standard has them; the default up to 0.14.0.
    None,
    /// The dither Dolby Reference Player 4.3 was measured to draw there (the
    /// default).
    Dolby,
}

impl From<AhtCouplingFillArg> for oadec_eac3::frame::AhtCouplingFill {
    fn from(arg: AhtCouplingFillArg) -> Self {
        match arg {
            AhtCouplingFillArg::None => Self::None,
            AhtCouplingFillArg::Dolby => Self::Dolby,
        }
    }
}

/// What `--aht-coupling-fill dolby` says on stderr where it acts.
pub(crate) const AHT_COUPLING_FILL_DOLBY: &str = "aht coupling fill: dolby, the default: the \
     coefficients without bits of an E-AC-3 coupling channel coded with the hybrid transform \
     take the dither Dolby's decoder was measured to draw; enhanced coupling takes none";

/// What it says where it has nothing to act on: it is not refused there, so
/// that one command line serves a batch of every kind of stream.
pub(crate) const AHT_COUPLING_FILL_NOTHING_TO_DO: &str = "aht coupling fill: dolby changes \
     nothing here: it applies to an AC-3 or E-AC-3 decode with dither, where a coupling channel \
     is coded with the hybrid transform";

/// What `--aht-coupling-fill` says of a decode of an AC-3 family stream
/// (`ac3_family`, or else TrueHD or MLP), with the dither on or off: nothing
/// where the option is not given, though the decode takes `dolby` then, and
/// nothing for `none`; for `dolby`, [`AHT_COUPLING_FILL_DOLBY`] where it can act and
/// [`AHT_COUPLING_FILL_NOTHING_TO_DO`] where it cannot. It is said once the
/// command line is accepted and the stream has told what it is.
pub(crate) fn aht_coupling_fill_said(
    given: Option<oadec_eac3::frame::AhtCouplingFill>,
    ac3_family: bool,
    dither: bool,
) -> Option<&'static str> {
    match given? {
        oadec_eac3::frame::AhtCouplingFill::None => None,
        oadec_eac3::frame::AhtCouplingFill::Dolby if ac3_family && dither => {
            Some(AHT_COUPLING_FILL_DOLBY)
        }
        oadec_eac3::frame::AhtCouplingFill::Dolby => Some(AHT_COUPLING_FILL_NOTHING_TO_DO),
    }
}

/// Says on `err` that `--threads` changes nothing for an AC-3 family stream,
/// where it was given.
pub(crate) fn say_threads_do_nothing(
    err: &mut dyn std::io::Write,
    given: Option<usize>,
) -> std::io::Result<()> {
    match given {
        Some(_) => writeln!(err, "{}", oadec_engine::api::THREADS_NOTHING_TO_DO),
        None => Ok(()),
    }
}

/// Says on `err` what [`aht_coupling_fill_said`] gives, if anything.
pub(crate) fn say_aht_coupling_fill(
    err: &mut dyn std::io::Write,
    given: Option<oadec_eac3::frame::AhtCouplingFill>,
    ac3_family: bool,
    dither: bool,
) -> std::io::Result<()> {
    match aht_coupling_fill_said(given, ac3_family, dither) {
        Some(line) => writeln!(err, "{line}"),
        None => Ok(()),
    }
}
