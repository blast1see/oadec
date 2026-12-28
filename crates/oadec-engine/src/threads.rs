//! The threads of a TrueHD decode that was asked for more than one.
//!
//! The decode itself stays on the thread that calls: it takes every access
//! unit in order, and what it says, counts and writes is what it says,
//! counts and writes alone. What the other threads do is read runs of units
//! ahead of it ([`oadec_truehd::Section`]), each from a major sync that
//! restarts every substream. `Sections` stands between the framing and the
//! decode: units go in as they are framed and come out in the same order,
//! each with its samples already made where a thread got to it.
//!
//! - **A thread sleeps** while there is nothing to read, and the decode
//!   sleeps while the run it has come to is being read. Where no thread has
//!   begun that run yet the decode does not wait for one: it takes the run
//!   back and reads it itself, as it reads everything alone. So the calling
//!   thread is one of the threads asked for, and a machine with fewer
//!   processors than threads loses little.
//! - **What is held is bounded** by its number and by its size: a run has
//!   `MOST_UNITS` units at most, one run more than there are threads is on
//!   its way, no more than another `MOST_UNITS` units wait behind them, and
//!   what is on its way is charged up to `MOST_HELD` bytes and one run,
//!   whatever the rate and the number of threads. Past any of these the
//!   decode takes the next run, read or not. A section handed over still
//!   counts until the decode takes it or passes over it. A stream whose next
//!   major sync does not come, or that has none after its first, is decoded
//!   alone until one comes.
//! - **What goes wrong goes wrong in the decode.** A run with a fault has no
//!   section and the decode reads it. A run whose thread panics has none
//!   either, and the decode, reading it, panics where it would have alone.
//!   The panic of the thread is told as well, by the panic hook of the
//!   process, unless the program has asked otherwise ([`quiet_threads`]).
//! - **No thread outlives** the `Sections` that began it, however that
//!   ends: dropping it joins them.

use std::borrow::Cow;
use std::cell::Cell;
use std::collections::VecDeque;
use std::io::Write;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(not(test))]
use std::sync::mpsc::Receiver;
use std::sync::mpsc::{SyncSender, sync_channel};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, Once, PoisonError};
use std::thread::JoinHandle;

use anyhow::Result;
use oadec_truehd::{Decoder, MajorSync, Section, Unit};

use crate::vouch::Lookout;

#[cfg(test)]
use tests::RunReceiver as Receiver;

/// The most threads a decode can be asked for.
pub const MOST_THREADS: usize = 16;

/// Samples of a channel a run has at least, 128 units at 48 kHz and 32 at
/// 192 kHz: a run ends at the first major sync after them. Encoders write a
/// major sync every 8 to 128 units, and a run of a few units costs more to
/// hand over than it saves.
const LEAST_SAMPLES: usize = 128 * 40;

/// Access units a run has at most. A major sync is 128 units at most from
/// the one before it (Dolby, section 2.5), so one comes before this in every
/// stream that keeps to the format: in 127 units and 128 more.
const MOST_UNITS: usize = 256;

/// Bytes charged for the access units and the sections read from them before
/// the decode takes the next run whatever the number of threads. The charge
/// for a section estimates the space needed for its rows and reads.
/// Three threads come to a tenth of it with a stream of 16 channels; only
/// many threads with the highest rates come near it.
const MOST_HELD: usize = 32 << 20;

/// Sections done with that are kept for their memory: a thread takes one for
/// each run it is handed, and the decode gives one back for each it takes.
const MOST_SPENT: usize = 2;

/// The presentation that is read too fast for a thread to gain anything: the
/// two channels of substream 0, which the checks of the stream beside the
/// decode take longer than.
const READ_ALONE: usize = 0;

type Units = Arc<[Unit]>;
type Made = Option<Box<Section>>;
type Read = fn(Units, usize, Made) -> Made;

/// An access unit on its way to the decode: one of its own, or one of a run
/// a thread may still hold.
#[derive(Debug)]
pub(crate) enum Handed {
    Alone(Unit),
    Of(Units, usize),
}

impl std::ops::Deref for Handed {
    type Target = Unit;

    fn deref(&self) -> &Unit {
        match self {
            Self::Alone(unit) => unit,
            Self::Of(units, k) => &units[*k],
        }
    }
}

/// The sections that are read and not yet taken, and the ones done with.
#[derive(Debug, Default)]
struct Stock {
    sections: VecDeque<(Box<Section>, usize)>,
    /// Bytes charged for sections the decode has yet to take.
    held: usize,
    spent: Vec<Box<Section>>,
    /// The last unit the decode came to was not decoded: the output has not
    /// begun, or the presentation is gone. Nothing is read ahead then.
    idle: bool,
}

impl Stock {
    fn hold(&mut self, section: Box<Section>, size: usize) {
        self.sections.push_back((section, size));
        self.held += size;
    }

