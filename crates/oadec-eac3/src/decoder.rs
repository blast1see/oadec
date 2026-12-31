//! Stream-level decoder: syncframes in, PCM out.

use std::cell::OnceCell;

use crate::bsi::Bsi;
use crate::decorr::{Decorrelation, Decorrelator, Mapping, NotApplied, ProgrammeScope, Status};
use crate::ecpl;
use crate::error::{Eac3Error, Result};
use crate::frame::{AhtCouplingFill, Block, Coverage, Frame, N, Noise, Options, crc_ok};
use crate::header::{FrameHeader, Syntax};
use crate::imdct::Imdct;
use crate::tables::CHANNEL_ORDER;
use crate::tpnp;

/// What to do with a complete E-AC-3 syncframe whose checksum fails.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum OnCrcError {
    /// Supply overlapping silence without reading the frame body.
    #[default]
    Conceal,
    /// Decode the body and report the checksum failure.
    Decode,
}

/// A syncframe shared by programme lookahead and decoding, with a checksum
/// computed on demand and reused when both need it.
#[doc(hidden)]
#[derive(Debug)]
pub struct FrameInput<'a> {
    pub(crate) bytes: &'a [u8],
    pub(crate) header: &'a FrameHeader,
    pub(crate) crc: OnceCell<bool>,
    pub(crate) syntax: Syntax,
    pub(crate) chanmap: Option<u16>,
    pub(crate) offset: u64,
    pub(crate) lost: bool,
}

impl<'a> FrameInput<'a> {
    #[must_use]
    pub fn new(bytes: &'a [u8], header: &'a FrameHeader) -> Self {
        Self {
            bytes,
            header,
            crc: OnceCell::new(),
            syntax: header.syntax,
            chanmap: None,
            offset: 0,
            lost: false,
        }
    }

    /// A syncframe whose own header does not read. `header` is that of its
    /// place in the access unit, with the size the frame was found to have,
    /// and `chanmap` the channel map of that place; `bytes` are as they came.
    /// Under [`OnCrcError::Conceal`] the frame is silence in its place, and
    /// nothing is read of it.
    #[must_use]
    pub fn lost(bytes: &'a [u8], header: &'a FrameHeader, chanmap: Option<u16>) -> Self {
        Self {
            chanmap,
            lost: true,
            ..Self::new(bytes, header)
        }
    }

    /// The frame with its checksum already read: `true` where it holds.
    #[must_use]
    pub fn with_crc(mut self, holds: Option<bool>) -> Self {
        self.crc = holds.map_or_else(OnceCell::new, OnceCell::from);
        self
    }

    #[must_use]
    pub fn at(mut self, offset: u64) -> Self {
        self.offset = offset;
        self
    }

    pub(crate) fn with_header<'b>(&'b self, header: &'b FrameHeader) -> FrameInput<'b> {
        FrameInput {
            header,
            bytes: self.bytes,
            crc: self.crc.clone(),
            syntax: self.syntax,
            chanmap: self.chanmap,
            offset: self.offset,
            lost: self.lost,
        }
    }

    /// The bytes of the frame, without those `bytes` may have behind it.
    pub(crate) fn frame_len(&self) -> u64 {
        self.bytes.len().min(self.header.frame_bytes) as u64
    }

    /// Whether the frame's own header does not read ([`Self::lost`]).
    #[must_use]
    pub fn is_lost(&self) -> bool {
        self.lost
    }

    /// Where the frame begins in the stream.
    #[must_use]
    pub fn offset(&self) -> u64 {
        self.offset
    }

