//! A track of a file as the stream a command reads.
//!
//! `oadec-mkv` reads the bytes of one track out of a Matroska file. Here is
//! what a command needs beside them: which file is one, which track is read
//! where the command line names none, what the file was found to be missing,
//! where in the file a place of the track is, and what its timestamps say of
//! the sound ([`stamps`](super::stamps)).

use std::fmt::Write as _;
use std::fs::File;
use std::io::{self, Read, Seek as _};
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use anyhow::{Context as _, Result};
use oadec_mkv::{self as mkv, Codec, Demux, Error, Fault, TrackKind};
use oadec_truehd::MajorSync;
use serde_json::{Value, json};

use super::stamps::{Mark, Stamps, Timestamps};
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
/// How much is asked of the file at a time, and so how many blocks can begin
/// before the timestamps of them are looked at.
const CHUNK: usize = 64 << 10;
/// The characters of a name of the file that a line shows.
const SHOWN: usize = 120;

/// Whether an input that begins with `head`, its first eight bytes, is a
/// Matroska file. The four bytes of the EBML header can also be the first of
/// an access unit, which is one where a major sync comes right after them.
#[must_use]
pub fn is_matroska(head: &[u8]) -> bool {
    head.strip_prefix(&mkv::SIGNATURE)
        .is_some_and(|after| MajorSync::pattern_at(after).is_none())
}

/// Whether the regular file `file` is a Matroska file. It is left at its
/// beginning.
fn begins_as_matroska(mut file: &File) -> io::Result<bool> {
    let mut head = Vec::new();
    file.take(TOLD_BY as u64).read_to_end(&mut head)?;
    file.rewind()?;
    Ok(is_matroska(&head))
}

