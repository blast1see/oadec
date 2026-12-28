//! Sample reconstruction: recorrelation, rematrixing, remapping and the
//! lossless check, for one presentation ([`Decoder`]) or several at once
//! ([`MultiDecoder`](crate::MultiDecoder)), on the same code.
//!
//! The decoder drives the segment parser block by block. After every block the
//! coded samples of the substream are recorrelated (FIR/IIR prediction); when the
//! substream is the top of a requested presentation the union of the
//! recorrelated channels of every substream in the presentation is rematrixed
//! with that substream's matrices and remapped to output channels.
//!
//! Each substream is parsed and recorrelated once an access unit, whatever
//! number of presentations read it. What a presentation makes of the
//! substreams -- the rematrixing, the output, the lossless check, the
//! dither its matrices draw, its damage, its counters and its timing -- is
//! its own (`docs/truehd.md`, *Several presentations in one pass*).
//!
//! All arithmetic is integer: 64-bit accumulators, 18-bit fixed-point matrix
//! coefficients, and the wrap-around and masking behaviour that the format
//! prescribes (checked bit-exactly against the other public decoders on real
//! streams, see `docs/evidence`).

use crate::au::{AccessUnit, StreamConfig};
use crate::block::{Block, SampleBuffer};
use crate::dither::{fill_table_bc, noise_pair_a};
use crate::error::{Error, Result};
use crate::extra::{ExtraData, ExtraKind};
use crate::matrix::Matrixing;
use crate::presentation::{MAX_PRESENTATIONS, PresentationKind};
use crate::restart::RestartHeader;
use crate::segment::Segment;
use crate::state::{
    MAX_CHANNELS, MAX_MATRICES, MAX_SAMPLES_PER_AU, ParserState, SYNC_A, SYNC_B, SYNC_C,
    SubstreamState,
};
use crate::sync::MajorSync;
use crate::timing::{Branch, StreamTiming, TimingModel};

mod section;
pub use section::Section;

/// Taps kept for each prediction filter.
pub const FILTER_ORDER: usize = 8;

/// Columns of the rematrix buffer: the matrix channels plus the two noise
/// channels of sync word A.
const REMATRIX_COLUMNS: usize = MAX_CHANNELS + 2;

/// Fractional bits of the scaled matrix coefficients.
const MATRIX_FRAC: u32 = 18;

/// Matrix outputs (one per matrix and sample) for which masking a bypassed
/// `0x31EC` sum would give a different value. Counted before later matrices,
/// and with the samples a stream repeats or cuts.
#[derive(Debug, Clone, Copy, Default)]
pub struct MatrixBypassDifference {
    pub outputs: u64,
    /// Zero-based access unit of the first difference, if `outputs` is nonzero.
    pub first_au: u64,
}

/// Counters kept while decoding.
#[derive(Clone, Default)]
pub struct DecodeStats {
    /// Access units decoded.
    pub units: u64,
    /// Samples (per channel) emitted.
    pub samples: u64,
    /// Lossless checks performed (one per restart header after the first).
    pub lossless_checks: u64,
    /// Lossless checks that failed.
    pub lossless_mismatches: u64,
    /// Access units whose outputs used more bits than `max_bits` allows.
    pub max_bits_violations: u64,
    /// Segments with a parity, CRC, end-pointer or sample-count problem.
    pub segment_problems: u64,
    /// Extra-data blocks whose header nibble parity failed.
    pub extra_header_parity: u64,
    /// Extra-data blocks whose declared length runs past the access unit.
    pub extra_truncated: u64,
    /// Evolution extra-data blocks whose parity byte did not match.
    pub extra_evolution_parity: u64,
    /// Extra-data blocks whose padding was not zero.
    pub extra_padding_nonzero: u64,
    /// Evolution frames whose EMDF container would not parse.
    pub evolution_container_errors: u64,
    /// Access units whose input timing jumped.
    pub input_jumps: u64,
    /// Timing jumps judged valid seamless branches.
    pub valid_branches: u64,
    /// Timing jumps that were not valid branches.
    pub invalid_branches: u64,
    /// Lossless checks not performed because the section spans a branch.
    pub lossless_checks_skipped: u64,
    /// Access units dropped as duplicates.
    pub duplicates: u64,
    /// Access units whose output is silence standing in for damage
    /// ([`Decoder::decode_concealing`]).
    pub concealed_units: u64,
    /// Samples of that silence.
    pub concealed_samples: u64,
    /// Differences between the two readings, indexed by substream.
    pub matrix_bypass_differences: [MatrixBypassDifference; MAX_PRESENTATIONS],
    /// Description of the first problem seen.
    pub first_problem: Option<String>,
}

impl core::fmt::Debug for DecodeStats {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        // Tests compare two ways of decoding by this text, so every field
        // belongs here (a new one does not compile until it is named); the
        // last only where it says something.
        let Self {
            units,
            samples,
            lossless_checks,
            lossless_mismatches,
            max_bits_violations,
            segment_problems,
            extra_header_parity,
            extra_truncated,
            extra_evolution_parity,
            extra_padding_nonzero,
            evolution_container_errors,
            input_jumps,
            valid_branches,
            invalid_branches,
            lossless_checks_skipped,
            duplicates,
            concealed_units,
            concealed_samples,
            first_problem,
            matrix_bypass_differences,
        } = self;
        let mut s = f.debug_struct("DecodeStats");
        s.field("units", units)
            .field("samples", samples)
            .field("lossless_checks", lossless_checks)
            .field("lossless_mismatches", lossless_mismatches)
            .field("max_bits_violations", max_bits_violations)
            .field("segment_problems", segment_problems)
            .field("extra_header_parity", extra_header_parity)
            .field("extra_truncated", extra_truncated)
            .field("extra_evolution_parity", extra_evolution_parity)
            .field("extra_padding_nonzero", extra_padding_nonzero)
            .field("evolution_container_errors", evolution_container_errors)
            .field("input_jumps", input_jumps)
            .field("valid_branches", valid_branches)
            .field("invalid_branches", invalid_branches)
            .field("lossless_checks_skipped", lossless_checks_skipped)
            .field("duplicates", duplicates)
            .field("concealed_units", concealed_units)
            .field("concealed_samples", concealed_samples)
            .field("first_problem", first_problem);
        if matrix_bypass_differences.iter().any(|d| d.outputs != 0) {
            s.field("matrix_bypass_differences", matrix_bypass_differences);
        }
        s.finish()
    }
}

impl DecodeStats {
    fn note(&mut self, message: impl FnOnce() -> String) {
        if self.first_problem.is_none() {
            self.first_problem = Some(message());
        }
    }

    /// The counters before an access unit, to be put back
    /// ([`DecodeStats::put_back`]) if the unit is refused once decoded, and
    /// whether a problem had been noted: the note itself is not copied, as
    /// a unit can only add one where there is none.
    fn before_unit(&self) -> (Self, bool) {
        (
            Self {
                first_problem: None,
                ..*self
            },
            self.first_problem.is_some(),
        )
    }

    /// Puts back the counters [`DecodeStats::before_unit`] took: a unit
    /// refused is not counted, as one refused before it is decoded is not
    /// (round 8, K10).
    fn put_back(&mut self, (before, noted): (Self, bool)) {
        let first_problem = if noted {
            self.first_problem.take()
        } else {
            None
        };
        *self = Self {
            first_problem,
            ..before
        };
    }

    /// Counts what is wrong with the extra-data block of access unit `unit`,
    /// with the checks `verify` makes.
    ///
    /// The block carries no audio, so nothing here stops a decode. It does
    /// carry the object metadata, and a delivery that read none of these
    /// checks exited clean on a stream `verify` rejected: a corrupted
    /// Evolution parity byte left `decode` at 0 and `verify` at 7.
    fn take_extra(&mut self, unit: u64, extra: &ExtraData) {
        if !extra.header_parity_ok {
            self.extra_header_parity += 1;
            self.note(|| format!("access unit {unit}: extra data header parity mismatch"));
        }
        if !extra.padding_zero {
            self.extra_padding_nonzero += 1;
            self.note(|| format!("access unit {unit}: non-zero extra data padding"));
        }
        match &extra.kind {
            ExtraKind::Truncated => {
                self.extra_truncated += 1;
                self.note(|| format!("access unit {unit}: extra data runs past the access unit"));
            }
            ExtraKind::Evolution { frame, .. } => {
                if extra.parity_ok == Some(false) {
                    self.extra_evolution_parity += 1;
                    self.note(|| format!("access unit {unit}: Evolution parity mismatch"));
                }
                if !frame.is_empty()
                    && let Err(e) = oadec_emdf::container::parse_evolution(frame)
                {
                    self.evolution_container_errors += 1;
                    self.note(|| format!("access unit {unit}: evolution frame: {e}"));
                }
            }
            ExtraKind::Padding | ExtraKind::Opaque(_) => {}
        }
    }
}

/// Decoded samples of one access unit.
#[derive(Debug, Clone, Copy)]
pub struct Decoded<'a> {
    /// Output rows (`[sample][channel]`), already remapped; only the first
    /// `channels` entries of each row are meaningful.
    pub pcm: &'a [[i32; MAX_CHANNELS]],
    /// Output channels of the presentation.
    pub channels: usize,
    /// Whether the unit was flagged as a duplicate to be dropped (see [`Decoder::keep_duplicates`]).
    pub duplicate: bool,
    /// The output is silence standing in for damage
    /// ([`Decoder::decode_concealing`]).
    pub concealed: bool,
    /// The largest magnitude in each column of `pcm`, those past `channels`
    /// among them, which the decode has at hand; `None` where it has not, as
    /// of the samples of a [`Section`], or once the channels have changed.
    pub peaks: Option<&'a [f32; MAX_CHANNELS]>,
    /// See [`Decoder::output_delta`].
    pub output_delta: Option<u16>,
    /// The timing jump judged at a restart header of the unit, if any.
    pub branch: Option<Branch>,
    /// Access units are missing right before this one, which has no restart
    /// header ([`TimingModel::late_arrival`]).
    pub lost_before: bool,
    /// The samples rest on access units that are missing: a substream of the
    /// presentation has had no restart header since `lost_before`. They may
    /// be anything, the right ones among them.
    pub suspect: bool,
}

/// What a decoder does at a major sync that changes the configuration it was
/// set up for: the substream count, `substream_info`, the samples per access
/// unit or the sampling frequency ([`StreamConfig::incompatible_with`]). A
/// change of the channels of a presentation under one configuration is met
/// the same way: a restart header that changes how many channels the
/// presentation has ([`ConfigChange::CHANNEL_COUNT`]), or a major sync that
/// changes which channels its channels are
/// ([`ConfigChange::CHANNEL_ASSIGNMENT`]); followed, it needs nothing set up
/// again, and the configuration stays the one in force (round 8, K10). A
/// change of the channels is one presentation's: in a
/// [`MultiDecoder`](crate::MultiDecoder) it stops that presentation alone.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum OnConfigChange {
    /// The access unit is not decoded and [`Error::ConfigChanged`] comes back
    /// for it; everything before it was decoded and is sound. What a decoder
    /// has always done. A change of the channels that only the unit's
    /// decoding shows -- a restart header after the first block of a
    /// segment, or one the directory does not announce -- comes back the
    /// same way once the unit is decoded, and none of its samples are given.
    #[default]
    Stop,
    /// The decoder sets itself up again for the new configuration and goes
    /// on. The access unit that carries the change is decoded once, with the
    /// new configuration, and the change is reported beside it
    /// ([`Decoder::decode_following`], [`Decoder::config_change`]).
    Continue,
}

/// A change of configuration a decoder followed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigChange {
    /// Index of the access unit that carries the change, counted from the
    /// first the decoder was given.
    pub unit: u64,
    /// What changed, as [`StreamConfig::incompatible_with`] names it.
    pub what: &'static str,
    /// The configuration before the change.
    pub old: StreamConfig,
    /// The configuration the access unit and those after it are decoded with.
    pub new: StreamConfig,
}

impl ConfigChange {
    /// What a restart header that changes the channel count of a
    /// presentation under one configuration changes (round 8, K10).
    pub const CHANNEL_COUNT: &'static str = "the channel count";

    /// What a major sync that changes which channels the channels of a
    /// presentation are -- its six, its eight, the bed and the intermediate
    /// spatial format of its sixteen, or a DVD-Audio assignment -- under one
    /// configuration and as many of them, changes (round 8, K10).
    pub const CHANNEL_ASSIGNMENT: &'static str = "the channel assignment";

    /// The presentations the change takes away: decodable before it and not
    /// after ([`StreamConfig::has_presentation`]).
    #[must_use]
    pub fn gone(&self) -> [bool; MAX_PRESENTATIONS] {
        core::array::from_fn(|p| self.old.has_presentation(p) && !self.new.has_presentation(p))
    }

    /// The presentations the change brings: decodable after it and not
    /// before.
    #[must_use]
    pub fn back(&self) -> [bool; MAX_PRESENTATIONS] {
        core::array::from_fn(|p| !self.old.has_presentation(p) && self.new.has_presentation(p))
    }
}

/// One access unit decoded by [`Decoder::decode_following`]: the samples,
/// the fault that was concealed if any, and the change of configuration the
/// unit carries if it carries one, all lent by one borrow of the decoder.
#[derive(Debug)]
pub struct Following<'a> {
    /// The samples.
    pub decoded: Decoded<'a>,
    /// The fault that was concealed, as [`Decoder::decode_concealing`] gives it.
    pub fault: Option<Error>,
    /// The change of configuration this access unit carries.
    pub change: Option<&'a ConfigChange>,
}

/// What [`Decoder::decode`] made of one access unit, before it is lent out.
#[derive(Debug, Clone, Copy)]
struct UnitOut {
    len: usize,
    channels: usize,
    duplicate: bool,
    concealed: bool,
}

/// Decoder state of one substream: what its segments carry from block to
/// block and from unit to unit, whatever presentation reads it.
#[derive(Debug, Clone)]
struct SubstreamDecoder {
    /// A restart header has been applied.
    active: bool,
    sync_word: u16,
    min_chan: usize,
    max_chan: usize,
    max_matrix_chan: usize,
    ch_assign: [u8; MAX_CHANNELS],
    dither_shift: u8,
    max_bits: u8,
    output_timing: u16,
    /// FIR history per channel, most recent output first.
    fir_hist: [[i32; FILTER_ORDER]; MAX_CHANNELS],
    /// IIR history per channel, most recent input first.
    iir_hist: [[i32; FILTER_ORDER]; MAX_CHANNELS],
    /// Recorrelated channels `min_chan..=max_chan` of the current access unit.
    recorrelated: Box<[[i32; MAX_CHANNELS]; MAX_SAMPLES_PER_AU]>,
    /// The rows of `recorrelated` a block is about to write, as they were
    /// before it, for [`Self::recorrelate_block`] to put back.
    rows_before: Box<[[i32; MAX_CHANNELS]; MAX_SAMPLES_PER_AU]>,
    /// Scaled matrix coefficients (18 fractional bits), `[matrix][column]`.
    m: [[i32; REMATRIX_COLUMNS]; MAX_MATRICES],
    /// Scaled delta coefficients of sync word C.
    d: [[i32; MAX_CHANNELS]; MAX_MATRICES],
    /// Samples of the access unit decoded so far.
    decoded: usize,
    /// Trailing silent samples declared by the termination word.
    zero_samples: usize,
}

impl Default for SubstreamDecoder {
    fn default() -> Self {
        Self {
            active: false,
            sync_word: 0,
            min_chan: 0,
            max_chan: 0,
            max_matrix_chan: 0,
            ch_assign: core::array::from_fn(|i| i as u8),
            dither_shift: 0,
            max_bits: 24,
            output_timing: 0,
            fir_hist: [[0; FILTER_ORDER]; MAX_CHANNELS],
            iir_hist: [[0; FILTER_ORDER]; MAX_CHANNELS],
            recorrelated: Box::new([[0; MAX_CHANNELS]; MAX_SAMPLES_PER_AU]),
            rows_before: Box::new([[0; MAX_CHANNELS]; MAX_SAMPLES_PER_AU]),
            m: [[0; REMATRIX_COLUMNS]; MAX_MATRICES],
            d: [[0; MAX_CHANNELS]; MAX_MATRICES],
            decoded: 0,
            zero_samples: 0,
        }
    }
}

impl SubstreamDecoder {
    /// Re-initialises the state from a restart header (already applied to `ss`).
    fn restart(&mut self, ss: &SubstreamState, output_timing: u16) {
        self.active = true;
        self.sync_word = ss.sync_word;
        self.min_chan = ss.min_chan;
        self.max_chan = ss.max_chan;
        self.max_matrix_chan = ss.max_matrix_chan;
        self.ch_assign = ss.ch_assign;
        self.dither_shift = ss.dither_shift;
        self.max_bits = ss.max_bits;
        self.output_timing = output_timing;
        self.fir_hist = [[0; FILTER_ORDER]; MAX_CHANNELS];
        self.iir_hist = [[0; FILTER_ORDER]; MAX_CHANNELS];
        self.m = [[0; REMATRIX_COLUMNS]; MAX_MATRICES];
        self.d = [[0; MAX_CHANNELS]; MAX_MATRICES];
        // `recorrelated`, `decoded` and `zero_samples` describe the access
        // unit in progress; they stay.
    }

