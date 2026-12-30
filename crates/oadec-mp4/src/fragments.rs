//! The samples a `moof` lists (ISO/IEC 14496-12, 8.8).

use crate::boxes::{Child, Fields, child, long, uint};
use crate::error::{Error, Fault};
use crate::tables::Sample;

/// The extended type under which the encryption of samples was described
/// before it had a box of its own.
const SENC: [u8; 16] = [
    0xa2, 0x39, 0x4f, 0x52, 0x5a, 0x9b, 0x4f, 0x14, 0xa2, 0x44, 0x6c, 0x42, 0x7c, 0x64, 0x8d, 0xf4,
];

/// What holds of the samples of a track run that does not say otherwise.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Defaults {
    pub track: u32,
    pub entry: u32,
    pub duration: u32,
    pub size: u32,
}

/// What a fragment is read with: the track that is read, how many sample
/// entries it has, and the `trex` of every track.
#[derive(Debug)]
pub(crate) struct Of {
    pub track: u32,
    pub entries: u32,
    pub defaults: Vec<Defaults>,
}

/// A `traf` that is being read.
#[derive(Debug, Clone, Copy)]
struct Traf {
    /// Where its next box begins in the `moof`, and where it ends.
    next: usize,
    end: usize,
    /// It is of the track that is read.
    ours: bool,
    defaults: Defaults,
    /// Its samples have a size where a run states none.
    sized: bool,
    empty: bool,
    /// Where offsets count from, and where the run before ended; `None`
    /// where another track does not let it be known.
    base: Option<u64>,
    reached: Option<u64>,
}

/// A `trun` of the track that is read.
#[derive(Debug, Clone, Copy)]
struct Run {
    /// Where its next entry begins in the `moof`.
    next: usize,
    left: u32,
    flags: u32,
    place: u64,
    defaults: Defaults,
    first: bool,
}

/// The place in a `moof` that is read.
#[derive(Debug, Clone, Copy, Default)]
struct Walk {
    next: usize,
    traf: Option<Traf>,
    /// Where the data of the track fragment before ended; the outer `None`
    /// before the first.
    before: Option<Option<u64>>,
    run: Option<Run>,
}

/// The data of a `moof`, and how far it is read.
#[derive(Debug, Default)]
pub(crate) struct Fragment {
    /// Where the box begins, and where its data do.
    at: u64,
    from: u64,
    data: Vec<u8>,
    walk: Walk,
}

const DURATION: u32 = 0x100;
const SIZE: u32 = 0x200;

/// The size of an entry of a `trun` of these flags.
fn stride(flags: u32) -> usize {
    [DURATION, SIZE, 0x400, 0x800]
        .iter()
        .filter(|&&flag| flags & flag != 0)
        .count()
        * 4
}

impl Fragment {
    /// The memory a new fragment is read into.
    pub fn renew(&mut self, at: u64, from: u64) -> &mut Vec<u8> {
        self.at = at;
        self.from = from;
        self.walk = Walk::default();
        self.data.clear();
        &mut self.data
    }

    /// Goes through all of it once, so that nothing of a fragment that is
    /// damaged or encrypted is given out; whether it has samples of the track.
    pub fn check(&mut self, of: &Of) -> Result<bool, Error> {
        let mut any = false;
        while self.run_on(of, &mut None)? {
            any = true;
        }
        self.walk = Walk::default();
        Ok(any)
    }

    /// The next sample of the track; `time` is its decoding time where the
    /// fragment states none, and is that of the one after it afterwards.
    pub fn next(&mut self, of: &Of, time: &mut Option<u64>) -> Result<Option<Sample>, Error> {
        loop {
            if let Some(run) = &mut self.walk.run
                && run.left > 0
            {
                let (duration, size) = entry(&self.data[run.next..], run.flags, &run.defaults);
                let sample = Sample {
                    place: run.place,
                    size,
                    time: *time,
                    duration,
                    first: std::mem::take(&mut run.first),
                    from: self.at,
                };
                run.next += stride(run.flags);
                run.left -= 1;
                // the end of the run is known to be a place
                run.place += u64::from(size);
                *time = time.and_then(|time| time.checked_add(u64::from(duration)));
                return Ok(Some(sample));
            }
            if !self.run_on(of, time)? {
                return Ok(None);
            }
        }
    }

    /// Goes to the next run of the track; whether there is one.
    fn run_on(&mut self, of: &Of, time: &mut Option<u64>) -> Result<bool, Error> {
        loop {
            let Some(mut traf) = self.walk.traf else {
                let Some(child) = child(&self.data, self.walk.next, self.from)? else {
                    return Ok(false);
                };
                self.walk.next = child.end();
                if &child.kind == b"traf" {
                    let (traf, starts) = self.traf(&child, of)?;
                    self.walk.traf = Some(traf);
                    if starts.is_some() {
                        *time = starts;
                    }
                }
                continue;
            };
            let Some(child) = child(&self.data[..traf.end], traf.next, self.from)? else {
                self.walk.before = Some(traf.reached);
                self.walk.traf = None;
                continue;
            };
            traf.next = child.end();
            let run = match &child.kind {
                b"trun" => self.run(&child, &mut traf)?,
                _ => None,
            };
            self.walk.traf = Some(traf);
            if run.is_some() {
                self.walk.run = run;
                return Ok(true);
            }
        }
    }

