//! Loudspeaker layouts and the Cartesian positions the panner works with.
//!
//! The ITU-R BS.2051-3 layouts take their positions from ITU-R BS.2127-1
//! clause 11.2 (tables 5 to 14). 7.1.2 and 9.1.6 are not BS.2051 systems and
//! have no table there: their extra loudspeakers sit where ETSI TS 103 420
//! table B.10 puts the bed channel of the same role (top middle at the top
//! side position, wides at y = 0.677419), which keeps the rows and planes the
//! clause 7.3.10 panner needs.
//!
//! The channels of each layout are in the bit order of the WAVE channel mask
//! (front, LFE, back, side, top front, top back), with the top middle and
//! wide pairs, which have no bit, after them.

/// One output channel of a layout.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Speaker {
    /// Short channel name (`L`, `Lss`, `Ltf`, ...).
    pub name: &'static str,
    /// ITU-R BS.2051 label (`M+030`, ...). The loudspeakers of the two
    /// layouts BS.2051 does not define carry the label of the BS.2051
    /// loudspeaker of the same role (top middle `U+090`, wide `M+060`).
    pub label: &'static str,
    /// Allocentric (Cartesian) position: x -1 left .. 1 right, y -1 back ..
    /// 1 front, z 0 ear level .. 1 ceiling. Unused for an LFE channel.
    pub position: [f64; 3],
    /// Low-frequency effects channel: no object is panned to it.
    pub lfe: bool,
}

/// A loudspeaker layout.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Layout {
    /// The name the renderer is asked for (`7.1.4`).
    pub name: &'static str,
    /// The ITU-R BS.2051-3 system (`4+7+0`), if the layout is one.
    pub itu: Option<&'static str>,
    /// The channels, in output order.
    pub speakers: &'static [Speaker],
}

impl Layout {
    /// Output channels.
    #[must_use]
    pub const fn channels(&self) -> usize {
        self.speakers.len()
    }

    /// The channel names in output order.
    #[must_use]
    pub fn names(&self) -> Vec<&'static str> {
        self.speakers.iter().map(|s| s.name).collect()
    }

    /// Index of the channel called `name`.
    #[must_use]
    pub fn index(&self, name: &str) -> Option<usize> {
        self.speakers.iter().position(|s| s.name == name)
    }
}

const fn sp(name: &'static str, label: &'static str, x: f64, y: f64, z: f64) -> Speaker {
    Speaker {
        name,
        label,
        position: [x, y, z],
        lfe: false,
    }
}

const fn lfe(name: &'static str, label: &'static str) -> Speaker {
    Speaker {
        name,
        label,
        position: [-1.0, 1.0, -1.0],
        lfe: true,
    }
}

const L: Speaker = sp("L", "M+030", -1.0, 1.0, 0.0);
const R: Speaker = sp("R", "M-030", 1.0, 1.0, 0.0);
const C: Speaker = sp("C", "M+000", 0.0, 1.0, 0.0);
const LFE: Speaker = lfe("LFE", "LFE1");
const LS_110: Speaker = sp("Ls", "M+110", -1.0, -1.0, 0.0);
const RS_110: Speaker = sp("Rs", "M-110", 1.0, -1.0, 0.0);
const LSS: Speaker = sp("Lss", "M+090", -1.0, 0.0, 0.0);
const RSS: Speaker = sp("Rss", "M-090", 1.0, 0.0, 0.0);
const LRS: Speaker = sp("Lrs", "M+135", -1.0, -1.0, 0.0);
const RRS: Speaker = sp("Rrs", "M-135", 1.0, -1.0, 0.0);
const LTF_030: Speaker = sp("Ltf", "U+030", -1.0, 1.0, 1.0);
const RTF_030: Speaker = sp("Rtf", "U-030", 1.0, 1.0, 1.0);
const LTB_110: Speaker = sp("Ltb", "U+110", -1.0, -1.0, 1.0);
const RTB_110: Speaker = sp("Rtb", "U-110", 1.0, -1.0, 1.0);
const LTF_045: Speaker = sp("Ltf", "U+045", -1.0, 1.0, 1.0);
const RTF_045: Speaker = sp("Rtf", "U-045", 1.0, 1.0, 1.0);
const LTB_135: Speaker = sp("Ltb", "U+135", -1.0, -1.0, 1.0);
const RTB_135: Speaker = sp("Rtb", "U-135", 1.0, -1.0, 1.0);
const LTM: Speaker = sp("Ltm", "U+090", -1.0, 0.0, 1.0);
const RTM: Speaker = sp("Rtm", "U-090", 1.0, 0.0, 1.0);
const LW: Speaker = sp("Lw", "M+060", -1.0, 0.677_419, 0.0);
const RW: Speaker = sp("Rw", "M-060", 1.0, 0.677_419, 0.0);

