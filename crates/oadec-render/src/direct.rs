//! Bed channels.
//!
//! [`BedMode::Object`], the renderer's reading: a bed channel is rendered
//! as an object at its nominal position (TS 103 420 table B.10), trimmed as
//! an object there, which is what Dolby's consumer renderer was measured to
//! do (round 11, packages P2 and P2b: two beds encoded to E-AC-3 JOC by
//! Dolby's encoder, with the automatic trim and with trims of their own, on
//! 2.0, 5.1, 7.1, 5.1.2, 7.1.2, 5.1.4 and 7.1.4, every share within 0.006
//! dB). ETSI TS 103 448 V1.1.1 says otherwise: its clause 5.2.5 routes a bed
//! channel by table 6 and its clause 5.3.2 does not trim it. On the 5.1 and
//! 2.0 of a downmix the object is placed by the 5.1 of room balance
//! (warping), whatever the programme's warp mode: Dolby's render put the
//! side bed channel whole on the surround of a programme whose mode was
//! normal. This rule covers L, R, C, Ls, Rs, Lb, Rb, Tfl, Tfr, Tbl and Tbr
//! on the layouts of table A.1 of TS 103 448 ([`measured_as_object`]).
//! Wide and top middle beds also pan at their nominal positions and take
//! their trims there. In normal mode they use the object panner's surround
//! positions. Beds on 9.1.6 use speaker-anchored routing. Round 14 JOC
//! measurements there showed different side and top routing in Dolby's
//! render. Round 15 measured configuration 8 trim at the nominal bed
//! position with this routing. Speaker-anchored routing also applies to the
//! 5.1 and 2.0 Pro Logic IIx downmix, which was not measured with a bed.
//! The renderer selects the downmix from the effective warp mode.
//! LFE channels go to the LFE.
//!
//! [`BedMode::SpeakerAnchored`], the reading of the text: a bed channel is a
//! position by channel, which ETSI TS 103 448 V1.1.1 clause 5.2.5 routes by
//! its table 6 on the layouts of its table A.1 (2.0, 5.1, 7.1, 7.1.4, 7.1.2,
//! 5.1.4, 5.1.2): to the loudspeaker of its role, or at fixed gains to one
//! or two others; m is √½, and g is m when the bed has both back channels
//! (Lb, Rb) and 1 when it does not, so that a 5.1 adds a bed's side and back
//! pairs into its surrounds at −3 dB each. On another layout (9.1.6) it is
//! [`BedMode::Cartesian`].
//!
//! [`BedMode::Cartesian`]: the DirectSpeakers path of ITU-R BS.2127-1 clause
//! 8 for the ADM a bed channel becomes under ETSI TS 103 420 annex B (clause
//! B.2.1.4: `typeDefinition` DirectSpeakers, Cartesian, the position of
//! table B.10).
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

use crate::layout::{Layout, Speaker};
use crate::point::point_gains;

/// The tolerance of clause 8.5.
const BOUNDS_EPSILON: f64 = 1e-5;

/// How a bed channel finds its loudspeakers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BedMode {
    /// An object at the channel's nominal position, trimmed there, where
    /// that was measured against Dolby's render ([`measured_as_object`]),
    /// else [`Self::SpeakerAnchored`].
    #[default]
    Object,
    /// TS 103 448 table 6 on the layouts of its table A.1, else
    /// [`Self::Cartesian`]; untrimmed (clause 5.3.2).
    SpeakerAnchored,
    /// TS 103 420 annex B as written: no mapping rules, no label matching;
    /// the loudspeaker at the nominal position, else the point panner.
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

/// A factor of TS 103 448 table 6.
#[derive(Clone, Copy)]
enum Factor {
    One,
    /// m, √½.
    M,
    /// g: m with a back pair in the bed, else 1.
    G,
    /// g·m.
    Gm,
    Half,
}

