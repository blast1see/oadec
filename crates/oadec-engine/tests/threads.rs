//! A decode on threads is the decode on one.
//!
//! Every way the engine decodes one presentation of a TrueHD stream -- to
//! samples from a source and as the stream arrives, to a DAMF set, to an ADM
//! file and to loudspeaker feeds, from a file and from a stream read once --
//! is run on one thread, on two and on three, and everything that comes of it
//! is held to be the same: the bytes written, what is said while it runs and
//! after it, in its order, and the verdict. The streams are the fixtures,
//! fixtures laid end to end, and copies of the object stream damaged, cut,
//! repeated and out of order.

use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use oadec_engine::api::{self, ObjectOptions, OnError, PcmBytes, PcmOptions, Source};
use oadec_engine::output::{Container, PcmForm};
use oadec_engine::render::{RenderTo, layout_named};
use oadec_engine::stream::{
    LOOK_AHEAD, LayoutChange, PcmFrame, StreamDecoder, StreamEvent, StreamOptions, StreamSink,
    decode_reader,
};
use oadec_truehd::{Extractor, Unit};

const OBJECTS: &str = "authored-scene.mlp";

/// Threads held to one: the calling one and one more, and two more.
const MORE: [usize; 2] = [2, 3];

fn fixture(name: &str) -> Vec<u8> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../oadec-cli/tests/fixtures")
        .join(name);
    std::fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

fn units(stream: &[u8]) -> Vec<Unit> {
    let mut extractor = Extractor::new();
    extractor.push(stream);
    let mut units = Vec::new();
    while let Some(unit) = extractor.next_unit().expect("the stream frames") {
        units.push(unit);
    }
    units.extend(extractor.finish().expect("the stream ends").0);
    units
}

fn joined(units: &[Unit]) -> Vec<u8> {
    units.iter().flat_map(|u| u.bytes.clone()).collect()
}

/// The object stream cut to `n` units.
fn objects(n: usize) -> Vec<Unit> {
    let mut all = units(&fixture(OBJECTS));
    assert!(all.len() >= n, "{} units", all.len());
    all.truncate(n);
    all
}

/// Streams a decode of the object presentation meets: as it is, and not.
fn streams() -> Vec<(String, Vec<u8>)> {
    let clean = objects(1800);
    let other = fixture("truehd-51-88k.thd");
    let mut all = vec![("as it is".to_string(), joined(&clean))];
    let mut cut = joined(&clean);
    cut.truncate(cut.len() - 37);
    all.push(("cut inside a unit".to_string(), cut));
    let mut moved = clean.clone();
    moved.drain(400..420);
    let again = moved[700..710].to_vec();
    moved.splice(900..900, again);
    moved.swap(1100, 1101);
    all.push(("units lost, repeated and moved".to_string(), joined(&moved)));
    all.push((
        "another configuration between".to_string(),
        [joined(&clean[..900]), other, joined(&clean)].concat(),
    ));
    let mut state = 0x9e37_79b9_7f4a_7c15u64;
    let mut draw = |below: usize| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state % below as u64) as usize
    };
    for trial in 0..4 {
        let mut bytes = joined(&clean);
        for _ in 0..[1, 4, 12, 40][trial] {
            // past the first unit, which a decode cannot begin without
            let at = clean[0].bytes.len() + draw(bytes.len() - clean[0].bytes.len());
            if draw(4) == 0 {
                bytes.drain(at..(at + 1 + draw(5000)).min(bytes.len()));
            } else {
                bytes[at] ^= 1 << draw(8);
            }
        }
        all.push((format!("damage {trial}"), bytes));
    }
    all
}

/// What a decode came to: what it wrote, and what it said, with the error or
/// the verdict last.
#[derive(Debug, PartialEq)]
struct Came {
    wrote: Vec<(String, Vec<u8>)>,
    said: String,
}

impl Came {
    fn holds(&self, other: &Self, what: &str) {
        assert_eq!(self.said, other.said, "{what}");
        let names = |c: &Self| c.wrote.iter().map(|w| w.0.clone()).collect::<Vec<_>>();
        assert_eq!(names(self), names(other), "{what}");
        for (a, b) in self.wrote.iter().zip(&other.wrote) {
            assert!(a.1 == b.1, "{what}: {} differs", a.0);
        }
    }
}