    /// The head of a track fragment, and the time its samples start at when
    /// it is ours and says so.
    fn traf(&self, traf: &Child<'_>, of: &Of) -> Result<(Traf, Option<u64>), Error> {
        let (mut head, mut starts, mut encrypted) = (None, None, false);
        let mut next = traf.from;
        while let Some(child) = child(&self.data[..traf.end()], next, self.from)? {
            next = child.end();
            let mut fields = child.fields();
            let again = match &child.kind {
                b"tfhd" => head.replace(child).is_some(),
                b"tfdt" => {
                    let (version, _) = fields.full()?;
                    let long = long(version, child.at)?;
                    starts.replace(fields.time(long)?).is_some()
                }
                b"senc" => {
                    encrypted = true;
                    false
                }
                b"uuid" => {
                    encrypted |= child.uuid == Some(&SENC);
                    false
                }
                _ => false,
            };
            if again {
                return Err(Error::damaged(child.at, Fault::Repeated));
            }
        }
        let head = head.ok_or(Error::damaged(traf.at, Fault::Short))?;
        let mut fields = head.fields();
        let (_, flags) = fields.full()?;
        let track = fields.u32()?;
        let ours = track == of.track;
        let known = of.defaults.iter().find(|of| of.track == track);
        let mut defaults = match known {
            Some(defaults) => *defaults,
            None if ours => return Err(Error::damaged(head.at, Fault::NoDefaults)),
            None => Defaults {
                track,
                entry: 1,
                duration: 0,
                size: 0,
            },
        };
        let mut optional = |flag: u32, wide: bool| {
            let stated = flags & flag != 0;
            stated.then(|| fields.time(wide)).transpose()
        };
        let stated = optional(0x1, true)?;
        if let Some(entry) = optional(0x2, false)? {
            defaults.entry = entry as u32;
        }
        if let Some(duration) = optional(0x8, false)? {
            defaults.duration = duration as u32;
        }
        let size = optional(0x10, false)?;
        if let Some(size) = size {
            defaults.size = size as u32;
        }
        // the flags of its samples
        optional(0x20, false)?;
        let base = match (stated, self.walk.before) {
            (Some(base), _) => Some(base),
            // default-base-is-moof, or the first of the fragment
            (None, _) if flags & 0x2_0000 != 0 => Some(self.at),
            (None, None) => Some(self.at),
            (None, Some(before)) => before,
        };
        if ours {
            if encrypted {
                return Err(Error::damaged(traf.at, Fault::Encrypted));
            }
            if !(1..=of.entries).contains(&defaults.entry) {
                return Err(Error::damaged(head.at, Fault::SampleEntry));
            }
        }
        let traf = Traf {
            next: traf.from,
            end: traf.end(),
            ours,
            defaults,
            sized: known.is_some() || size.is_some(),
            empty: flags & 0x1_0000 != 0,
            base,
            reached: base,
        };
        Ok((traf, starts.filter(|_| ours)))
    }

    /// A track run: where its samples are, and where they end. `None` where
    /// it is of another track.
    fn run(&self, trun: &Child<'_>, traf: &mut Traf) -> Result<Option<Run>, Error> {
        let damaged = |fault| Error::damaged(trun.at, fault);
        let mut fields = trun.fields();
        let (_, flags) = fields.full()?;
        let count = fields.u32()?;
        let place = if flags & 0x1 != 0 {
            let offset = i128::from(fields.u32()?.cast_signed());
            let place = traf.base.map(|base| i128::from(base) + offset);
            match place.map(u64::try_from) {
                Some(Err(_)) if traf.ours => return Err(damaged(Fault::OutsideMedia)),
                place => place.and_then(Result::ok),
            }
        } else {
            traf.reached
        };
        if flags & 0x4 != 0 {
            // of the first sample, where none has flags of its own (8.8.8)
            if traf.ours && flags & 0x400 != 0 {
                return Err(damaged(Fault::Flags));
            }
            fields.u32()?;
        }
        let Fields { data, .. } = fields;
        let stride = stride(flags);
        // both are below 2^32 and 2^5
        if data.len() as u64 != u64::from(count) * stride as u64 {
            return Err(damaged(Fault::Count));
        }
        let mut nothing = traf.defaults.size == 0;
        let mut bytes = u64::from(count) * u64::from(traf.defaults.size);
        if flags & SIZE != 0 {
            (nothing, bytes) = (false, 0);
            for each in data.chunks_exact(stride) {
                let (_, size) = entry(each, flags, &traf.defaults);
                nothing |= size == 0;
                bytes += u64::from(size);
            }
        }
        let known = traf.sized || flags & SIZE != 0 || count == 0;
        let end = place
            .filter(|_| known)
            .and_then(|place| place.checked_add(bytes));
        traf.reached = end;
        if !traf.ours || count == 0 {
            return Ok(None);
        }
        if traf.empty {
            return Err(damaged(Fault::NotEmpty));
        }
        let (Some(place), Some(_)) = (place, end) else {
            return Err(damaged(Fault::OutsideMedia));
        };
        if nothing {
            return Err(damaged(Fault::EmptySample));
        }
        Ok(Some(Run {
            next: trun.end() - data.len(),
            left: count,
            flags,
            place,
            defaults: traf.defaults,
            first: true,
        }))
    }
}

/// The duration and the size of the sample of an entry of a `trun`.
fn entry(bytes: &[u8], flags: u32, defaults: &Defaults) -> (u32, u32) {
    let at = if flags & DURATION == 0 { 0 } else { 4 };
    let duration = if at == 0 {
        defaults.duration
    } else {
        uint(&bytes[..4]) as u32
    };
    let size = if flags & SIZE == 0 {
        defaults.size
    } else {
        uint(&bytes[at..at + 4]) as u32
    };
    (duration, size)
}