    /// Loads the scaled matrix and delta coefficients after a `matrixing()` block.
    ///
    /// A matrix coefficient of `frac_bits + 2` bits always fits: scaled, it is
    /// at most `2^(19 + cf_shift_code)`. A delta has its own size, and one
    /// that does not fit the 32 bits it is kept in is refused: what is left
    /// of it would move the matrix somewhere else.
    fn update_matrices(&mut self, ss: &SubstreamState, m: Matrixing) -> Result<()> {
        let mmc = ss.max_matrix_chan;
        match ss.sync_word {
            SYNC_A | SYNC_B => {
                let extra = if ss.sync_word == SYNC_A { 2 } else { 0 };
                for pmi in 0..ss.primitive_matrices {
                    let shift = MATRIX_FRAC - u32::from(ss.frac_bits[pmi]);
                    for ch in 0..=mmc + extra {
                        self.m[pmi][ch] = ss.matrix_coeff[pmi][ch] << shift;
                    }
                }
            }
            _ => {
                if m.new_matrix {
                    for pmi in 0..ss.primitive_matrices {
                        let shift = MATRIX_FRAC as i32 + i32::from(ss.cf_shift_code[pmi])
                            - i32::from(ss.frac_bits[pmi]);
                        for ch in 0..=mmc {
                            self.m[pmi][ch] = shift_left(ss.matrix_coeff[pmi][ch], shift);
                        }
                    }
                }
                if m.interpolation_used {
                    if m.new_delta {
                        for pmi in 0..ss.primitive_matrices {
                            let shift = MATRIX_FRAC as i32 + i32::from(ss.cf_shift_code[pmi])
                                - i32::from(ss.frac_bits[pmi])
                                - i32::from(ss.delta_precision[pmi]);
                            for ch in 0..=mmc {
                                let delta = i64::from(ss.delta_cf[pmi][ch]) << shift;
                                self.d[pmi][ch] = i32::try_from(delta).map_err(|_| {
                                    Error::malformed(format!(
                                        "matrix {pmi} channel {ch}: delta {} out of range",
                                        ss.delta_cf[pmi][ch]
                                    ))
                                })?;
                            }
                        }
                    }
                } else {
                    self.d = [[0; MAX_CHANNELS]; MAX_MATRICES];
                }
            }
        }
        Ok(())
    }

    /// Recorrelates channel `ch` for samples `n0..n1` of `buf`.
    #[allow(
        clippy::needless_range_loop,
        reason = "filter taps and histories share one index"
    )]
    fn recorrelate(
        &mut self,
        ss: &SubstreamState,
        ch: usize,
        n0: usize,
        n1: usize,
        buf: &SampleBuffer,
    ) -> Result<()> {
        let fir = &ss.fir[ch];
        let iir = &ss.iir[ch];
        let fir_order = usize::from(fir.order);
        let iir_order = usize::from(iir.order);
        let shift = if fir_order != 0 {
            fir.coeff_q
        } else {
            iir.coeff_q
        };
        let mask = !((1i64 << ss.quant_step_size[ch]) - 1);
        let limit: i64 = if self.sync_word == SYNC_C {
            1 << 31
        } else {
            1 << 23
        };
        let fir_hist = &mut self.fir_hist[ch];
        let iir_hist = &mut self.iir_hist[ch];
        for n in n0..n1 {
            let residual = i64::from(buf.samples[n][ch]);
            let mut acc = 0i64;
            for k in 0..fir_order {
                acc += i64::from(fir.coeff[k]) * i64::from(fir_hist[k]);
            }
            for k in 0..iir_order {
                acc += i64::from(iir.coeff[k]) * i64::from(iir_hist[k]);
            }
            let pred = acc >> shift;
            let out = residual + (pred & mask);
            let iir_in = out - pred;
            if out < -limit || out >= limit {
                return Err(Error::malformed(format!(
                    "channel {ch} sample {n}: recorrelated value {out} out of range"
                )));
            }
            if iir_in < -limit || iir_in >= limit {
                return Err(Error::malformed(format!(
                    "channel {ch} sample {n}: IIR input {iir_in} out of range"
                )));
            }
            fir_hist.copy_within(0..FILTER_ORDER - 1, 1);
            fir_hist[0] = out as i32;
            iir_hist.copy_within(0..FILTER_ORDER - 1, 1);
            iir_hist[0] = iir_in as i32;
            self.recorrelated[n][ch] = out as i32;
        }
        Ok(())
    }

    /// Recorrelates every channel of the substream, `min_chan..=max_chan`,
    /// for samples `n0..n1`, and comes to what [`Self::recorrelate`] run
    /// channel by channel comes to: the same samples, histories and error.
    ///
    /// The channels go side by side, every channel of a sample before the
    /// next sample. A channel reads its own histories and writes its own
    /// column, so the order between channels changes no value; what it
    /// changes is speed. Each sample of a channel waits on the one before
    /// it, and a channel at a time is a chain the processor runs link by
    /// link; channels side by side are chains it runs at once (round 10,
    /// a tenth of the time of a 16-channel decode).
    ///
    /// A value out of range is the one place where the order shows: channel
    /// by channel, the channels before the one it falls in are done for the
    /// whole block, that one up to the sample before it, and those after it
    /// are not touched. So on such a value the histories and the block's
    /// rows are put back as they were and the block is recorrelated again
    /// channel by channel, which stops where it stops and says what it says.
    fn recorrelate_block(
        &mut self,
        ss: &SubstreamState,
        n0: usize,
        n1: usize,
        buf: &SampleBuffer,
    ) -> Result<()> {
        let (lo, hi) = (ss.min_chan, ss.max_chan);
        if lo > hi {
            return Ok(());
        }
        let fir_before = self.fir_hist;
        let iir_before = self.iir_hist;
        let Some(last) = self.recorrelate_side_by_side(ss, n0, n1, buf) else {
            return Ok(());
        };
        self.fir_hist = fir_before;
        self.iir_hist = iir_before;
        self.recorrelated[n0..=last].copy_from_slice(&self.rows_before[n0..=last]);
        for ch in lo..=hi {
            self.recorrelate(ss, ch, n0, n1, buf)?;
        }
        Ok(())
    }

    /// The channels of [`Self::recorrelate_block`] side by side, each by
    /// the arithmetic of [`Self::recorrelate`]. Each row is kept in
    /// `rows_before` before it is written (copies the processor makes while
    /// it waits on the chains). Stops at the first value out of range and
    /// returns its sample, the last row it may have written, leaving what it
    /// had written; `None` when the block is done.
    fn recorrelate_side_by_side(
        &mut self,
        ss: &SubstreamState,
        n0: usize,
        n1: usize,
        buf: &SampleBuffer,
    ) -> Option<usize> {
        let (lo, hi) = (ss.min_chan, ss.max_chan);
        let limit: i64 = if self.sync_word == SYNC_C {
            1 << 31
        } else {
            1 << 23
        };
        let mut shift = [0u8; MAX_CHANNELS];
        let mut mask = [0i64; MAX_CHANNELS];
        for ch in lo..=hi {
            shift[ch] = if ss.fir[ch].order != 0 {
                ss.fir[ch].coeff_q
            } else {
                ss.iir[ch].coeff_q
            };
            mask[ch] = !((1i64 << ss.quant_step_size[ch]) - 1);
        }
        for n in n0..n1 {
            self.rows_before[n] = self.recorrelated[n];
            for ch in lo..=hi {
                let fir = &ss.fir[ch];
                let iir = &ss.iir[ch];
                let fir_hist = &mut self.fir_hist[ch];
                let iir_hist = &mut self.iir_hist[ch];
                let residual = i64::from(buf.samples[n][ch]);
                let mut acc = 0i64;
                // the taps a filter has and no more: a loop of a fixed
                // eight goes to vector code that multiplies 64-bit values
                // slower than these do one at a time
                for (&c, &h) in fir.coeff[..usize::from(fir.order)]
                    .iter()
                    .zip(fir_hist.iter())
                {
                    acc += i64::from(c) * i64::from(h);
                }
                for (&c, &h) in iir.coeff[..usize::from(iir.order)]
                    .iter()
                    .zip(iir_hist.iter())
                {
                    acc += i64::from(c) * i64::from(h);
                }
                let pred = acc >> shift[ch];
                let out = residual + (pred & mask[ch]);
                let iir_in = out - pred;
                if out < -limit || out >= limit || iir_in < -limit || iir_in >= limit {
                    return Some(n);
                }
                *fir_hist = shifted_in(fir_hist, out as i32);
                *iir_hist = shifted_in(iir_hist, iir_in as i32);
                self.recorrelated[n][ch] = out as i32;
            }
        }
        None
    }
}

/// A history with `value` as its most recent entry and the oldest one gone:
/// what `copy_within(0..FILTER_ORDER - 1, 1)` and a write of entry 0 make
/// of it, built whole so that it stays in registers.
#[inline(always)]
fn shifted_in(hist: &[i32; FILTER_ORDER], value: i32) -> [i32; FILTER_ORDER] {
    core::array::from_fn(|k| if k == 0 { value } else { hist[k - 1] })
}

/// What the samples of a channel come to over some rows: the largest and the
/// smallest, or nought, and all of them folded by exclusive or.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Extent {
    most: i32,
    least: i32,
    folded: i32,
}

/// The [`Extent`] of each of the first `w` channels of `rows`; the others are
/// not to be read.
///
/// Every sample of a stream comes here, once: `f32` is what every x86-64 has
/// a largest and a smallest of for several at a time. It holds a sample of 24
/// bits as it is; where one is wider the rows are gone over again.
fn extents(rows: &[[i32; REMATRIX_COLUMNS]], w: usize) -> [Extent; MAX_CHANNELS] {
    fn of<const N: usize>(rows: &[[i32; REMATRIX_COLUMNS]], w: usize) -> [Extent; MAX_CHANNELS] {
        let (mut most, mut least, mut folded) = ([0f32; N], [0f32; N], [0i32; N]);
        for row in rows {
            for c in 0..N {
                folded[c] ^= row[c];
                let v = row[c] as f32;
                most[c] = if v > most[c] { v } else { most[c] };
                least[c] = if v < least[c] { v } else { least[c] };
            }
        }
        core::array::from_fn(|c| {
            if c >= w.min(N) {
                return Extent {
                    most: 0,
                    least: 0,
                    folded: 0,
                };
            }
            let folded = folded[c];
            let (most, least) = if most[c].max(-least[c]) < EXACT {
                (most[c] as i32, least[c] as i32)
            } else {
                rows.iter().fold((0, 0), |(most, least), row| {
                    (row[c].max(most), row[c].min(least))
                })
            };
            Extent {
                most,
                least,
                folded,
            }
        })
    }
    /// Every whole number under it is one an `f32` holds.
    const EXACT: f32 = (1 << 24) as f32;
    match w {
        0..=2 => of::<2>(rows, w),
        3..=6 => of::<6>(rows, w),
        7..=8 => of::<8>(rows, w),
        9..=12 => of::<12>(rows, w),
        _ => of::<16>(rows, w),
    }
}

/// Writes channel `chi` of `rows` to column `ch` of `out`, shifted.
fn remap(
    rows: &[[i32; REMATRIX_COLUMNS]],
    out: &mut [[i32; MAX_CHANNELS]],
    (chi, ch): (usize, usize),
    shift: i32,
) {
    let rows = rows.iter().zip(out);
    if shift == 0 {
        rows.for_each(|(row, out)| out[ch] = row[chi]);
    } else {
        rows.for_each(|(row, out)| out[ch] = shift_left(row[chi], shift));
    }
}

/// The bits `v` needs, the lowest ones of the result: it is folded to `2v`,
/// or `-2v - 1` below nought, and fits a two's complement number of `n` bits,
/// the sign one of them, exactly where nothing is left of the fold above bit
/// `n`; with `n = 0` nought alone does. This is what `max_bits` counts
/// (`docs/truehd.md`, *Restart header*).
const fn needs(v: i32) -> u32 {
    ((v << 1) ^ (v >> 31)) as u32
}

/// Writes channel `chi` of `rows` to column `ch` of `out`, where its shift,
/// which is above nought, takes a sample past 32 bits: it is the nearest
/// value there is, as every writer makes of one past 24, and not the low bits
/// left of it, which may be any value.
#[cold]
fn hold_to_32_bits(
    rows: &[[i32; REMATRIX_COLUMNS]],
    out: &mut [[i32; MAX_CHANNELS]],
    (chi, ch): (usize, usize),
    shift: i32,
) {
    for (row, out) in rows.iter().zip(out) {
        out[ch] = held(row[chi], shift);
    }
}

/// `v` shifted by `shift`, which is above nought, or the nearest value.
fn held(v: i32, shift: i32) -> i32 {
    let wide = i64::from(v) << shift;
    wide.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32
}

/// Shifts left by a possibly negative amount (a negative amount shifts right).
#[inline]
fn shift_left(value: i32, shift: i32) -> i32 {
    if shift >= 0 {
        value << shift
    } else {
        value >> -shift
    }
}

/// Folds a 32-bit lossless check word to the eight bits carried by the restart header.
#[inline]
#[must_use]
pub fn fold_lossless(word: u32) -> u8 {
    let x = word ^ (word >> 16);
    (x ^ (x >> 8)) as u8
}

/// Which of the first `matrices` matrices move: which have, among the deltas
/// the matrix stage reads, those of channels `0..=max_matrix_chan`, one that
/// is not zero. A delta beyond those channels, or of a matrix beyond the
/// ones in use, is read by nothing and moves nothing.
#[inline(always)]
fn moving_matrices(
    d: &[[i32; MAX_CHANNELS]; MAX_MATRICES],
    matrices: usize,
    max_matrix_chan: usize,
) -> [bool; MAX_MATRICES] {
    let mut moving = [false; MAX_MATRICES];
    for (moves, deltas) in moving.iter_mut().zip(d).take(matrices) {
        // An OR over all of them rather than a search that stops at the
        // first: no branch per delta, and the compiler takes them four at a
        // time.
        *moves = deltas[..=max_matrix_chan]
            .iter()
            .fold(0, |any, &delta| any | delta)
            != 0;
    }
    moving
}

/// Final value of a matrix output: 18 fractional bits removed, the bits under
/// the quantiser step cleared, the bypassed LSBs added.
///
/// When a matrix sends one or more bypassed bits, `uncut` preserves the sum
/// even if the bits sent for this sample are zero. This follows the Dolby
/// Reference Player for all three restart sync words.
#[inline]
fn matrix_output(acc: i64, qss: u32, bypassed_lsb: i32, uncut: bool) -> i32 {
    let sum = (acc >> MATRIX_FRAC) as i32;
    let sum = if uncut {
        sum
    } else {
        sum & !((1i32 << qss) - 1)
    };
    sum.wrapping_add(bypassed_lsb)
}

/// The `0x31EC` output, also counting where masking before the bypassed
/// value is added would change the result.
#[inline]
fn object_matrix_output(
    acc: i64,
    qss: u32,
    bypassed_lsb: i32,
    uncut: bool,
    differences: &mut u64,
) -> i32 {
    let sum = (acc >> MATRIX_FRAC) as i32;
    let low_bits = (1i32 << qss) - 1;
    let output = if uncut {
        // Both readings add the same value, including when it is zero.
        *differences += u64::from(sum & low_bits != 0);
        sum
    } else {
        sum & !low_bits
    };
    output.wrapping_add(bypassed_lsb)
}

/// What one presentation came to in the access unit being decoded.
#[derive(Debug, Clone, Copy)]
enum Outcome {
    /// Nothing yet.
    Pending,
    /// Samples, or silence standing in for damage with the fault that caused
    /// it (an index into the unit's [`Faults`]).
    Out(UnitOut, Option<usize>),
    /// The unit could not be read for this presentation: the fault, not yet
    /// concealed.
    Failed(usize),
    /// The configuration in force does not carry the presentation.
    Gone,
    /// A change of its channels stopped the presentation in a pass of
    /// several ([`Lane::stopped`]): the [`Error::ConfigChanged`] that names
    /// it.
    Stopped(usize),
}

/// The faults of the access unit being decoded, each made once and lent to
/// every presentation it reaches.
#[derive(Debug, Default)]
struct Faults(Vec<Option<Error>>);

impl Faults {
    fn push(&mut self, e: Error) -> usize {
        self.0.push(Some(e));
        self.0.len() - 1
    }

    fn get(&self, k: usize) -> Option<&Error> {
        self.0.get(k).and_then(Option::as_ref)
    }

    fn take(&mut self, k: usize) -> Option<Error> {
        self.0.get_mut(k).and_then(Option::take)
    }
}

impl Clone for Faults {
    /// The faults of a unit are lent and taken within its decode; a clone
    /// starts without them.
    fn clone(&self) -> Self {
        Self::default()
    }
}

/// Everything one presentation decodes on its own: the matrices of its top
/// substream over the recorrelated channels of every substream it reads,
/// and what reads the result -- the output, the lossless check, the dither
/// drawn for its matrices, its damage, its counters and its timing.
#[derive(Debug, Clone)]
struct Lane {
    presentation: usize,
    /// The configuration in force does not carry the presentation.
    gone: bool,
    /// What changed of the presentation's channels, in a pass of several
    /// under [`OnConfigChange::Stop`]: from that unit on it is not decoded,
    /// as a decoder of its own stops there, and the others go on (round 8,
    /// K10).
    stopped: Option<&'static str>,
    /// Substream whose matrices produce the output.
    top: usize,
    substream_mask: u8,
    keep_duplicates: bool,
    /// A restart header of `top` has been applied for this presentation.
    top_active: bool,
    /// The register the dither and noise of `top`'s matrices are drawn from.
    dither_seed: u32,
    /// Dither table of sync words B and C (regenerated per access unit).
    dither_table: [i32; 256],
    /// Lossless check word of the current access unit.
    lossless_au: u32,
    /// Lossless check word accumulated since the restart header.
    lossless_accum: u32,
    /// Lossless check word of the previous access unit.
    lossless_prev: u32,
    /// The bits the outputs of the access unit need ([`needs`]): the highest
    /// is the one of all of them, and is all that is read.
    output_bits: u32,
    /// Part of the section since the restart header of `top` was concealed,
    /// so its lossless check word cannot hold.
    spoiled: bool,
    /// Rematrix buffer.
    rematrix: Box<[[i32; REMATRIX_COLUMNS]; MAX_SAMPLES_PER_AU]>,
    /// Output rows.
    output: Box<[[i32; MAX_CHANNELS]; MAX_SAMPLES_PER_AU]>,
    stats: DecodeStats,
    matrix_bypass_outputs: u64,
    unit_index: u64,
    /// The restart header of `top` repeats the output timing of the one
    /// before, and the unit's samples repeat the unit before: duplicate
    /// detection.
    duplicate_timing: bool,
    duplicate_samples: bool,
    /// Input/output timing, branches and duplicates.
    timing: TimingModel,
    /// The current access unit has begun in the timing model and not ended.
    unit_open: bool,
    /// The output timing jump of the restart header of `top` in the current
    /// access unit, if it carries one (see [`Decoder::output_delta`]).
    output_delta: Option<u16>,
    /// Substreams a fault left untrustworthy for this presentation: each is
    /// read again from its next restart header, and the presentation is
    /// silent until every one of its substreams has been.
    damaged: [bool; 4],
    /// A substream of the presentation is damaged in this unit.
    silent: bool,
    /// The first fault of this unit.
    fault: Option<usize>,
    /// The peak of each output over the rows of the access unit rematrixed so
    /// far, and how many they are.
    peaks: [f32; MAX_CHANNELS],
    measured: usize,
    /// The fewest channels a block of the access unit was rematrixed to.
    narrowest: usize,
    /// The most channels `output` was ever written with: columns past those of
    /// a block keep the samples of the blocks before it, which had more.
    widest: usize,
    /// See [`Decoded::lost_before`].
    lost_before: bool,
    /// The substreams [`Decoded::suspect`] is said for, a bit each.
    suspect: u8,
    outcome: Outcome,
}

