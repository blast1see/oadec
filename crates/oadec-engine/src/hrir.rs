//! oadec's HRIR file: the head-related impulse responses a binaural render
//! (`decode --render binaural`) folds the render through.
//!
//! A set is two files of one name: a WAVE file of 32-bit IEEE float samples
//! in two channels, the left ear and the right, the responses of the
//! directions one after another (`taps` frames each); and a JSON file
//! beside it that says what they are:
//!
//! ```json
//! {
//!   "format": "oadec-hrir",
//!   "version": 1,
//!   "sample_rate": 48000,
//!   "taps": 256,
//!   "directions": [[0.0, 0.0, 1.2], [5.0, 0.0, 1.2]],
//!   "source": "the SOFA file it was made from",
//!   "license": "the licence the SOFA file gives"
//! }
//! ```
//!
//! A direction is azimuth (degrees, counter-clockwise from the front),
//! elevation (degrees up) and distance (metres), as AES69 (SOFA) gives them,
//! in the order of the responses. `tools/sofa_to_hrir.py` makes a set of a
//! SOFA file. oadec carries no set of its own.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use oadec_render::{Direction, HrirSet};
use serde::Deserialize;

/// What the JSON file says.
#[derive(Debug, Deserialize)]
struct Description {
    format: String,
    version: u32,
    sample_rate: u32,
    taps: usize,
    directions: Vec<[f64; 3]>,
    source: String,
    license: String,
}

/// The format the JSON file names.
pub const FORMAT: &str = "oadec-hrir";

/// The version of the format this oadec reads.
pub const VERSION: u32 = 1;

/// A set read from its files.
#[derive(Debug, Clone, PartialEq)]
pub struct Hrir {
    pub set: HrirSet,
    /// The WAVE file's name.
    pub name: String,
    /// The file the set was made from, as the JSON file names it.
    pub source: String,
    /// The licence the JSON file gives.
    pub license: String,
}

/// The WAVE file and the JSON file of the set `path` names: the one given,
/// and the other of the same name beside it.
#[must_use]
pub fn files(path: &Path) -> (PathBuf, PathBuf) {
    if path
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("json"))
    {
        (path.with_extension("wav"), path.to_path_buf())
    } else {
        (path.to_path_buf(), path.with_extension("json"))
    }
}

/// Reads the set `path` names: its WAVE file or its JSON file.
///
/// # Errors
/// A file that cannot be read, a JSON file of another format or version, a
/// WAVE file that is not two channels of 32-bit float at the rate the JSON
/// file gives, or samples that are not the directions and taps it gives.
pub fn load(path: &Path) -> Result<Hrir> {
    let (wav, json) = files(path);
    let text = std::fs::read_to_string(&json).with_context(|| {
        format!(
            "{}: the JSON file of the HRIR set (tools/sofa_to_hrir.py makes both)",
            json.display()
        )
    })?;
    let d: Description = serde_json::from_str(&text)
        .with_context(|| format!("{}: not the JSON file of an HRIR set", json.display()))?;
    if d.format != FORMAT || d.version != VERSION {
        bail!(
            "{}: an HRIR set of format {:?} version {}; this oadec reads {FORMAT:?} version {VERSION}",
            json.display(),
            d.format,
            d.version
        );
    }
    let bytes = std::fs::read(&wav).with_context(|| format!("{}", wav.display()))?;
    let samples =
        float_stereo(&bytes, d.sample_rate).with_context(|| format!("{}", wav.display()))?;
    let directions = d
        .directions
        .iter()
        .map(|&[azimuth, elevation, distance]| Direction {
            azimuth,
            elevation,
            distance,
        })
        .collect();
    let set = HrirSet::new(d.sample_rate, d.taps, directions, samples)
        .with_context(|| format!("{} and {}", wav.display(), json.display()))?;
    Ok(Hrir {
        set,
        name: wav
            .file_name()
            .map_or_else(String::new, |n| n.to_string_lossy().into_owned()),
        source: d.source,
        license: d.license,
    })
}

