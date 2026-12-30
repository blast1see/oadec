//! The object sink on a thread of its own.
//!
//! A DAMF set or an ADM file is written by [`Sink`], and the writing (the
//! samples packed into bytes, the bytes handed to the system) took an eighth
//! of a decode of a TrueHD stream's object presentation, on the thread that
//! decodes. [`Behind`] takes the sink to a thread of its own and hands it
//! what the decode would have written, in the order it would have written it,
//! a batch of units at a time.
//!
//! What the decode says while it runs is held in the same batches, in its
//! place among the writes, and said on the decoding thread once the writer
//! has done every write before it. So a write that fails is followed by
//! nothing the decode said after it, as before: the run ends on the write's
//! error, after the lines said before the write and none said after. Every
//! write call the decode made is said again as one write call, flushes too.
//!
//! The batches go round: a few are made at the start, each comes back from
//! the writer once it is written and is filled again. The decode runs at most
//! that many batches ahead of the writer, which bounds the memory, and the
//! two threads meet once a batch instead of once a unit. No channel is
//! bounded, so neither thread can wait on a send while the other waits on
//! one too. Where the system gives no thread, each batch is written on the
//! thread that decodes, once it is full.

use std::io::{self, Write};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread::{Builder, JoinHandle};

use anyhow::Result;
use oadec_emdf::oamd::{BedChannel, Oamd};
use oadec_spatial::Event;

use crate::damf::Sink;
use crate::render::{PayloadTime, TrueHdEventTime};

/// What [`Behind`] writes to: a [`Sink`], or in the tests one that keeps
/// what it was given.
pub(crate) trait Target: Send + 'static {
    fn write_frames<'a>(
        &mut self,
        rows: impl Iterator<Item = &'a [i32]>,
        elements: usize,
    ) -> io::Result<()>;
    fn push_event(&mut self, event: &Event, truehd: Option<TrueHdEventTime>) -> io::Result<()>;
    /// Takes a payload the timeline has taken, from `at`, its first sample;
    /// see [`Sink::note_payload`].
    fn note_payload(&mut self, _oamd: &Oamd, _at: PayloadTime) {}
    /// Adds the channels of a part without objects behind the elements; see
    /// [`Sink::add_channels`].
    fn add_channels(&mut self, _channels: &[BedChannel]) -> io::Result<()> {
        Ok(())
    }
    /// The objects are those of another programme from sample `from` on; see
    /// [`Sink::begin_anew`].
    fn begin_anew(&mut self, _from: u64) {}
    /// Whether [`Target::note_payload`] does anything: the payloads are
    /// held for the writer only then.
    fn takes_payloads(&self) -> bool {
        false
    }
    /// Closes the files and takes them away: a write failed. Returns a
    /// line for each file that could not be removed.
    fn discard(self) -> Vec<String>
    where
        Self: Sized,
    {
        Vec::new()
    }
    /// Gives the output up, which keeps what it holds as partial: the decode
    /// cannot go on. Returns the lines that say so ([`Sink::given_up`]).
    fn given_up(self) -> Vec<String>
    where
        Self: Sized,
    {
        Vec::new()
    }
}

impl Target for Sink {
    fn write_frames<'a>(
        &mut self,
        rows: impl Iterator<Item = &'a [i32]>,
        elements: usize,
    ) -> io::Result<()> {
        Sink::write_frames(self, rows, elements)
    }

    fn push_event(&mut self, event: &Event, truehd: Option<TrueHdEventTime>) -> io::Result<()> {
        self.push_event_at(event, truehd)
    }

    fn note_payload(&mut self, oamd: &Oamd, at: PayloadTime) {
        Sink::note_payload(self, oamd, at);
    }

    fn add_channels(&mut self, channels: &[BedChannel]) -> io::Result<()> {
        Sink::add_channels(self, channels)
    }

    fn begin_anew(&mut self, from: u64) {
        Sink::begin_anew(self, from);
    }

    fn takes_payloads(&self) -> bool {
        self.is_render()
    }

    fn discard(self) -> Vec<String> {
        Sink::discard(self)
    }

    fn given_up(mut self) -> Vec<String> {
        Sink::given_up(&mut self)
    }
}