/// The substream whose matrices make presentation `presentation`, and the
/// substreams it reads, under `config`.
fn top_of(config: &StreamConfig, presentation: usize) -> Result<(usize, u8)> {
    let map = &config.presentations;
    let top = match map.kind(presentation) {
        PresentationKind::Independent | PresentationKind::DownmixOf(_) => presentation,
        PresentationKind::CopyOf(i) => i,
        PresentationKind::Invalid => {
            return Err(Error::malformed(format!(
                "presentation {presentation} is not available"
            )));
        }
    };
    if top >= usize::from(config.substreams) {
        return Err(Error::malformed(format!(
            "presentation {presentation} needs substream {top} but the stream has {}",
            config.substreams
        )));
    }
    Ok((top, map.mask(top)))
}

impl Lane {
    fn new(presentation: usize, config: &StreamConfig, timing: StreamTiming) -> Result<Self> {
        let (top, substream_mask) = top_of(config, presentation)?;
        Ok(Self {
            presentation,
            gone: false,
            stopped: None,
            top,
            substream_mask,
            keep_duplicates: false,
            top_active: false,
            dither_seed: 0,
            dither_table: [0; 256],
            lossless_au: 0,
            lossless_accum: 0,
            lossless_prev: 0,
            output_bits: 0,
            spoiled: false,
            rematrix: Box::new([[0; REMATRIX_COLUMNS]; MAX_SAMPLES_PER_AU]),
            output: Box::new([[0; MAX_CHANNELS]; MAX_SAMPLES_PER_AU]),
            stats: DecodeStats::default(),
            matrix_bypass_outputs: 0,
            unit_index: 0,
            duplicate_timing: false,
            duplicate_samples: false,
            timing: TimingModel::new(timing),
            unit_open: false,
            output_delta: None,
            damaged: [false; 4],
            silent: false,
            fault: None,
            peaks: [0.; MAX_CHANNELS],
            measured: 0,
            narrowest: MAX_CHANNELS,
            widest: 0,
            lost_before: false,
            suspect: 0,
            outcome: Outcome::Pending,
        })
    }

    /// Sets the presentation up again under the configuration a change
    /// brought, or marks it gone when that configuration does not carry it.
    /// Its counters and its record of the timing stay.
    fn follow(&mut self, config: &StreamConfig, timing: StreamTiming) {
        let Ok((top, substream_mask)) = top_of(config, self.presentation) else {
            self.gone = true;
            return;
        };
        self.gone = false;
        self.top = top;
        self.substream_mask = substream_mask;
        self.top_active = false;
        self.dither_seed = 0;
        self.dither_table = [0; 256];
        self.lossless_au = 0;
        self.lossless_accum = 0;
        self.lossless_prev = 0;
        self.output_bits = 0;
        self.spoiled = false;
        self.duplicate_timing = false;
        self.duplicate_samples = false;
        self.timing.begin_again(timing);
        self.unit_open = false;
        self.output_delta = None;
        self.suspect = 0;
        self.damaged = [false; 4];
    }

    /// Decoded in this unit: carried by the configuration in force, and not
    /// stopped by a change of its channels.
    fn live(&self) -> bool {
        !self.gone && self.stopped.is_none()
    }

    /// A change of its channels stops the presentation, in a pass of several
    /// under [`OnConfigChange::Stop`]: from this unit on it comes to the
    /// [`Error::ConfigChanged`] a decoder of its own returns, and nothing of
    /// it is decoded, counted or held to a duplicate.
    fn stop(&mut self, what: &'static str, faults: &mut Faults) {
        self.stopped = Some(what);
        self.outcome = Outcome::Stopped(faults.push(Error::ConfigChanged { what }));
        self.unit_open = false;
        self.duplicate_timing = false;
        self.duplicate_samples = false;
    }

    /// Reads substream `i` in this unit: not stopped, and `i` one of its.
    fn reads(&self, i: usize) -> bool {
        self.live()
            && !matches!(self.outcome, Outcome::Failed(_))
            && i <= self.top
            && (self.substream_mask >> i) & 1 == 1
    }

    /// A restart header of substream `i` that this presentation reads: the
    /// timing of every substream, and for `top` the lossless check of the
    /// section it closes and the state of the matrices' dither.
    fn restart_header(&mut self, i: usize, rh: &RestartHeader) {
        let rt = self.timing.restart_header(i, rh.output_timing);
        if i != self.top {
            return;
        }
        self.output_delta = rt.output_delta;
        if self.top_active {
            if rt.branch.is_some() || self.spoiled {
                // The check word spans the splice, or silence that stood in
                // for damage; the header belongs to the new section. A jump
                // that is not a valid seamless branch is a splice all the
                // same: the stream restarts there, which `timing.invalid_branch`
                // says, and the samples after it are sound; the check word is
                // excused there as at a valid one, not failed a second time
                // (round 8, P3-a, K9).
                self.stats.lossless_checks_skipped += 1;
            } else {
                self.stats.lossless_checks += 1;
                let computed = fold_lossless(self.lossless_accum);
                if computed != rh.lossless_check {
                    self.stats.lossless_mismatches += 1;
                    let unit = self.unit_index;
                    self.stats.note(|| {
                        format!(
                            "access unit {unit}: substream {i}: lossless check {computed:#04X} differs from header {:#04X}",
                            rh.lossless_check
                        )
                    });
                }
            }
            if rt.duplicate_timing {
                self.duplicate_timing = true;
            }
        }
        self.top_active = true;
        self.dither_seed = rh.dither_seed;
        self.dither_table = [0; 256];
        self.lossless_au = 0;
        self.lossless_accum = 0;
        self.output_bits = 0;
        self.spoiled = false;
    }

    /// Whether the outputs of the access unit so far need more than
    /// `max_bits` bits, which is noted. A unit that is silent for the damage
    /// of a substream under `top` has no outputs of its own to hold to it.
    fn exceeds(&mut self, i: usize, max_bits: u8) -> bool {
        let over = !self.silent && self.output_bits >> max_bits != 0;
        if over {
            let unit = self.unit_index;
            self.stats.note(|| {
                format!("access unit {unit}: substream {i}: outputs exceed max_bits {max_bits}")
            });
        }
        over
    }

    /// The end of the access unit in `top`: the `max_bits` check and
    /// duplicate detection.
    fn end_of_top(&mut self, i: usize, max_bits: u8) {
        self.stats.max_bits_violations += u64::from(self.exceeds(i, max_bits));
        if self.duplicate_timing && self.lossless_au == self.lossless_prev {
            self.duplicate_samples = true;
        }
        self.lossless_prev = self.lossless_au;
    }

    /// Rematrixes and remaps samples `n0..n1` of the presentation, `top`
    /// being substream `i`.
    ///
    /// With `pairs`, the matrices of a `0x31EC` substream go over two
    /// samples at once: each matrix of a sample reads what the matrix
    /// before it wrote into that sample's row, a chain that two samples side
    /// by side run at once, and no sample reads another's row. The sums are
    /// of integers, the dither and the delta are those of each sample's own
    /// index, so the result is the one of a sample at a time (round 10).
    /// Without it every sample goes alone, which the tests hold the pairs to.
    ///
    /// The table of dither is drawn at the start of the unit, and again where
    /// the block opens with a restart header (`restarted`), whose seed it is
    /// drawn from.
    #[allow(
        clippy::needless_range_loop,
        reason = "matrix rows, coefficients and bypassed bits share one index"
    )]
    #[allow(clippy::too_many_arguments, reason = "the block and where it stands")]
    fn rematrix_block(
        &mut self,
        sub: &[SubstreamDecoder; 4],
        i: usize,
        state: &ParserState,
        buf: &SampleBuffer,
        n0: usize,
        n1: usize,
        spa: usize,
        restarted: bool,
        pairs: bool,
    ) {
        // Union of the recorrelated channels of every substream in the presentation.
        for j in 0..=i {
            if (self.substream_mask >> j) & 1 == 0 {
                continue;
            }
            let (lo, hi) = (sub[j].min_chan, sub[j].max_chan);
            if lo > hi {
                continue;
            }
            for n in n0..n1 {
                let src = &sub[j].recorrelated[n];
                self.rematrix[n][lo..=hi].copy_from_slice(&src[lo..=hi]);
            }
        }
        let ss = &state.substream[i];
        let sd = &sub[i];
        let mmc = sd.max_matrix_chan;
        let matrices = ss.primitive_matrices;
        let table_len = spa.next_power_of_two();
        let table_mask = table_len - 1;
        if n0 == 0 {
            self.lossless_au = 0;
            self.output_bits = 0;
        }
        if (n0 == 0 || restarted) && sd.sync_word != SYNC_A {
            fill_table_bc(&mut self.dither_seed, &mut self.dither_table[..table_len]);
        }
        let recip = (1i64 << 16) / spa as i64;
        // A `0x31EC` matrix is interpolated over the access unit by a delta
        // for every coefficient, and most of the time it stands still: its
        // deltas are zero then, the sum of the samples by them is zero
        // whatever the samples are, and it is not multiplied out. Over the
        // widest presentations of six object streams 83 to 100 per cent of
        // the matrices applied stand still, and the deltas were half of what
        // the stage multiplied.
        let moving = moving_matrices(&sd.d, matrices, mmc);
        // The presentation's state apart, so that nothing the loop writes is
        // read back through `self`.
        let rematrix = &mut *self.rematrix;
        let output = &mut *self.output;
        let dither_table = &self.dither_table;
        let mut dither_seed = self.dither_seed;
        let mut matrix_bypass_outputs = 0;
        let pairs = pairs && sd.sync_word != SYNC_A && sd.sync_word != SYNC_B;
        // A delta may take all of its 32 bits, and so may a coefficient, which
        // the delta is added to at the end of every unit: the sum of the
        // samples by either may take more than 64. It wraps, and what is added
        // to it does.
        let w = mmc + 1;
        let mut n = n0;
        while pairs && n + 1 < n1 {
            let (head, tail) = rematrix.split_at_mut(n + 1);
            let (row_a, row_b) = (&mut head[n], &mut tail[0]);
            let (lsb_a, lsb_b) = (&buf.bypassed_lsb[n], &buf.bypassed_lsb[n + 1]);
            for pmi in 0..matrices {
                let out_ch = usize::from(ss.matrix_ch[pmi]);
                let m = &sd.m[pmi][..w];
                let (mut acc_a, mut acc_b) = (0i64, 0i64);
                let (mut delta_a, mut delta_b) = (0i64, 0i64);
                if moving[pmi] {
                    let d = &sd.d[pmi][..w];
                    for ch in 0..w {
                        let (a, b) = (i64::from(row_a[ch]), i64::from(row_b[ch]));
                        acc_a = acc_a.wrapping_add(a * i64::from(m[ch]));
                        acc_b = acc_b.wrapping_add(b * i64::from(m[ch]));
                        delta_a = delta_a.wrapping_add(a * i64::from(d[ch]));
                        delta_b = delta_b.wrapping_add(b * i64::from(d[ch]));
                    }
                } else {
                    for ch in 0..w {
                        acc_a = acc_a.wrapping_add(i64::from(row_a[ch]) * i64::from(m[ch]));
                        acc_b = acc_b.wrapping_add(i64::from(row_b[ch]) * i64::from(m[ch]));
                    }
                }
                let scale = ss.dither_scale[pmi];
                if scale != 0 {
                    let at = |n: usize| (matrices - pmi) * (2 * n + 1) + n;
                    let noise = |n| i64::from(dither_table[at(n) & table_mask]) << (11 + scale);
                    acc_a = acc_a.wrapping_add(noise(n));
                    acc_b = acc_b.wrapping_add(noise(n + 1));
                }
                acc_a = acc_a.wrapping_add((delta_a >> MATRIX_FRAC) * n as i64 * (recip << 2));
                acc_b =
                    acc_b.wrapping_add((delta_b >> MATRIX_FRAC) * (n + 1) as i64 * (recip << 2));
                let qss = ss.quant_step_size[out_ch];
                let uncut = ss.lsb_bypass_bit_count[pmi] != 0;
                row_a[out_ch] =
                    object_matrix_output(acc_a, qss, lsb_a[pmi], uncut, &mut matrix_bypass_outputs);
                row_b[out_ch] =
                    object_matrix_output(acc_b, qss, lsb_b[pmi], uncut, &mut matrix_bypass_outputs);
            }
            n += 2;
        }
        for n in n..n1 {
            let row = &mut rematrix[n];
            let lsb = &buf.bypassed_lsb[n];
            match sd.sync_word {
                SYNC_A => {
                    let (a, b) = noise_pair_a(&mut dither_seed, sd.dither_shift);
                    row[mmc + 1] = a;
                    row[mmc + 2] = b;
                    for pmi in 0..matrices {
                        let out_ch = usize::from(ss.matrix_ch[pmi]);
                        let mut acc = 0i64;
                        for ch in 0..=mmc + 2 {
                            acc += i64::from(row[ch]) * i64::from(sd.m[pmi][ch]);
                        }
                        row[out_ch] = matrix_output(
                            acc,
                            ss.quant_step_size[out_ch],
                            lsb[pmi],
                            ss.lsb_bypass_used[pmi],
                        );
                    }
                }
                SYNC_B => {
                    for pmi in 0..matrices {
                        let out_ch = usize::from(ss.matrix_ch[pmi]);
                        let mut acc = 0i64;
                        for ch in 0..=mmc {
                            acc += i64::from(row[ch]) * i64::from(sd.m[pmi][ch]);
                        }
                        let scale = ss.dither_scale[pmi];
                        if scale != 0 {
                            let index = (matrices - pmi) * (2 * n + 1) + n;
                            acc += i64::from(dither_table[index & table_mask]) << (11 + scale);
                        }
                        row[out_ch] = matrix_output(
                            acc,
                            ss.quant_step_size[out_ch],
                            lsb[pmi],
                            ss.lsb_bypass_used[pmi],
                        );
                    }
                }
                _ => {
                    for pmi in 0..matrices {
                        let out_ch = usize::from(ss.matrix_ch[pmi]);
                        let mut acc = 0i64;
                        let mut acc_delta = 0i64;
                        if moving[pmi] {
                            for ch in 0..=mmc {
                                let v = i64::from(row[ch]);
                                acc = acc.wrapping_add(v * i64::from(sd.m[pmi][ch]));
                                acc_delta = acc_delta.wrapping_add(v * i64::from(sd.d[pmi][ch]));
                            }
                        } else {
                            for ch in 0..=mmc {
                                let v = i64::from(row[ch]);
                                acc = acc.wrapping_add(v * i64::from(sd.m[pmi][ch]));
                            }
                        }
                        let scale = ss.dither_scale[pmi];
                        if scale != 0 {
                            let index = (matrices - pmi) * (2 * n + 1) + n;
                            let noise = i64::from(dither_table[index & table_mask]);
                            acc = acc.wrapping_add(noise << (11 + scale));
                        }
                        let moved = (acc_delta >> MATRIX_FRAC) * n as i64 * (recip << 2);
                        acc = acc.wrapping_add(moved);
                        row[out_ch] = object_matrix_output(
                            acc,
                            ss.quant_step_size[out_ch],
                            lsb[pmi],
                            ss.lsb_bypass_bit_count[pmi] != 0,
                            &mut matrix_bypass_outputs,
                        );
                    }
                }
            }
        }
        // The outputs: the shift and the assignment of each channel, and what
        // the check word, `max_bits` and the peaks take of its samples. Shifts
        // go through an exclusive or, and leave the largest the largest.
        let (rows, out) = (&rematrix[n0..n1], &mut output[n0..n1]);
        let extents = extents(rows, w);
        let mut check = 0;
        for (chi, extent) in extents[..w].iter().enumerate() {
            let ch = usize::from(sd.ch_assign[chi]);
            let shift = i32::from(ss.output_shift[chi]);
            let bits = needs(extent.most) | needs(extent.least);
            let (most, least);
            if shift > 0 && bits >> (32 - shift) != 0 {
                hold_to_32_bits(rows, out, (chi, ch), shift);
                (most, least) = (held(extent.most, shift), held(extent.least, shift));
                // more bits than any `max_bits` states
                self.output_bits = u32::MAX;
            } else {
                remap(rows, out, (chi, ch), shift);
                most = shift_left(extent.most, shift);
                least = shift_left(extent.least, shift);
                self.output_bits |= needs(most) | needs(least);
            }
            check ^= (shift_left(extent.folded, shift) as u32 & 0xFF_FFFF) << (chi & 7);
            self.peaks[ch] = self.peaks[ch].max(most as f32).max(-(least as f32));
        }
        self.measured += n1 - n0;
        self.narrowest = self.narrowest.min(w);
        self.widest = self.widest.max(w);
        self.lossless_au ^= check;
        self.lossless_accum ^= check;
        self.dither_seed = dither_seed;
        self.matrix_bypass_outputs += matrix_bypass_outputs;
    }

    /// The peaks of the access unit that came to `out`, where they are those
    /// of every column of its rows: each row was rematrixed in this unit, to
    /// the channels `out` has, and `output` never had more. Else a column has
    /// samples the peaks were not taken of, and there are none to tell.
    fn told(&self, out: &UnitOut) -> Option<&[f32; MAX_CHANNELS]> {
        let whole = !out.concealed && self.measured == out.len;
        let alike = self.narrowest == out.channels && self.widest == out.channels;
        (whole && alike).then_some(&self.peaks)
    }

    /// Marks substream `from` and every substream of the presentation after
    /// it as damaged: they did not read this access unit.
    fn damage_from(&mut self, from: usize) {
        for i in from..4 {
            if (self.substream_mask >> i) & 1 == 1 {
                self.damaged[i] = true;
            }
        }
    }

    /// Writes `len` rows of silence for the current unit and counts them.
    fn silence(&mut self, len: usize, channels: usize) -> UnitOut {
        for row in &mut self.output[..len] {
            row.fill(0);
        }
        self.spoiled = true;
        self.output_delta = None;
        self.stats.units += 1;
        self.stats.samples += len as u64;
        self.stats.concealed_units += 1;
        self.stats.concealed_samples += len as u64;
        self.unit_index += 1;
        UnitOut {
            len,
            channels,
            duplicate: false,
            concealed: true,
        }
    }

    /// One access unit of silence for a unit that could not be read for this
    /// presentation; the clocks move on as if it had been.
    fn conceal_unit(&mut self, unit: &[u8], spa: usize, channels: usize) -> UnitOut {
        if !self.damaged.iter().any(|d| *d) {
            self.damage_from(0);
        }
        if !self.unit_open && unit.len() >= 4 {
            // The extractor framed the unit, so its header is sound: the
            // length and the input timing keep the input clock in step.
            let length_words = u32::from(u16::from_be_bytes([unit[0], unit[1]]) & 0x0FFF);
            let input_timing = u16::from_be_bytes([unit[2], unit[3]]);
            self.timing.begin_unread_unit(input_timing, length_words);
            self.unit_open = true;
        }
        if self.unit_open {
            self.timing.end_unit();
            self.unit_open = false;
        }
        self.silence(spa, channels)
    }
}

