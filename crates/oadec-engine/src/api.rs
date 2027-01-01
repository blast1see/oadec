//! The commands without the command line.
//!
//! Each function here does what a command does and hands back what it found.
//! Nothing is printed and no process is ended: the command line (`oadec-cli`)
//! is these calls, or the functions under them, with the printing after. So a test, a fuzz
//! target or a campaign that changes bytes and asks two commands about them
//! gets the verdicts the command line gives, from the code that gives them
//! there.
//!
//! A stream comes as a [`Source`], a file or bytes in memory. A decode to
//! samples writes into a [`PcmSink`], which a file is and a buffer in memory
//! is too; the object outputs are files, because the two formats are closed by
//! going back over what was written. What a decode has to say while it runs,
//! such as the warning for a channel a WAVE mask cannot name, goes line by
//! line to a writer the caller hands in: `std::io::sink()` for nobody.
//!
//! What the command line refuses of an option that does not apply, the call
//! that takes the option refuses in the same words: one that reads as applied
//! while changing nothing is a defect whoever passes it.
//!
//! Every type a call takes or hands back has a name here.

use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::Result;
/// How an AC-3 or E-AC-3 core is decoded on the way to its objects.
pub use oadec_eac3::{OnCrcError, Options as CoreOptions};
pub use oadec_spatial::{Interpolation, IsfPolicy};
pub use oadec_truehd::Severity;
use oadec_truehd::Tally;
pub use oadec_truehd::disc::Disc;
use serde_json::Value;

pub use crate::burst::OnBurst;
use crate::calls::refusal;
pub use crate::damf::{Options as ObjectOptions, Warp, Written as TrueHdObjects};
pub use crate::decode::{
    Decoded as TrueHdPcm, OnError, Order, PcmBytes, PcmFile, PcmSink, WavSample, WavSpec,
};
pub use crate::eac3::{Profile, Profiles, Report as Ac3Report};
pub use crate::eac3_objects::{
    JocCompat, JocLowBand, JocLowFir, JocLowFirError, JocOverrides, JocPhase, JocPhaseError,
    Written as Ac3Objects,
};
pub use crate::emdf::Report as EmdfReport;
pub use crate::info::Report as InfoReport;
pub use crate::integrity::{Findings, Verdict};
pub use crate::oamd::Report as OamdReport;
pub use crate::output::{NotTakenBack, not_taken_back};
use crate::pipeline::{Codec, Once};
pub use crate::source::{Source, Walk, Walking, Watcher};
pub use crate::verify::Report as VerifyReport;
// `verify` and `decode` are named in full: the calls at the root of the crate
// have the names of those two modules, and an import of the name brings both.
use crate::{damf, eac3, eac3_objects, emdf, info, oamd};

/// What `--census` on an AC-3 family stream is told.
pub const CENSUS_IS_TRUEHD: &str = "--census counts the TrueHD syntax; the report of an AC-3 \
     or E-AC-3 stream names its coding tools as it is";

/// What `--trace-fifo` on an AC-3 family stream is told.
pub const BUFFER_IS_TRUEHD: &str = "--trace-fifo is about the decoder buffer of a TrueHD \
     stream; it does not apply to an AC-3 or E-AC-3 stream";

/// What `--require-disc` with a disc other than Blu-ray on an AC-3 family
/// stream is told.
pub const DISC_OF_AC3_IS_BD: &str = "--require-disc takes bd alone for an AC-3 or E-AC-3 \
     stream: the bounds of a primary audio stream of Blu-ray Disc are the ones of the family \
     the checks know; hddvd and dvda are about a TrueHD stream";

/// What `--require-profile` on a TrueHD stream is told.
pub const PROFILE_IS_AC3: &str = "--require-profile holds an AC-3 or E-AC-3 stream to the \
     secondary audio of Blu-ray Disc (bd-secondary), the access units of ATSC A/52 (atsc) or a \
     CMAF track (cmaf); a TrueHD stream has --require-disc";

/// What `--expected-seconds` on a TrueHD stream is told.
pub const EXPECTED_IS_AC3: &str = "--expected-seconds is for an AC-3 or E-AC-3 stream, whose \
     frames need not be counted; the output timing of a TrueHD stream says what is missing";

/// What `--on-crc-error` on a TrueHD stream is told.
pub const CRC_ERROR_IS_EAC3: &str =
    "--on-crc-error chooses what an E-AC-3 decode does with a failed frame checksum";

/// What `--on-error` on an AC-3 family stream is told.
pub const ON_ERROR_IS_TRUEHD: &str = "--on-error chooses what a TrueHD decode does with an \
     access unit it cannot read; it does not apply to an E-AC-3 stream";

/// What `--on-burst` on an AC-3 family stream is told.
pub const ON_BURST_IS_TRUEHD: &str = "--on-burst chooses what a TrueHD decode does with a burst \
     after access units that are missing; it does not apply to an E-AC-3 stream";

/// What `--fill-missing` is told beside an option that breaks the time it
/// keeps.
pub const FILL_KEEPS_THE_TIME: &str = "--fill-missing keeps what follows a missing part in its \
    place in time, so it cannot be combined with --on-error stop, --start or --metadata-only";