    #[must_use]
    pub fn header(&self) -> &'a FrameHeader {
        self.header
    }

    #[must_use]
    pub fn bytes(&self) -> &'a [u8] {
        self.bytes
    }

    /// Whether the frame is whole and its checksum holds.
    pub(crate) fn crc_holds(&self) -> bool {
        self.bytes.len() >= self.header.frame_bytes
            && *self.crc.get_or_init(|| crc_ok(self.bytes, self.header))
    }

    pub(crate) fn crc_concealed(&self, on_crc_error: OnCrcError) -> bool {
        on_crc_error == OnCrcError::Conceal
            && self.syntax == Syntax::Eac3
            && self.bytes.len() >= self.header.frame_bytes
            && (self.lost || !*self.crc.get_or_init(|| crc_ok(self.bytes, self.header)))
    }
}

/// One decoded syncframe.
#[derive(Debug, Clone)]
pub struct Decoded {
    pub header: FrameHeader,
    pub bsi: Bsi,
    /// Samples per coded channel (fbw channels in coded order, then LFE).
    pub pcm: Vec<Vec<f32>>,
    /// Skip field bytes per audio block.
    pub skip_fields: Vec<Vec<u8>>,
    /// The frame's auxiliary data user bits (clause 4.4.4), which annex H names
    /// as a place an EMDF container may be carried.
    pub auxdata: Vec<u8>,
    /// `auxdatae` was set but `auxdatal` claimed more bits than the frame has
    /// between its audio blocks and its tail.
    pub auxdata_overrun: bool,
    pub coverage: Coverage,
    pub crc_ok: bool,
    /// Bits used by the audio blocks, of the frame total.
    pub used_bits: usize,
    /// Transient pre-noise processing per full-bandwidth channel, in coded
    /// order (clause E.3.7); empty when the frame signals none. Reported
    /// whether or not the correction was applied.
    pub transproc: Vec<Option<crate::frame::Transient>>,
    /// The audio blocks ended inside the space the frame tail needs.
    pub tail_overrun: bool,
    /// This is overlapping silence standing in for a damaged or undecodable
    /// frame. CRC concealment leaves only a trusted channel map in `bsi`,
    /// when the programme has one for the substream.
    pub concealed: bool,
    /// The body was withheld from the decoder: its checksum fails, or
    /// [`Self::header_lost`].
    pub crc_concealed: bool,
    /// The frame's own header does not read ([`FrameInput::lost`]), and
    /// `header` is that of its place. `crc_ok` then says of the bytes as they
    /// came whether their checksum holds, which it does where only the sync
    /// word is damaged.
    pub header_lost: bool,
    /// What the syntax of the frame breaks of the constraints the standard
    /// puts on an encoder ([`crate::breach`]); empty for a frame that breaks
    /// none, and for one concealed.
    pub breaches: Vec<crate::Breach>,
    /// The start of every channel in its two parts, from a decoder that keeps
    /// them ([`Decoder::keep_seams`]).
    pub(crate) seams: Vec<Seam>,
}

/// The samples of a channel that a frame shares with the one before it, taken
/// apart: they are the sum of the two.
#[derive(Debug, Clone)]
pub(crate) struct Seam {
    /// What the frame before still had to give.
    pub before: [f32; N],
    /// What the frame has of its own.
    pub own: [f32; N],
}

/// A mode and a scope of the decorrelation ([`Decoder::set_decorrelation`]).
type Told = (Decorrelation, ProgrammeScope);