/// One block of substream `i`: what the substream carries on, once, and for
/// each presentation in `reading` (a bit per lane) what it makes of it.
#[allow(clippy::too_many_arguments, reason = "the block and where it stands")]
fn on_block(
    sub: &mut [SubstreamDecoder; 4],
    lanes: &mut [Lane],
    reading: u8,
    spa: usize,
    i: usize,
    block: &Block,
    state: &ParserState,
    buf: &SampleBuffer,
) -> Result<()> {
    let ss = &state.substream[i];
    if let Some(rh) = &block.restart {
        for (k, lane) in lanes.iter_mut().enumerate() {
            if (reading >> k) & 1 == 1 {
                // samples of this unit before the header are held to the
                // `max_bits` in force up to it
                let over = lane.top == i && sub[i].decoded > 0 && lane.exceeds(i, sub[i].max_bits);
                lane.restart_header(i, rh);
                if over {
                    lane.output_bits = u32::MAX;
                }
            }
        }
        sub[i].restart(ss, rh.output_timing);
    }
    let sd = &mut sub[i];
    if !sd.active {
        return Err(Error::malformed(format!(
            "substream {i}: block before a restart header"
        )));
    }
    if let Some(header) = &block.header {
        if let Some(m) = header.matrixing {
            sd.update_matrices(ss, m)?;
        }
        for ch in ss.min_chan..=ss.max_chan {
            if let Some(cp) = header.channel[ch]
                && cp.new_iir
                && ss.iir[ch].new_states
            {
                sd.iir_hist[ch] = ss.iir[ch].state;
            }
        }
    }
    let n0 = sd.decoded;
    let n1 = n0 + block.block_size;
    if n1 > buf.len || n1 > MAX_SAMPLES_PER_AU {
        return Err(Error::malformed(format!(
            "substream {i}: block samples {n0}..{n1} beyond the buffer"
        )));
    }
    sd.recorrelate_block(ss, n0, n1, buf)?;
    for (k, lane) in lanes.iter_mut().enumerate() {
        if (reading >> k) & 1 == 1 && lane.top == i {
            let restarted = block.restart.is_some();
            lane.rematrix_block(sub, i, state, buf, n0, n1, spa, restarted, true);
        }
    }
    let sd = &mut sub[i];
    sd.decoded = n1;
    if n1 == spa {
        if sd.sync_word == SYNC_C {
            for pmi in 0..ss.primitive_matrices {
                for ch in 0..=sd.max_matrix_chan {
                    sd.m[pmi][ch] = sd.m[pmi][ch].wrapping_add(sd.d[pmi][ch]);
                }
            }
        }
        let max_bits = sd.max_bits;
        for (k, lane) in lanes.iter_mut().enumerate() {
            if (reading >> k) & 1 == 1 && lane.top == i {
                lane.end_of_top(i, max_bits);
            }
        }
    }
    Ok(())
}

/// The substreams of a stream, each decoded once an access unit, and the
/// presentations made of them: what [`Decoder`] and
/// [`MultiDecoder`](crate::MultiDecoder) both stand on.
#[derive(Debug, Clone)]
pub(crate) struct Engine {
    config: StreamConfig,
    parser: ParserState,
    buffers: [Box<SampleBuffer>; 4],
    sub: [SubstreamDecoder; 4],
    samples_per_au: usize,
    /// One for each presentation asked for, in increasing order.
    lanes: Vec<Lane>,
    on_config_change: OnConfigChange,
    /// A change of one presentation's channels stops that presentation
    /// alone ([`Lane::stopped`]), not the call: what a pass of several
    /// presentations does, each coming to what a decoder of its own would.
    stops_apart: bool,
    /// The change of configuration the last access unit carried.
    change: Option<ConfigChange>,
    /// Access units given.
    given: u64,
    faults: Faults,
    substream_decodes: [u64; 4],
    substream_faults: [u64; 4],
    /// The major sync in force, which says which channels a presentation's
    /// six or eight are.
    sync: MajorSync,
    /// The access unit before this one, and where each of its substream
    /// segments lies in it (none before the first and after a unit that
    /// would not parse): what a duplicate is held to (round 8, K8).
    prev_unit: Vec<u8>,
    prev_segments: Vec<core::ops::Range<usize>>,
    /// The section in hand ([`Decoder::give`]), and the row of it the
    /// samples of the last unit begin at, where that unit was one of it.
    section: Option<Box<Section>>,
    lent: Option<usize>,
    /// The last section done with.
    spent: Option<Box<Section>>,
}

/// Whether the labels of presentation `top` under major sync `old` are not
/// those under `new`: its channels assigned otherwise, whichever major sync
/// field says what they are -- the six, the eight (and the flag that
/// restricts it), the bed and the intermediate spatial format of the
/// sixteen, or a DVD-Audio assignment ([`ChannelLabel::presentation`]).
///
/// [`ChannelLabel::presentation`]: crate::channel::ChannelLabel::presentation
fn assignment_changes(old: &MajorSync, new: &MajorSync, top: usize) -> bool {
    crate::channel::ChannelLabel::presentation(old, top)
        != crate::channel::ChannelLabel::presentation(new, top)
}

impl Engine {
    /// An engine for `presentations` (distinct, increasing, at most four).
    pub(crate) fn new(major_sync: &MajorSync, presentations: &[usize]) -> Result<Self> {
        let config = StreamConfig::from_major_sync(major_sync)?;
        let lanes = presentations
            .iter()
            .map(|&p| Lane::new(p, &config, StreamTiming::new(major_sync, &config)))
            .collect::<Result<Vec<_>>>()?;
        let mut parser = ParserState::new(&config);
        parser.set_channel_meaning(major_sync);
        Ok(Self {
            parser,
            buffers: core::array::from_fn(|_| Box::default()),
            sub: core::array::from_fn(|_| SubstreamDecoder::default()),
            samples_per_au: usize::from(config.samples_per_au),
            config,
            lanes,
            on_config_change: OnConfigChange::default(),
            stops_apart: false,
            change: None,
            given: 0,
            faults: Faults::default(),
            substream_decodes: [0; 4],
            substream_faults: [0; 4],
            sync: major_sync.clone(),
            prev_unit: Vec::new(),
            prev_segments: Vec::new(),
            section: None,
            lent: None,
            spent: None,
        })
    }

