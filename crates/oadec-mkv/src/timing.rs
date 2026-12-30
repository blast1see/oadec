//! What the timestamps of a track say. They change nothing about its bytes.

use crate::limits;
use crate::tracks::Track;

/// The timestamps of the blocks of a track so far, in nanoseconds with
/// `CodecDelay` taken off (RFC 9559, section 11.2). They are kept as a
/// summary: its size does not grow with the track.
#[derive(Debug, Clone, Default)]
#[non_exhaustive]
pub struct Timing {
    /// The timestamp of the first block that has one.
    pub first_ns: Option<i128>,
    /// The timestamp of the last block that has one.
    pub last_ns: Option<i128>,
    /// The latest end of a block: its timestamp and its duration, where
    /// `BlockDuration` or `DefaultDuration` gives one, and its timestamp
    /// where neither does.
    pub end_ns: Option<i128>,
    /// The first [`limits::ANOMALIES`] blocks whose timestamp is not one, or
    /// goes back.
    pub anomalies: Vec<Anomaly>,
    /// How many there were in all.
    pub anomaly_count: u64,
}

impl Timing {
    /// From the first timestamp to the latest end.
    #[must_use]
    pub fn duration_ns(&self) -> Option<i128> {
        self.end_ns?.checked_sub(self.first_ns?)
    }
}

/// A block whose timestamp is not what the one before it leads to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct Anomaly {
    /// What is wrong.
    pub kind: AnomalyKind,
    /// The block, counted from 0 over the blocks of the track.
    pub block: u64,
    /// Where the block begins in the input.
    pub offset: u64,
    /// Where its first byte is in the track.
    pub track_offset: u64,
    /// Its timestamp.
    pub timestamp_ns: Option<i128>,
    /// The timestamp before it.
    pub previous_ns: Option<i128>,
}

/// What is wrong with a timestamp.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum AnomalyKind {
    /// It is before that of the block before.
    Backwards,
    /// The cluster has none for it to count from.
    Missing,
    /// It is beyond any number a timestamp has.
    OutOfRange,
}

/// Where a block of the track begins, and when: what
/// [`TrackReader::read_stamped`](crate::TrackReader::read_stamped) tells of
/// it before its first byte.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct Stamp {
    /// Where its first byte is in the track.
    pub track_offset: u64,
    /// Where the block begins in the input.
    pub offset: u64,
    /// Its timestamp, that of its first frame alone; `None` where it has none
    /// or one beyond any number a timestamp has.
    pub timestamp_ns: Option<i128>,
    /// The step the timestamps of the track are written in, in nanoseconds.
    pub tick_ns: u64,
    /// The frames laced in it.
    pub frames: u64,
}

/// A block, as its timestamp needs it.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Mark {
    pub offset: u64,
    pub track_offset: u64,
    pub cluster: Option<u64>,
    pub relative: i16,
    pub frames: u64,
}

/// Turns the ticks of a track into its [`Timing`].
#[derive(Debug)]
pub(crate) struct Clock {
    scale: u64,
    track_scale: f64,
    codec_delay_ns: u64,
    default_duration_ns: Option<u64>,
    tick_ns: u64,
    blocks: u64,
    /// The latest end before the last block, and that block's timestamp:
    /// its duration may come after it.
    before: Option<i128>,
    last: Option<i128>,
    pub timing: Timing,
}

impl Clock {
    pub fn new(scale: u64, track: &Track) -> Self {
        Self {
            scale,
            track_scale: track.timestamp_scale,
            codec_delay_ns: track.codec_delay_ns,
            default_duration_ns: track.default_duration_ns,
            // what a block adds to its cluster makes up for how coarse that is
            tick_ns: ((scale as f64 * track.timestamp_scale).ceil() as u64).max(1),
            blocks: 0,
            before: None,
            last: None,
            timing: Timing::default(),
        }
    }

    /// Track ticks in nanoseconds (section 11.1.3), rounded once.
    fn ticks(&self, ticks: i128) -> Option<i128> {
        // 1.0 is what nearly every file has, and it is exact
        #[allow(clippy::float_cmp)]
        if self.track_scale == 1.0 {
            return ticks.checked_mul(i128::from(self.scale));
        }
        let ns = (ticks as f64 * self.track_scale * self.scale as f64).round();
        // well inside what an i128 holds, and beyond any time
        (ns.abs() < 1e36).then_some(ns as i128)
    }

    fn timestamp(&self, cluster: u64, relative: i16) -> Option<i128> {
        i128::from(cluster)
            .checked_mul(i128::from(self.scale))?
            .checked_add(self.ticks(i128::from(relative))?)?
            .checked_sub(i128::from(self.codec_delay_ns))
    }

    /// The next block of the track.
    pub fn block(&mut self, mark: &Mark) -> Stamp {
        let block = self.blocks;
        self.blocks += 1;
        let previous_ns = self.timing.last_ns;
        self.last = mark
            .cluster
            .and_then(|cluster| self.timestamp(cluster, mark.relative));
        let kind = match (self.last, previous_ns) {
            (None, _) if mark.cluster.is_none() => Some(AnomalyKind::Missing),
            (None, _) => Some(AnomalyKind::OutOfRange),
            (Some(now), Some(previous)) if now < previous => Some(AnomalyKind::Backwards),
            _ => None,
        };
        if let Some(kind) = kind {
            self.timing.anomaly_count += 1;
            if self.timing.anomalies.len() < limits::ANOMALIES {
                self.timing.anomalies.push(Anomaly {
                    kind,
                    block,
                    offset: mark.offset,
                    track_offset: mark.track_offset,
                    timestamp_ns: self.last,
                    previous_ns,
                });
            }
        }
        if let Some(now) = self.last {
            self.timing.first_ns.get_or_insert(now);
            self.timing.last_ns = Some(now);
        }
        self.before = self.timing.end_ns;
        let frames = i128::from(mark.frames);
        self.end(i128::from(self.default_duration_ns.unwrap_or(0)) * frames);
        Stamp {
            track_offset: mark.track_offset,
            offset: mark.offset,
            timestamp_ns: self.last,
            tick_ns: self.tick_ns,
            frames: mark.frames,
        }
    }

    /// The `BlockDuration` of the last block, which stands above the
    /// `DefaultDuration` of its frames.
    pub fn duration(&mut self, ticks: u64) {
        if let Some(ns) = self.ticks(i128::from(ticks)) {
            self.end(ns);
        }
    }

    fn end(&mut self, duration: i128) {
        let end = self.last.and_then(|last| last.checked_add(duration));
        self.timing.end_ns = self.before.max(end);
    }
}
