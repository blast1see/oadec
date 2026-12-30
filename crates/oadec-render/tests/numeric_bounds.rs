//! How far the renderer's f32 arithmetic may take a loudspeaker feed from the
//! same render in f64, sample by sample, and the properties a render has
//! whatever its programme (round 20, package P4).
//!
//! The bounds are worked out from the operations, not from what was measured.
//! With `U` half a unit in the last place of an f32 and
//! `gamma(n) = n U / (1 - n U)`:
//!
//! - **the mix**: an output sample is `n` products summed, one rounding for
//!   each product and one for each sum after the first, so it is within
//!   `gamma(n) sum |g x|` of the sum in f64 of the same f32 gains and samples,
//!   `n` being the elements that sound in that output at that sample;
//! - **a gain** at rest is its f64 value rounded once;
//! - **a gain in a ramp** is two rounded ends, a difference, the reciprocal of
//!   the length, the place in the ramp, their product and a sum: within
//!   `gamma(6)` of the largest gain of the ramp. A ramp that starts inside
//!   another carries the error of the one before and adds its own.
//!
//! `cargo test -p oadec-render --test numeric_bounds -- --nocapture` prints
//! what the errors amount to beside the output and beside the rounding of the
//! samples to 24 bits. Those figures are for reading; the bounds are the test.

use oadec_emdf::oamd::{BedChannel, Gain};
use oadec_render::direct::object_gains;
use oadec_render::{
    Element, ElementSpec, LAYOUTS, Layout, LayoutTrim, RampMode, RenderOptions, Renderer,
    SmallLayout, Trims, WarpMode,
};
use oadec_spatial::program::{BedState, ElementState, ObjectState};

/// Half a unit in the last place of an f32 of 1: the unit roundoff.
const U: f64 = 1.0 / 16_777_216.0;
/// One step of a 24-bit sample.
const STEP: f64 = 1.0 / 8_388_608.0;
const FRAMES: usize = 6000;
const SEEDS: [u64; 2] = [20_261_229, 20_261_230];
const LEVELS_DB: [f64; 3] = [0.0, -40.0, -100.0];
const DIRECT: RenderOptions = RenderOptions {
    bed: oadec_render::BedMode::Object,
    ramp: RampMode::Gain,
    small: SmallLayout::Direct,
};

fn gamma(n: usize) -> f64 {
    let n = n as f64;
    n * U / (1.0 - n * U)
}

/// Knuth's MMIX generator, the top 53 bits as a value in [0, 1).
struct Lcg(u64);

impl Lcg {
    fn unit(&mut self) -> f64 {
        self.0 = (self.0)
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 11) as f64 / (1u64 << 53) as f64
    }

    fn below(&mut self, n: u64) -> u64 {
        (self.unit() * n as f64) as u64
    }
}

fn object(pos: [f32; 3], gain: Gain, ramp: u32) -> ElementState {
    ElementState::Object(ObjectState {
        active: true,
        pos,
        snap: false,
        elevation: true,
        zones: 0,
        size: [0.0; 3],
        importance: 1.0,
        gain,
        ramp,
        trim_bypass: false,
        screen_factor: 0.0,
        depth_factor: 0.25,
    })
}

fn bed(ramp: u32) -> ElementState {
    ElementState::Bed(BedState {
        active: true,
        importance: 1.0,
        gain: Gain::Db(-3),
        ramp,
        trim_bypass: false,
    })
}

fn spec(kind: Element) -> ElementSpec {
    ElementSpec { id: None, kind }
}

/// What one element is told: when, and which state.
type Events = Vec<(u64, ElementState)>;

/// Six states: the first at once, the others at random times with ramps from
/// a jump to most of the render, so that some end and some are cut short.
fn events(rng: &mut Lcg) -> Events {
    let mut at = vec![0];
    at.extend((0..5).map(|_| 1 + rng.below(FRAMES as u64 - 1)));
    at.sort_unstable();
    at.iter()
        .enumerate()
        .map(|(k, &at)| {
            let pos = [
                (2.0 * rng.unit() - 1.0) as f32,
                (2.0 * rng.unit() - 1.0) as f32,
                rng.unit() as f32,
            ];
            let ramp = match (k, rng.below(6)) {
                (0, _) | (_, 0) => 0,
                (_, 1) => 1,
                (_, 2) => 32,
                (_, 3) => 1536,
                (_, 4) => 2000,
                _ => 2 + rng.below(3999) as u32,
            };
            let gain = Gain::Db(-(rng.below(13) as i8));
            (at, object(pos, gain, ramp))
        })
        .collect()
}