    /// What access unit `au` (`unit`, of configuration `config`) changes of
    /// the channels of the presentation of `lane`, under the configuration in
    /// force, read before anything is decoded: the channel count a restart
    /// header opening the segment of its top substream declares against the
    /// count it is decoded with, or which channels a major sync says they
    /// are (round 8, K10). The count is asked first: a change of it changes
    /// the labels too. A segment the presentation will not read -- one
    /// waiting for its restart header that the directory says it does not
    /// carry -- is not asked. A change only the decoding shows, a restart
    /// header in a later block, is met after it ([`Engine::decode_unit`]).
    fn channel_change(
        &self,
        lane: &Lane,
        au: &AccessUnit,
        unit: &[u8],
        config: &StreamConfig,
    ) -> Option<&'static str> {
        if !lane.live() {
            return None;
        }
        let top = lane.top;
        let sd = &self.sub[top];
        let count = sd.active
            && au
                .directory
                .get(top)
                .is_some_and(|e| !(lane.damaged[top] && e.restart_nonexistent))
            && unit
                .get(au.segment_range(top))
                .and_then(|bytes| RestartHeader::peek(bytes, config, top))
                .is_some_and(|rh| usize::from(rh.max_matrix_chan) != sd.max_matrix_chan);
        if count {
            return Some(ConfigChange::CHANNEL_COUNT);
        }
        let ms = au.major_sync.as_ref()?;
        assignment_changes(&self.sync, ms, top).then_some(ConfigChange::CHANNEL_ASSIGNMENT)
    }

    /// A pass of several presentations: a change of one presentation's
    /// channels stops it alone ([`Engine::stops_apart`]).
    pub(crate) fn stop_lanes_apart(&mut self) {
        self.stops_apart = true;
    }

    /// Whether every substream segment of `unit` repeats, byte for byte, the
    /// one of the access unit before it: the unit is that unit again, in
    /// every presentation, whichever is decoded (round 8, K8, P4-b).
    fn repeats_the_unit_before(&self, au: &AccessUnit, unit: &[u8]) -> bool {
        let count = au.directory.len();
        count == self.prev_segments.len()
            && (0..count).all(|i| {
                let now = unit.get(au.segment_range(i));
                let before = self.prev_unit.get(self.prev_segments[i].clone());
                now.is_some() && now == before
            })
    }

    /// Keeps `unit` as the access unit before the next one, up to the end of
    /// its segments: the slice a caller hands over may be longer.
    fn keep_as_the_unit_before(&mut self, au: &AccessUnit, unit: &[u8]) {
        self.prev_unit.clear();
        let end = au.segments_end().min(unit.len());
        self.prev_unit.extend_from_slice(&unit[..end]);
        self.prev_segments.clear();
        self.prev_segments
            .extend((0..au.directory.len()).map(|i| au.segment_range(i)));
    }

    pub(crate) fn on_config_change(&mut self, policy: OnConfigChange) {
        self.on_config_change = policy;
    }

    pub(crate) fn keep_duplicates(&mut self, keep: bool) {
        for lane in &mut self.lanes {
            lane.keep_duplicates = keep;
        }
    }

    pub(crate) fn config_change(&self) -> Option<&ConfigChange> {
        self.change.as_ref()
    }

    pub(crate) fn units(&self) -> u64 {
        self.given
    }

    pub(crate) fn substream_decodes(&self) -> [u64; 4] {
        self.substream_decodes
    }

    pub(crate) fn substream_faults(&self) -> [u64; 4] {
        self.substream_faults
    }

    pub(crate) fn lanes(&self) -> usize {
        self.lanes.len()
    }

    pub(crate) fn presentation_of(&self, lane: usize) -> usize {
        self.lanes[lane].presentation
    }

    pub(crate) fn stats(&self, lane: usize) -> &DecodeStats {
        &self.lanes[lane].stats
    }

    pub(crate) fn timing(&self, lane: usize) -> &TimingModel {
        &self.lanes[lane].timing
    }

    /// Whether access units are missing before `unit`, the next, for all
    /// its header says ([`TimingModel::would_be_late`]).
    pub(crate) fn would_be_late(&self, unit: &[u8]) -> bool {
        let Some(&[_, _, a, b]) = unit.first_chunk() else {
            return false;
        };
        let at = u16::from_be_bytes([a, b]);
        let mut lanes = self.lanes.iter().filter(|lane| lane.live());
        lanes.any(|lane| lane.timing.would_be_late(at))
    }

    fn channels(&self, lane: usize) -> usize {
        self.sub[self.lanes[lane].top].max_matrix_chan + 1
    }

    /// Substreams the presentations read in a unit under the configuration
    /// in force, as a mask.
    fn needed(&self) -> u8 {
        let mut needed = 0;
        for lane in &self.lanes {
            if lane.live() {
                needed |= lane.substream_mask & ((2u8 << lane.top) - 1);
            }
        }
        needed & ((1u8 << self.config.substreams.min(4)) - 1)
    }

    /// The configuration changed at a major sync and the decoder follows:
    /// the substreams start again under the new one, and each presentation
    /// is set up again or is gone.
    fn follow(&mut self, ms: &MajorSync, config: StreamConfig, what: &'static str, unit: u64) {
        let old = core::mem::replace(&mut self.config, config);
        self.parser = ParserState::new(&self.config);
        // Nothing of a substream is read under the new configuration before
        // its first restart header -- the new parser state refuses a block
        // before one -- and a restart header sets everything a substream
        // carries but the samples of the unit in progress
        // (`SubstreamDecoder::restart`, and the test
        // `a_restart_header_sets_everything_a_substream_carries`). Those
        // samples are what this line is for: a substream under the top one
        // that delivers fewer samples than the unit, or none, leaves the
        // matrices above reading rows it did not write, and they are to be
        // the new configuration's silence, never the old one's samples.
        self.sub = core::array::from_fn(|_| SubstreamDecoder::default());
        self.samples_per_au = usize::from(self.config.samples_per_au);
        for lane in &mut self.lanes {
            lane.follow(&self.config, StreamTiming::new(ms, &self.config));
        }
        self.change = Some(ConfigChange {
            unit,
            what,
            old,
            new: self.config.clone(),
        });
    }

    /// Decodes one access unit for every presentation, leaving what each
    /// came to in its lane. A fault comes back in the lanes it reaches, as
    /// [`Outcome::Failed`] when the unit could not be read for the
    /// presentation and beside silence otherwise. The error is a change of
    /// configuration under [`OnConfigChange::Stop`].
    ///
    /// A segment that parses but fails its parity, CRC, end-pointer or
    /// sample-count check is a fault with `conceal`: its samples are not to
    /// be trusted, nor the substream's state after it. Without, it is
    /// counted and decoded as it stands, as it always was.
    #[allow(
        clippy::too_many_lines,
        reason = "one access unit, in the order the single decoder always read it"
    )]
    pub(crate) fn decode_unit(&mut self, unit: &[u8], conceal: bool) -> Result<()> {
        self.change = None;
        self.faults.0.clear();
        let index = self.given;
        self.given += 1;
        for lane in &mut self.lanes {
            lane.output_delta = None;
            lane.lost_before = false;
            lane.peaks = [0.; MAX_CHANNELS];
            lane.measured = 0;
            lane.narrowest = MAX_CHANNELS;
            lane.silent = false;
            lane.fault = None;
            lane.outcome = match lane.stopped {
                Some(what) => Outcome::Stopped(self.faults.push(Error::ConfigChanged { what })),
                None => Outcome::Pending,
            };
        }
        let mut ahead = self.read_ahead(unit);
        let parsed = match ahead.as_mut().and_then(|read| read.parsed.take()) {
            Some(parsed) => Ok(parsed),
            None => AccessUnit::parse(unit, Some(&self.config)),
        };
        let (au, config) = match parsed {
            Ok(parsed) => parsed,
            Err(e) => {
                self.prev_segments.clear();
                let needed = self.needed();
                for (s, faults) in self.substream_faults.iter_mut().enumerate() {
                    *faults += u64::from((needed >> s) & 1);
                }
                let k = self.faults.push(e);
                for lane in &mut self.lanes {
                    if lane.stopped.is_some() {
                        continue;
                    }
                    lane.outcome = if lane.gone {
                        Outcome::Gone
                    } else {
                        lane.damage_from(0);
                        Outcome::Failed(k)
                    };
                }
                return Ok(());
            }
        };
        let incompatible = au
            .major_sync
            .as_ref()
            .and_then(|_| self.config.incompatible_with(&config));
        // a change of the channels of each presentation under the
        // configuration in force, which one that changes the configuration
        // makes moot; and whether a major sync assigns them otherwise
        let mut changes = [None; MAX_PRESENTATIONS];
        let mut assigned = [false; MAX_PRESENTATIONS];
        if incompatible.is_none() {
            for (k, lane) in self.lanes.iter().enumerate() {
                changes[k] = self.channel_change(lane, &au, unit, &config);
                assigned[k] = match changes[k] {
                    Some(ConfigChange::CHANNEL_COUNT) => au
                        .major_sync
                        .as_ref()
                        .is_some_and(|ms| assignment_changes(&self.sync, ms, lane.top)),
                    other => other.is_some(),
                };
            }
        }
        let stop = self.on_config_change == OnConfigChange::Stop;
        if stop && let Some(what) = incompatible {
            return Err(Error::ConfigChanged { what });
        }
        if stop && let Some(what) = changes.iter().flatten().next().copied() {
            if !self.stops_apart {
                return Err(Error::ConfigChanged { what });
            }
            for (k, lane) in self.lanes.iter_mut().enumerate() {
                if let Some(what) = changes[k] {
                    lane.stop(what, &mut self.faults);
                }
            }
        }
        // the configuration a change of channels that is followed was
        // decoded with before it (a major sync may move what it does not
        // compare)
        let mut old = (!stop && incompatible.is_none() && au.major_sync.is_some())
            .then(|| self.config.clone());
        if let Some(ms) = &au.major_sync {
            if let Some(what) = incompatible {
                self.follow(ms, config, what, index);
            } else {
                self.parser.update(&config);
                for lane in &mut self.lanes {
                    if !lane.gone {
                        lane.timing.update_config(StreamTiming::new(ms, &config));
                    }
                }
                self.config = config;
            }
            self.parser.set_channel_meaning(ms);
            self.sync = ms.clone();
        }
        // what each presentation is decoded with before the unit, to be held
        // to what it is decoded with after it
        let mut before = [None; MAX_PRESENTATIONS];
        for (k, lane) in self.lanes.iter().enumerate() {
            if lane.live() && self.sub[lane.top].active {
                before[k] = Some(self.channels(k));
            }
        }
        // and what each has counted before it, put back where a change the
        // decoding meets refuses the unit
        let mut counted_before: [Option<(DecodeStats, bool)>; MAX_PRESENTATIONS] =
            Default::default();
        if stop {
            for (k, lane) in self.lanes.iter().enumerate() {
                counted_before[k] = Some(lane.stats.before_unit());
            }
        }
        let restarts = au.directory.iter().any(|e| !e.restart_nonexistent);
        for lane in &mut self.lanes {
            if lane.stopped.is_some() {
                continue;
            }
            if lane.gone {
                lane.outcome = Outcome::Gone;
                continue;
            }
            if let Some(extra) = &au.extra
                && ahead.as_ref().is_none_or(|read| !read.extra_sound)
            {
                lane.stats.take_extra(lane.unit_index, extra);
            }
            lane.duplicate_timing = false;
            lane.duplicate_samples = false;
            lane.matrix_bypass_outputs = 0;
            if lane
                .timing
                .begin_unit(au.header.input_timing, u32::from(au.header.length_words))
            {
                lane.stats.input_jumps += 1;
            }
            lane.lost_before = !restarts && lane.timing.late_arrival().is_some();
            if lane.lost_before {
                lane.suspect = lane.substream_mask;
            }
            for (i, entry) in au.directory.iter().enumerate() {
                if !entry.restart_nonexistent {
                    lane.suspect &= !(1 << i);
                }
            }
            lane.unit_open = true;
        }
        let needed = self.needed();
        let spa = self.samples_per_au;
        // a unit of a section has its segments read, and none is left to
        let taken = ahead.is_some_and(|read| self.take_read(&read));
        for i in if taken { 4..4 } else { 0..4 } {
            let mut reading = 0u8;
            for (k, lane) in self.lanes.iter_mut().enumerate() {
                if !lane.reads(i) {
                    continue;
                }
                self.sub[i].decoded = 0;
                self.sub[i].zero_samples = 0;
                let Some(entry) = au.directory.get(i) else {
                    lane.damage_from(i);
                    lane.outcome = Outcome::Failed(self.faults.push(Error::malformed(format!(
                        "access unit without a directory entry for substream {i}"
                    ))));
                    continue;
                };
                if unit.get(au.segment_range(i)).is_none() {
                    lane.damage_from(i);
                    lane.outcome = Outcome::Failed(self.faults.push(Error::malformed(format!(
                        "substream {i} range outside the access unit"
                    ))));
                    continue;
                }
                if lane.damaged[i] {
                    if entry.restart_nonexistent {
                        // still waiting for the restart header that makes it sound
                        lane.silent = true;
                        continue;
                    }
                    lane.damaged[i] = false;
                }
                if !self.parser.substream[i].restart_seen && entry.restart_nonexistent {
                    lane.damaged[i] = true;
                    lane.silent = true;
                    if lane.fault.is_none() {
                        lane.fault = Some(self.faults.push(Error::malformed(format!(
                            "substream {i}: no restart header seen yet"
                        ))));
                    }
                    continue;
                }
                reading |= 1 << k;
            }
            let mut decoded = false;
            if reading != 0 {
                let entry = &au.directory[i];
                let bytes = &unit[au.segment_range(i)];
                let sub = &mut self.sub;
                let lanes = &mut self.lanes;
                let parsed = Segment::parse_with(
                    bytes,
                    &mut self.parser,
                    i,
                    entry.crc_present,
                    &mut self.buffers[i],
                    |block, state, buf| on_block(sub, lanes, reading, spa, i, block, state, buf),
                );
                match parsed {
                    Err(e) => {
                        // this substream is unsound until its next restart
                        // header; the others read on, each from its own segment
                        let k = self.faults.push(e);
                        for (j, lane) in self.lanes.iter_mut().enumerate() {
                            if (reading >> j) & 1 == 1 {
                                lane.damaged[i] = true;
                                lane.silent = true;
                                lane.fault.get_or_insert(k);
                            }
                        }
                    }
                    Ok(seg) => {
                        if let Some(t) = seg.terminator
                            && t.zero_samples_indicated
                        {
                            self.sub[i].zero_samples = usize::from(t.zero_samples);
                        }
                        let sound =
                            seg.parity_ok && seg.crc_ok && seg.end_ok && seg.sample_count_ok;
                        decoded = sound || !conceal;
                        if !sound {
                            let mut failed = None;
                            for (j, lane) in self.lanes.iter_mut().enumerate() {
                                if (reading >> j) & 1 == 0 {
                                    continue;
                                }
                                lane.stats.segment_problems += 1;
                                let unit_index = lane.unit_index;
                                lane.stats.note(|| {
                                    format!(
                                        "access unit {unit_index}: substream {i}: segment integrity problem"
                                    )
                                });
                                if conceal {
                                    lane.damaged[i] = true;
                                    lane.silent = true;
                                    if lane.fault.is_none() {
                                        let k = *failed.get_or_insert_with(|| {
                                            let names = [
                                                (!seg.parity_ok, "parity"),
                                                (!seg.crc_ok, "CRC"),
                                                (!seg.end_ok, "end pointer"),
                                                (!seg.sample_count_ok, "sample count"),
                                            ]
                                            .iter()
                                            .filter(|(f, _)| *f)
                                            .map(|(_, n)| *n)
                                            .collect::<Vec<_>>()
                                            .join(", ");
                                            self.faults.push(Error::malformed(format!(
                                                "substream {i}: the segment fails its {names} check"
                                            )))
                                        });
                                        lane.fault = Some(k);
                                    }
                                }
                            }
                        }
                    }
                }
            }
            if (needed >> i) & 1 == 1 {
                if decoded {
                    self.substream_decodes[i] += 1;
                } else {
                    self.substream_faults[i] += 1;
                }
            }
        }
        // A change of a presentation's channels is held to what the unit's
        // decoding did, which the look before it cannot always see: a
        // restart header after the first block, or one whose block fails.
        // Stopping, the new count is never lent under the old one, and the
        // unit refused is not counted; followed, what is named is what came
        // of the unit, its count or, as many channels, their assignment. An
        // assignment is the major sync's, already in force: it is named
        // whatever became of the unit's decoding, also where nothing of the
        // presentation had been decoded before it (round 8, K10).
        let mut followed = None;
        for k in 0..self.lanes.len() {
            if !self.lanes[k].live() {
                continue;
            }
            let counted = before[k].is_some_and(|was| {
                matches!(self.lanes[k].outcome, Outcome::Pending) && self.channels(k) != was
            });
            if stop && counted {
                if !self.stops_apart {
                    for (lane, counted) in self.lanes.iter_mut().zip(&mut counted_before) {
                        if let Some(counted) = counted.take() {
                            lane.stats.put_back(counted);
                        }
                    }
                    self.close_units();
                    return Err(Error::ConfigChanged {
                        what: ConfigChange::CHANNEL_COUNT,
                    });
                }
                if let Some(counted) = counted_before[k].take() {
                    self.lanes[k].stats.put_back(counted);
                }
                self.lanes[k].stop(ConfigChange::CHANNEL_COUNT, &mut self.faults);
            } else if counted {
                followed = Some(ConfigChange::CHANNEL_COUNT);
            } else if assigned[k] && followed.is_none() {
                followed = Some(ConfigChange::CHANNEL_ASSIGNMENT);
            }
        }
        if let Some(what) = followed
            && !stop
            && self.change.is_none()
        {
            // followed: the restart headers of the unit set the substreams
            // up for the channels they declare, and nothing else starts again
            self.change = Some(ConfigChange {
                unit: index,
                what,
                old: old.take().unwrap_or_else(|| self.config.clone()),
                new: self.config.clone(),
            });
        }
        // A duplicate is one decision for the access unit (round 8, K8,
        // P4-b): a presentation drops the unit where its timing and its own
        // samples repeat the unit before, as it always did, and where every
        // substream segment repeats that unit's too, so that a presentation
        // that does not read the substreams above it drops what the widest
        // one drops and keeps what it keeps. Asked only where a presentation
        // has a candidate, which is rare.
        let repeats = self
            .lanes
            .iter()
            .any(|lane| lane.duplicate_timing && lane.duplicate_samples)
            && self.repeats_the_unit_before(&au, unit);
        self.keep_as_the_unit_before(&au, unit);
        for k in 0..self.lanes.len() {
            let channels = self.channels(k);
            let lane = &mut self.lanes[k];
            if !matches!(lane.outcome, Outcome::Pending) {
                continue;
            }
            lane.timing.end_unit();
            lane.unit_open = false;
            lane.stats.valid_branches = lane.timing.valid_branches() as u64;
            lane.stats.invalid_branches = lane.timing.invalid_branches() as u64;
            if lane.silent {
                // A substream of the presentation is damaged: what the others
                // decoded cannot be rematrixed without it.
                let delta = lane.output_delta;
                let out = lane.silence(spa, channels);
                lane.output_delta = delta;
                lane.outcome = Outcome::Out(out, lane.fault);
                continue;
            }
            let len = spa.saturating_sub(self.sub[lane.top].zero_samples);
            let duplicate =
                lane.duplicate_timing && lane.duplicate_samples && repeats && !lane.keep_duplicates;
            if lane.matrix_bypass_outputs != 0 {
                let differences = &mut lane.stats.matrix_bypass_differences[lane.top];
                if differences.outputs == 0 {
                    differences.first_au = index;
                }
                differences.outputs += lane.matrix_bypass_outputs;
            }
            lane.stats.units += 1;
            if duplicate {
                lane.stats.duplicates += 1;
            } else {
                lane.stats.samples += len as u64;
            }
            lane.unit_index += 1;
            lane.outcome = Outcome::Out(
                UnitOut {
                    len,
                    channels,
                    duplicate,
                    concealed: false,
                },
                None,
            );
        }
        Ok(())
    }

    /// Stands silence in for every presentation the unit could not be read
    /// for, with the fault beside it.
    pub(crate) fn conceal_failed(&mut self, unit: &[u8]) {
        let spa = self.samples_per_au;
        for k in 0..self.lanes.len() {
            if let Outcome::Failed(fault) = self.lanes[k].outcome {
                let channels = self.channels(k);
                let out = self.lanes[k].conceal_unit(unit, spa, channels);
                self.lanes[k].outcome = Outcome::Out(out, Some(fault));
            }
        }
    }

    /// A change of configuration stopped the decode: no unit is open.
    pub(crate) fn close_units(&mut self) {
        for lane in &mut self.lanes {
            lane.unit_open = false;
        }
    }

    /// Decodes one access unit and conceals what could not be read, for
    /// every presentation.
    pub(crate) fn decode_concealing(&mut self, unit: &[u8]) -> Result<()> {
        match self.decode_unit(unit, true) {
            Ok(()) => {
                self.conceal_failed(unit);
                Ok(())
            }
            Err(e) => {
                self.close_units();
                Err(e)
            }
        }
    }

    fn lend(&self, lane: usize, out: UnitOut) -> Decoded<'_> {
        let lane = &self.lanes[lane];
        Decoded {
            pcm: match (&self.section, self.lent) {
                (Some(section), Some(at)) => &section.rows_from(at)[..out.len],
                _ => &lane.output[..out.len],
            },
            channels: out.channels,
            duplicate: out.duplicate,
            concealed: out.concealed,
            output_delta: lane.output_delta,
            peaks: if self.lent.is_none() {
                lane.told(&out)
            } else {
                None
            },
            branch: lane.timing.unit_branch(),
            lost_before: lane.lost_before,
            suspect: lane.suspect != 0,
        }
    }

    /// What presentation `lane` came to in the last unit. `None` when the
    /// unit left it without an outcome to lend: not decoded, or a fault not
    /// concealed. After [`Engine::decode_concealing`] has returned `Ok` every
    /// presentation has one; the callers make an error of `None` all the same.
    pub(crate) fn lent(&self, lane: usize) -> Option<Lent<'_>> {
        match self.lanes[lane].outcome {
            Outcome::Out(out, fault) => Some(Lent::Samples(
                self.lend(lane, out),
                fault.and_then(|k| self.faults.get(k)),
            )),
            Outcome::Gone => Some(Lent::Gone),
            Outcome::Stopped(k) => self.faults.get(k).map(Lent::Stopped),
            Outcome::Pending | Outcome::Failed(_) => None,
        }
    }

    /// What lane `lane` came to in an access unit decoded without
    /// concealment ([`Engine::decode_unit`] with `conceal` false), as
    /// [`Decoder::decode`] gives it: the samples, or the fault that kept the
    /// presentation from them. `None` for a lane left without an outcome.
    pub(crate) fn strict(&self, lane: usize) -> Option<Strict<'_>> {
        match self.lanes[lane].outcome {
            Outcome::Out(out, None) => Some(Strict::Samples(self.lend(lane, out))),
            Outcome::Out(_, Some(k)) | Outcome::Failed(k) | Outcome::Stopped(k) => {
                self.faults.get(k).map(Strict::Fault)
            }
            Outcome::Gone => Some(Strict::Gone),
            Outcome::Pending => None,
        }
    }
}

