//! `oadec decode --render LAYOUT`: the object programme rendered to a
//! loudspeaker layout as it is decoded, in place of an object output.
//!
//! The decode and its metadata timeline are those of `--format damf`: the
//! element rows and the events a DAMF set would be written from go to
//! [`oadec_render::Renderer`] instead, a block at a time, and its loudspeaker
//! feeds to a 32-bit float WAVE file or raw samples. Nothing of the object
//! output reaches the disk, and memory does not grow with the stream. See
//! `docs/render.md`.

use std::fs::File;
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};

pub use oadec_render::Layout;
use oadec_render::{RenderOptions, Renderer, SmallLayout, program_elements};
use oadec_spatial::{Event, Program, WarpMode};

use crate::decode::{WavOut, WavSample, WavSpec};

/// What `--render` asks for.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RenderTo {
    /// The loudspeaker layout.
    pub layout: &'static Layout,
    /// A WAVE file (`--format wav`); headerless little-endian 32-bit float
    /// samples otherwise (`--format pcm`).
    pub wave: bool,
}

/// The layout called `name`, or the names there are.
///
/// # Errors
/// A name no layout has, in words that list them.
pub fn layout_named(name: &str) -> Result<&'static Layout, String> {
    oadec_render::layout(name).ok_or_else(|| {
        let names: Vec<&str> = oadec_render::LAYOUTS.iter().map(|l| l.name).collect();
        format!(
            "{name:?} is no layout the renderer knows; it knows {}",
            names.join(", ")
        )
    })
}

/// What a render of a stream without an object programme is told, ahead of
/// why it has none.
pub const NO_OBJECTS: &str = "--render renders an object programme (TrueHD presentation 3 with \
     Atmos, or E-AC-3 with JOC objects) and this stream carries none; decode its channels with \
     --format wav or pcm";

/// Frames rendered at a time: the buffers are this long whatever the stream.
const BLOCK: usize = 4096;

/// Full scale of the 24-bit element rows.
const SCALE: f32 = 1.0 / 8_388_608.0;

enum Out {
    Wave(WavOut),
    Pcm(BufWriter<File>),
}

/// The renderer and the file it writes.
pub(crate) struct RenderWriter {
    renderer: Renderer,
    out: Out,
    path: PathBuf,
    /// Element samples of the frames not yet rendered, `elements` a frame.
    input: Vec<f32>,
    output: Vec<f32>,
    bytes: Vec<u8>,
    frames: u64,
    /// Output samples whose magnitude is above full scale.
    over: u64,
    isf_objects: usize,
    mode: Option<WarpMode>,
    events: u64,
    /// What the WAVE header could not say of the channels.
    mask_note: Option<String>,
}

impl RenderWriter {
    /// Opens `path` for a render of `program` at `rate`. `warp` is the mode
    /// the 5.1 and 2.0 downmixes follow; `None` is read as warping.
    pub(crate) fn create(
        path: &Path,
        program: &Program,
        rate: u32,
        to: RenderTo,
        warp: Option<WarpMode>,
    ) -> anyhow::Result<Self> {
        let options = RenderOptions {
            small: SmallLayout::for_warp_mode(warp),
            ..RenderOptions::default()
        };
        let renderer = Renderer::with_options(to.layout, &program_elements(program), options)?;
        let file = BufWriter::new(
            File::create(path)
                .map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", path.display())))?,
        );
        let channels = u16::try_from(to.layout.channels()).expect("a layout has few channels");
        let out = if to.wave {
            Out::Wave(WavOut::create(
                file,
                WavSpec {
                    channels,
                    rate,
                    mask: to.layout.wave_mask().unwrap_or(0),
                    sample: WavSample::Float32,
                },
            )?)
        } else {
            Out::Pcm(file)
        };
        let small = matches!(to.layout.name, "2.0" | "5.1");
        let unnamed: Vec<&str> = to
            .layout
            .speakers
            .iter()
            .filter(|s| s.wave_bit().is_none())
            .map(|s| s.name)
            .collect();
        let mask_note = (to.wave && !unnamed.is_empty()).then(|| {
            format!(
                "render: WAVE has no channel mask bit for {}; writing an unassigned mask",
                unnamed.join(", ")
            )
        });
        Ok(Self {
            renderer,
            out,
            path: path.to_path_buf(),
            input: Vec::with_capacity(BLOCK * program.elements()),
            output: Vec::with_capacity(BLOCK * to.layout.channels()),
            bytes: Vec::with_capacity(BLOCK * to.layout.channels() * 4),
            frames: 0,
            over: 0,
            isf_objects: program.isf_objects,
            mode: small.then(|| warp.unwrap_or(WarpMode::Warping)),
            events: 0,
            mask_note,
        })
    }

