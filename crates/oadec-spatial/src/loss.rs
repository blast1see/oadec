//! What an object output or render could not carry of its programme.
//!
//! The writers approximate or drop several things. The Dolby Atmos master ADM
//! profile fixes the interpolation length and forbids gain and importance on
//! active objects; oadec writes one size and no distance to DAMF; neither output
//! carries divergence or trim configurations. A warp mode has a place in both
//! (`--warp-mode`) and without one an encoder reads warping, so a stream declaring
//! any other is changed by the trip. None of that used to be
//! said: the run printed a frame count and exited 0. Every such mapping is
//! now counted where it happens, the command prints the ledger, and a loss the
//! user asked for or one that leaves the profile sets a distinct exit code
//! (see `docs/exit-codes.md`).

use std::collections::BTreeMap;

/// The version of `docs/schemas/loss-report.schema.json` the loss report
/// follows, written into the report as `schema`. Version 1 was the report of
/// 0.9.1 before it named its version; 2 adds the field and six kinds.
pub const REPORT_SCHEMA: u32 = 2;

/// Why an output does not carry something the programme had.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum LossClass {
    /// The Dolby Atmos master ADM profile cannot carry it, and Dolby's own
    /// converters drop it the same way.
    ProfileReduction,
    /// Neither output carries it: the profile has no field, and no key of a DAMF
    /// set that was tried reaches an encoder (round 5, with encoders no longer
    /// installed).
    Unrepresentable,
    /// oadec's own choice where the formats leave room; Dolby chooses
    /// differently or has no equivalent.
    Approximation,
    /// The output was written with something missing or outside the profile,
    /// at the user's request or because the input was anomalous.
    DeclaredLoss,
}

impl LossClass {
    /// Every class, in reporting order.
    pub const ALL: [Self; 4] = [
        Self::ProfileReduction,
        Self::Unrepresentable,
        Self::Approximation,
        Self::DeclaredLoss,
    ];

    /// Title of the line the class is reported under.
    #[must_use]
    pub const fn title(self) -> &'static str {
        match self {
            Self::ProfileReduction => "profile reductions",
            Self::Unrepresentable => "not representable in DAMF or the ADM profile",
            Self::Approximation => "approximations",
            Self::DeclaredLoss => "written with loss",
        }
    }

    /// Stable identifier for machine-readable reports.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::ProfileReduction => "profile-reduction",
            Self::Unrepresentable => "unrepresentable",
            Self::Approximation => "approximation",
            Self::DeclaredLoss => "declared-loss",
        }
    }
}

