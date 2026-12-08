//! Renders a DAMF set (`<base>.atmos`, `.atmos.metadata`, `.atmos.audio`) to
//! a loudspeaker layout and writes a 32-bit float WAVE file.
//!
//! ```text
//! cargo run --release -p oadec-render --example render_damf -- \
//!     <base> <layout> <out.wav> [--audio-f32 <raw> <channels>] \
//!     [--bed object|table6|cartesian|rules] [--ramp gain|position] \
//!     [--small direct|stream|normal|warping|loro|pliix]
//! ```
//!
//! `--small` picks how 5.1 and 2.0 are reached ([`SmallLayout`]): `stream`,
//! the default, takes the 5.1 downmix the set's `warpMode` names (warping
//! when it names none), `normal`, `warping`, `loro` and `pliix` name one,
//! and `direct` (experimental) renders to the layout itself.
//!
//! `--audio-f32` takes the element audio from a headerless little-endian
//! 32-bit float file instead of the CAF of the set (same element order: bed
//! channels as listed in `.atmos`, then the objects). Only the fields the
//! renderer uses are read from the metadata; it is a small reader for the
//! files oadec writes, not a general DAMF parser.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{self, BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::Instant;

use oadec_emdf::oamd::{BedChannel, Gain};
use oadec_render::{
    BedMode, Element, ElementSpec, RampMode, RenderOptions, Renderer, SmallLayout, layout,
};
use oadec_spatial::program::{BedState, ElementState, ObjectState, WarpMode, damf_channel_name};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

/// Elements of the set in audio order, with their ids.
fn read_atmos(path: &Path) -> Result<Vec<ElementSpec>> {
    let text = std::fs::read_to_string(path)?;
    let mut specs = Vec::new();
    let mut section = "";
    let mut pending: Option<BedChannel> = None;
    for line in text.lines() {
        let t = line.trim();
        if t == "bedInstances:" || t == "objects:" {
            section = if t == "objects:" { "objects" } else { "beds" };
            continue;
        }
        if section == "beds" {
            if let Some(name) = t.strip_prefix("- channel:") {
                let name = name.trim();
                pending = Some(
                    BedChannel::ALL
                        .into_iter()
                        .find(|c| damf_channel_name(*c) == name)
                        .ok_or_else(|| format!("unknown bed channel {name}"))?,
                );
            } else if let (Some(id), Some(ch)) = (t.strip_prefix("ID:"), pending.take()) {
                specs.push(ElementSpec {
                    id: Some(id.trim().parse()?),
                    kind: Element::Bed(ch),
                });
            }
        } else if section == "objects" {
            if let Some(id) = t.strip_prefix("- ID:") {
                specs.push(ElementSpec {
                    id: Some(id.trim().parse()?),
                    kind: Element::Object,
                });
            } else if !line.starts_with("    ") && !line.is_empty() {
                section = "";
            }
        }
    }
    Ok(specs)
}

/// The `warpMode` of a set's `.atmos` header, if it names one.
fn read_warp_mode(path: &Path) -> Result<Option<WarpMode>> {
    let text = std::fs::read_to_string(path)?;
    for line in text.lines() {
        if let Some(name) = line.trim().strip_prefix("warpMode:") {
            let name = name.trim();
            return [
                WarpMode::Normal,
                WarpMode::Warping,
                WarpMode::ProLogicIIx,
                WarpMode::LoRo,
            ]
            .into_iter()
            .find(|m| m.damf_name() == name)
            .map(Some)
            .ok_or_else(|| format!("unknown warpMode {name}").into());
        }
    }
    Ok(None)
}

fn parse_gain(v: &str) -> Result<Gain> {
    if v == "-inf" {
        return Ok(Gain::MinusInfinity);
    }
    let db: f64 = v.parse()?;
    Ok(Gain::Db(db.round() as i8))
}

fn parse_pos(v: &str) -> Result<[f32; 3]> {
    let inner = v.trim().trim_start_matches('[').trim_end_matches(']');
    let p: Vec<f32> = inner
        .split(',')
        .map(|s| s.trim().parse::<f32>())
        .collect::<std::result::Result<_, _>>()?;
    Ok([p[0], p[1], p[2]])
}