/// Table 6 for the left-hand channels and the centre, as the loudspeakers of
/// oadec's layouts name them, for `output_speaker_config` `config` (table
/// A.1); a right-hand channel is its mirror. `None` for the LFE channels.
fn table_6(config: usize, channel: BedChannel) -> Option<&'static [(&'static str, Factor)]> {
    use BedChannel as B;
    use Factor::{G, Gm, Half, M, One};
    // the rows whose route differs from column to column
    let (ls, lb, tfl, tsl, tbl): (&[(&str, Factor)], &[_], &[_], &[_], &[_]) = match config {
        // 2.0: L R
        0 => (
            &[("L", Gm)],
            &[("L", Half)],
            &[("L", Half)],
            &[("L", Half)],
            &[("L", Half)],
        ),
        // 5.1: L R C Ls Rs
        1 => (
            &[("Ls", G)],
            &[("Ls", M)],
            &[("Ls", M)],
            &[("Ls", M)],
            &[("Ls", M)],
        ),
        // 7.1: L R C Lss Rss Lb Rb
        2 => (
            &[("Lss", One)],
            &[("Lrs", One)],
            &[("Lss", M)],
            &[("Lss", M)],
            &[("Lss", M)],
        ),
        // 3/4/4: 7.1 and Tfl Tfr Tbl Tbr
        3 => (
            &[("Lss", One)],
            &[("Lrs", One)],
            &[("Ltf", One)],
            &[("Ltf", M), ("Ltb", M)],
            &[("Ltb", One)],
        ),
        // 3/4/2: 7.1 and Tl Tr
        4 => (
            &[("Lss", One)],
            &[("Lrs", One)],
            &[("Ltm", M)],
            &[("Ltm", One)],
            &[("Ltm", M)],
        ),
        // 3/2/4: 5.1 and Tfl Tfr Tbl Tbr
        5 => (
            &[("Ls", G)],
            &[("Ls", M)],
            &[("Ltf", One)],
            &[("Ltf", M), ("Ltb", M)],
            &[("Ltb", One)],
        ),
        // 3/2/2: 5.1 and Tl Tr
        6 => (
            &[("Ls", G)],
            &[("Ls", M)],
            &[("Ltm", M)],
            &[("Ltm", One)],
            &[("Ltm", M)],
        ),
        _ => return None,
    };
    Some(match channel {
        B::L | B::R => &[("L", One)],
        B::C if config == 0 => &[("L", M), ("R", M)],
        B::C => &[("C", One)],
        B::Ls | B::Rs => ls,
        B::Lb | B::Rb => lb,
        B::Tfl | B::Tfr => tfl,
        B::Tsl | B::Tsr => tsl,
        B::Tbl | B::Tbr => tbl,
        B::Lw | B::Rw if config == 0 => &[("L", Half)],
        B::Lw | B::Rw => &[("L", M)],
        B::LFE | B::LFE2 => return None,
    })
}

/// Whether bed channel `channel` on `layout` is rendered as an object under
/// [`BedMode::Object`]: a non-LFE bed channel on a layout of TS 103 448
/// table A.1 (2.0, 5.1, 7.1, 5.1.2, 7.1.2, 5.1.4,
/// 7.1.4). On 9.1.6 the renderer uses the Cartesian bed path. Dolby's measured
/// side and top bed gains there differ from the object rule.
#[must_use]
pub fn measured_as_object(layout: &Layout, channel: BedChannel) -> bool {
    use BedChannel as B;
    if is_wide_or_top_middle(channel) {
        const LAYOUTS: &[&str] = &[
            "2.0", // Inferred from its 5.1 downmix.
            "5.1", "7.1", "5.1.2", "7.1.2", "5.1.4", "7.1.4",
        ];
        return LAYOUTS.contains(&layout.name);
    }
    table_a1(layout).is_some()
        && matches!(
            channel,
            B::L | B::R | B::C | B::Ls | B::Rs | B::Lb | B::Rb | B::Tfl | B::Tfr | B::Tbl | B::Tbr
        )
}

pub(crate) const fn is_wide_or_top_middle(channel: BedChannel) -> bool {
    matches!(
        channel,
        BedChannel::Lw | BedChannel::Rw | BedChannel::Tsl | BedChannel::Tsr
    )
}

/// The `output_speaker_config` of TS 103 448 table A.1 of `layout`, if it
/// has one.
fn table_a1(layout: &Layout) -> Option<usize> {
    Some(match layout.name {
        "2.0" => 0,
        "5.1" => 1,
        "7.1" => 2,
        "7.1.4" => 3,
        "7.1.2" => 4,
        "5.1.4" => 5,
        "5.1.2" => 6,
        _ => return None,
    })
}

/// A measured input bed, classified separately for each bed instance.
#[derive(Clone, Copy)]
pub(crate) struct Distribution(u32);

