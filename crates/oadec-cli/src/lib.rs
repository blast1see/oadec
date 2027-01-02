//! The `oadec` command line: its arguments and what each command runs.
//!
//! What a command does is the engine's (`oadec-engine`): it reads the stream,
//! checks it and decodes it, and hands back values. This crate is what makes
//! a command line of that: it parses the arguments, hands the engine stdout
//! and stderr to write its reports and remarks to, draws the line that says
//! how far a walk has got, and turns a verdict into an exit code. The tools
//! that rewrite a stream for a measurement are here too.
//!
//! The binary is this crate's [`run`] and nothing else.

// What a command finds is a value, and printing it is a step of its own. A
// function that prints says so, with an `allow` of its own; no other can.
#![deny(clippy::print_stdout, clippy::print_stderr)]
// Whatever a call takes or hands back, its caller can write the type of: one
// that is reachable from outside the crate and has no path there is a
// warning, and the lints of this repository let none through.
#![warn(unnameable_types)]

mod args;
mod au_dump;
mod au_eac3;
mod author;
mod catalog;
mod compare;
mod compare_metadata;
mod eac3_fields;
mod ecpl_inject;
mod events;
mod every;
mod files;
mod joc_config;
mod joc_offset;
mod master_check;
mod object_report;
mod outcome;
mod pipe;
mod progress;
mod render;
mod repair;
mod samples;
mod thd_demux;

use std::cell::RefCell;
use std::io::{IsTerminal as _, Read as _};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;

use anyhow::Context as _;
use clap::{CommandFactory as _, FromArgMatches as _, Parser, Subcommand};

use crate::args::TrimModeArg;
use crate::args::{
    FormatArg, InterpolationArg, IsfArg, JocCompatArg, JocLowBandArg, LayoutChangeArg, OnErrorArg,
    OrderArg, PresentationArg, RenderTimingArg, SampleFormatArg, WarpArg,
};
use crate::compare::RefFormat;
use crate::every::ProgrammeArg;
use oadec_engine::damf::Warp;
use oadec_engine::damf::{TRIM_MODE_IS_DAMF, TrimMode};
use oadec_engine::decode::{Format, OnError, Order};
use oadec_engine::eac3_objects::{JocCompat, JocLowBand, JocLowFir, JocOverrides, JocPhase};
use oadec_engine::integrity::{Findings, Verdict};
use oadec_engine::output::PcmForm;
use oadec_engine::render::Target;
use oadec_engine::source::{
    self, Container, ContainerTrack, STDIN, STDIN_NAME, Source, Tracks, Watcher,
};
use oadec_engine::stream::LayoutChange;
use oadec_engine::{api, damf, decode, eac3, eac3_objects, emdf, oamd};
use oadec_truehd::Severity;

/// Object-audio decoder engine for Dolby TrueHD Atmos and E-AC-3 JOC streams.
#[derive(Debug, Parser)]
#[command(name = "oadec", version, about)]
struct Cli {
    #[command(subcommand)]
    command: Command,
    /// Matroska (.mkv, .mka) or MP4 (.mp4, .m4a, .mov) input: the track to
    /// read, by its TrackNumber or its track_ID, which `oadec info FILE
    /// --tracks` lists; it is not the id that mkvextract counts by. Without
    /// it the only TrueHD, AC-3 or E-AC-3 track is read, or, of several, the
    /// only one that is a default track, in an MP4 file the only one that is
    /// enabled; where that names none, the tracks are listed (exit 2). An
    /// input that is neither refuses it.
    #[arg(
        long,
        global = true,
        value_name = "N",
        value_parser = clap::value_parser!(u64).range(1..)
    )]
    track: Option<u64>,
}

/// The commands that read no track ([`reads_no_track`]) and so refuse
/// `--track`: their help leaves it out.
const WITHOUT_TRACK: [&str; 9] = [
    "thd-demux",
    "eac3-fields",
    "repair",
    "eac3-ecpl-inject",
    "eac3-joc-config",
    "eac3-joc-offset",
    "master-check",
    "rules",
    "atmos-author",
];

/// The command line of [`Cli`], with `--track` hidden where it is refused. It
/// is still taken there, for the refusal to say why.
fn command_line() -> clap::Command {
    let cli = Cli::command();
    let hidden = cli
        .get_arguments()
        .find(|arg| arg.get_id() == "track")
        .map(|arg| arg.clone().hide(true));
    WITHOUT_TRACK.into_iter().fold(cli, |cli, name| {
        cli.mut_subcommand(name, |command| command.args(&hidden))
    })
}

/// The longest length `--expected-seconds` takes, some 31 years.
const MOST_SECONDS: f64 = 1e9;

/// A length `--expected-seconds` takes.
fn length_in_seconds(text: &str) -> Result<f64, String> {
    match text.parse::<f64>() {
        // -0 is 0
        Ok(seconds) if (0.0..=MOST_SECONDS).contains(&seconds) => Ok(seconds + 0.0),
        _ => Err(format!(
            "a length is a number of seconds from 0 to {MOST_SECONDS}"
        )),
    }
}

