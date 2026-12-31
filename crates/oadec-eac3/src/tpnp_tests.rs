//! Tests of the transient pre-noise buffer. A ramp makes every sample say
//! where it came from, so a correction that copies the wrong stretch, writes
//! one sample too far, or loses a frame is visible by inspection.

use super::*;

const CH: usize = 1;

/// `pcm[i] == start + i`, so a sample's value is its absolute index.
fn ramp(start: u64, len: usize) -> Vec<Vec<f32>> {
    vec![(0..len).map(|i| (start + i as u64) as f32).collect(); CH]
}

/// Pushes `frames` ramp frames of `len` samples, with the transients given as
/// `(frame, loc within the frame, len)`, and returns everything released.
fn run(frames: usize, len: usize, transients: &[(usize, usize, usize)]) -> Vec<f32> {
    let mut post: Post<usize> = Post::new();
    let mut out: Vec<f32> = Vec::new();
    for f in 0..frames {
        let t: Vec<Option<Transient>> = vec![
            transients
                .iter()
                .find(|(fi, _, _)| *fi == f)
                .map(|&(_, loc, l)| Transient { loc, len: l }),
        ];
        post.push(f, &ramp((f * len) as u64, len), &t);
        while let Some((_, pcm)) = post.pop(false) {
            out.extend_from_slice(&pcm[0]);
        }
    }
    while let Some((_, pcm)) = post.pop(true) {
        out.extend_from_slice(&pcm[0]);
    }
    out
}

#[test]
fn fixed_fades_match_the_raised_cosine() {
    let post = Post::<()>::new();
    for fade in [&post.fade1[..], &post.fade2[..]] {
        for (i, &value) in fade.iter().enumerate() {
            let phase = std::f64::consts::PI * (i as f64 + 0.5) / fade.len() as f64;
            let expected = (0.5 - 0.5 * phase.cos()) as f32;
            assert_eq!(value.to_bits(), expected.to_bits());
        }
    }
}

#[test]
fn platform_bits_tpnp_output() {
    // One replacement crosses a frame boundary, and the other is signalled
    // before the frame that contains it.
    let pcm = run(6, 1536, &[(2, 100, 200), (3, 2700, 80)]);
    let hash = crate::platform_bits::fingerprint(
        pcm.into_iter()
            .flat_map(|value| value.to_bits().to_le_bytes()),
    );
    assert_eq!(hash, 0x6f2f_d79a_e8b0_83d0);
}

/// Where the transient a frame of 1 536 samples codes at `loc` is, in the
/// samples as they are pushed: counted from one block into the frame.
fn transient(frame: usize, loc: usize) -> usize {
    frame * 1536 + ORIGIN as usize + loc
}

/// The pre-noise of a transient: from the leading edge of the block before
/// the one that holds it.
fn pre_noise(loc: usize) -> usize {
    loc - (loc / 256 - 1) * 256
}

#[test]
fn a_stream_without_transients_comes_back_unchanged() {
    let out = run(8, 1536, &[]);
    assert_eq!(out.len(), 8 * 1536);
    for (i, v) in out.iter().enumerate() {
        assert_eq!(*v, i as f32, "sample {i}");
    }
}

#[test]
fn every_sample_is_released_exactly_once_at_any_frame_length() {
    // A frame can be one block long (numblkscod 0), so a lookahead counted in
    // frames would be wrong by six; this checks the sample-counted one.
    for len in [256usize, 512, 768, 1536] {
        let out = run(40, len, &[]);
        assert_eq!(out.len(), 40 * len, "frame length {len}");
        assert!(out.iter().enumerate().all(|(i, v)| *v == i as f32));
    }
}

/// The frame of clause E.2.7.1 begins one block into the samples of a frame
/// as the decoder hands them out, where a Dolby decoder has its first decoded
/// sample. A correction ends at the transient counted from there, on the
/// sample: the one before it is written, and it is not.
#[test]
fn a_transient_is_counted_from_one_block_into_its_frame() {
    // Frame 4, transient 512 samples in. The block before the one holding it
    // is one block long before it, so the pre-noise is 256 samples and the
    // correction covers 256 + 100 + 256 samples ending at the transient.
    let out = run(10, 1536, &[(4, 512, 100)]);
    assert_eq!(out.len(), 10 * 1536);
    let loc = 4 * 1536 + 256 + 512;
    assert_eq!(transient(4, 512), loc);
    let tot = 256 + 100 + 256;
    let written: Vec<usize> = (0..out.len()).filter(|&i| out[i] != i as f32).collect();
    assert_eq!(written.first(), Some(&(loc - tot)));
    assert_eq!(written.last(), Some(&(loc - 1)));
}

