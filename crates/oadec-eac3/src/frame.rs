//! Syncframe parsing and transform-coefficient reconstruction.
//!
//! One pass over the frame follows the syntax of clause 4.3 (AC-3) or clause
//! E.1.2 (Enhanced AC-3): the audio frame header, then every audio block with
//! its side information, bit allocation and mantissas. Coupling, spectral
//! extension and rematrixing are undone here, so the output of a block is one
//! array of 256 transform coefficients per coded channel, ready for the
//! inverse transform. Skip fields are captured byte for byte because JOC
//! streams carry their EMDF metadata there.

use oadec_bits::BitReader;

use crate::bitalloc::{self, AllocParams, DeltaBa};
use crate::breach::{Breach, BreachKind};
use crate::bsi::Bsi;
use crate::dither::Dither;
use crate::error::{Eac3Error, Result};
use crate::fixed::{self, floor15};
use crate::header::{FrameHeader, StreamType, Syntax};
use crate::tables::{
    DEFAULT_CPL_BAND_STRUCT, DEFAULT_ECPL_BAND_STRUCT, DEFAULT_SPX_BAND_STRUCT, ECPL_AMP_EXP,
    ECPL_AMP_MANT, ECPL_SUBBAND_TABLE, EXP_D15, EXP_D25, EXP_REUSE, FRAME_EXP_STRATEGY,
    GAQ_REMAP_A_G1, GAQ_REMAP_G2, GAQ_REMAP_G4, HEBAP_BITS, QUANT_BITS, QUANT3, QUANT5, QUANT7,
    QUANT11, QUANT15, SPX_ATTEN, SPX_BAND_TABLE,
};
use crate::vq;

/// Transform coefficients per block and channel.
pub const N: usize = 256;
/// Most full-bandwidth channels a substream carries.
pub const MAX_FBW: usize = 5;
/// Most audio blocks in a syncframe.
pub const MAX_BLOCKS: usize = 6;
/// Index of the coupling channel in the per-channel arrays.
const CPL: usize = 5;
/// Index of the LFE channel in the per-channel arrays.
const LFE: usize = 6;
/// Number of per-channel slots (five fbw, coupling, LFE).
const NCH: usize = 7;

/// The linear amplitude of an `ecplamp` code (ATSC A/52:2018 table E3.10):
/// `ecplampmanttab / 32` shifted down by `ecplampexptab`, and code 31 is
/// minus infinity.
#[must_use]
pub fn ecpl_amplitude(code: u8) -> f64 {
    let i = usize::from(code);
    if i >= 31 {
        return 0.0;
    }
    f64::from(ECPL_AMP_MANT[i]) / 32.0 / f64::from(1u32 << ECPL_AMP_EXP[i])
}

/// What a decoder draws for one substream: the dither of the mantissas
/// without bits and the noise of spectral extension, which are the sequences
/// Dolby's decoder draws ([`crate::dither`]), and the noise of enhanced
/// coupling, which is this decoder's own (the standard leaves every one of
/// them to the implementation).
#[derive(Debug, Clone)]
pub struct Noise {
    state: u32,
    /// The dither of the mantissas without bits.
    pub dither: Dither,
}

impl Default for Noise {
    fn default() -> Self {
        Self::new(0x2545_F491)
    }
}

impl Noise {
    /// A source whose own noise is seeded with `seed`. The dither starts
    /// where it starts for every stream.
    #[must_use]
    pub const fn new(seed: u32) -> Self {
        Self {
            state: seed,
            dither: Dither::new(),
        }
    }

    #[inline]
    fn next_u32(&mut self) -> u32 {
        // xorshift32
        let mut x = self.state;
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        self.state = x;
        x
    }

    /// Uniform in `[-1, 1)`.
    #[inline]
    pub fn uniform(&mut self) -> f64 {
        f64::from(self.next_u32() as i32) / 2_147_483_648.0
    }

    /// Zero-mean, unit-variance noise. A decode does not draw it: the noise of
    /// spectral extension comes from [`Dither::spx`].
    #[inline]
    pub fn unit(&mut self) -> f64 {
        self.uniform() * 3f64.sqrt()
    }
}

/// The 16 bits that end 18 bits before the end of a frame: what stands
/// before `auxdatae`, the bit after it and the CRC. Dolby's decoder seeds the
/// dither of a frame of an independent E-AC-3 substream from them
/// ([`crate::dither`]).
fn tail_word(frame: &[u8]) -> Option<u16> {
    let last = frame.len().checked_sub(5)?;
    let tail = frame[last..]
        .iter()
        .fold(0u64, |acc, &byte| acc << 8 | u64::from(byte));
    Some(((tail >> 18) & 0xFFFF) as u16)
}

/// Whether a frame starts its dither anew from its own tail word. A frame of
/// an independent E-AC-3 substream does; an AC-3 frame and a frame of a
/// dependent substream go on from the frame before ([`crate::dither`]). A
/// substream converted from AC-3 is an independent one and is taken as one:
/// no stream at hand has it, so that is not measured.
fn seeds_its_dither(header: &FrameHeader) -> bool {
    header.syntax == Syntax::Eac3 && header.stream_type != StreamType::Dependent
}

/// Which coding tools a frame used; the sum over a stream is the coverage
/// table of the evidence report.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Coverage {
    pub coupling: bool,
    pub enhanced_coupling: bool,
    pub spectral_extension: bool,
    pub aht: bool,
    pub transient_pre_noise: bool,
    pub block_switching: bool,
    pub dither: bool,
    pub delta_allocation: bool,
    pub skip_fields: bool,
    pub rematrixing: bool,
    /// A mantissa was read from a code above the range of its quantiser,
    /// which the standard gives no meaning, and decoded as Dolby's decoder
    /// decodes it (`Parser::mantissa_code`).
    pub mantissa_code_above_range: bool,
}

/// Options of the frame parser.
#[derive(Debug, Clone, Copy)]
pub struct Options {
    /// Substitute dither for zero-bit mantissas (clause 6.3.4); off gives
    /// zeros, which makes the output deterministic.
    pub dither: bool,
    /// Apply transient pre-noise processing (clause E.3.7). ATSC A/52:2018
    /// says the reference decoder shall; off is for measuring the difference.
    pub tpnp: bool,
    /// Decode enhanced coupling with the full complex process of ATSC
    /// A/52:2018 clause E.3.5.5 (carrier reconstruction, angle rotation,
    /// chaos de-correlation) instead of the amplitude-only process of ETSI
    /// TS 102 366 V1.4.1 clause E.2.5.5.
    ///
    /// The amplitude-only reading is the default because it is what Dolby
    /// ships: both the Dolby Encoding Engine's decoder and the Dolby
    /// Reference Player return bit-identical audio whether the angle and
    /// chaos fields carry zeros or a full spread of values. See
    /// `docs/eac3.md`.
    pub ecpl_full: bool,
    /// Keep the side information of every block ([`Block::info`]). A decode
    /// reads none of it; the tools that inspect or rewrite a frame do. It is
    /// some twenty vectors a block, so it is made only where it is asked
    /// for.
    pub block_info: bool,
    /// Make the samples of every frame. A caller that reads what a stream
    /// says and does not listen to it turns this off: the decoder hands out
    /// the frames it would, in the calls it would, with their channels and
    /// no samples in them, and does not run the transform. Of an E-AC-3
    /// frame it does not work out the coefficients either. The parses of
    /// [`Frame`] do, whatever this says; [`Frame::inspect`] does not.
    pub samples: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            dither: true,
            tpnp: true,
            ecpl_full: false,
            block_info: false,
            samples: true,
        }
    }
}

/// What a coefficient without bits (`hebap` 0) of a coupling channel coded
/// with the adaptive hybrid transform gives the channels coupled to it.
///
/// Annex E gives such a coefficient no value: the transform across the six
/// blocks has nothing to give it, and a decode as the standard has it leaves
/// it at zero. Dolby's Reference Player 4.3 puts a value there, which was
/// read off its decodes (`docs/eac3.md`). Which of the two a decode takes is
/// the caller's choice ([`crate::Decoder::set_aht_coupling_fill`]); Dolby's
/// is the default.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum AhtCouplingFill {
    /// Zero, and nothing drawn: the decode as the standard has it.
    None,
    /// As Dolby's decoder was measured to fill it: in each coupled channel
    /// that asks for dither, block by block, the next draw of the channel's
    /// coupled dither state for each such coefficient in rising order, of
    /// the size of the hybrid transform's own dither
    /// ([`crate::dither::Dither::coupled_hybrid`]), times the coupling
    /// channel's exponent and the channel's coordinate. Not with enhanced
    /// coupling, which was not measured, and nothing with the dither off.
    #[default]
    Dolby,
}

/// Side information of one audio block, kept for inspection and evidence.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct BlockInfo {
    pub dithflag: Vec<bool>,
    pub cplinu: bool,
    pub ecplinu: bool,
    pub chincpl: Vec<bool>,
    pub cplbegf: i32,
    pub cplendf: i32,
    pub ncplbnd: usize,
    pub phsflginu: bool,
    pub spxinu: bool,
    pub chinspx: Vec<bool>,
    pub spx_begin: usize,
    pub spx_end: usize,
    pub nspxbnds: usize,
    pub chexpstr: Vec<u8>,
    pub cplexpstr: u8,
    pub lfeexpstr: u8,
    pub endmant: Vec<usize>,
    pub csnroffst: u8,
    pub fsnroffst: Vec<u8>,
    pub fgaincod: Vec<u8>,
    pub deltbae: Vec<u8>,
    pub rematflg: Vec<bool>,
    pub skip_len: usize,
    /// Bit position of the block's `skiple` (E-AC-3): where it was read, or,
    /// when `skipflde` is 0 and it was not, where it would have been read.
    /// `None` for AC-3.
    pub skip_flag_bit: Option<usize>,
    /// Bit position of `ecplinu`, when the block carries a coupling strategy
    /// and the syntax is E-AC-3.
    pub ecplinu_bit: Option<usize>,
    /// Bit span of the coupling strategy from `cplbegf` to the end of the
    /// band structure, when the block carries one.
    pub cpl_strategy_span: Option<(usize, usize)>,
    /// Bit span of the coupling coordinates, when the block has coupling.
    pub cpl_coord_span: Option<(usize, usize)>,
    /// Bit position after the block.
    pub end_bit: usize,
    /// Exponents and bit allocation pointers per coded channel (fbw, then LFE).
    pub exps: Vec<Vec<u8>>,
    pub bap: Vec<Vec<u8>>,
}

/// One coupled channel's enhanced coupling coordinates for one block
/// (ATSC A/52:2018 clause E.3.5.4), one entry per enhanced coupling band.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct EcplChannel {
    /// `ecplamp`, code 31 meaning minus infinity.
    pub amp: Vec<u8>,
    /// `ecplangle`; zero for the first coupled channel, which sends none.
    pub angle: Vec<u8>,
    /// `ecplchaos`; zero for the first coupled channel, which sends none.
    pub chaos: Vec<u8>,
    /// `ecpltrans`: a transient is present, so the de-correlation draws a
    /// fresh random value per band per block instead of a fixed one per bin.
    pub transient: bool,
}

/// The enhanced coupling of one audio block (ATSC A/52:2018 clause E.3.5.5).
///
/// ETSI TS 102 366 V1.4.1 describes only a real-valued amplitude scaling and
/// marks the angle and chaos fields "reserved"; V1.2.1 of the same document
/// and both ATSC editions carry the full complex process. See `docs/eac3.md`.
#[derive(Debug, Clone, PartialEq)]
pub struct EcplBlock {
    /// First and one-past-last transform bin of the coupling region.
    pub start: usize,
    pub end: usize,
    /// The `necplbnd` bands as `(first_bin, end_bin)`, partitioning
    /// `start..end`.
    pub bands: Vec<(usize, usize)>,
    /// `ecplangleintrp`: interpolate bin angles between band centres.
    pub angle_interp: bool,
    /// Index of the first coupled channel, which carries no angle or chaos.
    pub first_ch: usize,
    /// One entry per full-bandwidth channel, `None` when not coupled.
    pub chans: Vec<Option<EcplChannel>>,
    /// The enhanced coupling channel's transform coefficients, zero outside
    /// `start..end`.
    pub coeffs: [f64; N],
}

impl EcplBlock {
    /// The block the parser builds from the syntax elements of clause
    /// E.3.3: `ecpl_begin_subbnd`, `ecpl_end_subbnd`, `ecplbndstrc` (entries
    /// below `max(9, begin + 1)` are ignored, as the syntax never sends
    /// them), `ecplangleintrp`, the coupled channels and the coefficients.
    /// The parser and the reference test share it, so the band layout is
    /// held against the reference too.
    ///
    /// # Errors
    ///
    /// [`crate::Eac3Error::Syntax`] when `begin >= end` or `end` is past
    /// the sub-band table, or no channel is coupled.
    #[doc(hidden)]
    pub fn from_syntax(
        begin: usize,
        end: usize,
        bndstrc: &[bool; 22],
        angle_interp: bool,
        chans: Vec<Option<EcplChannel>>,
        coeffs: [f64; N],
    ) -> crate::Result<Self> {
        if begin >= end || end >= ECPL_SUBBAND_TABLE.len() {
            return Err(Eac3Error::Syntax("enhanced coupling region out of range"));
        }
        let Some(first_ch) = chans.iter().position(Option::is_some) else {
            return Err(Eac3Error::Syntax(
                "enhanced coupling with no coupled channel",
            ));
        };
        Ok(Self {
            start: usize::from(ECPL_SUBBAND_TABLE[begin]),
            end: usize::from(ECPL_SUBBAND_TABLE[end]),
            bands: ecpl_band_layout(begin, end, bndstrc),
            angle_interp,
            first_ch,
            chans,
            coeffs,
        })
    }
}

/// The `(first_bin, end_bin)` of every enhanced coupling band of the region
/// `begin..end` in sub-bands (clause E.3.5.5.2). A sub-band joins the band
/// before it where `ecplbndstrc` says so, except up to and including
/// `max(begin, 8)`: the syntax never sends those bits, so they are zero
/// whatever `bndstrc` holds there.
fn ecpl_band_layout(begin: usize, end: usize, bndstrc: &[bool; 22]) -> Vec<(usize, usize)> {
    let floor = begin.max(8);
    let mut starts: Vec<usize> = (begin..end)
        .filter(|&sbnd| !(sbnd > floor && bndstrc[sbnd]))
        .map(|sbnd| usize::from(ECPL_SUBBAND_TABLE[sbnd]))
        .collect();
    starts.push(usize::from(ECPL_SUBBAND_TABLE[end]));
    starts.windows(2).map(|w| (w[0], w[1])).collect()
}

/// One channel's transient pre-noise processing for one frame
/// (ATSC A/52:2018 clause E.3.7).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Transient {
    /// `transprocloc * 4`: samples after the frame's first output sample.
    /// May exceed the frame length, that is, point into the next frame.
    pub loc: usize,
    /// `transproclen`: the time scaling length in samples.
    pub len: usize,
}

/// The reconstructed transform coefficients of one audio block.
#[derive(Debug, Clone)]
pub struct Block {
    /// One array per coded channel: the full-bandwidth channels in coded
    /// order, then the LFE when present.
    pub coeffs: Vec<[f64; N]>,
    /// Block switch flag per full-bandwidth channel (the LFE never switches).
    pub blksw: Vec<bool>,
    /// The side information the block was decoded with, where
    /// [`Options::block_info`] asked for it.
    pub info: Option<BlockInfo>,
    /// Enhanced coupling of this block. While it is `Some`, the coupled
    /// channels' `coeffs` are still zero over `start..end`: the synthesis
    /// needs the following block and runs in `crate::ecpl`.
    pub ecpl: Option<Box<EcplBlock>>,
    /// The coupling the block is decoded with, `None` when it has none. It
    /// is kept for every block, whatever [`Options::block_info`] says, since
    /// the decorrelation of the coupled channels reads it
    /// (`crate::decorr`); it holds no vector.
    pub coupling: Option<Coupling>,
}

/// What one audio block's coupling is: the coupled bins, how they fall into
/// sub-bands and bands, which channels take part, and how the coupling
/// channel was coded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Coupling {
    /// First and one-past-last coupled transform bin (`cplstrt` and `cplend`
    /// of clause 7.4.2, or the region of enhanced coupling).
    pub start: usize,
    pub end: usize,
    /// Bit `ch` set: the full-bandwidth channel `ch`, in coded order, is in
    /// coupling (`chincpl`).
    pub channels: u8,
    /// Bit `s` set: coupling sub-band `s` is joined to the band of the
    /// sub-band before it (`cplbndstrc`). Bit 0 is never set. Zero under
    /// enhanced coupling, whose bands are not sub-bands of twelve bins.
    pub band_structure: u32,
    /// The block uses enhanced coupling (`ecplinu`).
    pub enhanced: bool,
    /// The coupling channel's mantissas are coded with the hybrid transform
    /// (`cplahtinu`, clause E.2.4).
    pub aht: bool,
}

impl Coupling {
    /// Width of a coupling sub-band in transform bins (clause 7.4.2).
    pub const SUB_BAND: usize = 12;

    /// Whether the full-bandwidth channel `ch` is in coupling.
    #[must_use]
    pub fn is_coupled(&self, ch: usize) -> bool {
        ch < 8 && self.channels & (1 << ch) != 0
    }

    /// Number of coupling sub-bands of twelve bins, zero under enhanced
    /// coupling.
    #[must_use]
    pub fn sub_bands(&self) -> usize {
        if self.enhanced {
            0
        } else {
            (self.end - self.start) / Self::SUB_BAND
        }
    }

    /// The bins of coupling sub-band `s`.
    #[must_use]
    pub fn sub_band(&self, s: usize) -> std::ops::Range<usize> {
        let first = self.start + s * Self::SUB_BAND;
        first..first + Self::SUB_BAND
    }
}

/// A parsed syncframe.
#[derive(Debug, Clone)]
pub struct Frame {
    pub header: FrameHeader,
    pub bsi: Bsi,
    pub blocks: Vec<Block>,
    /// The skip field bytes of each block (empty when none).
    pub skip_fields: Vec<Vec<u8>>,
    /// Bit offset in the frame at which each of `skip_fields` starts, so a
    /// tool can reach back into the frame and rewrite what it found there.
    pub skip_bits: Vec<usize>,
    /// Bit position of `skipflde` in `audfrm` (E-AC-3); `None` for AC-3.
    pub skipflde_bit: Option<usize>,
    pub coverage: Coverage,
    /// Bit position after the last audio block.
    pub end_bit: usize,
    /// Whether the frame CRC (`crc2`, and `crc1` for AC-3) checks.
    pub crc_ok: bool,
    /// Transient pre-noise processing per full-bandwidth channel, in coded
    /// order (clause E.3.7); empty when the frame signals none.
    pub transproc: Vec<Option<Transient>>,
    /// The audio blocks ended inside the 18 bits the frame tail needs, which
    /// is out of spec. The frame is still decoded; see `docs/eac3.md`.
    pub tail_overrun: bool,
    /// The auxiliary data user bits of clause 4.4.4, packed from the first of
    /// them. Annex H names `auxdata` as a place an EMDF container may be
    /// carried, next to the skip fields.
    pub auxdata: Vec<u8>,
    /// `auxdatae` was set but `auxdatal` claimed more bits than lie between the
    /// audio blocks and the frame tail.
    pub auxdata_overrun: bool,
    /// What the syntax breaks of the constraints the standard puts on an
    /// encoder, in the order it was read; empty for a frame that breaks none
    /// ([`crate::breach`]).
    pub breaches: Vec<Breach>,
}

/// CRC-16 with the generator `x^16 + x^15 + x^2 + 1` of clause 6.10.1.
pub const CRC16: oadec_bits::Crc16 = oadec_bits::Crc16::new(0x8005);

/// Checks the CRC words of a whole syncframe (sync word excluded).
#[must_use]
pub fn crc_ok(frame: &[u8], header: &FrameHeader) -> bool {
    let body = &frame[2..header.frame_bytes.min(frame.len())];
    if CRC16.update_bytes(0, body) != 0 {
        return false;
    }
    if header.syntax == Syntax::Ac3 {
        let words = header.frame_bytes / 2;
        let five_eighths = (words >> 1) + (words >> 3);
        let first = &frame[2..five_eighths * 2];
        if CRC16.update_bytes(0, first) != 0 {
            return false;
        }
    }
    true
}

#[derive(Debug, Clone, Copy, Default)]
struct Grouped {
    vals: [f64; 3],
    left: usize,
}

/// Mantissa reader state of one block: the shared groups of 3-, 5- and
/// 11-level mantissas (clause 6.3.5).
#[derive(Debug, Default)]
struct Mantissas {
    b1: Grouped,
    b2: Grouped,
    b4: Grouped,
}

const EXP_SCALE: [f64; 25] = {
    let mut t = [0.0f64; 25];
    let mut i = 0;
    while i < 25 {
        t[i] = 1.0 / (1u64 << i) as f64;
        i += 1;
    }
    t
};