    pub(crate) fn push_event(&mut self, event: &Event) -> io::Result<()> {
        self.events += 1;
        self.renderer.push_event(event).map_err(io::Error::other)
    }

    /// Takes rows of 24-bit element samples; an element a row does not
    /// carry is silence.
    pub(crate) fn write_frames<'a>(
        &mut self,
        rows: impl Iterator<Item = &'a [i32]>,
        elements: usize,
    ) -> io::Result<()> {
        let n = self.renderer.elements();
        for row in rows {
            let have = elements.min(row.len()).min(n);
            self.input
                .extend(row[..have].iter().map(|&v| v as f32 * SCALE));
            self.input.extend(std::iter::repeat_n(0.0, n - have));
            if self.input.len() >= BLOCK * n.max(1) {
                self.flush()?;
            }
        }
        self.flush()
    }

    fn flush(&mut self) -> io::Result<()> {
        let n = self.renderer.elements();
        let frames = self.input.len().checked_div(n).unwrap_or(0);
        if frames == 0 {
            return Ok(());
        }
        let outs = self.renderer.layout().channels();
        self.output.resize(frames * outs, 0.0);
        self.renderer.render(&self.input, &mut self.output);
        self.input.clear();
        self.bytes.clear();
        for &v in &self.output {
            if v.abs() > 1.0 {
                self.over += 1;
            }
            self.bytes.extend_from_slice(&v.to_le_bytes());
        }
        self.frames += frames as u64;
        match &mut self.out {
            Out::Wave(w) => w.write(&self.bytes),
            Out::Pcm(w) => w.write_all(&self.bytes),
        }
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    /// Closes the file and says what was rendered.
    pub(crate) fn finish(mut self) -> io::Result<Rendered> {
        self.flush()?;
        let rf64 = match self.out {
            Out::Wave(w) => w.finish()?,
            Out::Pcm(mut w) => {
                w.flush()?;
                false
            }
        };
        let layout = self.renderer.layout();
        let mut said = Vec::new();
        if let Some(mode) = self.mode {
            said.push(format!(
                "render: {} of warp mode {} (docs/render.md)",
                if layout.name == "2.0" {
                    "the Lo/Ro of the 5.1"
                } else {
                    "the 5.1"
                },
                mode.damf_name()
            ));
        }
        if let Some(line) = self.mask_note.take() {
            said.push(line);
        }
        if self.isf_objects > 0 {
            said.push(format!(
                "render: {} intermediate-spatial-format objects are not rendered: no public source gives their positions",
                self.isf_objects
            ));
        }
        if self.renderer.late_events() > 0 {
            said.push(format!(
                "render: {} events came after the samples they apply to and took effect at the next one",
                self.renderer.late_events()
            ));
        }
        if self.over > 0 {
            said.push(format!(
                "render: {} samples above full scale, kept in the float output",
                self.over
            ));
        }
        Ok(Rendered {
            frames: self.frames,
            channels: layout.channels(),
            events: self.events,
            rf64,
            said,
        })
    }
}

/// What a finished render says.
pub(crate) struct Rendered {
    pub(crate) frames: u64,
    pub(crate) channels: usize,
    pub(crate) events: u64,
    pub(crate) rf64: bool,
    pub(crate) said: Vec<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    use oadec_emdf::oamd::BedChannel;
    use oadec_emdf::oamd::Gain;
    use oadec_spatial::program::{
        BedState, ElementState, FIRST_OBJECT_ID, ObjectState, bed_channel_id,
    };

    fn object_event(sample_pos: u64, pos: [f32; 3], ramp: u32) -> Event {
        Event {
            id: FIRST_OBJECT_ID,
            sample_pos,
            state: ElementState::Object(ObjectState {
                active: true,
                pos,
                snap: false,
                elevation: true,
                zones: 0,
                size: [0.0; 3],
                importance: 1.0,
                gain: Gain::Db(0),
                ramp,
                trim_bypass: false,
                screen_factor: 0.0,
                depth_factor: 0.25,
            }),
            previous: None,
        }
    }

