//! The Cartesian point source panner of ITU-R BS.2127-1 clause 7.3.10: the
//! three-dimensional "dual-balance" panner. Each axis is balanced on its own
//! between the nearest loudspeakers on either side of the source, with a
//! constant-power (cosine) law, and a loudspeaker's gain is the product of its
//! three axis gains. At most eight loudspeakers sound and the squares of the
//! gains sum to one.

use std::f64::consts::FRAC_PI_2;

/// The tolerance the clause uses to group loudspeakers into planes and rows.
pub const EPSILON: f64 = 0.001;

/// The sign as the clause compares it: zero has neither sign, so a
/// loudspeaker in the source's own plane, row or column is never "on the same
/// side" as another.
fn sign(v: f64) -> i8 {
    if v > 0.0 {
        1
    } else if v < 0.0 {
        -1
    } else {
        0
    }
}

/// The gain on one axis of a loudspeaker at `this` (relative to the source)
/// given the other loudspeakers' coordinates on that axis within its group:
/// the nearest one on the source's side of `this`; none is gain 1, one on the
/// same side of the source is gain 0, otherwise the cosine law.
fn axis_gain(this: f64, others: impl Iterator<Item = f64>) -> f64 {
    let other = if this >= 0.0 {
        others.filter(|&v| v < this).reduce(f64::max)
    } else {
        others.filter(|&v| v > this).reduce(f64::min)
    };
    match other {
        None => 1.0,
        Some(o) if sign(o) == sign(this) => 0.0,
        // cos(r pi/2) for r = this / (o - this) in [-1, 0], written as
        // sin((1 + r) pi/2) so that both ends come out exact (0 and 1)
        Some(o) => ((1.0 + this / (o - this)) * FRAC_PI_2).sin(),
    }
}

/// The steps of a room axis in the measured `player` render.
const PLAYER_STEPS: f64 = 32_768.0;

/// The last step before 1: the right and the back wall, and the highest place
/// a trim is worked out for.
pub(crate) const LAST_STEP: f64 = 1.0 - 1.0 / PLAYER_STEPS;

/// `position` on the steps the `player` render was measured to pan with
/// (docs/render.md, "The position steps and the trim of `player`"): each room
/// axis, 0 to 1 from the left wall, the front wall and ear level, to the
/// nearest 1/32768, half a step up. The right and the back wall are the last
/// step before 1, the ceiling is 1.
pub(crate) fn on_player_steps([x, y, z]: [f64; 3]) -> [f64; 3] {
    let step = |v: f64, last: f64| ((v * PLAYER_STEPS + 0.5).floor() / PLAYER_STEPS).min(last);
    [
        2.0 * step(f64::midpoint(x, 1.0), LAST_STEP) - 1.0,
        1.0 - 2.0 * step((1.0 - y) / 2.0, LAST_STEP),
        step(z, 1.0),
    ]
}

/// A point panner for a fixed set of loudspeaker positions.
#[derive(Debug, Clone)]
pub struct PointPanner {
    positions: Vec<[f64; 3]>,
    relative: Vec<[f64; 3]>,
}

impl PointPanner {
    /// A panner for loudspeakers at `positions` (allocentric coordinates).
    #[must_use]
    pub fn new(positions: Vec<[f64; 3]>) -> Self {
        let relative = vec![[0.0; 3]; positions.len()];
        Self {
            positions,
            relative,
        }
    }

    /// The panner of the same loudspeakers [`on_player_steps`]. Its sources
    /// go on the steps too: one at the wall would be past the loudspeaker
    /// there otherwise. The loudspeakers `halfway`, the side pair of 5.1.2
    /// and 5.1.4, are where twice the way from the front is the back wall's
    /// step: half a step before the middle of the room.
    pub(crate) fn with_player_steps(&self, halfway: &[usize]) -> Self {
        let mut positions: Vec<_> = self
            .positions
            .iter()
            .copied()
            .map(on_player_steps)
            .collect();
        for &k in halfway {
            positions[k][1] = 1.0 - LAST_STEP;
        }
        Self::new(positions)
    }

    /// Loudspeakers of the panner.
    #[must_use]
    pub fn len(&self) -> usize {
        self.positions.len()
    }

