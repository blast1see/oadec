//! Reads one audio track out of a Matroska file.
//!
//! [`Demux::probe`] reads the head of the input and lists its tracks;
//! [`Demux::select`] turns it into a [`TrackReader`], a [`std::io::Read`] of
//! the bytes of that track and of nothing else: the elementary stream, with
//! the block structure, the lacing and a stripped header taken away. It is
//! what a TrueHD, AC-3 or E-AC-3 decoder reads from a raw file.
//!
//! This is not a general Matroska library. It reads three codecs, undoes one
//! content encoding (header stripping), and never holds a cluster, a block or
//! an index in memory. The input is not trusted: every length is checked
//! against the element around it before it is used, no buffer is sized by a
//! length the file states, nothing here recurses, and [`limits`] bounds the
//! rest. It is written from RFC 8794 (EBML) and RFC 9559 (Matroska), and
//! `docs/matroska.md` says what it does where a file breaks them.
//!
//! ```no_run
//! # fn main() -> Result<(), Box<dyn std::error::Error>> {
//! use std::io::Read;
//!
//! let demux = oadec_mkv::Demux::probe_seekable(std::fs::File::open("film.mkv")?)?;
//! let track = demux.tracks().iter().find(|t| t.unsupported.is_none());
//! let key = track.ok_or("no track to read")?.key();
//! let mut stream = Vec::new();
//! demux.select(key)?.read_to_end(&mut stream)?;
//! # Ok(())
//! # }
//! ```

mod demux;
mod ebml;
mod error;
mod input;
mod reader;
mod timing;
mod tracks;

pub use demux::Demux;
pub use error::{Error, Fault};
pub use reader::{Ending, Summary, TrackReader};
pub use timing::{Anomaly, AnomalyKind, Stamp, Timing};
pub use tracks::{Codec, Track, TrackKey, TrackKind, Unsupported};

/// The four bytes a Matroska file begins with: the id of its EBML header.
pub const SIGNATURE: [u8; 4] = [0x1a, 0x45, 0xdf, 0xa3];

/// What a file may ask of the reader. The nesting needs no number here: the
/// deepest element that is read is the seventh level (`Segment` to
/// `ContentCompSettings`), each level is a place in the code and not a call
/// of itself, and an element that is not where the format has it is refused.
pub mod limits {
    /// The bytes of the EBML header, `Info` and `Tracks` together. Only these
    /// and a [`SEEK_HEAD`] are read into memory.
    pub const METADATA: u64 = 8 << 20;
    /// `TrackEntry` elements.
    pub const TRACKS: usize = 256;
    /// `CodecPrivate` of a track that is to be read. It is not used, and one
    /// this large is not that of an audio codec.
    pub const CODEC_PRIVATE: usize = 256 << 10;
    /// The bytes header stripping puts back before each frame.
    pub const STRIPPED: usize = 4 << 10;
    /// How many times the bytes a block holds of a frame are put back before
    /// it. A frame with less in it is damage: a track is never more than
    /// nine times what the file holds of it.
    pub const STRIPPED_RATIO: u64 = 8;
    /// One block of the track that is read, its header included. It is
    /// passed on as it arrives and not collected.
    pub const BLOCK: u64 = 16 << 20;
    /// A `SeekHead` that is followed. A larger one is passed over.
    pub const SEEK_HEAD: u64 = 64 << 10;
    /// Places a `SeekHead` names that are visited.
    pub const SEEKS: usize = 16;
    /// How many `SeekHead`s may stand between the head of the file and
    /// `Tracks`.
    pub const SEEK_LEVELS: u8 = 2;
    /// Timestamp anomalies that are kept one by one; all are counted.
    pub const ANOMALIES: usize = 256;
    /// The read buffer, the one buffer a track is read through.
    pub const BUFFER: usize = 64 << 10;
}