#[derive(Debug, Subcommand)]
#[allow(
    clippy::large_enum_variant,
    reason = "one command line is parsed once a run, and decode has the most options"
)]
enum Command {
    /// Print what a stream declares about itself.
    Info {
        /// Raw TrueHD (.thd/.mlp) or AC-3 / E-AC-3 (.ac3/.ec3) elementary
        /// stream, or a Matroska (.mkv/.mka) or MP4 (.mp4/.m4a/.mov) file with
        /// a track of one; `-` reads any of them from standard input.
        file: PathBuf,
        /// Machine-readable JSON instead of text.
        #[arg(long)]
        json: bool,
        /// AC-3/E-AC-3: the programme to read, by the substream id of its
        /// independent substream (0 to 7); programme 0 when absent, as
        /// always. A programme the stream does not carry is an error that
        /// names the ones it does (exit 2). A TrueHD stream refuses it.
        #[arg(long, value_name = "N", value_parser = clap::value_parser!(u8).range(0..=7))]
        programme: Option<u8>,
        /// List the tracks of a Matroska or MP4 file instead: number, codec,
        /// language, name, UID, and which of them can be read.
        #[arg(long, conflicts_with = "programme")]
        tracks: bool,
    },
    /// Check the integrity of every access unit or frame and report the failure counts.
    Verify {
        /// Raw TrueHD (.thd/.mlp) or AC-3 / E-AC-3 (.ac3/.ec3) elementary
        /// stream, or a Matroska (.mkv/.mka) or MP4 (.mp4/.m4a/.mov) file with
        /// a track of one; `-` reads any of them from standard input.
        file: PathBuf,
        /// Machine-readable JSON instead of text.
        #[arg(long)]
        json: bool,
        /// Write JSON Lines events to FILE, or to standard output with `-`.
        #[arg(long, value_name = "FILE")]
        events: Option<PathBuf>,
        /// TrueHD: also decode every presentation the stream carries and
        /// evaluate the lossless check word of every restart header, which
        /// the integrity pass alone cannot; several times slower. AC-3 and
        /// E-AC-3: also make the samples of every frame. verify reads every
        /// frame to its last bit without it and nothing in such a stream
        /// checks its samples, so the verdict and the findings are the same.
        /// The text can have two rows more, JOC core level and Concealed.
        #[arg(long)]
        decode: bool,
        /// The lightest severity that fails the run (exit 7), on a TrueHD
        /// stream and on an AC-3 or E-AC-3 one. The default, error, is the
        /// verdict verify has always given; warning also fails on rules no
        /// independent source confirms; fatal passes every finding at error,
        /// those of --require-disc and --require-profile included. `oadec
        /// rules` lists every rule with its severity and source.
        #[arg(long, value_name = "SEVERITY", value_parser = ["info", "warning", "error", "fatal"])]
        fail_on: Option<String>,
        /// List at most N findings of each rule in full (default 20,
        /// 0 for all). Every finding is counted whatever the limit, so the
        /// counts and the verdict never change with it.
        #[arg(long, value_name = "N")]
        max_per_rule: Option<usize>,
        /// TrueHD: write what every access unit puts into the decoder buffer,
        /// and when, as CSV.
        #[arg(long, value_name = "FILE")]
        trace_fifo: Option<PathBuf>,
        /// TrueHD: hold the stream to these disc formats as it is -- bd,
        /// hddvd, dvda, comma-separated. Every run reports the fit (Disc:);
        /// this makes it part of the verdict: a format the stream does not
        /// fit is a finding at error (disc.required), so the run exits 7 at
        /// the default --fail-on and below it, and exits 0 under --fail-on
        /// fatal. AC-3/E-AC-3: bd alone, the bounds of a primary audio
        /// stream of a Blu-ray Disc (disc.bd_primary, also at error).
        #[arg(long, value_name = "DISC", value_delimiter = ',', value_parser = ["bd", "hddvd", "dvda"])]
        require_disc: Vec<String>,
        /// AC-3/E-AC-3: hold the stream to these delivery profiles --
        /// bd-secondary (secondary audio of a Blu-ray Disc,
        /// disc.bd_secondary), atsc (the access units of ATSC A/52 Annex G,
        /// profile.atsc), cmaf (a CMAF track, ETSI TS 102 366 Annex J,
        /// profile.cmaf), comma-separated. A profile the stream does not fit
        /// is a finding at error, so the run exits 7 at the default --fail-on
        /// and below it, and exits 0 under --fail-on fatal. Nothing is
        /// reported of them unless asked.
        #[arg(long, value_name = "PROFILE", value_delimiter = ',', value_parser = ["bd-secondary", "atsc", "cmaf"])]
        require_profile: Vec<String>,
        /// TrueHD: also report the census the Coding tools line is drawn
        /// from: how often each element of the syntax occurs and with which
        /// values, substream by substream. With --json every counter is
        /// listed, the ones at zero included.
        #[arg(long)]
        census: bool,
        /// AC-3/E-AC-3: the programme to read, by the substream id of its
        /// independent substream (0 to 7); programme 0 when absent, as
        /// always. A programme the stream does not carry is an error that
        /// names the ones it does (exit 2). A TrueHD stream refuses it.
        #[arg(long, value_name = "N", value_parser = clap::value_parser!(u8).range(0..=7))]
        programme: Option<u8>,
        /// AC-3/E-AC-3: how long the programme should be, in seconds, such
        /// as the length of the picture it belongs to. The report has the
        /// difference: a stream whose frames nothing counts does not show
        /// itself that some are missing. The exit code does not change with
        /// it. A TrueHD stream refuses it.
        #[arg(long, value_name = "SECONDS", value_parser = length_in_seconds)]
        expected_seconds: Option<f64>,
    },
    /// Print one access unit of a TrueHD stream, or one frame of an AC-3 or
    /// E-AC-3 stream, field by field, with where each part sits in the file:
    /// the place a finding of verify points to, opened up.
    Au {
        /// Raw TrueHD (.thd/.mlp), AC-3 or E-AC-3 (.ac3/.ec3/.eac3)
        /// elementary stream, or a Matroska (.mkv/.mka) or MP4 (.mp4/.m4a/.mov)
        /// file with a track of one; `-` reads TrueHD, raw or in a file, from
        /// standard input.
        file: PathBuf,
        /// Index of the access unit or frame, counted from 0 as verify counts
        /// them.
        #[arg(long)]
        index: u64,
        /// Machine-readable JSON instead of text.
        #[arg(long)]
        json: bool,
    },
    /// List the checks verify makes on TrueHD, AC-3 and E-AC-3 streams, with
    /// each rule's default severity and source, or explain one.
    Rules {
        /// The rule to explain, such as segment.parity.
        id: Option<String>,
        /// Machine-readable JSON instead of text.
        #[arg(long)]
        json: bool,
        /// The catalog as the Markdown of docs/conformance-rules.md.
        #[arg(long, conflicts_with = "json")]
        markdown: bool,
    },
    /// Walk an AC-3, E-AC-3 or TrueHD stream, find the EMDF containers and report the metadata timing.
    Emdf {
        /// Raw AC-3, E-AC-3 (.ac3/.ec3/.eac3) or TrueHD (.thd/.mlp) elementary
        /// stream, or a Matroska (.mkv/.mka) or MP4 (.mp4/.m4a/.mov) file with
        /// a track of one; `-` reads any of them from standard input.
        file: PathBuf,
        /// Machine-readable JSON instead of text.
        #[arg(long)]
        json: bool,
        /// Print the first N metadata-carrying frames (text; not with --json).
        #[arg(long, conflicts_with = "json")]
        dump: Option<usize>,
    },
    /// Parse every Object Audio Metadata payload and report what it carries.
    Oamd {
        /// Raw TrueHD (.thd/.mlp) or AC-3 / E-AC-3 (.ac3/.ec3) elementary
        /// stream, or a Matroska (.mkv/.mka) or MP4 (.mp4/.m4a/.mov) file with
        /// a track of one; `-` reads any of them from standard input.
        file: PathBuf,
        /// Machine-readable JSON instead of text.
        #[arg(long)]
        json: bool,
        /// Print the first N payloads in full (text; not with --json).
        #[arg(long, conflicts_with = "json")]
        dump: Option<usize>,
    },
    /// Decode a TrueHD presentation (24-bit PCM) or an E-AC-3 stream (32-bit float), or
    /// write the object program as a DAMF set or ADM BWF file.
    Decode {
        /// Raw TrueHD (.thd/.mlp) or AC-3 / E-AC-3 (.ac3/.ec3) elementary
        /// stream, or a Matroska (.mkv/.mka) or MP4 (.mp4/.m4a/.mov) file with
        /// a track of one; `-` reads any of them from standard input.
        file: PathBuf,
        /// Output file, or `-` to write the samples to standard output as they
        /// are decoded (--format pcm or wav; see docs/streaming.md). Nothing
        /// else is written to standard output then: the summary, the
        /// warnings and the verdict go to standard error.
        ///
        /// A decode opens its output after accepting the input stream.
        /// An existing output stays intact if the input cannot be opened
        /// or contains no usable stream.
        #[arg(short, long)]
        output: PathBuf,
        /// Presentation to decode (0 = 2ch, 1 = 6ch, 2 = 8ch, 3 = 16ch objects);
        /// 2 when absent, or for a DVD-Audio (FBB) stream the widest it
        /// carries. The object formats (damf, adm) always decode 3 and refuse
        /// any other value. `all`: every presentation the stream carries, in
        /// one pass, each to a file of its own (OUT.p0.wav, OUT.p1.wav, ...),
        /// each the file -p N writes; TrueHD to a file only.
        #[arg(short, long, value_name = "N|all")]
        presentation: Option<PresentationArg>,
        /// Output container.
        #[arg(long, value_enum, default_value_t = FormatArg::Wav)]
        format: FormatArg,
        /// Samples: the sample format written, little-endian in every
        /// container: s24 or s32 (integers) or f32 (IEEE floats). The
        /// decode's own when absent: 24-bit integers of a TrueHD stream,
        /// 32-bit floats of an AC-3 family stream and of --render. Integers
        /// become wider integers or floats exactly; floats become integers
        /// scaled by 2^(bits-1), rounded to the nearest (ties to even), and
        /// clipped at full scale, which is counted and warned about with the
        /// gain that would have avoided it (docs/output.md). An object
        /// output refuses it.
        #[arg(long, value_enum, value_name = "FORMAT")]
        sample_format: Option<SampleFormatArg>,
        /// Samples: a mono file of each channel instead of one file of every
        /// channel, each named by the channel's label before the extension:
        /// OUT.L.wav, OUT.R.wav, OUT.C.wav, ... (OUT.obj1.wav, ... for the
        /// objects of a TrueHD presentation 3), with the channel's own bit of
        /// the mask. To files only; an object output and -o - refuse it.
        /// With --on-layout-change split, each part is split:
        /// OUT.L.wav, ..., then OUT.002.L.wav, ... (docs/output.md).
        #[arg(long)]
        split_mono: bool,
        /// Samples to a WAVE file: a bext chunk (EBU Tech 3285, Broadcast
        /// Wave, version 1) in each file, its time reference the first
        /// sample of the file: where --start began the decode, and for a
        /// part of --on-layout-change split where the part begins; 0 for a
        /// decode from the start. The originator is oadec, and the date,
        /// the time and the other fields are empty (docs/output.md). Not
        /// written unless asked for; --format pcm, caf, w64, an object
        /// output and -o - refuse it.
        #[arg(long)]
        bext: bool,
        /// Render the object programme to a loudspeaker layout as it is
        /// decoded, instead of writing it: 2.0, 5.1, 5.1.2, 5.1.4, 7.1,
        /// 7.1.2, 7.1.4 or 9.1.6; or binaural, for headphones: a virtual
        /// 7.1.4 folded to the two ears through the HRIR set of --hrir. The
        /// output is 32-bit float samples in the layout's channel order, or
        /// left and right (--format wav, pcm, caf or w64; --sample-format
        /// for integers, --split-mono for a file of each); 5.1 and 2.0 are the
        /// downmixes the stream's warp mode names, or --warp-mode, and 5.1.2
        /// and 5.1.4 have their surrounds where it puts them. The
        /// loudspeakers are the panner targets of ETSI TS 103 448 annex A
        /// (for objects, the 9.1.6 tops take the measured front and rear
        /// targets of 7.1.4 and middle targets of 7.1.2),
        /// and objects behind the front and above ear level are trimmed
        /// as its clause 5.3 says, by the stream's trims (2.0 by those of the
        /// 5.1 it folds; 7.1.4 and 9.1.6 only by trims the stream gives; a
        /// stream's own trims as Dolby's renderer was measured to apply
        /// them). Bed channels are rendered as objects at their nominal
        /// positions and trimmed there, as Dolby's renderer was measured to,
        /// where that was measured; elsewhere they follow table 6, untrimmed
        /// (on 9.1.6 BS.2127-1 clause 8, trimmed by the stream's own trims
        /// alone, the LFE never). A stream without an object programme is
        /// refused. For both TrueHD Atmos and E-AC-3 JOC, 2.0,
        /// 5.1, 5.1.2, 5.1.4, 7.1, 7.1.2, 7.1.4 and 9.1.6 passed exams against
        /// Dolby's renderer. Binaural is that 7.1.4 through the HRIR set given
        /// with --hrir, not Dolby's headphone sound. See docs/render.md for
        /// the results.
        #[arg(long, value_name = "LAYOUT|binaural", value_parser = oadec_engine::render::target_named)]
        render: Option<oadec_engine::render::Target>,
        /// With --render, TrueHD timing: the measured Reference Player timing
        /// (`player`, the default) or exact stream positions and ramps
        /// (`stream`). E-AC-3 JOC uses stream timing in either mode.
        #[arg(long, value_enum, value_name = "MODE")]
        render_timing: Option<RenderTimingArg>,
        /// --render binaural: the head-related impulse responses to fold the
        /// render through, an HRIR set of oadec's own (FILE.wav and FILE.json
        /// beside it) that tools/sofa_to_hrir.py makes from a SOFA file.
        /// oadec carries none; docs/render.md says where to find one. Its
        /// sample rate must be the stream's.
        #[arg(long, value_name = "FILE")]
        hrir: Option<PathBuf>,
        /// --render binaural: the level of the LFE in both ears, in dB, or
        /// off. 5.5 when absent, the level of the binaural output of Dolby's
        /// Atmos renderer (docs/render.md).
        #[arg(long, value_name = "DB|off", value_parser = args::LfeArg::parse, allow_hyphen_values = true)]
        binaural_lfe: Option<args::LfeArg>,
        /// PCM/WAV/CAF/W64: channel order of the samples; `interchange` when
        /// absent. An object output has the order of its format.
        #[arg(long, value_enum)]
        order: Option<OrderArg>,
        /// Keep access units flagged as duplicates at seamless branches.
        #[arg(long)]
        keep_duplicates: bool,
        /// TrueHD: what to do with an access unit that cannot be read. conceal
        /// (the default): write a unit of silence in its place, keep the
        /// substreams it damaged silent until their next restart header, and
        /// fill a stretch of the file that could not be read with the silence
        /// it took, so everything after stays where it belongs in time; the run
        /// says what it concealed and exits 7. stop: end the decode at the
        /// unit (exit 2) and pass over a stretch that could not be read, which
        /// leaves the output that much shorter.
        #[arg(long, value_enum, value_name = "MODE")]
        on_error: Option<OnErrorArg>,
        /// TrueHD: what to do with a burst after access units that are missing
        /// from the stream. What follows such a place, up to the next restart
        /// header, decodes to samples that may be wrong, and as loud as full
        /// scale. mute (the default): where they rise 6 dB over the half second
        /// before the loss, or to -1 dBFS, silence from there to the restart
        /// header, of the presentation, or in an object output or a render of
        /// the object or bed channel it is in; the run says what it muted and
        /// exits 7. keep: write what was decoded.
        #[arg(long, value_enum, value_name = "MODE")]
        on_burst: Option<args::OnBurstArg>,
        /// Write silence where access units or frames are missing from the
        /// stream, so that what follows stays where it belongs in time. Only
        /// a part whose length the stream proves is filled: by the output
        /// timing and the distance of the restart headers of a TrueHD stream,
        /// or by the JOC sequence counter of an E-AC-3 one. Each part that
        /// is missing is told, filled or not, and a run that fills one exits
        /// 7. Off when absent. docs/truehd.md says what proves a length.
        #[arg(long)]
        fill_missing: bool,
        /// Conceal an E-AC-3 frame with a failed checksum, and one whose
        /// header does not read where the stream proves its place (default);
        /// or decode the body of the first and drop the second. Both modes
        /// report the damage. AC-3 output is identical under both modes.
        #[arg(long, value_enum, value_name = "MODE")]
        on_crc_error: Option<args::OnCrcErrorArg>,
        /// TrueHD: begin the output this many seconds into the stream, at the
        /// first access unit at or after it that carries a major sync. What is
        /// written is the tail of a full decode, sample for sample, because a
        /// restart header re-initialises every substream. E-AC-3 is refused:
        /// its decoder carries enhanced coupling, a held frame and a pre-noise
        /// queue across frames, so a frame is not a clean entry point.
        #[arg(long, value_name = "SECONDS")]
        start: Option<f64>,
        /// TrueHD: decode on N threads, 1 to 16: this one and N - 1 that read
        /// runs of access units ahead of it, each from a major sync. 1 when
        /// absent: no other thread decodes. What is written and said is the
        /// same for every N. 3 is about as fast as it gets, because the
        /// checks of the stream beside the decode then take longer than the
        /// decode; more threads take more memory. Presentation 0 is decoded
        /// on one thread whatever N is (docs/truehd.md). On an AC-3 or
        /// E-AC-3 stream it changes nothing, and says so; -p all refuses it.
        #[arg(long, value_name = "N", value_parser = clap::value_parser!(u8).range(1..=oadec_engine::threads::MOST_THREADS as i64))]
        threads: Option<u8>,
        /// DAMF: write only .atmos and .atmos.metadata. Audio damage may go
        /// undetected. Dolby tools require the .atmos.audio file to open the set.
        #[arg(long)]
        metadata_only: bool,

        /// DAMF/ADM: write the coded bed channels only instead of the full 7.1.2 bed.
        #[arg(long)]
        no_bed_conform: bool,
        /// DAMF/ADM: write every metadata update as an event, even unchanged ones.
        #[arg(long)]
        all_events: bool,
        /// ADM: write the creator string that the Dolby validators and encoders
        /// require before they accept an ADM BWF file ("Created using Dolby
        /// equipment"); the DAMF output needs no such marker.
        #[arg(long)]
        dolby_origin_tag: bool,
        /// DAMF/ADM: also write the loss ledger (what the output could not carry of
        /// the programme) as JSON to this file.
        #[arg(long, value_name = "FILE")]
        loss_report: Option<PathBuf>,
        /// DAMF/ADM: intermediate-spatial-format (ISF) objects, which neither
        /// format can place: refuse the decode (`error`, and what is done
        /// when this is absent), or write the output without them and declare
        /// the loss (`drop`, exit 4). A sample output (PCM, WAVE, CAF,
        /// Wave64) needs no policy: it decodes the ISF channels and labels
        /// them M1, M2, ... (MULZ).
        /// There is no `objects`: no public source gives the ring elevations
        /// or channel positions an object output would need.
        #[arg(long, value_enum)]
        isf: Option<IsfArg>,
        /// ADM: write a programme that is not at 48 kHz although the Dolby Atmos
        /// master ADM profile requires 48 kHz; the file is declared outside the
        /// profile (exit 4). Without it such a programme is refused.
        #[arg(long)]
        adm_allow_non_profile_rate: bool,
        /// DAMF: frame rate written to the `.atmos` header (header data for
        /// picture-locked workflows; event timing is in samples); 24 when
        /// absent.
        #[arg(long, value_parser = ["23.976", "24", "25", "29.97", "30"])]
        fps: Option<String>,
        /// ADM: how interpolation lengths are written: the profile's fixed 250
        /// samples (`profile`, what Dolby's converters write and what is done
        /// when this is absent) or the source ramps (`real`: BS.2076, outside
        /// the profile; marked in the file, refuses --dolby-origin-tag).
        #[arg(long, value_enum)]
        adm_interpolation: Option<InterpolationArg>,
        /// DAMF/ADM: the warp mode the output names: the one the stream
        /// declares (`stream`; of a TrueHD stream, that of its first whole
        /// payload), a given one, or `none`, which Dolby's encoders read as
        /// warping. Without this the output names the stream's (since round
        /// 10; `none` is the output of 0.12.0). See docs/dolby-tools.md.
        /// --render 5.1, 2.0, 5.1.2 or 5.1.4: the warp mode the render
        /// follows, the stream's when this is absent (docs/render.md).
        #[arg(long, value_enum, value_name = "MODE")]
        warp_mode: Option<WarpArg>,
        /// DAMF: the trim configurations the header writes: the stream's
        /// (`stream`: those the first payload declares, every trim and
        /// balance it gives a value for; of a TrueHD stream, those of its
        /// first whole payload) or `none`, which counts them as dropped.
        /// Without this the set writes the stream's (since round 10; `none`
        /// is the output of 0.12.0). See docs/oamd.md.
        #[arg(long, value_enum, value_name = "MODE")]
        trim_mode: Option<TrimModeArg>,
        /// AC-3/E-AC-3 to samples: leave out the first 256 samples, the
        /// decoder's delay, so that the output lines up with the object
        /// outputs and --render of the same stream, which never have it. The
        /// output is that much shorter, and the report gives the count
        /// (dropped_delay_samples). With --on-layout-change split a part that
        /// begins where the sampling frequency or the channels of the core
        /// change loses its first 256 too, since the decoder begins anew
        /// there. Off when absent; a TrueHD stream, an object output and
        /// --render refuse it.
        #[arg(long)]
        drop_decoder_delay: bool,
        /// E-AC-3: write only the 5.1-compatible channels of the independent
        /// substream instead of the whole programme, which is what a decoder
        /// limited to 5.1 produces (clause E.2.8.2).
        #[arg(long)]
        core_only: bool,
        /// E-AC-3: substitute zeros instead of dither for zero-bit mantissas.
        #[arg(long)]
        no_dither: bool,
        /// E-AC-3: skip transient pre-noise processing (clause E.3.7), which
        /// the reference decoder applies; for measuring what it changes.
        #[arg(long)]
        no_tpnp: bool,
        /// E-AC-3: decode enhanced coupling with the full complex process of
        /// ATSC A/52:2018 clause E.3.5.5 instead of the amplitude-only one
        /// both Dolby decoders implement.
        #[arg(long)]
        ecpl_spec: bool,
        /// JOC: leave the objects at the level of the coded downmix instead of
        /// restoring the clip gain the encoder took off.
        #[arg(long)]
        no_clip_gain: bool,
        /// JOC: take the 90-degree phase shift of downmix configurations 3
        /// and 4 back out by rotating every subband alike, the lowest one
        /// included, instead of correcting the lowest one the way the Dolby
        /// decoder does; for measuring what the correction changes.
        #[arg(long)]
        flat_quadrature: bool,
        /// JOC: read a sparse matrix exactly as clause 6.6.2 prints it,
        /// rather than as Dolby's decoder reads it; for measuring the
        /// difference the two corrections make.
        #[arg(long)]
        sparse_as_printed: bool,
        /// JOC: put the steep switch of clause 6.6.5 one slot after the
        /// offset names, the way the printed pseudo-code reads, rather than
        /// where Dolby's decoder puts it; for measuring the difference.
        #[arg(long)]
        steep_as_printed: bool,
        /// JOC: which decoder the objects follow where the standard prints no
        /// rule or one Dolby's decoder does not keep: the first frame, a
        /// restart of the JOC sequence counter (a splice) and a gap in it.
        /// dolby, the default (it was standard up to 0.12.0: a change of the
        /// default output), follows Dolby Reference Player 4.3 where it was
        /// measured (docs/joc.md says which rules were); standard is clause
        /// 6.6.5 as printed, the decode of 0.12.0 and earlier. It acts on an
        /// E-AC-3 stream with --format damf or adm, or with --render. Given
        /// by name, dolby and dolby-unmuted are said on stderr, and elsewhere
        /// say so and change nothing; standard and the default are not said.
        #[arg(long, value_enum, value_name = "DECODER")]
        joc_compat: Option<JocCompatArg>,
        /// JOC measurement: hold the matrices back by this many time slots
        /// instead of the measured alignment; announced on stderr and recorded
        /// in the loss report.
        #[arg(long, hide = true, value_name = "SLOTS")]
        joc_lag: Option<usize>,
        /// JOC measurement: how the lowest subband of a phase-shifted channel
        /// is treated; announced on stderr and recorded in the loss report.
        #[arg(long, hide = true, value_enum)]
        joc_low_band: Option<JocLowBandArg>,
        /// JOC measurement: which downmix channels carry the 90-degree phase
        /// shift and which way it is taken out, instead of what the downmix
        /// configuration says; announced on stderr and recorded in the loss
        /// report.
        #[arg(long, hide = true, value_name = "CH,CH:+|-|none", value_parser = JocPhase::parse)]
        joc_phase: Option<JocPhase>,
        /// JOC measurement: an operator on the lowest subband of the
        /// phase-shifted channels instead of the one measured on the Dolby
        /// decoder, from a file of a tap a line (real part, imaginary part);
        /// announced on stderr and recorded in the loss report.
        #[arg(
            long,
            hide = true,
            value_name = "FILE",
            value_parser = JocLowFir::read,
            conflicts_with_all = ["flat_quadrature", "joc_low_band"]
        )]
        joc_low_fir: Option<JocLowFir>,
        /// JOC measurement: after the decode, write what the object path
        /// holds, time slot by time slot, into DIR (f64 planes and
        /// index.json); DIR must hold no files. The objects written are
        /// unchanged.
        #[arg(long, hide = true, value_name = "DIR")]
        joc_tap: Option<PathBuf>,
        /// JOC measurement: under --joc-tap, take a stream that begins with
        /// channels alone from its first frame on, as a render does. Without
        /// this the tap refuses such a stream.
        #[arg(long, hide = true, requires = "joc_tap")]
        joc_tap_leading_channels: bool,
        /// PCM/WAV/CAF/W64: what to do when the channels or the sampling
        /// frequency change in the middle of the stream. stop: end the output
        /// at the unit that changed (exit 7), which is what a decode to standard
        /// output does when this is absent, since a receiver of headerless
        /// samples cannot be told their width changed. fixed: keep the layout
        /// of the first frame group, with silence in the channels a group does
        /// not carry (exit 7), which is what an E-AC-3 decode to a file does
        /// when this is absent; a TrueHD stream refuses it. split: go on in a
        /// file of its own (NAME.002.wav, ...); a change it followed is no
        /// fault by itself. No layout holds two sampling frequencies: an AC-3
        /// or E-AC-3 stream whose sampling frequency changes ends there under
        /// fixed, and when this is absent, too (exit 7). With --core-only the
        /// channels are those of the core. DAMF/ADM: an object output takes
        /// split alone, and writes a set for each configuration of a TrueHD
        /// stream, or for each part of an E-AC-3 programme that has objects
        /// (OUT.atmos, OUT.002.atmos, ...; OUT.wav, OUT.002.wav, ... for ADM);
        /// the parts of such a programme that are channels alone are in no
        /// set. --render refuses it.
        #[arg(long, value_enum, value_name = "POLICY")]
        on_layout_change: Option<LayoutChangeArg>,
        /// The report of the decode as JSON, instead of the
        /// summary in text: on standard output, or on standard error when the
        /// samples go to standard output (-o -).
        #[arg(long)]
        json: bool,
        /// Write the JSON report of the decode to FILE, `-`
        /// for standard output, which -o - refuses.
        #[arg(long, value_name = "FILE")]
        report: Option<PathBuf>,
        /// Write JSON Lines events to FILE, or to standard output with `-`.
        #[arg(long, value_name = "FILE")]
        events: Option<PathBuf>,
        /// Measurement of a decode that reads or writes a pipe: write how the
        /// queue between the reader and the decode was used, and how many
        /// bytes were read, as JSON to FILE.
        #[arg(long, hide = true, value_name = "FILE")]
        pipeline_stats: Option<PathBuf>,
        /// AC-3/E-AC-3: the programme to read, by the substream id of its
        /// independent substream (0 to 7); programme 0 when absent, as
        /// always. A programme the stream does not carry is an error that
        /// names the ones it does (exit 2). A TrueHD stream refuses it.
        /// `all`: every programme the stream carries, in one pass, each to a
        /// file of its own (OUT.g0.wav, OUT.g1.wav, ...), each the file
        /// --programme N writes; to samples in a file only.
        #[arg(long, value_name = "N|all")]
        programme: Option<ProgrammeArg>,
        /// AC-3/E-AC-3 to samples, EXPERIMENTAL: decorrelate the coupled
        /// channels of an E-AC-3 programme in 2/0, 3/2 or 7.1 (a 3/2 core and
        /// a dependent substream of the side and rear pairs), by a rule
        /// measured on Dolby's decoder; a decode with it is not claimed to
        /// equal Dolby's. Best with the default of --aht-coupling-fill, which
        /// it does not set. Off when absent; the report says where it was
        /// applied and why not elsewhere. An AC-3 stream and a programme
        /// with dependent substreams in any other arrangement are decoded as
        /// without it; where a further dependent substream follows the one
        /// of 7.1, the core and the 7.1 substream are decorrelated and the
        /// further one is not (not measured). With --core-only the core of
        /// 7.1 is decorrelated as in the whole programme. An object output
        /// and a TrueHD stream refuse it.
        #[arg(long)]
        decorrelate: bool,
        /// E-AC-3: what the coefficients without bits of a coupling channel
        /// coded with the hybrid transform give the coupled channels. dolby
        /// (the default) draws the dither Dolby Reference Player 4.3 was
        /// measured to draw there; none leaves them at zero, as the standard
        /// has them and as every version up to 0.14.0 did unasked. Enhanced
        /// coupling takes none, and with --no-dither nothing is drawn,
        /// whichever is chosen. dolby is said on stderr where it is given;
        /// with --no-dither and in a TrueHD stream it is not refused, and
        /// says that it changes nothing there.
        #[arg(long, value_enum, value_name = "FILL")]
        aht_coupling_fill: Option<crate::args::AhtCouplingFillArg>,
    },
    /// Check a finished DAMF set or ADM BWF file by itself: its header, its
    /// events and its audio against each other. Nothing is written.
    ///
    /// Exits 0 where no error is found (warnings can be), 7 on an error, and 2
    /// where the file cannot be read or is no master.
    MasterCheck {
        /// The .atmos file of a DAMF set, whose other two files are read from
        /// its folder alone, or an ADM BWF file.
        file: PathBuf,
        /// Machine-readable JSON instead of text.
        #[arg(long)]
        json: bool,
    },
    /// Decode and compare sample by sample with a reference PCM file (TrueHD: integer
    /// formats; E-AC-3: 32-bit float, judged on the SNR because decoders dither), or,
    /// with --metadata, the object metadata of two files.
    Compare {
        /// With --metadata also the .atmos file of a DAMF set. Raw TrueHD (.thd/.mlp) or AC-3 / E-AC-3 (.ac3/.ec3) elementary
        /// stream, or a Matroska (.mkv/.mka) or MP4 (.mp4/.m4a/.mov) file with
        /// a track of one; `-` reads any of them from standard input.
        file: PathBuf,
        /// Reference PCM file (headerless, interleaved).
        #[arg(short, long, required_unless_present = "metadata")]
        reference: Option<PathBuf>,
        /// TrueHD: presentation to decode; 2 when absent.
        #[arg(short, long)]
        presentation: Option<usize>,
        /// TrueHD: sample format of the reference; s32le when absent. The
        /// reference of an AC-3 or E-AC-3 stream is 32-bit float.
        #[arg(long, value_enum)]
        reference_format: Option<RefFormat>,
        /// Channel order of the reference.
        #[arg(long, value_enum, default_value_t = OrderArg::Interchange)]
        order: OrderArg,
        /// TrueHD: keep access units flagged as duplicates at seamless branches.
        #[arg(long)]
        keep_duplicates: bool,
        /// How many mismatches to list.
        #[arg(long, default_value_t = 10)]
        report: usize,
        /// Bytes to skip at the start of the reference (a container header).
        #[arg(long, default_value_t = 0)]
        reference_skip: u64,
        /// E-AC-3: compare only the 5.1-compatible channels of the independent
        /// substream instead of the whole programme, which is what a reference
        /// decoder limited to 5.1 produces (clause E.2.8.2).
        #[arg(long)]
        core_only: bool,
        /// E-AC-3: substitute zeros instead of dither for zero-bit mantissas.
        #[arg(long)]
        no_dither: bool,
        /// E-AC-3: skip transient pre-noise processing (clause E.3.7), which
        /// the reference decoder applies; for measuring what it changes.
        #[arg(long)]
        no_tpnp: bool,
        /// E-AC-3: decode enhanced coupling with the full complex process of
        /// ATSC A/52:2018 clause E.3.5.5 instead of the amplitude-only one
        /// both Dolby decoders implement.
        #[arg(long)]
        ecpl_spec: bool,
        /// E-AC-3: list the N blocks with the largest deviation.
        #[arg(long, default_value_t = 0)]
        worst: usize,
        /// AC-3/E-AC-3: the programme to read, by the substream id of its
        /// independent substream (0 to 7); programme 0 when absent, as
        /// always. A programme the stream does not carry is an error that
        /// names the ones it does (exit 2). A TrueHD stream refuses it.
        #[arg(long, value_name = "N", value_parser = clap::value_parser!(u8).range(0..=7))]
        programme: Option<u8>,
        #[command(flatten)]
        objects: compare_metadata::Args,
    },
    /// Print the side information of one E-AC-3 frame, block by block.
    #[command(hide = true)]
    Eac3Blocks {
        /// Raw E-AC-3 (.ec3/.eac3/.ac3) elementary stream, or a
        /// Matroska (.mkv/.mka) or MP4 (.mp4/.m4a/.mov) file with a track of one;
        /// `-` reads any of them from standard
        /// input.
        file: PathBuf,
        /// Index of the frame group (an independent substream and the
        /// dependent substreams that follow it), counted from 0.
        #[arg(long)]
        frame: u64,
        /// Which substream of the group: 0 is the independent one.
        #[arg(long, default_value_t = 0)]
        part: usize,
        /// Also print the exponents and bit allocation of every coded channel.
        #[arg(long)]
        detail: bool,
    },
    /// Print where each part of every E-AC-3 syncframe sits, as bit ranges
    /// (for tools that change one region on purpose).
    #[command(hide = true)]
    Eac3Fields {
        /// Raw E-AC-3 (.ec3/.eac3) elementary stream, or `-` to read one from
        /// standard input.
        file: PathBuf,
        /// Machine-readable JSON; the only output there is.
        #[arg(long, required = true)]
        json: bool,
    },
    /// Write a Dolby Atmos master from a scene description, so a decode can be
    /// checked against authored metadata rather than against another decoder.
    #[command(hide = true)]
    AtmosAuthor {
        /// Scene description (JSON).
        scene: PathBuf,
        /// Output base name; `.atmos`, `.atmos.metadata` and `.atmos.audio`
        /// are appended.
        #[arg(short, long)]
        output: PathBuf,
    },
    /// Split a Blu-ray audio dump that interleaves TrueHD access units with
    /// the AC-3 core frames of the same track into the two streams.
    ThdDemux {
        /// The interleaved dump.
        file: PathBuf,
        /// Where to write the TrueHD elementary stream.
        #[arg(short, long)]
        output: PathBuf,
        /// Where to write the AC-3 core; without it the core is dropped.
        #[arg(long)]
        core: Option<PathBuf>,
    },
    /// Rewrite the standard coupling of an E-AC-3 stream as enhanced coupling,
    /// which few encoders write and no stream of a library carries.
    #[command(hide = true)]
    Eac3EcplInject {
        /// Raw E-AC-3 elementary stream that uses coupling.
        file: PathBuf,
        /// Where to write the converted stream.
        #[arg(short, long)]
        output: PathBuf,
        /// Highest `ecplchaos` code to write (0 to 7). The random values the
        /// chaos term scales are the decoder's own, so anything above zero
        /// makes two decoders differ by design; zero keeps the stream
        /// comparable.
        #[arg(long, default_value_t = 0)]
        chaos: u32,
        /// Write a zero angle everywhere, leaving only the amplitude path.
        #[arg(long)]
        flat_angle: bool,
        /// Write unity amplitude everywhere, so only the dither can differ.
        #[arg(long)]
        flat_amp: bool,
        /// `ecplangleintrp`: 0 or 1 fixed, 2 to alternate per block.
        #[arg(long, default_value_t = 2)]
        interp: u32,
        /// A plan file that sets every enhanced coupling code it names (see
        /// ecpl_inject.rs and docs/eac3.md); the shape flags fill the rest.
        #[arg(long, value_name = "FILE")]
        plan: Option<PathBuf>,
    },
    /// Rewrite `joc_dmx_config_idx` (table 47) in every JOC payload of an
    /// E-AC-3 stream and change nothing else, to ask a decoder what it does
    /// with the same audio under a different downmix configuration.
    Eac3JocConfig {
        /// Raw E-AC-3 elementary stream carrying JOC.
        file: PathBuf,
        /// Where to write the relabelled stream.
        #[arg(short, long)]
        output: PathBuf,
        /// The configuration to write: 0 and 3 are the ones encoders use.
        #[arg(long)]
        dmx_config: u8,
    },
    /// Rewrite `joc_offset_ts_bits` (clause 6.3.4.4) in every JOC payload of an
    /// E-AC-3 stream and change nothing else, to ask a decoder where it puts
    /// the steep switch when the field says something different.
    Eac3JocOffset {
        /// Raw E-AC-3 elementary stream carrying JOC.
        file: PathBuf,
        /// Where to write the rewritten stream.
        #[arg(short, long)]
        output: PathBuf,
        /// The value to transmit, 0 to 31; the decoder's `joc_offset_ts` is
        /// one more than this (clause 6.3.4.4).
        #[arg(long)]
        offset_ts_bits: u8,
    },
    /// Recompute the checksums of a stream that was changed on purpose, so
    /// that a parser takes the change at its word. The protection of the
    /// metadata and the lossless checks are left as they are.
    #[command(hide = true)]
    Repair {
        /// Raw TrueHD (.thd/.mlp) or AC-3 / E-AC-3 (.ac3/.ec3) elementary stream.
        file: PathBuf,
        /// Where to write the stream with its checksums recomputed.
        #[arg(short, long)]
        output: PathBuf,
        /// Machine-readable JSON instead of text.
        #[arg(long)]
        json: bool,
    },
}

