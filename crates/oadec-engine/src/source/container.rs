//! The two kinds of file a track is read out of, in one form.
//!
//! `oadec-mkv` and `oadec-mp4` read a Matroska and an MP4 file and know
//! nothing of each other. What they say of a file, of its tracks and of what
//! is wrong with it is brought together here, and nothing behind this module
//! asks which of them said it.

use std::fmt;
use std::fs::File;
use std::io::{self, Read, Seek};
use std::path::Path;

use oadec_eac3::FrameHeader;
use oadec_mkv as mkv;
use oadec_mp4 as mp4;
use oadec_truehd::MajorSync;
use serde_json::{Value, json};

use super::stamps::{Mark, Stamps, Unmeasured};

/// How much of the head of an input is looked at to tell what file it is.
pub(super) const TOLD_BY: usize = 8;
const SECOND: i128 = 1_000_000_000;

/// A kind of file that has tracks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Container {
    /// Matroska, and WebM.
    Matroska,
    /// MP4 (ISO/IEC 14496-12), and QuickTime.
    Mp4,
}

impl fmt::Display for Container {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Matroska => "Matroska",
            Self::Mp4 => "MP4",
        })
    }
}

impl Container {
    /// The file an input that begins with `head`, its first eight bytes, is;
    /// `None` for one that has no tracks, a raw stream among them.
    #[must_use]
    pub fn of(head: &[u8]) -> Option<Self> {
        if is_matroska(head) {
            Some(Self::Matroska)
        } else if mp4::is_mp4(head) && !is_syncframe(head) {
            Some(Self::Mp4)
        } else {
            None
        }
    }

    /// The file at `path`, where that is a regular one that can be opened.
    #[must_use]
    pub fn of_file(path: &Path) -> Option<Self> {
        // a named pipe is read once, and opening it here would be that
        if !std::fs::metadata(path).is_ok_and(|of| of.is_file()) {
            return None;
        }
        Self::begins(&File::open(path).ok()?).ok()?
    }

    /// What the regular file `file` is. It is left at its beginning.
    pub(super) fn begins(mut file: &File) -> io::Result<Option<Self>> {
        let mut head = Vec::new();
        file.take(TOLD_BY as u64).read_to_end(&mut head)?;
        file.rewind()?;
        Ok(Self::of(&head))
    }
}

/// Whether an input that begins with `head`, its first eight bytes, is a
/// Matroska file. The four bytes of the EBML header can also be the first of
/// an access unit, which is one where a major sync comes right after them.
#[must_use]
pub fn is_matroska(head: &[u8]) -> bool {
    head.strip_prefix(&mkv::SIGNATURE)
        .is_some_and(|after| MajorSync::pattern_at(after).is_none())
}

/// Whether the first eight bytes of what may be an MP4 file are the header of
/// a syncframe. A box of that size would have 183 MiB or more, which of those a
/// file begins with only the media data have.
fn is_syncframe(head: &[u8]) -> bool {
    head.get(4..8) != Some(b"mdat") && FrameHeader::parse(head).is_ok()
}

/// Whether the file at `path` is a regular one, can be opened, and is a
/// Matroska file.
#[must_use]
pub fn is_matroska_file(path: &Path) -> bool {
    Container::of_file(path) == Some(Container::Matroska)
}

/// What a reader says of its file.
#[derive(Debug, Clone)]
pub(super) enum Error {
    Matroska(mkv::Error),
    Mp4(mp4::Error),
}

/// How a file breaks its format.
#[derive(Debug, Clone, Copy)]
pub(super) enum Fault {
    Matroska(mkv::Fault),
    Mp4(mp4::Fault),
}

impl fmt::Display for Fault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Matroska(fault) => fault.fmt(f),
            Self::Mp4(fault) => fault.fmt(f),
        }
    }
}

