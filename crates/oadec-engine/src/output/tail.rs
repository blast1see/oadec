//! Whether a stream ends inside its last frame or access unit, told from
//! its last bytes.
//!
//! A copy that stopped, or a download that was cut, ends anywhere. What was
//! decoded of it is sound and is not the whole programme, and an output of it
//! does not take the place of one that is ([`super::settle`]). Bytes at the
//! end that begin no unit (padding, a tag) cut nothing off.

use std::fs::File;
use std::io::{self, Read, Seek as _, SeekFrom};
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime};

use oadec_eac3::FrameHeader;
use oadec_truehd::{AuHeader, Extractor, MajorSync};

use crate::source::MkvTrack;

/// Bytes that hold several frames of the AC-3 family, the longest of which
/// is 4096.
const FRAMES: u64 = 16 << 10;
/// Bytes that hold a major sync of a TrueHD stream and the units after it:
/// of most streams, and of one at the largest rate and interval.
const UNITS: [u64; 2] = [1 << 20, 4 << 20];
/// Bytes of them the units are looked for in at a time: no more is held twice.
const PART: usize = 64 << 10;
const SYNC: [u8; 2] = [0x0B, 0x77];
/// Bytes within which the header and the directory of an access unit end,
/// that of four substreams with an extra word each.
const DIRECTORY: usize = 4 + 4 * 4;

/// Whether the stream in the file at `path` ends inside a frame or an access
/// unit.
///
/// # Errors
/// If the file cannot be read.
pub fn ends_inside_a_unit(path: &Path) -> io::Result<bool> {
    file_ends_inside_a_unit(&File::open(path)?)
}

/// The last bytes read of a stream that cannot be read again: a pipe. A
/// clone of it is the same bytes.
#[derive(Clone, Default)]
pub(crate) struct LastBytes(Arc<Mutex<Vec<u8>>>);

impl std::fmt::Debug for LastBytes {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("LastBytes")
    }
}

impl LastBytes {
    /// As many as are ever looked at.
    const KEPT: usize = UNITS[1] as usize;

    /// `bytes` were read after the ones before.
    pub(crate) fn push(&self, bytes: &[u8]) {
        let bytes = &bytes[bytes.len().saturating_sub(Self::KEPT)..];
        let mut last = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if last.len() + bytes.len() > 2 * Self::KEPT {
            let gone = (last.len() + bytes.len() - Self::KEPT).min(last.len());
            last.drain(..gone);
        }
        last.extend_from_slice(bytes);
    }

    /// Whether the stream they are the end of ends inside a unit.
    pub(crate) fn end_inside_a_unit(&self) -> bool {
        ends_short(|bytes| Ok(self.last(bytes))).unwrap_or(false)
    }

    fn last(&self, bytes: u64) -> Vec<u8> {
        let last = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        last[last.len().saturating_sub(bytes as usize)..].to_vec()
    }
}

/// A reader whose last bytes are kept.
struct Following<R> {
    reader: R,
    last: LastBytes,
}

impl<R: Read> Read for Following<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.reader.read(buf)?;
        self.last.push(&buf[..n]);
        Ok(n)
    }
}

/// Where the end of the input of an output can be looked at.
#[derive(Clone, Debug, Default)]
pub(super) enum Ending {
    /// Nowhere: nothing is known of the input.
    #[default]
    Unknown,
    File(Arc<File>, Arc<Told>),
    Read(LastBytes),
    /// In a track of a file that has several, whose own end says nothing of the
    /// track's: an index comes after the last frame.
    Track(MkvTrack),
}

/// The length of a file and the time it was last written.
type State = (u64, SystemTime);

/// What the end of a file told, and the state of the file it told it of:
/// every output of an input asks, and the report does.
///
/// A write that leaves both the length and the time as they were is not seen:
/// one through a program that sets the time back, or on a system that does
/// not note the time of every write.
#[derive(Debug, Default)]
pub(super) struct Told(Mutex<Option<(State, bool)>>);

impl Told {
    /// The longest step a file system counts the time of a write in, which is
    /// that of FAT. In the step of its last write a file can be written again
    /// and show the same time.
    const STEP: Duration = Duration::from_secs(2);