    /// Keeps the memory of a section for the next, where none is short of it.
    fn put_away(&mut self, section: Made) {
        if self.spent.len() < MOST_SPENT {
            self.spent.extend(section);
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    // nothing is left half done under a lock here
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The decode's side of [`Sections`]: it takes the sections as it comes to
/// their units.
#[derive(Debug)]
pub(crate) struct Ahead {
    stock: Arc<Mutex<Stock>>,
    idle: bool,
}

impl Ahead {
    /// Gives `decoder`, about to decode `unit`, the section that begins
    /// there, if one does.
    pub(crate) fn give(&self, decoder: &mut Decoder, unit: &Unit) {
        if !decoder.wants_section() {
            return;
        }
        let mut stock = lock(&self.stock);
        stock.put_away(decoder.spent());
        while let Some((section, size)) = stock
            .sections
            .pop_front_if(|(section, _)| section.offset() <= unit.offset)
        {
            stock.held -= size;
            if section.offset() == unit.offset {
                decoder.give(section);
                #[cfg(test)]
                tests::GIVEN.set(tests::GIVEN.get() + 1);
                break;
            }
            // of units the decode passed over
            stock.put_away(Some(section));
        }
    }

    /// Says whether the decode passes over the units it comes to.
    pub(crate) fn idle(&mut self, idle: bool) {
        if self.idle != idle {
            self.idle = idle;
            lock(&self.stock).idle = idle;
        }
    }
}

/// A run handed to the threads.
struct Job {
    run: u64,
    units: Units,
    spent: Made,
    made: SyncSender<Made>,
}

#[derive(Default)]
struct Jobs {
    waiting: VecDeque<Job>,
    over: bool,
}

struct Shared {
    jobs: Mutex<Jobs>,
    some: Condvar,
    quieted: AtomicBool,
}

/// What comes out next, in order.
enum Piece {
    Unit(Unit),
    Run {
        run: u64,
        units: Units,
        made: Receiver<Made>,
        /// What it takes, in bytes ([`Sections::size`]).
        size: usize,
    },
}

/// The units of a stream on their way to the decode of one presentation,
/// read ahead by threads of their own.
pub(crate) struct Sections {
    presentation: usize,
    helpers: usize,
    read: Read,
    stock: Arc<Mutex<Stock>>,
    shared: Arc<Shared>,
    threads: Vec<JoinHandle<()>>,
    /// The run being gathered, from its major sync on, and the samples its
    /// units have.
    gathered: Vec<Unit>,
    samples_per_au: usize,
    pieces: VecDeque<Piece>,
    /// What the runs among the pieces take, in bytes.
    held: usize,
    /// The runs among the pieces, and how many there have been.
    away: usize,
    runs: u64,
    /// The run being handed over, and its next unit.
    handing: Option<(Units, usize)>,
}

impl std::fmt::Debug for Sections {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Sections")
            .field("presentation", &self.presentation)
            .field("helpers", &self.helpers)
            .finish_non_exhaustive()
    }
}

impl Sections {
    /// The way of the units to the decode of `presentation` on `threads`
    /// threads, the calling one among them; `None` where that decode is the
    /// calling thread's alone. No thread is begun before there is a run for
    /// it.
    pub(crate) fn new(threads: usize, presentation: usize) -> Option<Self> {
        Self::reading_with(threads, presentation, Section::decode)
    }

    fn reading_with(threads: usize, presentation: usize, read: Read) -> Option<Self> {
        if threads < 2 || presentation == READ_ALONE {
            return None;
        }
        Some(Self {
            presentation,
            helpers: threads.min(MOST_THREADS) - 1,
            read,
            stock: Arc::default(),
            shared: Arc::new(Shared {
                jobs: Mutex::default(),
                some: Condvar::new(),
                quieted: AtomicBool::new(false),
            }),
            threads: Vec::new(),
            gathered: Vec::new(),
            samples_per_au: 40,
            pieces: VecDeque::new(),
            held: 0,
            away: 0,
            runs: 0,
            handing: None,
        })
    }

    /// What the decode takes its sections from.
    pub(crate) fn ahead(&self) -> Ahead {
        Ahead {
            stock: Arc::clone(&self.stock),
            idle: lock(&self.stock).idle,
        }
    }

    /// Whether the decode will take a section made now: it decodes, and has
    /// taken those made before.
    fn wanted(&self) -> bool {
        let stock = lock(&self.stock);
        if stock.held > MOST_HELD {
            return false;
        }
        !stock.idle && stock.sections.len() < 2
    }

    /// The next unit of the stream.
    pub(crate) fn push(&mut self, unit: Unit) {
        if unit.has_major_sync && self.gathered.len() * self.samples_per_au >= LEAST_SAMPLES {
            self.send();
        }
        if self.gathered.is_empty() {
            if !(unit.has_major_sync && self.wanted()) {
                self.pieces.push_back(Piece::Unit(unit));
                return;
            }
            // one that says no rate makes no section, whatever its run has
            if let Some(samples) = unit
                .bytes
                .get(4..)
                .and_then(|sync| MajorSync::parse(sync).ok()?.samples_per_au())
            {
                self.samples_per_au = usize::from(samples);
            }
        }
        self.gathered.push(unit);
        if self.gathered.len() > MOST_UNITS {
            self.let_go();
        }
    }

    /// Units gathered are the decode's to read, and so are the ones after
    /// them up to a major sync.
    fn let_go(&mut self) {
        self.pieces.extend(self.gathered.drain(..).map(Piece::Unit));
    }

    /// The run gathered goes to the threads.
    fn send(&mut self) {
        self.begin_threads();
        let units: Units = std::mem::take(&mut self.gathered).into();
        let size = self.size(&units);
        let (made, from) = sync_channel(1);
        #[cfg(test)]
        let from = Receiver(from);
        let job = Job {
            run: self.runs,
            units: Arc::clone(&units),
            spent: lock(&self.stock).spent.pop(),
            made,
        };
        lock(&self.shared.jobs).waiting.push_back(job);
        self.shared.some.notify_one();
        self.pieces.push_back(Piece::Run {
            run: self.runs,
            units,
            made: from,
            size,
        });
        self.runs += 1;
        self.away += 1;
        self.held += size;
    }

    /// What a run of `units` takes while it is on its way, in bytes: the
    /// units, and the section that is made of them.
    fn size(&self, units: &[Unit]) -> usize {
        let each = size_of::<Unit>() + Section::bytes_a_unit(self.samples_per_au);
        units.iter().map(|unit| unit.bytes.capacity() + each).sum()
    }

    /// Whether as much is on its way as is to be: as many runs as there are
    /// threads and one to go on with, the size they may have, or, where no
    /// run follows the ones there are, as many units as one has.
    fn is_full(&self) -> bool {
        self.away > self.helpers + 1
            || self.held > MOST_HELD
            || self.pieces.len() - self.away > MOST_UNITS
            || lock(&self.stock).held > MOST_HELD.saturating_sub(self.held)
    }

    /// Begins the threads, the first time. One the system does not give is
    /// done without: the decode takes back what no thread begins.
    fn begin_threads(&mut self) {
        if self.runs > 0 {
            return;
        }
        for _ in 0..self.helpers {
            let shared = Arc::clone(&self.shared);
            let (presentation, read) = (self.presentation, self.read);
            let begun = std::thread::Builder::new()
                .name("oadec-truehd".to_string())
                .spawn(move || serve(&shared, presentation, read));
            match begun {
                Ok(thread) => self.threads.push(thread),
                Err(_) => break,
            }
        }
    }

    /// The next unit for the decode, or `None` where more of the stream is
    /// to be read before one is handed over.
    pub(crate) fn next(&mut self) -> Option<Handed> {
        self.hand(false)
    }

    /// The next unit for the decode, of those pushed: `None` once every one
    /// was handed over. Said at the end of the stream, and where the decode
    /// is to have come to everything read so far before it waits for more.
    pub(crate) fn next_of_all(&mut self) -> Option<Handed> {
        self.let_go();
        self.hand(true)
    }

    fn hand(&mut self, all: bool) -> Option<Handed> {
        loop {
            if let Some((units, k)) = &mut self.handing {
                if *k < units.len() {
                    *k += 1;
                    return Some(Handed::Of(Arc::clone(units), *k - 1));
                }
                self.handing = None;
            }
            if matches!(self.pieces.front()?, Piece::Run { .. }) && !all && !self.is_full() {
                return None;
            }
            match self.pieces.pop_front()? {
                Piece::Unit(unit) => return Some(Handed::Alone(unit)),
                Piece::Run {
                    run,
                    units,
                    made,
                    size,
                } => {
                    self.away -= 1;
                    self.held -= size;
                    let section = self.take(run, &made);
                    if let Some(section) = section {
                        lock(&self.stock).hold(section, size);
                    }
                    self.handing = Some((units, 0));
                }
            }
        }
    }

    /// The section of run `run`, waiting for the thread that reads it;
    /// `None` where it has none, and where no thread has begun it.
    fn take(&self, run: u64, made: &Receiver<Made>) -> Made {
        // runs are begun in order, and every one before this was taken
        let unbegun = lock(&self.shared.jobs)
            .waiting
            .pop_front_if(|job| job.run == run);
        match unbegun {
            Some(job) => {
                lock(&self.stock).put_away(job.spent);
                None
            }
            None => made.recv().unwrap_or(None),
        }
    }
}

/// Has `walk` walk a stream for a decode on the threads of `sections`, or on
/// the calling one alone where that is `None`: what `walk` is given takes
/// every unit it comes to, and `on_unit` is told the same units in the same
/// order, some of them later, those `lookout` holds back among them. The
/// units before an error of the walk are told before the error is given, as
/// they are without threads.
pub(crate) fn walk<T>(
    mut lookout: Lookout,
    mut sections: Option<Sections>,
    mut on_unit: impl FnMut(&Unit) -> Result<()>,
    walk: impl FnOnce(&mut dyn FnMut(Cow<'_, Unit>) -> Result<()>) -> Result<T>,
) -> Result<T> {
    let refused = Cell::new(false);
    let mut hand = |unit: Cow<'_, Unit>| {
        let Some(sections) = &mut sections else {
            return on_unit(&unit).inspect_err(|_| refused.set(true));
        };
        sections.push(unit.into_owned());
        while let Some(unit) = sections.next() {
            on_unit(&unit).inspect_err(|_| refused.set(true))?;
        }
        Ok(())
    };
    let walked = walk(&mut |unit| {
        let mut next = lookout.take(unit);
        while let Some(unit) = next {
            hand(unit)?;
            next = lookout.next().map(Cow::Owned);
        }
        Ok(())
    });
    lookout.end();
    while !refused.get()
        && let Some(unit) = lookout.next()
    {
        hand(Cow::Owned(unit))?;
    }
    while !refused.get()
        && let Some(unit) = sections.as_mut().and_then(Sections::next_of_all)
    {
        on_unit(&unit)?;
    }
    walked
}

impl Drop for Sections {
    fn drop(&mut self) {
        {
            let mut jobs = lock(&self.shared.jobs);
            jobs.over = true;
            jobs.waiting.clear();
        }
        self.shared.some.notify_all();
        for thread in self.threads.drain(..) {
            // a thread catches the panics of what it reads
            let _ = thread.join();
        }
        if self.shared.quieted.load(Ordering::Relaxed) && !std::thread::panicking() {
            let _ = writeln!(std::io::stderr().lock(), "a thread panicked during decode");
        }
    }
}

/// What a thread does: it reads runs, and sleeps between them.
fn serve(shared: &Shared, presentation: usize, read: Read) {
    QUIET.set(true);
    loop {
        let job = {
            let mut jobs = lock(&shared.jobs);
            loop {
                if jobs.over {
                    return;
                }
                if let Some(job) = jobs.waiting.pop_front() {
                    break job;
                }
                jobs = shared
                    .some
                    .wait(jobs)
                    .unwrap_or_else(PoisonError::into_inner);
            }
        };
        let Job {
            units, spent, made, ..
        } = job;
        // nothing of what a panic leaves half done is used again
        let section = catch_unwind(AssertUnwindSafe(|| read(units, presentation, spent)));
        if QUIETED.replace(false) && section.is_err() {
            shared.quieted.store(true, Ordering::Relaxed);
        }
        let _ = made.send(section.unwrap_or(None));
    }
}

thread_local! {
    /// A panic of this thread is told by the decode, which meets it again.
    static QUIET: Cell<bool> = const { Cell::new(false) };
    /// Whether the hook passed over a panic of this thread.
    static QUIETED: Cell<bool> = const { Cell::new(false) };
}

/// Has a panic of a decode on threads told once, where it is told twice: by
/// the decode, and not by the thread that read ahead of it and met it first.
///
/// For a program to call as it begins, where its decodes may have
/// threads; `oadec` does for `--threads`. It changes the panic hook of the
/// process once ([`std::panic::set_hook`]) to one that passes over those threads
/// and tells every other panic as the hook in force before it does, so it is
/// for the program to say and no decode does it: a hook set at the same time
/// by another thread may be lost, and one set later tells both panics again.
/// A decode that ends without panicking reports any silenced panic once.
/// In a program built to abort on a panic nothing is passed over, as no
/// decode is left to tell it.
///
/// # Panics
/// When installing the hook from a thread that is panicking.
pub fn quiet_threads() {
    static INSTALL: Once = Once::new();
    INSTALL.call_once_force(|_| install_quiet_hook());
}

/// Exercises the worker hook for command-line integration tests.
///
/// # Panics
/// If the test worker cannot start or fails to handle its run.
#[cfg(feature = "fails-to-write")]
#[doc(hidden)]
pub fn worker_panic_was_quieted() -> bool {
    let mut sections = Sections::reading_with(2, 3, |_, _, _| panic!("test worker panic"))
        .expect("a threaded decode");
    sections.send();
    let Some(Piece::Run { made, .. }) = sections.pieces.pop_front() else {
        panic!("the worker's run was queued");
    };
    made.recv_timeout(std::time::Duration::from_secs(5))
        .expect("the worker took its run");
    sections.shared.quieted.swap(false, Ordering::Relaxed)
}

fn install_quiet_hook() {
    let told = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if !QUIET.get() || cfg!(panic = "abort") {
            told(info);
        } else {
            QUIETED.set(true);
        }
    }));
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc::RecvError;
    use std::time::{Duration, Instant};

