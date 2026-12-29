//! `Tracks`: what is in the file, which of it can be read, and what has to
//! be put back before each frame.

use std::fmt;

use crate::ebml::{Element, Home, id};
use crate::error::{Error, Fault};
use crate::limits;

/// The codecs that are read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Codec {
    /// `A_TRUEHD`.
    TrueHd,
    /// `A_AC3`.
    Ac3,
    /// `A_EAC3`.
    Eac3,
}

/// `TrackType`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum TrackKind {
    /// Type 1.
    Video,
    /// Type 2.
    Audio,
    /// Type 17.
    Subtitle,
    /// Any other, by its number; 0 when the track states none.
    Other(u64),
}

/// Why a track cannot be read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Unsupported {
    /// It is not an audio track.
    NotAudio,
    /// It is of another codec.
    Codec,
    /// It is encrypted. No key is looked for.
    Encrypted,
    /// It is compressed, by this `ContentCompAlgo`: 0 is zlib, 1 bzlib and 2
    /// lzo1x.
    Compressed(u64),
    /// It has been transformed in a way that is not undone, twice for
    /// example.
    Encoding,
    /// More than [`limits::STRIPPED`] bytes are stripped from each frame.
    StrippedTooLong,
    /// Its `CodecPrivate` is larger than [`limits::CODEC_PRIVATE`].
    CodecPrivateTooLarge,
    /// Its `TrackTimestampScale` is not a number above 0.
    TimestampScale,
    /// An element that may be in its `TrackEntry` once, or in one of those
    /// inside it, is there twice. Which of the two is meant is not known.
    Repeated,
}

impl fmt::Display for Unsupported {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotAudio => f.write_str("it is not an audio track"),
            Self::Codec => f.write_str("its codec is not TrueHD, AC-3 or E-AC-3"),
            Self::Encrypted => f.write_str("it is encrypted"),
            Self::Compressed(0) => f.write_str("it is compressed (zlib)"),
            Self::Compressed(1) => f.write_str("it is compressed (bzlib)"),
            Self::Compressed(2) => f.write_str("it is compressed (lzo1x)"),
            Self::Compressed(algo) => write!(f, "it is compressed (algorithm {algo})"),
            Self::Encoding => f.write_str("it has a content encoding that is not undone"),
            Self::StrippedTooLong => {
                f.write_str("more than 4 KiB have been stripped from each of its frames")
            }
            Self::CodecPrivateTooLarge => f.write_str("its codec data are larger than 256 KiB"),
            Self::TimestampScale => f.write_str("its timestamp scale is not a number above 0"),
            Self::Repeated => f.write_str("its entry has an element twice that may be there once"),
        }
    }
}

/// What names a track: its number, and its UID so that a file opened again
/// is found to hold the same track and not another of that number.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TrackKey {
    /// `TrackNumber`.
    pub number: u64,
    /// `TrackUID`.
    pub uid: Option<u64>,
}

impl fmt::Display for TrackKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.uid {
            Some(uid) => write!(f, "{} (UID {uid})", self.number),
            None => write!(f, "{}", self.number),
        }
    }
}

/// A `TrackEntry`. The strings are the file's own and may hold anything,
/// control characters included: quote them before a terminal sees them.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct Track {
    /// `TrackNumber`, by which blocks name their track. It is neither the
    /// place in the list nor the id `mkvextract` counts by.
    pub number: u64,
    /// `TrackUID`; `None` where the file states none, or 0.
    pub uid: Option<u64>,
    /// `TrackType`.
    pub kind: TrackKind,
    /// `LanguageBCP47` where there is one, otherwise `Language`, whose
    /// default is `eng`.
    pub language: String,
    /// `Name`.
    pub name: Option<String>,
    /// `CodecID` as the file has it.
    pub codec_id: String,
    /// The codec, when it is one that is read.
    pub codec: Option<Codec>,
    /// `FlagDefault`.
    pub default: bool,
    /// `FlagEnabled`.
    pub enabled: bool,
    /// `CodecDelay`, in nanoseconds: what is taken off every timestamp.
    pub codec_delay_ns: u64,
    /// `DefaultDuration`, the nanoseconds of a frame.
    pub default_duration_ns: Option<u64>,
    /// Why the track cannot be read; `None` when it can.
    pub unsupported: Option<Unsupported>,
    /// `TrackTimestampScale`.
    pub(crate) timestamp_scale: f64,
    /// What header stripping took from each frame.
    pub(crate) stripped: Vec<u8>,
}

impl Track {
    /// What [`Demux::select`](crate::Demux::select) takes.
    #[must_use]
    pub fn key(&self) -> TrackKey {
        TrackKey {
            number: self.number,
            uid: self.uid,
        }
    }
}

/// The tracks of a `Tracks` element.
pub(crate) fn tracks(element: &Element<'_>) -> Result<Vec<Track>, Error> {
    let mut tracks: Vec<Track> = Vec::new();
    for entry in element.children(Home::Tracks) {
        let entry = entry?;
        if entry.id != id::TRACK_ENTRY {
            continue;
        }
        if tracks.len() == limits::TRACKS {
            return Err(Error::damaged(entry.at, Fault::TooManyTracks));
        }
        let track = track(&entry)?;
        if tracks.iter().any(|t| t.number == track.number) {
            return Err(Error::damaged(entry.at, Fault::TrackNumberTwice));
        }
        tracks.push(track);
    }
    Ok(tracks)
}