/// What an error comes to for the track.
#[derive(Debug, Clone, Copy)]
pub(super) enum Trouble {
    /// The file ends there, before the end of what it states.
    Cut(u64),
    /// It is damaged there, and the next read goes on, or the track ends.
    Damaged {
        offset: u64,
        fault: Fault,
        resumes: bool,
    },
    /// It is not the file that is wrong.
    Other,
}

impl Error {
    /// The error of a reader in `error`, if it is one.
    pub fn of(error: &io::Error) -> Option<Self> {
        let matroska = || mkv::Error::of(error).cloned().map(Self::Matroska);
        let mp4 = || mp4::Error::of(error).cloned().map(Self::Mp4);
        matroska().or_else(mp4)
    }

    pub const fn trouble(&self) -> Trouble {
        match *self {
            Self::Matroska(mkv::Error::Cut { offset }) | Self::Mp4(mp4::Error::Cut { offset }) => {
                Trouble::Cut(offset)
            }
            Self::Matroska(mkv::Error::Damaged {
                offset,
                fault,
                resumes,
            }) => Trouble::Damaged {
                offset,
                fault: Fault::Matroska(fault),
                resumes,
            },
            Self::Mp4(mp4::Error::Damaged {
                offset,
                fault,
                resumes,
            }) => Trouble::Damaged {
                offset,
                fault: Fault::Mp4(fault),
                resumes,
            },
            _ => Trouble::Other,
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Matroska(error) => error.fmt(f),
            Self::Mp4(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Matroska(error) => error.source(),
            Self::Mp4(error) => error.source(),
        }
    }
}

impl From<Error> for io::Error {
    fn from(error: Error) -> Self {
        match error {
            Error::Matroska(error) => error.into(),
            Error::Mp4(error) => error.into(),
        }
    }
}

/// A file whose tracks are known and none of which is read yet.
pub(super) enum Demux<R> {
    Matroska(mkv::Demux<R>),
    Mp4(mp4::Demux<R>),
}

impl<R: Read + Seek> Demux<R> {
    /// Opens a file of the kind `of`, whose tracks may be listed anywhere in
    /// it.
    pub fn probe_seekable(of: Container, file: R) -> Result<Self, Error> {
        match of {
            Container::Matroska => mkv::Demux::probe_seekable(file)
                .map(Self::Matroska)
                .map_err(Error::Matroska),
            Container::Mp4 => mp4::Demux::probe_seekable(file)
                .map(Self::Mp4)
                .map_err(Error::Mp4),
        }
    }
}

impl<R: Read> Demux<R> {
    /// Opens an input of the kind `of` that is read forward: a pipe.
    pub fn probe(of: Container, input: R) -> Result<Self, Error> {
        match of {
            Container::Matroska => mkv::Demux::probe(input)
                .map(Self::Matroska)
                .map_err(Error::Matroska),
            Container::Mp4 => mp4::Demux::probe(input).map(Self::Mp4).map_err(Error::Mp4),
        }
    }

    pub fn tracks(&self) -> Vec<TrackSource> {
        match self {
            Self::Matroska(demux) => {
                let tracks = demux.tracks().iter().cloned();
                tracks.map(TrackSource::Matroska).collect()
            }
            Self::Mp4(demux) => {
                let tracks = demux.tracks().iter().cloned();
                tracks.map(TrackSource::Mp4).collect()
            }
        }
    }
}

/// A track of a file, as the file describes it.
#[derive(Debug, Clone)]
pub(super) enum TrackSource {
    Matroska(mkv::Track),
    Mp4(mp4::Track),
}

/// What a line and a report say of a track.
pub(super) struct Listed<'a> {
    pub number: u64,
    pub uid: Option<u64>,
    pub kind: &'static str,
    pub codec: Option<&'static str>,
    pub codec_id: &'a str,
    pub language: &'a str,
    pub name: Option<&'a str>,
    /// `None` where the file has no word on it.
    pub default: Option<bool>,
    pub enabled: bool,
}