#[test]
fn a_correction_rewrites_only_its_own_region() {
    let out = run(10, 1536, &[(4, 512, 100)]);
    assert_eq!(out.len(), 10 * 1536);
    let loc = transient(4, 512);
    let tot = 256 + 100 + 256;
    let start = loc - tot;
    for (i, v) in out.iter().enumerate() {
        if i < start || i >= loc {
            assert_eq!(*v, i as f32, "sample {i} outside the correction changed");
        }
    }
    let changed = (start..loc).filter(|&i| out[i] != i as f32).count();
    assert_eq!(changed, tot, "a sample of the region kept its value");
}

#[test]
fn the_middle_of_a_correction_is_the_earlier_audio_verbatim() {
    // Between the two cross-fades the substitution is a straight copy from
    // 2 * TC1 + 2 * pnlen before the transient, so on a ramp the written
    // value is the index minus a constant offset.
    let out = run(10, 1536, &[(4, 512, 100)]);
    let loc = transient(4, 512);
    let pnlen = pre_noise(loc);
    assert_eq!(pnlen, 256);
    let tot = pnlen + 100 + TC1;
    let start = loc - tot;
    let shift = (2 * TC1 + 2 * pnlen) - tot;
    for (i, v) in out.iter().enumerate().take(loc - TC2).skip(start + TC1) {
        assert_eq!(*v, (i - shift) as f32, "sample {i}");
    }
}

#[test]
fn a_transient_in_the_next_frame_is_still_applied() {
    // transprocloc reaches 4 092 samples past the frame it sits in, so this
    // frame's parameters correct samples two frames later.
    let out = run(10, 1536, &[(4, 3000, 80)]);
    let loc = transient(4, 3000);
    let tot = pre_noise(loc) + 80 + 256;
    let start = loc - tot;
    assert!(
        start > 5 * 1536,
        "the correction must land in a later frame"
    );
    let written: Vec<usize> = (0..out.len()).filter(|&i| out[i] != i as f32).collect();
    assert_eq!(written.first(), Some(&start));
    assert_eq!(written.last(), Some(&(loc - 1)));
}

#[test]
fn a_correction_reads_across_the_frame_before_it() {
    // The substitution source starts 1 536 samples before the transient at
    // most, which is a whole frame back.
    let out = run(10, 1536, &[(3, 100, 200)]);
    let loc = transient(3, 100);
    let pnlen = pre_noise(loc);
    let tot = pnlen + 200 + TC1;
    let start = loc - tot;
    let shift = (2 * TC1 + 2 * pnlen) - tot;
    assert!(
        loc - (2 * TC1 + 2 * pnlen) < 3 * 1536,
        "source must reach back a frame"
    );
    for (i, v) in out.iter().enumerate().take(loc - TC2).skip(start + TC1) {
        assert_eq!(*v, (i - shift) as f32, "sample {i}");
    }
}

/// Both fades are raised cosines, as the Dolby decoders have them. On a ramp
/// the substitution is the ramp `shift` samples back, so a faded sample is
/// its index less `shift` times the weight of the substitution: a quarter of
/// the way into a fade that weight is 0,146, where a straight line has 0,25,
/// half way it is one half, and the two fades mirror each other.
#[test]
fn the_cross_fades_are_raised_cosines() {
    let out = run(10, 1536, &[(4, 512, 100)]);
    let loc = transient(4, 512);
    let tot = 256 + 100 + 256;
    let start = loc - tot;
    let shift = ((2 * TC1 + 2 * 256) - tot) as f64;
    let weight = |i: usize| (i as f64 - f64::from(out[i])) / shift;
    let cosine =
        |at: f64, len: usize| 0.5 - 0.5 * (std::f64::consts::PI * (at + 0.5) / len as f64).cos();
    // the fade in over TC1: the weight of the substitution rises
    for at in [0usize, 32, 64, 128, 192, 255] {
        let want = cosine(at as f64, TC1);
        let got = weight(start + at);
        assert!(
            (got - want).abs() < 2e-3,
            "in, sample {at}: {got} for {want}"
        );
    }
    assert!((weight(start + 64) - 0.1487).abs() < 2e-3);
    // the fade out over TC2, to the transient: it falls the same way
    for at in [0usize, 16, 32, 64, 96, 127] {
        let want = 1.0 - cosine(at as f64, TC2);
        let got = weight(loc - TC2 + at);
        assert!(
            (got - want).abs() < 2e-3,
            "out, sample {at}: {got} for {want}"
        );
    }
    assert!((weight(loc - TC2 + 32) - (1.0 - 0.1502)).abs() < 2e-3);
}