/// Batches in circulation: the decode runs at most this many ahead.
const BATCHES: usize = 4;

/// What the decode did, in order.
enum Op {
    /// `rows` frames of `elements` samples, the samples up to `end` in
    /// [`Batch::samples`] from where the frames before them end.
    Frames {
        elements: usize,
        rows: usize,
        end: usize,
    },
    /// The metadata event at this place of [`Batch::events`].
    Event(usize),
    /// A payload the timeline has taken, from `at`, its first sample.
    Payload { oamd: Box<Oamd>, at: PayloadTime },
    /// The rows from here on have these channels behind the elements.
    Channels(Vec<BedChannel>),
    /// The objects are those of another programme from this sample on.
    Anew(u64),
    /// One write call of what the decode said, the text up to `end` in
    /// [`Batch::text`] from where the call before it ends.
    Said { end: usize },
    /// A flush of what the decode said.
    Flushed,
}

/// Units of a decode, as they went by.
#[derive(Default)]
struct Batch {
    ops: Vec<Op>,
    events: Vec<(Event, Option<TrueHdEventTime>)>,
    samples: Vec<i32>,
    text: Vec<u8>,
    units: usize,
}

impl Batch {
    fn clear(&mut self) {
        self.ops.clear();
        self.events.clear();
        self.samples.clear();
        self.text.clear();
        self.units = 0;
    }
}

/// A batch back from the writer, with the op it failed on and why.
struct Done {
    batch: Batch,
    failed: Option<(usize, io::Error)>,
}

/// Where the writes are done.
enum Writer<S> {
    Thread(JoinHandle<S>),
    /// On the calling thread: the system gave no other.
    Here(S),
}

/// A [`Sink`] written on a thread of its own.
pub(crate) struct Behind<S: Target = Sink> {
    batch: Batch,
    spare: Vec<Batch>,
    to_writer: Option<Sender<Batch>>,
    from_writer: Receiver<Done>,
    /// Batches sent and not back yet.
    out: usize,
    writer: Option<Writer<S>>,
    /// Units a batch takes before it is sent.
    units: usize,
    /// The writer has failed and the error was handed out: nothing it sends
    /// back after it is said.
    failed: bool,
    /// The sink takes the payloads (a render, for trims and bed distribution).
    payloads: bool,
    bed_distribution: bool,
}

impl<S: Target> Behind<S> {
    /// Starts the writer, which sends a batch on once it holds `units` units.
    pub(crate) fn start(sink: S, units: usize) -> Self {
        Self::start_on(Builder::new(), sink, units)
    }

    /// [`Self::start`], the thread made by `builder`.
    fn start_on(builder: Builder, sink: S, units: usize) -> Self {
        let payloads = sink.takes_payloads();
        let (to_writer, batches) = channel::<Batch>();
        let (written, from_writer) = channel::<Done>();
        // the sink follows the thread: one that is refused must not take it along
        let (give, given) = channel::<S>();
        let begun = builder.spawn(move || {
            let sink = given.recv().expect("the sink follows the thread");
            write(sink, &batches, &written)
        });
        let writer = match begun {
            Ok(thread) => {
                // a send fails only where the thread is gone, which the join tells
                let _ = give.send(sink);
                Writer::Thread(thread)
            }
            Err(_) => Writer::Here(sink),
        };
        Self {
            batch: Batch::default(),
            spare: (1..BATCHES).map(|_| Batch::default()).collect(),
            to_writer: Some(to_writer),
            from_writer,
            out: 0,
            writer: Some(writer),
            units: units.max(1),
            failed: false,
            payloads,
            bed_distribution: false,
        }
    }