    /// [`file_ends_inside_a_unit`], looked at again only where the file is
    /// another than it was.
    fn ends_inside_a_unit(&self, file: &File) -> io::Result<bool> {
        let mut told = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let is = file.metadata()?;
        let state = Self::settled(is.len(), is.modified().ok(), SystemTime::now());
        if let Some((of, cut)) = *told
            && Some(of) == state
        {
            return Ok(cut);
        }
        // `state` is of before the look: a write from here on shows
        let cut = file_ends_inside_a_unit(file)?;
        *told = state.map(|state| (state, cut));
        Ok(cut)
    }

    /// The state of a file of `len` bytes last written at `time`, where a
    /// write from `now` on changes it: not without a time, nor so soon after
    /// it that the next write may show the same, nor before it.
    fn settled(len: u64, time: Option<SystemTime>, now: SystemTime) -> Option<State> {
        let time = time?;
        let since = now.duration_since(time).ok()?;
        (since > Self::STEP).then_some((len, time))
    }
}

impl Ending {
    /// The end of the input `file` is.
    pub(super) fn of(file: Arc<File>) -> Self {
        Self::File(file, Arc::default())
    }

    /// Whether the input, which was read to its end, ends inside a frame or
    /// an access unit. Where that cannot be told it does not.
    pub(super) fn is_inside_a_unit(&self) -> bool {
        match self {
            Self::Unknown => false,
            Self::File(file, told) => told.ends_inside_a_unit(file).unwrap_or(false),
            Self::Read(last) => last.end_inside_a_unit(),
            Self::Track(track) => track.is_cut(),
        }
    }

    /// `reader`, its last bytes kept here where they cannot be read again.
    pub(super) fn follow(&mut self, reader: Box<dyn Read + Send>) -> Box<dyn Read + Send> {
        if let Self::File(..) | Self::Track(_) = self {
            return reader;
        }
        let last = LastBytes::default();
        *self = Self::Read(last.clone());
        Box::new(Following { reader, last })
    }
}

/// Whether the access units of a TrueHD or MLP stream whose end is `tail`,
/// from a major sync on, end inside one. Where that cannot be told they do
/// not.
#[must_use]
pub fn access_units_end_short(tail: &[u8]) -> bool {
    units_end_short(tail).unwrap_or(false)
}

/// Whether a stream whose last bytes `last` gives ends inside a unit.
fn ends_short(mut last: impl FnMut(u64) -> io::Result<Vec<u8>>) -> io::Result<bool> {
    if let Some(cut) = frames_end_short(&last(FRAMES)?) {
        return Ok(cut);
    }
    for bytes in UNITS {
        if let Some(cut) = units_end_short(&last(bytes)?) {
            return Ok(cut);
        }
    }
    Ok(false)
}

/// [`ends_inside_a_unit`] of an open file, whose position is where it was
/// afterwards: a duplicate of the handle a decode reads shares it.
pub(super) fn file_ends_inside_a_unit(mut file: &File) -> io::Result<bool> {
    let at = file.stream_position()?;
    let size = file.seek(SeekFrom::End(0))?;
    let read = ends_short(|bytes| {
        file.seek(SeekFrom::Start(size.saturating_sub(bytes)))?;
        let mut tail = Vec::with_capacity(bytes.min(size) as usize);
        file.take(bytes).read_to_end(&mut tail)?;
        Ok(tail)
    });
    file.seek(SeekFrom::Start(at))?;
    read
}

/// Whether `tail`, the end of a stream of the AC-3 family, ends inside a
/// frame that follows a whole one; `None` where it holds no two frames in a
/// row. A frame whose damaged size leads past the end is no cut one where
/// frames behind it go on to the end.
fn frames_end_short(tail: &[u8]) -> Option<bool> {
    let mut at = 0;
    // where the last whole frame ended
    let mut framed = None;
    let mut cut = false;
    while let Some(sync) = tail[at..].windows(2).position(|w| w == SYNC) {
        at += sync;
        let follows = framed == Some(at);
        let left = tail.len() - at;
        let Ok(header) = FrameHeader::parse(&tail[at..]) else {
            if follows && left < 8 {
                return Some(true);
            }
            at += 1;
            continue;
        };
        if header.frame_bytes > left {
            cut |= follows;
            at += 1;
            continue;
        }
        let end = at + header.frame_bytes;
        match &tail[end..] {
            [] if follows || cut || at == 0 => return Some(false),
            [0x0B] if follows || cut || at == 0 => return Some(true),
            rest if rest.starts_with(&SYNC) => {
                cut = false;
                framed = Some(end);
                at = end;
            }
            _ => at += 1,
        }
    }
    framed.map(|_| cut)
}