/// Decodes a sequence of syncframes of one substream.
#[derive(Debug)]
pub struct Decoder {
    imdct: Imdct,
    delay: Vec<[f64; N]>,
    noise: Noise,
    opts: Options,
    on_crc_error: OnCrcError,
    last_header: Option<FrameHeader>,
    trusted_channels: Option<(u8, bool, Option<u16>)>,
    layout: Option<(u8, bool)>,
    /// Enhanced coupling synthesis, which needs the following block.
    ecpl: ecpl::Synth,
    /// A parsed frame whose last block still needs the next frame's first
    /// enhanced coupling block (clause E.3.5.5.1), whether it is silence
    /// standing in for a frame that would not decode, and the decorrelation
    /// it was taken under.
    hold: Option<(Frame, Option<Concealment>, Told)>,
    /// Set by the first frame that uses enhanced coupling and never cleared
    /// except by `reset`: once the decoder holds a frame it must hold every
    /// frame, so that `decode` yields at most one frame per call.
    holding: bool,
    /// Decoded samples waiting for transient pre-noise processing, which can
    /// reach into frames that are not decoded yet (clause E.3.7).
    post: tpnp::Post<Decoded>,
    /// The experimental decorrelation of the coupled channels, off unless
    /// [`Decoder::set_decorrelation`] turns it on (`crate::decorr`): the
    /// mode and scope of the frame rendered last.
    decorrelation: Decorrelation,
    scope: ProgrammeScope,
    /// The mode and scope [`Decoder::set_decorrelation`] gave last, which
    /// every frame taken from then on is rendered with. A frame held back
    /// for enhanced coupling keeps the one it was taken under.
    told: Told,
    decorrelator: Decorrelator,
    /// What the decorrelation did to the frame rendered last.
    decorrelation_status: Status,
    /// The model laid over the amplitude-only reading of enhanced coupling
    /// ([`ecpl::Model`]); [`ecpl::Model::Off`] unless
    /// [`Decoder::set_ecpl_model`] says otherwise.
    ecpl_model: ecpl::Model,
    /// What the coefficients without bits of a hybrid-transform coupling
    /// channel give ([`Decoder::set_aht_coupling_fill`]).
    aht_coupling_fill: AhtCouplingFill,
    /// See [`Self::keep_seams`].
    seams: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Concealment {
    Syntax,
    Crc,
    Header,
}

impl Default for Decoder {
    fn default() -> Self {
        Self::new(Options::default())
    }
}

impl Decoder {
    /// A decoder with the given frame options.
    #[must_use]
    pub fn new(opts: Options) -> Self {
        Self {
            imdct: Imdct::new(),
            delay: Vec::new(),
            noise: Noise::default(),
            opts,
            on_crc_error: OnCrcError::default(),
            last_header: None,
            trusted_channels: None,
            layout: None,
            ecpl: ecpl::Synth::new(),
            hold: None,
            holding: false,
            post: tpnp::Post::new(),
            decorrelation: Decorrelation::Off,
            scope: ProgrammeScope::Unknown,
            told: (Decorrelation::Off, ProgrammeScope::Unknown),
            decorrelator: Decorrelator::new(),
            decorrelation_status: Status::NotApplied(NotApplied::Off),
            ecpl_model: ecpl::Model::Off,
            aht_coupling_fill: AhtCouplingFill::default(),
            seams: false,
        }
    }

    /// What the coefficients without bits of a coupling channel coded with
    /// the hybrid transform give the channels coupled to it, in the frames
    /// decoded from now on ([`AhtCouplingFill`]). [`AhtCouplingFill::Dolby`],
    /// the default, is the decode as it is without the call;
    /// [`AhtCouplingFill::None`] leaves them at zero, and so does every
    /// choice with [`Options::dither`] off.
    pub fn set_aht_coupling_fill(&mut self, fill: AhtCouplingFill) {
        self.aht_coupling_fill = fill;
    }

    /// Keeps [`Decoded::seams`] of the frames fed from now on.
    pub(crate) fn keep_seams(&mut self) {
        self.seams = true;
    }

    /// How to handle an E-AC-3 checksum failure in the frames fed from now on.
    pub fn set_on_crc_error(&mut self, policy: OnCrcError) {
        self.on_crc_error = policy;
    }

    /// The fill [`Self::set_aht_coupling_fill`] gave last;
    /// [`AhtCouplingFill::Dolby`] for a decoder never told one.
    #[must_use]
    pub fn aht_coupling_fill(&self) -> AhtCouplingFill {
        self.aht_coupling_fill
    }