struct Parser<'a> {
    r: BitReader<'a>,
    h: &'a FrameHeader,
    eac3: bool,
    nf: usize,
    blocks: usize,
    lfe: bool,
    opts: Options,
    coverage: Coverage,
    // ---- audio frame (E-AC-3) ----
    expstre: bool,
    ahte: bool,
    snroffststr: u8,
    blkswe: bool,
    dithflage: bool,
    bamode: bool,
    frmfgaincode: bool,
    dbaflde: bool,
    skipflde: bool,
    /// Bit position of `skipflde`, once `audfrm` is read.
    skipflde_bit: Option<usize>,
    /// Bit position of the current block's `skiple`, read or not (E-AC-3).
    skip_flag_bit: Option<usize>,
    cplstre: [bool; MAX_BLOCKS],
    cplinu: [bool; MAX_BLOCKS],
    cplexpstr: [u8; MAX_BLOCKS],
    chexpstr: [[u8; MAX_FBW]; MAX_BLOCKS],
    lfeexpstr: [u8; MAX_BLOCKS],
    /// AHT in use per channel slot: 0 no, 1 yes (mantissas not yet read), -1 read.
    ahtinu: [i8; NCH],
    frmcsnroffst: u8,
    frmfsnroffst: u8,
    firstspxcos: [bool; MAX_FBW],
    firstcplcos: [bool; MAX_FBW],
    firstcplleak: bool,
    spxatten: [Option<u8>; MAX_FBW],
    /// Transient pre-noise processing per channel (clause E.3.7).
    transproc: [Option<Transient>; MAX_FBW],
    // ---- block state ----
    blksw: [bool; MAX_FBW],
    dithflag: [bool; MAX_FBW],
    spxinu: bool,
    chinspx: [bool; MAX_FBW],
    spxstrtf: usize,
    spx_begin: usize,
    spx_end: usize,
    spxbndstrc: [bool; 17],
    spx_bands_known: bool,
    nspxbnds: usize,
    spxbndsz: [usize; 17],
    spxco: [[f64; 17]; MAX_FBW],
    nblend: [[f64; 17]; MAX_FBW],
    sblend: [[f64; 17]; MAX_FBW],
    ecplinu: bool,
    chincpl: [bool; MAX_FBW],
    phsflginu: bool,
    cplbegf: i32,
    cplendf: i32,
    cplbndstrc: [bool; 18],
    cpl_bands_known: bool,
    ncplsubnd: usize,
    ncplbnd: usize,
    cplstrt: usize,
    cplend: usize,
    /// Coupling coordinate per channel and coupling sub-band.
    cplco: [[f64; 18]; MAX_FBW],
    phsflg: [bool; 18],
    ecplbegf: u32,
    ecpl_begin: usize,
    ecpl_end: usize,
    ecplbndstrc: [bool; 22],
    ecpl_bands_known: bool,
    necplbnd: usize,
    /// First bin of each enhanced coupling band, `necplbnd + 1` entries.
    ecplbnd_start: [usize; 23],
    ecplangleintrp: bool,
    /// Enhanced coupling coordinates per channel and band; held across
    /// blocks until retransmitted (clause E.3.5.4).
    ecplamp: [[u8; 22]; MAX_FBW],
    ecplangle: [[u8; 22]; MAX_FBW],
    ecplchaos: [[u8; 22]; MAX_FBW],
    ecpltrans: [bool; MAX_FBW],
    ecplinu_bit: Option<usize>,
    cpl_strategy_span: Option<(usize, usize)>,
    cpl_coord_span: Option<(usize, usize)>,
    rematflg: [bool; 4],
    nrematbd: usize,
    chbwcod: [u8; MAX_FBW],
    endmant: [usize; MAX_FBW],
    exps: [[u8; N]; NCH],
    alloc: AllocParams,
    csnroffst: u8,
    fsnroffst: [u8; NCH],
    fgaincod: [u8; NCH],
    cplfleak: u8,
    cplsleak: u8,
    deltbae: [u8; NCH],
    dba: [DeltaBa; NCH],
    /// Whether a delta bit allocation is in force for each slot, which is
    /// not what its last `deltbae` says: see [`delta_in_force`].
    dba_in_force: [bool; NCH],
    bap: [[u8; N]; NCH],
    /// The allocation each slot was last given, with what it was computed
    /// from: a block that allocates from the same is given it again.
    allocated: [bitalloc::Allocation; NCH],
    /// AHT: the six blocks of pre-IDCT mantissas per channel slot, in units
    /// of `2^-15` and without their exponent.
    pre_mant: Vec<Vec<[i32; N]>>,
    /// The coefficients `pre_mant` was read for, first and end.
    aht_span: [(usize, usize); NCH],
    /// The coefficients of each hybrid-transform channel that got no bits,
    /// in order: they take their dither block by block.
    aht_bare: Vec<Vec<usize>>,
    /// What the coefficients without bits of a hybrid-transform coupling
    /// channel give the coupled channels.
    fill: AhtCouplingFill,
    // ---- outputs ----
    out_blocks: Vec<Block>,
    skip_fields: Vec<Vec<u8>>,
    skip_bits: Vec<usize>,
    // ---- what the syntax breaks of the constraints (`crate::breach`) ----
    breaches: Vec<Breach>,
    /// The end mantissa each channel's exponents were last sent for, in
    /// this frame.
    exp_end: [Option<usize>; MAX_FBW],
    /// The coupling range the coupling exponents were last sent for.
    cpl_exp_range: Option<(usize, usize)>,
    /// A block of this frame sent rematrixing flags (`nrematbd` holds
    /// their number).
    remat_sent: bool,
    /// A block of this frame sent fast gain codes (E-AC-3 `fgaincode`).
    fgaincode_sent: bool,
    /// AC-3: where block 1 ended, and where the mantissas of block 5 began.
    crc1_marks: (Option<usize>, Option<usize>),
}

fn nchgrps(expstr: u8, endmant: usize) -> usize {
    match expstr {
        EXP_D15 => (endmant - 1) / 3,
        EXP_D25 => (endmant - 1 + 3) / 6,
        _ => (endmant - 1 + 9) / 12,
    }
}

fn grpsize(expstr: u8) -> usize {
    match expstr {
        EXP_D15 => 1,
        EXP_D25 => 2,
        _ => 4,
    }
}

impl<'a> Parser<'a> {
    fn new(frame: &'a [u8], h: &'a FrameHeader, opts: Options) -> Self {
        let nf = h.nfchans();
        Self {
            r: BitReader::new(frame),
            h,
            eac3: h.syntax == Syntax::Eac3,
            nf,
            blocks: usize::from(h.blocks),
            lfe: h.lfeon,
            opts,
            coverage: Coverage::default(),
            expstre: true,
            ahte: false,
            snroffststr: 0,
            blkswe: true,
            dithflage: true,
            bamode: true,
            frmfgaincode: true,
            dbaflde: true,
            skipflde: true,
            skipflde_bit: None,
            skip_flag_bit: None,
            cplstre: [false; MAX_BLOCKS],
            cplinu: [false; MAX_BLOCKS],
            cplexpstr: [EXP_REUSE; MAX_BLOCKS],
            chexpstr: [[EXP_REUSE; MAX_FBW]; MAX_BLOCKS],
            lfeexpstr: [EXP_REUSE; MAX_BLOCKS],
            ahtinu: [0; NCH],
            frmcsnroffst: 0,
            frmfsnroffst: 0,
            firstspxcos: [true; MAX_FBW],
            firstcplcos: [true; MAX_FBW],
            firstcplleak: true,
            spxatten: [None; MAX_FBW],
            transproc: [None; MAX_FBW],
            blksw: [false; MAX_FBW],
            dithflag: [true; MAX_FBW],
            spxinu: false,
            chinspx: [false; MAX_FBW],
            spxstrtf: 0,
            spx_begin: 0,
            spx_end: 0,
            spxbndstrc: [false; 17],
            spx_bands_known: false,
            nspxbnds: 0,
            spxbndsz: [0; 17],
            spxco: [[0.0; 17]; MAX_FBW],
            nblend: [[0.0; 17]; MAX_FBW],
            sblend: [[0.0; 17]; MAX_FBW],
            ecplinu: false,
            chincpl: [false; MAX_FBW],
            phsflginu: false,
            cplbegf: 0,
            cplendf: 0,
            cplbndstrc: [false; 18],
            cpl_bands_known: false,
            ncplsubnd: 0,
            ncplbnd: 0,
            cplstrt: 0,
            cplend: 0,
            cplco: [[0.0; 18]; MAX_FBW],
            phsflg: [false; 18],
            ecplbegf: 0,
            ecpl_begin: 0,
            ecpl_end: 0,
            ecplbndstrc: [false; 22],
            ecpl_bands_known: false,
            necplbnd: 0,
            ecplbnd_start: [0; 23],
            ecplangleintrp: false,
            ecplamp: [[0; 22]; MAX_FBW],
            ecplangle: [[0; 22]; MAX_FBW],
            ecplchaos: [[0; 22]; MAX_FBW],
            ecpltrans: [false; MAX_FBW],
            ecplinu_bit: None,
            cpl_strategy_span: None,
            cpl_coord_span: None,
            rematflg: [false; 4],
            nrematbd: 0,
            chbwcod: [0; MAX_FBW],
            endmant: [0; MAX_FBW],
            exps: [[0; N]; NCH],
            alloc: AllocParams::from_codes(2, 1, 1, 2, 7, hth_index(h)),
            csnroffst: 0,
            fsnroffst: [0; NCH],
            fgaincod: [4; NCH],
            cplfleak: 0,
            cplsleak: 0,
            deltbae: [2; NCH],
            dba: Default::default(),
            dba_in_force: [false; NCH],
            bap: [[0; N]; NCH],
            allocated: std::array::from_fn(|_| bitalloc::Allocation::new()),
            pre_mant: Vec::new(),
            aht_span: [(0, 0); NCH],
            aht_bare: Vec::new(),
            fill: AhtCouplingFill::None,
            out_blocks: Vec::with_capacity(usize::from(h.blocks)),
            skip_fields: Vec::with_capacity(usize::from(h.blocks)),
            skip_bits: Vec::with_capacity(usize::from(h.blocks)),
            breaches: Vec::new(),
            exp_end: [None; MAX_FBW],
            cpl_exp_range: None,
            remat_sent: false,
            fgaincode_sent: false,
            crc1_marks: (None, None),
        }
    }

    fn bit(&mut self) -> Result<bool> {
        Ok(self.r.read_bool()?)
    }

    fn bits(&mut self, n: u32) -> Result<u32> {
        Ok(self.r.read(n)?)
    }

    /// What a delta bit allocation code breaks (clauses 4.4.3.48 and
    /// 4.4.3.49): "reuse" (0) where nothing comes before it, `first` being
    /// whether that is so for the channel; the reserved code (3) anywhere.
    /// `ch` is `None` for the coupling channel.
    fn check_delta(&mut self, blk: usize, ch: Option<usize>, code: u8, first: bool, bit: usize) {
        let element = if ch.is_some() {
            "deltbae"
        } else {
            "cpldeltbae"
        };
        if code == 0 && first {
            self.breach(BreachKind::ParameterReuse, Some(blk), element, ch, bit);
        } else if code == 3 {
            self.breach(BreachKind::DeltaReserved, Some(blk), element, ch, bit);
        }
    }

    /// Whether the delta bit allocation segments just read for channel `ch`
    /// (`None`: the coupling channel), which begin at `bit`, stay inside
    /// the fifty bands of the masking curve: clause 6.2.2.6 steps a band by
    /// every offset and every length, and clause 6.10.2 (items 15 and 16)
    /// names an expanded length past 50 an error.
    fn check_delta_range(&mut self, blk: usize, ch: Option<usize>, bit: usize) {
        let d = &self.dba[ch.unwrap_or(CPL)];
        let end: usize = d
            .offsets
            .iter()
            .zip(&d.lengths)
            .map(|(&o, &l)| usize::from(o) + usize::from(l))
            .sum();
        if end > 50 {
            let element = if ch.is_some() {
                "delta bit allocation"
            } else {
                "coupling delta bit allocation"
            };
            self.breach(BreachKind::DeltaRange, Some(blk), element, ch, bit);
        }
    }

    /// What the frame as a whole breaks, once its blocks are read: an
    /// `frmfgaincode` that no block used (clause E.1.3.2.8), and, in AC-3,
    /// the five eighths of clause 4.5, items 1 and 2. The frame's first
    /// `5/8_framesize` words (Table 6.34: half the frame's words and an
    /// eighth of them, each rounded down) hold the syncinfo, the bsi and
    /// blocks 0 and 1; and the mantissas of block 5, the auxiliary data and
    /// the error check take no more than the rest.
    ///
    /// The auxiliary data of item 2 can be read as every bit after block 5
    /// (`auxbits`, whose length is what the blocks left) or as the data
    /// `auxdatal` declares. Both readings are taken as valid, and the frame
    /// breaks the item only where it breaks both, which is where it breaks
    /// the second: block 5's mantissas to the end of the blocks
    /// (`end_bit`), the declared data with `auxdatal` and `auxdatae`, and the
    /// error check, over three eighths. `aux_declared` is the bits of the
    /// declared data and of `auxdatal`, 0 with `auxdatae` clear.
    fn check_frame(&mut self, end_bit: usize, aux_declared: usize) {
        if self.eac3 && self.frmfgaincode && !self.fgaincode_sent {
            let at = self.skipflde_bit.map_or(0, |b| b - 2);
            self.breach(BreachKind::UnusedFrameFlag, None, "frmfgaincode", None, at);
        }
        if !self.eac3 {
            let words = self.h.frame_bytes / 2;
            let five_eighths = ((words >> 1) + (words >> 3)) * 16;
            if let (Some(end), _) = self.crc1_marks
                && end > five_eighths
            {
                let what = "blocks 0 and 1 end past the first five eighths of the frame";
                self.breach(BreachKind::FiveEighths, None, what, None, end);
            }
            // auxdatae, the reserved bit of the CRC and crc2
            const TAIL: usize = 1 + 17;
            let three_eighths = (words * 16).saturating_sub(five_eighths);
            if let (_, Some(start)) = self.crc1_marks
                && end_bit.saturating_sub(start) + aux_declared + TAIL > three_eighths
            {
                let what = "the mantissas of block 5, the auxiliary data and the error check \
                     take more than the last three eighths of the frame";
                self.breach(BreachKind::FiveEighths, None, what, None, start);
            }
        }
    }

    /// Records that the syntax breaks a constraint of the standard here
    /// (`crate::breach`).
    fn breach(
        &mut self,
        kind: BreachKind,
        block: Option<usize>,
        element: &'static str,
        channel: Option<usize>,
        bit: usize,
    ) {
        self.breaches.push(Breach {
            kind,
            block: block.map(|b| b as u8),
            element,
            channel: channel.map(|c| c as u8),
            bit,
        });
    }

    // ------------------------------------------------------------------
    // audio frame header (E-AC-3, clause E.1.2.3)

    fn parse_audfrm<const COEFFICIENTS: bool>(&mut self) -> Result<()> {
        let h = self.h;
        let start = self.r.position();
        if self.blocks == 6 {
            self.expstre = self.bit()?;
            self.ahte = self.bit()?;
        } else {
            self.expstre = true;
            self.ahte = false;
        }
        self.snroffststr = self.bits(2)? as u8;
        let transproce_bit = self.r.position();
        let transproce = self.bit()?;
        self.blkswe = self.bit()?;
        self.dithflage = self.bit()?;
        self.bamode = self.bit()?;
        self.frmfgaincode = self.bit()?;
        self.dbaflde = self.bit()?;
        self.skipflde_bit = Some(self.r.position());
        self.skipflde = self.bit()?;
        let spxattene_bit = self.r.position();
        let spxattene = self.bit()?;
        // coupling strategy flags
        if h.acmod > 1 {
            self.cplstre[0] = true;
            self.cplinu[0] = self.bit()?;
            for blk in 1..self.blocks {
                self.cplstre[blk] = self.bit()?;
                self.cplinu[blk] = if self.cplstre[blk] {
                    self.bit()?
                } else {
                    self.cplinu[blk - 1]
                };
            }
        }
        // exponent strategies
        if self.expstre {
            for blk in 0..self.blocks {
                if self.cplinu[blk] {
                    self.cplexpstr[blk] = self.bits(2)? as u8;
                }
                for ch in 0..self.nf {
                    self.chexpstr[blk][ch] = self.bits(2)? as u8;
                }
            }
        } else {
            let ncplblks = self.cplinu[..self.blocks].iter().filter(|&&c| c).count();
            if h.acmod > 1 && ncplblks > 0 {
                let code = self.bits(5)? as usize;
                self.cplexpstr = FRAME_EXP_STRATEGY[code];
            }
            for ch in 0..self.nf {
                let code = self.bits(5)? as usize;
                for (blk, &strategy) in FRAME_EXP_STRATEGY[code].iter().enumerate() {
                    self.chexpstr[blk][ch] = strategy;
                }
            }
        }
        if self.lfe {
            for blk in 0..self.blocks {
                self.lfeexpstr[blk] = self.bits(1)? as u8;
            }
        }
        // converter exponent strategy
        if h.stream_type == StreamType::Independent {
            let convexpstre = if self.blocks != 6 { self.bit()? } else { true };
            if convexpstre {
                for _ in 0..self.nf {
                    self.r.skip(5)?;
                }
            }
        }
        // AHT
        if self.ahte {
            self.coverage.aht = true;
            let ncplblks = self.cplinu[..self.blocks].iter().filter(|&&c| c).count();
            let mut ncplregs = 0;
            for blk in 0..6 {
                if self.cplstre[blk] || self.cplexpstr[blk] != EXP_REUSE {
                    ncplregs += 1;
                }
            }
            self.ahtinu[CPL] = if ncplblks == 6 && ncplregs == 1 {
                i8::from(self.bit()?)
            } else {
                0
            };
            for ch in 0..self.nf {
                let nchregs = (0..6)
                    .filter(|&blk| self.chexpstr[blk][ch] != EXP_REUSE)
                    .count();
                self.ahtinu[ch] = if nchregs == 1 {
                    i8::from(self.bit()?)
                } else {
                    0
                };
            }
            if self.lfe {
                let nlferegs = (0..6)
                    .filter(|&blk| self.lfeexpstr[blk] != EXP_REUSE)
                    .count();
                self.ahtinu[LFE] = if nlferegs == 1 {
                    i8::from(self.bit()?)
                } else {
                    0
                };
            }
            if self.ahtinu.contains(&1) {
                if COEFFICIENTS {
                    self.pre_mant = vec![vec![[0; N]; MAX_BLOCKS]; NCH];
                    self.aht_bare = vec![Vec::new(); NCH];
                }
            } else {
                // clause E.1.3.2.2: no channel is coded with the transform
                self.breach(BreachKind::UnusedFrameFlag, None, "ahte", None, start + 1);
            }
        }
        // frame SNR offsets
        if self.snroffststr == 0 {
            self.frmcsnroffst = self.bits(6)? as u8;
            self.frmfsnroffst = self.bits(4)? as u8;
        }
        // transient pre-noise processing (clause E.3.7)
        if transproce {
            self.coverage.transient_pre_noise = true;
            for ch in 0..self.nf {
                if self.bit()? {
                    // transprocloc has four-sample resolution (E.2.3.2.22)
                    let loc = self.bits(10)? as usize * 4;
                    let len = self.bits(8)? as usize;
                    self.transproc[ch] = Some(Transient { loc, len });
                }
            }
            if self.transproc[..self.nf].iter().all(Option::is_none) {
                // clause E.1.3.2.4
                let at = transproce_bit;
                self.breach(BreachKind::UnusedFrameFlag, None, "transproce", None, at);
            }
        }
        // spectral extension attenuation
        if spxattene {
            for ch in 0..self.nf {
                if self.bit()? {
                    self.spxatten[ch] = Some(self.bits(5)? as u8);
                }
            }
            if self.spxatten[..self.nf].iter().all(Option::is_none) {
                // clause E.1.3.2.11
                let at = spxattene_bit;
                self.breach(BreachKind::UnusedFrameFlag, None, "spxattene", None, at);
            }
        }
        // block start information
        if self.blocks != 1 && self.bit()? {
            let words = h.frame_bytes / 2;
            let nblkstrtbits = (self.blocks - 1) * (4 + ceil_log2(words));
            self.r.skip(nblkstrtbits)?;
        }
        Ok(())
    }

    // ------------------------------------------------------------------
    // audio block