    use oadec_truehd::{AccessUnit, Extractor};

    use super::*;

    thread_local! {
        /// The sections given to the decoders of this thread.
        pub(super) static GIVEN: Cell<usize> = const { Cell::new(0) };
        /// Opens the reader's gate only when the decode asks to wait for it.
        static BEFORE_RECV: Cell<Option<SyncSender<()>>> = const { Cell::new(None) };
    }

    pub(super) struct RunReceiver<T>(pub(super) std::sync::mpsc::Receiver<T>);

    impl<T> RunReceiver<T> {
        pub(super) fn recv(&self) -> std::result::Result<T, RecvError> {
            if let Some(open) = BEFORE_RECV.take() {
                open.send(()).unwrap();
            }
            self.0.recv()
        }
    }

    impl<T> std::ops::Deref for RunReceiver<T> {
        type Target = std::sync::mpsc::Receiver<T>;

        fn deref(&self) -> &Self::Target {
            &self.0
        }
    }

    /// The least units of a run of units that say no rate, as those of
    /// [`framed`], and of one at 48 kHz.
    const LEAST_UNITS: usize = LEAST_SAMPLES / 40;

    /// The object stream of the command line's tests.
    fn object_stream() -> Vec<u8> {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../oadec-cli/tests/fixtures/authored-scene.mlp");
        std::fs::read(path).unwrap()
    }

