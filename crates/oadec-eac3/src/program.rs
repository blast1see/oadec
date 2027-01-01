//! The channels of one programme, and where they come from (clause E.2.8).
//!
//! An Enhanced AC-3 bit stream carries a programme of more than 5.1 channels as
//! an independent substream holding a 5.1-compatible downmix followed
//! immediately by the dependent substreams that replace and extend it
//! (clause E.1.3.1.2). Which channels a dependent substream carries is said
//! either by its own `acmod` and `lfeon` or, when it sets `chanmape`, by the
//! custom channel map of table E.1.4.
//!
//! This module names those channels. Everything derived from a location — its
//! WAVE mask bit, its place in interchange order, the JOC downmix input it
//! feeds — hangs off one enum, so the three can never disagree with each other
//! the way three separate `match` ladders eventually do.

use std::cell::OnceCell;
use std::collections::{BTreeMap, VecDeque};

use oadec_bits::BitReader;

use crate::bsi::Bsi;
use crate::decoder::{Decoded, Decoder, FrameInput, OnCrcError};
use crate::decorr::{Decorrelation, ProgrammeScope, Status as DecorrelationStatus};
use crate::ecpl;
use crate::error::{Eac3Error, Result};
use crate::frame::{AhtCouplingFill, Options};
use crate::header::{FrameHeader, StreamType};
use crate::tables::{CHANNEL_ORDER, WINDOW_TABLE};

/// A channel location in a programme.
///
/// Table E.1.4 for the custom channel map, plus the names table 4.3 gives to
/// coded channels the custom map has no bit for: the dual-mono pair and the
/// mono surround.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum ChannelLoc {
    L,
    C,
    R,
    Ls,
    Rs,
    Lc,
    Rc,
    Lrs,
    Rrs,
    Cs,
    Ts,
    Lsd,
    Rsd,
    Lw,
    Rw,
    Vhl,
    Vhr,
    Vhc,
    Lts,
    Rts,
    Lfe2,
    Lfe,
    /// `acmod 0`, the first channel of a dual-mono pair.
    Ch1,
    /// `acmod 0`, the second channel of a dual-mono pair.
    Ch2,
    /// `acmod 4` and `acmod 5`, the mono surround. Table E.1.4 has no bit for
    /// it, so it can only reach a programme from an independent substream.
    S,
}

impl ChannelLoc {
    /// The name the tables of TS 102 366 use.
    #[must_use]
    pub const fn name(self) -> &'static str {
        use ChannelLoc::{
            C, Ch1, Ch2, Cs, L, Lc, Lfe, Lfe2, Lrs, Ls, Lsd, Lts, Lw, R, Rc, Rrs, Rs, Rsd, Rts, Rw,
            S, Ts, Vhc, Vhl, Vhr,
        };
        match self {
            L => "L",
            C => "C",
            R => "R",
            Ls => "Ls",
            Rs => "Rs",
            Lc => "Lc",
            Rc => "Rc",
            Lrs => "Lrs",
            Rrs => "Rrs",
            Cs => "Cs",
            Ts => "Ts",
            Lsd => "Lsd",
            Rsd => "Rsd",
            Lw => "Lw",
            Rw => "Rw",
            Vhl => "Vhl",
            Vhr => "Vhr",
            Vhc => "Vhc",
            Lts => "Lts",
            Rts => "Rts",
            Lfe2 => "LFE2",
            Lfe => "LFE",
            Ch1 => "Ch1",
            Ch2 => "Ch2",
            S => "S",
        }
    }

    /// The location of a name from table 4.3 or table E.1.4.
    ///
    /// `Lb` and `Rb` are accepted as the names TS 103 420 table 53 gives the
    /// rear surround pair that table E.1.4 calls `Lrs` and `Rrs`.
    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        use ChannelLoc::{
            C, Ch1, Ch2, Cs, L, Lc, Lfe, Lfe2, Lrs, Ls, Lsd, Lts, Lw, R, Rc, Rrs, Rs, Rsd, Rts, Rw,
            S, Ts, Vhc, Vhl, Vhr,
        };
        Some(match name {
            "L" => L,
            "C" => C,
            "R" => R,
            "Ls" => Ls,
            "Rs" => Rs,
            "Lc" => Lc,
            "Rc" => Rc,
            "Lrs" | "Lb" => Lrs,
            "Rrs" | "Rb" => Rrs,
            "Cs" => Cs,
            "Ts" => Ts,
            "Lsd" => Lsd,
            "Rsd" => Rsd,
            "Lw" => Lw,
            "Rw" => Rw,
            "Vhl" => Vhl,
            "Vhr" => Vhr,
            "Vhc" => Vhc,
            "Lts" => Lts,
            "Rts" => Rts,
            "LFE2" => Lfe2,
            "LFE" => Lfe,
            "Ch1" => Ch1,
            "Ch2" => Ch2,
            "S" => S,
            _ => return None,
        })
    }

    /// The `dwChannelMask` bit of `WAVEFORMATEXTENSIBLE`, or zero for a
    /// location WAVE cannot name (the surround-direct and wide pairs and the
    /// second LFE).
    #[must_use]
    pub const fn wave_mask(self) -> u32 {
        use ChannelLoc::{
            C, Ch1, Ch2, Cs, L, Lc, Lfe, Lfe2, Lrs, Ls, Lsd, Lts, Lw, R, Rc, Rrs, Rs, Rsd, Rts, Rw,
            S, Ts, Vhc, Vhl, Vhr,
        };
        match self {
            L | Ch1 => 0x1,
            R | Ch2 => 0x2,
            C => 0x4,
            Lfe => 0x8,
            Lrs => 0x10,
            Rrs => 0x20,
            Lc => 0x40,
            Rc => 0x80,
            S | Cs => 0x100,
            Ls => 0x200,
            Rs => 0x400,
            Ts => 0x800,
            Vhl => 0x1000,
            Vhc => 0x2000,
            Vhr => 0x4000,
            Lts => 0x8000,
            Rts => 0x2_0000,
            Lsd | Rsd | Lw | Rw | Lfe2 => 0,
        }
    }

    /// Position in WAVE interchange order, which is the order of the mask
    /// bits. Locations WAVE cannot name sort after every one it can, keeping
    /// their coded order among themselves.
    #[must_use]
    pub const fn interchange_rank(self) -> u8 {
        match self.wave_mask() {
            0 => 32,
            mask => mask.trailing_zeros() as u8,
        }
    }

    /// The JOC downmix input this location feeds under a given
    /// `joc_dmx_config_idx`, if any.
    ///
    /// Table 47 of TS 103 420 gives the downmix channels per configuration and
    /// the last two are not the same pair in all of them: configuration 1 ends
    /// `Lb, Rb`, the rear surround pair that table E.1.4 of TS 102 366 calls
    /// `Lrs` and `Rrs`, while configurations 2 and 4 end `Tfl, Tfr`, the top
    /// front pair that table E.1.4 calls `Vhl` and `Vhr`. Configurations 0 and
    /// 3 have five channels and no such pair. Reading the seven-channel
    /// configurations as if they all ended in the rear pair leaves a real
    /// stream's two height channels unmapped: title-082's Dolby Digital Plus
    /// track is configuration 4 over `L C R Ls Rs LFE Vhl Vhr`.
    #[must_use]
    pub const fn joc_input(self, dmx_config: u8) -> Option<usize> {
        use ChannelLoc::{C, L, Lrs, Ls, R, Rrs, Rs, Vhl, Vhr};
        Some(match self {
            L => 0,
            R => 1,
            C => 2,
            Ls => 3,
            Rs => 4,
            Lrs if dmx_config == 1 => 5,
            Rrs if dmx_config == 1 => 6,
            Vhl if dmx_config == 2 || dmx_config == 4 => 5,
            Vhr if dmx_config == 2 || dmx_config == 4 => 6,
            _ => return None,
        })
    }

    /// The name table 47 of TS 103 420 gives downmix input `input` of
    /// configuration `dmx_config`: `L R C Ls Rs` for all five, then `Lb Rb`
    /// for configuration 1 and `Tfl Tfr` for 2 and 4. `None` for an input the
    /// configuration does not have and for a reserved configuration. The LFE
    /// is no input (table 47, note).
    ///
    /// Table 53 calls `joc_channel_idx` 5 and 6 "Left Back" and "Right Back"
    /// whenever there are seven channels; under configurations 2 and 4 those
    /// two inputs are the top front pair all the same, as table 47 has them.
    #[must_use]
    pub const fn joc_input_name(dmx_config: u8, input: usize) -> Option<&'static str> {
        const FIVE: [&str; 5] = ["L", "R", "C", "Ls", "Rs"];
        match (dmx_config, input) {
            (0..=4, 0..=4) => Some(FIVE[input]),
            (1, 5) => Some("Lb"),
            (1, 6) => Some("Rb"),
            (2 | 4, 5) => Some("Tfl"),
            (2 | 4, 6) => Some("Tfr"),
            _ => None,
        }
    }
}

/// Channel locations of the custom channel map by `chanmap` bit, in the same
/// order as [`CHANMAP_LOCATIONS`], which the unit tests pin this against.
const CHANMAP: [&[ChannelLoc]; 16] = {
    use ChannelLoc::{
        C, Cs, L, Lc, Lfe, Lfe2, Lrs, Ls, Lsd, Lts, Lw, R, Rc, Rrs, Rs, Rsd, Rts, Rw, Ts, Vhc, Vhl,
        Vhr,
    };
    [
        &[L],
        &[C],
        &[R],
        &[Ls],
        &[Rs],
        &[Lc, Rc],
        &[Lrs, Rrs],
        &[Cs],
        &[Ts],
        &[Lsd, Rsd],
        &[Lw, Rw],
        &[Vhl, Vhr],
        &[Vhc],
        &[Lts, Rts],
        &[Lfe2],
        &[Lfe],
    ]
};

/// The most channels one programme may render (clause E.2.8.2).
pub const MAX_PROGRAM_CHANNELS: usize = 16;

/// Why a substream's channels could not be named.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LocationError {
    /// The channel map names a different number of channels than the substream
    /// codes. Clause E.1.3.1.8 requires the two to be equal.
    Count { locations: usize, coded: usize },
    /// A custom channel map on a substream that is not dependent. Only
    /// dependent substreams may carry one (clause E.1.3.1.7).
    NotDependent,
}

impl core::fmt::Display for LocationError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Count { locations, coded } => write!(
                f,
                "the channel map names {locations} channel locations but the substream codes {coded} channels"
            ),
            Self::NotDependent => {
                write!(
                    f,
                    "a custom channel map on a substream that is not dependent"
                )
            }
        }
    }
}

impl core::error::Error for LocationError {}

/// The channels a dependent substream carries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DependentLocations {
    pub locations: Vec<ChannelLoc>,
    /// The custom map named as many locations as the substream has
    /// full-bandwidth channels, and the substream also carries an LFE, so the
    /// LFE was appended. Clause E.1.3.1.8 says the two counts shall be equal
    /// and no stream to hand settles whether the map counts the LFE, so this is
    /// accepted and counted rather than refused.
    pub lfe_implied: bool,
}

/// The locations of the coded channels of an independent substream, in coded
/// order (table 4.3, with the LFE last).
#[must_use]
pub fn independent_locations(header: &FrameHeader) -> Vec<ChannelLoc> {
    let mut out: Vec<ChannelLoc> = CHANNEL_ORDER[usize::from(header.acmod)]
        .iter()
        .map(|n| ChannelLoc::from_name(n).expect("table 4.3 names are locations"))
        .collect();
    if header.lfeon {
        out.push(ChannelLoc::Lfe);
    }
    out
}

/// The locations named by a custom channel map, in coded order, pair bits
/// expanded to their two adjacent channels (table E.1.4).
#[must_use]
pub fn chanmap_locations(chanmap: u16) -> Vec<ChannelLoc> {
    (0..16)
        .filter(|bit| chanmap & (1 << (15 - bit)) != 0)
        .flat_map(|bit| CHANMAP[bit].iter().copied())
        .collect()
}

/// The locations of the coded channels of a dependent substream, in coded
/// order (clause E.2.8.2).
///
/// With `chanmape` clear the substream's own `acmod` and `lfeon` name them;
/// with it set the custom channel map does.
///
/// # Errors
///
/// [`LocationError::Count`] when the map names a different number of channels
/// than the substream codes, and [`LocationError::NotDependent`] when a
/// substream that is not dependent carries a map.
pub fn dependent_locations(
    header: &FrameHeader,
    bsi: &Bsi,
) -> core::result::Result<DependentLocations, LocationError> {
    if header.stream_type != StreamType::Dependent {
        if bsi.chanmap.is_some() {
            return Err(LocationError::NotDependent);
        }
        return Ok(DependentLocations {
            locations: independent_locations(header),
            lfe_implied: false,
        });
    }
    let Some(chanmap) = bsi.chanmap else {
        return Ok(DependentLocations {
            locations: independent_locations(header),
            lfe_implied: false,
        });
    };
    let mut locations = chanmap_locations(chanmap);
    let coded = header.nchans();
    let mut lfe_implied = false;
    if locations.len() != coded {
        if locations.len() == header.nfchans() && header.lfeon {
            locations.push(ChannelLoc::Lfe);
            lfe_implied = true;
        } else {
            return Err(LocationError::Count {
                locations: locations.len(),
                coded,
            });
        }
    }
    Ok(DependentLocations {
        locations,
        lfe_implied,
    })
}

/// What merging one substream's channels into a programme did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MergeOutcome {
    /// Channels that took the place of one the programme already had.
    pub replaced: usize,
    /// Channels the programme did not have before.
    pub added: usize,
    /// Channels dropped because the programme was already at its limit.
    pub over_capacity: usize,
}

/// The channels of a programme and the substream channel each is taken from.
///
/// Built by merging substreams in bitstream order per clause E.2.8.2: a
/// channel whose location the programme already carries replaces it, and one
/// whose location is new is appended. The independent substream is merged
/// first, so its 5.1-compatible downmix is what a dependent substream
/// overwrites.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProgramLayout {
    /// Programme channels, in the order they were first seen.
    pub channels: Vec<ChannelLoc>,
    /// For each programme channel, the substream it comes from and the coded
    /// channel within it.
    pub sources: Vec<(usize, usize)>,
}

impl ProgramLayout {
    /// Merges the channels of substream `part`, given in coded order.
    pub fn merge(&mut self, part: usize, locations: &[ChannelLoc]) -> MergeOutcome {
        self.merge_part(part, locations, true)
    }

    fn merge_part(&mut self, part: usize, locations: &[ChannelLoc], replace: bool) -> MergeOutcome {
        let mut out = MergeOutcome::default();
        for (coded, &loc) in locations.iter().enumerate() {
            if let Some(i) = self.channels.iter().position(|c| *c == loc) {
                if replace {
                    self.sources[i] = (part, coded);
                    out.replaced += 1;
                }
            } else if self.channels.len() < MAX_PROGRAM_CHANNELS {
                self.channels.push(loc);
                self.sources.push((part, coded));
                out.added += 1;
            } else {
                out.over_capacity += 1;
            }
        }
        out
    }

    /// Puts the channels in the order of `before`, if they are the same ones
    /// in another order, each still taken from where it is.
    fn keep_order(&mut self, before: &Self) {
        if self.channels == before.channels || self.channels.len() != before.channels.len() {
            return;
        }
        // no channel is twice in a layout
        let places = before.channels.iter().map(|loc| {
            let i = self.channels.iter().position(|c| c == loc)?;
            Some(self.sources[i])
        });
        if let Some(sources) = places.collect() {
            self.sources = sources;
            self.channels.clone_from(&before.channels);
        }
    }

    /// Number of programme channels.
    #[must_use]
    pub fn len(&self) -> usize {
        self.channels.len()
    }

    /// Whether no substream has been merged yet.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.channels.is_empty()
    }

    /// Programme channel indices in WAVE interchange order.
    #[must_use]
    pub fn interchange_order(&self) -> Vec<usize> {
        let mut idx: Vec<usize> = (0..self.channels.len()).collect();
        idx.sort_by_key(|&i| self.channels[i].interchange_rank());
        idx
    }

    /// The channel names in programme order.
    #[must_use]
    pub fn names(&self) -> Vec<&'static str> {
        self.channels.iter().map(|c| c.name()).collect()
    }
}

/// The substream one part of a programme came from: `(strmtyp, substreamid)`.
pub type SubstreamKey = (u8, u8);

/// One decoded substream of a frame group.
#[derive(Debug)]
pub struct Part {
    pub key: SubstreamKey,
    /// The channels this substream carries, in its own coded order.
    pub locations: Vec<ChannelLoc>,
    /// The channel map named the full-bandwidth channels of a substream that
    /// also carries an LFE, so the LFE was appended (see [`DependentLocations`]).
    pub lfe_implied: bool,
    pub decoded: Decoded,
}

