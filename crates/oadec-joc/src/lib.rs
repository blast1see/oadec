//! Joint Object Coding object reconstruction (ETSI TS 103 420 clause 6.6) in
//! the 64-band QMF domain of clause 7.
//!
//! Part of the `oadec` object-audio decoder engine. The E-AC-3 core decoder
//! delivers the downmix channels; this crate turns them into the coded
//! objects with the side information of EMDF payload 14.

mod phase_data;
pub mod qmf;
pub mod qmf_window;
pub mod quadrature;

use oadec_emdf::joc::{Joc, JocObject, MAX_BANDS, MAX_CHANNELS, MAX_OBJECTS, Slope};

pub use qmf::{Analysis, BANDS, Complex, DELAY, Synthesis};
pub use quadrature::{Carry, LOW_DELAY, LOW_TAPS, MATRIX_ALIGN, OPERATOR, Quadrature, operator};

/// Parameter band of every QMF subband for a given band count (table 54).
#[must_use]
pub fn band_map(num_bands: usize) -> [u8; BANDS] {
    // rows of table 54: (first subband of the row, band index per column)
    // columns: 23, 15, 12, 9, 7, 5, 3, 1 bands
    const ROWS: [(usize, [u8; 8]); 23] = [
        (0, [0, 0, 0, 0, 0, 0, 0, 0]),
        (1, [1, 1, 1, 1, 1, 1, 0, 0]),
        (2, [2, 2, 2, 2, 2, 1, 0, 0]),
        (3, [3, 3, 3, 3, 2, 2, 1, 0]),
        (4, [4, 4, 4, 3, 3, 2, 1, 0]),
        (5, [5, 5, 4, 4, 3, 2, 1, 0]),
        (6, [6, 6, 5, 4, 3, 2, 1, 0]),
        (7, [7, 7, 5, 5, 3, 2, 1, 0]),
        (8, [8, 8, 6, 5, 4, 2, 1, 0]),
        (9, [9, 9, 6, 6, 4, 3, 1, 0]),
        (10, [10, 9, 6, 6, 4, 3, 1, 0]),
        (11, [11, 10, 7, 6, 4, 3, 1, 0]),
        (12, [12, 10, 7, 6, 4, 3, 1, 0]),
        (14, [13, 11, 8, 7, 5, 3, 2, 0]),
        (16, [14, 11, 8, 7, 5, 3, 2, 0]),
        (18, [15, 12, 9, 7, 5, 3, 2, 0]),
        (20, [16, 12, 9, 7, 5, 3, 2, 0]),
        (23, [17, 13, 10, 8, 6, 4, 2, 0]),
        (26, [18, 13, 10, 8, 6, 4, 2, 0]),
        (30, [19, 13, 10, 8, 6, 4, 2, 0]),
        (35, [20, 14, 11, 8, 6, 4, 2, 0]),
        (41, [21, 14, 11, 8, 6, 4, 2, 0]),
        (48, [22, 14, 11, 8, 6, 4, 2, 0]),
    ];
    let column = match num_bands {
        23 => 0,
        15 => 1,
        12 => 2,
        9 => 3,
        7 => 4,
        5 => 5,
        3 => 6,
        _ => 7,
    };
    let mut map = [0u8; BANDS];
    for (i, (start, cols)) in ROWS.iter().enumerate() {
        let end = ROWS.get(i + 1).map_or(BANDS, |r| r.0);
        map[*start..end].fill(cols[column]);
    }
    map
}

/// Dequantized matrix coefficient (clause 6.6.4).
#[must_use]
pub fn dequantize(q: u8, quant_idx: u8) -> f64 {
    let nquant = if quant_idx == 0 { 96.0 } else { 192.0 };
    (f64::from(q) - nquant / 2.0) * 820.0 / (4096.0 * (1.0 + f64::from(quant_idx)))
}

/// Where the steep interpolation of clause 6.6.5 puts its switch.
///
/// `joc_offset_ts` is one-based: clause 6.3.4.4 defines it as
/// `joc_offset_ts_bits + 1`, so the smallest transmittable offset names the
/// first time slot. The `ts` of clause 6.6.5 counts from zero, and its
/// pseudo-code compares the two directly, which places the switch one slot
/// after the offset names. Dolby's decoder switches at the slot the offset
/// names. See `docs/joc.md`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SteepReading {
    /// `ts < joc_offset_ts`, exactly as clause 6.6.5 prints it.
    AsPrinted,
    /// `ts < joc_offset_ts - 1`: the one-based offset against the zero-based
    /// slot index, which is what Dolby's decoder does.
    #[default]
    Measured,
}

/// Where the interpolation of the first frame starts from, when no frame has
/// come before it.
///
/// Clause 6.6.5 requires the history to be zero before the first frame, so
/// the first frame ramps from zero to its own matrix. Another decoder may take
/// the frame's own first data point as the history instead, so that the frame
/// meets it from its first slot. The choice is for measuring which of the two
/// the Dolby decoder makes; the decode keeps the printed one.
///
/// It applies to the first frame after [`JocDecoder::new`] only: a splice
/// ([`JocDecoder::reset`]) forgets the history and the frame after it ramps
/// from zero whichever is chosen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FirstFrame {
    /// From the zero history, exactly as clause 6.6.5 prints it.
    #[default]
    Printed,
    /// The first frame's own first data point stands in for the history, so
    /// nothing ramps from zero. With one data point that is the frame's matrix
    /// in every slot, for the smooth slope as for the steep one. With two, the
    /// slots up to the second point meet the first, and the second is reached
    /// as clause 6.6.5 has it from the first: ramped over the second half of
    /// the frame for the smooth slope, switched to at its offset for the steep
    /// one. Only the start of the frame changes, never the second point.
    OwnMatrix,
}

/// What a zero of `joc_seq_count` after the first frame does to the
/// reconstruction (clause 6.3.3.3 names the splice and leaves what follows it
/// open).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SpliceRule {
    /// The history is forgotten and the frame that restarts the counter
    /// ramps from zero, as clause 6.6.5 has the first frame of a stream do.
    /// The decode.
    #[default]
    ResetRamp,
    /// The frame that restarts the counter gives every object a zero matrix
    /// in every slot it was coded for, and its own last data point becomes
    /// the history, so the frame after it interpolates from there
    /// ([`JocDecoder::mute`]). Nothing else is reset: not the banks, not the
    /// history of an object the frame does not carry. Every zero of a run of
    /// zeros is muted alike.
    ///
    /// Evidence, Dolby Reference Player 4.3: a run of zeros is measured, every
    /// zero of it muted at the start of a stream and in its middle (round 8,
    /// M9.4). One muted frame and the frame after it starting from the muted
    /// frame's own matrix are what the round 8 splices (M9.2) matched, 14 of
    /// 14 at 95.7 dB or more, but the preregistered class of that row is
    /// unresolved, so they are not a measured rule. Not measured at all: an
    /// object the muted frame does not carry keeping its history, and the
    /// frame after a run of zeros starting from the last muted frame's own
    /// matrix.
    MuteKeepOwn,
}

/// What a `joc_seq_count` that does not follow the one before, and is not
/// zero, does to the reconstruction (clause 6.3.3.3 gives the count and no
/// use for a gap in it).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum GapRule {
    /// The gap is counted and nothing else: the frame interpolates from the
    /// frame before it. The decode.
    #[default]
    Ignore,
    /// The history is forgotten and the frame after the gap ramps from zero
    /// ([`JocDecoder::reset`]), with nothing muted and the banks left alone.
    ///
    /// Evidence, Dolby Reference Player 4.3: what the round 8 gaps (M9.3)
    /// matched, 9 of 9 at 96.8 dB or more, but the preregistered class of
    /// that row is unresolved, so it is not a measured rule. Not measured: an
    /// object the frame after the gap does not carry.
    ResetRamp,
}