/// What `-p all` with an object output is told.
const EVERY_IS_SAMPLES: &str = "-p all writes every presentation of a TrueHD stream as samples, \
     a file each; an object output is of presentation 3: ask for --format pcm, wav, caf or w64";

/// What `-p all` to standard output, or with a report of a stream decode, is
/// told.
const EVERY_IS_FILES: &str = "-p all writes every presentation to a file of its own \
     (OUT.p0.wav, OUT.p1.wav, ...): name a file, and leave out -o - and --on-layout-change, \
     which are of the decode of one presentation; --pipeline-stats is of a decode that reads \
     the stream once, which -p all is with --json or --report";

/// What `-p all` with `--on-error stop` is told.
const EVERY_CONCEALS: &str = "-p all conceals an access unit it cannot read, as decode does \
     when --on-error is absent: --on-error stop is of the decode of one presentation";

/// What `-p all` with an option of another decode is told.
const EVERY_TAKES_LITTLE: &str = "-p all decodes a TrueHD stream to samples: it takes --format, \
     --order and --keep-duplicates, and none of the options of an object output or of an AC-3 \
     family decode";

/// What `-p all` with `--threads` is told.
const EVERY_IS_ON_ONE_THREAD: &str = "-p all decodes every presentation in one pass on one \
     thread: --threads reads ahead for the decode of one presentation";