#[test]
fn the_cross_fades_are_constant_amplitude() {
    // A ramp with a constant offset stays a ramp through a constant-amplitude
    // cross-fade, so the faded samples must lie between the two ends.
    let out = run(10, 1536, &[(4, 512, 100)]);
    let loc = transient(4, 512);
    let tot = 256 + 100 + 256;
    let start = loc - tot;
    let shift = (2 * TC1 + 2 * 256) - tot;
    let faded = (start..start + TC1).chain(loc - TC2..loc);
    for i in faded {
        let v = out[i];
        let lo = (i - shift) as f32;
        let hi = i as f32;
        assert!(v > lo && v < hi, "sample {i}: {v} outside {lo} to {hi}");
    }
}

#[test]
fn the_buffer_stays_bounded() {
    let mut post: Post<usize> = Post::new();
    let mut peak = 0usize;
    for f in 0..2000usize {
        post.push(f, &ramp((f * 1536) as u64, 1536), &[None]);
        while post.pop(false).is_some() {}
        peak = peak.max(post.buffered());
    }
    assert!(peak < 16_384, "the history grew to {peak} samples");
}

/// A frame's parameters reach as far forward as `transprocloc` goes and one
/// block more, and as far back as a correction is long. Whatever the location
/// and the length, a frame that has been released is not written again: the
/// samples that come out are the samples a correction made of the whole
/// stream at once.
#[test]
fn no_released_sample_is_written_again() {
    for (loc, len) in [
        (0usize, 255usize),
        (4, 255),
        (252, 0),
        (1532, 255),
        (4092, 255),
    ] {
        let out = run(12, 1536, &[(5, loc, len)]);
        assert_eq!(out.len(), 12 * 1536, "loc {loc}");
        let at = transient(5, loc);
        let tot = pre_noise(at) + len + TC1;
        let written: Vec<usize> = (0..out.len()).filter(|&i| out[i] != i as f32).collect();
        assert_eq!(written.first(), Some(&(at - tot)), "loc {loc}");
        assert_eq!(written.last(), Some(&(at - 1)), "loc {loc}");
    }
}

#[test]
fn a_reset_drops_everything() {
    let mut post: Post<usize> = Post::new();
    post.push(0, &ramp(0, 1536), &[None]);
    post.reset();
    assert!(post.pop(true).is_none());
    post.push(1, &ramp(0, 1536), &[None]);
    let (meta, pcm) = post.pop(true).expect("a frame after the reset");
    assert_eq!(meta, 1);
    assert_eq!(pcm[0].len(), 1536);
}

/// What a buffer releases after each frame it is given and at the end of the
/// stream, the frames by their number, and how many samples each came with.
/// `heard` frames are ramps; the others are pushed with no samples at all.
fn schedule(lens: &[usize], heard: bool) -> (Vec<Vec<usize>>, Vec<usize>, Vec<usize>) {
    let mut post: Post<usize> = Post::new();
    let mut after_each = Vec::new();
    let mut samples = Vec::new();
    let mut start = 0u64;
    for (f, &len) in lens.iter().enumerate() {
        if heard {
            post.push(f, &ramp(start, len), &[]);
        } else {
            post.push_unheard(f, CH, len, &[]);
        }
        start += len as u64;
        let mut out = Vec::new();
        while let Some((frame, pcm)) = post.pop(false) {
            assert_eq!(pcm.len(), CH);
            samples.push(pcm[0].len());
            out.push(frame);
        }
        after_each.push(out);
    }
    let mut at_the_end = Vec::new();
    while let Some((frame, pcm)) = post.pop(true) {
        assert_eq!(pcm.len(), CH);
        samples.push(pcm[0].len());
        at_the_end.push(frame);
    }
    (after_each, at_the_end, samples)
}