/// One frame group: an independent substream and the dependent substreams that
/// immediately followed it, merged into one programme frame.
#[derive(Debug)]
pub struct ProgramFrame {
    /// Group index, counted from 0.
    pub index: u64,
    /// Byte offset of the independent syncframe, when supplied by the caller.
    pub offset: u64,
    /// Silent samples per channel reserved before this group's audio when
    /// damaged initial syncframes exceeded the layout lookahead.
    pub leading_silence: u64,
    /// Damaged independent syncframes represented by that silence.
    pub leading_crc_frames: u64,
    /// The programme's channels and where each is taken from. A group that
    /// carries the channels of the one before it in another order has them in
    /// the order of that one.
    pub layout: ProgramLayout,
    /// The substreams of this group in bitstream order; `parts[0]` is the
    /// independent one.
    pub parts: Vec<Part>,
    /// The group followed a CRC failure whose substream could not be resolved.
    pub unresolved_crc: bool,
    /// Dependent syncframes of the group that would not decode, and those
    /// whose checksum fails and which no substream of the programme is known
    /// to have sent. They are not among `parts`.
    pub undecoded_dependents: u32,
    /// Whether the checksum holds of the last dependent syncframe of the
    /// group, where that one would not decode: the frame that carries the
    /// metadata (TS 103 420 clause 8.2), which [`Self::metadata_part`] then
    /// is not.
    pub undecoded_carrier_crc: Option<bool>,
    /// Substreams whose last frame is in this group, as far as the stream was
    /// read when they were counted in [`ProgramStats::stalled_substreams`]:
    /// every frame they were given came out, and the newest group had none of
    /// theirs. Whether they left with their programme or were lost out of it
    /// is for the caller to tell, by what the group after this one is.
    pub departed_substreams: u32,
    /// Samples per channel of silence left out before this group, which was
    /// more than the allowance holds ([`SilenceAllowance`]), and the frame
    /// groups that were left out whole. `index` does not count those.
    pub silence_left_out: u64,
    pub groups_left_out: u64,
    /// [`Self::departed_substreams`] of the group right before this one, where
    /// that one was left out.
    pub departed_left_out: u32,
    /// What is said of the first of [`Self::departed_substreams`], and of the
    /// first of [`Self::departed_left_out`]: a fault where the caller tells
    /// that they were lost.
    pub departure: Option<String>,
    pub departure_left_out: Option<String>,
    /// This group carried a different set of channels from the programme's.
    /// Under [`LayoutPolicy::Fixed`] the programme's are the first group's,
    /// and the ones this group did not carry are silent; under
    /// [`LayoutPolicy::Follow`] they are the group before's, and `layout` is
    /// this group's own.
    pub layout_changed: bool,
    /// Set only when a group under [`LayoutPolicy::Fixed`] changed the
    /// layout: the programme's channels materialised, with silence where this
    /// group had nothing.
    filled: Vec<Vec<f32>>,
    /// See [`Self::tail`].
    tail: Option<Box<Self>>,
}

impl ProgramFrame {
    /// Puts the silence of `groups` missing frame groups before this one, and
    /// parts what this group shares with the one before the place, where
    /// each side then is what it is without the other. The decoder has to
    /// keep the parts ([`ProgramDecoder::keeping_seams`]), and neither group
    /// may have changed the channels ([`Self::layout_changed`]).
    pub fn put_silence_before(&mut self, groups: u64) {
        self.leading_silence += groups * self.samples() as u64;
        let mut parts = Vec::with_capacity(self.parts.len());
        for part in &mut self.parts {
            let samples = part.decoded.header.samples();
            let mut decoded = Decoded {
                pcm: Vec::new(),
                skip_fields: Vec::new(),
                seams: Vec::new(),
                ..part.decoded.clone()
            };
            let seams = std::mem::take(&mut part.decoded.seams);
            for (pcm, seam) in part.decoded.pcm.iter_mut().zip(&seams) {
                pcm[..seam.own.len()].copy_from_slice(&seam.own);
                let mut tail = seam.before.to_vec();
                tail.resize(samples, 0.0);
                decoded.pcm.push(tail);
            }
            parts.push(Part {
                key: part.key,
                locations: part.locations.clone(),
                lfe_implied: part.lfe_implied,
                decoded,
            });
        }
        self.tail = Some(Box::new(Self {
            index: self.index,
            offset: self.offset,
            leading_silence: 0,
            leading_crc_frames: 0,
            layout: self.layout.clone(),
            parts,
            unresolved_crc: false,
            undecoded_dependents: 0,
            undecoded_carrier_crc: None,
            departed_substreams: 0,
            silence_left_out: 0,
            groups_left_out: 0,
            departed_left_out: 0,
            departure: None,
            departure_left_out: None,
            layout_changed: false,
            filled: Vec::new(),
            tail: None,
        }));
    }

    /// The first group of the silence [`Self::put_silence_before`] put before
    /// this one: what the group before the place still had to give, and
    /// silence after it. [`Self::leading_silence`] counts its samples.
    #[must_use]
    pub fn tail(&self) -> Option<&Self> {
        self.tail.as_deref()
    }

    /// The independent substream of the group.
    #[must_use]
    pub fn core(&self) -> &Decoded {
        &self.parts[0].decoded
    }

    /// Samples of programme channel `i`.
    ///
    /// Nothing is copied in the usual case: the merge is a permutation, so a
    /// programme channel is a borrow of one substream's decoded channel.
    #[must_use]
    pub fn channel(&self, i: usize) -> &[f32] {
        if !self.filled.is_empty() {
            return &self.filled[i];
        }
        let (part, coded) = self.layout.sources[i];
        &self.parts[part].decoded.pcm[coded]
    }

    /// Number of programme channels.
    #[must_use]
    pub fn channels(&self) -> usize {
        self.layout.len()
    }

    /// Samples per channel.
    #[must_use]
    pub fn samples(&self) -> usize {
        self.parts[0].decoded.header.samples()
    }

    /// The substream carrying the EMDF metadata (TS 103 420 clause 8.2): the
    /// last dependent substream when the programme has one, else the
    /// independent substream.
    #[must_use]
    pub fn metadata_part(&self) -> &Part {
        self.parts
            .iter()
            .rev()
            .find(|p| p.key.0 == StreamType::Dependent as u8)
            .unwrap_or(&self.parts[0])
    }

    /// Skip fields of a known metadata carrier.
    #[must_use]
    pub fn metadata_skip_fields(&self) -> &[Vec<u8>] {
        if self.unresolved_crc {
            &[]
        } else {
            &self.metadata_part().decoded.skip_fields
        }
    }
}

/// What a pass over the substreams of a programme found, beyond what the caller
/// can see for itself in each [`Part`].
#[derive(Debug, Default, Clone)]
pub struct ProgramStats {
    /// Frame groups emitted.
    pub groups: u64,
    /// Frames of a programme other than the selected one. Legal, and skipped
    /// (clause E.2.8.3).
    pub other_program_frames: u64,
    /// Dependent frames with no independent substream before them.
    pub orphan_dependents: u64,
    /// Groups whose channel set differed from the programme's, under
    /// [`LayoutPolicy::Fixed`].
    pub layout_changes: u64,
    /// Groups whose channel set differed from the group before's, under
    /// [`LayoutPolicy::Follow`]. The stream says so, and each group comes out
    /// with its own channels, so it is not a fault.
    pub layout_follows: u64,
    /// Dependent frames dropped because their block count or sample rate did
    /// not match the independent substream (clause E.1.3.1.2).
    pub misaligned: u64,
    /// Channels dropped because the programme was already at sixteen.
    pub over_capacity: u64,
    /// Dependent frames whose channel map could not be read.
    pub location_errors: u64,
    /// Frames whose channel map left the LFE implied.
    pub lfe_implied: u64,
    /// Dependent frames whose channels did not reach the programme, for any
    /// reason above.
    pub dependent_dropped: u64,
    /// Frames of a substream that already had a frame in their group. Clause
    /// E.1.3.1.2 gives each substream one frame per group; only the first
    /// reaches the decoder.
    pub duplicate_substream_frames: u64,
    /// Times a substream held back the oldest waiting group while
    /// [`MAX_PENDING_GROUPS`] groups waited, and was flushed and reset so
    /// delivery could go on. A healthy substream releases its frame long
    /// before that; this one had stopped supplying frames.
    pub stalled_substreams: u64,
    /// Substream frames a group was delivered without because they never came
    /// out of their decoder, not even flushed. A dependent one is counted in
    /// `dependent_dropped` as well; a group left without its independent
    /// frame is not delivered at all.
    pub missing_substream_frames: u64,
    /// The most groups ever closed and waiting for their frames at once. With
    /// [`ProgramDecoder::pop`] drained after every [`ProgramDecoder::push`],
    /// never more than [`MAX_PENDING_GROUPS`].
    pub max_pending_groups: usize,
    /// Decode errors per substream.
    pub decode_errors: BTreeMap<SubstreamKey, u64>,
    /// Dependent frames counted in `decode_errors` whose checksum fails as
    /// well, which are left out of their group, and the frames whose checksum
    /// fails of the groups left out ([`Self::silence_left_out`]): no [`Part`]
    /// says them.
    pub undecoded_crc_failures: BTreeMap<SubstreamKey, u64>,
    /// Samples per channel of silence for damaged frames that no group
    /// carries, because it was more than the allowance holds
    /// ([`SilenceAllowance`]).
    pub silence_left_out: u64,
    /// What went wrong first, a group counted in [`Self::layout_changes`]
    /// among it.
    pub first_error: Option<String>,
    /// [`Self::first_error`] with what a programme that changes does left
    /// aside: the groups of [`Self::layout_changes`], and the substreams of
    /// [`ProgramFrame::departed_substreams`]. An output that has all of the
    /// sound has no fault there.
    pub first_error_beside_changes: Option<String>,
}

impl ProgramStats {
    /// Whether every substream of the programme reached the output intact.
    #[must_use]
    pub fn is_clean(&self) -> bool {
        self.orphan_dependents == 0
            && self.layout_changes == 0
            && self.misaligned == 0
            && self.over_capacity == 0
            && self.location_errors == 0
            && self.dependent_dropped == 0
            && self.duplicate_substream_frames == 0
            && self.stalled_substreams == 0
            && self.missing_substream_frames == 0
            && self.silence_left_out == 0
            && self.decode_errors.values().all(|&n| n == 0)
    }

    fn note(&mut self, message: String) {
        if self.first_error_beside_changes.is_none() {
            self.first_error.get_or_insert_with(|| message.clone());
            self.first_error_beside_changes = Some(message);
        }
    }

    /// Counts a group of other channels than those of the programme.
    fn note_layout_change(&mut self, message: impl FnOnce() -> String) {
        self.layout_changes += 1;
        self.first_error.get_or_insert_with(message);
    }
}

/// Takes what `departures` says of the group `index`, and lets go of what it
/// says of the groups before it.
fn departure_of(departures: &mut BTreeMap<u64, String>, index: u64) -> Option<String> {
    let mut later = departures.split_off(&index);
    let own = later.remove(&index);
    *departures = later;
    own
}

/// What is said of group `index`, whose channels are `now`, in a programme of
/// the channels `programme`.
#[must_use]
pub fn layout_change_message(index: u64, programme: &[ChannelLoc], now: &[ChannelLoc]) -> String {
    let names = |of: &[ChannelLoc]| of.iter().map(|c| c.name()).collect::<Vec<_>>();
    format!(
        "group {index}: the programme changed from {:?} to {:?}",
        names(programme),
        names(now)
    )
}

/// Counts one rendered frame of which the decorrelation says `status`.
fn tally(done: &mut Vec<(DecorrelationStatus, u64)>, status: DecorrelationStatus) {
    match done.iter_mut().find(|(s, _)| *s == status) {
        Some((_, n)) => *n += 1,
        None => done.push((status, 1)),
    }
}

/// The most frames a healthy substream's decoder holds back at once: one for
/// enhanced coupling, whose last block needs the first block of the next frame
/// (clause E.3.5.5.1), and the frames spanning the `tpnp::REACH_BACK` samples
/// of transient pre-noise look-ahead (clause E.3.7), which at the shortest
/// frame, one block, are four.
const MAX_HELD_FRAMES: usize =
    1 + (crate::tpnp::REACH_BACK as usize).div_ceil(crate::header::BLOCK_SAMPLES);

/// How many closed groups may wait for their frames before the substreams
/// holding back the oldest are flushed.
///
/// A group closes when the next independent frame arrives. By then every
/// substream of a healthy programme has released all but the few frames its
/// look-ahead holds, so fewer groups than this are ever waiting. This many
/// means a substream has stopped supplying frames: a decoder releases a frame
/// only once it has seen the frames after it, so the last one stays inside,
/// and every later group would wait behind its group until the end of the
/// stream with its decoded audio held in memory.
pub const MAX_PENDING_GROUPS: usize = MAX_HELD_FRAMES + 1;

/// One substream's decoder and the group each frame in flight belongs to.
#[derive(Debug)]
struct Sub {
    key: SubstreamKey,
    dec: Decoder,
    /// Groups fed but not yet released, oldest first.
    inflight: VecDeque<u64>,
    /// Released frames with the group they belong to.
    ready: VecDeque<(u64, Decoded)>,
    crc_concealed: bool,
}

/// A group being assembled or waiting for its substreams.
#[derive(Debug)]
struct GroupSlot {
    index: u64,
    offset: u64,
    unresolved_crc: bool,
    /// See [`ProgramFrame::undecoded_dependents`] and
    /// [`ProgramFrame::undecoded_carrier_crc`].
    undecoded_dependents: u32,
    undecoded_carrier_crc: Option<bool>,
    /// See [`ProgramFrame::departed_substreams`].
    departed_substreams: u32,
    leading_silence: u64,
    leading_crc_frames: u64,
    /// The bytes of the independent frame, and those of the frames
    /// `leading_silence` stands for.
    core_bytes: u64,
    leading_bytes: u64,
    /// Substream slots fed this group, in bitstream order.
    members: Vec<usize>,
    /// The slot of the independent substream, once it has been fed.
    core: Option<usize>,
}

/// The substreams of a group merged, before they become the programme's.
struct Merged {
    parts: Vec<Part>,
    /// The group's own channels.
    layout: ProgramLayout,
}

/// How much silence a [`ProgramDecoder`] may still deliver for damaged frames
/// ([`ProgramDecoder::with_silence_allowance`]).
///
/// A syncframe of a few bytes can stand for 1 536 samples, so without a limit
/// a small damaged stream becomes hours of silence. The allowance is
/// 4.002 seconds once and [`Self::SAMPLES_PER_BYTE`] samples for each byte of
/// the independent frames concealed. A frame group without any decoded audio
/// takes its samples from it, and one that does not fit is left out. The first
/// group of the programme is delivered also where it does not fit: the output
/// begins with it, and has its rate.
#[derive(Debug, Clone, Copy)]
pub struct SilenceAllowance {
    core_only: bool,
    /// The programme has had its first group.
    begun: bool,
    /// What is left of the 4.002 seconds. A duration, because a decoder of
    /// another sampling rate can go on with it.
    reserve: u64,
    /// Samples the concealed bytes gave and nothing has used.
    credit: u64,
}

impl SilenceAllowance {
    /// What a byte gives. A frame of 1 536 samples and 96 bytes, 24 kbit/s at
    /// 48 kHz, pays for itself.
    pub const SAMPLES_PER_BYTE: u64 = 16;
    /// Units of `reserve` in a second: a whole number of them is one sample
    /// at every rate of the format.
    const SECOND: u64 = 14_112_000;

    /// The allowance of one programme. `core_only` says that the caller uses
    /// the independent substream of a group and nothing else
    /// ([`ProgramFrame::core`]), so that audio of a dependent substream
    /// keeps no group.
    #[must_use]
    pub fn new(core_only: bool) -> Self {
        Self {
            core_only,
            begun: false,
            reserve: Self::SECOND / 1000 * (PREFIX_MICROS * 2 / 1000),
            credit: 0,
        }
    }

    /// Whether silence has taken from the 4.002 seconds.
    fn is_touched(&self) -> bool {
        self.reserve < Self::new(self.core_only).reserve
    }

    fn sample(rate: u32) -> u64 {
        Self::SECOND.div_ceil(u64::from(rate.max(1)))
    }

    fn fits(&self, rate: u32) -> u64 {
        self.credit + self.reserve / Self::sample(rate)
    }

    /// Adds what `bytes` damaged bytes give.
    fn earn(&mut self, bytes: u64) {
        self.credit += bytes * Self::SAMPLES_PER_BYTE;
    }

    /// Takes as many of `samples` as fit, and says how many.
    fn spend(&mut self, samples: u64, rate: u32) -> u64 {
        let samples = samples.min(self.fits(rate));
        let credit = samples.min(self.credit);
        self.credit -= credit;
        self.reserve -= (samples - credit) * Self::sample(rate);
        samples
    }
}

/// What the groups left out since the last one delivered leave to the next.
#[derive(Debug, Default)]
struct LeftOut {
    groups: u64,
    samples: u64,
    /// The silence before the groups left out, which has been taken from the
    /// allowance: it is delivered before the next group.
    leading: u64,
    crc_frames: u64,
    /// Of the last of them.
    departed: u32,
    departure: Option<String>,
}

/// An independent frame that waits for the frame after it, which says
/// whether its group has a dependent substream.
#[derive(Debug)]
struct Held {
    bytes: Vec<u8>,
    header: FrameHeader,
    crc: Option<bool>,
    syntax: crate::header::Syntax,
    chanmap: Option<u16>,
    offset: u64,
    lost: bool,
}

impl Held {
    fn new(input: &FrameInput<'_>) -> Self {
        Self {
            bytes: input.bytes.to_vec(),
            header: input.header.clone(),
            crc: input.crc.get().copied(),
            syntax: input.syntax,
            chanmap: input.chanmap,
            offset: input.offset,
            lost: input.lost,
        }
    }

    fn input(&self) -> FrameInput<'_> {
        FrameInput {
            bytes: &self.bytes,
            header: &self.header,
            crc: self.crc.map_or_else(OnceCell::new, OnceCell::from),
            syntax: self.syntax,
            chanmap: self.chanmap,
            offset: self.offset,
            lost: self.lost,
        }
    }
}

#[derive(Debug, Clone)]
struct TrustedHeader {
    header: FrameHeader,
    chanmap: Option<u16>,
    programme: Option<u8>,
}

impl TrustedHeader {
    fn for_input(&self, input: &FrameInput<'_>) -> Self {
        let mut trusted = self.clone();
        trusted.header.frame_bytes = input.header.frame_bytes;
        trusted
    }

