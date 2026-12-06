//! Bed channels: the DirectSpeakers path of ITU-R BS.2127-1 clause 8 for the
//! ADM a bed channel becomes under ETSI TS 103 420 annex B (clause B.2.1.4:
//! `typeDefinition` DirectSpeakers, Cartesian, the position of table B.10).
//!
//! The table B.10 labels (`RC_L`, ...) are neither BS.2051 labels nor common
//! definitions, so neither the mapping rules (clause 8.1) nor label matching
//! (clause 8.3) apply. What remains: a channel goes to the loudspeaker at its
//! nominal position when the layout has one (clause 8.5 with no bounds given);
//! otherwise an LFE channel goes to the first LFE output or is dropped, and any
//! other channel is point-panned at its nominal position (step 6 of clause 8).
//! LFE and LFE2 count as LFE channels: their names say so, though annex B
//! writes neither the frequency element nor the `LFE1`/`LFE2` labels clause
//! 8.2 looks for. This is [`BedMode::Cartesian`].
//!
//! The other reading, [`BedMode::MappingRules`], gives each bed channel the
//! BS.2051 label of the loudspeaker of its role and applies the mapping rules
//! of BS.2127-1 table 16 first, then label matching, then the rest. The two
//! differ where table 16 downmixes with fixed gains (a side or top channel to
//! a stereo pair at -3 dB, where the panner puts it whole on the nearest
//! front loudspeaker).

use std::f64::consts::FRAC_1_SQRT_2;

use oadec_emdf::oamd::BedChannel;

use crate::layout::Layout;
use crate::point::point_gains;

/// The tolerance of clause 8.5.
const BOUNDS_EPSILON: f64 = 1e-5;

/// How a bed channel finds its loudspeakers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BedMode {
    /// TS 103 420 annex B as written: no mapping rules, no label matching;
    /// the loudspeaker at the nominal position, else the point panner.
    #[default]
    Cartesian,
    /// BS.2051 labels and the mapping rules of BS.2127-1 table 16 first.
    MappingRules,
}

/// The BS.2051 label of the loudspeaker of a bed channel's role (the 7.1.2
/// bed's side surrounds are `M+090`, its top pair `U+090`).
#[must_use]
pub const fn bed_label(channel: BedChannel) -> &'static str {
    match channel {
        BedChannel::L => "M+030",
        BedChannel::R => "M-030",
        BedChannel::C => "M+000",
        BedChannel::LFE => "LFE1",
        BedChannel::Ls => "M+090",
        BedChannel::Rs => "M-090",
        BedChannel::Lb => "M+135",
        BedChannel::Rb => "M-135",
        BedChannel::Tfl => "U+045",
        BedChannel::Tfr => "U-045",
        BedChannel::Tsl => "U+090",
        BedChannel::Tsr => "U-090",
        BedChannel::Tbl => "U+135",
        BedChannel::Tbr => "U-135",
        BedChannel::Lw => "M+060",
        BedChannel::Rw => "M-060",
        BedChannel::LFE2 => "LFE2",
    }
}

const H: f64 = FRAC_1_SQRT_2;
/// sqrt(1/3) and sqrt(2/3).
const T1: f64 = 0.577_350_269_189_625_8;
const T2: f64 = 0.816_496_580_927_726;

