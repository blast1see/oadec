//! A track of a file as the stream a command reads.
//!
//! `oadec-mkv` and `oadec-mp4` read the bytes of one track out of a Matroska
//! or an MP4 file ([`container`](super::container)). Here is what a command
//! needs beside them: which track is read where the command line names none,
//! what the file was found to be missing, where in the file a place of the
//! track is, and what its timestamps say of the sound
//! ([`stamps`](super::stamps)).

use std::fmt::Write as _;
use std::fs::File;
use std::io::{self, Read};
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use anyhow::{Context as _, Result};
use oadec_mkv as mkv;
use oadec_mp4 as mp4;
use serde_json::{Value, json};

use super::container::{
    Begun, Blocks, Container, Demux, Edited, Edits, Error, Fault, Summary, TOLD_BY, TrackSource,
    Trouble,
};
use super::stamps::{Stamps, Timestamps};
use super::{STDIN, STDIN_NAME, Walk, Watcher, piped_stdin};
use crate::integrity::Findings;
use crate::output::LastBytes;

type Bytes = Box<dyn Read + Send>;

/// The damaged places that are kept one by one; all are counted.
const PLACES: usize = 256;
/// The damaged places a run says on standard error.
const SAID: usize = 8;
/// How far apart in the file the places are that are kept of a track.
const MARK: u64 = 4 << 20;
/// The characters of a name of the file that a line shows.
const SHOWN: usize = 120;

/// An input whose first bytes were read, given again before the others.
struct Headed<R> {
    head: Vec<u8>,
    at: usize,
    /// What reading the head ended on, to be said after it.
    failed: Option<io::Error>,
    rest: R,
}

impl<R: Read> Headed<R> {
    fn new(mut rest: R) -> Self {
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

impl<R: Read> Read for Headed<R> {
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
/// it: as it is, or the track of a Matroska or an MP4 file numbered `wanted`
/// or chosen without a number.
///
/// # Errors
/// When no track of such a file can be read, and when a track is wanted of
/// what is not one.
pub fn arriving(
    reader: impl Read + Send + 'static,
    name: &str,
    wanted: Option<u64>,
) -> Result<(Bytes, Option<ContainerTrack>)> {
    let mut headed = Headed::new(reader);
    let Some(of) = Container::of(&headed.head) else {
        if wanted.is_some()
            && let Some(e) = headed.failed.take()
        {
            return Err(crate::pipeline::read_error(name, e));
        }
        none_wanted(name, wanted)?;
        return Ok((Box::new(headed), None));
    };
    let demux = Demux::probe(of, headed).with_context(|| format!("reading {name}"))?;
    let track = ContainerTrack::chosen(of, name, demux.tracks(), wanted, 0)?;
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
) -> Result<(Bytes, Option<ContainerTrack>)> {
    if !file.metadata().is_ok_and(|of| of.is_file()) {
        return arriving(file, name, wanted);
    }
    let Some(of) = Container::begins(&file).with_context(|| format!("reading {name}"))? else {
        none_wanted(name, wanted)?;
        return Ok((Box::new(file), None));
    };
    let (demux, track) = ContainerTrack::in_file(of, file, name, wanted)?;
    let reader = track.reader(demux)?;
    Ok((reader, Some(track)))
}

/// Refuses a track of what has none.
fn none_wanted(name: &str, wanted: Option<u64>) -> Result<()> {
    match wanted {
        Some(_) => Err(crate::calls::refusal(format!(
            "--track names a track of a Matroska file or an MP4 file, and {name} is not one"
        ))),
        None => Ok(()),
    }
}

/// The track of a file that is read, and what has been found of it and of
/// the file. A clone is the same track.
#[derive(Clone)]
pub struct ContainerTrack(Arc<State>);

/// The name [`ContainerTrack`] had while only a Matroska file had one.
pub type MkvTrack = ContainerTrack;

struct State {
    source: TrackSource,
    edited: Edited,
    /// The size of the file; 0 where it is not known.
    size: u64,
    seen: Mutex<Seen>,
}

/// What the reader that got the furthest has seen. A command reads its
/// stream more than once, and what the file is missing is missing once.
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
    summary: Summary,
    last: LastBytes,
    stamps: Stamps,
}

impl std::fmt::Debug for ContainerTrack {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "ContainerTrack({})", self.0.source.number())
    }
}

