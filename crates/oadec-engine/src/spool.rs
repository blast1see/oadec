//! Records that are written in one order and read back in it, held in memory
//! up to a limit and in a temporary file past it.
//!
//! A writer that cannot write what it is told as it is told it, because what
//! it writes is ordered otherwise or needs its length in front of it, keeps
//! it until the end. Kept in memory, what it keeps grows with the stream; a
//! [`Spool`] keeps the first `limit` bytes in memory and the rest in a file
//! of its own, and gives the records back in the order they were pushed, or
//! one by one from the places [`Spool::push`] gave. The object events of an
//! ADM file wait in one ([`EventSpool`]).
//!
//! # What it promises
//!
//! - **Order.** [`Records`] gives every record pushed, whole, in the order it
//!   was pushed, wherever the limit fell: some in memory and the rest in the
//!   file reads as if all were in one place.
//! - **Memory.** What is in memory is never more than `limit` bytes of
//!   records, with four bytes of length in front of each; the first record
//!   that would take it past `limit` goes to the file, and every one after
//!   it. A record longer than [`MAX_RECORD`] bytes is refused.
//! - **The file.** It is made under [`std::env::temp_dir`] (or the
//!   directory [`Spool::in_dir`] is given), named
//!   `oadec-spool-<process>-<count>`, with `create_new`, so a file that is
//!   there already is never written into: another name is tried, a few
//!   times. Only `std` makes and reads it.
//! - **Cleaning up.** The file is gone when the [`Spool`] or the
//!   [`Records`] that holds it is dropped, and when the process ends without
//!   that, killed or not: Unix takes its name away as soon as it is open, and
//!   Windows removes it when its handle closes. Where the file system does
//!   neither, the drop removes the file and a killed process leaves it. On
//!   Windows a file another process has open goes once that one closes it.
//!
//! # When something goes wrong
//!
//! - The file cannot be made (the directory is not there, is not writable,
//!   a name could not be found): the push that needed it fails with that
//!   error, which names the directory.
//! - Writing it fails, a full disk among the reasons: the push fails with
//!   that error.
//! - Either way the spool has failed: every call after it gives an error, and
//!   what was pushed is not given back. A writer that spools fails with it.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::fs::{File, OpenOptions};
use std::io::{self, BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use oadec_emdf::oamd::Gain;
use oadec_spatial::adm::Events;
use oadec_spatial::program::ObjectState;

/// How much a spool holds in memory when it is asked for no other limit.
pub const DEFAULT_LIMIT: usize = 16 << 20;

/// The bytes that go to the file at once: a call of the system for every
/// record would cost more than the record.
const WRITTEN_TOGETHER: usize = 128 << 10;

/// The longest record a spool takes: its length is written in four bytes.
pub const MAX_RECORD: usize = u32::MAX as usize;

/// Records held in memory up to a limit and in a temporary file past it.
#[derive(Debug)]
pub struct Spool {
    /// The records in memory, each behind its length (four bytes,
    /// little-endian).
    mem: Vec<u8>,
    /// The records past the limit, in the same form, once there are any.
    file: Option<Spilled>,
    /// Where the file is made.
    dir: PathBuf,
    /// What `mem` may hold.
    limit: usize,
    /// Records pushed.
    records: u64,
    /// A push or a read failed, and nothing more is taken or given.
    failed: bool,
    /// In the tests, what the system refuses the file.
    #[cfg(any(test, feature = "fails-to-write"))]
    refused: Option<Refused>,
}

/// What the system refuses the file of a spool, in the tests.
#[cfg(any(test, feature = "fails-to-write"))]
#[derive(Debug, Clone, Copy)]
enum Refused {
    Writing,
    Reading,
}

/// The temporary file of a spool, removed when it is dropped.
#[derive(Debug)]
struct Spilled {
    /// Closed before the file is removed.
    handle: Option<Handle>,
    path: PathBuf,
    /// The bytes written.
    len: u64,
    /// The name is taken away already, and may be another file's by now.
    unnamed: bool,
}

/// The file of a spool, being written or being read back.
#[derive(Debug)]
enum Handle {
    Writing(BufWriter<File>),
    Reading(BufReader<File>),
}

impl Spilled {
    /// Makes a file of its own in `dir`, under a name no other file has.
    fn make(dir: &Path) -> io::Result<Self> {
        /// Names tried before a spool gives up on finding one.
        const TRIES: u32 = 16;
        static MADE: AtomicU64 = AtomicU64::new(0);
        let mut last = None;
        for _ in 0..TRIES {
            let n = MADE.fetch_add(1, Ordering::Relaxed);
            let path = dir.join(format!("oadec-spool-{}-{n}", std::process::id()));
            let mut options = OpenOptions::new();
            options.read(true).write(true).create_new(true);
            #[cfg(windows)]
            {
                /// `FILE_FLAG_DELETE_ON_CLOSE`: a process that is killed has
                /// its handles closed too.
                const DELETE_ON_CLOSE: u32 = 0x0400_0000;
                std::os::windows::fs::OpenOptionsExt::custom_flags(&mut options, DELETE_ON_CLOSE);
            }
            match options.open(&path) {
                Ok(file) => {
                    return Ok(Self {
                        handle: Some(Handle::Writing(BufWriter::with_capacity(
                            WRITTEN_TOGETHER,
                            file,
                        ))),
                        path,
                        len: 0,
                        unnamed: false,
                    });
                }
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => last = Some(e),
                Err(e) => return Err(in_dir(dir, &e)),
            }
        }
        Err(in_dir(
            dir,
            &last.unwrap_or_else(|| io::Error::other("no name was free")),
        ))
    }

    /// Writes `bytes` behind what was written.
    fn write(&mut self, bytes: &[u8]) -> io::Result<()> {
        match &mut self.handle {
            Some(Handle::Writing(w)) => {
                w.write_all(bytes).map_err(|e| self.named("writing", &e))?
            }
            _ => return Err(io::Error::other("the spool file is not being written")),
        }
        self.len += bytes.len() as u64;
        Ok(())
    }

    /// Puts the record that begins at byte `at` into `into`; what is written
    /// next goes behind the rest as before.
    fn record(&mut self, at: u64, into: &mut Vec<u8>) -> io::Result<()> {
        let Some(Handle::Writing(w)) = &mut self.handle else {
            return Err(io::Error::other("the spool file is not being written"));
        };
        let read = match w.flush() {
            Err(e) => Err(("writing", e)),
            Ok(()) => w
                .seek(SeekFrom::Start(at))
                .and_then(|_| read_record(w.get_mut(), into))
                .and_then(|there| if there { Ok(()) } else { Err(cut_short()) })
                .and_then(|()| w.seek(SeekFrom::End(0)))
                .map_err(|e| ("reading", e)),
        };
        read.map(|_| ()).map_err(|(doing, e)| self.named(doing, &e))
    }

    /// `e`, which `doing` the file failed with, with the file named.
    fn named(&self, doing: &str, e: &io::Error) -> io::Error {
        io::Error::new(
            e.kind(),
            format!("{doing} the spool file {}: {e}", self.path.display()),
        )
    }

    /// Opens the file again without the right that is refused.
    #[cfg(any(test, feature = "fails-to-write"))]
    fn refuse(&mut self, what: Refused) -> io::Result<()> {
        let file = OpenOptions::new()
            .read(matches!(what, Refused::Writing))
            .write(matches!(what, Refused::Reading))
            .open(&self.path)?;
        self.handle = Some(Handle::Writing(BufWriter::with_capacity(
            WRITTEN_TOGETHER,
            file,
        )));
        Ok(())
    }

    /// Ends the writing: what was written is read back from its beginning.
    fn rewind(&mut self) -> io::Result<()> {
        let Some(Handle::Writing(w)) = self.handle.take() else {
            return Err(io::Error::other("the spool file is not being written"));
        };
        let mut file = w
            .into_inner()
            .map_err(|e| self.named("writing", e.error()))?;
        file.seek(SeekFrom::Start(0))
            .map_err(|e| self.named("reading", &e))?;
        self.handle = Some(Handle::Reading(BufReader::new(file)));
        Ok(())
    }
}

/// What a file that could not be made in `dir` says.
fn in_dir(dir: &Path, e: &io::Error) -> io::Error {
    io::Error::new(
        e.kind(),
        format!("making a spool file in {}: {e}", dir.display()),
    )
}

impl Drop for Spilled {
    fn drop(&mut self) {
        // the handle is closed first: Windows removes the file with it, and
        // some file systems remove no file that is open. What is gone by then
        // is no error
        drop(self.handle.take());
        if !self.unnamed {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

impl Spool {
    /// A spool that holds `limit` bytes in memory, and the rest in a file
    /// under [`std::env::temp_dir`].
    #[must_use]
    pub fn new(limit: usize) -> Self {
        Self::in_dir(limit, std::env::temp_dir())
    }

    /// [`Spool::new`], with its file in `dir`: a directory of the caller's,
    /// or one that is not there, for a test of what a spool does when its
    /// file cannot be made.
    #[must_use]
    pub fn in_dir(limit: usize, dir: PathBuf) -> Self {
        Self {
            mem: Vec::new(),
            file: None,
            dir,
            limit,
            records: 0,
            failed: false,
            #[cfg(any(test, feature = "fails-to-write"))]
            refused: None,
        }
    }

    /// Records pushed so far.
    #[must_use]
    pub fn records(&self) -> u64 {
        self.records
    }

    /// What it holds in memory may hold at most.
    #[must_use]
    pub fn limit(&self) -> usize {
        self.limit
    }

    /// Whether records went to the file.
    #[must_use]
    pub fn spilled(&self) -> bool {
        self.file.is_some()
    }

    /// Bytes held in memory now, lengths among them.
    #[must_use]
    pub fn in_memory(&self) -> usize {
        self.mem.len()
    }

    /// Takes the next record, and gives its place for [`Spool::record`].
    ///
    /// # Errors
    /// A record longer than [`MAX_RECORD`]; what making or writing the file
    /// gives; and an error at every call after one failed.
    pub fn push(&mut self, record: &[u8]) -> io::Result<u64> {
        if record.len() > MAX_RECORD {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "a record of {} bytes is longer than a spool takes",
                    record.len()
                ),
            ));
        }
        if self.failed {
            return Err(failed());
        }
        let len = (record.len() as u32).to_le_bytes();
        // nothing is added to the memory once there is a file
        let at = self.mem.len() as u64 + self.file.as_ref().map_or(0, |f| f.len);
        if self.file.is_none() && self.mem.len() + len.len() + record.len() <= self.limit {
            self.mem.extend_from_slice(&len);
            self.mem.extend_from_slice(record);
            self.records += 1;
            return Ok(at);
        }
        let written = self.spill(&len, record);
        self.failed = written.is_err();
        if written.is_ok() {
            self.records += 1;
        }
        written.map(|()| at)
    }

    /// Puts the record at `at`, a place [`Spool::push`] gave, into `into`,
    /// which it clears first.
    ///
    /// # Errors
    /// What reading the file gives, a record cut short in it, and an error
    /// where a call before failed.
    pub fn record(&mut self, at: u64, into: &mut Vec<u8>) -> io::Result<()> {
        into.clear();
        if self.failed {
            return Err(failed());
        }
        let held = self.mem.len() as u64;
        let read = match &mut self.file {
            Some(file) if at >= held => file.record(at - held, into),
            _ => usize::try_from(at)
                .ok()
                .and_then(|at| held_record(&self.mem, at, into))
                .map(|_| ())
                .ok_or_else(cut_short),
        };
        self.failed = read.is_err();
        read
    }

    /// Writes a record into the file, which is made for the first.
    fn spill(&mut self, len: &[u8], record: &[u8]) -> io::Result<()> {
        if self.file.is_none() {
            #[allow(unused_mut, reason = "Unix and the tests change it")]
            let mut file = Spilled::make(&self.dir)?;
            #[cfg(any(test, feature = "fails-to-write"))]
            if let Some(what) = self.refused {
                file.refuse(what)?;
            }
            // open, it needs no name, and without one nothing is left of it
            // when the process ends; a name that stays is for the drop
            #[cfg(unix)]
            {
                file.unnamed = std::fs::remove_file(&file.path).is_ok();
            }
            self.file = Some(file);
        }
        let file = self.file.as_mut().expect("made above");
        file.write(len)?;
        file.write(record)
    }

    /// Ends the pushing; what is given back reads the records in the order
    /// they were pushed.
    ///
    /// # Errors
    /// What flushing the file gives, and an error where a push or a read
    /// failed.
    pub fn finish(mut self) -> io::Result<Records> {
        if self.failed {
            return Err(failed());
        }
        let mut file = self.file.take();
        if let Some(file) = &mut file {
            file.rewind()?;
        }
        Ok(Records {
            mem: std::mem::take(&mut self.mem),
            at: 0,
            file,
        })
    }
}

/// What a spool that failed says to every call after.
fn failed() -> io::Error {
    io::Error::other("the spool failed earlier and takes nothing more")
}

/// The records of a spool, read back in the order they were pushed.
#[derive(Debug)]
pub struct Records {
    mem: Vec<u8>,
    /// Where the next record in memory begins.
    at: usize,
    file: Option<Spilled>,
}

impl Records {
    /// Puts the next record into `into`, which it clears first; `false`
    /// where there is none left.
    ///
    /// # Errors
    /// What reading the file gives, and a record cut short in it.
    pub fn next_record(&mut self, into: &mut Vec<u8>) -> io::Result<bool> {
        into.clear();
        if let Some(next) = held_record(&self.mem, self.at, into) {
            self.at = next;
            return Ok(true);
        }
        let Some(Handle::Reading(file)) = self.file.as_mut().and_then(|f| f.handle.as_mut()) else {
            return Ok(false);
        };
        read_record(file, into)
    }
}

/// Puts the record that begins at `at` in `mem` behind what `into` holds, and
/// gives where the next begins; `None` where none begins there.
fn held_record(mem: &[u8], at: usize, into: &mut Vec<u8>) -> Option<usize> {
    let from = at.checked_add(4)?;
    let len = u32::from_le_bytes(mem.get(at..from)?.try_into().ok()?) as usize;
    let next = from.checked_add(len)?;
    into.extend_from_slice(mem.get(from..next)?);
    Some(next)
}

/// Puts the record `file` is at into `into`; `false` at the end of the file.
fn read_record(file: &mut impl Read, into: &mut Vec<u8>) -> io::Result<bool> {
    let mut len = [0u8; 4];
    let mut held = 0;
    while held < len.len() {
        match file.read(&mut len[held..]) {
            Ok(0) if held == 0 => return Ok(false),
            Ok(0) => return Err(cut_short()),
            Ok(n) => held += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    let len = u32::from_le_bytes(len) as usize;
    into.resize(len, 0);
    file.read_exact(into).map_err(|e| {
        if e.kind() == io::ErrorKind::UnexpectedEof {
            cut_short()
        } else {
            e
        }
    })?;
    Ok(true)
}

/// What a record cut short in the file of a spool says.
fn cut_short() -> io::Error {
    io::Error::new(
        io::ErrorKind::UnexpectedEof,
        "a record in the file of a spool is cut short",
    )
}

/// The bytes of one event in an [`EventSpool`].
const EVENT_BYTES: usize = 52;

/// The bytes of events an ADM file being written holds in memory, but for the
/// last of each element.
const EVENTS_LIMIT: usize = 4 << 20;

/// The events of one element that go to the spool together: what an element
/// has in memory besides is less than this many.
const EVENTS_TOGETHER: usize = 1024;

/// The object events of an ADM file until it is finished, in a [`Spool`]
/// beside it. The writer reads them element by element, so the events of an
/// element are gathered into records of their own and read from their places.
#[derive(Debug)]
pub(crate) struct EventSpool {
    /// Read through a shared reference ([`Events::of`]), which moves the
    /// place in the file.
    spool: RefCell<Spool>,
    elements: BTreeMap<u32, ElementEvents>,
    /// [`EVENTS_TOGETHER`], in bytes; the tests take fewer.
    together: usize,
}

/// The events of one element, in the order they came.
#[derive(Debug, Default)]
struct ElementEvents {
    /// Where its records are.
    records: Vec<u64>,
    /// The events after them.
    last: Vec<u8>,
}

impl EventSpool {
    /// The events of the file `output`, [`EVENTS_LIMIT`] bytes of them in
    /// memory and the rest in the directory of `output`.
    pub(crate) fn beside(output: &Path) -> Self {
        let dir = output.parent().unwrap_or(Path::new("")).to_path_buf();
        let events = Self::of_spool(Spool::in_dir(EVENTS_LIMIT, dir), EVENTS_TOGETHER);
        #[cfg(any(test, feature = "fails-to-write"))]
        let events = events.refused_as_named(output);
        events
    }

    fn of_spool(spool: Spool, together: usize) -> Self {
        Self {
            spool: RefCell::new(spool),
            elements: BTreeMap::new(),
            together: together * EVENT_BYTES,
        }
    }

    /// In the tests, the name of the output can say that every event goes to
    /// the file at once, and what the system refuses that file.
    #[cfg(any(test, feature = "fails-to-write"))]
    fn refused_as_named(self, output: &Path) -> Self {
        let name = output.file_name().unwrap_or_default().to_string_lossy();
        let dir = output.parent().unwrap_or(Path::new(""));
        let (dir, refused) = if name.contains("spool-not-made") {
            (dir.join("not-there"), None)
        } else if name.contains("spool-not-written") {
            (dir.to_path_buf(), Some(Refused::Writing))
        } else if name.contains("spool-not-read") {
            (dir.to_path_buf(), Some(Refused::Reading))
        } else if name.contains("spool-at-once") {
            (dir.to_path_buf(), None)
        } else {
            return self;
        };
        // of the parts of a split output, the second alone
        if name.contains("002-only") && !name.contains(".002.") {
            return self;
        }
        let mut spool = Spool::in_dir(0, dir);
        spool.refused = refused;
        Self::of_spool(spool, 1)
    }
}

impl Events for EventSpool {
    fn push(&mut self, id: u32, sample_pos: u64, state: &ObjectState) -> io::Result<()> {
        let spool = self.spool.get_mut();
        if spool.failed {
            return Err(failed());
        }
        let element = self.elements.entry(id).or_default();
        element
            .last
            .extend_from_slice(&event_bytes(sample_pos, state));
        if element.last.len() >= self.together {
            let at = spool.push(&element.last)?;
            element.records.push(at);
            element.last.clear();
        }
        Ok(())
    }

    fn of(&self, id: u32) -> io::Result<Vec<(u64, ObjectState)>> {
        let mut spool = self.spool.borrow_mut();
        if spool.failed {
            return Err(failed());
        }
        let Some(element) = self.elements.get(&id) else {
            return Ok(Vec::new());
        };
        let bytes = element.records.len() * self.together + element.last.len();
        let mut events = Vec::with_capacity(bytes / EVENT_BYTES);
        let mut record = Vec::new();
        for &at in &element.records {
            spool.record(at, &mut record)?;
            events.extend(record.as_chunks().0.iter().map(event_of));
        }
        events.extend(element.last.as_chunks().0.iter().map(event_of));
        Ok(events)
    }
}

/// An event as the spool holds it; every number keeps its bits.
fn event_bytes(sample_pos: u64, state: &ObjectState) -> [u8; EVENT_BYTES] {
    // every field by name: one that is added has to be kept too
    let &ObjectState {
        active,
        pos: [x, y, z],
        snap,
        elevation,
        zones,
        size: [width, depth, height],
        importance,
        gain,
        ramp,
        trim_bypass,
        screen_factor,
        depth_factor,
    } = state;
    let flags = [active, snap, elevation, trim_bypass]
        .iter()
        .fold(0u8, |bits, &flag| bits << 1 | u8::from(flag));
    let (muted, db) = match gain {
        Gain::Db(db) => (0, db),
        Gain::MinusInfinity => (1, 0),
    };
    let mut bytes = [0; EVENT_BYTES];
    bytes[..8].copy_from_slice(&sample_pos.to_le_bytes());
    bytes[8..12].copy_from_slice(&[flags, zones, muted, db as u8]);
    let words = [
        ramp,
        x.to_bits(),
        y.to_bits(),
        z.to_bits(),
        width.to_bits(),
        depth.to_bits(),
        height.to_bits(),
        importance.to_bits(),
        screen_factor.to_bits(),
        depth_factor.to_bits(),
    ];
    for (to, word) in bytes[12..].as_chunks_mut().0.iter_mut().zip(words) {
        *to = word.to_le_bytes();
    }
    bytes
}

/// The event [`event_bytes`] made `bytes` of.
fn event_of(bytes: &[u8; EVENT_BYTES]) -> (u64, ObjectState) {
    let word = |k: usize| {
        let at = 12 + 4 * k;
        u32::from_le_bytes(bytes[at..at + 4].try_into().expect("four bytes"))
    };
    let number = |k: usize| f32::from_bits(word(k));
    let flag = |bit: u8| bytes[8] >> bit & 1 == 1;
    let state = ObjectState {
        active: flag(3),
        pos: [number(1), number(2), number(3)],
        snap: flag(2),
        elevation: flag(1),
        zones: bytes[9],
        size: [number(4), number(5), number(6)],
        importance: number(7),
        gain: if bytes[10] == 1 {
            Gain::MinusInfinity
        } else {
            Gain::Db(bytes[11] as i8)
        },
        ramp: word(0),
        trim_bypass: flag(0),
        screen_factor: number(8),
        depth_factor: number(9),
    };
    let sample_pos = u64::from_le_bytes(bytes[..8].try_into().expect("eight bytes"));
    (sample_pos, state)
}

#[cfg(test)]
mod tests {
    use super::*;
    use oadec_spatial::adm::MemoryEvents;

    fn temp(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("oadec-events-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn files(dir: &Path) -> usize {
        std::fs::read_dir(dir).unwrap().count()
    }

    /// A state of which every number is another for every `k`.
    fn state(k: u32) -> ObjectState {
        let n = |at: u32| (k * 16 + at) as f32 / 7.0;
        ObjectState {
            active: k & 1 != 0,
            pos: [-n(1), n(2), n(3)],
            snap: k & 2 != 0,
            elevation: k & 4 != 0,
            zones: (k % 8) as u8,
            size: [n(4), n(5), n(6)],
            importance: n(7),
            gain: match k % 5 {
                0 => Gain::MinusInfinity,
                m => Gain::Db(m as i8 * 16 - 49),
            },
            ramp: k * 70_001,
            trim_bypass: k & 8 != 0,
            screen_factor: n(8),
            depth_factor: n(9),
        }
    }

    /// Every field of an event comes back, each flag for itself, and a
    /// number with its bits.
    #[test]
    fn r21_p2_an_event_comes_back_as_it_was() {
        for k in 0..64 {
            let at = u64::MAX - u64::from(k);
            assert_eq!(event_of(&event_bytes(at, &state(k))), (at, state(k)));
        }
        let bits = f32::from_bits(0x7FC0_1234);
        let odd = ObjectState {
            importance: bits,
            depth_factor: -0.0,
            ..state(1)
        };
        let (_, back) = event_of(&event_bytes(0, &odd));
        assert_eq!(back.importance.to_bits(), bits.to_bits());
        assert_eq!(back.depth_factor.to_bits(), (-0.0f32).to_bits());
    }

    /// Wherever the limit falls, the events of each element come back in the
    /// order they came, as those kept in memory do: read twice, and read
    /// again after more came. What is in memory stays under its bound, and
    /// the file is gone with the store.
    #[test]
    fn r21_p2_the_events_of_an_element_are_those_kept_in_memory() {
        let dir = temp("same");
        for limit in [0, 200, 5000, 1 << 20] {
            for together in [1, 3, 16] {
                let at = format!("limit {limit}, {together} together");
                let mut events = EventSpool::of_spool(Spool::in_dir(limit, dir.clone()), together);
                let mut memory = MemoryEvents::default();
                for half in 0..2 {
                    for k in half * 500..(half + 1) * 500 {
                        // elements that take turns unevenly
                        let id = 10 + k * k % 7;
                        events.push(id, u64::from(k), &state(k)).unwrap();
                        memory.push(id, u64::from(k), &state(k)).unwrap();
                        assert!(events.spool.get_mut().in_memory() <= limit, "{at}");
                        assert!(events.elements[&id].last.len() < together * EVENT_BYTES);
                    }
                    for id in (10..18).chain(10..18) {
                        assert_eq!(events.of(id).unwrap(), memory.of(id).unwrap(), "{at}: {id}");
                    }
                }
                assert_eq!(events.spool.get_mut().spilled(), limit < 1 << 20, "{at}");
                drop(events);
                assert_eq!(files(&dir), 0, "{at}");
            }
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The events of a file wait beside it, up to the limit in memory.
    #[test]
    fn r21_p2_the_events_of_a_file_wait_beside_it() {
        let mut events = EventSpool::beside(Path::new("some/where/film.wav"));
        let spool = events.spool.get_mut();
        assert_eq!(spool.dir, Path::new("some/where"));
        assert_eq!(spool.limit(), EVENTS_LIMIT);
        assert_eq!(events.together, EVENTS_TOGETHER * EVENT_BYTES);
    }

    /// What the system refuses is said with the file it refused, and nothing
    /// is taken or given after it.
    #[test]
    fn r21_p2_a_spool_the_system_refuses_gives_nothing_more() {
        let dir = temp("refused");
        for (refused, doing) in [
            (Refused::Writing, "writing the spool file "),
            (Refused::Reading, "reading the spool file "),
        ] {
            let mut spool = Spool::in_dir(0, dir.clone());
            spool.refused = Some(refused);
            // longer than the buffer in front of the file
            let pushed = spool.push(&[1; 200_000]);
            let said = match refused {
                Refused::Writing => pushed.unwrap_err(),
                Refused::Reading => spool.record(pushed.unwrap(), &mut Vec::new()).unwrap_err(),
            };
            assert!(said.to_string().starts_with(doing), "{said}");
            assert!(spool.push(b"more").is_err());
            assert!(spool.record(0, &mut Vec::new()).is_err());
            assert!(spool.finish().is_err());
            assert_eq!(files(&dir), 0);
        }
        // what still waits in the buffer is refused as it is finished
        let mut spool = Spool::in_dir(0, dir.clone());
        spool.refused = Some(Refused::Writing);
        spool.push(b"little").unwrap();
        let said = spool.finish().unwrap_err().to_string();
        assert!(said.starts_with("writing the spool file "), "{said}");
        assert_eq!(files(&dir), 0);
        // and a place that is none is no record
        let mut spool = Spool::in_dir(100, dir.clone());
        spool.push(b"one").unwrap();
        assert!(spool.record(7, &mut Vec::new()).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Once the spool of an event store failed, no element is taken or given:
    /// not one that never reached it, nor one that had no event.
    #[test]
    fn r21_p2_an_event_store_that_failed_gives_nothing_more() {
        let dir = temp("store-failed");
        for refused in [None, Some(Refused::Reading)] {
            // without a refusal the file cannot be made
            let at = if refused.is_none() {
                dir.join("not-there")
            } else {
                dir.clone()
            };
            let mut spool = Spool::in_dir(0, at);
            spool.refused = refused;
            let mut events = EventSpool::of_spool(spool, 2);
            events.push(11, 0, &state(1)).unwrap();
            events.push(10, 0, &state(1)).unwrap();
            let second = events.push(10, 1, &state(2));
            assert_eq!(second.is_err(), refused.is_none());
            for id in [10, 11, 99] {
                assert!(events.of(id).is_err(), "{refused:?}: {id}");
            }
            let held = events.elements[&11].last.len();
            for id in [10, 11, 99] {
                assert!(events.push(id, 2, &state(3)).is_err(), "{refused:?}: {id}");
            }
            assert_eq!(events.elements[&11].last.len(), held);
            drop(events);
            assert_eq!(files(&dir), 0);
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A file that still has its name when it is dropped is removed, whatever
    /// the system promised; one without a name leaves what is there alone.
    #[test]
    fn r21_p2_a_dropped_file_takes_its_own_name_away() {
        let dir = temp("dropped");
        for unnamed in [false, true] {
            let path = dir.join("oadec-spool-of-a-test");
            let file = File::create(&path).unwrap();
            drop(Spilled {
                handle: Some(Handle::Writing(BufWriter::new(file))),
                path,
                len: 0,
                unnamed,
            });
            assert_eq!(files(&dir), usize::from(unnamed));
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A process that ends without dropping its spool, as a killed one does,
    /// leaves no file: the test runs itself in a process of its own.
    #[test]
    fn r21_p2_a_process_that_is_killed_leaves_no_file() {
        const CHILD: &str = "OADEC_TEST_SPOOL_CHILD";
        if let Some(dir) = std::env::var_os(CHILD) {
            let mut spool = Spool::in_dir(0, dir.into());
            spool.push(&[1; 200_000]).unwrap();
            assert!(spool.spilled());
            // no destructor runs
            std::process::exit(77);
        }
        let dir = temp("killed");
        let ran = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "spool::tests::r21_p2_a_process_that_is_killed_leaves_no_file",
            ])
            .env(CHILD, &dir)
            .output()
            .unwrap();
        assert_eq!(ran.status.code(), Some(77), "{ran:?}");
        assert_eq!(files(&dir), 0);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