/// Every event of the metadata file as (id, sample, full state), in file
/// order; later events carry only what changed, so states accumulate.
fn read_events(path: &Path, specs: &[ElementSpec]) -> Result<Vec<(u32, u64, ElementState)>> {
    let kinds: BTreeMap<u32, Element> =
        specs.iter().filter_map(|s| Some((s.id?, s.kind))).collect();
    let text = std::fs::read_to_string(path)?;
    let mut states: BTreeMap<u32, ElementState> = BTreeMap::new();
    let mut events = Vec::new();
    let mut current: Option<(u32, u64, ElementState)> = None;
    let flush = |cur: &mut Option<(u32, u64, ElementState)>,
                 states: &mut BTreeMap<u32, ElementState>,
                 events: &mut Vec<(u32, u64, ElementState)>| {
        if let Some((id, pos, st)) = cur.take() {
            states.insert(id, st.clone());
            events.push((id, pos, st));
        }
    };
    for line in text.lines() {
        let t = line.trim();
        if let Some(id) = t.strip_prefix("- ID:") {
            flush(&mut current, &mut states, &mut events);
            let id: u32 = id.trim().parse()?;
            let state = states
                .get(&id)
                .cloned()
                .unwrap_or_else(|| match kinds.get(&id) {
                    Some(Element::Bed(_)) => ElementState::Bed(BedState {
                        active: true,
                        importance: 1.0,
                        gain: Gain::Db(0),
                        ramp: 0,
                        trim_bypass: false,
                    }),
                    _ => ElementState::Object(ObjectState {
                        active: true,
                        pos: [0.0, 0.0, 0.0],
                        snap: false,
                        elevation: true,
                        zones: 0,
                        size: [0.0; 3],
                        importance: 1.0,
                        gain: Gain::Db(0),
                        ramp: 0,
                        trim_bypass: false,
                        screen_factor: 0.0,
                        depth_factor: 0.25,
                    }),
                });
            current = Some((id, 0, state));
            continue;
        }
        let Some((_, pos, state)) = current.as_mut() else {
            continue;
        };
        let Some((key, value)) = t.split_once(':') else {
            continue;
        };
        let value = value.trim();
        match (key, state) {
            ("samplePos", _) => *pos = value.parse()?,
            ("active", ElementState::Bed(s)) => s.active = value == "true",
            ("active", ElementState::Object(s)) => s.active = value == "true",
            ("gain", ElementState::Bed(s)) => s.gain = parse_gain(value)?,
            ("gain", ElementState::Object(s)) => s.gain = parse_gain(value)?,
            ("rampLength", ElementState::Bed(s)) => s.ramp = value.parse()?,
            ("rampLength", ElementState::Object(s)) => s.ramp = value.parse()?,
            ("pos", ElementState::Object(s)) => s.pos = parse_pos(value)?,
            ("size", ElementState::Object(s)) => s.size = [value.parse()?; 3],
            _ => {}
        }
    }
    flush(&mut current, &mut states, &mut events);
    Ok(events)
}

/// Element audio, a block of frames at a time, as full-scale floats.
enum Audio {
    Caf {
        reader: BufReader<File>,
        channels: usize,
        left: Option<u64>,
    },
    F32 {
        reader: BufReader<File>,
        channels: usize,
    },
}

impl Audio {
    fn caf(path: &Path) -> Result<Self> {
        let mut r = BufReader::new(File::open(path)?);
        let mut head = [0u8; 8];
        r.read_exact(&mut head)?;
        if &head[..4] != b"caff" {
            return Err("not a CAF file".into());
        }
        let mut channels = 0usize;
        loop {
            let mut ch = [0u8; 12];
            r.read_exact(&mut ch)?;
            let size = i64::from_be_bytes(ch[4..12].try_into()?);
            match &ch[..4] {
                b"desc" => {
                    let mut d = vec![0u8; size as usize];
                    r.read_exact(&mut d)?;
                    channels = u32::from_be_bytes(d[24..28].try_into()?) as usize;
                    let bits = u32::from_be_bytes(d[28..32].try_into()?);
                    if bits != 24 {
                        return Err(format!("CAF of {bits}-bit samples").into());
                    }
                }
                b"data" => {
                    let mut edit = [0u8; 4];
                    r.read_exact(&mut edit)?;
                    let left = (size >= 4).then(|| (size - 4) as u64);
                    return Ok(Self::Caf {
                        reader: r,
                        channels,
                        left,
                    });
                }
                _ => {
                    r.seek(SeekFrom::Current(size))?;
                }
            }
        }
    }