/// What `--sample-format` or `--split-mono` with an object output is told.
const SAMPLE_FORM_IS_SAMPLES: &str = "--sample-format and --split-mono shape a decode to \
     samples: they apply to --format pcm, wav, caf or w64 and to --render; an object output \
     writes the samples its format names";

/// What `--bext` with anything but a WAVE file is told.
const BEXT_IS_WAVE_FILES: &str = "--bext writes a chunk of a WAVE file: it applies to \
     --format wav, the default, to a file (not -o -), and to --render";

/// What `--warp-mode` with a sample output is told.
const WARP_IS_OBJECTS: &str = "--warp-mode applies to --format damf or adm, and to \
     --render 2.0, 5.1, 5.1.2 or 5.1.4";

/// What `--joc-tap` on anything but the object decode of an E-AC-3 stream is
/// told.
const JOC_TAP_IS_EAC3_OBJECTS: &str = "--joc-tap reads the JOC object decode: it applies to an \
     E-AC-3 stream with --format damf or adm";

/// What `--joc-tap` beside `--fill-missing` is told: the tap is a decode of its
/// own, of the frames that are there.
const TAP_IS_NOT_FILLED: &str = "--joc-tap writes what the frames of the stream give, without \
     silence for those that are missing, so it cannot be combined with --fill-missing";

/// What `--joc-tap` beside `--on-layout-change split` is told: the tap is of
/// one output, and ends with the first objects.
const JOC_TAP_IS_ONE_OUTPUT: &str = "--joc-tap reads the objects of one output, up to where \
     they end, so it cannot be combined with --on-layout-change split";

/// Exit code when a verification finds non-conformance.
const EXIT_NONCONFORMANT: u8 = 7;

/// The track of a file in a run: the one `--track` names, whether the command
/// is one that reads tracks, and the one that is read.
#[derive(Default)]
struct OfTrack {
    wanted: Option<u64>,
    reads: bool,
    read: Option<ContainerTrack>,
}

thread_local! {
    static TRACK: RefCell<OfTrack> = RefCell::default();
}

fn track_wanted() -> Option<u64> {
    TRACK.with_borrow(|of| of.wanted)
}

/// The track of a file the run reads, if it reads one.
fn track_read() -> Option<ContainerTrack> {
    TRACK.with_borrow(|of| of.read.clone())
}

/// The run reads `track`, and says so. Every way to a track goes through
/// here, and it is closed to a command [`check_track`] has not let in.
#[allow(clippy::print_stderr, reason = "printing is what this one is for")]
fn reading(track: &ContainerTrack) -> anyhow::Result<()> {
    TRACK.with_borrow_mut(|of| {
        anyhow::ensure!(of.reads, "this command reads no track of a file");
        of.read = Some(track.clone());
        eprintln!("{}", track.line());
        Ok(())
    })
}

/// The stream a command line names: a file, or standard input for `-`, which
/// is read to its end here, before the command starts.
fn stream_named(file: &Path) -> anyhow::Result<Source> {
    let source = Source::named(file, track_wanted())?;
    recorded(progress::watched(source))
}

/// `source`, whose outputs are those of the run.
fn recorded(source: Source) -> anyhow::Result<Source> {
    outcome::recorded_in(source.record());
    if let Some(track) = source.track() {
        reading(track)?;
    }
    Ok(source)
}

/// The stream a command line names, where the command reads it in one
/// pass: a file, or standard input for `-`, read as it arrives
/// ([`Source::once`]).
fn stream_once(file: &Path) -> anyhow::Result<Source> {
    if file.as_os_str() == STDIN {
        let source = Source::stdin_once(track_wanted())?;
        recorded(source.watched(progress::unmeasured()))
    } else {
        stream_named(file)
    }
}

/// A stream that is read once by a command that opens it itself.
struct Opened {
    reader: Box<dyn std::io::Read + Send>,
    /// What reports call it.
    name: String,
    watcher: Arc<dyn Watcher>,
    track: Option<ContainerTrack>,
}

/// What a command reads of `file`, or of standard input without one, which it
/// calls `name` and of which it tells `watcher`.
fn opened(
    file: Option<std::fs::File>,
    name: String,
    watcher: Arc<dyn Watcher>,
) -> anyhow::Result<Opened> {
    let wanted = track_wanted();
    let (reader, track) = match file {
        Some(file) => source::opened(file, &name, wanted)?,
        None => source::arriving(source::piped_stdin()?, &name, wanted)?,
    };
    let Some(track) = track else {
        return Ok(Opened {
            reader,
            name,
            watcher,
            track,
        });
    };
    reading(&track)?;
    Ok(Opened {
        reader,
        name: track.of(&name),
        watcher: track.watched(watcher),
        track: Some(track),
    })
}

/// Why `command` reads no track of a file, and the file it names; `None` for
/// a command that does. A new command has to be put on one side or the other.
fn reads_no_track(command: &Command) -> Option<(Option<&Path>, &'static str)> {
    const REWRITES: &str = "the command writes the bytes of a raw stream again with some of them \
         changed, and does not write Matroska or MP4; extract the track first";
    match command {
        Command::ThdDemux { file, .. } => Some((
            Some(file),
            "the command takes apart a dump in which the units of two streams follow each other, \
             and a track of a Matroska or MP4 file is one stream; extract the track first",
        )),
        Command::Eac3Fields { file, .. } => Some((
            Some(file),
            "the command says where in the file the parts of a frame are, for tools that change \
             them there, and a place in a track is not that place in the Matroska file or MP4 \
             file; extract the track first",
        )),
        Command::Repair { file, .. }
        | Command::Eac3EcplInject { file, .. }
        | Command::Eac3JocConfig { file, .. }
        | Command::Eac3JocOffset { file, .. } => Some((Some(file), REWRITES)),
        Command::MasterCheck { file, .. } => Some((
            Some(file),
            "the command takes a finished master, the .atmos file of a DAMF set or an ADM BWF \
             file, and no stream",
        )),
        Command::Rules { .. } | Command::AtmosAuthor { .. } => {
            Some((None, "the command reads no stream"))
        }
        Command::Info { .. }
        | Command::Verify { .. }
        | Command::Au { .. }
        | Command::Emdf { .. }
        | Command::Oamd { .. }
        | Command::Decode { .. }
        | Command::Compare { .. }
        | Command::Eac3Blocks { .. } => None,
    }
}

/// Refuses a file with tracks, or a track of one, to a command that reads none,
/// and lets the others read a track.
fn check_track(command: &Command) -> anyhow::Result<()> {
    let Some((file, why)) = reads_no_track(command) else {
        TRACK.with_borrow_mut(|of| of.reads = true);
        return Ok(());
    };
    anyhow::ensure!(track_wanted().is_none(), "--track does not apply: {why}");
    let Some(file) = file else {
        return Ok(());
    };
    if let Some(of) = Container::of_file(file) {
        return Err(not_read(of, &file.display().to_string(), why));
    }
    Ok(())
}

/// The refusal of the file `name`, which is of the kind `of`, and `why`.
fn not_read(of: Container, name: &str, why: &str) -> anyhow::Error {
    let a = if of == Container::Mp4 { "an" } else { "a" };
    anyhow::anyhow!("{name} is {a} {of} file, which this command does not read: {why}")
}

/// The raw stream `command` names, which reads no track: a file, which
/// [`check_track`] has looked at, or a pipe, by `-` or by its name, which is
/// looked at here, where its first bytes are kept.
fn raw_stream(command: &Command) -> anyhow::Result<Source> {
    let (file, why) = reads_no_track(command)
        .and_then(|(file, why)| Some((file?, why)))
        .context("the command names no raw stream")?;
    let (name, pipe) = if file.as_os_str() == STDIN {
        let stdin: Box<dyn std::io::Read + Send> = Box::new(source::piped_stdin()?);
        (STDIN_NAME.to_owned(), stdin)
    } else {
        let name = file.display().to_string();
        let open = std::fs::File::open(file).with_context(|| format!("opening {name}"))?;
        if open.metadata().is_ok_and(|of| of.is_file()) {
            return recorded(progress::watched(Source::file(file)));
        }
        (name, Box::new(open) as _)
    };
    let source =
        Source::once(&*name, pipe).map_err(|e| oadec_engine::pipeline::read_error(&name, e))?;
    let mut head = Vec::new();
    source.open()?.take(8).read_to_end(&mut head)?;
    if let Some(of) = Container::of(&head) {
        return Err(not_read(of, &name, why));
    }
    recorded(source.watched(progress::unmeasured()))
}

