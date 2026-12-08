//! The object outputs of a TrueHD stream whose major sync and first Object
//! Audio Metadata place the elements in other columns.
//!
//! The audio of an object output is laid out as the major sync says, a
//! column an element, and the metadata finds its element by id. Where an
//! element moves from one column to another between the two, the metadata
//! of an element would be written for the audio of another: DAMF and ADM
//! refuse the stream before anything is written. Where they agree column for
//! column, the output is what it was.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join(name)
}

fn oadec(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_oadec"))
        .args(args)
        .output()
        .expect("run oadec")
}

/// `oadec` with `bytes` on its standard input, as `cat file | oadec ...`.
fn oadec_piped(args: &[&str], bytes: &[u8]) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_oadec"))
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("run oadec");
    let mut stdin = child.stdin.take().expect("a pipe");
    let bytes = bytes.to_vec();
    // a run refused early closes the pipe before it is all written
    let writer = std::thread::spawn(move || {
        let _ = stdin.write_all(&bytes);
    });
    let out = child.wait_with_output().expect("waited");
    writer.join().expect("the writer ended");
    out
}

fn stderr(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

fn temp(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("oadec-cli-columns-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// The CRC-16 of a TrueHD major sync (polynomial 0x002D), as
/// `tools/thd_patch_major_sync.py` computes it.
fn major_sync_crc(data: &[u8]) -> u16 {
    let entry = |i: u16| {
        let mut c = i << 8;
        for _ in 0..8 {
            c = if c & 0x8000 != 0 {
                (c << 1) ^ 0x002D
            } else {
                c << 1
            };
        }
        c
    };
    data.iter()
        .fold(0u16, |c, &b| entry(c >> 8) ^ (c << 8) ^ u16::from(b))
}

/// `stream` with bit `bit` (counted from the format sync) of every major
/// sync set to `value`, and its CRC mended.
fn with_major_sync_bit(stream: &[u8], bit: usize, value: bool) -> Vec<u8> {
    let mut d = stream.to_vec();
    let mut patched = 0;
    let mut from = 0;
    while let Some(at) = d[from..]
        .windows(4)
        .position(|w| w == [0xF8, 0x72, 0x6F, 0xBA])
        .map(|p| p + from)
    {
        from = at + 1;
        let crc_at = (24..80).step_by(2).find(|&k| {
            at + k + 2 <= d.len()
                && major_sync_crc(&d[at..at + k]) == u16::from_be_bytes([d[at + k], d[at + k + 1]])
        });
        let Some(k) = crc_at else { continue };
        let (byte, mask) = (at + bit / 8, 0x80u8 >> (bit % 8));
        if value {
            d[byte] |= mask;
        } else {
            d[byte] &= !mask;
        }
        let crc = major_sync_crc(&d[at..at + k]);
        d[at + k..at + k + 2].copy_from_slice(&crc.to_be_bytes());
        patched += 1;
    }
    assert!(patched > 0, "no major sync");
    d
}

/// The files of a directory.
fn files(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

/// Bit 229 of the major sync says the 16-channel presentation has no LFE:
/// its objects begin at column 0, where the metadata has the LFE. DAMF and
/// ADM refuse the stream, saying where the two part, and write nothing.
#[test]
fn an_element_that_moves_to_another_column_is_refused() {
    let dir = temp("moved");
    let stream = std::fs::read(fixture("authored-scene.mlp")).unwrap();
    let input = dir.join("moved.mlp");
    std::fs::write(&input, with_major_sync_bit(&stream, 229, false)).unwrap();
    let out = dir.join("out");
    std::fs::create_dir_all(&out).unwrap();
    for (format, name) in [("damf", "d"), ("adm", "a")] {
        let o = oadec(&[
            "decode",
            input.to_str().unwrap(),
            "--format",
            format,
            "-o",
            out.join(name).to_str().unwrap(),
        ]);
        let said = stderr(&o);
        assert_eq!(o.status.code(), Some(2), "{format}: {said}");
        assert!(
            said.contains(
                "the major sync puts object 10 in column 0 of the audio and the first Object \
                 Audio Metadata puts bed channel LFE there (12 elements and 12); the metadata \
                 of an element would be written for the audio of another, so nothing is written"
            ),
            "{format}: {said}"
        );
        // refused by the pass ahead, before the decode met a unit
        assert!(!said.contains("warning: access unit"), "{format}: {said}");
        assert_eq!(files(&out), Vec::<String>::new(), "{format}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// The events of an element `text` holds in a DAMF metadata file, by id.
fn damf_events(text: &str) -> Vec<(u32, String)> {
    let mut events: Vec<(u32, String)> = Vec::new();
    for line in text.lines() {
        if let Some(id) = line.strip_prefix("  - ID: ") {
            events.push((id.parse().unwrap(), String::new()));
        } else if line.starts_with("    ")
            && let Some((_, body)) = events.last_mut()
        {
            body.push_str(line);
            body.push('\n');
        }
    }
    events
}

/// A major sync of an object fewer than its metadata (bit 227) has no
/// column for the metadata's last object, id 20: its events are counted and
/// left out of DAMF and ADM, as a render leaves them out, and the run says
/// how many. Every other event is written as from the stream as it is.
#[test]
fn events_of_an_element_the_audio_has_no_column_of_are_left_out() {
    let dir = temp("left-out");
    let stream = std::fs::read(fixture("authored-scene.mlp")).unwrap();
    let fewer = dir.join("fewer.mlp");
    std::fs::write(&fewer, with_major_sync_bit(&stream, 227, false)).unwrap();
    let line = "warning: 2 events of elements the programme of the audio does not have (id 20) \
                were left out: no column of the audio is theirs";
    let mut metadata = Vec::new();
    for (input, tag) in [(fixture("authored-scene.mlp"), "same"), (fewer, "fewer")] {
        for format in ["damf", "adm"] {
            let base = dir.join(format!("{tag}-{format}"));
            let o = oadec(&[
                "decode",
                input.to_str().unwrap(),
                "--format",
                format,
                "-o",
                base.to_str().unwrap(),
            ]);
            let said = stderr(&o);
            assert_eq!(o.status.code(), Some(0), "{tag} {format}: {said}");
            assert_eq!(
                said.contains(line),
                tag == "fewer",
                "{tag} {format}: {said}"
            );
            assert!(
                !said.contains("were left out") || tag == "fewer",
                "{tag} {format}: {said}"
            );
        }
        let text = std::fs::read_to_string(dir.join(format!("{tag}-damf.atmos.metadata"))).unwrap();
        metadata.push(damf_events(&text));
    }
    let (same, fewer) = (&metadata[0], &metadata[1]);
    assert_eq!(same.iter().filter(|(id, _)| *id == 20).count(), 2);
    let expected: Vec<_> = same.iter().filter(|(id, _)| *id != 20).cloned().collect();
    assert_eq!(fewer, &expected);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Where the two agree column for column, the object outputs are written as
/// before: the stream as it is, and one whose major sync says an object
/// fewer than its metadata (bit 227, the last of the channel count), whose
/// difference is said as it was.
#[test]
fn programmes_that_agree_column_for_column_are_written() {
    let dir = temp("agree");
    let stream = std::fs::read(fixture("authored-scene.mlp")).unwrap();
    let fewer = dir.join("fewer.mlp");
    std::fs::write(&fewer, with_major_sync_bit(&stream, 227, false)).unwrap();
    for (input, tag) in [(fixture("authored-scene.mlp"), "same"), (fewer, "fewer")] {
        for format in ["damf", "adm"] {
            let base = dir.join(format!("{tag}-{format}"));
            let o = oadec(&[
                "decode",
                input.to_str().unwrap(),
                "--format",
                format,
                "-o",
                base.to_str().unwrap(),
            ]);
            let said = stderr(&o);
            assert_eq!(o.status.code(), Some(0), "{tag} {format}: {said}");
            assert_eq!(
                said.contains(
                    "the OAMD program (1 bed channels, 11 objects) differs from the major sync \
                     (1 bed channels, 10 objects)"
                ),
                tag == "fewer",
                "{tag} {format}: {said}"
            );
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// The access units of `stream`: where each starts, where its extra data
/// starts (the end of its last segment) and where it ends.
fn units(stream: &[u8]) -> Vec<(usize, usize, usize)> {
    let mut x = oadec_truehd::Extractor::new();
    x.push(stream);
    let mut found = Vec::new();
    while let Some(u) = x.next_unit().unwrap() {
        found.push(u);
    }
    found.extend(x.finish().unwrap().0);
    let mut config = None;
    found
        .iter()
        .map(|u| {
            let (au, cfg) = oadec_truehd::AccessUnit::parse(&u.bytes, config.as_ref()).unwrap();
            config = Some(cfg);
            let at = usize::try_from(u.offset).unwrap();
            (at, at + au.segments_end(), at + u.bytes.len())
        })
        .collect()
}

/// `stream` with the extra data of its first `n` access units, where the
/// Object Audio Metadata rides, made padding: those units carry none.
fn without_metadata_before(stream: &[u8], n: usize) -> Vec<u8> {
    let mut d = stream.to_vec();
    for &(_, extra, end) in units(stream).iter().take(n) {
        d[extra..end].fill(0);
    }
    d
}

/// The index of the first access unit at or after `from` that opens with a
/// major sync.
fn major_sync_at_or_after(stream: &[u8], from: usize) -> usize {
    units(stream)
        .iter()
        .enumerate()
        .skip(from)
        .find(|(_, (at, _, _))| stream[*at + 4..*at + 8] == [0xF8, 0x72, 0x6F, 0xBA])
        .map(|(i, _)| i)
        .unwrap()
}

/// A stream that changes the assignment of its sixteen channels part way,
/// before its first Object Audio Metadata: its major syncs say no LFE up to
/// access unit `c`, and the payloads, which have one, come only from there.
/// The decode stops at `c` (exit 7) as at every change of the channels; the
/// pass that reads the first payload ahead stops there too, and does not
/// judge the payload after the change against the major sync before it.
#[test]
fn the_first_payload_after_a_change_of_the_channels_is_not_judged() {
    let dir = temp("changed");
    let stream = std::fs::read(fixture("authored-scene.mlp")).unwrap();
    let c = major_sync_at_or_after(&stream, 600);
    let at = units(&stream)[c].0;
    let mut changed = with_major_sync_bit(&stream[..at], 229, false);
    changed.extend_from_slice(&stream[at..]);
    let changed = without_metadata_before(&changed, c);
    let input = dir.join("changed.mlp");
    std::fs::write(&input, &changed).unwrap();
    for format in ["damf", "adm"] {
        let o = oadec(&[
            "decode",
            input.to_str().unwrap(),
            "--format",
            format,
            "-o",
            dir.join(format).to_str().unwrap(),
        ]);
        let said = stderr(&o);
        assert_eq!(o.status.code(), Some(7), "{format}: {said}");
        assert!(
            said.contains(&format!("stopped at access unit {c} ")),
            "{format}: {said}"
        );
        assert!(
            !said.contains("of the audio and the first"),
            "{format}: {said}"
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// `payload` with one bit turned that leaves it parsing, of the same
/// programme, and not whole (an element whose declared size is not its
/// own, as encoders write some): the bit, counted from the payload's start.
fn bit_that_breaks_the_size(payload: &[u8]) -> Option<usize> {
    let whole = oadec_emdf::oamd::Oamd::parse(payload).unwrap();
    (0..payload.len() * 8).find(|&bit| {
        let mut p = payload.to_vec();
        p[bit / 8] ^= 0x80 >> (bit % 8);
        oadec_emdf::oamd::Oamd::parse(&p).is_ok_and(|o| {
            format!("{:?}", o.program) == format!("{:?}", whole.program)
                && o.elements.len() == whole.elements.len()
                && o.elements.iter().any(|e| !e.size_ok)
        })
    })
}

/// The bits of `bytes`, the first bit first.
fn bits(bytes: &[u8]) -> Vec<bool> {
    bytes
        .iter()
        .flat_map(|&b| (0..8).map(move |i| b & (0x80 >> i) != 0))
        .collect()
}

/// `stream` with every Object Audio Metadata payload made one that is not
/// whole ([`bit_that_breaks_the_size`]), the parity of its extra data mended.
fn without_whole_payloads(stream: &[u8]) -> Vec<u8> {
    let mut d = stream.to_vec();
    let mut broken = 0;
    for &(_, extra, end) in &units(stream) {
        // a unit without extra data carries no payload
        let Ok(block) = oadec_truehd::ExtraData::parse(
            &stream[extra..end],
            oadec_truehd::sync::FLAG_EVOLUTION_IN_EXTRA_DATA,
        ) else {
            continue;
        };
        let Some(frame) = block.evolution_frame() else {
            continue;
        };
        let parity_at = extra + 2 + usize::from(block.length_words) * 2 - 1;
        let container = oadec_emdf::container::parse_evolution(frame).unwrap();
        for p in container
            .payloads
            .iter()
            .filter(|p| p.id == oadec_emdf::PAYLOAD_ID_OAMD)
        {
            // a payload need not start on a byte of the frame, which starts
            // after the two header words of the block
            let (frame_bits, payload_bits) = (bits(frame), bits(&p.data));
            let from = (0..=frame_bits.len() - payload_bits.len())
                .find(|&o| frame_bits[o..o + payload_bits.len()] == payload_bits[..])
                .expect("the payload in its frame");
            let bit = bit_that_breaks_the_size(&p.data).expect("a bit that breaks the size");
            let at = (extra + 4) * 8 + from + bit;
            let mask = 0x80u8 >> (at % 8);
            d[at / 8] ^= mask;
            d[parity_at] ^= mask;
            broken += 1;
        }
    }
    assert!(broken > 0);
    d
}

/// The first payload is judged as it is read, whole or not: a stream whose
/// payloads all have an element of another size than declared, and whose
/// major sync moves the elements (bit 229), is refused before anything is
/// written, as one of whole payloads is. It is refused at that payload,
/// from a file and from a pipe, whatever is asked of the whole payload it
/// has none of (round 10, G8c R1): the run says nothing of a warp mode or of
/// trims it would have declared, nor of a hold given up.
#[test]
fn a_first_payload_that_is_not_whole_is_judged_before_anything_is_written() {
    let dir = temp("not-whole");
    let stream = std::fs::read(fixture("authored-scene.mlp")).unwrap();
    let moved = without_whole_payloads(&with_major_sync_bit(&stream, 229, false));
    let input = dir.join("moved.mlp");
    std::fs::write(&input, &moved).unwrap();
    let out = dir.join("out");
    std::fs::create_dir_all(&out).unwrap();
    for format in ["damf", "adm"] {
        let mut asked = vec![Vec::new(), vec!["--warp-mode", "stream"]];
        if format == "damf" {
            asked.push(vec!["--warp-mode", "stream", "--trim-mode", "stream"]);
        }
        for options in &asked {
            for from in [input.to_str().unwrap(), "-"] {
                let target = out.join(format);
                let mut args = vec![
                    "decode",
                    from,
                    "--format",
                    format,
                    "-o",
                    target.to_str().unwrap(),
                ];
                args.extend(options);
                let o = if from == "-" {
                    oadec_piped(&args, &moved)
                } else {
                    oadec(&args)
                };
                let said = stderr(&o);
                assert_eq!(o.status.code(), Some(2), "{args:?}: {said}");
                assert!(
                    said.contains("in column 0 of the audio"),
                    "{args:?}: {said}"
                );
                // refused by the pass ahead, before the decode met a unit
                assert!(!said.contains("warning: access unit"), "{args:?}: {said}");
                assert!(!said.contains("note:"), "{args:?}: {said}");
                assert_eq!(files(&out), Vec::<String>::new(), "{args:?}");
            }
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// The pass that reads the first payload ahead reads one second of access
/// units at most. A stream whose first payload comes later is judged when
/// the decode reaches it: one that moves the elements is refused there and
/// the files begun are taken away, so nothing is left written; one that
/// agrees is written. So for a render as for DAMF and ADM, and for the mono
/// files of a render with `--split-mono`, every one of them, whatever the
/// container (round 10, G8c B1).
#[test]
fn a_first_payload_after_the_first_second_is_judged_where_it_comes() {
    let dir = temp("late");
    let stream = std::fs::read(fixture("authored-scene.mlp")).unwrap();
    let late = 1300;
    let moved = without_metadata_before(&with_major_sync_bit(&stream, 229, false), late);
    let agrees = without_metadata_before(&stream, late);
    // the name of the output, its options, and the mono files it makes
    let outputs: [(&str, &[&str], usize); 7] = [
        ("damf", &["--format", "damf"], 0),
        ("adm", &["--format", "adm"], 0),
        ("render.wav", &["--render", "7.1.4"], 0),
        ("wav-split.wav", &["--render", "7.1.4", "--split-mono"], 12),
        (
            "caf-split.caf",
            &["--render", "5.1", "--split-mono", "--format", "caf"],
            6,
        ),
        (
            "w64-split.w64",
            &[
                "--render",
                "2.0",
                "--split-mono",
                "--format",
                "w64",
                "--sample-format",
                "s24",
            ],
            2,
        ),
        ("pcm-split.pcm", &["--render", "5.1", "--split-mono"], 6),
    ];
    for (tag, bytes) in [("moved", &moved), ("agrees", &agrees)] {
        let input = dir.join(format!("{tag}.mlp"));
        std::fs::write(&input, bytes).unwrap();
        let out = dir.join(format!("out-{tag}"));
        std::fs::create_dir_all(&out).unwrap();
        for (name, options, mono) in outputs {
            let target = out.join(name);
            let mut args = vec![
                "decode",
                input.to_str().unwrap(),
                "-o",
                target.to_str().unwrap(),
            ];
            args.extend(options);
            if name.ends_with(".pcm") {
                args.extend(["--format", "pcm"]);
            }
            let o = oadec(&args);
            let said = stderr(&o);
            let stem = name.split('.').next().unwrap();
            let made: Vec<String> = files(&out)
                .into_iter()
                .filter(|f| f.starts_with(&format!("{stem}.")))
                .collect();
            if tag == "moved" {
                assert_eq!(o.status.code(), Some(2), "{tag} {name}: {said}");
                assert!(
                    said.contains("in column 0 of the audio"),
                    "{tag} {name}: {said}"
                );
                assert_eq!(files(&out), Vec::<String>::new(), "{tag} {name}");
            } else {
                assert_ne!(o.status.code(), Some(2), "{tag} {name}: {said}");
                assert!(!made.is_empty(), "{tag} {name}");
                if mono > 0 {
                    assert_eq!(made.len(), mono, "{tag} {name}: {made:?}");
                }
            }
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// The search for the first whole payload under `--warp-mode stream` is not
/// bound to the second the column check reads ahead: a stream whose first
/// payload comes after it still has its warp mode read from that payload
/// (the fixture's declares none, which the note says), and is not taken
/// for one without a whole payload. The column check keeps its bound: a
/// stream that moves the elements is judged where the decode meets the
/// payload, under this option as without it.
#[test]
fn the_warp_mode_of_a_first_payload_after_the_first_second_is_read() {
    let dir = temp("late-warp");
    let stream = std::fs::read(fixture("authored-scene.mlp")).unwrap();
    let late = 1300;
    let moved = without_metadata_before(&with_major_sync_bit(&stream, 229, false), late);
    let agrees = without_metadata_before(&stream, late);
    for (tag, bytes) in [("moved", &moved), ("agrees", &agrees)] {
        let input = dir.join(format!("{tag}.mlp"));
        std::fs::write(&input, bytes).unwrap();
        let out = dir.join(format!("out-{tag}"));
        std::fs::create_dir_all(&out).unwrap();
        for format in ["damf", "adm"] {
            let o = oadec(&[
                "decode",
                input.to_str().unwrap(),
                "--format",
                format,
                "--warp-mode",
                "stream",
                "-o",
                out.join(format).to_str().unwrap(),
            ]);
            let said = stderr(&o);
            if tag == "moved" {
                assert_eq!(o.status.code(), Some(2), "{tag} {format}: {said}");
                assert!(
                    said.contains("warning: access unit"),
                    "{tag} {format}: {said}"
                );
                assert_eq!(files(&out), Vec::<String>::new(), "{tag} {format}");
            } else {
                assert_eq!(o.status.code(), Some(0), "{tag} {format}: {said}");
                assert!(
                    said.contains("the first payload of this stream declares no warp mode"),
                    "{tag} {format}: {said}"
                );
                assert!(
                    !said.contains("fits its declared size"),
                    "{tag} {format}: {said}"
                );
            }
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// DAMF, ADM and a render count the events alike: those that reach an
/// element of the audio. The events of the metadata's last object, which the
/// major sync of an object fewer (bit 227) has no column for, are not counted.
#[test]
fn the_object_outputs_and_the_render_count_the_events_alike() {
    let dir = temp("count");
    let stream = std::fs::read(fixture("authored-scene.mlp")).unwrap();
    let fewer = dir.join("fewer.mlp");
    std::fs::write(&fewer, with_major_sync_bit(&stream, 227, false)).unwrap();
    for (input, tag, events) in [
        (fixture("authored-scene.mlp"), "same", 36),
        (fewer, "fewer", 34),
    ] {
        for (args, out) in [
            (["--format", "damf"], "d"),
            (["--format", "adm"], "a"),
            (["--render", "7.1.4"], "r.wav"),
        ] {
            let base = dir.join(format!("{tag}-{out}"));
            let mut call = vec![
                "decode",
                input.to_str().unwrap(),
                "-o",
                base.to_str().unwrap(),
            ];
            call.extend(args);
            let o = oadec(&call);
            let said = stderr(&o);
            assert_eq!(o.status.code(), Some(0), "{tag} {args:?}: {said}");
            assert!(
                said.contains(&format!(", {events} events (")),
                "{tag} {args:?}: {said}"
            );
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// The options of an object output under the defaults of round 10 and
/// under those that write what 0.12.0 wrote; ADM takes no `--trim-mode`.
fn defaults_and_none(format: &str) -> [&'static [&'static str]; 2] {
    if format == "adm" {
        [&[], &["--warp-mode", "none"]]
    } else {
        [&[], &["--warp-mode", "none", "--trim-mode", "none"]]
    }
}

/// A stream read once, from standard input, is refused as a file of it is
/// (round 10, R2): the pass ahead reads the units the decode is held back
/// from, under every option, and the decode takes them after it. A stream
/// whose first payload moves an element is refused before anything is
/// written, by the pass ahead, whole payloads or not (where none is whole,
/// the pass ends at that first payload, as it does where one is: a whole
/// payload would name nothing for a stream refused); one whose
/// first payload comes after the first second is refused where the decode
/// meets it, the files begun taken away: exit 2, nothing left.
#[test]
fn a_stream_read_once_is_refused_as_a_file_of_it_is() {
    let dir = temp("piped-moved");
    let stream = std::fs::read(fixture("authored-scene.mlp")).unwrap();
    let moved = with_major_sync_bit(&stream, 229, false);
    let not_whole = without_whole_payloads(&moved);
    let late = without_metadata_before(&moved, 1300);
    for (tag, bytes, ahead) in [
        ("first", &moved, true),
        ("not whole", &not_whole, true),
        ("late", &late, false),
    ] {
        for format in ["damf", "adm"] {
            for (n, options) in defaults_and_none(format).iter().enumerate() {
                let out = dir.join(format!("out-{tag}-{format}-{n}"));
                std::fs::create_dir_all(&out).unwrap();
                let base = out.join("x");
                let mut args = vec![
                    "decode",
                    "-",
                    "--format",
                    format,
                    "-o",
                    base.to_str().unwrap(),
                ];
                args.extend(options.iter());
                let o = oadec_piped(&args, bytes);
                let said = stderr(&o);
                assert_eq!(o.status.code(), Some(2), "{tag} {args:?}: {said}");
                assert!(
                    said.contains("in column 0 of the audio"),
                    "{tag} {args:?}: {said}"
                );
                // the decode meets a unit only where the pass ahead did not
                // judge the stream
                assert_eq!(
                    said.contains("warning: access unit"),
                    !ahead,
                    "{tag} {args:?}: {said}"
                );
                assert_eq!(files(&out), Vec::<String>::new(), "{tag} {args:?}");
            }
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// A stream read once gives the bytes a file of it gives (round 10, R2):
/// the units the pass ahead reads are decoded after it, none lost. A stream
/// with its first payload in its first unit, and one with it after the
/// first second, under the defaults and under `--warp-mode none` (and
/// `--trim-mode none`), as DAMF and as ADM. The stream with trims whose
/// first payload comes after the first second has them written from the
/// pipe as from the file: the hold reads on to the first whole payload.
#[test]
fn a_stream_read_once_is_written_as_a_file_of_it_is() {
    let dir = temp("piped-same");
    let stream = std::fs::read(fixture("authored-scene.mlp")).unwrap();
    let late = without_metadata_before(&stream, 1300);
    let trims = std::fs::read(fixture("trims/authored-scene-trims.thd")).unwrap();
    let late_trims = without_metadata_before(&trims, 1300);
    for (tag, bytes) in [
        ("first", &stream),
        ("late", &late),
        ("late-trims", &late_trims),
    ] {
        let input = dir.join(format!("{tag}.mlp"));
        std::fs::write(&input, bytes).unwrap();
        for format in ["damf", "adm"] {
            for (n, options) in defaults_and_none(format).iter().enumerate() {
                let mut written = Vec::new();
                for from in [input.to_str().unwrap(), "-"] {
                    let out = dir.join(format!(
                        "out-{tag}-{format}-{n}-{}",
                        if from == "-" { "pipe" } else { "file" }
                    ));
                    std::fs::create_dir_all(&out).unwrap();
                    let base = out.join("x");
                    let mut args = vec![
                        "decode",
                        from,
                        "--format",
                        format,
                        "-o",
                        base.to_str().unwrap(),
                    ];
                    args.extend(options.iter());
                    let o = if from == "-" {
                        oadec_piped(&args, bytes)
                    } else {
                        oadec(&args)
                    };
                    assert_eq!(o.status.code(), Some(0), "{tag} {args:?}: {}", stderr(&o));
                    let names = files(&out);
                    assert!(!names.is_empty(), "{tag} {args:?}");
                    let contents: Vec<(String, Vec<u8>)> = names
                        .into_iter()
                        .map(|name| {
                            let bytes = std::fs::read(out.join(&name)).unwrap();
                            (name, bytes)
                        })
                        .collect();
                    written.push(contents);
                }
                assert!(
                    written[0] == written[1],
                    "{tag} {format} {options:?}: the pipe wrote other bytes"
                );
            }
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}