impl TrackSource {
    pub const fn container(&self) -> Container {
        match self {
            Self::Matroska(_) => Container::Matroska,
            Self::Mp4(_) => Container::Mp4,
        }
    }

    /// What `--track` takes: the `TrackNumber`, or the `track_ID`.
    pub const fn number(&self) -> u64 {
        match self {
            Self::Matroska(track) => track.number,
            Self::Mp4(track) => track.id as u64,
        }
    }

    pub fn is_audio(&self) -> bool {
        match self {
            Self::Matroska(track) => track.kind == mkv::TrackKind::Audio,
            Self::Mp4(track) => track.kind == mp4::TrackKind::Audio,
        }
    }

    /// Whether the file means the track to be played where nobody chooses
    /// one. An MP4 file has no flag for that but the one that enables a
    /// track, and of several to choose from only the first choice has it.
    pub const fn is_default(&self) -> bool {
        match self {
            Self::Matroska(track) => track.default,
            Self::Mp4(track) => track.enabled,
        }
    }

    /// Why the track cannot be read, where it cannot.
    pub fn unsupported(&self) -> Option<String> {
        match self {
            Self::Matroska(track) => track.unsupported.map(|why| why.to_string()),
            Self::Mp4(track) => track.unsupported.map(|why| why.to_string()),
        }
    }

    pub fn listed(&self) -> Listed<'_> {
        match self {
            Self::Matroska(track) => Listed {
                number: track.number,
                uid: track.uid,
                kind: match track.kind {
                    mkv::TrackKind::Video => "video",
                    mkv::TrackKind::Audio => "audio",
                    mkv::TrackKind::Subtitle => "subtitle",
                    _ => "other",
                },
                codec: track.codec.map(|codec| match codec {
                    mkv::Codec::TrueHd => "TrueHD",
                    mkv::Codec::Ac3 => "AC-3",
                    mkv::Codec::Eac3 => "E-AC-3",
                    _ => "unknown",
                }),
                codec_id: &track.codec_id,
                language: &track.language,
                name: track.name.as_deref(),
                default: Some(track.default),
                enabled: track.enabled,
            },
            Self::Mp4(track) => Listed {
                number: track.id.into(),
                uid: None,
                kind: match track.kind {
                    mp4::TrackKind::Video => "video",
                    mp4::TrackKind::Audio => "audio",
                    mp4::TrackKind::Subtitle => "subtitle",
                    _ => "other",
                },
                codec: track.codec.map(|codec| match codec {
                    mp4::Codec::TrueHd => "TrueHD",
                    mp4::Codec::Ac3 => "AC-3",
                    mp4::Codec::Eac3 => "E-AC-3",
                    _ => "unknown",
                }),
                codec_id: &track.codec_id,
                language: &track.language,
                name: track.name.as_deref(),
                default: None,
                enabled: track.enabled,
            },
        }
    }

    /// Its timestamps, before any of it is read.
    pub fn stamps(&self) -> Stamps {
        let stamps = match self {
            Self::Matroska(track) if track.codec == Some(mkv::Codec::TrueHd) => Stamps::of_truehd(),
            Self::Mp4(track) if track.codec == Some(mp4::Codec::TrueHd) => Stamps::of_truehd(),
            _ => Stamps::of_ac3(),
        };
        match self.edited().unread() {
            Some(why) => stamps.unmeasured(why),
            None => stamps,
        }
    }

    /// What the file does to the sound of the track when it is played.
    pub fn edited(&self) -> Edited {
        match self {
            Self::Matroska(_) => Edited::default(),
            Self::Mp4(track) => Edited::by(track),
        }
    }
}

