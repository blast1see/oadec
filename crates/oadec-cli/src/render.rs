//! `oadec decode FILE --render LAYOUT`: the object programme rendered to a
//! loudspeaker layout as it is decoded (`oadec_engine::render`).
//!
//! The decode is the object decode of `--format damf` and takes what that
//! decode takes of the stream (`--on-error`, `--keep-duplicates`, the JOC
//! readings); what it writes is samples, in a file, so it takes the sample
//! containers (`--format wav`, `pcm`, `caf`, `w64`), `--sample-format` and
//! `--split-mono`, and none of the options of an object file.

use std::path::PathBuf;

use oadec_engine::damf::{self, Warp};
use oadec_engine::decode::{Format, OnError};
use oadec_engine::eac3_objects::{JocCompat, JocLowBand, JocLowFir, JocOverrides, JocPhase};
use oadec_engine::integrity::Verdict;
use oadec_engine::output::PcmForm;
use oadec_engine::render::{LFE_DB, Layout, RenderTiming, RenderTo, Target};
use oadec_engine::{api, eac3};

use crate::args::{FormatArg, OnErrorArg, SampleFormatArg};

/// What `--render binaural` without `--hrir` is told.
pub(crate) const HRIR_NEEDED: &str = "--render binaural folds the render to the two ears through head-related impulse responses, and oadec carries none: give --hrir FILE.wav, a set tools/sofa_to_hrir.py makes from a SOFA file (docs/render.md says where to find one)";

/// What `--hrir` or `--binaural-lfe` without `--render binaural` is told.
pub(crate) const HRIR_IS_BINAURAL: &str =
    "--hrir and --binaural-lfe are of --render binaural; leave them out of any other decode";

/// What `--render` with an object format is told.
pub(crate) const RENDER_IS_SAMPLES: &str = "--render writes the loudspeaker feeds as samples: \
     it takes --format wav (the default), pcm, caf or w64, and is itself the object decode";

/// What `--render` to standard output, or of every presentation or
/// programme, is told.
pub(crate) const RENDER_IS_A_FILE: &str = "--render writes one file of loudspeaker feeds: name \
     it with -o, and leave out -o -, -p all and --programme all";

/// What `--render` with another presentation is told.
pub(crate) const RENDER_IS_PRESENTATION_3: &str = "--render renders the object programme, \
     presentation 3 of a TrueHD stream: leave out -p, or give it 3";

/// What `--render` with an option of an object file is told.
pub(crate) const RENDER_TAKES_NO_OBJECT_OPTIONS: &str = "--render writes no object file: \
     --no-bed-conform, --all-events, --dolby-origin-tag, --loss-report, --isf, \
     --adm-allow-non-profile-rate, --fps, --adm-interpolation and --trim-mode are of --format \
     damf or adm";

/// What `--render` with `--order` is told.
pub(crate) const RENDER_HAS_ITS_ORDER: &str = "--render writes the channels of the layout in \
     its own order (docs/render.md): leave out --order";

/// What `--warp-mode none` with a render is told: `none` names no mode in
/// an object file, and a render writes no object file (round 10).
pub(crate) const RENDER_HAS_NO_WARP_NONE: &str = "--warp-mode none names no warp mode in an \
     object file, and --render writes none: leave --warp-mode out for the stream's warp mode, \
     or name a mode for a render to 5.1, 2.0, 5.1.2 or 5.1.4";

/// What `--warp-mode` with a render to a layout that follows none is told.
pub(crate) const WARP_IS_SMALL_RENDER: &str = "--warp-mode with --render picks the downmix of a \
     render to 5.1 or 2.0, or the place of the surrounds of 5.1.2 and 5.1.4; the other layouts \
     are the same under every mode";

/// What `--render` with a report or the stream options of a decode to
/// samples is told.
pub(crate) const RENDER_HAS_NO_REPORT: &str = "--render is the object decode, which says \
     what it did on stderr: --pipeline-stats, --on-layout-change and \
     --start are of a decode of channels to samples";

