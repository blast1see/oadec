//! Where a command reads its stream from.

use std::fs::File;
use std::io::{self, Cursor, IsTerminal, Read};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

pub use track::{MkvTrack, Tracks, arriving, is_matroska_file, opened};

/// What a command line writes for standard input where it would name a file.
pub const STDIN: &str = "-";

/// What reports and messages call a stream that came in on standard input.
pub const STDIN_NAME: &str = "<stdin>";

/// How much of a stream that is read to its end is asked for at a time.
const PIECE: usize = 16 << 20;

/// How much of the head of a [`Source::once`] stream is held: what a look
/// at the head of a file reads to tell the codecs apart.
const HEAD: usize = crate::eac3::SNIFF_BYTES;

/// A stream a command reads: a file, or bytes that are already in memory.
///
/// A command reads its input more than once. It looks at the first bytes to
/// tell the codecs apart; most commands run the checks of `verify` over the
/// whole stream on a thread of their own, beside the pass that does their
/// work; and `verify --decode` decodes beside its scan. So a source is
/// something that opens again at its beginning as often as it is asked, and
/// that a second thread can hold: a clone of one is the same stream.
///
/// The stream can be a track of a Matroska file ([`Source::track`]). What is
/// read is then the bytes of the track alone, and the offsets and sizes told
/// of the stream are those of the track.
#[derive(Debug, Clone)]
pub struct Source {
    name: String,
    from: From,
    /// Who is told how far a walk over the stream has got; nobody, unless
    /// the source was given a watcher.
    watcher: Option<Arc<dyn Watcher>>,
    redirected_input: crate::output::OutputGuard,
    record: crate::integrity::Record,
    /// The track of a Matroska file the stream is, where it is one.
    track: Option<MkvTrack>,
}

/// Who is told how far a walk over a source has got.
///
/// A walk over a feature film reads gigabytes and takes minutes, and what
/// reads it does not know who is waiting: a terminal that wants a line drawn,
/// a window that wants a bar, nobody at all. So a walk draws nothing. It
/// tells the watcher of its source, when the source has one, and each walk is
/// told of on its own, because a command walks its stream more than once and
/// on more than one thread.
pub trait Watcher: std::fmt::Debug + Send + Sync {
    /// A walk over `total` bytes is beginning, and `what` is what it is
    /// doing. What is handed back is told where the walk is, and is dropped
    /// when the walk is over, however it ends.
    fn begin(&self, what: &'static str, total: u64) -> Box<dyn Walk>;

    /// Whether delivery diagnostics are requested.
    fn wants_diagnostics(&self) -> bool {
        false
    }

    /// A delivery diagnostic. The member identifies a presentation when
    /// decoding all presentations.
    fn diagnostic(
        &self,
        _kind: &str,
        _severity: oadec_diag::Severity,
        _message: &str,
        _member: Option<u8>,
    ) {
    }

    /// Further diagnostics of `kind` that were counted and not listed.
    fn unlisted(&self, _kind: &str, _count: u64, _member: Option<u8>) {}

    /// A failure scoped to one presentation of a delivery.
    fn member_failed(&self, _member: u8, _error: &(dyn std::error::Error + 'static)) {}
}

/// One walk that is being watched.
pub trait Walk {
    /// The walk has read `done` bytes of its stream. It is told for every
    /// unit of the stream, so what is done here is done often.
    fn at(&mut self, done: u64);

    /// The exact number of bytes at the end of a completed walk.
    fn finish(&mut self, done: u64) {
        let _ = done;
    }
}

/// The telling of one walk: to the watcher of its source, or to nobody.
pub struct Walking(Option<Box<dyn Walk>>);

impl std::fmt::Debug for Walking {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(if self.0.is_some() {
            "Walking(watched)"
        } else {
            "Walking(unwatched)"
        })
    }
}

impl Walking {
    /// Begins the telling of a walk over `total` bytes to `watcher`, or to
    /// nobody: for a walk over a stream that is no [`Source`].
    #[must_use]
    pub fn of(watcher: Option<&Arc<dyn Watcher>>, what: &'static str, total: u64) -> Self {
        Self(watcher.map(|w| w.begin(what, total)))
    }

    /// The walk has read `done` bytes.
    pub fn at(&mut self, done: u64) {
        if let Some(walk) = &mut self.0 {
            walk.at(done);
        }
    }

    /// Reports the exact byte count after reading to the end.
    pub fn finish(&mut self, done: u64) {
        if let Some(walk) = &mut self.0 {
            walk.finish(done);
        }
    }
}

#[derive(Debug, Clone)]
enum From {
    File(PathBuf),
    Memory(Arc<[u8]>),
    /// A stream that was read to its end, in the pieces it was read in.
    Pieces(Arc<[Box<[u8]>]>),
    /// A stream that can be read past its head once (see [`Source::once`]).
    Once(Arc<OnceStream>),
    /// The track of the Matroska file at the path; which, [`Source::track`]
    /// has.
    Track(PathBuf),
}

/// The stream of [`Source::once`]: its head, held to be read as often as
/// it is asked for, and the rest, which the first reader to read past the
/// head takes.
struct OnceStream {
    head: Arc<[u8]>,
    /// The stream ended within its head: there is nothing past it, for any
    /// reader, the first or another.
    ended: bool,
    rest: Mutex<Option<Box<dyn Read + Send>>>,
    /// The last bytes read of it: an output of a stream that ends inside a
    /// unit is partial.
    last: crate::output::LastBytes,
}

impl std::fmt::Debug for OnceStream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OnceStream")
            .field("head", &self.head.len())
            .finish_non_exhaustive()
    }
}

/// What a second reader of a [`Source::once`] stream is told when it reads
/// past the head.
pub const READ_ONCE: &str = "the stream can be read once, as it arrives, and it already was";

impl Source {
    /// The file at `path`. Nothing is opened until the source is read, so a
    /// file that is not there is the complaint of whoever reads it first.
    #[must_use]
    pub fn file(path: &Path) -> Self {
        Self {
            name: path.display().to_string(),
            from: From::File(path.to_path_buf()),
            watcher: None,
            redirected_input: crate::output::OutputGuard::default(),
            record: crate::integrity::Record::default(),
            track: None,
        }
    }

    /// Protects a named file input when the decode opens an output. The
    /// guard also protects a regular file redirected to standard input.
    ///
    /// # Errors
    /// When the file input cannot be inspected or held for reading.
    pub fn output_guard(&self) -> io::Result<crate::output::OutputGuard> {
        let guard = match &self.from {
            From::File(path) | From::Track(path) => crate::output::OutputGuard::for_input(path)?,
            // what is in memory tells its end as the file would
            From::Memory(bytes) => self.redirected_input.ending_in(|last| last.push(bytes)),
            From::Pieces(pieces) => self
                .redirected_input
                .ending_in(|last| pieces.iter().for_each(|piece| last.push(piece))),
            From::Once(stream) => self.redirected_input.ending_as_read(&stream.last),
        };
        let guard = match &self.track {
            Some(track) => guard.of_track(track),
            None => guard,
        };
        Ok(guard.recorded(&self.record))
    }