/// Noise as 24-bit samples `level` dB under full scale, in the f32 the
/// renderer is given; every one of them is exact.
fn noise(rng: &mut Lcg, level: f64, n: usize) -> Vec<f32> {
    let peak = 10f64.powf(level / 20.0) * 8_388_607.0;
    (0..n)
        .map(|_| ((2.0 * rng.unit() - 1.0) * peak).round() as f32 * STEP as f32)
        .collect()
}

fn renderer(layout: &'static Layout, options: RenderOptions, programme: &[Events]) -> Renderer {
    let elements: Vec<ElementSpec> = programme
        .iter()
        .map(|events| match events[0].1 {
            ElementState::Bed(_) => spec(Element::Bed(BedChannel::LFE)),
            ElementState::Object(_) => spec(Element::Object),
        })
        .collect();
    let mut r = Renderer::with_options(layout, &elements, options).unwrap();
    for (e, events) in programme.iter().enumerate() {
        for (at, state) in events {
            r.push(e, *at, state).unwrap();
        }
    }
    r
}

fn run(r: &mut Renderer, input: &[f32]) -> Vec<f32> {
    let mut out = vec![f32::NAN; input.len() / r.elements() * r.layout().channels()];
    r.render(input, &mut out);
    out
}

/// The f32 gains the renderer uses for an element, `[frame][output]`: a
/// sample of 1 through the element alone, which is exact.
fn gains_used(layout: &'static Layout, options: RenderOptions, events: &Events) -> Vec<f32> {
    let mut r = renderer(layout, options, std::slice::from_ref(events));
    run(&mut r, &[1.0; FRAMES])
}

/// A gain in f64, and how far from it the renderer's may be.
#[derive(Clone, Copy)]
struct Wanted {
    gain: f64,
    within: f64,
}

/// What became of the ramps of a programme.
#[derive(Default)]
struct Ramps {
    ended: usize,
    cut: usize,
}

/// The gains of an object in f64, `[frame][output]`, from the rules in the
/// head of `renderer.rs`: the panner's gains times the object's gain and its
/// trim; a ramp a straight line from the gains there are to the new ones.
fn gains_wanted(layout: &'static Layout, events: &Events, ramps: &mut Ramps) -> Vec<Wanted> {
    let trim = LayoutTrim::of(layout);
    let targets: Vec<(u64, u64, Vec<f64>)> = events
        .iter()
        .map(|(at, state)| {
            let ElementState::Object(s) = state else {
                panic!("objects alone")
            };
            let Gain::Db(db) = s.gain else {
                panic!("a level")
            };
            let pos = s.pos.map(f64::from);
            let level = f64::from(db) + trim.db(&Trims::Automatic, pos);
            let k = 10f64.powf(level / 20.0);
            let gains = object_gains(layout, pos).iter().map(|g| g * k).collect();
            (*at, u64::from(s.ramp), gains)
        })
        .collect();
    let outs = layout.channels();
    let mut wanted = Vec::with_capacity(FRAMES * outs);
    // the ramp in force: its first gains, where it starts, how long it is,
    // the ramps cut short before it, and the largest gain of all of those
    let (mut from, mut start, mut len) = (targets[0].2.clone(), 0, 0);
    let (mut cuts, mut largest) = (0, vec![0.0f64; outs]);
    let mut current = 0;
    let value = |from: &[f64], to: &[f64], start: u64, len: u64, t: u64, c: usize| {
        if t >= start + len {
            to[c]
        } else {
            from[c] + (to[c] - from[c]) * ((t - start) as f64 / len as f64)
        }
    };
    for t in 0..FRAMES as u64 {
        while targets.get(current + 1).is_some_and(|next| next.0 <= t) {
            let to = &targets[current].2;
            let here = |c| value(&from, to, start, len, t, c);
            let reached: Vec<f64> = (0..outs).map(here).collect();
            if t < start + len {
                cuts += 1;
                ramps.cut += 1;
                for (l, g) in largest.iter_mut().zip(to) {
                    *l = l.max(*g);
                }
            } else {
                cuts = 0;
                ramps.ended += usize::from(len > 0);
                largest.copy_from_slice(to);
            }
            current += 1;
            (from, start, len) = (reached, t, targets[current].1);
        }
        let to = &targets[current].2;
        for c in 0..outs {
            let gain = value(&from, to, start, len, t, c);
            let within = if t >= start + len {
                // the last factor is for the rounding of the f64 itself
                U * gain * (1.0 + 1.0 / 1_048_576.0)
            } else {
                gamma(6 * (cuts + 1)) * largest[c].max(from[c]).max(to[c])
            };
            wanted.push(Wanted { gain, within });
        }
    }
    wanted
}