/// Writes a report of the stream: as text with `print`, or, where JSON is
/// asked for, what `json` gives, in one line where `compact`. A report of a
/// track of a file has the track with it, and what is wrong with the
/// file: `faulty` is the last word of a text on a stream with faults. Where
/// there is no report, `print` says so on standard error, and nothing is
/// written.
fn print_report(
    asked: AsReport,
    json: impl FnOnce() -> anyhow::Result<Option<serde_json::Value>>,
    print: impl FnOnce(bool, &mut dyn std::io::Write) -> anyhow::Result<()>,
    out: &mut dyn std::io::Write,
) -> anyhow::Result<()> {
    const RESULT: &str = "Result:            ";
    let Some(track) = track_read() else {
        return print(asked.json, out);
    };
    if asked.json {
        let Some(mut report) = json()? else {
            return print(true, out);
        };
        track.put_into(&mut report);
        if asked.compact {
            writeln!(out, "{report}")?;
        } else {
            writeln!(out, "{report:#}")?;
        }
        return Ok(());
    }
    let mut text = Vec::new();
    print(false, &mut text)?;
    // the end of the file is known once the stream has been read
    if !track.is_faulty() {
        return Ok(out.write_all(&text)?);
    }
    let mut findings = Findings::default();
    track.note(&mut findings);
    let text = String::from_utf8_lossy(&text);
    let verdict = text.rsplit_once(RESULT);
    let stream = verdict.map_or(&*text, |(stream, _)| stream);
    writeln!(
        out,
        "{stream}{:<19}{}",
        format!("{} file:", track.container()),
        findings.entries().join(", ")
    )?;
    if verdict.is_some() {
        writeln!(out, "{RESULT}{}", asked.faulty)?;
    }
    Ok(())
}

/// How a report is written ([`print_report`]).
#[derive(Clone, Copy)]
struct AsReport {
    json: bool,
    compact: bool,
    faulty: &'static str,
}

/// Tells the log of events what is wrong with the file `track` is read from,
/// and the record of the run that there is something.
fn tell_of_the_file(track: &ContainerTrack) {
    if !track.is_faulty() {
        return;
    }
    outcome::record().fault();
    if events::active() {
        let mut findings = Findings::default();
        track.note(&mut findings);
        for message in findings.entries() {
            events::warning_at("integrity", Severity::Error, message, None, true, false);
        }
    }
}

/// Says what was found of the file whose track the run read, and gives the
/// findings of it, none where it read none.
fn say_the_file(err: &mut dyn std::io::Write) -> std::io::Result<Findings> {
    let mut findings = Findings::default();
    if let Some(track) = track_read() {
        for line in track.said() {
            writeln!(err, "{line}")?;
        }
        track.note(&mut findings);
        tell_of_the_file(&track);
    }
    Ok(findings)
}

/// The exit code of a command that reports, where the stream was found to be
/// `clean`: a file that is cut or damaged fails it as well.
fn exit_of(clean: bool, err: &mut dyn std::io::Write) -> anyhow::Result<ExitCode> {
    let file = say_the_file(err)?;
    if !file.is_clean() {
        writeln!(err, "integrity: {}", file.entries().join(", "))?;
    }
    Ok(if clean && file.is_clean() {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(EXIT_NONCONFORMANT)
    })
}

/// The exit code of a delivery with `verdict` on the stream, and the last word
/// on it, what was found of the file of a track among it.
#[allow(clippy::print_stderr, reason = "printing is what this one is for")]
fn delivered(verdict: Verdict, err: &mut dyn std::io::Write) -> anyhow::Result<ExitCode> {
    let file = say_the_file(err)?;
    let verdict = match verdict {
        Verdict::Faulty if !file.is_clean() => {
            writeln!(err, "integrity: {}", file.entries().join(", "))?;
            verdict
        }
        _ if !file.is_clean() => file.report(err)?,
        _ => verdict,
    };
    outcome::record().judged(verdict);
    // Said once, here, where every decode path's verdict becomes an exit code
    // -- TrueHD and E-AC-3, samples and objects -- and only for a run that
    // ended clean. A decode that wrote its output and then failed a check must
    // not end on a word that reads as success.
    if matches!(verdict, Verdict::Clean) {
        eprintln!("done");
    }
    Ok(ExitCode::from(verdict.exit_code()))
}

/// Says what `--aht-coupling-fill` says of a decode of `source`, a stream
/// that is not of the AC-3 family, once it has opened: that it changes
/// nothing there (`args::aht_coupling_fill_said`). A stream that cannot be
/// opened ends on that error alone.
fn say_aht_coupling_fill_of_truehd(
    err: &mut dyn std::io::Write,
    given: Option<oadec_eac3::frame::AhtCouplingFill>,
    source: &Source,
) -> std::io::Result<()> {
    let Some(fill) = given else {
        return Ok(());
    };
    if fill != oadec_eac3::frame::AhtCouplingFill::None && eac3::is_eac3(source).is_ok() {
        crate::args::say_aht_coupling_fill(err, given, false, true)?;
    }
    Ok(())
}

/// Keeps early remarks until the engine announces an open object programme.
/// On acceptance the fill line still comes first. On refusal only the
/// engine's remarks are released.
struct ObjectRemarks<'a> {
    err: &'a mut dyn std::io::Write,
    fill: Option<&'static str>,
    pending: Vec<u8>,
}

impl std::io::Write for ObjectRemarks<'_> {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        let Some(fill) = self.fill else {
            return self.err.write(bytes);
        };
        self.pending.extend_from_slice(bytes);
        // `write_as` announces the programme after validating JOC and opening
        // the sink. Write calls can split the announcement across chunks.
        if self
            .pending
            .split(|&b| b == b'\n')
            .any(|line| line.starts_with(b"program: "))
        {
            self.fill = None;
            let pending = std::mem::take(&mut self.pending);
            writeln!(self.err, "{fill}")?;
            self.err.write_all(&pending)?;
        }
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.err.flush()
    }
}

impl Drop for ObjectRemarks<'_> {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let _ = self.err.write_all(&self.pending);
        }
    }
}

#[allow(
    clippy::too_many_arguments,
    reason = "the delivery and its existing diagnostic options"
)]
fn run_eac3_objects(
    source: &Source,
    output: &Path,
    options: &damf::Options,
    compat: JocCompat,
    compat_given: bool,
    fill_given: Option<oadec_eac3::frame::AhtCouplingFill>,
    report: object_report::Asked<'_>,
    err: &mut dyn std::io::Write,
) -> anyhow::Result<Verdict> {
    let input = source
        .output_guard()
        .with_context(|| format!("opening {}", source.name()))?;
    if let Some(dir) = output.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir)?;
    }
    damf::check_object_output(&input, output, options)?;
    let fill = args::aht_coupling_fill_said(fill_given, true, options.core.dither);
    let run = |err: &mut dyn std::io::Write| {
        if !report.enabled() && !events::active() {
            return eac3_objects::run_as(source, output, options, compat, compat_given, err);
        }
        let written = eac3_objects::write_as(source, output, options, compat, compat_given, err)?;
        written.print_summary(err)?;
        written.write_loss_report()?;
        report.finish_with(
            source,
            input,
            Some(written.output_report()),
            options.loss_report.as_deref(),
            written.findings(),
            |findings, err| written.report_findings(findings, err),
            err,
        )
    };
    let Some(fill) = fill else {
        return run(err);
    };
    let mut remarks = ObjectRemarks {
        err,
        fill: Some(fill),
        pending: Vec::new(),
    };
    if report.enabled() || events::active() {
        let result = run(&mut remarks);
        remarks.err.write_all(&remarks.pending)?;
        return result;
    }
    let result = eac3_objects::run_as(source, output, options, compat, compat_given, &mut remarks);
    remarks.err.write_all(&remarks.pending)?;
    result
}

#[cfg(test)]
#[test]
fn r14_p1_a_panic_releases_pending_object_remarks() {
    use std::io::Write as _;
    use std::panic::{AssertUnwindSafe, catch_unwind};

    let mut err = Vec::new();
    let result = catch_unwind(AssertUnwindSafe(|| {
        let mut remarks = ObjectRemarks {
            err: &mut err,
            fill: Some("accepted job"),
            pending: Vec::new(),
        };
        writeln!(remarks, "early remark").unwrap();
        panic!("before acceptance");
    }));
    assert!(result.is_err());
    assert_eq!(err, b"early remark\n");
}

/// Standard input, where the command line names it (`-`), to be read once as
/// it comes: the report commands read it so and hold nothing of it whole.
/// Refused where it is a terminal, in the words it always was.
fn piped(file: &Path) -> Option<anyhow::Result<Opened>> {
    (file.as_os_str() == STDIN).then(|| opened(None, STDIN_NAME.to_owned(), progress::unmeasured()))
}

/// `--joc-compat dolby` where it has nothing to act on -- a TrueHD stream,
/// a decode to samples -- is not refused (round 8, L14) and says so in one
/// line on stderr. The caller hands the decode, `run`, over once every
/// refusal of the command line has passed, and the line is said ahead of
/// the first thing the decode says, or after it if it says nothing
/// (`eac3_objects::JocCompatRemarks`): a run refused by the command line, or
/// by the decode once it has read what the stream is, says nothing of a mode
/// it never ran.
fn joc_compat_does_nothing<T>(
    given: Option<JocCompat>,
    err: &mut dyn std::io::Write,
    run: impl FnOnce(&mut dyn std::io::Write) -> anyhow::Result<T>,
) -> anyhow::Result<T> {
    // the default is not said, here or where it acts (round 10): under
    // `standard` the remarks are `err` to the byte
    let said = given.unwrap_or(JocCompat::Standard);
    let mut remarks = eac3_objects::JocCompatRemarks::new(said, err);
    let done = run(&mut remarks)?;
    remarks.finish()?;
    Ok(done)
}

/// Runs the command line `args` spells, the program's own name first, and
/// returns the exit code the process is to end with.
///
/// A command line that does not parse ends the process itself, with the usage
/// message and exit code 2, as it always has.
#[allow(clippy::print_stderr, reason = "printing is what this one is for")]
pub fn run<I, T>(args: I) -> ExitCode
where
    I: IntoIterator<Item = T>,
    T: Into<std::ffi::OsString> + Clone,
{
    let cli = Cli::from_arg_matches(&command_line().get_matches_from(args))
        .unwrap_or_else(|e| e.format(&mut command_line()).exit());
    TRACK.set(OfTrack {
        wanted: cli.track,
        ..OfTrack::default()
    });
    let mut event_paths = Vec::new();
    outcome::start(&cli.command);
    let result = files::check(&cli.command, &mut event_paths)
        .and_then(|_| events::start(&cli.command, &event_paths))
        .inspect_err(|_| outcome::refused())
        .and_then(|_| execute(cli.command));
    let failed = |err: anyhow::Error| {
        for line in oadec_engine::output::not_taken_back(&err) {
            eprintln!("{line}");
        }
        eprintln!("error: {err:#}");
        let chain = outcome::chain(&err);
        let kind = outcome::kind(&oadec_engine::Error::from(err));
        events::error(kind, &chain);
        outcome::failed(kind, &chain, 2);
        ExitCode::from(2)
    };
    let code = match result {
        Ok(code) => {
            outcome::ended(events::number_of(code));
            code
        }
        Err(err) => failed(err),
    };
    // a report that cannot be written fails the run it is of
    let code = match outcome::write() {
        Ok(()) => code,
        Err(err) => failed(err),
    };
    events::finish(code, &mut std::io::stderr())
}