/// What `--start` on an AC-3 family stream, or with an object output, is told.
pub const START_IS_TRUEHD_SAMPLES: &str = "--start begins a TrueHD decode at a major sync, which \
     is exact because a restart header re-initialises every substream: it applies to a TrueHD \
     stream with --format pcm, wav, caf or w64";

/// What the JOC measurement overrides on anything but the object decode of an
/// E-AC-3 stream are told.
pub const JOC_MEASURES_EAC3_OBJECTS: &str = "--joc-lag, --joc-low-band, --joc-low-fir and --joc-phase measure \
     the JOC object decode: they apply to an E-AC-3 stream with --format damf or adm";

/// What the options of an AC-3 family decode on a TrueHD stream are told.
pub const CORE_DECODE_IS_AC3: &str = "--core-only, --no-dither, --no-tpnp and --ecpl-spec are \
     about the decode of an AC-3 or E-AC-3 stream; they do not apply to a TrueHD stream";

/// What the readings of the JOC decode on anything but the object decode of
/// an E-AC-3 stream are told.
pub const JOC_READINGS_ARE_EAC3_OBJECTS: &str = "--no-clip-gain, --flat-quadrature, \
     --sparse-as-printed and --steep-as-printed are about the JOC object decode: they apply to an \
     E-AC-3 stream with --format damf or adm";

/// What `--presentation` on an AC-3 family stream with a sample output is
/// told.
pub const PRESENTATION_IS_TRUEHD: &str = "--presentation names one of the presentations of a \
     TrueHD stream; an AC-3 or E-AC-3 stream has one programme, and --core-only writes the channels \
     of its independent substream alone";

/// What `--keep-duplicates` on an AC-3 family stream is told.
pub const KEEP_DUPLICATES_IS_TRUEHD: &str = "--keep-duplicates keeps the access units a TrueHD \
     stream flags as duplicates at a seamless branch; it does not apply to an AC-3 or E-AC-3 stream";

/// What `--threads` says on stderr on an AC-3 family stream. It is not
/// refused, so that one command line serves a batch of streams of every kind,
/// and what is written is the same for every number of threads of a TrueHD
/// stream too.
pub const THREADS_NOTHING_TO_DO: &str = "threads: --threads changes nothing here: it applies to \
     the decode of a TrueHD stream";

/// What the options of an object output with a sample output are told.
pub const OBJECT_OPTIONS_ARE_OBJECTS: &str = "--no-bed-conform, --all-events, --loss-report, \
     --isf, --fps, --dolby-origin-tag, --adm-allow-non-profile-rate and --adm-interpolation are \
     about an object output: they apply to --format damf or adm";

/// What the options of an ADM BWF file with a DAMF set are told.
pub const ADM_OPTIONS_ARE_ADM: &str = "--dolby-origin-tag, --adm-allow-non-profile-rate and \
     --adm-interpolation are about an ADM BWF file: they apply to --format adm";

/// What `--fps` with an ADM BWF file is told.
pub const FPS_IS_DAMF: &str = "--fps is the frame rate in the header of a DAMF set: it applies \
     to --format damf";

/// What a channel order with an object output is told.
pub const ORDER_IS_SAMPLES: &str = "--order names the channel order of a sample output; an \
     object output has the order of its format";

/// What the options of a TrueHD comparison on an AC-3 family stream are told.
pub const REFERENCE_IS_FLOAT: &str = "--reference-format names the integer format of the \
     reference of a TrueHD stream; the reference of an AC-3 or E-AC-3 stream is 32-bit float";

/// What `--decorrelate` on a TrueHD stream, or with an object output, is
/// told.
pub const DECORRELATE_IS_AC3_SAMPLES: &str = "--decorrelate turns on the experimental \
     decorrelation of the coupled channels in the decode of an AC-3 or E-AC-3 stream to samples \
     (--format pcm, wav, caf or w64); an object output and a TrueHD stream are never \
     decorrelated";

/// What `--drop-decoder-delay` on a TrueHD stream, with an object output or
/// with a render, is told.
pub const DROP_DELAY_IS_AC3_SAMPLES: &str = "--drop-decoder-delay leaves the first 256 samples, \
     the decoder's delay, out of the decode of an AC-3 or E-AC-3 stream to samples (--format pcm, \
     wav, caf or w64); a TrueHD decode has no such delay, and the object outputs and --render \
     never have it";

/// What `--programme` on a TrueHD stream, or with an object output, is told.
pub const PROGRAMME_IS_AC3: &str = "--programme names a programme of an AC-3 or E-AC-3 \
     stream by the substream id of its independent substream, 0 to 7, and applies to its samples \
     and its reports; a TrueHD stream has presentations (-p), and an object output decodes \
     programme 0";

/// What `--worst` on a TrueHD stream is told.
pub const WORST_IS_AC3: &str = "--worst lists the blocks of an AC-3 or E-AC-3 stream that \
     deviate most; a TrueHD comparison is exact and lists its mismatches (--report)";