/// Which decoder the reconstruction follows where the standard either
/// prints a rule or prints none: the first frame of a stream, a splice of
/// the sequence counter and a gap in it.
///
/// [`JocCompat::Standard`] is what clause 6.6.5 prints, and the decode of
/// oadec 0.12.0 and earlier. [`JocCompat::Dolby`], the default since round
/// 10, follows Dolby's object decoder (Reference Player 4.3,
/// one Dolby build only): the first frame starts from its own matrix
/// (measured, round 7, M7.1b), every zero of the counter after the first
/// frame mutes its frame and keeps its matrix (a run of zeros measured,
/// round 8, M9.4; one zero matched, M9.2, class unresolved), and a gap ramps
/// from zero (matched, round 8, M9.3, class unresolved). What each rule rests
/// on, and what was not measured, is on [`SpliceRule::MuteKeepOwn`] and
/// [`GapRule::ResetRamp`] and in `docs/joc.md`. [`JocCompat::DolbyUnmuted`]
/// is [`JocCompat::Dolby`] but for the splice, which it treats as the
/// standard's reading does: the history forgotten, the frame ramped from
/// zero, nothing muted. It is the way between the two for a listener who
/// wants Dolby's first frame and gaps without the silence Dolby's decoder
/// leaves at a splice (round 10).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum JocCompat {
    /// Clause 6.6.5 as printed: the decode of 0.12.0 and earlier.
    Standard,
    /// Dolby's decoder, as far as it was measured. The default.
    #[default]
    Dolby,
    /// Dolby's first frame and gap, the standard's splice: nothing muted.
    DolbyUnmuted,
}

impl JocCompat {
    /// Where the first frame of a stream starts from.
    #[must_use]
    pub const fn first_frame(self) -> FirstFrame {
        match self {
            Self::Standard => FirstFrame::Printed,
            Self::Dolby | Self::DolbyUnmuted => FirstFrame::OwnMatrix,
        }
    }

    /// What a zero of the sequence counter after the first frame does.
    #[must_use]
    pub const fn splice(self) -> SpliceRule {
        match self {
            Self::Standard | Self::DolbyUnmuted => SpliceRule::ResetRamp,
            Self::Dolby => SpliceRule::MuteKeepOwn,
        }
    }

    /// What a gap in the sequence counter does.
    #[must_use]
    pub const fn gap(self) -> GapRule {
        match self {
            Self::Standard => GapRule::Ignore,
            Self::Dolby | Self::DolbyUnmuted => GapRule::ResetRamp,
        }
    }

    /// The mode's name on the command line and in the loss report.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Standard => "standard",
            Self::Dolby => "dolby",
            Self::DolbyUnmuted => "dolby-unmuted",
        }
    }
}

/// Data point `dp` of an object's side information, dequantized (clause
/// 6.6.4) and spread from the parameter bands over the subbands (table 54),
/// on the first `nch` channels: `[ch][sb]`.
fn data_point(info: &JocObject, dp: usize, nch: usize) -> [[f64; BANDS]; MAX_CHANNELS] {
    let map = band_map(info.num_bands);
    let mut m = [[0.0; BANDS]; MAX_CHANNELS];
    for (ch, out) in m.iter_mut().enumerate().take(nch) {
        let row: &[u8; MAX_BANDS] = &info.mtx_q[dp][ch];
        for (sb, v) in out.iter_mut().enumerate() {
            *v = dequantize(row[usize::from(map[sb])], info.quant_idx);
        }
    }
    m
}

/// `to - from` for the first `nch` channels, zero for the rest.
fn steps(
    from: &[[f64; BANDS]; MAX_CHANNELS],
    to: &[[f64; BANDS]; MAX_CHANNELS],
    nch: usize,
) -> [[f64; BANDS]; MAX_CHANNELS] {
    let mut out = [[0.0; BANDS]; MAX_CHANNELS];
    for ((o, f), t) in out.iter_mut().zip(from).zip(to).take(nch) {
        for ((o, f), t) in o.iter_mut().zip(f).zip(t) {
            *o = t - f;
        }
    }
    out
}

/// Object reconstruction state: the previous frame's matrices.
#[derive(Debug, Clone)]
pub struct JocDecoder {
    num_channels: usize,
    num_objects: usize,
    /// `joc_mix_mtx_prev[obj][ch][sb]`.
    prev: Vec<[[f64; BANDS]; MAX_CHANNELS]>,
    /// Interpolated matrix of the current frame: `[obj][ts][ch][sb]`.
    interp: Vec<Vec<[[f64; BANDS]; MAX_CHANNELS]>>,
    /// Time slots the subband samples run behind the side information,
    /// which is what the low-band quadrature filter of
    /// [`quadrature`] costs when the downmix carries the 90-degree phase
    /// shift. Zero without it.
    lag: usize,
    /// The last `lag` matrices of the previous frame, so that a slot held
    /// back across the frame boundary still meets the matrix it was coded
    /// with: `[obj][ts]`.
    carried: Vec<Vec<[[f64; BANDS]; MAX_CHANNELS]>>,
    /// Which reading of the steep switch point to apply.
    steep: SteepReading,
    /// Where the first frame starts from.
    first_frame: FirstFrame,
    /// A frame has been given since [`Self::new`] ([`Self::update`],
    /// [`Self::hold`] or [`Self::mute`]); a splice does not clear it.
    has_previous: bool,
}

impl JocDecoder {
    /// A decoder for `num_channels` downmix channels and `num_objects`
    /// objects, with zero history (clause 6.6.5, last paragraph).
    #[must_use]
    pub fn new(num_channels: usize, num_objects: usize) -> Self {
        let num_channels = num_channels.min(MAX_CHANNELS);
        let num_objects = num_objects.min(MAX_OBJECTS);
        Self {
            num_channels,
            num_objects,
            prev: vec![[[0.0; BANDS]; MAX_CHANNELS]; num_objects],
            interp: Vec::new(),
            lag: 0,
            carried: Vec::new(),
            steep: SteepReading::default(),
            first_frame: FirstFrame::default(),
            has_previous: false,
        }
    }

    /// Chooses where the first frame starts from. The default is
    /// [`FirstFrame::Printed`].
    pub fn set_first_frame(&mut self, first_frame: FirstFrame) {
        self.first_frame = first_frame;
    }

    /// Where the first frame starts from, as [`Self::set_first_frame`] chose.
    #[must_use]
    pub fn first_frame(&self) -> FirstFrame {
        self.first_frame
    }

    /// Chooses between the printed and the measured reading of the steep
    /// switch point (clause 6.6.5). The default is [`SteepReading::Measured`].
    pub fn set_steep_reading(&mut self, steep: SteepReading) {
        self.steep = steep;
    }

    /// Tells the decoder that the subband samples it will be given run
    /// `lag` time slots behind the side information, so that it holds the
    /// matrices back by the same amount.
    pub fn set_lag(&mut self, lag: usize) {
        self.lag = lag;
        self.carried = vec![vec![[[0.0; BANDS]; MAX_CHANNELS]; lag]; self.num_objects];
    }

    /// Forgets the history (after a splice).
    pub fn reset(&mut self) {
        self.prev.fill([[0.0; BANDS]; MAX_CHANNELS]);
        for obj in &mut self.carried {
            obj.fill([[0.0; BANDS]; MAX_CHANNELS]);
        }
    }