    /// Lays `model` over the amplitude-only reading of enhanced coupling
    /// ([`ecpl::Model`]). [`ecpl::Model::Off`], the default, is the decode
    /// as it is without the call. Under the full reading
    /// ([`crate::frame::Options::ecpl_full`]) no model applies.
    pub fn set_ecpl_model(&mut self, model: ecpl::Model) {
        self.ecpl_model = model;
    }

    /// The model [`Self::set_ecpl_model`] gave last; [`ecpl::Model::Off`]
    /// for a decoder never told one.
    #[must_use]
    pub fn ecpl_model(&self) -> ecpl::Model {
        self.ecpl_model
    }

    /// Turns the experimental decorrelation of the coupled channels on or
    /// off (`crate::decorr`), and says what programme this decoder's
    /// substream is part of, which the decoder cannot see for itself.
    ///
    /// The coupled channels are decorrelated only when `mode` is
    /// [`Decorrelation::Experimental`] and the substream is one whose
    /// mapping was measured in a programme of `scope` ([`Mapping::of`]):
    /// an E-AC-3 independent substream that is the whole programme
    /// ([`ProgrammeScope::CoreOnly`]) in 2/0 or 3/2, or the 3/2 core or the
    /// dependent substream of a 7.1 programme ([`ProgrammeScope::SevenOne`]).
    /// A decode with it is not claimed to equal Dolby's. Any change of mode
    /// or scope brings every state of the decorrelation back to its start.
    ///
    /// The mode and scope hold for the frames given to the decoder from now
    /// on. A frame the decoder holds back for enhanced coupling
    /// ([`Self::holds_a_frame`]) is rendered with what was said when it was
    /// given, and the change takes effect after it.
    pub fn set_decorrelation(&mut self, mode: Decorrelation, scope: ProgrammeScope) {
        self.told = (mode, scope);
        if self.hold.is_none() {
            self.apply(mode, scope);
        }
    }

    /// Makes `mode` and `scope` those of the frames rendered from now on.
    fn apply(&mut self, mode: Decorrelation, scope: ProgrammeScope) {
        if (mode, scope) != (self.decorrelation, self.scope) {
            self.decorrelator.reset();
        }
        self.decorrelation = mode;
        self.scope = scope;
        self.decorrelation_status = Status::NotApplied(match self.gate_of_mode() {
            Err(why) => why,
            Ok(()) => NotApplied::NothingDecoded,
        });
    }

    /// What the decorrelation did to the frame this decoder rendered last.
    ///
    /// A frame is rendered when it is decoded, or one call later where the
    /// decoder holds a frame for enhanced coupling; a frame with transient
    /// pre-noise processing may come out of [`Self::decode`] after the
    /// frame this reports on.
    #[must_use]
    pub fn decorrelation_status(&self) -> Status {
        self.decorrelation_status
    }

    /// The mode [`Self::set_decorrelation`] gave last;
    /// [`Decorrelation::Off`] for a decoder never told one.
    #[must_use]
    pub fn decorrelation(&self) -> Decorrelation {
        self.told.0
    }

    /// Whether the decoder holds a decoded frame back for enhanced coupling
    /// (clause E.3.5.5.1), which it renders one call later. A caller that
    /// counts what [`Self::decorrelation_status`] says frame by frame reads
    /// it before and after a call to tell whether the call rendered a frame.
    #[must_use]
    pub fn holds_a_frame(&self) -> bool {
        self.hold.is_some()
    }

    /// The part of the gate that the mode and the scope decide.
    fn gate_of_mode(&self) -> std::result::Result<(), NotApplied> {
        match (self.decorrelation, self.scope) {
            (Decorrelation::Off, _) => Err(NotApplied::Off),
            (_, ProgrammeScope::Unknown) => Err(NotApplied::ScopeUnknown),
            (_, ProgrammeScope::WithDependents) => Err(NotApplied::WithDependents),
            (Decorrelation::Experimental, ProgrammeScope::CoreOnly | ProgrammeScope::SevenOne) => {
                Ok(())
            }
        }
    }