#[allow(clippy::print_stderr, reason = "printing is what this one is for")]
fn execute(command: Command) -> anyhow::Result<ExitCode> {
    // Where a command writes: what it reports to stdout, what it remarks to
    // stderr. Neither is held locked while the command runs, so each line
    // goes out as it did when it was printed.
    let (mut stdout, mut summary_err, err) =
        (outcome::Out, std::io::stderr(), &mut std::io::stderr());
    let out: &mut dyn std::io::Write = if events::stdout() {
        &mut summary_err
    } else {
        &mut stdout
    };
    check_track(&command)?;
    match command {
        Command::Info {
            file,
            json,
            tracks: true,
            ..
        } => {
            anyhow::ensure!(
                track_wanted().is_none(),
                "--tracks lists every track, so it cannot be combined with --track"
            );
            Tracks::named(&file)?.print(json, out)?;
            Ok(ExitCode::SUCCESS)
        }
        Command::Info {
            file,
            json,
            programme,
            ..
        } => match piped(&file) {
            Some(stdin) => stdin.and_then(|stdin| {
                api::info_from(&stdin.name, stdin.reader, programme, Some(stdin.watcher))
            }),
            None => stream_named(&file).and_then(|source| api::info_of(&source, programme)),
        }
        .and_then(|report| {
            let asked = AsReport {
                json,
                compact: matches!(report, api::Info::Ac3(_)),
                faulty: "PROBLEMS",
            };
            let print = |json, out: &mut dyn std::io::Write| report.print(json, out, err);
            print_report(asked, || report.json(), print, out)?;
            exit_of(true, err)
        }),
        Command::Verify {
            file,
            json,
            decode,
            fail_on,
            max_per_rule,
            trace_fifo,
            require_disc,
            require_profile,
            census,
            programme,
            expected_seconds,
            events: _,
        } => {
            let asked = api::VerifyOptions {
                decode,
                fail_on: fail_on.as_deref().and_then(Severity::from_name),
                max_per_rule,
                trace_fifo,
                require_disc: require_disc
                    .iter()
                    .filter_map(|d| oadec_truehd::disc::Disc::from_id(d))
                    .collect(),
                census,
                programme,
                require_profile: require_profile
                    .iter()
                    .filter_map(|p| api::Profile::from_id(p))
                    .collect(),
                expected_seconds,
            };
            match piped(&file) {
                Some(stdin) => stdin.and_then(|stdin| {
                    api::verify_from(&stdin.name, stdin.reader, &asked, Some(stdin.watcher))
                }),
                None => stream_named(&file).and_then(|source| api::verify(&source, &asked)),
            }
            .and_then(|report| {
                if events::active() {
                    let threshold = asked.fail_on.unwrap_or(Severity::Error);
                    report.visit_diagnostics(|kind, severity, message| {
                        events::warning_at(
                            kind,
                            severity,
                            message,
                            None,
                            severity >= threshold,
                            false,
                        );
                    });
                    report.visit_unlisted(|kind, count| events::unlisted(kind, count, None));
                }
                let ac3 = matches!(report, api::Verified::Ac3(_));
                let asked = AsReport {
                    json,
                    compact: ac3,
                    faulty: if ac3 { "PROBLEMS" } else { "NON-CONFORMANT" },
                };
                let print = |json, out: &mut dyn std::io::Write| report.print(json, out, err);
                print_report(asked, || report.json(), print, out)?;
                exit_of(report.clean(), err)
            })
        }
        Command::Emdf { file, json, dump } => {
            let asked = emdf::Options { json, dump };
            match piped(&file) {
                Some(stdin) => stdin.and_then(|stdin| {
                    let watcher = Some(stdin.watcher);
                    emdf::report_from(&stdin.name, stdin.reader, watcher, &asked, out)
                }),
                None => stream_named(&file).and_then(|source| emdf::report(&source, &asked, out)),
            }
            .and_then(|report| {
                let asked = AsReport {
                    json,
                    compact: false,
                    faulty: "PROBLEMS",
                };
                print_report(
                    asked,
                    || report.json().map(Some),
                    |json, out| report.print(json, out),
                    out,
                )?;
                exit_of(report.clean(), err)
            })
        }
        Command::Oamd { file, json, dump } => {
            let asked = oamd::Options { json, dump };
            match piped(&file) {
                Some(stdin) => stdin.and_then(|stdin| {
                    let watcher = Some(stdin.watcher);
                    oamd::report_from(&stdin.name, stdin.reader, watcher, &asked, out)
                }),
                None => stream_named(&file).and_then(|source| oamd::report(&source, &asked, out)),
            }
            .and_then(|report| {
                let asked = AsReport {
                    json,
                    compact: false,
                    faulty: "PROBLEMS",
                };
                print_report(
                    asked,
                    || report.json().map(Some),
                    |json, out| report.print(json, out),
                    out,
                )?;
                exit_of(report.clean(), err)
            })
        }
        Command::Decode {
            file,
            output,
            presentation,
            format,
            sample_format,
            split_mono,
            bext,
            order,
            render,
            render_timing,
            hrir,
            binaural_lfe,
            keep_duplicates,
            on_error,
            on_burst,
            fill_missing,
            on_crc_error,
            start,
            threads,
            metadata_only,
            no_bed_conform,
            all_events,
            dolby_origin_tag,
            loss_report,
            isf,
            adm_allow_non_profile_rate,
            fps,
            adm_interpolation,
            warp_mode,
            trim_mode,
            drop_decoder_delay,
            core_only,
            no_dither,
            no_tpnp,
            ecpl_spec,
            no_clip_gain,
            flat_quadrature,
            sparse_as_printed,
            steep_as_printed,
            joc_compat,
            joc_lag,
            joc_low_band,
            joc_phase,
            joc_low_fir,
            joc_tap,
            joc_tap_leading_channels,
            on_layout_change,
            json,
            report,
            events: _,
            pipeline_stats,
            programme,
            decorrelate,
            aht_coupling_fill,
        } => 'decode: {
            let object_report = object_report::Asked {
                json,
                path: report.as_deref(),
            };
            if drop_decoder_delay
                && (render.is_some() || matches!(format, FormatArg::Adm | FormatArg::Damf))
            {
                break 'decode Err(anyhow::anyhow!(api::DROP_DELAY_IS_AC3_SAMPLES));
            }
            if fill_missing
                && (start.is_some() || metadata_only || on_error == Some(OnErrorArg::Stop))
            {
                break 'decode Err(anyhow::anyhow!(api::FILL_KEEPS_THE_TIME));
            }
            if fill_missing && joc_tap.is_some() {
                break 'decode Err(anyhow::anyhow!(TAP_IS_NOT_FILLED));
            }
            if metadata_only {
                let conflict = [
                    (
                        format != FormatArg::Damf || render.is_some(),
                        "requires --format damf without --render",
                    ),
                    (
                        output.as_os_str() == pipe::STDOUT,
                        "requires a named output base",
                    ),
                    (split_mono, "cannot be combined with --split-mono"),
                    (start.is_some(), "cannot be combined with --start"),
                    (
                        loss_report.is_some(),
                        "cannot be combined with --loss-report",
                    ),
                    (joc_tap.is_some(), "cannot be combined with --joc-tap"),
                    (joc_compat.is_some(), "cannot be combined with --joc-compat"),
                    (no_clip_gain, "cannot be combined with --no-clip-gain"),
                    (flat_quadrature, "cannot be combined with --flat-quadrature"),
                    (
                        steep_as_printed,
                        "cannot be combined with --steep-as-printed",
                    ),
                    (no_dither, "cannot be combined with --no-dither"),
                    (no_tpnp, "cannot be combined with --no-tpnp"),
                    (ecpl_spec, "cannot be combined with --ecpl-spec"),
                    (
                        aht_coupling_fill.is_some(),
                        "cannot be combined with --aht-coupling-fill",
                    ),
                    (joc_lag.is_some(), "cannot be combined with --joc-lag"),
                    (
                        joc_low_band.is_some(),
                        "cannot be combined with --joc-low-band",
                    ),
                    (joc_phase.is_some(), "cannot be combined with --joc-phase"),
                    (
                        joc_low_fir.is_some(),
                        "cannot be combined with --joc-low-fir",
                    ),
                    (on_error.is_some(), "cannot be combined with --on-error"),
                    (on_burst.is_some(), "cannot be combined with --on-burst"),
                    (threads.is_some(), "cannot be combined with --threads"),
                    (
                        pipeline_stats.is_some(),
                        "cannot be combined with --pipeline-stats",
                    ),
                ];
                if let Some((_, reason)) = conflict.into_iter().find(|(given, _)| *given) {
                    break 'decode Err(anyhow::anyhow!("--metadata-only {reason}"));
                }
            }
            let on_burst = on_burst.map(oadec_engine::burst::OnBurst::from);
            // The fill reaches every decode of an AC-3 family core and is
            // refused nowhere. What it says (`args::aht_coupling_fill_said`)
            // is said once the command line is accepted and the stream has
            // told what it is: below, where a decode of a file begins, and by
            // the decode itself where the stream is read as it arrives.
            // The default is the library's, and says nothing.
            let fill_given: Option<oadec_eac3::frame::AhtCouplingFill> =
                aht_coupling_fill.map(Into::into);
            let aht_coupling_fill = fill_given.unwrap_or_default();
            let on_crc_error = on_crc_error.map(oadec_eac3::OnCrcError::from);
            // An option that is absent is told from one given at its default,
            // which is what lets one that does not apply be refused.
            let given_for_objects = no_bed_conform
                || all_events
                || loss_report.is_some()
                || isf.is_some()
                || fps.is_some()
                || dolby_origin_tag
                || adm_allow_non_profile_rate
                || adm_interpolation.is_some();
            let given_for_adm =
                dolby_origin_tag || adm_allow_non_profile_rate || adm_interpolation.is_some();
            let given_for_damf = fps.is_some();
            let given_for_samples = order.is_some();
            let threads = threads.map(usize::from);
            if threads.is_some_and(|n| n > 1) {
                oadec_engine::threads::quiet_threads();
            }
            let (presentation, every) = match presentation {
                Some(PresentationArg::One(p)) => (Some(p), false),
                Some(PresentationArg::All) => (None, true),
                None => (None, false),
            };
            let (programme, every_programme) = match programme {
                Some(ProgrammeArg::One(n)) => (Some(n), false),
                Some(ProgrammeArg::All) => (None, true),
                None => (None, false),
            };
            if every_programme && (every || presentation.is_some()) {
                break 'decode Err(anyhow::anyhow!(every::PROGRAMMES_OR_PRESENTATIONS));
            }
            // what an object output takes, which no decode of every member
            // takes
            let given_beyond_samples = given_for_objects
                || warp_mode.is_some()
                || trim_mode.is_some()
                || joc_lag.is_some()
                || joc_low_band.is_some()
                || joc_phase.is_some()
                || joc_low_fir.is_some()
                || joc_tap.is_some()
                || no_clip_gain
                || flat_quadrature
                || sparse_as_printed
                || steep_as_printed;
            // --joc-compat is not refused where it has nothing to act on, so
            // that one command line serves a batch of every kind of stream:
            // a decode to samples makes no objects, and says so once every
            // refusal below has passed (`joc_compat_does_nothing`). The
            // default is dolby (round 10, V6) and is not said: what is said is
            // the mode the command line gave
            let joc_compat_given = joc_compat.map(JocCompat::from);
            let joc_compat = joc_compat_given.unwrap_or(JocCompat::Dolby);
            if render.is_none() && render_timing.is_some() {
                break 'decode Err(anyhow::anyhow!("--render-timing requires --render"));
            }
            if !matches!(render, Some(Target::Binaural))
                && (hrir.is_some() || binaural_lfe.is_some())
            {
                break 'decode Err(anyhow::anyhow!(render::HRIR_IS_BINAURAL));
            }
            if bext && (format != FormatArg::Wav || output.as_os_str() == pipe::STDOUT) {
                break 'decode Err(anyhow::anyhow!(BEXT_IS_WAVE_FILES));
            }
            if let Some(target) = render {
                let asked = render::Asked {
                    file,
                    output,
                    target,
                    timing: render_timing.map(Into::into),
                    hrir,
                    lfe_db: binaural_lfe.map(|l| l.0),
                    format,
                    sample_format,
                    split_mono,
                    bext,
                    presentation,
                    every: every || every_programme,
                    object_options: given_for_objects || trim_mode.is_some(),
                    order: order.is_some(),
                    warp: warp_mode.map(Warp::from),
                    sample_options: pipeline_stats.is_some()
                        || on_layout_change.is_some()
                        || start.is_some(),
                    channel_options: core_only || decorrelate || programme.is_some(),
                    keep_duplicates,
                    on_error,
                    on_burst,
                    fill_missing,
                    on_crc_error,
                    threads,
                    no_dither,
                    no_tpnp,
                    ecpl_spec,
                    no_clip_gain,
                    flat_quadrature,
                    sparse_as_printed,
                    steep_as_printed,
                    joc_lag,
                    joc_low_band: joc_low_band.map(JocLowBand::from),
                    joc_phase,
                    joc_low_fir,
                    joc_tap: joc_tap.is_some(),
                    aht_coupling_fill,
                    fill_given,
                    report: object_report,
                };
                break 'decode render::decode(asked, joc_compat, joc_compat_given, err)
                    .and_then(|verdict| delivered(verdict, err));
            }
            // the form of the samples written, where samples are written
            let form = Format::from(format).container().map(|container| PcmForm {
                container,
                sample: sample_format.map(Into::into),
                split: split_mono,
                bext,
            });
            if form.is_none() && (sample_format.is_some() || split_mono) {
                break 'decode Err(anyhow::anyhow!(SAMPLE_FORM_IS_SAMPLES));
            }
            if every_programme {
                // Every programme is a file of its own, written in one pass
                // over a stream read once, from a file or a pipe.
                let refused = if matches!(format, FormatArg::Damf | FormatArg::Adm) {
                    Some(every::PROGRAMMES_ARE_SAMPLES)
                } else if output.as_os_str() == pipe::STDOUT
                    || start.is_some()
                    || on_layout_change.is_some()
                {
                    Some(every::PROGRAMMES_ARE_FILES)
                } else if given_beyond_samples
                    || on_error.is_some()
                    || on_burst.is_some()
                    || keep_duplicates
                {
                    // nor what a TrueHD decode takes besides its samples
                    Some(every::PROGRAMMES_TAKE_LITTLE)
                } else {
                    None
                };
                if let Some(words) = refused {
                    break 'decode Err(anyhow::anyhow!(words));
                }
                let asked = every::Asked {
                    file,
                    output,
                    form: form.expect("an object output is refused above"),
                    pcm: api::PcmOptions {
                        order: order.map_or(Order::Interchange, Order::from),
                        drop_decoder_delay,
                        core_only,
                        dither: !no_dither,
                        tpnp: !no_tpnp,
                        ecpl_full: ecpl_spec,
                        decorrelate,
                        aht_coupling_fill,
                        on_crc_error,
                        fill_missing,
                        ..api::PcmOptions::default()
                    },
                    fill_given,
                    threads_given: threads,
                    every: oadec_engine::stream::Every::Programmes,
                    json,
                    report,
                    pipeline_stats,
                };
                break 'decode joc_compat_does_nothing(joc_compat_given, err, |err| {
                    every::decode(&asked, err)
                });
            }
            if every {
                // Every presentation is a file of its own, written in one pass
                // over a stream it reads as it reads any file.
                let reported = json || report.is_some();
                let refused = if matches!(format, FormatArg::Damf | FormatArg::Adm) {
                    Some(EVERY_IS_SAMPLES)
                } else if output.as_os_str() == pipe::STDOUT {
                    Some(EVERY_IS_FILES)
                } else if start.is_some() {
                    Some(api::START_IS_TRUEHD_SAMPLES)
                } else if on_error == Some(OnErrorArg::Stop) {
                    Some(EVERY_CONCEALS)
                } else if (pipeline_stats.is_some() && !reported) || on_layout_change.is_some() {
                    Some(EVERY_IS_FILES)
                } else if threads.is_some() {
                    Some(EVERY_IS_ON_ONE_THREAD)
                } else if on_crc_error.is_some() {
                    Some(api::CRC_ERROR_IS_EAC3)
                } else {
                    None
                };
                if let Some(words) = refused {
                    break 'decode Err(anyhow::anyhow!(words));
                }
                let order = order.map_or(Order::Interchange, Order::from);
                if reported {
                    // With a report, the stream is read once, as it arrives,
                    // and every presentation is told as its decode alone
                    // tells it; the decode tells the codec apart.
                    if given_beyond_samples
                        || drop_decoder_delay
                        || core_only
                        || no_dither
                        || no_tpnp
                        || ecpl_spec
                        || decorrelate
                        || programme.is_some()
                    {
                        break 'decode Err(anyhow::anyhow!(EVERY_TAKES_LITTLE));
                    }
                    let asked = every::Asked {
                        file,
                        output,
                        form: form.expect("an object output is refused above"),
                        pcm: api::PcmOptions {
                            order,
                            keep_duplicates,
                            on_burst,
                            fill_missing,
                            // a TrueHD stream: said to change nothing
                            aht_coupling_fill,
                            ..api::PcmOptions::default()
                        },
                        fill_given,
                        threads_given: None,
                        every: oadec_engine::stream::Every::Presentations,
                        json,
                        report,
                        pipeline_stats,
                    };
                    break 'decode joc_compat_does_nothing(joc_compat_given, err, |err| {
                        every::decode(&asked, err)
                    });
                }
                break 'decode stream_named(&file)
                    .and_then(|source| {
                        if eac3::is_eac3(&source).unwrap_or(false) {
                            Err(anyhow::anyhow!(api::PRESENTATION_IS_TRUEHD))
                        } else if given_beyond_samples
                            || drop_decoder_delay
                            || core_only
                            || no_dither
                            || no_tpnp
                            || ecpl_spec
                            || programme.is_some()
                            || decorrelate
                        {
                            Err(anyhow::anyhow!(EVERY_TAKES_LITTLE))
                        } else {
                            say_aht_coupling_fill_of_truehd(err, fill_given, &source)?;
                            joc_compat_does_nothing(joc_compat_given, err, |err| {
                                decode::run_every(
                                    &progress::diagnosed(&source),
                                    &output,
                                    form.expect("an object output is refused above"),
                                    order,
                                    keep_duplicates,
                                    on_burst.unwrap_or_default(),
                                    fill_missing,
                                    err,
                                )
                            })
                        }
                    })
                    .and_then(|verdict| delivered(verdict, err));
            }
            // Where the samples and the report go is settled before the
            // stream is read: a pipe that was read cannot be read again.
            let to_stdout = output.as_os_str() == pipe::STDOUT;
            let on_layout_change = on_layout_change.map(LayoutChange::from);
            if let Err(e) = pipe::check(&pipe::Asked {
                format: Format::from(format),
                to_stdout,
                report: report.as_deref(),
                stdout_is_terminal: to_stdout && std::io::stdout().is_terminal(),
                on_layout_change,
                pipeline_stats: pipeline_stats.is_some(),
                split_mono,
            }) {
                break 'decode Err(e);
            }
            // what the command line names, as the types the work takes
            let format = Format::from(format);
            let order = order.map_or(Order::Interchange, Order::from);
            let on_error = on_error.map(OnError::from);
            let warp_mode = warp_mode.map(Warp::from);
            let trim_mode = trim_mode.map(TrimMode::from);
            let joc_low_band = joc_low_band.map(JocLowBand::from);
            let isf = isf.unwrap_or(IsfArg::Error);
            let fps = fps.unwrap_or_else(|| "24".to_string());
            let adm_interpolation = adm_interpolation.unwrap_or(InterpolationArg::Profile);
            // A decode to samples reads its stream once, as it arrives, where
            // either end is a pipe or a report of that decode is asked for.
            // From a file to a file it is the decode it always was, the
            // checks of `verify` reading the file beside it: two readers of
            // a file are faster than one that hands its units to the other
            // (docs/streaming.md).
            let streamed = file.as_os_str() == STDIN
                || to_stdout
                || json
                || report.is_some()
                || pipeline_stats.is_some()
                || on_layout_change.is_some();
            if let (true, Some(form)) = (streamed, form) {
                // What does not depend on the stream is refused before it is
                // read, in the order the checks below make; what depends on
                // it is refused by the decode once it has told the codec, in
                // the same words.
                let joc_measured = joc_lag.is_some()
                    || joc_low_band.is_some()
                    || joc_phase.is_some()
                    || joc_low_fir.is_some();
                let joc_read =
                    no_clip_gain || flat_quadrature || sparse_as_printed || steep_as_printed;
                let refused = damf::check_presentation(format, presentation)
                    .and_then(|()| {
                        damf::check_interpolation(adm_interpolation.into(), dolby_origin_tag)
                    })
                    .err()
                    .or_else(|| {
                        [
                            (given_for_objects, api::OBJECT_OPTIONS_ARE_OBJECTS),
                            (given_for_adm, api::ADM_OPTIONS_ARE_ADM),
                            (given_for_damf, api::FPS_IS_DAMF),
                            (warp_mode.is_some(), WARP_IS_OBJECTS),
                            (trim_mode.is_some(), TRIM_MODE_IS_DAMF),
                            (joc_measured, api::JOC_MEASURES_EAC3_OBJECTS),
                            (joc_tap.is_some(), JOC_TAP_IS_EAC3_OBJECTS),
                            (joc_read, api::JOC_READINGS_ARE_EAC3_OBJECTS),
                        ]
                        .into_iter()
                        .find(|(given, _)| *given)
                        .map(|(_, words)| anyhow::anyhow!(words))
                    });
                if let Some(e) = refused {
                    break 'decode Err(e);
                }
                let asked = samples::Asked {
                    file,
                    output,
                    form,
                    pcm: api::PcmOptions {
                        presentation,
                        order,
                        keep_duplicates,
                        start,
                        on_error,
                        on_burst,
                        fill_missing,
                        on_crc_error,
                        drop_decoder_delay,
                        core_only,
                        dither: !no_dither,
                        tpnp: !no_tpnp,
                        ecpl_full: ecpl_spec,
                        programme,
                        decorrelate,
                        aht_coupling_fill,
                        threads,
                    },
                    fill_given,
                    on_layout_change,
                    json,
                    report,
                    pipeline_stats,
                };
                break 'decode joc_compat_does_nothing(joc_compat_given, err, |err| {
                    samples::decode(asked, err)
                });
            }
            // An object output reads its stream once (a TrueHD stream's checks
            // of `verify` in the same pass), so standard input is read as it
            // arrives and not taken into memory whole; the tap of the JOC
            // decode is a second decode of the stream, which still needs it
            // whole (docs/streaming.md).
            let named = if matches!(format, Format::Damf | Format::Adm) && joc_tap.is_none() {
                stream_once(&file)
            } else {
                stream_named(&file)
            };
            let verdict = named.and_then(|source| {
                if let Err(e) = damf::check_presentation(format, presentation).and_then(|()| {
                    damf::check_interpolation(adm_interpolation.into(), dolby_origin_tag)
                }) {
                    Err(e)
                } else if given_for_objects && !matches!(format, Format::Damf | Format::Adm) {
                    // Samples have nowhere to carry any of them.
                    Err(anyhow::anyhow!(api::OBJECT_OPTIONS_ARE_OBJECTS))
                } else if given_for_adm && format != Format::Adm {
                    Err(anyhow::anyhow!(api::ADM_OPTIONS_ARE_ADM))
                } else if given_for_damf && format != Format::Damf {
                    Err(anyhow::anyhow!(api::FPS_IS_DAMF))
                } else if given_for_samples && matches!(format, Format::Damf | Format::Adm) {
                    // The beds and the objects of an object output are in the
                    // order its format gives them, whatever is asked.
                    Err(anyhow::anyhow!(api::ORDER_IS_SAMPLES))
                } else if programme.is_some()
                    && (matches!(format, Format::Damf | Format::Adm)
                        || !eac3::is_eac3(&source).unwrap_or(false))
                {
                    // Programme 0 is the one an object programme is of, and a
                    // TrueHD stream has presentations and no programmes.
                    Err(anyhow::anyhow!(api::PROGRAMME_IS_AC3))
                } else if warp_mode.is_some() && !matches!(format, Format::Damf | Format::Adm) {
                    // Samples have nowhere to say it, and an option that reads as
                    // applied while changing nothing is the defect named below.
                    Err(anyhow::anyhow!(WARP_IS_OBJECTS))
                } else if trim_mode.is_some() && format != Format::Damf {
                    // Neither samples nor the ADM profile have a place for
                    // trim configurations.
                    Err(anyhow::anyhow!(TRIM_MODE_IS_DAMF))
                } else if (joc_lag.is_some()
                    || joc_low_band.is_some()
                    || joc_phase.is_some()
                    || joc_low_fir.is_some())
                    && !(eac3::is_eac3(&source).unwrap_or(false)
                        && matches!(format, Format::Damf | Format::Adm))
                {
                    // A measurement override that reaches no JOC reconstruction would
                    // be read as applied while changing nothing.
                    Err(anyhow::anyhow!(api::JOC_MEASURES_EAC3_OBJECTS))
                } else if joc_tap.is_some()
                    && !(eac3::is_eac3(&source).unwrap_or(false)
                        && matches!(format, Format::Damf | Format::Adm))
                {
                    // As the overrides above: a tap that reads no JOC
                    // reconstruction would be read as having written one.
                    Err(anyhow::anyhow!(JOC_TAP_IS_EAC3_OBJECTS))
                } else if on_error.is_some() && eac3::is_eac3(&source).unwrap_or(false) {
                    // The E-AC-3 decoder has its own way with a bad frame; an
                    // option that reads as applied while changing nothing is the
                    // defect named below.
                    Err(anyhow::anyhow!(api::ON_ERROR_IS_TRUEHD))
                } else if on_burst.is_some() && eac3::is_eac3(&source).unwrap_or(false) {
                    Err(anyhow::anyhow!(api::ON_BURST_IS_TRUEHD))
                } else if on_crc_error.is_some() && !eac3::is_eac3(&source).unwrap_or(false) {
                    Err(anyhow::anyhow!(api::CRC_ERROR_IS_EAC3))
                } else if start.is_some()
                    && (eac3::is_eac3(&source).unwrap_or(false)
                        || matches!(format, Format::Damf | Format::Adm))
                {
                    // An option that reads as applied while changing nothing is the
                    // defect this round fixed for the measurement overrides. A start
                    // is exact only where a restart header re-initialises the
                    // decoder, which is the TrueHD sample output: an E-AC-3 decoder
                    // carries enhanced coupling, a held frame and a pre-noise queue
                    // across frames, and the object writers walk the whole programme
                    // to build one metadata timeline.
                    Err(anyhow::anyhow!(api::START_IS_TRUEHD_SAMPLES))
                } else if decorrelate
                    && (matches!(format, Format::Damf | Format::Adm)
                        || !eac3::is_eac3(&source).unwrap_or(false))
                {
                    // The objects are made from the channels as the standard
                    // has them, and a TrueHD stream has no coupling.
                    Err(anyhow::anyhow!(api::DECORRELATE_IS_AC3_SAMPLES))
                } else if drop_decoder_delay && !eac3::is_eac3(&source).unwrap_or(false) {
                    // an object output is refused above
                    Err(anyhow::anyhow!(api::DROP_DELAY_IS_AC3_SAMPLES))
                } else if (core_only || no_dither || no_tpnp || ecpl_spec)
                    && !eac3::is_eac3(&source).unwrap_or(false)
                {
                    // The four are about the decoder of the AC-3 family, and a
                    // TrueHD decode has none of what they switch.
                    Err(anyhow::anyhow!(api::CORE_DECODE_IS_AC3))
                } else if (no_clip_gain || flat_quadrature || sparse_as_printed || steep_as_printed)
                    && !(eac3::is_eac3(&source).unwrap_or(false)
                        && matches!(format, Format::Damf | Format::Adm))
                {
                    // A reading of the JOC matrices reaches nothing but the JOC
                    // reconstruction, as the hidden overrides above.
                    Err(anyhow::anyhow!(api::JOC_READINGS_ARE_EAC3_OBJECTS))
                } else if keep_duplicates && eac3::is_eac3(&source).unwrap_or(false) {
                    Err(anyhow::anyhow!(api::KEEP_DUPLICATES_IS_TRUEHD))
                } else if presentation.is_some()
                    && eac3::is_eac3(&source).unwrap_or(false)
                    && !matches!(format, Format::Damf | Format::Adm)
                {
                    // With an object output the presentation is checked above,
                    // for both families alike: it is the object programme.
                    Err(anyhow::anyhow!(api::PRESENTATION_IS_TRUEHD))
                } else if eac3::is_eac3(&source).unwrap_or(false)
                    && matches!(format, Format::Damf | Format::Adm)
                {
                    let split = on_layout_change == Some(LayoutChange::Split);
                    if split && joc_tap.is_some() {
                        // it is a decode of its own, up to the end of the
                        // first objects
                        Err(anyhow::anyhow!(JOC_TAP_IS_ONE_OUTPUT))
                    } else if core_only {
                        // The object programme is the whole programme and the JOC
                        // downmix needs every channel of it, so the two cannot be
                        // asked for together.
                        Err(anyhow::anyhow!(
                            "--core-only writes the 5.1-compatible channels of the independent \
                         substream, which is not an object programme; drop it, or ask for \
                         --format wav or pcm"
                        ))
                    } else {
                        let options = damf::Options {
                            metadata_only,
                            keep_duplicates,
                            bed_conform: !no_bed_conform,
                            all_events,
                            adm: format == Format::Adm,
                            dolby_origin_tag,
                            loss_report: loss_report.clone(),
                            isf: isf.into(),
                            allow_non_profile_rate: adm_allow_non_profile_rate,
                            fps: fps.clone(),
                            interpolation: adm_interpolation.into(),
                            warp: warp_mode,
                            trim_mode,
                            clip_gain: !no_clip_gain,
                            flat_quadrature,
                            sparse_as_printed,
                            steep_as_printed,
                            joc: JocOverrides {
                                lag: joc_lag,
                                low_band: joc_low_band,
                                phase: joc_phase,
                                low_fir: joc_low_fir,
                                on_crc_error,
                            },
                            core: oadec_eac3::Options {
                                dither: !no_dither,
                                tpnp: !no_tpnp,
                                ecpl_full: ecpl_spec,
                                block_info: false,
                                samples: true,
                            },
                            aht_coupling_fill,
                            // refused above for E-AC-3
                            on_error: None,
                            on_burst: None,
                            fill_missing,
                            render: None,
                            split,
                            // changes nothing, and is said to
                            threads,
                        };
                        // a dump that would be refused is refused before the
                        // decode it follows writes anything
                        let free = joc_tap
                            .as_deref()
                            .map_or(Ok(()), eac3_objects::check_tap_dir);
                        match free.and_then(|()| object_report.check(&source, &output, &options)) {
                            Err(e) => Err(e),
                            Ok(()) => {
                                run_eac3_objects(
                                    &source,
                                    &output,
                                    &options,
                                    joc_compat,
                                    joc_compat_given.is_some(),
                                    fill_given.map(|_| options.aht_coupling_fill),
                                    object_report,
                                    err,
                                )
                                .and_then(|verdict| {
                                    // The tap is a decode of its own, after
                                    // the one that wrote the objects: that
                                    // one is the decode it always was.
                                    if let Some(dir) = &joc_tap {
                                        use std::io::Write as _;
                                        let measure = eac3_objects::TapOptions {
                                            leading_channels: joc_tap_leading_channels,
                                            ..eac3_objects::TapOptions::compat(joc_compat)
                                        };
                                        eac3_objects::tap_to_dir(&source, dir, &options, measure)?;
                                        writeln!(err, "joc tap: {}", dir.display())?;
                                    }
                                    Ok(verdict)
                                })
                            }
                        }
                    }
                } else if eac3::is_eac3(&source).unwrap_or(false) {
                    crate::args::say_aht_coupling_fill(err, fill_given, true, !no_dither)?;
                    crate::args::say_threads_do_nothing(err, threads)?;
                    joc_compat_does_nothing(joc_compat_given, err, |err| {
                        eac3::decode(
                            &progress::diagnosed(&source),
                            &output,
                            &eac3::DecodeOptions {
                                format,
                                order,
                                drop_decoder_delay,
                                core_only,
                                dither: !no_dither,
                                tpnp: !no_tpnp,
                                ecpl_full: ecpl_spec,
                                programme,
                                decorrelate,
                                aht_coupling_fill,
                                on_crc_error,
                                fill_missing,
                                sample_format: sample_format.map(Into::into),
                                split_mono,
                                bext,
                            },
                            out,
                            err,
                        )
                    })
                    .map(Verdict::from_clean)
                } else if matches!(format, Format::Damf | Format::Adm) {
                    say_aht_coupling_fill_of_truehd(err, fill_given, &source)?;
                    // a TrueHD stream carries no JOC
                    let options = damf::Options {
                        metadata_only,
                        keep_duplicates,
                        bed_conform: !no_bed_conform,
                        all_events,
                        adm: format == Format::Adm,
                        dolby_origin_tag,
                        loss_report: loss_report.clone(),
                        isf: isf.into(),
                        allow_non_profile_rate: adm_allow_non_profile_rate,
                        fps: fps.clone(),
                        interpolation: adm_interpolation.into(),
                        warp: warp_mode,
                        trim_mode,
                        // TrueHD carries no JOC, so neither of these apply.
                        clip_gain: metadata_only,
                        flat_quadrature: false,
                        sparse_as_printed: false,
                        steep_as_printed: false,
                        // TrueHD carries no E-AC-3 core.
                        core: oadec_eac3::Options::default(),
                        aht_coupling_fill: if metadata_only {
                            Default::default()
                        } else {
                            oadec_eac3::frame::AhtCouplingFill::None
                        },
                        joc: JocOverrides::default(),
                        on_error,
                        on_burst,
                        fill_missing,
                        render: None,
                        split: on_layout_change == Some(LayoutChange::Split),
                        threads,
                    };
                    if object_report.enabled() || events::active() {
                        return joc_compat_does_nothing(joc_compat_given, err, |err| {
                            object_report::truehd(&source, &output, &options, object_report, err)
                        });
                    }
                    joc_compat_does_nothing(joc_compat_given, err, |err| {
                        damf::run(&source, &output, &options, err)
                    })
                } else {
                    say_aht_coupling_fill_of_truehd(err, fill_given, &source)?;
                    joc_compat_does_nothing(joc_compat_given, err, |err| {
                        decode::run(
                            &progress::diagnosed(&source),
                            &output,
                            &decode::Options {
                                presentation,
                                format,
                                order,
                                keep_duplicates,
                                start,
                                on_error: on_error.unwrap_or(OnError::Conceal),
                                on_burst: on_burst.unwrap_or_default(),
                                fill_missing,
                                sample_format: sample_format.map(Into::into),
                                split_mono,
                                bext,
                                threads: threads.unwrap_or(1),
                            },
                            err,
                        )
                    })
                    .map(Verdict::from_clean)
                }
            });
            verdict.and_then(|verdict| delivered(verdict, err))
        }
        Command::MasterCheck { file, json } => master_check::run(&file, json, out).map(|clean| {
            if clean {
                ExitCode::SUCCESS
            } else {
                ExitCode::from(EXIT_NONCONFORMANT)
            }
        }),
        Command::Compare { file, objects, .. } if objects.metadata.is_some() => {
            compare_metadata::run(&file, &objects, out, err).and_then(|equal| exit_of(equal, err))
        }
        Command::Compare {
            file,
            reference,
            presentation,
            reference_format,
            order,
            keep_duplicates,
            report,
            reference_skip,
            core_only,
            no_dither,
            no_tpnp,
            ecpl_spec,
            worst,
            programme,
            ..
        } => {
            let reference = reference.context("--reference names a file")?;
            let equal = stream_named(&file).and_then(|source| {
                let ac3 = eac3::is_eac3(&source).unwrap_or(false);
                // An option that reads as applied while changing nothing is a
                // defect in a measurement more than anywhere: the number that
                // comes out is taken for the number of the option.
                if ac3 && presentation.is_some() {
                    Err(anyhow::anyhow!(api::PRESENTATION_IS_TRUEHD))
                } else if ac3 && reference_format.is_some() {
                    Err(anyhow::anyhow!(api::REFERENCE_IS_FLOAT))
                } else if ac3 && keep_duplicates {
                    Err(anyhow::anyhow!(api::KEEP_DUPLICATES_IS_TRUEHD))
                } else if !ac3 && (core_only || no_dither || no_tpnp || ecpl_spec) {
                    Err(anyhow::anyhow!(api::CORE_DECODE_IS_AC3))
                } else if !ac3 && worst > 0 {
                    Err(anyhow::anyhow!(api::WORST_IS_AC3))
                } else if !ac3 && programme.is_some() {
                    Err(anyhow::anyhow!(api::PROGRAMME_IS_AC3))
                } else if ac3 {
                    eac3::compare(
                        &source,
                        &reference,
                        &eac3::CompareOptions {
                            order: order.into(),
                            tpnp: !no_tpnp,
                            ecpl_full: ecpl_spec,
                            report,
                            skip: reference_skip,
                            core_only,
                            dither: !no_dither,
                            worst,
                            programme,
                        },
                        out,
                        err,
                    )
                } else {
                    compare::run(
                        &source,
                        &reference,
                        &compare::Options {
                            presentation: presentation.unwrap_or(2),
                            format: reference_format.unwrap_or(RefFormat::S32le),
                            order: order.into(),
                            keep_duplicates,
                            report,
                            skip: reference_skip,
                        },
                        err,
                    )
                }
            });
            equal.and_then(|equal| exit_of(equal, err))
        }
        Command::Au { file, index, json } => match piped(&file) {
            Some(stdin) => stdin.and_then(|stdin| {
                au_dump::run_from(&stdin.name, stdin.reader, Some(stdin.watcher), index, json)
            }),
            None => stream_named(&file).and_then(|source| {
                if eac3::is_eac3(&source)? {
                    au_eac3::run(&source, index, json)
                } else {
                    au_dump::run(&source, index, json)
                }
            }),
        }
        .and_then(|()| exit_of(true, err)),
        Command::Rules { id, json, markdown } => {
            catalog::run(id.as_deref(), json, markdown).map(|()| ExitCode::SUCCESS)
        }
        Command::Eac3Blocks {
            file,
            frame,
            part,
            detail,
        } => stream_named(&file)
            .and_then(|source| eac3::blocks(&source, frame, part, detail, out))
            .and_then(|()| exit_of(true, err)),
        Command::Eac3Fields { .. } => raw_stream(&command)
            .and_then(|source| eac3_fields::run(&source, out))
            .map(|()| ExitCode::SUCCESS),
        Command::AtmosAuthor { scene, output } => {
            author::run(&scene, &output).map(|()| ExitCode::SUCCESS)
        }
        Command::ThdDemux { file, output, core } => {
            thd_demux::run(&file, &output, core.as_deref()).map(|()| ExitCode::SUCCESS)
        }
        Command::Eac3EcplInject {
            file,
            output,
            chaos,
            flat_angle,
            flat_amp,
            interp,
            plan,
        } => ecpl_inject::run_with_plan(
            &file,
            &output,
            ecpl_inject::Shape {
                chaos,
                flat_angle,
                flat_amp,
                interp,
            },
            plan.as_deref(),
        )
        .map(|()| ExitCode::SUCCESS),
        Command::Eac3JocConfig {
            file,
            output,
            dmx_config,
        } => joc_config::run(&file, &output, dmx_config).map(|()| ExitCode::SUCCESS),
        Command::Eac3JocOffset {
            file,
            output,
            offset_ts_bits,
        } => joc_offset::run(&file, &output, offset_ts_bits).map(|()| ExitCode::SUCCESS),
        Command::Repair { file, output, json } => {
            repair::run(&file, &output, json).map(|()| ExitCode::SUCCESS)
        }
    }
}

