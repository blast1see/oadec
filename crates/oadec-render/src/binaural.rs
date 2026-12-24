//! Binaural (headphone) output: the render to a virtual loudspeaker layout,
//! each loudspeaker folded to the two ears through the head-related impulse
//! responses (HRIRs) of its direction.
//!
//! This is the virtual loudspeaker method of the classic literature. The
//! renderer feeds a virtual 7.1.4 ([`VIRTUAL_LAYOUT`]) at the nominal
//! directions of ITU-R BS.2051-3 system J (4+7+0), the upper layer at
//! [`UPPER_ELEVATION`] degrees. Each loudspeaker takes the pair of impulse
//! responses of the measured direction of the set nearest to its own
//! ([`HrirSet::nearest`]): there is no interpolation between directions, and
//! the angle between the two is kept with the choice ([`Choice`]). The LFE
//! takes no HRIR: it reaches both ears at a level of its own, [`LFE_DB`] by
//! default, which is the level the Dolby Atmos Renderer user's guide v5.5
//! gives its binaural output (clause 9.1, p. 48, and clause 23.2, p. 200).
//!
//! The convolution is a uniformly partitioned overlap-save ([`Convolver`]):
//! the responses are cut in partitions of the block length, each partition
//! taken to the frequency domain once, and every block of input multiplied
//! with them through a delay line of input spectra. The output has as many
//! frames as the input, sample for sample the causal convolution, with no
//! latency added; what a response rings on after the last input frame is not
//! written.
//!
//! Nothing here changes with the programme's metadata: there are no distance
//! modes, no room, and no remapping to a screen.

use std::f64::consts::PI;

use crate::layout::{Layout, Speaker};

/// The level of the LFE in both ears, in dB, unless another is asked for:
/// the level of the binaural output of the Dolby Atmos Renderer user's guide
/// v5.5 (clause 9.1, p. 48; clause 23.2, p. 200).
pub const LFE_DB: f64 = 5.5;

/// The layout a binaural render goes through.
pub const VIRTUAL_LAYOUT: &str = "7.1.4";

/// The elevation of the upper layer, in degrees: the nominal elevation of the
/// upper loudspeakers of ITU-R BS.2051-3 system J (4+7+0).
pub const UPPER_ELEVATION: f64 = 30.0;

/// The longest filter convolved in one partition, and the partition of a
/// longer one, in samples.
const LONGEST_PARTITION: usize = 1024;

/// The shortest transform of the convolution.
const SHORTEST_TRANSFORM: usize = 64;

/// How far apart, in degrees, two angles may be and still be taken as equal
/// ([`HrirSet::nearest`]): the rounding of the arithmetic puts two equal
/// angles some 1e-14 degrees apart (30 degrees from 20 and from 40).
pub const SAME_ANGLE: f64 = 1e-9;

/// A measured direction of an HRIR set, in the spherical coordinates of
/// AES69 (SOFA): azimuth in degrees counter-clockwise from the front (90 is
/// the left), elevation in degrees above the horizontal plane, distance in
/// metres.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Direction {
    pub azimuth: f64,
    pub elevation: f64,
    pub distance: f64,
}

impl Direction {
    /// The unit vector of the direction: x to the front, y to the left, z up.
    fn unit(azimuth: f64, elevation: f64) -> [f64; 3] {
        let (az, el) = (azimuth.to_radians(), elevation.to_radians());
        [el.cos() * az.cos(), el.cos() * az.sin(), el.sin()]
    }

    /// The angle between two unit vectors, in degrees: from its sine and its
    /// cosine, which keeps it exact near 0 and 180, where the cosine alone
    /// hardly changes.
    fn angle(a: [f64; 3], b: [f64; 3]) -> f64 {
        let cos = a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
        let cross = [
            a[1] * b[2] - a[2] * b[1],
            a[2] * b[0] - a[0] * b[2],
            a[0] * b[1] - a[1] * b[0],
        ];
        let sin = cross.iter().map(|c| c * c).sum::<f64>().sqrt();
        sin.atan2(cos).to_degrees()
    }
}

/// What a set of impulse responses or a binaural render cannot be built
/// from.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum BinauralError {
    #[error("the HRIR set has no directions")]
    NoDirections,
    #[error("the HRIR set has responses of no taps")]
    NoTaps,
    #[error("the HRIR set gives no sample rate")]
    NoRate,
    #[error(
        "the HRIR set holds {got} samples, and {directions} directions of {taps} taps for two \
         ears are {want}"
    )]
    Size {
        got: usize,
        directions: usize,
        taps: usize,
        want: usize,
    },
    #[error("direction {0} of the HRIR set is not a finite azimuth, elevation and distance")]
    BadDirection(usize),
    #[error("the responses of direction {0} of the HRIR set hold a sample that is not a number")]
    NotFinite(usize),
    #[error(
        "the HRIR set is at {set} Hz and the stream at {stream} Hz; oadec does not resample: \
         make the set at {stream} Hz"
    )]
    Rate { set: u32, stream: u32 },
    #[error("the layout has no loudspeaker but an LFE to fold")]
    NoSpeakers,
    #[error("loudspeaker {0} of the layout has no nominal direction to take an HRIR of")]
    NoSpeakerDirection(&'static str),
    #[error("the level of the LFE is not a finite number of dB")]
    LfeLevel,
    #[error("an LFE level of {0} dB is a gain no 32-bit float sample holds")]
    LfeTooLoud(f64),
    #[error(
        "the HRIR set says {directions} directions of {taps} taps, more samples than an index \
         reaches"
    )]
    TooLarge { directions: usize, taps: usize },
}

/// A set of head-related impulse responses: for each measured direction, a
/// response for the left ear and one for the right, `taps` samples each, at
/// one sample rate.
#[derive(Debug, Clone, PartialEq)]
pub struct HrirSet {
    rate: u32,
    taps: usize,
    directions: Vec<Direction>,
    /// The responses, a direction after the other, each `taps` frames of a
    /// left and a right sample: the samples of oadec's HRIR file as they
    /// lie.
    samples: Vec<f32>,
}

impl HrirSet {
    /// A set from its responses: `samples` holds the directions one after
    /// the other, each as `taps` frames of a left and a right sample.
    ///
    /// # Errors
    /// No directions, no taps, no rate, a sample count that is not two ears
    /// of `taps` for every direction, a direction or a sample that is not a
    /// finite number.
    pub fn new(
        rate: u32,
        taps: usize,
        directions: Vec<Direction>,
        samples: Vec<f32>,
    ) -> Result<Self, BinauralError> {
        if directions.is_empty() {
            return Err(BinauralError::NoDirections);
        }
        if taps == 0 {
            return Err(BinauralError::NoTaps);
        }
        if rate == 0 {
            return Err(BinauralError::NoRate);
        }
        let want = directions
            .len()
            .checked_mul(taps)
            .and_then(|n| n.checked_mul(2))
            .ok_or(BinauralError::TooLarge {
                directions: directions.len(),
                taps,
            })?;
        if samples.len() != want {
            return Err(BinauralError::Size {
                got: samples.len(),
                directions: directions.len(),
                taps,
                want,
            });
        }
        if let Some(i) = directions.iter().position(|d| {
            !(d.azimuth.is_finite() && d.elevation.is_finite() && d.distance.is_finite())
        }) {
            return Err(BinauralError::BadDirection(i));
        }
        if let Some(i) = samples.iter().position(|s| !s.is_finite()) {
            return Err(BinauralError::NotFinite(i / (taps * 2)));
        }
        Ok(Self {
            rate,
            taps,
            directions,
            samples,
        })
    }