/// The layouts the renderer knows, by name.
pub const LAYOUTS: [Layout; 8] = [
    Layout {
        name: "2.0",
        itu: Some("0+2+0"),
        speakers: &[L, R],
    },
    Layout {
        name: "5.1",
        itu: Some("0+5+0"),
        speakers: &[L, R, C, LFE, LS_110, RS_110],
    },
    Layout {
        name: "5.1.2",
        itu: Some("2+5+0"),
        speakers: &[L, R, C, LFE, LS_110, RS_110, LTF_030, RTF_030],
    },
    Layout {
        name: "5.1.4",
        itu: Some("4+5+0"),
        speakers: &[
            L, R, C, LFE, LS_110, RS_110, LTF_030, RTF_030, LTB_110, RTB_110,
        ],
    },
    Layout {
        name: "7.1",
        itu: Some("0+7+0"),
        speakers: &[L, R, C, LFE, LRS, RRS, LSS, RSS],
    },
    Layout {
        name: "7.1.2",
        itu: None,
        speakers: &[L, R, C, LFE, LRS, RRS, LSS, RSS, LTM, RTM],
    },
    Layout {
        name: "7.1.4",
        itu: Some("4+7+0"),
        speakers: &[
            L, R, C, LFE, LRS, RRS, LSS, RSS, LTF_045, RTF_045, LTB_135, RTB_135,
        ],
    },
    Layout {
        name: "9.1.6",
        itu: None,
        speakers: &[
            L, R, C, LFE, LRS, RRS, LSS, RSS, LTF_045, RTF_045, LTB_135, RTB_135, LTM, RTM, LW, RW,
        ],
    },
];

/// The layout called `name` (`2.0`, `5.1`, `5.1.2`, `5.1.4`, `7.1`, `7.1.2`,
/// `7.1.4`, `9.1.6`).
#[must_use]
pub fn layout(name: &str) -> Option<&'static Layout> {
    LAYOUTS.iter().find(|l| l.name == name)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every name is unique within its layout and every layout has the
    /// channel count its name says.
    #[test]
    fn layouts_have_the_counts_their_names_say() {
        for l in &LAYOUTS {
            let parts: Vec<usize> = l.name.split('.').map(|p| p.parse().unwrap()).collect();
            let total: usize = parts.iter().sum();
            assert_eq!(l.channels(), total, "{}", l.name);
            let lfe = l.speakers.iter().filter(|s| s.lfe).count();
            assert_eq!(lfe, parts[1], "{}", l.name);
            let names = l.names();
            for (i, n) in names.iter().enumerate() {
                assert!(!names[..i].contains(n), "{} repeats {n}", l.name);
            }
        }
        assert_eq!(layout("7.1.4").unwrap().itu, Some("4+7+0"));
        // output order: the WAVE mask order, back pair before side pair
        assert_eq!(
            layout("7.1.4").unwrap().names(),
            [
                "L", "R", "C", "LFE", "Lrs", "Rrs", "Lss", "Rss", "Ltf", "Rtf", "Ltb", "Rtb"
            ]
        );
        assert_eq!(
            layout("9.1.6").unwrap().names()[12..],
            ["Ltm", "Rtm", "Lw", "Rw"]
        );
        assert_eq!(
            layout("5.1").unwrap().names(),
            ["L", "R", "C", "LFE", "Ls", "Rs"]
        );
        assert!(layout("22.2").is_none());
    }

    /// Clause 7.3.10 needs every loudspeaker on the surface of the room cube
    /// and, on a row strictly between the front and back walls, loudspeakers
    /// at x = -1 and x = 1.
    #[test]
    fn positions_meet_the_conditions_of_the_point_panner() {
        for l in &LAYOUTS {
            let speakers: Vec<_> = l.speakers.iter().filter(|s| !s.lfe).collect();
            for s in &speakers {
                let [x, y, z] = s.position;
                // the walls, the ceiling and the floor; the ear-level plane
                // z = 0 crosses the room and is no surface
                let on_surface = x.abs() == 1.0 || y.abs() == 1.0 || z.abs() == 1.0;
                assert!(on_surface, "{} {}", l.name, s.name);
            }
            for s in &speakers {
                let [_, y, z] = s.position;
                if y.abs() < 1.0 {
                    let row: Vec<f64> = speakers
                        .iter()
                        .filter(|o| o.position[1] == y && o.position[2] == z)
                        .map(|o| o.position[0])
                        .collect();
                    assert!(row.contains(&-1.0) && row.contains(&1.0), "{}", l.name);
                }
            }
        }
    }
}