    #[allow(
        clippy::needless_range_loop,
        reason = "channel indices address several parallel arrays"
    )]
    fn parse_audblk<const COEFFICIENTS: bool>(
        &mut self,
        blk: usize,
        noise: &mut Noise,
    ) -> Result<()> {
        self.ecplinu_bit = None;
        self.skip_flag_bit = None;
        self.cpl_strategy_span = None;
        self.cpl_coord_span = None;
        let acmod = self.h.acmod;
        let nf = self.nf;
        let eac3 = self.eac3;
        // what the block before left, for the checks of what a block reuses
        // (`crate::breach`): whether it had coupling, and which channels
        let block_bit = self.r.position();
        let cpl_before = blk > 0 && self.cplinu[blk - 1];
        let chincpl_before = self.chincpl;

        // block switch and dither flags
        if !eac3 || self.blkswe {
            for ch in 0..nf {
                self.blksw[ch] = self.bit()?;
            }
        } else {
            self.blksw = [false; MAX_FBW];
        }
        if !eac3 || self.dithflage {
            for ch in 0..nf {
                self.dithflag[ch] = self.bit()?;
            }
        } else {
            self.dithflag = [true; MAX_FBW];
        }
        if self.blksw[..nf].iter().any(|&b| b) {
            self.coverage.block_switching = true;
        }
        if self.dithflag[..nf].iter().any(|&d| d) {
            self.coverage.dither = true;
        }
        // dynamic range control words (reported elsewhere, not applied)
        if self.bit()? {
            self.r.skip(8)?;
        }
        if acmod == 0 && self.bit()? {
            self.r.skip(8)?;
        }

        // spectral extension strategy (E-AC-3)
        if eac3 {
            let spxstre = if blk == 0 { true } else { self.bit()? };
            if spxstre {
                self.spxinu = self.bit()?;
                if self.spxinu {
                    self.coverage.spectral_extension = true;
                    if acmod == 1 {
                        self.chinspx[0] = true;
                    } else {
                        for ch in 0..nf {
                            self.chinspx[ch] = self.bit()?;
                        }
                    }
                    let spxstrtf_bit = self.r.position();
                    self.spxstrtf = self.bits(2)? as usize;
                    let spxbegf = self.bits(3)? as usize;
                    let spxendf = self.bits(3)? as usize;
                    self.spx_begin = if spxbegf < 6 {
                        spxbegf + 2
                    } else {
                        spxbegf * 2 - 3
                    };
                    self.spx_end = if spxendf < 3 {
                        spxendf + 5
                    } else {
                        spxendf * 2 + 3
                    };
                    // clause E.2.6.4.1 copies from the bins between the copy
                    // start and the extension's begin into the bins between
                    // its begin and its end; the tables rise, so either is
                    // empty when its codes do not
                    if self.spxstrtf >= self.spx_begin {
                        let at = spxstrtf_bit;
                        self.breach(
                            BreachKind::SpxRegion,
                            Some(blk),
                            "has no region to copy from",
                            None,
                            at,
                        );
                    }
                    if self.spx_end <= self.spx_begin {
                        let at = spxstrtf_bit + 2;
                        self.breach(
                            BreachKind::SpxRegion,
                            Some(blk),
                            "has no region to fill",
                            None,
                            at,
                        );
                    }
                    if self.bit()? {
                        for bnd in self.spx_begin + 1..self.spx_end {
                            self.spxbndstrc[bnd] = self.bit()?;
                        }
                    } else if !self.spx_bands_known {
                        self.spxbndstrc = DEFAULT_SPX_BAND_STRUCT;
                    }
                    self.spx_bands_known = true;
                    // band sizes (clause E.2.6.2)
                    self.nspxbnds = 1;
                    self.spxbndsz[0] = 12;
                    for bnd in self.spx_begin + 1..self.spx_end {
                        if self.spxbndstrc[bnd] {
                            self.spxbndsz[self.nspxbnds - 1] += 12;
                        } else {
                            self.spxbndsz[self.nspxbnds] = 12;
                            self.nspxbnds += 1;
                        }
                    }
                } else {
                    for ch in 0..nf {
                        self.chinspx[ch] = false;
                        self.firstspxcos[ch] = true;
                    }
                }
            }
            // spectral extension coordinates
            if self.spxinu {
                for ch in 0..nf {
                    if self.chinspx[ch] {
                        let spxcoe = if self.firstspxcos[ch] {
                            self.firstspxcos[ch] = false;
                            true
                        } else {
                            self.bit()?
                        };
                        if spxcoe {
                            let spxblnd = self.bits(5)? as f64;
                            let mstrspxco = self.bits(2)? as i32;
                            for bnd in 0..self.nspxbnds {
                                let exp = self.bits(4)? as i32;
                                let mant = self.bits(2)? as f64;
                                let temp = if exp == 15 {
                                    mant / 4.0
                                } else {
                                    (mant + 4.0) / 8.0
                                };
                                self.spxco[ch][bnd] = temp * 2f64.powi(-(exp + 3 * mstrspxco));
                            }
                            // blending factors (clause E.2.6.4.2.1)
                            let noffset = spxblnd / 32.0;
                            let mut spxmant = f64::from(SPX_BAND_TABLE[self.spx_begin]);
                            let end = f64::from(SPX_BAND_TABLE[self.spx_end]);
                            for bnd in 0..self.nspxbnds {
                                let bandsize = self.spxbndsz[bnd] as f64;
                                let nratio =
                                    ((spxmant + 0.5 * bandsize) / end - noffset).clamp(0.0, 1.0);
                                self.nblend[ch][bnd] = nratio.sqrt();
                                self.sblend[ch][bnd] = (1.0 - nratio).sqrt();
                                spxmant += bandsize;
                            }
                        }
                    } else {
                        self.firstspxcos[ch] = true;
                    }
                }
            }
        }

        // coupling strategy
        let cplstre_bit = self.r.position();
        let cplstre = if eac3 { self.cplstre[blk] } else { self.bit()? };
        if !eac3 && blk == 0 && !cplstre {
            self.breach(
                BreachKind::ParameterReuse,
                Some(0),
                "cplstre",
                None,
                cplstre_bit,
            );
        }
        if cplstre {
            let cplinu = if eac3 { self.cplinu[blk] } else { self.bit()? };
            self.cplinu[blk] = cplinu;
            if cplinu {
                self.coverage.coupling = true;
                self.ecplinu_bit = if eac3 { Some(self.r.position()) } else { None };
                self.ecplinu = if eac3 { self.bit()? } else { false };
                let chincpl_bit = self.r.position();
                if eac3 && acmod == 2 {
                    self.chincpl[0] = true;
                    self.chincpl[1] = true;
                } else {
                    for ch in 0..nf {
                        self.chincpl[ch] = self.bit()?;
                    }
                }
                // clause 4.5, item 5
                let coupled = self.chincpl[..nf].iter().filter(|&&c| c).count();
                if acmod < 2 {
                    let what = "in a 1/0 or 1+1 frame";
                    self.breach(
                        BreachKind::CouplingChannels,
                        Some(blk),
                        what,
                        None,
                        chincpl_bit,
                    );
                } else if coupled < 2 {
                    let what = "with fewer than two channels in it";
                    self.breach(
                        BreachKind::CouplingChannels,
                        Some(blk),
                        what,
                        None,
                        chincpl_bit,
                    );
                }
                if !self.ecplinu {
                    if acmod == 2 {
                        self.phsflginu = self.bit()?;
                    }
                    let strategy_start = self.r.position();
                    self.cplbegf = self.bits(4)? as i32;
                    if !eac3 || !self.spxinu {
                        self.cplendf = self.bits(4)? as i32;
                    } else {
                        // derived from the spectral extension begin frequency
                        let spxbegf_sub = self.spx_begin;
                        self.cplendf = spxbegf_sub as i32 - 3 - 2 + 3; // spx_begin - 2 in sub-band terms
                        // spx_begin_subbnd = spxbegf + 2 (spxbegf < 6) -> cplendf = spxbegf - 2 = spx_begin - 4
                        // spx_begin_subbnd = 2*spxbegf - 3 (else)   -> cplendf = 2*spxbegf - 7 = spx_begin - 4
                        self.cplendf = self.spx_begin as i32 - 4;
                    }
                    self.ncplsubnd = (3 + self.cplendf - self.cplbegf) as usize;
                    if 3 + self.cplendf - self.cplbegf < 1 {
                        return Err(Eac3Error::Syntax("coupling end below coupling begin"));
                    }
                    // AC-3 always transmits the structure; E-AC-3 flags it
                    let explicit = !eac3 || self.bit()?;
                    if explicit {
                        for bnd in 1..self.ncplsubnd {
                            self.cplbndstrc[bnd] = self.bit()?;
                        }
                    } else if !self.cpl_bands_known {
                        // table E.1.12 is indexed by the absolute coupling
                        // sub-band number; the transmitted structure is
                        // relative to the first coupled sub-band
                        for bnd in 1..self.ncplsubnd {
                            let abs = bnd + self.cplbegf as usize;
                            self.cplbndstrc[bnd] = abs < 18 && DEFAULT_CPL_BAND_STRUCT[abs];
                        }
                    }
                    self.cpl_bands_known = true;
                    self.ncplbnd = self.ncplsubnd
                        - (1..self.ncplsubnd).filter(|&b| self.cplbndstrc[b]).count();
                    self.cplstrt = 37 + 12 * self.cplbegf as usize;
                    self.cplend = 37 + 12 * (self.cplendf + 3) as usize;
                    self.cpl_strategy_span = Some((strategy_start, self.r.position()));
                } else {
                    self.coverage.enhanced_coupling = true;
                    let strategy_start = self.r.position();
                    self.ecplbegf = self.bits(4)?;
                    let e = self.ecplbegf as usize;
                    self.ecpl_begin = if e < 3 {
                        e * 2
                    } else if e < 13 {
                        e + 2
                    } else {
                        e * 2 - 10
                    };
                    if !self.spxinu {
                        let ecplendf = self.bits(4)? as usize;
                        self.ecpl_end = ecplendf + 7;
                    } else {
                        // spx_begin = spxbegf + 2 (spxbegf < 6): ecpl_end = spxbegf + 5 = spx_begin + 3
                        // spx_begin = 2 spxbegf - 3: ecpl_end = 2 spxbegf = spx_begin + 3
                        self.ecpl_end = self.spx_begin + 3;
                    }
                    // A begin frequency above the end frequency is not a
                    // representable band range (clause E.1.3.3.19).
                    if self.ecpl_end <= self.ecpl_begin || self.ecpl_end >= ECPL_SUBBAND_TABLE.len()
                    {
                        return Err(Eac3Error::Syntax(
                            "enhanced coupling ends at or below its start",
                        ));
                    }
                    if self.bit()? {
                        for sbnd in self.ecpl_begin.max(8) + 1..self.ecpl_end {
                            self.ecplbndstrc[sbnd] = self.bit()?;
                        }
                    } else if !self.ecpl_bands_known {
                        self.ecplbndstrc = DEFAULT_ECPL_BAND_STRUCT;
                    }
                    self.ecpl_bands_known = true;
                    self.necplbnd = self.ecpl_end
                        - self.ecpl_begin
                        - (self.ecpl_begin..self.ecpl_end)
                            .filter(|&s| s > self.ecpl_begin.max(8) && self.ecplbndstrc[s])
                            .count();
                    self.cplstrt = usize::from(ECPL_SUBBAND_TABLE[self.ecpl_begin]);
                    self.cplend = usize::from(ECPL_SUBBAND_TABLE[self.ecpl_end]);
                    self.map_ecpl_bands();
                    self.cpl_strategy_span = Some((strategy_start, self.r.position()));
                }
            } else {
                for ch in 0..nf {
                    self.chincpl[ch] = false;
                    self.firstcplcos[ch] = true;
                }
                self.firstcplleak = true;
                self.phsflginu = false;
                self.ecplinu = false;
            }
        } else if blk == 0 && !eac3 {
            // clause 6.10.2 condition 1: no coupling strategy in block 0
            self.cplinu[0] = false;
        } else if !eac3 && blk > 0 {
            self.cplinu[blk] = self.cplinu[blk - 1];
        }
        let cplinu = self.cplinu[blk];

        // coupling coordinates
        let coord_start = self.r.position();
        if cplinu {
            if !self.ecplinu {
                let mut any_new = false;
                for ch in 0..nf {
                    if self.chincpl[ch] {
                        let cplcoe_bit = self.r.position();
                        let cplcoe = if !eac3 {
                            let cplcoe = self.bit()?;
                            // clause 4.4.3.14: new coordinates in the first
                            // block a channel is in coupling
                            if !cplcoe && !(cpl_before && chincpl_before[ch]) {
                                self.breach(
                                    BreachKind::ParameterReuse,
                                    Some(blk),
                                    "cplcoe",
                                    Some(ch),
                                    cplcoe_bit,
                                );
                            }
                            cplcoe
                        } else if self.firstcplcos[ch] {
                            self.firstcplcos[ch] = false;
                            true
                        } else {
                            self.bit()?
                        };
                        if cplcoe {
                            any_new = true;
                            let mstrcplco = self.bits(2)? as i32;
                            let mut band_co = [0.0f64; 18];
                            for co in band_co.iter_mut().take(self.ncplbnd) {
                                let exp = self.bits(4)? as i32;
                                let mant = self.bits(4)? as f64;
                                let temp = if exp == 15 {
                                    mant / 16.0
                                } else {
                                    (mant + 16.0) / 32.0
                                };
                                *co = temp * 2f64.powi(-(exp + 3 * mstrcplco));
                            }
                            // expand bands to sub-bands
                            let mut bnd = 0usize;
                            for sbnd in 0..self.ncplsubnd {
                                if sbnd > 0 && !self.cplbndstrc[sbnd] {
                                    bnd += 1;
                                }
                                self.cplco[ch][sbnd] = band_co[bnd];
                            }
                        }
                    } else {
                        self.firstcplcos[ch] = true;
                    }
                }
                if acmod == 2 && self.phsflginu && any_new {
                    let mut band_flags = [false; 18];
                    for flag in band_flags.iter_mut().take(self.ncplbnd) {
                        *flag = self.bit()?;
                    }
                    let mut bnd = 0usize;
                    for sbnd in 0..self.ncplsubnd {
                        if sbnd > 0 && !self.cplbndstrc[sbnd] {
                            bnd += 1;
                        }
                        self.phsflg[sbnd] = band_flags[bnd];
                    }
                }
            } else {
                // enhanced coupling coordinates (clause E.2.3.3.20-26)
                let mut firstchincpl: Option<usize> = None;
                self.ecplangleintrp = self.bit()?;
                for ch in 0..nf {
                    if self.chincpl[ch] {
                        if firstchincpl.is_none() {
                            firstchincpl = Some(ch);
                        }
                        let (ecplparam1e, ecplparam2e) = if self.firstcplcos[ch] {
                            self.firstcplcos[ch] = false;
                            (true, Some(ch) > firstchincpl)
                        } else {
                            let p = self.bit()?;
                            let q = if Some(ch) > firstchincpl {
                                self.bit()?
                            } else {
                                false
                            };
                            (p, q)
                        };
                        if ecplparam1e {
                            for bnd in 0..self.necplbnd {
                                self.ecplamp[ch][bnd] = self.bits(5)? as u8;
                            }
                        }
                        if ecplparam2e {
                            // One angle and one chaos value per band. ETSI
                            // TS 102 366 V1.4.1 prints "reserved
                            // 9 x (necplbnd - 1)" here, which is nine bits
                            // short: V1.2.1 of the same document and both
                            // ATSC A/52 editions loop over every band.
                            for bnd in 0..self.necplbnd {
                                self.ecplangle[ch][bnd] = self.bits(6)? as u8;
                                self.ecplchaos[ch][bnd] = self.bits(3)? as u8;
                            }
                        }
                        if Some(ch) > firstchincpl {
                            self.ecpltrans[ch] = self.bit()?;
                        }
                    } else {
                        self.firstcplcos[ch] = true;
                    }
                }
            }
            self.cpl_coord_span = Some((coord_start, self.r.position()));
        }

        // rematrixing (2/0 mode)
        if acmod == 2 {
            let rematstr_bit = self.r.position();
            let rematstr = if eac3 && blk == 0 { true } else { self.bit()? };
            if !rematstr {
                if blk == 0 {
                    // clause 4.4.3.19
                    let at = rematstr_bit;
                    self.breach(BreachKind::ParameterReuse, Some(0), "rematstr", None, at);
                } else if self.remat_sent && self.rematrixing_bands(cplinu) != self.nrematbd {
                    // clause 4.5, item 6
                    let at = rematstr_bit;
                    self.breach(
                        BreachKind::ReuseAfterChange,
                        Some(blk),
                        "rematflg",
                        None,
                        at,
                    );
                }
            }
            if rematstr {
                self.remat_sent = true;
                self.nrematbd = self.rematrixing_bands(cplinu);
                for bnd in 0..self.nrematbd {
                    self.rematflg[bnd] = self.bit()?;
                }
                if self.rematflg[..self.nrematbd].iter().any(|&f| f) {
                    self.coverage.rematrixing = true;
                }
            }
        }

        // exponent strategies (AC-3 reads them per block; E-AC-3 read them in
        // `audfrm`, and a breach of one is placed where the block begins)
        let strategy_bit = if eac3 { block_bit } else { self.r.position() };
        if !eac3 {
            if cplinu {
                self.cplexpstr[blk] = self.bits(2)? as u8;
            }
            for ch in 0..nf {
                self.chexpstr[blk][ch] = self.bits(2)? as u8;
            }
            if self.lfe {
                self.lfeexpstr[blk] = self.bits(1)? as u8;
            }
        }
        // clauses 4.4.3.21 to 4.4.3.23: no reuse in block 0, nor for the
        // coupling channel in the block coupling begins in
        if blk == 0 {
            for ch in 0..nf {
                if self.chexpstr[0][ch] == EXP_REUSE {
                    let at = strategy_bit;
                    self.breach(BreachKind::ExponentReuse, Some(0), "chexpstr", Some(ch), at);
                }
            }
            if self.lfe && self.lfeexpstr[0] == EXP_REUSE {
                let at = strategy_bit;
                self.breach(BreachKind::ExponentReuse, Some(0), "lfeexpstr", None, at);
            }
        }
        if cplinu && self.cplexpstr[blk] == EXP_REUSE && !cpl_before {
            let at = strategy_bit;
            self.breach(BreachKind::ExponentReuse, Some(blk), "cplexpstr", None, at);
        }
        // channel bandwidth codes
        for ch in 0..nf {
            if self.chexpstr[blk][ch] != EXP_REUSE
                && !self.chincpl[ch]
                && !(eac3 && self.chinspx[ch])
            {
                self.chbwcod[ch] = self.bits(6)? as u8;
                if self.chbwcod[ch] > 60 {
                    return Err(Eac3Error::Syntax("channel bandwidth code above 60"));
                }
            }
        }
        // end mantissa of every fbw channel (clauses 6.1.3 and E.2.3.3)
        for ch in 0..nf {
            self.endmant[ch] = if self.chincpl[ch] {
                self.cplstrt
            } else if eac3 && self.chinspx[ch] {
                usize::from(SPX_BAND_TABLE[self.spx_begin])
            } else {
                (usize::from(self.chbwcod[ch]) + 12) * 3 + 37
            };
        }

        // clause 4.5, item 6: exponents are not reused for other bins
        for ch in 0..nf {
            if self.chexpstr[blk][ch] == EXP_REUSE {
                if self.exp_end[ch].is_some_and(|end| end != self.endmant[ch]) {
                    let at = strategy_bit;
                    let what = "exponents";
                    self.breach(BreachKind::ReuseAfterChange, Some(blk), what, Some(ch), at);
                }
            } else {
                self.exp_end[ch] = Some(self.endmant[ch]);
            }
        }
        if cplinu && cpl_before && self.cplexpstr[blk] == EXP_REUSE {
            let range = (self.cplstrt, self.cplend);
            if self.cpl_exp_range.is_some_and(|r| r != range) {
                let at = strategy_bit;
                let what = "coupling exponents";
                self.breach(BreachKind::ReuseAfterChange, Some(blk), what, None, at);
            }
        }
        // exponents
        if cplinu && self.cplexpstr[blk] != EXP_REUSE {
            self.cpl_exp_range = Some((self.cplstrt, self.cplend));
            let cplabsexp = (self.bits(4)? as i32) << 1;
            let ncplgrps = (self.cplend - self.cplstrt) / (3 * grpsize(self.cplexpstr[blk]));
            let exps = self.read_exponents(cplabsexp, ncplgrps, grpsize(self.cplexpstr[blk]))?;
            let n = self.cplend - self.cplstrt;
            self.exps[CPL][self.cplstrt..self.cplend].copy_from_slice(&exps[..n]);
        }
        for ch in 0..nf {
            let strategy = self.chexpstr[blk][ch];
            if strategy != EXP_REUSE {
                let absexp = self.bits(4)? as i32;
                let ngrps = nchgrps(strategy, self.endmant[ch]);
                let exps = self.read_exponents(absexp, ngrps, grpsize(strategy))?;
                self.exps[ch][0] = absexp as u8;
                let n = (self.endmant[ch] - 1).min(exps.len());
                self.exps[ch][1..1 + n].copy_from_slice(&exps[..n]);
                self.r.skip(2)?; // gainrng
            }
        }
        if self.lfe && self.lfeexpstr[blk] != EXP_REUSE {
            let absexp = self.bits(4)? as i32;
            let exps = self.read_exponents(absexp, 2, 1)?;
            self.exps[LFE][0] = absexp as u8;
            self.exps[LFE][1..7].copy_from_slice(&exps[..6]);
        }

        // bit allocation parameters
        if !eac3 || self.bamode {
            let baie_bit = self.r.position();
            let baie = self.bit()?;
            if blk == 0 && !baie {
                // clause 4.4.3.30
                self.breach(BreachKind::ParameterReuse, Some(0), "baie", None, baie_bit);
            }
            if baie {
                let sd = self.bits(2)? as u8;
                let fd = self.bits(2)? as u8;
                let sg = self.bits(2)? as u8;
                let db = self.bits(2)? as u8;
                let fl = self.bits(3)? as u8;
                self.alloc = AllocParams::from_codes(sd, fd, sg, db, fl, hth_index(self.h));
            }
        } else {
            self.alloc = AllocParams::from_codes(2, 1, 1, 2, 7, hth_index(self.h));
        }
        // SNR offsets and fast gains
        if !eac3 {
            let snroffste_bit = self.r.position();
            let snroffste = self.bit()?;
            if blk == 0 && !snroffste {
                // clause 4.4.3.36
                let at = snroffste_bit;
                self.breach(BreachKind::ParameterReuse, Some(0), "snroffste", None, at);
            }
            if snroffste {
                self.csnroffst = self.bits(6)? as u8;
                if cplinu {
                    self.fsnroffst[CPL] = self.bits(4)? as u8;
                    self.fgaincod[CPL] = self.bits(3)? as u8;
                }
                for ch in 0..nf {
                    self.fsnroffst[ch] = self.bits(4)? as u8;
                    self.fgaincod[ch] = self.bits(3)? as u8;
                }
                if self.lfe {
                    self.fsnroffst[LFE] = self.bits(4)? as u8;
                    self.fgaincod[LFE] = self.bits(3)? as u8;
                }
            }
        } else {
            if self.snroffststr == 0 {
                self.csnroffst = self.frmcsnroffst;
                self.fsnroffst = [self.frmfsnroffst; NCH];
            } else {
                let snroffste = if blk == 0 { true } else { self.bit()? };
                if snroffste {
                    self.csnroffst = self.bits(6)? as u8;
                    if self.snroffststr == 1 {
                        let blkfsnroffst = self.bits(4)? as u8;
                        self.fsnroffst = [blkfsnroffst; NCH];
                    } else if self.snroffststr == 2 {
                        if cplinu {
                            self.fsnroffst[CPL] = self.bits(4)? as u8;
                        }
                        for ch in 0..nf {
                            self.fsnroffst[ch] = self.bits(4)? as u8;
                        }
                        if self.lfe {
                            self.fsnroffst[LFE] = self.bits(4)? as u8;
                        }
                    } else {
                        return Err(Eac3Error::Reserved {
                            field: "snroffststr",
                            value: 3,
                        });
                    }
                }
            }
            let fgaincode = if self.frmfgaincode {
                self.bit()?
            } else {
                false
            };
            if fgaincode {
                self.fgaincode_sent = true;
                if cplinu {
                    self.fgaincod[CPL] = self.bits(3)? as u8;
                }
                for ch in 0..nf {
                    self.fgaincod[ch] = self.bits(3)? as u8;
                }
                if self.lfe {
                    self.fgaincod[LFE] = self.bits(3)? as u8;
                }
            } else {
                self.fgaincod = [4; NCH];
            }
            if self.h.stream_type == StreamType::Independent && self.bit()? {
                self.r.skip(10)?; // convsnroffst
            }
        }
        // coupling leak
        if cplinu {
            let cplleake_bit = self.r.position();
            let cplleake = if !eac3 {
                let cplleake = self.bit()?;
                if !cplleake && !cpl_before {
                    // clause 4.4.3.44
                    let at = cplleake_bit;
                    self.breach(BreachKind::ParameterReuse, Some(blk), "cplleake", None, at);
                }
                cplleake
            } else if self.firstcplleak {
                self.firstcplleak = false;
                true
            } else {
                self.bit()?
            };
            if cplleake {
                self.cplfleak = self.bits(3)? as u8;
                self.cplsleak = self.bits(3)? as u8;
            }
        }
        // delta bit allocation; `allocate` counts the coverage, where a
        // segment reaches the masking curve
        if (!eac3 || self.dbaflde) && self.bit()? {
            if cplinu {
                let at = self.r.position();
                self.deltbae[CPL] = self.bits(2)? as u8;
                self.dba_in_force[CPL] = delta_in_force(self.deltbae[CPL], self.dba_in_force[CPL]);
                self.check_delta(blk, None, self.deltbae[CPL], !cpl_before, at);
            }
            for ch in 0..nf {
                let at = self.r.position();
                self.deltbae[ch] = self.bits(2)? as u8;
                self.dba_in_force[ch] = delta_in_force(self.deltbae[ch], self.dba_in_force[ch]);
                self.check_delta(blk, Some(ch), self.deltbae[ch], blk == 0, at);
            }
            if cplinu && self.deltbae[CPL] == 1 {
                let at = self.r.position();
                self.dba[CPL] = self.read_dba()?;
                self.check_delta_range(blk, None, at);
            }
            for ch in 0..nf {
                if self.deltbae[ch] == 1 {
                    let at = self.r.position();
                    self.dba[ch] = self.read_dba()?;
                    self.check_delta_range(blk, Some(ch), at);
                }
            }
        }
        // skip field
        let mut skip = Vec::new();
        let mut skip_bit = 0usize;
        if eac3 {
            self.skip_flag_bit = Some(self.r.position());
        }
        if (!eac3 || self.skipflde) && self.bit()? {
            let skipl = self.bits(9)? as usize;
            skip.reserve(skipl);
            skip_bit = self.r.position();
            for _ in 0..skipl {
                skip.push(self.bits(8)? as u8);
            }
            if skipl > 0 {
                self.coverage.skip_fields = true;
            }
        }
        self.skip_fields.push(skip);
        self.skip_bits.push(skip_bit);

        // ---- bit allocation ----
        let all_zero = self.csnroffst == 0
            && (0..nf).all(|ch| self.fsnroffst[ch] == 0)
            && (!cplinu || self.fsnroffst[CPL] == 0)
            && (!self.lfe || self.fsnroffst[LFE] == 0);
        if all_zero {
            self.bap = [[0; N]; NCH];
        } else {
            for ch in 0..nf {
                self.allocate(ch, 0, self.endmant[ch], None);
            }
            if cplinu {
                let leak = bitalloc::coupling_leak(self.cplfleak, self.cplsleak);
                self.allocate(CPL, self.cplstrt, self.cplend, Some(leak));
            }
            if self.lfe {
                self.allocate(LFE, 0, 7, None);
            }
        }

        // ---- mantissas ----
        if !eac3 && blk == 5 {
            self.crc1_marks.1 = Some(self.r.position());
        }
        let mut mant = Mantissas::default();
        // The coefficients as the block hands them out: the full-bandwidth
        // channels in coded order, then the LFE. They are decoded in place.
        // A block used to decode into an array for each of seven slots and
        // copy out the ones it had: twenty-six thousand bytes written to
        // hand out twelve thousand.
        let lfe_at = nf;
        let mut coef: Vec<[f64; N]> = vec![[0.0f64; N]; nf + usize::from(self.lfe)];
        let mut cpl_read = false;
        let mut cpl_vals: Vec<Option<f64>> = Vec::new();
        for ch in 0..nf {
            let dith = self.dithflag[ch] && self.opts.dither;
            if self.ahtinu[ch] == 0 {
                self.read_channel_mantissas::<COEFFICIENTS>(
                    ch,
                    blk,
                    0,
                    self.endmant[ch],
                    &mut mant,
                    dith,
                    noise,
                    &mut coef[ch],
                )?;
            } else {
                if self.ahtinu[ch] == 1 {
                    self.read_aht_mantissas::<COEFFICIENTS>(ch, 0, self.endmant[ch])?;
                    self.ahtinu[ch] = -1;
                }
                if COEFFICIENTS {
                    self.aht_block(ch, blk, &mut coef[ch]);
                    self.aht_dither(ch, blk, dith, noise, &mut coef[ch]);
                }
            }
            if cplinu && self.chincpl[ch] && !cpl_read {
                cpl_read = true;
                match self.ahtinu[CPL] {
                    0 => {
                        cpl_vals = self.read_coupling_mantissas::<COEFFICIENTS>(&mut mant)?;
                    }
                    1 => {
                        self.read_aht_mantissas::<COEFFICIENTS>(CPL, self.cplstrt, self.cplend)?;
                        self.ahtinu[CPL] = -1;
                        if COEFFICIENTS {
                            cpl_vals = self.aht_coupling_block(blk);
                        }
                    }
                    _ => {
                        if COEFFICIENTS {
                            cpl_vals = self.aht_coupling_block(blk);
                        }
                    }
                }
            }
        }
        if self.lfe {
            match self.ahtinu[LFE] {
                0 => self.read_channel_mantissas::<COEFFICIENTS>(
                    LFE,
                    blk,
                    0,
                    7,
                    &mut mant,
                    false,
                    noise,
                    &mut coef[lfe_at],
                )?,
                1 => {
                    self.read_aht_mantissas::<COEFFICIENTS>(LFE, 0, 7)?;
                    self.ahtinu[LFE] = -1;
                    if COEFFICIENTS {
                        self.aht_block(LFE, blk, &mut coef[lfe_at]);
                    }
                }
                _ => {
                    if COEFFICIENTS {
                        self.aht_block(LFE, blk, &mut coef[lfe_at]);
                    }
                }
            }
        }

        // ---- decoupling ----
        let mut ecpl_block = None;
        if COEFFICIENTS && cplinu && self.ecplinu && !self.opts.ecpl_full {
            self.decouple_by_amplitude(blk, &cpl_vals, noise, &mut coef);
        } else if COEFFICIENTS && cplinu && self.ecplinu {
            // Enhanced coupling cannot finish here: the carrier needs the
            // following block too (clause E.3.5.5.1). The coupled channels
            // stay zero over the region and `crate::ecpl` fills them.
            let mut coeffs = [0.0f64; N];
            for (i, v) in cpl_vals.iter().enumerate() {
                let bin = self.cplstrt + i;
                if bin >= self.cplend {
                    break;
                }
                coeffs[bin] = v.unwrap_or(0.0);
            }
            let first_ch = (0..nf).find(|&ch| self.chincpl[ch]).unwrap_or(0);
            ecpl_block = Some(Box::new(EcplBlock {
                start: self.cplstrt,
                end: self.cplend,
                bands: self.ecpl_bands(),
                angle_interp: self.ecplangleintrp,
                first_ch,
                chans: (0..nf).map(|ch| self.ecpl_channel(ch)).collect(),
                coeffs,
            }));
        } else if COEFFICIENTS && cplinu {
            self.decouple(blk, &cpl_vals, noise, &mut coef);
        }

        // ---- rematrixing, then spectral extension ----
        if COEFFICIENTS {
            self.rematrix_and_extend(blk, cplinu, &mut coef, noise);
        }

        // ---- collect ----
        if !eac3 && blk == 1 {
            self.crc1_marks.0 = Some(self.r.position());
        }
        let info = self.opts.block_info.then(|| self.block_info(blk));
        let coupling = cplinu.then(|| self.coupling(nf));
        self.out_blocks.push(Block {
            coeffs: coef,
            blksw: self.blksw[..nf].to_vec(),
            info,
            ecpl: ecpl_block,
            coupling,
        });
        Ok(())
    }

    /// Snapshot of the block-level state (for the block record and for error
    /// reports).
    /// Fills `ecplbnd_start` with the first bin of every enhanced coupling
    /// band (clause E.3.5.5.2). Sub-bands up to and including
    /// `max(ecpl_begin, 8)` never join the previous band, so their structure
    /// bits are known to be zero and are not transmitted.
    fn map_ecpl_bands(&mut self) {
        let bands = ecpl_band_layout(self.ecpl_begin, self.ecpl_end, &self.ecplbndstrc);
        for (n, &(lo, hi)) in bands.iter().enumerate() {
            self.ecplbnd_start[n] = lo;
            self.ecplbnd_start[n + 1] = hi;
        }
    }

    /// The `(first_bin, end_bin)` of every enhanced coupling band.
    fn ecpl_bands(&self) -> Vec<(usize, usize)> {
        (0..self.necplbnd)
            .map(|b| (self.ecplbnd_start[b], self.ecplbnd_start[b + 1]))
            .collect()
    }

    /// One channel's enhanced coupling coordinates, or `None` when the
    /// channel is not coupled in this block.
    fn ecpl_channel(&self, ch: usize) -> Option<EcplChannel> {
        if !self.chincpl[ch] {
            return None;
        }
        let n = self.necplbnd;
        Some(EcplChannel {
            amp: self.ecplamp[ch][..n].to_vec(),
            angle: self.ecplangle[ch][..n].to_vec(),
            chaos: self.ecplchaos[ch][..n].to_vec(),
            transient: self.ecpltrans[ch],
        })
    }

    /// The coupling of the block just decoded, which has coupling in use.
    fn coupling(&self, nf: usize) -> Coupling {
        let channels = (0..nf)
            .filter(|&ch| self.chincpl[ch])
            .fold(0u8, |bits, ch| bits | 1 << ch);
        let band_structure = if self.ecplinu {
            0
        } else {
            (1..self.ncplsubnd.min(18))
                .filter(|&s| self.cplbndstrc[s])
                .fold(0u32, |bits, s| bits | 1 << s)
        };
        Coupling {
            start: self.cplstrt,
            end: self.cplend,
            channels,
            band_structure,
            enhanced: self.ecplinu,
            aht: self.ahtinu[CPL] != 0,
        }
    }

    fn block_info(&self, blk: usize) -> BlockInfo {
        let nf = self.nf;
        let cplinu = self.cplinu[blk];
        BlockInfo {
            dithflag: self.dithflag[..nf].to_vec(),
            cplinu,
            ecplinu: self.ecplinu,
            chincpl: self.chincpl[..nf].to_vec(),
            cplbegf: self.cplbegf,
            cplendf: self.cplendf,
            ncplbnd: self.ncplbnd,
            phsflginu: self.phsflginu,
            spxinu: self.spxinu,
            chinspx: self.chinspx[..nf].to_vec(),
            spx_begin: self.spx_begin,
            spx_end: self.spx_end,
            nspxbnds: self.nspxbnds,
            chexpstr: self.chexpstr[blk][..nf].to_vec(),
            cplexpstr: self.cplexpstr[blk],
            lfeexpstr: self.lfeexpstr[blk],
            endmant: self.endmant[..nf].to_vec(),
            csnroffst: self.csnroffst,
            fsnroffst: self.fsnroffst[..nf].to_vec(),
            fgaincod: self.fgaincod[..nf].to_vec(),
            deltbae: self.deltbae[..nf].to_vec(),
            rematflg: self.rematflg[..self.nrematbd].to_vec(),
            skip_len: self.skip_fields.last().map_or(0, Vec::len),
            skip_flag_bit: self.skip_flag_bit,
            ecplinu_bit: self.ecplinu_bit,
            cpl_strategy_span: self.cpl_strategy_span,
            cpl_coord_span: self.cpl_coord_span,
            end_bit: self.r.position(),
            exps: (0..nf)
                .map(|ch| self.exps[ch][..self.endmant[ch]].to_vec())
                .chain(self.lfe.then(|| self.exps[LFE][..7].to_vec()))
                .collect(),
            bap: (0..nf)
                .map(|ch| self.bap[ch][..self.endmant[ch]].to_vec())
                .chain(self.lfe.then(|| self.bap[LFE][..7].to_vec()))
                .collect(),
        }
    }

    /// Number of rematrixing bands (clauses 6.5.2 and E.2.3.2).
    fn rematrixing_bands(&self, cplinu: bool) -> usize {
        if cplinu {
            if self.ecplinu {
                match self.ecplbegf {
                    0 => 0,
                    1 => 1,
                    2 => 2,
                    3 | 4 => 3,
                    _ => 4,
                }
            } else if self.cplbegf == 0 {
                2
            } else if self.cplbegf < 3 {
                3
            } else {
                4
            }
        } else if self.eac3 && self.spxinu {
            // spx_begin = spxbegf + 2 for spxbegf < 6: spxbegf < 2 <=> spx_begin < 4
            if self.spx_begin < 4 { 3 } else { 4 }
        } else {
            4
        }
    }

    /// The last two steps of a block: rematrixing (clause 6.5), then spectral
    /// extension (clause E.2.6), which copies the left and the right channel
    /// and measures their energy, not their sum and their difference.
    fn rematrix_and_extend(
        &self,
        blk: usize,
        cplinu: bool,
        coef: &mut [[f64; N]],
        noise: &mut Noise,
    ) {
        self.rematrix(cplinu, coef);
        self.extend(blk, coef, noise);
    }

    /// Takes the sum and the difference a 2/0 block is coded as back to left
    /// and right, in the bands that say so.
    #[allow(
        clippy::needless_range_loop,
        reason = "the bin index addresses both channels"
    )]
    fn rematrix(&self, cplinu: bool, coef: &mut [[f64; N]]) {
        if self.h.acmod != 2 || !self.rematflg[..self.nrematbd].contains(&true) {
            return;
        }
        // Clause 6.5.4: "only applied up to the lower bandwidth of the two
        // channels". The clause says it of two channels without coupling; it
        // is held to here in every block, also where one channel alone is in
        // spectral extension or in coupling.
        let end = self
            .rematrix_end(cplinu)
            .min(self.endmant[0])
            .min(self.endmant[1]);
        // without the hybrid transform they are the exponents of the stream
        let held = (self.ahtinu[0] != 0 || self.ahtinu[1] != 0)
            .then(|| [0, 1].map(|ch| self.held_exponents(ch, end, &coef[ch])));
        let [left, right, ..] = coef else {
            return;
        };
        let bounds = [13usize, 25, 37, 61, 253];
        for bnd in 0..self.nrematbd {
            let band = bounds[bnd]..bounds[bnd + 1].min(end);
            if !self.rematflg[bnd] || band.is_empty() {
                continue;
            }
            let values = left[band.clone()].iter_mut().zip(&mut right[band.clone()]);
            if let Some(held) = &held {
                let exponents = held[0][band.clone()].iter().zip(&held[1][band]);
                for ((l, r), (&el, &er)) in values.zip(exponents) {
                    (*l, *r) = fixed::rematrix((*l, el), (*r, er));
                }
            } else {
                let exponents = self.exps[0][band.clone()].iter().zip(&self.exps[1][band]);
                for ((l, r), (&el, &er)) in values.zip(exponents) {
                    (*l, *r) = fixed::rematrix((*l, el.into()), (*r, er.into()));
                }
            }
        }
    }

    /// The exponents the coefficients of a channel are held with below `end`,
    /// as rematrixing finds them: the exponent of the stream, and in a
    /// hybrid-transform channel the one the transform across the blocks left,
    /// none where it left nought, and one less than that of the stream for a
    /// coefficient that drew its dither, whatever it drew. A coefficient
    /// without bits that draws none takes no part; that was not measured.
    fn held_exponents(&self, ch: usize, end: usize, coef: &[f64; N]) -> [i32; N] {
        let mut held = [fixed::NOUGHT; N];
        let sent = &self.exps[ch];
        if self.ahtinu[ch] == 0 {
            for (held, &exp) in held.iter_mut().zip(sent).take(end) {
                *held = i32::from(exp);
            }
            return held;
        }
        for (held, &v) in held.iter_mut().zip(coef).take(end) {
            *held = fixed::exponent_of(v);
        }
        if self.dithflag[ch] && self.opts.dither {
            for &bin in &self.aht_bare[ch] {
                held[bin] = i32::from(sent[bin]) - 1;
            }
        }
        held
    }

    /// Spectral extension of the channels that ask for it.
    fn extend(&self, blk: usize, coef: &mut [[f64; N]], noise: &mut Noise) {
        if self.eac3 && self.spxinu {
            for (ch, tc) in coef.iter_mut().enumerate().take(self.nf) {
                if self.chinspx[ch] {
                    self.apply_spx(blk, ch, tc, noise);
                }
            }
        }
    }

    /// First bin of the shared region that ends the last rematrixing band.
    fn rematrix_end(&self, cplinu: bool) -> usize {
        if cplinu {
            self.cplstrt
        } else if self.eac3 && self.spxinu {
            usize::from(SPX_BAND_TABLE[self.spx_begin])
        } else {
            253
        }
    }

    fn read_exponents(&mut self, absexp: i32, ngrps: usize, grpsize: usize) -> Result<Vec<u8>> {
        let mut out = Vec::with_capacity(ngrps * 3 * grpsize);
        let mut prev = absexp;
        for _ in 0..ngrps {
            let g = self.bits(7)? as i32;
            if g > 124 {
                return Err(Eac3Error::Syntax("grouped exponent above 124"));
            }
            for d in [g / 25, (g % 25) / 5, g % 5] {
                prev += d - 2;
                if !(0..=24).contains(&prev) {
                    return Err(Eac3Error::Syntax("exponent out of range"));
                }
                for _ in 0..grpsize {
                    out.push(prev as u8);
                }
            }
        }
        Ok(out)
    }

    fn read_dba(&mut self) -> Result<DeltaBa> {
        let nseg = self.bits(3)? as usize + 1;
        let mut d = DeltaBa::default();
        for _ in 0..nseg {
            d.offsets.push(self.bits(5)? as u8);
            d.lengths.push(self.bits(4)? as u8);
            d.values.push(self.bits(3)? as u8);
        }
        Ok(d)
    }

    fn allocate(&mut self, slot: usize, start: usize, end: usize, leak: Option<(i32, i32)>) {
        let dba = self.dba_in_force[slot].then_some(&self.dba[slot]);
        // Carrying the fields is not using the tool: with `deltbae` 2
        // ("perform no delta") on every channel the mask is untouched, and a
        // stream can say so in every block. The tool is used when a segment
        // reaches the masking curve.
        if dba.is_some_and(|d| d.lengths.iter().any(|&l| l > 0)) {
            self.coverage.delta_allocation = true;
        }
        let params = self.alloc;
        let fgain = bitalloc::fast_gain(self.fgaincod[slot]);
        let snroffset = bitalloc::snr_offset(self.csnroffst, self.fsnroffst[slot]);
        let he = self.ahtinu[slot] != 0;
        let exps = self.exps[slot];
        // The exponents and the parameters of a channel are sent again far
        // less often than a block allocates from them. The pointers are
        // written in either case: a block with no SNR offset anywhere
        // clears them all.
        self.allocated[slot].compute(
            &params,
            start,
            end,
            &exps,
            fgain,
            snroffset,
            leak,
            dba,
            he,
            &mut self.bap[slot],
        );
    }

    /// Reads a mantissa code of `bits` bits whose range ends at `top`.
    ///
    /// Five quantisers have codes above their range, to which the standard
    /// gives no meaning (clauses 6.3.3 and 6.3.5): a group of three 3-level mantissas
    /// is 0 to 26 in five bits, and so on. Dolby's decoder reads such a code
    /// as the highest of the range, so every mantissa of it is the top level
    /// of its quantiser; FFmpeg takes the code apart as it stands and gets
    /// levels no quantiser has. This decoder follows Dolby's, and the frame
    /// says that it had one. Refusing the frame, as it did, cost the frame,
    /// where the two others decode it (`docs/eac3.md`).
    fn mantissa_code(&mut self, bits: u32, top: usize) -> Result<usize> {
        let code = self.bits(bits)? as usize;
        if code > top {
            self.coverage.mantissa_code_above_range = true;
            return Ok(top);
        }
        Ok(code)
    }

    /// Reads one mantissa with the given bap, using the shared groups; `None`
    /// for one that has no bits. Without `COEFFICIENTS` it goes past the same
    /// bits, with the same errors and coverage, and what it returns says
    /// nothing.
    fn read_mantissa<const COEFFICIENTS: bool>(
        &mut self,
        bap: u8,
        m: &mut Mantissas,
    ) -> Result<Option<f64>> {
        Ok(Some(match bap {
            0 => return Ok(None),
            1 => {
                if m.b1.left == 0 {
                    let g = self.mantissa_code(5, 26)?;
                    if COEFFICIENTS {
                        m.b1.vals = [QUANT3[g / 9], QUANT3[(g % 9) / 3], QUANT3[g % 3]];
                    }
                    m.b1.left = 3;
                }
                let v = if COEFFICIENTS {
                    m.b1.vals[3 - m.b1.left]
                } else {
                    0.0
                };
                m.b1.left -= 1;
                v
            }
            2 => {
                if m.b2.left == 0 {
                    let g = self.mantissa_code(7, 124)?;
                    if COEFFICIENTS {
                        m.b2.vals = [QUANT5[g / 25], QUANT5[(g % 25) / 5], QUANT5[g % 5]];
                    }
                    m.b2.left = 3;
                }
                let v = if COEFFICIENTS {
                    m.b2.vals[3 - m.b2.left]
                } else {
                    0.0
                };
                m.b2.left -= 1;
                v
            }
            3 => {
                let code = self.mantissa_code(3, 6)?;
                if COEFFICIENTS { QUANT7[code] } else { 0.0 }
            }
            4 => {
                if m.b4.left == 0 {
                    let g = self.mantissa_code(7, 120)?;
                    if COEFFICIENTS {
                        m.b4.vals = [QUANT11[g / 11], QUANT11[g % 11], 0.0];
                    }
                    m.b4.left = 2;
                }
                let v = if COEFFICIENTS {
                    m.b4.vals[2 - m.b4.left]
                } else {
                    0.0
                };
                m.b4.left -= 1;
                v
            }
            5 => {
                let code = self.mantissa_code(4, 14)?;
                if COEFFICIENTS { QUANT15[code] } else { 0.0 }
            }
            _ => {
                let bits = u32::from(QUANT_BITS[usize::from(bap)]);
                if !COEFFICIENTS {
                    self.r.skip(bits as usize)?;
                    return Ok(None);
                }
                let code = self.r.read_signed(bits)?;
                f64::from(code) * fixed::pow2(1 - bits as i32)
            }
        }))
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "one call site, every argument is a distinct input"
    )]
    fn read_channel_mantissas<const COEFFICIENTS: bool>(
        &mut self,
        slot: usize,
        blk: usize,
        start: usize,
        end: usize,
        m: &mut Mantissas,
        dith: bool,
        noise: &mut Noise,
        out: &mut [f64; N],
    ) -> Result<()> {
        for bin in start..end {
            let bap = self.bap[slot][bin];
            let mantissa = self.read_mantissa::<COEFFICIENTS>(bap, m)?;
            if !COEFFICIENTS {
                continue;
            }
            let v = match mantissa {
                Some(v) => v,
                None if dith => noise.dither.own(blk, slot),
                None => 0.0,
            };
            out[bin] = v * EXP_SCALE[usize::from(self.exps[slot][bin])];
        }
        Ok(())
    }

    /// The coupled channels of one block with standard coupling (clause 7.4):
    /// each takes the coupling channel's coefficients, `cpl_vals` from
    /// `cplstrt` on, times its coordinate, and a coefficient that got no bits
    /// (`None`) its own draw of the coupled dither where the channel asks
    /// for dither. A coefficient that is `Some` is taken as it is, which is
    /// what a hybrid-transform coupling channel hands over for every bin,
    /// those without bits included (`aht_coupling_block`); where
    /// [`AhtCouplingFill::Dolby`] is chosen, those without bits take the
    /// channel's draw of [`crate::dither::Dither::coupled_hybrid`] instead,
    /// in rising order, where the channel asks for dither
    /// (`hybrid_fill_bins`).
    #[allow(
        clippy::needless_range_loop,
        reason = "the channel index addresses several parallel arrays"
    )]
    fn decouple(
        &self,
        blk: usize,
        cpl_vals: &[Option<f64>],
        noise: &mut Noise,
        coef: &mut [[f64; N]],
    ) {
        let acmod = self.h.acmod;
        for ch in 0..self.nf {
            if self.chincpl[ch] {
                let dith = self.dithflag[ch] && self.opts.dither;
                let negate_all = acmod == 2 && ch == 1 && self.phsflginu;
                let mut bare = self.hybrid_fill_bins().iter().peekable();
                for sbnd in 0..self.ncplsubnd {
                    let co = self.cplco[ch][sbnd] * 8.0;
                    let sign = if negate_all && self.phsflg[sbnd] {
                        -1.0
                    } else {
                        1.0
                    };
                    let first = self.cplstrt + sbnd * 12;
                    let vals = &cpl_vals[sbnd * 12..][..12];
                    let out = &mut coef[ch][first..][..12];
                    for (i, (out, &v)) in out.iter_mut().zip(vals).enumerate() {
                        let bin = first + i;
                        let v = match v {
                            Some(v) => v,
                            None => {
                                if dith {
                                    noise.dither.coupled(blk, ch)
                                        * EXP_SCALE[usize::from(self.exps[CPL][bin])]
                                } else {
                                    0.0
                                }
                            }
                        };
                        *out = if dith && bare.next_if_eq(&&bin).is_some() {
                            noise.dither.coupled_hybrid(blk, ch)
                                * EXP_SCALE[usize::from(self.exps[CPL][bin])]
                        } else {
                            v
                        };
                    }
                    // The product is rounded before its sign is turned: no
                    // stream at hand has a phase flag to measure that.
                    for v in out {
                        *v = floor15(*v * co) * sign;
                    }
                }
            }
        }
    }

    /// The coupled channels of one block with enhanced coupling, by clause
    /// E.2.5.5.2 of ETSI TS 102 366 V1.4.1, which is what both Dolby decoders
    /// on hand implement: a coupled channel is the coupling channel scaled by
    /// the band amplitude, with no phase.
    fn decouple_by_amplitude(
        &self,
        blk: usize,
        cpl_vals: &[Option<f64>],
        noise: &mut Noise,
        coef: &mut [[f64; N]],
    ) {
        let bands = self.ecpl_bands();
        for (ch, coef) in coef.iter_mut().enumerate().take(self.nf) {
            if !self.chincpl[ch] {
                continue;
            }
            let dith = self.dithflag[ch] && self.opts.dither;
            for (bnd, &(lo, hi)) in bands.iter().enumerate() {
                let amp = ecpl_amplitude(self.ecplamp[ch][bnd]);
                for bin in lo..hi.min(self.cplend) {
                    let v = match cpl_vals[bin - self.cplstrt] {
                        Some(v) => v,
                        None if dith => {
                            noise.dither.coupled(blk, ch)
                                * EXP_SCALE[usize::from(self.exps[CPL][bin])]
                        }
                        None => 0.0,
                    };
                    coef[bin] = floor15(v * amp);
                }
            }
        }
    }

    /// The coefficients without bits of the coupling channel, in rising
    /// order, that take [`AhtCouplingFill::Dolby`]: those of a coupling
    /// channel coded with the hybrid transform where that fill is chosen,
    /// none otherwise. Standard coupling only: `decouple` is not reached
    /// with enhanced coupling, which was not measured, and none are given
    /// there should it be.
    fn hybrid_fill_bins(&self) -> &[usize] {
        match self.fill {
            AhtCouplingFill::Dolby if self.ahtinu[CPL] != 0 && !self.ecplinu => {
                self.aht_bare.get(CPL).map_or(&[], Vec::as_slice)
            }
            _ => &[],
        }
    }

    /// Coupling channel mantissas as coefficients; `None` marks a zero-bit bin
    /// whose dither belongs to each coupled channel.
    fn read_coupling_mantissas<const COEFFICIENTS: bool>(
        &mut self,
        m: &mut Mantissas,
    ) -> Result<Vec<Option<f64>>> {
        let mut out = if COEFFICIENTS {
            Vec::with_capacity(self.cplend - self.cplstrt)
        } else {
            Vec::new()
        };
        for bin in self.cplstrt..self.cplend {
            let bap = self.bap[CPL][bin];
            let v = self.read_mantissa::<COEFFICIENTS>(bap, m)?;
            if COEFFICIENTS {
                out.push(v.map(|v| v * EXP_SCALE[usize::from(self.exps[CPL][bin])]));
            }
        }
        Ok(out)
    }

    // ------------------------------------------------------------------
    // Adaptive hybrid transform (clause E.2.4)

    #[allow(
        clippy::needless_range_loop,
        reason = "bin indices address several parallel arrays"
    )]
    fn read_aht_mantissas<const COEFFICIENTS: bool>(
        &mut self,
        slot: usize,
        start: usize,
        end: usize,
    ) -> Result<()> {
        let gaqmod = self.bits(2)? as u8;
        let endbap: u8 = if gaqmod < 2 { 12 } else { 17 };
        // which bins carry a gain word
        let mut gaqbin = [0i8; N];
        let mut active = 0usize;
        for bin in start..end {
            let hb = self.bap[slot][bin];
            gaqbin[bin] = if hb > 7 && hb < endbap {
                active += 1;
                1
            } else if hb >= endbap {
                -1
            } else {
                0
            };
        }
        // gain words
        let mut gains: Vec<u8> = Vec::with_capacity(active);
        match gaqmod {
            0 => {}
            1 | 2 => {
                for _ in 0..active {
                    let bit = self.bits(1)? as u8;
                    gains.push(if bit == 0 {
                        1
                    } else if gaqmod == 1 {
                        2
                    } else {
                        4
                    });
                }
            }
            _ => {
                let sections = active.div_ceil(3);
                for _ in 0..sections {
                    let g = self.bits(5)? as usize;
                    if g > 26 {
                        return Err(Eac3Error::Syntax("composite GAQ gain above 26"));
                    }
                    for m in [g / 9, (g % 9) / 3, g % 3] {
                        gains.push(1u8 << m);
                    }
                }
            }
        }
        let mut gain_index = 0usize;
        if COEFFICIENTS {
            self.aht_span[slot] = (start, end);
            self.aht_bare[slot].clear();
        }
        for bin in start..end {
            let hb = self.bap[slot][bin];
            if hb == 0 {
                // nothing goes through the transform across the blocks: a
                // channel takes its dither block by block (`aht_dither`)
                if COEFFICIENTS {
                    self.aht_bare[slot].push(bin);
                    for n in 0..MAX_BLOCKS {
                        self.pre_mant[slot][n][bin] = 0;
                    }
                }
            } else if hb <= 7 {
                if !COEFFICIENTS {
                    self.r.skip(usize::from(HEBAP_BITS[usize::from(hb)]))?;
                    continue;
                }
                let idx = self.bits(u32::from(HEBAP_BITS[usize::from(hb)]))? as usize;
                let vector = vq::table(hb)[idx];
                for n in 0..MAX_BLOCKS {
                    self.pre_mant[slot][n][bin] = i32::from(vector[n]);
                }
            } else {
                let m = u32::from(HEBAP_BITS[usize::from(hb)]);
                // A gain word exists only when GAQ is in use (clause E.2.4.4.2:
                // gaqmod 0 transmits none and every mantissa uses the plain
                // quantizer) and the bin is inside the mode's hebap range.
                let gain = if gaqmod != 0 && gaqbin[bin] == 1 {
                    let g = *gains.get(gain_index).ok_or(Eac3Error::Syntax(
                        "fewer GAQ gain words than gain-coded bins",
                    ))?;
                    gain_index += 1;
                    g
                } else {
                    1
                };
                for n in 0..MAX_BLOCKS {
                    let value = self.read_gaq_mantissa::<COEFFICIENTS>(hb, m, gain)?;
                    if COEFFICIENTS {
                        self.pre_mant[slot][n][bin] = value;
                    }
                }
            }
        }
        Ok(())
    }

    /// One gain-adaptive quantized mantissa (clause E.2.4.4.2, tables E.2.5
    /// and E.2.6) in units of `2^-15`, as Dolby's decoder was measured to work
    /// it out (`docs/eac3.md`). The lowest code of gain 1 gives a value past
    /// 16 bits, which no encoder has a use for; it is kept as it is.
    fn read_gaq_mantissa<const COEFFICIENTS: bool>(
        &mut self,
        hebap: u8,
        m: u32,
        gain: u8,
    ) -> Result<i32> {
        let row = usize::from(hebap) - 8;
        match gain {
            1 => {
                if !COEFFICIENTS {
                    self.r.skip(m as usize)?;
                    return Ok(0);
                }
                let code = self.r.read_signed(m)?;
                let v = code * (32768 + i32::from(GAQ_REMAP_A_G1[row]));
                // cut towards nought
                Ok((v + ((v >> 31) & ((1 << (m - 1)) - 1))) >> (m - 1))
            }
            2 | 4 => {
                let small_bits = if gain == 2 { m - 1 } else { m - 2 };
                let code = self.r.read_signed(small_bits)?;
                let tag = -(1i32 << (small_bits - 1));
                if code != tag {
                    // the code over the range of its bits and over the gain
                    return Ok(if COEFFICIENTS { code << (16 - m) } else { 0 });
                }
                let (large_bits, (a, b, _)) = if gain == 2 {
                    (m - 1, GAQ_REMAP_G2[row])
                } else {
                    (m, GAQ_REMAP_G4[row])
                };
                if !COEFFICIENTS {
                    self.r.skip(large_bits as usize)?;
                    return Ok(0);
                }
                let code = self.r.read_signed(large_bits)?;
                // The negative codes mirror the others: -1 is 0 turned over, -2
                // is 1. The table has a constant of its own for them, which is
                // the same thing but for the rounding.
                let k = if code < 0 { !code } else { code };
                let v = ((k * (32768 + i32::from(a))) >> (large_bits - 1)) + i32::from(b);
                Ok(if code < 0 { -v } else { v })
            }
            _ => Err(Eac3Error::Syntax("GAQ gain")),
        }
    }

    /// Block `blk` of an AHT-coded channel: the inverse DCT across the six
    /// blocks (clause E.2.4.5).
    fn aht_block(&self, slot: usize, blk: usize, out: &mut [f64; N]) {
        let (start, end) = self.aht_span[slot];
        let pre = &self.pre_mant[slot];
        fixed::hybrid_block(pre, start..end, blk, &self.exps[slot], out);
    }

    /// The dither of a hybrid-transform channel in one block, where the
    /// channel asks for dither: every coefficient that got no bits takes the
    /// next value of the block ([`crate::dither`]).
    fn aht_dither(&self, ch: usize, blk: usize, dith: bool, noise: &mut Noise, out: &mut [f64; N]) {
        if !dith {
            return;
        }
        for &bin in &self.aht_bare[ch] {
            out[bin] = noise.dither.hybrid(blk, ch) * EXP_SCALE[usize::from(self.exps[ch][bin])];
        }
    }

    fn aht_coupling_block(&self, blk: usize) -> Vec<Option<f64>> {
        let mut tmp = [0.0f64; N];
        self.aht_block(CPL, blk, &mut tmp);
        (self.cplstrt..self.cplend)
            .map(|bin| Some(tmp[bin]))
            .collect()
    }

    // ------------------------------------------------------------------
    // Spectral extension (clause E.2.6.4)

    #[allow(
        clippy::needless_range_loop,
        reason = "band indices address several parallel arrays"
    )]
    fn apply_spx(&self, blk: usize, ch: usize, tc: &mut [f64; N], noise: &mut Noise) {
        let copystart = usize::from(SPX_BAND_TABLE[self.spxstrtf]);
        let copyend = usize::from(SPX_BAND_TABLE[self.spx_begin]);
        let mut copyindex = copystart;
        let mut insertindex = copyend;
        let mut wrapflag = [false; 17];
        // translation
        for bnd in 0..self.nspxbnds {
            let bandsize = self.spxbndsz[bnd];
            if copyindex + bandsize > copyend {
                copyindex = copystart;
                wrapflag[bnd] = true;
            }
            for _ in 0..bandsize {
                if copyindex == copyend {
                    copyindex = copystart;
                }
                tc[insertindex] = tc[copyindex];
                insertindex += 1;
                copyindex += 1;
            }
        }
        // banded RMS energy
        let mut rms = [0.0f64; 17];
        let mut spxmant = copyend;
        for bnd in 0..self.nspxbnds {
            let bandsize = self.spxbndsz[bnd];
            let mut acc = 0.0;
            for _ in 0..bandsize {
                acc += tc[spxmant] * tc[spxmant];
                spxmant += 1;
            }
            rms[bnd] = (acc / bandsize as f64).sqrt();
        }
        // attenuation notch at the region border and at wrap points
        if let Some(code) = self.spxatten[ch] {
            let taps = SPX_ATTEN[usize::from(code)];
            let notch = |tc: &mut [f64; N], mut filtbin: usize| {
                for tap in taps {
                    tc[filtbin] *= tap;
                    filtbin += 1;
                }
                for tap in [taps[1], taps[0]] {
                    tc[filtbin] *= tap;
                    filtbin += 1;
                }
            };
            notch(tc, copyend - 2);
            let mut filtbin = copyend - 2 + 5 + self.spxbndsz[0];
            for bnd in 1..self.nspxbnds {
                if wrapflag[bnd] {
                    notch(tc, filtbin - 5);
                }
                filtbin += self.spxbndsz[bnd];
            }
        }
        // Noise blending and scaling. Every coefficient takes a draw, in a band
        // with no noise in it and with the dither off as well: `--no-dither`
        // is about mantissas, and the state is where they left it.
        let mut draws = [0.0f64; N];
        noise.dither.spx(blk, ch, &mut draws[copyend..insertindex]);
        let mut spxmant = copyend;
        for bnd in 0..self.nspxbnds {
            let band = spxmant..spxmant + self.spxbndsz[bnd];
            let nscale = rms[bnd] * self.nblend[ch][bnd];
            let sscale = self.sblend[ch][bnd];
            let co = self.spxco[ch][bnd] * 32.0;
            for (v, draw) in tc[band.clone()].iter_mut().zip(&draws[band.clone()]) {
                *v = (*v * sscale + draw * nscale) * co;
            }
            spxmant = band.end;
        }
    }
}

