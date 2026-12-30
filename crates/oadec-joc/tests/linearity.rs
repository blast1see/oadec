//! The object path from the downmix to an object -- analysis, quadrature,
//! matrix, synthesis -- is linear in the downmix (round 20, package P4).

use oadec_emdf::joc::{Joc, JocObject, MAX_BANDS, MAX_CHANNELS, Slope};
use oadec_joc::{Analysis, BANDS, Carry, Complex, JocDecoder, Quadrature, Synthesis};

const INPUTS: usize = 5;
const OBJECTS: usize = 3;
const SLOTS: usize = 24;
const FRAMES: usize = 4;

/// Knuth's MMIX generator, the top 53 bits as a value in [0, 1).
struct Lcg(u64);

impl Lcg {
    fn unit(&mut self) -> f64 {
        self.0 = (self.0)
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 11) as f64 / (1u64 << 53) as f64
    }

    /// Every input's samples, within a quarter of full scale.
    fn downmix(&mut self) -> Vec<Vec<f64>> {
        (0..INPUTS)
            .map(|_| {
                (0..FRAMES * SLOTS * BANDS)
                    .map(|_| (2.0 * self.unit() - 1.0) / 4.0)
                    .collect()
            })
            .collect()
    }
}

/// The payload of frame `f`: every gain within ±2, the two slopes in turn.
fn payload(rng: &mut Lcg, f: usize) -> Joc {
    let object = |rng: &mut Lcg, steep: bool| JocObject {
        num_bands: 23,
        sparse: false,
        quant_idx: 1,
        slope: if steep { Slope::Steep } else { Slope::Smooth },
        num_dpoints: 1,
        offset_ts: [7, 0],
        mtx_q: vec![std::array::from_fn::<_, MAX_CHANNELS, _>(|_| {
            std::array::from_fn::<_, MAX_BANDS, _>(|_| 76 + (rng.unit() * 41.0) as u8)
        })],
        sparse_channel: None,
    };
    Joc {
        dmx_config: 3,
        num_channels: INPUTS,
        num_objects: OBJECTS,
        ext_config: 0,
        clipgain: 1.0,
        seq_count: f as u16,
        objects: (0..OBJECTS)
            .map(|o| Some(object(rng, (o + f) % 2 == 1)))
            .collect(),
        bits_used: 0,
        padding_zero: true,
    }
}

/// The objects of a downmix, one after another.
fn objects(downmix: &[Vec<f64>], payloads: &[Joc]) -> Vec<f64> {
    let carry = |k| {
        if k < 3 {
            Carry::Plain
        } else {
            Carry::Shifted { plus: false }
        }
    };
    let mut analysis: Vec<_> = (0..INPUTS).map(|_| Analysis::new()).collect();
    let mut quadrature: Vec<_> = (0..INPUTS).map(|k| Quadrature::new(carry(k))).collect();
    let mut synthesis: Vec<_> = (0..OBJECTS).map(|_| Synthesis::new()).collect();
    let mut decoder = JocDecoder::new(INPUTS, OBJECTS);
    let mut out = vec![Vec::new(); OBJECTS];
    let (mut split, mut pcm) = ([Complex::default(); BANDS], [0.0; BANDS]);
    let mut turned = vec![split; INPUTS];
    let mut made = vec![split; OBJECTS];
    for (f, payload) in payloads.iter().enumerate() {
        decoder.update(payload, SLOTS);
        for ts in 0..SLOTS {
            for (k, x) in downmix.iter().enumerate() {
                let slot = &x[(f * SLOTS + ts) * BANDS..][..BANDS];
                analysis[k].step(slot.try_into().unwrap(), &mut split);
                quadrature[k].step(&split, &mut turned[k]);
            }
            decoder.reconstruct(ts, &turned, &mut made);
            for (o, samples) in out.iter_mut().enumerate() {
                synthesis[o].step(&made[o], &mut pcm);
                samples.extend_from_slice(&pcm);
            }
        }
    }
    out.concat()
}

/// The objects of a sum of downmixes are the sum of their objects, within
/// what the f64 values of the path are held to everywhere (1e-12).
#[test]
fn the_objects_of_a_sum_are_the_sum_of_the_objects() {
    let mut rng = Lcg(20_261_229);
    let payloads: Vec<Joc> = (0..FRAMES).map(|f| payload(&mut rng, f)).collect();
    let (x, y) = (rng.downmix(), rng.downmix());
    let (a, b) = (0.75, -1.5);
    let both: Vec<Vec<f64>> = x
        .iter()
        .zip(&y)
        .map(|(x, y)| x.iter().zip(y).map(|(x, y)| a * x + b * y).collect())
        .collect();
    let [of_x, of_y, of_both] = [&x, &y, &both].map(|d| objects(d, &payloads));
    let loudest = of_both.iter().fold(0.0f64, |m, v| m.max(v.abs()));
    assert!(loudest > 0.5, "{loudest}");
    for (i, ((x, y), got)) in of_x.iter().zip(&of_y).zip(&of_both).enumerate() {
        let want = a * x + b * y;
        assert!((got - want).abs() <= 1e-12, "{i}: {got} against {want}");
    }
}