/// What `--render` with options of an AC-3 family decode of channels is
/// told.
pub(crate) const RENDER_IS_PROGRAMME_0: &str = "--render renders the object programme, all of \
     programme 0: --core-only, --decorrelate and --programme are of a decode of channels";

/// What the readings of the JOC decode with a TrueHD render are told.
pub(crate) const JOC_IS_EAC3_RENDER: &str = "the JOC options read the objects of an E-AC-3 \
     stream; a TrueHD stream carries its objects as they are";

/// What `--joc-tap` with `--render` is told.
pub(crate) const RENDER_HAS_NO_TAP: &str =
    "--joc-tap reads the JOC object decode of --format damf or adm; leave it out of --render";

/// What a decode with `--render` was asked for, as the command line gave it.
#[allow(
    clippy::struct_excessive_bools,
    reason = "the switches of the command line, each given or not"
)]
pub(crate) struct Asked<'a> {
    pub(crate) file: PathBuf,
    pub(crate) output: PathBuf,
    pub(crate) target: Target,
    pub(crate) timing: Option<RenderTiming>,
    /// `--hrir`.
    pub(crate) hrir: Option<PathBuf>,
    /// `--binaural-lfe`: `Some(None)` is `off`.
    pub(crate) lfe_db: Option<Option<f64>>,
    pub(crate) format: FormatArg,
    /// `--sample-format`: 32-bit floats when absent.
    pub(crate) sample_format: Option<SampleFormatArg>,
    /// `--split-mono`.
    pub(crate) split_mono: bool,
    /// A `bext` chunk in each WAVE file (`--bext`).
    pub(crate) bext: bool,
    pub(crate) presentation: Option<usize>,
    /// `-p all` or `--programme all`.
    pub(crate) every: bool,
    /// An option of an object file (`--no-bed-conform`, `--trim-mode`, ...).
    pub(crate) object_options: bool,
    pub(crate) order: bool,
    pub(crate) warp: Option<Warp>,
    /// `--pipeline-stats`, `--on-layout-change` or
    /// `--start`.
    pub(crate) sample_options: bool,
    /// `--core-only`, `--decorrelate` or `--programme`.
    pub(crate) channel_options: bool,
    pub(crate) keep_duplicates: bool,
    pub(crate) on_error: Option<OnErrorArg>,
    pub(crate) on_burst: Option<oadec_engine::burst::OnBurst>,
    pub(crate) fill_missing: bool,
    pub(crate) on_crc_error: Option<oadec_eac3::OnCrcError>,
    /// `--threads`.
    pub(crate) threads: Option<usize>,
    pub(crate) no_dither: bool,
    pub(crate) no_tpnp: bool,
    pub(crate) ecpl_spec: bool,
    pub(crate) no_clip_gain: bool,
    pub(crate) flat_quadrature: bool,
    pub(crate) sparse_as_printed: bool,
    pub(crate) steep_as_printed: bool,
    pub(crate) joc_lag: Option<usize>,
    pub(crate) joc_low_band: Option<JocLowBand>,
    pub(crate) joc_phase: Option<JocPhase>,
    pub(crate) joc_low_fir: Option<JocLowFir>,
    pub(crate) joc_tap: bool,
    pub(crate) aht_coupling_fill: oadec_eac3::frame::AhtCouplingFill,
    /// The fill `--aht-coupling-fill` names, where it is given.
    pub(crate) fill_given: Option<oadec_eac3::frame::AhtCouplingFill>,
    pub(crate) report: crate::object_report::Asked<'a>,
}