/// Whether a delta bit allocation is in force for a channel once a block has
/// said `code` of it (`deltbae`, table 4.11), given whether one was in force
/// before.
///
/// New segments (1) are applied and "perform no delta" (2) applies none. A 0
/// is "reuse previous state", and the state before may be either: after a
/// "none" it is none. The pseudo code of clause 6.2.2.6 can be read
/// otherwise, since it applies the segments it has whenever the code is 0 or
/// 1, and FFmpeg's decoder reads it so. Dolby's decoder keeps the state: of
/// frames that say new, none, reuse it decodes the ones whose mantissas are
/// laid out with no delta from the "none" on, and none of the ones laid out
/// the other way. No stream examined has the sequence. The reserved code (3)
/// is read as none, which is also what Dolby's decoder does with it.
fn delta_in_force(code: u8, before: bool) -> bool {
    match code {
        1 => true,
        0 => before,
        _ => false,
    }
}

fn hth_index(h: &FrameHeader) -> usize {
    usize::from(h.fscod2.unwrap_or(h.fscod)).min(2)
}

fn ceil_log2(n: usize) -> usize {
    if n <= 1 {
        0
    } else {
        (usize::BITS - (n - 1).leading_zeros()) as usize
    }
}

/// What a failed parse leaves behind: the blocks that did parse and the bit
/// position of the failure.
#[derive(Debug, Clone)]
pub struct Partial {
    pub error: Eac3Error,
    pub header: Option<FrameHeader>,
    pub bsi: Option<Bsi>,
    pub blocks: Vec<Block>,
    pub bit: usize,
    /// The block state at the moment of the failure.
    pub state: Option<BlockInfo>,
    /// What the frame broke of the constraints of the standard before the
    /// failure ([`Frame::breaches`]).
    pub breaches: Vec<Breach>,
}

