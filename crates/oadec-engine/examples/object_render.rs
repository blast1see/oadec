//! A renderer over `oadec_engine::object_stream`: the objects of a TrueHD or
//! E-AC-3 JOC stream to 7.1.4, as interleaved little-endian 32-bit floats.
//!
//! ```text
//! cargo run --release -p oadec-engine --example object_render -- input.thd output.f32le
//! ```
//!
//! What a renderer of your own has to do is in [`Speakers`]: name the columns,
//! put each payload on the clock of the PCM, and render the PCM as it comes.
//! The panner here is `oadec-render`; the output is that of `oadec decode
//! --render 7.1.4 --render-timing stream` for a stream without damage.

use std::{
    env,
    fs::{self, File},
    io::{self, BufWriter, Read, Write},
};

use anyhow::{Result, bail, ensure};
use oadec_engine::object_stream::{
    CarrierCrc, OamdRef, ObjectBlock, ObjectCodec, ObjectColumn, ObjectConfig, ObjectEnd,
    ObjectEvent, ObjectFinding, ObjectSink, ObjectStreamOptions, SinkResult, Timeline,
    decode_object_reader,
};
use oadec_render::{Element, ElementSpec, RenderError, Renderer, Trims, layout};

/// Where the events go: the state of the programme, the panner and the output.
#[derive(Debug)]
pub struct Speakers<W> {
    out: W,
    /// Turns payloads into events: which element has which state from which
    /// sample on. A payload that repeats a state is no event. That of the
    /// programme is made at [`ObjectEvent::Opened`].
    timeline: Timeline,
    /// There from [`ObjectEvent::Opened`] on, which is the first event but
    /// for findings.
    renderer: Option<Renderer>,
    input: Vec<f32>,
    output: Vec<f32>,
    /// The columns of the programme, and whether it is one of JOC objects.
    columns: usize,
    joc: bool,
}

impl<W: Write> Speakers<W> {
    pub fn new(out: W) -> Self {
        Self {
            out,
            timeline: Timeline::default(),
            renderer: None,
            input: Vec::new(),
            output: Vec::new(),
            columns: 0,
            joc: false,
        }
    }

    /// An element to a column, in the order of the columns. The ids are those
    /// [`Timeline`] gives its events. Behind them are the channels that play
    /// before the first objects, each at its loudspeaker as it is.
    fn open(&mut self, config: &ObjectConfig) -> Result<()> {
        let elements: Vec<ElementSpec> = config
            .columns
            .iter()
            .filter(|column| !matches!(column, ObjectColumn::Channel { .. }))
            .map(|column| ElementSpec {
                id: column.element_id(),
                kind: match *column {
                    ObjectColumn::Bed { channel, .. } => Element::Bed(channel),
                    ObjectColumn::Dynamic { .. } => Element::Object,
                    // an object of an intermediate spatial format has no position
                    _ => Element::Silent,
                },
            })
            .collect();
        // on the clock of the PCM, whose double rates the metadata counts in halves
        self.timeline = config.timeline();
        let speakers = layout("7.1.4").expect("a layout of the renderer");
        // an element comes in from silence over the ramp of its first state
        let mut renderer = Renderer::new(speakers, &elements)?.with_initial_ramp();
        let channels = config.columns.iter().filter_map(|column| match *column {
            ObjectColumn::Channel { channel } => Some(channel),
            _ => None,
        });
        renderer.add_channels(&channels.collect::<Vec<_>>());
        self.renderer = Some(renderer);
        self.columns = elements.len();
        self.joc = config.codec == ObjectCodec::Eac3Joc;
        eprintln!(
            "{} Hz, {} columns to {}",
            config.sample_rate,
            config.columns.len(),
            speakers.names().join(" ")
        );
        Ok(())
    }

