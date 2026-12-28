//! An E-AC-3 syncframe whose header does not read keeps its place in the
//! programme where its body, or its place among the frames around it, proves
//! that it is one. The measure is the same stream with nothing but the
//! checksum of those frames wrong, whose bodies the decoder withholds: the
//! two decodes are the same to the byte.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use oadec_eac3::frame::{CRC16, crc_ok};
use oadec_eac3::{FrameHeader, StreamType, Syntax};

const STEREO: &str = "../oadec-eac3/tests/fixtures/eac3-20-coupled.ec3";
const SEVEN_ONE: &str = "../oadec-eac3/tests/fixtures/eac3-71-tones.ec3";
const JOC: &str = "tests/fixtures/authored-scene.ec3";
const JOC_ON_AC3: &str = "../oadec-eac3/tests/fixtures/joc-512-tones.ec3";
const AC3: &str = "../oadec-eac3/tests/fixtures/ac3-20-coupled.ac3";

fn fixture(name: &str) -> Vec<u8> {
    std::fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join(name)).unwrap()
}

/// The syncframes of a sound stream.
fn frames(name: &str) -> Vec<Vec<u8>> {
    let bytes = fixture(name);
    let mut rest = bytes.as_slice();
    let mut frames = Vec::new();
    while !rest.is_empty() {
        let h = FrameHeader::parse(rest).unwrap();
        let (frame, after) = rest.split_at(h.frame_bytes);
        assert!(crc_ok(frame, &h));
        frames.push(frame.to_vec());
        rest = after;
    }
    frames
}

fn temp(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("oadec-lost-frames-{}-{tag}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn run(args: &[&str], pipe: Option<&[u8]>) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_oadec"))
        .args(args)
        .stdin(if pipe.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    std::thread::scope(|scope| {
        if let Some(bytes) = pipe {
            let mut input = child.stdin.take().unwrap();
            scope.spawn(move || input.write_all(bytes));
        }
        child.wait_with_output().unwrap()
    })
}

/// What one decode gave: the channels, the exit code and what was said.
type Decode = (Vec<u8>, Option<i32>, String);

/// The channels of a stream decoded from a file and from a pipe.
fn both(dir: &Path, stream: &[u8], extra: &[&str]) -> [Decode; 2] {
    let (input, output) = (dir.join("in.ec3"), dir.join("out.pcm"));
    std::fs::write(&input, stream).unwrap();
    let _ = std::fs::remove_file(&output);
    let tail = [&["--format", "pcm"], extra].concat();
    let (from, to) = (input.to_str().unwrap(), output.to_str().unwrap());
    let file = run(&[&["decode", from, "-o", to], &tail[..]].concat(), None);
    let pipe = run(
        &[&["decode", "-", "-o", "-"], &tail[..]].concat(),
        Some(stream),
    );
    let said = |o: &Output| String::from_utf8_lossy(&o.stderr).into_owned();
    let written = std::fs::read(&output).unwrap_or_default();
    [
        (written, file.status.code(), said(&file)),
        (pipe.stdout.clone(), pipe.status.code(), said(&pipe)),
    ]
}

/// [`both`] where the two are one, as they are wherever the channels of the
/// programme stay what they are.
fn pcm(dir: &Path, stream: &[u8], extra: &[&str]) -> Decode {
    let [file, pipe] = both(dir, stream, extra);
    assert_eq!(pipe.1, file.1, "{}", file.2);
    assert!(pipe.0 == file.0, "a pipe decodes as its file: {}", file.2);
    file
}

/// `frames` with the checksum word of those at `lost` wrong.
fn failing(frames: &[Vec<u8>], lost: &[usize]) -> Vec<u8> {
    let mut frames = frames.to_vec();
    for &i in lost {
        *frames[i].last_mut().unwrap() ^= 1;
    }
    frames.concat()
}

