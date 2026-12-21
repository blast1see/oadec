//! Loudspeaker layouts and the Cartesian positions the panner works with.
//!
//! The positions are the panner targets of ETSI TS 103 448 V1.1.1 annex A
//! (tables A.2 to A.8), which are for the panner's own use and are not where
//! the loudspeakers stand in a room: 2.0, 5.1, 5.1.2, 5.1.4, 7.1, 7.1.2 and
//! 7.1.4. Where they differ from ITU-R BS.2127-1 clause 11.2 (tables 5 to
//! 14), which the renderer took before:
//!
//! - the top loudspeakers of 5.1.4 and 7.1.4 are a quarter of the room in
//!   from the walls, and so is the top middle pair of 5.1.2 and 7.1.2 from
//!   the side walls, not on the walls. The quarter is that of the OAMD
//!   position code: 15/62 and 47/62 of the room (x = ∓16/31, y = ±16/31),
//!   not 0.25 and 0.75 as the tables print it. This is measured Dolby
//!   behaviour (round 12, package P1: an object at 40 points under the four
//!   layouts, every loudspeaker within 0.01 dB; 0.25 and 0.75 have the
//!   quiet side of a pair up to 5.7 dB too low, counting the loudspeakers
//!   they have above −35 dB, and more below that);
//! - the surround pair of 5.1.2 and 5.1.4 is at the side, y = 0; the 5.1
//!   itself keeps it at the back and reaches annex A's 5.1 by the warp of
//!   its downmix ([`crate::SmallLayout`]), and objects under the warp mode
//!   `normal` are panned with the pair of 5.1.2 and 5.1.4 at the back too
//!   (the same place); the warp of
//!   [`crate::WarpMode::Warping`] takes the room's front half to the front
//!   row and the surround row, which is where annex A puts the surrounds;
//! - 5.1.2 has a top middle pair (`Ltm`, `Rtm`, U+090), as annex A's 3/2/2,
//!   not a top front one.
//!
//! For 9.1.6, the top front and back targets are those of 7.1.4, and the
//! top middle targets are those of 7.1.2. Round 14 measured these positions
//! with a point object in TrueHD Atmos and E-AC-3 JOC. The ear-level positions
//! of ITU-R BS.2127-1 clause 11.2 agree with the corresponding bed positions
//! in ETSI TS 103 420 table B.10, which also gives the wides at y = 0.677419.
//!
//! The channels of each layout are in the bit order of the WAVE channel mask
//! (front, LFE, back, side, top front, top back), with the top middle and
//! wide pairs, which have no bit, after them.

/// One output channel of a layout.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Speaker {
    /// Short channel name (`L`, `Lss`, `Ltf`, ...).
    pub name: &'static str,
    /// ITU-R BS.2051 label (`M+030`, ...). The loudspeakers of the layouts
    /// BS.2051 does not define carry the label of the BS.2051 loudspeaker
    /// of the same role (top middle `U+090`, wide `M+060`).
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

    /// The `dwChannelMask` of a `WAVEFORMATEXTENSIBLE` file of this layout,
    /// or `None` when a channel has no speaker bit (top middle, wide): a
    /// mask names the channels in its bit order, so it is only true when all
    /// of them have one.
    #[must_use]
    pub fn wave_mask(&self) -> Option<u32> {
        self.speakers
            .iter()
            .map(Speaker::wave_bit)
            .try_fold(0u32, |mask, bit| bit.map(|b| mask | (1 << b)))
    }
}