impl Distribution {
    const BASE: u32 = Self::mask(&[
        BedChannel::L,
        BedChannel::R,
        BedChannel::C,
        BedChannel::LFE,
        BedChannel::Ls,
        BedChannel::Rs,
    ]);
    const BACK: u32 = Self::mask(&[BedChannel::Lb, BedChannel::Rb]);
    const MIDDLE: u32 = Self::mask(&[BedChannel::Tsl, BedChannel::Tsr]);
    const CORNERS: u32 = Self::mask(&[
        BedChannel::Tfl,
        BedChannel::Tfr,
        BedChannel::Tbl,
        BedChannel::Tbr,
    ]);
    const WIDE: u32 = Self::mask(&[BedChannel::Lw, BedChannel::Rw]);
    const SEVEN: u32 = Self::BASE | Self::BACK;
    const SEVEN_NO_LFE: u32 = Self::SEVEN & !(1 << BedChannel::LFE as u32);
    const FIVE_TWO: u32 = Self::BASE | Self::MIDDLE;
    const FIVE_FOUR: u32 = Self::BASE | Self::CORNERS;
    const FIVE_WIDE: u32 = Self::BASE | Self::WIDE;
    const SEVEN_TWO: u32 = Self::SEVEN | Self::MIDDLE;
    const SEVEN_FOUR: u32 = Self::SEVEN | Self::CORNERS;
    const SEVEN_SIX: u32 = Self::SEVEN_FOUR | Self::MIDDLE;
    const NINE_SIX: u32 = Self::SEVEN_SIX | Self::WIDE;

    const fn mask(channels: &[BedChannel]) -> u32 {
        let mut mask = 0;
        let mut i = 0;
        while i < channels.len() {
            mask |= 1 << channels[i] as u32;
            i += 1;
        }
        mask
    }

    pub(crate) fn of(channels: &[BedChannel]) -> Option<Self> {
        let mask = Self::mask(channels);
        if mask.count_ones() as usize != channels.len() {
            return None;
        }
        match mask {
            Self::BASE
            | Self::FIVE_TWO
            | Self::FIVE_FOUR
            | Self::FIVE_WIDE
            | Self::SEVEN
            | Self::SEVEN_NO_LFE
            | Self::SEVEN_TWO
            | Self::SEVEN_FOUR
            | Self::SEVEN_SIX
            | Self::NINE_SIX
            | Self::MIDDLE
            | Self::WIDE => Some(Self(mask)),
            _ => None,
        }
    }

    /// Whether this input set was measured on a layout that can split beds.
    pub(crate) fn measured_on(self, layout: &Layout) -> bool {
        self.0 != Self::SEVEN_NO_LFE || layout.name == "9.1.6"
    }

    /// Untrimmed gains measured with a single active input channel and steady
    /// PCM. The existing point panner at the nominal input positions gives
    /// single-speaker routes here. These measured splits have unit power.
    pub(crate) fn gains(self, layout: &Layout, channel: BedChannel) -> Option<Vec<f64>> {
        use BedChannel as B;
        const SIDE_BACK: &[(&str, &str, f64)] =
            &[("Lss", "Rss", 0.880_996_406), ("Lrs", "Rrs", 0.473_123_044)];
        let row: &[(&str, &str, f64)] = match (layout.name, channel, self.0) {
            ("9.1.6", B::Ls | B::Rs, Self::BASE | Self::FIVE_TWO | Self::FIVE_FOUR) => &[
                ("Lss", "Rss", 0.805_929_780),
                ("Lrs", "Rrs", 0.432_809_889),
                ("Lw", "Rw", 0.403_921_694),
            ],
            (
                "9.1.6",
                B::Ls | B::Rs,
                Self::SEVEN
                | Self::SEVEN_NO_LFE
                | Self::SEVEN_TWO
                | Self::SEVEN_FOUR
                | Self::SEVEN_SIX,
            ) => &[("Lss", "Rss", 0.894_002_259), ("Lw", "Rw", 0.448_062_479)],
            ("9.1.6", B::Ls | B::Rs, Self::FIVE_WIDE)
            | (
                "7.1.4" | "7.1" | "7.1.2",
                B::Ls | B::Rs,
                Self::BASE | Self::FIVE_TWO | Self::FIVE_FOUR | Self::FIVE_WIDE,
            ) => SIDE_BACK,
            ("9.1.6", B::Tsl | B::Tsr, Self::FIVE_TWO | Self::SEVEN_TWO | Self::MIDDLE) => &[
                ("Ltf", "Rtf", 0.500_296_354),
                ("Ltb", "Rtb", 0.500_296_354),
                ("Ltm", "Rtm", 0.706_687_450),
            ],
            ("9.1.6", B::Tfl | B::Tfr, Self::FIVE_FOUR | Self::SEVEN_FOUR) => {
                &[("Ltf", "Rtf", 0.816_173_673), ("Ltm", "Rtm", 0.577_806_711)]
            }
            ("9.1.6", B::Tbl | B::Tbr, Self::FIVE_FOUR | Self::SEVEN_FOUR) => {
                &[("Ltb", "Rtb", 0.816_173_673), ("Ltm", "Rtm", 0.577_806_711)]
            }
            _ => return None,
        };
        let right = matches!(channel, B::Rs | B::Tsr | B::Tfr | B::Tbr);
        let mut gains = vec![0.0; layout.channels()];
        for &(left, mirror, gain) in row {
            gains[layout.index(if right { mirror } else { left })?] = gain;
        }
        Some(gains)
    }
}

