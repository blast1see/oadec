//! What comes behind the channels alone that an E-AC-3 stream begins with.
//!
//! A render plays those channels beside the objects that come after them, so
//! it has to know the objects before it writes its first row; and a stream in
//! which none come is refused before anything is decoded. The frames are read
//! for their metadata alone, up to the first objects. A stream that begins
//! with objects is left at its first frame group, and one that can be read
//! again is not read ahead at all unless its decode meets channels alone
//! before any objects ([`Opening`]).

use std::io::{self, Cursor, Read};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use anyhow::{Result, bail};
use oadec_eac3::program::ProgramLayout;
use oadec_eac3::{ChannelLoc, OnCrcError, ProgramDecoder, ProgramFrame};
use oadec_emdf::joc::{Joc, JocHeader, SparseReading};
use oadec_emdf::oamd::Oamd;

use super::{FramePayloads, core_config, programme_payloads};
use crate::damf::Options;
use crate::eac3::{Cut, Rate, for_each_cut};
use crate::joc_part::{JocSeen, JocWatch, Stop};
use crate::source::{Reader, Source, Walk, Watcher};

/// How much of a stream read once, as it arrives, is held while its first
/// objects are looked for: the read-ahead of a TrueHD stream holds as much.
/// The unit tests come to the end of less.
const HELD: usize = if cfg!(test) { 1 << 19 } else { 64 << 20 };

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

/// How a stream begins.
#[derive(Debug)]
pub(super) enum Begins {
    /// With objects, or with nothing that says it has none.
    Otherwise,
    /// With channels alone, and these objects come behind them.
    Before(Box<First>),
    /// With channels alone, and no objects come.
    Alone,
    /// With channels alone, and no objects come in what is held of it.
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
    ) -> Option<Begins> {
        if self.opening != Opening::Unsaid {
            return None;
        }
        let leading = self.groups > 0 || frame.leading_silence > 0;
        self.groups += 1;
        self.opening = Opening::of(frame, &programme_payloads(frame, sparse), leading);
        (self.opening == Opening::Channels).then(|| {
            let quiet = source.clone().watched(Arc::new(Quiet));
            begins(&quiet, policy, opts, sparse)
        })
    }
}

/// Reads `source`, which can be read once, up to its first objects if it
/// begins with channels alone. Gives as well what is to be read in its place.
pub(super) fn look_ahead(
    source: &Source,
    policy: OnCrcError,
    opts: &Options,
    sparse: SparseReading,
) -> io::Result<(Begins, Source)> {
    look_ahead_of(source, policy, opts, sparse, HELD)
}

fn look_ahead_of(
    source: &Source,
    policy: OnCrcError,
    opts: &Options,
    sparse: SparseReading,
    held: usize,
) -> io::Result<(Begins, Source)> {
    let kept = Arc::new(Mutex::new(Kept {
        from: Some(source.open()?),
        bytes: Vec::new(),
        most: held,
        full: false,
    }));
    let looked = Source::once(source.name(), Shared(Arc::clone(&kept)))?;
    let mut found = begins(&looked, policy, opts, sparse);
    let mut kept = of(&kept);
    if kept.full && matches!(found, Begins::Alone) {
        found = Begins::Unknown;
    }
    let bytes = Cursor::new(std::mem::take(&mut kept.bytes));
    let rest = kept.from.take().expect("the reader is taken once");
    let mut again = Source::once(source.name(), bytes.chain(rest))?;
    if let Some(watcher) = source.watcher() {
        again = again.watched(Arc::clone(watcher));
    }
    Ok((found, again))
}

/// What a stream read once has given, for another to read it again.
#[derive(Debug)]
struct Kept {
    from: Option<Reader>,
    bytes: Vec<u8>,
    most: usize,
    full: bool,
}

struct Shared(Arc<Mutex<Kept>>);

fn of(kept: &Mutex<Kept>) -> MutexGuard<'_, Kept> {
    kept.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Read for Shared {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let mut kept = of(&self.0);
        if kept.bytes.len() >= kept.most {
            kept.full = true;
            return Err(io::Error::other("no more of the stream is held"));
        }
        let n = kept.from.as_mut().map_or(Ok(0), |from| from.read(buf))?;
        kept.bytes.extend_from_slice(&buf[..n]);
        Ok(n)
    }
}

/// Nobody is told of the reading ahead.
#[derive(Debug)]
struct Quiet;

impl Watcher for Quiet {
    fn begin(&self, _: &'static str, _: u64) -> Box<dyn Walk> {
        Box::new(Self)
    }
}

impl Walk for Quiet {
    fn at(&mut self, _: u64) {}
}

/// What ends the reading; nobody is told it.
const FOUND: &str = "how the stream begins is known";

fn begins(source: &Source, policy: OnCrcError, opts: &Options, sparse: SparseReading) -> Begins {
    let mut core = opts.core;
    core.samples = false;
    let mut decoder = ProgramDecoder::with_config(core, core_config(opts)).with_crc_policy(policy);
    let mut rate = Rate::default();
    let mut look = Look::new(sparse);
    let mut groups = |decoder: &mut ProgramDecoder| -> Result<()> {
        while let Some(frame) = decoder.pop() {
            if look.take(&frame) {
                bail!(FOUND);
            }
        }
        Ok(())
    };
    // what else ends it ends the decode after it as well, which says so
    let _ = for_each_cut(source, policy, |cut| {
        let Cut::Frame(input) = cut else {
            return Ok(());
        };
        if rate.left_at(&decoder, &input).is_some() {
            decoder.finish()?;
            groups(&mut decoder)?;
            bail!(FOUND);
        }
        decoder.push_input(&input)?;
        groups(&mut decoder)
    })
    .and_then(|_| {
        decoder.finish()?;
        groups(&mut decoder)
    });
    look.found()
}

/// The frame groups up to the first objects.
struct Look {
    sparse: SparseReading,
    watch: JocWatch,
    groups: u64,
    /// The group the channels alone began at.
    channels: Option<u64>,
    first: Option<Box<First>>,
}

impl Look {
    fn new(sparse: SparseReading) -> Self {
        Self {
            sparse,
            watch: JocWatch::new(true),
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
        // objects that are others before the output could open with them
        if let (.., Some(Stop::Layout(_))) = self.watch.take(frame, &payloads) {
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

    fn found(self) -> Begins {
        match (self.channels, self.first) {
            (Some(_), Some(first)) => Begins::Before(first),
            (Some(0), None) => Begins::Alone,
            _ => Begins::Otherwise,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Bytes that come a few at a time, as those of a pipe do.
    struct Pipe(Cursor<Vec<u8>>);

    impl Read for Pipe {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let n = buf.len().min(1000);
            self.0.read(&mut buf[..n])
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
        for (bytes, room, begins) in [
            (&both, HELD, "Before"),
            (&both, 100_000, "Unknown"),
            (&ahead, HELD, "Alone"),
            (&objects, HELD, "Otherwise"),
        ] {
            let pipe = Pipe(Cursor::new(bytes.clone()));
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
            assert!(whole(&again) == *bytes);
        }
        // what comes of one that is at hand is the same
        let found = begins(
            &Source::memory("memory", both),
            OnCrcError::Conceal,
            &Options::default(),
            SparseReading::Measured,
        );
        let Begins::Before(first) = found else {
            panic!("{found:?}");
        };
        // the objects are made of the channels their own group has
        assert_eq!((first.header.num_channels, first.channels.len()), (7, 8));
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
        let pipe = Source::once("pipe", Pipe(Cursor::new(bytes.clone()))).unwrap();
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
