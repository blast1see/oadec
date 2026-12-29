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
    /// The input does not begin with an EBML header.
    NotMatroska,
    /// The input ends inside an element whose size says that it goes on.
    Cut {
        /// Where the input ends.
        offset: u64,
    },
    /// The input breaks the format.
    Damaged {
        /// Where the element that does begins.
        offset: u64,
        /// What is wrong with it.
        fault: Fault,
        /// The next read goes on behind the damage, which has cost the bytes
        /// of a block or the rest of a cluster. Otherwise the track ends here.
        resumes: bool,
    },
    /// `Tracks` comes after the first cluster, and the input cannot seek.
    TracksAfterClusters,
    /// No track has this number and this UID.
    NoSuchTrack(TrackKey),
    /// The track is there and cannot be read.
    Unsupported {
        /// Its `TrackNumber`.
        track: u64,
        /// Why not.
        why: Unsupported,
    },
}

/// How an input breaks the format, or a limit of this reader.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Fault {
    /// An element id that is none.
    Id,
    /// An element size of more than eight bytes.
    Size,
    /// An element that goes on past the element it is in.
    PastParent,
    /// An unknown size, which only `Segment` and `Cluster` may have.
    UnknownSize,
    /// An element inside one it does not belong in.
    Misplaced,
    /// A number that is longer than eight bytes, or a float that is not four
    /// or eight.
    Value,
    /// An EBML header that asks for a reader of another kind.
    Header,
    /// More metadata than [`limits::METADATA`](crate::limits::METADATA).
    MetadataTooLarge,
    /// No `Tracks`, or none where a `SeekHead` says it is.
    NoTracks,
    /// More tracks than [`limits::TRACKS`](crate::limits::TRACKS).
    TooManyTracks,
    /// A track without a number, or with the number 0.
    TrackNumber,
    /// Two tracks of one number.
    TrackNumberTwice,
    /// A `TimestampScale` of 0.
    TimestampScale,
    /// A block that ends inside its own header.
    BlockHeader,
    /// A block larger than [`limits::BLOCK`](crate::limits::BLOCK).
    BlockTooLarge,
    /// Laces whose sizes do not add up to their block.
    Lacing,
    /// A frame with less in it than one byte for each
    /// [`limits::STRIPPED_RATIO`](crate::limits::STRIPPED_RATIO) of the
    /// header stripped from it.
    StrippedFrame,
    /// A second element of a kind that may occur once, outside of a track.
    Repeated,
}

impl fmt::Display for Fault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Id => "an element id that is not valid",
            Self::Size => "an element size that is not valid",
            Self::PastParent => "an element that goes on past the element it is in",
            Self::UnknownSize => "an unknown size on an element that has to state one",
            Self::Misplaced => "an element inside one it does not belong in",
            Self::Value => "a number of a size no number has",
            Self::Header => "an EBML header that asks for another kind of reader",
            Self::MetadataTooLarge => "more metadata than the 8 MiB that are read",
            Self::NoTracks => "no list of tracks",
            Self::TooManyTracks => "more than 256 tracks",
            Self::TrackNumber => "a track without a number",
            Self::TrackNumberTwice => "two tracks of the same number",
            Self::TimestampScale => "a timestamp scale of 0",
            Self::BlockHeader => "a block that ends inside its header",
            Self::BlockTooLarge => "a block of more than 16 MiB",
            Self::Lacing => "frame sizes that do not add up to their block",
            Self::StrippedFrame => "a frame of less than an eighth of the header stripped from it",
            Self::Repeated => "an element that may be there once and is there twice",
        })
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io { offset, source } => {
                write!(f, "reading the Matroska input at byte {offset}: {source}")
            }
            Self::NotMatroska => f.write_str("the input is not a Matroska file"),
            Self::Cut { offset } => {
                write!(
                    f,
                    "the Matroska input is cut: it ends at byte {offset}, inside an element"
                )
            }
            Self::Damaged { offset, fault, .. } => {
                write!(f, "the Matroska input is damaged at byte {offset}: {fault}")
            }
            Self::TracksAfterClusters => f.write_str(
                "the list of tracks comes after the media data, which a pipe cannot go back \
                 for: give the file by its name",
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
            Error::NotMatroska | Error::Damaged { .. } => io::ErrorKind::InvalidData,
            Error::TracksAfterClusters | Error::Unsupported { .. } => io::ErrorKind::Unsupported,
            Error::NoSuchTrack(_) => io::ErrorKind::InvalidInput,
        };
        Self::new(kind, error)
    }
}