/// The gains of TS 103 448 table 6 for bed channel `channel` on `layout`,
/// with g of a bed that has both back channels (`back_pair`) or not; `None`
/// on a layout table A.1 does not have, and for an LFE channel.
#[must_use]
pub fn speaker_anchored_gains(
    layout: &Layout,
    channel: BedChannel,
    back_pair: bool,
) -> Option<Vec<f64>> {
    let routes = table_6(table_a1(layout)?, channel)?;
    let right = matches!(
        channel,
        BedChannel::R
            | BedChannel::Rs
            | BedChannel::Rb
            | BedChannel::Tfr
            | BedChannel::Tsr
            | BedChannel::Tbr
            | BedChannel::Rw
    );
    let g = if back_pair { H } else { 1.0 };
    let mut gains = vec![0.0; layout.channels()];
    for &(name, factor) in routes {
        let name = match name.strip_prefix('L') {
            Some(rest) if right => format!("R{rest}"),
            _ => name.to_string(),
        };
        let i = layout
            .index(&name)
            .expect("table 6 names a loudspeaker of the layout");
        gains[i] += match factor {
            Factor::One => 1.0,
            Factor::M => H,
            Factor::G => g,
            Factor::Gm => g * H,
            Factor::Half => 0.5,
        };
    }
    Some(gains)
}

/// The gain of every output of `layout` for bed channel `channel` under
/// `mode`; `back_pair`, whether the bed has both back channels, is for
/// [`BedMode::SpeakerAnchored`]. [`BedMode::Object`] is the panner at the
/// channel's nominal position where [`measured_as_object`] says so, on
/// `layout` itself, before any trim and any downmix; else
/// [`BedMode::SpeakerAnchored`].
///
/// On 5.1 and 2.0 these [`BedMode::Object`] gains are not what
/// [`crate::Renderer`] plays: it places the channel through the downmix
/// (the 5.1 of room balance, its 2.0 the Lo/Ro of that 5.1; table 6 under
/// the Pro Logic IIx downmix) and trims it, and this function knows
/// neither the downmix nor the trims. On the other layouts of table A.1
/// they are the renderer's gains before the trim.
#[must_use]
pub fn bed_gains_with(
    layout: &Layout,
    channel: BedChannel,
    mode: BedMode,
    back_pair: bool,
) -> Vec<f64> {
    if mode == BedMode::Object && measured_as_object(layout, channel) {
        return object_gains(layout, bed_position(channel));
    }
    if matches!(mode, BedMode::SpeakerAnchored | BedMode::Object)
        && let Some(g) = speaker_anchored_gains(layout, channel, back_pair)
    {
        return g;
    }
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
    object_gains(layout, nominal)
}

/// The point panner's gains on the outputs of `layout` for a point at
/// `position`, nothing on an LFE output.
#[must_use]
pub fn object_gains(layout: &Layout, position: [f64; 3]) -> Vec<f64> {
    object_gains_with_positions(layout, position, |(i, s)| (i, s.position))
}

pub(crate) fn object_gains_with_positions(
    layout: &Layout,
    position: [f64; 3],
    speaker_position: impl Fn((usize, &Speaker)) -> (usize, [f64; 3]),
) -> Vec<f64> {
    let mut gains = vec![0.0; layout.channels()];
    let (index, positions): (Vec<usize>, Vec<[f64; 3]>) = layout
        .speakers
        .iter()
        .enumerate()
        .filter(|(_, s)| !s.lfe)
        .map(speaker_position)
        .unzip();
    for (i, g) in index.into_iter().zip(point_gains(&positions, position)) {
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
            bed_gains_with(lay, ch, BedMode::MappingRules, false)[lay.index(out).unwrap()]
        };
        let h = std::f64::consts::FRAC_1_SQRT_2;
        assert!((m("2.0", BedChannel::Ls, "L") - h).abs() < 1e-12);
        // whole vectors: nothing else sounds
        let v = |l: &str, ch| bed_gains_with(layout(l).unwrap(), ch, BedMode::MappingRules, false);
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
                let g = bed_gains_with(l, ch, BedMode::MappingRules, false);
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