    /// What the outputs of the stream came to: every clone of the source, and
    /// every guard it gives, has the same record.
    #[must_use]
    pub const fn record(&self) -> &crate::integrity::Record {
        &self.record
    }

    /// Bytes in memory, under the name a report is to give them.
    #[must_use]
    pub fn memory(name: impl Into<String>, bytes: impl Into<Arc<[u8]>>) -> Self {
        Self {
            name: name.into(),
            from: From::Memory(bytes.into()),
            watcher: None,
            redirected_input: crate::output::OutputGuard::default(),
            record: crate::integrity::Record::default(),
            track: None,
        }
    }

    /// The stream a command line names: the file at `path`, or standard
    /// input where the path is `-`. Of a Matroska file it is the track
    /// numbered `track`, or the one that is chosen without a number
    /// (docs/matroska.md).
    ///
    /// # Errors
    /// What [`Source::stdin`] gives, and of a Matroska file what stands in
    /// the way of reading a track of it. A file that is not one is not looked
    /// at past its first bytes, and one that cannot be opened is the complaint
    /// of whoever reads it first.
    pub fn named(path: &Path, track: Option<u64>) -> anyhow::Result<Self> {
        if path.as_os_str() == STDIN {
            return Self::stdin(track);
        }
        let file = Self::file(path);
        let track = MkvTrack::of_file(path, track)?;
        Ok(match &track {
            Some(_) => Self {
                from: From::Track(path.to_path_buf()),
                ..file
            }
            .of_track(track),
            None => file,
        })
    }

    /// The source as what `track` gives, where there is one.
    fn of_track(mut self, track: Option<MkvTrack>) -> Self {
        if let Some(track) = &track {
            self.name = track.of(&self.name);
        }
        self.track = track;
        self
    }

    /// Standard input, read to its end; of a Matroska file, the track that
    /// [`Source::named`] would read, and nothing else of it.
    ///
    /// A command reads its stream more than once and a pipe can be read
    /// once, so the stream is taken into memory whole before the command
    /// starts, and stays there for as long as the command runs.
    ///
    /// # Errors
    /// When standard input is a terminal, which has no stream to give, when
    /// reading it fails, and when no track of a Matroska file can be read.
    pub fn stdin(track: Option<u64>) -> anyhow::Result<Self> {
        let redirected_input = crate::output::OutputGuard::for_stdin()?;
        let (reader, track) = arriving(Box::new(piped_stdin()?), STDIN_NAME, track)?;
        let mut source = Self::read_whole(STDIN_NAME, reader).map_err(of_stdin)?;
        source.redirected_input = redirected_input;
        Ok(source.of_track(track))
    }

    /// Standard input, to be read once as it arrives: the head that tells
    /// the codecs apart is held, and the rest is read by the one pass that
    /// reads past it (see [`Source::once`]).
    ///
    /// # Errors
    /// When standard input is a terminal, when reading its head fails, and
    /// when no track of a Matroska file can be read.
    pub fn stdin_once(track: Option<u64>) -> anyhow::Result<Self> {
        let redirected_input = crate::output::OutputGuard::for_stdin()?;
        let (reader, track) = arriving(Box::new(piped_stdin()?), STDIN_NAME, track)?;
        let mut source = Self::once(STDIN_NAME, reader).map_err(of_stdin)?;
        source.redirected_input = redirected_input;
        Ok(source.of_track(track))
    }

    /// The track of a Matroska file the stream is; `None` where the source is
    /// the stream itself.
    #[must_use]
    pub const fn track(&self) -> Option<&MkvTrack> {
        self.track.as_ref()
    }

    /// A stream that is read once, as it arrives, under the name a report
    /// is to give it. Its first `HEAD` bytes are read here and held: every
    /// reader of the source starts with them, so the codecs are told apart
    /// as often as a command asks. The first reader that reads past them
    /// takes the rest of the stream; a reader after it that reads past them
    /// is given an error ([`READ_ONCE`]); a stream that ended within its
    /// head has nothing past it, and every reader ends there, an empty one
    /// at once (round 11, review İ7b İ1). A command that walks its stream
    /// once (the object outputs, `decode --format damf|adm`) holds no more of
    /// it than the head and what it is decoding.
    ///
    /// # Errors
    /// What reading the head gives.
    pub fn once(name: impl Into<String>, mut from: impl Read + Send + 'static) -> io::Result<Self> {
        let mut head = vec![0u8; HEAD];
        let mut held = 0;
        while held < HEAD {
            match from.read(&mut head[held..]) {
                Ok(0) => break,
                Ok(n) => held += n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
        head.truncate(held);
        let last = crate::output::LastBytes::default();
        last.push(&head);
        Ok(Self {
            name: name.into(),
            from: From::Once(Arc::new(OnceStream {
                ended: held < HEAD,
                head: head.into(),
                rest: Mutex::new(Some(Box::new(from))),
                last,
            })),
            watcher: None,
            redirected_input: crate::output::OutputGuard::default(),
            record: crate::integrity::Record::default(),
            track: None,
        })
    }

    /// Whether the source is a stream that can be read past its head once
    /// ([`Source::once`]): a command that would read it twice reads it in
    /// one pass instead.
    #[must_use]
    pub fn is_once(&self) -> bool {
        matches!(self.from, From::Once(_))
    }

    /// Who is told how far a walk over the source has got, if anybody.
    #[must_use]
    pub fn watcher(&self) -> Option<&Arc<dyn Watcher>> {
        self.watcher.as_ref()
    }

    pub(crate) fn diagnostic_watcher(&self) -> Option<&dyn Watcher> {
        self.watcher
            .as_deref()
            .filter(|watcher| watcher.wants_diagnostics())
    }

    /// Whatever `from` gives until it ends, under the name a report is to
    /// give it. The bytes are kept in the pieces they are read in, so a
    /// stream of any length is in memory once and is never copied.
    ///
    /// # Errors
    /// What reading gives.
    pub fn read_whole(name: impl Into<String>, from: impl Read) -> io::Result<Self> {
        Ok(Self {
            name: name.into(),
            from: From::Pieces(pieces(from, PIECE)?.into()),
            watcher: None,
            redirected_input: crate::output::OutputGuard::default(),
            record: crate::integrity::Record::default(),
            track: None,
        })
    }

    /// The same stream with someone to tell how far each walk over it has
    /// got. A clone of the source has the same watcher. Of a track it is told
    /// how far the walk has got in the Matroska file.
    #[must_use]
    pub fn watched(mut self, watcher: Arc<dyn Watcher>) -> Self {
        self.watcher = Some(match (&self.track, &self.from) {
            // in memory the track is all there is to walk over
            (None, _) | (_, From::Pieces(_)) => watcher,
            (Some(track), _) => track.watched(watcher),
        });
        self
    }

    /// Begins the telling of a walk over `total` bytes of the source. Where
    /// nobody watches, what comes back tells nobody.
    #[must_use]
    pub fn walk(&self, what: &'static str, total: u64) -> Walking {
        Walking(self.watcher.as_ref().map(|w| w.begin(what, total)))
    }

    /// What reports and messages call the source: for a file, its path as it
    /// was given.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Opens the source at its beginning.
    ///
    /// # Errors
    /// What opening the file gives; bytes in memory always open.
    pub fn open(&self) -> io::Result<Reader> {
        Ok(match &self.from {
            From::File(path) => Reader::File(File::open(path)?),
            From::Memory(bytes) => Reader::Memory(Cursor::new(Arc::clone(bytes))),
            From::Pieces(pieces) => Reader::Pieces(Pieces {
                pieces: Arc::clone(pieces),
                piece: 0,
                at: 0,
            }),
            From::Once(stream) => Reader::Once(OnceReader {
                stream: Arc::clone(stream),
                at: 0,
                rest: None,
            }),
            From::Track(path) => {
                let track = self.track.as_ref().ok_or(io::ErrorKind::InvalidInput)?;
                Reader::Track(TrackReader(track.open(path)?))
            }
        })
    }

    /// Whether the bytes of the source are there to be read: a file that is
    /// a regular one, or bytes in memory. A named pipe or a device is opened
    /// by a path as well, and may even tell a size.
    pub(crate) fn is_at_hand(&self) -> bool {
        match &self.from {
            From::File(path) | From::Track(path) => {
                std::fs::metadata(path).is_ok_and(|of| of.is_file())
            }
            From::Memory(_) | From::Pieces(_) => true,
            From::Once(_) => false,
        }
    }

    /// The size of the source in bytes.
    ///
    /// # Errors
    /// What asking the file system for the size of the file gives.
    pub fn size(&self) -> io::Result<u64> {
        Ok(match &self.from {
            From::File(path) => std::fs::metadata(path)?.len(),
            From::Memory(bytes) => bytes.len() as u64,
            From::Pieces(pieces) => pieces.iter().map(|p| p.len() as u64).sum(),
            // not known until the stream has ended; a walk is told 0
            From::Once(_) | From::Track(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    "the size of a stream read as it arrives is not known",
                ));
            }
        })
    }
}