/// One kind of information the output does not carry as the programme had it.
///
/// The variants are declared in reporting order, class by class.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum LossKind {
    /// `interpolationLength` written as 250 samples (profile table 11) where the
    /// source ramp was something else.
    RampReplaced,
    /// An active object's importance is not 1.0; the profile allows importance
    /// only as the inactive marker.
    ImportanceOmitted,
    /// A bed channel changed state after its first event; DirectSpeakers blocks
    /// have no time.
    BedEventDropped,
    /// A bed channel's first state has a gain other than 0 dB or is inactive;
    /// the bed block carries neither.
    BedGainDropped,
    /// A screen-referenced block; `screenRef` shall not be used.
    ScreenReferenceDropped,
    /// A trim bypass flag. The profile's `axml` has no field for it; Dolby's
    /// ADM reader takes it from `dbmd` (the Conversion Tool's own messages
    /// name the field), whose bytes oadec copies from a fixed conversion and
    /// does not set.
    TrimBypassDropped,
    /// An object update with a specified distance.
    DistanceDropped,
    /// An object update with a divergence (`object_div_mode` 0 to 2; the
    /// reserved mode 3 is reserved data).
    DivergenceDropped,
    /// Explicit trim configurations.
    TrimConfigDropped,
    /// An update block with `additional_table_data`: bytes the syntax leaves
    /// to later versions, with a place in neither output.
    AdditionalTableDataDropped,
    /// Object, trim or extended-object elements of an alternate object data
    /// set: the timeline reads the first element of each id and no other, and
    /// the parser keeps an extended-object element after a second object
    /// element unread.
    AlternateObjectDataDropped,
    /// Elements of an id without a syntax here: 0, 3, 4 and 6 to 15, all
    /// reserved in TS 103 420 V1.2.1 table 26; and an extended-object element
    /// with no object element before it to be read against.
    UnknownElementDropped,
    /// `b_bed_chan_distribute`: DAMF's `bedDistribution` changed nothing an
    /// encoder wrote when it was tried (round 5, with encoders no longer
    /// installed, on a set whose bed is the LFE alone), and the ADM profile has
    /// no field.
    BedDistributeDropped,
    /// `reserved_data` of the programme assignment, the reserved bits of the
    /// object element, or an update coded with a reserved value the parser
    /// read on past: `object_div_mode` 3 (table 40) or `object_size_idx` 3
    /// (table 17).
    ReservedDataDropped,
    /// A warp mode other than the one the output reads as: the one written, or
    /// warping, which is what Dolby's encoders read when none is.
    WarpModeDropped,
    /// Width, depth and height differ; the width is written.
    SizeAxesCollapsed,
    /// An object's first event arrives after sample 0; its state is held from 0.
    LateFirstEventHeld,
    /// Two events at one sample; the last wins.
    SamePositionSuperseded,
    /// An event at or after the programme end.
    EventBeyondEndDropped,
    /// A reserved zone index (6 or 7, TS 103 420 table 20), which DAMF writes
    /// as all zones and the ADM writer as no exclusion.
    ReservedZoneReadAsAll,
    /// ISF elements written out at the user's request.
    IsfDropped,
    /// DAMF: an event earlier than the previous one of its element, written as delivered.
    OutOfOrderWrittenAsIs,
    /// ADM: a programme that is not at 48 kHz, written at the user's request.
    NonProfileSampleRate,
    /// Render: a point source with a non-zero extent.
    RenderObjectSize,
    /// Render: a valid restriction on an object's horizontal zones.
    RenderObjectZones,
    /// Render: an elevated object whose elevation is disabled.
    RenderObjectElevation,
    /// Render: an object that requests loudspeaker lock.
    RenderObjectSnap,
    /// Render: the layout and warp mode do not apply bed channel distribution.
    RenderBedDistributionLayout,
    /// Render: a bed instance has no measured distribution on the effective layout.
    RenderBedDistributionUnmeasured,
}

impl LossKind {
    /// Every DAMF and ADM kind, in reporting order. The loss report's schema
    /// (`docs/schemas/loss-report.schema.json`) lists the same names, and a
    /// test holds the two together.
    pub const ALL: [Self; 23] = [
        Self::RampReplaced,
        Self::ImportanceOmitted,
        Self::BedEventDropped,
        Self::BedGainDropped,
        Self::ScreenReferenceDropped,
        Self::TrimBypassDropped,
        Self::DistanceDropped,
        Self::DivergenceDropped,
        Self::TrimConfigDropped,
        Self::AdditionalTableDataDropped,
        Self::AlternateObjectDataDropped,
        Self::UnknownElementDropped,
        Self::BedDistributeDropped,
        Self::ReservedDataDropped,
        Self::WarpModeDropped,
        Self::SizeAxesCollapsed,
        Self::LateFirstEventHeld,
        Self::SamePositionSuperseded,
        Self::EventBeyondEndDropped,
        Self::ReservedZoneReadAsAll,
        Self::IsfDropped,
        Self::OutOfOrderWrittenAsIs,
        Self::NonProfileSampleRate,
    ];

