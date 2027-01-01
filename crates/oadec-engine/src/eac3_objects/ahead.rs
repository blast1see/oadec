//! What comes behind the channels alone that an E-AC-3 stream begins with.
//!
//! A render plays those channels beside the objects that come after them, so
//! it has to know the objects before it writes its first row; and a stream in
//! which none come is refused before anything is decoded. The frames are read
//! for their metadata alone, up to the first objects. A stream that begins
//! with objects is left at its first frame group, and one that can be read
//! again is not read ahead at all unless its decode meets channels alone
//! before any objects ([`Opening`]).

use std::collections::VecDeque;
use std::fmt;
use std::io::{self, Read};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use anyhow::{Error, Result};
use oadec_eac3::program::ProgramLayout;
use oadec_eac3::{ChannelLoc, FrameHeader, FrameInput, OnCrcError, ProgramDecoder, ProgramFrame};
use oadec_emdf::joc::{Joc, JocHeader, SparseReading};
use oadec_emdf::oamd::Oamd;
use oadec_spatial::Program;

use super::{FramePayloads, JocStream, core_config, programme_payloads};
use crate::damf::Options;
use crate::eac3::{Cut, LostFrame, Rate, for_each_cut};
use crate::joc_part::{Found, JocSeen, JocWatch, Stop};
use crate::object_stream::{Delivery, ObjectError};
use crate::pipeline::Ac3Gap;
use crate::source::{Reader, Source};

/// How much of a stream read once, as it arrives, is held while its first
/// objects are looked for: the read-ahead of a TrueHD stream holds as much.
/// The unit tests come to the end of less.
const HELD: usize = if cfg!(test) { 1 << 19 } else { 64 << 20 };
/// The first read, and the pieces what is held is kept and given back in.
const FEW: usize = 16 << 10;
const PIECE: usize = 1 << 20;

/// What an output of objects opens with: the first payloads that are used.
#[derive(Debug)]
pub(super) struct First {
    pub(super) header: JocHeader,
    /// None where the extension of the payload is reserved.
    pub(super) clip_gain: Option<f64>,
    pub(super) oamd: Oamd,
    /// What the objects are made of.
    pub(super) channels: Vec<ChannelLoc>,
}

impl First {
    /// What the first group with objects is held to.
    pub(super) fn found(&self) -> Found {
        Found {
            channels: self.channels.clone(),
            shape: self.header.into(),
            program: Program::from_oamd(&self.oamd),
        }
    }
}

/// How a stream begins.
#[derive(Debug)]
pub(super) enum Begins {
    /// With objects, or with nothing that says it has none.
    Otherwise,
    /// With channels alone, and these objects come behind them.
    Before(Box<First>),
    /// With channels alone, and no objects come.
    Alone,
    /// With channels alone, damage before them or not, and no objects come in
    /// what is held of it.
    Unknown,
}

/// The channels of `frame` as its own substreams give them, where the
/// programme was laid out for others.
pub(super) fn own_channels(frame: &ProgramFrame) -> Vec<ChannelLoc> {
    if !frame.layout_changed {
        return frame.layout.channels.clone();
    }
    let mut own = ProgramLayout::default();
    for (i, part) in frame.parts.iter().enumerate() {
        own.merge(i, &part.locations);
    }
    own.channels
}

/// What the first frame groups of a stream say.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Opening {
    /// Nothing: they are damaged.
    Unsaid,
    /// It begins with channels alone.
    Channels,
    /// It begins with objects, or is refused where they should be.
    Objects,
}

impl Opening {
    /// What `frame` says; `leading` where there was something before it.
    fn of(frame: &ProgramFrame, payloads: &FramePayloads, leading: bool) -> Self {
        if JocSeen::with(frame, payloads).is_channels() {
            Self::Channels
        } else if payloads.wait_for_programme(frame, leading) {
            Self::Unsaid
        } else {
            Self::Objects
        }
    }
}

/// How a stream that can be read again begins, asked on the thread that
/// decodes it, where channels alone come before any objects.
#[derive(Debug)]
pub(super) struct Asking {
    opening: Opening,
    groups: u64,
}