    /// Makes the first data point of `joc` the history of every object it
    /// carries, and zero that of the others: `joc` begins the objects anew in
    /// a stream that goes on, where neither the matrices from before nor a
    /// ramp from silence belong.
    pub fn adopt(&mut self, joc: &Joc) {
        self.reset();
        let nch = self.num_channels.min(joc.num_channels);
        for (prev, info) in self.prev.iter_mut().zip(&joc.objects) {
            if let Some(info) = info {
                *prev = data_point(info, 0, nch);
            }
        }
    }

    /// Keeps the tail of the frame that is about to be replaced, so that the
    /// slots still in the filter meet their own matrices.
    fn carry(&mut self) {
        if self.lag == 0 {
            return;
        }
        for obj in 0..self.num_objects {
            let Some(frame) = self.interp.get(obj) else {
                continue;
            };
            let n = frame.len();
            for k in 0..self.lag {
                // slot n - lag + k of the frame going out
                self.carried[obj][k] = frame[(n + k).saturating_sub(self.lag).min(n - 1)];
            }
        }
    }

    /// Number of objects.
    #[must_use]
    pub fn num_objects(&self) -> usize {
        self.num_objects
    }

    /// The interpolated matrix of time slot `ts` of the frame last given to
    /// [`Self::update`] or [`Self::hold`], `[ch][sb]`, as clause 6.6.5 makes
    /// it: before the lag of [`Self::set_lag`] moves it against the subband
    /// samples. `None` outside the frame or the objects.
    #[must_use]
    pub fn matrix(&self, obj: usize, ts: usize) -> Option<&[[f64; BANDS]; MAX_CHANNELS]> {
        self.interp.get(obj)?.get(ts)
    }

    /// The matrix [`Self::reconstruct`] applies to object `obj` in time slot
    /// `ts` of the frame in flight, `[ch][sb]`: [`Self::matrix`] after the lag
    /// of [`Self::set_lag`] has moved it, so that the first `lag` slots meet
    /// the tail of the frame before. Read only, for measuring (the object
    /// tap of the engine). `None` outside the frame or the objects.
    #[must_use]
    pub fn applied(&self, obj: usize, ts: usize) -> Option<&[[f64; BANDS]; MAX_CHANNELS]> {
        if ts < self.lag {
            self.carried.get(obj)?.get(ts)
        } else {
            self.interp.get(obj)?.get(ts - self.lag)
        }
    }

    /// Keeps the previous matrices for a frame without side information.
    pub fn hold(&mut self, num_ts: usize) {
        self.carry();
        self.frame_of(num_ts);
        for obj in 0..self.num_objects {
            for ts in 0..num_ts {
                self.interp[obj][ts] = self.prev[obj];
            }
        }
        self.has_previous = true;
    }

    /// [`SpliceRule::MuteKeepOwn`]: gives every object a zero matrix in every
    /// slot the frame's side information was coded for, and keeps what the
    /// frame carries as the history, so that the next frame interpolates
    /// from the frame's own last data point. An object the frame does not
    /// carry keeps the history it had (not measured). The lag moves the zero
    /// slots as it moves any matrix: the first `lag` slots still meet the
    /// tail of the frame before, and the next frame's first `lag` slots meet
    /// zero.
    pub fn mute(&mut self, joc: &Joc, num_ts: usize) {
        self.carry();
        self.frame_of(num_ts);
        for obj in &mut self.interp {
            obj.fill([[0.0; BANDS]; MAX_CHANNELS]);
        }
        let nch = self.num_channels.min(joc.num_channels);
        for obj in 0..self.num_objects {
            if let Some(Some(info)) = joc.objects.get(obj) {
                self.prev[obj] = data_point(info, info.num_dpoints - 1, nch);
            }
        }
        self.has_previous = true;
    }

    /// Makes the interpolated matrices a frame of `num_ts` slots.
    fn frame_of(&mut self, num_ts: usize) {
        if self.interp.len() != self.num_objects
            || self.interp.first().is_some_and(|v| v.len() != num_ts)
        {
            self.interp = vec![vec![[[0.0; BANDS]; MAX_CHANNELS]; num_ts]; self.num_objects];
        }
    }

    /// Computes the interpolated matrices of a frame with `num_ts` time slots
    /// from its side information (clauses 6.6.4 and 6.6.5). Objects absent
    /// from the payload keep the previous matrix.
    pub fn update(&mut self, joc: &Joc, num_ts: usize) {
        self.carry();
        self.frame_of(num_ts);
        let nch = self.num_channels.min(joc.num_channels);
        for obj in 0..self.num_objects {
            let Some(Some(info)) = joc.objects.get(obj) else {
                // absent: hold the previous matrix
                for ts in 0..num_ts {
                    self.interp[obj][ts] = self.prev[obj];
                }
                continue;
            };
            self.update_object(obj, info, nch, num_ts);
        }
        self.has_previous = true;
    }

    #[allow(
        clippy::needless_range_loop,
        reason = "channel and subband indices address several parallel arrays"
    )]
    fn update_object(&mut self, obj: usize, info: &JocObject, nch: usize, num_ts: usize) {
        // dequantized data points: [dp][ch][sb]
        let dq: Vec<[[f64; BANDS]; MAX_CHANNELS]> = (0..info.num_dpoints)
            .map(|dp| data_point(info, dp, nch))
            .collect();
        // the first frame of a stream starts from the zero history (clause
        // 6.6.5) unless its own first data point is to stand in for it
        let own = !self.has_previous && self.first_frame == FirstFrame::OwnMatrix;
        let prev = if own { dq[0] } else { self.prev[obj] };
        let steep = self.steep;
        let interp = &mut self.interp[obj];
        let n = num_ts as f64;
        match info.slope {
            Slope::Smooth => {
                // The steps between the points are taken once, not once a
                // time slot, and the two halves of a two-point slope run as
                // two loops instead of a branch on every value: each value is
                // the same sum of the same products as before.
                let first = steps(&prev, &dq[0], nch);
                if info.num_dpoints == 1 {
                    for ts in 0..num_ts {
                        let f = (ts as f64 + 1.0) / n;
                        for ch in 0..nch {
                            for sb in 0..BANDS {
                                interp[ts][ch][sb] = prev[ch][sb] + f * first[ch][sb];
                            }
                        }
                    }
                } else {
                    let ts_2 = num_ts / 2;
                    for ts in 0..ts_2.min(num_ts) {
                        let k = ts as f64 + 1.0;
                        for ch in 0..nch {
                            for sb in 0..BANDS {
                                interp[ts][ch][sb] = prev[ch][sb] + k * first[ch][sb] / ts_2 as f64;
                            }
                        }
                    }
                    let second = steps(&dq[0], &dq[1], nch);
                    for ts in ts_2..num_ts {
                        let k = (ts - ts_2 + 1) as f64;
                        for ch in 0..nch {
                            for sb in 0..BANDS {
                                interp[ts][ch][sb] =
                                    dq[0][ch][sb] + k * second[ch][sb] / (num_ts - ts_2) as f64;
                            }
                        }
                    }
                }
            }
            Slope::Steep => {
                // `joc_offset_ts` is one-based and `ts` is not; see
                // `SteepReading`.
                let back = usize::from(steep == SteepReading::Measured);
                let o0 = usize::from(info.offset_ts[0]).saturating_sub(back);
                let o1 = usize::from(info.offset_ts[1]).saturating_sub(back);
                for ts in 0..num_ts {
                    let src: &[[f64; BANDS]; MAX_CHANNELS] = if info.num_dpoints == 1 {
                        if ts < o0 { &prev } else { &dq[0] }
                    } else if ts < o0 {
                        &prev
                    } else if ts < o1 {
                        &dq[0]
                    } else {
                        &dq[1]
                    };
                    interp[ts] = *src;
                }
            }
        }
        self.prev[obj] = dq[info.num_dpoints - 1];
    }

    /// Reconstructs the objects of one time slot (clause 6.6.6):
    /// `out[obj] = sum_ch input[ch] * m[obj][ts][ch]`.
    pub fn reconstruct(&self, ts: usize, input: &[[Complex; BANDS]], out: &mut [[Complex; BANDS]]) {
        for (obj, o) in out.iter_mut().enumerate().take(self.num_objects) {
            self.reconstruct_object(obj, ts, input, o);
        }
    }

    /// [`Self::reconstruct`] for object `obj` alone.
    ///
    /// # Panics
    /// Where [`Self::applied`] has no matrix for the object and time slot.
    #[allow(
        clippy::needless_range_loop,
        reason = "channel and subband indices address several parallel arrays"
    )]
    pub fn reconstruct_object(
        &self,
        obj: usize,
        ts: usize,
        input: &[[Complex; BANDS]],
        out: &mut [Complex; BANDS],
    ) {
        let nch = self.num_channels.min(input.len());
        let m = if ts < self.lag {
            &self.carried[obj][ts]
        } else {
            &self.interp[obj][ts - self.lag]
        };
        for sb in 0..BANDS {
            let mut acc = Complex::default();
            for ch in 0..nch {
                acc = acc.plus(input[ch][sb].scale(m[ch][sb]));
            }
            out[sb] = acc;
        }
    }
}

