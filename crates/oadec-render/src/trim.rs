//! Trims: the level an element loses on a layout with fewer loudspeakers
//! than the programme was mixed for, by where it is in the room.
//!
//! The rule is ETSI TS 103 448 V1.1.1 clause 5.3: the automatic trim of
//! pseudocode 16 and the trims a programme carries, per trim configuration,
//! of pseudocode 17. A layout's trim configuration (`trim_cfg`) is the row
//! of its middle loudspeakers and the column of its top loudspeakers in
//! table 7, the numbering of the trim configurations of ETSI TS 103 420
//! clause 5.5.12; its largest automatic trim follows from the same counts
//! (table A.1).
//!
//! The trim is computed in the coordinates of TS 103 448: Y 0 at the front
//! wall to 1 at the back, |Z| 0 at ear level to 1 at the ceiling; the
//! renderer's y (1 front .. −1 back) is Y = (1 − y)/2 and its z is |Z|. X
//! plays no part.
//!
//! 2.0 is the Lo/Ro of the 5.1 ([`crate::SmallLayout`]): it takes the 5.1's
//! trim (configuration 1), not the stereo one, and the stereo
//! configuration's values (configuration 0, with its centre trim) are not
//! used. A layout of configuration 8 (four or more middle loudspeakers and
//! more than two top ones, 7.1.4 and 9.1.6) is the layout the programme is
//! mixed for and is not trimmed.

use oadec_emdf::oamd::{TRIM_CONFIGS, TrimConfig, TrimElement};

use crate::layout::{Layout, layout};

/// The configuration of a layout that is not trimmed (table 7: four or more
/// middle loudspeakers, more than two top ones).
const UNTRIMMED: usize = 8;

/// The trims a programme asks for, as the last trim element gave them
/// (TS 103 420 clause 5.5.12 `global_trim_mode`).
#[derive(Debug, Clone, PartialEq, Default)]
pub enum Trims {
    /// The automatic trim (mode 0, and the reserved mode 3), which a
    /// programme without a trim element has too.
    #[default]
    Automatic,
    /// No trim (mode 1).
    Off,
    /// A choice per trim configuration (mode 2), [`TRIM_CONFIGS`] of them.
    PerConfiguration(Vec<TrimConfig>),
}

impl Trims {
    /// The trims a trim element asks for.
    #[must_use]
    pub fn from_element(element: &TrimElement) -> Self {
        match element.global_trim_mode {
            1 => Self::Off,
            2 if element.configs.len() == TRIM_CONFIGS => {
                Self::PerConfiguration(element.configs.clone())
            }
            _ => Self::Automatic,
        }
    }
}

/// How a layout is trimmed.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LayoutTrim {
    /// The trim configuration of table 7 (TS 103 420 clause 5.5.12).
    pub configuration: usize,
    /// The largest automatic trim, in dB (pseudocode 16 `max_trim`).
    pub max_db: f64,
}

/// The middle and top loudspeakers of `layout` as table A.1 counts them:
/// the ear-level ones behind the front wall, and those at the ceiling.
fn counts(layout: &Layout) -> (usize, usize) {
    let speakers = layout.speakers.iter().filter(|s| !s.lfe);
    let mid = speakers
        .clone()
        .filter(|s| s.position[2] == 0.0 && s.position[1] < 1.0)
        .count();
    let top = speakers.filter(|s| s.position[2] == 1.0).count();
    (mid, top)
}

/// Table 7: the row of `mid` (0, 2 or 3, 4 or more) and the column of `top`
/// (0, 2, more than 2).
const fn configuration(mid: usize, top: usize) -> usize {
    let row = if mid >= 4 {
        2
    } else if mid >= 2 {
        1
    } else {
        0
    };
    let column = if top > 2 {
        2
    } else if top >= 2 {
        1
    } else {
        0
    };
    row + 3 * column
}

/// Pseudocode 16: `min(0, −4.5 + 3·min(1, mid/4) + 1.5·min(1, top/4))`.
fn max_trim(mid: usize, top: usize) -> f64 {
    let part = |n: usize| (n as f64 / 4.0).min(1.0);
    (-4.5 + 3.0 * part(mid) + 1.5 * part(top)).min(0.0)
}

impl LayoutTrim {
    /// How `layout` is trimmed, or `None` when it is not (configuration 8).
    /// 2.0 is trimmed as the 5.1 it is folded from.
    #[must_use]
    pub fn of(layout: &Layout) -> Option<Self> {
        let counted = if layout.name == "2.0" {
            crate::layout::layout("5.1").expect("a layout")
        } else {
            layout
        };
        let (mid, top) = counts(counted);
        let configuration = configuration(mid, top);
        (configuration != UNTRIMMED).then(|| Self {
            configuration,
            max_db: max_trim(mid, top),
        })
    }