// Here and not in `tests`: a path in an inline module goes by way of a folder
// of its name, `src/tests`, which is not there, and Unix does not look past it.
#[cfg(test)]
#[path = "../../oadec-mkv/tests/common/mod.rs"]
mod mkv;

#[cfg(test)]
mod tests {
    use super::*;

    /// `--track` is in the help of every command that reads a track, and of
    /// no other.
    #[test]
    fn r21_p10_the_help_has_the_track_where_it_is_read() {
        let lines = [
            "info f",
            "verify f",
            "au f --index 0",
            "emdf f",
            "oamd f",
            "decode f -o o",
            "compare f --reference g",
            "eac3-blocks f --frame 0",
            "eac3-fields f --json",
            "atmos-author f -o o",
            "thd-demux f -o o",
            "eac3-ecpl-inject f -o o",
            "eac3-joc-config f -o o --dmx-config 0",
            "eac3-joc-offset f -o o --offset-ts-bits 0",
            "repair f -o o",
            "master-check f",
            "rules",
        ];
        let mut told = Vec::new();
        for line in lines {
            let line: Vec<&str> = std::iter::once("oadec").chain(line.split(' ')).collect();
            let reads = reads_no_track(&Cli::try_parse_from(&line).unwrap().command).is_none();
            for long in ["-h", "--help"] {
                let help = command_line().try_get_matches_from(["oadec", line[1], long]);
                let help = help.unwrap_err().to_string();
                assert!(help.contains("Usage: oadec"), "{help}");
                assert_eq!(help.contains("--track <N>"), reads, "{help}");
            }
            told.push(line[1].to_owned());
        }
        let commands = Cli::command();
        let mut all: Vec<_> = commands.get_subcommands().map(|c| c.get_name()).collect();
        all.sort_unstable();
        told.sort_unstable();
        assert_eq!(told, all, "a command without a line here");
        let own = command_line().render_help().to_string();
        assert!(own.contains("--track <N>"), "{own}");
    }

    /// A track is out of reach of a command that is not on the list of those
    /// that read one, whichever way it goes for it.
    #[test]
    fn r20_p5b_no_command_reaches_a_track_unlisted() {
        let name = format!("oadec-unlisted-{}.mkv", std::process::id());
        let film = std::env::temp_dir().join(name);
        let block = mkv::simple(1, 0, mkv::Lacing::None, &[&[0x0b, 0x77, 0, 0]]);
        let tracks = [mkv::track(1, mkv::AUDIO, "A_AC3", &[])];
        std::fs::write(&film, mkv::file(&tracks, &[mkv::cluster(0, &[block])])).unwrap();
        let reach = || {
            let open = std::fs::File::open(&film).unwrap();
            let once = opened(Some(open), "film".into(), Arc::new(progress::Terminal));
            [
                stream_named(&film).is_ok(),
                stream_once(&film).is_ok(),
                once.is_ok(),
            ]
        };
        TRACK.set(OfTrack::default());
        assert_eq!(reach(), [false; 3]);
        assert!(track_read().is_none());
        let line = ["oadec", "info", "film"];
        check_track(&Cli::parse_from(line).command).unwrap();
        assert_eq!(reach(), [true; 3]);
        std::fs::remove_file(film).unwrap();
    }
}