/// The rules of BS.2127-1 table 16 an input label of a bed channel can meet,
/// in the table's order, for the left-hand label; the right-hand label uses
/// the same rules mirrored. Rules restricted to an input layout (9+10+3, or
/// LFE between 9+10+3 and 3+7+0) never apply: a bed is no common-definitions
/// pack, so it has no input layout.
fn mapping_rules(label: &str) -> &'static [&'static [(&'static str, f64)]] {
    match label {
        "M+000" => &[&[("M+000", 1.0)], &[("M+030", H), ("M-030", H)]],
        "M+060" => &[
            &[("M+060", 1.0)],
            &[("M+110", T1), ("M+030", T2)],
            &[("M+030", H), ("M+090", H)],
            &[("M+030", 1.0)],
        ],
        "M+090" => &[
            &[("M+090", 1.0)],
            &[("M+030", H), ("M+110", H)],
            &[("M+030", H)],
        ],
        "M+135" => &[&[("M+135", 1.0)], &[("M+110", 1.0)], &[("M+030", H)]],
        "U+045" => &[&[("U+045", 1.0)], &[("U+030", 1.0)], &[("M+030", 1.0)]],
        "U+090" => &[
            &[("U+090", 1.0)],
            &[("U+030", H), ("U+110", H)],
            &[("U+045", H), ("U+135", H)],
            &[("M+090", 1.0)],
            &[("U+030", H), ("M+110", H)],
            &[("M+030", H), ("M+110", H)],
            &[("M+030", H)],
        ],
        "U+135" => &[
            &[("U+135", 1.0)],
            &[("U+110", 1.0)],
            &[("U+045", H), ("UH+180", H)],
            &[("M+135", 1.0)],
            &[("M+110", 1.0)],
            &[("M+030", H)],
        ],
        "LFE1" => &[&[("LFE1", 1.0)]],
        _ => &[],
    }
}

/// The mirror of a BS.2051 label: `M+030` and `M-030`.
fn mirror(label: &str) -> String {
    if let Some(rest) = label.strip_prefix(|c| c == 'M' || c == 'U' || c == 'B') {
        let layer = &label[..1];
        if let Some(a) = rest.strip_prefix('+') {
            return if a == "000" || a == "180" {
                label.to_string()
            } else {
                format!("{layer}-{a}")
            };
        }
        if let Some(a) = rest.strip_prefix('-') {
            return format!("{layer}+{a}");
        }
    }
    label.to_string()
}

/// Table 16 for `label`: the gains of the first rule all of whose
/// loudspeakers the layout has.
fn apply_mapping_rules(layout: &Layout, label: &str) -> Option<Vec<f64>> {
    let right = label.contains('-');
    let left_label = if right {
        mirror(label)
    } else {
        label.to_string()
    };
    for rule in mapping_rules(&left_label) {
        let outputs: Option<Vec<(usize, f64)>> = rule
            .iter()
            .map(|(l, g)| {
                let name = if right { mirror(l) } else { (*l).to_string() };
                layout
                    .speakers
                    .iter()
                    .position(|s| s.label == name)
                    .map(|i| (i, *g))
            })
            .collect();
        if let Some(outputs) = outputs {
            let mut gains = vec![0.0; layout.channels()];
            for (i, g) in outputs {
                gains[i] = g;
            }
            return Some(gains);
        }
    }
    None
}

/// The gain of every output of `layout` for bed channel `channel` under
/// `mode`.
#[must_use]
pub fn bed_gains_with(layout: &Layout, channel: BedChannel, mode: BedMode) -> Vec<f64> {
    if mode == BedMode::MappingRules {
        let label = bed_label(channel);
        if let Some(g) = apply_mapping_rules(layout, label) {
            return g;
        }
        // clause 8.3: a loudspeaker with the same label
        if let Some(i) = layout
            .speakers
            .iter()
            .position(|s| s.label == label && s.lfe == is_lfe(channel))
        {
            let mut g = vec![0.0; layout.channels()];
            g[i] = 1.0;
            return g;
        }
    }
    bed_gains(layout, channel)
}

/// Nominal position of a bed channel (TS 103 420 table B.10).
#[must_use]
pub const fn bed_position(channel: BedChannel) -> [f64; 3] {
    match channel {
        BedChannel::L => [-1.0, 1.0, 0.0],
        BedChannel::R => [1.0, 1.0, 0.0],
        BedChannel::C => [0.0, 1.0, 0.0],
        BedChannel::LFE => [-1.0, 1.0, -1.0],
        BedChannel::Ls => [-1.0, 0.0, 0.0],
        BedChannel::Rs => [1.0, 0.0, 0.0],
        BedChannel::Lb => [-1.0, -1.0, 0.0],
        BedChannel::Rb => [1.0, -1.0, 0.0],
        BedChannel::Tfl => [-1.0, 1.0, 1.0],
        BedChannel::Tfr => [1.0, 1.0, 1.0],
        BedChannel::Tsl => [-1.0, 0.0, 1.0],
        BedChannel::Tsr => [1.0, 0.0, 1.0],
        BedChannel::Tbl => [-1.0, -1.0, 1.0],
        BedChannel::Tbr => [1.0, -1.0, 1.0],
        BedChannel::Lw => [-1.0, 0.677_419, 0.0],
        BedChannel::Rw => [1.0, 0.677_419, 0.0],
        BedChannel::LFE2 => [1.0, 1.0, -1.0],
    }
}

/// Whether a bed channel is a low-frequency effects channel.
#[must_use]
pub const fn is_lfe(channel: BedChannel) -> bool {
    matches!(channel, BedChannel::LFE | BedChannel::LFE2)
}

/// The gain of every output of `layout` for bed channel `channel`.
#[must_use]
pub fn bed_gains(layout: &Layout, channel: BedChannel) -> Vec<f64> {
    let mut gains = vec![0.0; layout.channels()];
    if is_lfe(channel) {
        // no LFE output has a nominal position, so step 6: the first LFE
        if let Some(i) = layout.speakers.iter().position(|s| s.lfe) {
            gains[i] = 1.0;
        }
        return gains;
    }
    let nominal = bed_position(channel);
    let within = |p: [f64; 3]| (0..3).all(|k| (p[k] - nominal[k]).abs() <= BOUNDS_EPSILON);
    // clause 8.5: of the loudspeakers within the bounds, the closest; with no
    // bounds given only one can match (positions within a layout differ)
    if let Some(i) = layout
        .speakers
        .iter()
        .position(|s| !s.lfe && within(s.position))
    {
        gains[i] = 1.0;
        return gains;
    }
    let (index, positions): (Vec<usize>, Vec<[f64; 3]>) = layout
        .speakers
        .iter()
        .enumerate()
        .filter(|(_, s)| !s.lfe)
        .map(|(i, s)| (i, s.position))
        .unzip();
    for (i, g) in index.into_iter().zip(point_gains(&positions, nominal)) {
        gains[i] = g;
    }
    gains
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::{LAYOUTS, layout};

    const ALL: [BedChannel; 17] = BedChannel::ALL;

    fn gain(layout_name: &str, ch: BedChannel, out: &str) -> f64 {
        let l = layout(layout_name).unwrap();
        bed_gains(l, ch)[l.index(out).unwrap()]
    }

    /// A bed channel whose loudspeaker the layout has goes there alone.
    #[test]
    fn channels_with_a_loudspeaker_go_there() {
        let cases: [(&str, BedChannel, &str); 10] = [
            ("7.1.4", BedChannel::L, "L"),
            ("7.1.4", BedChannel::C, "C"),
            ("7.1.4", BedChannel::Ls, "Lss"),
            ("7.1.4", BedChannel::Rb, "Rrs"),
            ("7.1.4", BedChannel::Tfr, "Rtf"),
            ("7.1.4", BedChannel::Tbl, "Ltb"),
            ("5.1", BedChannel::Lb, "Ls"),
            ("7.1.2", BedChannel::Tsr, "Rtm"),
            ("9.1.6", BedChannel::Lw, "Lw"),
            ("7.1.4", BedChannel::LFE, "LFE"),
        ];
        for (l, ch, out) in cases {
            let g = bed_gains(layout(l).unwrap(), ch);
            let i = layout(l).unwrap().index(out).unwrap();
            for (k, v) in g.iter().enumerate() {
                assert_eq!(*v, if k == i { 1.0 } else { 0.0 }, "{l} {ch:?} -> {k}");
            }
        }
    }

    /// Without a loudspeaker of its own a channel is point-panned at its
    /// nominal position: the side surround of 5.1 between front and back, the
    /// top side of 7.1.4 between top front and top back, the centre of 2.0
    /// between left and right.
    #[test]
    fn channels_without_one_are_panned() {
        let h = std::f64::consts::FRAC_1_SQRT_2;
        for (l, ch, a, b) in [
            ("5.1", BedChannel::Ls, "L", "Ls"),
            ("7.1.4", BedChannel::Tsl, "Ltf", "Ltb"),
            ("2.0", BedChannel::C, "L", "R"),
        ] {
            assert!((gain(l, ch, a) - h).abs() < 1e-12, "{l} {ch:?}");
            assert!((gain(l, ch, b) - h).abs() < 1e-12, "{l} {ch:?}");
        }
        // a top channel in a layout without heights stays in the middle layer
        assert!((gain("5.1", BedChannel::Tfl, "L") - 1.0).abs() < 1e-12);
    }

    /// LFE and LFE2 go to the one LFE output; a layout without one drops them.
    #[test]
    fn lfe_channels_sum_into_lfe_or_are_dropped() {
        for l in &LAYOUTS {
            for ch in [BedChannel::LFE, BedChannel::LFE2] {
                let g = bed_gains(l, ch);
                let want: Vec<f64> = l
                    .speakers
                    .iter()
                    .map(|s| if s.lfe { 1.0 } else { 0.0 })
                    .collect();
                assert_eq!(g, want, "{} {ch:?}", l.name);
            }
        }
        assert!(
            bed_gains(layout("2.0").unwrap(), BedChannel::LFE)
                .iter()
                .all(|v| *v == 0.0)
        );
    }

    /// Table 16: a side or top channel folds into a stereo pair at -3 dB, a
    /// wide one splits 2/3 and 1/3 in 5.1, and where table 16 has nothing
    /// that fits the panner decides as in the Cartesian mode.
    #[test]
    fn mapping_rules_fold_with_fixed_gains() {
        let m = |l: &str, ch, out: &str| {
            let lay = layout(l).unwrap();
            bed_gains_with(lay, ch, BedMode::MappingRules)[lay.index(out).unwrap()]
        };
        let h = std::f64::consts::FRAC_1_SQRT_2;
        assert!((m("2.0", BedChannel::Ls, "L") - h).abs() < 1e-12);
        // whole vectors: nothing else sounds
        let v = |l: &str, ch| bed_gains_with(layout(l).unwrap(), ch, BedMode::MappingRules);
        let close = |a: Vec<f64>, b: &[f64]| a.iter().zip(b).all(|(x, y)| (x - y).abs() < 1e-12);
        assert!(close(v("2.0", BedChannel::Ls), &[h, 0.0]));
        let (two, one) = ((2.0f64 / 3.0).sqrt(), (1.0f64 / 3.0).sqrt());
        assert!(close(
            v("5.1", BedChannel::Lw),
            &[two, 0.0, 0.0, 0.0, one, 0.0]
        ));
        assert!(close(
            v("7.1.4", BedChannel::Tsl),
            &[0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, h, 0.0, h, 0.0]
        ));
        assert!((m("2.0", BedChannel::Rb, "R") - h).abs() < 1e-12);
        assert!((m("2.0", BedChannel::Tsr, "R") - h).abs() < 1e-12);
        assert!((m("2.0", BedChannel::Tfl, "L") - 1.0).abs() < 1e-12);
        assert!((m("5.1", BedChannel::Lw, "L") - (2.0f64 / 3.0).sqrt()).abs() < 1e-12);
        assert!((m("5.1", BedChannel::Lw, "Ls") - (1.0f64 / 3.0).sqrt()).abs() < 1e-12);
        assert!((m("7.1.2", BedChannel::Tfr, "R") - 1.0).abs() < 1e-12);
        assert!((m("7.1.4", BedChannel::Tsl, "Ltb") - h).abs() < 1e-12);
        assert!((m("5.1", BedChannel::Lb, "Ls") - 1.0).abs() < 1e-12);
        // the panner where the rules have nothing: C in 2.0 by rule, L by label
        assert!((m("2.0", BedChannel::C, "R") - h).abs() < 1e-12);
        assert!((m("7.1.4", BedChannel::L, "L") - 1.0).abs() < 1e-12);
        // LFE2 has no rule without an input layout: LFE1 by step 6
        assert!((m("5.1", BedChannel::LFE2, "LFE") - 1.0).abs() < 1e-12);
        assert_eq!(mirror("U+135"), "U-135");
        assert_eq!(mirror("M-060"), "M+060");
        assert_eq!(mirror("M+000"), "M+000");
        assert_eq!(mirror("LFE1"), "LFE1");
        // a fold loses power (the -3 dB of a side channel into one front
        // loudspeaker), never adds it, and LFE stays apart
        for l in &LAYOUTS {
            for ch in ALL {
                let g = bed_gains_with(l, ch, BedMode::MappingRules);
                let power: f64 = g.iter().map(|v| v * v).sum();
                assert!(power <= 1.0 + 1e-12, "{} {ch:?}: {power}", l.name);
                // and every channel sounds somewhere, but an LFE without an
                // LFE output
                let dropped = is_lfe(ch) && !l.speakers.iter().any(|s| s.lfe);
                assert_eq!(power > 0.25, !dropped, "{} {ch:?}: {power}", l.name);
                for (s, v) in l.speakers.iter().zip(&g) {
                    if s.lfe != is_lfe(ch) {
                        assert_eq!(*v, 0.0, "{} {ch:?} -> {}", l.name, s.name);
                    }
                }
            }
        }
    }

    /// Every bed channel in every layout keeps its power, and no non-LFE
    /// channel reaches an LFE output.
    #[test]
    fn every_channel_keeps_its_power() {
        for l in &LAYOUTS {
            for ch in ALL {
                let g = bed_gains(l, ch);
                let power: f64 = g.iter().map(|v| v * v).sum();
                let dropped = is_lfe(ch) && !l.speakers.iter().any(|s| s.lfe);
                let want = if dropped { 0.0 } else { 1.0 };
                assert!((power - want).abs() < 1e-12, "{} {ch:?}: {power}", l.name);
                for (s, v) in l.speakers.iter().zip(&g) {
                    if s.lfe != is_lfe(ch) {
                        assert_eq!(*v, 0.0, "{} {ch:?} -> {}", l.name, s.name);
                    }
                }
            }
        }
    }
}
