//! What the syntax of a syncframe breaks of the constraints the standard
//! puts on an encoder, and the parser reads past.
//!
//! ETSI TS 102 366 says of many elements that an encoder "shall not" code
//! them one way: an exponent strategy of reuse in block 0 (clauses 4.4.3.21
//! to 4.4.3.23), exponents reused after their bins changed (clause 4.5,
//! item 6), coupling with a single channel in it (clause 4.5, item 5), and
//! so on. A frame that does so still parses: the parser takes what it holds
//! from the block before, or from nothing, and goes on, as a decoder has to.
//! What it went past is recorded here, one [`Breach`] for each place, so
//! that `verify` can name it ([`crate::RuleId::of_breach`]).
//!
//! A frame that breaks nothing records nothing, and an empty list costs no
//! allocation: a conforming stream pays a few comparisons a block for the
//! checks and nothing else.

/// Which constraint a [`Breach`] breaks. Each is one rule of
/// [`crate::RuleId`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum BreachKind {
    /// An exponent strategy of reuse with no exponents before it to reuse:
    /// a channel's or the LFE channel's in block 0, the coupling channel's
    /// in block 0 or in the block coupling begins in (clauses 4.4.3.21 to
    /// 4.4.3.23; clause 4.5, items 3 and 4).
    ExponentReuse,
    /// Another element that says "reuse" where clause 4.4.3 forbids it:
    /// `cplstre`, `rematstr`, `baie`, `snroffste` or `deltbae` in block 0,
    /// `cplleake`, `cplcoe` or `cpldeltbae` where there is nothing before
    /// it (clauses 4.4.3.7, 4.4.3.14, 4.4.3.19, 4.4.3.30, 4.4.3.36,
    /// 4.4.3.44, 4.4.3.48, 4.4.3.49).
    ParameterReuse,
    /// An element reused from the block before although what its size
    /// depends on changed: a channel's exponents after its end mantissa
    /// moved, the coupling channel's after the coupling range moved, the
    /// rematrixing flags after their number changed (clause 4.5, item 6).
    ReuseAfterChange,
    /// Coupling in a 1/0 or 1+1 frame, or with fewer than two channels in it
    /// (clause 4.5, item 5).
    CouplingChannels,
    /// AC-3: the syncinfo, the bsi and blocks 0 and 1 run past the first
    /// five eighths of the frame, or the mantissas of block 5 begin before
    /// them (clause 4.5, items 1 and 2).
    FiveEighths,
    /// Spectral extension with no region to copy from or none to fill: the
    /// copy start at or above the extension's begin, or the extension's end
    /// at or below its begin (clauses E.1.3.3.4 to E.1.3.3.6, E.2.6.4.1).
    SpxRegion,
    /// A delta bit allocation code of 3, which Table 4.11 reserves (clauses
    /// 4.4.3.48 and 4.4.3.49).
    DeltaReserved,
    /// Delta bit allocation segments that reach past the fifty bands of the
    /// masking curve (clause 6.2.2.6; clause 6.10.2, items 15 and 16).
    DeltaRange,
    /// A `dialnorm` or `dialnorm2` of 0, which clause 4.4.2.8 reserves; a
    /// decoder takes it as -31 dB.
    DialnormReserved,
    /// E-AC-3: a frame-level enable flag set for a tool the frame then does
    /// not use: `ahte` with no channel coded with the hybrid transform,
    /// `transproce` with no channel in transient pre-noise processing,
    /// `spxattene` with no channel attenuated, `frmfgaincode` with no fast
    /// gain code sent (clauses E.1.3.2.2, E.1.3.2.4, E.1.3.2.8, E.1.3.2.11).
    UnusedFrameFlag,
}

/// One place where a frame breaks a constraint of the standard.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Breach {
    pub kind: BreachKind,
    /// The audio block it is in; `None` for the frame as a whole.
    pub block: Option<u8>,
    /// The element, as the standard names it.
    pub element: &'static str,
    /// The full-bandwidth channel, in coded order, where the element is a
    /// channel's.
    pub channel: Option<u8>,
    /// Bit position in the frame where the element was read, or where the
    /// constraint is measured from ([`BreachKind::FiveEighths`]: the end of
    /// block 1, or the first mantissa of block 5).
    pub bit: usize,
}

impl Breach {
    /// What happened, in a line: where, which element, and what of it.
    #[must_use]
    pub fn message(&self) -> String {
        let mut at = String::new();
        if let Some(b) = self.block {
            at.push_str(&format!("block {b}: "));
        }
        let channel = self
            .channel
            .map_or_else(String::new, |c| format!(" of channel {c}"));
        let what = match self.kind {
            BreachKind::ExponentReuse => {
                format!(
                    "{}{channel} says reuse, with no exponents to reuse",
                    self.element
                )
            }
            BreachKind::ParameterReuse => format!(
                "{}{channel} says reuse, with nothing before it to reuse",
                self.element
            ),
            BreachKind::ReuseAfterChange => format!(
                "{}{channel} reused although what its size depends on changed",
                self.element
            ),
            BreachKind::CouplingChannels => format!("coupling {}", self.element),
            BreachKind::FiveEighths => self.element.to_string(),
            BreachKind::SpxRegion => format!("spectral extension {}", self.element),
            BreachKind::DeltaReserved => {
                format!("{}{channel} is 3, which Table 4.11 reserves", self.element)
            }
            BreachKind::DeltaRange => {
                format!("the {} segments{channel} reach past band 49", self.element)
            }
            BreachKind::DialnormReserved => {
                format!("{} is 0, which clause 4.4.2.8 reserves", self.element)
            }
            BreachKind::UnusedFrameFlag => format!(
                "{} is set and the frame does not use the tool",
                self.element
            ),
        };
        format!("{at}{what} (bit {})", self.bit)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_message_names_the_block_the_element_and_the_channel() {
        let b = Breach {
            kind: BreachKind::ExponentReuse,
            block: Some(0),
            element: "chexpstr",
            channel: Some(1),
            bit: 123,
        };
        assert_eq!(
            b.message(),
            "block 0: chexpstr of channel 1 says reuse, with no exponents to reuse (bit 123)"
        );
        let frame = Breach {
            kind: BreachKind::UnusedFrameFlag,
            block: None,
            element: "ahte",
            channel: None,
            bit: 7,
        };
        assert_eq!(
            frame.message(),
            "ahte is set and the frame does not use the tool (bit 7)"
        );
    }
}