impl ContainerTrack {
    /// The track to read of the regular file `file`, called `name`; `None`
    /// where that has no tracks.
    pub(super) fn of_file(file: File, name: &str, wanted: Option<u64>) -> Result<Option<Self>> {
        let Some(of) = Container::begins(&file).with_context(|| format!("reading {name}"))? else {
            none_wanted(name, wanted)?;
            return Ok(None);
        };
        Ok(Some(Self::in_file(of, file, name, wanted)?.1))
    }

    /// The track to read of the file `file`, which is of the kind `of`, and
    /// the file.
    fn in_file(
        of: Container,
        file: File,
        name: &str,
        wanted: Option<u64>,
    ) -> Result<(Demux<File>, Self)> {
        let size = file.metadata().map_or(0, |of| of.len());
        let demux = Demux::probe_seekable(of, file).with_context(|| format!("reading {name}"))?;
        let track = Self::chosen(of, name, demux.tracks(), wanted, size)?;
        Ok((demux, track))
    }

    /// The track of `tracks`, those of a file of the kind `of`, numbered
    /// `wanted`; without a number the only one that can be read, or the only
    /// default one among those.
    fn chosen(
        of: Container,
        name: &str,
        tracks: Vec<TrackSource>,
        wanted: Option<u64>,
        size: u64,
    ) -> Result<Self> {
        let tracks = &tracks[..];
        let readable = || tracks.iter().filter(|track| track.unsupported().is_none());
        let one = |mut of: Box<dyn Iterator<Item = &TrackSource> + '_>| {
            of.next().filter(|_| of.next().is_none()).cloned()
        };
        let source = if let Some(number) = wanted {
            let Some(track) = tracks.iter().find(|track| track.number() == number) else {
                let takes = match of {
                    Container::Mp4 => "track_ID",
                    Container::Matroska => "TrackNumber, which is not the id of mkvextract",
                };
                return Err(crate::calls::refusal(format!(
                    "{name} has no track {number}; --track takes the {takes}. {}",
                    list(tracks)
                )));
            };
            if let Some(why) = track.unsupported() {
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
                .or_else(|| one(Box::new(readable().filter(|track| track.is_default()))))
                .ok_or_else(|| {
                    crate::calls::refusal(format!(
                        "{name} has more than one track that can be read: name one with \
                         --track. {}",
                        list(tracks)
                    ))
                })?
        };
        let seen = Mutex::new(Seen {
            at: 0,
            offset: 0,
            marks: Vec::new(),
            damages: 0,
            places: Vec::new(),
            stopped: None,
            ended: false,
            summary: Summary::of(&source),
            last: LastBytes::default(),
            stamps: source.stamps(),
        });
        Ok(Self(Arc::new(State {
            edited: source.edited(),
            source,
            size,
            seen,
        })))
    }

    /// The kind of file the track is in.
    #[must_use]
    pub fn container(&self) -> Container {
        self.0.source.container()
    }

    /// What a report calls the track of the file `name`.
    #[must_use]
    pub fn of(&self, name: &str) -> String {
        format!("{name} (track {})", self.0.source.number())
    }

    /// The track in the file at `path`, opened anew: it has to be the one
    /// that was chosen, by its number and its UID or, in an MP4 file, its
    /// codec.
    pub(super) fn open(&self, path: &Path) -> io::Result<Bytes> {
        let demux = Demux::probe_seekable(self.container(), File::open(path)?)?;
        Ok(self.reader(demux)?)
    }

