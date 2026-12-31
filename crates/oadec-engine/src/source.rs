//! Where a command reads its stream from.

use std::fs::File;
use std::io::{self, Cursor, IsTerminal, Read};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use anyhow::Context as _;

mod container;
mod stamps;
mod track;

pub use container::{Container, is_matroska, is_matroska_file};
pub use stamps::{Step, Timestamps, Unmeasured};
pub use track::{ContainerTrack, MkvTrack, Tracks, arriving, opened};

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
/// The stream can be a track of a Matroska or an MP4 file ([`Source::track`]). What is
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
    /// The track of a file the stream is, where it is one.
    track: Option<ContainerTrack>,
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
    /// The track of the file at the path; which, [`Source::track`]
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
    /// input where the path is `-`. Of a Matroska or an MP4 file it is the
    /// track numbered `track`, or the one that is chosen without a number
    /// (docs/matroska.md, docs/mp4.md). A named pipe can be read once, so it is taken into
    /// memory as standard input is.
    ///
    /// # Errors
    /// What [`Source::stdin`] gives, what opening the file gives, and of a
    /// file with tracks what stands in the way of reading a track of it. A file
    /// that is not one is not looked at past its first bytes, and one that is
    /// not there is the complaint of whoever reads it first.
    pub fn named(path: &Path, track: Option<u64>) -> anyhow::Result<Self> {
        if path.as_os_str() == STDIN {
            return Self::stdin(track);
        }
        let source = Self::file(path);
        let open = match File::open(path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(source),
            open => open.with_context(|| format!("opening {}", source.name))?,
        };
        if !open.metadata().is_ok_and(|of| of.is_file()) {
            let (reader, track) = arriving(open, &source.name, track)?;
            let read = Self::read_whole(&source.name, reader)
                .map_err(|e| crate::pipeline::read_error(&source.name, e))?;
            return Ok(read.of_track(track));
        }
        let track = ContainerTrack::of_file(open, &source.name, track)?;
        Ok(match &track {
            Some(_) => Self {
                from: From::Track(path.to_path_buf()),
                ..source
            }
            .of_track(track),
            None => source,
        })
    }

    /// The source as what `track` gives, where there is one.
    fn of_track(mut self, track: Option<ContainerTrack>) -> Self {
        if let Some(track) = &track {
            self.name = track.of(&self.name);
        }
        self.track = track;
        self
    }

    /// Standard input, read to its end; of a file with tracks, the one that
    /// [`Source::named`] would read, and nothing else of it.
    ///
    /// A command reads its stream more than once and a pipe can be read
    /// once, so the stream is taken into memory whole before the command
    /// starts, and stays there for as long as the command runs.
    ///
    /// # Errors
    /// When standard input is a terminal, which has no stream to give, when
    /// reading it fails, and when no track of a file that has them can be read.
    pub fn stdin(track: Option<u64>) -> anyhow::Result<Self> {
        let redirected_input = crate::output::OutputGuard::for_stdin()?;
        let (reader, track) = arriving(piped_stdin()?, STDIN_NAME, track)?;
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
    /// when no track of a file that has them can be read.
    pub fn stdin_once(track: Option<u64>) -> anyhow::Result<Self> {
        let redirected_input = crate::output::OutputGuard::for_stdin()?;
        let (reader, track) = arriving(piped_stdin()?, STDIN_NAME, track)?;
        let mut source = Self::once(STDIN_NAME, reader).map_err(of_stdin)?;
        source.redirected_input = redirected_input;
        Ok(source.of_track(track))
    }

    /// The track of a file the stream is; `None` where the source is
    /// the stream itself.
    #[must_use]
    pub const fn track(&self) -> Option<&ContainerTrack> {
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
    /// how far the walk has got in the file.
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
#[non_exhaustive]
pub enum Reader {
    /// A file.
    File(File),
    /// Bytes in memory.
    Memory(Cursor<Arc<[u8]>>),
    /// A stream that was read to its end.
    Pieces(Pieces),
    /// A stream read once, as it arrives.
    Once(OnceReader),
    /// A track of a file.
    Track(TrackReader),
}

/// A track of a file opened for reading: its bytes, and nothing else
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