/// Standard input, to be read as a stream: refused where it is a terminal,
/// which has no stream to give, in the words [`Source::stdin`] refuses it in.
///
/// # Errors
/// When standard input is a terminal.
pub fn piped_stdin() -> io::Result<io::Stdin> {
    let stdin = io::stdin();
    if stdin.is_terminal() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "`-` reads the stream from standard input, and standard input is a terminal here: \
             pipe a stream into the command",
        ));
    }
    Ok(stdin)
}

/// `e`, met while standard input was read.
fn of_stdin(e: io::Error) -> io::Error {
    io::Error::new(e.kind(), format!("reading standard input: {e}"))
}

/// Reads `from` to its end in pieces of `len` bytes; the last holds what was
/// left, and a stream that held nothing gives none.
fn pieces(mut from: impl Read, len: usize) -> io::Result<Vec<Box<[u8]>>> {
    let mut out = Vec::new();
    loop {
        let mut piece = Vec::with_capacity(len);
        from.by_ref().take(len as u64).read_to_end(&mut piece)?;
        let whole = piece.len() == len;
        if !piece.is_empty() {
            out.push(piece.into_boxed_slice());
        }
        if !whole {
            return Ok(out);
        }
    }
}

/// A stream held in the pieces it was read in, opened for reading.
#[derive(Debug)]
pub struct Pieces {
    pieces: Arc<[Box<[u8]>]>,
    /// The piece the next byte is in, and where in it.
    piece: usize,
    at: usize,
}

impl Read for Pieces {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let mut n = 0;
        while n < buf.len() {
            let Some(piece) = self.pieces.get(self.piece) else {
                break;
            };
            let left = &piece[self.at..];
            if left.is_empty() {
                self.piece += 1;
                self.at = 0;
                continue;
            }
            let take = left.len().min(buf.len() - n);
            buf[n..n + take].copy_from_slice(&left[..take]);
            n += take;
            self.at += take;
        }
        Ok(n)
    }
}

/// A [`Source::once`] stream opened for reading: its head, then the rest,
/// taken from the stream by the first reader to get there.
pub struct OnceReader {
    stream: Arc<OnceStream>,
    /// How much of the head has been given.
    at: usize,
    /// The rest of the stream, once this reader has taken it.
    rest: Option<Box<dyn Read + Send>>,
}

impl std::fmt::Debug for OnceReader {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OnceReader")
            .field("at", &self.at)
            .field("past_the_head", &self.rest.is_some())
            .finish_non_exhaustive()
    }
}

impl Read for OnceReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let head = &self.stream.head[self.at..];
        if !head.is_empty() {
            let n = head.len().min(buf.len());
            buf[..n].copy_from_slice(&head[..n]);
            self.at += n;
            return Ok(n);
        }
        if self.stream.ended {
            return Ok(0);
        }
        if self.rest.is_none() {
            let taken = self
                .stream
                .rest
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take();
            match taken {
                Some(rest) => self.rest = Some(rest),
                None => return Err(io::Error::other(READ_ONCE)),
            }
        }
        let n = self.rest.as_mut().map_or(Ok(0), |rest| rest.read(buf))?;
        self.stream.last.push(&buf[..n]);
        Ok(n)
    }
}

/// A [`Source`] opened for reading.
#[derive(Debug)]
pub enum Reader {
    /// A file.
    File(File),
    /// Bytes in memory.
    Memory(Cursor<Arc<[u8]>>),
    /// A stream that was read to its end.
    Pieces(Pieces),
    /// A stream read once, as it arrives.
    Once(OnceReader),
    /// A track of a Matroska file.
    Track(TrackReader),
}

/// A track of a Matroska file opened for reading: its bytes, and nothing else
/// of the file.
pub struct TrackReader(Box<dyn Read + Send>);

impl std::fmt::Debug for TrackReader {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("TrackReader")
    }
}

impl Read for Reader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            Self::File(file) => file.read(buf),
            Self::Memory(bytes) => bytes.read(buf),
            Self::Pieces(pieces) => pieces.read(buf),
            Self::Once(once) => once.read(buf),
            Self::Track(track) => track.0.read(buf),
        }
    }
}