impl Frame {
    /// Parses one complete syncframe (`bytes` must hold the whole frame).
    pub fn parse(bytes: &[u8], noise: &mut Noise, opts: Options) -> Result<Self> {
        Self::parse_partial(bytes, noise, opts).map_err(|p| p.error)
    }

    /// Parses a syncframe for its metadata and diagnostics. E-AC-3 blocks
    /// carry zero-filled coefficient buffers with their usual channel counts.
    pub fn inspect(bytes: &[u8], noise: &mut Noise) -> Result<Self> {
        let opts = Options {
            dither: false,
            samples: false,
            ..Options::default()
        };
        Self::parse_body(
            bytes,
            FrameHeader::parse(bytes),
            noise,
            opts,
            AhtCouplingFill::default(),
            None,
        )
        .map_err(|p| p.error)
    }

    /// Like [`Frame::parse`], with `fill` for the coefficients without bits
    /// of a coupling channel coded with the hybrid transform
    /// ([`AhtCouplingFill`]); [`Frame::parse`] is this with the default.
    pub fn parse_with(
        bytes: &[u8],
        noise: &mut Noise,
        opts: Options,
        fill: AhtCouplingFill,
    ) -> Result<Self> {
        Self::parse_partial_with(bytes, noise, opts, fill).map_err(|p| p.error)
    }

    /// Like [`Frame::parse`], but a failure also returns what was parsed
    /// before it (for inspection).
    pub fn parse_partial(
        bytes: &[u8],
        noise: &mut Noise,
        opts: Options,
    ) -> std::result::Result<Self, Box<Partial>> {
        Self::parse_partial_with(bytes, noise, opts, AhtCouplingFill::default())
    }

    /// [`Frame::parse_partial`] with `fill` ([`Frame::parse_with`]).
    pub fn parse_partial_with(
        bytes: &[u8],
        noise: &mut Noise,
        opts: Options,
        fill: AhtCouplingFill,
    ) -> std::result::Result<Self, Box<Partial>> {
        Self::parse_body_with::<true>(bytes, FrameHeader::parse(bytes), noise, opts, fill, None)
    }

    pub(crate) fn parse_body(
        bytes: &[u8],
        header: Result<FrameHeader>,
        noise: &mut Noise,
        opts: Options,
        fill: AhtCouplingFill,
        checked_crc: Option<bool>,
    ) -> std::result::Result<Self, Box<Partial>> {
        if !opts.samples
            && !opts.block_info
            && !opts.ecpl_full
            && header.as_ref().is_ok_and(|h| h.syntax == Syntax::Eac3)
        {
            Self::parse_body_with::<false>(bytes, header, noise, opts, fill, checked_crc)
        } else {
            Self::parse_body_with::<true>(bytes, header, noise, opts, fill, checked_crc)
        }
    }

