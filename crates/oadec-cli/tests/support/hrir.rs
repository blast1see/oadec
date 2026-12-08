//! Synthetic HRIR sets for the tests of a binaural render.
//!
//! No measured set is in the repository (`docs/render.md` says where to find
//! one), so a test that renders to the ears writes a set of its own, in
//! oadec's HRIR format: a WAVE file of 32-bit floats, two channels (the left
//! ear, the right one), the responses of every direction one after the
//! other, and a JSON file beside it that names the directions.

use std::path::{Path, PathBuf};

/// Writes an HRIR set as `dir/{name}.wav` and `dir/{name}.json` and returns
/// the WAVE file. `directions` are azimuth, elevation and distance, in
/// degrees and metres; `samples` holds `taps` frames of the two ears for
/// each of them, in their order, the left ear first in a frame.
///
/// # Panics
/// Where `samples` is not that long, or a file cannot be written.
pub fn write(
    dir: &Path,
    name: &str,
    rate: u32,
    taps: usize,
    directions: &[[f64; 3]],
    samples: &[f32],
) -> PathBuf {
    assert_eq!(
        samples.len(),
        directions.len() * taps * 2,
        "a set's samples"
    );
    let data: Vec<u8> = samples.iter().flat_map(|v| v.to_le_bytes()).collect();
    let mut b = Vec::new();
    b.extend_from_slice(b"RIFF");
    b.extend_from_slice(&(4 + 24 + 8 + data.len() as u32).to_le_bytes());
    b.extend_from_slice(b"WAVEfmt ");
    b.extend_from_slice(&16u32.to_le_bytes());
    for v in [3u16, 2] {
        b.extend_from_slice(&v.to_le_bytes());
    }
    b.extend_from_slice(&rate.to_le_bytes());
    b.extend_from_slice(&(rate * 8).to_le_bytes());
    for v in [8u16, 32] {
        b.extend_from_slice(&v.to_le_bytes());
    }
    b.extend_from_slice(b"data");
    b.extend_from_slice(&(data.len() as u32).to_le_bytes());
    b.extend_from_slice(&data);
    let wav = dir.join(format!("{name}.wav"));
    std::fs::write(&wav, b).unwrap();
    let list: Vec<String> = directions
        .iter()
        .map(|d| format!("[{}, {}, {}]", d[0], d[1], d[2]))
        .collect();
    let json = format!(
        "{{\"format\": \"oadec-hrir\", \"version\": 1, \"sample_rate\": {rate}, \"taps\": {taps}, \
         \"directions\": [{}], \"source\": \"made by the test\", \"license\": \"none\"}}",
        list.join(", ")
    );
    std::fs::write(dir.join(format!("{name}.json")), json).unwrap();
    wav
}
