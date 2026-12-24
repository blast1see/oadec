//! Transient pre-noise processing (ATSC A/52:2018 clause E.3.7, ETSI
//! TS 102 366 clause E.2.7).
//!
//! Coding a transient at a low data rate smears quantization noise backwards
//! over the whole transform block, which is audible before the attack. The
//! encoder finds the transient, works out which stretch of already decoded
//! audio can stand in for the noisy stretch, and sends the location and the
//! length. The decoder overwrites the pre-noise with that earlier audio,
//! cross-fading in over 256 samples and out over 128.
//!
//! Where the transient is, is counted from "the first decoded PCM sample
//! contained in the audio frame" (clause E.2.7.1). A frame as [`crate::Decoder`]
//! hands it out begins with the half block its first transform fades in over,
//! which a Dolby decoder drops at the head of a stream: its frames begin one
//! block later in the same samples, and so does the count. Measured on two
//! Dolby decoders, to the sample: a correction ends [`ORIGIN`] samples after
//! `transprocloc` counted from the first sample handed out, and both fades
//! are raised cosines (`docs/eac3.md`).
//!
//! Two things make this a buffering problem rather than a filter. The
//! substitution reads up to 1 536 samples *before* the transient, so the
//! previous frame must still be around; and `transprocloc` reaches 4 092
//! samples past the start of its own frame, so a frame's parameters can
//! correct samples that later frames will decode. Output is therefore
//! released only once no future frame can still rewrite it, which is
//! [`REACH_BACK`] samples behind the last decoded sample. Frames come out
//! whole and in order, exactly as long as they went in.

use std::collections::VecDeque;

use crate::frame::Transient;

/// Cross-fade in at the start of the correction (clause E.3.7.2).
const TC1: usize = 256;
/// Cross-fade back out just before the transient.
const TC2: usize = 128;
/// One audio block, the granularity of the pre-noise region.
const BLOCK: u64 = 256;
/// Where the frame of clause E.2.7.1 begins in the samples of a frame as they
/// are pushed: one block in.
pub const ORIGIN: u64 = BLOCK;
/// The furthest back a correction writes: one block of pre-noise at most,
/// plus the longest time scaling length, plus the first cross-fade.
pub const REACH_BACK: u64 = 2 * BLOCK + 255 + TC1 as u64;
/// Decoded samples kept behind the release point so a correction can read
/// the audio it substitutes.
const HISTORY: u64 = 4 * 1024;

/// A transient whose surrounding samples are not all decoded yet.
#[derive(Debug, Clone, Copy)]
struct Pending {
    ch: usize,
    /// Absolute sample index of the transient.
    loc: u64,
    len: usize,
}

/// A frame whose samples are in the buffer, waiting to become final.
#[derive(Debug)]
struct Held<T> {
    meta: T,
    start: u64,
    len: usize,
    /// The frame came with its samples; one nobody listens to did not.
    heard: bool,
}

/// The decoded samples the corrections run on.
///
/// `T` is whatever the caller wants handed back with each frame; the buffer
/// only tracks where a frame's samples are.
#[derive(Debug)]
pub struct Post<T> {
    /// One buffer per coded channel; index 0 is absolute sample `base`.
    buf: Vec<Vec<f32>>,
    base: u64,
    /// One past the last buffered sample.
    end: u64,
    pending: VecDeque<Pending>,
    queue: VecDeque<Held<T>>,
    /// Frames from before a change of layout, final and next to come out
    /// ([`Post::settle`]).
    settled: VecDeque<(T, Vec<Vec<f32>>)>,
    /// The constant-amplitude fade in over `TC1`; the fade out is `1 - w`.
    fade1: [f32; TC1],
    /// The constant-amplitude fade in over `TC2`.
    fade2: [f32; TC2],
    /// Set by the first frame that signals the tool. Until then frames are
    /// still delayed, so the first correction has its history.
    seen: bool,
    /// The frames in the buffer came with their samples. A buffer holds
    /// frames of one kind, with samples or without: a frame of the other
    /// kind starts it over.
    listening: bool,
}