    fn parse_body_with<const COEFFICIENTS: bool>(
        bytes: &[u8],
        header: Result<FrameHeader>,
        noise: &mut Noise,
        opts: Options,
        fill: AhtCouplingFill,
        checked_crc: Option<bool>,
    ) -> std::result::Result<Self, Box<Partial>> {
        let fail = |error: Eac3Error,
                    header: Option<FrameHeader>,
                    bsi: Option<Bsi>,
                    blocks: Vec<Block>,
                    bit: usize| {
            Box::new(Partial {
                error,
                header,
                bsi,
                blocks,
                bit,
                state: None,
                breaches: Vec::new(),
            })
        };
        let header = match header {
            Ok(h) => h,
            Err(e) => return Err(fail(e, None, None, Vec::new(), 0)),
        };
        if bytes.len() < header.frame_bytes {
            let e = Eac3Error::Truncated {
                needed: header.frame_bytes,
                available: bytes.len(),
            };
            return Err(fail(e, Some(header), None, Vec::new(), 0));
        }
        let frame = &bytes[..header.frame_bytes];
        let bsi = match Bsi::parse(frame, &header) {
            Ok(b) => b,
            Err(e) => return Err(fail(e, Some(header), None, Vec::new(), 0)),
        };
        if COEFFICIENTS
            && seeds_its_dither(&header)
            && let Some(word) = tail_word(frame)
        {
            noise.dither.seed_from_frame(word);
        }
        let mut p = Parser::new(frame, &header, opts);
        p.fill = fill;
        // clause 4.4.2.8 (and 4.4.2.16 for `dialnorm2`)
        if bsi.dialnorm == 0 {
            let at = bsi.dialnorm_bits.0;
            p.breach(BreachKind::DialnormReserved, None, "dialnorm", None, at);
        }
        if let (Some(0), Some(at)) = (bsi.dialnorm2, bsi.dialnorm_bits.1) {
            p.breach(BreachKind::DialnormReserved, None, "dialnorm2", None, at);
        }
        if let Err(e) = p.r.seek(bsi.end_bit) {
            return Err(fail(e.into(), Some(header), Some(bsi), Vec::new(), 0));
        }
        if p.eac3
            && let Err(e) = p.parse_audfrm::<COEFFICIENTS>()
        {
            let bit = p.r.position();
            let breaches = std::mem::take(&mut p.breaches);
            let mut partial = fail(e, Some(header), Some(bsi), Vec::new(), bit);
            partial.breaches = breaches;
            return Err(partial);
        }
        for blk in 0..p.blocks {
            if let Err(e) = p.parse_audblk::<COEFFICIENTS>(blk, noise) {
                let bit = p.r.position();
                let state = p.block_info(blk);
                let blocks = std::mem::take(&mut p.out_blocks);
                let breaches = std::mem::take(&mut p.breaches);
                let mut partial = fail(e, Some(header), Some(bsi), blocks, bit);
                partial.state = Some(state);
                partial.breaches = breaches;
                return Err(partial);
            }
        }
        let end_bit = p.r.position();
        p.check_frame(end_bit, declared_aux_bits(frame, end_bit));
        let Parser {
            out_blocks,
            skip_fields,
            skip_bits,
            skipflde_bit,
            coverage,
            transproc,
            nf,
            breaches,
            ..
        } = p;
        let transproc = if coverage.transient_pre_noise {
            transproc[..nf].to_vec()
        } else {
            Vec::new()
        };
        // The frame closes with at least `auxdatae` and the error check, 18
        // bits. A frame whose audio blocks reach into that space is out of
        // spec, but throwing it away is worse than keeping it: on a 1959
        // catalogue title one frame in 1 875 ends three bits inside the tail,
        // its CRC checks, and FFmpeg, the Dolby decoder and this one all
        // produce audio that agrees to the usual dither floor. So it is
        // reported and decoded, not refused.
        let tail_overrun = end_bit + 1 + 17 > frame.len() * 8;
        if end_bit > frame.len() * 8 {
            let e = Eac3Error::Syntax("audio blocks run past the end of the frame");
            let mut partial = fail(e, Some(header), Some(bsi), out_blocks, end_bit);
            partial.breaches = breaches;
            return Err(partial);
        }
        let (auxdata, auxdata_overrun) = read_auxdata(frame, end_bit);
        let crc = checked_crc.unwrap_or_else(|| crc_ok(frame, &header));
        Ok(Self {
            header,
            bsi,
            blocks: out_blocks,
            skip_fields,
            skip_bits,
            skipflde_bit,
            coverage,
            end_bit,
            crc_ok: crc,
            transproc,
            tail_overrun,
            auxdata,
            auxdata_overrun,
            breaches,
        })
    }
}

/// The bits of the auxiliary data a syncframe declares (clause 4.4.4): the
/// `auxdatal` user bits and `auxdatal` itself, as far as they lie between
/// the audio blocks, which end at `end_bit`, and the tail; 0 when `auxdatae`
/// is clear.
fn declared_aux_bits(frame: &[u8], end_bit: usize) -> usize {
    let bits = frame.len() * 8;
    if bits < 32 || end_bit + 32 > bits {
        return 0;
    }
    let bit = |i: usize| (frame[i >> 3] >> (7 - (i & 7))) & 1;
    if bit(bits - 18) == 0 {
        return 0;
    }
    let mut len = 0usize;
    for i in 0..14 {
        len = (len << 1) | usize::from(bit(bits - 32 + i));
    }
    len.min(bits - 32 - end_bit) + 14
}