/// A track of a Matroska file as the stream a command reads.
///
/// `oadec-mkv` reads the bytes of one track out of the file. Here is what a
/// command needs beside them: which file is one, which track is read where
/// the command line names none, what the file was found to be missing, and
/// where in the file a place of the track is.
mod track {
    use std::fmt::Write as _;
    use std::fs::File;
    use std::io::{self, Read, Seek as _};
    use std::path::Path;
    use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

    use anyhow::{Context as _, Result};
    use oadec_mkv::{self as mkv, Codec, Demux, Error, Fault, TrackKind};
    use oadec_truehd::MajorSync;
    use serde_json::{Value, json};

    use super::{STDIN, STDIN_NAME, Walk, Watcher, piped_stdin};
    use crate::integrity::Findings;
    use crate::output::LastBytes;

    type Bytes = Box<dyn Read + Send>;

    /// How much of the head of an input is looked at to tell a Matroska file.
    const TOLD_BY: usize = 8;
    /// The damaged places that are kept one by one; all are counted.
    const PLACES: usize = 256;
    /// The damaged places a run says on standard error.
    const SAID: usize = 8;
    /// How far apart in the file the places are that are kept of a track.
    const MARK: u64 = 4 << 20;
    /// The characters of a name of the file that a line shows.
    const SHOWN: usize = 120;

    /// Whether an input that begins with `head` is a Matroska file. The four
    /// bytes of the EBML header can also be the first of an access unit, which
    /// is one where a major sync comes right after them.
    pub(super) fn is_matroska(head: &[u8]) -> bool {
        head.strip_prefix(&mkv::SIGNATURE)
            .is_some_and(|after| MajorSync::pattern_at(after).is_none())
    }

    /// Whether `file` is a Matroska file, which is left at its beginning.
    /// Only a regular file is looked at.
    fn begins_as_matroska(mut file: &File) -> bool {
        if !file.metadata().is_ok_and(|of| of.is_file()) {
            return false;
        }
        let mut head = Vec::new();
        let read = file.take(TOLD_BY as u64).read_to_end(&mut head);
        file.rewind().is_ok() && read.is_ok() && is_matroska(&head)
    }

    /// Whether the file at `path` is a regular one, can be opened, and is a
    /// Matroska file.
    #[must_use]
    pub fn is_matroska_file(path: &Path) -> bool {
        // a named pipe is read once, and opening it here would be that
        std::fs::metadata(path).is_ok_and(|of| of.is_file())
            && File::open(path).is_ok_and(|file| begins_as_matroska(&file))
    }

    /// An input whose first bytes were read, given again before the others.
    struct Headed {
        head: Vec<u8>,
        at: usize,
        /// What reading the head ended on, to be said after it.
        failed: Option<io::Error>,
        rest: Bytes,
    }

    impl Headed {
        fn new(mut rest: Bytes) -> Self {
            let mut head = Vec::with_capacity(TOLD_BY);
            let failed = rest
                .by_ref()
                .take(TOLD_BY as u64)
                .read_to_end(&mut head)
                .err();
            Self {
                head,
                at: 0,
                failed,
                rest,
            }
        }
    }