#[cfg(test)]
mod platform_bits;

#[cfg(test)]
mod tests {
    use super::*;
    use oadec_emdf::joc::{Joc, JocObject};

    /// One frame of side information for a single object, with the branch of
    /// clause 6.6.5 the test wants.
    fn one_object(
        slope: Slope,
        num_dpoints: usize,
        offset_ts: [u8; 2],
        dp: &[[u8; 5]],
        nch: usize,
    ) -> Joc {
        let mut mtx_q = Vec::new();
        for (d, row) in dp.iter().enumerate().take(num_dpoints) {
            let mut m = [[0u8; oadec_emdf::joc::MAX_BANDS]; oadec_emdf::joc::MAX_CHANNELS];
            for (ch, slot) in m.iter_mut().enumerate().take(nch) {
                // a distinct value per channel, per band and per data point, so
                // that a branch reading the wrong one of the three shows up
                for (pb, v) in slot.iter_mut().enumerate().take(4) {
                    *v = row[ch] + pb as u8 + d as u8;
                }
            }
            mtx_q.push(m);
        }
        Joc {
            dmx_config: 3,
            num_channels: nch,
            num_objects: 1,
            ext_config: 0,
            clipgain: 1.0,
            seq_count: 1,
            objects: vec![Some(JocObject {
                num_bands: 3,
                sparse: false,
                quant_idx: 1,
                slope,
                num_dpoints,
                offset_ts,
                mtx_q,
                sparse_channel: None,
            })],
            bits_used: 0,
            padding_zero: true,
        }
    }

    /// The matrix coefficient the decoder would apply to channel `ch`,
    /// subband `sb`, time slot `ts`, read out through the public interface: a
    /// unit impulse in one channel comes out of `reconstruct` as that
    /// coefficient.
    fn coefficient(d: &JocDecoder, ts: usize, ch: usize, sb: usize, nch: usize) -> f64 {
        let mut input = vec![[Complex::default(); BANDS]; nch];
        input[ch][sb] = Complex { re: 1.0, im: 0.0 };
        let mut out = vec![[Complex::default(); BANDS]; 1];
        d.reconstruct(ts, &input, &mut out);
        out[0][sb].re
    }

    /// Clause 6.6.5, pseudo-code 6, restated here rather than shared with the
    /// implementation, so that the test can disagree with it.
    fn expected(
        branch: (Slope, usize, [u8; 2]),
        points: (f64, f64, f64),
        ts: usize,
        num_ts: usize,
    ) -> f64 {
        let (slope, num_dpoints, offset_ts) = branch;
        let (prev, d0, d1) = points;
        match slope {
            Slope::Smooth if num_dpoints == 1 => {
                prev + (ts as f64 + 1.0) * (d0 - prev) / num_ts as f64
            }
            Slope::Smooth => {
                let ts_2 = num_ts / 2;
                if ts < ts_2 {
                    prev + (ts as f64 + 1.0) * (d0 - prev) / ts_2 as f64
                } else {
                    d0 + (ts - ts_2 + 1) as f64 * (d1 - d0) / (num_ts - ts_2) as f64
                }
            }
            Slope::Steep if num_dpoints == 1 => {
                if ts < usize::from(offset_ts[0]) {
                    prev
                } else {
                    d0
                }
            }
            Slope::Steep => {
                if ts < usize::from(offset_ts[0]) {
                    prev
                } else if ts < usize::from(offset_ts[1]) {
                    d0
                } else {
                    d1
                }
            }
        }
    }

    /// All four branches of clause 6.6.5, pseudo-code 6, read exactly as the
    /// clause prints them.
    ///
    /// Two of them -- smooth and steep with two data points -- have never
    /// occurred in any real stream measured: 0 of 32 493 245 object updates in
    /// 31 JOC streams. No encoder on hand emits them either; DEE 5.2.1 writes
    /// one data point at every data rate it offers, even for objects moving
    /// four times per frame. So this is the only thing holding them: it proves
    /// the implementation matches the printed pseudo-code, and not that Dolby
    /// agrees with the printed pseudo-code -- on the steep switch point it
    /// does not, which is why the reading is selectable and why the default is
    /// the other one. See `steep_switches_one_slot_before_the_printed_reading`.
    #[test]
    fn every_interpolation_branch_matches_pseudocode_6() {
        const NCH: usize = 5;
        const NUM_TS: usize = 24;
        let cases: [(Slope, usize, [u8; 2]); 4] = [
            (Slope::Smooth, 1, [0, 0]),
            (Slope::Smooth, 2, [0, 0]),
            (Slope::Steep, 1, [7, 0]),
            (Slope::Steep, 2, [7, 17]),
        ];
        for (slope, num_dpoints, offset_ts) in cases {
            let mut d = JocDecoder::new(NCH, 1);
            d.set_steep_reading(SteepReading::AsPrinted);
            // the history is zero before the first frame (clause 6.6.5)
            let first = one_object(
                slope,
                num_dpoints,
                offset_ts,
                &[[120, 90, 150, 60, 100]; 2],
                NCH,
            );
            d.update(&first, NUM_TS);
            // a second frame, so `prev` is not zero for the branch under test
            let second = one_object(
                slope,
                num_dpoints,
                offset_ts,
                &[[80, 130, 40, 170, 96]; 2],
                NCH,
            );
            let prev_q = [120u8, 90, 150, 60, 100];
            let dp_q = [80u8, 130, 40, 170, 96];
            d.update(&second, NUM_TS);

            let map = band_map(3);
            for ts in 0..NUM_TS {
                for ch in 0..NCH {
                    for sb in [0usize, 17, 63] {
                        let pb = usize::from(map[sb]);
                        // the first frame's last data point is what `prev` holds
                        let prev = dequantize(prev_q[ch] + (num_dpoints - 1) as u8 + pb as u8, 1);
                        let d0 = dequantize(dp_q[ch] + pb as u8, 1);
                        let d1 = dequantize(dp_q[ch] + 1 + pb as u8, 1);
                        let want =
                            expected((slope, num_dpoints, offset_ts), (prev, d0, d1), ts, NUM_TS);
                        let got = coefficient(&d, ts, ch, sb, NCH);
                        assert!(
                            (got - want).abs() < 1e-12,
                            "{slope:?} with {num_dpoints} data point(s), ts {ts}, ch {ch}, sb {sb}: {got} != {want}"
                        );
                    }
                }
            }
        }
    }