impl<T> Default for Post<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> Post<T> {
    /// An empty buffer.
    ///
    /// Clause E.3.7.2 leaves the cross-fade shape open: "nearly any pair of
    /// constant amplitude cross-fade windows may be used ... although
    /// standard Hanning windows have been shown to provide good results".
    /// The Dolby decoders use the raised cosine: where a correction gives
    /// way to a loud transient, their output is the decode without the
    /// correction under that window to 39 dB, and under a straight line to
    /// 16. See `docs/eac3.md`.
    #[must_use]
    pub fn new() -> Self {
        Self {
            buf: Vec::new(),
            base: 0,
            end: 0,
            pending: VecDeque::new(),
            queue: VecDeque::new(),
            settled: VecDeque::new(),
            fade1: crate::phase_data::TPNP_256,
            fade2: crate::phase_data::TPNP_128,
            seen: false,
            listening: true,
        }
    }

    /// Drops everything (a splice or an error).
    pub fn reset(&mut self) {
        self.start_over(0);
        self.settled.clear();
    }

    /// Empties the buffer for frames of `channels` channels. What
    /// [`Post::settle`] made final stays.
    fn start_over(&mut self, channels: usize) {
        self.buf = vec![Vec::new(); channels];
        self.base = 0;
        self.end = 0;
        self.pending.clear();
        self.queue.clear();
    }

    /// Starts over for frames of `channels` channels in another layout. The
    /// frames still waiting are final as they would be at the end of a
    /// stream: they come out of [`Post::pop`] first, with the channels they
    /// were pushed with.
    pub fn settle(&mut self, channels: usize) {
        self.settled = std::iter::from_fn(|| self.pop(true)).collect();
        self.start_over(channels);
    }

    /// Whether any frame so far signalled the tool.
    #[must_use]
    pub fn seen(&self) -> bool {
        self.seen
    }