    /// Whether a frame may be decorrelated at all, before its blocks are
    /// looked at, and how.
    fn gate(&self, frame: &Frame, concealed: bool) -> std::result::Result<Mapping, NotApplied> {
        self.gate_of_mode()?;
        let mapping = Mapping::of(&frame.header, &frame.bsi, self.scope)?;
        if concealed {
            return Err(NotApplied::Concealed);
        }
        if !self.opts.samples {
            return Err(NotApplied::NoSamples);
        }
        Ok(mapping)
    }

    /// Decorrelates the coupled channels of one frame where the gate lets
    /// it, and records what was done. Where it does not, every state is
    /// brought back to its start, the generator included, so that a stream
    /// that leaves the gate and comes back starts as a fresh decoder would.
    fn decorrelate(&mut self, frame: &mut Frame, concealed: bool) {
        if self.decorrelation == Decorrelation::Off {
            return;
        }
        self.decorrelation_status = match self.gate(frame, concealed) {
            Ok(mapping) => self.decorrelator.frame(&mapping, &mut frame.blocks),
            Err(why) => {
                self.decorrelator.reset();
                Status::NotApplied(why)
            }
        };
    }

    /// Feeds the enhanced coupling synthesis of the full ATSC reading
    /// ([`crate::frame::Options::ecpl_full`]) `values` instead of its own
    /// de-correlation values. A test hook for the comparison with
    /// `tools/ecpl_reference.py`; it changes nothing on the default path.
    #[doc(hidden)]
    pub fn set_ecpl_random(&mut self, values: ecpl::RandomValues) {
        self.ecpl = ecpl::Synth::with_random_values(values);
    }

    /// Forgets the overlap history and any held frame (after a splice or an
    /// error). Drain [`Decoder::flush`] first if the held frame is wanted.
    pub fn reset(&mut self) {
        self.last_header = None;
        self.trusted_channels = None;
        self.delay.fill([0.0; N]);
        self.ecpl.reset();
        self.hold = None;
        self.post.reset();
        self.decorrelator.reset();
    }

    /// Names of the output channels in coded order for a header.
    #[must_use]
    pub fn channel_names(header: &FrameHeader) -> Vec<&'static str> {
        let mut names: Vec<&'static str> = CHANNEL_ORDER[usize::from(header.acmod)].to_vec();
        if header.lfeon {
            names.push("LFE");
        }
        names
    }

    /// Locations of the output channels in coded order for a header, which is
    /// [`Self::channel_names`] in the form that carries a WAVE mask bit and an
    /// interchange rank with it.
    #[must_use]
    pub fn channel_locations(header: &FrameHeader) -> Vec<crate::program::ChannelLoc> {
        crate::program::independent_locations(header)
    }

    /// Decodes one complete syncframe.
    ///
    /// Returns the frame that is now final, or `None` while the decoder is
    /// filling the one-frame lookahead that enhanced coupling needs. A stream
    /// without enhanced coupling returns `Some` on every call.
    pub fn decode(&mut self, bytes: &[u8]) -> Result<Option<Decoded>> {
        let header = FrameHeader::parse(bytes)?;
        let input = FrameInput::new(bytes, &header);
        if input.crc_concealed(self.on_crc_error) {
            if let Some(mut trusted) = self.last_header.clone() {
                trusted.frame_bytes = header.frame_bytes;
                return self.conceal_input(&input.with_header(&trusted));
            }
        } else if self.on_crc_error == OnCrcError::Conceal && bytes.len() >= header.frame_bytes {
            self.last_header = (header.syntax == Syntax::Eac3).then(|| header.clone());
        }
        self.decode_input(&input)
    }