    /// Sample rate of the responses.
    #[must_use]
    pub const fn rate(&self) -> u32 {
        self.rate
    }

    /// Length of a response.
    #[must_use]
    pub const fn taps(&self) -> usize {
        self.taps
    }

    /// The measured directions, in the order of the responses.
    #[must_use]
    pub fn directions(&self) -> &[Direction] {
        &self.directions
    }

    /// The left and the right response of direction `i`.
    ///
    /// # Panics
    /// `i` is not a direction of the set.
    #[must_use]
    pub fn ears(&self, i: usize) -> [Vec<f32>; 2] {
        let frames = &self.samples[i * self.taps * 2..(i + 1) * self.taps * 2];
        let ear = |e: usize| frames.iter().skip(e).step_by(2).copied().collect();
        [ear(0), ear(1)]
    }

    /// The measured direction nearest to (`azimuth`, `elevation`), in
    /// degrees, and the angle between the two in degrees. Of directions at
    /// the same angle the first of the set is taken: the first whose angle
    /// is within [`SAME_ANGLE`] of the smallest of the whole set, which
    /// holds what the rounding of the arithmetic makes of two equal angles.
    /// Distance plays no part. Of an angle that is not finite the first
    /// direction is taken, at an angle that is not a number.
    #[must_use]
    pub fn nearest(&self, azimuth: f64, elevation: f64) -> (usize, f64) {
        let want = Direction::unit(azimuth, elevation);
        let angles: Vec<f64> = self
            .directions
            .iter()
            .map(|d| Direction::angle(want, Direction::unit(d.azimuth, d.elevation)))
            .collect();
        let least = angles.iter().copied().fold(f64::INFINITY, f64::min);
        let first = angles
            .iter()
            .position(|&angle| angle <= least + SAME_ANGLE)
            .unwrap_or(0);
        (first, angles[first])
    }
}

/// The nominal direction of a loudspeaker, (azimuth, elevation) in degrees,
/// from its ITU-R BS.2051 label: the azimuth the label gives (`M+030` is 30
/// degrees to the left), the middle layer at 0 degrees, the upper at
/// [`UPPER_ELEVATION`]. `None` for an LFE.
#[must_use]
pub fn nominal_direction(speaker: &Speaker) -> Option<(f64, f64)> {
    if speaker.lfe {
        return None;
    }
    let (layer, azimuth) = speaker.label.split_at_checked(1)?;
    let elevation = match layer {
        "M" => 0.0,
        "U" => UPPER_ELEVATION,
        _ => return None,
    };
    Some((f64::from(azimuth.parse::<i16>().ok()?), elevation))
}

/// The measured direction a virtual loudspeaker took its responses from.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Choice {
    /// The loudspeaker's channel name.
    pub speaker: &'static str,
    /// Its nominal azimuth and elevation, in degrees.
    pub azimuth: f64,
    pub elevation: f64,
    /// The index of the measured direction in the set.
    pub index: usize,
    /// The measured direction.
    pub measured: Direction,
    /// The angle between the two, in degrees.
    pub error: f64,
}

/// How a binaural render is made.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BinauralOptions {
    /// The level of the LFE in both ears, in dB; `None` leaves the LFE out.
    pub lfe_db: Option<f64>,
}

impl Default for BinauralOptions {
    fn default() -> Self {
        Self {
            lfe_db: Some(LFE_DB),
        }
    }
}

/// The gain of the LFE in both ears at a level of `db` dB.
///
/// # Errors
/// A level that is not a finite number, or one whose gain is beyond what a
/// 32-bit float sample holds (above 770.6 dB), which would make every
/// sample of the ears infinite or not a number.
pub fn lfe_gain(db: f64) -> Result<f64, BinauralError> {
    if !db.is_finite() {
        return Err(BinauralError::LfeLevel);
    }
    let gain = 10f64.powf(db / 20.0);
    if (gain as f32).is_finite() {
        Ok(gain)
    } else {
        Err(BinauralError::LfeTooLoud(db))
    }
}

/// The loudspeaker feeds of a layout folded to two ears.
///
/// The loudspeakers other than the LFE are convolved with their responses;
/// the LFE, a gain alone, is added to both ears as it is, at the frame the
/// convolution gives.
#[derive(Debug, Clone)]
pub struct Binaural {
    convolver: Convolver,
    choices: Vec<Choice>,
    lfe_db: Option<f64>,
    /// Channels of a frame of the feeds.
    channels: usize,
    /// The feeds the convolver takes, in its order: every loudspeaker but
    /// the LFE.
    convolved: Vec<usize>,
    /// The LFE feeds, and the gain both ears take them at; none when the
    /// LFE is left out.
    lfe: Vec<usize>,
    lfe_gain: f64,
    /// The LFE of the frames the convolver holds, the sum of the LFE feeds
    /// of each.
    lfe_held: Vec<f32>,
}

impl Binaural {
    /// The fold of `layout`'s feeds through `set`, for a stream at `rate`.
    ///
    /// # Errors
    /// The set is at another rate (nothing is resampled), the layout has no
    /// loudspeaker but an LFE, a loudspeaker has no nominal direction, or
    /// the LFE level is not a finite number of dB whose gain a 32-bit float
    /// holds.
    pub fn new(
        layout: &Layout,
        set: &HrirSet,
        rate: u32,
        options: BinauralOptions,
    ) -> Result<Self, BinauralError> {
        if set.rate() != rate {
            return Err(BinauralError::Rate {
                set: set.rate(),
                stream: rate,
            });
        }
        let mut choices = Vec::new();
        let mut filters = Vec::with_capacity(layout.channels());
        let (mut convolved, mut lfe) = (Vec::new(), Vec::new());
        for (column, speaker) in layout.speakers.iter().enumerate() {
            if speaker.lfe {
                lfe.push(column);
                continue;
            }
            convolved.push(column);
            let (azimuth, elevation) = nominal_direction(speaker)
                .ok_or(BinauralError::NoSpeakerDirection(speaker.name))?;
            let (index, error) = set.nearest(azimuth, elevation);
            choices.push(Choice {
                speaker: speaker.name,
                azimuth,
                elevation,
                index,
                measured: set.directions()[index],
                error,
            });
            filters.push(set.ears(index));
        }
        if filters.is_empty() {
            return Err(BinauralError::NoSpeakers);
        }
        // left out, the LFE is no column of the fold
        let (lfe, lfe_gain) = match options.lfe_db {
            Some(db) => (lfe, lfe_gain(db)?),
            None => (Vec::new(), 0.0),
        };
        let convolver = if set.taps() <= LONGEST_PARTITION {
            Convolver::whole(&filters)
        } else {
            Convolver::new(&filters, LONGEST_PARTITION)
        };
        Ok(Self {
            convolver,
            choices,
            lfe_db: options.lfe_db,
            channels: layout.channels(),
            convolved,
            lfe,
            lfe_gain,
            lfe_held: Vec::new(),
        })
    }

    /// The measured direction each loudspeaker took, in the layout's order,
    /// LFE left out.
    #[must_use]
    pub fn choices(&self) -> &[Choice] {
        &self.choices
    }

    /// The level of the LFE in both ears, `None` when it is left out.
    #[must_use]
    pub const fn lfe_db(&self) -> Option<f64> {
        self.lfe_db
    }