    /// Whether the panner has no loudspeaker.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.positions.is_empty()
    }

    /// Writes the gain of every loudspeaker for a source at `source` into
    /// `gains` (one per loudspeaker, in the order of the positions). A
    /// source that is not a finite number has no gains: the caller keeps it
    /// out, as [`crate::Renderer::push`] does.
    ///
    /// # Panics
    /// If `gains` is not one per loudspeaker.
    pub fn gains(&mut self, source: [f64; 3], gains: &mut [f64]) {
        assert_eq!(
            gains.len(),
            self.positions.len(),
            "one gain per loudspeaker"
        );
        // object-centric coordinates: the source at the origin
        for (r, p) in self.relative.iter_mut().zip(&self.positions) {
            *r = [p[0] - source[0], p[1] - source[1], p[2] - source[2]];
        }
        let rel = &self.relative;
        for (j, g) in gains.iter_mut().enumerate() {
            let [x_this, y_this, z_this] = rel[j];
            let gz = axis_gain(z_this, rel.iter().map(|p| p[2]));
            // loudspeakers in this plane, then in this row of it
            let in_plane = |p: &&[f64; 3]| (p[2] - z_this).abs() < EPSILON;
            let gy = axis_gain(y_this, rel.iter().filter(in_plane).map(|p| p[1]));
            let gx = axis_gain(
                x_this,
                rel.iter()
                    .filter(in_plane)
                    .filter(|p| (p[1] - y_this).abs() < EPSILON)
                    .map(|p| p[0]),
            );
            *g = gx * gy * gz;
        }
    }
}