    /// The trim in dB of an element at the renderer position `pos` (before
    /// any warp), under `trims`.
    #[must_use]
    pub fn db(&self, trims: &Trims, pos: [f64; 3]) -> f64 {
        let y = ((1.0 - pos[1]) / 2.0).clamp(0.0, 1.0);
        let z = pos[2].abs().min(1.0);
        match trims {
            Trims::Off => 0.0,
            Trims::Automatic => self.automatic(y, z),
            Trims::PerConfiguration(configs) => {
                let c = &configs[self.configuration];
                if c.default_trim {
                    self.automatic(y, z)
                } else if c.disable_trim {
                    0.0
                } else {
                    // pseudocode 17; a field not given is no trim, and the
                    // centre trim is of the stereo configuration alone
                    let surround = f64::from(c.surround_db.unwrap_or(0.0));
                    let height = f64::from(c.height_db.unwrap_or(0.0));
                    let trim_y = if y >= 0.5 {
                        surround
                    } else {
                        surround * 2.0 * y
                    };
                    trim_y + height * z
                }
            }
        }
    }

    /// Pseudocode 16: full from Y = 0.6 back and towards |Z| = 1 from 0.2,
    /// the two shares added and at most the whole.
    fn automatic(&self, y: f64, z: f64) -> f64 {
        let g_y = (y / 0.6).clamp(0.0, 1.0);
        let g_z = ((z - 0.2) / 0.8).clamp(0.0, 1.0);
        self.max_db * (g_y + g_z).clamp(0.0, 1.0)
    }

    /// What of `trims` this layout does not apply: the balances of its
    /// configuration (TS 103 448 has no rule for them) and, on 2.0, the
    /// values of the stereo configuration. Empty when nothing is left out.
    #[must_use]
    pub fn unapplied(&self, trims: &Trims, stereo: bool) -> Vec<&'static str> {
        let Trims::PerConfiguration(configs) = trims else {
            return Vec::new();
        };
        let mut left = Vec::new();
        let c = &configs[self.configuration];
        if !c.default_trim
            && !c.disable_trim
            && (c.balance_top_bottom.is_some() || c.balance_listener.is_some())
        {
            left.push("a balance");
        }
        let s = &configs[0];
        if stereo && !s.default_trim && *s != TrimConfig::default() {
            left.push("the trims of the stereo configuration");
        }
        left
    }
}