/// Whether `source` is an AC-3 or E-AC-3 stream, and not a TrueHD or MLP one.
///
/// # Errors
/// When the source cannot be opened or read.
pub fn is_ac3_family(source: &Source) -> Result<bool> {
    eac3::is_eac3(source)
}

/// What `info` reads of a stream.
#[derive(Debug)]
pub enum Info {
    /// Of a TrueHD or MLP stream.
    TrueHd(info::Report),
    /// Of an AC-3 or E-AC-3 stream.
    Ac3(eac3::Report),
}

impl Info {
    /// The report as `info --json` prints it. `None` for an AC-3 family
    /// stream of which no frame decoded, which the command says in a line.
    ///
    /// # Errors
    /// When a part of the report does not serialise, which none does.
    pub fn json(&self) -> Result<Option<Value>> {
        match self {
            Self::TrueHd(report) => report.json().map(Some),
            Self::Ac3(report) => Ok(report.json()),
        }
    }

    /// Writes the report to `out`, as JSON or as text, which is what the
    /// command prints on stdout; what the command says on stderr of a stream
    /// that has no frame is written to `err`.
    ///
    /// # Errors
    /// As [`Info::json`], and what writing gives.
    pub fn print(&self, json: bool, out: &mut dyn Write, err: &mut dyn Write) -> Result<()> {
        match self {
            Self::TrueHd(report) => report.print(json, out),
            Self::Ac3(report) => Ok(report.print(json, out, err)?),
        }
    }
}

/// `oadec info`: what a stream declares about itself.
///
/// # Errors
/// When the source cannot be read, or holds no stream.
pub fn info(source: &Source) -> Result<Info> {
    info_of(source, None)
}

/// `oadec info --programme`: what a stream declares, of programme
/// `programme` of an AC-3 family stream; `None` is programme 0, as [`fn@info`]
/// reads it.
///
/// # Errors
/// As [`fn@info`]; a programme the stream does not carry, as a stream that
/// holds nothing; a programme of a TrueHD stream, which has none.
pub fn info_of(source: &Source, programme: Option<u8>) -> Result<Info> {
    Ok(if eac3::is_eac3(source)? {
        Info::Ac3(eac3::report_with(
            source,
            &eac3::ReportOptions {
                programme,
                ..eac3::ReportOptions::default()
            },
        )?)
    } else if programme.is_some() {
        return Err(refusal(PROGRAMME_IS_AC3));
    } else {
        Info::TrueHd(info::report(source)?)
    })
}

/// What `verify` is asked. Everything but nothing here is of the TrueHD
/// checks, and an AC-3 family stream refuses it.
#[derive(Debug, Clone, Default)]
pub struct VerifyOptions {
    /// Decode every presentation the stream carries and evaluate the lossless
    /// check words. Of an AC-3 family stream: make the samples of every
    /// frame, which `verify` reads to its last bit without and which nothing
    /// in such a stream checks, so the report is the same.
    pub decode: bool,
    /// The lightest severity that fails the run; `None` for the default,
    /// which is an error.
    pub fail_on: Option<Severity>,
    /// Findings listed in full for each rule (0 lists every one); `None` for
    /// the default. Counts and verdicts never depend on it.
    pub max_per_rule: Option<usize>,
    /// Where to write the decoder-buffer trace, a row an access unit.
    pub trace_fifo: Option<PathBuf>,
    /// Disc formats the stream must fit for the run to pass.
    pub require_disc: Vec<Disc>,
    /// Also report the census of the syntax.
    pub census: bool,
    /// Of an AC-3 family stream: the programme reported on; `None` for
    /// programme 0. A TrueHD stream refuses it.
    pub programme: Option<u8>,
    /// Of an AC-3 family stream: the delivery profiles it must fit for the
    /// run to pass. A TrueHD stream refuses it.
    pub require_profile: Vec<Profile>,
    /// Of an AC-3 family stream: how long the programme should be, in
    /// seconds. The report has the difference, and the verdict does not
    /// change with it. A TrueHD stream refuses it.
    pub expected_seconds: Option<f64>,
}

/// What `verify` found.
#[derive(Debug)]
pub enum Verified {
    /// In a TrueHD or MLP stream.
    TrueHd(crate::verify::Report),
    /// In an AC-3 or E-AC-3 stream.
    Ac3(eac3::Report),
}

impl Verified {
    /// Visits listed diagnostic messages and their catalog severities.
    pub fn visit_diagnostics(&self, visit: impl FnMut(&str, Severity, &str)) {
        match self {
            Self::TrueHd(report) => crate::verify::visit_diagnostics(report.diagnostics(), visit),
            Self::Ac3(report) => crate::verify::visit_diagnostics(report.diagnostics(), visit),
        }
    }

    /// Visits the rules with findings beyond those listed, and their number.
    pub fn visit_unlisted(&self, visit: impl FnMut(&str, u64)) {
        match self {
            Self::TrueHd(report) => crate::verify::visit_unlisted(report.diagnostics(), visit),
            Self::Ac3(report) => crate::verify::visit_unlisted(report.diagnostics(), visit),
        }
    }

