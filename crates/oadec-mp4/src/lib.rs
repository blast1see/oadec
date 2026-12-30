//! Reads one audio track out of an MP4 file.
//!
//! [`Demux::probe`] reads the head of the input and lists its tracks;
//! [`Demux::select`] turns it into a [`TrackReader`], a [`std::io::Read`] of
//! the bytes of that track and of nothing else: the elementary stream, one
//! sample after another. It is what a TrueHD, AC-3 or E-AC-3 decoder reads
//! from a raw file.
//!
//! This is not a general MP4 library. It reads three codecs, plain files and
//! fragmented ones, and never holds media data or, of a file that seeks, a
//! sample table in memory. The input is not trusted: every size is checked
//! against the box around it before it is used, memory is taken as the bytes
//! for it arrive, nothing here recurses, and [`limits`] bounds the rest. The
//! boxes are those of ISO/IEC 14496-12, the samples those of annex F of ETSI
//! TS 102 366, and `docs/mp4.md` says what is done where a file breaks them.
//!
//! ```no_run
//! # fn main() -> Result<(), Box<dyn std::error::Error>> {
//! use std::io::Read;
//!
//! let demux = oadec_mp4::Demux::probe_seekable(std::fs::File::open("film.mp4")?)?;
//! let track = demux.tracks().iter().find(|t| t.unsupported.is_none());
//! let key = track.ok_or("no track to read")?.key();
//! let mut stream = Vec::new();
//! demux.select(key)?.read_to_end(&mut stream)?;
//! # Ok(())
//! # }
//! ```

mod boxes;
mod demux;
mod error;
mod fragments;
mod frames;
mod input;
mod movie;
mod reader;
mod tables;
mod timing;
mod tracks;

pub use boxes::{SIGNATURE, is_mp4};
pub use demux::Demux;
pub use error::{Error, Fault};
pub use reader::{Ending, Summary, TrackReader};
pub use timing::{Anomaly, AnomalyKind, Mark, Timing};
pub use tracks::{Codec, Edit, Edits, Track, TrackKey, TrackKind, Unsupported};

/// What a file may ask of the reader. The nesting needs no number here: the
/// deepest box that is read is at the eighth level (`moov` to what is in a
/// sample entry), each level is a place in the code and not a call of
/// itself.
pub mod limits {
    /// The bytes of `moov` that are read into memory: all that is read of it
    /// but the sample tables.
    pub const METADATA: u64 = 8 << 20;
    /// The bytes of sample tables that are held of an input that cannot
    /// seek, of all audio tracks together.
    pub const TABLES: u64 = 16 << 20;
    /// One `moof`, which is read into memory.
    pub const FRAGMENT: u64 = 8 << 20;
    /// `trak` boxes, and `trex` boxes.
    pub const TRACKS: usize = 256;
    /// Entries of the `stsd` and of the `dref` of a track that is to be read.
    pub const ENTRIES: usize = 64;
    /// One sample. It is passed on as it arrives and not collected.
    pub const SAMPLE: u32 = 16 << 20;
    /// The bytes of a track's name, as they are given.
    pub const NAME: usize = 4 << 10;
    /// The bytes of the language of `elng`, a tag of BCP 47.
    pub const LANGUAGE: usize = 256;
    /// Entries of an edit list that are kept; all are counted.
    pub const EDITS: usize = 64;
    /// Timestamp anomalies that are kept one by one; all are counted.
    pub const ANOMALIES: usize = 256;
    /// Timestamp marks that wait to be taken.
    pub const MARKS: usize = 4096;
    /// The read buffer, the one buffer a track is read through.
    pub const BUFFER: usize = 64 << 10;
    /// The part of a table of sizes or of offsets that is read at a time.
    pub const PAGE: usize = 64 << 10;
    /// The bytes of a box that have to be there before memory is set aside
    /// for all of it.
    pub const AHEAD: usize = 512 << 10;
    /// The part of a table of runs that is read at a time.
    pub const SMALL_PAGE: usize = 16 << 10;
}