    /// The default reading switches one slot before the printed one, at the
    /// slot `joc_offset_ts` names rather than the slot after it.
    ///
    /// `joc_offset_ts` is `joc_offset_ts_bits + 1` (clause 6.3.4.4) and `ts`
    /// counts from zero, so comparing the two directly, as pseudo-code 6
    /// prints it, is one-based against zero-based. Dolby's decoder switches
    /// at the named slot. Measured on four titles: title-080's worst object
    /// moves from 25,24 dB to 49,93 dB against Dolby's object decoder and its
    /// median from 47,76 to 65,44; title-157's frame 581 from 23,51 dB
    /// to 58,90; the two titles whose steep objects fall outside the window do
    /// not move at all. A sweep of the switch position over +/-3 slots has its
    /// optimum exactly here and nowhere near it: the neighbouring positions
    /// give 27,09 and 25,24 dB where this one gives 49,93. See `docs/joc.md`.
    #[test]
    fn steep_switches_one_slot_before_the_printed_reading() {
        const NCH: usize = 5;
        const NUM_TS: usize = 24;
        const OFFSET: u8 = 7;
        let mut printed = JocDecoder::new(NCH, 1);
        printed.set_steep_reading(SteepReading::AsPrinted);
        let mut measured = JocDecoder::new(NCH, 1);
        for d in [&mut printed, &mut measured] {
            d.update(
                &one_object(
                    Slope::Steep,
                    1,
                    [OFFSET, 0],
                    &[[96, 96, 96, 96, 96]; 2],
                    NCH,
                ),
                NUM_TS,
            );
            d.update(
                &one_object(
                    Slope::Steep,
                    1,
                    [OFFSET, 0],
                    &[[40, 40, 40, 40, 40]; 2],
                    NCH,
                ),
                NUM_TS,
            );
        }
        let before = dequantize(96, 1);
        let after = dequantize(40, 1);
        assert!((before - after).abs() > 1e-9, "the test needs two values");
        for ts in 0..NUM_TS {
            let want_printed = if ts < usize::from(OFFSET) {
                before
            } else {
                after
            };
            let want_measured = if ts + 1 < usize::from(OFFSET) {
                before
            } else {
                after
            };
            assert!(
                (coefficient(&printed, ts, 0, 0, NCH) - want_printed).abs() < 1e-12,
                "printed reading, ts {ts}"
            );
            assert!(
                (coefficient(&measured, ts, 0, 0, NCH) - want_measured).abs() < 1e-12,
                "measured reading, ts {ts}"
            );
        }
        // the one slot the two readings disagree about
        let ts = usize::from(OFFSET) - 1;
        assert!((coefficient(&printed, ts, 0, 0, NCH) - before).abs() < 1e-12);
        assert!((coefficient(&measured, ts, 0, 0, NCH) - after).abs() < 1e-12);

        // Both offsets of the two-data-point branch take the same correction.
        // No stream measured carries that branch, so this pins the code and
        // not agreement with Dolby.
        const O0: u8 = 7;
        const O1: u8 = 17;
        let mut two = JocDecoder::new(NCH, 1);
        two.update(
            &one_object(Slope::Steep, 2, [O0, O1], &[[96, 96, 96, 96, 96]; 2], NCH),
            NUM_TS,
        );
        two.update(
            &one_object(
                Slope::Steep,
                2,
                [O0, O1],
                &[[40, 40, 40, 40, 40], [170, 170, 170, 170, 170]],
                NCH,
            ),
            NUM_TS,
        );
        // `one_object` adds the data-point index to every value, so the first
        // frame ends at 97 and the second frame's points are 40 and 171
        let (prev, dp0, dp1) = (dequantize(97, 1), dequantize(40, 1), dequantize(171, 1));
        for ts in 0..NUM_TS {
            let want = if ts + 1 < usize::from(O0) {
                prev
            } else if ts + 1 < usize::from(O1) {
                dp0
            } else {
                dp1
            };
            assert!(
                (coefficient(&two, ts, 0, 0, NCH) - want).abs() < 1e-12,
                "two data points, ts {ts}"
            );
        }
    }

    /// The two branches with two data points reach the second matrix and the
    /// two with one do not, which is the whole difference between them and the
    /// reason a test that only checked the endpoints would pass either way.
    #[test]
    fn the_second_data_point_is_reached_only_when_there_is_one() {
        const NCH: usize = 5;
        const NUM_TS: usize = 24;
        for (slope, offset_ts) in [(Slope::Smooth, [0u8, 0]), (Slope::Steep, [7, 17])] {
            let mut d = JocDecoder::new(NCH, 1);
            d.set_steep_reading(SteepReading::AsPrinted);
            d.update(
                &one_object(slope, 2, offset_ts, &[[96, 96, 96, 96, 96]; 2], NCH),
                NUM_TS,
            );
            // first data point 40, second 170, so the two are far apart
            let joc = one_object(
                slope,
                2,
                offset_ts,
                &[[40, 40, 40, 40, 40], [170, 170, 170, 170, 170]],
                NCH,
            );
            d.update(&joc, NUM_TS);
            let last = coefficient(&d, NUM_TS - 1, 0, 0, NCH);
            let second = dequantize(joc.objects[0].as_ref().unwrap().mtx_q[1][0][0], 1);
            assert!(
                (last - second).abs() < 1e-12,
                "{slope:?}: the last slot should hold the second data point, {last} != {second}"
            );
        }
    }

    /// A switch offset the frame cannot hold.
    ///
    /// `joc_offset_ts_bits` is five bits and clause 6.3.4.4 adds one, so the
    /// field carries 1 to 32 while a frame is 24 time slots. Every value from 1
    /// to 24 occurs in real streams and nothing above 24 does -- which is how
    /// the field is known to be one-based -- but a malformed stream can transmit
    /// 25 to 32, and the decoder has to do something defined with it.
    ///
    /// What it does is hold the previous matrix for the whole frame, which is
    /// the limit of the rule rather than a special case: the switch is at a slot
    /// this frame never reaches.
    #[test]
    fn an_offset_the_frame_cannot_hold_leaves_the_previous_matrix_alone() {
        const NCH: usize = 5;
        const NUM_TS: usize = 24;
        for offset in 25u8..=32 {
            let mut d = JocDecoder::new(NCH, 1);
            // Two frames of the same matrix first, so that every slot the
            // reconstruction can reach -- including the ones the lag takes from
            // the frame before -- already holds it. Steep with offset 1
            // switches at the first slot, so there is no ramp anywhere in them.
            // 96 is the code that dequantises to zero gain at quant_idx 1, so
            // it would make this hold nothing and prove nothing
            let settle = one_object(Slope::Steep, 1, [1, 0], &[[150, 150, 150, 150, 150]], NCH);
            d.update(&settle, NUM_TS);
            d.update(&settle, NUM_TS);
            let held = coefficient(&d, NUM_TS - 1, 0, 0, NCH);
            assert!(
                held.abs() > 1e-9,
                "the matrix to hold is zero, so nothing is being tested"
            );
            let joc = one_object(Slope::Steep, 1, [offset, 0], &[[30, 30, 30, 30, 30]], NCH);
            d.update(&joc, NUM_TS);
            for ts in 0..NUM_TS {
                let got = coefficient(&d, ts, 0, 0, NCH);
                assert!(
                    (got - held).abs() < 1e-12,
                    "offset {offset}, slot {ts}: {got} is not the matrix that was held, {held}"
                );
            }
        }
    }

