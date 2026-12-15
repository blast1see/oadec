//! Object-audio renderer: beds and objects of an object-audio programme to a
//! loudspeaker layout. Its renders of E-AC-3 JOC programmes to 2.0, 5.1 and
//! 7.1.4 (round 11) and of TrueHD programmes to 5.1 and 7.1.4 (round 12)
//! passed an exam against Dolby's renderer on held-out titles; every other
//! render, of TrueHD programmes to 2.0 and to the other layouts, is
//! experimental (`docs/render.md`).
//!
//! Part of the `oadec` object-audio decoder engine; `oadec decode --render`
//! uses it. The panning law is the Cartesian (allocentric) path of
//! ITU-R BS.2127-1: the point source panner of clause 7.3.10, which is the
//! panner of ETSI TS 103 448 clause 5.2.2 too, over the panner targets of
//! TS 103 448 annex A, the top ones where Dolby's render was measured to
//! have them ([`layout`]); objects are trimmed as TS 103 448
//! clause 5.3 says, with a programme's own trims as Dolby's render was
//! measured to apply them ([`trim`]); bed channels are rendered and trimmed
//! as objects at their nominal positions where Dolby's render was measured
//! to do so, else follow TS 103 448 table 6, or on a layout it does not
//! have BS.2127-1 clause 8 (DirectSpeakers) with the positions ETSI TS 103
//! 420 annex B gives them ([`direct`]); timing and
//! ramps follow BS.2127-1 clauses 7.2 and 6.4.1
//! ([`renderer`]). The OAMD position reaches the panner through TS 103 420
//! table B.3, which is what the programme model's positions already are.
//!
//! [`binaural`] folds a render to a virtual 7.1.4 to the two ears through a
//! set of head-related impulse responses.
//!
//! Not rendered: object size, zone constraints, channel lock (snap), the
//! elevation flag, divergence and screen scaling; an object with any of
//! them is rendered as a point at its position. The warp mode is followed
//! by the 5.1 and 2.0 downmixes and, of `normal`, by the surround pair of
//! 5.1.2 and 5.1.4 ([`SmallLayout`]), alone.
//! Intermediate spatial format objects are silent ([`Element::Silent`]): no
//! public source gives their positions.

pub mod binaural;
pub mod direct;
pub mod layout;
pub mod point;
pub mod renderer;
pub mod trim;

pub use binaural::{Binaural, BinauralError, BinauralOptions, Choice, Direction, HrirSet};
pub use direct::BedMode;
pub use layout::{LAYOUTS, Layout, Speaker, layout};
pub use oadec_spatial::program::WarpMode;
pub use point::{PointPanner, point_gains};
pub use renderer::{
    Element, ElementSpec, RampMode, RenderError, RenderOptions, Renderer, SmallLayout,
    program_elements,
};
pub use trim::{LayoutTrim, Trims};