    /// Its units.
    fn objects() -> Vec<Unit> {
        framed_of(&object_stream())
    }

    /// The units of a stream of the command line's tests.
    fn units_of(name: &str) -> Vec<Unit> {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../oadec-cli/tests/fixtures")
            .join(name);
        framed_of(&std::fs::read(path).unwrap())
    }

    fn framed_of(stream: &[u8]) -> Vec<Unit> {
        let mut extractor = Extractor::new();
        extractor.push(stream);
        let mut units = Vec::new();
        while let Some(unit) = extractor.next_unit().unwrap() {
            units.push(unit);
        }
        units.extend(extractor.finish().unwrap().0);
        units
    }

    fn decoder(units: &[Unit]) -> Decoder {
        let (au, _) = AccessUnit::parse(&units[0].bytes, None).unwrap();
        Decoder::new(au.major_sync.as_ref().unwrap(), 3).unwrap()
    }

    /// Waits for what another thread is about to do.
    fn until(what: &str, mut done: impl FnMut() -> bool) {
        let began = Instant::now();
        while !done() {
            assert!(began.elapsed() < Duration::from_secs(60), "never: {what}");
            std::thread::yield_now();
        }
    }

    /// `n` units of one byte, a major sync at each of those `syncs` names.
    fn framed(n: usize, syncs: impl Fn(usize) -> bool) -> Vec<Unit> {
        (0..n)
            .map(|k| Unit {
                offset: k as u64,
                bytes: vec![k as u8],
                has_major_sync: syncs(k),
                resynced: false,
                gap_before: None,
            })
            .collect()
    }

    fn no_section(_: Units, _: usize, _: Made) -> Made {
        None
    }

    /// The calling thread is one of those asked for, so one thread and none
    /// are no threads; and the two channels of presentation 0 gain nothing.
    #[test]
    fn one_thread_and_presentation_0_are_the_calling_thread_alone() {
        for presentation in 0..4 {
            for threads in [0, 1] {
                assert!(Sections::new(threads, presentation).is_none());
            }
            assert_eq!(Sections::new(2, presentation).is_some(), presentation > 0);
        }
        assert_eq!(Sections::new(3, 3).unwrap().helpers, 2);
        assert_eq!(Sections::new(1000, 3).unwrap().helpers, MOST_THREADS - 1);
    }

    /// No thread is begun before there is a run for it.
    #[test]
    fn threads_begin_with_the_first_run() {
        let mut sections = Sections::reading_with(3, 3, no_section).unwrap();
        for unit in framed(LEAST_UNITS, |k| k == 0) {
            sections.push(unit);
        }
        assert_eq!(sections.threads.len(), 0);
        sections.push(framed(1, |_| true).remove(0));
        assert_eq!(sections.threads.len(), 2);
    }

    /// A run ends at the first major sync after its least units, not at every
    /// one: the runs of a few units would cost more than they save, and
    /// nothing but the time would say so.
    #[test]
    fn a_run_has_its_least_units() {
        let mut sections = Sections::reading_with(2, 3, no_section).unwrap();
        for unit in framed(LEAST_UNITS * 4 + 1, |k| k % 8 == 0) {
            sections.push(unit);
        }
        assert_eq!(sections.runs, 4);
        let next = framed(LEAST_UNITS * 2, |k| k == LEAST_UNITS + 5);
        for unit in next {
            sections.push(unit);
        }
        assert_eq!(sections.runs, 5);
        let long = |piece: &Piece| match piece {
            Piece::Run { units, .. } => units.len(),
            Piece::Unit(_) => 0,
        };
        let lengths: Vec<usize> = sections.pieces.iter().map(long).collect();
        let least = LEAST_UNITS;
        assert_eq!(lengths, [least, least, least, least, least + 6]);
    }

    /// The least of a run is of its samples: at 192 kHz a quarter of the
    /// units of 48 kHz have them, and what a run takes is counted at the rate
    /// its first major sync says.
    #[test]
    fn a_run_is_as_long_at_every_rate() {
        for (name, samples) in [
            ("authored-scene.mlp", 40),
            ("truehd-51-88k.thd", 80),
            ("truehd-20-192k.thd", 160),
            ("mlp-51-96k.mlp", 80),
        ] {
            let opens = units_of(name).remove(0);
            let bytes = opens.bytes.len();
            let mut sections = Sections::reading_with(2, 3, no_section).unwrap();
            for mut unit in framed(LEAST_SAMPLES / samples * 2 + 1, |k| k % 8 == 0) {
                if unit.has_major_sync {
                    unit.bytes.clone_from(&opens.bytes);
                }
                sections.push(unit);
            }
            assert_eq!(sections.runs, 2, "{name}");
            let least = LEAST_SAMPLES / samples;
            let each = size_of::<Unit>() + Section::bytes_a_unit(samples);
            let run = least * each + least / 8 * bytes + (least - least / 8);
            assert_eq!(sections.held, run * 2, "{name}");
        }
    }