    const fn channels(&self) -> usize {
        match self {
            Self::Caf { channels, .. } | Self::F32 { channels, .. } => *channels,
        }
    }

    /// Up to `frames` frames into `out`; the number read (0 at the end).
    fn read(&mut self, frames: usize, out: &mut Vec<f32>) -> io::Result<usize> {
        let ch = self.channels();
        let (reader, width, left) = match self {
            Self::Caf { reader, left, .. } => (reader, 3usize, left.as_mut()),
            Self::F32 { reader, .. } => (reader, 4usize, None),
        };
        let mut want = frames * ch * width;
        if let Some(l) = &left {
            want = want.min(**l as usize);
        }
        let mut buf = vec![0u8; want];
        let mut got = 0;
        while got < want {
            let n = reader.read(&mut buf[got..])?;
            if n == 0 {
                break;
            }
            got += n;
        }
        let whole = got / (ch * width);
        let bytes = &buf[..whole * ch * width];
        if let Some(l) = left {
            *l -= bytes.len() as u64;
        }
        out.clear();
        if width == 3 {
            const SCALE: f32 = 1.0 / 8_388_608.0;
            out.extend(bytes.as_chunks::<3>().0.iter().map(|b| {
                let v = (i32::from(b[0] as i8) << 16) | (i32::from(b[1]) << 8) | i32::from(b[2]);
                v as f32 * SCALE
            }));
        } else {
            out.extend(
                bytes
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .map(|b| f32::from_le_bytes(*b)),
            );
        }
        Ok(whole)
    }
}

/// A 32-bit float WAVE file (format tag 3), sizes patched at the end.
struct Wav {
    out: BufWriter<File>,
    data: u64,
}

impl Wav {
    fn create(path: &Path, channels: usize, rate: u32) -> io::Result<Self> {
        let mut out = BufWriter::new(File::create(path)?);
        let ch = channels as u16;
        out.write_all(b"RIFF\0\0\0\0WAVEfmt ")?;
        out.write_all(&16u32.to_le_bytes())?;
        out.write_all(&3u16.to_le_bytes())?;
        out.write_all(&ch.to_le_bytes())?;
        out.write_all(&rate.to_le_bytes())?;
        out.write_all(&(rate * 4 * u32::from(ch)).to_le_bytes())?;
        out.write_all(&(4 * ch).to_le_bytes())?;
        out.write_all(&32u16.to_le_bytes())?;
        out.write_all(b"data\0\0\0\0")?;
        Ok(Self { out, data: 0 })
    }

    fn write(&mut self, samples: &[f32]) -> io::Result<()> {
        let mut bytes = Vec::with_capacity(samples.len() * 4);
        for s in samples {
            bytes.extend_from_slice(&s.to_le_bytes());
        }
        self.data += bytes.len() as u64;
        self.out.write_all(&bytes)
    }