/// Whether `tail`, the end of a TrueHD or MLP stream, ends inside an access
/// unit that follows a whole one; `None` where it holds no unit that a major
/// sync leads to.
fn units_end_short(tail: &[u8]) -> Option<bool> {
    let mut extractor = Extractor::new();
    let mut units = 0u64;
    for part in tail.chunks(PART) {
        extractor.push(part);
        while extractor.next_unit().ok()?.is_some() {
            units += 1;
        }
    }
    let left = extractor.finish_with(|_| units += 1).ok()?;
    if units == 0 {
        return None;
    }
    // where sync was lost after the last unit, what is left begins none
    if left == 0 || extractor.take_gap().is_some() {
        return Some(false);
    }
    let left = &tail[tail.len() - left as usize..];
    if left.iter().all(|&b| b == 0) {
        return Some(false);
    }
    if left.len() < DIRECTORY || MajorSync::pattern_at(&left[4..]).is_some() {
        return Some(true);
    }
    // the header and the directory are all there, and their check tells a
    // unit from a tag, once there are as many bytes as the header says
    let says = AuHeader::parse(left).ok()?.length_bytes();
    let missing = says.saturating_sub(left.len());
    extractor.push(&vec![0; missing]);
    Some(extractor.next_unit().ok()?.is_some())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write as _;

    fn fixture(name: &str) -> Vec<u8> {
        std::fs::read(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../oadec-cli/tests/fixtures")
                .join(name),
        )
        .unwrap()
    }

    fn cut(name: &str, bytes: &[u8]) -> bool {
        let path = std::env::temp_dir().join(format!("oadec-tail-{name}-{}", std::process::id()));
        std::fs::write(&path, bytes).unwrap();
        let cut = ends_inside_a_unit(&path).unwrap();
        std::fs::remove_file(path).unwrap();
        cut
    }

    /// Of a stream of each family, whole, cut at any of the last places of
    /// its last unit, cut where a unit ends, and followed by what is no unit.
    #[test]
    fn r19_p1_a_stream_cut_inside_its_last_unit_is_told_from_a_whole_one() {
        let ec3 = fixture("authored-scene.ec3");
        let last = FrameHeader::parse(&ec3).unwrap().frame_bytes;
        assert_eq!(ec3.len() % last, 0, "frames of one size");
        let thd = fixture("truehd-51-88k.thd");
        let mut extractor = Extractor::new();
        extractor.push(&thd);
        let (units, 0) = extractor.finish().unwrap() else {
            panic!("a whole stream")
        };
        let unit = units.last().unwrap().bytes.len();
        for (name, stream, last) in [("ec3", &ec3, last), ("thd", &thd, unit)] {
            let end = stream.len();
            assert!(!cut(name, stream), "{name}");
            assert!(!cut(name, &stream[..end - last]), "{name} a unit short");
            for off in [1, 2, 7, last / 2, last - 9, last - 3, last - 2, last - 1] {
                assert!(cut(name, &stream[..end - off]), "{name} cut by {off}");
            }
            for (byte, count) in [(0, 1), (0, 2), (0, 3), (0, 512), (1, 23), (1, 512)] {
                let mut padded = stream.clone();
                padded.extend(vec![byte; count]);
                assert!(!cut(name, &padded), "{name} and {count} of {byte}");
            }
        }
        // a damaged size that leads past the end, with whole frames behind it
        for back in 2..5 {
            let mut damaged = ec3.clone();
            let at = ec3.len() - back * last;
            damaged[at + 2] |= 7;
            damaged[at + 3] = 0xFF;
            assert!(!cut("size", &damaged), "{back} from the end");
            assert!(cut("size", &damaged[..ec3.len() - 5]), "{back}, and cut");
            if back > 2 {
                damaged.extend([0; 512]);
                assert!(!cut("size", &damaged), "{back}, and padded");
            }
        }
        assert!(!cut("none", &[0; 4096]));
        assert!(!cut("empty", &[]));
    }

    /// What is kept of a stream read once tells what the file tells, however
    /// it arrives, and holds no more than it looks at twice over.
    #[test]
    fn r19_p1_a_pipe_tells_what_a_file_tells() {
        let thd = fixture("truehd-51-88k.thd");
        let long = thd.repeat((10 << 20) / thd.len());
        for stream in [&long[..], &thd, &fixture("authored-scene.ec3")] {
            for off in [0, 5] {
                let stream = &stream[..stream.len() - off];
                for piece in [1013, 65_536, 5 << 20] {
                    let last = LastBytes::default();
                    for bytes in stream.chunks(piece) {
                        last.push(bytes);
                        assert!(last.last(u64::MAX).len() <= 2 * LastBytes::KEPT);
                    }
                    let end = &stream[stream.len().saturating_sub(LastBytes::KEPT)..];
                    assert!(last.last(LastBytes::KEPT as u64) == end, "{piece}");
                    assert_eq!(Ending::Read(last).is_inside_a_unit(), off > 0, "{piece}");
                }
            }
        }
        assert!(!Ending::Unknown.is_inside_a_unit());
    }

    /// What the end of a file told once is told again without a look at it,
    /// as long as the file is the same: one that has grown is looked at anew,
    /// and so is one written again in place, whose time alone says so. Of a
    /// file written just now nothing is kept, and what it holds then is told.
    #[test]
    fn the_end_of_a_file_is_looked_at_once() {
        let thd = fixture("truehd-51-88k.thd");
        let path = std::env::temp_dir().join(format!("oadec-tail-once-{}", std::process::id()));
        let long_ago = SystemTime::now() - Duration::from_secs(1000);
        // in place, as long as before where `bytes` are
        let write = |bytes: &[u8], time: Option<SystemTime>| {
            let options = &mut File::options();
            let mut file = options
                .write(true)
                .create(true)
                .truncate(false)
                .open(&path)
                .unwrap();
            file.write_all(bytes).unwrap();
            file.set_len(bytes.len() as u64).unwrap();
            if let Some(time) = time {
                file.set_modified(time).unwrap();
            }
        };
        write(&thd[..thd.len() - 5], Some(long_ago));
        let ending = Ending::of(Arc::new(File::open(&path).unwrap()));
        let Ending::File(_, known) = &ending else {
            panic!("a file")
        };
        let told = || *known.0.lock().unwrap();
        assert_eq!(told(), None);
        assert!(ending.is_inside_a_unit());
        let first = told().unwrap();
        assert!(first.1 && first.0.0 == thd.len() as u64 - 5);
        // a copy of the guard knows it too, and does not look
        *known.0.lock().unwrap() = Some((first.0, false));
        assert!(!ending.clone().is_inside_a_unit());
        *known.0.lock().unwrap() = Some(first);
        write(&thd, Some(long_ago));
        assert!(!ending.is_inside_a_unit());
        assert_eq!(told().unwrap().0.0, thd.len() as u64);
        // as long as before, and written later
        write(&thd[..thd.len() - 5], Some(long_ago));
        assert!(ending.is_inside_a_unit());
        write(
            &[&[0; 5], &thd[5..thd.len() - 5]].concat(),
            Some(long_ago + Duration::from_secs(9)),
        );
        *known.0.lock().unwrap() = told().map(|(state, _)| (state, false));
        assert!(ending.is_inside_a_unit());
        // just now, and just now again, as long as before
        write(&thd, None);
        assert!(!ending.is_inside_a_unit());
        assert_eq!(told(), None);
        write(&[&[0; 5], &thd[..thd.len() - 5]].concat(), None);
        assert!(ending.is_inside_a_unit());
        assert_eq!(told(), None);
        drop(ending);
        std::fs::remove_file(path).unwrap();
    }

    /// A state is one to go by only where a later write shows in it.
    #[test]
    fn a_file_has_settled_once_its_time_is_past() {
        let now = SystemTime::now();
        let ago = |s| Some(now - Duration::from_secs(s));
        assert_eq!(Told::settled(7, ago(3), now), ago(3).map(|time| (7, time)));
        for time in [
            None,
            ago(2),
            ago(1),
            ago(0),
            Some(now + Duration::from_secs(9)),
        ] {
            assert_eq!(Told::settled(7, time, now), None);
        }
    }

    /// The place a file is read from is the one it had.
    #[test]
    fn r19_p1_looking_at_the_end_leaves_the_position_alone() {
        let path = std::env::temp_dir().join(format!("oadec-tail-at-{}", std::process::id()));
        std::fs::File::create(&path)
            .unwrap()
            .write_all(&fixture("truehd-51-88k.thd"))
            .unwrap();
        let mut file = File::open(&path).unwrap();
        file.seek(SeekFrom::Start(77)).unwrap();
        assert!(!file_ends_inside_a_unit(&file).unwrap());
        assert_eq!(file.stream_position().unwrap(), 77);
        drop(file);
        std::fs::remove_file(path).unwrap();
    }
}