/// Whether the file at `path` is a regular one, can be opened, and is a
/// Matroska file.
#[must_use]
pub fn is_matroska_file(path: &Path) -> bool {
    // a named pipe is read once, and opening it here would be that
    std::fs::metadata(path).is_ok_and(|of| of.is_file())
        && File::open(path).is_ok_and(|file| begins_as_matroska(&file).unwrap_or(false))
}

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
/// it: as it is, or the track of a Matroska file numbered `wanted` or
/// chosen without a number.
///
/// # Errors
/// When no track of a Matroska file can be read, and when a track is
/// wanted of what is not one.
pub fn arriving(
    reader: impl Read + Send + 'static,
    name: &str,
    wanted: Option<u64>,
) -> Result<(Bytes, Option<MkvTrack>)> {
    let mut headed = Headed::new(reader);
    if !is_matroska(&headed.head) {
        if wanted.is_some()
            && let Some(e) = headed.failed.take()
        {
            return Err(crate::pipeline::read_error(name, e));
        }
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
pub fn opened(file: File, name: &str, wanted: Option<u64>) -> Result<(Bytes, Option<MkvTrack>)> {
    if !file.metadata().is_ok_and(|of| of.is_file()) {
        return arriving(file, name, wanted);
    }
    if !begins_as_matroska(&file).with_context(|| format!("reading {name}"))? {
        none_wanted(name, wanted)?;
        return Ok((Box::new(file), None));
    }
    let (demux, track) = MkvTrack::in_file(file, name, wanted)?;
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

/// The track of a file that is read, and what has been found of it and of
/// the file. A clone is the same track.
#[derive(Clone)]
pub struct ContainerTrack(Arc<State>);

/// The name [`ContainerTrack`] had while only a Matroska file had one.
pub type MkvTrack = ContainerTrack;

/// What kind of file the track is in, and which one it is there.
enum TrackSource {
    Matroska(mkv::Track),
}

impl TrackSource {
    const fn number(&self) -> u64 {
        match self {
            Self::Matroska(track) => track.number,
        }
    }

    /// Its timestamps, before any of it is read.
    fn stamps(&self) -> Stamps {
        match self {
            Self::Matroska(track) => match track.codec {
                Some(Codec::TrueHd) => Stamps::of_truehd(),
                _ => Stamps::of_frames(track.default_duration_ns),
            },
        }
    }

    /// The track in a line.
    fn line(&self) -> String {
        match self {
            Self::Matroska(track) => format!("Matroska {}", line(track)),
        }
    }

    fn entry(&self) -> Value {
        match self {
            Self::Matroska(track) => entry(track),
        }
    }
}

struct State {
    source: TrackSource,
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
    summary: mkv::Summary,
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
    /// where that is no Matroska file.
    pub(super) fn of_file(file: File, name: &str, wanted: Option<u64>) -> Result<Option<Self>> {
        if !begins_as_matroska(&file).with_context(|| format!("reading {name}"))? {
            none_wanted(name, wanted)?;
            return Ok(None);
        }
        Ok(Some(Self::in_file(file, name, wanted)?.1))
    }

    /// The track to read of the Matroska file `file`, and the file.
    fn in_file(file: File, name: &str, wanted: Option<u64>) -> Result<(Demux<File>, Self)> {
        let size = file.metadata().map_or(0, |of| of.len());
        let demux = Demux::probe_seekable(file).with_context(|| format!("reading {name}"))?;
        let track = Self::chosen(name, demux.tracks(), wanted, size)?;
        Ok((demux, track))
    }

    /// The track of `tracks` numbered `wanted`; without a number the only
    /// one that can be read, or the only default one among those.
    fn chosen(name: &str, tracks: &[mkv::Track], wanted: Option<u64>, size: u64) -> Result<Self> {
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
        let source = TrackSource::Matroska(track);
        let seen = Mutex::new(Seen {
            at: 0,
            offset: 0,
            marks: Vec::new(),
            damages: 0,
            places: Vec::new(),
            stopped: None,
            ended: false,
            summary: mkv::Summary::default(),
            last: LastBytes::default(),
            stamps: source.stamps(),
        });
        Ok(Self(Arc::new(State { source, size, seen })))
    }

    /// What a report calls the track of the file `name`.
    #[must_use]
    pub fn of(&self, name: &str) -> String {
        format!("{name} (track {})", self.0.source.number())
    }

    /// The track in the file at `path`, opened anew: it has to be the one
    /// that was chosen, by its number and its UID.
    pub(super) fn open(&self, path: &Path) -> io::Result<Bytes> {
        let demux = Demux::probe_seekable(File::open(path)?)?;
        Ok(self.reader(demux)?)
    }

    fn reader<R: Read + Send + 'static>(&self, demux: Demux<R>) -> Result<Bytes, Error> {
        let TrackSource::Matroska(track) = &self.0.source;
        Ok(Box::new(TrackBytes {
            reader: demux.select(track.key())?,
            track: self.clone(),
            begun: Vec::new(),
            tick_ns: 0,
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
        self.0.source.line()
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
        said.extend(seen.stamps.found().said());
        said
    }

    /// The `track` of a report.
    #[must_use]
    pub fn to_json(&self) -> Value {
        let seen = self.seen();
        let mut of = self.0.source.entry();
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
            "timestamps": seen.stamps.found().to_json(),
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
/// is wrong is the [`ContainerTrack`]'s to say. Before the first byte both are
/// errors, since nothing was read.
struct TrackBytes<R> {
    reader: mkv::TrackReader<R>,
    track: ContainerTrack,
    /// The blocks that began in the last read, until the track is told.
    begun: Vec<Mark>,
    /// The step their timestamps are written in.
    tick_ns: u64,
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
        // another reader may have given the first of them
        let mut at = seen.at;
        if !self.begun.is_empty() {
            seen.stamps.count_in(self.tick_ns);
        }
        for &mark in &self.begun {
            if mark.track_offset < at {
                continue;
            }
            let next = mark.track_offset;
            seen.stamps
                .read(&bytes[(at - begin) as usize..(next - begin) as usize]);
            seen.stamps.mark(mark);
            at = next;
        }
        self.begun.clear();
        if self.at > seen.at {
            seen.stamps.read(&bytes[(at - begin) as usize..]);
            let known = (seen.at - begin) as usize;
            seen.last.push(&bytes[known..]);
            seen.at = self.at;
        }
        if ended && self.at == seen.at {
            seen.stamps.finish();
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
            let to = buf.len().min(n + CHUNK);
            let (begun, tick_ns) = (&mut self.begun, &mut self.tick_ns);
            let read = self.reader.read_stamped(&mut buf[n..to], |stamp| {
                *tick_ns = stamp.tick_ns;
                // of blocks without a byte the last is the one that counts
                if begun.last().map(|of: &Mark| of.track_offset) == Some(stamp.track_offset) {
                    begun.pop();
                }
                begun.push(Mark {
                    track_offset: stamp.track_offset,
                    offset: stamp.offset,
                    timestamp_ns: stamp.timestamp_ns.and_then(|ns| ns.try_into().ok()),
                    frames: stamp.frames,
                });
            });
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
            let regular = file.metadata().is_ok_and(|of| of.is_file());
            if regular && begins_as_matroska(&file).with_context(|| format!("reading {name}"))? {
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