impl Asked<'_> {
    /// The layout rendered to: of a binaural render, the virtual one.
    fn layout(&self) -> &'static Layout {
        match self.target {
            Target::Speakers(layout) => layout,
            Target::Binaural => oadec_engine::render::virtual_layout(),
        }
    }

    /// What the command line asks for that a render cannot do, in the words
    /// it is refused in, before the stream is read.
    fn refused(&self) -> Option<&'static str> {
        // the layouts whose render follows a warp mode, by the rule the
        // render itself follows (`RenderTo::follows_warp`)
        let small = oadec_engine::render::downmixes(self.layout());
        [
            (
                Format::from(self.format).container().is_none(),
                RENDER_IS_SAMPLES,
            ),
            (
                self.every || self.output.as_os_str() == crate::pipe::STDOUT,
                RENDER_IS_A_FILE,
            ),
            (
                self.presentation.is_some_and(|p| p != 3),
                RENDER_IS_PRESENTATION_3,
            ),
            (self.object_options, RENDER_TAKES_NO_OBJECT_OPTIONS),
            (self.order, RENDER_HAS_ITS_ORDER),
            (self.warp == Some(Warp::None), RENDER_HAS_NO_WARP_NONE),
            (self.warp.is_some() && !small, WARP_IS_SMALL_RENDER),
            (self.sample_options, RENDER_HAS_NO_REPORT),
            (self.channel_options, RENDER_IS_PROGRAMME_0),
            (self.joc_tap, RENDER_HAS_NO_TAP),
            (
                self.target == Target::Binaural && self.hrir.is_none(),
                HRIR_NEEDED,
            ),
        ]
        .into_iter()
        .find(|(given, _)| *given)
        .map(|(_, words)| words)
    }

    /// Whether a JOC reading or measurement override is given.
    fn joc_given(&self) -> bool {
        self.no_clip_gain
            || self.flat_quadrature
            || self.sparse_as_printed
            || self.steep_as_printed
            || self.joc_lag.is_some()
            || self.joc_low_band.is_some()
            || self.joc_phase.is_some()
            || self.joc_low_fir.is_some()
    }
}

/// The warp mode a render is decoded with: `given`, the one the command
/// line gives (a render to 5.1, 2.0, 5.1.2 or 5.1.4 alone takes one), or the
/// stream's, where `to` follows it. The other layouts are the same under
/// every mode and ask for none (round 11): the decode then neither reads
/// ahead for the first whole payload, nor counts the stream's mode, nor
/// says it has none. A mode asked for, `stream` too, says so where the
/// stream declares none, as the stream's is said.
///
/// The engine fills in the same default where none is asked for
/// (`damf::Options::with_stream_defaults`), and this repeats it on purpose:
/// the engine says that a stream declares no warp mode only where a mode
/// was asked for, `stream` included, so that a library caller that leaves
/// it out hears nothing. A render to such a layout from the command line has
/// always said it, and asks for `stream` here to go on saying it.
fn warp_of(given: Option<Warp>, to: &RenderTo) -> Option<Warp> {
    given.or_else(|| to.follows_warp().then_some(Warp::Stream))
}