    fn bind<'a>(&'a self, input: &'a FrameInput<'_>) -> FrameInput<'a> {
        let mut effective = input.with_header(&self.header);
        effective.chanmap = self.chanmap;
        effective
    }
}

fn same_format(a: &FrameHeader, b: &FrameHeader) -> bool {
    (a.fscod, a.fscod2, a.blocks, a.acmod, a.lfeon)
        == (b.fscod, b.fscod2, b.blocks, b.acmod, b.lfeon)
}

// Read only the dependent header through chanmap. The value may corroborate
// an existing binding but never contributes a new channel map. A lost
// header has nothing to read; what came with the frame is of its place.
fn raw_chanmap(input: &FrameInput<'_>) -> Result<Option<u16>> {
    if input.lost {
        return Ok(input.chanmap);
    }
    if input.header.stream_type != StreamType::Dependent {
        return Ok(None);
    }
    let mut r = BitReader::new(input.bytes);
    r.skip(45)?;
    for _ in 0..1 + usize::from(input.header.acmod == 0) {
        r.skip(5)?;
        if r.read_bool()? {
            r.skip(8)?;
        }
    }
    Ok(if r.read_bool()? {
        Some(r.read(16)? as u16)
    } else {
        None
    })
}

/// Header positions within the access unit, across all programmes. The
/// independent substream IDs ascend within a unit and start over in the next.
#[derive(Debug, Default)]
struct AccessUnit {
    previous: Vec<TrustedHeader>,
    current: Vec<TrustedHeader>,
    independent: Option<u8>,
    /// The unit cannot be a template: a failed checksum or a malformed set of
    /// substreams.
    damaged: bool,
    /// A frame of the unit failed its checksum.
    crc_failed: bool,
}

impl AccessUnit {
    fn finish(&mut self) {
        if !self.damaged && self.independent.is_some() && !self.current.is_empty() {
            // A unit can arrive without its final dependent. Remember that
            // slot for an exact match if the next dependent is damaged.
            if self.current.len() < self.previous.len()
                && self.current.iter().zip(&self.previous).all(|(a, b)| {
                    (a.programme, a.header.stream_type, a.header.substream_id)
                        == (b.programme, b.header.stream_type, b.header.substream_id)
                })
            {
                self.previous[..self.current.len()].clone_from_slice(&self.current);
            } else {
                std::mem::swap(&mut self.previous, &mut self.current);
            }
            self.current.clear();
        }
    }

    fn record(&mut self, input: &FrameInput<'_>, damaged: bool) {
        let h = input.header;
        if h.stream_type != StreamType::Dependent {
            if self.independent.is_none_or(|id| h.substream_id <= id) {
                if self.current.first().is_some_and(|first| {
                    first.header.stream_type != StreamType::Dependent
                        && first.header.substream_id <= h.substream_id
                }) {
                    self.finish();
                }
                self.current.clear();
                self.damaged = false;
                self.crc_failed = false;
            }
            self.independent = Some(h.substream_id);
        }
        self.crc_failed |= damaged;
        self.damaged |= damaged
            || h.stream_type == StreamType::Dependent
                && self.current.iter().any(|t| {
                    t.programme == self.independent
                        && (t.header.stream_type, t.header.substream_id)
                            == (h.stream_type, h.substream_id)
                });
        // At most eight programmes, each with an independent substream and
        // eight possible dependent IDs. Oversized units cannot be templates.
        if self.current.len() >= 72 {
            self.damaged = true;
            return;
        }
        let chanmap = if !damaged && h.stream_type == StreamType::Dependent {
            match Bsi::parse(input.bytes, h) {
                Ok(bsi) if dependent_locations(h, &bsi).is_ok() => bsi.chanmap,
                _ => {
                    self.damaged = true;
                    None
                }
            }
        } else {
            input.chanmap
        };
        self.current.push(TrustedHeader {
            header: h.clone(),
            chanmap,
            programme: self.independent,
        });
    }

    /// A damaged core with the first unit's identity can mark its end.
    fn finish_first(&mut self, next: &FrameHeader) {
        if self.previous.is_empty()
            && next.stream_type != StreamType::Dependent
            && self.current.first().is_some_and(|t| {
                t.header.stream_type != StreamType::Dependent
                    && next.substream_id == t.header.substream_id
            })
        {
            self.finish();
        }
    }

    fn for_damaged(&self, input: &FrameInput<'_>) -> Option<&TrustedHeader> {
        let first = self.previous.first()?;
        let fallback = self.previous.get(self.current.len()).unwrap_or_else(|| {
            if self.damaged {
                first
            } else {
                self.current.first().unwrap_or(first)
            }
        });
        let raw = input.header;
        let dependent = raw.stream_type == StreamType::Dependent;
        let same_slot = |t: &&TrustedHeader| {
            let h = &t.header;
            (h.stream_type, h.substream_id) == (raw.stream_type, raw.substream_id)
                && (!dependent || t.programme == self.independent)
        };
        let mut known = self
            .current
            .iter()
            .rev()
            .chain(&self.previous)
            .filter(same_slot);
        let exact = known.clone().find(|t| {
            t.header.syntax == raw.syntax
                && same_format(&t.header, raw)
                && raw_chanmap(input).is_ok_and(|map| map == t.chanmap)
        });
        if let Some(t) = exact {
            // A repeated dependent without a new core cannot begin a group.
            let duplicate = dependent && self.current.iter().any(|c| same_slot(&c));
            return (!duplicate).then_some(t);
        }
        let expected_dependent = fallback.header.stream_type == StreamType::Dependent;
        if dependent != expected_dependent && !same_format(raw, &fallback.header) {
            // A missing member or a real layout change may have shifted the
            // position. Use a known core by identity, or leave the dependent
            // unattached when its layout is unknown.
            return if dependent {
                known.next()
            } else {
                known.next().or(Some(fallback))
            };
        }
        Some(fallback)
    }
}

/// Await a complete trustworthy access unit before decoding a damaged prefix.
/// The byte limit also bounds malformed streams that never present a core.
#[derive(Debug, Default)]
struct Prefix {
    frames: Vec<Held>,
    unit: AccessUnit,
    bytes: usize,
    micros: [u64; 2],
    damaged_core_ids: u8,
    repeated_core_ids: u8,
}

const PREFIX_MICROS: u64 = 2_001_000;
const PREFIX_BYTES: usize = 16 * 1024 * 1024;
const PREFIX_FRAMES: usize = 72 * 384;

impl Prefix {
    fn push(&mut self, input: &FrameInput<'_>, damaged: bool) -> bool {
        let h = input.header;
        if damaged && h.stream_type != StreamType::Dependent {
            let bit = 1 << (h.substream_id & 7);
            self.repeated_core_ids |= self.damaged_core_ids & bit;
            self.damaged_core_ids |= bit;
        }
        if h.stream_type != StreamType::Dependent
            && self.unit.current.first().is_none_or(|first| {
                first.header.stream_type == StreamType::Dependent
                    || h.substream_id <= first.header.substream_id
            })
        {
            self.micros[usize::from(damaged)] +=
                h.samples() as u64 * 1_000_000 / u64::from(h.sample_rate.max(1));
        }
        self.bytes += input.bytes.len();
        self.frames.push(Held::new(input));
        // A damaged raw identity cannot certify that the candidate ended.
        self.unit.damaged |= damaged;
        self.unit.record(input, damaged);
        !self.unit.previous.is_empty()
            || self.bytes >= PREFIX_BYTES
            || self.frames.len() >= PREFIX_FRAMES
    }

    fn expired(&self) -> bool {
        self.micros.into_iter().max().unwrap_or_default() >= PREFIX_MICROS
    }
}

/// What a [`ProgramDecoder`] does when a group carries a different set of
/// channels from the group before it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum LayoutPolicy {
    /// The programme keeps the channels of its first group. A group that
    /// carries another set is reported in [`ProgramFrame::layout_changed`] and
    /// counted in [`ProgramStats::layout_changes`]; the programme's channels
    /// it does not carry are silent, and the channels it carries that the
    /// programme does not have are left out. For a writer that fixes its
    /// channel count when it writes its header.
    #[default]
    Fixed,
    /// Each group comes out with its own channels: [`ProgramFrame::layout`]
    /// is the group's, [`ProgramFrame::layout_changed`] is set on the group
    /// whose channels differ from the group before it, nothing is filled with
    /// silence and no channel is left out. A change of channels is what the
    /// stream says (clause E.2.8), not a fault, so it is not counted in
    /// [`ProgramStats::layout_changes`].
    Follow,
}

/// Which programme a [`ProgramDecoder`] decodes, and how it follows the
/// programme's channels.
///
/// The default, `programme: None` and [`LayoutPolicy::Fixed`], is what
/// [`ProgramDecoder::new`] does.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ProgramConfig {
    /// The programme to decode, named by the substream id of its independent
    /// substream (clause E.2.8.3).
    ///
    /// `None` decodes programme 0, the default programme, and never reports
    /// it missing: a stream that does not carry it gives no groups and counts
    /// its frames in [`ProgramStats::other_program_frames`]. `Some(n)` is an
    /// explicit choice, `Some(0)` included: when no frame of programme `n`
    /// came, [`ProgramDecoder::finish`] returns
    /// [`Eac3Error::ProgrammeNotFound`].
    /// A substream id is three bits, so a value above 7 names no programme
    /// a stream can carry: it never matches, and `finish` reports it not
    /// found.
    pub programme: Option<u8>,
    /// What happens when the programme's channels change in mid-stream.
    pub layout: LayoutPolicy,
    /// The experimental decorrelation of the coupled channels
    /// (`crate::decorr`); [`Decorrelation::Off`], the default, leaves the
    /// decode as the standard has it. A decode with it is not claimed to
    /// equal Dolby's.
    ///
    /// A decoder cannot tell what programme its substream is part of, and
    /// the decorrelation runs only where the mapping was measured: an
    /// independent substream that is the whole programme
    /// ([`ProgrammeScope::CoreOnly`]) and a 7.1 programme
    /// ([`ProgrammeScope::SevenOne`]). With the mode on, each independent
    /// frame of the programme waits until the next frame of the stream, or
    /// its end, shows whether a dependent substream follows it in its group
    /// ([`ProgramDecoder::settle`]), and its decoder is told the scope that
    /// shows: [`ProgrammeScope::SevenOne`] where that dependent frame makes
    /// the programme 7.1 ([`crate::decorr::is_seven_one`]), and then the
    /// dependent substream's decoder too, and
    /// [`ProgrammeScope::WithDependents`] where any other follows. Only that
    /// one frame is looked at. A change of scope brings the decorrelation
    /// back to its start. Every group and count is what it is with the mode
    /// off, one push later, and so is every sample the decorrelation leaves
    /// alone. With the mode off nothing waits.
    pub decorrelation: Decorrelation,
    /// What the coefficients without bits of a coupling channel coded with
    /// the hybrid transform give, in every substream of the programme
    /// ([`Decoder::set_aht_coupling_fill`]): [`AhtCouplingFill::Dolby`], the
    /// default, gives them the dither Dolby's decoder was measured to draw,
    /// [`AhtCouplingFill::None`] leaves them at zero as the standard has them.
    pub aht_coupling_fill: AhtCouplingFill,
}

/// Decodes one programme of an Enhanced AC-3 stream: an independent substream
/// and the dependent substreams that immediately follow it (clause E.2.8.2).
///
/// Frames go in in bitstream order and merged groups come out. Each substream
/// keeps its own [`Decoder`], because a decoder holds per-substream state --
/// the transform delay buffers, the noise generator, the enhanced-coupling
/// synthesiser, a held frame, the transient pre-noise look-ahead -- none of
/// which may be shared.
///
/// That last point is why a released frame carries its group index rather than
/// being paired by arrival: enhanced coupling makes a decoder hold a frame
/// back, and transient pre-noise processing holds samples back, so a substream
/// using either releases a group later than one that does not. Pairing whatever
/// came out of one decoder with whatever came out of another would misalign the
/// programme the moment an encoder switched a tool on in the core and not in
/// the dependent substream.
#[derive(Debug)]
pub struct ProgramDecoder {
    opts: Options,
    config: ProgramConfig,
    on_crc_error: OnCrcError,
    crc_concealed: u64,
    first_crc_concealed: Option<u64>,
    headers_lost: u64,
    unit: AccessUnit,
    prefix: Option<Prefix>,
    subs: Vec<Sub>,
    slots: BTreeMap<SubstreamKey, usize>,
    open: Option<GroupSlot>,
    pending: VecDeque<GroupSlot>,
    prefix_ready: VecDeque<ProgramFrame>,
    prefix_silence: u64,
    prefix_crc_frames: u64,
    prefix_bytes: u64,
    prefix_exhausted: bool,
    next_group: u64,
    /// Substream id of the programme the frames now arriving belong to.
    program: Option<u8>,
    /// Bit `n` set once an independent frame of programme `n` arrived.
    seen: u8,
    /// Under [`LayoutPolicy::Follow`], the substreams of the group closed
    /// last, to tell which one has left the programme.
    last_members: Vec<usize>,
    /// The groups from which a substream is gone, and the substream: what it
    /// was like is forgotten when such a group comes out, not before.
    gone: VecDeque<(u64, usize)>,
    core_tail: Vec<(ChannelLoc, f32)>,
    layout: Option<ProgramLayout>,
    stats: ProgramStats,
    /// Set by [`Self::finish`]: no frame is coming any more, so a waiting
    /// group is delivered without the frames it still lacks.
    finished: bool,
    /// Whether an independent frame waits for the frame after it before it
    /// is decoded: with the decorrelation on, and nowhere else but in
    /// [`Self::deferring`].
    defer: bool,
    /// The independent frame waiting so.
    held: Option<Held>,
    /// The scope the independent frame of the open group was told, which
    /// its first dependent frame is told too where it is
    /// [`ProgrammeScope::SevenOne`].
    core_scope: ProgrammeScope,
    /// What the decorrelation did, as [`Self::decorrelation`] says it.
    decorrelated: Vec<(DecorrelationStatus, u64)>,
    /// The enhanced coupling model every decoder of the programme is told
    /// ([`Self::with_ecpl_model`]).
    ecpl_model: ecpl::Model,
    /// See [`Self::keeping_seams`].
    seams: bool,
    /// See [`Self::with_silence_allowance`].
    silence: Option<SilenceAllowance>,
    /// The sampling rate of the first group, which is the output's:
    /// a damaged frame may say another.
    rate: Option<u32>,
    /// Samples the run of sound independent frames gave to the first
    /// concealed frames after it, and which they have not used.
    sound_run: u64,
    /// The run is over: the last group had a concealed independent frame.
    sound_run_over: bool,
    left_out: LeftOut,
    /// What is said of the first substream that departed with a group, for the
    /// groups that wait.
    departures: BTreeMap<u64, String>,
    /// Groups left out so far.
    groups_left_out: u64,
}

impl ProgramDecoder {
    /// Decodes programme 0 and keeps the channels of its first group: the
    /// same as [`Self::with_config`] with [`ProgramConfig::default`].
    #[must_use]
    pub fn new(opts: Options) -> Self {
        Self::with_config(opts, ProgramConfig::default())
    }

    /// Decodes the programme `config` names and follows its channels as
    /// `config` says.
    ///
    /// Frames of any other programme are counted in
    /// [`ProgramStats::other_program_frames`] and reach no decoder: they
    /// change neither the chosen programme's samples nor its groups.
    #[must_use]
    pub fn with_config(opts: Options, config: ProgramConfig) -> Self {
        Self {
            opts,
            config,
            on_crc_error: OnCrcError::default(),
            crc_concealed: 0,
            first_crc_concealed: None,
            headers_lost: 0,
            unit: AccessUnit::default(),
            prefix: None,
            subs: Vec::new(),
            slots: BTreeMap::new(),
            open: None,
            pending: VecDeque::new(),
            prefix_ready: VecDeque::new(),
            prefix_silence: 0,
            prefix_crc_frames: 0,
            prefix_bytes: 0,
            prefix_exhausted: false,
            next_group: 0,
            program: None,
            seen: 0,
            last_members: Vec::new(),
            gone: VecDeque::new(),
            core_tail: Vec::new(),
            layout: None,
            stats: ProgramStats::default(),
            finished: false,
            defer: config.decorrelation != Decorrelation::Off,
            held: None,
            core_scope: ProgrammeScope::Unknown,
            decorrelated: Vec::new(),
            ecpl_model: ecpl::Model::Off,
            seams: false,
            silence: None,
            rate: None,
            sound_run: 0,
            sound_run_over: false,
            left_out: LeftOut::default(),
            departures: BTreeMap::new(),
            groups_left_out: 0,
        }
    }

    /// Limits the silence delivered for damaged frames to `allowance`;
    /// `None`, the default, delivers all of it.
    ///
    /// Left out is only a group that has no decoded audio in the channels
    /// delivered, and never the first of the programme. A concealed frame can
    /// have the end of the audio before it in it. Where a sample of the group
    /// is not zero it is delivered even with the allowance used up, as long
    /// as the sound independent frames before it had
    /// [`SilenceAllowance::SAMPLES_PER_BYTE`] for it and there is no silence,
    /// delivered or left out, between the two. That is asked of the
    /// samples, so a decoder that makes none ([`Options::samples`]) makes
    /// them from the first damage on that takes from the 4.002 seconds.
    /// The groups after one left out are what they are without the limit, and
    /// [`ProgramFrame::silence_left_out`] and
    /// [`ProgramStats::silence_left_out`] say how much is missing.
    #[must_use]
    pub fn with_silence_allowance(mut self, allowance: Option<SilenceAllowance>) -> Self {
        self.silence = allowance;
        // the groups before another rate may have used it up
        self.opts.samples |= allowance.is_some_and(|allowance| allowance.is_touched());
        self
    }

    /// What is left of the allowance, for the decoder that goes on with the
    /// programme where its sampling rate changes.
    #[must_use]
    pub fn silence_allowance(&self) -> Option<SilenceAllowance> {
        self.silence
    }