/// The edit list of an MP4 track: which part of the track a player presents,
/// and when. The bytes of the track are all of its samples whatever it says,
/// so it is told, and what it moves is the time the sound is held against.
#[derive(Debug, Clone, Default)]
pub(super) struct Edited {
    /// The list itself, for a report; null where there is none.
    pub list: Value,
    /// How much later than its own times say the sound is heard, below 0
    /// earlier. `None` where the list does more than move it once, or moves it
    /// further than there is a number for, which is `far`.
    shift_ns: Option<i64>,
    far: bool,
    /// There is one, and it says something.
    any: bool,
    /// For how long a player puts the sound off, and how much of its
    /// beginning it leaves out.
    after_ns: i128,
    skipped_ns: i128,
    /// Where in the times of the track it stops, and how exactly that is
    /// known.
    until_ns: Option<(i128, i128)>,
}

/// `ticks` of which `timescale` are a second, in nanoseconds.
fn ns(ticks: i128, timescale: u32) -> i128 {
    ticks * SECOND / i128::from(timescale.max(1))
}

impl Edited {
    fn by(track: &mp4::Track) -> Self {
        let Some(edits) = &track.edits else {
            return Self::default();
        };
        let entries: Vec<Value> = edits
            .entries
            .iter()
            .map(|edit| {
                json!({
                    "duration": edit.duration,
                    "media_time": edit.media_time,
                    "rate": f64::from(edit.rate.cast_signed()) / 65536.0,
                })
            })
            .collect();
        let list = json!({
            "count": edits.count,
            "timescale": edits.timescale,
            "entries": entries,
        });
        let mut of = Self {
            list,
            any: edits.count > 0,
            ..Self::default()
        };
        // no more than an empty stretch and then the track
        let empty = edits.entries.iter().take_while(|e| e.media_time.is_none());
        let empty = empty.count();
        let after: i128 = edits.entries[..empty]
            .iter()
            .map(|edit| i128::from(edit.duration))
            .sum();
        let ([edit], true) = (
            &edits.entries[empty..],
            edits.count as usize == edits.entries.len(),
        ) else {
            return of;
        };
        let (Some(from), 0x1_0000) = (edit.media_time.filter(|&t| t >= 0), edit.rate) else {
            return of;
        };
        // durations are in ticks of the file, which has to say how long one is
        let timescale = match edits.timescale {
            Some(timescale) => timescale,
            None if after == 0 && edit.duration == 0 => 1,
            None => return of,
        };
        of.after_ns = ns(after, timescale);
        of.skipped_ns = ns(from.into(), track.timescale);
        of.shift_ns = (of.after_ns - of.skipped_ns).try_into().ok();
        of.far = of.shift_ns.is_none();
        // a file that goes on in fragments leaves the length open with 0
        of.until_ns = (edit.duration > 0).then(|| {
            let long = ns(edit.duration.into(), timescale);
            (of.skipped_ns + long, ns(1, timescale) + 1)
        });
        of
    }

    /// Why nothing can be measured by the times of the track, where there is a
    /// list that keeps it from being so.
    fn unread(&self) -> Option<Unmeasured> {
        let why = if self.far {
            Unmeasured::FarEdit
        } else {
            Unmeasured::EditList
        };
        (self.any && self.shift_ns.is_none()).then_some(why)
    }

    /// The time in nanoseconds a sample is heard at, whose own time is `time`
    /// in ticks; `None` where the list does not say it in one number.
    fn heard_at(&self, time: u64, timescale: u32) -> Option<i64> {
        let shift = if self.any { self.shift_ns? } else { 0 };
        (ns(time.into(), timescale) + i128::from(shift))
            .try_into()
            .ok()
    }