    /// Whether the stream is clean: exit code 0, where anything else is 7.
    #[must_use]
    pub fn clean(&self) -> bool {
        match self {
            Self::TrueHd(report) => report.clean(),
            Self::Ac3(report) => report.clean(),
        }
    }

    /// The report as `verify --json` prints it. `None` for an AC-3 family
    /// stream of which no frame decoded, which the command says in a line.
    ///
    /// # Errors
    /// When a part of the report does not serialise, which none does.
    pub fn json(&self) -> Result<Option<Value>> {
        match self {
            Self::TrueHd(report) => report.json().map(Some),
            Self::Ac3(report) => Ok(report.json()),
        }
    }

    /// Writes the report to `out`, as JSON or as text, which is what the
    /// command prints on stdout; what the command says on stderr of a stream
    /// that has no frame is written to `err`.
    ///
    /// # Errors
    /// As [`Verified::json`], and what writing gives.
    pub fn print(&self, json: bool, out: &mut dyn Write, err: &mut dyn Write) -> Result<()> {
        match self {
            Self::TrueHd(report) => report.print(json, out),
            Self::Ac3(report) => {
                report.print(json, out, err)?;
                if !json {
                    report.print_verdict(out)?;
                }
                Ok(())
            }
        }
    }
}

/// `oadec verify`: the integrity of every access unit or syncframe.
///
/// # Errors
/// When the source cannot be read or holds no stream, and when an option of
/// the TrueHD checks is given for an AC-3 family stream.
pub fn verify(source: &Source, options: &VerifyOptions) -> Result<Verified> {
    verified(
        source.name(),
        eac3::is_eac3(source)?,
        options,
        |_, asked| eac3::report_with(source, asked),
        |_, asked| crate::verify::report(source, asked),
    )
}

/// [`verify`] of the stream reports call `name`, of an AC-3 family stream
/// where `ac3` says so: what is refused of `options` for the codec, and the
/// report `of_ac3` or `of_truehd` makes with what is asked of it.
fn verified(
    name: &str,
    ac3: bool,
    options: &VerifyOptions,
    of_ac3: impl FnOnce(&str, &eac3::ReportOptions) -> Result<eac3::Report>,
    of_truehd: impl FnOnce(&str, &crate::verify::Options) -> Result<crate::verify::Report>,
) -> Result<Verified> {
    if ac3 {
        if options.census {
            return Err(refusal(CENSUS_IS_TRUEHD));
        }
        if options.trace_fifo.is_some() {
            // An option that reads as applied while changing nothing is a
            // defect: a stream of this family has no buffer model, and of
            // the disc formats the checks know Blu-ray Disc's alone.
            return Err(refusal(BUFFER_IS_TRUEHD));
        }
        if options.require_disc.iter().any(|d| *d != Disc::BluRay) {
            return Err(refusal(DISC_OF_AC3_IS_BD));
        }
        return Ok(Verified::Ac3(of_ac3(
            name,
            &eac3::ReportOptions {
                fail_on: options.fail_on.unwrap_or(Severity::Error),
                max_per_rule: options.max_per_rule.unwrap_or(Tally::DEFAULT_MAX_PER_RULE),
                decode: options.decode,
                programme: options.programme,
                require_bd: !options.require_disc.is_empty(),
                require_profile: options.require_profile.iter().copied().collect(),
                expected_seconds: options.expected_seconds,
            },
        )?));
    }
    if options.programme.is_some() {
        return Err(refusal(PROGRAMME_IS_AC3));
    }
    if !options.require_profile.is_empty() {
        return Err(refusal(PROFILE_IS_AC3));
    }
    if options.expected_seconds.is_some() {
        return Err(refusal(EXPECTED_IS_AC3));
    }
    Ok(Verified::TrueHd(of_truehd(
        name,
        &crate::verify::Options {
            decode: options.decode,
            fail_on: options.fail_on.unwrap_or(Severity::Error),
            max_per_rule: options.max_per_rule.unwrap_or(Tally::DEFAULT_MAX_PER_RULE),
            trace_fifo: options.trace_fifo.clone(),
            require_disc: options.require_disc.clone(),
            census: options.census,
        },
    )?))
}

/// `oadec oamd`: the object audio metadata a stream carries. The payloads
/// that `--dump` lists in full are printed as the walk comes to them, so
/// that listing is the command's and is not offered here.
///
/// # Errors
/// When the source cannot be read, or holds no stream.
pub fn oamd(source: &Source) -> Result<oamd::Report> {
    oamd::report(
        source,
        &oamd::Options {
            json: false,
            dump: None,
        },
        // nothing is listed in full, so nothing is written
        &mut io::sink(),
    )
}

/// `oadec emdf`: the EMDF containers a stream carries. The containers that
/// `--dump` lists in full are printed as the walk comes to them, so that
/// listing is the command's and is not offered here.
///
/// # Errors
/// When the source cannot be read, or holds no stream.
pub fn emdf(source: &Source) -> Result<emdf::Report> {
    emdf::report(
        source,
        &emdf::Options {
            json: false,
            dump: None,
        },
        // nothing is listed in full, so nothing is written
        &mut io::sink(),
    )
}

