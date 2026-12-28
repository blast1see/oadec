//! The engine of `oadec`: what reads a Dolby TrueHD, MLP, AC-3 or E-AC-3
//! stream, says what it declares, checks it, and decodes it to samples or to
//! its object programme.
//!
//! The codecs are crates of their own (`oadec-truehd`, `oadec-eac3`,
//! `oadec-joc`, `oadec-emdf`, `oadec-spatial`). This is what runs them over a
//! whole stream: the walks, the reports, the verdict a delivery ends with and
//! the files an object output is.
//!
//! There are two doors. The calls at the root of the crate, [`probe`],
//! [`fn@verify`], [`fn@decode`], [`decode_objects`] and [`metadata`], are for a
//! caller that is not the command line: one shape whatever the stream, and
//! an [`Error`] that says which kind of thing went wrong. [`api`] is what
//! they stand on, the commands as calls: family by family the report a
//! command prints, and what it refuses in the words the command says.
//! [`stream`] decodes a stream as its bytes arrive, reading it once, for a
//! caller that has a pipe or a socket and not a file; [`pipeline`] is how the
//! reports of such a stream (`api::info_from` and the calls beside it) read it
//! once.
//!
//! ```
//! use oadec_engine::Error;
//! use oadec_engine::api::Source;
//!
//! // zeros are no stream, and the call says so by the kind of its error
//! let source = Source::memory("zeros", vec![0u8; 1 << 16]);
//! match oadec_engine::probe(&source) {
//!     Ok(probe) => panic!("a stream of {}", probe.format),
//!     Err(Error::NoStream(e)) => assert_eq!(
//!         e.to_string(),
//!         "no TrueHD access unit or E-AC-3 syncframe found in zeros"
//!     ),
//!     Err(e) => panic!("{e}"),
//! }
//! ```
//!
//! Nothing here knows of a command line, and nothing here prints. A report
//! is a value; the text of one is written to the writer its caller hands
//! over, and how far a walk has got is told to the watcher of its source.
//! The command line (`oadec-cli`) is one caller: it parses arguments, hands
//! over stdout and stderr, and draws the line on the terminal.

// the `verify --json` report is one big `json!` literal
#![recursion_limit = "256"]
// What a call finds is a value, and where it is written is the caller's: no
// function here prints, and none is allowed to.
#![deny(clippy::print_stdout, clippy::print_stderr)]
// Whatever a call takes or hands back, its caller can write the type of.
#![warn(unnameable_types)]

pub mod api;
mod behind;
pub mod burst;
mod calls;
pub mod census;
pub mod damf;
pub mod decode;
pub mod eac3;
pub mod eac3_objects;
pub mod emdf;
mod erasure;
mod fill;
pub mod hrir;
pub mod info;
pub mod input;
pub mod integrity;
mod joc_part;
pub mod missing;
pub mod oamd;
pub mod object_stream;
pub mod output;
pub mod pipeline;
pub mod protection;
pub mod render;
pub mod scan;
pub mod source;
pub mod spool;
pub mod stream;
pub mod threads;
pub mod verify;
mod vouch;

#[cfg(doctest)]
#[doc = include_str!("../../../docs/streaming.md")]
mod streaming_guide {}

pub use calls::{
    Error, Format, Metadata, Probe, RuleCount, Tally, VerifyReport, decode, decode_objects,
    metadata, probe, verify,
};