/// The `SubFormat` of `WAVE_FORMAT_EXTENSIBLE` for IEEE float samples,
/// `KSDATAFORMAT_SUBTYPE_IEEE_FLOAT` (00000003-0000-0010-8000-00aa00389b71),
/// as it lies in the file.
const SUBTYPE_IEEE_FLOAT: [u8; 16] = [
    0x03, 0x00, 0x00, 0x00, 0x00, 0x00, 0x10, 0x00, 0x80, 0x00, 0x00, 0xAA, 0x00, 0x38, 0x9B, 0x71,
];

/// The samples of a WAVE file of two channels of 32-bit IEEE float at
/// `rate`, interleaved.
fn float_stereo(b: &[u8], rate: u32) -> Result<Vec<f32>> {
    if b.len() < 12 || &b[..4] != b"RIFF" || &b[8..12] != b"WAVE" {
        bail!("not a RIFF WAVE file");
    }
    let u16_at = |i: usize| u16::from_le_bytes([b[i], b[i + 1]]);
    let u32_at = |i: usize| u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]);
    let mut i = 12;
    let mut format = None;
    while i + 8 <= b.len() {
        let len = u32_at(i + 4) as usize;
        let body = i + 8;
        let Some(end) = body.checked_add(len).filter(|&e| e <= b.len()) else {
            bail!(
                "chunk {:?} runs past the end of the file",
                String::from_utf8_lossy(&b[i..i + 4])
            );
        };
        match &b[i..i + 4] {
            b"fmt " if len >= 16 => {
                let tag = u16_at(body);
                // WAVE_FORMAT_IEEE_FLOAT, or WAVE_FORMAT_EXTENSIBLE of that subtype
                let float = tag == 3
                    || (tag == 0xFFFE
                        && len >= 40
                        && b[body + 24..body + 40] == SUBTYPE_IEEE_FLOAT);
                format = Some((float, u16_at(body + 2), u32_at(body + 4), u16_at(body + 14)));
            }
            b"data" => {
                let Some((float, channels, have_rate, bits)) = format else {
                    bail!("no fmt chunk before the data");
                };
                if !float || bits != 32 || channels != 2 {
                    bail!(
                        "an HRIR set is two channels (left, right) of 32-bit IEEE float, and \
                         this file is {channels} channels of {bits}-bit {}",
                        if float { "float" } else { "integers" }
                    );
                }
                if have_rate != rate {
                    bail!("the file is at {have_rate} Hz and its JSON file says {rate} Hz");
                }
                if !len.is_multiple_of(8) {
                    bail!("the data chunk is {len} bytes, not whole frames of two 32-bit samples");
                }
                return Ok(b[body..end]
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .map(|s| f32::from_le_bytes(*s))
                    .collect());
            }
            _ => {}
        }
        i = end + (len & 1);
    }
    bail!("no data chunk")
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A WAVE file of two channels of 32-bit float (tag 3) holding `samples`.
    pub(crate) fn float_wave(samples: &[f32], rate: u32) -> Vec<u8> {
        let data: Vec<u8> = samples.iter().flat_map(|v| v.to_le_bytes()).collect();
        let mut b = Vec::new();
        b.extend_from_slice(b"RIFF");
        b.extend_from_slice(&(4 + 26 + 12 + 8 + data.len() as u32).to_le_bytes());
        b.extend_from_slice(b"WAVE");
        b.extend_from_slice(b"fmt ");
        b.extend_from_slice(&18u32.to_le_bytes());
        b.extend_from_slice(&3u16.to_le_bytes());
        b.extend_from_slice(&2u16.to_le_bytes());
        b.extend_from_slice(&rate.to_le_bytes());
        b.extend_from_slice(&(rate * 8).to_le_bytes());
        b.extend_from_slice(&8u16.to_le_bytes());
        b.extend_from_slice(&32u16.to_le_bytes());
        b.extend_from_slice(&0u16.to_le_bytes());
        b.extend_from_slice(b"fact");
        b.extend_from_slice(&4u32.to_le_bytes());
        b.extend_from_slice(&(samples.len() as u32 / 2).to_le_bytes());
        b.extend_from_slice(b"data");
        b.extend_from_slice(&(data.len() as u32).to_le_bytes());
        b.extend_from_slice(&data);
        b
    }

    /// Writes a set of `directions` and `samples` as `dir/name.wav` and
    /// `dir/name.json`, and returns the WAVE file's path.
    pub(crate) fn write_set(
        dir: &Path,
        name: &str,
        rate: u32,
        taps: usize,
        directions: &[[f64; 3]],
        samples: &[f32],
    ) -> PathBuf {
        let wav = dir.join(format!("{name}.wav"));
        std::fs::write(&wav, float_wave(samples, rate)).unwrap();
        let json = serde_json::json!({
            "format": FORMAT,
            "version": VERSION,
            "sample_rate": rate,
            "taps": taps,
            "directions": directions,
            "source": "synthetic.sofa",
            "license": "made by the test",
        });
        std::fs::write(wav.with_extension("json"), json.to_string()).unwrap();
        wav
    }

    fn temp(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("oadec-hrir-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// The set is read from either of its files: the directions in order,
    /// each ear's response, the rate, the source and the licence.
    #[test]
    fn a_set_is_read_from_either_file() {
        let dir = temp("read");
        let samples: Vec<f32> = (0..12).map(|i| i as f32 / 16.0).collect();
        let wav = write_set(
            &dir,
            "s",
            48_000,
            3,
            &[[0.0, 0.0, 1.2], [90.0, 30.0, 1.2]],
            &samples,
        );
        let a = load(&wav).unwrap();
        let b = load(&wav.with_extension("json")).unwrap();
        assert_eq!(a, b);
        assert_eq!(a.set.rate(), 48_000);
        assert_eq!(a.set.taps(), 3);
        assert_eq!(a.set.directions()[1].azimuth, 90.0);
        assert_eq!(a.set.directions()[1].elevation, 30.0);
        assert_eq!(
            a.set.ears(1),
            [vec![0.375, 0.5, 0.625], vec![0.4375, 0.5625, 0.6875]]
        );
        assert_eq!(
            (a.name.as_str(), a.source.as_str(), a.license.as_str()),
            ("s.wav", "synthetic.sofa", "made by the test")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// What is not a set is refused, saying why.
    #[test]
    fn what_is_not_a_set_is_refused() {
        let dir = temp("refused");
        let d = [[0.0, 0.0, 1.0]];
        let wav = write_set(&dir, "s", 48_000, 2, &d, &[0.0; 4]);
        let json = wav.with_extension("json");
        let refused = |what: &str| format!("{:#}", load(&wav).unwrap_err()).contains(what);

        // samples that are not the directions and taps
        std::fs::write(&wav, float_wave(&[0.0; 6], 48_000)).unwrap();
        assert!(refused("holds 6 samples"));
        // another rate
        std::fs::write(&wav, float_wave(&[0.0; 4], 44_100)).unwrap();
        assert!(refused("44100 Hz and its JSON file says 48000"));
        // integers, or another channel count
        let mut ints = float_wave(&[0.0; 4], 48_000);
        ints[20] = 1;
        std::fs::write(&wav, &ints).unwrap();
        assert!(refused("of 32-bit integers"));
        let mut mono = float_wave(&[0.0; 4], 48_000);
        mono[22] = 1;
        std::fs::write(&wav, &mono).unwrap();
        assert!(refused("1 channels"));
        std::fs::write(&wav, b"RIFX").unwrap();
        assert!(refused("not a RIFF WAVE"));
        // a data chunk longer than the file
        let mut cut = float_wave(&[0.0; 4], 48_000);
        cut.truncate(cut.len() - 1);
        std::fs::write(&wav, &cut).unwrap();
        assert!(refused("runs past the end"));
        // another format, another version, no JSON file
        std::fs::write(&wav, float_wave(&[0.0; 4], 48_000)).unwrap();
        let text = std::fs::read_to_string(&json).unwrap();
        std::fs::write(&json, text.replace("\"version\":1", "\"version\":2")).unwrap();
        assert!(refused("version 2"));
        std::fs::write(&json, text.replace("oadec-hrir", "sofa")).unwrap();
        assert!(refused("format \"sofa\""));
        std::fs::write(&json, "{}").unwrap();
        assert!(refused("not the JSON file of an HRIR set"));
        std::fs::remove_file(&json).unwrap();
        assert!(refused("tools/sofa_to_hrir.py"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `float_wave` of `samples` as `WAVE_FORMAT_EXTENSIBLE` of `subformat`.
    fn extensible_wave(samples: &[f32], rate: u32, subformat: [u8; 16]) -> Vec<u8> {
        let data: Vec<u8> = samples.iter().flat_map(|v| v.to_le_bytes()).collect();
        let mut fmt = Vec::new();
        fmt.extend_from_slice(&0xFFFEu16.to_le_bytes());
        fmt.extend_from_slice(&2u16.to_le_bytes());
        fmt.extend_from_slice(&rate.to_le_bytes());
        fmt.extend_from_slice(&(rate * 8).to_le_bytes());
        fmt.extend_from_slice(&8u16.to_le_bytes());
        fmt.extend_from_slice(&32u16.to_le_bytes());
        fmt.extend_from_slice(&22u16.to_le_bytes());
        fmt.extend_from_slice(&32u16.to_le_bytes());
        fmt.extend_from_slice(&3u32.to_le_bytes());
        fmt.extend_from_slice(&subformat);
        let mut b = Vec::new();
        b.extend_from_slice(b"RIFF");
        b.extend_from_slice(&(4 + 8 + fmt.len() as u32 + 8 + data.len() as u32).to_le_bytes());
        b.extend_from_slice(b"WAVE");
        b.extend_from_slice(b"fmt ");
        b.extend_from_slice(&(fmt.len() as u32).to_le_bytes());
        b.extend_from_slice(&fmt);
        b.extend_from_slice(b"data");
        b.extend_from_slice(&(data.len() as u32).to_le_bytes());
        b.extend_from_slice(&data);
        b
    }

    /// A WAVE_FORMAT_EXTENSIBLE file is read as float only of the float
    /// `SubFormat`, every byte of it: another subtype that begins as it
    /// does (here PCM's GUID with its first byte 3) is not float.
    #[test]
    fn an_extensible_file_is_float_only_of_the_float_subformat() {
        let dir = temp("extensible");
        let wav = write_set(&dir, "s", 48_000, 2, &[[0.0, 0.0, 1.0]], &[0.0; 4]);
        let samples = [0.25, -0.5, 0.75, -1.0];
        std::fs::write(&wav, extensible_wave(&samples, 48_000, SUBTYPE_IEEE_FLOAT)).unwrap();
        assert_eq!(
            load(&wav).unwrap().set.ears(0),
            [vec![0.25, 0.75], vec![-0.5, -1.0]]
        );
        let mut other = SUBTYPE_IEEE_FLOAT;
        other[15] ^= 1;
        std::fs::write(&wav, extensible_wave(&samples, 48_000, other)).unwrap();
        let e = format!("{:#}", load(&wav).unwrap_err());
        assert!(e.contains("of 32-bit integers"), "{e}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A data chunk that is not whole frames is refused, not cut to them.
    #[test]
    fn a_data_chunk_of_part_of_a_frame_is_refused() {
        let dir = temp("part");
        let wav = write_set(&dir, "s", 48_000, 1, &[[0.0, 0.0, 1.0]], &[0.0; 2]);
        let mut b = float_wave(&[0.5, 0.5, 0.0], 48_000);
        // the data chunk is two samples and two bytes of the third
        b.truncate(b.len() - 2);
        b[54..58].copy_from_slice(&10u32.to_le_bytes());
        // the pad byte of a chunk of odd length
        b.push(0);
        let riff = b.len() as u32 - 8;
        b[4..8].copy_from_slice(&riff.to_le_bytes());
        std::fs::write(&wav, &b).unwrap();
        let e = format!("{:#}", load(&wav).unwrap_err());
        assert!(e.contains("10 bytes, not whole frames"), "{e}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Taps that make more samples than an index reaches are refused, not
    /// wrapped round to the samples the file holds.
    #[test]
    fn taps_beyond_an_index_are_refused() {
        let dir = temp("taps");
        let wav = write_set(&dir, "s", 48_000, 1, &[[0.0, 0.0, 1.0]; 4], &[0.0; 8]);
        std::fs::write(&wav, float_wave(&[], 48_000)).unwrap();
        let json = wav.with_extension("json");
        let text = std::fs::read_to_string(&json).unwrap();
        let taps = usize::MAX / 2 + 1;
        std::fs::write(
            &json,
            text.replace("\"taps\":1", &format!("\"taps\":{taps}")),
        )
        .unwrap();
        let e = format!("{:#}", load(&wav).unwrap_err());
        assert!(e.contains("more samples than an index reaches"), "{e}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