impl Speaker {
    /// The `WAVEFORMATEXTENSIBLE` speaker bit of the channel: the surround
    /// pair of 5.1 (M+110) and the side pair of 7.1 (M+090) are the side
    /// bits, as oadec's TrueHD decode writes Ls and Rs; the 7.1 back pair
    /// (M+135) the back bits.
    #[must_use]
    pub fn wave_bit(&self) -> Option<u8> {
        Some(match self.name {
            "L" => 0,
            "R" => 1,
            "C" => 2,
            "LFE" => 3,
            "Lrs" => 4,
            "Rrs" => 5,
            "Ls" | "Lss" => 9,
            "Rs" | "Rss" => 10,
            "Ltf" => 12,
            "Rtf" => 14,
            "Ltb" => 15,
            "Rtb" => 17,
            _ => return None,
        })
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
// TS 103 448 annex A: the surrounds of 3/2/2 and 3/2/4 (tables A.7 and A.8)
const LS_SIDE: Speaker = sp("Ls", "M+110", -1.0, 0.0, 0.0);
const RS_SIDE: Speaker = sp("Rs", "M-110", 1.0, 0.0, 0.0);
/// How far out from the middle the panner targets of the top loudspeakers of
/// annex A's layouts are, on either axis: 1 − 2·15/62. Annex A gives a
/// quarter of the room (0.25 and 0.75, so 0.5 here); Dolby's render was
/// measured to have them at 15/62 and 47/62 of it, the points of the OAMD
/// position code (TS 103 420: x and y in 62nds of the room) beside those.
const TOP: f64 = 16.0 / 31.0;
// the top middle pair of 3/2/2 and 3/4/2 (tables A.6 and A.8)
const LTM_A: Speaker = sp("Ltm", "U+090", -TOP, 0.0, 1.0);
const RTM_A: Speaker = sp("Rtm", "U-090", TOP, 0.0, 1.0);
// the four top loudspeakers of 3/2/4 and 3/4/4 (tables A.5 and A.7)
const LTF_030_A: Speaker = sp("Ltf", "U+030", -TOP, TOP, 1.0);
const RTF_030_A: Speaker = sp("Rtf", "U-030", TOP, TOP, 1.0);
const LTB_110_A: Speaker = sp("Ltb", "U+110", -TOP, -TOP, 1.0);
const RTB_110_A: Speaker = sp("Rtb", "U-110", TOP, -TOP, 1.0);
const LTF_045_A: Speaker = sp("Ltf", "U+045", -TOP, TOP, 1.0);
const RTF_045_A: Speaker = sp("Rtf", "U-045", TOP, TOP, 1.0);
const LTB_135_A: Speaker = sp("Ltb", "U+135", -TOP, -TOP, 1.0);
const RTB_135_A: Speaker = sp("Rtb", "U-135", TOP, -TOP, 1.0);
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
        // BS.2051's 2+5+0 has a top front pair; annex A's 3/2/2 a top middle
        itu: None,
        speakers: &[L, R, C, LFE, LS_SIDE, RS_SIDE, LTM_A, RTM_A],
    },
    Layout {
        name: "5.1.4",
        itu: Some("4+5+0"),
        speakers: &[
            L, R, C, LFE, LS_SIDE, RS_SIDE, LTF_030_A, RTF_030_A, LTB_110_A, RTB_110_A,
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
        speakers: &[L, R, C, LFE, LRS, RRS, LSS, RSS, LTM_A, RTM_A],
    },
    Layout {
        name: "7.1.4",
        itu: Some("4+7+0"),
        speakers: &[
            L, R, C, LFE, LRS, RRS, LSS, RSS, LTF_045_A, RTF_045_A, LTB_135_A, RTB_135_A,
        ],
    },
    Layout {
        name: "9.1.6",
        itu: None,
        speakers: &[
            L, R, C, LFE, LRS, RRS, LSS, RSS, LTF_045_A, RTF_045_A, LTB_135_A, RTB_135_A, LTM_A,
            RTM_A, LW, RW,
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

    /// The masks follow the output order, one bit a channel in rising
    /// order; a layout with a channel WAVE has no bit for has none.
    #[test]
    fn wave_masks() {
        let mask = |n: &str| layout(n).unwrap().wave_mask();
        assert_eq!(mask("2.0"), Some(0x3));
        assert_eq!(mask("5.1"), Some(0x60F));
        assert_eq!(mask("5.1.2"), None);
        assert_eq!(mask("5.1.4"), Some(0x2D60F));
        assert_eq!(mask("7.1"), Some(0x63F));
        assert_eq!(mask("7.1.4"), Some(0x2D63F));
        assert_eq!(mask("7.1.2"), None);
        assert_eq!(mask("9.1.6"), None);
        for l in &LAYOUTS {
            let bits: Vec<u8> = l.speakers.iter().filter_map(Speaker::wave_bit).collect();
            assert!(bits.windows(2).all(|w| w[0] < w[1]), "{}", l.name);
        }
    }

    /// Every loudspeaker is on the surface of the room cube, and every row
    /// has a loudspeaker on each side of the middle, as a mirror pair: the
    /// clause 7.3.10 panner then reaches each row's ends with the outermost
    /// pair alone.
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
                let [x, y, z] = s.position;
                assert!(
                    speakers.iter().any(|o| o.position == [-x, y, z]),
                    "{} {} has no mirror",
                    l.name,
                    s.name
                );
            }
        }
    }

