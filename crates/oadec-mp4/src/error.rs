//! What can go wrong, told apart: an input that ended early, an input that
//! is damaged, one that is not for this reader, and a failing read.

use std::fmt;
use std::io;
use std::sync::Arc;

use crate::tracks::{TrackKey, Unsupported};

/// Why the input could not be opened, or why a track ends where it does.
/// Offsets count from where the input stood when it was handed over.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub enum Error {
    /// The input itself failed.
    Io {
        /// The offset that was to be read.
        offset: u64,
        /// What the input said.
        source: Arc<io::Error>,
    },
    /// The input does not begin with a box an MP4 file begins with.
    NotMp4,
    /// The input ends inside a box or before a sample that it states.
    Cut {
        /// Where the input ends.
        offset: u64,
    },
    /// The input breaks the format.
    Damaged {
        /// Where the box that does begins, or the sample.
        offset: u64,
        /// What is wrong with it.
        fault: Fault,
        /// The next read goes on, and no byte is lost: a sample is not what
        /// its size says. Otherwise the track ends here.
        resumes: bool,
    },
    /// `moov` comes after the media data, and the input cannot seek.
    MovieAfterMedia,
    /// The sample tables of the track are larger than
    /// [`limits::TABLES`](crate::limits::TABLES), and the input cannot seek.
    TablesTooLarge {
        /// Its `track_ID`.
        track: u32,
    },
    /// No track has this id and this codec.
    NoSuchTrack(TrackKey),
    /// The track is there and cannot be read.
    Unsupported {
        /// Its `track_ID`.
        track: u32,
        /// Why not.
        why: Unsupported,
    },
}

/// How an input breaks the format, or a limit of this reader.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Fault {
    /// A box size smaller than its own header, or none where there has to be
    /// one.
    Size,
    /// A box that goes on past the box it is in.
    PastParent,
    /// A box that ends before its fields do.
    Short,
    /// A box of a version whose fields are not known.
    Version,
    /// A table whose number of entries is not what its box holds.
    Count,
    /// A box twice that may be there once, outside of a track.
    Repeated,
    /// More metadata than [`limits::METADATA`](crate::limits::METADATA).
    MetadataTooLarge,
    /// No `moov`, or a fragment before it.
    NoMovie,
    /// A `moov` that is compressed.
    CompressedMovie,
    /// A `moov` that names other files instead of holding tracks.
    ReferenceMovie,
    /// More tracks than [`limits::TRACKS`](crate::limits::TRACKS).
    TooManyTracks,
    /// A track without an id, or with the id 0.
    TrackId,
    /// Two tracks of one id.
    TrackIdTwice,
    /// A `timescale` of 0 for the whole file.
    Timescale,
    /// Sample tables that contradict each other.
    SampleTables,
    /// A sample of no bytes.
    EmptySample,
    /// A sample larger than [`limits::SAMPLE`](crate::limits::SAMPLE).
    SampleTooLarge,
    /// A sample that is not in the media data.
    OutsideMedia,
    /// A sample that begins before the end of the one before it.
    Backwards,
    /// A fragment that stands before media data of what comes before it.
    Order,
    /// A `moof` larger than [`limits::FRAGMENT`](crate::limits::FRAGMENT).
    FragmentTooLarge,
    /// A fragment of a track that has no `trex`.
    NoDefaults,
    /// A fragment that says that it is empty and has samples.
    NotEmpty,
    /// A fragment of a sample entry the track does not have.
    SampleEntry,
    /// A track run with flags that may not be there together.
    Flags,
    /// A fragment that is encrypted.
    Encrypted,
    /// A sample whose size is not that of the frames in it.
    SampleSize,
    /// A TrueHD track whose first sample has no major sync.
    NoMajorSync,
}

impl fmt::Display for Fault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Size => "a box size that is not valid",
            Self::PastParent => "a box that goes on past the box it is in",
            Self::Short => "a box that ends before its fields do",
            Self::Version => "a box of a version that is not known",
            Self::Count => "a table whose number of entries is not what its box holds",
            Self::Repeated => "a box that may be there once and is there twice",
            Self::MetadataTooLarge => "more metadata than the 8 MiB that are read",
            Self::NoMovie => "no list of tracks before it",
            Self::CompressedMovie => "a compressed list of tracks, which is not read",
            Self::ReferenceMovie => "a list of other files instead of tracks",
            Self::TooManyTracks => "more than 256 tracks",
            Self::TrackId => "a track without an id",
            Self::TrackIdTwice => "two tracks of the same id",
            Self::Timescale => "a timescale of 0",
            Self::SampleTables => "sample tables that contradict each other",
            Self::EmptySample => "a sample of no bytes",
            Self::SampleTooLarge => "a sample of more than 16 MiB",
            Self::OutsideMedia => "a sample that is not in the media data",
            Self::Backwards => "a sample that begins before the end of the one before it",
            Self::Order => "a fragment before the media data of what comes before it",
            Self::FragmentTooLarge => "a fragment header of more than 8 MiB",
            Self::NoDefaults => "a fragment of a track that is not said to have any",
            Self::NotEmpty => "a fragment that says it is empty and has samples",
            Self::SampleEntry => "a fragment of a sample entry the track does not have",
            Self::Flags => "a fragment with flags that may not be there together",
            Self::Encrypted => "a fragment that is encrypted",
            Self::SampleSize => "a sample whose size is not that of the frames in it",
            Self::NoMajorSync => "a TrueHD track that does not begin with a major sync",
        })
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io { offset, source } => {
                write!(f, "reading the MP4 input at byte {offset}: {source}")
            }
            Self::NotMp4 => f.write_str("the input is not an MP4 file"),
            Self::Cut { offset } => write!(
                f,
                "the MP4 input is cut: it ends at byte {offset}, before the end of what it \
                 states"
            ),
            Self::Damaged { offset, fault, .. } => {
                write!(f, "the MP4 input is damaged at byte {offset}: {fault}")
            }
            Self::MovieAfterMedia => f.write_str(
                "the list of tracks comes after the media data, which a pipe cannot go back \
                 for: give the file by its name",
            ),
            Self::TablesTooLarge { track } => write!(
                f,
                "the sample tables of track {track} are larger than the 16 MiB that are held of \
                 a pipe: give the file by its name"
            ),
            Self::NoSuchTrack(key) => write!(f, "there is no track {key}"),
            Self::Unsupported { track, why } => write!(f, "track {track} cannot be read: {why}"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io { source, .. } => Some(source.as_ref()),
            _ => None,
        }
    }
}

impl Error {
    /// The error a [`TrackReader`](crate::TrackReader) gave through
    /// [`std::io::Read`], if `error` is one.
    #[must_use]
    pub fn of(error: &io::Error) -> Option<&Self> {
        error.get_ref()?.downcast_ref()
    }

    pub(crate) fn damaged(offset: u64, fault: Fault) -> Self {
        Self::Damaged {
            offset,
            fault,
            resumes: false,
        }
    }
}

impl From<Error> for io::Error {
    fn from(error: Error) -> Self {
        let kind = match &error {
            Error::Io { source, .. } => source.kind(),
            Error::Cut { .. } => io::ErrorKind::UnexpectedEof,
            Error::NotMp4 | Error::Damaged { .. } => io::ErrorKind::InvalidData,
            Error::MovieAfterMedia | Error::TablesTooLarge { .. } | Error::Unsupported { .. } => {
                io::ErrorKind::Unsupported
            }
            Error::NoSuchTrack(_) => io::ErrorKind::InvalidInput,
        };
        Self::new(kind, error)
    }
}
