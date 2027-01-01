//! AC-3 and Enhanced AC-3 (E-AC-3) core decoder written from ETSI TS 102 366
//! V1.4.1, with the skip fields captured for the EMDF metadata that JOC
//! streams carry (ETSI TS 103 420 clause 8). Enhanced coupling and transient
//! pre-noise processing follow ATSC A/52:2018 annex E, which carries clauses
//! that TS 102 366 V1.4.1 dropped; see `docs/eac3.md`.
//!
//! Part of the `oadec` object-audio decoder engine. The decoder produces the
//! coded channels as floating point samples without dynamic range control,
//! dialogue normalisation or downmixing; those are reported, not applied.

pub mod bitalloc;
pub mod breach;
pub mod bsi;
pub mod decoder;
pub mod decorr;
pub mod dither;
pub mod ecpl;
pub mod error;
mod fixed;
pub mod frame;
pub mod header;
pub mod imdct;
mod phase_data;
pub mod program;
pub mod repair;
pub mod rules;
pub mod tables;
pub mod tpnp;
pub mod vq;

pub use breach::{Breach, BreachKind};
pub use bsi::{Bsi, Downmix};
pub use decoder::{Decoded, Decoder, FrameInput, OnCrcError, find_sync};
pub use decorr::{Decorrelation, NotApplied, ProgrammeScope, Status as DecorrelationStatus};
pub use error::{Eac3Error, Result};
pub use frame::{
    Block, BlockInfo, Coupling, Coverage, EcplBlock, EcplChannel, Frame, Noise, Options, Partial,
    Transient,
};
pub use header::{BLOCK_SAMPLES, FrameHeader, SYNC_WORD, StreamType, Syntax};
pub use program::{
    ChannelLoc, DependentLocations, LayoutPolicy, LocationError, MAX_PENDING_GROUPS,
    MAX_PROGRAM_CHANNELS, MergeOutcome, Part, ProgramConfig, ProgramDecoder, ProgramFrame,
    ProgramLayout, ProgramStats, SilenceAllowance, SubstreamKey, chanmap_locations,
    dependent_locations, independent_locations,
};
pub use rules::RuleId;

#[cfg(test)]
mod platform_bits;
#[cfg(test)]
mod reference_tests;