/// What the errors of some renders came to, for reading.
#[derive(Default)]
struct Told {
    samples: u64,
    underflows: u64,
    signal: f64,
    mix: f64,
    gain: f64,
    /// The largest error as a share of its bound: of the mix, of the gains.
    share: [f64; 2],
    peaks: Vec<f64>,
}

impl Told {
    fn print(&self, what: &str) {
        let n = self.samples as f64;
        let floor = STEP * STEP / 12.0;
        let db = |v: f64| 10.0 * v.log10();
        let part = |of: f64, share: f64| {
            format!(
                "{:.1} dB under it, {:+.1} dB to the 24-bit rounding, at most {:.0} % of the bound",
                db(self.signal / of),
                db(of / n / floor),
                100.0 * share
            )
        };
        println!(
            "{what}: output {:.1} dBFS rms; mix {}; gains {}; {} of {} samples with a product \
             under the normal f32; peaks {:.1?} dBFS",
            db(self.signal / n),
            part(self.mix, self.share[0]),
            if self.gain > 0.0 {
                part(self.gain, self.share[1])
            } else {
                "not held here".into()
            },
            self.underflows,
            self.samples,
            self.peaks.iter().map(|p| 2.0 * db(*p)).collect::<Vec<_>>(),
        );
    }
}

/// A mix that was held to its bound: the gains the renderer used, by
/// element, its feeds, and the bound of each sample.
struct Mix {
    used: Vec<Vec<f32>>,
    out: Vec<f32>,
    bounds: Vec<f64>,
}

/// Holds the mix of `programme` to its bound, sample by sample: the feeds
/// against the f64 sums of the renderer's own gains.
fn hold_the_mix(
    layout: &'static Layout,
    options: RenderOptions,
    programme: &[Events],
    input: &[f32],
    told: &mut Told,
    what: &str,
) -> Mix {
    let used: Vec<Vec<f32>> = programme
        .iter()
        .map(|events| gains_used(layout, options, events))
        .collect();
    let out = run(&mut renderer(layout, options, programme), input);
    let (n, outs) = (programme.len(), layout.channels());
    told.peaks.resize(outs, 0.0);
    let mut bounds = Vec::with_capacity(FRAMES * outs);
    for t in 0..FRAMES {
        for c in 0..outs {
            let (mut sum, mut size, mut sounding, mut under) = (0.0, 0.0, 0, false);
            for (e, g) in used.iter().enumerate() {
                let product = f64::from(g[t * outs + c]) * f64::from(input[t * n + e]);
                sounding += usize::from(g[t * outs + c] != 0.0);
                under |= product != 0.0 && product.abs() < f64::from(f32::MIN_POSITIVE);
                sum += product;
                size += product.abs();
            }
            let y = f64::from(out[t * outs + c]);
            let mut bound = gamma(sounding) * size;
            if under {
                // the model of the bound has no underflow: a product may
                // lose half of the smallest f32 beside
                told.underflows += 1;
                bound += sounding as f64 * 2f64.powi(-150);
            }
            let error = (y - sum).abs();
            assert!(
                error <= bound,
                "{what}: sample {t}, output {c}: {y:e} is {error:e} from {sum:e}, \
                 {bound:e} allowed for {sounding} elements"
            );
            if bound > 0.0 {
                told.share[0] = told.share[0].max(error / bound);
            }
            told.samples += 1;
            told.signal += sum * sum;
            told.mix += error * error;
            told.peaks[c] = told.peaks[c].max(y.abs());
            bounds.push(bound);
        }
    }
    Mix { used, out, bounds }
}