    /// This decoder, if `on`, so that silence can be put before the groups it
    /// hands out ([`ProgramFrame::put_silence_before`]). Given before the
    /// first frame.
    #[must_use]
    pub fn keeping_seams(mut self, on: bool) -> Self {
        self.seams = on;
        self
    }

    /// This decoder, with `model` laid over the amplitude-only reading of
    /// enhanced coupling in every substream of the programme
    /// ([`Decoder::set_ecpl_model`]). [`ecpl::Model::Off`], the default, is
    /// the decode without the call. Given before the first frame; a decoder
    /// made already keeps the model it was told.
    #[must_use]
    pub fn with_ecpl_model(mut self, model: ecpl::Model) -> Self {
        self.ecpl_model = model;
        self
    }

    /// Sets the CRC policy of every substream for frames fed from now on.
    #[must_use]
    pub fn with_crc_policy(mut self, policy: OnCrcError) -> Self {
        self.on_crc_error = policy;
        for sub in &mut self.subs {
            sub.dec.set_on_crc_error(policy);
        }
        self
    }

    /// The model [`Self::with_ecpl_model`] gave; [`ecpl::Model::Off`] when
    /// none was.
    #[must_use]
    pub fn ecpl_model(&self) -> ecpl::Model {
        self.ecpl_model
    }

    /// This decoder, made to hold each independent frame until the next
    /// frame as [`ProgramConfig::decorrelation`] does, whatever the mode.
    /// For the tests and the fuzz target that hold the path that waits, with
    /// the mode off, to the path that does not.
    #[doc(hidden)]
    #[must_use]
    pub fn deferring(mut self) -> Self {
        self.defer = true;
        self
    }

    /// A decoder for a substream of the programme, told the decorrelation
    /// mode where it is on. Its scope is told frame by frame.
    fn new_decoder(&self) -> Decoder {
        let mut dec = Decoder::new(self.opts);
        if self.ecpl_model != ecpl::Model::Off {
            dec.set_ecpl_model(self.ecpl_model);
        }
        if self.config.decorrelation != Decorrelation::Off {
            dec.set_decorrelation(self.config.decorrelation, ProgrammeScope::Unknown);
        }
        dec.set_aht_coupling_fill(self.config.aht_coupling_fill);
        dec.set_on_crc_error(self.on_crc_error);
        if self.seams {
            dec.keep_seams();
        }
        dec
    }

    /// The programme and layout policy this decoder was made with.
    #[must_use]
    pub fn config(&self) -> ProgramConfig {
        self.config
    }

    /// What the pass has found so far.
    #[must_use]
    pub fn stats(&self) -> &ProgramStats {
        &self.stats
    }

    /// Whether an independent frame past this byte offset still awaits
    /// delivery. A single-pass caller can use this to keep skipped byte
    /// ranges on either side of a waiting group separate.
    #[doc(hidden)]
    #[must_use]
    pub fn buffered_group_after(&self, offset: u64) -> bool {
        self.open
            .as_ref()
            .is_some_and(|group| group.offset > offset)
            || self
                .pending
                .back()
                .is_some_and(|group| group.offset > offset)
            || self
                .held
                .as_ref()
                .is_some_and(|frame| frame.offset > offset)
            || self.prefix.as_ref().is_some_and(|prefix| {
                prefix
                    .frames
                    .iter()
                    .rev()
                    .take_while(|frame| frame.offset > offset)
                    .any(|frame| frame.header.stream_type != StreamType::Dependent)
            })
    }

    /// The count and first byte offset of CRC concealments of this programme.
    /// A default decode also counts CRC failures whose identity is unresolved.
    #[must_use]
    pub fn crc_concealment(&self) -> (u64, Option<u64>) {
        (self.crc_concealed, self.first_crc_concealed)
    }

    /// The syncframes of this programme concealed because their own header
    /// does not read ([`FrameInput::lost`]), which [`Self::crc_concealment`]
    /// does not count.
    #[must_use]
    pub fn headers_lost(&self) -> u64 {
        self.headers_lost
    }

    fn note_withheld(&mut self, input: &FrameInput<'_>) {
        if input.lost {
            self.headers_lost += 1;
            return;
        }
        self.crc_concealed += 1;
        self.first_crc_concealed.get_or_insert(input.offset);
    }

    /// With [`ProgramConfig::decorrelation`] on, what the experimental
    /// decorrelation did to the frames of the programme's substreams that
    /// have been rendered, and to how many frames each, in the order each
    /// was first met; empty with it off. It is not a fault, and not one of
    /// the [`ProgramStats`].
    #[must_use]
    pub fn decorrelation(&self) -> &[(DecorrelationStatus, u64)] {
        &self.decorrelated
    }

    /// The programme's channel layout, once a group has been emitted: under
    /// [`LayoutPolicy::Fixed`] the first group's, which every group comes out
    /// in, and under [`LayoutPolicy::Follow`] the last emitted group's.
    #[must_use]
    pub fn layout(&self) -> Option<&ProgramLayout> {
        self.layout.as_ref()
    }

    fn slot_for(&mut self, key: SubstreamKey) -> usize {
        if let Some(&s) = self.slots.get(&key) {
            return s;
        }
        let s = self.subs.len();
        let dec = self.new_decoder();
        self.subs.push(Sub {
            key,
            dec,
            inflight: VecDeque::new(),
            ready: VecDeque::new(),
            crc_concealed: false,
        });
        self.slots.insert(key, s);
        s
    }

    /// Feeds one syncframe, in bitstream order.
    ///
    /// A frame that will not decode is recorded. Of a dependent substream it
    /// is left out of its group and the substream reset, so a broken dependent
    /// substream never costs the programme its core; of the independent
    /// substream a frame of silence stands in for it
    /// ([`Decoder::conceal`]), so the programme keeps its length. A second
    /// frame of a substream in one group is counted and not decoded, and a
    /// substream that stops supplying frames holds no more than
    /// [`MAX_PENDING_GROUPS`] groups back.
    ///
    /// With [`ProgramConfig::decorrelation`] on, an independent frame of the
    /// programme waits for the next push, or [`Self::finish`], before any of
    /// this is done to it ([`Self::settle`]).
    ///
    /// # Errors
    ///
    /// Only from flushing a decoder: after a failed frame, or one holding a
    /// group back.
    pub fn push(&mut self, bytes: &[u8], header: &FrameHeader) -> Result<()> {
        self.push_input(&FrameInput::new(bytes, header))
    }

    /// [`Self::push`] with a checksum shared with [`Self::settle_input`].
    #[doc(hidden)]
    pub fn push_input(&mut self, input: &FrameInput<'_>) -> Result<()> {
        if self.on_crc_error == OnCrcError::Decode {
            self.resolve_prefix(true)?;
            self.unit = AccessUnit::default();
            return self.push_group(input);
        }
        let damaged = self.conceals_crc(input);
        if damaged && self.prefix.is_none() {
            self.unit.finish_first(input.header);
        }
        // Exhaust the duration allowance at a group boundary, so a healthy
        // core cannot be delivered before its dependent layout is known.
        if input.header.stream_type != StreamType::Dependent
            && self.prefix.as_ref().is_some_and(Prefix::expired)
        {
            self.prefix_exhausted = true;
            self.resolve_prefix(false)?;
        }
        if !self.prefix_exhausted
            && (self.prefix.is_some() || (damaged && self.unit.previous.is_empty()))
        {
            let prefix = self.prefix.get_or_insert_with(Prefix::default);
            if prefix.push(input, damaged) {
                self.prefix_exhausted = prefix.unit.previous.is_empty();
                self.resolve_prefix(false)?;
            }
            return Ok(());
        }
        self.push_position(input, damaged)
    }

    fn resolve_prefix(&mut self, at_end: bool) -> Result<()> {
        let Some(mut prefix) = self.prefix.take() else {
            return Ok(());
        };
        if at_end && prefix.unit.previous.is_empty() {
            prefix.unit.finish();
        }
        let trusted_ids = prefix
            .unit
            .previous
            .iter()
            .filter(|t| t.header.stream_type != StreamType::Dependent)
            .fold(0, |ids, t| ids | (1 << (t.header.substream_id & 7)));
        // At startup a template may omit an entirely damaged programme.
        // An independent ID it never confirms cannot identify a slot or
        // supply a layout. Keep all the healthy frames in that case.
        if prefix.repeated_core_ids & !trusted_ids == 0 {
            self.unit.previous = prefix.unit.previous;
        }
        let mut concealed_micros = 0;
        for frame in prefix.frames {
            let input = frame.input();
            let damaged = self.conceals_crc(&input);
            if damaged && let Some(h) = self.header_for(&input) {
                if h.stream_type != StreamType::Dependent
                    && h.substream_id == self.config.programme.unwrap_or(0)
                {
                    concealed_micros += h.samples() as u64 * 1_000_000 / u64::from(h.sample_rate);
                }
                if concealed_micros >= PREFIX_MICROS * 2 {
                    // Known by its raw identity alone, the frame may count
                    // for another programme too: its bytes give nothing.
                    let bytes = self.prefix_bytes;
                    self.unbound_crc(&input)?;
                    self.prefix_bytes = bytes;
                    continue;
                }
            }
            self.push_position(&input, damaged)?;
            while let Some(frame) = self.pop_group() {
                self.prefix_ready.push_back(frame);
            }
        }
        Ok(())
    }

    fn push_position(&mut self, input: &FrameInput<'_>, damaged: bool) -> Result<()> {
        if damaged {
            self.unit.finish_first(input.header);
            let Some(trusted) = self.unit.for_damaged(input) else {
                return self.unbound_crc(input);
            };
            let trusted = trusted.for_input(input);
            let effective = trusted.bind(input);
            self.push_group(&effective)?;
            self.unit.record(&effective, true);
        } else {
            self.push_group(input)?;
            self.unit.record(input, false);
        }
        Ok(())
    }

    fn unbound_crc(&mut self, input: &FrameInput<'_>) -> Result<()> {
        self.settle_group(None)?;
        let raw = input.header;
        let wanted = self.config.programme.unwrap_or(0);
        if raw.stream_type == StreamType::Dependent {
            if self.program == Some(wanted) {
                self.note_withheld(input);
                if let Some(group) = &mut self.open {
                    if self.unit.previous.is_empty() {
                        group.unresolved_crc = true;
                    } else {
                        group.undecoded_dependents += 1;
                        // behind one that is known it may be a frame too many
                        if group.members.len() < 2 {
                            group.undecoded_carrier_crc = Some(false);
                        }
                    }
                }
            } else if self.program.is_none() && self.config.programme.is_none() {
                self.note_withheld(input);
            }
        } else {
            if raw.substream_id == wanted {
                self.note_withheld(input);
                self.prefix_silence += raw.samples() as u64;
                self.prefix_crc_frames += 1;
                self.prefix_bytes += input.frame_len();
            } else if self.config.programme.is_none() {
                self.note_withheld(input);
            }
            self.program = None;
        }
        self.unit.damaged = true;
        self.unit.crc_failed = true;
        Ok(())
    }