fn track(entry: &Element<'_>) -> Result<Track, Error> {
    let mut number = 0;
    let mut uid = 0;
    let mut kind = 0;
    let mut language = None;
    let mut bcp47 = None;
    let mut name = None;
    let mut codec_id = String::new();
    let mut default = true;
    let mut enabled = true;
    let mut codec_delay_ns = 0;
    let mut default_duration_ns = None;
    let mut timestamp_scale = 1.0;
    let mut private = 0;
    let mut encodings = Ok(Vec::new());
    let mut repeated = false;
    for child in entry.children(Home::TrackEntry) {
        let child = child?;
        repeated |= child.again;
        match child.id {
            id::TRACK_NUMBER => number = child.uint()?.unwrap_or(0),
            id::TRACK_UID => uid = child.uint()?.unwrap_or(0),
            id::TRACK_TYPE => kind = child.uint()?.unwrap_or(0),
            id::FLAG_DEFAULT => default = child.uint()? != Some(0),
            id::FLAG_ENABLED => enabled = child.uint()? != Some(0),
            id::DEFAULT_DURATION => default_duration_ns = child.uint()?.filter(|&ns| ns != 0),
            id::TRACK_TIMESTAMP_SCALE => timestamp_scale = child.float()?.unwrap_or(1.0),
            id::CODEC_DELAY => codec_delay_ns = child.uint()?.unwrap_or(0),
            id::NAME => name = Some(child.string()),
            // empty stands for the default
            id::LANGUAGE if child.data.is_empty() => {}
            id::LANGUAGE => language = Some(child.string()),
            id::LANGUAGE_BCP47 => bcp47 = Some(child.string()),
            id::CODEC_ID => codec_id = child.string(),
            id::CODEC_PRIVATE => private = child.data.len(),
            id::ENCODINGS => encodings = stripped(&child)?,
            _ => {}
        }
    }
    if number == 0 {
        return Err(Error::damaged(entry.at, Fault::TrackNumber));
    }
    let kind = match kind {
        1 => TrackKind::Video,
        2 => TrackKind::Audio,
        17 => TrackKind::Subtitle,
        other => TrackKind::Other(other),
    };
    let codec = match codec_id.as_str() {
        "A_TRUEHD" => Some(Codec::TrueHd),
        "A_AC3" => Some(Codec::Ac3),
        "A_EAC3" => Some(Codec::Eac3),
        _ => None,
    };
    // what a track is comes before what is wrong with it
    let unsupported = if kind != TrackKind::Audio {
        Some(Unsupported::NotAudio)
    } else if codec.is_none() {
        Some(Unsupported::Codec)
    } else if repeated {
        Some(Unsupported::Repeated)
    } else if let Err(why) = encodings {
        Some(why)
    } else if private > limits::CODEC_PRIVATE {
        Some(Unsupported::CodecPrivateTooLarge)
    } else if !(timestamp_scale.is_finite() && timestamp_scale > 0.0) {
        Some(Unsupported::TimestampScale)
    } else {
        None
    };
    Ok(Track {
        number,
        uid: (uid != 0).then_some(uid),
        kind,
        language: bcp47.or(language).unwrap_or_else(|| "eng".into()),
        name,
        codec_id,
        codec,
        default,
        enabled,
        codec_delay_ns,
        default_duration_ns,
        unsupported,
        timestamp_scale,
        stripped: encodings.unwrap_or_default(),
    })
}

/// What the `ContentEncodings` of a track stripped from each of its frames.
/// The outer error is damage; the inner one is an encoding that is not
/// undone, which is no matter unless this is the track to read.
fn stripped(element: &Element<'_>) -> Result<Result<Vec<u8>, Unsupported>, Error> {
    let mut stripped: Option<&[u8]> = None;
    let mut refused = None;
    for encoding in element.children(Home::Encodings) {
        let encoding = encoding?;
        if encoding.id != id::ENCODING {
            continue;
        }
        let (mut scope, mut kind) = (1, 0);
        let (mut algo, mut settings) = (0, &[][..]);
        let mut repeated = false;
        for child in encoding.children(Home::Encoding) {
            let child = child?;
            repeated |= child.again;
            match child.id {
                id::ENCODING_SCOPE => scope = child.uint()?.unwrap_or(1),
                id::ENCODING_TYPE => kind = child.uint()?.unwrap_or(0),
                id::COMPRESSION => {
                    for setting in child.children(Home::Compression) {
                        let setting = setting?;
                        repeated |= setting.again;
                        match setting.id {
                            id::COMP_ALGO => algo = setting.uint()?.unwrap_or(0),
                            id::COMP_SETTINGS => settings = setting.data,
                            _ => {}
                        }
                    }
                }
                _ => {}
            }
        }
        let why = match (kind, scope) {
            _ if repeated => Some(Unsupported::Repeated),
            (1, _) => Some(Unsupported::Encrypted),
            // CodecPrivate alone, which is not used
            (0, 2) => None,
            (0, 1 | 3) if algo != 3 => Some(Unsupported::Compressed(algo)),
            // The standard has an order for two, and the readers there are
            // do not keep to it: which bytes go first is anyone's guess.
            (0, 1 | 3) => stripped.replace(settings).map(|_| Unsupported::Encoding),
            _ => Some(Unsupported::Encoding),
        };
        refused = refused.or(why);
    }
    let stripped = stripped.unwrap_or_default();
    Ok(match refused {
        Some(why) => Err(why),
        None if stripped.len() > limits::STRIPPED => Err(Unsupported::StrippedTooLong),
        None => Ok(stripped.to_vec()),
    })
}