// ---------------------------------------------------------------------------
// The same calls of a stream that is read once.
//
// What a call above reads of a `Source` it may read more than once; what a
// call below reads, it reads once, from the reader it is handed, and gives
// what the call of the same bytes in a `Source` gives (the name aside, which
// is the one it is handed). They are for a pipe or a socket: what they hold
// does not grow with the stream (`crate::pipeline`).
// ---------------------------------------------------------------------------

/// [`info_of`] of a stream read once from `reader`, which reports call
/// `name`; how far it has read is told to `watcher`, a walk of no known
/// total.
///
/// # Errors
/// As [`info_of`], and what reading gives.
pub fn info_from(
    name: &str,
    reader: impl Read,
    programme: Option<u8>,
    watcher: Option<Arc<dyn Watcher>>,
) -> Result<Info> {
    let input = head_of(name, reader)?;
    let watcher = watcher.as_ref();
    Ok(match input.codec() {
        Codec::Ac3 => Info::Ac3(eac3::report_from(
            name,
            input,
            watcher,
            &eac3::ReportOptions {
                programme,
                ..eac3::ReportOptions::default()
            },
        )?),
        Codec::TrueHd if programme.is_some() => return Err(refusal(PROGRAMME_IS_AC3)),
        Codec::TrueHd => Info::TrueHd(info::report_from(name, input, watcher)?),
    })
}

/// [`verify`] of a stream read once from `reader`, as [`info_from`].
///
/// # Errors
/// As [`verify`], and what reading gives.
pub fn verify_from(
    name: &str,
    reader: impl Read,
    options: &VerifyOptions,
    watcher: Option<Arc<dyn Watcher>>,
) -> Result<Verified> {
    let input = head_of(name, reader)?;
    let watcher = watcher.as_ref();
    let ac3 = input.codec() == Codec::Ac3;
    // one of the two reads it
    let input = std::cell::RefCell::new(Some(input));
    let take = || {
        input
            .borrow_mut()
            .take()
            .ok_or_else(|| anyhow::anyhow!("the stream was read already"))
    };
    verified(
        name,
        ac3,
        options,
        |name, asked| eac3::report_from(name, take()?, watcher, asked),
        |name, asked| crate::verify::report_from(name, take()?, watcher, asked),
    )
}

/// [`fn@oamd`] of a stream read once from `reader`, as [`info_from`].
///
/// # Errors
/// As [`fn@oamd`], and what reading gives.
pub fn oamd_from(
    name: &str,
    reader: impl Read,
    watcher: Option<Arc<dyn Watcher>>,
) -> Result<oamd::Report> {
    oamd::report_from(
        name,
        reader,
        watcher,
        &oamd::Options {
            json: false,
            dump: None,
        },
        // nothing is listed in full, so nothing is written
        &mut io::sink(),
    )
}

/// [`fn@emdf`] of a stream read once from `reader`, as [`info_from`].
///
/// # Errors
/// As [`fn@emdf`], and what reading gives.
pub fn emdf_from(
    name: &str,
    reader: impl Read,
    watcher: Option<Arc<dyn Watcher>>,
) -> Result<emdf::Report> {
    emdf::report_from(
        name,
        reader,
        watcher,
        &emdf::Options {
            json: false,
            dump: None,
        },
        // nothing is listed in full, so nothing is written
        &mut io::sink(),
    )
}

/// The head of a stream read once, which tells its codec; what reading it
/// gives, in the words of [`crate::pipeline::Pass::run`].
pub(crate) fn head_of<R: Read>(name: &str, reader: R) -> Result<Once<R>> {
    Once::new(reader).map_err(|e| crate::pipeline::read_error(name, e))
}

