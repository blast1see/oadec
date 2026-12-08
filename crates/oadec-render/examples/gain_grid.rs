//! Prints, as JSON, the gains the renderer gives a point object on a grid of
//! OAMD positions and every bed channel, for comparing with another model.
//!
//! ```text
//! cargo run -p oadec-render --example gain_grid > grid.json
//! ```
//!
//! Grid: OAMD x, y in {0, 0.25, 0.5, 0.75, 1}, z in {0, 0.5, 1} (x left to
//! right, y front to back), converted by ETSI TS 103 420 table B.3.

use oadec_emdf::oamd::BedChannel;
use oadec_render::direct::bed_gains_with;
use oadec_render::{BedMode, LAYOUTS, point_gains};

fn gains_json(names: &[&str], gains: &[f64]) -> String {
    let parts: Vec<String> = names
        .iter()
        .zip(gains)
        .map(|(n, g)| format!("\"{n}\": {g:e}"))
        .collect();
    format!("{{{}}}", parts.join(", "))
}

fn main() {
    let steps = [0.0, 0.25, 0.5, 0.75, 1.0];
    let mut layouts = Vec::new();
    for l in &LAYOUTS {
        let names = l.names();
        let (index, positions): (Vec<usize>, Vec<[f64; 3]>) = l
            .speakers
            .iter()
            .enumerate()
            .filter(|(_, s)| !s.lfe)
            .map(|(i, s)| (i, s.position))
            .unzip();
        let mut points = Vec::new();
        for z in [0.0, 0.5, 1.0] {
            for y in steps {
                for x in steps {
                    let adm = [2.0 * (x - 0.5), 2.0 * (0.5 - y), z];
                    let mut full = vec![0.0; l.channels()];
                    for (i, g) in index.iter().zip(point_gains(&positions, adm)) {
                        full[*i] = g;
                    }
                    points.push(format!(
                        "{{\"oamd\": [{x}, {y}, {z}], \"gains\": {}}}",
                        gains_json(&names, &full)
                    ));
                }
            }
        }
        let mut beds = Vec::new();
        for ch in BedChannel::ALL {
            for (mode, tag) in [
                (BedMode::Cartesian, "cartesian"),
                (BedMode::MappingRules, "rules"),
            ] {
                beds.push(format!(
                    "{{\"bed\": \"{ch:?}\", \"mode\": \"{tag}\", \"gains\": {}}}",
                    gains_json(&names, &bed_gains_with(l, ch, mode, false))
                ));
            }
        }
        layouts.push(format!(
            "\"{}\": {{\"channels\": [{}], \"points\": [\n{}\n], \"beds\": [\n{}\n]}}",
            l.name,
            names
                .iter()
                .map(|n| format!("\"{n}\""))
                .collect::<Vec<_>>()
                .join(", "),
            points.join(",\n"),
            beds.join(",\n")
        ));
    }
    println!("{{{}}}", layouts.join(",\n"));
}