/// The auxiliary data user bits of a syncframe (clause 4.4.4).
///
/// Nothing is scanned. The frame closes with `auxdatae`, the CRC reserved bit
/// and `crc2`, so `auxdatae` is 18 bits from the end; if it is set, the 14 bits
/// before it are `auxdatal`, and the user data is the `auxdatal` bits that end
/// where `auxdatal` begins, read forward. Clause 4.4.4.1 puts it there
/// deliberately, "so that the aux data decoder (which may not decode any audio)
/// may simply look to the end of the AC-3 syncframe".
///
/// Returns the user bits packed from the first of them, and whether `auxdatal`
/// claimed more bits than lie between the audio blocks and the tail.
fn read_auxdata(frame: &[u8], end_bit: usize) -> (Vec<u8>, bool) {
    let bits = frame.len() * 8;
    if bits < 32 || end_bit + 18 > bits {
        return (Vec::new(), false);
    }
    let bit = |i: usize| (frame[i >> 3] >> (7 - (i & 7))) & 1;
    if bit(bits - 18) == 0 {
        return (Vec::new(), false);
    }
    let mut len = 0usize;
    for i in 0..14 {
        len = (len << 1) | usize::from(bit(bits - 32 + i));
    }
    if len == 0 {
        return (Vec::new(), false);
    }
    let Some(start) = bits.checked_sub(32 + len) else {
        return (Vec::new(), true);
    };
    if start < end_bit {
        return (Vec::new(), true);
    }
    let mut out = vec![0u8; len.div_ceil(8)];
    for i in 0..len {
        if bit(start + i) != 0 {
            out[i >> 3] |= 0x80 >> (i & 7);
        }
    }
    (out, false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tables::EXP_D45;

    /// The bit of one syncframe at `at`.
    fn bit_at(frame: &[u8], at: usize) -> bool {
        frame[at >> 3] & (0x80 >> (at & 7)) != 0
    }

    /// Every syncframe of a fixture under `crates/<dir>`.
    fn fixture_frames(path: &str) -> Vec<Vec<u8>> {
        let file = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(path);
        let stream = std::fs::read(&file).expect("fixture");
        let mut out = Vec::new();
        let mut at = 0usize;
        while at + 8 <= stream.len() {
            let header = FrameHeader::parse(&stream[at..]).expect("a syncframe");
            out.push(stream[at..at + header.frame_bytes].to_vec());
            at += header.frame_bytes;
        }
        out
    }

    /// `skipflde_bit` and `skip_flag_bit` name the bits they say: where
    /// `skipflde` is set and `skiple` is 1, the skip field starts ten bits
    /// later (`skiple`, then nine bits of `skipl`); where `skiple` is 0 or
    /// was never read, the block has no skip field. AC-3 has neither.
    #[test]
    fn the_skip_flag_positions_name_their_bits() {
        let opts = Options {
            block_info: true,
            ..Options::default()
        };
        let mut fields = 0usize;
        let mut unread = 0usize;
        for frame in fixture_frames("../oadec-cli/tests/fixtures/authored-scene.ec3") {
            let parsed = Frame::parse(&frame, &mut Noise::default(), opts).expect("frame");
            if parsed.header.syntax != Syntax::Eac3 {
                continue;
            }
            let flde_at = parsed.skipflde_bit.expect("an E-AC-3 frame has skipflde");
            let flde = bit_at(&frame, flde_at);
            for (blk, block) in parsed.blocks.iter().enumerate() {
                let info = block.info.as_ref().expect("record");
                let at = info
                    .skip_flag_bit
                    .expect("an E-AC-3 block has a skiple place");
                let has_field = !parsed.skip_fields[blk].is_empty();
                if flde && bit_at(&frame, at) {
                    assert_eq!(parsed.skip_bits[blk], at + 10, "block {blk}");
                    fields += usize::from(has_field);
                } else {
                    assert!(!has_field, "block {blk}: a skip field where none is read");
                    unread += usize::from(!flde);
                }
                if blk > 0 {
                    let before = parsed.blocks[blk - 1].info.as_ref().expect("record");
                    assert!(
                        before.end_bit <= at,
                        "block {blk} points into the block before"
                    );
                }
            }
        }
        assert!(
            fields > 0,
            "the fixture carries no skip field to check against"
        );
        let _ = unread;
        for frame in fixture_frames("tests/fixtures/ac3-20-coupled.ac3") {
            let parsed = Frame::parse(&frame, &mut Noise::default(), opts).expect("frame");
            assert_eq!(parsed.skipflde_bit, None);
            for block in &parsed.blocks {
                assert_eq!(block.info.as_ref().expect("record").skip_flag_bit, None);
            }
        }
    }

    #[test]
    fn exponent_scale_table() {
        assert_eq!(EXP_SCALE[0], 1.0);
        assert_eq!(EXP_SCALE[1], 0.5);
        assert_eq!(EXP_SCALE[24], 1.0 / 16_777_216.0);
    }

    #[test]
    fn ceil_log2_values() {
        assert_eq!(ceil_log2(1), 0);
        assert_eq!(ceil_log2(2), 1);
        assert_eq!(ceil_log2(3), 2);
        assert_eq!(ceil_log2(1536), 11);
        assert_eq!(ceil_log2(2048), 11);
        assert_eq!(ceil_log2(2049), 12);
    }

    /// Clause 4.4.4: `auxdatae` sits 18 bits from the end of the syncframe,
    /// `auxdatal` in the 14 bits before it, and the user data ends where
    /// `auxdatal` begins. Nothing is scanned, so the reader has to land on the
    /// bit and not near it.
    #[test]
    fn auxdata_is_read_from_the_end_of_the_frame() {
        let bits = 512usize;
        let mut frame = vec![0u8; bits / 8];
        let set = |frame: &mut Vec<u8>, i: usize| frame[i >> 3] |= 0x80 >> (i & 7);

        // no auxdatae: nothing to read
        assert_eq!(read_auxdata(&frame, 0), (Vec::new(), false));

        // 24 bits of user data, 0xA5 0x3C 0xF0
        let payload = [0xA5u8, 0x3C, 0xF0];
        let len = 24usize;
        set(&mut frame, bits - 18); // auxdatae
        for i in 0..14 {
            if len & (1 << (13 - i)) != 0 {
                set(&mut frame, bits - 32 + i); // auxdatal, most significant first
            }
        }
        let start = bits - 32 - len;
        for i in 0..len {
            if payload[i >> 3] & (0x80 >> (i & 7)) != 0 {
                set(&mut frame, start + i);
            }
        }
        assert_eq!(read_auxdata(&frame, 0), (payload.to_vec(), false));

        // a length that reaches back into the audio blocks is an overrun, not
        // a read
        assert_eq!(read_auxdata(&frame, start + 1), (Vec::new(), true));

        // and a length longer than the frame is an overrun, not a subtraction
        // that wraps: the robustness suite found this within a second
        let mut wild = vec![0u8; bits / 8];
        set(&mut wild, bits - 18);
        for i in 0..14 {
            set(&mut wild, bits - 32 + i); // auxdatal = 16 383, far past the frame
        }
        assert_eq!(read_auxdata(&wild, 0), (Vec::new(), true));
    }

    #[test]
    fn group_counts_match_clause_6_1_3() {
        // endmant 253 (chbwcod 60): d15 84 groups, d25 42, d45 21
        assert_eq!(nchgrps(EXP_D15, 253), 84);
        assert_eq!(nchgrps(EXP_D25, 253), 42);
        assert_eq!(nchgrps(EXP_D45, 253), 21);
        // coupled channel ending at 37: d15 12 groups
        assert_eq!(nchgrps(EXP_D15, 37), 12);
    }

    #[test]
    fn noise_is_bounded_and_not_constant() {
        let mut n = Noise::default();
        let vals: Vec<f64> = (0..1000).map(|_| n.uniform()).collect();
        assert!(vals.iter().all(|v| v.abs() <= 1.0));
        assert!(vals.iter().any(|v| *v > 0.6) && vals.iter().any(|v| *v < -0.6));
        let rms = (vals.iter().map(|v| v * v).sum::<f64>() / 1000.0).sqrt();
        assert!((rms - 1.0 / 3f64.sqrt()).abs() < 0.04, "rms {rms:.4}");
        let mean: f64 = vals.iter().sum::<f64>() / 1000.0;
        assert!(mean.abs() < 0.1);
    }

    fn header_of(syntax: Syntax, stream_type: StreamType) -> FrameHeader {
        FrameHeader {
            syntax,
            stream_type,
            substream_id: 0,
            frame_bytes: 768,
            fscod: 0,
            fscod2: None,
            sample_rate: 48_000,
            blocks: 6,
            acmod: 7,
            lfeon: true,
            bsid: if syntax == Syntax::Ac3 { 8 } else { 16 },
            frmsizecod: None,
        }
    }

    /// `code` in the first `width` bits of a frame's worth of zeros.
    fn frame_that_begins_with(code: u32, width: u32) -> [u8; 768] {
        let mut frame = [0u8; 768];
        frame[..4].copy_from_slice(&(code << (32 - width)).to_be_bytes());
        frame
    }

    /// Five quantisers have codes the standard gives no meaning: the groups
    /// of three 3-level mantissas above 26, of three 5-level above 124 and
    /// of two 11-level above 120, and the codes 7 and 15 of a 7-level and a
    /// 15-level mantissa. Dolby's decoder reads every mantissa of such a
    /// code as the top level of its quantiser: each of the seventeen codes
    /// was written into a frame of a clean stream and the mantissas solved
    /// for from what it decodes, and with these values the frame stands
    /// against its decode where the frames before it stand, 128.7 dB
    /// (`docs/audit/evidence/engine-round-2026-11/64-mantissa-codes-above-their-range.json`).
    /// A frame with such a code was refused, and a track of a library had
    /// one that FFmpeg and Dolby's decoder decode.
    #[test]
    fn a_mantissa_code_above_its_range_is_the_top_level_of_its_quantiser() {
        let h = header_of(Syntax::Ac3, StreamType::Independent);
        // the bap, the bits of a code, the codes above the range, the
        // mantissas of a code, the top level
        let quantisers: [(u8, u32, std::ops::RangeInclusive<u32>, usize, i32); 5] = [
            (1, 5, 27..=31, 3, 21845),
            (2, 7, 125..=127, 3, 26214),
            (3, 3, 7..=7, 1, 28087),
            (4, 7, 121..=127, 2, 29789),
            (5, 4, 15..=15, 1, 30583),
        ];
        let mut codes = 0;
        for (bap, width, above, count, top) in quantisers {
            for code in above {
                let frame = frame_that_begins_with(code, width);
                let mut p = Parser::new(&frame, &h, Options::default());
                let mut m = Mantissas::default();
                for n in 0..count {
                    assert_eq!(
                        p.read_mantissa::<true>(bap, &mut m)
                            .expect("a code is read, whatever it is"),
                        Some(f64::from(top) / 32768.0),
                        "bap {bap}, code {code}, mantissa {n}"
                    );
                }
                assert_eq!(
                    p.r.position(),
                    width as usize,
                    "bap {bap}, code {code}: a code is the bits it is"
                );
                assert!(
                    p.coverage.mantissa_code_above_range,
                    "bap {bap}, code {code}: the frame does not say it had one"
                );
                let mut unread = Parser::new(&frame, &h, Options::default());
                let mut group = Mantissas::default();
                for _ in 0..count {
                    unread.read_mantissa::<false>(bap, &mut group).unwrap();
                }
                assert_eq!(unread.r.position(), p.r.position());
                assert_eq!(unread.coverage, p.coverage);
                codes += 1;
            }
        }
        assert_eq!(codes, 17);
    }

    /// The highest code of each range, and the lowest, read as what they
    /// are, to the nearest `2^-15`, and a frame of them does not say it had a
    /// code above its range.
    #[test]
    fn a_mantissa_code_within_its_range_is_what_it_was() {
        let h = header_of(Syntax::Ac3, StreamType::Independent);
        let cases: [(u8, u32, u32, &[i32]); 11] = [
            (1, 5, 26, &[21845, 21845, 21845]),
            (1, 5, 0, &[-21845, -21845, -21845]),
            (2, 7, 124, &[26214, 26214, 26214]),
            (2, 7, 0, &[-26214, -26214, -26214]),
            (3, 3, 6, &[28087]),
            (3, 3, 4, &[9362]),
            (3, 3, 0, &[-28087]),
            (4, 7, 120, &[29789, 29789]),
            (4, 7, 1, &[-29789, -23831]),
            (5, 4, 14, &[30583]),
            (5, 4, 0, &[-30583]),
        ];
        for (bap, width, code, want) in cases {
            let frame = frame_that_begins_with(code, width);
            let mut p = Parser::new(&frame, &h, Options::default());
            let mut m = Mantissas::default();
            for (n, &v) in want.iter().enumerate() {
                assert_eq!(
                    p.read_mantissa::<true>(bap, &mut m)
                        .expect("a code of the range"),
                    Some(f64::from(v) / 32768.0),
                    "bap {bap}, code {code}, mantissa {n}"
                );
            }
            assert!(
                !p.coverage.mantissa_code_above_range,
                "bap {bap}, code {code} is within its range"
            );
        }
    }

    #[test]
    fn inspection_keeps_the_block_shape_without_calculating_eac3_coefficients() {
        let mut heard_nonzero = false;
        for bytes in fixture_frames("../oadec-cli/tests/fixtures/authored-scene.ec3") {
            let opts = Options {
                dither: false,
                samples: false,
                ..Options::default()
            };
            let decoded = Frame::parse(&bytes, &mut Noise::default(), opts).unwrap();
            let inspected = Frame::inspect(&bytes, &mut Noise::default()).unwrap();
            assert_eq!(inspected.end_bit, decoded.end_bit);
            assert_eq!(inspected.blocks.len(), decoded.blocks.len());
            for (inspect, full) in inspected.blocks.iter().zip(&decoded.blocks) {
                assert_eq!(inspect.coeffs.len(), full.coeffs.len());
                assert!(inspect.coeffs.iter().flatten().all(|&v| v == 0.0));
                heard_nonzero |= full.coeffs.iter().flatten().any(|&v| v != 0.0);
            }
        }
        assert!(heard_nonzero);
    }

    #[test]
    fn inspection_shares_groups_across_slots_and_checks_the_short_word() {
        let h = header_of(Syntax::Eac3, StreamType::Independent);
        let mut p = Parser::new(&[0xf8], &h, Options::default());
        p.bap[0][0] = 1;
        p.bap[CPL][0] = 1;
        p.bap[LFE][0] = 1;
        p.bap[LFE][1] = 15;
        p.cplend = 1;
        let mut groups = Mantissas::default();
        let mut noise = Noise::default();
        let mut out = [0.0; N];
        p.read_channel_mantissas::<false>(0, 0, 0, 1, &mut groups, false, &mut noise, &mut out)
            .unwrap();
        p.read_coupling_mantissas::<false>(&mut groups).unwrap();
        let error = p.read_channel_mantissas::<false>(
            LFE,
            0,
            0,
            2,
            &mut groups,
            false,
            &mut noise,
            &mut out,
        );
        assert_eq!(
            error,
            Err(Eac3Error::Bits(oadec_bits::BitError {
                position: 5,
                requested: usize::from(QUANT_BITS[15]),
                available: 3,
            }))
        );
        assert!(p.coverage.mantissa_code_above_range);
    }

    /// Measured on Dolby's decoder: a frame of an independent E-AC-3
    /// substream draws the run of its own tail word, and an AC-3 stream and
    /// a dependent substream go on from frame to frame, whatever stands at
    /// the tail of their frames.
    #[test]
    fn only_a_frame_of_an_independent_e_ac_3_substream_seeds_its_dither() {
        assert!(seeds_its_dither(&header_of(
            Syntax::Eac3,
            StreamType::Independent
        )));
        assert!(!seeds_its_dither(&header_of(
            Syntax::Eac3,
            StreamType::Dependent
        )));
        assert!(!seeds_its_dither(&header_of(
            Syntax::Ac3,
            StreamType::Independent
        )));
        // not measured: an independent substream like the first
        assert!(seeds_its_dither(&header_of(
            Syntax::Eac3,
            StreamType::Converted
        )));
    }

    /// The third channel of a frame of a 5.1 E-AC-3 stream whose tail word is
    /// 0x150A: its coefficients 79, 80 and 83 got no bits, and Dolby's decode
    /// has these numbers there, in units of `2^-15` over the exponent, in
    /// the first block and in the fourth. A coefficient with bits keeps what
    /// the transform across the blocks gave it, and a channel that does not
    /// ask for dither gets none.
    #[test]
    fn a_hybrid_transform_channel_takes_its_dither_block_by_block() {
        let h = header_of(Syntax::Eac3, StreamType::Independent);
        let frame = [0u8; 768];
        let mut p = Parser::new(&frame, &h, Options::default());
        p.aht_bare = vec![Vec::new(); NCH];
        p.aht_bare[2] = vec![79, 80, 83];
        p.exps[2][79] = 10;
        p.exps[2][80] = 12;
        p.exps[2][83] = 7;
        let mut noise = Noise::default();
        noise.dither.seed_from_frame(0x150A);
        let mut first = [0.25f64; N];
        p.aht_dither(2, 0, true, &mut noise, &mut first);
        let whole = |v: f64, exp: i32| (v * 2f64.powi(exp + 15)).round() as i64;
        assert_eq!(
            [
                whole(first[79], 10),
                whole(first[80], 12),
                whole(first[83], 7)
            ],
            [-1676, 31064, -7890]
        );
        assert!(
            first
                .iter()
                .enumerate()
                .all(|(bin, &v)| [79, 80, 83].contains(&bin) || v == 0.25)
        );
        let mut fourth = [0.0f64; N];
        p.aht_dither(2, 3, true, &mut noise, &mut fourth);
        assert_eq!(
            [
                whole(fourth[79], 10),
                whole(fourth[80], 12),
                whole(fourth[83], 7)
            ],
            [-35220, -35862, -9648]
        );
        // a second time in the first block: the block goes on, it does not start again
        let mut again = [0.0f64; N];
        p.aht_dither(2, 0, true, &mut noise, &mut again);
        assert_eq!(
            [
                whole(again[79], 10),
                whole(again[80], 12),
                whole(again[83], 7)
            ],
            [11602, 1524, -17946]
        );
        let mut silent = [0.25f64; N];
        let before = noise.dither.clone();
        p.aht_dither(2, 1, false, &mut noise, &mut silent);
        assert!(silent.iter().all(|&v| v == 0.25));
        assert_eq!(noise.dither, before, "a channel without dither drew");
    }

    /// Gain-adaptive mantissas, in units of `2^-15`: each case is `hebap`, the
    /// gain, whether the code is one behind a tag, the code and the value.
    #[test]
    fn a_gain_adaptive_mantissa_is_worked_out_in_whole_numbers() {
        let h = header_of(Syntax::Eac3, StreamType::Independent);
        for (hebap, gain, large, code, want) in [
            (8u8, 1u8, false, 1i32, 9362),
            (8, 1, false, -3, -28086),
            (9, 1, false, 5, 21845),
            (19, 1, false, -32768, -32768),
            // the lowest code of gain 1, past 16 bits
            (8, 1, false, -4, -37449),
            (8, 2, false, 1, 8192),
            (9, 4, false, -1, -4096),
            (8, 2, true, 1, 27306),
            (8, 2, true, -1, -16384),
            (8, 2, true, -2, -27306),
            (8, 4, true, 2, 22235),
            (8, 4, true, -3, -22235),
        ] {
            let m = u32::from(HEBAP_BITS[usize::from(hebap)]);
            let small = if gain == 4 {
                m - 2
            } else {
                m - u32::from(gain == 2)
            };
            let cut = |code: i32, bits: u32| code as u32 & ((1 << bits) - 1);
            let (word, width) = if large {
                let bits = if gain == 2 { m - 1 } else { m };
                (1 << (small - 1 + bits) | cut(code, bits), small + bits)
            } else {
                (cut(code, small), small)
            };
            let frame = frame_that_begins_with(word, width);
            let mut p = Parser::new(&frame, &h, Options::default());
            assert_eq!(
                p.read_gaq_mantissa::<true>(hebap, m, gain).unwrap(),
                want,
                "hebap {hebap}, gain {gain}, code {code}"
            );
            assert_eq!(p.r.position(), width as usize);
            for len in 0..=frame.len() {
                let mut decoded = Parser::new(&frame[..len], &h, Options::default());
                let mut skipped = Parser::new(&frame[..len], &h, Options::default());
                let value = decoded.read_gaq_mantissa::<true>(hebap, m, gain);
                let dummy = skipped.read_gaq_mantissa::<false>(hebap, m, gain);
                assert_eq!(value.map(|_| ()), dummy.map(|_| ()));
                assert_eq!(decoded.r.position(), skipped.r.position());
            }
        }
    }

    /// The exponents rematrixing finds: the stream's, and in a
    /// hybrid-transform channel those of the values, of the dither, and none.
    #[test]
    fn rematrixing_finds_the_exponent_each_coefficient_is_held_with() {
        let h = stereo_header();
        let frame = [0u8; 768];
        let mut p = stereo_extension(&frame, &h);
        p.exps[0] = [6; N];
        // 20: coded, 21: coded and nought, 22 and 23: without bits
        p.aht_bare = vec![vec![22, 23]; NCH];
        let mut coef = [0.0f64; N];
        coef[20] = 20000.0 * fixed::pow2(-15 - 9);
        coef[22] = 0.25;
        let found = |p: &Parser| p.held_exponents(0, 24, &coef)[20..25].to_vec();
        assert_eq!(found(&p), [6, 6, 6, 6, fixed::NOUGHT]);
        p.ahtinu[0] = -1;
        assert_eq!(found(&p), [9, fixed::NOUGHT, 5, 5, fixed::NOUGHT]);
        // without dither those without bits are nought and take no part
        coef[22] = 0.0;
        let found = |p: &Parser| p.held_exponents(0, 24, &coef)[20..25].to_vec();
        p.dithflag[0] = false;
        assert_eq!(
            found(&p),
            [
                9,
                fixed::NOUGHT,
                fixed::NOUGHT,
                fixed::NOUGHT,
                fixed::NOUGHT
            ]
        );
        p.dithflag[0] = true;
        p.opts.dither = false;
        assert_eq!(
            found(&p),
            [
                9,
                fixed::NOUGHT,
                fixed::NOUGHT,
                fixed::NOUGHT,
                fixed::NOUGHT
            ]
        );
    }

    /// With the hybrid transform and without it, each channel is taken from
    /// the exponent of its own.
    #[test]
    fn rematrixing_takes_each_channel_from_its_own_exponent() {
        let h = stereo_header();
        let frame = [0u8; 768];
        for aht in [0, -1] {
            let mut p = stereo_extension(&frame, &h);
            p.aht_bare = vec![Vec::new(); NCH];
            p.ahtinu[0] = aht;
            p.ahtinu[1] = aht;
            (p.exps[0][20], p.exps[1][20]) = (14, 12);
            let mut coef = vec![[0.0f64; N]; 2];
            // the second is at full 15 bits, as the transform leaves it
            coef[0][20] = -17873.0 * fixed::pow2(-15 - 14);
            coef[1][20] = 16388.0 * fixed::pow2(-15 - 12);
            p.rematrix(false, &mut coef);
            assert_eq!(coef[0][20], 11919.0 * fixed::pow2(-15 - 12), "{aht}");
            assert_eq!(coef[1][20], -20857.0 * fixed::pow2(-15 - 12), "{aht}");
        }
    }

    /// Enhanced coupling by the band amplitude: 27/32 of a level of 2/3 is
    /// rounded down to 15 bits.
    #[test]
    fn enhanced_coupling_rounds_the_product_down() {
        let h = header_of(Syntax::Eac3, StreamType::Independent);
        let frame = [0u8; 768];
        let mut p = Parser::new(&frame, &h, Options::default());
        (p.cplstrt, p.cplend, p.necplbnd) = (13, 19, 1);
        p.ecplbnd_start[..2].copy_from_slice(&[13, 19]);
        p.chincpl[1] = true;
        p.ecplamp[1][0] = 1;
        p.exps[CPL] = [3; N];
        let mut cpl = vec![Some(-21845.0 / 32768.0); 6];
        cpl[5] = None;
        let mut noise = Noise::default();
        let mut want = noise.dither.clone();
        let mut coef = vec![[0.5f64; N]; p.nf];
        p.decouple_by_amplitude(2, &cpl, &mut noise, &mut coef);
        // -21845 * 27 / 32 = -18431.71875
        assert_eq!(coef[1][13..18], [-18432.0 / 32768.0; 5]);
        assert_eq!(coef[1][18], floor15(want.coupled(2, 1) / 8.0 * 27.0 / 32.0));
        assert_eq!([coef[1][12], coef[1][19], coef[0][13]], [0.5; 3]);
    }

    /// A phase flag turns the sign of the right channel's band after the
    /// product is rounded down, as the decoder supposes (no stream at hand
    /// has a phase flag): 2/3 times a coordinate of 27/32 is 18431,71875
    /// units of 2^-15, rounded down 18431, turned -18431; turned first and
    /// then rounded it would be -18432.
    #[test]
    fn a_phase_flag_turns_the_rounded_product() {
        let mut h = header_of(Syntax::Eac3, StreamType::Independent);
        (h.acmod, h.lfeon) = (2, false);
        let frame = [0u8; 768];
        let mut p = Parser::new(&frame, &h, Options::default());
        (p.cplstrt, p.ncplsubnd, p.cplend) = (37, 2, 61);
        p.chincpl = [true; MAX_FBW];
        p.dithflag = [false; MAX_FBW];
        p.phsflginu = true;
        p.phsflg[1] = true;
        for co in &mut p.cplco[..2] {
            co[..2].fill(27.0 / 32.0 / 8.0);
        }
        let cpl = vec![Some(21845.0 / 32768.0); 24];
        let mut noise = Noise::default();
        let mut coef = vec![[0.5f64; N]; p.nf];
        p.decouple(0, &cpl, &mut noise, &mut coef);
        let down = 18431.0 / 32768.0;
        assert_eq!(coef[0][37..61], [down; 24], "the left channel has no flag");
        assert_eq!(
            coef[1][37..49],
            [down; 12],
            "the flag of sub-band 0 is clear"
        );
        assert_eq!(coef[1][49..61], [-down; 12]);
        assert_eq!([coef[0][36], coef[1][61]], [0.5; 2]);
    }

    /// Three gains go in one word of five bits, and 27 to 31 give the first of
    /// them no value: how long the codes behind it are is not known then, and
    /// the frame is refused.
    #[test]
    fn a_composite_gain_above_26_is_refused() {
        let h = header_of(Syntax::Eac3, StreamType::Independent);
        let read = |word: u8| {
            // two bits of `gaqmod`, 3, and five of the word
            let mut frame = [0u8; 768];
            frame[0] = 0b1100_0000 | word << 1;
            let mut p = Parser::new(&frame, &h, Options::default());
            p.pre_mant = vec![vec![[0; N]; MAX_BLOCKS]; NCH];
            p.aht_bare = vec![Vec::new(); NCH];
            p.bap[2][70] = 8;
            p.read_aht_mantissas::<true>(2, 70, 71)
        };
        assert_eq!(read(26), Ok(()));
        for word in 27..32 {
            assert_eq!(
                read(word),
                Err(Eac3Error::Syntax("composite GAQ gain above 26"))
            );
        }
    }

    /// The coefficients of a hybrid-transform channel that got no bits are
    /// put down when its mantissas are read, in order and for this frame
    /// only, and nothing is left for the transform across the blocks.
    #[test]
    fn the_coefficients_without_bits_of_a_hybrid_transform_channel_are_noted() {
        let h = header_of(Syntax::Eac3, StreamType::Independent);
        // two bits of `gaqmod`, and no mantissa has any
        let frame = [0u8; 768];
        let mut p = Parser::new(&frame, &h, Options::default());
        p.pre_mant = vec![vec![[5; N]; MAX_BLOCKS]; NCH];
        p.aht_bare = vec![Vec::new(); NCH];
        p.aht_bare[2] = vec![1, 2, 3];
        p.read_aht_mantissas::<true>(2, 70, 76).unwrap();
        assert_eq!(p.aht_bare[2], [70, 71, 72, 73, 74, 75]);
        assert!(p.aht_bare[1].is_empty());
        for n in 0..MAX_BLOCKS {
            assert!(p.pre_mant[2][n][70..76].iter().all(|&v| v == 0));
            assert!(p.pre_mant[2][n][76] == 5 && p.pre_mant[2][n][69] == 5);
        }
    }

    /// A coupling channel coded with the hybrid transform, in a frame of a 5.1
    /// E-AC-3 stream: what its coefficients without bits (`hebap` 0) give
    /// the coupled channels with the dither off, whatever fill is chosen,
    /// and with no fill.
    ///
    /// Annex E says nothing of these coefficients. This decoder gives the
    /// coupled channels zero there and draws nothing unless
    /// [`AhtCouplingFill::Dolby`] is chosen and the dither is on
    /// (`aht_coupling_zero_bins_follow_the_identified_fill`): with the dither
    /// off a decode is the same to the bit whatever is chosen, and with
    /// [`AhtCouplingFill::None`] it is the one the standard has.
    #[test]
    #[allow(
        clippy::needless_range_loop,
        reason = "the channel index addresses several parallel arrays"
    )]
    fn no_dither_output_is_b0_for_aht_coupled_frames() {
        let h = header_of(Syntax::Eac3, StreamType::Independent);
        // two bits of `gaqmod`, then the index of every vector: all zero
        let frame = [0u8; 768];
        let no_dither = Options {
            dither: false,
            ..Options::default()
        };
        for (opts, fill) in [
            (no_dither, AhtCouplingFill::None),
            (no_dither, AhtCouplingFill::Dolby),
            (Options::default(), AhtCouplingFill::None),
        ] {
            let mut p = Parser::new(&frame, &h, opts);
            p.fill = fill;
            // coupling from coefficient 109 in seven sub-bands, every
            // full-bandwidth channel in it and asking for dither
            p.ncplsubnd = 7;
            p.cplstrt = 109;
            p.cplend = p.cplstrt + p.ncplsubnd * Coupling::SUB_BAND;
            p.chincpl = [true; MAX_FBW];
            p.dithflag = [true; MAX_FBW];
            for ch in 0..p.nf {
                for s in 0..p.ncplsubnd {
                    p.cplco[ch][s] = (1 + ch + s) as f64 / 64.0;
                }
            }
            // every third coefficient a vector of `hebap` 1, the rest none
            p.pre_mant = vec![vec![[0; N]; MAX_BLOCKS]; NCH];
            p.aht_bare = vec![Vec::new(); NCH];
            for bin in p.cplstrt..p.cplend {
                p.exps[CPL][bin] = 6 + (bin % 5) as u8;
                p.bap[CPL][bin] = u8::from(bin % 3 == 0);
            }
            p.read_aht_mantissas::<true>(CPL, p.cplstrt, p.cplend)
                .unwrap();
            p.ahtinu[CPL] = -1;
            let bare = p.aht_bare[CPL].clone();
            assert_eq!(bare.len(), 2 * (p.cplend - p.cplstrt) / 3);

            let mut noise = Noise::default();
            noise.dither.seed_from_frame(0x150A);
            let (state, dither) = (noise.state, noise.dither.clone());
            let mut carried = false;
            for blk in 0..MAX_BLOCKS {
                let mut plain = [0.0f64; N];
                p.aht_block(CPL, blk, &mut plain);
                assert_ne!(plain[p.cplend - 1], 0.0, "the last one has bits");
                let cpl_vals = p.aht_coupling_block(blk);
                let mut coef = vec![[0.25f64; N]; p.nf + 1];
                p.decouple(blk, &cpl_vals, &mut noise, &mut coef);
                for ch in 0..p.nf {
                    for s in 0..p.ncplsubnd {
                        let co = p.cplco[ch][s] * 8.0;
                        let first = p.cplstrt + s * Coupling::SUB_BAND;
                        for bin in first..first + Coupling::SUB_BAND {
                            let want = if bare.contains(&bin) {
                                0.0
                            } else {
                                floor15(plain[bin] * co)
                            };
                            assert_eq!(
                                coef[ch][bin].to_bits(),
                                want.to_bits(),
                                "{opts:?} {fill:?} block {blk} channel {ch} bin {bin}"
                            );
                            carried |= !bare.contains(&bin) && coef[ch][bin] != 0.0;
                        }
                    }
                    let mut outside = coef[ch][..p.cplstrt].iter().chain(&coef[ch][p.cplend..]);
                    assert!(outside.all(|&v| v == 0.25), "channel {ch}");
                }
                assert!(coef[p.nf].iter().all(|&v| v == 0.25), "the LFE");
            }
            assert!(carried, "the coefficients with bits gave nothing");
            assert_eq!(noise.state, state, "{opts:?} {fill:?}: the noise moved");
            assert_eq!(
                noise.dither, dither,
                "{opts:?} {fill:?}: a dither was drawn"
            );
        }
    }

    /// A coupling channel coded with the hybrid transform in a frame of a 5.1
    /// E-AC-3 stream, coupled into every full-bandwidth channel, all of them
    /// asking for dither: coefficient `bin` is the first of the coupling
    /// channel without bits (`hebap` 0), the coefficients before it in the
    /// region have bits. `aht_bare[CPL]` is read off the same zero frame as
    /// in `no_dither_output_is_b0_for_aht_coupled_frames`.
    fn hybrid_coupling<'a>(
        frame: &'a [u8],
        h: &'a FrameHeader,
        opts: Options,
        fill: AhtCouplingFill,
        bin: usize,
        exp: u8,
        co8: f64,
    ) -> Parser<'a> {
        let cplstrt = 37 + Coupling::SUB_BAND * ((bin - 37) / Coupling::SUB_BAND);
        let p = coupled_hybrid_parser(frame, h, opts, fill, (cplstrt, 2), exp, co8, &|b| b < bin);
        assert_eq!(p.aht_bare[CPL].first(), Some(&bin));
        p
    }

    /// The parser of [`hybrid_coupling`], its coupling region `sub_bands`
    /// sub-bands from `cplstrt`, and the coefficients `with_bits` names
    /// given `hebap` 1, the others none.
    #[allow(
        clippy::too_many_arguments,
        reason = "each is one setting of the frame under test"
    )]
    fn coupled_hybrid_parser<'a>(
        frame: &'a [u8],
        h: &'a FrameHeader,
        opts: Options,
        fill: AhtCouplingFill,
        (cplstrt, sub_bands): (usize, usize),
        exp: u8,
        co8: f64,
        with_bits: &dyn Fn(usize) -> bool,
    ) -> Parser<'a> {
        let mut p = Parser::new(frame, h, opts);
        p.fill = fill;
        p.cplstrt = cplstrt;
        p.ncplsubnd = sub_bands;
        p.cplend = p.cplstrt + p.ncplsubnd * Coupling::SUB_BAND;
        p.chincpl = [true; MAX_FBW];
        p.dithflag = [true; MAX_FBW];
        for ch in 0..p.nf {
            for s in 0..p.ncplsubnd {
                p.cplco[ch][s] = co8 / 8.0;
            }
        }
        p.pre_mant = vec![vec![[0; N]; MAX_BLOCKS]; NCH];
        p.aht_bare = vec![Vec::new(); NCH];
        for b in p.cplstrt..p.cplend {
            p.exps[CPL][b] = exp;
            p.bap[CPL][b] = u8::from(with_bits(b));
        }
        p.read_aht_mantissas::<true>(CPL, p.cplstrt, p.cplend)
            .unwrap();
        p.ahtinu[CPL] = -1;
        p
    }

    /// The coefficients of every block of a frame of `p`, decoupled with the
    /// dither seeded from `tail`.
    fn decoupled(p: &Parser, tail: u16, noise: &mut Noise) -> Vec<Vec<[f64; N]>> {
        noise.dither.seed_from_frame(tail);
        (0..MAX_BLOCKS)
            .map(|blk| {
                let cpl_vals = p.aht_coupling_block(blk);
                let mut coef = vec![[0.0f64; N]; p.nf + 1];
                p.decouple(blk, &cpl_vals, noise, &mut coef);
                coef
            })
            .collect()
    }

    /// What Dolby's Reference Player 4.3 puts in a coefficient without bits
    /// of a coupling channel coded with the hybrid transform, read off its
    /// decode of a locally encoded stream: in the frame whose tail word is
    /// the first number, at coefficient `bin` of the centre, the first of
    /// the frame without bits in every block, over the exponent `exp` and the
    /// coordinate `co8` (`cplco` times 8), rounded to whole units of `2^-15`,
    /// one number a block. Seven such frames of four streams (round 8, WP2a
    /// step 1, `docs/eac3.md`).
    const DOLBY_HYBRID_COUPLING_FILL: [(u16, usize, u8, f64, [i32; MAX_BLOCKS]); 7] = [
        (
            0x145F,
            157,
            9,
            0.210_937_5,
            [21273, 46630, 26916, 2902, 33862, 5594],
        ),
        (
            0xCEF0,
            160,
            9,
            0.210_937_5,
            [6598, 27623, 31710, 6302, 17220, 43259],
        ),
        (
            0x3274,
            192,
            9,
            0.234_375,
            [-25168, 4698, -34809, -7700, 640, 21776],
        ),
        (
            0xF42F,
            136,
            9,
            0.1875,
            [22021, -19688, -2264, 35241, -19928, -7072],
        ),
        (
            0x273C,
            96,
            10,
            0.210_937_5,
            [12508, 21478, 28251, 18946, -18218, 4192],
        ),
        (
            0x88B6,
            106,
            9,
            0.210_937_5,
            [-16442, 9864, 22165, -38867, 48882, 45397],
        ),
        (
            0x8BB7,
            103,
            12,
            0.328_125,
            [34533, 9618, 20555, 27413, -1874, 14475],
        ),
    ];

    /// The fill of [`AhtCouplingFill::Dolby`] against Dolby's numbers, ±2
    /// units of `2^-15` a block: Dolby's are read through its 32-bit float
    /// output and a transform and stand up to a few tenths of a unit off
    /// whole numbers, and the rule's values are even, so a value the rule
    /// draws from another state or at another size misses by thousands
    /// (`a_coefficient_of_the_hybrid_transform_takes_the_blocks_draw_sqrt_6_as_large`).
    /// Each coupled channel is held on its own: the centre to Dolby's
    /// numbers, and each other channel to a fill of its own that does not
    /// move when the others take none.
    #[test]
    #[allow(
        clippy::needless_range_loop,
        reason = "the channel index addresses several parallel arrays"
    )]
    fn aht_coupling_zero_bins_follow_the_identified_fill() {
        const CENTRE: usize = 1;
        let tolerance = 2;
        let h = header_of(Syntax::Eac3, StreamType::Independent);
        let frame = [0u8; 768];
        for (tail, bin, exp, co8, dolby) in DOLBY_HYBRID_COUPLING_FILL {
            let p = hybrid_coupling(
                &frame,
                &h,
                Options::default(),
                AhtCouplingFill::Dolby,
                bin,
                exp,
                co8,
            );
            let mut noise = Noise::default();
            let all = decoupled(&p, tail, &mut noise);
            let scale = EXP_SCALE[usize::from(exp)] * co8 / 32768.0;
            for blk in 0..MAX_BLOCKS {
                let got = (all[blk][CENTRE][bin] / scale).round() as i32;
                assert!(
                    (got - dolby[blk]).abs() <= tolerance,
                    "tail {tail:#06x} bin {bin} block {blk}: {got}, Dolby's {}",
                    dolby[blk]
                );
            }
            // every other coupled channel: a fill of its own in every block,
            // which the others taking none does not move
            let bare = p.aht_bare[CPL].clone();
            for ch in (0..p.nf).filter(|&ch| ch != CENTRE) {
                let mut alone = hybrid_coupling(
                    &frame,
                    &h,
                    Options::default(),
                    AhtCouplingFill::Dolby,
                    bin,
                    exp,
                    co8,
                );
                alone.dithflag = [false; MAX_FBW];
                alone.dithflag[ch] = true;
                let by_itself = decoupled(&alone, tail, &mut Noise::default());
                for blk in 0..MAX_BLOCKS {
                    assert!(
                        bare.iter().any(|&b| all[blk][ch][b] != 0.0),
                        "tail {tail:#06x} block {blk} channel {ch}: no fill"
                    );
                    for &b in &bare {
                        assert_eq!(
                            by_itself[blk][ch][b].to_bits(),
                            all[blk][ch][b].to_bits(),
                            "tail {tail:#06x} block {blk} channel {ch} bin {b}: moved by the others"
                        );
                        for other in (0..p.nf).filter(|&o| o != ch) {
                            assert_eq!(by_itself[blk][other][b], 0.0, "channel {other} drew");
                        }
                    }
                }
            }
        }
    }

    /// What [`AhtCouplingFill::Dolby`] draws for the first three
    /// coefficients without bits of each full-bandwidth channel, block by
    /// block, in a frame whose tail word is 0x145F, in units of `2^-15`:
    /// what `tools/aht_cpl_fill.py draws --tail 0x145F --channel <ch>
    /// --count 3` prints, the rule stated again apart from the decoder. The
    /// centre's first in each block is the one Dolby's decode was read at
    /// (`DOLBY_HYBRID_COUPLING_FILL`, within one unit).
    const RULE_DRAWS_0X145F: [[[i32; 3]; MAX_BLOCKS]; MAX_FBW] = [
        [
            [-27056, 43110, 17084],
            [-12168, -17424, -6800],
            [-17934, 7198, 16172],
            [25788, 41012, 39526],
            [-33118, -11118, -5052],
            [21150, 32244, -7734],
        ],
        [
            [21274, 29598, 23206],
            [46630, -32384, -39316],
            [26916, 23352, -52348],
            [2902, 128, 2258],
            [33862, -16842, -232],
            [5594, -19158, -29914],
        ],
        [
            [-25930, -6008, 25248],
            [-29708, 26864, 5536],
            [-5086, -6918, -18478],
            [-28028, -40322, 12482],
            [-23402, -28144, 40970],
            [-36796, -30826, 25386],
        ],
        [
            [17314, 116, 5668],
            [12088, -5650, -26466],
            [-45688, -18684, 7348],
            [44600, -20834, -44782],
            [27630, -23324, -1420],
            [25314, 3750, -11578],
        ],
        [
            [38464, 2158, -9292],
            [-42174, -17556, -10312],
            [37554, -41570, 23218],
            [4150, -10610, 6250],
            [16328, -38878, 3934],
            [13646, 2294, 41408],
        ],
    ];

    /// Finding B4 of the round 8 review: the fill of every coefficient
    /// without bits, not only the first, in every coupled channel, with
    /// coefficients that have bits between them.
    ///
    /// Every third coefficient of the coupling region has bits. Each
    /// coupled channel takes, block by block, one draw of its own coupled
    /// state at the size of the hybrid transform for each coefficient
    /// without bits in rising order, a coefficient with bits taking none
    /// (WP2a measured that rule over every such coefficient of the centre of
    /// five streams, `docs/eac3.md`; the first three of each block are held
    /// to the rule as `tools/aht_cpl_fill.py` states it, every one to the
    /// draws of [`Dither::coupled_hybrid`] in order). A coefficient with bits
    /// keeps what the transform across the blocks gives it, as without the
    /// fill, and nothing outside the region moves.
    #[test]
    #[allow(
        clippy::needless_range_loop,
        reason = "the channel index addresses several parallel arrays"
    )]
    fn aht_coupling_fill_draws_every_bare_bin_in_rising_order() {
        const TAIL: u16 = 0x145F;
        let (exp, co8) = (9u8, 0.210_937_5);
        let h = header_of(Syntax::Eac3, StreamType::Independent);
        let frame = [0u8; 768];
        let p = coupled_hybrid_parser(
            &frame,
            &h,
            Options::default(),
            AhtCouplingFill::Dolby,
            (109, 2),
            exp,
            co8,
            &|b| (b - 109) % 3 == 0,
        );
        let bare = p.aht_bare[CPL].clone();
        assert_eq!(bare.len(), 16);
        assert_eq!(bare[..3], [110, 111, 113]);
        let mut noise = Noise::default();
        let all = decoupled(&p, TAIL, &mut noise);
        let mut draws = Noise::default();
        draws.dither.seed_from_frame(TAIL);
        let unit = EXP_SCALE[usize::from(exp)];
        for blk in 0..MAX_BLOCKS {
            let mut plain = [0.0f64; N];
            p.aht_block(CPL, blk, &mut plain);
            for ch in 0..p.nf {
                let co = p.cplco[ch][0] * 8.0;
                for (k, &bin) in bare.iter().enumerate() {
                    let drawn = draws.dither.coupled_hybrid(blk, ch);
                    let want = floor15(drawn * unit * co);
                    assert_eq!(
                        all[blk][ch][bin].to_bits(),
                        want.to_bits(),
                        "block {blk} channel {ch} bin {bin}"
                    );
                    if let Some(rule) = RULE_DRAWS_0X145F[ch][blk].get(k) {
                        assert_eq!(
                            drawn,
                            f64::from(*rule) / 32768.0,
                            "block {blk} channel {ch}: draw {k}"
                        );
                    }
                }
                for bin in (p.cplstrt..p.cplend).filter(|b| !bare.contains(b)) {
                    assert_eq!(
                        all[blk][ch][bin].to_bits(),
                        floor15(plain[bin] * co).to_bits(),
                        "block {blk} channel {ch} bin {bin}: a coefficient with bits"
                    );
                }
                let mut outside = all[blk][ch][..p.cplstrt]
                    .iter()
                    .chain(&all[blk][ch][p.cplend..]);
                assert!(outside.all(|&v| v == 0.0), "block {blk} channel {ch}");
            }
            assert!(all[blk][p.nf].iter().all(|&v| v == 0.0), "the LFE");
        }
        // and every draw was taken, in that order, and no other
        assert_eq!(noise.dither, draws.dither);
    }

    /// Finding B4 of the round 8 review: the fill is drawn before spectral
    /// extension, so the notch at the border of its region takes it.
    ///
    /// The coupling region ends where spectral extension begins (coefficient
    /// 109), and the centre's coefficient 108, the last of the region and
    /// its first without bits, is the one the notch scales by the second
    /// tap of attenuation code 0. Dolby's decode was read there in a frame
    /// of a stream of a library whose tail word is 0x2CF2 (exponent 12, the
    /// coordinate 0,34375 over 8): the numbers below, read off it as those
    /// of `DOLBY_HYBRID_COUPLING_FILL` are and divided by the tap. One of
    /// them stands three units from the rule, which is why the vector is
    /// not among those held within two (round 8, decision D24). What this
    /// holds is the order: in every block the fill taken by the notch, as
    /// the decoder has it, is nearer Dolby's number than the fill the notch
    /// did not take.
    #[test]
    fn the_spectral_extension_notch_takes_the_fill() {
        const TAIL: u16 = 0x2CF2;
        const BIN: usize = 108;
        const CENTRE: usize = 1;
        const DOLBY: [i32; MAX_BLOCKS] = [-15604, 30679, -10528, 520, -38184, -15036];
        let (exp, co8) = (12u8, 0.343_75);
        let h = header_of(Syntax::Eac3, StreamType::Independent);
        let frame = [0u8; 768];
        let mut p = coupled_hybrid_parser(
            &frame,
            &h,
            Options::default(),
            AhtCouplingFill::Dolby,
            (97, 1),
            exp,
            co8,
            &|b| b < BIN,
        );
        assert_eq!(p.aht_bare[CPL], [BIN]);
        // spectral extension from coefficient 109, copied from 25, one band
        // of twelve, attenuation code 0 in the centre
        p.spxinu = true;
        p.spxstrtf = 0;
        p.spx_begin = 7;
        assert_eq!(usize::from(SPX_BAND_TABLE[p.spx_begin]), p.cplend);
        p.nspxbnds = 1;
        p.spxbndsz[0] = Coupling::SUB_BAND;
        p.chinspx[CENTRE] = true;
        p.spxatten[CENTRE] = Some(0);
        let tap = SPX_ATTEN[0][1];
        let scale = EXP_SCALE[usize::from(exp)] * co8 * tap / 32768.0;
        let mut noise = Noise::default();
        let all = decoupled(&p, TAIL, &mut noise);
        for (blk, &dolby) in DOLBY.iter().enumerate() {
            let mut coef = all[blk][CENTRE];
            let filled = coef[BIN];
            p.apply_spx(blk, CENTRE, &mut coef, &mut noise);
            assert_eq!(coef[BIN].to_bits(), (filled * tap).to_bits(), "block {blk}");
            let notched = coef[BIN] / scale;
            let not_notched = filled / scale;
            let dolby = f64::from(dolby);
            assert!(
                (notched - dolby).abs() < (not_notched - dolby).abs(),
                "block {blk}: {notched} notched, {not_notched} not, Dolby's {dolby}"
            );
        }
    }

    /// A 2/0 E-AC-3 block without coupling, every rematrixing band flagged,
    /// spectral extension from coefficient 109 in one band of twelve copied
    /// from 25 on, with no noise in it and the level it is copied at.
    fn stereo_extension<'a>(frame: &'a [u8], h: &'a FrameHeader) -> Parser<'a> {
        let mut p = Parser::new(frame, h, Options::default());
        p.nrematbd = 4;
        p.rematflg = [true; 4];
        p.spxinu = true;
        p.spxstrtf = 0;
        p.spx_begin = 7;
        p.nspxbnds = 1;
        p.spxbndsz[0] = 12;
        p.chinspx = [true, true, false, false, false];
        p.endmant[..2].copy_from_slice(&[109, 109]);
        for ch in 0..2 {
            p.sblend[ch][0] = 1.0;
            p.spxco[ch][0] = 1.0 / 32.0;
        }
        p
    }

    fn stereo_header() -> FrameHeader {
        FrameHeader {
            acmod: 2,
            lfeon: false,
            ..header_of(Syntax::Eac3, StreamType::Independent)
        }
    }

    /// Spectral extension copies the left and the right channel, not the sum
    /// and the difference they are coded as: Dolby's decode has the copies of
    /// left and right, and their level.
    #[test]
    fn spectral_extension_copies_what_rematrixing_gives() {
        let h = stereo_header();
        let frame = [0u8; 768];
        let p = stereo_extension(&frame, &h);
        let mut coef = vec![[0.0f64; N]; 2];
        coef[0][25..37].fill(0.5);
        coef[1][25..37].fill(0.125);
        p.rematrix_and_extend(0, false, &mut coef, &mut Noise::default());
        for i in 0..12 {
            assert_eq!([coef[0][25 + i], coef[1][25 + i]], [0.625, 0.375]);
            assert_eq!([coef[0][109 + i], coef[1][109 + i]], [0.625, 0.375]);
        }
    }

    /// Clause 6.5.4: rematrixing ends with the narrower of the two channels,
    /// whichever it is and whatever narrows it.
    #[test]
    fn rematrixing_ends_with_the_narrower_channel() {
        let h = stereo_header();
        let frame = [0u8; 768];
        let every = |p: &Parser| {
            let mut coef = vec![[0.5f64; N], [0.25f64; N]];
            p.rematrix_and_extend(0, false, &mut coef, &mut Noise::default());
            coef
        };
        // two bandwidths, no extension
        for (ends, end) in [([253, 133], 133), ([133, 253], 133), ([253, 253], 253)] {
            let mut p = stereo_extension(&frame, &h);
            p.spxinu = false;
            p.endmant[..2].copy_from_slice(&ends);
            let coef = every(&p);
            for (bin, (&l, &r)) in coef[0].iter().zip(&coef[1]).enumerate() {
                let l_want = if (13..end).contains(&bin) { 0.75 } else { 0.5 };
                assert_eq!([l, r], [l_want, 0.25], "{ends:?} bin {bin}");
            }
        }
        // one channel in spectral extension, the other ending below it
        let mut p = stereo_extension(&frame, &h);
        p.chinspx[1] = false;
        p.endmant[1] = 73;
        let coef = every(&p);
        assert_eq!([coef[0][72], coef[1][72]], [0.75, 0.25]);
        assert_eq!([coef[0][73], coef[1][73]], [0.5, 0.25]);
        assert_eq!([coef[0][108], coef[1][108]], [0.5, 0.25]);
    }

    /// The noise of spectral extension goes on in the channel's own dither
    /// state of the block, from where its coefficients without bits left it:
    /// a draw for every coefficient in rising order, those of a band with no
    /// noise in it too, whether the decode dithers or not.
    #[test]
    fn spectral_extension_draws_on_from_the_dither_of_the_channel() {
        let h = stereo_header();
        let frame = [0u8; 768];
        for dither in [true, false] {
            let mut p = stereo_extension(&frame, &h);
            p.opts.dither = dither;
            p.dithflag = [dither; MAX_FBW];
            p.nspxbnds = 2;
            p.spxbndsz[1] = 12;
            // the second band is noise alone
            p.nblend[1][1] = 1.0;
            p.spxco[1][1] = 1.0 / 32.0;
            let mut noise = Noise::default();
            let state = noise.state;
            for _ in 0..5 {
                noise.dither.own(3, 1);
            }
            let mut want = noise.dither.clone();
            let mut coef = vec![[0.0f64; N], [1.0f64; N]];
            p.chinspx[0] = false;
            p.rematflg = [false; 4];
            p.rematrix_and_extend(3, false, &mut coef, &mut noise);
            let mut draws = [0.0; 24];
            want.spx(3, 1, &mut draws);
            assert_eq!(coef[1][109..121], [1.0; 12]);
            assert_eq!(coef[1][121..133], draws[12..]);
            assert_eq!(noise.dither, want);
            assert_eq!(noise.state, state);
        }
    }

    /// Finding B4 of the round 8 review: enhanced coupling takes no fill.
    /// Enhanced coupling with a coupling channel coded with the hybrid
    /// transform was not measured; its paths take the coupling channel's
    /// coefficients as the transform across the blocks gives them, a value
    /// for every one and zero for those without bits, so that nothing is
    /// left for a dither to take, and the fill names none of them.
    #[test]
    fn enhanced_coupling_takes_no_fill() {
        let h = header_of(Syntax::Eac3, StreamType::Independent);
        let frame = [0u8; 768];
        let mut p = hybrid_coupling(
            &frame,
            &h,
            Options::default(),
            AhtCouplingFill::Dolby,
            157,
            9,
            0.210_937_5,
        );
        let bare = p.aht_bare[CPL].clone();
        assert_eq!(p.hybrid_fill_bins(), &bare[..]);
        p.ecplinu = true;
        assert!(p.hybrid_fill_bins().is_empty());
        for blk in 0..MAX_BLOCKS {
            let cpl_vals = p.aht_coupling_block(blk);
            for &b in &bare {
                assert_eq!(cpl_vals[b - p.cplstrt], Some(0.0), "block {blk} bin {b}");
            }
        }
        // decoupled all the same, nothing is drawn
        let mut noise = Noise::default();
        noise.dither.seed_from_frame(0x145F);
        let dither = noise.dither.clone();
        let all = decoupled(&p, 0x145F, &mut noise);
        assert_eq!(noise.dither, dither, "a dither was drawn");
        for (blk, block) in all.iter().enumerate() {
            for (ch, coef) in block.iter().enumerate().take(p.nf) {
                for &b in &bare {
                    assert_eq!(coef[b], 0.0, "block {blk} channel {ch} bin {b}");
                }
            }
        }
    }

    /// The 16 bits before `auxdatae`, the bit after it and the CRC: the end
    /// of the first frame of a 5.1 E-AC-3 stream, whose word is 0x17F4.
    #[test]
    fn the_tail_word_is_the_16_bits_that_end_18_bits_before_the_end() {
        let end = [0xFF, 0xFF, 0x00, 0x5F, 0xD0, 0x09, 0x02];
        assert_eq!(tail_word(&end), Some(0x17F4));
        // every bit of it, and none of its neighbours
        assert_eq!(tail_word(&[0x03, 0xFF, 0xFC, 0x00, 0x00]), Some(0xFFFF));
        assert_eq!(tail_word(&[0xFC, 0x00, 0x03, 0xFF, 0xFF]), Some(0));
        assert_eq!(tail_word(&[0x02, 0x00, 0x04, 0x00, 0x00]), Some(0x8001));
        // a frame cannot be this short, and is not read past its start
        assert_eq!(tail_word(&[0x5F, 0xD0, 0x09, 0x02]), None);
    }

    /// What each code of `deltbae` leaves in force. A "reuse" keeps the state
    /// of the block before, whichever it was: after new segments they go on,
    /// and after "none" there is still none.
    #[test]
    fn a_reuse_keeps_the_state_of_the_block_before() {
        // new segments apply, whatever was before
        assert!(delta_in_force(1, false));
        assert!(delta_in_force(1, true));
        // "none" applies none
        assert!(!delta_in_force(2, true));
        assert!(!delta_in_force(2, false));
        // "reuse" keeps what there was
        assert!(delta_in_force(0, true));
        assert!(!delta_in_force(0, false));
        // the reserved code is read as none
        assert!(!delta_in_force(3, true));
        assert!(!delta_in_force(3, false));
        // new, none, reuse: none; new, reuse, reuse: the segments
        let after = |codes: &[u8]| {
            codes
                .iter()
                .fold(false, |on, &code| delta_in_force(code, on))
        };
        assert!(!after(&[1, 2, 0]));
        assert!(after(&[1, 0, 0]));
        assert!(!after(&[0]), "a frame begins with none in force");
    }

    /// Clause 6.2.2.6 applies the segments of a channel while a delta is in
    /// force for it, and not otherwise. The coverage names the tool only when
    /// a segment of some length reaches the curve, because a stream can send
    /// the fields in every block and never a delta.
    #[test]
    fn delta_segments_reach_the_mask_only_while_a_delta_is_in_force() {
        let h = FrameHeader {
            syntax: Syntax::Ac3,
            stream_type: StreamType::Independent,
            substream_id: 0,
            frame_bytes: 768,
            fscod: 0,
            fscod2: None,
            sample_rate: 48_000,
            blocks: 6,
            acmod: 2,
            lfeon: false,
            bsid: 8,
            frmsizecod: Some(20),
        };
        let frame = [0u8; 768];
        let mut p = Parser::new(&frame, &h, Options::default());
        p.alloc = AllocParams::from_codes(2, 1, 1, 2, 7, 0);
        p.exps[0] = [10; N];
        p.fgaincod[0] = 4;
        p.csnroffst = 20;
        p.fsnroffst[0] = 0;
        // lower the mask by 3 x 6 dB over bands 10..=14
        p.dba[0] = DeltaBa {
            offsets: vec![10],
            lengths: vec![5],
            values: vec![1],
        };
        let expected = |dba: Option<&DeltaBa>| {
            let mut bap = [0u8; N];
            bitalloc::compute(
                &p.alloc,
                0,
                253,
                &p.exps[0],
                bitalloc::fast_gain(4),
                bitalloc::snr_offset(20, 0),
                None,
                dba,
                false,
                &mut bap,
            );
            bap
        };
        let with = expected(Some(&p.dba[0]));
        let without = expected(None);
        assert_ne!(with, without, "the segment has to move the allocation");

        for applied in [true, false] {
            p.dba_in_force[0] = applied;
            p.coverage = Coverage::default();
            p.allocate(0, 0, 253, None);
            let bap = if applied { with } else { without };
            assert_eq!(p.bap[0], bap, "in force: {applied}");
            assert_eq!(p.coverage.delta_allocation, applied, "in force: {applied}");
        }

        // a segment of no length leaves the mask and the coverage alone
        p.dba[0] = DeltaBa {
            offsets: vec![10],
            lengths: vec![0],
            values: vec![1],
        };
        p.dba_in_force[0] = true;
        p.coverage = Coverage::default();
        p.allocate(0, 0, 253, None);
        assert_eq!(p.bap[0], without);
        assert!(!p.coverage.delta_allocation);
    }
}