    /// Clause 6.6.4 by hand, `quant_idx` 1: `(150 - 96) * 820 / 8192`.
    const FIRST_150: f64 = 5.405_273_437_5;
    /// The same for code 120: `(120 - 96) * 820 / 8192`.
    const FIRST_120: f64 = 2.402_343_75;

    /// The first frame of a decoder that has seen none: one object, code 150
    /// on channel 0 and 120 on channel 1 in the lowest parameter band (the
    /// subband 0 this reads), 96 -- zero gain -- elsewhere.
    fn first_frame_of(slope: Slope, offset_ts: [u8; 2]) -> Joc {
        one_object(slope, 1, offset_ts, &[[150, 120, 96, 96, 96]], 5)
    }

    /// Round 7, P4: today's first frame, held. The history is zero before the
    /// first frame (clause 6.6.5, last paragraph), so a smooth first frame
    /// with one data point is `(ts + 1) / 24` of its own matrix in slot `ts`,
    /// and a steep one is zero before its switch and its matrix from there.
    /// The values are worked out by hand from clause 6.6.4, not read back.
    #[test]
    fn the_first_frame_ramps_from_zero_as_printed_by_default() {
        const NCH: usize = 5;
        const NUM_TS: usize = 24;
        let mut d = JocDecoder::new(NCH, 1);
        assert_eq!(d.first_frame(), FirstFrame::Printed, "the default");
        d.update(&first_frame_of(Slope::Smooth, [0, 0]), NUM_TS);
        for ts in 0..NUM_TS {
            let f = (ts as f64 + 1.0) / NUM_TS as f64;
            for (ch, own) in [(0, FIRST_150), (1, FIRST_120)] {
                let got = coefficient(&d, ts, ch, 0, NCH);
                assert!(
                    (got - f * own).abs() < 1e-12,
                    "smooth, slot {ts}, channel {ch}: {got} != {}",
                    f * own
                );
            }
        }
        // steep, offset 7, the measured reading: the switch is at slot 6
        let mut d = JocDecoder::new(NCH, 1);
        d.update(&first_frame_of(Slope::Steep, [7, 0]), NUM_TS);
        for ts in 0..NUM_TS {
            let want = if ts < 6 { 0.0 } else { FIRST_150 };
            let got = coefficient(&d, ts, 0, 0, NCH);
            assert!((got - want).abs() < 1e-12, "steep, slot {ts}: {got}");
        }
    }

    /// Round 7, P4, hypothesis H-A1 of the JOC research: with
    /// [`FirstFrame::OwnMatrix`] the first frame meets its own matrix in every
    /// slot, smooth or steep, so nothing ramps from zero.
    #[test]
    fn with_its_own_matrix_the_first_frame_holds_it_in_every_slot() {
        const NCH: usize = 5;
        const NUM_TS: usize = 24;
        for (slope, offset_ts) in [(Slope::Smooth, [0u8, 0]), (Slope::Steep, [7, 0])] {
            let mut d = JocDecoder::new(NCH, 1);
            d.set_first_frame(FirstFrame::OwnMatrix);
            assert_eq!(d.first_frame(), FirstFrame::OwnMatrix);
            d.update(&first_frame_of(slope, offset_ts), NUM_TS);
            for ts in 0..NUM_TS {
                for (ch, own) in [(0, FIRST_150), (1, FIRST_120)] {
                    let got = coefficient(&d, ts, ch, 0, NCH);
                    assert!(
                        (got - own).abs() < 1e-12,
                        "{slope:?}, slot {ts}, channel {ch}: {got} != {own}"
                    );
                }
            }
        }
    }

    /// The same for code 121, the second data point [`first_frame_of_two`]
    /// gives channel 0: `(121 - 96) * 820 / 8192`.
    const SECOND_121: f64 = 2.502_441_406_25;

    /// [`first_frame_of`] with two data points: code 150 then 121 on channel
    /// 0 (the second point of `one_object` adds one to its row).
    fn first_frame_of_two(slope: Slope, offset_ts: [u8; 2]) -> Joc {
        one_object(
            slope,
            2,
            offset_ts,
            &[[150, 120, 96, 96, 96], [120, 120, 96, 96, 96]],
            5,
        )
    }

    /// Round 7 fix: [`FirstFrame::OwnMatrix`] with two data points stands the
    /// first point in for the history and nothing else. The smooth slope
    /// holds the first point over the first half of the frame and ramps to
    /// the second over the other half; the steep one holds the first up to
    /// its second offset and switches there. Worked out by hand from clause
    /// 6.6.5, not read back; the printed start is beside it, so the two are
    /// seen to differ only before the second point.
    #[test]
    fn with_its_own_matrix_a_first_frame_of_two_points_still_reaches_the_second() {
        const NCH: usize = 5;
        const NUM_TS: usize = 24;
        const HALF: usize = NUM_TS / 2;
        let mut own = JocDecoder::new(NCH, 1);
        own.set_first_frame(FirstFrame::OwnMatrix);
        own.update(&first_frame_of_two(Slope::Smooth, [0, 0]), NUM_TS);
        let mut printed = JocDecoder::new(NCH, 1);
        printed.update(&first_frame_of_two(Slope::Smooth, [0, 0]), NUM_TS);
        for ts in 0..NUM_TS {
            let (want, want_printed) = if ts < HALF {
                let f = (ts as f64 + 1.0) / HALF as f64;
                (FIRST_150, f * FIRST_150)
            } else {
                let f = (ts - HALF + 1) as f64 / (NUM_TS - HALF) as f64;
                let v = FIRST_150 + f * (SECOND_121 - FIRST_150);
                (v, v)
            };
            let got = coefficient(&own, ts, 0, 0, NCH);
            assert!(
                (got - want).abs() < 1e-12,
                "smooth, slot {ts}: {got} != {want}"
            );
            let got = coefficient(&printed, ts, 0, 0, NCH);
            assert!(
                (got - want_printed).abs() < 1e-12,
                "smooth printed, slot {ts}: {got} != {want_printed}"
            );
        }
        // steep, offsets 7 and 13, the measured reading: switches at slots 6
        // and 12
        let mut own = JocDecoder::new(NCH, 1);
        own.set_first_frame(FirstFrame::OwnMatrix);
        own.update(&first_frame_of_two(Slope::Steep, [7, 13]), NUM_TS);
        for ts in 0..NUM_TS {
            let want = if ts < 12 { FIRST_150 } else { SECOND_121 };
            let got = coefficient(&own, ts, 0, 0, NCH);
            assert!(
                (got - want).abs() < 1e-12,
                "steep, slot {ts}: {got} != {want}"
            );
        }
    }