/// A frame nobody listens to is held back as long as one with samples and
/// comes out in the same call, with its channels and no samples in them: for
/// every length a frame has, a stream of one frame, a stream of none, and
/// frames of lengths that change.
#[test]
fn frames_nobody_listens_to_are_released_when_frames_with_samples_are() {
    let streams: [&[usize]; 7] = [
        &[1536; 8],
        &[768; 8],
        &[512; 8],
        &[256; 12],
        &[1536],
        &[],
        &[256, 1536, 512, 768, 256, 256, 1536],
    ];
    for lens in streams {
        let (each, end, samples) = schedule(lens, true);
        let (each_unheard, end_unheard, samples_unheard) = schedule(lens, false);
        assert_eq!(each_unheard, each, "{lens:?}");
        assert_eq!(end_unheard, end, "{lens:?}");
        assert_eq!(samples, lens, "{lens:?}");
        assert_eq!(samples_unheard, vec![0; lens.len()], "{lens:?}");
    }
    // and the comparison is of something: a frame of six blocks waits for
    // the next, and four frames of one block wait together
    let (each, end, _) = schedule(&[1536; 8], false);
    assert_eq!(each[0], Vec::<usize>::new());
    assert_eq!(each[1], vec![0]);
    assert_eq!(end, vec![7]);
    let (each, end, _) = schedule(&[256; 12], false);
    assert_eq!(&each[..4], &[vec![], vec![], vec![], vec![]]);
    assert_eq!(each[4], vec![0]);
    assert_eq!(end, vec![8, 9, 10, 11]);
}

/// A reset drops the frames nobody listened to as it drops the others, and
/// the frame after it waits as the first of a stream does.
#[test]
fn a_reset_drops_the_frames_nobody_listened_to() {
    let mut post: Post<usize> = Post::new();
    post.push_unheard(0, CH, 1536, &[]);
    post.push_unheard(1, CH, 1536, &[]);
    assert_eq!(post.pop(false).map(|(frame, _)| frame), Some(0));
    assert!(!post.is_empty());
    post.reset();
    assert!(post.is_empty());
    assert!(post.pop(true).is_none());
    post.push_unheard(2, CH, 1536, &[]);
    assert!(post.pop(false).is_none());
    assert_eq!(post.pop(true).map(|(frame, _)| frame), Some(2));
}

/// A frame of another number of channels starts the buffer over, whether
/// anybody listens or not: the frame still waiting is gone.
#[test]
fn another_number_of_channels_starts_over_whether_anybody_listens_or_not() {
    for heard in [true, false] {
        let mut post: Post<usize> = Post::new();
        let push = |post: &mut Post<usize>, frame: usize, channels: usize| {
            if heard {
                post.push(frame, &vec![vec![0.0; 1536]; channels], &[]);
            } else {
                post.push_unheard(frame, channels, 1536, &[]);
            }
        };
        push(&mut post, 0, 2);
        push(&mut post, 1, 6);
        assert!(post.pop(false).is_none(), "heard {heard}");
        let (frame, pcm) = post.pop(true).expect("the frame of six channels");
        assert_eq!((frame, pcm.len()), (1, 6), "heard {heard}");
        assert!(post.pop(true).is_none(), "heard {heard}");
    }
}

/// A frame nobody listens to starts a buffer of samples over, as a frame of
/// another number of channels does. The other way round it waits on, in front
/// of the samples, and comes out in its turn without any.
#[test]
fn a_frame_nobody_listens_to_is_not_mixed_with_samples() {
    let mut post: Post<usize> = Post::new();
    post.push(0, &ramp(0, 1536), &[]);
    post.push_unheard(1, CH, 1536, &[]);
    let (frame, pcm) = post.pop(true).expect("the frame nobody listens to");
    assert_eq!((frame, pcm[0].len()), (1, 0));
    assert!(post.pop(true).is_none());
    post.push(2, &ramp(0, 1536), &[]);
    let (frame, pcm) = post.pop(true).expect("the frame with samples");
    assert_eq!((frame, pcm[0].len()), (2, 1536));
    assert_eq!(pcm[0][7], 7.0);
    assert!(post.pop(true).is_none());
    // and the other way round, with the frame before still waiting
    post.push_unheard(3, CH, 1536, &[]);
    assert!(post.pop(false).is_none());
    post.push(4, &ramp(0, 1536), &[]);
    let (frame, pcm) = post.pop(false).expect("the frame that waited");
    assert_eq!((frame, pcm.len(), pcm[0].len()), (3, CH, 0));
    assert!(post.pop(false).is_none());
    let (frame, pcm) = post.pop(true).expect("the frame with samples");
    assert_eq!((frame, pcm[0].len()), (4, 1536));
    assert_eq!(pcm[0][7], 7.0);
    assert!(post.pop(true).is_none());
}