fn to_samples(bytes: &[u8], options: &PcmOptions) -> Came {
    let source = Source::memory("stream", bytes.to_vec());
    let mut sink = PcmBytes::default();
    let mut said = Vec::new();
    let end = api::decode_pcm(&source, options, &mut sink, &mut said)
        .and_then(api::Pcm::findings)
        .map(|found| found.report(&mut said));
    Came {
        wrote: vec![("samples".to_string(), sink.bytes)],
        said: format!("{}{end:?}", String::from_utf8_lossy(&said)),
    }
}

#[test]
fn samples_of_a_source_are_the_same_on_threads() {
    let mut all = streams();
    for name in [
        "mlp-51-96k.mlp",
        "truehd-20-192k.thd",
        "truehd-51-88k.thd",
        OBJECTS,
    ] {
        all.push((name.to_string(), fixture(name)));
    }
    for (what, bytes) in all {
        for presentation in 0..4 {
            let plain = PcmOptions {
                presentation: Some(presentation),
                ..PcmOptions::default()
            };
            let asked = [
                ("", plain.clone()),
                (
                    "--start",
                    PcmOptions {
                        start: Some(0.4),
                        ..plain.clone()
                    },
                ),
                (
                    "--on-error stop",
                    PcmOptions {
                        on_error: Some(OnError::Stop),
                        keep_duplicates: true,
                        ..plain
                    },
                ),
            ];
            for (how, options) in asked {
                let one = to_samples(&bytes, &options);
                for threads in MORE {
                    let more = to_samples(
                        &bytes,
                        &PcmOptions {
                            threads: Some(threads),
                            ..options.clone()
                        },
                    );
                    one.holds(
                        &more,
                        &format!("{what}, -p {presentation} {how}, {threads}"),
                    );
                }
            }
        }
    }
}

/// What a sink was told, in order, the samples run together.
#[derive(Debug, Default, PartialEq)]
struct Heard {
    events: Vec<(usize, StreamEvent)>,
    pcm: Vec<u8>,
    units: Vec<u64>,
}

impl StreamSink for Heard {
    fn event(&mut self, event: &StreamEvent) -> anyhow::Result<()> {
        self.events.push((self.units.len(), event.clone()));
        Ok(())
    }

    fn pcm(&mut self, frame: PcmFrame<'_>) -> anyhow::Result<()> {
        self.pcm.extend_from_slice(frame.bytes);
        self.units.push(frame.unit);
        Ok(())
    }
}

fn stream_options(threads: usize, presentation: usize, split: bool) -> StreamOptions {
    StreamOptions {
        pcm: PcmOptions {
            presentation: Some(presentation),
            threads: (threads > 1).then_some(threads),
            ..PcmOptions::default()
        },
        on_layout_change: Some(if split {
            LayoutChange::Split
        } else {
            LayoutChange::Stop
        }),
        ..StreamOptions::new("<stdin>")
    }
}

#[test]
fn a_stream_as_it_arrives_is_the_same_on_threads() {
    for (what, bytes) in streams() {
        for presentation in 1..4 {
            for split in [false, true] {
                let heard = |threads: usize, piece: usize, flush: bool| {
                    let mut heard = Heard::default();
                    let mut decoder =
                        StreamDecoder::new(stream_options(threads, presentation, split));
                    for (k, piece) in bytes.chunks(piece).enumerate() {
                        decoder.push(piece, &mut heard).expect("pushed");
                        if flush && k % 7 == 6 {
                            decoder.flush(&mut heard).expect("flushed");
                        }
                    }
                    let end = decoder.finish(&mut heard);
                    let end = end.map(|e| (e.findings.verdict(), e.samples, e.units, e.bytes));
                    (heard, end.map_err(|e| format!("{e:#}")))
                };
                let one = heard(1, 64 << 10, false);
                for threads in MORE {
                    for (piece, flush) in [(64 << 10, false), (5000, true)] {
                        assert!(
                            one == heard(threads, piece, flush),
                            "{what}, -p {presentation}, split {split}, {threads} threads, \
                             pieces of {piece}"
                        );
                    }
                }
            }
        }
    }
}