/// `frames` with the headers of those at `lost` changed.
fn changed(frames: &[Vec<u8>], lost: &[usize], change: impl Fn(&mut [u8])) -> Vec<u8> {
    let mut frames = frames.to_vec();
    for &i in lost {
        change(&mut frames[i]);
    }
    frames.concat()
}

type Change = (&'static str, fn(&mut [u8]));

/// What makes a header one that does not read, or that says another size.
const CHANGES: [Change; 9] = [
    ("reserved strmtyp", |f| f[2] |= 0xC0),
    ("one bit of the sync word", |f| f[1] ^= 0x10),
    ("the sync word", |f| f[..2].fill(0)),
    ("frmsiz one bit up", |f| f[3] ^= 0x02),
    ("frmsiz the largest", |f| {
        f[2] |= 7;
        f[3] = 0xFF;
    }),
    ("frmsiz the smallest", |f| {
        f[2] &= !7;
        f[3] = 0;
    }),
    ("reserved fscod2", |f| f[4] |= 0xF0),
    ("bsid of AC-3", |f| f[5] = (f[5] & 7) | (6 << 3)),
    ("eight bytes", |f| {
        f[..8].copy_from_slice(&[0x5A, 0x13, 0xC8, 0x77, 0x0B, 0x91, 0x3E, 0x64]);
    }),
];

#[test]
fn a_frame_whose_header_does_not_read_is_a_frame_whose_checksum_fails() {
    let dir = temp("headers");
    for (name, places) in [
        (STEREO, &[&[31][..], &[31, 32, 33, 34, 35]][..]),
        // the core, the dependent, both, and five groups of both
        (SEVEN_ONE, &[&[20], &[21], &[20, 21]]),
        (SEVEN_ONE, &[&[20, 21, 22, 23, 24, 25, 26, 27, 28, 29]]),
        (SEVEN_ONE, &[&[21, 23, 25]]),
        (JOC, &[&[30], &[30, 31, 32]]),
        // the second frame of the stream, once the first unit is whole
        (JOC, &[&[1]]),
        // the dependent frames of an AC-3 core
        (JOC_ON_AC3, &[&[25], &[25, 27, 29]]),
    ] {
        let frames = frames(name);
        for lost in places {
            let (expected, code, _) = pcm(&dir, &failing(&frames, lost), &[]);
            assert_eq!(code, Some(7));
            for (what, change) in CHANGES {
                // the sync word of the second frame is what makes the first
                // one whole
                if lost == &[1]
                    && matches!(
                        what,
                        "one bit of the sync word" | "the sync word" | "eight bytes"
                    )
                {
                    continue;
                }
                let case = format!("{name}, {what}, {lost:?}");
                let (actual, code, said) = pcm(&dir, &changed(&frames, lost, change), &[]);
                assert_eq!(actual.len(), expected.len(), "{case}: {said}");
                assert!(actual == expected, "{case}: {said}");
                assert_eq!(code, Some(7), "{case}: {said}");
            }
        }
    }
    std::fs::remove_dir_all(dir).unwrap();
}

/// A frame size of twice the frame ends at a sync word, so nothing is
/// refused: the frame is taken with the sound one behind it inside.
#[test]
fn a_size_that_takes_in_the_next_frame_gives_it_back() {
    let dir = temp("swallow");
    let frames = frames(STEREO);
    let double = |f: &mut [u8]| f[2] |= 1;
    for lost in [&[31][..], &[31, 32], &[40, 42, 44]] {
        let stream = changed(&frames, lost, double);
        let at: usize = frames[..lost[0]].iter().map(Vec::len).sum();
        let h = FrameHeader::parse(&stream[at..]).unwrap();
        assert_eq!(h.frame_bytes, 2 * frames[lost[0]].len());
        let (expected, ..) = pcm(&dir, &failing(&frames, lost), &[]);
        let (actual, code, said) = pcm(&dir, &stream, &[]);
        assert!(actual == expected, "{lost:?}: {said}");
        assert_eq!(code, Some(7));
    }
    // past the end of the stream, which took every frame to the end with it
    for back in 2..8 {
        let lost = [frames.len() - back];
        let stream = changed(&frames, &lost, CHANGES[4].1);
        let (expected, ..) = pcm(&dir, &failing(&frames, &lost), &[]);
        let (actual, _, said) = pcm(&dir, &stream, &[]);
        assert!(actual == expected, "{back} from the end: {said}");
    }
    std::fs::remove_dir_all(dir).unwrap();
}

/// Bytes overwritten from the middle of one frame to the middle of another
/// leave no body to prove a frame by. In a stream of E-AC-3 frames whose
/// sizes stand, the frames between are told by their sizes.
#[test]
fn overwritten_frames_are_told_by_the_sizes_of_a_steady_stream() {
    let dir = temp("burst");
    for (name, first, last) in [(STEREO, 20, 40), (SEVEN_ONE, 21, 30), (JOC, 20, 28)] {
        let frames = frames(name);
        let start = |i: usize| frames[..i].iter().map(Vec::len).sum::<usize>();
        let from = start(first) + frames[first].len() / 3;
        let to = start(last) + frames[last].len() / 2;
        let lost: Vec<usize> = (first..=last).collect();
        let (expected, ..) = pcm(&dir, &failing(&frames, &lost), &[]);
        for noise in [false, true] {
            let mut stream = frames.concat();
            let mut state = 0x2545_F491_4F6C_DD1Du64;
            for b in &mut stream[from..to] {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                *b = if noise { state as u8 } else { 0 };
            }
            let (actual, code, said) = pcm(&dir, &stream, &[]);
            assert_eq!(actual.len(), expected.len(), "{name}: {said}");
            assert!(actual == expected, "{name}, noise {noise}: {said}");
            assert_eq!(code, Some(7));
        }
    }
    std::fs::remove_dir_all(dir).unwrap();
}

/// On an AC-3 core the dependent whose sync word and body are both damaged is
/// told by the two cores around it, so that a pipe does not end at a core
/// that seems to stand alone. Anything less than that proves nothing.
#[test]
fn a_dependent_of_an_ac3_core_is_told_by_the_cores_around_it() {
    let dir = temp("ac3-core");
    let frames = frames(JOC_ON_AC3);
    let damage = |f: &mut [u8]| {
        f[0] ^= 1;
        f[300] ^= 1;
    };
    let unit = pcm(&dir, &frames.concat(), &[]).0.len() / (frames.len() / 2);
    for lost in [&[25][..], &[25, 27], &[17, 31]] {
        let (expected, ..) = pcm(&dir, &failing(&frames, lost), &[]);
        assert_eq!(expected.len(), 24 * unit);
        let (actual, code, said) = pcm(&dir, &changed(&frames, lost, damage), &[]);
        assert!(actual == expected, "{lost:?}: {said}");
        assert_eq!(code, Some(7));
    }
    let mut cases = vec![("too early", changed(&frames, &[15], damage))];
    for (case, at) in [("the core before", 24), ("the core behind", 26)] {
        let mut frames = frames.clone();
        damage(&mut frames[25]);
        frames[at][400] ^= 1;
        cases.push((case, frames.concat()));
    }
    let mut other = frames.clone();
    damage(&mut other[25]);
    other[25].pop();
    cases.push(("a byte less", other.concat()));
    other[25].extend([0; 2]);
    cases.push(("a byte more", other.concat()));
    for (case, stream) in cases {
        for (_, code, said) in both(&dir, &stream, &[]) {
            assert!(
                !said.contains("whose header does not read"),
                "{case}: {said}"
            );
            assert_eq!(code, Some(7), "{case}");
        }
    }
    std::fs::remove_dir_all(dir).unwrap();
}

/// Bytes that are no frame are not made into one, and the sound frames on
/// either side of them stay.
#[test]
fn bytes_that_prove_nothing_are_left_out_and_cost_no_sound_frame() {
    let dir = temp("junk");
    for name in [STEREO, SEVEN_ONE, JOC, JOC_ON_AC3] {
        let frames = frames(name);
        let (clean, code, _) = pcm(&dir, &frames.concat(), &[]);
        assert_eq!(code, Some(0));
        let size = frames[20].len();
        let mut lengths = vec![1, 2, 7, 510, size - 2, size - 1, size + 1, size + 2];
        if frames[21].len() != size {
            lengths.push(frames[21].len());
        }
        for n in lengths {
            let junk: Vec<u8> = (0..n).map(|i| (i % 7) as u8 + 1).collect();
            let stream = [frames[..20].concat(), junk, frames[20..].concat()].concat();
            let (actual, code, said) = pcm(&dir, &stream, &[]);
            assert!(actual == clean, "{name}, {n} bytes: {said}");
            assert_eq!(code, Some(7), "{name}, {n} bytes");
        }
        // a frame short of two bytes is no frame, and only it goes
        let mut short = frames.clone();
        short[21].drain(100..102);
        let mut without = frames.clone();
        without.remove(21);
        let expected = both(&dir, &without.concat(), &[]);
        let actual = both(&dir, &short.concat(), &[]);
        for (actual, expected) in actual.iter().zip(&expected) {
            let said = &actual.2;
            assert!(actual.0 == expected.0, "{name}, a short frame: {said}");
            assert_eq!(actual.1, Some(7));
        }
    }
    // eight bytes whose last two are the checksum of the header in front of
    // them are none either
    let frames = frames(STEREO);
    let junk = vec![0, 0, 0, 0, 0, 0, 0xBB, 0x3C];
    let stream = [frames[..20].concat(), junk, frames[20..].concat()].concat();
    let (actual, _, said) = pcm(&dir, &stream, &[]);
    assert!(actual == pcm(&dir, &frames.concat(), &[]).0, "{said}");
    std::fs::remove_dir_all(dir).unwrap();
}

/// A core with no sync word behind it, or whose own header does not read,
/// lacks its dependent by the damage, and is no change of the layout: a pipe
/// goes on, and is as long as the stream. Any other core that stands alone
/// ends it, as ever.
#[test]
fn a_pipe_goes_on_behind_a_core_whose_dependent_is_damaged() {
    let dir = temp("lone-core");
    for name in [SEVEN_ONE, JOC_ON_AC3] {
        let sound = frames(name);
        let clean = pcm(&dir, &sound.concat(), &[]).0;
        let unit = clean.len() / (sound.len() / 2);
        for lost in [&[25][..], &[25, 27], &[7]] {
            let mut frames = sound.clone();
            for &at in lost {
                frames[at][0] = 0;
                frames[at].drain(300..303);
            }
            let (actual, code, said) = pcm(&dir, &frames.concat(), &[]);
            assert_eq!(actual.len(), clean.len(), "{name}, {lost:?}: {said}");
            assert_eq!(code, Some(7));
            let before = (lost[0] / 2) * unit;
            assert!(actual[..before] == clean[..before], "{name}, {lost:?}");
        }
        if name == SEVEN_ONE {
            let mut frames = sound.clone();
            frames[24][0] = 0;
            frames.remove(25);
            let (actual, _, said) = pcm(&dir, &frames.concat(), &[]);
            assert_eq!(actual.len(), clean.len(), "a lost core: {said}");
        }
        let cores = |junk: usize| {
            let mut frames = sound.clone();
            for at in (21..sound.len()).step_by(2) {
                frames[at].clear();
            }
            frames[21] = vec![0; junk];
            let [file, pipe] = both(&dir, &frames.concat(), &[]);
            assert_eq!(file.0.len(), clean.len(), "{name}: {}", file.2);
            pipe.0.len() / unit
        };
        assert_eq!((cores(0), cores(30)), (10, 11), "{name}");
        // a dependent that is new, with damage behind it, waits for the next
        let mut frames = sound.clone();
        for at in (1..20).step_by(2) {
            frames[at].clear();
        }
        frames[22..24].iter_mut().for_each(|f| f.fill(0));
        let [_, pipe] = both(&dir, &frames.concat(), &[]);
        let cores = |frames: &[Vec<u8>]| both(&dir, &frames.concat(), &[])[1].0.len();
        assert_eq!(pipe.0.len() / 11, cores(&frames[..20]) / 10, "{name}");
    }
    std::fs::remove_dir_all(dir).unwrap();
}

/// Without a whole access unit there is nothing to tell a frame by, and what
/// was decoded before is decoded still.
#[test]
fn the_first_access_unit_is_taken_as_it_was() {
    let dir = temp("first");
    let old = ["--on-crc-error", "decode"];
    for name in [SEVEN_ONE, JOC_ON_AC3] {
        let frames = frames(name);
        for (what, change) in CHANGES {
            let stream = changed(&frames, &[1], change);
            // a size that ends at a sync word is taken with its checksum
            // failing, which is where the two policies part
            let at = frames[0].len();
            if FrameHeader::parse(&stream[at..])
                .is_ok_and(|h| stream[at + h.frame_bytes..].starts_with(&[0x0B, 0x77]))
            {
                continue;
            }
            let actual = both(&dir, &stream, &[]).map(|d| d.0);
            let expected = both(&dir, &stream, &old).map(|d| d.0);
            assert!(actual == expected, "{name}, {what}");
        }
    }
    // a first frame whose sync word is gone is passed over like any bytes
    // before a frame, and the stream begins with the next one
    let mut stream = fixture(STEREO);
    let first = FrameHeader::parse(&stream).unwrap().frame_bytes;
    let next = pcm(&dir, &stream[first..], &[]).0;
    stream[0] ^= 1;
    let (actual, code, _) = pcm(&dir, &stream, &[]);
    assert!(actual == next && code == Some(7), "{code:?}");
    std::fs::remove_dir_all(dir).unwrap();
}

/// A stream of AC-3 alone, and every stream under the other policy, is cut
/// into frames as it was: the sound frame in front of other bytes goes with
/// them.
#[test]
fn ac3_and_the_other_policy_are_cut_as_they_were() {
    let dir = temp("as-it-was");
    for (name, extra) in [
        (AC3, &[][..]),
        (AC3, &["--on-crc-error", "decode"]),
        (STEREO, &["--on-crc-error", "decode"]),
        (SEVEN_ONE, &["--on-crc-error", "decode"]),
    ] {
        let frames = frames(name);
        let stream = [frames[..20].concat(), vec![1; 9], frames[20..].concat()].concat();
        let mut without = frames.clone();
        without.remove(19);
        let expected = both(&dir, &without.concat(), extra);
        let actual = both(&dir, &stream, extra);
        for (actual, expected) in actual.iter().zip(&expected) {
            assert!(actual.0 == expected.0, "{name} {extra:?}: {}", actual.2);
            assert_eq!(actual.1, Some(7));
        }
    }
    std::fs::remove_dir_all(dir).unwrap();
}

/// A header that does not read is not a checksum that fails: the report
/// counts the frame as a sync error of its size, once.
#[test]
fn the_report_keeps_a_lost_header_apart_from_a_failed_checksum() {
    let dir = temp("report");
    let frames = frames(SEVEN_ONE);
    for (what, change) in CHANGES {
        let stream = changed(&frames, &[21, 30], change);
        let (_, code, said) = pcm(&dir, &stream, &[]);
        assert_eq!(code, Some(7));
        let skipped = frames[21].len() + frames[30].len();
        assert!(said.contains("2 sync errors"), "{what}: {said}");
        assert!(
            said.contains(&format!("{skipped} bytes skipped")),
            "{what}: {said}"
        );
        assert!(
            said.contains("2 E-AC-3 syncframes concealed whose header does not read"),
            "{what}: {said}"
        );
        assert!(!said.contains("CRC failure"), "{what}: {said}");
        assert!(said.contains("contains concealed syncframes"), "{what}");
    }
    std::fs::remove_dir_all(dir).unwrap();
}

/// The objects of a JOC stream keep their place, and no metadata comes of a
/// frame that is not read.
#[test]
fn the_object_outputs_keep_their_place() {
    let dir = temp("objects");
    let output = |stream: &[u8], extra: &[&str], ext: &[&str]| -> Vec<Vec<u8>> {
        let input = dir.join("in.ec3");
        std::fs::write(&input, stream).unwrap();
        let base = dir.join("out");
        let to = if ext.is_empty() {
            dir.join("out.wav")
        } else {
            base
        };
        let result = run(
            &[
                &[
                    "decode",
                    input.to_str().unwrap(),
                    "-o",
                    to.to_str().unwrap(),
                ],
                extra,
            ]
            .concat(),
            None,
        );
        let said = String::from_utf8_lossy(&result.stderr);
        assert_eq!(result.status.code(), Some(7), "{said}");
        if ext.is_empty() {
            return vec![std::fs::read(&to).unwrap()];
        }
        ext.iter()
            .map(|e| std::fs::read(dir.join(format!("out.{e}"))).unwrap())
            .collect()
    };
    for (name, lost) in [(JOC, &[30, 31][..]), (JOC_ON_AC3, &[25])] {
        let frames = frames(name);
        for (extra, ext) in [
            (&["--render", "7.1.4"][..], &[][..]),
            (&["--format", "damf"], &["atmos.audio", "atmos.metadata"]),
        ] {
            let expected = output(&failing(&frames, lost), extra, ext);
            for (what, change) in CHANGES {
                let actual = output(&changed(&frames, lost, change), extra, ext);
                assert!(actual == expected, "{name}, {what}, {extra:?}");
            }
        }
    }
    std::fs::remove_dir_all(dir).unwrap();
}

/// The bytes of a lost frame are among those of the stream once.
#[test]
fn an_object_report_counts_the_bytes_of_a_lost_frame_once() {
    let dir = temp("object-bytes");
    let frames = frames(JOC);
    let sound = frames.concat();
    for (what, change) in CHANGES {
        let stream = changed(&frames, &[30, 31], change);
        let (input, output) = (dir.join("in.ec3"), dir.join("out"));
        std::fs::write(&input, &stream).unwrap();
        let result = run(
            &[
                "decode",
                input.to_str().unwrap(),
                "--format",
                "damf",
                "--json",
                "-o",
                output.to_str().unwrap(),
            ],
            None,
        );
        assert_eq!(result.status.code(), Some(7), "{what}");
        let report: serde_json::Value = serde_json::from_slice(&result.stdout).unwrap();
        assert_eq!(report["bytes"], sound.len(), "{what}");
    }
    std::fs::remove_dir_all(dir).unwrap();
}

/// Where no object programme comes, both kinds of concealed frames are
/// counted.
#[test]
fn a_stream_without_objects_counts_the_lost_frames_too() {
    let dir = temp("no-objects");
    let mut frames = frames(STEREO);
    frames[0][400] ^= 1;
    frames[5][0] = 0;
    let input = dir.join("in.ec3");
    std::fs::write(&input, frames.concat()).unwrap();
    let (from, to) = (input.to_str().unwrap(), dir.join("out"));
    let args = [
        "decode",
        from,
        "--format",
        "damf",
        "-o",
        to.to_str().unwrap(),
    ];
    let result = run(&args, None);
    let said = String::from_utf8_lossy(&result.stderr);
    assert!(said.contains(" 2 syncframes concealed)"), "{said}");
    std::fs::remove_dir_all(dir).unwrap();
}

/// Of two programmes each keeps its own place.
#[test]
fn a_lost_frame_is_of_the_programme_its_place_says() {
    let dir = temp("programmes");
    let one = frames(SEVEN_ONE);
    // the same groups as programme 1: only the identity and the checksum of
    // the independent frames differ
    let two: Vec<Vec<u8>> = one
        .chunks(2)
        .flat_map(|group| {
            let mut core = group[0].clone();
            core[2] |= 1 << 3;
            oadec_eac3::repair::fix_crcs(&mut core).unwrap();
            [group[0].clone(), group[1].clone(), core, group[1].clone()]
        })
        .collect();
    let programmes = |stream: &[u8]| -> [Vec<u8>; 2] {
        let to = dir.join("all.pcm");
        let result = run(
            &[
                "decode",
                "-",
                "--format",
                "pcm",
                "--programme",
                "all",
                "-o",
                to.to_str().unwrap(),
            ],
            Some(stream),
        );
        let said = String::from_utf8_lossy(&result.stderr);
        assert_eq!(result.status.code(), Some(7), "{said}");
        [0, 1].map(|n| std::fs::read(dir.join(format!("all.g{n}.pcm"))).unwrap())
    };
    for at in 40..44 {
        let h = FrameHeader::parse(&two[at]).unwrap();
        assert_eq!(h.syntax, Syntax::Eac3);
        assert_eq!(h.stream_type == StreamType::Dependent, at % 2 == 1);
        let expected = programmes(&failing(&two, &[at]));
        for (what, change) in CHANGES {
            let actual = programmes(&changed(&two, &[at], change));
            assert!(actual == expected, "frame {at}, {what}");
        }
    }
    std::fs::remove_dir_all(dir).unwrap();
}

/// A sync word in front of zeros reads as a frame of AC-3 of two channels
/// whose checksums hold. A frame overwritten from behind its sync word is a
/// lost one, and such bytes between two frames are none.
#[test]
fn a_sync_word_in_front_of_zeros_is_no_frame() {
    let dir = temp("zeros");
    let zeros = [vec![0x0B, 0x77], vec![0; 198]].concat();
    for (name, lost) in [
        (STEREO, &[20][..]),
        (SEVEN_ONE, &[20, 21]),
        (JOC, &[20]),
        (JOC_ON_AC3, &[25]),
    ] {
        let frames = frames(name);
        for &at in lost {
            let (expected, ..) = pcm(&dir, &failing(&frames, &[at]), &[]);
            let stream = changed(&frames, &[at], |f| f[2..].fill(0));
            let (actual, code, said) = pcm(&dir, &stream, &[]);
            assert!(actual == expected, "{name}, {at}: {said}");
            assert_eq!(code, Some(7));
        }
        let (clean, ..) = pcm(&dir, &frames.concat(), &[]);
        for n in [1, 5000] {
            let stream = [
                frames[..20].concat(),
                zeros.repeat(n),
                frames[20..].concat(),
            ]
            .concat();
            let (actual, code, said) = pcm(&dir, &stream, &[]);
            assert!(actual == clean, "{name}, {n} times: {said}");
            assert_eq!(code, Some(7));
        }
    }
    // a core of AC-3 is lost as it is with its sync word
    let frames = frames(JOC_ON_AC3);
    let whole = changed(&frames, &[24], |f| f.fill(0));
    let behind = changed(&frames, &[24], |f| f[2..].fill(0));
    let [whole, behind] = [whole, behind].map(|stream| both(&dir, &stream, &[]));
    for (actual, expected) in behind.iter().zip(&whole) {
        assert!(actual.0 == expected.0, "{}", actual.2);
        assert_eq!(actual.1, Some(7));
    }
    std::fs::remove_dir_all(dir).unwrap();
}

/// Makes the checksum of an E-AC-3 frame hold.
fn seal(frame: &mut [u8]) {
    let end = frame.len() - 2;
    frame[end..].fill(0);
    let sum = CRC16.update_bytes(0, &frame[2..]);
    frame[end..].copy_from_slice(&sum.to_be_bytes());
    assert!(crc_ok(frame, &FrameHeader::parse(frame).unwrap()));
}

/// Damage beside a change of the channels does not hide it: a pipe ends at
/// the first core of another layout, and at a dependent of other channels.
#[test]
fn a_pipe_ends_at_a_change_of_the_layout_with_damage_beside_it() {
    let dir = temp("change");
    // a core with the substreams of the one before it, and one with fewer
    for (before, units) in [(JOC, 10), (SEVEN_ONE, 20)] {
        let (before, behind) = (frames(before), frames(STEREO));
        let expected = pcm(&dir, &before[..units].concat(), &[]).0.len();
        for damaged in [&[][..], &[0], &[3], &(0..20).collect::<Vec<_>>()] {
            let mut frames = [&before[..units], &behind[..20]].concat();
            for at in damaged {
                frames[units + at].extend([0x55; 30]);
            }
            let [_, pipe] = both(&dir, &frames.concat(), &[]);
            assert_eq!(pipe.0.len(), expected, "{damaged:?}: {}", pipe.2);
            assert_eq!(pipe.1, Some(7));
        }
    }
    let mut frames = frames(SEVEN_ONE);
    let expected = pcm(&dir, &frames[..20].concat(), &[]).0.len();
    for at in (21..frames.len()).step_by(2) {
        // the map of the two channels behind the core is that of two others
        let bits = |f: &[u8], at: usize| f[at / 8] >> (7 - at % 8) & 1;
        let frame = &mut frames[at];
        let map = 45 + 5 + 1 + 8 * usize::from(bits(frame, 50)) + 1;
        let set = (0..16).filter(|i| bits(frame, map + i) == 1);
        let set: Vec<usize> = set.collect();
        assert_eq!(set, [3, 4, 6], "the sides, and the pair of the rears");
        for i in [6, 9] {
            frame[(map + i) / 8] ^= 1 << (7 - (map + i) % 8);
        }
        seal(frame);
        frame.extend([0x55; 30]);
    }
    let [_, pipe] = both(&dir, &frames.concat(), &[]);
    assert_eq!(pipe.0.len(), expected, "other channels: {}", pipe.2);
    std::fs::remove_dir_all(dir).unwrap();
}

/// A core that ends where a read of the stream does lacks its dependent by
/// the damage behind it as any other: a pipe goes on.
#[test]
fn a_pipe_goes_on_where_a_read_ends_in_front_of_the_damage() {
    let dir = temp("read");
    let sound = frames(SEVEN_ONE);
    // frames of 4096 and 2048 bytes: the 683rd core ends at 4 MiB
    let long = |frame: &[u8], size: usize| {
        let mut frame = [frame, &vec![0; size - frame.len()]].concat();
        let words = size / 2 - 1;
        frame[2] = (frame[2] & !7) | (words >> 8) as u8;
        frame[3] = words as u8;
        seal(&mut frame);
        frame
    };
    let mut frames: Vec<Vec<u8>> = (0..1400)
        .map(|i| long(&sound[i % sound.len()], [4096, 2048][i % 2]))
        .collect();
    let lost = 2 * 682 + 1;
    let at: usize = frames[..lost].iter().map(Vec::len).sum();
    assert_eq!(at, 4 << 20);
    frames[lost][0] = 0;
    frames[lost].drain(300..303);
    let (actual, code, said) = pcm(&dir, &frames.concat(), &[]);
    assert_eq!(actual.len(), 700 * 1536 * 8 * 4, "{said}");
    assert_eq!(code, Some(7));
    std::fs::remove_dir_all(dir).unwrap();
}