/// Every layout, one element and sixteen, three levels, two seeds: the mix,
/// the gains at rest and in a ramp, and the feed as a whole each stay within
/// the bound worked out for them.
#[test]
fn a_feed_is_within_the_bounds_of_its_arithmetic() {
    let mut ramps = Ramps::default();
    for count in [1, 16] {
        for level in LEVELS_DB {
            for layout in &LAYOUTS {
                let mut told = Told::default();
                for seed in SEEDS {
                    let what = format!("{} of {count} at {level} dB, seed {seed}", layout.name);
                    let mut rng = Lcg(seed);
                    let programme: Vec<Events> = (0..count).map(|_| events(&mut rng)).collect();
                    let input = noise(&mut rng, level, FRAMES * count);
                    let mix = hold_the_mix(layout, DIRECT, &programme, &input, &mut told, &what);
                    let wanted: Vec<Vec<Wanted>> = programme
                        .iter()
                        .map(|events| gains_wanted(layout, events, &mut ramps))
                        .collect();
                    let outs = layout.channels();
                    for t in 0..FRAMES {
                        for c in 0..outs {
                            let (mut off, mut whole) = (0.0, 0.0);
                            let mut bound = mix.bounds[t * outs + c];
                            for (e, (g, w)) in mix.used.iter().zip(&wanted).enumerate() {
                                let (g, w) = (f64::from(g[t * outs + c]), w[t * outs + c]);
                                let error = (g - w.gain).abs();
                                assert!(
                                    error <= w.within,
                                    "{what}: sample {t}, output {c}, element {e}: the gain \
                                     {g:e} is {error:e} from {:e}, {:e} allowed",
                                    w.gain,
                                    w.within
                                );
                                if w.within > 0.0 {
                                    told.share[1] = told.share[1].max(error / w.within);
                                }
                                let x = f64::from(input[t * count + e]);
                                off += (g - w.gain) * x;
                                whole += w.gain * x;
                                bound += w.within * x.abs();
                            }
                            let y = f64::from(mix.out[t * outs + c]);
                            assert!(
                                (y - whole).abs() <= bound,
                                "{what}: sample {t}, output {c}: the feed {y:e} is not \
                                 within {bound:e} of {whole:e}"
                            );
                            told.gain += off * off;
                        }
                    }
                }
                told.print(&format!("{count} at {level} dBFS on {}", layout.name));
            }
        }
    }
    println!("{} ramps ended, {} were cut short", ramps.ended, ramps.cut);
    assert!(ramps.ended > 0 && ramps.cut > 0);
}

/// The mix keeps its bound under the downmix a render has by default, with a
/// bed among the objects, and where the position moves instead of the gains.
#[test]
fn the_mix_is_within_its_bound_under_every_reading() {
    for (name, options) in [
        ("default", RenderOptions::default()),
        (
            "position ramps",
            RenderOptions {
                ramp: RampMode::Position,
                ..RenderOptions::default()
            },
        ),
    ] {
        for layout in &LAYOUTS {
            let mut told = Told::default();
            for count in [1, 16] {
                let mut rng = Lcg(SEEDS[0]);
                let mut programme: Vec<Events> = (0..count).map(|_| events(&mut rng)).collect();
                if count > 1 {
                    programme[3] = vec![(0, bed(0)), (100, bed(50))];
                }
                let input = noise(&mut rng, 0.0, FRAMES * count);
                let what = format!("{name}, {} of {count}", layout.name);
                hold_the_mix(layout, options, &programme, &input, &mut told, &what);
            }
            told.print(&format!("{name} on {}", layout.name));
        }
    }
}

/// However the input is cut into calls, a programme of many elements comes
/// out the same to the bit, in either reading of a ramp.
#[test]
fn calls_of_any_length_make_the_render_of_one() {
    let mut rng = Lcg(SEEDS[0]);
    let mut programme: Vec<Events> = (0..5).map(|_| events(&mut rng)).collect();
    programme[2] = vec![(0, bed(0)), (100, bed(50))];
    let input = noise(&mut rng, -6.0, FRAMES * programme.len());
    for layout in [&LAYOUTS[0], &LAYOUTS[LAYOUTS.len() - 1]] {
        for ramp in [RampMode::Gain, RampMode::Position] {
            let options = RenderOptions {
                ramp,
                ..RenderOptions::default()
            };
            let whole = run(&mut renderer(layout, options, &programme), &input);
            for frames in [1, 7, 33, 4096] {
                let mut r = renderer(layout, options, &programme);
                let parts: Vec<f32> = input
                    .chunks(frames * programme.len())
                    .flat_map(|part| run(&mut r, part))
                    .collect();
                let differs =
                    (whole.iter().zip(&parts)).position(|(a, b)| a.to_bits() != b.to_bits());
                assert_eq!(
                    (parts.len(), differs),
                    (whole.len(), None),
                    "{} {ramp:?} by {frames}",
                    layout.name
                );
            }
        }
    }
}