/// What was pushed is told when the decode is flushed, though the threads
/// would have had more units for a run.
#[test]
fn a_flush_tells_everything_read() {
    let units = objects(1000);
    let mut decoder = StreamDecoder::new(stream_options(3, 3, false));
    let mut heard = Heard::default();
    let (mut pushed, mut flushed) = (0, 0);
    for (k, unit) in units.iter().enumerate() {
        decoder.push(&unit.bytes, &mut heard).expect("pushed");
        pushed += unit.bytes.len();
        // before that the stream has not said what it is
        if k % 111 == 50 && pushed >= LOOK_AHEAD {
            flushed += 1;
            decoder.flush(&mut heard).expect("flushed");
            // the extractor holds a unit until it has seen what follows it
            let told = heard.units.last().map_or(0, |&u| u as usize + 1);
            assert!(told + 1 >= k, "{told} of {k} told");
        }
    }
    decoder.finish(&mut heard).expect("finished");
    assert_eq!(heard.units.len(), units.len());
    assert!(flushed > 3, "{flushed} flushes");
}

/// Gives what it holds in reads of `piece` bytes, and then fails.
struct Broken {
    bytes: Vec<u8>,
    at: usize,
    piece: usize,
}

impl Read for Broken {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.piece.min(buf.len()).min(self.bytes.len() - self.at);
        if n == 0 {
            return Err(io::Error::other("the cable is out"));
        }
        buf[..n].copy_from_slice(&self.bytes[self.at..self.at + n]);
        self.at += n;
        Ok(n)
    }
}

/// A read that fails is told after everything read before it, on one thread
/// and on more.
#[test]
fn a_read_that_fails_comes_after_what_was_read() {
    let units = objects(1000);
    let bytes = joined(&units);
    let heard = |threads: usize, piece: usize| {
        let mut heard = Heard::default();
        let from = Broken {
            bytes: bytes.clone(),
            at: 0,
            piece,
        };
        let end = decode_reader(
            Box::new(from),
            stream_options(threads, 3, false),
            &mut heard,
        );
        (heard, format!("{:#}", end.expect_err("the read fails")))
    };
    let one = heard(1, 1 << 20);
    assert!(one.1.contains("the cable is out"), "{}", one.1);
    // the last unit waits for what follows it
    assert!(
        one.0.units.len() + 1 >= units.len(),
        "{}",
        one.0.units.len()
    );
    for threads in MORE {
        for piece in [1 << 20, 3000] {
            assert!(one == heard(threads, piece), "{threads} threads, {piece}");
        }
    }
    // and a decode to an object output says the same of it
    let dir = temp("broken");
    let objects = |threads: usize| {
        let from = Broken {
            bytes: bytes.clone(),
            at: 0,
            piece: 1 << 20,
        };
        let source = Source::once("stream", from).expect("the head");
        came_to_files(&dir, &source, &object_options(threads, false, None))
    };
    let one = objects(1);
    assert!(one.said.contains("the cable is out"), "{}", one.said);
    for threads in MORE {
        one.holds(&objects(threads), &format!("{threads} threads"));
    }
    let _ = std::fs::remove_dir_all(dir);
}

/// What a sink was told, for a reader that waits for it.
#[derive(Debug, Default)]
struct Progress {
    units: AtomicUsize,
    failed: AtomicBool,
}