/// The point-panned gains for a source at `source` over loudspeakers at
/// `positions`.
#[must_use]
pub fn point_gains(positions: &[[f64; 3]], source: [f64; 3]) -> Vec<f64> {
    let mut p = PointPanner::new(positions.to_vec());
    let mut g = vec![0.0; positions.len()];
    p.gains(source, &mut g);
    g
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::LAYOUTS;

    fn positions(name: &str) -> (Vec<&'static str>, Vec<[f64; 3]>) {
        let l = crate::layout::layout(name).unwrap();
        l.speakers
            .iter()
            .filter(|s| !s.lfe)
            .map(|s| (s.name, s.position))
            .unzip()
    }

    fn grid() -> Vec<[f64; 3]> {
        let mut v = Vec::new();
        for zi in 0..=4 {
            for yi in 0..=8 {
                for xi in 0..=8 {
                    v.push([
                        -1.0 + 0.25 * f64::from(xi),
                        -1.0 + 0.25 * f64::from(yi),
                        0.25 * f64::from(zi),
                    ]);
                }
            }
        }
        // points off the quarter grid
        v.push([0.137, -0.71, 0.33]);
        v.push([-0.9, 0.62, 0.91]);
        v
    }

    /// A source at a loudspeaker sounds that loudspeaker alone, at unit gain.
    #[test]
    fn a_source_at_a_loudspeaker_sounds_it_alone() {
        for l in &LAYOUTS {
            let (names, pos) = positions(l.name);
            for (j, p) in pos.iter().enumerate() {
                let g = point_gains(&pos, *p);
                for (k, v) in g.iter().enumerate() {
                    let want = if k == j { 1.0 } else { 0.0 };
                    assert!(
                        (v - want).abs() < 1e-12,
                        "{} {} -> {}: {v}",
                        l.name,
                        names[j],
                        names[k]
                    );
                }
            }
        }
    }

    /// The squares of the gains sum to one everywhere in the room, and no more
    /// than eight loudspeakers sound.
    #[test]
    fn power_is_preserved_and_at_most_eight_sound() {
        for l in &LAYOUTS {
            let (_, pos) = positions(l.name);
            for p in grid() {
                let g = point_gains(&pos, p);
                let power: f64 = g.iter().map(|v| v * v).sum();
                assert!((power - 1.0).abs() < 1e-12, "{} {p:?}: {power}", l.name);
                assert!(g.iter().all(|v| *v >= 0.0));
                assert!(
                    g.iter().filter(|v| **v > 1e-9).count() <= 8,
                    "{} {p:?}",
                    l.name
                );
            }
        }
    }

    /// Mirroring the source left to right mirrors the gains.
    #[test]
    fn left_right_symmetry() {
        for l in &LAYOUTS {
            let (names, pos) = positions(l.name);
            let mirror: Vec<usize> = pos
                .iter()
                .map(|p| {
                    pos.iter()
                        .position(|q| q[0] == -p[0] && q[1] == p[1] && q[2] == p[2])
                        .unwrap()
                })
                .collect();
            for p in grid() {
                let a = point_gains(&pos, p);
                let b = point_gains(&pos, [-p[0], p[1], p[2]]);
                for (j, &m) in mirror.iter().enumerate() {
                    assert!((a[j] - b[m]).abs() < 1e-12, "{} {p:?} {}", l.name, names[j]);
                }
            }
        }
    }

    /// Halfway between two loudspeakers of a row each gets cos(pi/4); a
    /// quarter of the way the cosine law gives cos(pi/8) and sin(pi/8).
    #[test]
    fn the_cosine_law_between_two_loudspeakers() {
        let (names, pos) = positions("2.0");
        assert_eq!(names, ["L", "R"]);
        let g = point_gains(&pos, [0.0, 1.0, 0.0]);
        let h = std::f64::consts::FRAC_1_SQRT_2;
        assert!((g[0] - h).abs() < 1e-12 && (g[1] - h).abs() < 1e-12);
        let g = point_gains(&pos, [-0.5, 1.0, 0.0]);
        let q = std::f64::consts::FRAC_PI_8;
        assert!((g[0] - q.cos()).abs() < 1e-12, "{g:?}");
        assert!((g[1] - q.sin()).abs() < 1e-12, "{g:?}");
        // 2.0 has one row: a source at the back plays from the front pair
        let g = point_gains(&pos, [-1.0, -1.0, 0.0]);
        assert!((g[0] - 1.0).abs() < 1e-12 && g[1].abs() < 1e-12);
    }

    /// Between the planes of 7.1.4 the height gain follows the cosine law, and
    /// a source at the ceiling of a layout without heights stays in the
    /// middle layer.
    #[test]
    fn heights_follow_the_same_law() {
        let (names, pos) = positions("7.1.4");
        let g = point_gains(&pos, [-1.0, 1.0, 0.5]);
        let l = names.iter().position(|n| *n == "L").unwrap();
        let ltf = names.iter().position(|n| *n == "Ltf").unwrap();
        let h = std::f64::consts::FRAC_1_SQRT_2;
        assert!(
            (g[l] - h).abs() < 1e-12 && (g[ltf] - h).abs() < 1e-12,
            "{g:?}"
        );
        let (names, pos) = positions("5.1");
        let g = point_gains(&pos, [1.0, -1.0, 1.0]);
        let rs = names.iter().position(|n| *n == "Rs").unwrap();
        assert!((g[rs] - 1.0).abs() < 1e-12, "{g:?}");
        // a side position in 5.1 is split between the front and back rows
        let g = point_gains(&pos, [-1.0, 0.0, 0.0]);
        let ls = names.iter().position(|n| *n == "Ls").unwrap();
        assert!(
            (g[0] - h).abs() < 1e-12 && (g[ls] - h).abs() < 1e-12,
            "{g:?}"
        );
    }

    /// The clause's sign: a loudspeaker in the source's own plane is not on
    /// either side of it.
    #[test]
    fn sign_of_zero_is_neither() {
        assert_eq!(sign(0.0), 0);
        assert_eq!(sign(-0.0), 0);
        assert_eq!(sign(0.5), 1);
        assert_eq!(sign(-0.5), -1);
        assert_eq!(axis_gain(0.0, [0.0, 1.0].into_iter()), 1.0);
        assert_eq!(axis_gain(0.5, [0.5, 0.25].into_iter()), 0.0);
        assert_eq!(axis_gain(-0.5, [-0.5].into_iter()), 1.0);
    }

    /// A point inside the 7.1.4 room: each axis balanced on its own, the
    /// gains the products of the cosine law (clause 7.3.10). The point is a
    /// quarter in from the front and the left, and the top targets 1/62 of
    /// the half room further out (15/62 of the room), so the top front left
    /// takes nearly the whole of the top layer's share and the other three
    /// a little, as Dolby's render was measured to have it.
    #[test]
    fn an_inside_point_of_7_1_4() {
        let (names, pos) = positions("7.1.4");
        let g = point_gains(&pos, [-0.5, 0.5, 0.5]);
        let h = std::f64::consts::FRAC_1_SQRT_2;
        let (c, s) = (
            std::f64::consts::FRAC_PI_8.cos(),
            std::f64::consts::FRAC_PI_8.sin(),
        );
        // from 15/62 to 47/62 of the room, a quarter is 1/64 of the way
        let top = std::f64::consts::PI / 128.0;
        let want = |n: &str| match n {
            "L" | "C" => h * h * h,
            "Lss" => h * h * c,
            "Rss" => h * h * s,
            "Ltf" => h * top.cos() * top.cos(),
            "Rtf" | "Ltb" => h * top.cos() * top.sin(),
            "Rtb" => h * top.sin() * top.sin(),
            _ => 0.0,
        };
        for (n, v) in names.iter().zip(&g) {
            assert!((v - want(n)).abs() < 1e-12, "{n} {v}");
        }
    }

    /// The quiet side of a top pair as Dolby's render was measured to have it
    /// (round 12): an object 16/62 of the way in on both axes, one step of
    /// the position code inside the top front left target, reaches its two
    /// neighbours at 0.049, where a target at a quarter of the room gives
    /// 0.025; one at the target or further out reaches neither.
    #[test]
    fn the_quiet_side_of_a_top_pair() {
        let at = |k: f64| 1.0 - 2.0 * k / 62.0;
        for (layout, wanted) in [
            (
                "7.1.4",
                &[("Ltf", 0.9976), ("Rtf", 0.0490), ("Ltb", 0.0490)][..],
            ),
            (
                "5.1.4",
                &[("Ltf", 0.9976), ("Rtf", 0.0490), ("Ltb", 0.0490)][..],
            ),
            ("7.1.2", &[("Ltm", 0.9988), ("Rtm", 0.0490)][..]),
            ("5.1.2", &[("Ltm", 0.9988), ("Rtm", 0.0490)][..]),
        ] {
            let (names, pos) = positions(layout);
            let of = |g: &[f64], n: &str| g[names.iter().position(|m| *m == n).unwrap()];
            let g = point_gains(&pos, [-at(16.0), at(16.0), 1.0]);
            for (n, v) in wanted {
                assert!((of(&g, n) - v).abs() < 1e-4, "{layout} {n} {}", of(&g, n));
            }
            for k in [15.0, 14.0, 0.0] {
                let g = point_gains(&pos, [-at(k), at(k), 1.0]);
                assert!((of(&g, wanted[0].0) - 1.0).abs() < 1e-12, "{layout} {k}");
                for (n, _) in &wanted[1..] {
                    assert!(of(&g, n).abs() < 1e-12, "{layout} {k} {n}");
                }
            }
        }
    }

    /// The steps of `player`, from the left wall, the front wall and ear
    /// level: the nearest one, half a step up, and the walls the step before 1
    /// where the ceiling is 1.
    #[test]
    fn a_position_goes_to_the_nearest_player_step() {
        let room = |[x, y, z]: [f64; 3]| [2.0 * x - 1.0, 1.0 - 2.0 * y, z];
        let step = |k: f64| k / 32_768.0;
        for (at, on) in [
            (0.0, 0.0),
            (0.499, 0.0),
            (0.5, 1.0),
            (1000.499, 1000.0),
            (1000.5, 1001.0),
            (1001.499, 1001.0),
            (32_766.5, 32_767.0),
        ] {
            let got = on_player_steps(room([step(at); 3]));
            assert_eq!(got, room([step(on); 3]), "{at}");
        }
        let wall = step(32_767.0);
        assert_eq!(on_player_steps(room([1.0; 3])), room([wall, wall, 1.0]));
        assert_eq!(on_player_steps(room([0.0; 3])), [-1.0, 1.0, 0.0]);
    }

    /// A layer of one row (the top of 5.1.2) plays a source in it whatever
    /// its y, and the wides of 9.1.6 take the cosine law with the front row.
    #[test]
    fn one_row_layers_and_the_wides() {
        let (names, pos) = positions("5.1.2");
        let ltm = names.iter().position(|n| *n == "Ltm").unwrap();
        for y in [-1.0, -0.3, 0.0, 0.5, 1.0] {
            // beyond the end of the row too: the outermost loudspeaker
            for x in [-1.0, -16.0 / 31.0] {
                let g = point_gains(&pos, [x, y, 1.0]);
                assert!((g[ltm] - 1.0).abs() < 1e-12, "{y} {g:?}");
            }
        }
        let (names, pos) = positions("9.1.6");
        let g = point_gains(&pos, [-1.0, 0.8, 0.0]);
        let at = |n: &str| g[names.iter().position(|m| *m == n).unwrap()];
        let (front, wide) = (1.0 - 0.8, 0.677_419 - 0.8);
        let law = |this: f64, other: f64| ((1.0 + this / (other - this)) * FRAC_PI_2).sin();
        assert!((at("L") - law(front, wide)).abs() < 1e-12, "{g:?}");
        assert!((at("Lw") - law(wide, front)).abs() < 1e-12, "{g:?}");
        assert!((at("L").powi(2) + at("Lw").powi(2) - 1.0).abs() < 1e-12);
    }
}