    /// Takes frames of the layout's feeds, interleaved, and appends to `out`
    /// the frames of the two ears (left, right) the input has completed.
    ///
    /// # Panics
    /// `feeds` is not whole frames of the layout.
    pub fn process(&mut self, feeds: &[f32], out: &mut Vec<f32>) {
        assert_eq!(feeds.len() % self.channels, 0, "whole frames");
        if !self.lfe.is_empty() {
            self.lfe_held.extend(
                feeds
                    .chunks_exact(self.channels)
                    .map(|f| self.lfe.iter().map(|&c| f[c]).sum::<f32>()),
            );
        }
        let from = out.len();
        self.convolver
            .take(feeds, self.channels, &self.convolved, out);
        self.add_lfe(&mut out[from..]);
    }

    /// Appends the frames of the two ears still held: after it, `out` has
    /// had as many frames as the input. The fold is then over: what it is
    /// given after is not folded with what came before.
    pub fn finish(&mut self, out: &mut Vec<f32>) {
        let from = out.len();
        self.convolver.finish(out);
        self.add_lfe(&mut out[from..]);
    }

    /// Adds the LFE of the frames the convolver has given to `ears`.
    fn add_lfe(&mut self, ears: &mut [f32]) {
        if self.lfe.is_empty() {
            return;
        }
        let frames = ears.len() / 2;
        for (pair, &x) in ears.as_chunks_mut::<2>().0.iter_mut().zip(&self.lfe_held) {
            let v = self.lfe_gain * f64::from(x);
            pair[0] = (f64::from(pair[0]) + v) as f32;
            pair[1] = (f64::from(pair[1]) + v) as f32;
        }
        self.lfe_held.drain(..frames);
    }
}

/// An overlap-save convolution of several inputs to two outputs: each input
/// has a filter for each output, and each output is the sum of its inputs'
/// convolutions.
///
/// The filters are cut in partitions, each taken once to a spectrum. Every
/// block of input frames is taken, with the frames before it, to a spectrum
/// of the same length; the newest input spectra wait in a delay line, one a
/// block, and each output block is the end of the inverse transform of the
/// sum of their products with the filters' partitions, where the circular
/// convolution is the linear one. Of a filter longer than a block the
/// partitions are as long as the block (the uniformly partitioned
/// convolution); a filter of one partition takes blocks as long as the
/// transform leaves room for. The transforms are complex, of double
/// precision: two real inputs share one forward transform, and the two
/// outputs one inverse (the left the real part, the right the imaginary).
#[derive(Debug, Clone)]
pub struct Convolver {
    channels: usize,
    /// Block length: the frames a transform moves on.
    b: usize,
    /// Transform length, at least a partition and a block less one frame.
    n: usize,
    /// Bins of a half spectrum, `n / 2 + 1`.
    bins: usize,
    /// Partitions of the longest filter: the length of the delay line.
    parts: usize,
    /// Partitions of each input's filters.
    own_parts: Vec<usize>,
    fft: Fft,
    /// Filter spectra: input, output, partition, bin.
    h_re: Vec<f64>,
    h_im: Vec<f64>,
    /// Delay line of input spectra: input, slot, bin.
    x_re: Vec<f64>,
    x_im: Vec<f64>,
    /// Slot of the newest input spectrum.
    head: usize,
    /// Each input's last `n` frames, the block filling last.
    history: Vec<f64>,
    /// Frames of the block filling.
    fill: usize,
    z_re: Vec<f64>,
    z_im: Vec<f64>,
    y_re: [Vec<f64>; 2],
    y_im: [Vec<f64>; 2],
}

impl Convolver {
    /// A uniformly partitioned convolver of `filters.len()` inputs, each
    /// with its (left, right) filters, in blocks and partitions of
    /// `partition` frames and transforms of twice that.
    ///
    /// # Panics
    /// `partition` is not a power of two, or there are no inputs.
    #[must_use]
    pub fn new(filters: &[[Vec<f32>; 2]], partition: usize) -> Self {
        assert!(partition.is_power_of_two(), "a partition of 2^k frames");
        Self::with_sizes(filters, partition, partition, 2 * partition)
    }

    /// A convolver whose filters are one partition each, in transforms four
    /// times the longest filter's length (at least `SHORTEST_TRANSFORM`),
    /// rounded up to a power of two, and blocks of what is left of them.
    ///
    /// # Panics
    /// There are no inputs.
    #[must_use]
    pub fn whole(filters: &[[Vec<f32>; 2]]) -> Self {
        let p = filters
            .iter()
            .map(|f| f[0].len().max(f[1].len()))
            .max()
            .unwrap_or(1)
            .max(1);
        let n = (4 * p).next_power_of_two().max(SHORTEST_TRANSFORM);
        Self::with_sizes(filters, p, n - p + 1, n)
    }

    fn with_sizes(filters: &[[Vec<f32>; 2]], p: usize, b: usize, n: usize) -> Self {
        assert!(!filters.is_empty(), "a convolver of some input");
        assert!(
            p + b - 1 <= n,
            "a transform that holds a block and a partition"
        );
        let bins = n / 2 + 1;
        let own_parts: Vec<usize> = filters
            .iter()
            .map(|f| f[0].len().max(f[1].len()).div_ceil(p).max(1))
            .collect();
        let parts = own_parts.iter().copied().max().unwrap_or(1);
        assert!(parts == 1 || b == p, "partitions as long as the block");
        let channels = filters.len();
        let fft = Fft::new(n);
        let mut h_re = vec![0.0; channels * 2 * parts * bins];
        let mut h_im = vec![0.0; channels * 2 * parts * bins];
        let (mut re, mut im) = (vec![0.0; n], vec![0.0; n]);
        for (c, pair) in filters.iter().enumerate() {
            for (ear, filter) in pair.iter().enumerate() {
                for part in 0..parts {
                    re.fill(0.0);
                    im.fill(0.0);
                    for (i, v) in filter.iter().skip(part * p).take(p).enumerate() {
                        re[i] = f64::from(*v);
                    }
                    fft.forward(&mut re, &mut im);
                    let at = ((c * 2 + ear) * parts + part) * bins;
                    h_re[at..at + bins].copy_from_slice(&re[..bins]);
                    h_im[at..at + bins].copy_from_slice(&im[..bins]);
                }
            }
        }
        Self {
            channels,
            b,
            n,
            bins,
            parts,
            own_parts,
            fft,
            h_re,
            h_im,
            x_re: vec![0.0; channels * parts * bins],
            x_im: vec![0.0; channels * parts * bins],
            head: 0,
            history: vec![0.0; channels * n],
            fill: 0,
            z_re: vec![0.0; n],
            z_im: vec![0.0; n],
            y_re: [vec![0.0; bins], vec![0.0; bins]],
            y_im: [vec![0.0; bins], vec![0.0; bins]],
        }
    }

    /// Inputs.
    #[must_use]
    pub const fn channels(&self) -> usize {
        self.channels
    }

    /// Block length, in frames: the frames each transform moves the
    /// output on.
    #[must_use]
    pub const fn block_length(&self) -> usize {
        self.b
    }

    /// Takes interleaved frames of the inputs and appends to `out` the
    /// interleaved (left, right) frames of every block they complete.
    ///
    /// # Panics
    /// `input` is not whole frames.
    pub fn process(&mut self, input: &[f32], out: &mut Vec<f32>) {
        assert_eq!(input.len() % self.channels, 0, "whole frames");
        for frame in input.chunks_exact(self.channels) {
            self.push(frame.iter().copied(), out);
        }
    }