    /// The line a run says of the list, of a track whose samples begin at
    /// `first_ns` of its own times and end at `end_ns`, where those are known;
    /// none where a player presents the track as it is.
    fn said(&self, first_ns: Option<i128>, end_ns: Option<i128>) -> Option<String> {
        if !self.any {
            return None;
        }
        if self.unread().is_some() {
            let does = if self.far {
                "moves the sound by more than three centuries"
            } else {
                "does more than move the sound once"
            };
            return Some(format!(
                "warning: the edit list of the track is not applied, and it {does}, so nothing is \
                 said of where that lies beside the picture"
            ));
        }
        // the times of a track that goes on from another part begin later
        let first = self.skipped_ns - first_ns.unwrap_or(0);
        let left =
            self.until_ns.zip(end_ns).map_or(
                0,
                |((until, tick), end)| {
                    if end - until > tick { end - until } else { 0 }
                },
            );
        let does: Vec<String> = [
            ("puts the sound off by", self.after_ns),
            ("leaves out the first", first),
            ("leaves out the last", left),
        ]
        .iter()
        .filter(|(_, ns)| *ns > 0)
        .map(|(what, ns)| format!("{what} {:.6} s", *ns as f64 / SECOND as f64))
        .collect();
        (!does.is_empty()).then(|| {
            format!(
                "the edit list of the track is not applied, and every sample is given: a player \
                 {}",
                does.join(", ")
            )
        })
    }
}

/// What a reader has counted of its file.
#[derive(Debug, Clone)]
pub(super) enum Summary {
    Matroska(mkv::Summary),
    Mp4 {
        of: mp4::Summary,
        /// Where the first sample begins and the last one ends, in the times
        /// of the track.
        first_ns: Option<i128>,
        end_ns: Option<i128>,
    },
}

impl Summary {
    /// Before anything of `track` is read.
    pub fn of(track: &TrackSource) -> Self {
        match track {
            TrackSource::Matroska(_) => Self::Matroska(mkv::Summary::default()),
            TrackSource::Mp4(_) => Self::Mp4 {
                of: mp4::Summary::default(),
                first_ns: None,
                end_ns: None,
            },
        }
    }

    /// Adds what another reader of the file has counted. One of the two may
    /// have been told more of the file at the same place in it, and nothing
    /// that was seen is taken back.
    pub fn join(&mut self, other: Self) {
        match (self, other) {
            (Self::Matroska(all), Self::Matroska(of)) => {
                all.unknown_elements = all.unknown_elements.max(of.unknown_elements);
                all.stray_blocks = all.stray_blocks.max(of.stray_blocks);
                all.data_after_segment = all.data_after_segment.or(of.data_after_segment);
            }
            (
                Self::Mp4 {
                    of: all,
                    first_ns: first,
                    end_ns: end,
                },
                Self::Mp4 {
                    of,
                    first_ns,
                    end_ns,
                },
            ) => {
                all.unknown_boxes = all.unknown_boxes.max(of.unknown_boxes);
                all.tail = all.tail.take().or(of.tail);
                *first = first.or(first_ns);
                *end = (*end).max(end_ns);
            }
            // the readers of a track are of one kind
            _ => {}
        }
    }

    /// What is wrong with the file behind the end of the track, which is
    /// whole.
    pub fn tail(&self) -> Option<Error> {
        match self {
            Self::Matroska(_) => None,
            Self::Mp4 { of, .. } => of.tail.clone().map(Error::Mp4),
        }
    }