impl Asking {
    /// Asks nothing where the stream is not `at_hand`.
    pub(super) fn new(at_hand: bool) -> Self {
        let opening = if at_hand {
            Opening::Unsaid
        } else {
            Opening::Objects
        };
        Self { opening, groups: 0 }
    }

    /// Takes the next frame group; how the stream begins, at the first of
    /// channels alone.
    pub(super) fn take(
        &mut self,
        frame: &ProgramFrame,
        source: &Source,
        policy: OnCrcError,
        opts: &Options,
        sparse: SparseReading,
    ) -> Option<Result<Begins>> {
        if self.opening != Opening::Unsaid {
            return None;
        }
        let leading = self.groups > 0 || frame.leading_silence > 0;
        self.groups += 1;
        self.opening = Opening::of(frame, &programme_payloads(frame, sparse), leading);
        (self.opening == Opening::Channels).then(|| look_into(source, policy, opts, sparse))
    }
}

/// How `source`, which can be read again, begins.
fn look_into(
    source: &Source,
    policy: OnCrcError,
    opts: &Options,
    sparse: SparseReading,
) -> Result<Begins> {
    let looked = Source::once(source.name(), Growing::new(source.open()?))?;
    begins(&looked, policy, opts, sparse)
}

/// The first objects of `source` where it begins with channels alone, and
/// what is to be read in its place if it can be read once.
pub(super) fn first_behind_channels(
    source: &Source,
    policy: OnCrcError,
    opts: &Options,
    sparse: SparseReading,
) -> Result<(Option<Box<First>>, Option<Source>)> {
    let (begins, again) = if source.is_once() {
        let (begins, whole) = look_ahead(source, policy, opts, sparse)?;
        (begins, Some(whole))
    } else {
        (look_into(source, policy, opts, sparse)?, None)
    };
    let first = match begins {
        Begins::Before(first) => Some(first),
        Begins::Otherwise | Begins::Alone | Begins::Unknown => None,
    };
    Ok((first, again))
}

/// Reads `source`, which can be read once, up to its first objects if it
/// begins with channels alone. Gives as well what is to be read in its place.
pub(super) fn look_ahead(
    source: &Source,
    policy: OnCrcError,
    opts: &Options,
    sparse: SparseReading,
) -> Result<(Begins, Source)> {
    look_ahead_of(source, policy, opts, sparse, HELD)
}

fn look_ahead_of(
    source: &Source,
    policy: OnCrcError,
    opts: &Options,
    sparse: SparseReading,
    held: usize,
) -> Result<(Begins, Source)> {
    let kept = Arc::new(Mutex::new(Kept {
        from: Growing::new(source.open()?),
        pieces: VecDeque::new(),
        room: held,
        at: 0,
    }));
    let looked = Source::once(source.name(), Ahead(Arc::clone(&kept)))?;
    let found = begins(&looked, policy, opts, sparse)?;
    let mut again = Source::once(source.name(), Again(kept))?;
    if let Some(watcher) = source.watcher() {
        again = again.watched(Arc::clone(watcher));
    }
    Ok((found, again))
}

/// A reader that is asked for a little first and for as much again as it has
/// given from there on: most streams say how they begin in their first frames.
#[derive(Debug)]
struct Growing {
    from: Reader,
    given: usize,
}

impl Growing {
    fn new(from: Reader) -> Self {
        Self { from, given: 0 }
    }
}

impl Read for Growing {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let most = buf.len().min(self.given.max(FEW));
        let n = self.from.read(&mut buf[..most])?;
        self.given = self.given.saturating_add(n);
        Ok(n)
    }
}

/// What a stream read once has given, for another to read it again.
#[derive(Debug)]
struct Kept {
    from: Growing,
    pieces: VecDeque<Vec<u8>>,
    /// How many bytes more there is room for.
    room: usize,
    /// How much of the first piece has been read again.
    at: usize,
}

impl Kept {
    fn keep(&mut self, mut bytes: &[u8]) {
        self.room -= bytes.len();
        if let Some(last) = self.pieces.back_mut() {
            let (fits, rest) = bytes.split_at(bytes.len().min(last.capacity() - last.len()));
            last.extend_from_slice(fits);
            bytes = rest;
        }
        if !bytes.is_empty() {
            let mut piece = Vec::with_capacity(bytes.len().max(PIECE));
            piece.extend_from_slice(bytes);
            self.pieces.push_back(piece);
        }
    }
}