/// What a decode to samples is asked.
#[derive(Debug, Clone)]
pub struct PcmOptions {
    /// TrueHD: the presentation to decode; `None` for the default, which is
    /// the 8-channel one, or the widest a DVD-Audio stream carries.
    pub presentation: Option<usize>,
    /// The order the channels are written in.
    pub order: Order,
    /// TrueHD: keep the access units flagged as duplicates at seamless
    /// branches.
    pub keep_duplicates: bool,
    /// TrueHD: begin the output this many seconds into the stream.
    pub start: Option<f64>,
    /// TrueHD: what to do with an access unit that cannot be read; `None`
    /// for the default, which is to conceal it.
    pub on_error: Option<OnError>,
    /// TrueHD: what to do with a burst after access units that are missing
    /// (`docs/truehd.md`, *After a loss*); `None` for the default, which is
    /// to mute it.
    pub on_burst: Option<OnBurst>,
    /// Write silence where the stream shows how much of it is missing
    /// (`docs/truehd.md`, *Filling what is missing*). Not with
    /// [`Self::start`] or [`OnError::Stop`].
    pub fill_missing: bool,
    /// How to handle a failed E-AC-3 frame checksum. `None` conceals it.
    pub on_crc_error: Option<OnCrcError>,
    /// AC-3 family: leave out the first 256 samples of the output, the delay
    /// of the decoder, and again where [`LayoutChange::Split`] follows a
    /// change of the sampling frequency or of the channels of the core, at
    /// which the decoder begins anew. A TrueHD stream refuses it.
    ///
    /// [`LayoutChange::Split`]: crate::stream::LayoutChange::Split
    pub drop_decoder_delay: bool,
    /// AC-3 family: only the channels of the independent substream.
    pub core_only: bool,
    /// AC-3 family: dither for mantissas without bits.
    pub dither: bool,
    /// AC-3 family: transient pre-noise processing.
    pub tpnp: bool,
    /// AC-3 family: enhanced coupling by the full process of A/52:2018.
    pub ecpl_full: bool,
    /// AC-3 family: the programme decoded, by the substream id of its
    /// independent substream; `None` for programme 0, which is not missed
    /// when absent. A TrueHD stream refuses it.
    pub programme: Option<u8>,
    /// AC-3 family: the experimental decorrelation of the coupled channels
    /// (`oadec_eac3::decorr`), by a rule measured on Dolby's decoder; a
    /// decode with it is not claimed to equal Dolby's. A TrueHD stream
    /// refuses it.
    pub decorrelate: bool,
    /// AC-3 family: what the coefficients without bits of a coupling channel
    /// coded with the hybrid transform give
    /// ([`oadec_eac3::frame::AhtCouplingFill`]): by default the dither
    /// Dolby's decoder was measured to draw; `None` leaves them at zero, as
    /// the standard has them. A TrueHD stream has none, and it changes
    /// nothing there.
    pub aht_coupling_fill: oadec_eac3::frame::AhtCouplingFill,
    /// TrueHD: the threads the decode runs on, the calling one among them
    /// ([`crate::threads`]); `None`, the default, for that one alone. What
    /// is decoded and said does not depend on it. On an AC-3 family stream it
    /// changes nothing and says so ([`THREADS_NOTHING_TO_DO`]), and a decode
    /// of every member of a stream takes no notice of it.
    pub threads: Option<usize>,
}

impl Default for PcmOptions {
    /// What `decode` does when it is given no option.
    fn default() -> Self {
        Self {
            presentation: None,
            order: Order::Interchange,
            keep_duplicates: false,
            start: None,
            on_error: None,
            on_burst: None,
            fill_missing: false,
            on_crc_error: None,
            drop_decoder_delay: false,
            core_only: false,
            dither: true,
            tpnp: true,
            ecpl_full: false,
            programme: None,
            decorrelate: false,
            aht_coupling_fill: oadec_eac3::frame::AhtCouplingFill::default(),
            threads: None,
        }
    }
}

impl PcmOptions {
    /// Asked to keep the time with [`Self::fill_missing`], and for what does
    /// not keep it.
    pub(crate) fn fills_and_shifts(&self) -> bool {
        self.fill_missing && (self.start.is_some() || self.on_error == Some(OnError::Stop))
    }
}

/// What a decode to samples found.
#[derive(Debug)]
pub enum Pcm {
    /// Of a TrueHD or MLP stream: 24-bit integers.
    TrueHd(Box<crate::decode::Decoded>),
    /// Of an AC-3 or E-AC-3 stream: 32-bit floats.
    Ac3(eac3::Report),
}

impl Pcm {
    /// Writes what `decode` says of the decode: to `err` for a TrueHD
    /// stream, which is what the command says on stderr, and the report of
    /// the pass to `out` for an AC-3 family one, which the command prints.
    ///
    /// # Errors
    /// What writing gives.
    pub fn print_summary(&self, out: &mut dyn Write, err: &mut dyn Write) -> io::Result<()> {
        match self {
            Self::TrueHd(decoded) => decoded.print_summary(err),
            Self::Ac3(report) => report.print(false, out, err),
        }
    }

    /// Everything found wrong with what was delivered, and with the Matroska
    /// or MP4 file it was read from: its verdict is the exit code of `decode`. For a TrueHD stream this waits for the checks of
    /// `verify`, which ran beside the decode.
    ///
    /// # Errors
    /// When those checks could not read the stream.
    pub fn findings(self) -> Result<Findings> {
        match self {
            Self::TrueHd(decoded) => {
                let track = decoded.track.clone();
                Ok(with_the_file(decoded.findings()?, track.as_ref()))
            }
            Self::Ac3(report) => Ok(with_the_file(report.findings(), report.track.as_ref())),
        }
    }
}

/// `findings` of a decode, and what is wrong with the Matroska or MP4 file its
/// stream was read from: known once the decode and its checks have read it.
fn with_the_file(mut findings: Findings, track: Option<&crate::source::MkvTrack>) -> Findings {
    if let Some(track) = track {
        track.note(&mut findings);
    }
    findings
}

/// What [`decode_pcm`] asks of the decode of an AC-3 family stream.
fn ac3_options(options: &PcmOptions) -> eac3::DecodeOptions {
    eac3::DecodeOptions {
        // the sink is what decides the container
        format: crate::decode::Format::Pcm,
        order: options.order,
        drop_decoder_delay: options.drop_decoder_delay,
        core_only: options.core_only,
        dither: options.dither,
        tpnp: options.tpnp,
        ecpl_full: options.ecpl_full,
        programme: options.programme,
        decorrelate: options.decorrelate,
        aht_coupling_fill: options.aht_coupling_fill,
        on_crc_error: options.on_crc_error,
        fill_missing: options.fill_missing,
        // the sink is what decides the samples written, too
        sample_format: None,
        split_mono: false,
        bext: false,
    }
}