/// What one presentation came to in an access unit decoded by
/// [`MultiDecoder::decode`](crate::MultiDecoder::decode), without
/// concealment: what [`Decoder::decode`] gives for it.
#[derive(Debug, Clone, Copy)]
pub enum Strict<'a> {
    /// Its samples.
    Samples(Decoded<'a>),
    /// The fault that kept it from them: the error [`Decoder::decode`]
    /// returns for the unit.
    Fault(&'a Error),
    /// The configuration in force does not carry it.
    Gone,
}

/// What one presentation came to in an access unit, lent out.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Lent<'a> {
    /// Its samples, and the fault that was concealed in them.
    Samples(Decoded<'a>, Option<&'a Error>),
    /// The configuration in force does not carry it.
    Gone,
    /// A change of its channels stopped it: the error a decoder of its own
    /// returned for the unit that carried the change, and returns for every
    /// unit after it.
    Stopped(&'a Error),
}

/// The error for a unit that left a presentation without an outcome, which
/// the decoders never do: said, not panicked on.
pub(crate) fn no_outcome(presentation: usize) -> Error {
    Error::malformed(format!(
        "presentation {presentation}: the access unit left it without an outcome"
    ))
}

/// Decoder for one presentation of a TrueHD stream.
#[derive(Debug, Clone)]
pub struct Decoder {
    engine: Engine,
}

impl Decoder {
    /// Creates a decoder for `presentation` (0..=3) of the stream described by
    /// its first major sync.
    pub fn new(major_sync: &MajorSync, presentation: usize) -> Result<Self> {
        Ok(Self {
            engine: Engine::new(major_sync, &[presentation])?,
        })
    }

    fn lane(&self) -> &Lane {
        &self.engine.lanes[0]
    }

    /// Gives the decoder the units to come already read: the next call is for
    /// the first unit of `section`. What the decoder makes of them, and of
    /// any other unit, is what it makes of them without; a section of
    /// another presentation is put away.
    pub fn give(&mut self, section: Box<Section>) {
        self.engine.give(section);
    }

    /// Whether every unit of the section given last was taken, or none was
    /// given.
    #[must_use]
    pub fn wants_section(&self) -> bool {
        self.engine.wants_section()
    }

    /// The last section done with, whose memory another can take
    /// ([`Section::decode`]).
    pub fn spent(&mut self) -> Option<Box<Section>> {
        self.engine.spent.take()
    }

    /// Keeps access units flagged as duplicates instead of marking them.
    pub fn keep_duplicates(&mut self, keep: bool) {
        self.engine.keep_duplicates(keep);
    }

    /// What to do at a major sync that changes the configuration;
    /// [`OnConfigChange::Stop`] unless set.
    pub fn on_config_change(&mut self, policy: OnConfigChange) {
        self.engine.on_config_change(policy);
    }

    /// The change of configuration the last access unit carried, if it
    /// carried one and the decoder followed it. Valid until the next access
    /// unit is decoded; readable after a unit that came back
    /// [`Error::PresentationGone`] too.
    #[must_use]
    pub fn config_change(&self) -> Option<&ConfigChange> {
        self.engine.config_change()
    }

    /// What access unit `unit` changes of the channels of the presentation
    /// under the configuration in force, if it changes them
    /// ([`ConfigChange::CHANNEL_COUNT`], [`ConfigChange::CHANNEL_ASSIGNMENT`]),
    /// read without decoding it: a restart header opening the segment of
    /// its top substream, and its major sync. A change only the decoding
    /// shows -- a restart header after the first block -- is not seen here;
    /// a decoder that follows names what the unit did change once it is
    /// decoded ([`Decoder::config_change`]). `None` for a unit that changes
    /// the configuration itself, and for one that does not parse (round 8,
    /// K10).
    #[must_use]
    pub fn channel_change(&self, unit: &[u8]) -> Option<&'static str> {
        let engine = &self.engine;
        let (au, config) = AccessUnit::parse(unit, Some(&engine.config)).ok()?;
        if au.major_sync.is_some() && engine.config.incompatible_with(&config).is_some() {
            return None;
        }
        engine.channel_change(self.lane(), &au, unit, &config)
    }

    /// The requested presentation.
    #[must_use]
    pub fn presentation(&self) -> usize {
        self.lane().presentation
    }

    /// The stream configuration in force.
    #[must_use]
    pub fn config(&self) -> &StreamConfig {
        &self.engine.config
    }

    /// The presentation whose substream produces the output (differs from the
    /// requested one only when that is a copy).
    #[must_use]
    pub fn source_presentation(&self) -> usize {
        self.lane().top
    }

    /// Output channels of the presentation (known after the first access unit).
    #[must_use]
    pub fn channels(&self) -> usize {
        self.engine.channels(0)
    }

    /// Counters so far. Units in which a change of configuration had taken
    /// the presentation away are not counted.
    #[must_use]
    pub fn stats(&self) -> &DecodeStats {
        &self.lane().stats
    }

    /// The timing model (jumps, branches) so far.
    #[must_use]
    pub fn timing(&self) -> &TimingModel {
        &self.lane().timing
    }

    /// Whether `unit`, the next access unit, begins to arrive so late that
    /// others are missing before it: if it has no restart header it is
    /// [`Decoded::lost_before`]. Nothing is decoded.
    #[must_use]
    pub fn would_be_late(&self, unit: &[u8]) -> bool {
        self.engine.would_be_late(unit)
    }

    /// Decodes one access unit.
    pub fn decode(&mut self, unit: &[u8]) -> Result<Decoded<'_>> {
        let out = self.strict_unit(unit)?;
        Ok(self.engine.lend(0, out))
    }

    /// Decodes one access unit as [`Decoder::decode`] does, and lends the
    /// change of configuration it carries together with its samples, as
    /// [`Decoder::decode_following`] does for a decode that conceals.
    pub fn decode_strictly_following(&mut self, unit: &[u8]) -> Result<Following<'_>> {
        let out = self.strict_unit(unit)?;
        Ok(Following {
            decoded: self.engine.lend(0, out),
            fault: None,
            change: self.engine.config_change(),
        })
    }

    /// The body of [`Decoder::decode`], before the samples are lent.
    fn strict_unit(&mut self, unit: &[u8]) -> Result<UnitOut> {
        self.engine.decode_unit(unit, false)?;
        match self.engine.lanes[0].outcome {
            Outcome::Out(out, None) => Ok(out),
            Outcome::Out(_, Some(k)) | Outcome::Failed(k) | Outcome::Stopped(k) => {
                Err(self.take(k))
            }
            Outcome::Gone => Err(self.gone()),
            Outcome::Pending => Err(no_outcome(self.lane().presentation)),
        }
    }

    /// Decodes one access unit, or stands silence in for it.
    ///
    /// An access unit [`Decoder::decode`] cannot read becomes one unit of
    /// silence, and the substream that failed is read again from its next
    /// restart header -- with every substream after it, which missed this
    /// unit -- the presentation staying silent until all of them have
    /// restarted. Nothing before the fault and nothing after the restart
    /// changes: a restart header re-initialises everything its substream's
    /// decoding carries. The lossless check word of a section that took
    /// silence is skipped, not failed. Returns the fault that was concealed,
    /// if any; a change of configuration is not concealed but returned
    /// (under [`OnConfigChange::Stop`]), and so is a presentation that a
    /// change followed took away ([`Error::PresentationGone`]).
    pub fn decode_concealing(&mut self, unit: &[u8]) -> Result<(Decoded<'_>, Option<Error>)> {
        let (out, fault) = self.concealing_unit(unit)?;
        Ok((self.engine.lend(0, out), fault))
    }

    /// Decodes one access unit as [`Decoder::decode_concealing`] does, and
    /// lends the change of configuration it carries together with its
    /// samples. With [`OnConfigChange::Continue`] the unit that carries a
    /// change is decoded with the new configuration and `change` names it;
    /// with [`OnConfigChange::Stop`] the change is the error it always was.
    pub fn decode_following(&mut self, unit: &[u8]) -> Result<Following<'_>> {
        let (out, fault) = self.concealing_unit(unit)?;
        Ok(Following {
            decoded: self.engine.lend(0, out),
            fault,
            change: self.engine.config_change(),
        })
    }

    /// The body of [`Decoder::decode_concealing`], before the samples are lent.
    fn concealing_unit(&mut self, unit: &[u8]) -> Result<(UnitOut, Option<Error>)> {
        self.engine.decode_concealing(unit)?;
        match self.engine.lanes[0].outcome {
            Outcome::Out(out, fault) => Ok((out, fault.map(|k| self.take(k)))),
            Outcome::Gone => Err(self.gone()),
            Outcome::Failed(k) | Outcome::Stopped(k) => Err(self.take(k)),
            Outcome::Pending => Err(no_outcome(self.lane().presentation)),
        }
    }

    /// Fault `k` of the unit, given away.
    fn take(&mut self, k: usize) -> Error {
        self.engine
            .faults
            .take(k)
            .unwrap_or_else(|| Error::malformed("a fault given away twice"))
    }

    fn gone(&self) -> Error {
        Error::PresentationGone {
            presentation: self.lane().presentation,
        }
    }

    /// The output timing jump at the restart header of the presentation's top
    /// substream in the last access unit, modulo 65 536 samples: zero when the
    /// header says what the units before it implied, the samples lost when a
    /// gap took whole units. `None` when that unit did not restart the
    /// substream, or it is the first restart.
    #[must_use]
    pub fn output_delta(&self) -> Option<u16> {
        self.lane().output_delta
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::filter::FilterCoeffs;

    /// What a restart header sets of a substream, field by field. The
    /// pattern names every field, so a field added to the struct does not
    /// compile here until it is put on one side or the other.
    #[allow(clippy::type_complexity, reason = "every field, as it is")]
    fn set_by_restart(
        sd: &SubstreamDecoder,
    ) -> (
        (
            bool,
            u16,
            usize,
            usize,
            usize,
            [u8; MAX_CHANNELS],
            u8,
            u8,
            u16,
        ),
        (
            [[i32; FILTER_ORDER]; MAX_CHANNELS],
            [[i32; FILTER_ORDER]; MAX_CHANNELS],
            [[i32; REMATRIX_COLUMNS]; MAX_MATRICES],
            [[i32; MAX_CHANNELS]; MAX_MATRICES],
        ),
    ) {
        let SubstreamDecoder {
            active,
            sync_word,
            min_chan,
            max_chan,
            max_matrix_chan,
            ch_assign,
            dither_shift,
            max_bits,
            output_timing,
            fir_hist,
            iir_hist,
            m,
            d,
            // The unit in progress, which a restart header does not touch:
            // `decoded` and `zero_samples` are set to nought at the start of
            // every unit before the substream is read, and `recorrelated`
            // is written before it is read except where a substream
            // delivers fewer samples than the unit (`Engine::follow`).
            recorrelated: _,
            rows_before: _,
            decoded: _,
            zero_samples: _,
        } = sd;
        (
            (
                *active,
                *sync_word,
                *min_chan,
                *max_chan,
                *max_matrix_chan,
                *ch_assign,
                *dither_shift,
                *max_bits,
                *output_timing,
            ),
            (*fir_hist, *iir_hist, *m, *d),
        )
    }

    /// A substream decoder with every field away from what the restart
    /// header of the test sets it to.
    fn worn() -> SubstreamDecoder {
        SubstreamDecoder {
            active: false,
            sync_word: SYNC_C,
            min_chan: 3,
            max_chan: 9,
            max_matrix_chan: 11,
            ch_assign: core::array::from_fn(|i| (MAX_CHANNELS - 1 - i) as u8),
            dither_shift: 7,
            max_bits: 5,
            output_timing: 999,
            fir_hist: [[7; FILTER_ORDER]; MAX_CHANNELS],
            iir_hist: [[-3; FILTER_ORDER]; MAX_CHANNELS],
            recorrelated: Box::new([[5; MAX_CHANNELS]; MAX_SAMPLES_PER_AU]),
            rows_before: Box::new([[6; MAX_CHANNELS]; MAX_SAMPLES_PER_AU]),
            m: [[9; REMATRIX_COLUMNS]; MAX_MATRICES],
            d: [[-9; MAX_CHANNELS]; MAX_MATRICES],
            decoded: 17,
            zero_samples: 4,
        }
    }

    /// A restart header leaves nothing of what a substream carried before
    /// it: a decoder that has run and a fresh one come out of the same
    /// header the same, every field but the samples of the unit in progress.
    #[test]
    fn a_restart_header_sets_everything_a_substream_carries() {
        let mut ss = SubstreamState {
            sync_word: SYNC_B,
            restart_seen: true,
            min_chan: 2,
            max_chan: 5,
            max_matrix_chan: 5,
            dither_shift: 3,
            max_bits: 20,
            ..SubstreamState::default()
        };
        ss.ch_assign = core::array::from_fn(|i| i as u8);
        ss.ch_assign[0] = 1;
        ss.ch_assign[1] = 0;
        let mut used = worn();
        used.restart(&ss, 77);
        let mut fresh = SubstreamDecoder::default();
        fresh.restart(&ss, 77);
        assert_eq!(set_by_restart(&used), set_by_restart(&fresh));
        // and the worn one was worn in every field the header sets
        let worn = worn();
        let (a, b) = (set_by_restart(&worn), set_by_restart(&fresh));
        assert_ne!(a.0.0, b.0.0);
        assert_ne!(a.0.1, b.0.1);
        assert_ne!(a.0.2, b.0.2);
        assert_ne!(a.0.3, b.0.3);
        assert_ne!(a.0.4, b.0.4);
        assert_ne!(a.0.5, b.0.5);
        assert_ne!(a.0.6, b.0.6);
        assert_ne!(a.0.7, b.0.7);
        assert_ne!(a.0.8, b.0.8);
        assert_ne!(a.1.0, b.1.0);
        assert_ne!(a.1.1, b.1.1);
        assert_ne!(a.1.2, b.1.2);
        assert_ne!(a.1.3, b.1.3);
    }

    fn fixture_units(name: &str) -> Vec<Vec<u8>> {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../oadec-cli/tests/fixtures")
            .join(name);
        let bytes = std::fs::read(&path).unwrap();
        let mut extractor = crate::extract::Extractor::new();
        extractor.push(&bytes);
        let mut units = Vec::new();
        while let Some(unit) = extractor.next_unit().unwrap() {
            units.push(unit.bytes.to_vec());
        }
        units.extend(
            extractor
                .finish()
                .unwrap()
                .0
                .into_iter()
                .map(|u| u.bytes.to_vec()),
        );
        units
    }

    /// Following a change leaves no substream state of the configuration
    /// before it: every substream decoder is a fresh one, the samples of the
    /// unit in progress included.
    #[test]
    fn a_change_followed_starts_every_substream_afresh() {
        let before = fixture_units("truehd-51-88k.thd");
        let after = fixture_units("truehd-20-44k.thd");
        let (first, _) = AccessUnit::parse(&before[0], None).unwrap();
        let mut decoder = Decoder::new(first.major_sync.as_ref().unwrap(), 0).unwrap();
        for unit in &before[..20] {
            decoder.decode(unit).unwrap();
        }
        let engine = &mut decoder.engine;
        assert!(engine.sub.iter().any(|sd| sd.active && sd.decoded > 0));
        let (au, config) = AccessUnit::parse(&after[0], Some(&engine.config)).unwrap();
        let what = engine.config.incompatible_with(&config).unwrap();
        engine.follow(au.major_sync.as_ref().unwrap(), config, what, 20);
        let fresh = SubstreamDecoder::default();
        for (i, sd) in engine.sub.iter().enumerate() {
            assert_eq!(set_by_restart(sd), set_by_restart(&fresh), "substream {i}");
            assert!(sd.recorrelated == fresh.recorrelated, "substream {i}");
            assert_eq!((sd.decoded, sd.zero_samples), (0, 0), "substream {i}");
        }
    }

    /// A caller may hand over more than the access unit: what is kept of it
    /// for the repeat check is the unit, not the rest of the slice.
    #[test]
    fn no_more_than_the_access_unit_is_kept_of_a_longer_slice() {
        let units = fixture_units("truehd-51-88k.thd");
        let (first, _) = AccessUnit::parse(&units[0], None).unwrap();
        let mut decoder = Decoder::new(first.major_sync.as_ref().unwrap(), 0).unwrap();
        decoder.decode(&units.concat()).unwrap();
        assert!(decoder.engine.prev_unit.len() <= units[0].len());
        assert!(decoder.engine.repeats_the_unit_before(&first, &units[0]));
    }

    #[test]
    fn lossless_fold_matches_the_reference_definition() {
        assert_eq!(fold_lossless(0), 0);
        assert_eq!(fold_lossless(0x0000_00AB), 0xAB);
        assert_eq!(fold_lossless(0x1234_5678), 0x12 ^ 0x34 ^ 0x56 ^ 0x78);
    }

    /// The five extra-data faults `verify` counts, one at a time, counted by
    /// the decoder with the same checks, and the first one named.
    #[test]
    fn extra_data_faults_are_counted_as_verify_counts_them() {
        fn counts(s: &DecodeStats) -> [u64; 5] {
            [
                s.extra_header_parity,
                s.extra_padding_nonzero,
                s.extra_truncated,
                s.extra_evolution_parity,
                s.evolution_container_errors,
            ]
        }
        let clean = ExtraData {
            header_nibble: 0,
            length_words: 0,
            header_parity_ok: true,
            kind: ExtraKind::Padding,
            parity_ok: None,
            padding_zero: true,
            trailing_bytes: 0,
        };
        let evolution = |frame: Vec<u8>, parity_ok| ExtraData {
            kind: ExtraKind::Evolution { reserved: 0, frame },
            parity_ok: Some(parity_ok),
            ..clean.clone()
        };

        let mut s = DecodeStats::default();
        s.take_extra(0, &clean);
        // an empty frame is not parsed, and a good parity is not a fault
        s.take_extra(1, &evolution(Vec::new(), true));
        assert_eq!(counts(&s), [0; 5]);
        assert_eq!(s.first_problem, None);

        let faults = [
            ExtraData {
                header_parity_ok: false,
                ..clean.clone()
            },
            ExtraData {
                padding_zero: false,
                ..clean.clone()
            },
            ExtraData {
                kind: ExtraKind::Truncated,
                ..clean.clone()
            },
            evolution(Vec::new(), false),
            // version and key id, then a payload id that runs out of bits
            evolution(vec![0x00], true),
        ];
        for (k, extra) in faults.iter().enumerate() {
            let mut s = DecodeStats::default();
            s.take_extra(7, extra);
            let mut expected = [0; 5];
            expected[k] = 1;
            assert_eq!(counts(&s), expected, "fault {k}");
            assert!(
                s.first_problem
                    .as_deref()
                    .is_some_and(|p| p.starts_with("access unit 7: ")),
                "fault {k} is named: {:?}",
                s.first_problem
            );
        }
    }

    #[test]
    fn fir_predictor_reconstructs_a_ramp() {
        // An order-1 FIR with coefficient 1.0 predicts "same as last sample":
        // residuals of 1 decode to a ramp.
        let mut ss = SubstreamState {
            sync_word: SYNC_A,
            restart_seen: true,
            ..SubstreamState::default()
        };
        ss.fir[0] = FilterCoeffs {
            order: 1,
            coeff_q: 12,
            coeff_bits: 14,
            coeff_shift: 0,
            coeff: [1 << 12, 0, 0, 0, 0, 0, 0, 0],
            new_states: false,
            state_bits: 0,
            state_shift: 0,
            state: [0; 8],
        };
        let mut sd = SubstreamDecoder {
            active: true,
            sync_word: SYNC_A,
            ..SubstreamDecoder::default()
        };
        let mut buf = SampleBuffer::default();
        for n in 0..8 {
            buf.samples[n][0] = 1;
        }
        buf.len = 8;
        sd.recorrelate(&ss, 0, 0, 8, &buf).unwrap();
        let outputs: Vec<i32> = (0..8).map(|n| sd.recorrelated[n][0]).collect();
        assert_eq!(outputs, vec![1, 2, 3, 4, 5, 6, 7, 8]);
        assert_eq!(sd.fir_hist[0][0], 8);
        assert_eq!(sd.fir_hist[0][1], 7);
    }

    #[test]
    fn iir_prediction_uses_the_prediction_error_history() {
        // IIR of order 1 with coefficient -1.0: pred = -(previous iir input);
        // iir input = out - pred. Residuals 0 give out = pred.
        let mut ss = SubstreamState {
            sync_word: SYNC_A,
            restart_seen: true,
            ..SubstreamState::default()
        };
        ss.iir[0] = FilterCoeffs {
            order: 1,
            coeff_q: 8,
            coeff_bits: 10,
            coeff_shift: 0,
            coeff: [-(1 << 8), 0, 0, 0, 0, 0, 0, 0],
            new_states: true,
            state_bits: 0,
            state_shift: 0,
            state: [5, 0, 0, 0, 0, 0, 0, 0],
        };
        let mut sd = SubstreamDecoder {
            active: true,
            sync_word: SYNC_A,
            ..SubstreamDecoder::default()
        };
        sd.iir_hist[0] = ss.iir[0].state;
        let buf = SampleBuffer {
            len: 3,
            ..SampleBuffer::default()
        };
        sd.recorrelate(&ss, 0, 0, 3, &buf).unwrap();
        // n0: pred = -5, out = -5, iir_in = 0; n1: pred = 0, out = 0, iir_in = 0; n2: 0
        assert_eq!(sd.recorrelated[0][0], -5);
        assert_eq!(sd.recorrelated[1][0], 0);
        assert_eq!(sd.iir_hist[0][0], 0);
    }

    #[test]
    fn quantiser_step_masks_the_prediction() {
        let mut ss = SubstreamState {
            sync_word: SYNC_A,
            restart_seen: true,
            ..SubstreamState::default()
        };
        ss.quant_step_size[0] = 4;
        ss.fir[0] = FilterCoeffs {
            order: 1,
            coeff_q: 8,
            coeff_bits: 10,
            coeff_shift: 0,
            coeff: [1 << 8, 0, 0, 0, 0, 0, 0, 0],
            new_states: false,
            state_bits: 0,
            state_shift: 0,
            state: [0; 8],
        };
        let mut sd = SubstreamDecoder {
            active: true,
            sync_word: SYNC_A,
            ..SubstreamDecoder::default()
        };
        sd.fir_hist[0][0] = 0x123; // previous output with low bits set
        let mut buf = SampleBuffer::default();
        buf.samples[0][0] = 16;
        buf.len = 1;
        sd.recorrelate(&ss, 0, 0, 1, &buf).unwrap();
        assert_eq!(sd.recorrelated[0][0], 16 + (0x123 & !0xF));
    }

    /// A matrix moves when one of the deltas the stage reads is set, and
    /// only that matrix: a delta beyond the channels the matrices take, or
    /// of a matrix beyond the ones in use, is read by nothing.
    #[test]
    fn a_matrix_moves_by_the_deltas_that_are_read() {
        let still = [[0i32; MAX_CHANNELS]; MAX_MATRICES];
        for mmc in 0..MAX_CHANNELS {
            for matrices in 0..=MAX_MATRICES {
                assert_eq!(
                    moving_matrices(&still, matrices, mmc),
                    [false; MAX_MATRICES]
                );
                for pmi in 0..MAX_MATRICES {
                    for ch in 0..MAX_CHANNELS {
                        for delta in [1, -1, i32::MIN, i32::MAX] {
                            let mut d = still;
                            d[pmi][ch] = delta;
                            let mut expected = [false; MAX_MATRICES];
                            expected[pmi] = pmi < matrices && ch <= mmc;
                            assert_eq!(
                                moving_matrices(&d, matrices, mmc),
                                expected,
                                "a delta of matrix {pmi} at channel {ch}, {matrices} matrices over 0..={mmc}"
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn matrix_output_rounds_cuts_and_adds_bypassed_bits() {
        assert_eq!(matrix_output(5 << 18, 0, 0, false), 5);
        assert_eq!(matrix_output((5 << 18) + 1, 0, 0, false), 5);
        assert_eq!(matrix_output(-1, 0, 0, false), -1);
        // cut to a quantiser step of two bits
        assert_eq!(matrix_output(0b10111 << 18, 2, 0, false), 0b10100);
    }

    /// A matrix of a 0x31EA substream that sends a bypassed bit is not cut to
    /// the quantiser step: the sum as it is, and the bit. With the bit clear
    /// too, which is what tells "not cut" from "the bit put where the cut
    /// left room".
    #[test]
    fn a_matrix_that_sends_a_bypassed_bit_is_not_cut_to_the_step() {
        assert_eq!(matrix_output(0b10111 << 18, 2, 0b01, true), 0b11000);
        assert_eq!(matrix_output(0b10111 << 18, 2, 0, true), 0b10111);
        assert_eq!(matrix_output(0b10100 << 18, 2, 0b01, true), 0b10101);
        // without a step there is nothing to cut either way
        assert_eq!(
            matrix_output(0b10111 << 18, 0, 0b01, true),
            matrix_output(0b10111 << 18, 0, 0b01, false)
        );
    }

    #[test]
    fn matrix_scaling_follows_the_sync_word() {
        let mut ss = SubstreamState {
            sync_word: SYNC_B,
            restart_seen: true,
            max_matrix_chan: 1,
            primitive_matrices: 1,
            ..SubstreamState::default()
        };
        ss.frac_bits[0] = 2;
        ss.matrix_coeff[0][0] = 3;
        ss.matrix_coeff[0][1] = -1;
        let mut sd = SubstreamDecoder::default();
        sd.update_matrices(
            &ss,
            Matrixing {
                new_matrix: true,
                new_matrix_config: true,
                ..Matrixing::default()
            },
        )
        .unwrap();
        assert_eq!(sd.m[0][0], 3 << 16);
        assert_eq!(sd.m[0][1], -1 << 16);

        ss.sync_word = SYNC_C;
        ss.cf_shift_code[0] = 2;
        ss.delta_bits[0] = 3;
        ss.delta_precision[0] = 1;
        ss.delta_cf[0][1] = 5;
        sd.update_matrices(
            &ss,
            Matrixing {
                new_matrix: true,
                new_matrix_config: true,
                interpolation_used: true,
                new_delta: true,
                new_delta_config: true,
            },
        )
        .unwrap();
        assert_eq!(sd.m[0][0], 3 << 18);
        assert_eq!(sd.d[0][1], 5 << 17);
        // interpolation switched off clears the deltas but keeps the matrix
        sd.update_matrices(
            &ss,
            Matrixing {
                new_matrix: false,
                ..Matrixing::default()
            },
        )
        .unwrap();
        assert_eq!(sd.d[0][1], 0);
        assert_eq!(sd.m[0][0], 3 << 18);
    }

    /// A delta that does not fit the 32 bits it is kept in once scaled is
    /// refused, and the largest that fits is taken as it is.
    #[test]
    fn r19_p11_a_delta_that_does_not_fit_is_refused() {
        let mut ss = SubstreamState {
            sync_word: SYNC_C,
            restart_seen: true,
            max_matrix_chan: 1,
            primitive_matrices: 1,
            ..SubstreamState::default()
        };
        ss.cf_shift_code[0] = 6;
        ss.delta_bits[0] = 15;
        for (delta, fits) in [
            (127, true),
            (-128, true),
            (128, false),
            (-129, false),
            (256, false),
        ] {
            ss.delta_cf[0][1] = delta;
            let mut sd = SubstreamDecoder::default();
            let m = Matrixing {
                interpolation_used: true,
                new_delta: true,
                ..Matrixing::default()
            };
            assert_eq!(sd.update_matrices(&ss, m).is_ok(), fits, "{delta}");
            assert_eq!(sd.d[0][1], if fits { delta << 24 } else { 0 }, "{delta}");
        }
    }

    /// A small generator for the tests that hold a faster path to the plain
    /// one: the same draws every run.
    struct Draw(u64);

    impl Draw {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }

        fn below(&mut self, n: usize) -> usize {
            (self.next() % n as u64) as usize
        }

        /// A signed value of `bits` bits.
        fn int(&mut self, bits: u32) -> i32 {
            ((self.next() as i64) >> (64 - bits)) as i32
        }
    }

    /// Channels side by side come to what channels one at a time come to:
    /// the samples, both histories, every row of the buffer and the error,
    /// where a value out of range falls in any channel at any sample (the
    /// order between channels shows only there).
    #[test]
    fn channels_side_by_side_recorrelate_as_one_at_a_time() {
        let mut draw = Draw(0x9E37_79B9_7F4A_7C15);
        let (mut whole, mut stopped) = (0, 0);
        for trial in 0..4000 {
            let sync_word = if trial % 2 == 0 { SYNC_A } else { SYNC_C };
            let lo = draw.below(8);
            let hi = lo + draw.below(MAX_CHANNELS - lo);
            let mut ss = SubstreamState {
                sync_word,
                restart_seen: true,
                min_chan: lo,
                max_chan: hi,
                ..SubstreamState::default()
            };
            let mut sd = SubstreamDecoder {
                active: true,
                sync_word,
                ..SubstreamDecoder::default()
            };
            let bits = if sync_word == SYNC_C { 30 } else { 22 };
            for ch in 0..MAX_CHANNELS {
                let fir_order = draw.below(FILTER_ORDER + 1);
                let iir_order = draw.below(5);
                ss.fir[ch] = FilterCoeffs {
                    order: fir_order as u8,
                    coeff_q: 8 + draw.below(8) as u8,
                    coeff: core::array::from_fn(|k| if k < fir_order { draw.int(7) } else { 0 }),
                    ..FilterCoeffs::default()
                };
                ss.iir[ch] = FilterCoeffs {
                    order: iir_order as u8,
                    coeff_q: 8 + draw.below(8) as u8,
                    coeff: core::array::from_fn(|k| if k < iir_order { draw.int(6) } else { 0 }),
                    ..FilterCoeffs::default()
                };
                ss.quant_step_size[ch] = draw.below(5) as u32;
                sd.fir_hist[ch] = core::array::from_fn(|_| draw.int(bits - 6));
                sd.iir_hist[ch] = core::array::from_fn(|_| draw.int(bits - 8));
            }
            for row in sd.recorrelated.iter_mut() {
                *row = core::array::from_fn(|_| draw.int(24));
            }
            let n0 = draw.below(MAX_SAMPLES_PER_AU - 1);
            let n1 = n0 + 1 + draw.below((MAX_SAMPLES_PER_AU - n0).min(48));
            let mut buf = SampleBuffer::default();
            for n in n0..n1 {
                buf.samples[n] = core::array::from_fn(|_| draw.int(bits - 10));
            }
            // a sample far out in a channel at a sample, in two trials of three
            if trial % 3 != 0 {
                let n = n0 + draw.below(n1 - n0);
                let ch = lo + draw.below(hi - lo + 1);
                buf.samples[n][ch] = if draw.below(2) == 0 {
                    i32::MAX
                } else {
                    i32::MIN
                };
            }
            buf.len = n1;
            let mut side = sd.clone();
            let mut alone = sd;
            let a = side.recorrelate_block(&ss, n0, n1, &buf);
            let b = (lo..=hi).try_for_each(|ch| alone.recorrelate(&ss, ch, n0, n1, &buf));
            assert_eq!(format!("{a:?}"), format!("{b:?}"), "trial {trial}");
            assert_eq!(side.fir_hist, alone.fir_hist, "trial {trial}");
            assert_eq!(side.iir_hist, alone.iir_hist, "trial {trial}");
            assert!(side.recorrelated == alone.recorrelated, "trial {trial}");
            if a.is_ok() {
                whole += 1;
            } else {
                stopped += 1;
            }
        }
        // both kinds were tried, many times
        assert!(
            whole > 1000 && stopped > 1000,
            "{whole} whole, {stopped} stopped"
        );
    }

    /// What outputs come to that are shifted, assigned and measured a sample
    /// at a time: the outputs, the check word, the bits and the peaks.
    fn outputs_of(
        rows: &[[i32; REMATRIX_COLUMNS]],
        shifts: &[i8; MAX_CHANNELS],
        assign: &[u8],
    ) -> (
        Vec<[i32; MAX_CHANNELS]>,
        u32,
        Option<u32>,
        [f32; MAX_CHANNELS],
    ) {
        let (mut check, mut bits, mut peaks) = (0, Some(0), [0f32; MAX_CHANNELS]);
        let out = rows.iter().map(|row| {
            let mut out = [0; MAX_CHANNELS];
            for (chi, &ch) in assign.iter().enumerate() {
                // eight bits below nought are room for a shift down
                let wide = i128::from(row[chi]) << 8 >> (8 - shifts[chi]);
                let v = wide.clamp(i32::MIN.into(), i32::MAX.into()) as i32;
                out[usize::from(ch)] = v;
                check ^= (wide as u32 & 0xFF_FFFF) << (chi & 7);
                // the fewest bits, the sign one of them, that hold it
                let fits = |n: &u32| *n > 0 && wide >> (n - 1) == wide >> 127;
                let needs = if wide == 0 {
                    Some(0)
                } else {
                    (0..=32).find(fits)
                };
                bits = bits.zip(needs).map(|(a, b): (u32, u32)| a.max(b));
                let peak = &mut peaks[usize::from(ch)];
                *peak = peak.max((v as f32).abs());
            }
            out
        });
        (out.collect(), check, bits, peaks)
    }

    /// The matrices of a `0x31EC` substream over two samples at once come
    /// to what they come to a sample at a time: the rows, the output, the
    /// check words and the bits, block after block of an access unit, over
    /// moving and still matrices, dither and bypassed bits, and blocks of
    /// an odd number of samples. A `0x31EA` or `0x31EB` substream, whose
    /// bypassed bits keep the cut a matrix makes or not and whose noise
    /// comes in its own order, is asked for in pairs and is given a sample
    /// at a time.
    #[test]
    fn samples_in_pairs_rematrix_as_one_at_a_time() {
        let units = fixture_units("truehd-51-88k.thd");
        let (first, config) = AccessUnit::parse(&units[0], None).unwrap();
        let major_sync = first.major_sync.as_ref().unwrap();
        let mut draw = Draw(0xD1B5_4A32_D192_ED03);
        let (mut held, mut wide, mut narrow) = (0, 0, 0);
        for trial in 0..600 {
            let mmc = draw.below(MAX_CHANNELS);
            let matrices = draw.below(MAX_MATRICES + 1);
            let mut sub: [SubstreamDecoder; 4] = Default::default();
            let rotate = draw.below(MAX_CHANNELS);
            let sync_word = [SYNC_A, SYNC_B, SYNC_C][draw.below(3)];
            sub[0] = SubstreamDecoder {
                active: true,
                sync_word,
                min_chan: 0,
                max_chan: mmc,
                max_matrix_chan: mmc,
                ch_assign: core::array::from_fn(|i| ((i + rotate) % MAX_CHANNELS) as u8),
                ..SubstreamDecoder::default()
            };
            for pmi in 0..MAX_MATRICES {
                sub[0].m[pmi] = core::array::from_fn(|_| draw.int(21));
                let moves = draw.below(3) == 0;
                sub[0].d[pmi] = core::array::from_fn(|_| if moves { draw.int(12) } else { 0 });
            }
            for row in sub[0].recorrelated.iter_mut() {
                *row = core::array::from_fn(|_| draw.int(24));
            }
            let mut state = ParserState::new(&config);
            let ss = &mut state.substream[0];
            ss.sync_word = sync_word;
            ss.max_matrix_chan = mmc;
            ss.primitive_matrices = matrices;
            for pmi in 0..MAX_MATRICES {
                ss.matrix_ch[pmi] = draw.below(mmc + 1) as u8;
                ss.lsb_bypass_used[pmi] = draw.below(2) == 0;
                ss.lsb_bypass_bit_count[pmi] = draw.below(4) as u8;
                ss.dither_scale[pmi] = if draw.below(2) == 0 {
                    0
                } else {
                    draw.below(4) as u8
                };
            }
            for ch in 0..MAX_CHANNELS {
                ss.quant_step_size[ch] = draw.below(4) as u32;
                ss.output_shift[ch] = draw.below(4) as i8 - 1;
            }
            let spa = [40, 80, 160][draw.below(3)];
            let mut buf = SampleBuffer::default();
            for n in 0..spa {
                buf.bypassed_lsb[n] = core::array::from_fn(|pmi| {
                    let count = if sync_word == SYNC_C {
                        ss.lsb_bypass_bit_count[pmi]
                    } else {
                        u8::from(ss.lsb_bypass_used[pmi])
                    };
                    draw.below(1 << count) as i32
                });
            }
            buf.len = spa;
            let mut lane = Lane::new(0, &config, StreamTiming::new(major_sync, &config)).unwrap();
            lane.top = 0;
            lane.substream_mask = 1;
            lane.dither_seed = draw.below(1 << 23) as u32;
            // what is told of samples past 24 bits, and of small ones
            let small = draw.below(3) == 0;
            if small {
                for row in sub[0].recorrelated.iter_mut() {
                    row.iter_mut().for_each(|v| *v >>= 21);
                }
            }
            let (mut pairs, mut alone) = (lane.clone(), lane);
            let shifts = state.substream[0].output_shift;
            let assign = &sub[0].ch_assign[..=mmc];
            let (mut check, mut bits, mut peaks) = (0, Some(0), [0f32; MAX_CHANNELS]);
            let mut n0 = 0;
            while n0 < spa {
                let n1 = (n0 + 1 + draw.below(41)).min(spa);
                pairs.rematrix_block(&sub, 0, &state, &buf, n0, n1, spa, false, true);
                alone.rematrix_block(&sub, 0, &state, &buf, n0, n1, spa, false, false);
                assert!(
                    pairs.rematrix == alone.rematrix,
                    "trial {trial}, {n0}..{n1}"
                );
                assert!(pairs.output == alone.output, "trial {trial}, {n0}..{n1}");
                assert_eq!(
                    (
                        pairs.lossless_au,
                        pairs.lossless_accum,
                        pairs.output_bits,
                        pairs.dither_seed,
                        pairs.matrix_bypass_outputs
                    ),
                    (
                        alone.lossless_au,
                        alone.lossless_accum,
                        alone.output_bits,
                        alone.dither_seed,
                        alone.matrix_bypass_outputs
                    ),
                    "trial {trial}, {n0}..{n1}"
                );
                let told = outputs_of(&pairs.rematrix[n0..n1], &shifts, assign);
                for (row, want) in pairs.output[n0..n1].iter().zip(&told.0) {
                    for &ch in assign {
                        let ch = usize::from(ch);
                        assert_eq!(row[ch], want[ch], "trial {trial}, {n0}..{n1}, {ch}");
                    }
                }
                check ^= told.1;
                bits = bits.zip(told.2).map(|(a, b): (u32, u32)| a.max(b));
                peaks = core::array::from_fn(|ch| peaks[ch].max(told.3[ch]));
                assert_eq!(pairs.lossless_au, check, "trial {trial}, {n0}..{n1}");
                let highest = 32 - pairs.output_bits.leading_zeros();
                // an output lost to its shift is past them all
                assert_eq!(highest, bits.unwrap_or(32), "trial {trial}, {n0}..{n1}");
                assert_eq!(pairs.peaks, peaks, "trial {trial}, {n0}..{n1}");
                assert_eq!(pairs.measured, n1);
                held += usize::from(bits.is_none());
                wide += usize::from(peaks.iter().any(|&p| p > 16_777_216.0));
                narrow += usize::from(peaks.iter().all(|&p| p < 1024.0));
                n0 = n1;
            }
        }
        assert!(
            held > 50 && wide > 500 && narrow > 100,
            "{held} held, {wide} wide, {narrow} narrow"
        );
    }

    /// The peaks a unit is lent with are those of its samples, for units of
    /// several blocks one after the other, and there are none for silence that
    /// stands in for a unit, nor where the unit ends before its last row.
    #[test]
    fn a_unit_is_lent_with_the_peaks_of_its_samples() {
        for name in ["truehd-51-88k.thd", "truehd-20-44k.thd"] {
            let units = fixture_units(name);
            let (first, config) = AccessUnit::parse(&units[0], None).unwrap();
            let spa = usize::from(config.samples_per_au);
            let top = first.directory.len() - 1;
            let major_sync = first.major_sync.as_ref().unwrap();
            let mut decoder = Decoder::new(major_sync, top).unwrap();
            let (mut told, mut silent, mut short) = (0, 0, 0);
            for (k, unit) in units.iter().enumerate() {
                let mut unit = unit.clone();
                if k == units.len() / 2 {
                    let end = unit.len() - 1;
                    unit[end - 8] ^= 0x55;
                }
                let (decoded, _) = decoder.decode_concealing(&unit).unwrap();
                silent += usize::from(decoded.concealed);
                short += usize::from(!decoded.concealed && decoded.pcm.len() < spa);
                let Some(peaks) = decoded.peaks else {
                    assert!(decoded.concealed || decoded.pcm.len() < spa, "{name} {k}");
                    continue;
                };
                assert!(!decoded.concealed && decoded.pcm.len() == spa, "{name} {k}");
                told += 1;
                for (ch, &peak) in peaks[..decoded.channels].iter().enumerate() {
                    let of = decoded.pcm.iter().map(|row| row[ch].unsigned_abs()).max();
                    assert_eq!(peak, of.unwrap() as f32, "{name} {k} {ch}");
                }
            }
            assert!(
                told > units.len() / 4 && silent > 0 && short > 0,
                "{told} {silent} {short}"
            );
        }
    }

    /// What is told of the peaks is what a walk over the rows finds in every
    /// column, or nothing: the channels go or come between units and within
    /// one, and what the columns past them hold is as loud as it was. Each
    /// unit is its blocks, of so many channels and so loud, in two halves or
    /// in three parts, and whether its peaks are told.
    #[test]
    fn peaks_are_told_of_rows_of_one_width_alone() {
        const LOUD: i32 = 400_000;
        type Units<'a> = &'a [(&'a [(usize, i32)], bool)];
        let cases: [(&str, Units<'_>); 7] = [
            (
                "one width",
                &[(&[(6, 9), (6, LOUD)], true), (&[(6, 9)], true)],
            ),
            (
                "6 to 2 within",
                &[(&[(6, LOUD), (2, 9)], false), (&[(2, 9)], false)],
            ),
            (
                "6 to 2 between",
                &[(&[(6, LOUD)], true), (&[(2, 9)], false)],
            ),
            (
                "6 to 5 between",
                &[(&[(6, LOUD)], true), (&[(5, 9), (5, 9)], false)],
            ),
            (
                "2 to 6 within",
                &[
                    (&[(2, LOUD)], true),
                    (&[(2, 9), (6, 9)], false),
                    (&[(6, 9)], true),
                ],
            ),
            (
                "6 to 2 to 6 within",
                &[
                    (&[(6, LOUD)], true),
                    (&[(6, 9), (2, 9), (6, 9)], false),
                    (&[(6, 9)], true),
                ],
            ),
            ("5 to 6 between", &[(&[(5, LOUD)], true), (&[(6, 9)], true)]),
        ];
        let units = fixture_units("truehd-51-88k.thd");
        let (first, config) = AccessUnit::parse(&units[0], None).unwrap();
        let major_sync = first.major_sync.as_ref().unwrap();
        let (state, buf) = (ParserState::new(&config), SampleBuffer::default());
        let spa = 48;
        for (name, units) in cases {
            let mut lane = Lane::new(0, &config, StreamTiming::new(major_sync, &config)).unwrap();
            (lane.top, lane.substream_mask) = (0, 1);
            for (k, &(blocks, tells)) in units.iter().enumerate() {
                (lane.peaks, lane.measured) = ([0.; MAX_CHANNELS], 0);
                lane.narrowest = MAX_CHANNELS;
                let size = spa / blocks.len();
                for (j, &(channels, peak)) in blocks.iter().enumerate() {
                    let mut sub: [SubstreamDecoder; 4] = Default::default();
                    sub[0].active = true;
                    sub[0].sync_word = SYNC_B;
                    sub[0].max_chan = channels - 1;
                    sub[0].max_matrix_chan = channels - 1;
                    sub[0].ch_assign = core::array::from_fn(|ch| ch as u8);
                    sub[0].recorrelated.fill([-peak; MAX_CHANNELS]);
                    let (n0, n1) = (j * size, (j + 1) * size);
                    lane.rematrix_block(&sub, 0, &state, &buf, n0, n1, spa, j > 0, false);
                }
                let mut out = UnitOut {
                    len: spa,
                    channels: blocks[blocks.len() - 1].0,
                    duplicate: false,
                    concealed: false,
                };
                assert_eq!(lane.told(&out).is_some(), tells, "{name}, unit {k}");
                let most = |ch: usize| lane.output[..spa].iter().map(|row| row[ch].abs()).max();
                let walked = core::array::from_fn(|ch| most(ch).unwrap() as f32);
                assert!(
                    lane.told(&out).is_none_or(|&p| p == walked),
                    "{name}, unit {k}"
                );
                out.concealed = true;
                assert!(lane.told(&out).is_none(), "{name}, unit {k}");
            }
        }
    }

    /// `units` with every restart header of `substream` that opens a segment
    /// stating `max_bits`, its checks made good.
    fn stating_max_bits(units: &[Vec<u8>], substream: usize, max_bits: u8) -> Vec<Vec<u8>> {
        let mut config = None;
        let mut repairer = crate::repair::Repairer::new();
        units
            .iter()
            .map(|unit| {
                let mut unit = unit.clone();
                let (au, now) = AccessUnit::parse(&unit, config.as_ref()).unwrap();
                let range = au.segment_range(substream);
                if RestartHeader::peek(&unit[range.clone()], &now, substream).is_some() {
                    // the ten bits of `max_bits` and its repeat, behind two
                    // flags and 78 bits of the header
                    let at = range.start + 10;
                    let word = u16::from_be_bytes([unit[at], unit[at + 1]]);
                    let stated = u16::from(max_bits) << 11 | u16::from(max_bits) << 6;
                    unit[at..at + 2].copy_from_slice(&(word & 0x3F | stated).to_be_bytes());
                }
                repairer.repair(&mut unit);
                config = Some(now);
                unit
            })
            .collect()
    }

    /// Units over their `max_bits` in `units`, and the bits a two's
    /// complement number needs for every sample.
    fn over_max_bits(units: &[Vec<u8>], presentation: usize) -> (u64, u8) {
        let (first, _) = AccessUnit::parse(&units[0], None).unwrap();
        let mut decoder = Decoder::new(first.major_sync.as_ref().unwrap(), presentation).unwrap();
        let mut needs = 0;
        for unit in units {
            let decoded = decoder.decode(unit).unwrap();
            for &v in decoded.pcm.iter().flat_map(|row| &row[..decoded.channels]) {
                let fits =
                    |n: u8| n > 0 && (-(1i64 << (n - 1))..1 << (n - 1)).contains(&i64::from(v));
                while v != 0 && !fits(needs) {
                    needs += 1;
                }
            }
        }
        assert_eq!(decoder.stats().segment_problems, 0);
        (decoder.stats().max_bits_violations, needs)
    }

    /// `max_bits` counts the sign: a stream that states the bits its samples
    /// need as two's complement numbers passes, and one bit less does not.
    #[test]
    fn r19_p11_max_bits_counts_the_sign() {
        for (name, presentation) in [
            ("truehd-51-88k.thd", 0),
            ("truehd-51-88k.thd", 1),
            ("truehd-20-44k.thd", 0),
            ("mlp-stereo-44k.mlp", 0),
        ] {
            let units = fixture_units(name);
            let (over, needs) = over_max_bits(&units, presentation);
            assert_eq!(over, 0, "{name}");
            let exact = stating_max_bits(&units, presentation, needs);
            assert_eq!(over_max_bits(&exact, presentation), (0, needs), "{name}");
            let short = stating_max_bits(&units, presentation, needs - 1);
            assert!(over_max_bits(&short, presentation).0 > 0, "{name}: {needs}");
        }
    }

    /// Two channels, and a unit for each entry of `units`: for each block
    /// of it whether a restart header opens it, and the four-bit samples of
    /// both channels.
    fn small_units(units: &[&[(bool, &[u64])]]) -> Vec<Vec<u8>> {
        use crate::block::tests::push_plain_block_header;
        use crate::restart::tests::push_restart_header_saying;
        use crate::testutil::{BitWriter, build_au, fbb_major_sync};
        let sync = fbb_major_sync();
        let mut out = Vec::new();
        for (k, blocks) in units.iter().enumerate() {
            let mut w = BitWriter::default();
            for (b, (restart, samples)) in blocks.iter().enumerate() {
                if b > 0 {
                    w.push(1, 0); // not the last block
                }
                w.push(2, if *restart { 0b11 } else { 0b10 });
                if *restart {
                    push_restart_header_saying(&mut w, SYNC_A, [0, 1, 1], false, 1000, 0);
                }
                push_plain_block_header(&mut w, samples.len() as u16, 0, 1, 4);
                for &v in *samples {
                    w.push(4, v);
                    w.push(4, v);
                }
            }
            w.push(1, 1);
            while !w.len.is_multiple_of(16) {
                w.push(1, 0);
            }
            let sync = (k == 0).then_some(&sync[..]);
            out.push(build_au(sync, &[&w.bytes], &[], 40 * k as u16));
        }
        out
    }

    /// No bits at all leave a sample no value but nought. Plain samples of
    /// four bits: 8 is nought, 7 is -1.
    #[test]
    fn r19_p11_no_bits_leave_no_sample_but_nought() {
        let silent = small_units(&[&[(true, &[8; 40])]]);
        assert_eq!(over_max_bits(&stating_max_bits(&silent, 0, 0), 0), (0, 0));
        let mut one = [8; 40];
        one[39] = 7;
        let minus = small_units(&[&[(true, &one)]]);
        assert_eq!(over_max_bits(&stating_max_bits(&minus, 0, 0), 0), (1, 1));
        assert_eq!(over_max_bits(&stating_max_bits(&minus, 0, 1), 0), (0, 1));
    }

    /// A restart header behind the first block of a unit does not make the
    /// samples before it forgotten: they are held to the `max_bits` before
    /// it, and the unit counts once.
    #[test]
    fn r19_p11_the_samples_before_a_late_restart_are_held_to_max_bits() {
        let (loud, still) = ([0u64; 16], [8u64; 24]);
        for (first, second, over) in [
            (&loud[..], &still[..], 1),
            (&still[..16], &still[..], 0),
            (&loud[..], &[0; 24][..], 1),
        ] {
            let units = small_units(&[&[(true, &[8; 40])], &[(false, first), (true, second)]]);
            let units = stating_max_bits(&units, 0, 3);
            let (first, _) = AccessUnit::parse(&units[0], None).unwrap();
            let mut decoder = Decoder::new(first.major_sync.as_ref().unwrap(), 0).unwrap();
            for unit in &units {
                decoder.decode(unit).unwrap();
            }
            assert_eq!(decoder.stats().max_bits_violations, over);
        }
    }

    /// The dither of a `0x31EB` or `0x31EC` substream after a restart header
    /// is drawn from the seed the header states, in whatever block of the
    /// unit it stands; the samples before it keep the dither they had.
    #[test]
    fn r19_p11_a_late_restart_draws_its_dither_from_its_seed() {
        let units = fixture_units("truehd-51-88k.thd");
        let (first, config) = AccessUnit::parse(&units[0], None).unwrap();
        let sync = first.major_sync.as_ref().unwrap();
        let mut header =
            RestartHeader::peek(&units[0][first.segment_range(0)], &config, 0).unwrap();
        for sync_word in [SYNC_B, SYNC_C] {
            let mut sub: [SubstreamDecoder; 4] = Default::default();
            sub[0].sync_word = sync_word;
            let mut state = ParserState::new(&config);
            state.substream[0].sync_word = sync_word;
            state.substream[0].primitive_matrices = 1;
            state.substream[0].dither_scale[0] = 7;
            let buf = SampleBuffer::default();
            let mut lane = Lane::new(0, &config, StreamTiming::new(sync, &config)).unwrap();
            let run = |lane: &mut Lane, n0, n1, restarted| {
                lane.rematrix_block(&sub, 0, &state, &buf, n0, n1, 40, restarted, true);
                lane.output[n0..n1]
                    .iter()
                    .map(|row| row[0])
                    .collect::<Vec<_>>()
            };
            header.dither_seed = 0x2A_BCDE;
            lane.restart_header(0, &header);
            let old = run(&mut lane, 0, 40, true);
            header.dither_seed = 0x13_5791;
            lane.restart_header(0, &header);
            let new = run(&mut lane, 0, 40, true);
            let after = run(&mut lane, 0, 40, false);
            assert!(old != new && old[16..] != new[16..]);
            header.dither_seed = 0x2A_BCDE;
            lane.restart_header(0, &header);
            assert_eq!(run(&mut lane, 0, 16, true), old[..16]);
            header.dither_seed = 0x13_5791;
            lane.restart_header(0, &header);
            assert_eq!(run(&mut lane, 16, 24, true), new[16..24], "{sync_word:#x}");
            assert_eq!(run(&mut lane, 24, 40, false), new[24..], "{sync_word:#x}");
            assert_eq!(run(&mut lane, 0, 40, false), after, "{sync_word:#x}");
        }
    }

    /// The widest delta that is taken, on the widest samples there are, sums
    /// past 64 bits from the second channel on. No stream means that, and what
    /// it comes to is the low 64 bits, however the decoder was built.
    #[test]
    fn r19_p11_the_widest_sums_of_a_matrix_wrap() {
        let units = fixture_units("truehd-51-88k.thd");
        let (first, config) = AccessUnit::parse(&units[0], None).unwrap();
        let major_sync = first.major_sync.as_ref().unwrap();
        let low = |v: i128| v as i64;
        for channels in 1..=MAX_CHANNELS {
            let mut state = ParserState::new(&config);
            let ss = &mut state.substream[0];
            ss.sync_word = SYNC_C;
            ss.max_matrix_chan = channels - 1;
            ss.primitive_matrices = 1;
            ss.cf_shift_code[0] = 6;
            ss.delta_bits[0] = 8;
            ss.delta_cf[0][..channels].fill(-128);
            let mut sub: [SubstreamDecoder; 4] = Default::default();
            sub[0].sync_word = SYNC_C;
            sub[0].max_chan = channels - 1;
            sub[0].max_matrix_chan = channels - 1;
            let m = Matrixing {
                interpolation_used: true,
                new_delta: true,
                ..Matrixing::default()
            };
            sub[0].update_matrices(ss, m).unwrap();
            assert_eq!(sub[0].d[0][0], i32::MIN);
            for row in sub[0].recorrelated.iter_mut() {
                row[..channels].fill(i32::MIN);
            }
            // a coefficient is what the unit before left of it: the delta is
            // added to it at the end of every one, and wraps as well
            let widest = [-1 << 25, (1 << 25) - 1, i32::MIN, i32::MIN + 1, i32::MAX];
            for (coefficient, moves, scale) in widest
                .into_iter()
                .flat_map(|m| [(m, true, 0), (m, true, 15), (m, false, 0), (m, false, 15)])
            {
                sub[0].m[0][..channels].fill(coefficient);
                let delta = if moves { i32::MIN } else { 0 };
                sub[0].d[0][..channels].fill(delta);
                state.substream[0].dither_scale[0] = scale;
                let sum = |by: i32| i128::from(i32::MIN) * i128::from(by) * channels as i128;
                let buf = SampleBuffer::default();
                for pairs in [true, false] {
                    let timing = StreamTiming::new(major_sync, &config);
                    let mut lane = Lane::new(0, &config, timing).unwrap();
                    lane.top = 0;
                    lane.dither_seed = 0x2A_BCDE;
                    lane.rematrix_block(&sub, 0, &state, &buf, 0, 40, 40, false, pairs);
                    for n in 0..40 {
                        let step = i128::from(low(sum(delta)) >> MATRIX_FRAC);
                        let moved = step * n as i128 * (((1 << 16) / 40) << 2);
                        let noise = i128::from(lane.dither_table[(3 * n + 1) & 63]) << 26;
                        let noise = if scale == 0 { 0 } else { noise };
                        let want = low(sum(coefficient) + noise + moved) >> MATRIX_FRAC;
                        assert_eq!(
                            lane.output[n][0], want as i32,
                            "{channels} channels by {coefficient}, {moves}, {scale}, {n}"
                        );
                    }
                }
            }
        }
    }

    /// An output shifted past 32 bits is an output past every `max_bits`, not
    /// the low bits that are left of it; its check word is taken as it was.
    #[test]
    fn r19_p11_an_output_shifted_past_32_bits_is_not_a_small_one() {
        let units = fixture_units("truehd-51-88k.thd");
        let (first, config) = AccessUnit::parse(&units[0], None).unwrap();
        let major_sync = first.major_sync.as_ref().unwrap();
        for (value, shift, want, lost) in [
            (1 << 26, 7, i32::MAX, true),
            (-(1 << 26), 7, i32::MIN, true),
            (1 << 24, 7, i32::MAX, true),
            ((1 << 24) - 1, 7, i32::MAX - 127, false),
            (-(1 << 24), 7, i32::MIN, false),
            (-(1 << 24) - 1, 7, i32::MIN, true),
            (1 << 30, 1, i32::MAX, true),
            ((1 << 30) - 1, 1, i32::MAX - 1, false),
            (i32::MIN, 0, i32::MIN, false),
            (i32::MIN, -7, -(1 << 24), false),
        ] {
            let mut sub: [SubstreamDecoder; 4] = Default::default();
            sub[0] = SubstreamDecoder {
                active: true,
                sync_word: SYNC_C,
                max_chan: 2,
                max_matrix_chan: 2,
                ch_assign: [0, 2, 1, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15],
                ..SubstreamDecoder::default()
            };
            // in the second of two blocks, beside a small sample
            sub[0].recorrelated[26][1] = value;
            sub[0].recorrelated[27][1] = -3;
            let mut state = ParserState::new(&config);
            let ss = &mut state.substream[0];
            ss.sync_word = SYNC_C;
            ss.max_matrix_chan = 2;
            ss.output_shift[1] = shift;
            let buf = SampleBuffer::default();
            for pairs in [true, false] {
                let timing = StreamTiming::new(major_sync, &config);
                let mut lane = Lane::new(0, &config, timing).unwrap();
                lane.top = 0;
                lane.rematrix_block(&sub, 0, &state, &buf, 0, 24, 40, false, pairs);
                assert_eq!(lane.output_bits, 0);
                lane.rematrix_block(&sub, 0, &state, &buf, 24, 40, 40, false, pairs);
                let scaled = |v: i32| (i128::from(v) << 7 >> (7 - shift)) as i64;
                assert_eq!(lane.output[26][2], want, "{value} by {shift}");
                assert_eq!(i64::from(lane.output[27][2]), scaled(-3), "{shift}");
                let fold = |v: i64| ((v << 1) ^ (v >> 63)) as u32;
                let bits = if lost {
                    u32::MAX
                } else {
                    fold(want.into()) | fold(scaled(-3))
                };
                // the highest bit is what is read
                let highest = |bits: u32| bits.leading_zeros();
                assert_eq!(
                    highest(lane.output_bits),
                    highest(bits),
                    "{value} by {shift}"
                );
                assert_eq!(
                    lane.peaks[2],
                    (want as f32).abs().max(scaled(-3).abs() as f32)
                );
                let check = (scaled(value) ^ scaled(-3)) as u32 & 0xFF_FFFF;
                assert_eq!(lane.lossless_au, check << 1, "{value} by {shift}");
            }
        }
    }
}
