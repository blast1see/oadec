//! Experimental object-audio renderer: beds and objects of an object-audio
//! programme to a loudspeaker layout.
//!
//! Part of the `oadec` object-audio decoder engine; not yet wired to the
//! command line. The panning law is the Cartesian (allocentric) path of
//! ITU-R BS.2127-1: the point source panner of clause 7.3.10 over the
//! loudspeaker positions of clause 11.2 ([`layout`]); bed channels follow
//! clause 8 (DirectSpeakers) with the positions ETSI TS 103 420 annex B gives
//! them ([`direct`]); timing and ramps follow clauses 7.2 and 6.4.1
//! ([`renderer`]). The OAMD position reaches the panner through TS 103 420
//! table B.3, which is what the programme model's positions already are.
//!
//! Not rendered yet: object size, zone constraints, channel lock (snap),
//! elevation, divergence, screen scaling, trims, warp and intermediate
//! spatial format objects. An object with any of them is rendered as a point
//! at its position.

pub mod direct;
pub mod layout;
pub mod point;
pub mod renderer;

pub use direct::BedMode;
pub use layout::{LAYOUTS, Layout, Speaker, layout};
pub use oadec_spatial::program::WarpMode;
pub use point::{PointPanner, point_gains};
pub use renderer::{
    Element, ElementSpec, RAMP_BLOCK, RampMode, RenderError, RenderOptions, Renderer, SmallLayout,
    program_elements,
};