/// Twice the input is twice the output to the bit, and the render of a sum
/// is the sum of the renders within what the three mixes may be off.
#[test]
fn a_render_is_linear_in_its_input() {
    const COUNT: usize = 16;
    let layout = oadec_render::layout("7.1.4").unwrap();
    let mut rng = Lcg(SEEDS[1]);
    let programme: Vec<Events> = (0..COUNT).map(|_| events(&mut rng)).collect();
    let a = noise(&mut rng, -7.0, FRAMES * COUNT);
    let b = noise(&mut rng, -7.0, FRAMES * COUNT);
    let render = |x: &[f32]| run(&mut renderer(layout, DIRECT, &programme), x);
    let map = |f: &dyn Fn(f32, f32) -> f32| -> Vec<f32> {
        a.iter().zip(&b).map(|(a, b)| f(*a, *b)).collect()
    };
    let (of_a, of_b) = (render(&a), render(&b));
    for (y, twice) in of_a.iter().zip(render(&map(&|a, _| 2.0 * a))) {
        assert_eq!((2.0 * y).to_bits(), twice.to_bits());
    }
    // 24-bit samples under half of full scale: their sums are exact
    let of_sum = render(&map(&|a, b| a + b));
    let sizes = render(&map(&|a, b| a.abs() + b.abs()));
    for (i, sum) in of_sum.iter().enumerate() {
        let error = (f64::from(*sum) - f64::from(of_a[i]) - f64::from(of_b[i])).abs();
        // |a + b| + |a| + |b| is at most twice |a| + |b|, whose render is
        // itself within a gamma of its sum
        let bound = 2.0 * gamma(COUNT) * f64::from(sizes[i]) * (1.0 + gamma(COUNT + 1));
        assert!(error <= bound, "{i}: {error:e} over {bound:e}");
    }
}

/// The readings of the small layouts.
const SMALL: [SmallLayout; 5] = [
    SmallLayout::Direct,
    SmallLayout::Downmix(WarpMode::Normal),
    SmallLayout::Downmix(WarpMode::Warping),
    SmallLayout::Downmix(WarpMode::LoRo),
    SmallLayout::Downmix(WarpMode::ProLogicIIx),
];

/// Positions all over the room, on its walls and beyond them.
fn grid() -> Vec<[f32; 3]> {
    let mut v = Vec::new();
    for z in 0..=4u8 {
        for y in 0..=8u8 {
            for x in 0..=8u8 {
                let at = |k: u8| f32::from(k) / 4.0 - 1.0;
                v.push([at(x), at(y), f32::from(z) / 4.0]);
            }
        }
    }
    v.extend([
        [0.137, -0.71, 0.33],
        [-0.9, 0.62, 0.91],
        [1.5, -2.0, 1.25],
        [-3.0, 0.1, -1.0],
        [f32::MAX, f32::MIN, f32::MAX],
        [f32::MIN_POSITIVE, -f32::MIN_POSITIVE, f32::MIN_POSITIVE],
        [1.0e-20, 16.0 / 31.0, 0.5],
    ]);
    v
}

/// The feeds of one object at every position of [`grid`], a frame each.
fn feeds(layout: &'static Layout, small: SmallLayout, flip: bool) -> Vec<Vec<f32>> {
    let options = RenderOptions {
        small,
        ..RenderOptions::default()
    };
    let mut r = Renderer::with_options(layout, &[spec(Element::Object)], options).unwrap();
    let grid = grid();
    for (t, &[x, y, z]) in grid.iter().enumerate() {
        let x = if flip { -x } else { x };
        let state = object([x, y, z], Gain::Db(0), 0);
        r.push(0, t as u64, &state).unwrap();
    }
    let out = run(&mut r, &vec![1.0; grid.len()]);
    out.chunks(layout.channels()).map(<[f32]>::to_vec).collect()
}

