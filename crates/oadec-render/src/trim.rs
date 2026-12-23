//! Trims: the level an object loses on a layout with fewer loudspeakers
//! than the programme was mixed for, by where it is in the room.
//!
//! The rule is ETSI TS 103 448 V1.1.1 clause 5.3: the automatic trim of
//! pseudocode 16 and the trims a programme carries, per trim configuration,
//! of pseudocode 17, with one change measured against Dolby's consumer
//! renderer: above ear level a programme's surround trim gives way to
//! its height trim, `surround·min(1, 2Y)·(1 − Z) + height·Z`, where
//! pseudocode 17 adds the two (`surround·min(1, 2Y) + height·Z`). Dolby's
//! render followed that form to within 0.006 dB on 5.1, 7.1, 5.1.2, 7.1.2,
//! 5.1.4 and 7.1.4, at 38 points of the room under each of two sets of
//! trims, and the text's sum by up to 7.5 dB. A layout's trim configuration (`trim_cfg`) is the row
//! of its middle loudspeakers and the column of its top loudspeakers in
//! table 7, the numbering of the trim configurations of ETSI TS 103 420
//! clause 5.5.12; its largest automatic trim follows from the same counts
//! (table A.1). A layout of configuration 8 (four or more middle
//! loudspeakers and more than two top ones: 7.1.4, and 9.1.6 by its counts)
//! has no automatic trim, but takes the trims a programme gives that
//! configuration.
//!
//! The trim is computed in the coordinates of TS 103 448: X 0 at the left
//! wall to 1 at the right, Y 0 at the front wall to 1 at the back, Z 0 at
//! ear level to 1 at the ceiling; the renderer's x and y (−1 .. 1, y 1 at
//! the front) are X = (x + 1)/2 and Y = (1 − y)/2, and its z is Z. The
//! position is the object's, clipped to the room. An object below ear level
//! is trimmed as at ear level, where the panner puts it: measured on
//! Dolby's render, where the text takes |Z|. The centre trim follows by the
//! same reading and was not measured.
//!
//! Clause 5.3.2 gives a position by channel a trim of 1; the renderer trims
//! the bed channels it renders as objects as objects at their nominal
//! positions, as Dolby's render was measured to ([`crate::direct`]), and
//! leaves the others untrimmed.
//!
//! The 2.0 of a downmix is the Lo/Ro of the 5.1 ([`crate::SmallLayout`]):
//! it takes the 5.1's trim (configuration 1), and the stereo configuration's
//! (configuration 0) is not used. A 2.0 panned on its own two loudspeakers
//! ([`crate::SmallLayout::Direct`]) is configuration 0, centre trim and all.

use oadec_emdf::oamd::{TRIM_CONFIGS, TrimConfig, TrimElement};

use crate::layout::{Layout, layout};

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
    /// A choice per trim configuration (mode 2).
    PerConfiguration(Box<[TrimConfig; TRIM_CONFIGS]>),
}

impl Trims {
    /// The trims a trim element asks for. Its per-object `b_disable_trim`
    /// is not read here.
    #[must_use]
    pub fn from_element(element: &TrimElement) -> Self {
        match element.global_trim_mode {
            1 => Self::Off,
            2 => match <[TrimConfig; TRIM_CONFIGS]>::try_from(element.configs.clone()) {
                Ok(configs) => Self::PerConfiguration(Box::new(configs)),
                Err(_) => Self::Automatic,
            },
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

/// The stereo configuration, the only one with a centre trim.
const STEREO: usize = 0;

impl LayoutTrim {
    /// How `layout` itself is trimmed. The renderer trims the 2.0 of a
    /// downmix as the 5.1 it is folded from.
    #[must_use]
    pub fn of(layout: &Layout) -> Self {
        let (mid, top) = counts(layout);
        Self {
            configuration: configuration(mid, top),
            max_db: max_trim(mid, top),
        }
    }

    /// The trim in dB of an object at the renderer position `pos` (before
    /// any warp, finite; z below ear level counts as ear level), under
    /// `trims`.
    #[must_use]
    pub fn db(&self, trims: &Trims, pos: [f64; 3]) -> f64 {
        let x = ((pos[0] + 1.0) / 2.0).clamp(0.0, 1.0);
        let y = ((1.0 - pos[1]) / 2.0).clamp(0.0, 1.0);
        let z = pos[2].clamp(0.0, 1.0);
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
                    // pseudocode 17; a field not given is no trim
                    let value = |v: Option<f32>| f64::from(v.unwrap_or(0.0));
                    let surround = value(c.surround_db);
                    let trim_y = if y >= 0.5 {
                        surround
                    } else {
                        surround * 2.0 * y
                    };
                    let trim_c = if self.configuration == STEREO {
                        let (siz, tran) = (0.05, 0.1);
                        let away = ((x - 0.5).abs() - siz).max(y - siz).max(z - siz);
                        (1.0 - (away / tran).clamp(0.0, 1.0)) * value(c.centre_db)
                    } else {
                        0.0
                    };
                    // above ear level the surround trim gives way to the
                    // height trim, linearly in Z: Dolby's render, measured,
                    // where pseudocode 17 adds the two
                    trim_c + trim_y * (1.0 - z) + value(c.height_db) * z
                }
            }
        }
    }