/// `oadec decode --format pcm|wav`: the samples of a stream, into `sink`.
/// What the decode has to say while it runs goes to `remarks`.
///
/// # Errors
/// When the source cannot be read or holds no stream, when the decode cannot
/// go on, when the sink cannot be written, and when an option of the TrueHD
/// decode is given for an AC-3 family stream.
pub fn decode_pcm(
    source: &Source,
    options: &PcmOptions,
    sink: &mut dyn PcmSink,
    remarks: &mut dyn Write,
) -> Result<Pcm> {
    if options.fills_and_shifts() {
        return Err(refusal(FILL_KEEPS_THE_TIME));
    }
    if eac3::is_eac3(source).unwrap_or(false) {
        if options.on_error.is_some() {
            return Err(refusal(ON_ERROR_IS_TRUEHD));
        }
        if options.on_burst.is_some() {
            return Err(refusal(ON_BURST_IS_TRUEHD));
        }
        if options.start.is_some() {
            return Err(refusal(START_IS_TRUEHD_SAMPLES));
        }
        if options.presentation.is_some() {
            return Err(refusal(PRESENTATION_IS_TRUEHD));
        }
        if options.keep_duplicates {
            return Err(refusal(KEEP_DUPLICATES_IS_TRUEHD));
        }
        if options.threads.is_some() {
            writeln!(remarks, "{THREADS_NOTHING_TO_DO}")?;
        }
        return Ok(Pcm::Ac3(eac3::decode_into(
            source,
            &ac3_options(options),
            sink,
            remarks,
        )?));
    }
    if options.on_crc_error.is_some() {
        return Err(refusal(CRC_ERROR_IS_EAC3));
    }
    if options.core_only || !options.dither || !options.tpnp || options.ecpl_full {
        return Err(refusal(CORE_DECODE_IS_AC3));
    }
    if options.programme.is_some() {
        return Err(refusal(PROGRAMME_IS_AC3));
    }
    if options.decorrelate {
        return Err(refusal(DECORRELATE_IS_AC3_SAMPLES));
    }
    if options.drop_decoder_delay {
        return Err(refusal(DROP_DELAY_IS_AC3_SAMPLES));
    }
    Ok(Pcm::TrueHd(Box::new(crate::decode::decode(
        source,
        &crate::decode::Options {
            presentation: options.presentation,
            format: crate::decode::Format::Pcm,
            order: options.order,
            keep_duplicates: options.keep_duplicates,
            start: options.start,
            on_error: options.on_error.unwrap_or(OnError::Conceal),
            on_burst: options.on_burst.unwrap_or_default(),
            fill_missing: options.fill_missing,
            sample_format: None,
            split_mono: false,
            bext: false,
            threads: options.threads.unwrap_or(1),
        },
        sink,
        remarks,
    )?)))
}

/// What a decode to an object output wrote.
#[derive(Debug)]
pub enum Objects {
    /// From the object presentation of a TrueHD stream.
    TrueHd(Box<damf::Written>),
    /// From the JOC objects of an E-AC-3 stream.
    Ac3(Box<eac3_objects::Written>),
}

impl Objects {
    /// Says on stderr what was decoded and written, and what the output
    /// could not carry.
    pub fn print_summary(&self, err: &mut dyn Write) -> io::Result<()> {
        match self {
            Self::TrueHd(written) => written.print_summary(err)?,
            Self::Ac3(written) => written.print_summary(err)?,
        }
        Ok(())
    }

    /// Writes the loss ledger as JSON where the options ask for it.
    ///
    /// # Errors
    /// When the file cannot be written.
    pub fn write_loss_report(&self) -> Result<()> {
        match self {
            Self::TrueHd(written) => written.write_loss_report(),
            Self::Ac3(written) => written.write_loss_report(),
        }
    }

    /// Everything found wrong with what was delivered and with the Matroska
    /// or MP4 file it was read from, and whether it was written with a declared
    /// loss: its verdict is the exit code of `decode`. For a TrueHD stream this waits for the checks of `verify`,
    /// which ran beside the decode.
    ///
    /// # Errors
    /// When those checks could not read the stream.
    pub fn findings(self) -> Result<Findings> {
        match self {
            Self::TrueHd(written) => {
                let track = written.track.clone();
                Ok(with_the_file(written.findings()?, track.as_ref()))
            }
            Self::Ac3(written) => Ok(with_the_file(written.findings(), written.track.as_ref())),
        }
    }
}

