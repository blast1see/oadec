//! Experimental decorrelation of the coupled channels of an E-AC-3 stream.
//!
//! Above the coupling begin frequency the channels of a stream are the
//! coupling channel times a coordinate for each (clause 7.4), and the plain
//! decode makes nothing more of them. Dolby's decoders make more of them
//! when the stream is E-AC-3 (`docs/eac3.md`, "Decorrelation"): for a
//! coupled coefficient `X` they write
//!
//! ```text
//! a' X + sign b' y,    y = D(X)
//! ```
//!
//! where `D` is an all-pass along the blocks on the same coefficient, fed
//! with the coefficient of the block before, and the weights come from the
//! correlation of the channel with the coupled sum under the coupling begin
//! frequency, a drawn term, a level gate, a limiter of the filter's tail and
//! a transient control. Published patents describe a decorrelator of this
//! shape (all-pass along the blocks, a weight from the correlation under the
//! coupling, a transient control, a ducker) and give the signs of 5.1; every
//! figure here, the gate, the curve of its pay, the generator of the drawn
//! term and the state rules were measured on the input and output of
//! Dolby's Reference Player 4.3. A decode with it is not claimed to equal
//! Dolby's. The mode is experimental and off by default.
//!
//! It runs where the mapping of channels to filters was measured
//! ([`Mapping::of`]): an E-AC-3 independent substream that is the whole
//! programme ([`ProgrammeScope::CoreOnly`]) in 2/0 or 3/2, and a 7.1
//! programme ([`ProgrammeScope::SevenOne`]): its 3/2 core and its one
//! dependent substream that carries the side and the rear pairs. Everywhere
//! else the coefficients are left as they are and [`NotApplied`] says why.
//! The programme is read off the frame after the core alone: where a further
//! dependent substream follows the one of 7.1, the core and the 7.1
//! substream are decorrelated and the further one is left as it is, which
//! was not measured.
//!
//! # The rule
//!
//! A frame is run channel by channel, in coded order, the centre left out,
//! and every channel block by block. Every value read is a coefficient as
//! the plain decode has it: what the decorrelation writes is never read
//! back. Of one channel in one frame:
//!
//! 1. **Correlation**, in each block in which the channel is in standard
//!    coupling: `r = <X,S>/sqrt(<X,X><S,S>)` in up to three bands of twelve
//!    bins under the first coupled bin, not under bin 13, `S` the sum of
//!    every channel in coupling in the block (the centre too, the LFE not);
//!    `r = 1` where either power is at most [`SILENT`]. Each band keeps
//!    `c += 0,2 (r - c)`, `c = r` in the first block after the channel was
//!    out of coupling.
//! 2. **Gate**, in the same blocks: the mean power per bin of the coupled
//!    range over that of the 36 bins under it, both smoothed by 0,2 from the
//!    first block of the run; the gate is open while the ratio `R` is above
//!    [`GATE`].
//! 3. **Spread**: the mean `m` and the deviation `s` of `c` over every band
//!    of the unbroken run of coupled blocks of the frame a block lies in, and
//!    `h = (h + 1)/2` once a frame in which the channel is coupled at all.
//! 4. **Blocks**: the all-pass steps every bin ([`FRONT`], [`SURROUND`]);
//!    the limiter keeps a peak, a tail and a level of 18 bands from bin 37;
//!    the transient control `T` follows the log power of the coupled range.
//!    In a coupled block the weight of coupling band `j` is
//!    `z = m 0,98^(j+1)`, plus, while the gate is shut, a draw
//!    `0,5 s h g V_B V_M` ([`Draws`], [`band_gain`], [`level_gain`]), pulled
//!    towards 1 by the level ([`level_pay`]); `a` follows `z` by half, and
//!    the coefficient is `a' X + sign b' y` with `a'` taken towards the sign
//!    of `a` by `min(1 - T, G)`, `G` the limiter's gain, and
//!    `b' = sqrt((1 - a'^2) G)`.
//!
//! What holds across blocks and frames: the filter steps in every block,
//! fed with zero where a bin is not coupled; a block without coupling (or
//! with enhanced coupling, which is decoded first and then runs as a block
//! without coupling) moves the limiter and sets `T` to 1, forgets the gate
//! and starts the correlation afresh; coming back into coupling inside a
//! frame forgets the weights, at the start of a frame it keeps them. The
//! generator runs on through the substream. A [`Decorrelator`] that is made
//! or reset starts from rest with the generator at its seed; the decoder
//! resets it when it is made or reset, changes layout, is told another mode
//! or scope, and in a frame it conceals. A frame of fewer than six blocks is
//! run with its own blocks. Neither of the last two was measured.

use crate::bsi::Bsi;
use crate::frame::{Block, N};
use crate::header::{FrameHeader, StreamType, Syntax};

/// Whether the coupled channels are decorrelated.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum Decorrelation {
    /// The coupled region as the standard has it. The default.
    #[default]
    Off,
    /// The experimental decorrelation of this module, where it applies.
    Experimental,
}

/// The caller's statement of what programme a decoder's substream is part
/// of. A decoder sees only its own substream and cannot tell.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum ProgrammeScope {
    /// Not said. Nothing is decorrelated. The default, so that the
    /// independent 5.1 core of a programme with dependents cannot be
    /// decorrelated by accident.
    #[default]
    Unknown,
    /// The independent substream is the whole programme.
    CoreOnly,
    /// The programme is 7.1: a 3/2 independent substream and one dependent
    /// substream whose channel map is [`SEVEN_ONE_CHANMAP`]. Told to the
    /// decoder of each of the two.
    SevenOne,
    /// The programme has dependent substreams in any other arrangement, whose
    /// mapping was not measured: nothing is decorrelated.
    WithDependents,
}

/// Why the coefficients of a frame were left as they are.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum NotApplied {
    /// The mode is [`Decorrelation::Off`].
    Off,
    /// The scope is [`ProgrammeScope::Unknown`].
    ScopeUnknown,
    /// The scope is [`ProgrammeScope::WithDependents`].
    WithDependents,
    /// The stream is AC-3, which Dolby's decoders do not decorrelate.
    Ac3,
    /// The substream is a dependent one and the programme is not 7.1.
    DependentSubstream,
    /// The substream is an E-AC-3 substream converted from AC-3, which no
    /// stream at hand has.
    Converted,
    /// The channel layout is not one whose mapping was measured
    /// ([`Mapping::of`]).
    Layout,
    /// The frame is silence standing in for one that would not decode.
    Concealed,
    /// The decoder does not make samples ([`crate::Options::samples`]).
    NoSamples,
    /// No block of the frame uses coupling.
    NoCoupling,
    /// The frame's coupling is enhanced coupling, whose blocks run as blocks
    /// without coupling.
    EnhancedCoupling,
    /// No frame has been decoded since the mode was set.
    NothingDecoded,
}

