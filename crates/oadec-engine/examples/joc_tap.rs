//! Writes what the JOC object path holds, time slot by time slot, for the
//! measuring tools (`tools/joc_slot_error.py`, `tools/joc_qmf_reference.py`,
//! `tools/joc_discontinuity.py`).
//!
//! ```text
//! cargo run --release -p oadec-engine --example joc_tap -- <stream.ec3> <dir> [--joc-compat standard|dolby] [--splice reset-ramp|mute-keep-own] [--gap ignore|reset-ramp] [--reset-banks] [--first-frame-own] [--clip-gain-own] [--leading-channels] [--no-dither]
//! ```
//!
//! `<dir>` must not hold files. It gets little-endian f64 planes and an
//! `index.json` that says what each holds and how it is shaped:
//!
//! - `downmix.f64`: `[slot][ch][sb][re, im]`, after the analysis bank and the
//!   quadrature: what the matrix of the slot is applied to;
//! - `matrix.f64`: `[slot][obj][ch][sb]`, the matrix each object meets;
//! - `objects.f64`: `[slot][obj][sb][re, im]`, before the synthesis bank;
//! - `pcm_objects.f64`: `[sample][obj]`, the objects as `joc_pcm` gives them,
//!   aligned with the core;
//! - `pcm_core.f64`: `[sample][ch]`, the core decode of every programme
//!   channel without the clip gain, the decoder delay dropped;
//! - `frame0.json`: `{"re", "im"}`, each `[ts][sb][obj]`: the first 24 time
//!   slots of `pcm_objects` through an analysis bank of clause 7.2, from
//!   object sample 0;
//! - `slots` in `index.json`: frame, slot, sequence counter, reset, flush and
//!   the two clip gains of every slot; `frame_objects`: for every frame, what
//!   its payload codes of each object (`frame_object_fields`: slope, number
//!   of data points, the two offsets as coded), `null` for an object it does
//!   not carry and for a frame without a payload; `steep_reading`; and the
//!   switches below.
//!
//! `--joc-compat` sets the three rules of the discontinuity policy as the
//! decode's `--joc-compat` does (`standard`, the default, or `dolby`: the
//! first frame from its own matrix, every zero of the counter after it
//! muted, a gap ramped from zero);
//! the switches after it change one rule each, for measuring what the Dolby
//! decoder does, never the decode (round 7, M7.1 and M7.2; round 8, WP1):
//! `--splice` what a zero of the JOC sequence counter after the first frame
//! does (`oadec_joc::SpliceRule`), `--gap` what a counter that skips without
//! a zero does (`oadec_joc::GapRule`), `--first-frame-own` starts the first
//! frame from its own first data point instead of the zero history, so that
//! nothing ramps from zero (a second data point is still reached as coded;
//! `oadec_joc::FirstFrame::OwnMatrix`); `--clip-gain-own` starts the first
//! frame's clip gain at its own value instead of 1. A first frame whose JOC
//! payload is refused gives the last two nothing to act on; `index.json` says
//! whether each acted (`first_frame_applied`, `clip_gain_start_applied`) and
//! names every rule it ran with (`first_frame`, `splice`, `gap`).
//! `--leading-channels` takes a stream that begins with channels alone, which
//! is refused without it, from its first frame on, as a render does
//! (`TapOptions::leading_channels`). The switches are read by
//! `eac3_objects::tap_args`.
//!
//! Slots run from the first slot of the first frame; an object sample `i` is
//! synthesis output sample `i + object_delay`.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use oadec_engine::damf::Options;
use oadec_engine::eac3_objects::{TapOptions, tap_args, tap_to_dir};
use oadec_engine::source::Source;

const USAGE: &str = "usage: joc_tap <stream.ec3> <dir> [--joc-compat standard|dolby] \
     [--splice reset-ramp|mute-keep-own] [--gap ignore|reset-ramp] [--reset-banks] \
     [--first-frame-own] [--clip-gain-own] [--leading-channels] [--no-dither]";

fn run(stream: &Path, dir: &Path, measure: TapOptions, dither: bool) -> anyhow::Result<()> {
    let mut opts = Options::default();
    opts.core.dither = dither;
    tap_to_dir(&Source::file(stream), dir, &opts, measure)
}

fn main() -> ExitCode {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let (measure, dither) = match tap_args(&mut args) {
        Ok(parsed) => parsed,
        Err(e) => {
            eprintln!("joc_tap: {e}\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    let [stream, dir] = args.as_slice() else {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    };
    match run(&PathBuf::from(stream), &PathBuf::from(dir), measure, dither) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("joc_tap: {e:#}");
            ExitCode::FAILURE
        }
    }
}