    /// The class the kind is reported under.
    #[must_use]
    pub const fn class(self) -> LossClass {
        match self {
            Self::RampReplaced
            | Self::ImportanceOmitted
            | Self::BedEventDropped
            | Self::BedGainDropped
            | Self::ScreenReferenceDropped
            | Self::TrimBypassDropped => LossClass::ProfileReduction,
            Self::DistanceDropped
            | Self::DivergenceDropped
            | Self::TrimConfigDropped
            | Self::AdditionalTableDataDropped
            | Self::AlternateObjectDataDropped
            | Self::UnknownElementDropped
            | Self::BedDistributeDropped
            | Self::ReservedDataDropped => LossClass::Unrepresentable,
            Self::WarpModeDropped
            | Self::SizeAxesCollapsed
            | Self::LateFirstEventHeld
            | Self::SamePositionSuperseded
            | Self::EventBeyondEndDropped
            | Self::ReservedZoneReadAsAll
            | Self::RenderObjectSize
            | Self::RenderObjectZones
            | Self::RenderObjectElevation
            | Self::RenderObjectSnap
            | Self::RenderBedDistributionLayout
            | Self::RenderBedDistributionUnmeasured => LossClass::Approximation,
            Self::IsfDropped | Self::OutOfOrderWrittenAsIs | Self::NonProfileSampleRate => {
                LossClass::DeclaredLoss
            }
        }
    }