impl NotApplied {
    /// A sentence for a person.
    #[must_use]
    pub fn reason(self) -> &'static str {
        match self {
            Self::Off => "decorrelation not applied: off",
            Self::ScopeUnknown => "decorrelation not applied: programme scope unknown",
            Self::WithDependents => {
                "decorrelation not applied: unproven mapping (programme has dependent substreams)"
            }
            Self::Ac3 => "decorrelation not applied: AC-3 stream",
            Self::DependentSubstream => {
                "decorrelation not applied: unproven mapping (dependent substream)"
            }
            Self::Converted => "decorrelation not applied: substream converted from AC-3",
            Self::Layout => "decorrelation not applied: unproven mapping (channel layout)",
            Self::Concealed => "decorrelation not applied: concealed frame",
            Self::NoSamples => "decorrelation not applied: no samples made",
            Self::NoCoupling => "decorrelation not applied: no coupling",
            Self::EnhancedCoupling => "decorrelation not applied: enhanced coupling",
            Self::NothingDecoded => "decorrelation not applied: nothing decoded yet",
        }
    }
}

impl std::fmt::Display for NotApplied {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.reason())
    }
}

/// What was done to the coupled region of a frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Status {
    /// At least one block of the frame was decorrelated.
    Applied,
    /// Nothing was touched, for this reason.
    NotApplied(NotApplied),
}

impl std::fmt::Display for Status {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Applied => f.write_str("decorrelation applied (experimental)"),
            Self::NotApplied(why) => f.write_str(why.reason()),
        }
    }
}

/// `(c1, c2, c3)` of the all-pass
/// `(c3 + c2 z^-1 + c1 z^-2 + z^-3) / (1 + c1 z^-1 + c2 z^-2 + c3 z^-3)`.
pub type Allpass = [f64; 3];

/// The all-pass of 2/0, of 3/2 and of the 3/2 core of 7.1, measured.
pub const FRONT: Allpass = [-0.094_362_4, 0.024_164, -0.395_680_7];

/// The all-pass of the four channels of the dependent substream of 7.1,
/// measured.
pub const SURROUND: Allpass = [0.3628, 0.254_673_7, 0.421_255_1];

/// The custom channel map (clause E.1.3.1.8) of the dependent substream of a
/// 7.1 programme: the side pair (`Ls`, `Rs`) and the rear pair (`Lrs`,
/// `Rrs`), coded in that order.
pub const SEVEN_ONE_CHANMAP: u16 = 0x1a00;

/// Where either power of the correlation is at most this, the correlation
/// is 1: silence counts as full correlation.
pub const SILENT: f64 = 1e-20;

/// The level gate is open while the power ratio is above this.
pub const GATE: f64 = 21.0;

/// What the correlation and the gate keep of a new block.
const SMOOTH: f64 = 0.2;
/// The weight falls by this a coupling band.
const SLOPE: f64 = 0.98;
/// `e^(-1/4)`: what the limiter's peak and the transient control keep of
/// the block before.
const DECAY: f64 = 0.778_800_783_071_404_9;
/// The floor of a power of the transient control, `ln` of which stands in
/// for a block that is not there.
const TRANSIENT_FLOOR: f64 = 2e-9;
/// The floor of a power a division would otherwise divide by.
const TINY: f64 = 1e-30;
/// The bands of twelve bins the correlation keeps, from bin 13.
const CORRELATION_BANDS: usize = 20;
/// The first bin of the correlation's bands.
const CORRELATION_FIRST: usize = 13;
/// The bands of twelve bins the limiter and the weight keep, from bin 37,
/// the lowest coupled bin.
const BANDS: usize = 18;
/// The first bin of the limiter's bands.
const FIRST: usize = 37;
/// Width of a band.
const BAND: usize = 12;
/// The coupled range is split here for the transient control.
const TRANSIENT_SPLIT: usize = 73;
/// The bins under the coupled range the gate reads.
const GATE_BELOW: usize = 36;

/// What the decorrelation does with the full-bandwidth channels of one
/// substream.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Mapping {
    /// The all-pass of the substream.
    pub allpass: Allpass,
    /// The sign of the filtered part of each full-bandwidth channel in coded
    /// order; 0 for a channel left as it is (the centre), which draws nothing.
    pub signs: &'static [f64],
}

/// Left, right.
const STEREO: Mapping = Mapping {
    allpass: FRONT,
    signs: &[1.0, -1.0],
};
/// Left, centre, right, left surround, right surround.
const FIVE: Mapping = Mapping {
    allpass: FRONT,
    signs: &[1.0, 0.0, -1.0, -1.0, 1.0],
};
/// Side left, side right, rear left, rear right.
const SURROUNDS: Mapping = Mapping {
    allpass: SURROUND,
    signs: &[1.0, -1.0, -1.0, 1.0],
};

impl Mapping {
    /// The mapping of a substream with `header` and `bsi` in a programme of
    /// `scope`: 2/0 (without the LFE) and 3/2 (with or without) of an
    /// independent substream that is the whole programme, the 3/2 core of a
    /// 7.1 programme, and the dependent substream of 7.1 whose four channels
    /// [`SEVEN_ONE_CHANMAP`] names.
    ///
    /// # Errors
    ///
    /// Why the substream is left as it is.
    pub fn of(header: &FrameHeader, bsi: &Bsi, scope: ProgrammeScope) -> Result<Self, NotApplied> {
        match scope {
            ProgrammeScope::Unknown => return Err(NotApplied::ScopeUnknown),
            ProgrammeScope::WithDependents => return Err(NotApplied::WithDependents),
            ProgrammeScope::CoreOnly | ProgrammeScope::SevenOne => {}
        }
        if header.syntax == Syntax::Ac3 {
            return Err(NotApplied::Ac3);
        }
        let seven_one = scope == ProgrammeScope::SevenOne;
        match header.stream_type {
            StreamType::Converted => Err(NotApplied::Converted),
            StreamType::Independent => match (header.acmod, header.lfeon) {
                (2, false) if !seven_one => Ok(STEREO),
                (7, _) => Ok(FIVE),
                _ => Err(NotApplied::Layout),
            },
            StreamType::Dependent if !seven_one => Err(NotApplied::DependentSubstream),
            StreamType::Dependent => {
                if bsi.chanmap == Some(SEVEN_ONE_CHANMAP) && header.nfchans() == 4 {
                    Ok(SURROUNDS)
                } else {
                    Err(NotApplied::Layout)
                }
            }
        }
    }
}

/// Whether a programme whose independent frame has `core` and whose next
/// frame, a dependent one, has `dependent` and `bsi` is the 7.1 programme
/// of [`ProgrammeScope::SevenOne`]: an E-AC-3 3/2 core and a dependent
/// substream of the map [`SEVEN_ONE_CHANMAP`]. Only the frame after the core
/// is looked at.
#[must_use]
pub fn is_seven_one(core: &FrameHeader, dependent: &FrameHeader, bsi: &Bsi) -> bool {
    core.syntax == Syntax::Eac3
        && core.stream_type == StreamType::Independent
        && core.acmod == 7
        && dependent.stream_type == StreamType::Dependent
        && Mapping::of(dependent, bsi, ProgrammeScope::SevenOne).is_ok()
}

