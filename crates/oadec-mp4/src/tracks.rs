//! What is in the file, and which of it can be read.

use std::fmt;

use crate::boxes::Kind;

/// The codecs that are read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Codec {
    /// `mlpa`: TrueHD, or MLP.
    TrueHd,
    /// `ac-3`.
    Ac3,
    /// `ec-3`.
    Eac3,
}

impl Codec {
    pub(crate) fn of(kind: Kind) -> Option<Self> {
        match &kind {
            b"mlpa" => Some(Self::TrueHd),
            b"ac-3" => Some(Self::Ac3),
            b"ec-3" => Some(Self::Eac3),
            _ => None,
        }
    }
}

/// The `handler_type` of a track.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum TrackKind {
    /// `vide`.
    Video,
    /// `soun`.
    Audio,
    /// `subt`, `text`, `sbtl` or `clcp`.
    Subtitle,
    /// Any other, by its four characters; zeros when the track states none.
    Other([u8; 4]),
}

/// Why a track cannot be read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Unsupported {
    /// It is not an audio track.
    NotAudio,
    /// It is of another codec.
    Codec,
    /// It is encrypted, or a part of it can be. No key is looked for.
    Encrypted,
    /// It has sample entries of more than one codec.
    Mixed,
    /// Its sample entries are damaged, or there are none.
    SampleEntry,
    /// It has more sample entries or data references than
    /// [`limits::ENTRIES`](crate::limits::ENTRIES).
    TooManyEntries,
    /// Its samples are in another file. That is not opened.
    External,
    /// Its `timescale` is 0, or it has none.
    Timescale,
    /// One of the tables that say where its samples are is missing.
    NoTables,
    /// A box that may be in its `trak` once is there twice. Which of the two
    /// is meant is not known.
    Repeated,
}

impl fmt::Display for Unsupported {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::NotAudio => "it is not an audio track",
            Self::Codec => "its codec is not TrueHD, AC-3 or E-AC-3",
            Self::Encrypted => "it is encrypted",
            Self::Mixed => "it has sample entries of more than one codec",
            Self::SampleEntry => "it has no sample entry, or one that is damaged",
            Self::TooManyEntries => "it has more than 64 sample entries or data references",
            Self::External => "its samples are in another file",
            Self::Timescale => "its timescale is 0",
            Self::NoTables => "one of its sample tables is missing",
            Self::Repeated => "it has a box twice that may be there once",
        })
    }
}

/// What names a track: its id, and its codec so that a file opened again is
/// found to hold the same track and not another of that id.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TrackKey {
    /// `track_ID`.
    pub id: u32,
    /// The codec, when it is one that is read.
    pub codec: Option<Codec>,
}

impl fmt::Display for TrackKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.codec {
            Some(codec) => write!(f, "{} ({codec:?})", self.id),
            None => write!(f, "{}", self.id),
        }
    }
}

/// An entry of an edit list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Edit {
    /// How long it is, in ticks of [`Edits::timescale`].
    pub duration: u64,
    /// The time in the track it begins at, in ticks of [`Track::timescale`];
    /// `None` for one that is empty and only puts off what follows.
    pub media_time: Option<i64>,
    /// `media_rate`, as 16.16 fixed point; 0x10000 is the usual speed.
    pub rate: u32,
}

/// The edit list of a track (`elst`): which part of it a player presents,
/// and when. It is told and not applied: the bytes of a track are all of its
/// samples.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct Edits {
    /// How many entries it has.
    pub count: u32,
    /// The first [`limits::EDITS`](crate::limits::EDITS) of them.
    pub entries: Vec<Edit>,
    /// The ticks of a second of the file, in which durations are; `None`
    /// where the file states none.
    pub timescale: Option<u32>,
}

/// A `trak`. The strings are the file's own and may hold anything, control
/// characters included: quote them before a terminal sees them.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct Track {
    /// `track_ID`.
    pub id: u32,
    /// `handler_type`.
    pub kind: TrackKind,
    /// `elng` where there is one, otherwise the language of `mdhd`; `und`
    /// where that is none.
    pub language: String,
    /// The name of `hdlr`, up to [`limits::NAME`](crate::limits::NAME). Many
    /// writers put the same one everywhere.
    pub name: Option<String>,
    /// The four characters of the first sample entry.
    pub codec_id: String,
    /// The codec, when it is one that is read.
    pub codec: Option<Codec>,
    /// The `track_enabled` flag.
    pub enabled: bool,
    /// The ticks of a second of the track.
    pub timescale: u32,
    /// The edit list, where there is one.
    pub edits: Option<Edits>,
    /// Why the track cannot be read; `None` when it can.
    pub unsupported: Option<Unsupported>,
    /// How many sample entries there are.
    pub(crate) entries: u32,
}

impl Track {
    /// What [`Demux::select`](crate::Demux::select) takes.
    #[must_use]
    pub fn key(&self) -> TrackKey {
        TrackKey {
            id: self.id,
            codec: self.codec,
        }
    }
}