    pub(crate) fn decode_input(&mut self, input: &FrameInput<'_>) -> Result<Option<Decoded>> {
        if input.crc_concealed(self.on_crc_error) {
            return self.conceal_input(input);
        }
        let frame = Frame::parse_body(
            input.bytes,
            Ok(input.header.clone()),
            &mut self.noise,
            self.opts,
            self.aht_coupling_fill,
            input.crc.get().copied(),
        )
        .map_err(|p| p.error)?;
        if self.on_crc_error == OnCrcError::Conceal && frame.crc_ok {
            self.trusted_channels =
                Some((frame.header.acmod, frame.header.lfeon, frame.bsi.chanmap));
        }
        self.take(frame, None)
    }

    /// Stands a frame of silence in for the syncframe `bytes`, which
    /// [`Self::decode`] would not decode, so that what is written keeps the
    /// length of the stream and everything after the frame stays where it
    /// belongs in time.
    ///
    /// The silence is a frame of coefficients that are all zero, taken
    /// through the transform like any other: what the frame before it still
    /// has to say fades out over the block the two share, and the frame after
    /// it fades in over its first. The frame keeps its header, its `bsi`
    /// where that reads, and whether its checksum holds, which says of a
    /// frame that would not decode whether it is damaged or was written so.
    /// It comes out when a decoded frame would, in the same order.
    ///
    /// # Errors
    ///
    /// None of its own: the transform of a held frame may fail as it may in
    /// [`Self::decode`].
    pub fn conceal(&mut self, bytes: &[u8], header: &FrameHeader) -> Result<Option<Decoded>> {
        self.conceal_input(&FrameInput::new(bytes, header))
    }

    #[cold]
    pub(crate) fn conceal_input(&mut self, input: &FrameInput<'_>) -> Result<Option<Decoded>> {
        let header = input.header;
        if input.crc_concealed(self.on_crc_error) {
            // A valid frame can already have changed this slot's layout
            // even when another frame made its access unit untrustworthy.
            let (acmod, lfeon, chanmap) =
                self.trusted_channels
                    .unwrap_or((header.acmod, header.lfeon, input.chanmap));
            let header = FrameHeader {
                acmod,
                lfeon,
                ..header.clone()
            };
            let bsi = Bsi {
                chanmap,
                ..Bsi::default()
            };
            return if input.lost {
                self.silence(&header, bsi, input.crc_holds(), Concealment::Header)
            } else {
                self.silence(&header, bsi, false, Concealment::Crc)
            };
        }
        let bsi = Bsi::parse(input.bytes, header).unwrap_or_default();
        let crc_ok = input.crc_holds();
        if self.on_crc_error == OnCrcError::Conceal && crc_ok {
            self.trusted_channels = Some((header.acmod, header.lfeon, bsi.chanmap));
        }
        self.silence(header, bsi, crc_ok, Concealment::Syntax)
    }

    #[cold]
    fn silence(
        &mut self,
        header: &FrameHeader,
        bsi: Bsi,
        crc_ok: bool,
        why: Concealment,
    ) -> Result<Option<Decoded>> {
        let silence = Block {
            coeffs: vec![[0.0; N]; header.nchans()],
            blksw: vec![false; header.nfchans()],
            info: None,
            ecpl: None,
            coupling: None,
        };
        let frame = Frame {
            header: header.clone(),
            bsi,
            blocks: vec![silence; usize::from(header.blocks)],
            skip_fields: Vec::new(),
            skip_bits: Vec::new(),
            skipflde_bit: None,
            coverage: Coverage::default(),
            end_bit: 0,
            crc_ok,
            transproc: Vec::new(),
            tail_overrun: false,
            auxdata: Vec::new(),
            auxdata_overrun: false,
            breaches: Vec::new(),
        };
        self.take(frame, Some(why))
    }