    /// Stable identifier for machine-readable reports.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::RampReplaced => "ramp-replaced",
            Self::ImportanceOmitted => "importance-omitted",
            Self::BedEventDropped => "bed-event-dropped",
            Self::BedGainDropped => "bed-gain-dropped",
            Self::ScreenReferenceDropped => "screen-reference-dropped",
            Self::TrimBypassDropped => "trim-bypass-dropped",
            Self::DistanceDropped => "distance-dropped",
            Self::DivergenceDropped => "divergence-dropped",
            Self::WarpModeDropped => "warp-mode-dropped",
            Self::TrimConfigDropped => "trim-config-dropped",
            Self::AdditionalTableDataDropped => "additional-table-data-dropped",
            Self::AlternateObjectDataDropped => "alternate-object-data-dropped",
            Self::UnknownElementDropped => "unknown-element-dropped",
            Self::BedDistributeDropped => "bed-distribute-dropped",
            Self::ReservedDataDropped => "reserved-data-dropped",
            Self::ReservedZoneReadAsAll => "reserved-zone-read-as-all",
            Self::SizeAxesCollapsed => "size-axes-collapsed",
            Self::LateFirstEventHeld => "late-first-event-held",
            Self::SamePositionSuperseded => "same-position-superseded",
            Self::EventBeyondEndDropped => "event-beyond-end-dropped",
            Self::IsfDropped => "isf-dropped",
            Self::OutOfOrderWrittenAsIs => "out-of-order-written-as-is",
            Self::NonProfileSampleRate => "non-profile-sample-rate",
            Self::RenderObjectSize => "render-object-size",
            Self::RenderObjectZones => "render-object-zones",
            Self::RenderObjectElevation => "render-object-elevation",
            Self::RenderObjectSnap => "render-object-snap",
            Self::RenderBedDistributionLayout => "render-bed-distribution-layout",
            Self::RenderBedDistributionUnmeasured => "render-bed-distribution-unmeasured",
        }
    }

    /// Wording after a count of one and after a larger count.
    pub const fn wording(self) -> (&'static str, &'static str) {
        match self {
            Self::RampReplaced => (
                "interpolation length replaced by 250 samples",
                "interpolation lengths replaced by 250 samples",
            ),
            Self::ImportanceOmitted => (
                "importance value of an active element omitted",
                "importance values of active elements omitted",
            ),
            Self::BedEventDropped => (
                "bed event after the first not carried",
                "bed events after the first not carried",
            ),
            Self::BedGainDropped => (
                "bed channel with a gain other than 0 dB or inactive, not carried",
                "bed channels with a gain other than 0 dB or inactive, not carried",
            ),
            Self::ScreenReferenceDropped => (
                "screen-referenced block not carried as such",
                "screen-referenced blocks not carried as such",
            ),
            Self::TrimBypassDropped => (
                "trim bypass flag not carried",
                "trim bypass flags not carried",
            ),
            Self::DistanceDropped => (
                "update with a specified distance",
                "updates with a specified distance",
            ),
            Self::DivergenceDropped => ("update with divergence", "updates with divergence"),
            Self::WarpModeDropped => ("warp mode setting", "warp mode settings"),
            Self::TrimConfigDropped => ("trim configuration set", "trim configuration sets"),
            Self::AdditionalTableDataDropped => (
                "update with additional table data not carried",
                "updates with additional table data not carried",
            ),
            Self::AlternateObjectDataDropped => (
                "alternate object data set not carried",
                "alternate object data sets not carried",
            ),
            Self::UnknownElementDropped => (
                "element without a known syntax not carried",
                "elements without a known syntax not carried",
            ),
            Self::BedDistributeDropped => (
                "bed channel distribution flag not carried",
                "bed channel distribution flags not carried",
            ),
            Self::ReservedDataDropped => (
                "reserved data block not carried",
                "reserved data blocks not carried",
            ),
            Self::ReservedZoneReadAsAll => (
                "update with a reserved zone index written as all zones",
                "updates with a reserved zone index written as all zones",
            ),
            Self::SizeAxesCollapsed => (
                "event with differing size axes written with the width",
                "events with differing size axes written with the width",
            ),
            Self::LateFirstEventHeld => (
                "first event held from sample 0",
                "first events held from sample 0",
            ),
            Self::SamePositionSuperseded => (
                "event superseded by a later one at the same sample",
                "events superseded by later ones at the same sample",
            ),
            Self::EventBeyondEndDropped => (
                "event at or after the programme end dropped",
                "events at or after the programme end dropped",
            ),
            Self::IsfDropped => ("ISF element dropped", "ISF elements dropped"),
            Self::OutOfOrderWrittenAsIs => (
                "out-of-order event written as delivered",
                "out-of-order events written as delivered",
            ),
            Self::NonProfileSampleRate => (
                "programme not at 48 kHz written outside the profile",
                "programmes not at 48 kHz written outside the profile",
            ),
            Self::RenderObjectSize => ("non-zero object size", "non-zero object sizes"),
            Self::RenderObjectZones => ("object zone constraint", "object zone constraints"),
            Self::RenderObjectElevation => {
                ("object elevation disable", "object elevation disables")
            }
            Self::RenderObjectSnap => ("object snap", "object snaps"),
            Self::RenderBedDistributionLayout => (
                "bed distribution request outside the layout and warp mode's support",
                "bed distribution requests outside the layout and warp mode's support",
            ),
            Self::RenderBedDistributionUnmeasured => (
                "unmeasured bed instance with distribution requested",
                "unmeasured bed instances with distribution requested",
            ),
        }
    }

    /// Wording for an object field ignored by the render.
    #[must_use]
    pub const fn render_object_field(self) -> Option<&'static str> {
        match self {
            Self::RenderObjectSize
            | Self::RenderObjectZones
            | Self::RenderObjectElevation
            | Self::RenderObjectSnap => Some(self.wording().0),
            Self::ScreenReferenceDropped => Some("object screen factor"),
            Self::TrimBypassDropped => Some("per-element trim bypass"),
            _ => None,
        }
    }

    fn render_line(self, count: u64) -> Option<String> {
        if let Some(field) = self.render_object_field() {
            return Some(format!("render: {field} is not applied (docs/render.md)"));
        }
        let (one, many) = self.wording();
        let request = if count == 1 { one } else { many };
        match self {
            Self::RenderBedDistributionLayout | Self::RenderBedDistributionUnmeasured => Some(
                format!("render: used ordinary routing for {count} {request} (docs/render.md)"),
            ),
            _ => None,
        }
    }

    const fn has_render_line(self) -> bool {
        self.render_object_field().is_some()
            || matches!(
                self,
                Self::RenderBedDistributionLayout | Self::RenderBedDistributionUnmeasured
            )
    }

    /// Whether the report names the elements and samples; payload-level kinds
    /// have no place worth naming.
    const fn located(self) -> bool {
        !matches!(
            self,
            Self::RampReplaced
                | Self::ImportanceOmitted
                | Self::WarpModeDropped
                | Self::TrimConfigDropped
                | Self::AlternateObjectDataDropped
                | Self::UnknownElementDropped
                | Self::BedDistributeDropped
                | Self::ReservedDataDropped
                | Self::IsfDropped
                | Self::NonProfileSampleRate
        )
    }
}