/// The trim configuration and largest automatic trim of the layout called
/// `name`, for documents and tests.
#[must_use]
pub fn layout_trim(name: &str) -> Option<LayoutTrim> {
    layout(name).and_then(LayoutTrim::of)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(surround: Option<f32>, height: Option<f32>) -> TrimConfig {
        TrimConfig {
            surround_db: surround,
            height_db: height,
            ..TrimConfig::default()
        }
    }

    /// Table A.1 and table 7, from the counts of each layout.
    #[test]
    fn layouts_have_the_configuration_and_trim_of_table_a1() {
        for (name, configuration, max_db) in [
            ("2.0", 1, -3.0),
            ("5.1", 1, -3.0),
            ("7.1", 2, -1.5),
            ("5.1.2", 4, -2.25),
            ("7.1.2", 5, -0.75),
            ("5.1.4", 7, -1.5),
        ] {
            let t = layout_trim(name).unwrap();
            assert_eq!(t.configuration, configuration, "{name}");
            assert!((t.max_db - max_db).abs() < 1e-12, "{name} {}", t.max_db);
        }
        assert_eq!(layout_trim("7.1.4"), None);
        assert_eq!(layout_trim("9.1.6"), None);
        // the formula itself, where no layout of the renderer is
        assert!((max_trim(0, 0) + 4.5).abs() < 1e-12);
        assert!((max_trim(4, 3) + 0.375).abs() < 1e-12);
        assert_eq!(max_trim(7, 9), 0.0);
        assert_eq!(configuration(0, 0), 0);
        assert_eq!(configuration(3, 2), 4);
        assert_eq!(configuration(4, 3), 8);
    }

    /// The automatic trim: none at the front at ear level, the whole from
    /// Y = 0.6 back or at the ceiling, linear in between, never more than
    /// the whole, and X plays no part.
    #[test]
    fn the_automatic_trim_follows_pseudocode_16() {
        let t = layout_trim("5.1").unwrap();
        let a = Trims::Automatic;
        let db = |p: [f64; 3]| t.db(&a, p);
        assert_eq!(db([0.0, 1.0, 0.0]), 0.0);
        assert_eq!(db([-1.0, 1.0, 0.0]), db([1.0, 1.0, 0.0]));
        // y = 0 is Y = 0.5: 5/6 of the whole
        assert!((db([-1.0, 0.0, 0.0]) + 2.5).abs() < 1e-12);
        // Y = 0.6 and further back: the whole
        assert!((db([0.0, -0.2, 0.0]) + 3.0).abs() < 1e-12);
        assert!((db([0.0, -1.0, 0.0]) + 3.0).abs() < 1e-12);
        // the height share starts above 0.2
        assert_eq!(db([0.0, 1.0, 0.2]), 0.0);
        assert!((db([0.0, 1.0, 0.6]) + 1.5).abs() < 1e-12);
        assert!((db([0.0, 1.0, 1.0]) + 3.0).abs() < 1e-12);
        // added, at most the whole
        assert!((db([0.0, 0.0, 0.6]) + 3.0).abs() < 1e-12);
        assert!((db([0.0, 0.7, 0.6]) + 2.25).abs() < 1e-12);
        assert!((db([0.0, -1.0, 1.0]) + 3.0).abs() < 1e-12);
        // Y = 0.15: a quarter of the whole
        assert!((db([0.0, 0.7, 0.0]) + 0.75).abs() < 1e-12);
    }

    /// Pseudocode 17: the surround trim whole from Y = 0.5 back and linear
    /// in front of it, the height trim times |Z|; a configuration of the
    /// automatic trim, or of none, and the other modes.
    #[test]
    fn the_trims_of_a_programme_follow_pseudocode_17() {
        let t = layout_trim("5.1.2").unwrap();
        let mut configs = vec![TrimConfig::default(); TRIM_CONFIGS];
        configs[4] = config(Some(-6.0), Some(-2.0));
        let custom = Trims::PerConfiguration(configs.clone());
        assert_eq!(t.db(&custom, [0.0, 1.0, 0.0]), 0.0);
        assert!((t.db(&custom, [0.0, 0.0, 0.0]) + 6.0).abs() < 1e-12);
        assert!((t.db(&custom, [0.0, 0.5, 0.0]) + 3.0).abs() < 1e-12);
        assert!((t.db(&custom, [0.0, -1.0, 0.5]) + 7.0).abs() < 1e-12);
        // a configuration without values trims nothing
        assert_eq!(
            layout_trim("5.1").unwrap().db(&custom, [0.0, -1.0, 1.0]),
            0.0
        );
        configs[4] = TrimConfig {
            default_trim: true,
            ..TrimConfig::default()
        };
        let auto = Trims::PerConfiguration(configs.clone());
        let p = [0.3, 0.4, 0.5];
        assert_eq!(t.db(&auto, p), t.db(&Trims::Automatic, p));
        configs[4] = TrimConfig {
            disable_trim: true,
            surround_db: Some(-6.0),
            ..TrimConfig::default()
        };
        assert_eq!(t.db(&Trims::PerConfiguration(configs), p), 0.0);
        assert_eq!(t.db(&Trims::Off, p), 0.0);
    }

    /// 2.0 takes the configuration of the 5.1, not the stereo one.
    #[test]
    fn stereo_is_trimmed_as_its_51() {
        let mut configs = vec![TrimConfig::default(); TRIM_CONFIGS];
        configs[0] = config(Some(-9.0), None);
        configs[1] = config(Some(-3.0), None);
        let trims = Trims::PerConfiguration(configs);
        let stereo = layout_trim("2.0").unwrap();
        assert!((stereo.db(&trims, [0.0, -1.0, 0.0]) + 3.0).abs() < 1e-12);
        assert_eq!(
            stereo.unapplied(&trims, true),
            ["the trims of the stereo configuration"]
        );
        assert!(
            layout_trim("5.1")
                .unwrap()
                .unapplied(&trims, false)
                .is_empty()
        );
    }

    /// The modes of a trim element.
    #[test]
    fn trim_elements_name_their_trims() {
        let element = |mode: u8, configs: Vec<TrimConfig>| TrimElement {
            warp_mode: 0,
            reserved: 0,
            global_trim_mode: mode,
            configs,
            disable_per_object: None,
        };
        assert_eq!(Trims::from_element(&element(0, vec![])), Trims::Automatic);
        assert_eq!(Trims::from_element(&element(1, vec![])), Trims::Off);
        assert_eq!(Trims::from_element(&element(3, vec![])), Trims::Automatic);
        let configs = vec![config(Some(-3.0), None); TRIM_CONFIGS];
        assert_eq!(
            Trims::from_element(&element(2, configs.clone())),
            Trims::PerConfiguration(configs)
        );
    }

    /// A balance of the layout's configuration is said to be left out.
    #[test]
    fn a_balance_is_not_applied() {
        let mut configs = vec![TrimConfig::default(); TRIM_CONFIGS];
        configs[2] = TrimConfig {
            balance_listener: Some(oadec_emdf::oamd::Balance {
                sign: 1,
                amount: 0.5,
            }),
            ..TrimConfig::default()
        };
        let trims = Trims::PerConfiguration(configs);
        assert_eq!(
            layout_trim("7.1").unwrap().unapplied(&trims, false),
            ["a balance"]
        );
        assert!(
            layout_trim("5.1")
                .unwrap()
                .unapplied(&trims, false)
                .is_empty()
        );
    }
}
