//! Dolby TrueHD (MLP) bitstream parser and decoder with the 16-channel object presentation.
//!
//! Part of the `oadec` object-audio decoder engine.
//!
//! The crate is layered: [`extract`] frames access units out of a byte stream,
//! [`au`] reads the framing of one access unit (header, [`sync`], directory,
//! [`extra`] data), and the substream layer ([`segment`], [`block`], [`restart`],
//! [`matrix`], [`filter`], [`huffman`]) parses the segments against a persistent
//! [`state`].

pub mod au;
pub mod block;
pub mod buffer;
pub mod census;
pub mod channel;
pub mod damage;
pub mod decoder;
pub mod diag;
pub mod disc;
pub mod dither;
pub mod error;
pub mod extra;
pub mod extract;
pub mod filter;
pub mod huffman;
pub mod matrix;
pub mod multi;
pub mod presentation;
pub mod repair;
pub mod restart;
pub mod rules;
pub mod segment;
pub mod state;
pub mod sync;
pub mod timing;

#[cfg(test)]
pub(crate) mod testutil;

pub use au::{AccessUnit, AuHeader, DirectoryEntry, StreamConfig};
pub use block::{Block, BlockHeader, ChannelParams, SampleBuffer};
pub use census::Census;
pub use channel::{
    ChannelLabel, ChannelMeaning, ExtraChannelMeaning, IsfChannel, IsfFormat, sixteen_channel_isf,
};
pub use decoder::{
    ConfigChange, DecodeStats, Decoded, Decoder, Following, OnConfigChange, Section, Strict,
};
pub use diag::{Finding, Location, RuleTally, Severity, Tally};
pub use error::{Error, Result};
pub use extra::{ExtraData, ExtraKind};
pub use extract::{ExtractStats, Extractor, Gap, Unit};
pub use filter::{FilterCoeffs, FilterKind};
pub use matrix::Matrixing;
pub use multi::{MultiDecoded, MultiDecoder, PresentationOut, StrictDecoded};
pub use presentation::{MAX_PRESENTATIONS, PresentationKind, PresentationMap};
pub use repair::{Repaired, Repairer, repair_stream};
pub use restart::RestartHeader;
pub use rules::{Provenance, RuleId, RuleInfo};
pub use segment::{Segment, Terminator};
pub use state::{ParserState, SubstreamState};
pub use sync::{FormatInfo, MajorSync};
pub use timing::{Branch, BranchConditions, RestartTiming, StreamTiming, TimingModel};