    fn reader<R: Read + Send + 'static>(&self, demux: Demux<R>) -> Result<Bytes, Error> {
        Ok(match (&self.0.source, demux) {
            (TrackSource::Matroska(track), Demux::Matroska(demux)) => {
                self.bytes(demux.select(track.key()).map_err(Error::Matroska)?)
            }
            (TrackSource::Mp4(track), Demux::Mp4(demux)) => self.bytes(Edits {
                reader: demux.select(track.key()).map_err(Error::Mp4)?,
                edited: self.0.edited.clone(),
            }),
            // a file is opened as what the track was found in
            (TrackSource::Matroska(_), _) => return Err(Error::Matroska(mkv::Error::NotMatroska)),
            (TrackSource::Mp4(_), _) => return Err(Error::Mp4(mp4::Error::NotMp4)),
        })
    }

    fn bytes(&self, reader: impl Blocks + 'static) -> Bytes {
        Box::new(TrackBytes {
            reader,
            track: self.clone(),
            begun: Begun::default(),
            at: 0,
            damages: 0,
            first: None,
        })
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
        seen.damages > 0 || seen.stopped.is_some() || seen.summary.tail().is_some()
    }

    /// Puts the track into `report`, a report of the stream, as `track`. One
    /// that says whether the stream is clean says it of the file as well.
    pub fn put_into(&self, report: &mut Value) {
        report["track"] = self.to_json();
        if self.is_faulty() && report.get("clean").is_some() {
            report["clean"] = json!(false);
        }
    }

    /// Adds what the file was found to be missing to what a decode of the
    /// track found.
    pub fn note(&self, findings: &mut Findings) {
        let seen = self.seen();
        let of = self.container();
        findings.note(seen.damages, &format!("damaged places in the {of} file"));
        match seen.stopped.as_ref().map(Error::trouble) {
            Some(Trouble::Cut(_)) => {
                findings.note(1, &format!("cut in the {of} file, where the track ends"));
            }
            Some(_) => findings.note(
                1,
                &format!(
                    "damaged place in the {of} file that is not read past, where the track ends"
                ),
            ),
            None => {}
        }
        // the track itself is whole
        match seen.summary.tail().as_ref().map(Error::trouble) {
            Some(Trouble::Cut(_)) => {
                findings.note(1, &format!("cut in the {of} file, behind the track"));
            }
            Some(_) => {
                findings.note(
                    1,
                    &format!("damaged place in the {of} file, behind the track"),
                );
            }
            None => {}
        }
    }

    /// The line that says which track is read.
    #[must_use]
    pub fn line(&self) -> String {
        format!("{} {}", self.container(), line(&self.0.source))
    }

    /// What the timestamps of the file say of the sound of the track, as far
    /// as it was read. It is no finding: nothing about the stream or the exit
    /// code depends on it.
    #[must_use]
    pub fn timestamps(&self) -> Timestamps {
        self.seen().stamps.found()
    }

    /// What a run says of the file once the track is read: where it is
    /// damaged, what may be missing without a sign of damage, and where the
    /// timestamps part from the sound.
    #[must_use]
    pub fn said(&self) -> Vec<String> {
        let seen = self.seen();
        let of = self.container();
        let mut said: Vec<String> = seen
            .places
            .iter()
            .take(SAID)
            .map(|(offset, fault)| format!("the {of} file is damaged at byte {offset}: {fault}"))
            .collect();
        let more = seen.damages.saturating_sub(said.len() as u64);
        if more > 0 {
            said.push(format!("and at {more} more places"));
        }
        said.extend(seen.stopped.as_ref().map(ToString::to_string));
        let tail = seen.summary.tail();
        said.extend(tail.map(|error| format!("{error}, behind the end of the track")));
        said.extend(seen.summary.warnings());
        // which is when the end of the sound is known
        let whole = seen.ended && seen.stopped.is_none();
        said.extend(seen.summary.edits_said(&self.0.edited, whole));
        said.extend(seen.stamps.found().said());
        said
    }

    /// The `track` of a report.
    #[must_use]
    pub fn to_json(&self) -> Value {
        let seen = self.seen();
        let mut of = entry(&self.0.source);
        let mut damaged: Vec<Value> = seen
            .places
            .iter()
            .map(|(offset, fault)| json!({"offset": offset, "fault": fault.to_string()}))
            .collect();
        let mut damages = seen.damages;
        let mut cut_at = None;
        let mut ends = |error: &Error| match error.trouble() {
            Trouble::Cut(offset) => {
                cut_at = Some(offset);
                "cut"
            }
            trouble => {
                damages += 1;
                if let Trouble::Damaged { offset, fault, .. } = trouble {
                    damaged.push(json!({"offset": offset, "fault": fault.to_string()}));
                }
                "damaged"
            }
        };
        let end = match &seen.stopped {
            Some(error) => ends(error),
            None if seen.ended => {
                // which is no end of the track
                seen.summary.tail().as_ref().map(ends);
                "clean"
            }
            None => "not_reached",
        };
        let mut container = json!({
            "end": end,
            "cut_at": cut_at,
            "damages": damages,
            "damaged_at": damaged,
        });
        seen.summary.put_into(&mut container, &self.0.edited);
        container["timestamps"] = seen.stamps.found().to_json();
        of["container"] = container;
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
/// is wrong is the [`ContainerTrack`]'s to say. Before the first byte both are
/// errors, since nothing was read.
struct TrackBytes<B> {
    reader: B,
    track: ContainerTrack,
    /// The blocks that began in the last read, until the track is told.
    begun: Begun,
    at: u64,
    damages: u64,
    /// The first damage, as long as no byte was given.
    first: Option<Error>,
}

impl<B: Blocks> TrackBytes<B> {
    /// Tells the track what came of a read: `bytes`, and an error.
    fn tell(&mut self, bytes: &[u8], met: Option<&Error>, ended: bool) {
        let mut seen = self.track.seen();
        let begin = self.at;
        self.at += bytes.len() as u64;
        // another reader may have given the first of them
        let mut at = seen.at;
        if !self.begun.marks.is_empty() {
            seen.stamps.count_in(self.begun.tick_ns);
        }
        for &mark in &self.begun.marks {
            if mark.track_offset < at {
                continue;
            }
            let next = mark.track_offset;
            seen.stamps
                .read(&bytes[(at - begin) as usize..(next - begin) as usize]);
            seen.stamps.mark(mark);
            at = next;
        }
        self.begun.marks.clear();
        if self.at > seen.at {
            seen.stamps.read(&bytes[(at - begin) as usize..]);
            let known = (seen.at - begin) as usize;
            seen.last.push(&bytes[known..]);
            seen.at = self.at;
        }
        if ended && self.at == seen.at {
            seen.stamps.finish();
        }
        if let Some(Trouble::Damaged {
            offset,
            fault,
            resumes: true,
        }) = met.map(Error::trouble)
        {
            self.damages += 1;
            if self.damages > seen.damages {
                seen.damages = self.damages;
                if seen.places.len() < PLACES {
                    seen.places.push((offset, fault));
                }
            }
        } else if met.is_some() {
            seen.stopped = met.cloned();
        }
        let offset = self.reader.input_offset();
        if offset >= seen.offset {
            seen.offset = offset;
            seen.summary.join(self.reader.summary());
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

impl<B: Blocks> Read for TrackBytes<B> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        // a short read is the end of the track, or an error behind it
        let mut n = 0;
        while n < buf.len() {
            let to = buf.len().min(n + B::AT_ONCE);
            let read = self.reader.read(&mut buf[n..to], &mut self.begun);
            match read {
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
                Err(e) => {
                    let met = Error::of(&e);
                    match met.as_ref().map(Error::trouble) {
                        Some(Trouble::Damaged { resumes: true, .. }) => {
                            self.tell(&[], met.as_ref(), false);
                            if self.at == 0 {
                                self.first = self.first.take().or(met);
                            }
                        }
                        Some(Trouble::Cut(_) | Trouble::Damaged { .. }) if self.at > 0 => {
                            self.tell(&[], met.as_ref(), true);
                            break;
                        }
                        // the next read is given it again
                        _ if n > 0 => break,
                        _ => return Err(e),
                    }
                }
            }
        }
        Ok(n)
    }
}

/// The watcher of a track, told of the file.
#[derive(Debug)]
struct InFile {
    watcher: Arc<dyn Watcher>,
    track: ContainerTrack,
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
    track: ContainerTrack,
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

/// A track in a line: its number, what it is, and what the file calls it.
fn line(track: &TrackSource) -> String {
    let of = track.listed();
    let mut line = format!(
        "track {}: {} ({}), language {}",
        of.number,
        of.codec.unwrap_or(of.kind),
        shown(of.codec_id),
        shown(of.language)
    );
    if let Some(name) = of.name {
        let _ = write!(line, ", name \"{}\"", shown(name));
    }
    if of.default == Some(true) {
        line.push_str(", default");
    }
    if !of.enabled {
        line.push_str(", not enabled");
    }
    line
}

/// The audio tracks, a line each, with what to write to read one.
fn list(tracks: &[TrackSource]) -> String {
    let audio: Vec<String> = tracks
        .iter()
        .filter(|track| track.is_audio())
        .map(|track| match track.unsupported() {
            Some(why) => format!("\n  cannot be read   {}: {why}", line(track)),
            None => format!("\n  --track {:<8} {}", track.number(), line(track)),
        })
        .collect();
    if audio.is_empty() {
        return "It has no audio track.".to_owned();
    }
    format!("Its audio tracks:{}", audio.concat())
}

/// A track in a report.
fn entry(track: &TrackSource) -> Value {
    let of = track.listed();
    json!({
        "number": of.number,
        "uid": of.uid,
        "type": of.kind,
        "codec": of.codec,
        "codec_id": reported(of.codec_id),
        "language": reported(of.language),
        "name": of.name.map(reported),
        "default": of.default,
        "enabled": of.enabled,
    })
}

/// The tracks a Matroska or an MP4 file lists (`oadec info --tracks`).
#[derive(Debug)]
pub struct Tracks {
    name: String,
    tracks: Vec<TrackSource>,
}

impl Tracks {
    /// The tracks of the file a command line names, `-` for standard
    /// input. Of a pipe no more is read than its head.
    ///
    /// # Errors
    /// When the file cannot be read, is neither a Matroska nor an MP4 file, or
    /// is one whose tracks cannot be listed.
    pub fn named(path: &Path) -> Result<Self> {
        let (name, input) = if path.as_os_str() == STDIN {
            let input: Bytes = Box::new(piped_stdin()?);
            (STDIN_NAME.to_owned(), input)
        } else {
            let name = path.display().to_string();
            let file = File::open(path).with_context(|| format!("opening {name}"))?;
            let regular = file.metadata().is_ok_and(|of| of.is_file());
            if regular
                && let Some(of) =
                    Container::begins(&file).with_context(|| format!("reading {name}"))?
            {
                let demux =
                    Demux::probe_seekable(of, file).with_context(|| format!("reading {name}"))?;
                let tracks = demux.tracks();
                return Ok(Self { name, tracks });
            }
            (name, Box::new(file) as Bytes)
        };
        let headed = Headed::new(input);
        let Some(of) = Container::of(&headed.head) else {
            return Err(crate::calls::refusal(format!(
                "--tracks lists the tracks of a Matroska file or an MP4 file, and {name} is not \
                 one"
            )));
        };
        let demux = Demux::probe(of, headed).with_context(|| format!("reading {name}"))?;
        let tracks = demux.tracks();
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
            if let Some(uid) = track.listed().uid {
                write!(out, ", UID {uid}")?;
            }
            match track.unsupported() {
                Some(why) => writeln!(out, "; cannot be read: {why}")?,
                None => writeln!(out, "; read with --track {}", track.number())?,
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
                let why_not = track.unsupported();
                of["readable"] = json!(why_not.is_none());
                of["why_not"] = json!(why_not);
                of
            })
            .collect();
        json!({"file": self.name, "tracks": tracks})
    }
}