/// Examples kept per kind.
const EXAMPLES: usize = 3;

/// Counts per kind, the source ramps that were replaced, and up to three
/// (element id, sample position) examples per kind.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LossLedger {
    counts: BTreeMap<LossKind, u64>,
    ramp_sources: BTreeMap<u32, u64>,
    examples: BTreeMap<LossKind, Vec<(u32, u64)>>,
}

impl LossLedger {
    /// Records one loss of `kind` for `element` at `sample`.
    pub fn note(&mut self, kind: LossKind, element: u32, sample: u64) {
        *self.counts.entry(kind).or_insert(0) += 1;
        let examples = self.examples.entry(kind).or_default();
        if examples.len() < EXAMPLES {
            examples.push((element, sample));
        }
    }

    /// Records a replaced ramp and remembers the source length.
    pub fn note_ramp(&mut self, element: u32, sample: u64, source: u32) {
        self.note(LossKind::RampReplaced, element, sample);
        *self.ramp_sources.entry(source).or_insert(0) += 1;
    }

    /// Losses of `kind`.
    #[must_use]
    pub fn count(&self, kind: LossKind) -> u64 {
        self.counts.get(&kind).copied().unwrap_or(0)
    }

    /// The first examples of `kind`, as (element id, sample position).
    #[must_use]
    pub fn examples(&self, kind: LossKind) -> &[(u32, u64)] {
        self.examples.get(&kind).map_or(&[], Vec::as_slice)
    }

    /// Source ramp length → replaced events.
    #[must_use]
    pub const fn ramp_sources(&self) -> &BTreeMap<u32, u64> {
        &self.ramp_sources
    }

    /// Forgets every loss of `kind`, its examples and, of replaced ramps,
    /// their source lengths: what an output does not use is not lost to it.
    pub fn forget(&mut self, kind: LossKind) {
        self.counts.remove(&kind);
        self.examples.remove(&kind);
        if kind == LossKind::RampReplaced {
            self.ramp_sources.clear();
        }
    }

    /// Adds another ledger's counts, histogram and examples.
    pub fn merge(&mut self, other: &Self) {
        for (&kind, &n) in &other.counts {
            *self.counts.entry(kind).or_insert(0) += n;
        }
        for (&ramp, &n) in &other.ramp_sources {
            *self.ramp_sources.entry(ramp).or_insert(0) += n;
        }
        for (&kind, examples) in &other.examples {
            let mine = self.examples.entry(kind).or_default();
            for &example in examples {
                if mine.len() < EXAMPLES {
                    mine.push(example);
                }
            }
        }
    }