fn of(kept: &Mutex<Kept>) -> MutexGuard<'_, Kept> {
    kept.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Reads the stream and keeps what it reads, for as long as there is room.
struct Ahead(Arc<Mutex<Kept>>);

impl Read for Ahead {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let mut kept = of(&self.0);
        if kept.room == 0 {
            return Err(io::Error::other(End::Held));
        }
        let most = buf.len().min(kept.room);
        let n = kept.from.read(&mut buf[..most])?;
        kept.keep(&buf[..n]);
        Ok(n)
    }
}

/// Reads what was kept, of which every piece is let go once it has been read,
/// and the rest of the stream behind it.
struct Again(Arc<Mutex<Kept>>);

impl Read for Again {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let mut kept = of(&self.0);
        let at = kept.at;
        let Some(piece) = kept.pieces.front() else {
            return kept.from.read(buf);
        };
        let n = buf.len().min(piece.len() - at);
        buf[..n].copy_from_slice(&piece[at..at + n]);
        if at + n == piece.len() {
            kept.pieces.pop_front();
            kept.at = 0;
        } else {
            kept.at += n;
        }
        Ok(n)
    }
}

/// What ends the reading ahead where the stream itself does not.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum End {
    /// How the stream begins is known.
    Known,
    /// There is no room for more of it.
    Held,
}

impl fmt::Display for End {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Known => "how the stream begins is known",
            Self::Held => "no more of the stream is held",
        })
    }
}

impl std::error::Error for End {}

impl End {
    fn of(e: &Error) -> Option<Self> {
        let read = e.downcast_ref::<io::Error>().and_then(io::Error::get_ref);
        let held = read.and_then(|e| e.downcast_ref());
        held.or_else(|| e.downcast_ref()).copied()
    }
}

/// How `source` begins. An error of reading or decoding it before that is
/// known is the caller's to tell: the decode would come to it as well.
fn begins(
    source: &Source,
    policy: OnCrcError,
    opts: &Options,
    sparse: SparseReading,
) -> Result<Begins> {
    let mut frames = Frames::new(policy, opts, sparse);
    let read = for_each_cut(source, policy, |cut| match cut {
        Cut::Frame(input) if frames.take(&input)? => Err(End::Known.into()),
        _ => Ok(()),
    })
    .and_then(|_| frames.finish());
    let held = match read.map_err(|e| (End::of(&e), e)) {
        Ok(()) | Err((Some(End::Known), _)) => false,
        Err((Some(End::Held), _)) => true,
        Err((None, e)) => return Err(e),
    };
    Ok(frames.look.found(held))
}

/// The syncframes of a stream, decoded for their metadata alone until it is
/// known how it begins.
struct Frames {
    decoder: ProgramDecoder,
    rate: Rate,
    look: Look,
}

impl Frames {
    fn new(policy: OnCrcError, opts: &Options, sparse: SparseReading) -> Self {
        let mut core = opts.core;
        core.samples = false;
        Self {
            decoder: ProgramDecoder::with_config(core, core_config(opts)).with_crc_policy(policy),
            rate: Rate::default(),
            look: Look::new(sparse, opts.split),
        }
    }

    /// Takes the next syncframe; whether how the stream begins is known.
    fn take(&mut self, input: &FrameInput<'_>) -> Result<bool> {
        if self.rate.left_at(&self.decoder, input).is_some() {
            self.finish()?;
            return Ok(true);
        }
        self.decoder.push_input(input)?;
        Ok(self.groups())
    }

    fn groups(&mut self) -> bool {
        while let Some(frame) = self.decoder.pop() {
            if self.look.take(&frame) {
                return true;
            }
        }
        false
    }

    /// No syncframe follows.
    fn finish(&mut self) -> Result<()> {
        self.decoder.finish()?;
        self.groups();
        Ok(())
    }
}