    /// A run is as long after its rate falls as it is at that rate from the
    /// first: its least is counted at the rate its own first major sync
    /// says, and not at the highest rate before it.
    #[test]
    fn a_run_is_as_long_after_its_rate_falls() {
        let mut sections = Sections::reading_with(2, 3, no_section).unwrap();
        let mut want = Vec::new();
        for (name, samples) in [("truehd-20-192k.thd", 160), ("authored-scene.mlp", 40)] {
            let opens = units_of(name).remove(0);
            let least = LEAST_SAMPLES / samples;
            for mut unit in framed(least * 2, |k| k % 8 == 0) {
                if unit.has_major_sync {
                    unit.bytes.clone_from(&opens.bytes);
                }
                sections.push(unit);
            }
            want.extend([least, least]);
        }
        sections.push(framed(1, |_| true).remove(0));
        let lengths: Vec<usize> = (sections.pieces.iter())
            .filter_map(|piece| match piece {
                Piece::Run { units, .. } => Some(units.len()),
                Piece::Unit(_) => None,
            })
            .collect();
        assert_eq!(lengths, want);
    }

    /// A thread that met a panic reads the runs after it.
    #[test]
    fn a_thread_goes_on_after_a_panic() {
        static BEGUN: AtomicUsize = AtomicUsize::new(0);
        fn bad_at_first(_: Units, _: usize, _: Made) -> Made {
            assert!(BEGUN.fetch_add(1, Ordering::Relaxed) > 0, "the first run");
            None
        }
        let mut sections = Sections::reading_with(2, 3, bad_at_first).unwrap();
        for unit in framed(LEAST_UNITS * 3 + 1, |k| k % LEAST_UNITS == 0) {
            sections.push(unit);
        }
        until("every run begun", || BEGUN.load(Ordering::Relaxed) == 3);
    }

    /// Units come out as they went in, whatever the distances of the major
    /// syncs, and what is held is bounded.
    #[test]
    fn units_come_out_in_order_and_are_not_held_without_limit() {
        type Syncs = fn(usize) -> bool;
        let cases: [(&str, Syncs); 9] = [
            ("every unit", |_| true),
            ("every eighth", |k| k % 8 == 0),
            ("as far as a run", |k| k % LEAST_UNITS == 0),
            ("as far as the longest run", |k| k % MOST_UNITS == 0),
            ("a unit further", |k| k % (MOST_UNITS + 1) == 0),
            ("the first alone", |k| k == 0),
            ("none", |_| false),
            // every run on its way is taken and none comes after
            ("none after three runs", |k| {
                k % LEAST_UNITS == 0 && k <= LEAST_UNITS * 3
            }),
            ("none between two runs", |k| {
                k <= LEAST_UNITS || (k >= 10_000 && k % LEAST_UNITS == 0)
            }),
        ];
        for (what, syncs) in cases {
            for threads in [2, 3, 16] {
                let units = framed(20_000, syncs);
                let mut sections = Sections::reading_with(threads, 3, no_section).unwrap();
                let (mut out, mut held) = (0, 0);
                for (k, unit) in units.iter().enumerate() {
                    sections.push(unit.clone());
                    while let Some(unit) = sections.next() {
                        assert_eq!(unit.offset, out, "{what}");
                        out += 1;
                    }
                    held = held.max(k + 1 - out as usize);
                }
                while let Some(unit) = sections.next_of_all() {
                    assert_eq!(unit.offset, out, "{what}");
                    out += 1;
                }
                assert_eq!(out as usize, units.len(), "{what}");
                assert!(sections.next_of_all().is_none());
                // the runs on their way, and the one that is gathered
                let most = (threads + 1) * MOST_UNITS;
                assert!(held <= most, "{what}, {threads} threads: {held} held");
                if what == "the first alone" {
                    assert!(held <= MOST_UNITS, "{held} held for no major sync");
                    assert_eq!(sections.runs, 0);
                }
                if what == "none after three runs" {
                    let most = LEAST_UNITS * 3 + MOST_UNITS + 1;
                    assert!(held <= most, "{held} held for no major sync");
                    assert_eq!(sections.runs, 3);
                }
                assert_eq!(
                    sections.runs > 0,
                    !matches!(what, "the first alone" | "none" | "a unit further"),
                    "{what}"
                );
            }
        }
    }

    /// What the runs on their way take is bounded, and not only how many
    /// there are: with the most threads and the largest units the decode
    /// takes a run before there is one for each thread.
    #[test]
    fn the_runs_on_their_way_take_no_more_than_they_may() {
        // 4 095 words are the most the length of a unit says
        for (bytes, fewer) in [(2, false), (8190, true)] {
            let mut sections = Sections::reading_with(MOST_THREADS, 3, no_section).unwrap();
            let (mut away, mut held, mut run) = (0, 0, 0);
            for k in 0..MOST_UNITS * 100 {
                sections.push(Unit {
                    offset: k as u64,
                    bytes: vec![0; bytes],
                    has_major_sync: k % MOST_UNITS == 0,
                    resynced: false,
                    gap_before: None,
                });
                while sections.next().is_some() {}
                away = away.max(sections.away);
                held = held.max(sections.held);
                if sections.away == 1 {
                    run = sections.held;
                }
            }
            assert!(run > MOST_UNITS * bytes, "{run} bytes a run");
            assert!(held <= MOST_HELD, "{held} bytes held");
            assert_eq!(away < MOST_THREADS, fewer, "{away} runs of {run} bytes");
            assert!(!fewer || held + run > MOST_HELD, "{held} held, {run} a run");
            while sections.next_of_all().is_some() {}
            assert_eq!((sections.away, sections.held), (0, 0));
        }
    }

    /// The memory of sections done with is kept for the next ones, and no
    /// more of it than those take.
    #[test]
    fn few_sections_done_with_are_kept() {
        let units = objects();
        let section = || Section::decode(units[..1].into(), 3, None);
        let mut stock = Stock::default();
        for _ in 0..MOST_SPENT + 3 {
            stock.put_away(section());
        }
        stock.put_away(None);
        assert_eq!(stock.spent.len(), MOST_SPENT);
    }