/// The generator of the drawn term: `x = 2447824549 x + 1 mod 2^32` from
/// `x = 1`, and a draw the sum of twelve values taken as signed 32-bit
/// numbers, over `2^32`: mean 0, variance 1.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Draws {
    x: u32,
}

impl Default for Draws {
    fn default() -> Self {
        Self::new()
    }
}

impl Draws {
    /// The generator at its seed.
    #[must_use]
    pub const fn new() -> Self {
        Self { x: 1 }
    }

    /// The next draw.
    pub fn next_draw(&mut self) -> f64 {
        let mut sum = 0i64;
        for _ in 0..12 {
            self.x = self.x.wrapping_mul(2_447_824_549).wrapping_add(1);
            sum += i64::from(self.x.cast_signed());
        }
        // exact: the sum takes 36 bits
        sum as f64 / 4_294_967_296.0
    }
}

/// `V_B` of coupling band `k`, counted from the band that begins at bin 49:
/// `sqrt(1 + (1 - 0,8^max(k, 0))/2)`.
#[must_use]
pub fn band_gain(k: i32) -> f64 {
    (1.0 + (1.0 - 0.8f64.powi(k.max(0))) / 2.0).sqrt()
}

/// `V_M` of a weight `p`: `sqrt(H/0,055)`, `H` of `u = floor(128 p)/128`
/// in three pieces, `p` held to `-1 ..= 127,5/128`. A weight of the rule is
/// never under -0,98; the floor keeps `H` positive for any other.
#[must_use]
pub fn level_gain(p: f64) -> f64 {
    let k = (128.0 * p.clamp(-1.0, 127.5 / 128.0)).floor();
    let u = k / 128.0;
    let h = if k < -76.0 {
        1.5 * u + 1.58
    } else if k < 0.0 {
        1.6 * u * u + 0.055
    } else {
        0.055 - 0.01 * u
    };
    (h / 0.055).sqrt()
}

/// How far the level ratio `ratio` of the gate pulls the weight towards 1:
/// `min(1, e^((k - 20)/5))` of `k = floor(ratio)` from 1 up, 0 under it.
#[must_use]
pub fn level_pay(ratio: f64) -> f64 {
    let k = ratio.floor();
    if k >= 20.0 {
        1.0
    } else if k >= 1.0 {
        ((k - 20.0) / 5.0).exp()
    } else {
        0.0
    }
}

/// The state of one decorrelated channel, carried from block to block.
#[derive(Debug, Clone)]
struct Channel {
    /// The correlation `c` of each band from bin 13.
    corr: [f64; CORRELATION_BANDS],
    /// The channel was in coupling in the block before.
    joined: bool,
    /// The weight `a` of each band from bin 37; `None` where there is none.
    weight: [Option<f64>; BANDS],
    /// `h`.
    ramp: f64,
    /// The limiter's peak, tail and level of each band from bin 37.
    peak: [f64; BANDS],
    tail: [f64; BANDS],
    level: [f64; BANDS],
    /// What the all-pass takes in the next block: this block's coupled
    /// coefficients.
    held: [f64; N],
    /// The all-pass state (transposed direct form II).
    state: [[f64; N]; 3],
    /// The transient control `T`.
    transient: f64,
    /// The log power of the transient control of the last block and of the
    /// one before.
    logs: [Option<f64>; 2],
    /// The smoothed powers of the gate, `None` out of coupling.
    gate: Option<[f64; 2]>,
    /// The last coupled range.
    range: Option<(usize, usize)>,
}

impl Channel {
    fn new() -> Self {
        Self {
            corr: [0.0; CORRELATION_BANDS],
            joined: false,
            weight: [None; BANDS],
            ramp: 0.5,
            peak: [0.0; BANDS],
            tail: [0.0; BANDS],
            level: [0.0; BANDS],
            held: [0.0; N],
            state: [[0.0; N]; 3],
            transient: 0.0,
            logs: [None; 2],
            gate: None,
            range: None,
        }
    }

    /// The transient control of a block whose coefficients are `x`, over
    /// the coupled range `b0..b1`.
    fn transient(&mut self, x: &[f64; N], b0: usize, b1: usize) {
        let log = |r: std::ops::Range<usize>| {
            x[r].iter()
                .map(|v| v * v)
                .sum::<f64>()
                .max(TRANSIENT_FLOOR)
                .ln()
        };
        let l = if b0 >= TRANSIENT_SPLIT || b1 <= TRANSIENT_SPLIT {
            log(b0..b1)
        } else {
            (log(b0..TRANSIENT_SPLIT) + log(TRANSIENT_SPLIT..b1)) / 2.0
        };
        let d = l - self.logs[1].unwrap_or(TRANSIENT_FLOOR.ln());
        self.logs = [Some(l), self.logs[0]];
        let d = if d >= 0.0 { d } else { d / 2.0 };
        let now = ((1.0 - (-d * d / 2.0).exp() - 0.25) / 0.7).clamp(0.0, 1.0);
        self.transient = (DECAY * self.transient).max(now);
    }

    /// One step of the all-pass on every bin: the output `y` of this block,
    /// from what the block before held.
    fn filter(&mut self, allpass: Allpass, y: &mut [f64; N]) {
        let [c1, c2, c3] = allpass;
        let [s0, s1, s2] = &mut self.state;
        for bin in 0..N {
            let x1 = self.held[bin];
            let out = c3 * x1 + s0[bin];
            s0[bin] = c2 * x1 - c1 * out + s1[bin];
            s1[bin] = c1 * x1 - c2 * out + s2[bin];
            s2[bin] = x1 - c3 * out;
            y[bin] = out;
        }
        self.held = [0.0; N];
    }
}

/// The standard coupling of a block a channel is in: `(cplstrt, cplend)`.
/// A range no stream can have, under bin 25 (where no band of the
/// correlation is left under it), empty, or past bin 253, counts as no
/// coupling; a decoded frame always has `37 <= cplstrt < cplend <= 253`.
fn coupled(block: &Block, ch: usize) -> Option<(usize, usize)> {
    block
        .coupling
        .as_ref()
        .filter(|c| !c.enhanced && c.is_coupled(ch))
        .filter(|c| {
            c.start >= CORRELATION_FIRST + BAND && c.start < c.end && c.end <= FIRST + BANDS * BAND
        })
        .map(|c| (c.start, c.end))
}

/// The limiter's gain `G` of a band whose tail is `tail` and whose level
/// is `level`: `(E / 1,5 K)^2` where `1,5 K` is above `E`, else 1.
fn ducker_gain(tail: f64, level: f64) -> f64 {
    let duck = 1.5 * tail;
    if duck > level {
        let g = level / duck.max(TINY);
        g * g
    } else {
        1.0
    }
}

/// The mean power per bin of `x[range]`.
fn mean_power(x: &[f64; N], range: std::ops::Range<usize>) -> f64 {
    let len = range.len();
    x[range].iter().map(|v| v * v).sum::<f64>() / len as f64
}