    /// The trusted identity of this frame, if its access unit is known.
    #[doc(hidden)]
    #[must_use]
    pub fn header_for<'a>(&'a self, input: &'a FrameInput<'_>) -> Option<&'a FrameHeader> {
        if self.conceals_crc(input) {
            self.unit.for_damaged(input).map(|t| &t.header)
        } else {
            Some(input.header)
        }
    }

    fn push_group(&mut self, input: &FrameInput<'_>) -> Result<()> {
        let settled = self.settle_group(Some(input));
        let header = input.header;
        let dependent = header.stream_type == StreamType::Dependent;
        let pushed = if self.defer
            && !dependent
            && header.substream_id == self.config.programme.unwrap_or(0)
        {
            // An independent frame of the programme waits, untouched, for
            // the frame after it: everything this push would do to it is
            // done when that frame comes.
            self.held = Some(Held::new(input));
            Ok(())
        } else {
            self.take(input, ProgrammeScope::Unknown)
        };
        settled.and(pushed)
    }

    /// Takes the independent frame that waits for the frame after it, if one
    /// does, as [`Self::push`] would have taken it when it came, with the
    /// scope `next`, that frame's bytes and header, shows: a dependent frame
    /// right after it is of its group (clause E.1.3.1.2) and makes the
    /// programme 7.1 or one with other dependents, and any other frame, or
    /// the end of the stream (`None`), says the group has none. [`Self::push`] and
    /// [`Self::finish`] call it; a caller that files what the pass counts by
    /// the frame it was counted at calls it before [`Self::push`], to tell
    /// what the waiting frame counted from what the next one does.
    ///
    /// A frame waits only with [`ProgramConfig::decorrelation`] on. Every
    /// group, sample and count is then what it is with the decorrelation off
    /// but for the samples the decorrelation changes; each comes one push
    /// later.
    ///
    /// # Errors
    ///
    /// As [`Self::push`].
    pub fn settle(&mut self, next: Option<(&[u8], &FrameHeader)>) -> Result<()> {
        self.settle_input(
            next.map(|(bytes, header)| FrameInput::new(bytes, header))
                .as_ref(),
        )
    }

    /// [`Self::settle`] with a checksum shared with [`Self::push_input`].
    #[doc(hidden)]
    pub fn settle_input(&mut self, next: Option<&FrameInput<'_>>) -> Result<()> {
        if self.prefix.is_some() {
            if next.is_some() {
                return Ok(());
            }
            self.resolve_prefix(true)?;
        }
        if let Some(input) = next.filter(|i| self.conceals_crc(i)) {
            let Some(trusted) = self.unit.for_damaged(input) else {
                return Ok(());
            };
            let trusted = trusted.for_input(input);
            let effective = trusted.bind(input);
            return self.settle_group(Some(&effective));
        }
        self.settle_group(next)
    }

    fn settle_group(&mut self, next: Option<&FrameInput<'_>>) -> Result<()> {
        let Some(held) = self.held.take() else {
            return Ok(());
        };
        let scope = match next {
            Some(input) if input.header.stream_type == StreamType::Dependent => {
                let h = input.header;
                let bsi = if self.conceals_crc(input) {
                    Some(Bsi {
                        chanmap: input.chanmap,
                        ..Bsi::default()
                    })
                } else {
                    Bsi::parse(input.bytes, h).ok()
                };
                let seven_one =
                    bsi.is_some_and(|bsi| crate::decorr::is_seven_one(&held.header, h, &bsi));
                if seven_one {
                    ProgrammeScope::SevenOne
                } else {
                    ProgrammeScope::WithDependents
                }
            }
            _ => ProgrammeScope::CoreOnly,
        };
        let input = held.input();
        self.take(&input, scope)
    }

    /// Whether this syncframe's body is withheld from the delivery pass.
    #[doc(hidden)]
    #[must_use]
    pub fn conceals_crc(&self, input: &FrameInput<'_>) -> bool {
        input.crc_concealed(self.on_crc_error)
    }

    /// Whether an independent frame waits for the frame after it
    /// ([`Self::settle`]).
    #[must_use]
    pub fn is_waiting(&self) -> bool {
        self.held.is_some()
    }

    /// What [`Self::push`] does with a frame, the independent frame of the
    /// programme told `scope` where the decorrelation is on.
    fn take(&mut self, input: &FrameInput<'_>, scope: ProgrammeScope) -> Result<()> {
        let header = input.header;
        let key = (header.stream_type as u8, header.substream_id);
        let dependent = header.stream_type == StreamType::Dependent;
        // Dependent substreams immediately follow the independent substream
        // they belong to (clause E.1.3.1.2), so bitstream order is what says
        // which programme a dependent frame is part of.
        if !dependent {
            self.program = Some(header.substream_id);
            // a substream id is three bits; the mask keeps a header built by
            // hand from shifting out of range
            self.seen |= 1 << (header.substream_id & 7);
        }
        if dependent && self.program.is_none() {
            // Its core may be the frame whose checksum failed.
            if self.unit.crc_failed {
                return Ok(());
            }
            self.stats.orphan_dependents += 1;
            self.stats
                .note("a dependent substream before any independent one".to_string());
            return Ok(());
        }
        // Before any slot, group or decoder is touched: a frame of another
        // programme changes nothing of the chosen one.
        if self.program != Some(self.config.programme.unwrap_or(0)) {
            self.stats.other_program_frames += 1;
            return Ok(());
        }
        let withheld = self.conceals_crc(input);
        if withheld {
            self.note_withheld(input);
        }
        let slot = self.slot_for(key);
        if !dependent {
            self.close_open_group()?;
            self.listen(self.prefix_silence, self.prefix_bytes);
            if withheld {
                self.listen(header.samples() as u64, input.frame_len());
            }
            self.open = Some(GroupSlot {
                index: self.next_group,
                offset: input.offset,
                unresolved_crc: false,
                undecoded_dependents: 0,
                undecoded_carrier_crc: None,
                departed_substreams: 0,
                leading_silence: std::mem::take(&mut self.prefix_silence),
                leading_crc_frames: std::mem::take(&mut self.prefix_crc_frames),
                core_bytes: input.frame_len(),
                leading_bytes: std::mem::take(&mut self.prefix_bytes),
                members: Vec::new(),
                core: Some(slot),
            });
            self.next_group += 1;
        }
        let Some(open) = self.open.as_mut() else {
            return Ok(());
        };
        let group = open.index;
        if open.members.contains(&slot) {
            // Clause E.1.3.1.2 gives a substream one frame per group. Decoded,
            // a second one would be queued against this group again, and
            // `pop`, which takes one frame per member per group, would wait
            // behind the spare frame for the rest of the stream.
            self.stats.duplicate_substream_frames += 1;
            let (t, id) = key;
            let kind = if t == 1 { "dependent" } else { "independent" };
            self.stats.note(format!(
                "group {group}, {kind} substream {id}: a second frame of this substream in the group; only the first is decoded"
            ));
            return Ok(());
        }
        open.members.push(slot);
        open.undecoded_carrier_crc = None;
        let scope = if dependent {
            // the first dependent frame of a 7.1 group is the one its core
            // waited for
            if self.core_scope == ProgrammeScope::SevenOne && open.members.len() == 2 {
                ProgrammeScope::SevenOne
            } else {
                ProgrammeScope::WithDependents
            }
        } else {
            // what the frame waited to learn; a frame that did not wait
            // cannot know it, and with the decorrelation off needs none
            self.core_scope = scope;
            scope
        };
        self.feed(slot, group, input, scope)
    }

    /// Makes samples from here on, if silence of `samples` takes more from the
    /// allowance than `bytes` give: once it is used up, the samples say which
    /// group has the end of a sound in it.
    ///
    /// The frames before have none, and need none. The allowance is whole here,
    /// so it has room for the groups a frame before can end in: a substream
    /// that stops is reset after [`MAX_PENDING_GROUPS`] of them. Only silence
    /// before a group can use it up at once, and no sound ends behind that.
    fn listen(&mut self, samples: u64, bytes: u64) {
        let pays = bytes * SilenceAllowance::SAMPLES_PER_BYTE >= samples;
        if self.opts.samples || self.silence.is_none() || pays {
            return;
        }
        self.opts.samples = true;
        self.subs.iter_mut().for_each(|sub| sub.dec.listen());
    }

    /// Decodes a frame of the programme's substream in `slot`, of `group`,
    /// as [`Self::push`] says, after telling its decoder `scope` where the
    /// decorrelation is on.
    ///
    /// # Errors
    ///
    /// Only from flushing a decoder.
    fn feed(
        &mut self,
        slot: usize,
        group: u64,
        input: &FrameInput<'_>,
        scope: ProgrammeScope,
    ) -> Result<()> {
        let header = input.header;
        let key = (header.stream_type as u8, header.substream_id);
        let dependent = header.stream_type == StreamType::Dependent;
        let counting = self.config.decorrelation != Decorrelation::Off;
        let sub = &mut self.subs[slot];
        if counting {
            // the mode is the decoder's own, given when it was made
            let mode = sub.dec.decorrelation();
            sub.dec.set_decorrelation(mode, scope);
        }
        sub.inflight.push_back(group);
        let held = sub.dec.holds_a_frame();
        match sub.dec.decode_input(input) {
            Ok(out) => {
                // a call renders a frame unless it began holding one
                if counting && (held || !sub.dec.holds_a_frame()) {
                    tally(&mut self.decorrelated, sub.dec.decorrelation_status());
                }
                if let Some(d) = out {
                    let at = sub.inflight.pop_front().unwrap_or(group);
                    sub.ready.push_back((at, d));
                }
            }
            Err(e) => {
                *self.stats.decode_errors.entry(key).or_default() += 1;
                let (t, id) = key;
                let kind = if t == 1 { "dependent" } else { "independent" };
                self.stats
                    .note(format!("group {group}, {kind} substream {id}: {e}"));
                if dependent {
                    sub.inflight.pop_back();
                    if !input.crc_holds() {
                        *self.stats.undecoded_crc_failures.entry(key).or_default() += 1;
                    }
                    self.drain(slot, group)?;
                    self.subs[slot].dec.reset();
                    // the failing frame is always the one just fed, and its
                    // group is still open, so dropping the slot from it stops
                    // `pop` waiting for a frame that will never arrive
                    if let Some(open) = self.open.as_mut() {
                        open.members.retain(|&s| s != slot);
                        open.undecoded_dependents += 1;
                        open.undecoded_carrier_crc = Some(input.crc_holds());
                    }
                } else {
                    // The programme is what its independent substream makes
                    // it: a group without one has no audio, and a group left
                    // out makes everything after it early. A frame of silence
                    // stands in for the frame, in its group and in its turn.
                    self.listen(header.samples() as u64, input.frame_len());
                    let sub = &mut self.subs[slot];
                    let out = sub.dec.conceal_input(input)?;
                    if counting && (held || !sub.dec.holds_a_frame()) {
                        tally(&mut self.decorrelated, sub.dec.decorrelation_status());
                    }
                    if let Some(d) = out {
                        let at = sub.inflight.pop_front().unwrap_or(group);
                        sub.ready.push_back((at, d));
                    }
                }
            }
        }
        Ok(())
    }

    /// Flushes the decoder of the substream in `slot` into its queue; a
    /// frame whose group is no longer listed goes to `group`.
    ///
    /// # Errors
    ///
    /// From flushing the decoder.
    fn drain(&mut self, slot: usize, group: u64) -> Result<()> {
        let counting = self.config.decorrelation != Decorrelation::Off;
        let sub = &mut self.subs[slot];
        loop {
            // a flush renders the frame held back, if there is one
            let held = sub.dec.holds_a_frame();
            let out = sub.dec.flush()?;
            if counting && held {
                tally(&mut self.decorrelated, sub.dec.decorrelation_status());
            }
            let Some(d) = out else {
                return Ok(());
            };
            let at = sub.inflight.pop_front().unwrap_or(group);
            sub.ready.push_back((at, d));
        }
    }

    /// Closes the stream: drains every substream's look-ahead and closes the
    /// open group. Call [`Self::pop`] in a loop afterwards; it delivers every
    /// group still waiting.
    ///
    /// An independent frame that waits for the frame after it
    /// ([`ProgramConfig::decorrelation`]) is taken first. A caller that pops
    /// after every push and wants [`ProgramStats::max_pending_groups`] to be
    /// what it is with the decorrelation off calls [`Self::settle`] with
    /// `None` and pops before this, as after a push; otherwise the groups
    /// that taking the frame lets go are counted waiting once more.
    ///
    /// # Errors
    ///
    /// From flushing a decoder, and
    /// [`Eac3Error::ProgrammeNotFound`]
    /// when [`ProgramConfig::programme`] asked for a programme by name and no
    /// frame of it came. With `programme: None` the second never happens.
    pub fn finish(&mut self) -> Result<()> {
        // the end of the stream says a waiting frame's group has no dependent
        let settled = self.settle(None);
        settled.and(self.finish_now())
    }

    /// [`Self::finish`] once no frame waits.
    fn finish_now(&mut self) -> Result<()> {
        for s in 0..self.subs.len() {
            self.drain(s, 0)?;
        }
        self.finished = true;
        self.close_open_group()?;
        match self.config.programme {
            Some(wanted) if wanted > 7 || self.seen & (1 << wanted) == 0 => {
                Err(Eac3Error::ProgrammeNotFound {
                    wanted,
                    seen: (0..8).filter(|id| self.seen & (1 << id) != 0).collect(),
                })
            }
            _ => Ok(()),
        }
    }

    /// Moves the open group, if any, to the groups waiting for their frames.
    ///
    /// When that makes [`MAX_PENDING_GROUPS`] of them mid-stream and the oldest
    /// still lacks a frame, a substream has stopped supplying frames: the ones
    /// holding that group back are flushed and reset, and a member whose frame
    /// still does not come is left out of it, so delivery goes on.
    ///
    /// # Errors
    ///
    /// Only from flushing a decoder.
    fn close_open_group(&mut self) -> Result<()> {
        let Some(g) = self.open.take() else {
            return Ok(());
        };
        if self.config.layout == LayoutPolicy::Follow {
            self.flush_departed(&g)?;
        }
        self.pending.push_back(g);
        self.stats.max_pending_groups = self.stats.max_pending_groups.max(self.pending.len());
        if !self.finished && self.pending.len() >= MAX_PENDING_GROUPS && !self.front_ready() {
            self.flush_front_blockers()?;
            self.release_front();
        }
        Ok(())
    }

    /// Under [`LayoutPolicy::Follow`], flushes each substream the group
    /// closed before `g` had and `g` has not, and gives it a new decoder: it
    /// has left the programme, and its decoder still holds the look-ahead of
    /// its last frame, which would otherwise wait for [`MAX_PENDING_GROUPS`]
    /// groups and be counted as a stall. The flushed frame is what the
    /// substream decodes to when its run ends there.
    ///
    /// If it comes back, it decodes as a substream that starts there. A new
    /// decoder rather than [`Decoder::reset`]: a reset forgets the overlap
    /// and the look-ahead but keeps the dither generator, which a dependent
    /// substream never reseeds from its frames, so after a reset the
    /// substream's zero-bit mantissas would draw on from where they stood
    /// groups before.
    ///
    /// # Errors
    ///
    /// Only from flushing a decoder.
    fn flush_departed(&mut self, g: &GroupSlot) -> Result<()> {
        let last = std::mem::replace(&mut self.last_members, g.members.clone());
        for s in last {
            if g.members.contains(&s) {
                continue;
            }
            self.drain(s, g.index)?;
            // the new decoder is told the decorrelation mode, as the first was
            let dec = self.new_decoder();
            let sub = &mut self.subs[s];
            sub.dec = dec;
            sub.inflight.clear();
            self.gone.push_back((g.index, s));
        }
        Ok(())
    }

    /// Whether every member of the oldest waiting group has its frame at the
    /// head of its queue.
    fn front_ready(&self) -> bool {
        self.pending.front().is_some_and(|g| {
            g.members.iter().all(|&s| {
                self.subs[s]
                    .ready
                    .front()
                    .is_some_and(|(gi, _)| *gi == g.index)
            })
        })
    }

    /// Flushes and resets each substream that holds back the oldest waiting
    /// group's frame and has nothing queued.
    ///
    /// A decoder releases a frame once it has seen the frames after it, so the
    /// last frame of a substream that stopped arriving never comes out on its
    /// own. Flushing is what [`Self::finish`] does at the end of the stream;
    /// the reset makes a substream that comes back start clean, as after an
    /// error.
    fn flush_front_blockers(&mut self) -> Result<()> {
        let Some(g) = self.pending.front() else {
            return Ok(());
        };
        let index = g.index;
        for s in g.members.clone() {
            let sub = &self.subs[s];
            if !sub.ready.is_empty() || sub.inflight.is_empty() {
                continue;
            }
            self.drain(s, index)?;
            let gone = self.pending.back().is_some_and(|g| !g.members.contains(&s));
            let sub = &mut self.subs[s];
            let owes = !sub.inflight.is_empty();
            sub.dec.reset();
            // the decoder holds nothing now: a group still listed lost its
            // frame inside it
            sub.inflight.clear();
            self.stats.stalled_substreams += 1;
            let (t, id) = sub.key;
            let kind = if t == 1 { "dependent" } else { "independent" };
            let said = format!(
                "group {index}, {kind} substream {id}: still held back with {MAX_PENDING_GROUPS} groups waiting, so the substream was flushed and reset"
            );
            let last = |g: &&mut GroupSlot| g.members.contains(&s);
            if gone
                && !owes
                && let Some(last) = self.pending.iter_mut().rev().find(last)
            {
                last.departed_substreams += 1;
                self.stats.first_error.get_or_insert_with(|| said.clone());
                self.departures.entry(last.index).or_insert(said);
            } else {
                self.stats.note(said);
            }
        }
        Ok(())
    }

    /// Leaves out of the oldest waiting group each member whose frame is not
    /// at the head of its queue, which makes the group deliverable. A group
    /// left without its independent substream produces no audio.
    fn release_front(&mut self) {
        let Some(g) = self.pending.front_mut() else {
            return;
        };
        let index = g.index;
        let (subs, stats) = (&self.subs, &mut self.stats);
        g.members.retain(|&s| {
            let sub = &subs[s];
            if sub.ready.front().is_some_and(|(gi, _)| *gi == index) {
                return true;
            }
            stats.missing_substream_frames += 1;
            let (t, id) = sub.key;
            if t == 1 {
                stats.dependent_dropped += 1;
                stats.note(format!(
                    "group {index}, dependent substream {id}: its frame never came out of the decoder, so the group is delivered without it"
                ));
            } else {
                stats.note(format!(
                    "group {index}, independent substream {id}: its frame never came out of the decoder, so the group has no audio"
                ));
            }
            false
        });
        if g.core.is_some_and(|c| !g.members.contains(&c)) {
            g.core = None;
        }
    }

    /// The next group whose every substream has arrived.
    ///
    /// After [`Self::finish`] no frame is coming, so every waiting group comes
    /// out: a member whose frame never came out of its decoder is left out of
    /// its group and counted.
    pub fn pop(&mut self) -> Option<ProgramFrame> {
        self.prefix_ready.pop_front().or_else(|| self.pop_group())
    }

    fn pop_group(&mut self) -> Option<ProgramFrame> {
        loop {
            if !self.front_ready() {
                if !self.finished || self.pending.is_empty() {
                    if self.finished {
                        // no group is left to carry it
                        self.stats.silence_left_out += std::mem::take(&mut self.left_out.leading);
                    }
                    return None;
                }
                self.release_front();
            }
            let mut g = self.pending.pop_front()?;
            // a group whose independent substream failed produced no audio
            let Some(core) = g.core else {
                for &s in &g.members {
                    self.subs[s].ready.pop_front();
                }
                continue;
            };
            let Some(merged) = self.merge(&g, core) else {
                continue;
            };
            if !self.affords(&mut g, &merged) {
                self.leave_out(&g, &merged);
                continue;
            }
            self.stats.groups += 1;
            return Some(self.assemble(&g, merged));
        }
    }

    /// Takes the silence of the group from the allowance: shortens the silence
    /// before it to what fits, and says whether the group is delivered. The
    /// first one is; any other has audio, or the allowance has room for it.
    fn affords(&mut self, g: &mut GroupSlot, merged: &Merged) -> bool {
        let Some(allowance) = &mut self.silence else {
            return true;
        };
        let Merged { parts, layout } = merged;
        let core = &parts[0].decoded;
        let first = !std::mem::replace(&mut allowance.begun, true);
        let rate = *self.rate.get_or_insert(core.header.sample_rate);
        // silence between a sound and the group: before it, or left out there
        let apart = g.leading_silence > 0 || self.left_out.samples > 0;
        allowance.earn(g.leading_bytes);
        let leading = allowance.spend(g.leading_silence, rate);
        self.left_out.samples += g.leading_silence - leading;
        self.stats.silence_left_out += g.leading_silence - leading;
        g.leading_silence = leading;
        if !core.concealed {
            if std::mem::take(&mut self.sound_run_over) {
                self.sound_run = 0;
            }
            self.sound_run += g.core_bytes * SilenceAllowance::SAMPLES_PER_BYTE;
            return true;
        }
        self.sound_run_over = true;
        allowance.earn(g.core_bytes);
        // the parts, and the channels of theirs, that are delivered
        let fixed = match self.config.layout {
            LayoutPolicy::Fixed => self.layout.as_ref(),
            LayoutPolicy::Follow => None,
        };
        let delivered: Vec<(usize, usize)> = if allowance.core_only {
            (0..core.pcm.len()).map(|coded| (0, coded)).collect()
        } else {
            (layout.channels.iter().zip(&layout.sources))
                .filter(|(loc, _)| fixed.is_none_or(|programme| programme.channels.contains(loc)))
                .map(|(_, &source)| source)
                .collect()
        };
        if !(delivered.iter()).all(|&(part, _)| parts[part].decoded.concealed) {
            return true;
        }
        let samples = core.header.samples() as u64;
        if first || allowance.fits(rate) >= samples {
            allowance.spend(samples, rate);
            return true;
        }
        // what a concealed frame has of the sound right before it; behind
        // silence that is no end of the sound, but a piece of it on its own
        let has_sound = |&(part, coded): &(usize, usize)| {
            let pcm = &parts[part].decoded.pcm[coded];
            pcm.iter().any(|&sample| sample != 0.0)
        };
        if !apart && self.sound_run >= samples && delivered.iter().any(has_sound) {
            self.sound_run -= samples;
            return true;
        }
        false
    }

    /// Notes a group that is not delivered, for the one after it.
    fn leave_out(&mut self, g: &GroupSlot, merged: &Merged) {
        for part in &merged.parts {
            // no caller sees the part
            if !part.decoded.crc_ok && !part.decoded.header_lost {
                *self
                    .stats
                    .undecoded_crc_failures
                    .entry(part.key)
                    .or_default() += 1;
            }
        }
        // the programme keeps the channels it would keep with the group
        if self.config.layout == LayoutPolicy::Fixed && !g.unresolved_crc {
            self.layout.get_or_insert_with(|| merged.layout.clone());
        }
        if self.config.layout == LayoutPolicy::Fixed
            && let Some(programme) = &self.layout
        {
            let mut layout = merged.layout.clone();
            layout.keep_order(programme);
            if programme.channels != layout.channels {
                self.stats.note_layout_change(|| {
                    layout_change_message(g.index, &programme.channels, &layout.channels)
                });
            }
        }
        let samples = merged.parts[0].decoded.header.samples() as u64;
        self.stats.silence_left_out += samples;
        self.groups_left_out += 1;
        let left_out = &mut self.left_out;
        left_out.groups += 1;
        left_out.samples += samples;
        left_out.leading += g.leading_silence;
        left_out.crc_frames += g.leading_crc_frames;
        left_out.departed = g.departed_substreams;
        left_out.departure = departure_of(&mut self.departures, g.index);
    }

    /// Takes the frames of the group from their queues and merges them.
    fn merge(&mut self, g: &GroupSlot, core: usize) -> Option<Merged> {
        let mut parts: Vec<Part> = Vec::with_capacity(g.members.len());
        let mut transitions = Vec::new();
        while let Some((_, s)) = self.gone.pop_front_if(|(from, _)| *from <= g.index) {
            self.subs[s].crc_concealed = false;
        }
        for &s in &g.members {
            let sub = &mut self.subs[s];
            let key = sub.key;
            let (_, decoded) = sub.ready.pop_front()?;
            if s != core {
                let ch = &parts[0].decoded.header;
                if decoded.header.blocks != ch.blocks
                    || decoded.header.sample_rate != ch.sample_rate
                {
                    self.stats.misaligned += 1;
                    self.stats.dependent_dropped += 1;
                    let (_, id) = key;
                    self.stats.note(format!(
                        "group {}, dependent substream {id}: {} blocks at {} Hz against the independent substream's {} at {}",
                        g.index, decoded.header.blocks, decoded.header.sample_rate, ch.blocks, ch.sample_rate
                    ));
                    continue;
                }
            }
            let header = &decoded.header;
            let locations = dependent_locations(header, &decoded.bsi);
            match locations {
                Ok(l) => {
                    let lfe_implied = l.lfe_implied && !decoded.crc_concealed;
                    if lfe_implied {
                        self.stats.lfe_implied += 1;
                    }
                    if s != core && sub.crc_concealed != decoded.crc_concealed {
                        transitions.push(parts.len());
                    }
                    sub.crc_concealed = decoded.crc_concealed;
                    parts.push(Part {
                        key,
                        locations: l.locations,
                        lfe_implied,
                        decoded,
                    });
                }
                Err(e) => {
                    self.stats.location_errors += 1;
                    self.stats.dependent_dropped += 1;
                    let (_, id) = key;
                    self.stats
                        .note(format!("group {}, substream {id}: {e}", g.index));
                }
            }
        }
        if parts.is_empty() {
            return None;
        }
        let mut layout = ProgramLayout::default();
        for (i, part) in parts.iter().enumerate() {
            let out = layout.merge_part(i, &part.locations, !part.decoded.crc_concealed);
            if out.over_capacity > 0 {
                self.stats.over_capacity += u64::try_from(out.over_capacity).unwrap_or(u64::MAX);
                self.stats.dependent_dropped += 1;
                self.stats.note(format!(
                    "group {}: {} channels past the sixteen a programme may carry",
                    g.index, out.over_capacity
                ));
            }
        }
        blend_replacements(&mut parts, &mut layout, &transitions, &self.core_tail);
        self.core_tail.clear();
        if parts.len() > 1 {
            let core = &parts[0];
            self.core_tail.extend(
                core.locations
                    .iter()
                    .zip(&core.decoded.pcm)
                    .filter_map(|(&loc, pcm)| pcm.last().map(|&sample| (loc, sample))),
            );
        }
        Some(Merged { parts, layout })
    }

    fn assemble(&mut self, g: &GroupSlot, merged: Merged) -> ProgramFrame {
        let Merged { parts, mut layout } = merged;
        let left_out = std::mem::take(&mut self.left_out);
        let departure = departure_of(&mut self.departures, g.index);
        let index = g.index - self.groups_left_out;
        let leading_silence = g.leading_silence + left_out.leading;
        let leading_crc_frames = g.leading_crc_frames + left_out.crc_frames;
        // which substream a channel comes in is not what the programme is
        if let Some(before) = &self.layout {
            layout.keep_order(before);
        }
        if self.config.layout == LayoutPolicy::Follow || (self.layout.is_none() && g.unresolved_crc)
        {
            // each group comes out as it was coded; a change is flagged on the
            // group where it happens and is not a fault
            let layout_changed = self
                .layout
                .as_ref()
                .is_some_and(|before| before.channels != layout.channels);
            if layout_changed {
                self.stats.layout_follows += 1;
            }
            if self.config.layout == LayoutPolicy::Follow {
                self.layout = Some(layout.clone());
            }
            return ProgramFrame {
                index,
                offset: g.offset,
                leading_silence,
                leading_crc_frames,
                layout,
                parts,
                unresolved_crc: g.unresolved_crc,
                undecoded_dependents: g.undecoded_dependents,
                undecoded_carrier_crc: g.undecoded_carrier_crc,
                departed_substreams: g.departed_substreams,
                silence_left_out: left_out.samples,
                groups_left_out: left_out.groups,
                departed_left_out: left_out.departed,
                departure,
                departure_left_out: left_out.departure,
                layout_changed,
                filled: Vec::new(),
                tail: None,
            };
        }
        let programme = self.layout.get_or_insert_with(|| layout.clone());
        let mut layout_changed = false;
        let mut filled = Vec::new();
        if programme.channels != layout.channels {
            // The output width is fixed by the first group -- `decode` writes
            // the WAVE header from it and only patches the length afterwards --
            // so a group that carries a different set of channels is reported
            // and silence-filled, never acted on.
            self.stats.note_layout_change(|| {
                layout_change_message(g.index, &programme.channels, &layout.channels)
            });
            layout_changed = true;
            let samples = parts[0].decoded.header.samples();
            filled = programme
                .channels
                .iter()
                .map(|loc| {
                    layout.channels.iter().position(|c| c == loc).map_or_else(
                        || vec![0.0; samples],
                        |i| {
                            let (part, coded) = layout.sources[i];
                            parts[part].decoded.pcm[coded].clone()
                        },
                    )
                })
                .collect();
        }
        let layout = if layout_changed {
            programme.clone()
        } else {
            layout
        };
        ProgramFrame {
            index,
            offset: g.offset,
            leading_silence,
            leading_crc_frames,
            layout,
            parts,
            unresolved_crc: g.unresolved_crc,
            undecoded_dependents: g.undecoded_dependents,
            undecoded_carrier_crc: g.undecoded_carrier_crc,
            departed_substreams: g.departed_substreams,
            silence_left_out: left_out.samples,
            groups_left_out: left_out.groups,
            departed_left_out: left_out.departed,
            departure,
            departure_left_out: left_out.departure,
            layout_changed,
            filled,
            tail: None,
        }
    }
}