/// A frame nobody listens to still says that the tool was signalled.
#[test]
fn a_frame_nobody_listens_to_still_says_the_tool_was_signalled() {
    let mut post: Post<usize> = Post::new();
    post.push_unheard(0, CH, 1536, &[None]);
    assert!(!post.seen());
    post.push_unheard(1, CH, 1536, &[Some(Transient { loc: 700, len: 0 })]);
    assert!(post.seen());
    assert_eq!(post.buffered(), 0);
}

/// Frames that wait when the layout changes come out first, in their order
/// and with their own channels and samples, and those after them as from a
/// buffer that begins there, whether anybody listens or not and whether or
/// not the number of channels changes with the layout.
#[test]
fn r18_p1_a_change_of_layout_lets_the_waiting_frames_out() {
    for (heard, channels) in [(true, 2), (true, 1), (false, 2), (false, 1)] {
        let what = format!("heard {heard}, {channels} channels");
        let mut post: Post<usize> = Post::new();
        let push = |post: &mut Post<usize>, frame: usize, channels: usize| {
            if heard {
                // far ahead: the transient of the frame before the change
                // is not one of the frames after it
                let transient = (frame == 3).then_some(Transient { loc: 1536, len: 0 });
                let pcm = vec![vec![frame as f32; 256]; channels];
                post.push(frame, &pcm, &[transient]);
            } else {
                post.push_unheard(frame, channels, 256, &[]);
            }
        };
        for frame in 0..4 {
            push(&mut post, frame, 1);
            assert!(post.pop(false).is_none(), "{what}: frame {frame}");
        }
        post.settle();
        assert!(!post.is_empty(), "{what}");
        // one in, one out, as the decoder asks for them
        let mut out = Vec::new();
        for frame in 4..16 {
            push(&mut post, frame, channels);
            out.push(post.pop(false).expect("a frame for a frame"));
        }
        out.extend(std::iter::from_fn(|| post.pop(true)));
        assert!(post.is_empty(), "{what}");
        assert_eq!(out.len(), 16, "{what}");
        for (n, (frame, pcm)) in out.into_iter().enumerate() {
            assert_eq!(frame, n, "{what}");
            let samples = if heard {
                vec![n as f32; 256]
            } else {
                Vec::new()
            };
            let count = if n < 4 { 1 } else { channels };
            assert_eq!(pcm, vec![samples; count], "{what}: frame {n}");
        }
    }
}

/// Frames a change of layout made final stay when the next frame starts the
/// buffer over, by its channels or by being of the other kind. Only
/// [`Post::reset`] drops them.
#[test]
fn r18_p1_a_buffer_that_starts_over_keeps_the_settled_frames() {
    let one = |channels: usize| vec![vec![1.0; 256]; channels];
    for heard in [true, false] {
        let mut post: Post<usize> = Post::new();
        post.push(0, &one(1), &[]);
        post.settle();
        if heard {
            post.push(1, &one(2), &[]);
        } else {
            post.push_unheard(1, 1, 256, &[]);
        }
        let out: Vec<_> = std::iter::from_fn(|| post.pop(true)).collect();
        assert_eq!(out.len(), 2, "heard {heard}");
        assert_eq!(out[0], (0, one(1)), "heard {heard}");
        assert_eq!(out[1].0, 1, "heard {heard}");
    }
    let mut post: Post<usize> = Post::new();
    post.push(0, &one(1), &[]);
    post.settle();
    post.reset();
    assert!(post.is_empty());
    assert!(post.pop(true).is_none());
}