/// What the object reader holds of a stream until it is known how it begins,
/// where it is to play the channels that come before the first objects: the
/// syncframes as they came, [`HELD`] of them at the most.
pub(crate) struct Leading {
    frames: Frames,
    held: VecDeque<Held>,
    size: usize,
}

enum Held {
    Frame {
        bytes: Box<[u8]>,
        header: FrameHeader,
        offset: u64,
        crc: Option<bool>,
    },
    Lost {
        bytes: Box<[u8]>,
        header: FrameHeader,
        offset: u64,
        chanmap: Option<u16>,
    },
    Gap(Ac3Gap),
}

impl Leading {
    pub(crate) fn new(policy: OnCrcError) -> Self {
        Self {
            frames: Frames::new(policy, &Options::default(), SparseReading::Measured),
            held: VecDeque::new(),
            size: 0,
        }
    }

    /// Takes the next syncframe, whose checksum was found to be `crc`; whether
    /// the stream is to be played from its beginning now ([`Self::play`]).
    pub(crate) fn frame(&mut self, input: &FrameInput<'_>, crc: Option<bool>) -> Result<bool> {
        self.hold(Held::Frame {
            bytes: input.bytes().into(),
            header: input.header().clone(),
            offset: input.offset(),
            crc,
        });
        Ok(self.frames.take(input)? || self.is_full())
    }

    /// [`Self::frame`] of a syncframe whose header does not read.
    pub(crate) fn lost(&mut self, frame: &LostFrame<'_>) -> Result<bool> {
        self.hold(Held::Lost {
            bytes: frame.bytes.into(),
            header: frame.header.clone(),
            offset: frame.offset,
            chanmap: frame.chanmap,
        });
        Ok(self.frames.take(&frame.input())? || self.is_full())
    }

    /// Bytes that are no syncframe, held as [`JocStream::gap`] takes them:
    /// what is skipped up to the next syncframe is one gap, in however many
    /// pieces it is told. So there are no more gaps than frames, whose count
    /// [`HELD`] bounds, and one.
    pub(crate) fn gap(&mut self, gap: Ac3Gap) {
        if gap.bytes == 0 {
            return;
        }
        if let Some(Held::Gap(before)) = self.held.back_mut() {
            before.bytes += gap.bytes;
        } else {
            self.hold(Held::Gap(gap));
        }
    }

    /// The stream has ended.
    pub(crate) fn finish(&mut self) -> Result<()> {
        self.frames.finish()
    }

    fn hold(&mut self, held: Held) {
        let bytes = match &held {
            Held::Frame { bytes, .. } | Held::Lost { bytes, .. } => bytes.len(),
            Held::Gap(_) => 0,
        };
        // short frames take more room beside their bytes than for them
        self.size += bytes + size_of::<Held>();
        self.held.push_back(held);
    }

    fn is_full(&self) -> bool {
        self.size >= HELD
    }

    /// Gives `stream` what was held, and the objects that come behind the
    /// channels alone where it begins with those.
    pub(crate) fn play(self, stream: &mut JocStream, out: &mut Delivery<'_>) -> Result<()> {
        let full = self.is_full();
        match self.frames.look.found(full) {
            Begins::Before(first) => stream.begins_alone(first),
            Begins::Unknown => return Err(ObjectError::ObjectsTooFar.into()),
            // refused where it is without the channels
            Begins::Alone | Begins::Otherwise => {}
        }
        for held in self.held {
            match held {
                Held::Frame {
                    bytes,
                    header,
                    offset,
                    crc,
                } => {
                    let input = FrameInput::new(&bytes, &header).at(offset).with_crc(crc);
                    stream.take(&input, out)?;
                }
                Held::Lost {
                    bytes,
                    header,
                    offset,
                    chanmap,
                } => {
                    let bytes = &bytes;
                    let frame = LostFrame {
                        offset,
                        bytes,
                        header,
                        chanmap,
                    };
                    stream.lost(&frame.input(), out)?;
                }
                Held::Gap(gap) => stream.gap(gap),
            }
        }
        Ok(())
    }
}

/// The frame groups up to the first objects.
struct Look {
    sparse: SparseReading,
    follows: bool,
    watch: JocWatch,
    groups: u64,
    /// The group the channels alone began at.
    channels: Option<u64>,
    first: Option<Box<First>>,
}