    #[test]
    fn a_run_still_counts_while_its_section_waits_for_the_decode() {
        let mut sections = Sections::reading_with(2, 3, no_section).unwrap();
        let mut units = objects();
        let mut decoder = decoder(&units);
        units.truncate(1);
        units[0].bytes.reserve(MOST_HELD / 2);
        let size = sections.size(&units);
        assert_eq!(
            size,
            units[0].bytes.capacity() + size_of::<Unit>() + Section::bytes_a_unit(40)
        );
        let units: Units = units.into();
        let (made, from) = sync_channel(1);
        let section = Section::decode(Arc::clone(&units), 3, None).unwrap();
        made.send(Some(section)).unwrap();
        sections.pieces.push_back(Piece::Run {
            run: 0,
            units: Arc::clone(&units),
            made: Receiver(from),
            size,
        });
        sections.away = 1;
        sections.held = size;
        assert!(sections.next().is_none());
        let unit = sections.next_of_all().unwrap();
        assert_eq!(sections.held, 0);
        assert_eq!(lock(&sections.stock).held, size);
        sections.held = size;
        assert!(sections.is_full(), "both runs count against the limit");
        sections.ahead().give(&mut decoder, &unit);
        assert_eq!(lock(&sections.stock).held, 0);
        assert!(!sections.is_full(), "the decode has taken the section");
    }

    #[test]
    fn a_section_alone_at_the_limit_stops_reading_ahead() {
        let sections = Sections::reading_with(2, 3, no_section).unwrap();
        let units = objects();
        let section = Section::decode(units[..1].into(), 3, None).unwrap();
        lock(&sections.stock).hold(section, MOST_HELD + 1);
        assert!(!sections.wanted());
    }

    /// The decode takes the sections the threads made, unit for unit: one
    /// that read everything itself would give the same samples and lose only
    /// time, and no other test would say so.
    #[test]
    fn the_decode_takes_what_the_threads_read() {
        type Gate = (SyncSender<()>, std::sync::mpsc::Receiver<()>);
        static GATE: Mutex<Option<Gate>> = Mutex::new(None);
        static READ: AtomicUsize = AtomicUsize::new(0);
        fn counted(units: Units, presentation: usize, spent: Made) -> Made {
            let n = units.len();
            let gate = lock(&GATE);
            let (started, closed) = gate.as_ref().unwrap();
            started.send(()).unwrap();
            closed.recv().unwrap();
            let made = Section::decode(units, presentation, spent);
            if made.is_some() {
                READ.fetch_add(n, Ordering::Relaxed);
            }
            made
        }
        let units = objects();
        let mut sections = Sections::reading_with(2, 3, counted).unwrap();
        let (started, begun) = sync_channel(0);
        let (open, closed) = sync_channel(0);
        *lock(&GATE) = Some((started, closed));
        let ahead = sections.ahead();
        let (mut alone, mut given) = (decoder(&units), decoder(&units));
        let mut from_sections = 0;
        let mut take = |unit: &Unit| {
            ahead.give(&mut given, unit);
            from_sections += usize::from(!given.wants_section());
            let want = alone.decode(&unit.bytes).unwrap();
            let got = given.decode(&unit.bytes).unwrap();
            assert_eq!(want.pcm, got.pcm, "at {}", unit.offset);
        };
        for unit in &units {
            let runs = sections.runs;
            sections.push(unit.clone());
            if sections.runs != runs {
                begun.recv().unwrap();
                BEFORE_RECV.set(Some(open.clone()));
                let first = sections.hand(true);
                if let Some(unopened) = BEFORE_RECV.take() {
                    unopened.send(()).unwrap();
                    panic!("the decode took the run without waiting for the reader");
                }
                take(&first.unwrap());
            }
            while let Some(unit) = sections.next() {
                take(&unit);
            }
        }
        while let Some(unit) = sections.next_of_all() {
            take(&unit);
        }
        // every run begun is read to its end and counted by then
        drop(sections);
        *lock(&GATE) = None;
        let read = READ.load(Ordering::Relaxed);
        assert!(
            read > units.len() / 2,
            "{read} of {} read ahead",
            units.len()
        );
        assert_eq!(from_sections, read, "every unit read ahead was taken");
        assert_eq!(
            format!("{:?}{:?}", alone.stats(), alone.timing()),
            format!("{:?}{:?}", given.stats(), given.timing())
        );
    }