/// The decorrelation of one substream: the state of every decorrelated
/// channel and the generator, carried from frame to frame.
#[derive(Debug, Clone)]
pub struct Decorrelator {
    channels: Vec<Channel>,
    draws: Draws,
}

impl Default for Decorrelator {
    fn default() -> Self {
        Self::new()
    }
}

impl Decorrelator {
    /// A decorrelator at rest, its generator at the seed.
    #[must_use]
    pub fn new() -> Self {
        Self {
            channels: Vec::new(),
            draws: Draws::new(),
        }
    }

    /// Brings every state back to where [`Self::new`] has it, the generator
    /// included.
    pub fn reset(&mut self) {
        self.channels.clear();
        self.draws = Draws::new();
    }

    /// Decorrelates the coupled channels of one frame in place, as the
    /// module says, `blocks` being the frame's blocks with the coefficients
    /// of the plain decode, enhanced coupling already synthesized.
    pub fn frame(&mut self, mapping: &Mapping, blocks: &mut [Block]) -> Status {
        let nf = mapping.signs.len();
        if blocks.iter().any(|b| b.coeffs.len() < nf) {
            self.reset();
            return Status::NotApplied(NotApplied::Layout);
        }
        if self.channels.len() != nf {
            self.channels = vec![Channel::new(); nf];
        }
        // Every value is read off the plain decode.
        let plain: Vec<Vec<[f64; N]>> = blocks.iter().map(|b| b.coeffs[..nf].to_vec()).collect();
        let mut applied = false;
        for (ch, &sign) in mapping.signs.iter().enumerate() {
            if sign == 0.0 {
                continue;
            }
            applied |= self.channel(ch, sign, mapping.allpass, &plain, blocks);
        }
        if applied {
            Status::Applied
        } else if blocks
            .iter()
            .any(|b| b.coupling.as_ref().is_some_and(|c| c.enhanced))
        {
            Status::NotApplied(NotApplied::EnhancedCoupling)
        } else {
            Status::NotApplied(NotApplied::NoCoupling)
        }
    }