    /// The rows arrive in pieces of any length, the renderer takes them in
    /// blocks of its own, and the file holds what one call of the renderer
    /// over the whole programme gives: rows a block apart, events between
    /// them, a row shorter than the programme (silence for the rest), and
    /// the samples above full scale counted.
    #[test]
    fn the_file_is_the_render_of_the_whole_programme() {
        let program = Program {
            beds: vec![vec![BedChannel::L]],
            isf_index: None,
            isf_objects: 0,
            dynamic_objects: 1,
        };
        let layout = oadec_render::layout("2.0").unwrap();
        let dir = std::env::temp_dir().join(format!("oadec-render-writer-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("r.pcm");
        let to = RenderTo {
            layout,
            wave: false,
        };
        let total = 3 * BLOCK + 517;
        let rows: Vec<[i32; 2]> = (0..total)
            .map(|i| {
                let i = i as i32;
                [
                    (i * 7919) % 4_000_000 - 2_000_000,
                    (i * 104_729) % 8_000_000 - 4_000_000,
                ]
            })
            .collect();
        // the bed is louder than full scale where the object adds to it
        let rows: Vec<[i32; 2]> = rows
            .iter()
            .enumerate()
            .map(|(i, r)| if i == 10 { [8_000_000, 8_000_000] } else { *r })
            .collect();
        let events = [
            Event {
                id: bed_channel_id(BedChannel::L),
                sample_pos: 0,
                state: ElementState::Bed(BedState {
                    active: true,
                    importance: 1.0,
                    gain: Gain::Db(0),
                    ramp: 0,
                    trim_bypass: false,
                }),
                previous: None,
            },
            object_event(0, [-1.0, 1.0, 0.0], 0),
            object_event(BLOCK as u64 - 3, [1.0, 1.0, 0.0], 700),
            object_event(2 * BLOCK as u64 + 5, [0.0, 1.0, 0.0], 0),
        ];
        let mut w = RenderWriter::create(&path, &program, 48_000, to, None).unwrap();
        let pieces = [1, 40, BLOCK + 3, 1536, BLOCK, 2, total];
        let mut at = 0;
        let mut next_event = 0;
        for len in pieces {
            let end = (at + len).min(total);
            while next_event < events.len() && events[next_event].sample_pos < end as u64 {
                w.push_event(&events[next_event]).unwrap();
                next_event += 1;
            }
            if at == 0 {
                // a row that carries the bed alone: the object is silent
                w.write_frames(std::iter::once(&rows[0][..1]), 1).unwrap();
                w.write_frames(rows[1..end].iter().map(|r| &r[..]), 2)
                    .unwrap();
            } else {
                w.write_frames(rows[at..end].iter().map(|r| &r[..]), 2)
                    .unwrap();
            }
            at = end;
        }
        let done = w.finish().unwrap();
        assert_eq!(
            (done.frames, done.channels, done.events),
            (total as u64, 2, 4)
        );
        let written: Vec<f32> = std::fs::read(&path)
            .unwrap()
            .as_chunks::<4>()
            .0
            .iter()
            .map(|b| f32::from_le_bytes(*b))
            .collect();

        let mut whole = Renderer::with_options(
            layout,
            &program_elements(&program),
            RenderOptions {
                small: SmallLayout::for_warp_mode(None),
                ..RenderOptions::default()
            },
        )
        .unwrap();
        for e in &events {
            whole.push_event(e).unwrap();
        }
        let mut input: Vec<f32> = rows
            .iter()
            .flat_map(|r| r.iter().map(|&v| v as f32 * SCALE))
            .collect();
        input[1] = 0.0;
        let mut output = vec![0.0; total * 2];
        whole.render(&input, &mut output);
        assert_eq!(written, output);
        let over = output.iter().filter(|v| v.abs() > 1.0).count();
        assert!(over > 0);
        assert!(
            done.said.iter().any(|l| l
                == &format!("render: {over} samples above full scale, kept in the float output")),
            "{:?}",
            done.said
        );
        // 2.0 is a downmix, and says of which warp mode
        assert!(
            done.said
                .iter()
                .any(|l| l.contains("the Lo/Ro of the 5.1 of warp mode warping")),
            "{:?}",
            done.said
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