/// `oadec decode --format damf|adm`: the object programme of a stream as a
/// DAMF set or an ADM BWF file at `base`, the output path without its
/// extension. What the decode has to say while it runs goes to `remarks`.
///
/// # Errors
/// When the source cannot be read or holds no object programme, when the
/// decode cannot go on, when the files cannot be written, and when an option
/// is given that the stream has no use for: the JOC measurement overrides for
/// a TrueHD stream, `on_error` and `on_burst` for an E-AC-3 one.
///
/// The JOC objects of an E-AC-3 stream follow [`JocCompat::default()`],
/// [`JocCompat::Dolby`], as `--joc-compat` does when it is not given, and
/// say nothing of the mode. [`JocCompat::Standard`] selects the earlier
/// reconstruction rules explicitly.
pub fn decode_objects(
    source: &Source,
    base: &Path,
    options: &ObjectOptions,
    remarks: &mut dyn Write,
) -> Result<Objects> {
    decode_objects_as(source, base, options, JocCompat::default(), false, remarks)
}

/// [`decode_objects`], the JOC objects of an E-AC-3 stream following
/// `compat` (`--joc-compat`). [`JocCompat::Dolby`], the default, gives the
/// files of [`decode_objects`]. A TrueHD stream has no JOC: it is not
/// refused there, says so in one line of `remarks` once the decode has
/// begun (none where it is refused) and changes nothing, as on the command
/// line.
///
/// # Errors
/// Those of [`decode_objects`], and `metadata_only` with any `compat`, on a
/// TrueHD stream too.
pub fn decode_objects_with(
    source: &Source,
    base: &Path,
    options: &ObjectOptions,
    compat: JocCompat,
    remarks: &mut dyn Write,
) -> Result<Objects> {
    decode_objects_as(source, base, options, compat, true, remarks)
}

/// [`decode_objects_with`], saying what the mode says ([`eac3_objects::compat_line`],
/// [`eac3_objects::nothing_to_do_line`]) only where `said`.
fn decode_objects_as(
    source: &Source,
    base: &Path,
    options: &ObjectOptions,
    compat: JocCompat,
    said: bool,
    remarks: &mut dyn Write,
) -> Result<Objects> {
    damf::check_metadata_options(options)?;
    if options.metadata_only && said {
        return Err(refusal(
            "--metadata-only cannot be combined with --joc-compat",
        ));
    }
    damf::check_interpolation(options.interpolation, options.dolby_origin_tag)?;
    // What a call can tell of an option is its value, so one left at its
    // default is one that was not given.
    let adm_only = options.dolby_origin_tag
        || options.allow_non_profile_rate
        || options.interpolation != Interpolation::Profile;
    if !options.adm && adm_only {
        return Err(refusal(ADM_OPTIONS_ARE_ADM));
    }
    if options.adm && options.fps != "24" {
        return Err(refusal(FPS_IS_DAMF));
    }
    if options.adm && options.trim_mode.is_some() {
        return Err(refusal(damf::TRIM_MODE_IS_DAMF));
    }
    let ac3 = eac3::is_eac3(source).unwrap_or(false);
    if !ac3 && options.joc.on_crc_error.is_some() {
        return Err(refusal(CRC_ERROR_IS_EAC3));
    }
    if !ac3 && options.joc != JocOverrides::default() {
        return Err(refusal(JOC_MEASURES_EAC3_OBJECTS));
    }
    if ac3 && options.on_error.is_some() {
        return Err(refusal(ON_ERROR_IS_TRUEHD));
    }
    if ac3 && options.on_burst.is_some() {
        return Err(refusal(ON_BURST_IS_TRUEHD));
    }
    if ac3 && options.keep_duplicates {
        return Err(refusal(KEEP_DUPLICATES_IS_TRUEHD));
    }
    if !ac3 && (!options.core.dither || !options.core.tpnp || options.core.ecpl_full) {
        return Err(refusal(CORE_DECODE_IS_AC3));
    }
    if !ac3
        && (!options.clip_gain
            || options.flat_quadrature
            || options.sparse_as_printed
            || options.steep_as_printed)
    {
        return Err(refusal(JOC_READINGS_ARE_EAC3_OBJECTS));
    }
    Ok(if ac3 {
        Objects::Ac3(Box::new(eac3_objects::write_as(
            source, base, options, compat, said, remarks,
        )?))
    } else {
        // said once the decode has begun: a stream that cannot be read, or
        // has no object presentation, is refused without it
        let told = if said { compat } else { JocCompat::Standard };
        let mut remarks = eac3_objects::JocCompatRemarks::new(told, remarks);
        let written = damf::write(source, base, options, &mut remarks)?;
        remarks.finish()?;
        Objects::TrueHd(Box::new(written))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The fill of a hybrid-transform coupling channel a decode to samples
    /// is asked for is the one its AC-3 family decode is asked for.
    #[test]
    fn the_fill_asked_of_samples_reaches_the_ac3_decode() {
        for fill in [
            oadec_eac3::frame::AhtCouplingFill::None,
            oadec_eac3::frame::AhtCouplingFill::Dolby,
        ] {
            let options = PcmOptions {
                aht_coupling_fill: fill,
                ..PcmOptions::default()
            };
            assert_eq!(ac3_options(&options).aht_coupling_fill, fill);
        }
        assert_eq!(
            PcmOptions::default().aht_coupling_fill,
            oadec_eac3::frame::AhtCouplingFill::Dolby
        );
    }
}