    /// Whether a frame is still waiting.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.queue.is_empty() && self.settled.is_empty()
    }

    /// Samples held per channel, for the bound test.
    #[must_use]
    pub fn buffered(&self) -> usize {
        self.buf.first().map_or(0, Vec::len)
    }

    /// Adds one decoded frame and its transient parameters. `meta` comes back
    /// from [`Post::pop`] with the frame's samples.
    pub fn push(&mut self, meta: T, pcm: &[Vec<f32>], transproc: &[Option<Transient>]) {
        if self.buf.len() != pcm.len() || !self.listening {
            // A channel count change invalidates every index into the buffer,
            // so start over rather than mix two layouts. `Decoder` settles on a
            // layout change already; this is the belt to that pair of braces.
            // Frames nobody listened to have no samples in it to be mixed
            // with.
            self.start_over(pcm.len());
            self.listening = true;
        }
        let start = self.end;
        let len = pcm.first().map_or(0, Vec::len);
        for (dst, src) in self.buf.iter_mut().zip(pcm) {
            dst.extend_from_slice(src);
        }
        self.end += len as u64;
        for (ch, t) in transproc.iter().enumerate() {
            if let Some(t) = t {
                self.seen = true;
                self.pending.push_back(Pending {
                    ch,
                    loc: start + ORIGIN + t.loc as u64,
                    len: t.len,
                });
            }
        }
        self.apply();
        self.queue.push_back(Held {
            meta,
            start,
            len,
            heard: true,
        });
    }

    /// Adds one frame of `len` samples in `channels` channels that nobody
    /// listens to: its samples were not made and none are kept.
    ///
    /// The frame is counted as one with samples is. It waits as long and
    /// comes out of [`Post::pop`] in the same call, with its channels and
    /// nothing in them, so what reads a stream without listening to it gets
    /// the frames a decode gets, when a decode gets them.
    pub fn push_unheard(
        &mut self,
        meta: T,
        channels: usize,
        len: usize,
        transproc: &[Option<Transient>],
    ) {
        if self.buf.len() != channels || self.listening {
            self.start_over(channels);
            self.listening = false;
        }
        let start = self.end;
        self.end += len as u64;
        // none of its samples is in the buffer, which begins after them
        self.base = self.end;
        if transproc.iter().any(Option::is_some) {
            self.seen = true;
        }
        self.queue.push_back(Held {
            meta,
            start,
            len,
            heard: false,
        });
    }

    /// The next frame whose samples can no longer change, or `None` while the
    /// lookahead is filling. With `drain` set, the remaining frames come out
    /// regardless: use it at the end of the stream.
    pub fn pop(&mut self, drain: bool) -> Option<(T, Vec<Vec<f32>>)> {
        if let Some(frame) = self.settled.pop_front() {
            return Some(frame);
        }
        let final_upto = if drain {
            self.end
        } else {
            self.end.saturating_sub(REACH_BACK)
        };
        let head = self.queue.front()?;
        if head.start + head.len as u64 > final_upto {
            return None;
        }
        let Held {
            meta,
            start,
            len,
            heard,
        } = self.queue.pop_front()?;
        if !heard {
            return Some((meta, vec![Vec::new(); self.buf.len()]));
        }
        let lo = (start - self.base) as usize;
        let pcm = self
            .buf
            .iter()
            .map(|c| c[lo..lo + len].to_vec())
            .collect::<Vec<_>>();
        self.trim(start + len as u64);
        Some((meta, pcm))
    }

    /// Drops history no correction can reach any more.
    fn trim(&mut self, released: u64) {
        let keep = released.saturating_sub(HISTORY);
        if keep <= self.base {
            return;
        }
        let drop = (keep - self.base) as usize;
        for c in &mut self.buf {
            c.drain(..drop);
        }
        self.base = keep;
    }

    /// Runs every correction whose surrounding samples are all decoded. A
    /// frame can point at a transient several frames ahead, so the queue is
    /// not in transient order; the ready ones are taken out and applied
    /// lowest first, which keeps two overlapping corrections deterministic.
    fn apply(&mut self) {
        if self.pending.iter().all(|p| p.loc > self.end) {
            return;
        }
        let mut ready: Vec<Pending> = Vec::new();
        let mut rest: VecDeque<Pending> = VecDeque::new();
        for p in self.pending.drain(..) {
            if p.loc <= self.end {
                ready.push(p);
            } else {
                rest.push_back(p);
            }
        }
        self.pending = rest;
        ready.sort_by_key(|p| (p.loc, p.ch));
        for p in ready {
            self.correct(p);
        }
    }

    /// One correction (clause E.3.7.2).
    fn correct(&mut self, p: Pending) {
        // The pre-noise starts at the leading edge of the block before the
        // one holding the transient; the decoder knows the block grid.
        if p.loc < BLOCK {
            return;
        }
        let blk = p.loc / BLOCK;
        let Some(prior) = blk.checked_sub(1) else {
            return;
        };
        let pnlen = (p.loc - prior * BLOCK) as usize;
        let tot = pnlen + p.len + TC1;
        let src = match p.loc.checked_sub((2 * TC1 + 2 * pnlen) as u64) {
            Some(v) if v >= self.base => v,
            _ => return,
        };
        let Some(start) = p.loc.checked_sub(tot as u64) else {
            return;
        };
        if start < self.base || p.loc > self.end {
            return;
        }
        let Some(ch) = self.buf.get_mut(p.ch) else {
            return;
        };
        let src = (src - self.base) as usize;
        let dst = (start - self.base) as usize;
        // The substitution buffer is 2 * TC1 + pnlen long, which always
        // covers `tot` because the time scaling length is at most 255.
        let mut synth = vec![0.0f32; tot];
        synth.copy_from_slice(&ch[src..src + tot]);
        for (i, s) in synth.iter().enumerate() {
            let out = &mut ch[dst + i];
            *out = if i < TC1 {
                let w = self.fade1[i];
                *out * (1.0 - w) + s * w
            } else if i + TC2 < tot {
                *s
            } else {
                let w = self.fade2[i + TC2 - tot];
                *out * w + s * (1.0 - w)
            };
        }
    }
}

#[cfg(test)]
#[path = "tpnp_tests.rs"]
mod tests;