    fn finish(mut self) -> io::Result<()> {
        let data = u32::try_from(self.data).map_err(|_| io::Error::other("over 4 GiB"))?;
        self.out.seek(SeekFrom::Start(4))?;
        self.out.write_all(&(36 + data).to_le_bytes())?;
        self.out.seek(SeekFrom::Start(40))?;
        self.out.write_all(&data.to_le_bytes())?;
        self.out.flush()
    }
}

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.len() < 3 {
        return Err(
            "usage: render_damf <base> <layout> <out.wav> [--audio-f32 <raw> <channels>] \
                    [--bed object|table6|cartesian|rules] [--ramp gain|position] \
                    [--small direct|stream|normal|warping|loro|pliix]"
                .into(),
        );
    }
    let base = &args[0];
    let lay = layout(&args[1]).ok_or_else(|| format!("unknown layout {}", args[1]))?;
    let out_path = PathBuf::from(&args[2]);
    // the documented default: the 5.1 downmix the set's warp mode names
    let mut options = RenderOptions {
        small: SmallLayout::for_warp_mode(read_warp_mode(Path::new(&format!("{base}.atmos")))?),
        ..RenderOptions::default()
    };
    let mut raw: Option<(PathBuf, usize)> = None;
    let mut i = 3;
    let value = |k: usize| -> Result<&str> {
        args.get(k)
            .map(String::as_str)
            .ok_or_else(|| format!("{} needs a value", args[k - 1]).into())
    };
    while i < args.len() {
        let bad = |v: &str| format!("{} {v}?", args[i]);
        match args[i].as_str() {
            "--audio-f32" => {
                raw = Some((PathBuf::from(value(i + 1)?), value(i + 2)?.parse()?));
                i += 3;
                continue;
            }
            "--bed" => {
                options.bed = match value(i + 1)? {
                    "object" => BedMode::Object,
                    "table6" => BedMode::SpeakerAnchored,
                    "cartesian" => BedMode::Cartesian,
                    "rules" => BedMode::MappingRules,
                    v => return Err(bad(v).into()),
                };
            }
            "--ramp" => {
                options.ramp = match value(i + 1)? {
                    "gain" => RampMode::Gain,
                    "position" => RampMode::Position,
                    v => return Err(bad(v).into()),
                };
            }
            "--small" => {
                options.small = match value(i + 1)? {
                    "direct" => SmallLayout::Direct,
                    "stream" => SmallLayout::for_warp_mode(read_warp_mode(Path::new(&format!(
                        "{base}.atmos"
                    )))?),
                    "normal" => SmallLayout::Downmix(WarpMode::Normal),
                    "warping" => SmallLayout::Downmix(WarpMode::Warping),
                    "loro" => SmallLayout::Downmix(WarpMode::LoRo),
                    "pliix" => SmallLayout::Downmix(WarpMode::ProLogicIIx),
                    v => return Err(bad(v).into()),
                };
            }
            other => return Err(format!("unknown argument {other}").into()),
        }
        i += 2;
    }
    let t0 = Instant::now();
    let specs = read_atmos(Path::new(&format!("{base}.atmos")))?;
    let mut events = read_events(Path::new(&format!("{base}.atmos.metadata")), &specs)?;
    events.sort_by_key(|e| e.1);
    let mut audio = match raw {
        Some((path, channels)) => Audio::F32 {
            reader: BufReader::new(File::open(path)?),
            channels,
        },
        None => Audio::caf(Path::new(&format!("{base}.atmos.audio")))?,
    };
    if audio.channels() < specs.len() {
        return Err(format!(
            "{} audio channels for {} elements",
            audio.channels(),
            specs.len()
        )
        .into());
    }
    // the audio may carry more channels than the set lists: they are silent
    let mut all = specs.clone();
    all.extend((specs.len()..audio.channels()).map(|_| ElementSpec {
        id: None,
        kind: Element::Silent,
    }));
    let mut renderer = Renderer::with_options(lay, &all, options)?;
    let mut wav = Wav::create(&out_path, lay.channels(), 48_000)?;
    let block = 4096usize;
    let mut input = Vec::new();
    let mut output = Vec::new();
    let mut next = 0usize;
    let mut render_time = 0.0f64;
    loop {
        let frames = audio.read(block, &mut input)?;
        if frames == 0 {
            break;
        }
        let end = renderer.position() + frames as u64;
        while next < events.len() && events[next].1 < end {
            let (id, pos, state) = &events[next];
            let index = all
                .iter()
                .position(|s| s.id == Some(*id))
                .ok_or("unknown id")?;
            renderer.push(index, *pos, state)?;
            next += 1;
        }
        output.resize(frames * lay.channels(), 0.0);
        let r0 = Instant::now();
        renderer.render(&input, &mut output);
        render_time += r0.elapsed().as_secs_f64();
        wav.write(&output)?;
    }
    wav.finish()?;
    let seconds = renderer.position() as f64 / 48_000.0;
    let wall = t0.elapsed().as_secs_f64();
    eprintln!(
        "{} frames ({seconds:.2} s) of {} elements to {}: render {render_time:.3} s ({:.0}x), \
         whole {wall:.3} s ({:.0}x), {} events, {} late",
        renderer.position(),
        specs.len(),
        lay.name,
        seconds / render_time.max(1e-9),
        seconds / wall.max(1e-9),
        events.len(),
        renderer.late_events()
    );
    Ok(())
}