    /// Queues what a payload says. It comes before the PCM it is about, so
    /// everything in it is still ahead.
    fn update(&mut self, update: &OamdRef<'_>) -> Result<()> {
        let renderer = self.renderer.as_mut().expect("opened");
        // the first payload the timeline takes says what the programme is: one of
        // other columns than the PCM has would shut out all that are right, and so
        // would one of more or fewer: a TrueHD programme can be so, a JOC one not
        let described = update.payload.object_count;
        if update.matched_columns < described.min(self.columns)
            || self.joc && described != self.columns
        {
            eprintln!("unit {}: metadata of other columns, left out", update.unit);
            return Ok(());
        }
        let mut pushed = Ok(());
        // not `first_sample`, which has the offsets in it that are added here
        let taken = self.timeline.push(
            update.payload,
            update.base_sample,
            u64::from(update.container_offset),
            |event| match renderer.push_event(event) {
                // an element the programme has no column of
                Ok(()) | Err(RenderError::UnknownId(_)) => {}
                Err(error) => pushed = Err(error),
            },
        );
        if let Err(error) = taken {
            // no updates in it, those of another programme, or the first and too
            // broken to say what the programme is: nothing of it holds
            eprintln!("unit {}: {error}", update.unit);
            return Ok(());
        }
        pushed?;
        // what is said of all elements at once applies from the same sample
        let (oamd, from) = (update.payload, update.first_sample);
        let program = &oamd.program;
        renderer.set_bed_distribution(program.bed_chan_distribute, &program.beds, from);
        if let Some(trims) = oamd.trim_element() {
            renderer.set_trims(Trims::from_element(trims), from);
        }
        Ok(())
    }

    fn play(&mut self, block: &ObjectBlock<'_>) -> Result<()> {
        let renderer = self.renderer.as_mut().expect("opened");
        ensure!(block.first_sample == renderer.position(), "PCM is missing");
        self.input.clear();
        let samples = block.pcm.iter().map(|&v| v as f32 / 8_388_608.0);
        self.input.extend(samples);
        let speakers = renderer.layout().channels();
        self.output.resize(block.frames * speakers, 0.0);
        renderer.render(&self.input, &mut self.output);
        for sample in &self.output {
            self.out.write_all(&sample.to_le_bytes())?;
        }
        Ok(())
    }
}

impl<W: Write> ObjectSink for Speakers<W> {
    fn on_event(&mut self, event: ObjectEvent<'_>) -> SinkResult {
        match event {
            ObjectEvent::Opened(config) => self.open(config),
            ObjectEvent::Metadata(update) => self.update(&update),
            ObjectEvent::Pcm(block) => self.play(&block),
            ObjectEvent::Finding(ObjectFinding::CarrierCrc {
                status: CarrierCrc::Valid,
                ..
            }) => Ok(()),
            // the objects come in behind channels alone: nothing said of them
            // before holds, and their first states do at once
            ObjectEvent::Finding(ObjectFinding::ObjectsBegin { at_sample, .. }) => {
                self.timeline.current.clear();
                let renderer = self.renderer.as_mut().expect("opened");
                renderer.begin_anew(at_sample);
                Ok(())
            }
            // damage is told and not muted: a player would fade out here
            ObjectEvent::Finding(finding) => {
                eprintln!("{finding:?}");
                Ok(())
            }
            _ => Ok(()),
        }
    }
}

/// Renders the stream `input` gives to `output`, as it arrives.
pub fn render(input: impl Read, output: impl Write) -> Result<ObjectEnd> {
    let mut speakers = Speakers::new(output);
    let mut options = ObjectStreamOptions::default();
    // the channels alone before the first objects are played too
    options.leading_channels = true;
    let end = decode_object_reader(input, &options, &mut speakers)?;
    speakers.out.flush()?;
    Ok(end)
}

fn main() -> Result<()> {
    let args: Vec<_> = env::args_os().skip(1).collect();
    let [input, output] = args.as_slice() else {
        bail!("usage: object_render INPUT OUTPUT.f32le (INPUT may be -)");
    };
    let reader: Box<dyn Read> = if input == "-" {
        Box::new(io::stdin().lock())
    } else {
        Box::new(File::open(input)?)
    };
    let end = render(reader, BufWriter::new(File::create_new(output)?));
    // an input that is refused leaves no empty file in the way of the next try
    if fs::metadata(output).is_ok_and(|file| file.len() == 0) {
        fs::remove_file(output)?;
    }
    match end? {
        ObjectEnd::Complete(stats) if stats.errors == 0 => {
            eprintln!("{} samples", stats.samples);
            Ok(())
        }
        // the output is whole, and what was damaged is in it as it was decoded
        ObjectEnd::Complete(stats) => bail!(
            "all {} samples are written, but the stream has {} errors",
            stats.samples,
            stats.errors
        ),
        // what came before the change is rendered whole
        ObjectEnd::Stopped { stats, change, .. } => bail!(
            "stopped after {} samples: {:?} at byte {}",
            stats.samples,
            change.reason,
            change.offset
        ),
        _ => bail!("the reader ended in a way this example does not know"),
    }
}