    /// Whether nothing was lost.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.counts.values().all(|&n| n == 0)
    }

    /// Whether a loss of the declared class was recorded (the exit-code case).
    #[must_use]
    pub fn declared_loss(&self) -> bool {
        self.counts
            .iter()
            .any(|(kind, &n)| n > 0 && kind.class() == LossClass::DeclaredLoss)
    }

    /// Every kind with a non-zero count, in reporting order.
    pub fn iter(&self) -> impl Iterator<Item = (LossKind, u64)> + '_ {
        self.counts
            .iter()
            .filter(|(_, n)| **n > 0)
            .map(|(&kind, &n)| (kind, n))
    }

    /// One line per class that has losses, prefixed with `target`.
    /// Render notices for individual metadata fields each get their own line.
    #[must_use]
    pub fn lines(&self, target: &str) -> Vec<String> {
        let mut out = Vec::new();
        let render = target == "render";
        if render {
            out.extend(self.iter().filter_map(|(kind, n)| kind.render_line(n)));
        }
        for class in LossClass::ALL {
            let parts: Vec<String> = self
                .iter()
                .filter(|(kind, _)| kind.class() == class && !(render && kind.has_render_line()))
                .map(|(kind, n)| self.phrase(kind, n))
                .collect();
            if !parts.is_empty() {
                out.push(format!("{target}: {}: {}", class.title(), parts.join("; ")));
            }
        }
        out
    }

    fn phrase(&self, kind: LossKind, n: u64) -> String {
        let (one, many) = kind.wording();
        let mut s = format!("{n} {}", if n == 1 { one } else { many });
        if kind == LossKind::RampReplaced && !self.ramp_sources.is_empty() {
            let mut hist: Vec<(u32, u64)> =
                self.ramp_sources.iter().map(|(&r, &c)| (r, c)).collect();
            hist.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
            let h: Vec<String> = hist.iter().map(|(r, c)| format!("{r} x{c}")).collect();
            s.push_str(&format!(" ({})", h.join(", ")));
        } else if kind.located() {
            let ex: Vec<String> = self
                .examples(kind)
                .iter()
                .map(|(e, p)| format!("element {e} at {p}"))
                .collect();
            if !ex.is_empty() {
                s.push_str(&format!(" ({})", ex.join(", ")));
            }
        }
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_ledger_counts_and_keeps_three_examples() {
        let mut l = LossLedger::default();
        assert!(l.is_empty());
        for sample in [0u64, 1536, 3072, 4608] {
            l.note(LossKind::ImportanceOmitted, 10, sample);
        }
        assert_eq!(l.count(LossKind::ImportanceOmitted), 4);
        assert_eq!(
            l.examples(LossKind::ImportanceOmitted),
            &[(10, 0), (10, 1536), (10, 3072)]
        );
        assert_eq!(l.count(LossKind::IsfDropped), 0);
        assert!(!l.is_empty());
    }

    #[test]
    fn declared_loss_is_only_the_declared_kinds() {
        let mut l = LossLedger::default();
        l.note_ramp(10, 1536, 1536);
        l.note(LossKind::DistanceDropped, 10, 0);
        l.note(LossKind::LateFirstEventHeld, 11, 96_000);
        assert!(!l.declared_loss());
        l.note(LossKind::IsfDropped, 0, 0);
        assert!(l.declared_loss());
        assert_eq!(LossKind::RampReplaced.class(), LossClass::ProfileReduction);
        assert_eq!(
            LossKind::DistanceDropped.class(),
            LossClass::Unrepresentable
        );
        assert_eq!(
            LossKind::LateFirstEventHeld.class(),
            LossClass::Approximation
        );
        assert_eq!(
            LossKind::OutOfOrderWrittenAsIs.class(),
            LossClass::DeclaredLoss
        );
    }

    #[test]
    fn merge_adds_counts_and_ramp_histograms() {
        let mut a = LossLedger::default();
        a.note_ramp(10, 1536, 1536);
        a.note_ramp(10, 3072, 32);
        let mut b = LossLedger::default();
        b.note_ramp(11, 1536, 1536);
        b.note(LossKind::BedEventDropped, 3, 48_000);
        a.merge(&b);
        assert_eq!(a.count(LossKind::RampReplaced), 3);
        assert_eq!(a.ramp_sources().get(&1536), Some(&2));
        assert_eq!(a.ramp_sources().get(&32), Some(&1));
        assert_eq!(a.count(LossKind::BedEventDropped), 1);
    }

    /// The file formats' schema lists their kinds in ledger order.
    #[test]
    fn all_lists_every_kind_once_in_reporting_order() {
        let index = |kind: LossKind| match kind {
            LossKind::RampReplaced => 0,
            LossKind::ImportanceOmitted => 1,
            LossKind::BedEventDropped => 2,
            LossKind::BedGainDropped => 3,
            LossKind::ScreenReferenceDropped => 4,
            LossKind::TrimBypassDropped => 5,
            LossKind::DistanceDropped => 6,
            LossKind::DivergenceDropped => 7,
            LossKind::TrimConfigDropped => 8,
            LossKind::AdditionalTableDataDropped => 9,
            LossKind::AlternateObjectDataDropped => 10,
            LossKind::UnknownElementDropped => 11,
            LossKind::BedDistributeDropped => 12,
            LossKind::ReservedDataDropped => 13,
            LossKind::WarpModeDropped => 14,
            LossKind::SizeAxesCollapsed => 15,
            LossKind::LateFirstEventHeld => 16,
            LossKind::SamePositionSuperseded => 17,
            LossKind::EventBeyondEndDropped => 18,
            LossKind::ReservedZoneReadAsAll => 19,
            LossKind::IsfDropped => 20,
            LossKind::OutOfOrderWrittenAsIs => 21,
            LossKind::NonProfileSampleRate => 22,
            LossKind::RenderObjectSize
            | LossKind::RenderObjectZones
            | LossKind::RenderObjectElevation
            | LossKind::RenderObjectSnap
            | LossKind::RenderBedDistributionLayout
            | LossKind::RenderBedDistributionUnmeasured => {
                panic!("render-only kind in the file format schema: {kind:?}")
            }
        };
        for (i, kind) in LossKind::ALL.iter().enumerate() {
            assert_eq!(index(*kind), i, "{kind:?}");
        }
        assert!(LossKind::ALL.windows(2).all(|w| w[0] < w[1]));
        let mut names: Vec<&str> = LossKind::ALL.iter().map(|k| k.name()).collect();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), LossKind::ALL.len(), "names are unique");
    }

    #[test]
    fn lines_are_grouped_by_class_in_a_fixed_order() {
        let mut l = LossLedger::default();
        l.note(LossKind::IsfDropped, 0, 0);
        l.note(LossKind::LateFirstEventHeld, 10, 96_000);
        l.note_ramp(10, 1536, 1536);
        l.note_ramp(10, 3072, 1536);
        l.note_ramp(11, 1536, 32);
        l.note(LossKind::DistanceDropped, 12, 0);
        let lines = l.lines("adm");
        assert_eq!(lines.len(), 4, "{lines:?}");
        assert_eq!(
            lines[0],
            "adm: profile reductions: 3 interpolation lengths replaced by 250 samples (1536 x2, 32 x1)"
        );
        assert_eq!(
            lines[1],
            "adm: not representable in DAMF or the ADM profile: 1 update with a specified distance (element 12 at 0)"
        );
        assert_eq!(
            lines[2],
            "adm: approximations: 1 first event held from sample 0 (element 10 at 96000)"
        );
        assert_eq!(lines[3], "adm: written with loss: 1 ISF element dropped");
        assert!(LossLedger::default().lines("damf").is_empty());
    }

    #[test]
    fn render_losses_use_exactly_one_line_per_kind() {
        let mut ledger = LossLedger::default();
        ledger.note(LossKind::RenderObjectSnap, 10, 0);
        ledger.note(LossKind::ScreenReferenceDropped, 10, 10);
        ledger.note(LossKind::RenderBedDistributionUnmeasured, 0, 0);
        ledger.note(LossKind::WarpModeDropped, 0, 20);
        assert_eq!(
            ledger.lines("render"),
            [
                "render: object screen factor is not applied (docs/render.md)",
                "render: object snap is not applied (docs/render.md)",
                "render: used ordinary routing for 1 unmeasured bed instance with distribution requested (docs/render.md)",
                "render: approximations: 1 warp mode setting",
            ]
        );
    }
}