/// Waits for `done`, a minute at most.
fn wait_for(done: impl Fn() -> bool) -> bool {
    let began = Instant::now();
    while !done() {
        if began.elapsed() > Duration::from_secs(60) {
            return false;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    true
}

/// Gives `bytes`, and after the first `first` of them falls silent until
/// `units` units have been told.
struct Silent {
    bytes: Vec<u8>,
    at: usize,
    first: usize,
    units: usize,
    progress: Arc<Progress>,
}

impl Read for Silent {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.at == self.first
            && !wait_for(|| self.progress.units.load(Ordering::Relaxed) >= self.units)
        {
            return Err(io::Error::other("what was written is never told"));
        }
        let end = if self.at < self.first {
            self.first
        } else {
            self.bytes.len()
        };
        let n = buf.len().min(end - self.at);
        buf[..n].copy_from_slice(&self.bytes[self.at..self.at + n]);
        self.at += n;
        Ok(n)
    }
}

/// Counts the units it is told.
struct Counts(Arc<Progress>);

impl StreamSink for Counts {
    fn event(&mut self, _: &StreamEvent) -> anyhow::Result<()> {
        Ok(())
    }

    fn pcm(&mut self, _: PcmFrame<'_>) -> anyhow::Result<()> {
        self.0.units.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }
}

/// A program that writes a part of a stream and waits to hear it is
/// answered, on threads too, which then hold units for a run whose end has
/// not come.
#[test]
fn a_writer_that_falls_silent_is_told_what_it_wrote() {
    let units = objects(1000);
    for at in [500, 700] {
        let first = joined(&units[..at]).len();
        assert!(first > LOOK_AHEAD);
        for threads in [1, 2, 3, 16] {
            let progress = Arc::new(Progress::default());
            let from = Silent {
                bytes: joined(&units),
                at: 0,
                first,
                // the last unit waits for what follows it
                units: at - 1,
                progress: Arc::clone(&progress),
            };
            let mut sink = Counts(Arc::clone(&progress));
            decode_reader(Box::new(from), stream_options(threads, 3, false), &mut sink)
                .unwrap_or_else(|e| panic!("{threads} threads, {at} units: {e:#}"));
            assert_eq!(progress.units.load(Ordering::Relaxed), units.len());
        }
    }
}

/// Fails at the end of `bytes`, and says so.
struct Fails {
    bytes: io::Cursor<Vec<u8>>,
    progress: Arc<Progress>,
}

impl Read for Fails {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self.bytes.read(buf)? {
            0 => {
                self.progress.failed.store(true, Ordering::Relaxed);
                Err(io::Error::other("the cable is out"))
            }
            n => Ok(n),
        }
    }
}

/// Holds its samples back until it is flushed, and has the decode wait at
/// the first of them until the read has failed, so that the decode finds no
/// empty queue on its way to the error.
struct HoldsBack {
    progress: Arc<Progress>,
    held: usize,
    out: usize,
}

impl StreamSink for HoldsBack {
    fn event(&mut self, _: &StreamEvent) -> anyhow::Result<()> {
        Ok(())
    }

    fn pcm(&mut self, _: PcmFrame<'_>) -> anyhow::Result<()> {
        if self.held + self.out == 0 {
            assert!(wait_for(|| self.progress.failed.load(Ordering::Relaxed)));
            // it is put in the queue right after
            std::thread::sleep(Duration::from_millis(100));
        }
        self.held += 1;
        Ok(())
    }

    fn flush(&mut self) -> anyhow::Result<()> {
        self.out += std::mem::take(&mut self.held);
        Ok(())
    }
}

/// What was read before a read that fails is out when the error is given:
/// the sink is flushed after the last of it.
#[test]
fn a_sink_is_flushed_before_a_read_error_is_given() {
    let units = objects(1000);
    for threads in [1, 2, 3] {
        let progress = Arc::new(Progress::default());
        let from = Fails {
            bytes: io::Cursor::new(joined(&units)),
            progress: Arc::clone(&progress),
        };
        let mut sink = HoldsBack {
            progress,
            held: 0,
            out: 0,
        };
        decode_reader(Box::new(from), stream_options(threads, 3, false), &mut sink)
            .expect_err("the read fails");
        assert_eq!(sink.held, 0, "{threads} threads: samples held back");
        assert!(sink.out + 1 >= units.len(), "{} units out", sink.out);
    }
}