    /// [`Self::process`] of the columns `columns` of frames of `stride`
    /// samples, in the order of the inputs.
    fn take(&mut self, input: &[f32], stride: usize, columns: &[usize], out: &mut Vec<f32>) {
        debug_assert_eq!(columns.len(), self.channels);
        for frame in input.chunks_exact(stride) {
            self.push(columns.iter().map(|&c| frame[c]), out);
        }
    }

    /// Takes one frame of the inputs.
    fn push(&mut self, frame: impl Iterator<Item = f32>, out: &mut Vec<f32>) {
        let at = self.n - self.b + self.fill;
        for (c, v) in frame.enumerate() {
            self.history[c * self.n + at] = f64::from(v);
        }
        self.fill += 1;
        if self.fill == self.b {
            self.block(out, self.b);
        }
    }

    /// Appends the frames of the block still filling. Each output frame
    /// is of the input frames up to its own, so what the block holds after
    /// the input (frames of the block before) reaches none of them.
    ///
    /// The convolution is then over: the block has moved on as a whole one
    /// would, and frames given after it are not convolved with the input
    /// before; a new convolution takes a new convolver.
    pub fn finish(&mut self, out: &mut Vec<f32>) {
        if self.fill > 0 {
            self.block(out, self.fill);
        }
    }

    /// Convolves the block filling and appends its first `emit` frames.
    fn block(&mut self, out: &mut Vec<f32>, emit: usize) {
        let (b, n, bins, parts) = (self.b, self.n, self.bins, self.parts);
        self.head = (self.head + 1) % parts;
        // the input spectra, two inputs a transform
        for a in (0..self.channels).step_by(2) {
            let pair = (a + 1 < self.channels).then_some(a + 1);
            self.z_re.copy_from_slice(&self.history[a * n..(a + 1) * n]);
            match pair {
                Some(b) => self.z_im.copy_from_slice(&self.history[b * n..(b + 1) * n]),
                None => self.z_im.fill(0.0),
            }
            self.fft.forward(&mut self.z_re, &mut self.z_im);
            let xa = (a * parts + self.head) * bins;
            match pair {
                None => {
                    self.x_re[xa..xa + bins].copy_from_slice(&self.z_re[..bins]);
                    self.x_im[xa..xa + bins].copy_from_slice(&self.z_im[..bins]);
                }
                Some(b) => {
                    let xb = (b * parts + self.head) * bins;
                    for k in 0..bins {
                        let m = if k == 0 { 0 } else { n - k };
                        let (zr, zi) = (self.z_re[k], self.z_im[k]);
                        let (wr, wi) = (self.z_re[m], self.z_im[m]);
                        // A = (Z[k] + conj Z[n-k]) / 2, B = (Z[k] - conj Z[n-k]) / 2j
                        self.x_re[xa + k] = 0.5 * (zr + wr);
                        self.x_im[xa + k] = 0.5 * (zi - wi);
                        self.x_re[xb + k] = 0.5 * (zi + wi);
                        self.x_im[xb + k] = 0.5 * (wr - zr);
                    }
                }
            }
        }
        // the two ears' spectra
        for ear in 0..2 {
            self.y_re[ear].fill(0.0);
            self.y_im[ear].fill(0.0);
        }
        for c in 0..self.channels {
            for part in 0..self.own_parts[c] {
                let slot = (self.head + parts - part) % parts;
                let x = (c * parts + slot) * bins;
                let x_re = &self.x_re[x..x + bins];
                let x_im = &self.x_im[x..x + bins];
                for ear in 0..2 {
                    let h = ((c * 2 + ear) * parts + part) * bins;
                    let h_re = &self.h_re[h..h + bins];
                    let h_im = &self.h_im[h..h + bins];
                    for ((((yr, yi), (xr, xi)), hr), hi) in self.y_re[ear]
                        .iter_mut()
                        .zip(self.y_im[ear].iter_mut())
                        .zip(x_re.iter().zip(x_im))
                        .zip(h_re)
                        .zip(h_im)
                    {
                        *yr += xr * hr - xi * hi;
                        *yi += xr * hi + xi * hr;
                    }
                }
            }
        }
        // one inverse transform: the left ear real, the right imaginary
        let [l_re, r_re] = &self.y_re;
        let [l_im, r_im] = &self.y_im;
        for k in 0..bins {
            self.z_re[k] = l_re[k] - r_im[k];
            self.z_im[k] = l_im[k] + r_re[k];
        }
        for k in bins..n {
            let m = n - k;
            // conj L[m] + j conj R[m]
            self.z_re[k] = l_re[m] + r_im[m];
            self.z_im[k] = r_re[m] - l_im[m];
        }
        self.fft.inverse(&mut self.z_re, &mut self.z_im);
        out.reserve(2 * emit);
        for i in n - b..n - b + emit {
            out.push(self.z_re[i] as f32);
            out.push(self.z_im[i] as f32);
        }
        // the frames move on by a block
        for c in 0..self.channels {
            self.history.copy_within(c * n + b..(c + 1) * n, c * n);
        }
        self.fill = 0;
    }
}

/// A radix-2 complex fast Fourier transform of double precision.
#[derive(Debug, Clone)]
struct Fft {
    n: usize,
    /// The pairs the bit-reversed order swaps.
    swaps: Vec<(usize, usize)>,
    /// The twiddles of each stage after the first, exp(-pi i j / h) for
    /// j < h, the stage of butterflies h apart.
    stages: Vec<(Vec<f64>, Vec<f64>)>,
}

impl Fft {
    fn new(n: usize) -> Self {
        assert!(n.is_power_of_two() && n >= 2);
        let bits = n.trailing_zeros();
        let swaps = (0..n)
            .map(|i| (i, i.reverse_bits() >> (usize::BITS - bits)))
            .filter(|&(i, j)| j > i)
            .collect();
        let mut stages = Vec::new();
        let mut half = 2;
        while half < n {
            let angle = |j: usize| -PI * j as f64 / half as f64;
            stages.push((
                (0..half).map(|j| angle(j).cos()).collect(),
                (0..half).map(|j| angle(j).sin()).collect(),
            ));
            half *= 2;
        }
        Self { n, swaps, stages }
    }

    /// X[k] = sum x[t] exp(-2 pi i k t / n), in place.
    fn forward(&self, re: &mut [f64], im: &mut [f64]) {
        assert!(re.len() == self.n && im.len() == self.n);
        for &(i, j) in &self.swaps {
            re.swap(i, j);
            im.swap(i, j);
        }
        // butterflies of neighbours: the twiddle is 1
        for (r, i) in re
            .as_chunks_mut::<2>()
            .0
            .iter_mut()
            .zip(im.as_chunks_mut::<2>().0)
        {
            *r = [r[0] + r[1], r[0] - r[1]];
            *i = [i[0] + i[1], i[0] - i[1]];
        }
        for (w_re, w_im) in &self.stages {
            let half = w_re.len();
            for (r, i) in re
                .chunks_exact_mut(2 * half)
                .zip(im.chunks_exact_mut(2 * half))
            {
                let (ar, br) = r.split_at_mut(half);
                let (ai, bi) = i.split_at_mut(half);
                for (((((ar, ai), br), bi), wr), wi) in ar
                    .iter_mut()
                    .zip(ai.iter_mut())
                    .zip(br.iter_mut())
                    .zip(bi.iter_mut())
                    .zip(w_re)
                    .zip(w_im)
                {
                    let tr = *br * wr - *bi * wi;
                    let ti = *br * wi + *bi * wr;
                    *br = *ar - tr;
                    *bi = *ai - ti;
                    *ar += tr;
                    *ai += ti;
                }
            }
        }
    }