    /// Where what the decode says goes until the writer has done the writes
    /// before it.
    pub(crate) fn remarks(&mut self) -> Said<'_> {
        Said(&mut self.batch)
    }

    /// Writes frames, as [`Sink::write_frames`]; every row holds `elements`
    /// samples.
    pub(crate) fn write_frames<'a>(
        &mut self,
        rows: impl Iterator<Item = &'a [i32]>,
        elements: usize,
    ) {
        let mut n = 0;
        for row in rows {
            debug_assert_eq!(row.len(), elements);
            self.batch.samples.extend_from_slice(row);
            n += 1;
        }
        self.batch.ops.push(Op::Frames {
            elements,
            rows: n,
            end: self.batch.samples.len(),
        });
    }

    /// Says that `frames` pass in an output without audio: the events before
    /// them are before its end.
    pub(crate) fn pass_frames(&mut self, frames: u64) {
        let mut left = frames;
        while left > 0 {
            let more = usize::try_from(left).unwrap_or(usize::MAX);
            left -= more as u64;
            // one op for the frames of all the units nothing else came between
            if let Some(Op::Frames {
                elements: 0, rows, ..
            }) = self.batch.ops.last_mut()
                && let Some(sum) = rows.checked_add(more)
            {
                *rows = sum;
                continue;
            }
            self.batch.ops.push(Op::Frames {
                elements: 0,
                rows: more,
                end: self.batch.samples.len(),
            });
        }
    }

    /// Writes an event on the original PCM clock.
    pub(crate) fn push_event(&mut self, event: &Event) {
        self.push_event_at(event, None);
    }

    /// Carries TrueHD timing context alongside the unchanged timeline event.
    pub(crate) fn push_event_at(&mut self, event: &Event, truehd: Option<TrueHdEventTime>) {
        self.batch.ops.push(Op::Event(self.batch.events.len()));
        self.batch.events.push((event.clone(), truehd));
    }

    /// Hands a payload the timeline has taken to the sink, as
    /// [`Sink::note_payload`], in its place among the events. Nothing is
    /// held for a sink that takes none. A render takes trim elements and
    /// changes of the bed distribution flag, including a return to zero.
    pub(crate) fn note_payload(&mut self, oamd: &Oamd, at: impl Into<PayloadTime>) {
        if !self.payloads {
            return;
        }
        let distribute = oamd.program.bed_chan_distribute;
        if distribute != self.bed_distribution || oamd.trim_element().is_some() {
            self.bed_distribution = distribute;
            self.batch.ops.push(Op::Payload {
                oamd: Box::new(oamd.clone()),
                at: at.into(),
            });
        }
    }

    /// Adds `channels` behind the elements of the rows from here on, as
    /// [`Sink::add_channels`].
    pub(crate) fn add_channels(&mut self, channels: Vec<BedChannel>) {
        self.batch.ops.push(Op::Channels(channels));
    }

    /// The events from here on are those of another programme, which begins at
    /// sample `from`, as [`Sink::begin_anew`].
    pub(crate) fn begin_anew(&mut self, from: u64) {
        // the render has it off again
        self.bed_distribution = false;
        self.batch.ops.push(Op::Anew(from));
    }

    /// Ends a unit: the batch is sent once it holds its units.
    ///
    /// # Errors
    /// What the writer failed with, once it is back; what saying the lines
    /// before it failed with.
    pub(crate) fn end_unit(&mut self, remarks: &mut dyn Write) -> Result<()> {
        self.batch.units += 1;
        if self.batch.units >= self.units {
            self.send(remarks)?;
        }
        Ok(())
    }

    fn send(&mut self, remarks: &mut dyn Write) -> Result<()> {
        if let Some(Writer::Here(sink)) = &mut self.writer {
            let batch = std::mem::take(&mut self.batch);
            // as the thread does it: nothing is written after a failed write
            let failed = if self.failed {
                None
            } else {
                write_batch(sink, &batch)
            };
            let settled = self.settle(Done { batch, failed }, remarks);
            self.batch = self.spare.pop().unwrap_or_default();
            return settled;
        }
        // the batches already written first, so that what was said is said
        // without waiting
        while let Ok(done) = self.from_writer.try_recv() {
            self.out -= 1;
            self.settle(done, remarks)?;
        }
        let fresh = match self.spare.pop() {
            Some(batch) => batch,
            None => {
                let done = self.recv();
                self.settle(done, remarks)?;
                self.spare.pop().expect("a batch came back")
            }
        };
        let full = std::mem::replace(&mut self.batch, fresh);
        let sent = self
            .to_writer
            .as_ref()
            .expect("the writer is there until it is joined")
            .send(full);
        if sent.is_err() {
            // the writer is gone only by a panic, which the join hands on
            self.join_thread();
            unreachable!("a writer that hangs up without a panic has every batch back");
        }
        self.out += 1;
        Ok(())
    }

    fn recv(&mut self) -> Done {
        match self.from_writer.recv() {
            Ok(done) => {
                self.out -= 1;
                done
            }
            Err(_) => {
                self.join_thread();
                unreachable!("a writer that hangs up without a panic has every batch back")
            }
        }
    }

    /// Says what a batch back from the writer holds up to the op the writer
    /// failed on, and hands the batch round again.
    fn settle(&mut self, done: Done, remarks: &mut dyn Write) -> Result<()> {
        let Done { mut batch, failed } = done;
        if !self.failed {
            let upto = failed.as_ref().map_or(batch.ops.len(), |(at, _)| *at);
            let mut start = 0;
            for op in &batch.ops[..upto] {
                match op {
                    Op::Said { end } => {
                        remarks.write_all(&batch.text[start..*end])?;
                        start = *end;
                    }
                    Op::Flushed => remarks.flush()?,
                    Op::Frames { .. }
                    | Op::Event(..)
                    | Op::Payload { .. }
                    | Op::Channels(..)
                    | Op::Anew(..) => {}
                }
            }
        }
        batch.clear();
        self.spare.push(batch);
        if let Some((_, e)) = failed
            && !self.failed
        {
            self.failed = true;
            return Err(e.into());
        }
        Ok(())
    }

    /// Sends what is left, waits for the writer to write it, says what the
    /// decode said, and gives the sink back; [`Joined::Discarded`] where
    /// the writer failed and that was handed out already, the sink
    /// discarded.
    ///
    /// # Errors
    /// What the writer failed with, if that was not handed out already:
    /// a failed write comes before anything the decode failed on after it.
    /// A sink whose writer failed is discarded, its files taken away
    /// ([`Target::discard`], docs/output.md), and what it could not remove
    /// goes with the error ([`crate::output::carrying`]), or with
    /// [`Joined::Discarded`] for the error handed out before; one that is
    /// given up for another error keeps what it holds as partial
    /// ([`Target::given_up`]), and the error says where.
    pub(crate) fn join(mut self, remarks: &mut dyn Write) -> Result<Joined<S>> {
        let mut error = None;
        if !self.failed && (self.batch.units > 0 || !self.batch.ops.is_empty()) {
            self.batch.units = self.units;
            if let Err(e) = self.send(remarks) {
                error = Some(e);
            }
        }
        drop(self.to_writer.take());
        while self.out > 0 {
            let done = self.recv();
            if let Err(e) = self.settle(done, remarks)
                && error.is_none()
            {
                error = Some(e);
            }
        }
        let sink = self.join_thread();
        if self.failed {
            let lines = sink.discard();
            return match error {
                Some(e) => Err(crate::output::carrying(e, lines)),
                None => Ok(Joined::Discarded(lines)),
            };
        }
        match error {
            Some(e) => Err(crate::output::carrying(e, sink.given_up())),
            None => Ok(Joined::Sink(sink)),
        }
    }

    fn join_thread(&mut self) -> S {
        match self.writer.take().expect("the writer is joined once") {
            Writer::Thread(thread) => thread
                .join()
                .unwrap_or_else(|panic| std::panic::resume_unwind(panic)),
            Writer::Here(sink) => sink,
        }
    }
}