/// The dependent decoder already windows its half of the overlap. Window
/// the core's contribution over the same rows when it takes over or leaves.
fn blend_replacements(
    parts: &mut [Part],
    layout: &mut ProgramLayout,
    transitions: &[usize],
    core_tail: &[(ChannelLoc, f32)],
) {
    let (core, dependents) = parts.split_at_mut(1);
    let core = &core[0];
    for &i in transitions {
        let part = &mut dependents[i - 1];
        let damaged = part.decoded.crc_concealed;
        for (coded, (&loc, pcm)) in part.locations.iter().zip(&mut part.decoded.pcm).enumerate() {
            let Some(ch) = layout.channels.iter().position(|&c| c == loc) else {
                continue;
            };
            let Some(core_coded) = core.locations.iter().position(|&c| c == loc) else {
                continue;
            };
            if layout.sources[ch].0 != if damaged { 0 } else { i } {
                continue;
            }
            layout.sources[ch] = (i, coded);
            let core_pcm = &core.decoded.pcm[core_coded];
            // Anchor the fade away from the core to its last delivered
            // value. The correction vanishes with its overlap contribution.
            let correction = if damaged {
                0.0
            } else {
                core_tail
                    .iter()
                    .find(|(c, _)| *c == loc)
                    .zip(core_pcm.first())
                    .map_or(0.0, |((_, last), first)| last - first)
            };
            for (n, (out, &sample)) in pcm.iter_mut().zip(core_pcm).enumerate() {
                if n < WINDOW_TABLE.len() {
                    let k = if damaged {
                        n
                    } else {
                        WINDOW_TABLE.len() - 1 - n
                    };
                    let gain = WINDOW_TABLE[k] as f32;
                    *out += (sample + correction * gain) * gain;
                } else if damaged {
                    *out = sample;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_exact_core_match_can_pass_a_missing_dependent_position() {
        let bytes = include_bytes!("../tests/fixtures/eac3-71-tones.ec3");
        let header = FrameHeader::parse(bytes).unwrap();
        let core = TrustedHeader {
            header: header.clone(),
            chanmap: None,
            programme: Some(0),
        };
        let dependent = TrustedHeader {
            header: FrameHeader {
                stream_type: StreamType::Dependent,
                ..header.clone()
            },
            ..core.clone()
        };
        let unit = AccessUnit {
            previous: vec![core.clone(), dependent],
            current: vec![core],
            independent: Some(0),
            damaged: false,
            crc_failed: false,
        };
        assert_eq!(
            unit.for_damaged(&FrameInput::new(bytes, &header))
                .unwrap()
                .header,
            header
        );
    }

    /// Behind a programme that is missing, the place counted from the front
    /// is that of another dependent: the channel map that came with a lost
    /// frame says which it is.
    #[test]
    fn a_lost_dependent_is_the_one_its_channel_map_says() {
        let bytes = include_bytes!("../tests/fixtures/eac3-71-tones.ec3");
        let core = FrameHeader::parse(bytes).unwrap();
        let dependent = FrameHeader {
            stream_type: StreamType::Dependent,
            ..core.clone()
        };
        let place = |header: &FrameHeader, programme, chanmap| TrustedHeader {
            header: FrameHeader {
                substream_id: if header.stream_type == StreamType::Dependent {
                    0
                } else {
                    programme
                },
                ..header.clone()
            },
            chanmap,
            programme: Some(programme),
        };
        let second = place(&core, 1, None);
        let unit = AccessUnit {
            previous: vec![
                place(&core, 0, None),
                place(&dependent, 0, Some(0x1A00)),
                second.clone(),
                place(&dependent, 1, Some(0x0200)),
            ],
            current: vec![second],
            independent: Some(1),
            damaged: false,
            crc_failed: false,
        };
        let lost = FrameInput::lost(&bytes[..64], &dependent, Some(0x0200));
        let of = unit.for_damaged(&lost).unwrap();
        assert_eq!((of.programme, of.chanmap), (Some(1), Some(0x0200)));
    }

    #[test]
    fn after_the_prefix_budget_old_cores_are_only_sample_counts() {
        let bytes = include_bytes!("../tests/fixtures/eac3-71-tones.ec3");
        let header = FrameHeader::parse(bytes).unwrap();
        let mut broken = bytes[..header.frame_bytes].to_vec();
        *broken.last_mut().unwrap() ^= 1;
        let mut decoder = ProgramDecoder::new(Options::default());
        for _ in 0..64 {
            decoder.push(&broken, &header).unwrap();
        }
        assert_eq!(decoder.prefix_silence, 64 * 1536);
        assert!(decoder.prefix.is_none());
        assert!(decoder.pop().is_none());
    }

    /// Each counter the verdict reads, one at a time.
    ///
    /// A mutation pass short-circuited the verdict to `true` and no test
    /// noticed, which is the worst place for that to be possible: the whole
    /// point of the first defect was that a truncated programme used to be
    /// called clean. The list is what makes the difference, so the list is what
    /// is pinned -- and `other_program_frames`, `lfe_implied` and
    /// `layout_follows` are in it as counters that must *not* count, since a
    /// second programme is legal, an implied LFE is a documented reading, and
    /// a change of layout followed is what the stream says.
    #[test]
    fn every_counter_in_the_verdict_can_make_a_stream_unclean() {
        assert!(ProgramStats::default().is_clean(), "an empty pass is clean");

        type Set = fn(&mut ProgramStats);
        let makes_it_unclean: [(&str, Set); 10] = [
            ("orphan_dependents", |s| s.orphan_dependents = 1),
            ("layout_changes", |s| s.layout_changes = 1),
            ("misaligned", |s| s.misaligned = 1),
            ("over_capacity", |s| s.over_capacity = 1),
            ("location_errors", |s| s.location_errors = 1),
            ("dependent_dropped", |s| s.dependent_dropped = 1),
            ("silence_left_out", |s| s.silence_left_out = 1),
            ("stalled_substreams", |s| s.stalled_substreams = 1),
            ("missing_substream_frames", |s| {
                s.missing_substream_frames = 1
            }),
            ("duplicate_substream_frames", |s| {
                s.duplicate_substream_frames = 1
            }),
        ];
        for (name, set) in makes_it_unclean {
            let mut stats = ProgramStats::default();
            set(&mut stats);
            assert!(!stats.is_clean(), "{name} left the programme looking clean");
        }

        let mut with_errors = ProgramStats::default();
        with_errors.decode_errors.insert((1, 0), 1);
        assert!(
            !with_errors.is_clean(),
            "a decode error left the programme looking clean"
        );

        let leaves_it_clean: [(&str, Set); 5] = [
            ("other_program_frames", |s| s.other_program_frames = 1),
            // a change of layout the stream signals, followed
            ("layout_follows", |s| s.layout_follows = 1),
            ("lfe_implied", |s| s.lfe_implied = 1),
            ("groups", |s| s.groups = 1),
            // a healthy stream always has a group waiting for its look-ahead
            ("max_pending_groups", |s| s.max_pending_groups = 1),
        ];
        for (name, set) in leaves_it_clean {
            let mut stats = ProgramStats::default();
            set(&mut stats);
            assert!(
                stats.is_clean(),
                "{name} should not make a programme unclean"
            );
        }
    }
    use crate::header::Syntax;
    use crate::tables::CHANMAP_LOCATIONS;

    fn header(acmod: u8, lfeon: bool, stream_type: StreamType) -> FrameHeader {
        FrameHeader {
            syntax: Syntax::Eac3,
            stream_type,
            substream_id: 0,
            frame_bytes: 2048,
            fscod: 0,
            fscod2: None,
            sample_rate: 48_000,
            blocks: 6,
            acmod,
            lfeon,
            bsid: 16,
            frmsizecod: None,
        }
    }

    /// The two spellings of table E.1.4 must stay in step: `tables.rs` holds
    /// the names, this module holds the locations.
    #[test]
    fn the_channel_map_table_agrees_with_its_names() {
        for (bit, names) in CHANMAP_LOCATIONS.iter().enumerate() {
            let locs = CHANMAP[bit];
            assert_eq!(names.len(), locs.len(), "bit {bit}");
            for (name, loc) in names.iter().zip(locs) {
                assert_eq!(ChannelLoc::from_name(name), Some(*loc), "bit {bit}");
                assert_eq!(loc.name(), *name, "bit {bit}");
            }
        }
    }

    /// Every name table 4.3 prints is a location, so an independent
    /// substream's channels can always be named.
    #[test]
    fn table_4_3_names_are_all_locations() {
        for names in CHANNEL_ORDER {
            for n in names {
                assert!(ChannelLoc::from_name(n).is_some(), "{n}");
            }
        }
    }

    /// The measured dependent substream of a Blu-ray 7.1 track: `acmod 5`,
    /// four coded channels, `chanmap` 0x1a00 naming Ls, Rs and the Lrs/Rrs
    /// pair.
    #[test]
    fn the_measured_seven_one_channel_map_names_the_surrounds() {
        assert_eq!(
            chanmap_locations(0x1a00),
            vec![
                ChannelLoc::Ls,
                ChannelLoc::Rs,
                ChannelLoc::Lrs,
                ChannelLoc::Rrs
            ]
        );
        let h = header(5, false, StreamType::Dependent);
        assert_eq!(h.nchans(), 4);
        let bsi = Bsi {
            chanmap: Some(0x1a00),
            ..Bsi::default()
        };
        let d = dependent_locations(&h, &bsi).expect("four locations for four channels");
        assert_eq!(d.locations.len(), h.nchans());
        assert!(!d.lfe_implied);
    }

    #[test]
    fn a_channel_map_that_does_not_match_the_coded_count_is_an_error() {
        let h = header(7, false, StreamType::Dependent); // five coded channels
        let bsi = Bsi {
            chanmap: Some(0x1a00), // four locations
            ..Bsi::default()
        };
        assert_eq!(
            dependent_locations(&h, &bsi),
            Err(LocationError::Count {
                locations: 4,
                coded: 5
            })
        );
    }

    #[test]
    fn a_map_that_leaves_out_the_lfe_gets_it_appended_and_flagged() {
        let h = header(5, true, StreamType::Dependent); // four fbw plus LFE
        let bsi = Bsi {
            chanmap: Some(0x1a00), // four locations, no LFE bit
            ..Bsi::default()
        };
        let d = dependent_locations(&h, &bsi).expect("the LFE is implied");
        assert!(d.lfe_implied);
        assert_eq!(*d.locations.last().unwrap(), ChannelLoc::Lfe);
        assert_eq!(d.locations.len(), h.nchans());
    }

    #[test]
    fn a_dependent_substream_without_a_map_is_named_by_its_own_acmod() {
        let h = header(1, true, StreamType::Dependent); // centre plus LFE
        let d = dependent_locations(&h, &Bsi::default()).expect("acmod names them");
        assert_eq!(d.locations, vec![ChannelLoc::C, ChannelLoc::Lfe]);
    }

    /// Interchange order is the order of the WAVE mask bits, so a programme's
    /// order and its mask can never disagree.
    #[test]
    fn interchange_rank_follows_the_mask_bit() {
        for loc in [
            ChannelLoc::L,
            ChannelLoc::R,
            ChannelLoc::C,
            ChannelLoc::Lfe,
            ChannelLoc::Lrs,
            ChannelLoc::Rrs,
            ChannelLoc::Ls,
            ChannelLoc::Rs,
        ] {
            assert_eq!(
                u32::from(loc.interchange_rank()),
                loc.wave_mask().trailing_zeros()
            );
        }
        assert_eq!(ChannelLoc::Lw.interchange_rank(), 32);
    }

    /// The eight channels of a Blu-ray 7.1 programme come out in FFmpeg's
    /// order with the canonical 7.1 mask.
    #[test]
    fn a_seven_one_programme_sorts_into_wave_order() {
        use ChannelLoc::{C, L, Lfe, Lrs, Ls, R, Rrs, Rs};
        let mut chans = vec![L, C, R, Ls, Rs, Lfe, Lrs, Rrs];
        chans.sort_by_key(|c| c.interchange_rank());
        assert_eq!(chans, vec![L, R, C, Lfe, Lrs, Rrs, Ls, Rs]);
        let mask = chans.iter().fold(0, |a, c| a | c.wave_mask());
        assert_eq!(mask, 0x63F);
        assert_eq!(mask.count_ones() as usize, chans.len());
    }

    /// The measured Blu-ray 7.1 group: an AC-3 5.1 core followed by a
    /// dependent substream naming Ls, Rs and the rear pair. The surrounds are
    /// replaced, the rear pair is added, and nothing else moves.
    #[test]
    fn a_dependent_substream_replaces_the_surrounds_and_adds_the_rear_pair() {
        use ChannelLoc::{C, L, Lfe, Lrs, Ls, R, Rrs, Rs};
        let mut layout = ProgramLayout::default();
        let core = layout.merge(
            0,
            &independent_locations(&{
                let mut h = header(7, true, StreamType::Independent);
                h.syntax = Syntax::Ac3;
                h
            }),
        );
        assert_eq!(
            (core.replaced, core.added, core.over_capacity),
            (0, 6, 0),
            "the core brings six channels and replaces nothing"
        );
        let dep = layout.merge(1, &chanmap_locations(0x1a00));
        assert_eq!((dep.replaced, dep.added, dep.over_capacity), (2, 2, 0));
        assert_eq!(layout.channels, vec![L, C, R, Ls, Rs, Lfe, Lrs, Rrs]);
        assert_eq!(
            layout.sources,
            vec![
                (0, 0),
                (0, 1),
                (0, 2),
                (1, 0),
                (1, 1),
                (0, 5),
                (1, 2),
                (1, 3)
            ]
        );
        let order = layout.interchange_order();
        let ordered: Vec<ChannelLoc> = order.iter().map(|&i| layout.channels[i]).collect();
        assert_eq!(ordered, vec![L, R, C, Lfe, Lrs, Rrs, Ls, Rs]);
        assert_eq!(
            ordered.iter().fold(0, |a, c| a | c.wave_mask()),
            0x63F,
            "canonical WAVE 7.1"
        );
    }

    /// A programme cannot grow past sixteen channels (clause E.2.8.2).
    #[test]
    fn a_programme_stops_at_sixteen_channels() {
        use ChannelLoc::{
            C, Cs, L, Lc, Lfe, Lfe2, Lrs, Ls, Lsd, Lts, Lw, R, Rc, Rrs, Rs, Rsd, Rts, Rw, Ts, Vhc,
            Vhl, Vhr,
        };
        let all = [
            L, C, R, Ls, Rs, Lc, Rc, Lrs, Rrs, Cs, Ts, Lsd, Rsd, Lw, Rw, Vhl, Vhr, Vhc, Lts, Rts,
            Lfe2, Lfe,
        ];
        let mut layout = ProgramLayout::default();
        let out = layout.merge(0, &all);
        assert_eq!(layout.len(), MAX_PROGRAM_CHANNELS);
        assert_eq!(out.added, MAX_PROGRAM_CHANNELS);
        assert_eq!(out.over_capacity, all.len() - MAX_PROGRAM_CHANNELS);
    }

    /// Merging the same locations twice replaces rather than duplicating, so a
    /// second dependent substream carrying a channel a first one already
    /// supplied takes it over (clause E.2.8.2).
    #[test]
    fn a_later_substream_takes_over_a_channel_an_earlier_one_supplied() {
        use ChannelLoc::{Ls, Rs};
        let mut layout = ProgramLayout::default();
        layout.merge(0, &[Ls, Rs]);
        let second = layout.merge(1, &[Ls]);
        assert_eq!((second.replaced, second.added), (1, 0));
        assert_eq!(layout.channels, vec![Ls, Rs]);
        assert_eq!(layout.sources, vec![(1, 0), (0, 1)]);
    }

    /// The JOC downmix inputs of table 47, including the two that only a
    /// dependent substream can supply -- and they are not the same two in
    /// every configuration.
    #[test]
    fn the_joc_downmix_inputs_cover_seven_channels() {
        use ChannelLoc::{C, L, Lfe, Lrs, Ls, R, Rrs, Rs, Vhl, Vhr};
        // configuration 2 and 4 end in the top front pair, not the rear one
        for cfg in [2u8, 4] {
            let seven: Vec<_> = [L, R, C, Ls, Rs, Vhl, Vhr]
                .iter()
                .map(|c| c.joc_input(cfg))
                .collect();
            assert_eq!(
                seven,
                (0..7).map(Some).collect::<Vec<_>>(),
                "configuration {cfg} takes the top front pair"
            );
            assert_eq!(Lrs.joc_input(cfg), None, "and not the rear pair");
            assert_eq!(Rrs.joc_input(cfg), None);
        }
        // configurations 0 and 3 have five channels and neither pair
        for cfg in [0u8, 3] {
            assert_eq!(Lrs.joc_input(cfg), None);
            assert_eq!(Vhl.joc_input(cfg), None);
            assert_eq!(L.joc_input(cfg), Some(0));
        }
        let inputs: Vec<_> = [L, R, C, Ls, Rs, Lrs, Rrs]
            .iter()
            .map(|c| c.joc_input(1))
            .collect();
        assert_eq!(
            inputs,
            (0..7).map(Some).collect::<Vec<_>>(),
            "configuration 1 takes the rear pair, table 47 inputs 0 to 6"
        );
        assert_eq!(ChannelLoc::from_name("Lb"), Some(Lrs));
        assert_eq!(ChannelLoc::from_name("Rb"), Some(Rrs));
        for cfg in 0..5u8 {
            assert_eq!(Lfe.joc_input(cfg), None, "the LFE bypasses JOC");
        }
    }

    /// A second frame of a substream in one group is refused before its
    /// decoder sees it, so the check needs no decodable bytes: group 0 below
    /// has had its independent frame and a frame of dependent substream 0, and
    /// the same substream arrives again.
    ///
    /// Fed to the decoder, the repeat is queued against the group a second
    /// time, and `pop`, which takes one frame per member per group, waits
    /// behind the spare frame for the rest of the stream.
    #[test]
    fn a_repeated_substream_in_one_group_never_reaches_its_decoder() {
        let mut dec = ProgramDecoder::new(Options::default());
        let core = dec.slot_for((0, 0));
        let dep = dec.slot_for((1, 0));
        dec.program = Some(0);
        dec.next_group = 1;
        dec.open = Some(GroupSlot {
            index: 0,
            offset: 0,
            unresolved_crc: false,
            undecoded_dependents: 0,
            undecoded_carrier_crc: None,
            departed_substreams: 0,
            leading_silence: 0,
            leading_crc_frames: 0,
            core_bytes: 0,
            leading_bytes: 0,
            members: vec![core, dep],
            core: Some(core),
        });
        dec.subs[dep].inflight.push_back(0);

        dec.push(&[], &header(5, false, StreamType::Dependent))
            .expect("a repeat is not an error");

        let stats = dec.stats().clone();
        assert_eq!(stats.duplicate_substream_frames, 1, "{stats:?}");
        assert!(
            stats.decode_errors.is_empty(),
            "the repeat reached the decoder: {stats:?}"
        );
        assert!(!stats.is_clean(), "a repeat is an integrity fault");
        assert_eq!(
            dec.subs[dep].inflight,
            [0],
            "the group is still waiting for one frame of the substream, not two"
        );
        assert_eq!(
            dec.open.as_ref().map(|g| g.members.clone()),
            Some(vec![core, dep]),
            "the substream is still a member of its group"
        );
        let first = stats.first_error.unwrap_or_default();
        assert!(
            first.starts_with("group 0, dependent substream 0:")
                && first.contains("only the first"),
            "{first}"
        );
    }

    /// A decoded frame of silence in every coded channel, for driving the
    /// group bookkeeping without a bit stream.
    fn silence(stream_type: StreamType) -> Decoded {
        let h = header(7, true, stream_type);
        Decoded {
            pcm: vec![vec![0.0; h.samples()]; h.nchans()],
            header: h,
            bsi: Bsi::default(),
            skip_fields: Vec::new(),
            auxdata: Vec::new(),
            auxdata_overrun: false,
            coverage: crate::frame::Coverage::default(),
            crc_ok: true,
            used_bits: 0,
            transproc: Vec::new(),
            tail_overrun: false,
            concealed: false,
            crc_concealed: false,
            header_lost: false,
            breaches: Vec::new(),
            seams: Vec::new(),
        }
    }

    /// The window rests on how many frames a healthy decoder holds back, so
    /// that is pinned against the transient pre-noise buffer itself, released
    /// one frame per frame fed as `Decoder::decode` releases them: one-block
    /// frames are held longest, four of them, and enhanced coupling holds one
    /// more.
    #[test]
    fn the_pending_window_covers_the_longest_healthy_look_ahead() {
        let mut most = 0;
        for blocks in [1, 2, 3, 6] {
            let pcm = [vec![0.0f32; blocks * crate::header::BLOCK_SAMPLES]];
            let mut post = crate::tpnp::Post::new();
            let mut held = 0usize;
            for i in 0..64 {
                post.push(i, &pcm, &[]);
                held += 1;
                if post.pop(false).is_some() {
                    held -= 1;
                }
                most = most.max(held);
            }
        }
        assert_eq!(most + 1, MAX_HELD_FRAMES, "one-block frames set the window");
    }

    /// A group waits for a frame that never comes out of its decoder only
    /// until [`MAX_PENDING_GROUPS`] groups wait; then the substream is flushed
    /// and reset, the group is delivered without the frame, both are counted,
    /// and the groups behind it follow.
    ///
    /// Group 0 lists dependent substream 0, whose decoder holds nothing: the
    /// frame was lost inside it. Without the window, group 0 and every group
    /// after it waited for the end of the stream.
    #[test]
    fn a_group_waits_for_a_frame_that_never_comes_no_longer_than_the_window() {
        let mut dec = ProgramDecoder::new(Options::default());
        let core = dec.slot_for((0, 0));
        let dep = dec.slot_for((1, 0));
        dec.subs[dep].inflight.push_back(0);
        let mut delivered = Vec::new();
        for index in 0..10 {
            let members = if index == 0 {
                vec![core, dep]
            } else {
                vec![core]
            };
            dec.open = Some(GroupSlot {
                index,
                offset: 0,
                unresolved_crc: false,
                undecoded_dependents: 0,
                undecoded_carrier_crc: None,
                departed_substreams: 0,
                leading_silence: 0,
                leading_crc_frames: 0,
                core_bytes: 0,
                leading_bytes: 0,
                members,
                core: Some(core),
            });
            dec.subs[core]
                .ready
                .push_back((index, silence(StreamType::Independent)));
            dec.close_open_group().expect("nothing to flush fails");
            delivered.extend(std::iter::from_fn(|| dec.pop()).map(|f| f.index));
        }
        let stats = dec.stats();
        assert_eq!(delivered, (0..10).collect::<Vec<_>>(), "{stats:?}");
        assert_eq!(stats.max_pending_groups, MAX_PENDING_GROUPS, "{stats:?}");
        assert_eq!(
            (
                stats.stalled_substreams,
                stats.missing_substream_frames,
                stats.dependent_dropped
            ),
            (1, 1, 1),
            "{stats:?}"
        );
        assert!(!stats.is_clean());
        assert!(dec.subs[dep].inflight.is_empty(), "the substream was reset");
    }

    /// A substream whose every frame came out had left the programme where the
    /// newest group has none of its frames. The group of its last frame says
    /// so, and it is counted as one that stalled all the same.
    #[test]
    fn r20_p7_a_substream_that_left_is_told_from_one_that_stalls() {
        let bytes = include_bytes!("../tests/fixtures/joc-512-tones.ec3");
        let core = FrameHeader::parse(bytes).unwrap().frame_bytes;
        let last = MAX_PENDING_GROUPS as u64 - 1;
        for (again, owes, departed) in [
            (None, false, Some(0)),
            (Some(1), false, Some(1)),
            (Some(last), false, None),
            (None, true, None),
        ] {
            let mut dec = ProgramDecoder::new(Options::default());
            let independent = dec.slot_for((0, 0));
            let dep = dec.slot_for((1, 0));
            assert!(dec.subs[dep].dec.decode(&bytes[core..]).unwrap().is_none());
            dec.subs[dep].inflight.push_back(0);
            if owes {
                dec.subs[dep].inflight.push_back(0);
            }
            for index in 0..MAX_PENDING_GROUPS as u64 {
                let mut members = vec![independent];
                if index == 0 || again == Some(index) {
                    members.push(dep);
                }
                dec.open = Some(GroupSlot {
                    index,
                    offset: 0,
                    unresolved_crc: false,
                    undecoded_dependents: 0,
                    undecoded_carrier_crc: None,
                    departed_substreams: 0,
                    leading_silence: 0,
                    leading_crc_frames: 0,
                    core_bytes: 0,
                    leading_bytes: 0,
                    members,
                    core: Some(independent),
                });
                let frame = (index, silence(StreamType::Independent));
                dec.subs[independent].ready.push_back(frame);
                dec.close_open_group().unwrap();
            }
            let stats = dec.stats();
            assert_eq!(stats.stalled_substreams, 1, "{stats:?}");
            assert_eq!(stats.missing_substream_frames, 0, "{stats:?}");
            assert!(!stats.is_clean());
            let said = dec.pending.iter().map(|g| (g.index, g.departed_substreams));
            let said: Vec<_> = said.filter(|(_, n)| *n > 0).collect();
            let want: Vec<_> = departed.map(|g| (g, 1)).into_iter().collect();
            assert_eq!(said, want, "{again:?}, {owes}");
            let first = dec.pop().expect("the group that waited");
            assert_eq!(first.departed_substreams, u32::from(departed == Some(0)));
        }
    }

    /// At the end of the stream nothing is left waiting: a group whose
    /// dependent frame never came out of its decoder is delivered without it,
    /// one whose independent frame never did is not delivered, as a core that
    /// fails to decode is not, and both are counted.
    #[test]
    fn the_end_of_the_stream_leaves_no_group_waiting() {
        let mut dec = ProgramDecoder::new(Options::default());
        let core = dec.slot_for((0, 0));
        let dep = dec.slot_for((1, 0));
        dec.subs[dep].inflight.push_back(0);
        dec.subs[core].inflight.push_back(2);
        for index in 0..3 {
            let members = if index == 0 {
                vec![core, dep]
            } else {
                vec![core]
            };
            dec.open = Some(GroupSlot {
                index,
                offset: 0,
                unresolved_crc: false,
                undecoded_dependents: 0,
                undecoded_carrier_crc: None,
                departed_substreams: 0,
                leading_silence: 0,
                leading_crc_frames: 0,
                core_bytes: 0,
                leading_bytes: 0,
                members,
                core: Some(core),
            });
            if index < 2 {
                dec.subs[core]
                    .ready
                    .push_back((index, silence(StreamType::Independent)));
            }
            dec.close_open_group().expect("nothing to flush fails");
        }
        assert!(
            dec.pop().is_none(),
            "mid-stream, group 0 waits for its dependent frame"
        );

        dec.finish().expect("nothing to flush fails");
        let delivered: Vec<u64> = std::iter::from_fn(|| dec.pop()).map(|f| f.index).collect();
        let stats = dec.stats();
        assert_eq!(delivered, [0, 1], "{stats:?}");
        assert_eq!(stats.groups, 2);
        assert_eq!(
            (
                stats.stalled_substreams,
                stats.missing_substream_frames,
                stats.dependent_dropped
            ),
            (0, 2, 1),
            "{stats:?}"
        );
        assert!(!stats.is_clean());
        assert!(
            stats
                .first_error
                .as_deref()
                .is_some_and(|e| e.starts_with("group 0, dependent substream 0:")),
            "{stats:?}"
        );
        assert!(dec.pending.is_empty());
    }

    /// The fill of a hybrid-transform coupling channel reaches the decoder
    /// of every substream of the programme: as the programme is told it,
    /// and [`AhtCouplingFill::Dolby`] where it is told nothing.
    #[test]
    fn every_substream_decoder_takes_the_fill_of_the_programme() {
        assert_eq!(
            ProgramDecoder::new(Options::default())
                .new_decoder()
                .aht_coupling_fill(),
            AhtCouplingFill::Dolby
        );
        for fill in [AhtCouplingFill::None, AhtCouplingFill::Dolby] {
            let config = ProgramConfig {
                aht_coupling_fill: fill,
                ..ProgramConfig::default()
            };
            let dec = ProgramDecoder::with_config(Options::default(), config);
            assert_eq!(dec.config().aht_coupling_fill, fill);
            assert_eq!(dec.new_decoder().aht_coupling_fill(), fill, "{fill:?}");
        }
    }

    /// A programme decoder that is given the frames its substreams' decoders
    /// would hand out.
    struct R21P1 {
        dec: ProgramDecoder,
        /// Whether the last frame of each substream was sound.
        sound: [bool; 8],
    }

    impl std::ops::Deref for R21P1 {
        type Target = ProgramDecoder;

        fn deref(&self) -> &ProgramDecoder {
            &self.dec
        }
    }

    impl std::ops::DerefMut for R21P1 {
        fn deref_mut(&mut self) -> &mut ProgramDecoder {
            &mut self.dec
        }
    }

    /// A decoder that may still leave `reserve` samples at 48 kHz silent.
    fn r21_p1_limited(reserve: u64, core_only: bool, layout: LayoutPolicy) -> R21P1 {
        let config = ProgramConfig {
            layout,
            ..ProgramConfig::default()
        };
        let allowance = SilenceAllowance {
            reserve: reserve * SilenceAllowance::sample(48_000),
            ..SilenceAllowance::new(core_only)
        };
        R21P1 {
            dec: ProgramDecoder::with_config(Options::default(), config)
                .with_silence_allowance(Some(allowance)),
            sound: [false; 8],
        }
    }

    /// Puts a group of an independent frame of `bytes` bytes and the dependent
    /// ones after it through the decoder, `true` a sound frame. Whether it is
    /// delivered.
    fn r21_p1_group(dec: &mut R21P1, bytes: u64, sound: &[bool]) -> Option<ProgramFrame> {
        let frames = sound.iter().enumerate().map(|(n, &sound)| {
            let stream_type = [StreamType::Independent, StreamType::Dependent][n.min(1)];
            Decoded {
                crc_ok: sound,
                concealed: !sound,
                crc_concealed: !sound,
                ..silence(stream_type)
            }
        });
        r21_p1_group_of(dec, bytes, 0, frames.collect())
    }

    fn r21_p1_group_of(
        dec: &mut R21P1,
        core_bytes: u64,
        leading_silence: u64,
        frames: Vec<Decoded>,
    ) -> Option<ProgramFrame> {
        let index = dec.next_group;
        dec.next_group += 1;
        let mut members = Vec::new();
        for (n, mut frame) in frames.into_iter().enumerate() {
            let slot = dec.slot_for((n.min(1) as u8, n.saturating_sub(1) as u8));
            if std::mem::replace(&mut dec.sound[slot], !frame.concealed) && frame.concealed {
                // the end of the sound
                for channel in &mut frame.pcm {
                    channel[128] = 1e-6;
                }
            }
            dec.subs[slot].ready.push_back((index, frame));
            members.push(slot);
        }
        dec.departures.insert(index, format!("of {index}"));
        dec.open = Some(GroupSlot {
            index,
            offset: index,
            unresolved_crc: false,
            undecoded_dependents: 0,
            undecoded_carrier_crc: None,
            departed_substreams: 1,
            leading_silence,
            leading_crc_frames: leading_silence / 1536,
            core_bytes,
            leading_bytes: 0,
            core: Some(members[0]),
            members,
        });
        dec.close_open_group().expect("nothing to flush fails");
        dec.pop()
    }

    /// The 4.002 seconds are a duration, whatever rate they are used at; what
    /// the bytes give is samples, and is used first.
    #[test]
    fn r21_p1_the_allowance_is_a_duration_and_samples() {
        let new = SilenceAllowance::new(false);
        for (rate, samples) in [
            (48_000, 192_096),
            (44_100, 176_488),
            (32_000, 128_064),
            (24_000, 96_048),
            (22_050, 88_244),
            (16_000, 64_032),
        ] {
            assert_eq!(new.fits(rate), samples, "{rate} Hz");
        }
        let mut left = SilenceAllowance { credit: 160, ..new };
        assert_eq!(left.spend(100, 48_000), 100);
        assert_eq!((left.credit, left.reserve), (60, new.reserve));
        assert_eq!(left.spend(60 + 32_016, 16_000), 60 + 32_016);
        assert_eq!((left.credit, left.reserve), (0, new.reserve / 2));
        // half of the 4.002 seconds, at another rate
        assert_eq!(left.spend(1 << 40, 48_000), 96_048);
        assert_eq!((left.fits(48_000), left.reserve), (0, 0));
    }

    /// The groups the allowance has no room for are not delivered, those that
    /// are keep one row of numbers, and the next one says what is missing.
    #[test]
    fn r21_p1_silence_past_the_allowance_is_left_out() {
        for layout in [LayoutPolicy::Fixed, LayoutPolicy::Follow] {
            let mut dec = r21_p1_limited(3 * 1536, false, layout);
            assert!(r21_p1_group(&mut dec, 0, &[true]).is_some());
            // and what is said of a group that never comes goes with those
            dec.departures.insert(0, "of one that is gone".to_string());
            let kept: Vec<bool> = (0..30)
                .map(|_| r21_p1_group(&mut dec, 8, &[false]).is_some())
                .collect();
            // three from the reserve, and one for each 1536 samples of 128
            let of_bytes = |n: usize| (n + 1) * 8 * 16 / 1536;
            let want: Vec<bool> = (0..30)
                .map(|n| n < 3 || of_bytes(n) > of_bytes(n - 1))
                .collect();
            assert_eq!(kept, want);
            assert_eq!(kept.iter().filter(|kept| **kept).count(), 5);
            let last = r21_p1_group(&mut dec, 2000, &[true]).expect("a sound group");
            assert_eq!(last.index, 6, "the groups delivered are numbered on");
            assert_eq!((last.groups_left_out, last.silence_left_out), (6, 6 * 1536));
            // of its own, and of the group right before it
            assert_eq!((last.departed_substreams, last.departed_left_out), (1, 1));
            assert_eq!(last.departure.as_deref(), Some("of 31"));
            assert_eq!(last.departure_left_out.as_deref(), Some("of 30"));
            assert!(dec.departures.is_empty(), "nothing is said of what is gone");
            assert_eq!(dec.stats().silence_left_out, 25 * 1536);
            assert_eq!(dec.stats().groups, 7);
            assert!(!dec.stats().is_clean());
            let after = r21_p1_group(&mut dec, 2000, &[true]).expect("a sound group");
            assert_eq!((after.index, after.groups_left_out), (7, 0));
            assert_eq!((after.silence_left_out, after.departed_left_out), (0, 0));
            assert_eq!(after.departure_left_out, None);
        }
    }

    /// Without an allowance every group comes out.
    #[test]
    fn r21_p1_silence_has_no_limit_by_default() {
        let mut dec = r21_p1_limited(0, false, LayoutPolicy::Fixed);
        dec.silence = None;
        assert!(dec.silence_allowance().is_none());
        for n in 0..200 {
            let frame = r21_p1_group(&mut dec, 8, &[false]).expect("every group");
            assert_eq!((frame.index, frame.groups_left_out), (n, 0));
        }
        assert!(dec.stats().is_clean());
    }

    /// Audio of a dependent substream keeps the group of a damaged core, and
    /// so does the overlap in the first concealed frame of each substream;
    /// where the core alone is delivered, only its own does.
    #[test]
    fn r21_p1_audio_that_is_delivered_keeps_its_group() {
        let groups = [
            [true, true],
            [false, true],
            [false, false],
            [false, false],
            [true, false],
            [false, false],
            [false, true],
            [false, false],
            [true, true],
        ];
        for (core_only, want) in [
            // the third has the overlap of the dependent substream, the sixth
            // of the core, the eighth of the dependent substream again
            (
                false,
                [true, true, true, false, true, true, true, true, true],
            ),
            (
                true,
                [true, true, false, false, true, true, false, false, true],
            ),
        ] {
            let mut dec = r21_p1_limited(0, core_only, LayoutPolicy::Fixed);
            let kept = groups.map(|sound| {
                let bytes = if sound[0] { 2000 } else { 8 };
                r21_p1_group(&mut dec, bytes, &sound).is_some()
            });
            assert_eq!(kept, want, "core only: {core_only}");
        }

        // a sound frame that does not fit its group is in no output, but it
        // ends in the frame after it
        let mut dec = r21_p1_limited(0, false, LayoutPolicy::Fixed);
        assert!(r21_p1_group(&mut dec, 2000, &[true, true]).is_some());
        let bad = Decoded {
            concealed: true,
            ..silence(StreamType::Independent)
        };
        let mut misaligned = silence(StreamType::Dependent);
        misaligned.header.blocks = 1;
        assert!(r21_p1_group_of(&mut dec, 0, 0, vec![bad, misaligned]).is_some());
        assert!(r21_p1_group(&mut dec, 0, &[false, false]).is_some());
        assert!(r21_p1_group(&mut dec, 0, &[false, false]).is_none());
    }

    /// The overlap keeps a group for as many samples as the run of sound
    /// cores before it pays for: 1536 for 96 bytes, once. Runs do not add up.
    #[test]
    fn r21_p1_a_run_of_sound_frames_pays_for_the_overlap() {
        let kept = |cores: &[u64]| {
            let mut dec = r21_p1_limited(0, false, LayoutPolicy::Fixed);
            let kept = cores.iter().map(|&bytes| {
                // no bytes: a concealed frame, which gives none
                r21_p1_group(&mut dec, bytes, &[bytes > 0]).is_some()
            });
            kept.collect::<Vec<_>>()
        };
        assert_eq!(kept(&[96, 0]), [true, true]);
        assert_eq!(kept(&[95, 0]), [true, false]);
        assert_eq!(kept(&[48, 48, 0]), [true, true, true]);
        assert_eq!(kept(&[95, 0, 95, 0]), [true, false, true, false]);
        assert_eq!(kept(&[2000, 0, 0]), [true, true, false]);

        // each of two substreams pays from the same run
        for (bytes, last) in [(192, true), (191, false)] {
            let mut dec = r21_p1_limited(0, false, LayoutPolicy::Fixed);
            assert!(r21_p1_group(&mut dec, bytes, &[true, true, true]).is_some());
            assert!(r21_p1_group(&mut dec, 0, &[false, false, true]).is_some());
            let third = r21_p1_group(&mut dec, 0, &[false, false, false]).is_some();
            assert!(third, "{bytes} bytes");
            assert!(r21_p1_group(&mut dec, 0, &[false, true]).is_some());
            let fourth = r21_p1_group(&mut dec, 0, &[false, false]).is_some();
            assert_eq!(fourth, last, "{bytes} bytes");
        }
    }

    /// Silence between a sound and the damaged frame after it: that one keeps
    /// no group, whether the silence is delivered, cut or left out.
    #[test]
    fn r21_p1_a_sound_does_not_end_behind_silence() {
        for (reserve, leading, kept) in [
            (0, 0, true),
            // delivered whole, and cut to nothing
            (1536, 1536, false),
            (0, 1536, false),
            // of one block
            (0, 256, false),
        ] {
            let mut dec = r21_p1_limited(reserve, false, LayoutPolicy::Fixed);
            assert!(r21_p1_group(&mut dec, 2000, &[true]).is_some());
            let end = silence(StreamType::Independent);
            let end = Decoded {
                concealed: true,
                ..end
            };
            let end = r21_p1_group_of(&mut dec, 0, leading, vec![end]);
            assert_eq!(end.is_some(), kept, "{leading} samples, {reserve}");
        }
        // the end of the dependent substream's sound, with and without a
        // group left out before it
        for (left_out, kept) in [(false, true), (true, false)] {
            let mut dec = r21_p1_limited(0, false, LayoutPolicy::Fixed);
            assert!(r21_p1_group(&mut dec, 2000, &[true, true]).is_some());
            assert!(r21_p1_group(&mut dec, 0, &[false, true]).is_some());
            if left_out {
                assert!(r21_p1_group(&mut dec, 0, &[false]).is_none());
            }
            let end = r21_p1_group(&mut dec, 0, &[false, false]);
            assert_eq!(end.is_some(), kept, "left out: {left_out}");
        }
    }

    /// A frame of a dependent substream with a channel of its own, over the
    /// front.
    fn r21_p1_top(sample: f32) -> Decoded {
        let h = header(1, false, StreamType::Dependent);
        Decoded {
            pcm: vec![vec![sample; h.samples()]],
            header: h,
            bsi: Bsi {
                chanmap: Some(0x0080),
                ..Bsi::default()
            },
            ..silence(StreamType::Dependent)
        }
    }

    /// A dependent substream whose channels the programme does not have keeps
    /// no group, unless the programme takes the channels of each group.
    #[test]
    fn r21_p1_channels_left_out_keep_no_group() {
        let bad = || Decoded {
            concealed: true,
            ..silence(StreamType::Independent)
        };
        for (layout, want) in [(LayoutPolicy::Fixed, false), (LayoutPolicy::Follow, true)] {
            let mut dec = r21_p1_limited(0, false, layout);
            assert!(r21_p1_group(&mut dec, 0, &[true]).is_some());
            for _ in 0..3 {
                let kept = r21_p1_group_of(&mut dec, 0, 0, vec![bad(), r21_p1_top(0.5)]);
                assert_eq!(kept.is_some(), want, "{layout:?}");
            }
            // and none of the groups left out has set the channels: each has
            // others than the programme
            let changes = dec.stats().layout_changes;
            assert_eq!(changes, if want { 0 } else { 3 }, "{layout:?}");
        }
    }

    /// What is asked of a concealed group is whether a sample of it that is
    /// delivered is not zero, however many frames after the sound it is.
    #[test]
    fn r21_p1_a_tail_is_what_is_not_zero() {
        let with = |core, dependent| {
            let mut frames = vec![silence(StreamType::Independent), r21_p1_top(dependent)];
            frames[0].pcm[4][1535] = core;
            for frame in &mut frames {
                frame.concealed = true;
            }
            frames
        };
        for (core_only, want) in [
            (false, [true, true, true, false, false]),
            (true, [true, true, false, false, false]),
        ] {
            let mut dec = r21_p1_limited(0, core_only, LayoutPolicy::Follow);
            assert!(r21_p1_group(&mut dec, 3 * 96, &[true]).is_some());
            // the overlap, and what is behind it
            let kept = [
                (0.0, 0.0),
                (-1e-30, 0.0),
                (0.0, 1e-30),
                (0.0, -0.0),
                (-0.0, 0.0),
            ]
            .map(|(core, dependent)| {
                r21_p1_group_of(&mut dec, 0, 0, with(core, dependent)).is_some()
            });
            assert_eq!(kept, want, "core only: {core_only}");
        }
    }

    /// The first group is delivered without room for it, and no other is: not
    /// that of the decoder that goes on with the allowance either.
    #[test]
    fn r21_p1_the_first_group_alone_is_free() {
        let mut dec = r21_p1_limited(1000, false, LayoutPolicy::Fixed);
        let first = r21_p1_group(&mut dec, 0, &[false]).expect("the first group");
        assert_eq!((first.leading_silence, first.silence_left_out), (0, 0));
        let left = dec.silence_allowance().unwrap();
        assert_eq!(left.fits(48_000), 0, "it takes what there is");
        assert!(r21_p1_group(&mut dec, 0, &[false]).is_none());
        let mut next = r21_p1_limited(0, false, LayoutPolicy::Fixed);
        next.silence = Some(left);
        assert!(r21_p1_group(&mut next, 0, &[false]).is_none());
    }

    /// The frames of a group left out are counted as those of any other. No
    /// caller sees its parts, so that the checksums that fail are counted too.
    #[test]
    fn r21_p1_a_group_left_out_counts_its_frames() {
        let frames = |crc_ok, crc_concealed, header_lost| {
            let bad = Decoded {
                concealed: true,
                crc_ok,
                crc_concealed,
                header_lost,
                ..silence(StreamType::Independent)
            };
            let mut misaligned = silence(StreamType::Dependent);
            misaligned.header.blocks = 1;
            vec![bad, misaligned]
        };
        let mut dec = r21_p1_limited(0, false, LayoutPolicy::Fixed);
        assert!(r21_p1_group(&mut dec, 0, &[true]).is_some());
        for (crc_ok, withheld, lost) in [
            (true, false, false),
            (false, true, false),
            (false, false, false),
            (false, true, true),
        ] {
            assert!(r21_p1_group_of(&mut dec, 0, 0, frames(crc_ok, withheld, lost)).is_none());
        }
        let stats = dec.stats();
        assert_eq!((stats.misaligned, stats.dependent_dropped), (4, 4));
        assert_eq!((stats.groups, stats.silence_left_out), (1, 4 * 1536));
        assert!(stats.first_error.is_some(), "{stats:?}");
        assert_eq!(
            stats.undecoded_crc_failures.iter().collect::<Vec<_>>(),
            [(&(0, 0), &2)]
        );
    }

    /// The silence before a group is cut to what fits. A group that does not
    /// fit leaves it, and the count of frames in it, to the next one, which
    /// does not pay for it again; at the end of the stream there is none, and
    /// it is left out too.
    #[test]
    fn r21_p1_the_silence_before_a_group_is_cut_to_what_fits() {
        let bad = || Decoded {
            concealed: true,
            ..silence(StreamType::Independent)
        };
        let begun = |reserve| {
            let mut dec = r21_p1_limited(reserve, false, LayoutPolicy::Fixed);
            assert!(r21_p1_group(&mut dec, 0, &[true]).is_some());
            dec
        };
        let left = |dec: &R21P1| dec.silence_allowance().unwrap().fits(48_000);
        let mut dec = begun(2000);
        assert!(r21_p1_group_of(&mut dec, 0, 1536, vec![bad()]).is_none());
        assert_eq!((left(&dec), dec.stats().silence_left_out), (464, 1536));
        // the second has more, of which some fits, and hands on both
        assert!(r21_p1_group_of(&mut dec, 0, 1536, vec![bad()]).is_none());
        assert_eq!(left(&dec), 0);
        let next = r21_p1_group(&mut dec, 0, &[true]).expect("a sound group");
        assert_eq!((next.index, next.leading_silence), (1, 2000));
        assert_eq!((next.leading_crc_frames, next.groups_left_out), (2, 2));
        let gone = 2 * 1536 + 1072;
        assert_eq!(next.silence_left_out, gone);
        assert_eq!(dec.stats().silence_left_out, gone);
        let after = r21_p1_group(&mut dec, 0, &[true]).expect("a sound group");
        assert_eq!((after.leading_silence, after.silence_left_out), (0, 0));

        // that of the first group is cut too
        let mut dec = r21_p1_limited(2000, false, LayoutPolicy::Fixed);
        let first = r21_p1_group_of(&mut dec, 0, 3072, vec![bad()]).expect("the first group");
        assert_eq!(
            (first.leading_silence, first.silence_left_out),
            (2000, 1072)
        );

        let mut dec = begun(2000);
        assert!(r21_p1_group_of(&mut dec, 0, 1536, vec![bad()]).is_none());
        assert_eq!(dec.stats().silence_left_out, 1536);
        dec.finished = true;
        assert!(dec.pop().is_none());
        assert_eq!(dec.stats().silence_left_out, 2 * 1536);
        assert!(dec.pop().is_none());
        assert_eq!(dec.stats().silence_left_out, 2 * 1536, "counted once");
    }
}