    /// Takes one frame in, decoded or standing in for one, and hands out
    /// the frame that is now final.
    fn take(&mut self, frame: Frame, concealed: Option<Concealment>) -> Result<Option<Decoded>> {
        let told = self.told;
        let ready = if self.holding {
            // a block of another layout is no neighbour
            let layout = |f: &Frame| (f.header.acmod, f.header.lfeon);
            let next = self
                .hold
                .as_ref()
                .filter(|(held, ..)| layout(held) == layout(&frame))
                .and_then(|_| first_ecpl(&frame));
            self.hold
                .replace((frame, concealed, told))
                .map(|(held, was, then)| (held, next, was, then))
        } else if frame.blocks.iter().any(|b| b.ecpl.is_some()) {
            self.holding = true;
            self.hold = Some((frame, concealed, told));
            None
        } else {
            Some((frame, None, concealed, told))
        };
        if let Some((frame, next, concealed, then)) = ready {
            self.render(frame, next, concealed, then)?;
        }
        Ok(self.release(false))
    }

    /// A frame the decoder still holds, if any. Call it in a loop at the end
    /// of the stream and before [`Decoder::reset`] after an error, so no frame
    /// is lost: both the enhanced coupling lookahead and the transient
    /// pre-noise buffer drain through it.
    pub fn flush(&mut self) -> Result<Option<Decoded>> {
        if let Some((held, concealed, then)) = self.hold.take() {
            self.render(held, None, concealed, then)?;
        }
        Ok(self.release(true))
    }

    /// Makes the samples of every frame from here on ([`Options::samples`]).
    /// The frames still held come out without, in the calls they would.
    pub(crate) fn listen(&mut self) -> Result<()> {
        if let Some((held, concealed, then)) = self.hold.take() {
            self.render(held, None, concealed, then)?;
        }
        self.post.settle();
        self.opts.samples = true;
        Ok(())
    }

    /// The next frame whose samples are final.
    fn release(&mut self, drain: bool) -> Option<Decoded> {
        let (mut meta, pcm) = self.post.pop(drain)?;
        meta.pcm = pcm;
        Some(meta)
    }