fn temp(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("oadec-threads-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn object_options(threads: usize, adm: bool, render: Option<&str>) -> ObjectOptions {
    ObjectOptions {
        adm,
        render: render.map(|name| {
            RenderTo::speakers(
                layout_named(name).expect("a layout"),
                PcmForm::of(Container::Wav),
            )
        }),
        threads: (threads > 1).then_some(threads),
        ..ObjectOptions::default()
    }
}

/// What an object decode of `source` into a folder of its own under `dir`
/// came to: every file it left there.
fn came_to_files(dir: &Path, source: &Source, options: &ObjectOptions) -> Came {
    let into = dir.join("out");
    let _ = std::fs::remove_dir_all(&into);
    std::fs::create_dir_all(&into).unwrap();
    let mut said = Vec::new();
    let base = if options.render.is_some() {
        into.join("name.wav")
    } else {
        into.join("name")
    };
    let end = oadec_engine::damf::write(source, &base, options, &mut said)
        .and_then(|written| written.findings())
        .map(|found| found.report(&mut said));
    let mut wrote: Vec<(String, Vec<u8>)> = std::fs::read_dir(&into)
        .unwrap()
        .map(|entry| {
            let path = entry.unwrap().path();
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            (name, std::fs::read(path).unwrap())
        })
        .collect();
    wrote.sort();
    let end = end.map_err(|e| format!("{e:#}"));
    Came {
        wrote,
        said: format!("{}{end:?}", String::from_utf8_lossy(&said)),
    }
}

#[test]
fn object_outputs_are_the_same_on_threads() {
    let dir = temp("objects");
    let mut written = 0;
    for (what, bytes) in streams() {
        let asked = [
            ("damf", object_options(1, false, None)),
            (
                "damf split",
                ObjectOptions {
                    split: true,
                    ..object_options(1, false, None)
                },
            ),
            ("adm", object_options(1, true, None)),
            ("render 7.1.4", object_options(1, false, Some("7.1.4"))),
            ("render 2.0", object_options(1, false, Some("2.0"))),
        ];
        for (how, options) in asked {
            for once in [false, true] {
                let source = || {
                    if once {
                        Source::once("stream", io::Cursor::new(bytes.clone())).expect("the head")
                    } else {
                        Source::memory("stream", bytes.clone())
                    }
                };
                let one = came_to_files(&dir, &source(), &options);
                written += one.wrote.iter().map(|w| w.1.len()).sum::<usize>();
                for threads in MORE {
                    let more = came_to_files(
                        &dir,
                        &source(),
                        &ObjectOptions {
                            threads: Some(threads),
                            ..options.clone()
                        },
                    );
                    one.holds(
                        &more,
                        &format!("{what}, {how}, once {once}, {threads} threads"),
                    );
                }
            }
        }
    }
    assert!(written > 0, "nothing was written");
    let _ = std::fs::remove_dir_all(dir);
}

/// An AC-3 family stream has no such threads: every decode is what it is
/// without them, and says so.
#[test]
fn threads_change_nothing_for_an_ac3_family_stream() {
    let bytes = std::fs::read(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../oadec-cli/tests/fixtures/authored-scene.ec3"),
    )
    .unwrap();
    let source = Source::memory("stream", bytes.clone());
    let options = PcmOptions {
        threads: Some(1),
        ..PcmOptions::default()
    };
    let line = format!("{}\n", api::THREADS_NOTHING_TO_DO);
    let (mut alone, mut on, mut said) = (PcmBytes::default(), PcmBytes::default(), Vec::new());
    api::decode_pcm(&source, &PcmOptions::default(), &mut alone, &mut io::sink()).unwrap();
    api::decode_pcm(&source, &options, &mut on, &mut said).unwrap();
    assert!(!on.bytes.is_empty() && on.bytes == alone.bytes);
    assert!(String::from_utf8(said).unwrap().starts_with(&line));

    let mut decoder = StreamDecoder::new(StreamOptions {
        pcm: options,
        ..StreamOptions::new("<stdin>")
    });
    let mut heard = Heard::default();
    decoder.push(&bytes, &mut heard).unwrap();
    decoder.finish(&mut heard).unwrap();
    let says = |(_, event): &(usize, StreamEvent)| matches!(event, StreamEvent::Remark(line) if line == api::THREADS_NOTHING_TO_DO);
    assert_eq!(heard.events.iter().filter(|e| says(e)).count(), 1);

    let dir = temp("nothing");
    let mut said = Vec::new();
    api::decode_objects(
        &source,
        &dir.join("name"),
        &object_options(2, false, None),
        &mut said,
    )
    .unwrap();
    assert!(String::from_utf8(said).unwrap().starts_with(&line));
    let _ = std::fs::remove_dir_all(dir);
}