impl Look {
    /// `follows` where every part has an output of its own.
    fn new(sparse: SparseReading, follows: bool) -> Self {
        Self {
            sparse,
            follows,
            watch: JocWatch::new(true).following(follows),
            groups: 0,
            channels: None,
            first: None,
        }
    }

    /// Takes the next frame group; whether it was the last that is wanted.
    fn take(&mut self, frame: &ProgramFrame) -> bool {
        let payloads = programme_payloads(frame, self.sparse);
        let leading = self.groups > 0 || frame.leading_silence > 0;
        if self.channels.is_none() {
            match Opening::of(frame, &payloads, leading) {
                Opening::Channels => self.channels = Some(self.groups),
                Opening::Objects => return true,
                Opening::Unsaid => {}
            }
        }
        self.groups += 1;
        // objects that are others before the output could open with them end
        // it, but where the next one opens with those
        let stop = self.watch.take(frame, &payloads).2;
        if matches!(stop, Some(Stop::Layout(_))) && !self.follows {
            return true;
        }
        if self.channels.is_none() || payloads.wait_for_programme(frame, true) {
            return false;
        }
        let own = payloads.joc_header().zip(payloads.oamd.first());
        self.first = own.map(|(header, own)| {
            Box::new(First {
                header,
                clip_gain: payloads.joc.as_ref().map(|joc: &Joc| joc.clipgain),
                oamd: own.oamd.clone(),
                channels: own_channels(frame),
            })
        });
        self.first.is_some()
    }

    /// What was found, up to where no more of the stream could be `held` or
    /// up to its end.
    fn found(self, held: bool) -> Begins {
        match (self.channels, self.first) {
            (Some(_), Some(first)) => Begins::Before(first),
            (Some(_), None) if held => Begins::Unknown,
            (Some(0), None) => Begins::Alone,
            _ => Begins::Otherwise,
        }
    }
}

#[cfg(test)]
#[path = "../../tests/support/bits.rs"]
#[allow(dead_code, reason = "the tests here use a part of the support")]
mod bits;
#[cfg(test)]
#[path = "../../tests/support/carrier.rs"]
#[allow(dead_code, reason = "the tests here use a part of the support")]
mod carrier;

#[cfg(test)]
mod tests {
    use std::io::Cursor;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    /// Bytes that come so many at a time at the most, as those of a pipe do,
    /// and how many have come.
    struct Pipe(Cursor<Vec<u8>>, usize, Arc<AtomicUsize>);

    impl Pipe {
        fn of(bytes: &[u8]) -> Self {
            Self(Cursor::new(bytes.to_vec()), 1000, Arc::default())
        }
    }