    /// Runs the enhanced coupling synthesis and the inverse transform over one
    /// frame. `next` is the following frame's first enhanced coupling block,
    /// which the frame's last block needs; `None` means zero (clause
    /// E.3.5.5.1: a neighbour without enhanced coupling contributes nothing).
    fn render(
        &mut self,
        mut frame: Frame,
        next: Option<[f64; N]>,
        concealed: Option<Concealment>,
        (mode, scope): Told,
    ) -> Result<()> {
        // the decorrelation the frame was taken under
        self.apply(mode, scope);
        let nch = frame.header.nchans();
        let layout = (frame.header.acmod, frame.header.lfeon);
        if self.layout != Some(layout) {
            self.delay = vec![[0.0; N]; nch];
            self.layout = Some(layout);
            self.ecpl.reset();
            self.post.settle();
            self.decorrelator.reset();
        }
        // What the transform makes of the blocks of a frame, and what a
        // frame nobody listens to is counted as.
        let samples = frame.blocks.len() * N;
        let mut seams = Vec::new();
        let pcm = if self.opts.samples {
            if frame.blocks.iter().any(|b| b.ecpl.is_some()) {
                self.synthesize_ecpl(&mut frame.blocks, next);
            } else {
                // A frame without enhanced coupling (standard coupling, or a
                // concealed frame) is a predecessor of zeros for the next
                // block that has it (clause E.3.5.5.1).
                self.ecpl.skip_block();
            }
            // after the enhanced coupling, whose coefficients it reads
            self.decorrelate(&mut frame, concealed.is_some());
            let mut pcm: Vec<Vec<f32>> = (0..nch).map(|_| Vec::with_capacity(samples)).collect();
            let mut out = [0.0f64; N];
            let nf = frame.header.nfchans();
            for block in &frame.blocks {
                if block.coeffs.len() != nch {
                    return Err(Eac3Error::Syntax("channel count changed inside a frame"));
                }
                for (ch, pcm_ch) in pcm.iter_mut().enumerate() {
                    let blksw = if ch < nf { block.blksw[ch] } else { false };
                    if self.seams && pcm_ch.is_empty() {
                        let mut x = [0.0; 2 * N];
                        self.imdct.windowed(&block.coeffs[ch], blksw, &mut x);
                        seams.push(Seam {
                            before: self.delay[ch].map(|v| (2.0 * v) as f32),
                            own: std::array::from_fn(|n| (2.0 * x[n]) as f32),
                        });
                        Imdct::overlap(&x, &mut self.delay[ch], &mut out);
                    } else {
                        self.imdct
                            .process(&block.coeffs[ch], blksw, &mut self.delay[ch], &mut out);
                    }
                    pcm_ch.extend(out.iter().map(|&v| v as f32));
                }
            }
            debug_assert!(pcm.iter().all(|channel| channel.len() == samples));
            Some(pcm)
        } else {
            // the decorrelation says it is not applied, and why
            self.decorrelate(&mut frame, concealed.is_some());
            if frame.blocks.iter().any(|block| block.coeffs.len() != nch) {
                // Nobody listens, and the transform, which is half of a
                // decode, is not run. The frame is refused for what it
                // would have been refused for.
                return Err(Eac3Error::Syntax("channel count changed inside a frame"));
            }
            None
        };
        let meta = Decoded {
            used_bits: frame.end_bit,
            header: frame.header,
            bsi: frame.bsi,
            pcm: Vec::new(),
            skip_fields: frame.skip_fields,
            auxdata: frame.auxdata,
            auxdata_overrun: frame.auxdata_overrun,
            coverage: frame.coverage,
            crc_ok: frame.crc_ok,
            transproc: frame.transproc.clone(),
            tail_overrun: frame.tail_overrun,
            concealed: concealed.is_some(),
            crc_concealed: matches!(concealed, Some(Concealment::Crc | Concealment::Header)),
            header_lost: concealed == Some(Concealment::Header),
            breaches: std::mem::take(&mut frame.breaches),
            seams,
        };
        let transproc: &[Option<crate::frame::Transient>] = if self.opts.tpnp {
            &frame.transproc
        } else {
            &[]
        };
        match &pcm {
            Some(pcm) => self.post.push(meta, pcm, transproc),
            None => self.post.push_unheard(meta, nch, samples, transproc),
        }
        Ok(())
    }

    /// Fills the coupled channels of every enhanced coupling block of one
    /// frame. Each block takes its successor from the same frame; the last
    /// one takes `next`.
    fn synthesize_ecpl(&mut self, blocks: &mut [Block], next: Option<[f64; N]>) {
        const ZERO: [f64; N] = [0.0; N];
        for i in 0..blocks.len() {
            let after = if i + 1 < blocks.len() {
                blocks[i + 1].ecpl.as_ref().map_or(ZERO, |e| e.coeffs)
            } else {
                next.unwrap_or(ZERO)
            };
            let Some(e) = blocks[i].ecpl.take() else {
                self.ecpl.skip_block();
                continue;
            };
            let Self { imdct, ecpl, .. } = self;
            ecpl.block(imdct, &e, &after, &mut blocks[i].coeffs);
            blocks[i].ecpl = Some(e);
        }
    }
}

/// The enhanced coupling coefficients of a frame's first block, if it has any.
fn first_ecpl(frame: &Frame) -> Option<[f64; N]> {
    frame.blocks.first()?.ecpl.as_ref().map(|e| e.coeffs)
}

/// Finds the next sync word at or after `from`, returning its offset.
#[must_use]
pub fn find_sync(data: &[u8], from: usize) -> Option<usize> {
    let mut i = from;
    while i + 1 < data.len() {
        if data[i] == 0x0B && data[i + 1] == 0x77 {
            return Some(i);
        }
        i += 1;
    }
    None
}