    /// Every way to decode one presentation takes sections where threads are
    /// asked for, and none where they are not. What a decode writes and says
    /// is the same either way, so only this says whether one of them forgot
    /// to ask.
    #[test]
    fn every_decode_on_threads_takes_sections() {
        use crate::api::{self, ObjectOptions, PcmBytes, PcmOptions, Source};
        use crate::stream::{PcmFrame, StreamDecoder, StreamEvent, StreamOptions, StreamSink};
        struct Nowhere;
        impl StreamSink for Nowhere {
            fn event(&mut self, _: &StreamEvent) -> Result<()> {
                Ok(())
            }
            fn pcm(&mut self, _: PcmFrame<'_>) -> Result<()> {
                Ok(())
            }
        }
        let bytes = object_stream();
        let dir = std::env::temp_dir().join(format!("oadec-sections-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let pcm = |threads: Option<usize>, start: Option<f64>| PcmOptions {
            presentation: Some(3),
            threads,
            start,
            ..PcmOptions::default()
        };
        let source = |once: bool| {
            if once {
                Source::once("stream", std::io::Cursor::new(bytes.clone())).unwrap()
            } else {
                Source::memory("stream", bytes.clone())
            }
        };
        type Run<'a> = Box<dyn FnMut(Option<usize>) + 'a>;
        let mut decodes: Vec<(&str, Run<'_>)> = vec![
            (
                "samples of a source",
                Box::new(|threads| {
                    let mut sink = PcmBytes::default();
                    let mut none = std::io::sink();
                    api::decode_pcm(&source(false), &pcm(threads, None), &mut sink, &mut none)
                        .unwrap();
                }),
            ),
            (
                "samples from a start",
                Box::new(|threads| {
                    let mut sink = PcmBytes::default();
                    let mut none = std::io::sink();
                    api::decode_pcm(
                        &source(false),
                        &pcm(threads, Some(0.1)),
                        &mut sink,
                        &mut none,
                    )
                    .unwrap();
                }),
            ),
            (
                "a stream as it arrives",
                Box::new(|threads| {
                    let mut decoder = StreamDecoder::new(StreamOptions {
                        pcm: pcm(threads, None),
                        ..StreamOptions::new("stream")
                    });
                    decoder.push(&bytes, &mut Nowhere).unwrap();
                    decoder.finish(&mut Nowhere).unwrap();
                }),
            ),
        ];
        for once in [false, true] {
            let (dir, source) = (&dir, &source);
            decodes.push((
                if once { "objects read once" } else { "objects" },
                Box::new(move |threads| {
                    let options = ObjectOptions {
                        threads,
                        ..ObjectOptions::default()
                    };
                    crate::damf::write(
                        &source(once),
                        &dir.join("name"),
                        &options,
                        &mut std::io::sink(),
                    )
                    .unwrap();
                }),
            ));
        }
        for (what, decode) in &mut decodes {
            let before = GIVEN.get();
            decode(None);
            decode(Some(1));
            assert_eq!(GIVEN.get(), before, "{what}: sections of no threads");
            // a machine with no processor to spare has the decode read all
            // itself, now and then
            until(what, || {
                decode(Some(4));
                GIVEN.get() > before
            });
        }
        drop(decodes);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A writer a little slower than the decode is waited for: one that had
    /// the decode come to everything read so far at each of its pauses would
    /// leave the threads no run, and nothing but the time would say so.
    #[test]
    fn a_writer_a_little_slow_leaves_the_threads_their_runs() {
        use crate::api::PcmOptions;
        use crate::stream::{PcmFrame, StreamEvent, StreamOptions, StreamSink, decode_reader};
        struct Nowhere;
        impl StreamSink for Nowhere {
            fn event(&mut self, _: &StreamEvent) -> Result<()> {
                Ok(())
            }
            fn pcm(&mut self, _: PcmFrame<'_>) -> Result<()> {
                Ok(())
            }
        }
        /// Two units or so at a time.
        struct Slow(std::io::Cursor<Vec<u8>>);
        impl std::io::Read for Slow {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                std::thread::sleep(Duration::from_millis(1));
                let most = buf.len().min(1000);
                self.0.read(&mut buf[..most])
            }
        }
        let mut bytes = object_stream();
        bytes.truncate(400_000);
        // a machine with other work to do may hold the writer up for longer
        until("the sections given", || {
            let before = GIVEN.get();
            let options = StreamOptions {
                pcm: PcmOptions {
                    presentation: Some(3),
                    threads: Some(3),
                    ..PcmOptions::default()
                },
                ..StreamOptions::new("stream")
            };
            let from = Slow(std::io::Cursor::new(bytes.clone()));
            decode_reader(Box::new(from), options, &mut Nowhere).unwrap();
            // of eight runs, one is in the first 64 KiB, which the decode is
            // given at once
            GIVEN.get() - before > 3
        });
    }

    /// A run no thread has begun is taken back and not waited for.
    #[test]
    fn a_run_no_thread_begins_is_read_by_the_decode() {
        static HELD: Mutex<()> = Mutex::new(());
        fn held(_: Units, _: usize, _: Made) -> Made {
            drop(lock(&HELD));
            None
        }
        let units = framed(LEAST_UNITS * 4 + 1, |k| k % LEAST_UNITS == 0);
        let mut sections = Sections::reading_with(2, 3, held).unwrap();
        let holding = lock(&HELD);
        let taken = objects();
        let mut push = |unit: Unit| {
            if unit.offset as usize == LEAST_UNITS * 2 {
                // the memory of a section goes with the second run
                let spent = Section::decode(taken[..1].into(), 3, None);
                lock(&sections.stock).put_away(spent);
            }
            sections.push(unit);
        };
        units.into_iter().for_each(&mut push);
        assert_eq!(sections.runs, 4);
        assert_eq!(lock(&sections.stock).spent.len(), 0);
        // the one thread is in the first run, and does not come out of it
        until("the first run begun", || {
            lock(&sections.shared.jobs).waiting.len() == 3
        });
        // so the second is had without it
        let Some(Piece::Run { .. }) = sections.pieces.pop_front() else {
            panic!("a run");
        };
        sections.away -= 1;
        for k in LEAST_UNITS..LEAST_UNITS * 4 + 1 {
            assert_eq!(sections.next_of_all().unwrap().offset, k as u64);
        }
        assert!(lock(&sections.shared.jobs).waiting.is_empty());
        // and the memory comes back with it
        assert_eq!(lock(&sections.stock).spent.len(), 1);
        drop(holding);
    }

    /// Nothing is read ahead for a decode that passes over its units, nor
    /// for one that has sections it has not come to.
    #[test]
    fn nothing_is_read_ahead_that_is_not_wanted() {
        let mut sections = Sections::reading_with(3, 3, no_section).unwrap();
        let mut ahead = sections.ahead();
        let push = |sections: &mut Sections| {
            let before = sections.runs;
            for unit in framed(LEAST_UNITS * 2 + 1, |k| k % LEAST_UNITS == 0) {
                sections.push(unit);
            }
            while sections.next_of_all().is_some() {}
            sections.runs - before
        };
        assert_eq!(push(&mut sections), 2);
        ahead.idle(true);
        assert_eq!(push(&mut sections), 0);
        ahead.idle(false);
        assert_eq!(push(&mut sections), 2);
        let units = objects();
        let section = || Section::decode(units[..1].into(), 3, None).unwrap();
        lock(&sections.stock).hold(section(), 1);
        assert_eq!(push(&mut sections), 2);
        lock(&sections.stock).hold(section(), 1);
        assert_eq!(push(&mut sections), 0);
    }

    /// Nothing is read ahead of where `--start` has the output begin: the
    /// decode passes over it, and only the time would say so.
    #[test]
    fn nothing_is_read_ahead_of_a_start() {
        for (start, wanted) in [(None, true), (Some(0.5), false)] {
            let sections = Sections::new(2, 3).unwrap();
            let order = crate::decode::Order::Interchange;
            let mut session = crate::decode::Session::new(3, false, order);
            if let Some(seconds) = start {
                session.start_at(seconds);
            }
            session.take_from(sections.ahead());
            assert_eq!(sections.wanted(), wanted, "{start:?}");
        }
    }

    /// Sections of units the decode passed over are put away.
    #[test]
    fn a_section_the_decode_passed_over_is_not_given() {
        let units = objects();
        let sections = Sections::reading_with(2, 3, no_section).unwrap();
        let ahead = sections.ahead();
        for k in [0, 1] {
            let mut units = units[..1].to_vec();
            units[0].offset = k;
            let section = Section::decode(units.into(), 3, None).unwrap();
            lock(&sections.stock).hold(section, 1);
        }
        let mut decoder = decoder(&units);
        let mut unit = units[0].clone();
        unit.offset = 1;
        ahead.give(&mut decoder, &unit);
        assert!(!decoder.wants_section());
        let stock = lock(&sections.stock);
        assert_eq!((stock.sections.len(), stock.spent.len()), (0, 1));
        assert_eq!(stock.held, 0);
    }

    /// However a decode ends, its threads have ended when it has: here with
    /// runs waiting, being read, and read and not taken.
    #[test]
    fn no_thread_outlives_its_decode() {
        fn slow(units: Units, _: usize, _: Made) -> Made {
            std::thread::sleep(Duration::from_millis(20));
            assert!(units.len() > 1000, "a thread that panics ends, too");
            None
        }
        for threads in [2, 3, 5] {
            for pushed in [LEAST_UNITS * 2, LEAST_UNITS * 9] {
                let mut sections = Sections::reading_with(threads, 3, slow).unwrap();
                for unit in framed(pushed + 1, |k| k % LEAST_UNITS == 0) {
                    sections.push(unit);
                }
                let shared = Arc::clone(&sections.shared);
                // each thread holds it, and so do the sections and this
                assert_eq!(Arc::strong_count(&shared), threads - 1 + 2);
                drop(sections);
                assert_eq!(Arc::strong_count(&shared), 1);
            }
        }
    }

    /// An error of the decode, one of the walk, and a panic end the walk as
    /// they end it without threads: the units before are told, and the first
    /// error is given.
    #[test]
    fn a_walk_ends_as_it_does_alone() {
        let units = framed(LEAST_UNITS * 5, |k| k % LEAST_UNITS == 0);
        let walked = |threads: usize, refused: Option<u64>, broken: Option<u64>| {
            let mut told = Vec::new();
            let ended = walk(
                Lookout::default(),
                Sections::reading_with(threads, 3, no_section),
                |unit| {
                    anyhow::ensure!(refused != Some(unit.offset), "refused");
                    told.push(unit.offset);
                    Ok(())
                },
                |each| {
                    for (k, unit) in units.iter().enumerate() {
                        anyhow::ensure!(broken != Some(unit.offset), "broken");
                        // a file gives its units away, a pass lends them
                        each(if k % 2 == 0 {
                            Cow::Borrowed(unit)
                        } else {
                            Cow::Owned(unit.clone())
                        })?;
                    }
                    Ok(units.len())
                },
            );
            (told, ended.map_err(|e| e.to_string()))
        };
        let at = |k: usize| Some(k as u64);
        for refused in [None, at(0), at(200), at(LEAST_UNITS * 5 - 1)] {
            for broken in [None, at(0), at(130), at(400), at(LEAST_UNITS * 5 - 1)] {
                let alone = walked(1, refused, broken);
                for threads in [2, 3] {
                    assert_eq!(
                        alone,
                        walked(threads, refused, broken),
                        "{refused:?} {broken:?}"
                    );
                }
            }
        }
        let panics = catch_unwind(|| {
            walk(
                Lookout::default(),
                Sections::reading_with(3, 3, no_section),
                |unit| {
                    assert!(unit.offset < 300, "the decode panics");
                    Ok(())
                },
                |each| units.iter().try_for_each(|unit| each(Cow::Borrowed(unit))),
            )
        });
        assert!(panics.is_err());
    }

    /// A panic of what a thread reads is told twice, by the hook of the
    /// process, and once where the process has asked for that
    /// ([`quiet_threads`]): by the decode, which meets it again, and by the
    /// hook that was in force. No decode sets a hook itself. Run in processes
    /// of its own, for the hook and for what it writes.
    #[test]
    fn a_panic_is_told_once_where_that_is_asked_for() {
        const CHILD: &str = "OADEC_TEST_THREADS_PANIC";
        static READ: AtomicUsize = AtomicUsize::new(0);
        fn bad(_: Units, _: usize, _: Made) -> Made {
            READ.fetch_add(1, Ordering::Relaxed);
            panic!("the run is bad");
        }
        let Some(asked) = std::env::var_os(CHILD) else {
            for (asked, decode, threads, warning) in [
                ("quiet", 1, 0, 0),
                ("no", 1, 2, 0),
                ("quiet-recovered", 0, 0, 1),
                ("no-recovered", 0, 2, 0),
                ("replaced-hook", 0, 2, 0),
            ] {
                let said = std::process::Command::new(std::env::current_exe().unwrap())
                    .args(["--exact", "--nocapture", "--test-threads=1"])
                    .arg("threads::tests::a_panic_is_told_once_where_that_is_asked_for")
                    .env(CHILD, asked)
                    .output()
                    .unwrap();
                let text = String::from_utf8_lossy(&said.stderr);
                assert_eq!(said.status.success(), decode == 0, "{asked}: {text}");
                let told = |of: &str| text.matches(&format!("<{of}: the run is bad>")).count();
                assert_eq!(told("the decode"), decode, "{asked}: {text}");
                assert_eq!(told("a thread"), threads, "{asked}: {text}");
                assert_eq!(text.matches("the run is bad").count(), decode + threads);
                assert_eq!(
                    text.matches("a thread panicked during decode").count(),
                    warning
                );
            }
            return;
        };
        let asked = asked.to_str().unwrap();
        if asked == "replaced-hook" {
            quiet_threads();
        }
        std::panic::set_hook(Box::new(|info| {
            let thread = std::thread::current();
            let of = match thread.name() {
                Some("oadec-truehd") => "a thread",
                _ => "the decode",
            };
            let said = info.payload_as_str().unwrap_or_default();
            let _ = writeln!(std::io::stderr(), "<{of}: {said}>");
        }));
        if asked.starts_with("quiet") || asked == "replaced-hook" {
            quiet_threads();
        }
        // Both runs panic in the reader. Only some serial decodes panic too.
        let units = framed(LEAST_UNITS * 2 + 1, |k| k % LEAST_UNITS == 0);
        let mut sections = Sections::reading_with(2, 3, bad).unwrap();
        for unit in units {
            sections.push(unit);
        }
        until("both runs begun", || READ.load(Ordering::Relaxed) == 2);
        let mut told = 0;
        while let Some(unit) = sections.next_of_all() {
            assert_eq!(unit.offset, told);
            told += 1;
        }
        assert_eq!(told as usize, LEAST_UNITS * 2 + 1);
        if matches!(asked, "quiet" | "no") {
            bad(Vec::new().into(), 3, None);
        }
    }
}