    impl Read for Pipe {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let n = buf.len().min(self.1);
            let n = self.0.read(&mut buf[..n])?;
            self.2.fetch_add(n, Ordering::Relaxed);
            Ok(n)
        }
    }

    fn fixture(name: &str) -> Vec<u8> {
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../oadec-eac3/tests/fixtures/");
        std::fs::read(format!("{dir}{name}")).unwrap()
    }

    fn whole(source: &Source) -> Vec<u8> {
        let mut bytes = Vec::new();
        source.open().unwrap().read_to_end(&mut bytes).unwrap();
        bytes
    }

    /// The stream that is read ahead reads whole again, wherever the reading
    /// ahead stopped; and no more of it is held than there is room for.
    #[test]
    fn r20_p7_a_stream_read_ahead_is_whole_again() {
        let (five, objects) = (
            fixture("eac3-51-hybrid-coupled.ec3"),
            fixture("joc-512-tones.ec3"),
        );
        // channels for longer than the head of a pipe is held anyway
        let ahead = five.repeat(200_000 / five.len() + 1);
        let both = [&ahead[..], &objects].concat();
        // what is damaged says nothing of how much is held
        let mut hurt = both.clone();
        hurt[five.len() / 12 - 3] ^= 1;
        let head = crate::eac3::SNIFF_BYTES;
        for (bytes, room, at_once, begins) in [
            (&both, HELD, 1000, "Before"),
            (&both, 100_000, 1000, "Unknown"),
            (&both, 100_000, usize::MAX, "Unknown"),
            (&hurt, HELD, 1000, "Before"),
            (&hurt, 100_000, 1000, "Unknown"),
            (&ahead, HELD, 1000, "Alone"),
            (&objects, HELD, usize::MAX, "Otherwise"),
        ] {
            let mut pipe = Pipe::of(bytes);
            pipe.1 = at_once;
            let come = Arc::clone(&pipe.2);
            let source = Source::once("pipe", pipe).unwrap();
            let (found, again) = look_ahead_of(
                &source,
                OnCrcError::Conceal,
                &Options::default(),
                SparseReading::Measured,
                room,
            )
            .unwrap();
            assert!(format!("{found:?}").starts_with(begins), "{found:?}");
            let come = come.load(Ordering::Relaxed);
            assert!(come <= room.max(head), "{come} bytes");
            if begins == "Otherwise" {
                assert_eq!(come, head.min(bytes.len()));
            }
            assert!(whole(&again) == *bytes);
        }
        // what comes of one that is at hand is the same
        let found = begins(
            &Source::memory("memory", both),
            OnCrcError::Conceal,
            &Options::default(),
            SparseReading::Measured,
        );
        let Ok(Begins::Before(first)) = found else {
            panic!("{found:?}");
        };
        // the objects are made of the channels their own group has
        assert_eq!((first.header.num_channels, first.channels.len()), (7, 8));
    }

    /// What was kept is let go piece by piece as it is read again, and is no
    /// more than the bytes there were.
    #[test]
    fn r20_p7_what_is_held_of_a_pipe_is_given_back() {
        let bytes: Vec<u8> = (0..3 * PIECE + 5).map(|i| (i % 251) as u8).collect();
        let kept = Arc::new(Mutex::new(Kept {
            from: Growing::new(Source::memory("bytes", bytes.clone()).open().unwrap()),
            pieces: VecDeque::new(),
            room: 2 * PIECE + 7,
            at: 0,
        }));
        let mut buf = vec![0; 4 * PIECE];
        let mut reads = Vec::new();
        let mut ahead = Ahead(Arc::clone(&kept));
        let e = loop {
            match ahead.read(&mut buf) {
                Ok(n) => reads.push(n),
                Err(e) => break e,
            }
        };
        assert_eq!(End::of(&e.into()), Some(End::Held));
        assert_eq!(reads[..3], [FEW, FEW, 2 * FEW]);
        assert_eq!(reads.iter().sum::<usize>(), 2 * PIECE + 7);
        let held = |kept: &Mutex<Kept>| of(kept).pieces.iter().map(Vec::capacity).sum::<usize>();
        assert!(held(&kept) <= 3 * PIECE + 7, "{}", held(&kept));
        let mut again = Again(Arc::clone(&kept));
        let mut whole = vec![0; PIECE];
        again.read_exact(&mut whole).unwrap();
        assert_eq!(of(&kept).pieces.len(), 2);
        again.read_to_end(&mut whole).unwrap();
        assert!(whole == bytes);
        assert_eq!(held(&kept), 0);
    }

    /// The object reader holds as much of the channels ahead and no more, short
    /// frames by the room they take, and says why it gives nothing.
    #[test]
    fn r21_p8b_a_reader_of_leading_channels_holds_no_more_than_that() {
        struct Events(usize);
        impl crate::object_stream::ObjectSink for Events {
            fn on_event(
                &mut self,
                _: crate::object_stream::ObjectEvent<'_>,
            ) -> crate::object_stream::SinkResult {
                self.0 += 1;
                Ok(())
            }
        }
        let five = fixture("eac3-51-hybrid-coupled.ec3");
        let objects = fixture("joc-512-tones.ec3");
        let mut short = five[..8].to_vec();
        short[2] &= !7;
        short[3] = 3;
        short[6..].fill(0);
        let options = crate::object_stream::ObjectStreamOptions {
            leading_channels: true,
            ..Default::default()
        };
        // what is read before the frames are known is no part of what is held
        let head = crate::eac3::SNIFF_BYTES + (64 << 10);
        for (ahead, given, most) in [
            (five.repeat(HELD / 2 / five.len()), true, usize::MAX),
            (five.repeat(HELD / five.len() + 9), false, HELD + head),
            (
                [&five[..], &short.repeat(HELD / 8)].concat(),
                false,
                HELD / 4 + head,
            ),
        ] {
            let pipe = Pipe::of(&[&ahead[..], &objects].concat());
            let come = Arc::clone(&pipe.2);
            let mut events = Events(0);
            let end = crate::object_stream::decode_object_reader(pipe, &options, &mut events);
            if given {
                assert!(end.is_ok() && events.0 > 0, "{end:?}");
            } else {
                assert!(matches!(end, Err(ObjectError::ObjectsTooFar)), "{end:?}");
                assert_eq!(events.0, 0);
            }
            assert!(come.load(Ordering::Relaxed) <= most, "{come:?} for {most}");
        }
        // and frames whose headers do not read by the same count
        let one = &five[..five.len() / 12];
        let mut leading = Leading::new(OnCrcError::Conceal);
        let lost = |n: usize| LostFrame {
            offset: (n * one.len()) as u64,
            bytes: one,
            header: FrameHeader::parse(one).unwrap(),
            chanmap: None,
        };
        let full = (0..HELD / one.len()).find(|&n| leading.lost(&lost(n)).unwrap());
        assert_eq!(full, Some((HELD - 1) / (one.len() + size_of::<Held>())));
    }

    /// Channels alone behind more damage than is held are not heard, and that is
    /// told where the objects come in, and a payload that is lost behind them of
    /// its own group; nothing more is held for it.
    #[test]
    fn r22_p2_channels_behind_more_damage_than_is_held_are_told() {
        use crate::object_stream::{ObjectEnd, ObjectEvent, ObjectSink, SinkResult};
        use oadec_emdf::container::PAYLOAD_ID_OAMD;
        struct Events(Arc<AtomicUsize>, Option<usize>, Vec<String>);
        impl ObjectSink for Events {
            fn on_event(&mut self, event: ObjectEvent<'_>) -> SinkResult {
                // what had come when the first event was told
                self.1.get_or_insert(self.0.load(Ordering::Relaxed));
                if matches!(event, ObjectEvent::Opened(_)) {
                    self.2.push("Opened".to_string());
                } else if format!("{event:?}").contains("Damaged") {
                    self.2.push(format!("{event:?}"));
                }
                Ok(())
            }
        }
        let five = fixture("eac3-51-hybrid-coupled.ec3");
        let objects = fixture("../../../oadec-cli/tests/fixtures/authored-scene.ec3");
        let one = &five[..five.len() / 12];
        let mut hurt = one.to_vec();
        hurt[one.len() - 3] ^= 1;
        let options = crate::object_stream::ObjectStreamOptions {
            leading_channels: true,
            ..Default::default()
        };
        let most = HELD + crate::eac3::SNIFF_BYTES + (64 << 10);
        // a group of the scene, which declares its payload, without it
        let group = &objects[..carrier::groups(&objects).unwrap()[1][0].0];
        let oamd = carrier::first_payloads(group, PAYLOAD_ID_OAMD).remove(0);
        let lost = carrier::with_containers(group, |_| {
            Some(carrier::emdf_container(&[(
                PAYLOAD_ID_OAMD,
                oamd.as_ref()?,
            )]))
        })
        .unwrap();
        let damage = HELD / hurt.len() + 1;
        for (channels, lost) in [(0, &[][..]), (2, &[]), (2, &lost)] {
            let ahead = [&hurt.repeat(damage)[..], &one.repeat(channels), lost];
            let pipe = Pipe::of(&[&ahead.concat()[..], &objects].concat());
            let mut events = Events(Arc::clone(&pipe.2), None, Vec::new());
            let end = crate::object_stream::decode_object_reader(pipe, &options, &mut events);
            assert!(matches!(end, Ok(ObjectEnd::Complete(_))), "{end:?}");
            assert!(events.1.is_some_and(|come| come <= most), "{:?}", events.1);
            let opened = events.2.iter().position(|e| e == "Opened").unwrap();
            let told: Vec<_> = events.2[..opened]
                .iter()
                .filter(|e| e.contains("channels alone before the first JOC objects"))
                .collect();
            assert_eq!(told.len(), usize::from(channels > 0), "{told:?}");
            let count = format!("count: {channels},");
            assert!(told.iter().all(|e| e.contains(&count)), "{told:?}");
            let own = events.2[..opened].iter();
            let own = own.filter(|e| e.contains("count: 1, reason: \"invalid"));
            assert_eq!(own.count(), usize::from(!lost.is_empty()));
        }
    }

    /// Skipped bytes take no more room for being skipped in pieces, whatever a
    /// stream of them has before it.
    #[test]
    fn r21_p8b_bytes_that_are_skipped_are_held_as_one_gap() {
        struct Holds(Leading, usize);
        impl crate::pipeline::Stage for Holds {
            fn unit(&mut self, unit: &crate::pipeline::UnitRef<'_>) -> Result<()> {
                let crate::pipeline::Head::Ac3(header) = unit.head else {
                    panic!("no syncframe")
                };
                let input = FrameInput::new(unit.bytes, header).at(unit.offset);
                self.0.frame(&input, unit.crc)?;
                Ok(())
            }

            fn gap(&mut self, gap: &Ac3Gap) {
                self.0.gap(*gap);
                self.1 += 1;
            }

            fn finish(&mut self, _: &crate::pipeline::PassEnd) -> Result<()> {
                self.0.finish()
            }
        }
        let five = fixture("eac3-51-hybrid-coupled.ec3");
        let one = &five[..five.len() / 12];
        // each a sync word whose header does not read
        let none = [0x0B, 0x77, 0xFF, 0xFF, 0xFF, 0xFF].repeat(5000);
        for (bytes, most, gaps) in [
            (none.clone(), 1, 1),
            ([one, &none].concat(), 2, 1),
            ([one, &none, one, one, &none, one].concat(), 6, 2),
        ] {
            let once = crate::pipeline::Once::new(Cursor::new(bytes)).unwrap();
            let mut holds = Holds(Leading::new(OnCrcError::Conceal), 0);
            crate::pipeline::Pass::run(once, "gaps", None, &mut [&mut holds]).unwrap();
            assert!(holds.1 > 5000, "{} gaps are told", holds.1);
            // as a pass can close with
            holds.0.gap(Ac3Gap {
                offset: 0,
                sync_error: true,
                bytes: 0,
            });
            assert_eq!(holds.0.held.len(), most);
            let gap = |held: &Held| match held {
                Held::Gap(gap) => Some(gap.bytes as usize),
                _ => None,
            };
            let skipped: Vec<_> = holds.0.held.iter().filter_map(gap).collect();
            assert_eq!(skipped, vec![none.len(); gaps]);
            let frames = (most - gaps) * one.len();
            assert_eq!(holds.0.size, frames + most * size_of::<Held>());
        }
    }

    /// A render of a pipe with more channels ahead than are held is refused,
    /// and told what does it; the same bytes at hand are rendered.
    #[test]
    fn r20_p7_a_pipe_with_too_much_ahead_is_told_of_the_file() {
        let five = fixture("eac3-51-hybrid-coupled.ec3");
        let mut bytes = five.repeat(HELD / five.len() + 1);
        bytes.extend(fixture("joc-512-tones.ec3"));
        let layout = oadec_render::layout("5.1").unwrap();
        let form = crate::output::PcmForm::of(crate::output::Container::Pcm);
        let options = Options {
            render: Some(crate::render::RenderTo::speakers(layout, form)),
            ..Options::default()
        };
        let dir = std::env::temp_dir().join(format!("oadec-r20-p7-pipe-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let write = |source: &Source| {
            let compat = super::super::JocCompat::default();
            super::super::write_with(
                source,
                &dir.join("a.pcm"),
                &options,
                compat,
                &mut io::sink(),
            )
        };
        let pipe = Source::once("pipe", Pipe::of(&bytes)).unwrap();
        let why = format!("{:#}", write(&pipe).unwrap_err());
        assert!(
            why.ends_with("; the same stream given by its name is read up to them"),
            "{why}"
        );
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
        write(&Source::memory("memory", bytes)).unwrap();
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