    /// The panner targets of TS 103 448 annex A, in the renderer's
    /// coordinates (x = 2X − 1, y = 1 − 2Y), the quarters of the top ones
    /// at the points of the position code Dolby's render was measured to
    /// have them at: 15/62 and 47/62 of the room.
    #[test]
    fn top_and_surround_targets_are_those_of_annex_a_on_the_position_code() {
        let at = |l: &str, s: &str| {
            let l = layout(l).unwrap();
            l.speakers[l.index(s).unwrap()].position
        };
        let near = |got: [f64; 3], want: [f64; 3]| {
            let off = got.iter().zip(want).map(|(a, b)| (a - b).abs());
            assert!(off.fold(0.0, f64::max) < 1e-12, "{got:?} {want:?}");
        };
        let (q, t) = (2.0 * 15.0 / 62.0 - 1.0, 2.0 * 47.0 / 62.0 - 1.0);
        for l in ["5.1.4", "7.1.4", "9.1.6"] {
            near(at(l, "Ltf"), [q, t, 1.0]);
            near(at(l, "Rtf"), [t, t, 1.0]);
            near(at(l, "Ltb"), [q, q, 1.0]);
            near(at(l, "Rtb"), [t, q, 1.0]);
        }
        for l in ["5.1.2", "7.1.2", "9.1.6"] {
            near(at(l, "Ltm"), [q, 0.0, 1.0]);
            near(at(l, "Rtm"), [t, 0.0, 1.0]);
        }
        for l in ["5.1.2", "5.1.4"] {
            assert_eq!(at(l, "Ls"), [-1.0, 0.0, 0.0]);
        }
        assert_eq!(at("7.1", "Lss"), [-1.0, 0.0, 0.0]);
        assert_eq!(at("7.1", "Lrs"), [-1.0, -1.0, 0.0]);
    }

    #[test]
    fn nine_one_six_bed_channels_keep_their_single_speaker_gains() {
        use crate::direct::{BedMode, bed_gains_with};
        use oadec_emdf::oamd::BedChannel::*;

        let layout = layout("9.1.6").unwrap();
        for (channel, speaker) in [
            (L, "L"),
            (R, "R"),
            (C, "C"),
            (LFE, "LFE"),
            (Ls, "Lss"),
            (Rs, "Rss"),
            (Lb, "Lrs"),
            (Rb, "Rrs"),
            (Tfl, "Ltf"),
            (Tfr, "Rtf"),
            (Tsl, "Ltm"),
            (Tsr, "Rtm"),
            (Tbl, "Ltb"),
            (Tbr, "Rtb"),
            (Lw, "Lw"),
            (Rw, "Rw"),
            (LFE2, "LFE"),
        ] {
            let mut expected = vec![0.0_f64.to_bits(); layout.channels()];
            expected[layout.index(speaker).unwrap()] = 1.0_f64.to_bits();
            for mode in [BedMode::SpeakerAnchored, BedMode::Object] {
                let actual = bed_gains_with(layout, channel, mode, true);
                let actual_bits: Vec<_> = actual.into_iter().map(f64::to_bits).collect();
                assert_eq!(actual_bits, expected, "{mode:?} {channel:?}");
            }
        }
    }
}