    impl Read for Headed {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let head = &self.head[self.at..];
            if head.is_empty() {
                return match self.failed.take() {
                    Some(e) => Err(e),
                    None => self.rest.read(buf),
                };
            }
            let n = head.len().min(buf.len());
            buf[..n].copy_from_slice(&head[..n]);
            self.at += n;
            if n == buf.len() || self.failed.is_some() {
                return Ok(n);
            }
            match self.rest.read(&mut buf[n..]) {
                Ok(more) => Ok(n + more),
                Err(e) => {
                    self.failed = Some(e);
                    Ok(n)
                }
            }
        }
    }

    /// `reader`, an input called `name` that is read once, as a command reads
    /// it: as it is, or the track of a Matroska file numbered `wanted` or
    /// chosen without a number.
    ///
    /// # Errors
    /// When no track of a Matroska file can be read, and when a track is
    /// wanted of what is not one.
    pub fn arriving(
        reader: Bytes,
        name: &str,
        wanted: Option<u64>,
    ) -> Result<(Bytes, Option<MkvTrack>)> {
        let headed = Headed::new(reader);
        if !is_matroska(&headed.head) {
            none_wanted(name, wanted)?;
            return Ok((Box::new(headed), None));
        }
        let demux = Demux::probe(headed).with_context(|| format!("reading {name}"))?;
        let track = MkvTrack::chosen(name, demux.tracks(), wanted, 0)?;
        let reader = track.reader(demux)?;
        Ok((reader, Some(track)))
    }

    /// The open file `file`, called `name`, as a command that opens it once
    /// reads it: as [`arriving`], but that a track may be listed anywhere in a
    /// regular file.
    ///
    /// # Errors
    /// Those of [`arriving`].
    pub fn opened(
        file: File,
        name: &str,
        wanted: Option<u64>,
    ) -> Result<(Bytes, Option<MkvTrack>)> {
        if !file.metadata().is_ok_and(|of| of.is_file()) {
            return arriving(Box::new(file), name, wanted);
        }
        if !begins_as_matroska(&file) {
            none_wanted(name, wanted)?;
            return Ok((Box::new(file), None));
        }
        let size = file.metadata().map_or(0, |of| of.len());
        let demux = Demux::probe_seekable(file).with_context(|| format!("reading {name}"))?;
        let track = MkvTrack::chosen(name, demux.tracks(), wanted, size)?;
        let reader = track.reader(demux)?;
        Ok((reader, Some(track)))
    }

    /// Refuses a track of what has none.
    fn none_wanted(name: &str, wanted: Option<u64>) -> Result<()> {
        match wanted {
            Some(_) => Err(crate::calls::refusal(format!(
                "--track names a track of a Matroska file, and {name} is not one"
            ))),
            None => Ok(()),
        }
    }

    /// The track of a Matroska file that is read, and what has been found of
    /// it and of the file. A clone is the same track.
    #[derive(Clone)]
    pub struct MkvTrack(Arc<State>);

    struct State {
        track: mkv::Track,
        /// The size of the file; 0 where it is not known.
        size: u64,
        seen: Mutex<Seen>,
    }

    /// What the reader that got the furthest has seen. A command reads its
    /// stream more than once, and what the file is missing is missing once.
    #[derive(Default)]
    struct Seen {
        /// How far that is, in the track.
        at: u64,
        /// The same place in the file.
        offset: u64,
        /// Places in the track and where they are in the file, in order.
        marks: Vec<(u64, u64)>,
        /// The damage read past.
        damages: u64,
        places: Vec<(u64, Fault)>,
        /// Why the track ends before the file ends it.
        stopped: Option<Error>,
        ended: bool,
        summary: mkv::Summary,
        last: LastBytes,
    }

    impl std::fmt::Debug for MkvTrack {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(f, "MkvTrack({})", self.0.track.number)
        }
    }

    impl MkvTrack {
        /// The track to read of the file at `path`; `None` where that is no
        /// Matroska file, or cannot be opened.
        pub(super) fn of_file(path: &Path, wanted: Option<u64>) -> Result<Option<Self>> {
            let name = path.display().to_string();
            if !is_matroska_file(path) {
                // a file that is not there is said to be that by its reader
                if path.exists() {
                    none_wanted(&name, wanted)?;
                }
                return Ok(None);
            }
            let file = File::open(path).with_context(|| format!("opening {name}"))?;
            opened(file, &name, wanted).map(|(_, track)| track)
        }

        /// The track of `tracks` numbered `wanted`; without a number the only
        /// one that can be read, or the only default one among those.
        fn chosen(
            name: &str,
            tracks: &[mkv::Track],
            wanted: Option<u64>,
            size: u64,
        ) -> Result<Self> {
            let readable = || tracks.iter().filter(|track| track.unsupported.is_none());
            let one = |mut of: Box<dyn Iterator<Item = &mkv::Track> + '_>| {
                of.next().filter(|_| of.next().is_none()).cloned()
            };
            let track = if let Some(number) = wanted {
                let Some(track) = tracks.iter().find(|track| track.number == number) else {
                    return Err(crate::calls::refusal(format!(
                        "{name} has no track {number}; --track takes the TrackNumber, which is \
                         not the id of mkvextract. {}",
                        list(tracks)
                    )));
                };
                if let Some(why) = track.unsupported {
                    return Err(crate::calls::refusal(format!(
                        "track {number} of {name} cannot be read: {why}. {}",
                        list(tracks)
                    )));
                }
                track.clone()
            } else if readable().next().is_none() {
                return Err(crate::calls::no_stream(format!(
                    "{name} has no track that can be read. {}",
                    list(tracks)
                )));
            } else {
                one(Box::new(readable()))
                    .or_else(|| one(Box::new(readable().filter(|track| track.default))))
                    .ok_or_else(|| {
                        crate::calls::refusal(format!(
                            "{name} has more than one track that can be read: name one with \
                             --track. {}",
                            list(tracks)
                        ))
                    })?
            };
            Ok(Self(Arc::new(State {
                track,
                size,
                seen: Mutex::default(),
            })))
        }

        /// What a report calls the track of the file `name`.
        #[must_use]
        pub fn of(&self, name: &str) -> String {
            format!("{name} (track {})", self.0.track.number)
        }

        /// The track in the file at `path`, opened anew: it has to be the one
        /// that was chosen, by its number and its UID.
        pub(super) fn open(&self, path: &Path) -> io::Result<Bytes> {
            let demux = Demux::probe_seekable(File::open(path)?)?;
            Ok(self.reader(demux)?)
        }

        fn reader<R: Read + Send + 'static>(&self, demux: Demux<R>) -> Result<Bytes, Error> {
            Ok(Box::new(TrackBytes {
                reader: demux.select(self.0.track.key())?,
                track: self.clone(),
                at: 0,
                damages: 0,
                first: None,
            }))
        }

        fn seen(&self) -> MutexGuard<'_, Seen> {
            self.0.seen.lock().unwrap_or_else(PoisonError::into_inner)
        }

        /// Whether the track was read to an end that is not its own: the file
        /// is cut, or cannot be read past a place, or the last frame lacks its
        /// end.
        #[must_use]
        pub fn is_cut(&self) -> bool {
            let seen = self.seen();
            seen.stopped.is_some() || (seen.ended && seen.last.end_inside_a_unit())
        }

        /// Whether the file was found to be cut or damaged.
        #[must_use]
        pub fn is_faulty(&self) -> bool {
            let seen = self.seen();
            seen.damages > 0 || seen.stopped.is_some()
        }

        /// Adds what the file was found to be missing to what a decode of the
        /// track found.
        pub fn note(&self, findings: &mut Findings) {
            let seen = self.seen();
            findings.note(seen.damages, "damaged places in the Matroska file");
            match &seen.stopped {
                Some(Error::Cut { .. }) => {
                    findings.note(1, "cut in the Matroska file, where the track ends");
                }
                Some(_) => findings.note(
                    1,
                    "damaged place in the Matroska file that is not read past, where the track \
                     ends",
                ),
                None => {}
            }
        }

        /// The line that says which track is read.
        #[must_use]
        pub fn line(&self) -> String {
            format!("Matroska {}", line(&self.0.track))
        }

        /// What a run says of the file once the track is read: where it is
        /// damaged, and what may be missing without a sign of damage.
        #[must_use]
        pub fn said(&self) -> Vec<String> {
            let seen = self.seen();
            let mut said: Vec<String> = seen
                .places
                .iter()
                .take(SAID)
                .map(|(offset, fault)| {
                    format!("the Matroska file is damaged at byte {offset}: {fault}")
                })
                .collect();
            let more = seen.damages.saturating_sub(said.len() as u64);
            if more > 0 {
                said.push(format!("and at {more} more places"));
            }
            said.extend(seen.stopped.as_ref().map(ToString::to_string));
            let of = &seen.summary;
            if of.unknown_elements > 0 {
                said.push(format!(
                    "warning: {} elements the Matroska format does not have there were passed \
                     over; one can be a damaged block",
                    of.unknown_elements
                ));
            }
            if of.stray_blocks > 0 {
                said.push(format!(
                    "warning: {} blocks of a track the Matroska file does not list were passed \
                     over; one can be a damaged block of this track",
                    of.stray_blocks
                ));
            }
            if let Some(offset) = of.data_after_segment {
                said.push(format!(
                    "warning: the Matroska file goes on after its end, at byte {offset}, and what \
                     is there was not read: it can be another file joined to this one"
                ));
            }
            said
        }

        /// The `track` of a report.
        #[must_use]
        pub fn to_json(&self) -> Value {
            let seen = self.seen();
            let mut of = entry(&self.0.track);
            let mut damaged: Vec<Value> = seen
                .places
                .iter()
                .map(|(offset, fault)| json!({"offset": offset, "fault": fault.to_string()}))
                .collect();
            let mut damages = seen.damages;
            let mut cut_at = None;
            let end = match &seen.stopped {
                Some(Error::Cut { offset }) => {
                    cut_at = Some(offset);
                    "cut"
                }
                Some(error) => {
                    damages += 1;
                    if let Error::Damaged { offset, fault, .. } = error {
                        damaged.push(json!({"offset": offset, "fault": fault.to_string()}));
                    }
                    "damaged"
                }
                None if seen.ended => "clean",
                None => "not_reached",
            };
            of["container"] = json!({
                "end": end,
                "cut_at": cut_at,
                "damages": damages,
                "damaged_at": damaged,
                "unknown_elements": seen.summary.unknown_elements,
                "stray_blocks": seen.summary.stray_blocks,
                "data_after_segment": seen.summary.data_after_segment,
            });
            of
        }

        /// `watcher`, told of a walk over the track how far it is in the file.
        #[must_use]
        pub fn watched(&self, watcher: Arc<dyn Watcher>) -> Arc<dyn Watcher> {
            Arc::new(InFile {
                watcher,
                track: self.clone(),
            })
        }

        /// Where in the file the byte `at` of the track is, to within
        /// [`MARK`], and the byte of the track to ask of next.
        fn place(&self, at: u64) -> (u64, u64) {
            let seen = self.seen();
            let after = seen.marks.partition_point(|(track, _)| *track <= at);
            let place = after.checked_sub(1).map_or(0, |k| seen.marks[k].1);
            let next = seen.marks.get(after).map_or(at + 1, |(track, _)| *track);
            (place, next)
        }
    }

    /// The bytes of a track. Damage the file can be read past is counted and
    /// passed over, and a cut ends the track: what was read is sound, and what
    /// is wrong is the [`MkvTrack`]'s to say. Before the first byte both are
    /// errors, since nothing was read.
    struct TrackBytes<R> {
        reader: mkv::TrackReader<R>,
        track: MkvTrack,
        at: u64,
        damages: u64,
        /// The first damage, as long as no byte was given.
        first: Option<Error>,
    }

    impl<R> TrackBytes<R> {
        /// Tells the track what came of a read: `bytes`, and an error.
        fn tell(&mut self, bytes: &[u8], met: Option<&Error>, ended: bool) {
            let mut seen = self.track.seen();
            let begin = self.at;
            self.at += bytes.len() as u64;
            if self.at > seen.at {
                // another reader may have given the first of them
                let known = (seen.at - begin) as usize;
                seen.last.push(&bytes[known..]);
                seen.at = self.at;
            }
            if let Some(Error::Damaged {
                offset,
                fault,
                resumes: true,
            }) = met
            {
                self.damages += 1;
                if self.damages > seen.damages {
                    seen.damages = self.damages;
                    if seen.places.len() < PLACES {
                        seen.places.push((*offset, *fault));
                    }
                }
            } else if met.is_some() {
                seen.stopped = met.cloned();
            }
            let offset = self.reader.input_offset();
            if offset >= seen.offset {
                seen.offset = offset;
                seen.summary = self.reader.summary().clone();
                if seen
                    .marks
                    .last()
                    .is_none_or(|(_, last)| offset - last >= MARK)
                {
                    let at = seen.at;
                    seen.marks.push((at, offset));
                }
            }
            seen.ended |= ended;
        }
    }

    impl<R: Read> Read for TrackBytes<R> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            // a short read is the end of the track, or an error behind it
            let mut n = 0;
            while n < buf.len() {
                match self.reader.read(&mut buf[n..]) {
                    Ok(0) => {
                        self.tell(&[], None, true);
                        if self.at == 0
                            && let Some(first) = &self.first
                        {
                            return Err(first.clone().into());
                        }
                        break;
                    }
                    Ok(more) => {
                        self.tell(&buf[n..n + more], None, false);
                        n += more;
                    }
                    Err(e) => match Error::of(&e) {
                        Some(met @ Error::Damaged { resumes: true, .. }) => {
                            if self.at == 0 {
                                self.first.get_or_insert_with(|| met.clone());
                            }
                            self.tell(&[], Some(met), false);
                        }
                        Some(met @ (Error::Cut { .. } | Error::Damaged { .. })) if self.at > 0 => {
                            self.tell(&[], Some(met), true);
                            break;
                        }
                        // the next read is given it again
                        _ if n > 0 => break,
                        _ => return Err(e),
                    },
                }
            }
            Ok(n)
        }
    }

    /// The watcher of a track, told of the file.
    #[derive(Debug)]
    struct InFile {
        watcher: Arc<dyn Watcher>,
        track: MkvTrack,
    }

    impl Watcher for InFile {
        fn begin(&self, what: &'static str, _total: u64) -> Box<dyn Walk> {
            Box::new(WalkInFile {
                walk: self.watcher.begin(what, self.track.0.size),
                track: self.track.clone(),
                next: 0,
            })
        }

        fn wants_diagnostics(&self) -> bool {
            self.watcher.wants_diagnostics()
        }

        fn diagnostic(
            &self,
            kind: &str,
            severity: oadec_diag::Severity,
            message: &str,
            member: Option<u8>,
        ) {
            self.watcher.diagnostic(kind, severity, message, member);
        }

        fn unlisted(&self, kind: &str, count: u64, member: Option<u8>) {
            self.watcher.unlisted(kind, count, member);
        }

        fn member_failed(&self, member: u8, error: &(dyn std::error::Error + 'static)) {
            self.watcher.member_failed(member, error);
        }
    }

    struct WalkInFile {
        walk: Box<dyn Walk>,
        track: MkvTrack,
        /// The byte of the track up to which nothing new is to be told.
        next: u64,
    }

    impl Walk for WalkInFile {
        fn at(&mut self, done: u64) {
            if done >= self.next {
                let (place, next) = self.track.place(done);
                self.next = next;
                self.walk.at(place);
            }
        }

        fn finish(&mut self, _done: u64) {
            let read = self.track.seen().offset;
            self.walk.finish(read);
        }
    }

    /// `text` of the file for a line on a terminal: no character of it moves
    /// the cursor, turns the line round or is left unseen.
    fn shown(text: &str) -> String {
        let mut shown = String::new();
        for (k, c) in text.chars().enumerate() {
            if k == SHOWN {
                shown.push_str("...");
                break;
            }
            let _ = write!(shown, "{}", c.escape_debug());
        }
        shown
    }

    /// `text` of the file for a report. JSON escapes the control characters
    /// below U+0020; the others, which a terminal may take for one, are
    /// replaced.
    fn reported(text: &str) -> String {
        text.replace(|c: char| c.is_control() && c >= '\x7f', "\u{fffd}")
    }

    const fn codec(codec: Codec) -> &'static str {
        match codec {
            Codec::TrueHd => "TrueHD",
            Codec::Ac3 => "AC-3",
            Codec::Eac3 => "E-AC-3",
            _ => "unknown",
        }
    }

    const fn kind(kind: TrackKind) -> &'static str {
        match kind {
            TrackKind::Video => "video",
            TrackKind::Audio => "audio",
            TrackKind::Subtitle => "subtitle",
            _ => "other",
        }
    }

    /// A track in a line: its number, what it is, and what the file calls it.
    fn line(track: &mkv::Track) -> String {
        let id = shown(&track.codec_id);
        let what = match track.codec {
            Some(of) => format!("{} ({id})", codec(of)),
            None => format!("{} ({id})", kind(track.kind)),
        };
        let mut line = format!(
            "track {}: {what}, language {}",
            track.number,
            shown(&track.language)
        );
        if let Some(name) = &track.name {
            let _ = write!(line, ", name \"{}\"", shown(name));
        }
        if track.default {
            line.push_str(", default");
        }
        if !track.enabled {
            line.push_str(", not enabled");
        }
        line
    }

    /// The audio tracks, a line each, with what to write to read one.
    fn list(tracks: &[mkv::Track]) -> String {
        let audio: Vec<String> = tracks
            .iter()
            .filter(|track| track.kind == TrackKind::Audio)
            .map(|track| match track.unsupported {
                Some(why) => format!("\n  cannot be read   {}: {why}", line(track)),
                None => format!("\n  --track {:<8} {}", track.number, line(track)),
            })
            .collect();
        if audio.is_empty() {
            return "It has no audio track.".to_owned();
        }
        format!("Its audio tracks:{}", audio.concat())
    }

    /// A track in a report.
    fn entry(track: &mkv::Track) -> Value {
        json!({
            "number": track.number,
            "uid": track.uid,
            "type": kind(track.kind),
            "codec": track.codec.map(codec),
            "codec_id": reported(&track.codec_id),
            "language": reported(&track.language),
            "name": track.name.as_deref().map(reported),
            "default": track.default,
            "enabled": track.enabled,
        })
    }

    /// The tracks a Matroska file lists (`oadec info --tracks`).
    #[derive(Debug)]
    pub struct Tracks {
        name: String,
        tracks: Vec<mkv::Track>,
    }

    impl Tracks {
        /// The tracks of the file a command line names, `-` for standard
        /// input. Of a pipe no more is read than its head.
        ///
        /// # Errors
        /// When the file cannot be read, is no Matroska file, or is one whose
        /// tracks cannot be listed.
        pub fn named(path: &Path) -> Result<Self> {
            let (name, input) = if path.as_os_str() == STDIN {
                let input: Bytes = Box::new(piped_stdin()?);
                (STDIN_NAME.to_owned(), input)
            } else {
                let name = path.display().to_string();
                let file = File::open(path).with_context(|| format!("opening {name}"))?;
                if begins_as_matroska(&file) {
                    let demux =
                        Demux::probe_seekable(file).with_context(|| format!("reading {name}"))?;
                    let tracks = demux.tracks().to_vec();
                    return Ok(Self { name, tracks });
                }
                (name, Box::new(file) as Bytes)
            };
            let headed = Headed::new(input);
            if !is_matroska(&headed.head) {
                return Err(crate::calls::refusal(format!(
                    "--tracks lists the tracks of a Matroska file, and {name} is not one"
                )));
            }
            let demux = Demux::probe(headed).with_context(|| format!("reading {name}"))?;
            let tracks = demux.tracks().to_vec();
            Ok(Self { name, tracks })
        }

        /// Prints the list as text, or as JSON.
        ///
        /// # Errors
        /// What writing to `out` gives.
        pub fn print(&self, json: bool, out: &mut dyn io::Write) -> io::Result<()> {
            if json {
                return writeln!(out, "{}", self.to_json());
            }
            writeln!(out, "{}: {} tracks", self.name, self.tracks.len())?;
            for track in &self.tracks {
                write!(out, "  {}", line(track))?;
                if let Some(uid) = track.uid {
                    write!(out, ", UID {uid}")?;
                }
                match track.unsupported {
                    Some(why) => writeln!(out, "; cannot be read: {why}")?,
                    None => writeln!(out, "; read with --track {}", track.number)?,
                }
            }
            Ok(())
        }

        /// The list as `--json` writes it.
        #[must_use]
        pub fn to_json(&self) -> Value {
            let tracks: Vec<Value> = self
                .tracks
                .iter()
                .map(|track| {
                    let mut of = entry(track);
                    of["readable"] = json!(track.unsupported.is_none());
                    of["why_not"] = json!(track.unsupported.map(|why| why.to_string()));
                    of
                })
                .collect();
            json!({"file": self.name, "tracks": tracks})
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all(source: &Source) -> Vec<u8> {
        let mut out = Vec::new();
        source
            .open()
            .expect("opened")
            .read_to_end(&mut out)
            .expect("read");
        out
    }

    #[test]
    fn bytes_in_memory_open_at_their_beginning_every_time() {
        let source = Source::memory("a stream", vec![1u8, 2, 3, 4]);
        assert_eq!(source.name(), "a stream");
        assert_eq!(source.size().expect("a size"), 4);
        assert_eq!(all(&source), [1, 2, 3, 4]);
        // a second reader, and a clone on another thread, start over
        assert_eq!(all(&source), [1, 2, 3, 4]);
        let clone = source.clone();
        let read = std::thread::spawn(move || all(&clone))
            .join()
            .expect("joined");
        assert_eq!(read, [1, 2, 3, 4]);
    }

    /// A reader that gives its bytes a few at a time, as a pipe does.
    struct Dribble<'a> {
        bytes: &'a [u8],
        at: usize,
        most: usize,
    }

    impl Read for Dribble<'_> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let n = self.most.min(buf.len()).min(self.bytes.len() - self.at);
            buf[..n].copy_from_slice(&self.bytes[self.at..self.at + n]);
            self.at += n;
            Ok(n)
        }
    }

    #[test]
    fn a_stream_read_to_its_end_is_cut_where_the_pieces_end_and_nowhere_else() {
        let bytes: Vec<u8> = (0..1000u32).map(|i| (i * 7 + i / 13) as u8).collect();
        for len in [1, 7, 64, 999, 1000, 1001, 4096] {
            for most in [1, 3, 64, 5000] {
                let from = Dribble {
                    bytes: &bytes,
                    at: 0,
                    most,
                };
                let held = pieces(from, len).expect("read");
                assert_eq!(held.len(), bytes.len().div_ceil(len), "pieces of {len}");
                assert!(held.iter().rev().skip(1).all(|p| p.len() == len));
                assert!(held.iter().all(|p| !p.is_empty()));
                assert_eq!(held.concat(), bytes, "pieces of {len}, {most} at a time");
            }
        }
        assert!(pieces(io::empty(), 16).expect("read").is_empty());
    }

    #[test]
    fn a_stream_in_pieces_reads_as_the_bytes_it_was() {
        let bytes: Vec<u8> = (0..1000u32).map(|i| (i * 11 + i / 7) as u8).collect();
        for len in [1, 7, 64, 999, 1000, 1001] {
            let source = Source {
                name: "piped".to_string(),
                from: From::Pieces(pieces(&bytes[..], len).expect("read").into()),
                watcher: None,
                redirected_input: crate::output::OutputGuard::default(),
                record: crate::integrity::Record::default(),
                track: None,
            };
            assert_eq!(source.size().expect("a size"), 1000);
            assert_eq!(all(&source), bytes, "pieces of {len}");
            // into buffers that end inside a piece, at its end and past it
            for buffer in [1, 3, 7, 64, 2000] {
                let mut reader = source.open().expect("opened");
                let (mut out, mut buf) = (Vec::new(), vec![0u8; buffer]);
                loop {
                    let n = reader.read(&mut buf).expect("read");
                    if n == 0 {
                        break;
                    }
                    // a short read is the end, and nothing else: readers that
                    // fill a buffer rely on it
                    assert!(n == buffer || out.len() + n == bytes.len());
                    out.extend_from_slice(&buf[..n]);
                }
                assert_eq!(out, bytes, "pieces of {len}, a buffer of {buffer}");
            }
        }
    }

    #[test]
    fn what_a_reader_gives_until_it_ends_is_a_source_like_any_other() {
        let bytes: Vec<u8> = (0..70_000u32).map(|i| (i ^ (i >> 5)) as u8).collect();
        let source = Source::read_whole(
            STDIN_NAME,
            Dribble {
                bytes: &bytes,
                at: 0,
                most: 4096,
            },
        )
        .expect("read");
        assert_eq!(source.name(), "<stdin>");
        assert_eq!(source.size().expect("a size"), 70_000);
        assert_eq!(all(&source), bytes);
        // a second reader, and a clone on another thread, start over
        assert_eq!(all(&source), bytes);
        let clone = source.clone();
        let read = std::thread::spawn(move || all(&clone))
            .join()
            .expect("joined");
        assert_eq!(read, bytes);
        // and nothing at all is a source of no bytes
        let empty = Source::read_whole("nothing", io::empty()).expect("read");
        assert_eq!(empty.size().expect("a size"), 0);
        assert!(all(&empty).is_empty());
    }

    #[test]
    fn a_path_names_a_file_and_a_dash_does_not() {
        let named = Source::named(Path::new("some/stream.thd"), None).expect("a file");
        assert_eq!(
            named.name(),
            Path::new("some/stream.thd").display().to_string()
        );
        // a file is not looked at until it is read
        assert!(named.open().is_err());
        assert!(matches!(named.from, From::File(_)));
        // the dash by itself, and nothing that merely has one
        for path in ["-x", "./-", "--", "-.thd"] {
            let named = Source::named(Path::new(path), None).expect("a file");
            assert!(matches!(named.from, From::File(_)), "{path}");
        }
    }

    #[test]
    fn a_file_is_named_as_it_was_given_and_opened_when_it_is_read() {
        let dir = std::env::temp_dir().join(format!("oadec-source-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("a directory");
        let path = dir.join("stream.bin");
        let source = Source::file(&path);
        assert_eq!(source.name(), path.display().to_string());
        // not there yet: making the source did not look
        assert!(source.open().is_err());
        assert!(source.size().is_err());
        std::fs::write(&path, [9u8, 8, 7]).expect("written");
        assert_eq!(source.size().expect("a size"), 3);
        assert_eq!(all(&source), [9, 8, 7]);
        assert_eq!(all(&source), [9, 8, 7]);
        std::fs::remove_dir_all(&dir).ok();
    }

    /// Round 10: a stream read once gives its head to every reader, and the
    /// rest to the first that reads past the head; a reader after it that
    /// reads past the head is told so.
    #[test]
    fn a_stream_read_once_is_read_past_its_head_once() {
        let bytes: Vec<u8> = (0..(HEAD as u32 + 5000))
            .map(|i| (i ^ (i >> 7)) as u8)
            .collect();
        let source = Source::once(
            "piped",
            Dribble {
                bytes: Box::leak(bytes.clone().into_boxed_slice()),
                at: 0,
                most: 777,
            },
        )
        .expect("read");
        assert!(source.is_once());
        assert!(!Source::memory("m", vec![1u8]).is_once());
        assert_eq!(source.name(), "piped");
        assert!(source.size().is_err(), "not known until it has ended");
        // the head, as often as it is asked for, and on a clone as well
        for s in [&source, &source.clone()] {
            let mut head = vec![0u8; HEAD];
            let n = s.open().unwrap().read(&mut head).unwrap();
            assert_eq!(&head[..n], &bytes[..n]);
            assert_eq!(n, HEAD);
        }
        assert_eq!(
            all(&source),
            bytes,
            "the first to read past the head has it all"
        );
        let mut again = source.open().unwrap();
        let mut buf = vec![0u8; HEAD];
        assert_eq!(again.read(&mut buf).unwrap(), HEAD);
        let e = again.read(&mut buf).unwrap_err();
        assert_eq!(e.to_string(), READ_ONCE);
    }

    /// A stream shorter than the head is all head, and can be read whole
    /// as often as it is asked for, each reader ending where it ends; an
    /// empty one is a source of no bytes to every reader, the first and the
    /// ones after it (round 11, review İ7b İ1).
    #[test]
    fn a_stream_read_once_that_is_all_head_reads_whole_every_time() {
        let bytes: Vec<u8> = (0..1000u32).map(|i| i as u8).collect();
        let source = Source::once(STDIN_NAME, std::io::Cursor::new(bytes.clone())).expect("read");
        // the first reader takes what is left after the head, which is nothing
        assert_eq!(all(&source), bytes);
        let mut second = source.open().unwrap();
        let mut buf = vec![0u8; 2000];
        assert_eq!(second.read(&mut buf).unwrap(), 1000);
        assert_eq!(
            second.read(&mut buf).unwrap(),
            0,
            "nothing is past the head"
        );
        let empty = Source::once("nothing", io::empty()).expect("read");
        assert!(all(&empty).is_empty());
        assert!(all(&empty).is_empty(), "and again");
    }

    /// The bytes of an EBML header can begin an access unit, and a major sync
    /// behind them says that they do.
    #[test]
    fn a_matroska_file_is_told_from_an_access_unit_that_begins_like_one() {
        use track::is_matroska;
        let mkv = [0x1a, 0x45, 0xdf, 0xa3];
        for (after, told) in [
            (&[0x9f, 0x42, 0x86, 0x81][..], true),
            (&[0x01, 0, 0, 0], true),
            (&[], true),
            (&[0xf8, 0x72, 0x6f, 0xba], false),
            (&[0xf8, 0x72, 0x6f, 0xbb], false),
        ] {
            assert_eq!(is_matroska(&[&mkv[..], after].concat()), told, "{after:x?}");
        }
        for other in [&mkv[..3], &[0x1a, 0x45, 0xdf, 0xa2, 0x9f], &[], &[0; 8]] {
            assert!(!is_matroska(other));
        }
    }
}