    /// Round 7, decision K17: [`FirstFrame::OwnMatrix`] is for the first frame
    /// of a stream only. After a splice the history is forgotten and the next
    /// frame ramps from zero as clause 6.6.5 prints it, whichever is chosen;
    /// and the second frame interpolates from the first as it always does.
    #[test]
    fn own_matrix_holds_for_the_first_frame_of_the_stream_and_not_after_a_splice() {
        const NCH: usize = 5;
        const NUM_TS: usize = 24;
        let mut d = JocDecoder::new(NCH, 1);
        d.set_first_frame(FirstFrame::OwnMatrix);
        d.update(&first_frame_of(Slope::Smooth, [0, 0]), NUM_TS);
        assert!((coefficient(&d, 0, 0, 0, NCH) - FIRST_150).abs() < 1e-12);
        // the second frame, code 120 on channel 0: from 150 towards 120
        let second = one_object(Slope::Smooth, 1, [0, 0], &[[120, 120, 96, 96, 96]], NCH);
        d.update(&second, NUM_TS);
        for ts in 0..NUM_TS {
            let f = (ts as f64 + 1.0) / NUM_TS as f64;
            let want = FIRST_150 + f * (FIRST_120 - FIRST_150);
            let got = coefficient(&d, ts, 0, 0, NCH);
            assert!((got - want).abs() < 1e-12, "second frame, slot {ts}: {got}");
        }
        d.reset();
        d.update(&first_frame_of(Slope::Smooth, [0, 0]), NUM_TS);
        for ts in 0..NUM_TS {
            let want = (ts as f64 + 1.0) / NUM_TS as f64 * FIRST_150;
            let got = coefficient(&d, ts, 0, 0, NCH);
            assert!(
                (got - want).abs() < 1e-12,
                "after the splice, slot {ts}: {got}"
            );
        }
    }

    /// Round 8, WP1, `SpliceRule::MuteKeepOwn` with two data points: the
    /// history the muted frame leaves is its last data point, not its first,
    /// as an unmuted frame's would be. The muted frame meets zero in every
    /// slot, every channel and every subband.
    #[test]
    fn a_muted_frame_with_two_data_points_hands_on_its_second() {
        const NCH: usize = 5;
        const NUM_TS: usize = 24;
        // `one_object` codes the second data point one above the first: code
        // 121 on channel 0 in the lowest band, `(121 - 96) * 820 / 8192`
        const SECOND_121: f64 = 2.502_441_406_25;
        let mut d = JocDecoder::new(NCH, 1);
        d.update(&first_frame_of(Slope::Smooth, [0, 0]), NUM_TS);
        d.mute(&first_frame_of_two(Slope::Smooth, [0, 0]), NUM_TS);
        for ts in 0..NUM_TS {
            let m = d.applied(0, ts).expect("a matrix");
            assert!(
                m.iter().all(|row| row.iter().all(|&v| v == 0.0)),
                "slot {ts} of the muted frame"
            );
        }
        // a next frame of zero gain (code 96): from the second point to zero
        d.update(
            &one_object(Slope::Smooth, 1, [0, 0], &[[96, 96, 96, 96, 96]], NCH),
            NUM_TS,
        );
        for ts in 0..NUM_TS {
            let f = (ts as f64 + 1.0) / NUM_TS as f64;
            let want = SECOND_121 * (1.0 - f) + f * (96.0 - 96.0);
            let got = coefficient(&d, ts, 0, 0, NCH);
            assert!(
                (got - want).abs() < 1e-12,
                "slot {ts} after the mute: {got} != {want} (the first point would give {})",
                FIRST_150 * (1.0 - f)
            );
        }
    }

    /// Round 8, WP1: `JocCompat::Standard` is the decode, rule for rule, and
    /// `JocCompat::Dolby` is its three rules and nothing else.
    #[test]
    fn each_compat_names_its_three_rules() {
        assert_eq!(JocCompat::default(), JocCompat::Dolby);
        let standard = JocCompat::Standard;
        assert_eq!(standard.first_frame(), FirstFrame::default());
        assert_eq!(standard.splice(), SpliceRule::default());
        assert_eq!(standard.gap(), GapRule::default());
        assert_eq!(
            (
                FirstFrame::default(),
                SpliceRule::default(),
                GapRule::default()
            ),
            (FirstFrame::Printed, SpliceRule::ResetRamp, GapRule::Ignore)
        );
        let dolby = JocCompat::Dolby;
        assert_eq!(
            (dolby.first_frame(), dolby.splice(), dolby.gap()),
            (
                FirstFrame::OwnMatrix,
                SpliceRule::MuteKeepOwn,
                GapRule::ResetRamp
            )
        );
    }

    /// Round 10: `JocCompat::DolbyUnmuted` is Dolby's first frame and gap
    /// with the standard's splice, and each mode has its own name.
    #[test]
    fn dolby_unmuted_is_dolby_but_for_the_splice() {
        let unmuted = JocCompat::DolbyUnmuted;
        assert_eq!(
            (unmuted.first_frame(), unmuted.splice(), unmuted.gap()),
            (
                FirstFrame::OwnMatrix,
                SpliceRule::ResetRamp,
                GapRule::ResetRamp
            )
        );
        assert_eq!(unmuted.splice(), JocCompat::Standard.splice());
        assert_eq!(
            [
                JocCompat::Standard.name(),
                JocCompat::Dolby.name(),
                unmuted.name()
            ],
            ["standard", "dolby", "dolby-unmuted"]
        );
    }

    /// One frame of side information for two objects, smooth with one data
    /// point: object `obj` has code `codes[obj]` on every channel and in every
    /// band, or is absent (`b_joc_obj_present` 0) where it is `None`.
    fn two_objects(codes: [Option<u8>; 2], nch: usize) -> Joc {
        let objects = codes
            .iter()
            .map(|code| {
                code.map(|q| {
                    let mut m = [[0u8; oadec_emdf::joc::MAX_BANDS]; oadec_emdf::joc::MAX_CHANNELS];
                    for row in m.iter_mut().take(nch) {
                        row.fill(q);
                    }
                    JocObject {
                        num_bands: 1,
                        sparse: false,
                        quant_idx: 1,
                        slope: Slope::Smooth,
                        num_dpoints: 1,
                        offset_ts: [0, 0],
                        mtx_q: vec![m],
                        sparse_channel: None,
                    }
                })
            })
            .collect();
        Joc {
            dmx_config: 3,
            num_channels: nch,
            num_objects: 2,
            ext_config: 0,
            clipgain: 1.0,
            seq_count: 0,
            objects,
            bits_used: 0,
            padding_zero: true,
        }
    }