impl<S: Target> Drop for Behind<S> {
    fn drop(&mut self) {
        // dropped without a join only while a panic unwinds: let the writer
        // finish what it has and close the files, as a dropped sink does
        drop(self.to_writer.take());
        if let Some(Writer::Thread(thread)) = self.writer.take() {
            let _ = thread.join();
        }
    }
}

/// What [`Behind::join`] gives back.
pub(crate) enum Joined<S> {
    /// The sink, everything handed to it written.
    Sink(S),
    /// The writer failed, and its error was handed out before: the sink
    /// was discarded, and these are the lines of the files it could not
    /// remove, for whatever error the run ends on.
    Discarded(Vec<String>),
}

/// What the decode says, held in its place among the writes.
pub(crate) struct Said<'a>(&'a mut Batch);

impl Write for Said<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.text.extend_from_slice(buf);
        self.0.ops.push(Op::Said {
            end: self.0.text.len(),
        });
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.0.ops.push(Op::Flushed);
        Ok(())
    }
}

/// The writer: does every batch's writes in order until one fails, then
/// sends the batches back unwritten.
fn write<S: Target>(mut sink: S, batches: &Receiver<Batch>, written: &Sender<Done>) -> S {
    let mut stopped = false;
    for batch in batches {
        let failed = if stopped {
            None
        } else {
            write_batch(&mut sink, &batch)
        };
        stopped |= failed.is_some();
        if written.send(Done { batch, failed }).is_err() {
            break;
        }
    }
    sink
}