    /// One channel of a frame; whether any block of it was coupled.
    #[allow(
        clippy::too_many_lines,
        reason = "the four steps of the rule, in the order the module gives them"
    )]
    fn channel(
        &mut self,
        ch: usize,
        sign: f64,
        allpass: Allpass,
        plain: &[Vec<[f64; N]>],
        blocks: &mut [Block],
    ) -> bool {
        let nb = blocks.len();
        let s = &mut self.channels[ch];
        // 1. The correlation under the coupling, and 2. the gate.
        let mut corr: Vec<Option<Vec<f64>>> = vec![None; nb];
        let mut gate: Vec<(bool, f64)> = vec![(false, 0.0); nb];
        for t in 0..nb {
            let Some((b0, b1)) = coupled(&blocks[t], ch) else {
                s.joined = false;
                s.gate = None;
                continue;
            };
            let x = &plain[t][ch];
            let mut sum = [0.0; N];
            for (v, coeffs) in plain[t].iter().enumerate() {
                if blocks[t].coupling.as_ref().is_some_and(|c| c.is_coupled(v)) {
                    for bin in CORRELATION_FIRST..b0 {
                        sum[bin] += coeffs[bin];
                    }
                }
            }
            let mut kept = Vec::with_capacity(3);
            for i in 1..=3 {
                if b0 < CORRELATION_FIRST + BAND * i {
                    break;
                }
                let band = (b0 - BAND * i - CORRELATION_FIRST) / BAND;
                if band >= CORRELATION_BANDS {
                    continue;
                }
                let first = CORRELATION_FIRST + BAND * band;
                let (mut px, mut ps, mut xs) = (0.0, 0.0, 0.0);
                for bin in first..first + BAND {
                    px += x[bin] * x[bin];
                    ps += sum[bin] * sum[bin];
                    xs += x[bin] * sum[bin];
                }
                let r = if px.min(ps) > SILENT {
                    xs / (px * ps).sqrt()
                } else {
                    1.0
                };
                let c = &mut s.corr[band];
                *c = if s.joined { *c + SMOOTH * (r - *c) } else { r };
                kept.push(*c);
            }
            s.joined = true;
            corr[t] = Some(kept);

            let below = b0.saturating_sub(GATE_BELOW).max(1);
            let e = [mean_power(x, b0..b1), mean_power(x, below..b0)];
            let g = match s.gate {
                Some(g) => [g[0] + SMOOTH * (e[0] - g[0]), g[1] + SMOOTH * (e[1] - g[1])],
                None => e,
            };
            s.gate = Some(g);
            let ratio = g[0] / g[1].max(TINY);
            gate[t] = (ratio > GATE, ratio);
        }

        // 3. The spread over each unbroken run of coupled blocks.
        let any = corr.iter().any(Option::is_some);
        if any {
            s.ramp = 0.5 * (s.ramp + 1.0);
        }
        let mut spread = vec![(0.0, 0.0); nb];
        let mut t = 0;
        while t < nb {
            if corr[t].is_none() {
                t += 1;
                continue;
            }
            let end = (t..nb).find(|&u| corr[u].is_none()).unwrap_or(nb);
            let values: Vec<f64> = corr[t..end].iter().flatten().flatten().copied().collect();
            let count = values.len() as f64;
            let mean = values.iter().sum::<f64>() / count;
            let var = values.iter().map(|v| (v - mean) * (v - mean)).sum::<f64>() / count;
            spread[t..end].fill((mean, var.sqrt()));
            t = end;
        }

        // 4. The blocks.
        let mut y = [0.0; N];
        for t in 0..nb {
            let x = &plain[t][ch];
            let mut e = [0.0; BANDS];
            for (j, e) in e.iter_mut().enumerate() {
                let first = FIRST + BAND * j;
                *e = x[first..first + BAND].iter().map(|v| v * v).sum();
            }
            s.filter(allpass, &mut y);
            let peak: [f64; BANDS] = std::array::from_fn(|j| (s.peak[j] * DECAY).max(e[j]));
            let tail: [f64; BANDS] =
                std::array::from_fn(|j| s.tail[j] + 0.5 * (s.peak[j] - e[j] - s.tail[j]));
            let level: [f64; BANDS] =
                std::array::from_fn(|j| s.level[j] + 0.5 * (e[j] - s.level[j]));
            let Some((b0, b1)) = coupled(&blocks[t], ch) else {
                (s.peak, s.tail, s.level) = (peak, tail, level);
                if let Some((r0, r1)) = s.range {
                    s.transient(x, r0, r1);
                }
                s.transient = 1.0;
                continue;
            };
            let o = (b0.saturating_sub(FIRST) / BAND).min(BANDS);
            let n = ((b1 - b0) / BAND).min(BANDS - o);
            s.held[b0..b1].copy_from_slice(&x[b0..b1]);
            for j in o..o + n {
                (s.peak[j], s.tail[j], s.level[j]) = (peak[j], tail[j], level[j]);
            }

            let (mean, deviation) = spread[t];
            let (open, ratio) = gate[t];
            let scale = 0.5 * deviation * s.ramp;
            let pay = level_pay(ratio);
            if t != 0 && coupled(&blocks[t - 1], ch).is_none() {
                // coming back into coupling inside a frame
                s.weight = [None; BANDS];
            }
            let mut weights = [0.0; BANDS];
            for (j, w) in weights.iter_mut().enumerate().take(n) {
                let p = mean * SLOPE.powi(j as i32 + 1);
                let mut z = p;
                if !open {
                    let k = (b0 as i32 - 49) / 12 + j as i32;
                    let g = self.draws.next_draw();
                    z = p + scale * (g * band_gain(k) * level_gain(p));
                }
                z += (1.0 - z) * pay;
                let a = match s.weight[o + j] {
                    None => z,
                    Some(a) => a + 0.5 * (z - a),
                }
                .clamp(-1.0, 1.0);
                s.weight[o + j] = Some(a);
                *w = a;
            }
            s.range = Some((b0, b1));
            s.transient(x, b0, b1);
            let control = 1.0 - s.transient;
            let out = &mut blocks[t].coeffs[ch];
            for (j, &w) in weights.iter().enumerate().take(n) {
                let band = o + j;
                let a = if open {
                    s.weight[band] = Some(1.0);
                    1.0
                } else {
                    w
                };
                let gain = ducker_gain(s.tail[band], s.level[band]);
                let sg = if a >= 0.0 { 1.0 } else { -1.0 };
                let a2 = sg + (a - sg) * control.min(gain);
                let b2 = sign * ((1.0 - a2 * a2).max(0.0) * gain).sqrt();
                let first = b0 + BAND * j;
                for bin in first..first + BAND {
                    out[bin] = a2 * x[bin] + b2 * y[bin];
                }
            }
        }
        any
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frame::Coupling;

    fn close(a: f64, b: f64, tol: f64) -> bool {
        (a - b).abs() <= tol
    }

    #[test]
    fn the_generator_gives_the_recipe_values() {
        let mut d = Draws::new();
        for want in [-0.821_933, 0.820_171, 1.154_323, 2.558_477] {
            let got = d.next_draw();
            assert!(close(got, want, 5e-7), "{got} {want}");
        }
        assert_eq!(Draws::default(), Draws::new());
    }

    #[test]
    fn the_level_gain_gives_the_recipe_values() {
        for (p, want) in [(0.8, 0.924_72), (-0.3, 1.923_70), (-0.7, 3.090_49)] {
            let got = level_gain(p);
            assert!(close(got, want, 5e-6), "{p}: {got} {want}");
        }
    }

    /// The edges of the three pieces of `V_M`: `k = -76` and `k = 0` are
    /// the middle and the upper piece, the weight is held at 127,5/128.
    #[test]
    fn the_level_gain_turns_where_the_recipe_says() {
        let h = |v: f64| level_gain(v) * level_gain(v) * 0.055;
        let u = -76.0 / 128.0;
        assert!(close(h(u), 1.6 * u * u + 0.055, 1e-15));
        let below = -77.0 / 128.0;
        assert!(close(h(below), 1.5 * below + 1.58, 1e-15));
        assert!(close(h(-1.0 / 128.0), 1.6 / 128.0 / 128.0 + 0.055, 1e-15));
        assert!(close(h(0.0), 0.055, 1e-15));
        assert_eq!(level_gain(2.0), level_gain(127.0 / 128.0));
    }

    /// A weight under -1, which the rule never gives, takes the gain of -1
    /// and not a NaN; the weights of the rule keep theirs.
    #[test]
    fn the_level_gain_holds_a_weight_under_minus_one() {
        for p in [
            -129.0 / 128.0,
            -135.0 / 128.0,
            -2.0,
            -1e300,
            f64::NEG_INFINITY,
        ] {
            assert_eq!(level_gain(p), level_gain(-1.0), "{p}");
        }
        assert!(close(level_gain(-1.0), (0.08f64 / 0.055).sqrt(), 1e-12));
        let u: f64 = -126.0 / 128.0;
        assert_eq!(level_gain(-0.98), ((1.5 * u + 1.58) / 0.055).sqrt());
    }

    #[test]
    fn the_band_gain_starts_at_bin_49() {
        assert_eq!(band_gain(-1), 1.0);
        assert_eq!(band_gain(0), 1.0);
        assert!(close(band_gain(1), (1.1f64).sqrt(), 1e-15));
        assert!(band_gain(40) < 1.5f64.sqrt() && band_gain(40) > 1.224);
    }

    #[test]
    fn the_level_pay_gives_the_recipe_values() {
        for (r, want) in [(1.5, 0.022_37), (10.0, 0.135_34), (20.0, 1.0)] {
            assert!(close(level_pay(r), want, 5e-6), "{r}");
        }
        assert_eq!(level_pay(0.99), 0.0);
        assert_eq!(level_pay(1e300), 1.0);
        assert!(level_pay(19.99) < 1.0);
    }

    /// The weights of the recipe's example: `m` 0,8, `s` 0,1, `b0` 49, the
    /// first frame (`h` 0,75), bands 0 to 2, two blocks.
    #[test]
    fn the_weights_give_the_recipe_values() {
        let mut d = Draws::new();
        let (m, s, h) = (0.8, 0.1, 0.75);
        let mut a = [0.0; 3];
        let want = [
            [0.755_45, 0.798_25, 0.796_65],
            [0.814_16, 0.764_33, 0.816_03],
        ];
        for (blk, want) in want.iter().enumerate() {
            for j in 0..3 {
                let p = m * SLOPE.powi(j as i32 + 1);
                let z = p + 0.5 * s * h * (d.next_draw() * band_gain(j as i32) * level_gain(p));
                a[j] = if blk == 0 { z } else { a[j] + 0.5 * (z - a[j]) };
                assert!(close(a[j], want[j], 5e-6), "block {blk} band {j}: {}", a[j]);
            }
        }
    }

    // -----------------------------------------------------------------
    // The rule on blocks made by hand.

    fn stereo(start: usize, end: usize, channels: u8) -> Coupling {
        Coupling {
            start,
            end,
            channels,
            band_structure: 0,
            enhanced: false,
            aht: false,
        }
    }

    /// A deterministic spread of values in (-1, 1).
    fn lcg(seed: &mut u32) -> f64 {
        *seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        f64::from(*seed >> 8) / f64::from(1u32 << 23) - 1.0
    }

    /// A stereo block: noise of each channel's own under the coupling, one
    /// waveform times a coordinate for each above it.
    #[allow(
        clippy::needless_range_loop,
        reason = "a bin addresses the same place in both channels"
    )]
    fn block(seed: &mut u32, coupling: Option<Coupling>) -> Block {
        let mut coeffs = vec![[0.0; N]; 2];
        for bin in 1..N {
            let shared = 0.05 * lcg(seed);
            let (l, r) = (0.1 * lcg(seed), 0.1 * lcg(seed));
            match coupling {
                Some(c) if (c.start..c.end).contains(&bin) => {
                    coeffs[0][bin] = 0.8 * shared;
                    coeffs[1][bin] = 0.6 * shared;
                }
                _ if bin < coupling.map_or(49, |c| c.start) => {
                    coeffs[0][bin] = l;
                    coeffs[1][bin] = r;
                }
                _ => {}
            }
        }
        Block {
            coeffs,
            blksw: vec![false; 2],
            info: None,
            ecpl: None,
            coupling,
        }
    }

    fn frame(seed: &mut u32, couplings: &[Option<Coupling>]) -> Vec<Block> {
        couplings.iter().map(|&c| block(seed, c)).collect()
    }

    #[test]
    fn only_the_coupled_range_of_the_channels_in_coupling_moves() {
        let c = stereo(61, 133, 0b01);
        let mut seed = 3;
        let mut dec = Decorrelator::new();
        let mut moved = false;
        for _ in 0..4 {
            let mut f = frame(&mut seed, &[Some(c); 6]);
            let before: Vec<_> = f.iter().map(|b| b.coeffs.clone()).collect();
            assert_eq!(dec.frame(&STEREO, &mut f), Status::Applied);
            for (b, plain) in f.iter().zip(&before) {
                assert_eq!(b.coeffs[1], plain[1], "the right channel is not coupled");
                for bin in (0..61).chain(133..N) {
                    assert_eq!(b.coeffs[0][bin].to_bits(), plain[0][bin].to_bits(), "{bin}");
                }
                moved |= b.coeffs[0][61..133] != plain[0][61..133];
            }
        }
        assert!(moved);
    }

    #[test]
    fn a_frame_without_coupling_is_said_so() {
        let mut seed = 5;
        let mut dec = Decorrelator::new();
        let mut f = frame(&mut seed, &[None; 6]);
        let before: Vec<_> = f.iter().map(|b| b.coeffs.clone()).collect();
        assert_eq!(
            dec.frame(&STEREO, &mut f),
            Status::NotApplied(NotApplied::NoCoupling)
        );
        assert!(f.iter().zip(&before).all(|(b, p)| b.coeffs == *p));
        let enhanced = Coupling {
            enhanced: true,
            ..stereo(49, 145, 3)
        };
        let mut e = frame(&mut seed, &[Some(enhanced); 2]);
        assert_eq!(
            dec.frame(&STEREO, &mut e),
            Status::NotApplied(NotApplied::EnhancedCoupling)
        );
        // the transient control reads a block without coupling as fully on
        assert_eq!(dec.channels[0].transient, 1.0);
    }

    /// A coupled range no stream can have (under bin 25, empty, backwards,
    /// past bin 253) is run as a block without coupling: no panic, no NaN,
    /// and the coefficients and the state of the same frame with no coupling
    /// in those blocks.
    #[test]
    fn a_coupled_range_no_stream_has_is_no_coupling() {
        let good = Some(stereo(49, 145, 0b11));
        for bad in [
            stereo(13, 37, 0b11),
            stereo(24, 145, 0b11),
            stereo(49, 49, 0b11),
            stereo(61, 49, 0b11),
            stereo(49, 265, 0b11),
        ] {
            let mut seed = 21;
            let frames = [
                frame(&mut seed, &[good, Some(bad), good, good, Some(bad), good]),
                frame(&mut seed, &[good; 6]),
                frame(&mut seed, &[Some(bad); 6]),
            ];
            let (mut with, mut without) = (Decorrelator::new(), Decorrelator::new());
            for (f, plain) in frames.iter().enumerate() {
                let mut a = plain.clone();
                let mut b: Vec<Block> = plain
                    .iter()
                    .map(|blk| Block {
                        coupling: blk.coupling.filter(|c| *c != bad),
                        ..blk.clone()
                    })
                    .collect();
                let status = with.frame(&STEREO, &mut a);
                assert_eq!(status, without.frame(&STEREO, &mut b), "{bad:?}");
                for (x, y) in a.iter().zip(&b) {
                    for (x, y) in x.coeffs.iter().zip(&y.coeffs) {
                        assert!(x.iter().all(|v| v.is_finite()), "{bad:?} frame {f}");
                        assert!(x.iter().zip(y).all(|(x, y)| x.to_bits() == y.to_bits()));
                    }
                }
                if f == 2 {
                    assert_eq!(status, Status::NotApplied(NotApplied::NoCoupling));
                    assert!(a.iter().zip(plain).all(|(x, p)| x.coeffs == p.coeffs));
                }
            }
            assert_eq!(with.draws, without.draws);
        }
    }

    /// A block whose coupled range is `coupled` in every bin of both
    /// channels and whose 36 bins under it are `left` and `right`.
    fn flat(coupling: Coupling, coupled: f64, left: f64, right: f64) -> Block {
        let mut coeffs = vec![[0.0; N]; 2];
        for (ch, own) in [left, right].into_iter().enumerate() {
            coeffs[ch][coupling.start - 36..coupling.start].fill(own);
            coeffs[ch][coupling.start..coupling.end].fill(coupled);
        }
        Block {
            coeffs,
            blksw: vec![false; 2],
            info: None,
            ecpl: None,
            coupling: Some(coupling),
        }
    }

    fn uncoupled() -> Block {
        Block {
            coeffs: vec![[0.0; N]; 2],
            blksw: vec![false; 2],
            info: None,
            ecpl: None,
            coupling: None,
        }
    }

    /// Coming back into coupling inside a frame forgets the weights; at the
    /// start of a frame they are kept. Two blocks with nothing under the
    /// coupling open the gate and write `a = 1`; the block that comes back
    /// has the left channel alone under the coupling, so that every band
    /// correlates fully (`m = 1`, `s = 0`), and a power ratio under 1 (the
    /// gate shut, no pay): its weight is `z = 0,98` in the first band where
    /// it starts afresh, and `1 + (0,98 - 1)/2` where it follows the kept 1.
    #[test]
    fn a_return_to_coupling_inside_a_frame_forgets_the_weights() {
        let c = stereo(49, 145, 0b11);
        let open = flat(c, 0.1, 0.0, 0.0);
        let back = flat(c, 0.01, 0.1, 0.0);
        let band = 1;
        let mut inside = Decorrelator::new();
        inside.frame(
            &STEREO,
            &mut [open.clone(), open.clone(), uncoupled(), back.clone()],
        );
        let fresh = inside.channels[0].weight[band].unwrap();
        assert!(close(fresh, SLOPE, 1e-12), "{fresh}");
        let mut across = Decorrelator::new();
        across.frame(&STEREO, &mut [open.clone(), open, uncoupled()]);
        assert_eq!(across.channels[0].weight[band], Some(1.0));
        across.frame(&STEREO, &mut [back]);
        let kept = across.channels[0].weight[band].unwrap();
        assert!(close(kept, 1.0 + 0.5 * (SLOPE - 1.0), 1e-12), "{kept}");
    }

    /// A gate that opens writes `a = 1`, not a step towards it: a frame that
    /// ends out of coupling after a shut block keeps its weights (0,98 in the
    /// first band), and the next frame comes back with nothing under the
    /// coupling, the gate open in its first block.
    #[test]
    fn an_opening_gate_writes_one() {
        let c = stereo(49, 145, 0b11);
        let mut dec = Decorrelator::new();
        dec.frame(&STEREO, &mut [flat(c, 0.01, 0.1, 0.0), uncoupled()]);
        let shut = dec.channels[0].weight[1].unwrap();
        assert!(close(shut, SLOPE, 1e-12), "{shut}");
        dec.frame(&STEREO, &mut [flat(c, 0.1, 0.0, 0.0)]);
        assert_eq!(dec.channels[0].weight[1], Some(1.0));
    }

    /// The limiter takes a band down where one and a half times its tail is
    /// above its level, by the square of their ratio.
    #[test]
    fn the_limiter_ducks_under_one_and_a_half_tails() {
        assert!(close(ducker_gain(1.0, 1.2), 0.64, 1e-12));
        assert!(close(ducker_gain(2.0, 1.5), 0.25, 1e-12));
        assert_eq!(ducker_gain(1.0, 1.5), 1.0);
        assert_eq!(ducker_gain(1.0, 1.6), 1.0);
        assert_eq!(ducker_gain(0.0, 0.0), 1.0);
    }

    /// The gate is shut at a power ratio of 21 and under, and draws; above
    /// it, it is open and draws nothing. The 36 bins under the coupling are
    /// 1 and the coupled range is 72 bins of 4 and 24 of 6, a mean power of
    /// 21 exactly; one bin moved by a hundredth puts it either side.
    #[test]
    fn the_gate_opens_above_21() {
        let c = stereo(49, 145, 0b11);
        for (last, opens) in [(5.99, false), (6.0, false), (6.01, true)] {
            let mut b = flat(c, 4.0, 1.0, 1.0);
            for ch in &mut b.coeffs {
                ch[121..145].fill(6.0);
                ch[144] = last;
            }
            let mut dec = Decorrelator::new();
            dec.frame(&STEREO, &mut [b]);
            let g = dec.channels[0].gate.unwrap();
            assert_eq!(g[1], 1.0);
            assert_eq!(g[0] > GATE, opens, "{last}: {}", g[0]);
            assert_eq!(dec.draws == Draws::new(), opens, "{last}");
        }
    }

    /// The correlation starts afresh after a block out of coupling, and its
    /// bands follow `cplstrt`: a band read for the first time while the
    /// channel stays joined is smoothed from 0.
    #[test]
    fn the_correlation_follows_the_start_of_coupling() {
        let mut seed = 9;
        let mut dec = Decorrelator::new();
        let mut f = frame(
            &mut seed,
            &[Some(stereo(49, 145, 3)), Some(stereo(61, 145, 3))],
        );
        dec.frame(&STEREO, &mut f[..1]);
        let first = dec.channels[0].corr;
        assert!(first[0] != 0.0 && first[2] != 0.0 && first[3] == 0.0);
        dec.frame(&STEREO, &mut f[1..]);
        let second = dec.channels[0].corr;
        // band 3 (bins 49..61) was 0 and moves by a fifth of its r, band 0
        // (bins 13..25) is no longer read
        assert_eq!(second[0], first[0]);
        assert!(second[3].abs() <= 0.2 + 1e-12 && second[3] != 0.0);
        // out of coupling and back: the bands read take r as it is
        let mut g = frame(&mut seed, &[None, Some(stereo(49, 145, 3))]);
        dec.frame(&STEREO, &mut g);
        assert!(!dec.channels[0].corr.iter().all(|c| c.abs() <= 0.2));
    }

    /// The correlation of a band keeps four fifths of itself: the left
    /// channel alike to the sum in the first block (`r = 1`) and at 45
    /// degrees from it in the second (`r = 1/sqrt 2`), bins 37 to 48.
    #[test]
    fn the_correlation_keeps_four_fifths() {
        let c = stereo(49, 145, 0b11);
        let with = |right: [f64; 12]| {
            let mut b = uncoupled();
            b.coupling = Some(c);
            b.coeffs[0][37..49].fill(1.0);
            b.coeffs[1][37..49].copy_from_slice(&right);
            b
        };
        let mut dec = Decorrelator::new();
        dec.frame(&STEREO, &mut [with([1.0; 12])]);
        assert!(close(dec.channels[0].corr[2], 1.0, 1e-12));
        let apart = std::array::from_fn(|k| if k % 2 == 0 { 1.0 } else { -1.0 });
        dec.frame(&STEREO, &mut [with(apart)]);
        let want = 1.0 + 0.2 * (0.5f64.sqrt() - 1.0);
        let got = dec.channels[0].corr[2];
        assert!(close(got, want, 1e-12), "{got} {want}");
    }

    /// `h` starts at 0,5 and moves half way to 1 once in every frame in
    /// which the channel is coupled, and not in one in which it is not.
    #[test]
    fn the_ramp_moves_once_a_coupled_frame() {
        let c = Some(stereo(49, 145, 0b11));
        let mut seed = 19;
        let mut dec = Decorrelator::new();
        for want in [0.75, 0.875] {
            dec.frame(&STEREO, &mut frame(&mut seed, &[c; 6]));
            assert_eq!(dec.channels[0].ramp, want);
        }
        dec.frame(&STEREO, &mut frame(&mut seed, &[None; 6]));
        assert_eq!(dec.channels[0].ramp, 0.875);
    }

    /// The transient control averages the log power of the coupled range
    /// under bin 73 and from it: a unit in bin 60 and one in bin 80 give a
    /// log of 0 either side.
    #[test]
    fn the_transient_control_splits_at_bin_73() {
        let mut ch = Channel::new();
        let mut x = [0.0; N];
        x[60] = 1.0;
        x[80] = 1.0;
        ch.transient(&x, 49, 145);
        assert_eq!(ch.logs[0], Some(0.0));
    }

    /// The gate opens above 21 and then draws nothing and writes `a = 1`.
    #[test]
    fn an_open_gate_draws_nothing() {
        let c = Some(stereo(49, 145, 0b11));
        let mut seed = 11;
        let mut f = frame(&mut seed, &[c; 6]);
        // nothing under the coupling: the ratio is as large as it gets
        for b in &mut f {
            for ch in &mut b.coeffs {
                ch[1..49].fill(0.0);
            }
        }
        let mut dec = Decorrelator::new();
        dec.frame(&STEREO, &mut f);
        assert_eq!(dec.draws, Draws::new(), "an open gate drew");
        assert_eq!(dec.channels[0].weight[1], Some(1.0));

        // just under the gate, draws are taken
        let mut seed = 11;
        let mut g = frame(&mut seed, &[c; 6]);
        let mut dec = Decorrelator::new();
        dec.frame(&STEREO, &mut g);
        assert_ne!(dec.draws, Draws::new());
    }

    /// A centre draws nothing and is left as it is; the generator runs on
    /// through the channels in coded order.
    #[test]
    fn the_centre_draws_nothing() {
        let c = Some(stereo(49, 145, 0b11111));
        let mut seed = 13;
        let mut f: Vec<Block> = (0..6)
            .map(|_| {
                let mut b = block(&mut seed, c);
                let more = block(&mut seed, c);
                b.coeffs.extend(more.coeffs.iter().copied());
                let last = block(&mut seed, c);
                b.coeffs.push(last.coeffs[0]);
                b.blksw = vec![false; 5];
                b
            })
            .collect();
        let centre: Vec<_> = f.iter().map(|b| b.coeffs[1]).collect();
        let mut dec = Decorrelator::new();
        assert_eq!(dec.frame(&FIVE, &mut f), Status::Applied);
        for (b, c) in f.iter().zip(&centre) {
            assert_eq!(b.coeffs[1], *c);
        }
        // four channels, six blocks, eight bands, the gate shut: 192 draws
        let mut d = Draws::new();
        for _ in 0..192 {
            d.next_draw();
        }
        assert_eq!(dec.draws, d);
    }

    #[test]
    fn reset_brings_the_generator_back() {
        let c = Some(stereo(49, 145, 0b11));
        let mut seed = 15;
        let mut f = frame(&mut seed, &[c; 6]);
        let mut dec = Decorrelator::new();
        dec.frame(&STEREO, &mut f);
        assert_ne!(dec.draws, Draws::new());
        dec.reset();
        assert_eq!(dec.draws, Draws::new());
        assert!(dec.channels.is_empty());
    }

    /// The transient control: the first block reads its power against the
    /// floor, a block without coupling sets it to 1 and the first block
    /// before any coupling writes no log.
    #[test]
    fn the_transient_control_follows_its_rules() {
        let mut ch = Channel::new();
        let x = [0.0; N];
        ch.transient(&x, 49, 145);
        assert_eq!(
            ch.transient, 0.0,
            "silence against the floor is no transient"
        );
        let mut loud = [0.0; N];
        loud[100] = 1.0;
        ch.transient(&loud, 49, 145);
        assert_eq!(ch.transient, 1.0);
        assert_eq!(ch.logs[1], Some(TRANSIENT_FLOOR.ln()));
        let mut dec = Decorrelator::new();
        let mut seed = 17;
        let mut f = frame(&mut seed, &[None]);
        dec.frame(&STEREO, &mut f);
        assert_eq!(dec.channels[0].logs, [None, None]);
        assert_eq!(dec.channels[0].transient, 1.0);
    }

    #[test]
    fn the_mappings_are_the_measured_ones() {
        let header = |syntax, stream_type, acmod, lfeon| FrameHeader {
            syntax,
            stream_type,
            substream_id: 0,
            frame_bytes: 0,
            fscod: 0,
            fscod2: None,
            sample_rate: 48_000,
            blocks: 6,
            acmod,
            lfeon,
            bsid: 16,
            frmsizecod: None,
        };
        let bsi = Bsi::default();
        let map = Bsi {
            chanmap: Some(SEVEN_ONE_CHANMAP),
            ..Bsi::default()
        };
        let ind = |acmod, lfeon| header(Syntax::Eac3, StreamType::Independent, acmod, lfeon);
        let dep = header(Syntax::Eac3, StreamType::Dependent, 5, false);
        let core = ProgrammeScope::CoreOnly;
        let seven = ProgrammeScope::SevenOne;
        assert_eq!(Mapping::of(&ind(2, false), &bsi, core), Ok(STEREO));
        assert_eq!(Mapping::of(&ind(7, true), &bsi, core), Ok(FIVE));
        assert_eq!(Mapping::of(&ind(7, false), &bsi, seven), Ok(FIVE));
        assert_eq!(Mapping::of(&dep, &map, seven), Ok(SURROUNDS));
        // as measured, not as the constants say
        let surrounds = Mapping::of(&dep, &map, seven).unwrap();
        assert_eq!(surrounds.allpass, [0.3628, 0.254_673_7, 0.421_255_1]);
        assert_eq!(surrounds.signs, [1.0, -1.0, -1.0, 1.0]);
        let five = Mapping::of(&ind(7, false), &bsi, seven).unwrap();
        assert_eq!(five.allpass, [-0.094_362_4, 0.024_164, -0.395_680_7]);
        assert_eq!(five.signs, [1.0, 0.0, -1.0, -1.0, 1.0]);
        let stereo = Mapping::of(&ind(2, false), &bsi, core).unwrap();
        assert_eq!(stereo.allpass, five.allpass);
        assert_eq!(stereo.signs, [1.0, -1.0]);
        for (acmod, lfeon) in [
            (0, false),
            (1, false),
            (2, true),
            (3, false),
            (4, true),
            (5, false),
            (6, true),
        ] {
            assert_eq!(
                Mapping::of(&ind(acmod, lfeon), &bsi, core),
                Err(NotApplied::Layout)
            );
        }
        assert_eq!(
            Mapping::of(&ind(2, false), &bsi, seven),
            Err(NotApplied::Layout)
        );
        assert_eq!(Mapping::of(&dep, &bsi, seven), Err(NotApplied::Layout));
        assert_eq!(
            Mapping::of(&dep, &map, core),
            Err(NotApplied::DependentSubstream)
        );
        let other = Bsi {
            chanmap: Some(0xa010),
            ..Bsi::default()
        };
        assert_eq!(Mapping::of(&dep, &other, seven), Err(NotApplied::Layout));
        let ac3 = header(Syntax::Ac3, StreamType::Independent, 7, true);
        assert_eq!(Mapping::of(&ac3, &bsi, core), Err(NotApplied::Ac3));
        let converted = header(Syntax::Eac3, StreamType::Converted, 7, true);
        assert_eq!(
            Mapping::of(&converted, &bsi, core),
            Err(NotApplied::Converted)
        );
        for (scope, why) in [
            (ProgrammeScope::Unknown, NotApplied::ScopeUnknown),
            (ProgrammeScope::WithDependents, NotApplied::WithDependents),
        ] {
            assert_eq!(Mapping::of(&ind(7, true), &bsi, scope), Err(why));
        }
        assert!(is_seven_one(&ind(7, true), &dep, &map));
        assert!(!is_seven_one(&ind(2, false), &dep, &map));
        assert!(!is_seven_one(&ac3, &dep, &map));
        assert!(!is_seven_one(&ind(7, true), &dep, &other));
        for why in [
            NotApplied::Layout,
            NotApplied::NothingDecoded,
            NotApplied::EnhancedCoupling,
        ] {
            assert!(why.to_string().starts_with("decorrelation not applied"));
        }
    }
}

#[cfg(test)]
#[path = "decorr_golden.rs"]
mod golden;