    /// What was passed over without a sign that it matters, a line each.
    pub fn warnings(&self) -> Vec<String> {
        let mut said = Vec::new();
        match self {
            Self::Matroska(of) => {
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
                        "warning: the Matroska file goes on after its end, at byte {offset}, and \
                         what is there was not read: it can be another file joined to this one"
                    ));
                }
            }
            Self::Mp4 { of, .. } => {
                if of.unknown_boxes > 0 {
                    said.push(format!(
                        "warning: {} boxes of a type an MP4 file does not have there were passed \
                         over; one can be a damaged fragment of this track",
                        of.unknown_boxes
                    ));
                }
            }
        }
        said
    }

    /// The line on the edit list `edited` of a track of which the `whole` was
    /// read, or a part.
    pub fn edits_said(&self, edited: &Edited, whole: bool) -> Option<String> {
        match self {
            Self::Matroska(_) => None,
            Self::Mp4 {
                first_ns, end_ns, ..
            } => edited.said(*first_ns, end_ns.filter(|_| whole)),
        }
    }

    /// Puts into `container`, of a report, what this kind of file alone has.
    pub fn put_into(&self, container: &mut Value, edited: &Edited) {
        match self {
            Self::Matroska(of) => {
                container["unknown_elements"] = json!(of.unknown_elements);
                container["stray_blocks"] = json!(of.stray_blocks);
                container["data_after_segment"] = json!(of.data_after_segment);
            }
            Self::Mp4 { of, .. } => {
                container["format"] = json!("MP4");
                container["unknown_boxes"] = json!(of.unknown_boxes);
                container["edits"] = edited.list.clone();
            }
        }
    }
}

/// The blocks that began and were not told of yet.
#[derive(Debug, Default)]
pub(super) struct Begun {
    pub marks: Vec<Mark>,
    /// The step their timestamps are written in.
    pub tick_ns: u64,
}

/// The bytes of a track, by the reader of either kind of file.
pub(super) trait Blocks: Send {
    /// The most that is asked for at a time: how many blocks can begin before
    /// the timestamps of them are looked at.
    const AT_ONCE: usize;

    /// Some bytes of the track; what begins in them is added to `begun`.
    fn read(&mut self, out: &mut [u8], begun: &mut Begun) -> io::Result<usize>;

    /// How far into the file the reader has come.
    fn input_offset(&self) -> u64;

    fn summary(&self) -> Summary;
}

impl<R: Read + Send> Blocks for mkv::TrackReader<R> {
    const AT_ONCE: usize = 64 << 10;

    fn read(&mut self, out: &mut [u8], begun: &mut Begun) -> io::Result<usize> {
        let Begun { marks, tick_ns } = begun;
        self.read_stamped(out, |stamp| {
            *tick_ns = stamp.tick_ns;
            // of blocks without a byte the last is the one that counts
            if marks.last().map(|of: &Mark| of.track_offset) == Some(stamp.track_offset) {
                marks.pop();
            }
            marks.push(Mark {
                track_offset: stamp.track_offset,
                offset: stamp.offset,
                timestamp_ns: stamp.timestamp_ns.and_then(|ns| ns.try_into().ok()),
                frames: stamp.frames,
            });
        })
    }

    fn input_offset(&self) -> u64 {
        self.input_offset()
    }

    fn summary(&self) -> Summary {
        Summary::Matroska(self.summary().clone())
    }
}

/// The track of an MP4 file, with its edit list.
pub(super) struct Edits<R> {
    pub reader: mp4::TrackReader<R>,
    pub edited: Edited,
}

impl<R: Read + Send> Blocks for Edits<R> {
    // a sample that is no damage has four bytes, so no mark is ever lost
    const AT_ONCE: usize = 4 * mp4::limits::MARKS;

    fn read(&mut self, out: &mut [u8], begun: &mut Begun) -> io::Result<usize> {
        let read = self.reader.read(out);
        for mark in self.reader.take_marks() {
            begun.tick_ns = 1_000_000_000_u64.div_ceil(mark.timescale.max(1).into());
            let heard = |time| self.edited.heard_at(time, mark.timescale);
            begun.marks.push(Mark {
                track_offset: mark.track_offset,
                offset: mark.input_offset,
                timestamp_ns: mark.time.and_then(heard),
                frames: 1,
            });
        }
        read
    }

    fn input_offset(&self) -> u64 {
        self.reader.input_offset()
    }

    fn summary(&self) -> Summary {
        let timing = self.reader.timing();
        Summary::Mp4 {
            of: self.reader.summary().clone(),
            first_ns: timing.first.map(|first| timing.ns(first)),
            end_ns: timing.end.map(|end| timing.ns(end)),
        }
    }
}