    /// Pseudocode 16: full from Y = 0.6 back and towards Z = 1 from 0.2,
    /// the two shares added and at most the whole.
    fn automatic(&self, y: f64, z: f64) -> f64 {
        let g_y = (y / 0.6).clamp(0.0, 1.0);
        let g_z = ((z - 0.2) / 0.8).clamp(0.0, 1.0);
        self.max_db * (g_y + g_z).clamp(0.0, 1.0)
    }

    /// What of `trims` this layout does not apply: the balances of its
    /// configuration (TS 103 448 has no rule for them) and, when the layout
    /// is the 2.0 of a downmix (`folded_stereo`), the stereo configuration
    /// whenever the programme does not leave it to the automatic trim.
    /// Empty when nothing is left out.
    #[must_use]
    pub fn unapplied(&self, trims: &Trims, folded_stereo: bool) -> Vec<&'static str> {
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
        if folded_stereo && !configs[STEREO].default_trim {
            left.push("the trims of the stereo configuration");
        }
        left
    }
}

/// The trim configuration and largest automatic trim of the layout called
/// `name`, for documents and tests.
#[must_use]
pub fn layout_trim(name: &str) -> Option<LayoutTrim> {
    layout(name).map(LayoutTrim::of)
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
            ("2.0", 0, -4.5),
            ("5.1", 1, -3.0),
            ("7.1", 2, -1.5),
            ("5.1.2", 4, -2.25),
            ("7.1.2", 5, -0.75),
            ("5.1.4", 7, -1.5),
            ("7.1.4", 8, 0.0),
            ("9.1.6", 8, 0.0),
        ] {
            let t = layout_trim(name).unwrap();
            assert_eq!(t.configuration, configuration, "{name}");
            assert!((t.max_db - max_db).abs() < 1e-12, "{name} {}", t.max_db);
        }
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

    /// Pseudocode 17 as Dolby's render applies it: the surround trim whole
    /// from Y = 0.5 back and linear in front of it, giving way to the height
    /// trim linearly in Z; a configuration of the automatic trim, or of
    /// none, and the other modes.
    #[test]
    fn the_trims_of_a_programme_follow_pseudocode_17_as_measured() {
        let t = layout_trim("5.1.2").unwrap();
        let mut configs = [TrimConfig::default(); TRIM_CONFIGS];
        configs[4] = config(Some(-6.0), Some(-2.0));
        let custom = Trims::PerConfiguration(Box::new(configs));
        assert_eq!(t.db(&custom, [0.0, 1.0, 0.0]), 0.0);
        assert!((t.db(&custom, [0.0, 0.0, 0.0]) + 6.0).abs() < 1e-12);
        assert!((t.db(&custom, [0.0, 0.5, 0.0]) + 3.0).abs() < 1e-12);
        // half way up at the back: half of each, where the text adds them
        // to -7 dB
        assert!((t.db(&custom, [0.0, -1.0, 0.5]) + 4.0).abs() < 1e-12);
        // at the ceiling the height trim alone, at the front too
        assert!((t.db(&custom, [0.0, -1.0, 1.0]) + 2.0).abs() < 1e-12);
        assert!((t.db(&custom, [0.0, 1.0, 1.0]) + 2.0).abs() < 1e-12);
        // a quarter of the way back (Y = 0.25), a quarter of the way up
        assert!((t.db(&custom, [0.0, 0.5, 0.25]) - (-3.0 * 0.75 - 0.5)).abs() < 1e-12);
        // a configuration without values trims nothing
        assert_eq!(
            layout_trim("5.1").unwrap().db(&custom, [0.0, -1.0, 1.0]),
            0.0
        );
        configs[4] = TrimConfig {
            default_trim: true,
            ..TrimConfig::default()
        };
        let auto = Trims::PerConfiguration(Box::new(configs));
        let p = [0.3, 0.4, 0.5];
        assert_eq!(t.db(&auto, p), t.db(&Trims::Automatic, p));
        configs[4] = TrimConfig {
            disable_trim: true,
            surround_db: Some(-6.0),
            ..TrimConfig::default()
        };
        assert_eq!(t.db(&Trims::PerConfiguration(Box::new(configs)), p), 0.0);
        assert_eq!(t.db(&Trims::Off, p), 0.0);
    }

    /// The 2.0 of a downmix takes the configuration of the 5.1 and says
    /// that it leaves the stereo one out, whenever the programme gives that
    /// one anything but the automatic trim (0 dB too); a 2.0 of its own is
    /// the stereo configuration.
    #[test]
    fn a_folded_stereo_is_trimmed_as_its_51() {
        let mut configs = [TrimConfig::default(); TRIM_CONFIGS];
        configs[0] = config(Some(-9.0), None);
        configs[1] = config(Some(-3.0), None);
        let trims = Trims::PerConfiguration(Box::new(configs));
        let five = layout_trim("5.1").unwrap();
        assert!((five.db(&trims, [0.0, -1.0, 0.0]) + 3.0).abs() < 1e-12);
        let left = ["the trims of the stereo configuration"];
        assert_eq!(five.unapplied(&trims, true), left);
        assert!(five.unapplied(&trims, false).is_empty());
        let direct = layout_trim("2.0").unwrap();
        assert!((direct.db(&trims, [0.0, -1.0, 0.0]) + 9.0).abs() < 1e-12);
        // no value is 0 dB, which is not the automatic trim either
        configs[0] = TrimConfig::default();
        let zero = Trims::PerConfiguration(Box::new(configs));
        assert_eq!(five.unapplied(&zero, true), left);
        configs[0].default_trim = true;
        let auto = Trims::PerConfiguration(Box::new(configs));
        assert!(five.unapplied(&auto, true).is_empty());
    }

    /// Configuration 8 has no automatic trim but takes the programme's
    /// trims, and its balance is said to be left out.
    #[test]
    fn configuration_8_takes_the_programmes_trims() {
        let t = layout_trim("7.1.4").unwrap();
        let back = [0.0, -1.0, 1.0];
        assert_eq!(t.db(&Trims::Automatic, back), 0.0);
        let mut configs = [TrimConfig::default(); TRIM_CONFIGS];
        configs[8] = TrimConfig {
            balance_listener: Some(oadec_emdf::oamd::Balance {
                sign: 1,
                amount: 0.5,
            }),
            ..config(Some(-3.0), Some(-2.0))
        };
        let trims = Trims::PerConfiguration(Box::new(configs));
        // at the ceiling the height trim alone
        assert!((t.db(&trims, back) + 2.0).abs() < 1e-12);
        assert!((t.db(&trims, [0.0, -1.0, 0.0]) + 3.0).abs() < 1e-12);
        assert_eq!(t.unapplied(&trims, false), ["a balance"]);
    }

    /// Dolby's render of a programme's own trims, measured (round 11,
    /// package P2b: an object at points of the room encoded to E-AC-3 JOC
    /// by Dolby's encoder at its grid of x, y in 62nds and z in 15ths, and
    /// rendered by Dolby's consumer renderer; its level against the same
    /// object at the front left at ear level). Two sets of trims, surround
    /// −4.5 dB and height −7.5 dB, and surround −7.5 dB and height −1.5 dB,
    /// in each configuration of the six layouts; the levels were the same
    /// on all six to 0.001 dB. Pseudocode 17's sum is up to 5.5 dB away at
    /// these points.
    #[test]
    fn the_trims_of_a_programme_meet_dolbys_render() {
        // renderer position; Dolby's level in dB under each set
        let measured: [([f64; 3], f64, f64); 5] = [
            ([-1.0, 16.0 / 31.0, 8.0 / 15.0], -5.0218, -2.4911),
            ([-1.0, 0.0, 11.0 / 15.0], -6.6954, -3.1005),
            ([-1.0, 8.0 / 31.0, 11.0 / 15.0], -6.3873, -2.5818),
            ([-0.741_94, -0.741_94, 11.0 / 15.0], -6.6954, -3.1005),
            ([-1.0, 25.0 / 31.0, 4.0 / 15.0], -2.6368, -1.4587),
        ];
        for name in ["5.1", "7.1", "5.1.2", "7.1.2", "5.1.4", "7.1.4"] {
            let t = layout_trim(name).unwrap();
            let set = |surround: f32, height: f32| {
                let mut configs = [TrimConfig::default(); TRIM_CONFIGS];
                configs[t.configuration] = config(Some(surround), Some(height));
                Trims::PerConfiguration(Box::new(configs))
            };
            let (a, b) = (set(-4.5, -7.5), set(-7.5, -1.5));
            for (p, dolby_a, dolby_b) in measured {
                let (got_a, got_b) = (t.db(&a, p), t.db(&b, p));
                assert!((got_a - dolby_a).abs() < 0.01, "{name} {p:?}: {got_a}");
                assert!((got_b - dolby_b).abs() < 0.01, "{name} {p:?}: {got_b}");
            }
        }
    }

    /// The height share does not count below ear level: the trim is that of
    /// ear level, the surround share whole.
    #[test]
    fn below_ear_level_the_trim_is_that_of_ear_level() {
        let t = layout_trim("5.1").unwrap();
        let mut configs = [TrimConfig::default(); TRIM_CONFIGS];
        configs[1] = config(Some(-4.0), Some(-6.0));
        let own = Trims::PerConfiguration(Box::new(configs));
        for z in [-1.0, -0.5, -0.1, 0.0] {
            assert_eq!(t.db(&Trims::Automatic, [0.0, 1.0, z]), 0.0, "{z}");
            assert!((t.db(&Trims::Automatic, [0.0, -1.0, z]) + 3.0).abs() < 1e-12);
            assert_eq!(t.db(&own, [0.0, 1.0, z]), 0.0, "{z}");
            assert!((t.db(&own, [0.0, -1.0, z]) + 4.0).abs() < 1e-12, "{z}");
        }
    }

    /// The same where a configuration is marked default, for the centre trim,
    /// and at most the ceiling above.
    #[test]
    fn every_trim_takes_its_height_from_ear_level_to_the_ceiling() {
        let mut configs = [TrimConfig::default(); TRIM_CONFIGS];
        configs[0].centre_db = Some(-6.0);
        configs[1].default_trim = true;
        configs[4] = config(Some(-4.0), Some(-6.0));
        let own = Trims::PerConfiguration(Box::new(configs));
        let at = |name: &str, p: [f64; 3]| layout_trim(name).unwrap().db(&own, p);
        for z in [-1.0, -0.5] {
            assert_eq!(at("5.1", [0.0, 1.0, z]), 0.0);
            assert_eq!(at("2.0", [0.0, 1.0, z]), at("2.0", [0.0, 1.0, 0.0]));
        }
        assert_eq!(at("5.1.2", [0.0, -1.0, 1.5]), at("5.1.2", [0.0, -1.0, 1.0]));
    }

    /// Pseudocode 17's centre trim, of the stereo configuration alone: whole
    /// within 0.05 of the front centre at ear level, none from 0.15 away.
    #[test]
    fn the_centre_trim_is_of_the_front_centre() {
        let mut configs = [TrimConfig::default(); TRIM_CONFIGS];
        configs[0].centre_db = Some(-6.0);
        configs[1].centre_db = Some(-6.0);
        let trims = Trims::PerConfiguration(Box::new(configs));
        let stereo = layout_trim("2.0").unwrap();
        assert!((stereo.db(&trims, [0.0, 1.0, 0.0]) + 6.0).abs() < 1e-12);
        // X = 0.55 + 0.05: half way out of the transition
        assert!((stereo.db(&trims, [0.2, 1.0, 0.0]) + 3.0).abs() < 1e-9);
        assert_eq!(stereo.db(&trims, [0.3, 1.0, 0.0]), 0.0);
        assert_eq!(stereo.db(&trims, [0.0, 0.7, 0.0]), 0.0);
        assert_eq!(stereo.db(&trims, [0.0, 1.0, 0.3]), 0.0);
        assert_eq!(layout_trim("5.1").unwrap().db(&trims, [0.0, 1.0, 0.0]), 0.0);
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
        let configs = [config(Some(-3.0), None); TRIM_CONFIGS];
        assert_eq!(
            Trims::from_element(&element(2, configs.to_vec())),
            Trims::PerConfiguration(Box::new(configs))
        );
        // a set of another length (none the parser makes) is not read
        assert_eq!(
            Trims::from_element(&element(2, configs[..3].to_vec())),
            Trims::Automatic
        );
    }

    /// A balance of the layout's configuration is said to be left out.
    #[test]
    fn a_balance_is_not_applied() {
        let mut configs = [TrimConfig::default(); TRIM_CONFIGS];
        configs[2] = TrimConfig {
            balance_listener: Some(oadec_emdf::oamd::Balance {
                sign: 1,
                amount: 0.5,
            }),
            ..TrimConfig::default()
        };
        let trims = Trims::PerConfiguration(Box::new(configs));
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