/// Does a batch's writes in order. Returns the op that failed and why, with
/// nothing after it written.
fn write_batch<S: Target>(sink: &mut S, batch: &Batch) -> Option<(usize, io::Error)> {
    let mut start = 0;
    for (at, op) in batch.ops.iter().enumerate() {
        let result = match op {
            &Op::Frames {
                elements,
                rows,
                end,
            } => {
                let samples = &batch.samples[start..end];
                start = end;
                if elements == 0 {
                    sink.write_frames(std::iter::repeat_n(&samples[..0], rows), 0)
                } else {
                    sink.write_frames(samples.chunks_exact(elements), elements)
                }
            }
            &Op::Event(at) => {
                let (event, truehd) = &batch.events[at];
                sink.push_event(event, *truehd)
            }
            Op::Payload { oamd, at } => {
                sink.note_payload(oamd, *at);
                Ok(())
            }
            Op::Channels(channels) => sink.add_channels(channels),
            &Op::Anew(from) => {
                sink.begin_anew(from);
                Ok(())
            }
            Op::Said { .. } | Op::Flushed => Ok(()),
        };
        if let Err(e) = result {
            return Some((at, e));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use oadec_emdf::oamd::Gain;
    use oadec_spatial::program::{BedState, ElementState};
    use std::sync::{Arc, Mutex};

    /// A target that keeps a line for every call and fails the `fail_at`-th.
    struct Kept {
        log: Arc<Mutex<Vec<String>>>,
        calls: usize,
        fail_at: usize,
        /// The sink was discarded: its files would be taken away.
        discarded: Arc<Mutex<bool>>,
    }

    impl Kept {
        fn call(&mut self, line: String) -> io::Result<()> {
            self.log.lock().unwrap().push(line);
            self.calls += 1;
            if self.calls == self.fail_at {
                Err(io::Error::other(format!("call {} failed", self.calls)))
            } else {
                Ok(())
            }
        }
    }

    impl Target for Kept {
        fn write_frames<'a>(
            &mut self,
            rows: impl Iterator<Item = &'a [i32]>,
            elements: usize,
        ) -> io::Result<()> {
            let rows: Vec<&[i32]> = rows.collect();
            self.call(format!("frames {elements} {rows:?}"))
        }

        fn push_event(
            &mut self,
            event: &Event,
            _truehd: Option<TrueHdEventTime>,
        ) -> io::Result<()> {
            self.call(format!("event {} {}", event.id, event.sample_pos))
        }

        fn discard(self) -> Vec<String> {
            *self.discarded.lock().unwrap() = true;
            vec![HELD.to_string()]
        }

        fn given_up(self) -> Vec<String> {
            vec![KEPT.to_string()]
        }
    }

    /// Keeps every write call and flush as a line of its own.
    #[derive(Default)]
    struct Heard(Vec<String>);

    impl Write for Heard {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0.push(String::from_utf8_lossy(buf).into_owned());
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            self.0.push("<flush>".into());
            Ok(())
        }
    }

    enum Step {
        Say(String),
        Flush,
        Frames(usize, Vec<i32>),
        Event(u32),
        /// The decode fails here.
        Fail,
        EndUnit,
    }

    fn event(id: u32) -> Event {
        Event {
            id,
            sample_pos: u64::from(id) * 7,
            state: ElementState::Bed(BedState {
                active: true,
                importance: 1.0,
                gain: Gain::Db(0),
                ramp: 0,
                trim_bypass: false,
            }),
            previous: None,
        }
    }

    /// What a discarded [`Kept`] could not remove.
    const HELD: &str = "warning: held could not be taken back";
    /// Where the output of one given up is.
    const KEPT: &str = "warning: kept as partial";

    /// What a run ends on: the error, written as the command line writes
    /// it, and the lines that go before it.
    type Ended = (String, Vec<String>);

    fn ended(result: &Result<()>) -> Ended {
        match result {
            Ok(()) => ("Ok(())".to_string(), Vec::new()),
            Err(e) => (format!("{e:#}"), crate::output::not_taken_back(e)),
        }
    }

    /// What the decode loop did before: every call in place, the first error
    /// ends it, and a sink whose write failed is discarded, which says the
    /// file it cannot remove before the error.
    fn at_once(steps: &[Step], fail_at: usize) -> (Vec<String>, Vec<String>, Ended) {
        let log = Arc::new(Mutex::new(Vec::new()));
        let mut sink = Kept {
            log: Arc::clone(&log),
            calls: 0,
            fail_at,
            discarded: Arc::default(),
        };
        let mut heard = Heard::default();
        let result = (|| -> Result<()> {
            for step in steps {
                match step {
                    Step::Say(text) => write!(heard, "{text}")?,
                    Step::Flush => heard.flush()?,
                    Step::Frames(elements, samples) => {
                        if *elements == 0 {
                            sink.write_frames(std::iter::repeat_n(&samples[..0], 3), 0)?;
                        } else {
                            sink.write_frames(samples.chunks_exact(*elements), *elements)?;
                        }
                    }
                    Step::Event(id) => sink.push_event(&event(*id), None)?,
                    Step::Fail => anyhow::bail!("the decode failed"),
                    Step::EndUnit => {}
                }
            }
            Ok(())
        })();
        let log = log.lock().unwrap().clone();
        let mut end = ended(&result);
        if end.0.contains("call") {
            end.1.push(HELD.to_string());
        }
        (heard.0, log, end)
    }

    /// The same through [`Behind`], as the object outputs drive it, its
    /// thread made by `builder`.
    fn behind(
        builder: Builder,
        steps: &[Step],
        fail_at: usize,
        units: usize,
    ) -> (Vec<String>, Vec<String>, Ended) {
        let log = Arc::new(Mutex::new(Vec::new()));
        let sink = Kept {
            log: Arc::clone(&log),
            calls: 0,
            fail_at,
            discarded: Arc::default(),
        };
        let discarded = Arc::clone(&sink.discarded);
        let mut heard = Heard::default();
        let mut w = Behind::start_on(builder, sink, units);
        let pass = (|| -> Result<()> {
            for step in steps {
                match step {
                    Step::Say(text) => write!(w.remarks(), "{text}")?,
                    Step::Flush => w.remarks().flush()?,
                    Step::Frames(elements, samples) => {
                        if *elements == 0 {
                            w.write_frames(std::iter::repeat_n(&samples[..0], 3), 0);
                        } else {
                            w.write_frames(samples.chunks_exact(*elements), *elements);
                        }
                    }
                    Step::Event(id) => w.push_event(&event(*id)),
                    Step::Fail => anyhow::bail!("the decode failed"),
                    Step::EndUnit => w.end_unit(&mut heard)?,
                }
            }
            Ok(())
        })();
        let result = match w.join(&mut heard) {
            Err(e) => Err(e),
            Ok(Joined::Discarded(lines)) => pass.map_err(|e| crate::output::carrying(e, lines)),
            Ok(Joined::Sink(_)) => pass,
        };
        let log = log.lock().unwrap().clone();
        let result = ended(&result);
        // a sink whose write failed is discarded, its files taken away, and
        // no other is
        assert_eq!(
            *discarded.lock().unwrap(),
            result.0.contains("call"),
            "{result:?}"
        );
        (heard.0, log, result)
    }

    /// What makes a thread the system refuses, for its stack.
    fn no_thread() -> Builder {
        Builder::new().stack_size(isize::MAX as usize)
    }

    #[test]
    fn r19_a_thread_the_system_refuses_leaves_the_writes_to_this_one() {
        let kept = || Kept {
            log: Arc::default(),
            calls: 0,
            fail_at: usize::MAX,
            discarded: Arc::default(),
        };
        let w = Behind::start_on(no_thread(), kept(), 1);
        assert!(matches!(w.writer, Some(Writer::Here(_))));
        let w = Behind::start(kept(), 1);
        assert!(matches!(w.writer, Some(Writer::Thread(_))));
    }

    /// The frames that pass between two events are one write, however many
    /// units they are of, and no event is before frames it came behind.
    #[test]
    fn r20_p8_frames_that_pass_are_put_together() {
        let sink = Kept {
            log: Arc::default(),
            calls: 0,
            fail_at: usize::MAX,
            discarded: Arc::default(),
        };
        let log = Arc::clone(&sink.log);
        let mut w = Behind::start(sink, 64);
        for _ in 0..3 {
            w.pass_frames(1);
        }
        w.push_event(&event(1));
        w.pass_frames(1);
        w.pass_frames(1);
        assert_eq!(w.batch.ops.len(), 3);
        // as many as there can be do not wrap round
        w.pass_frames(usize::MAX as u64);
        let Some(Op::Frames { rows, .. }) = w.batch.ops.pop() else {
            panic!("frames that pass");
        };
        assert_eq!((rows, w.batch.ops.len()), (usize::MAX, 3));
        // samples are not frames that pass
        w.write_frames([&[5][..]].into_iter(), 1);
        w.pass_frames(1);
        w.join(&mut Heard::default()).unwrap();
        let log = log.lock().unwrap();
        assert_eq!(
            *log,
            [
                "frames 0 [[], [], []]",
                "event 1 7",
                "frames 0 [[], []]",
                "frames 1 [[5]]",
                "frames 0 [[]]",
            ]
        );
    }

    /// After a write that failed the sink is written to no more, on a thread
    /// or on this one, though the decode goes on; the error is handed out once.
    #[test]
    fn r19_nothing_is_written_after_a_write_that_failed() {
        for (builder, here) in [(Builder::new(), false), (no_thread(), true)] {
            let sink = Kept {
                log: Arc::default(),
                calls: 0,
                fail_at: 2,
                discarded: Arc::default(),
            };
            let log = Arc::clone(&sink.log);
            let mut w = Behind::start_on(builder, sink, 1);
            assert_eq!(matches!(w.writer, Some(Writer::Here(_))), here);
            let mut heard = Heard::default();
            let mut errors = Vec::new();
            for unit in 0..20 {
                w.write_frames([&[unit][..]].into_iter(), 1);
                write!(w.remarks(), "unit {unit}").unwrap();
                errors.extend(w.end_unit(&mut heard).err().map(|e| e.to_string()));
                if here {
                    // the batch came back and was taken up again
                    assert_eq!(w.spare.len(), BATCHES - 1, "unit {unit}");
                }
            }
            match w.join(&mut heard) {
                Ok(Joined::Discarded(lines)) => assert_eq!(lines, [HELD]),
                Ok(Joined::Sink(_)) => panic!("a sink that failed was kept"),
                Err(e) => errors.push(e.to_string()),
            }
            assert_eq!(errors, ["call 2 failed"], "here {here}");
            assert_eq!(heard.0.concat(), "unit 0", "here {here}");
            assert_eq!(*log.lock().unwrap(), ["frames 1 [[0]]", "frames 1 [[1]]"]);
        }
    }

    /// Where what the decode says cannot be said, no write has failed: the
    /// run ends on that error, on a thread or on this one, and the sink is
    /// not discarded. What became of it goes with the error of the join, or
    /// the sink is handed back.
    #[test]
    fn r19_a_line_that_cannot_be_said_discards_no_sink() {
        struct Deaf;
        impl Write for Deaf {
            fn write(&mut self, _: &[u8]) -> io::Result<usize> {
                Err(io::Error::other("nobody hears"))
            }

            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        // a unit left for the join to send, which then finds nobody hears
        for builder in [Builder::new(), no_thread()] {
            let sink = Kept {
                log: Arc::default(),
                calls: 0,
                fail_at: usize::MAX,
                discarded: Arc::default(),
            };
            let discarded = Arc::clone(&sink.discarded);
            let mut w = Behind::start_on(builder, sink, 2);
            write!(w.remarks(), "a line").unwrap();
            w.end_unit(&mut Deaf).unwrap();
            let e = w.join(&mut Deaf).err().expect("nobody hears");
            assert_eq!(ended(&Err(e)), ("nobody hears".into(), vec![KEPT.into()]));
            assert!(!*discarded.lock().unwrap());
        }
        for (builder, here) in [(Builder::new(), false), (no_thread(), true)] {
            let sink = Kept {
                log: Arc::default(),
                calls: 0,
                fail_at: usize::MAX,
                discarded: Arc::default(),
            };
            let (log, discarded) = (Arc::clone(&sink.log), Arc::clone(&sink.discarded));
            let mut w = Behind::start_on(builder, sink, 1);
            write!(w.remarks(), "a line").unwrap();
            let mut pass = Ok(());
            for unit in 0..20 {
                w.write_frames([&[unit][..]].into_iter(), 1);
                pass = w.end_unit(&mut Deaf);
                if pass.is_err() {
                    break;
                }
            }
            // as the callers do it: the error of the join, or that of the pass
            let ended = w.join(&mut Deaf).and_then(|joined| {
                assert!(matches!(joined, Joined::Sink(_)), "here {here}");
                pass
            });
            assert_eq!(
                ended.unwrap_err().to_string(),
                "nobody hears",
                "here {here}"
            );
            assert!(!*discarded.lock().unwrap(), "here {here}");
            // every write up to the one the decode had come to, in order
            let log = log.lock().unwrap();
            assert!(!log.is_empty());
            for (unit, line) in log.iter().enumerate() {
                assert_eq!(*line, format!("frames 1 [[{unit}]]"), "here {here}");
            }
        }
    }

    /// Whatever fails where, the writer behind the decode says the same
    /// lines with the same write calls, makes the same calls of the sink,
    /// and ends on the same error as the decode that wrote in place: a write
    /// that failed before a decode error comes first, and nothing said after
    /// a failed write is said. The error carries what the discarded sink
    /// could not remove, whether the writer's failure was handed out at the
    /// join or before it (round 12, P5). So it is where the system gives no
    /// thread and the writes are done on this one.
    #[test]
    fn the_writer_behind_does_and_says_what_the_decode_did() {
        let mut seed = 0xD1B5_4A32_D192_ED03u64;
        let mut next = move |n: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % n
        };
        let mut failures = [0usize; 3];
        for trial in 0..3000 {
            let mut steps = Vec::new();
            let units = 1 + next(120) as usize;
            for unit in 0..units {
                for _ in 0..next(6) {
                    steps.push(match next(9) {
                        0..=2 => Step::Say(format!("unit {unit} line {}\n", next(1000))),
                        3 => Step::Flush,
                        4 | 5 => {
                            let elements = next(4) as usize;
                            let rows = 1 + next(3) as usize;
                            let n = elements * rows;
                            Step::Frames(elements, (0..n).map(|_| next(100) as i32).collect())
                        }
                        6 | 7 => Step::Event(next(50) as u32),
                        _ if next(40) == 0 => Step::Fail,
                        _ => Step::Say(String::new()),
                    });
                }
                steps.push(Step::EndUnit);
            }
            let calls = steps
                .iter()
                .filter(|s| matches!(s, Step::Frames(..) | Step::Event(_)))
                .count();
            let fail_at = if trial % 3 == 0 {
                usize::MAX
            } else {
                1 + next(calls as u64 + 2) as usize
            };
            let batch = 1 + next(5) as usize;
            let want = at_once(&steps, fail_at);
            let got = behind(Builder::new(), &steps, fail_at, batch);
            assert_eq!(got, want, "trial {trial}");
            let got = behind(no_thread(), &steps, fail_at, batch);
            assert_eq!(got, want, "trial {trial}, no thread");
            failures[match want.2.0.as_str() {
                "Ok(())" => 0,
                e if e.contains("call") => 1,
                _ => 2,
            }] += 1;
        }
        assert!(failures.iter().all(|&n| n > 300), "{failures:?}");
    }
}