    /// x[t] = (1/n) sum X[k] exp(2 pi i k t / n), in place.
    fn inverse(&self, re: &mut [f64], im: &mut [f64]) {
        for v in im.iter_mut() {
            *v = -*v;
        }
        self.forward(re, im);
        let scale = 1.0 / self.n as f64;
        for v in re.iter_mut() {
            *v *= scale;
        }
        for v in im.iter_mut() {
            *v *= -scale;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::layout;
    use crate::renderer::{Renderer, program_elements};
    use oadec_emdf::oamd::{BedChannel, Gain};
    use oadec_spatial::program::{BedState, ElementState, ObjectState};
    use oadec_spatial::{Event, Program};

    /// A repeatable sequence in [-1, 1).
    struct Noise(u64);

    impl Noise {
        fn next(&mut self) -> f32 {
            self.0 = self
                .0
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            ((self.0 >> 40) as f64 / f64::from(1u32 << 23) - 1.0) as f32
        }

        fn take(&mut self, n: usize) -> Vec<f32> {
            (0..n).map(|_| self.next()).collect()
        }
    }

    fn db(x: f64) -> f64 {
        20.0 * x.log10()
    }

    /// The transform is the discrete Fourier transform of its definition,
    /// and the inverse undoes it.
    #[test]
    fn the_transform_is_the_dft() {
        let n = 64;
        let fft = Fft::new(n);
        let mut noise = Noise(7);
        let x_re: Vec<f64> = noise.take(n).iter().map(|&v| f64::from(v)).collect();
        let x_im: Vec<f64> = noise.take(n).iter().map(|&v| f64::from(v)).collect();
        let (mut re, mut im) = (x_re.clone(), x_im.clone());
        fft.forward(&mut re, &mut im);
        for k in 0..n {
            let (mut sr, mut si) = (0.0, 0.0);
            for t in 0..n {
                let a = -2.0 * PI * (k * t) as f64 / n as f64;
                sr += x_re[t] * a.cos() - x_im[t] * a.sin();
                si += x_re[t] * a.sin() + x_im[t] * a.cos();
            }
            assert!(
                (re[k] - sr).abs() < 1e-12 && (im[k] - si).abs() < 1e-12,
                "bin {k}"
            );
        }
        fft.inverse(&mut re, &mut im);
        for t in 0..n {
            assert!((re[t] - x_re[t]).abs() < 1e-14 && (im[t] - x_im[t]).abs() < 1e-14);
        }
    }

    /// Direct convolution, in double precision, as long as the input.
    fn direct(input: &[f32], channels: usize, filters: &[[Vec<f32>; 2]]) -> Vec<f64> {
        let frames = input.len() / channels;
        let mut out = vec![0.0; frames * 2];
        for (c, pair) in filters.iter().enumerate() {
            for (ear, h) in pair.iter().enumerate() {
                for t in 0..frames {
                    let mut s = 0.0;
                    for (j, &v) in h.iter().enumerate().take(t + 1) {
                        s += f64::from(v) * f64::from(input[(t - j) * channels + c]);
                    }
                    out[t * 2 + ear] += s;
                }
            }
        }
        out
    }

    /// The partitioned convolution is the direct convolution to within
    /// -120 dB of full scale: inputs at full scale, filters of several
    /// partitions and of one tap, an odd number of inputs, the input in
    /// pieces that are not blocks, and an input that ends inside a block.
    #[test]
    fn the_partitioned_convolution_is_the_direct_one() {
        let mut noise = Noise(11);
        for (partition, lengths) in [
            (Some(64), vec![300, 1, 64, 129, 65]),
            (Some(256), vec![256, 256, 256, 256]),
            (Some(64), vec![1]),
            (None, vec![256, 256, 256, 1, 200]),
            (None, vec![1000, 3]),
            (None, vec![1]),
        ] {
            let filters: Vec<[Vec<f32>; 2]> = lengths
                .iter()
                .map(|&len| {
                    let scale = 1.0 / (len as f32).sqrt();
                    let mut ear = || noise.take(len).iter().map(|v| v * scale).collect();
                    [ear(), ear()]
                })
                .collect();
            let channels = filters.len();
            let frames = 5000;
            let input = noise.take(frames * channels);
            let mut conv = match partition {
                Some(p) => Convolver::new(&filters, p),
                None => Convolver::whole(&filters),
            };
            let mut out = Vec::new();
            let mut at = 0;
            for piece in [1, 63, 200, 5, 64, 3100, 5000] {
                let end = (at + piece).min(frames);
                conv.process(&input[at * channels..end * channels], &mut out);
                at = end;
            }
            conv.finish(&mut out);
            assert_eq!(out.len(), frames * 2);
            let want = direct(&input, channels, &filters);
            let worst = out
                .iter()
                .zip(&want)
                .map(|(&a, b)| (f64::from(a) - b).abs())
                .fold(0.0, f64::max);
            // what it is, for `--nocapture`
            eprintln!(
                "partition {partition:?}, block {}: {:.1} dBFS",
                conv.block_length(),
                db(worst)
            );
            assert!(
                db(worst) <= -120.0,
                "partition {partition:?}, block {}: {:.1} dBFS",
                conv.block_length(),
                db(worst)
            );
        }
    }

    /// The loudspeakers of the virtual 7.1.4 are at the nominal directions
    /// of BS.2051-3 system J, the upper layer at 30 degrees; the LFE has
    /// none.
    #[test]
    fn the_virtual_loudspeakers_are_at_the_nominal_directions() {
        let l = layout(VIRTUAL_LAYOUT).unwrap();
        let got: Vec<_> = l.speakers.iter().map(nominal_direction).collect();
        assert_eq!(
            got,
            [
                Some((30.0, 0.0)),
                Some((-30.0, 0.0)),
                Some((0.0, 0.0)),
                None,
                Some((135.0, 0.0)),
                Some((-135.0, 0.0)),
                Some((90.0, 0.0)),
                Some((-90.0, 0.0)),
                Some((45.0, 30.0)),
                Some((-45.0, 30.0)),
                Some((135.0, 30.0)),
                Some((-135.0, 30.0)),
            ]
        );
    }

    fn grid(step: f64, elevations: &[f64]) -> Vec<Direction> {
        let mut d = Vec::new();
        for &elevation in elevations {
            let mut azimuth = 0.0;
            while azimuth < 360.0 {
                d.push(Direction {
                    azimuth,
                    elevation,
                    distance: 1.2,
                });
                azimuth += step;
            }
        }
        d
    }

    /// The nearest measured direction is the one of the smallest angle,
    /// across the 0/360 seam and the poles; of two at the same angle the
    /// first; and the angle is given.
    #[test]
    fn the_nearest_direction_is_the_smallest_angle() {
        let mut directions = grid(20.0, &[0.0, 40.0]);
        // a direction measured twice, the second time at another distance
        directions.push(Direction {
            azimuth: 100.0,
            elevation: 0.0,
            distance: 2.0,
        });
        let n = directions.len();
        let set = HrirSet::new(48_000, 1, directions, vec![0.0; n * 2]).unwrap();
        let at = |i: usize| (set.directions()[i].azimuth, set.directions()[i].elevation);
        // -25 is 335, 5 degrees from 340
        let (i, e) = set.nearest(-25.0, 0.0);
        assert_eq!(at(i), (340.0, 0.0));
        assert!((e - 5.0).abs() < 1e-9);
        let (i, e) = set.nearest(100.0, 0.0);
        assert_eq!((i, e), (5, 0.0));
        assert_eq!(set.directions()[i].distance, 1.2);
        let (i, e) = set.nearest(45.0, 30.0);
        assert_eq!(at(i), (40.0, 40.0));
        let (a, b) = (30f64.to_radians(), 40f64.to_radians());
        let cos = a.sin() * b.sin() + a.cos() * b.cos() * 5f64.to_radians().cos();
        assert!((e - cos.acos().to_degrees()).abs() < 1e-9, "{e}");
        let (i, e) = set.nearest(355.0, 0.0);
        assert_eq!(at(i), (0.0, 0.0));
        assert!((e - 5.0).abs() < 1e-9);
        // straight up: 50 degrees from every direction at 40
        let (i, e) = set.nearest(0.0, 90.0);
        assert_eq!(at(i), (0.0, 40.0));
        assert!((e - 50.0).abs() < 1e-9);
    }

    /// A set is refused when it is not what it says.
    #[test]
    fn a_set_that_is_not_what_it_says_is_refused() {
        let d = grid(90.0, &[0.0]);
        assert_eq!(
            HrirSet::new(48_000, 2, d.clone(), vec![0.0; 15]),
            Err(BinauralError::Size {
                got: 15,
                directions: 4,
                taps: 2,
                want: 16
            })
        );
        assert_eq!(
            HrirSet::new(48_000, 0, d.clone(), vec![]),
            Err(BinauralError::NoTaps)
        );
        assert_eq!(
            HrirSet::new(0, 1, d.clone(), vec![0.0; 8]),
            Err(BinauralError::NoRate)
        );
        assert_eq!(
            HrirSet::new(48_000, 1, vec![], vec![]),
            Err(BinauralError::NoDirections)
        );
        let mut s = vec![0.0; 8];
        s[5] = f32::NAN;
        assert_eq!(
            HrirSet::new(48_000, 1, d.clone(), s),
            Err(BinauralError::NotFinite(2))
        );
        let mut bad = d.clone();
        bad[3].elevation = f64::INFINITY;
        assert_eq!(
            HrirSet::new(48_000, 1, bad, vec![0.0; 8]),
            Err(BinauralError::BadDirection(3))
        );
        let set = HrirSet::new(44_100, 1, d, vec![0.0; 8]).unwrap();
        let l = layout(VIRTUAL_LAYOUT).unwrap();
        assert_eq!(
            Binaural::new(l, &set, 48_000, BinauralOptions::default()).err(),
            Some(BinauralError::Rate {
                set: 44_100,
                stream: 48_000
            })
        );
        assert_eq!(
            Binaural::new(
                l,
                &set,
                44_100,
                BinauralOptions {
                    lfe_db: Some(f64::NAN)
                }
            )
            .err(),
            Some(BinauralError::LfeLevel)
        );
    }

    /// A synthetic set: every direction of `directions`, each ear a single
    /// tap of the gain and delay `ear` gives it.
    fn delay_set(
        directions: Vec<Direction>,
        taps: usize,
        ear: impl Fn(&Direction) -> [(usize, f32); 2],
    ) -> HrirSet {
        let mut samples = vec![0.0; directions.len() * taps * 2];
        for (i, d) in directions.iter().enumerate() {
            for (e, (delay, gain)) in ear(d).into_iter().enumerate() {
                samples[(i * taps + delay) * 2 + e] = gain;
            }
        }
        HrirSet::new(48_000, taps, directions, samples).unwrap()
    }

    fn bed_event(channel: BedChannel) -> Event {
        Event {
            id: oadec_spatial::program::bed_channel_id(channel),
            sample_pos: 0,
            state: ElementState::Bed(BedState {
                active: true,
                importance: 1.0,
                gain: Gain::Db(0),
                ramp: 0,
                trim_bypass: false,
            }),
            previous: None,
        }
    }

    fn object_event(id: u32, pos: [f32; 3]) -> Event {
        Event {
            id,
            sample_pos: 0,
            state: ElementState::Object(ObjectState {
                active: true,
                pos,
                snap: false,
                elevation: true,
                zones: 0,
                size: [0.0; 3],
                importance: 1.0,
                gain: Gain::Db(0),
                ramp: 0,
                trim_bypass: false,
                screen_factor: 0.0,
                depth_factor: 0.25,
            }),
            previous: None,
        }
    }

    /// Renders `input` (one column an element) of an LFE bed channel and
    /// objects at `positions` to the virtual 7.1.4, and folds it.
    fn render(
        set: &HrirSet,
        positions: &[[f32; 3]],
        input: &[f32],
        options: BinauralOptions,
    ) -> (Vec<f32>, Vec<f32>) {
        let layout = layout(VIRTUAL_LAYOUT).unwrap();
        let first = oadec_spatial::program::FIRST_OBJECT_ID;
        let specs = program_elements(&Program {
            beds: vec![vec![BedChannel::LFE]],
            isf_index: None,
            isf_objects: 0,
            dynamic_objects: positions.len(),
        });
        let mut renderer = Renderer::new(layout, &specs).unwrap();
        renderer.push_event(&bed_event(BedChannel::LFE)).unwrap();
        for (i, &p) in positions.iter().enumerate() {
            renderer
                .push_event(&object_event(first + i as u32, p))
                .unwrap();
        }
        let frames = input.len() / specs.len();
        let mut feeds = vec![0.0; frames * layout.channels()];
        renderer.render(input, &mut feeds);
        let mut binaural = Binaural::new(layout, set, 48_000, options).unwrap();
        let mut ears = Vec::new();
        for piece in feeds.chunks(layout.channels() * 1000) {
            binaural.process(piece, &mut ears);
        }
        binaural.finish(&mut ears);
        assert_eq!(ears.len(), frames * 2);
        (feeds, ears)
    }

    /// With the unit impulse for every ear of every direction, each ear is
    /// the sum of the virtual loudspeakers' feeds, the LFE at its level:
    /// the fold adds nothing of its own to the core render.
    #[test]
    fn with_unit_impulses_each_ear_is_the_sum_of_the_loudspeakers() {
        let set = delay_set(grid(15.0, &[0.0, 30.0]), 4, |_| [(0, 1.0), (0, 1.0)]);
        let layout = layout(VIRTUAL_LAYOUT).unwrap();
        let positions = [[-1.0, 1.0, 0.0], [0.3, -0.4, 0.5], [1.0, -1.0, 1.0]];
        let mut noise = Noise(3);
        let frames = 3000;
        let input: Vec<f32> = noise.take(frames * 4).iter().map(|v| v * 0.25).collect();
        for lfe_db in [Some(LFE_DB), Some(-10.0), None] {
            let (feeds, ears) = render(&set, &positions, &input, BinauralOptions { lfe_db });
            let g = lfe_db.map_or(0.0, |db| 10f64.powf(db / 20.0));
            let mut worst = 0.0f64;
            for (t, frame) in feeds.chunks_exact(layout.channels()).enumerate() {
                let sum: f64 = frame
                    .iter()
                    .zip(layout.speakers)
                    .map(|(&v, s)| f64::from(v) * if s.lfe { g } else { 1.0 })
                    .sum();
                for ear in 0..2 {
                    worst = worst.max((f64::from(ears[t * 2 + ear]) - sum).abs());
                }
            }
            eprintln!("unit impulses, LFE {lfe_db:?}: {:.1} dBFS", db(worst));
            assert!(db(worst) <= -120.0, "{lfe_db:?}: {:.1} dBFS", db(worst));
        }
    }

    /// The sum of squares of `x`.
    fn energy(x: impl Iterator<Item = f32>) -> f64 {
        x.map(|v| f64::from(v) * f64::from(v)).sum()
    }

    /// With responses of unit energy (the two ears together) and delays
    /// that keep the paths apart, the two ears carry the energy of the
    /// object: the panner keeps it among the loudspeakers (BS.2127-1 clause
    /// 7.3.10) and the fold among the ears, for a point between eight
    /// loudspeakers as for one on a loudspeaker. The LFE adds its level.
    #[test]
    fn the_energy_of_the_object_reaches_the_ears() {
        let directions = grid(5.0, &[0.0, 30.0]);
        // each direction delays of its own in each ear, and its own share
        // between the ears
        let set = delay_set(directions, 144, |d| {
            let k = (d.azimuth / 5.0) as usize + if d.elevation > 0.0 { 72 } else { 0 };
            let left = 0.5 + 0.4 * (d.azimuth.to_radians().sin());
            [
                (k, left.sqrt() as f32),
                ((k * 5) % 144, (1.0 - left).sqrt() as f32),
            ]
        });
        let frames = 4 * 48_000;
        let mut noise = Noise(5);
        for pos in [[0.3, -0.2, 0.6], [-1.0, 1.0, 0.0], [0.5, 0.0, 0.0]] {
            let object = noise.take(frames);
            let input: Vec<f32> = object.iter().flat_map(|&v| [0.0, v]).collect();
            let (_, ears) = render(&set, &[pos], &input, BinauralOptions { lfe_db: None });
            let ratio = energy(ears.iter().copied()) / energy(object.iter().copied());
            assert!(
                (10.0 * ratio.log10()).abs() < 0.05,
                "{pos:?}: {:.3} dB",
                10.0 * ratio.log10()
            );
        }
        // the LFE: in each ear at its level, no HRIR
        let lfe = noise.take(frames);
        let input: Vec<f32> = lfe.iter().flat_map(|&v| [v, 0.0]).collect();
        let (_, ears) = render(&set, &[[0.0, 1.0, 0.0]], &input, BinauralOptions::default());
        for ear in 0..2 {
            let ratio =
                energy(ears.iter().skip(ear).step_by(2).copied()) / energy(lfe.iter().copied());
            assert!((10.0 * ratio.log10() - 5.5).abs() < 1e-6);
        }
    }

    /// An object in one direction reaches each ear through that direction's
    /// response alone: the near ear first and louder, at the delays and
    /// gains of the response, for an object on the left and one on the
    /// right, behind and above.
    #[test]
    fn an_object_in_one_direction_reaches_the_right_ear_at_the_right_time() {
        // an interaural delay and level that grow with the lateral angle
        let ears = |d: &Direction| {
            let lateral = d.azimuth.to_radians().sin() * d.elevation.to_radians().cos();
            let itd = (15.0 * lateral).round() as i64;
            let g = |s: f64| (0.5 * (1.0 + 0.8 * s)).sqrt() as f32;
            [
                ((20 - itd) as usize, g(lateral)),
                ((20 + itd) as usize, g(-lateral)),
            ]
        };
        let set = delay_set(grid(5.0, &[0.0, 30.0]), 48, ears);
        let impulse_at = 1000;
        for (pos, azimuth, elevation) in [
            // Lss (M+090), Rtb (U-135), L (M+030)
            ([-1.0, 0.0, 0.0], 90.0, 0.0),
            ([1.0, -1.0, 1.0], -135.0, 30.0),
            ([-1.0, 1.0, 0.0], 30.0, 0.0),
        ] {
            let mut input = vec![0.0f32; 4000 * 2];
            input[impulse_at * 2 + 1] = 0.5;
            let (_, out) = render(&set, &[pos], &input, BinauralOptions::default());
            let d = Direction {
                azimuth: if azimuth < 0.0 {
                    azimuth + 360.0
                } else {
                    azimuth
                },
                elevation,
                distance: 1.2,
            };
            for (ear, (delay, gain)) in ears(&d).into_iter().enumerate() {
                let x: Vec<f32> = out.iter().skip(ear).step_by(2).copied().collect();
                let (peak, value) = x
                    .iter()
                    .enumerate()
                    .max_by(|a, b| a.1.abs().total_cmp(&b.1.abs()))
                    .unwrap();
                assert_eq!(peak, impulse_at + delay, "{pos:?} ear {ear}");
                assert!((value - 0.5 * gain).abs() < 1e-6, "{pos:?} ear {ear}");
                // nothing else in that ear
                let rest = energy(x.iter().copied()) - f64::from(*value).powi(2);
                assert!(rest < 1e-12, "{pos:?} ear {ear}: {rest}");
            }
            let [(near, g_near), (far, g_far)] = ears(&d);
            if azimuth > 0.0 {
                assert!(near < far && g_near > g_far, "left: the left ear first");
            } else {
                assert!(near > far && g_near < g_far, "right: the right ear first");
            }
        }
    }

    /// The choices: one a loudspeaker, LFE out, each with its angle.
    #[test]
    fn each_loudspeaker_says_which_direction_it_took() {
        let set = delay_set(grid(10.0, &[0.0, 40.0]), 1, |_| [(0, 1.0), (0, 1.0)]);
        let l = layout(VIRTUAL_LAYOUT).unwrap();
        let b = Binaural::new(l, &set, 48_000, BinauralOptions::default()).unwrap();
        let names: Vec<_> = b.choices().iter().map(|c| c.speaker).collect();
        assert_eq!(
            names,
            [
                "L", "R", "C", "Lrs", "Rrs", "Lss", "Rss", "Ltf", "Rtf", "Ltb", "Rtb"
            ]
        );
        let ltf = b.choices()[7];
        assert_eq!((ltf.azimuth, ltf.elevation), (45.0, 30.0));
        assert_eq!((ltf.measured.azimuth, ltf.measured.elevation), (40.0, 40.0));
        assert_eq!(ltf.measured, set.directions()[ltf.index]);
        assert!((ltf.error - set.nearest(45.0, 30.0).1).abs() < 1e-12);
        let l_choice = b.choices()[0];
        assert_eq!((l_choice.measured.azimuth, l_choice.error), (30.0, 0.0));
        assert_eq!(b.lfe_db(), Some(LFE_DB));
    }

    /// An LFE level whose gain is beyond a 32-bit float is refused: it
    /// would make every sample of the ears infinite, or not a number.
    #[test]
    fn an_lfe_level_beyond_a_float_is_refused() {
        assert_eq!(lfe_gain(800.0), Err(BinauralError::LfeTooLoud(800.0)));
        assert_eq!(lfe_gain(771.0), Err(BinauralError::LfeTooLoud(771.0)));
        assert!(lfe_gain(770.0).is_ok_and(|g| (g as f32).is_finite()));
        assert_eq!(lfe_gain(0.0), Ok(1.0));
        assert_eq!(lfe_gain(-20.0), Ok(0.1));
        assert_eq!(lfe_gain(f64::INFINITY), Err(BinauralError::LfeLevel));
        let set = delay_set(grid(90.0, &[0.0]), 1, |_| [(0, 1.0), (0, 1.0)]);
        let l = layout(VIRTUAL_LAYOUT).unwrap();
        assert_eq!(
            Binaural::new(
                l,
                &set,
                48_000,
                BinauralOptions {
                    lfe_db: Some(800.0)
                }
            )
            .err(),
            Some(BinauralError::LfeTooLoud(800.0))
        );
    }

    /// A set of more samples than an index reaches is refused before any
    /// sample is counted.
    #[test]
    fn a_set_beyond_an_index_is_refused() {
        let d = grid(90.0, &[0.0]);
        let taps = usize::MAX / 2 + 1;
        assert_eq!(
            HrirSet::new(48_000, taps, d.clone(), vec![]),
            Err(BinauralError::TooLarge {
                directions: 4,
                taps
            })
        );
        let taps = usize::MAX / 8 + 1;
        assert_eq!(
            HrirSet::new(48_000, taps, d, vec![]),
            Err(BinauralError::TooLarge {
                directions: 4,
                taps
            })
        );
    }

    /// Of two directions at the same angle the first of the set is taken,
    /// though the rounding of the arithmetic puts them ulps apart.
    #[test]
    fn of_two_directions_at_the_same_angle_the_first_is_taken() {
        let at = |a: f64| Direction {
            azimuth: a,
            elevation: 0.0,
            distance: 1.2,
        };
        for pair in [[40.0, 20.0], [20.0, 40.0], [-10.0, 50.0], [50.0, -10.0]] {
            let set = HrirSet::new(48_000, 1, pair.map(at).to_vec(), vec![0.0; 4]).unwrap();
            let (i, e) = set.nearest(pair.iter().sum::<f64>() / 2.0, 0.0);
            assert_eq!(i, 0, "{pair:?}");
            assert!(
                (e - (pair[0] - pair[1]).abs() / 2.0).abs() < 1e-9,
                "{pair:?}"
            );
        }
        // a direction nearer by more than the rounding is taken
        let set = HrirSet::new(48_000, 1, vec![at(40.0), at(20.0)], vec![0.0; 4]).unwrap();
        assert_eq!(set.nearest(29.999, 0.0).0, 1);
    }

    /// Two angles are the same within 1e-9 degrees and no further, wherever
    /// they lie: near 0 and 180, where a cosine hardly changes, and at the
    /// poles; and the angle they are held to is the smallest of the set, not
    /// the one of the direction before.
    #[test]
    fn a_direction_nearer_by_more_than_a_billionth_of_a_degree_is_taken() {
        let nearest = |want: (f64, f64), measured: &[(f64, f64)]| {
            let at = |&(azimuth, elevation): &(f64, f64)| Direction {
                azimuth,
                elevation,
                distance: 1.2,
            };
            let n = measured.len();
            let directions = measured.iter().map(at).collect();
            HrirSet::new(48_000, 1, directions, vec![0.0; n * 2])
                .unwrap()
                .nearest(want.0, want.1)
        };
        for (want, further, nearer) in [
            ((30.0, 0.0), (30.000_08, 0.0), (30.0, 0.0)),
            ((30.0, 0.0), (30.000_000_005, 0.0), (30.0, 0.0)),
            ((30.0, 0.0), (210.0, 0.0), (210.000_08, 0.0)),
            ((30.0, 0.0), (210.0, 0.0), (209.999_999_995, 0.0)),
            ((0.0, 90.0), (70.0, 89.999_92), (200.0, 90.0)),
            ((0.0, -90.0), (70.0, -89.999_92), (200.0, -90.0)),
            ((0.0, 90.0), (0.0, -90.0), (0.0, -89.999_92)),
            ((45.0, 30.0), (45.0, 30.000_08), (45.0, 30.0)),
        ] {
            assert_eq!(nearest(want, &[further, nearer]).0, 1, "{want:?}");
            assert_eq!(nearest(want, &[nearer, further]).0, 0, "{want:?}");
        }
        assert_eq!(
            nearest((30.0, 0.0), &[(30.000_08, 0.0), (30.0, 0.0)]).1,
            0.0
        );
        // the same direction by two names, and two at the same angle
        for (want, pair) in [
            ((30.0, 0.0), [(390.0, 0.0), (30.0, 0.0)]),
            ((0.0, 90.0), [(120.0, 90.0), (0.0, 90.0)]),
            ((0.0, -90.0), [(120.0, -90.0), (0.0, -90.0)]),
            ((30.0, 0.0), [(30.000_000_000_5, 0.0), (30.0, 0.0)]),
            ((45.0, 30.0), [(90.0, 0.0), (0.0, 0.0)]),
        ] {
            assert_eq!(nearest(want, &pair).0, 0, "{want:?}");
            assert_eq!(nearest(want, &[pair[1], pair[0]]).0, 0, "{want:?}");
        }
        // each a little nearer than the one before: only the last two are
        // within a billionth of the smallest angle
        let steps = [27e-10, 18e-10, 9e-10, 0.0].map(|off| (30.0 + off, 0.0));
        assert_eq!(nearest((30.0, 0.0), &steps).0, 2);
        // no angle to hold to: the first direction, and no panic
        for want in [
            (f64::NAN, 0.0),
            (0.0, f64::INFINITY),
            (f64::NEG_INFINITY, 0.0),
        ] {
            let (first, angle) = nearest(want, &[(0.0, 0.0), (90.0, 0.0)]);
            assert!(first == 0 && angle.is_nan(), "{want:?}: {first}, {angle}");
        }
    }

    /// The LFE is not convolved: each ear is the LFE at its gain, sample
    /// for sample, the other loudspeakers silent through responses of
    /// zeros; and left out, it is not heard.
    #[test]
    fn the_lfe_reaches_the_ears_at_its_gain_alone() {
        let set = delay_set(grid(15.0, &[0.0, 30.0]), 300, |_| [(0, 0.0), (0, 0.0)]);
        let l = layout(VIRTUAL_LAYOUT).unwrap();
        let lfe = l.speakers.iter().position(|s| s.lfe).unwrap();
        let frames = 5000;
        let mut noise = Noise(9);
        let mut feeds = vec![0.0f32; frames * l.channels()];
        for (t, frame) in feeds.chunks_exact_mut(l.channels()).enumerate() {
            frame[lfe] = noise.next();
            frame[(t % (l.channels() - 1) + lfe + 1) % l.channels()] = noise.next();
        }
        for lfe_db in [Some(LFE_DB), Some(-3.0), None] {
            let mut b = Binaural::new(l, &set, 48_000, BinauralOptions { lfe_db }).unwrap();
            let mut ears = Vec::new();
            for piece in feeds.chunks(l.channels() * 777) {
                b.process(piece, &mut ears);
            }
            b.finish(&mut ears);
            assert_eq!(ears.len(), frames * 2);
            let g = lfe_db.map_or(0.0, |db| lfe_gain(db).unwrap());
            for (t, pair) in ears.as_chunks::<2>().0.iter().enumerate() {
                let want = (g * f64::from(feeds[t * l.channels() + lfe])) as f32;
                assert_eq!(*pair, [want, want], "{lfe_db:?} at {t}");
            }
        }
    }

    /// A layout of an LFE alone has nothing to convolve, and is refused.
    #[test]
    fn a_layout_of_an_lfe_alone_is_refused() {
        static ONLY_LFE: [crate::layout::Speaker; 1] = [crate::layout::Speaker {
            name: "LFE",
            label: "LFE",
            position: [0.0; 3],
            lfe: true,
        }];
        let l = Layout {
            name: "0.1",
            itu: None,
            speakers: &ONLY_LFE,
        };
        let set = delay_set(grid(90.0, &[0.0]), 1, |_| [(0, 1.0), (0, 1.0)]);
        assert_eq!(
            Binaural::new(&l, &set, 48_000, BinauralOptions::default()).err(),
            Some(BinauralError::NoSpeakers)
        );
    }
}