/// Runs the render the command line asks for. The JOC objects follow
/// `compat`; `given` is the mode the command line gave, which alone is said,
/// as in a decode to objects (round 10).
pub(crate) fn decode(
    asked: Asked<'_>,
    compat: JocCompat,
    given: Option<JocCompat>,
    err: &mut dyn std::io::Write,
) -> anyhow::Result<Verdict> {
    let report = asked.report;
    if let Some(words) = asked.refused() {
        anyhow::bail!(words);
    }
    let form = PcmForm {
        container: Format::from(asked.format)
            .container()
            .expect("an object format is refused above"),
        sample: asked.sample_format.map(Into::into),
        split: asked.split_mono,
        bext: asked.bext,
    };
    let mut to = match (&asked.target, &asked.hrir) {
        (Target::Binaural, Some(path)) => RenderTo::binaural(
            oadec_engine::hrir::load(path)?,
            asked.lfe_db.unwrap_or(Some(LFE_DB)),
            form,
        ),
        _ => RenderTo::speakers(asked.layout(), form),
    };
    if let Some(timing) = asked.timing {
        to.timing = timing;
    }
    let warp = warp_of(asked.warp, &to);
    // the object decode under a render reads its stream once, as `--format
    // damf` does: standard input is read as it arrives, not taken into
    // memory whole (round 11)
    let source = crate::stream_once(&asked.file)?;
    let ac3 = eac3::is_eac3(&source).unwrap_or(false);
    let refused = if ac3 {
        if asked.on_error.is_some() {
            Some(api::ON_ERROR_IS_TRUEHD)
        } else if asked.on_burst.is_some() {
            Some(api::ON_BURST_IS_TRUEHD)
        } else if asked.keep_duplicates {
            Some(api::KEEP_DUPLICATES_IS_TRUEHD)
        } else if asked.threads.is_some() {
            Some(api::THREADS_ARE_TRUEHD)
        } else {
            None
        }
    } else if asked.on_crc_error.is_some() {
        Some(api::CRC_ERROR_IS_EAC3)
    } else if asked.no_dither || asked.no_tpnp || asked.ecpl_spec {
        Some(api::CORE_DECODE_IS_AC3)
    } else if asked.joc_given() {
        Some(JOC_IS_EAC3_RENDER)
    } else {
        None
    };
    if let Some(words) = refused {
        anyhow::bail!(words);
    }
    let options = damf::Options {
        keep_duplicates: asked.keep_duplicates,
        warp,
        clip_gain: !asked.no_clip_gain,
        flat_quadrature: asked.flat_quadrature,
        sparse_as_printed: asked.sparse_as_printed,
        steep_as_printed: asked.steep_as_printed,
        joc: JocOverrides {
            lag: asked.joc_lag,
            low_band: asked.joc_low_band,
            phase: asked.joc_phase,
            low_fir: asked.joc_low_fir,
            on_crc_error: asked.on_crc_error,
        },
        core: oadec_eac3::Options {
            dither: !asked.no_dither,
            tpnp: !asked.no_tpnp,
            ecpl_full: asked.ecpl_spec,
            block_info: false,
            samples: true,
        },
        aht_coupling_fill: if ac3 {
            asked.aht_coupling_fill
        } else {
            oadec_eac3::frame::AhtCouplingFill::None
        },
        on_error: asked.on_error.map(OnError::from),
        on_burst: asked.on_burst,
        fill_missing: asked.fill_missing,
        threads: asked.threads,
        render: Some(to),
        ..damf::Options::default()
    };
    if ac3 {
        report.check(&source, &asked.output, &options)?;
        // what the decode was given, not what was asked
        let said = asked.fill_given.map(|_| options.aht_coupling_fill);
        crate::run_eac3_objects(
            &source,
            &asked.output,
            &options,
            compat,
            given.is_some(),
            said,
            report,
            err,
        )
    } else {
        crate::say_aht_coupling_fill_of_truehd(err, asked.fill_given, &source)?;
        crate::joc_compat_does_nothing(given, err, |err| {
            crate::object_report::truehd(&source, &asked.output, &options, report, err)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use oadec_engine::output::Container;

    /// 5.1, 2.0, 5.1.2 and 5.1.4 follow the stream's warp mode unless one is
    /// given; any other layout, a binaural render's among them, asks for none
    /// (round 11), and a mode given to it is refused before this.
    #[test]
    fn only_a_downmix_asks_for_a_warp_mode() {
        let form = PcmForm::of(Container::Wav);
        let speakers = |name: &str| {
            RenderTo::speakers(oadec_engine::render::layout_named(name).unwrap(), form)
        };
        for name in ["5.1", "2.0", "5.1.2", "5.1.4"] {
            assert_eq!(warp_of(None, &speakers(name)), Some(Warp::Stream), "{name}");
            for given in [Warp::Stream, Warp::Normal, Warp::LoRo] {
                assert_eq!(warp_of(Some(given), &speakers(name)), Some(given), "{name}");
            }
        }
        for name in ["7.1.4", "9.1.6", "7.1", "7.1.2"] {
            assert_eq!(warp_of(None, &speakers(name)), None, "{name}");
        }
        let virtual_714 = RenderTo::speakers(oadec_engine::render::virtual_layout(), form);
        assert_eq!(warp_of(None, &virtual_714), None);
    }
}