    /// Round 8, WP1, hypothesis H-A1 (`SpliceRule::MuteKeepOwn`): the frame
    /// that restarts the counter gives every object a zero matrix in every
    /// slot it was coded for, and the frame after it interpolates from the
    /// muted frame's own data point -- not from zero, which is what `cut`
    /// does (H-B1, the wrong model by round 8's measurements), and not from
    /// the frame before the mute. An object the muted frame does not carry
    /// keeps the history it had. With a lag the zero slots move with it:
    /// the muted frame's first `lag` slots still meet the tail of the frame
    /// before, and the next frame's first `lag` slots meet zero.
    ///
    /// The matrices move from frame to frame, so the three histories the
    /// next frame could start from are three different values; every value
    /// is worked out by hand from clause 6.6.4 (`dequantize`) and the
    /// smooth interpolation of clause 6.6.5.
    #[test]
    #[allow(
        clippy::needless_range_loop,
        reason = "slot and object index the decoder's matrices and the tail alike"
    )]
    fn mute_keep_own_zeroes_the_frame_and_keeps_its_matrix() {
        const NCH: usize = 5;
        const NUM_TS: usize = 24;
        // codes: two frames before, the muted frame (object 1 absent), the next
        let before = [
            two_objects([Some(150), Some(120)], NCH),
            two_objects([Some(60), Some(170)], NCH),
        ];
        let muted = two_objects([Some(130), None], NCH);
        let next = two_objects([Some(40), Some(80)], NCH);
        let q = |code: u8| dequantize(code, 1);
        // what each object's history is after the muted frame: object 0 its
        // own data point in the muted frame, object 1 the frame before's
        let history = [q(130), q(170)];
        let target = [q(40), q(80)];
        for lag in [0usize, 3] {
            let mut d = JocDecoder::new(NCH, 2);
            d.set_lag(lag);
            for joc in &before {
                d.update(joc, NUM_TS);
            }
            // the tail of the frame before the mute, which the lag carries
            let tail: Vec<[f64; 2]> = (NUM_TS - lag..NUM_TS)
                .map(|t| [0, 1].map(|obj| d.matrix(obj, t).expect("a matrix")[0][0]))
                .collect();
            d.mute(&muted, NUM_TS);
            for ts in 0..NUM_TS {
                for obj in 0..2 {
                    let got = d.applied(obj, ts).expect("a matrix")[0][0];
                    let want = if ts < lag { tail[ts][obj] } else { 0.0 };
                    assert!(
                        (got - want).abs() < 1e-12,
                        "lag {lag}, muted frame, slot {ts}, object {obj}: {got} != {want}"
                    );
                }
            }
            d.update(&next, NUM_TS);
            for ts in 0..NUM_TS {
                for obj in 0..2 {
                    let got = d.applied(obj, ts).expect("a matrix")[0][0];
                    let want = if ts < lag {
                        0.0
                    } else {
                        let f = (ts - lag + 1) as f64 / NUM_TS as f64;
                        history[obj] + f * (target[obj] - history[obj])
                    };
                    assert!(
                        (got - want).abs() < 1e-12,
                        "lag {lag}, the frame after the mute, slot {ts}, object {obj}: {got} != {want} \
                         (from the history {}, a ramp from zero would give {})",
                        history[obj],
                        (ts as f64 + 1.0) / NUM_TS as f64 * target[obj]
                    );
                }
            }
        }
    }

    /// What `applied` reads is what `reconstruct` multiplies by, slot by slot,
    /// with and without a lag: in the slots the lag fills from the frame
    /// before as in the rest.
    #[test]
    fn the_applied_matrix_is_the_one_the_reconstruction_uses() {
        const NCH: usize = 5;
        const NUM_TS: usize = 24;
        let input: Vec<[Complex; BANDS]> = (0..NCH)
            .map(|ch| {
                std::array::from_fn(|sb| Complex {
                    re: 1.0 + ch as f64 + sb as f64 / 64.0,
                    im: 0.5 - ch as f64 * 0.25 + sb as f64 / 128.0,
                })
            })
            .collect();
        for lag in [0usize, 3] {
            let mut d = JocDecoder::new(NCH, 1);
            d.set_lag(lag);
            // a ramp in the second frame, from a different first one, so that
            // every slot and the carried ones differ
            d.update(
                &one_object(Slope::Steep, 1, [1, 0], &[[150, 120, 100, 80, 60]], NCH),
                NUM_TS,
            );
            d.update(
                &one_object(Slope::Smooth, 1, [0, 0], &[[40, 60, 80, 100, 120]], NCH),
                NUM_TS,
            );
            let mut seen = std::collections::HashSet::new();
            for ts in 0..NUM_TS {
                let m = *d.applied(0, ts).expect("a matrix in the frame");
                if lag == 0 {
                    assert_eq!(
                        Some(&m),
                        d.matrix(0, ts),
                        "lag 0: the frame's own, slot {ts}"
                    );
                } else if ts >= lag {
                    assert_eq!(Some(&m), d.matrix(0, ts - lag), "slot {ts}");
                }
                seen.insert(format!("{m:?}"));
                let mut out = vec![[Complex::default(); BANDS]];
                d.reconstruct(ts, &input, &mut out);
                for sb in 0..BANDS {
                    let mut want = Complex::default();
                    for (ch, x) in input.iter().enumerate() {
                        want = want.plus(x[sb].scale(m[ch][sb]));
                    }
                    assert_eq!(out[0][sb], want, "lag {lag}, slot {ts}, subband {sb}");
                }
            }
            assert!(seen.len() > NUM_TS / 2, "lag {lag}: the slots differ");
        }
        let d = JocDecoder::new(NCH, 1);
        assert!(d.applied(1, 0).is_none(), "no such object");
    }

    /// An object reconstructed alone is the one [`JocDecoder::reconstruct`]
    /// makes among the others, in the slots the lag carries and in the rest.
    #[test]
    fn an_object_alone_is_the_one_among_the_others() {
        const NUM_TS: usize = 24;
        let input: Vec<[Complex; BANDS]> = (0..2)
            .map(|ch| {
                std::array::from_fn(|sb| Complex {
                    re: (ch * BANDS + sb + 1) as f64,
                    im: -1.0,
                })
            })
            .collect();
        for lag in [0, 10] {
            let mut d = JocDecoder::new(2, 2);
            d.set_lag(lag);
            d.update(&two_objects([Some(120), Some(60)], 2), NUM_TS);
            d.update(&two_objects([Some(40), Some(90)], 2), NUM_TS);
            for ts in 0..NUM_TS {
                let mut all = vec![[Complex::default(); BANDS]; 2];
                d.reconstruct(ts, &input, &mut all);
                assert_ne!(all[0], all[1], "lag {lag}, slot {ts}");
                for (obj, among) in all.iter().enumerate() {
                    let mut alone = [Complex::default(); BANDS];
                    d.reconstruct_object(obj, ts, &input, &mut alone);
                    assert_eq!(&alone, among, "lag {lag}, slot {ts}, object {obj}");
                }
            }
        }
    }

    #[test]
    fn band_map_matches_the_examples_of_table_54() {
        let m15 = band_map(15);
        assert_eq!(
            m15[24], 13,
            "clause 6.6.5 example: sb_to_pb(24) = 13 for 15 bands"
        );
        assert_eq!(m15[0], 0);
        assert_eq!(m15[63], 14);
        let m23 = band_map(23);
        assert_eq!(m23[11], 11);
        assert_eq!(m23[12], 12);
        assert_eq!(m23[13], 12);
        assert_eq!(m23[48], 22);
        let m12 = band_map(12);
        assert_eq!(m12[5], 4);
        assert_eq!(m12[63], 11);
        let m1 = band_map(1);
        assert!(m1.iter().all(|&b| b == 0));
        // every map is non-decreasing and covers 0..num_bands
        for nb in [1usize, 3, 5, 7, 9, 12, 15, 23] {
            let m = band_map(nb);
            assert!(m.windows(2).all(|w| w[0] <= w[1]));
            assert_eq!(usize::from(*m.last().unwrap()), nb - 1);
        }
    }

    #[test]
    fn dequantization_ranges_match_the_note_of_clause_6_6_4() {
        assert!((dequantize(0, 0) + 9.609_375).abs() < 1e-9);
        assert!((dequantize(95, 0) - 9.409_179_687_5).abs() < 1e-9);
        assert!((dequantize(0, 1) + 9.609_375).abs() < 1e-9);
        assert!((dequantize(191, 1) - 9.509_277_343_75).abs() < 1e-9);
        assert_eq!(dequantize(48, 0), 0.0);
        assert_eq!(dequantize(96, 1), 0.0);
    }
}