/// An object anywhere, in the room or past its walls, on every layout and in
/// every reading of the small ones: every feed is a finite number, none is
/// turned over, and some loudspeaker sounds. The power is not asked for: a
/// trim and a fold change it, and `point.rs` holds it where it is kept.
#[test]
fn every_position_gives_finite_feeds() {
    for layout in &LAYOUTS {
        for small in SMALL {
            for (at, feed) in grid().iter().zip(feeds(layout, small, false)) {
                let what = format!("{} {small:?} {at:?}: {feed:?}", layout.name);
                assert!(feed.iter().all(|v| v.is_finite() && *v >= 0.0), "{what}");
                assert!(feed.iter().any(|v| *v > 0.1), "{what}");
            }
        }
    }
}

/// An object on the other side of the room plays from the loudspeakers of
/// the other side. The mirror of an output is found from the places of the
/// loudspeakers; every layout has one for each.
#[test]
fn a_mirrored_object_gives_mirrored_feeds() {
    for layout in &LAYOUTS {
        let mirror: Vec<usize> = layout
            .speakers
            .iter()
            .map(|s| {
                let [x, y, z] = s.position;
                let across = |o: &oadec_render::Speaker| {
                    o.lfe == s.lfe && (o.lfe || o.position == [-x, y, z])
                };
                layout.speakers.iter().position(across).unwrap()
            })
            .collect();
        for small in SMALL {
            let here = feeds(layout, small, false);
            let there = feeds(layout, small, true);
            for ((at, a), b) in grid().iter().zip(&here).zip(&there) {
                for (c, &m) in mirror.iter().enumerate() {
                    let (a, b) = (f64::from(a[c]), f64::from(b[m]));
                    assert!(
                        (a - b).abs() <= 2.0 * U * a.max(b) + 1e-12,
                        "{} {small:?} {at:?} output {c}: {a} and {b}",
                        layout.name
                    );
                }
            }
        }
    }
}

/// The first sample of a ramp has the gains of before it and the one after
/// its last the new ones, to the bit; one cut short is left at the gains it
/// had reached. A ramp of 0 jumps, and nothing is asked of a jump.
#[test]
fn a_ramp_begins_and_ends_on_its_gains() {
    let a = object([-0.4, 0.3, 0.2], Gain::Db(-1), 0);
    let b = |ramp| object([0.7, -0.6, 0.8], Gain::Db(-5), ramp);
    let c = |ramp| object([0.1, 0.9, 0.0], Gain::Db(0), ramp);
    for layout in &LAYOUTS {
        let outs = layout.channels();
        let frame = |g: &[f32], t: usize| -> Vec<u32> {
            g[t * outs..(t + 1) * outs]
                .iter()
                .map(|v| v.to_bits())
                .collect()
        };
        let alone = |state: &ElementState| {
            let g = gains_used(layout, DIRECT, &vec![(0, state.clone())]);
            frame(&g, 0)
        };
        for len in [1u32, 2, 3, 31, 32, 1536, 1999] {
            let n = len as usize;
            let g = gains_used(layout, DIRECT, &vec![(0, a.clone()), (100, b(len))]);
            let what = format!("{} over {len}", layout.name);
            assert_eq!(frame(&g, 99), alone(&a), "{what}: before");
            assert_eq!(frame(&g, 100), alone(&a), "{what}: the first sample");
            assert_eq!(frame(&g, 100 + n), alone(&b(0)), "{what}: the end");
            assert_eq!(frame(&g, FRAMES - 1), alone(&b(0)), "{what}: after");
            let cut = 100 + n / 2;
            let events = vec![(0, a.clone()), (100, b(len)), (cut as u64, c(len))];
            let g = gains_used(layout, DIRECT, &events);
            assert_eq!(frame(&g, cut + n), alone(&c(0)), "{what}: the second end");
            // where the first ramp would have been: the two read the same
            // place of it by a product and by a quotient, a rounding apart
            let uncut = gains_used(layout, DIRECT, &vec![(0, a.clone()), (100, b(len))]);
            for o in 0..outs {
                let (x, y) = (g[cut * outs + o], uncut[cut * outs + o]);
                let largest = uncut[o].max(uncut[(FRAMES - 1) * outs + o]);
                assert!(
                    f64::from((x - y).abs()) <= 2.0 * gamma(6) * f64::from(largest),
                    "{what}: cut at {cut}, output {o}: {x} and {y}"
                );
            }
        }
    }
}
