//! What the timestamps of a track say. They change nothing about its bytes.

use std::collections::VecDeque;

use crate::limits;
use crate::tables::Sample;

/// The decoding times of the samples of a track so far, in ticks of
/// [`Self::timescale`]. They are kept as a summary: its size does not grow
/// with the track. The edit list is not applied to them.
#[derive(Debug, Clone, Default)]
#[non_exhaustive]
pub struct Timing {
    /// The ticks of a second.
    pub timescale: u32,
    /// The time of the first sample that has one.
    pub first: Option<u64>,
    /// The time of the last sample that has one.
    pub last: Option<u64>,
    /// The latest end of a sample: its time and its duration.
    pub end: Option<u64>,
    /// The first [`limits::ANOMALIES`] samples that have no time, or one
    /// that goes back.
    pub anomalies: Vec<Anomaly>,
    /// How many there were in all.
    pub anomaly_count: u64,
}

impl Timing {
    /// Ticks of the track in nanoseconds, rounded down.
    #[must_use]
    pub fn ns(&self, ticks: u64) -> i128 {
        i128::from(ticks) * 1_000_000_000 / i128::from(self.timescale.max(1))
    }

    /// From the first time to the latest end, in nanoseconds.
    #[must_use]
    pub fn duration_ns(&self) -> Option<i128> {
        Some(self.ns(self.end?.checked_sub(self.first?)?))
    }
}

/// A sample whose time is not what the one before it leads to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct Anomaly {
    /// What is wrong.
    pub kind: AnomalyKind,
    /// The sample, counted from 0 over the samples of the track.
    pub sample: u64,
    /// Where the sample begins in the input.
    pub offset: u64,
    /// Where its first byte is in the track.
    pub track_offset: u64,
    /// Its time in ticks.
    pub time: Option<u64>,
    /// The time before it.
    pub previous: Option<u64>,
}

/// What is wrong with a time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum AnomalyKind {
    /// It is before that of the sample before.
    Backwards,
    /// The file states none for the sample, or one beyond any number a time
    /// has.
    Missing,
}

/// The time of the first sample of a chunk or of a track run. Those that
/// follow it there are timed by their durations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct Mark {
    /// Where its first byte is in the track.
    pub track_offset: u64,
    /// Where it is in the input.
    pub input_offset: u64,
    /// Its decoding time in ticks; `None` where the file states none.
    pub time: Option<u64>,
    /// The ticks of a second.
    pub timescale: u32,
}

/// Turns the samples of a track into its [`Timing`] and its marks.
#[derive(Debug)]
pub(crate) struct Clock {
    samples: u64,
    pub timing: Timing,
    pub marks: VecDeque<Mark>,
    /// The marks there was no room for.
    pub lost: u64,
}

impl Clock {
    pub fn new(timescale: u32) -> Self {
        Self {
            samples: 0,
            timing: Timing {
                timescale,
                ..Timing::default()
            },
            marks: VecDeque::new(),
            lost: 0,
        }
    }

    /// The next sample of the track, which begins at `track_offset` of it.
    pub fn sample(&mut self, sample: &Sample, track_offset: u64) {
        let timing = &mut self.timing;
        let number = self.samples;
        self.samples += 1;
        if sample.first {
            if self.marks.len() < limits::MARKS {
                self.marks.push_back(Mark {
                    track_offset,
                    input_offset: sample.place,
                    time: sample.time,
                    timescale: timing.timescale,
                });
            } else {
                self.lost += 1;
            }
        }
        let kind = match (sample.time, timing.last) {
            (None, _) => Some(AnomalyKind::Missing),
            (Some(now), Some(before)) if now < before => Some(AnomalyKind::Backwards),
            _ => None,
        };
        if let Some(kind) = kind {
            timing.anomaly_count += 1;
            if timing.anomalies.len() < limits::ANOMALIES {
                timing.anomalies.push(Anomaly {
                    kind,
                    sample: number,
                    offset: sample.place,
                    track_offset,
                    time: sample.time,
                    previous: timing.last,
                });
            }
        }
        if let Some(now) = sample.time {
            timing.first.get_or_insert(now);
            timing.last = Some(now);
            let end = now.saturating_add(u64::from(sample.duration));
            timing.end = timing.end.max(Some(end));
        }
    }
}
