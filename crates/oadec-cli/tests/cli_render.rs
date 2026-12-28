//! `decode --render LAYOUT`: the object programme of the two authored-scene
//! fixtures rendered to loudspeakers as it is decoded.
//!
//! The scene places one tone at each of a few points of the room
//! (`tests/fixtures/README.md`), so where each tone ends up says whether the
//! decode, its metadata timeline and the renderer meet: the front left tone
//! in L alone, the top centre one shared by the four top loudspeakers of
//! 7.1.4, the rear centre one by the back pair. The command line around it is
//! held to what the other decodes refuse and say.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

#[allow(dead_code)]
#[path = "../../oadec-engine/tests/support/bits.rs"]
mod bits;
#[allow(dead_code)]
#[path = "../../oadec-engine/tests/support/carrier.rs"]
mod carrier;
#[path = "support/hrir.rs"]
mod hrir;
#[path = "support/schema.rs"]
mod schema;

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

fn stderr(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

fn temp(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("oadec-cli-render-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// A WAVE file as the render writes it: channels, format tag of the
/// extensible subtype, channel mask, and the samples by channel.
struct Wave {
    channels: usize,
    subtype: u16,
    bits: u16,
    mask: u32,
    data: Vec<u8>,
}

impl Wave {
    fn read(path: &Path) -> Self {
        let b = std::fs::read(path).unwrap();
        assert_eq!(&b[..4], b"RIFF");
        assert_eq!(&b[8..12], b"WAVE");
        let u16_at = |i: usize| u16::from_le_bytes([b[i], b[i + 1]]);
        let u32_at = |i: usize| u32::from_le_bytes(b[i..i + 4].try_into().unwrap());
        let mut i = 12;
        let mut fmt = None;
        loop {
            let (tag, len) = (&b[i..i + 4], u32_at(i + 4) as usize);
            if tag == b"fmt " {
                assert_eq!(u16_at(i + 8), 0xFFFE, "extensible");
                fmt = Some((
                    usize::from(u16_at(i + 10)),
                    u16_at(i + 22),
                    u32_at(i + 28),
                    u16_at(i + 32),
                ));
            }
            if tag == b"data" {
                let (channels, bits, mask, subtype) = fmt.expect("fmt before data");
                return Self {
                    channels,
                    subtype,
                    bits,
                    mask,
                    data: b[i + 8..i + 8 + len].to_vec(),
                };
            }
            i += 8 + len + (len & 1);
        }
    }

    fn frames(&self) -> usize {
        self.data.len() / 4 / self.channels
    }

    fn channel(&self, c: usize) -> Vec<f32> {
        self.data
            .as_chunks::<4>()
            .0
            .iter()
            .skip(c)
            .step_by(self.channels)
            .map(|s| f32::from_le_bytes(*s))
            .collect()
    }
}

/// The power of `hz` in `x` (Goertzel), at 48 kHz.
fn power(x: &[f32], hz: f64) -> f64 {
    let k = 2.0 * (2.0 * std::f64::consts::PI * hz / 48_000.0).cos();
    let (mut s1, mut s2) = (0.0f64, 0.0f64);
    for &v in x {
        let s0 = f64::from(v) + k * s1 - s2;
        s2 = s1;
        s1 = s0;
    }
    s1 * s1 + s2 * s2 - k * s1 * s2
}

/// The share of the power of `hz` each channel has, over the second second
/// of the scene, after every object has settled.
fn shares(w: &Wave, hz: f64) -> Vec<f64> {
    let p: Vec<f64> = (0..w.channels)
        .map(|c| power(&w.channel(c)[48_000..96_000], hz))
        .collect();
    let total: f64 = p.iter().sum();
    p.iter().map(|x| x / total).collect()
}

fn render(input: &str, layout: &str, out: &Path, extra: &[&str]) -> Output {
    let mut args = vec![
        "decode",
        input,
        "--render",
        layout,
        "-o",
        out.to_str().unwrap(),
    ];
    args.extend(extra);
    oadec(&args)
}

#[test]
fn render_reports_effective_joc_object_fields_once() {
    use oadec_synth::oamd::{
        BasicInfo, BlockTiming, Coords, ElementBody, ElementMd, InfoBlock, ObjectElement, Payload,
        Position, Program, Ramp, RenderInfo, SampleOffset, Screen, Size, Timing, TrimElement, Zone,
    };

    let dir = temp("object-fields");
    let source = std::fs::read(fixture("authored-scene.ec3")).unwrap();
    let joc = carrier::joc_payloads(&source);
    let fields = [
        ("non-zero object size", "render-object-size"),
        ("object zone constraint", "render-object-zones"),
        ("object elevation disable", "render-object-elevation"),
        ("object snap", "render-object-snap"),
        ("object screen factor", "screen-reference-dropped"),
        ("per-element trim bypass", "trim-bypass-dropped"),
    ];
    let run = |name: &str, flags: bool, z, global_trim_mode| {
        let info = RenderInfo {
            position: Some(Position {
                coords: Coords::Absolute {
                    x: 31,
                    y: 50,
                    z_positive: true,
                    z,
                },
                distance: None,
            }),
            zone: Some(Zone {
                idx: u8::from(flags),
                elevation: !flags,
            }),
            size: Some(if flags { Size::Uniform(1) } else { Size::Zero }),
            screen: Some(if flags {
                Screen::Screen {
                    factor: 0,
                    depth: 0,
                }
            } else {
                Screen::Room
            }),
            snap: flags,
        };
        let mut payload = Payload::dynamic(16);
        payload.program = Program::DynamicOnly { lfe_present: true };
        let mut objects = vec![vec![InfoBlock::full(BasicInfo::UNITY, info)]; 16];
        objects[0][0] = InfoBlock::bed(BasicInfo::UNITY);
        payload
            .elements
            .push(ElementMd::new(ElementBody::Object(ObjectElement {
                timing: Timing {
                    sample_offset: SampleOffset::Zero,
                    blocks: vec![BlockTiming {
                        offset_factor: 0,
                        ramp: Ramp::Bits(0),
                    }],
                },
                reserved: None,
                objects,
            })));
        payload
            .elements
            .push(ElementMd::new(ElementBody::Trim(TrimElement {
                warp_mode: 1,
                reserved: 0,
                global_trim_mode,
                configs: vec![],
                disable_per_object: flags.then(|| vec![true; 16]),
            })));
        let payload = payload.write().unwrap();
        let stream = carrier::with_containers(&source, |g| {
            (g < 2).then(|| {
                carrier::emdf_container(&[
                    (oadec_emdf::PAYLOAD_ID_OAMD, &payload),
                    (oadec_emdf::PAYLOAD_ID_JOC, joc[g].as_deref().unwrap()),
                ])
            })
        })
        .unwrap();
        let input = dir.join(format!("{name}.ec3"));
        std::fs::write(&input, stream).unwrap();
        let output = dir.join(format!("{name}.wav"));
        let report = dir.join(format!("{name}.json"));
        let result = render(
            input.to_str().unwrap(),
            "5.1.4",
            &output,
            &["--json", "--report", report.to_str().unwrap()],
        );
        let said = stderr(&result);
        assert_eq!(result.status.code(), Some(0), "{name}: {said}");
        let stdout: serde_json::Value = serde_json::from_slice(&result.stdout).unwrap();
        let sidecar: serde_json::Value =
            serde_json::from_slice(&std::fs::read(report).unwrap()).unwrap();
        assert_eq!(stdout, sidecar);
        let losses = &stdout["object_output"]["losses"];
        let counts = fields.map(|(field, key)| {
            let warning = format!("render: {field} is not applied (docs/render.md)");
            let count = said.lines().filter(|line| *line == warning).count();
            assert_eq!(losses[key].as_u64().unwrap_or(0), count as u64, "{key}");
            count
        });
        (counts, Wave::read(&output).data)
    };
    let (present, sound) = run("present", true, 8, 0);
    let (absent, control) = run("absent", false, 8, 0);
    assert_eq!(present, [1; 6]);
    assert_eq!(absent, [0; 6]);
    assert!(sound == control, "metadata notices changed the render");
    assert_eq!(run("ineffective", true, 0, 1).0, [1, 1, 0, 1, 1, 0]);
    std::fs::remove_dir_all(&dir).unwrap();
}

fn bed_bypass_oamd() -> Vec<u8> {
    use oadec_synth::oamd::{
        BasicInfo, Bed, BlockTiming, ElementBody, ElementMd, InfoBlock, MixedProgram,
        ObjectElement, Payload, Program, Ramp, RawBits, RenderInfo, SampleOffset, SizedBlock,
        Timing, TrimElement,
    };

    let mut payload = Payload::dynamic(16);
    payload.program = Program::Mixed(MixedProgram {
        content_description: 0b1010,
        bed_chan_distribute: false,
        beds: vec![Bed::Standard(0b11_1100_0000)],
        isf_idx: 0,
        dynamic_objects: 10,
        reserved: SizedBlock {
            data: RawBits::default(),
            size: None,
        },
    });
    let mut objects = vec![vec![InfoBlock::bed(BasicInfo::UNITY)]; 6];
    objects.extend(vec![
        vec![InfoBlock::full(
            BasicInfo::UNITY,
            RenderInfo::CENTRE
        )];
        10
    ]);
    payload
        .elements
        .push(ElementMd::new(ElementBody::Object(ObjectElement {
            timing: Timing {
                sample_offset: SampleOffset::Zero,
                blocks: vec![BlockTiming {
                    offset_factor: 0,
                    ramp: Ramp::Bits(0),
                }],
            },
            reserved: None,
            objects,
        })));
    let mut flags = vec![false; 16];
    flags[4] = true; // Ls
    payload
        .elements
        .push(ElementMd::new(ElementBody::Trim(TrimElement {
            warp_mode: 1,
            reserved: 0,
            global_trim_mode: 0,
            configs: vec![],
            disable_per_object: Some(flags),
        })));
    payload.write().unwrap()
}

#[test]
fn a_bed_channel_trim_bypass_is_reported_when_its_layout_trim_applies() {
    let dir = temp("bed-bypass");
    let source = std::fs::read(fixture("authored-scene.ec3")).unwrap();
    let joc = carrier::joc_payloads(&source);
    let payload = bed_bypass_oamd();
    let stream = carrier::with_containers(&source, |g| {
        Some(carrier::emdf_container(&[
            (oadec_emdf::PAYLOAD_ID_OAMD, &payload),
            (oadec_emdf::PAYLOAD_ID_JOC, joc[g].as_deref().unwrap()),
        ]))
    })
    .unwrap();
    let input = dir.join("bed-bypass.ec3");
    std::fs::write(&input, stream).unwrap();
    for (layout, expected) in [("5.1.4", 1), ("7.1.4", 0)] {
        let result = render(
            input.to_str().unwrap(),
            layout,
            &dir.join(format!("{layout}.wav")),
            &["--json"],
        );
        let said = stderr(&result);
        assert!(result.status.success(), "{said}");
        let report: serde_json::Value = serde_json::from_slice(&result.stdout).unwrap();
        assert_eq!(
            report["object_output"]["losses"]["trim-bypass-dropped"]
                .as_u64()
                .unwrap_or(0),
            expected
        );
        assert_eq!(
            said.lines()
                .filter(|line| line.contains("trim bypass"))
                .count(),
            expected as usize
        );
    }
    std::fs::remove_dir_all(dir).unwrap();
}

/// FNV-1a of the 7.1.4 feeds of `authored-scene.mlp` as oadec 0.21.0 wrote
/// them.
const STREAM_714: u64 = 0x9c93_6791_8a4f_d16f;

fn fnv1a64(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |h, &b| {
        (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3)
    })
}

#[test]
fn render_timing_requires_a_render_and_defaults_to_the_player() {
    let dir = temp("timing");
    let no_render = dir.join("no-render.wav");
    let input = fixture("authored-scene.mlp");
    let o = oadec(&[
        "decode",
        input.to_str().unwrap(),
        "--render-timing",
        "player",
        "-o",
        no_render.to_str().unwrap(),
    ]);
    assert_eq!(o.status.code(), Some(2), "{}", stderr(&o));
    assert!(stderr(&o).contains("--render-timing requires --render"));
    assert!(!no_render.exists());
    let hrir = write_hrir(&dir, 48_000);
    let binaural = ["--hrir", hrir.to_str().unwrap()];
    for (name, player_matches_stream) in
        [("authored-scene.mlp", false), ("authored-scene.ec3", true)]
    {
        let input = fixture(name);
        for (layout, of_layout) in [("7.1.4", &[][..]), ("binaural", &binaural[..])] {
            let output = |timing: &str| {
                let path = dir.join(format!("{name}-{layout}-{timing}.wav"));
                let args = ["--render-timing", timing];
                let extra = if timing.is_empty() { &[][..] } else { &args };
                let extra = [of_layout, extra].concat();
                let o = render(input.to_str().unwrap(), layout, &path, &extra);
                assert!(o.status.success(), "{}", stderr(&o));
                Wave::read(&path).data
            };
            let player = output("player");
            assert!(output("") == player, "{name} {layout}: omitted timing");
            let stream = output("stream");
            assert_eq!(player == stream, player_matches_stream, "{name} {layout}");
            if (name, layout) == ("authored-scene.mlp", "7.1.4") {
                // the samples oadec 0.21.0 wrote, where `stream` was the default
                assert_eq!(fnv1a64(&stream), STREAM_714, "{:#x}", fnv1a64(&stream));
            }
        }
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Each tone of the scene comes out of the loudspeakers at its place, from
/// TrueHD and from E-AC-3 JOC alike, in a 32-bit float WAVE file with the
/// 7.1.4 mask and as many frames as the DAMF set of the same decode.
#[test]
fn the_tones_of_the_scene_play_where_they_were_placed() {
    let dir = temp("tones");
    for name in ["authored-scene.mlp", "authored-scene.ec3"] {
        let input = fixture(name);
        let input = input.to_str().unwrap();
        let out = dir.join(format!("{name}.wav"));
        let o = render(input, "7.1.4", &out, &[]);
        let said = stderr(&o);
        assert!(o.status.success(), "{name}: {said}");
        assert!(said.contains("render 7.1.4: "), "{said}");
        assert!(said.ends_with("done\n"), "{said}");
        // 7.1.4 is rendered directly: no word of a warp mode
        assert!(!said.contains("warp"), "{said}");
        let w = Wave::read(&out);
        assert_eq!((w.channels, w.subtype, w.bits), (12, 3, 32), "{name}");
        assert_eq!(w.mask, 0x2D63F, "{name}");
        // as long as the DAMF set the object decode writes
        let base = dir.join(format!("{name}-damf"));
        let d = oadec(&[
            "decode",
            input,
            "--format",
            "damf",
            "-o",
            base.to_str().unwrap(),
        ]);
        let damf = stderr(&d);
        assert!(
            damf.contains(&format!("DAMF: {} frames x ", w.frames())),
            "{damf}\n{said}"
        );
        // L R C LFE Lrs Rrs Lss Rss Ltf Rtf Ltb Rtb
        let near = |s: &[f64], want: &[f64]| s.iter().zip(want).all(|(a, b)| (a - b).abs() < 0.02);
        let alone =
            |k: usize| -> Vec<f64> { (0..12).map(|c| f64::from(u8::from(c == k))).collect() };
        let s = shares(&w, 440.0);
        assert!(near(&s, &alone(0)), "{name} 440 Hz: {s:?}");
        let s = shares(&w, 660.0);
        assert!(near(&s, &alone(1)), "{name} 660 Hz: {s:?}");
        let s = shares(&w, 880.0);
        let top = [0., 0., 0., 0., 0., 0., 0., 0., 0.25, 0.25, 0.25, 0.25];
        assert!(near(&s, &top), "{name} 880 Hz: {s:?}");
        let s = shares(&w, 1760.0);
        let back = [0., 0., 0., 0., 0.5, 0.5, 0., 0., 0., 0., 0., 0.];
        assert!(near(&s, &back), "{name} 1760 Hz: {s:?}");
    }
}

/// `--format pcm` writes the samples of the WAVE file and nothing else.
#[test]
fn pcm_is_the_samples_of_the_wave_file() {
    let dir = temp("pcm");
    let input = fixture("authored-scene.mlp");
    let input = input.to_str().unwrap();
    let wav = dir.join("r.wav");
    let pcm = dir.join("r.pcm");
    assert!(render(input, "5.1.2", &wav, &[]).status.success());
    let o = render(input, "5.1.2", &pcm, &["--format", "pcm"]);
    assert!(o.status.success(), "{}", stderr(&o));
    let w = Wave::read(&wav);
    // the top middle pair of 5.1.2 has no speaker bit
    assert_eq!((w.channels, w.mask), (8, 0));
    assert_eq!(std::fs::read(&pcm).unwrap(), w.data);
}

/// 5.1 and 2.0 are the downmixes of a warp mode: the stream's when it is not
/// given (the TrueHD fixture's first payload declares none, which reads as
/// warping and is said; the E-AC-3 one declares warping), and said; a given
/// mode changes the samples, and 2.0 is two channels.
#[test]
fn the_small_layouts_follow_the_warp_mode() {
    let dir = temp("warp");
    let ec3 = fixture("authored-scene.ec3");
    let o = render(ec3.to_str().unwrap(), "5.1", &dir.join("ec3.wav"), &[]);
    let said = stderr(&o);
    assert!(o.status.success(), "{said}");
    assert!(!said.contains("note:"), "{said}");
    assert!(
        said.contains("render: the 5.1 of warp mode warping"),
        "{said}"
    );
    let input = fixture("authored-scene.mlp");
    let input = input.to_str().unwrap();
    let run = |layout: &str, mode: Option<&str>, out: &Path| -> (String, Wave) {
        let extra: Vec<&str> = mode.map_or_else(Vec::new, |m| vec!["--warp-mode", m]);
        let o = render(input, layout, out, &extra);
        let said = stderr(&o);
        assert!(o.status.success(), "{said}");
        (said, Wave::read(out))
    };
    let (said, warping) = run("5.1", None, &dir.join("stream.wav"));
    assert!(said.contains("so the render reads it as warping"), "{said}");
    assert!(
        said.contains("render: the 5.1 of warp mode warping"),
        "{said}"
    );
    assert_eq!((warping.channels, warping.mask), (6, 0x60F));
    let (said, named) = run("5.1", Some("warping"), &dir.join("warping.wav"));
    assert!(!said.contains("note:"), "{said}");
    assert_eq!(named.data, warping.data);
    // the scene's objects sit where Lo/Ro and warping put them alike
    // (front, centre line, back); Pro Logic IIx takes a back object to both
    // surrounds unequally, which warping does not
    let (said, _) = run("5.1", Some("lo-ro"), &dir.join("loro.wav"));
    assert!(said.contains("render: the 5.1 of warp mode LoRo"), "{said}");
    let (said, pliix) = run("5.1", Some("pro-logic-iix"), &dir.join("pliix.wav"));
    assert!(
        said.contains("render: the 5.1 of warp mode ProLogicIIx"),
        "{said}"
    );
    assert_ne!(pliix.data, warping.data);
    let (said, stereo) = run("2.0", Some("normal"), &dir.join("stereo.wav"));
    assert!(
        said.contains("render: the Lo/Ro of the 5.1 of warp mode normal"),
        "{said}"
    );
    assert_eq!((stereo.channels, stereo.mask), (2, 0x3));
}

/// 5.1.2 and 5.1.4 follow a warp mode too: the stream's when none is given
/// (none declared reads as warping, and is said), and a given one, of which
/// `normal` has the surrounds at the back and the samples differ. A layout
/// that follows none refuses one.
#[test]
fn the_surrounds_of_5_1_2_and_5_1_4_follow_the_warp_mode() {
    let dir = temp("warp-surrounds");
    let input = fixture("authored-scene.mlp");
    let input = input.to_str().unwrap();
    for layout in ["5.1.2", "5.1.4"] {
        let run = |extra: &[&str]| -> (String, Vec<u8>) {
            let out = dir.join("r.f32");
            let mut args = vec!["--format", "pcm"];
            args.extend(extra);
            let o = render(input, layout, &out, &args);
            let said = stderr(&o);
            assert!(o.status.success(), "{extra:?}: {said}");
            (said, std::fs::read(&out).unwrap())
        };
        let at = |mode: &str, place: &str| {
            format!("render: warp mode {mode}, the surrounds of the {layout} panned at the {place}")
        };
        let (said, stream) = run(&[]);
        assert!(said.contains("so the render reads it as warping"), "{said}");
        assert!(said.contains(&at("warping", "side")), "{said}");
        let (said, warping) = run(&["--warp-mode", "warping"]);
        assert!(!said.contains("note:"), "{said}");
        assert!(warping == stream, "{layout}");
        let (said, normal) = run(&["--warp-mode", "normal"]);
        assert!(said.contains(&at("normal", "back")), "{said}");
        assert!(normal.len() == stream.len() && normal != stream, "{layout}");
    }
    let o = render(
        input,
        "7.1.2",
        &dir.join("r.wav"),
        &["--warp-mode", "normal"],
    );
    assert_eq!(o.status.code(), Some(2));
    assert!(stderr(&o).contains("the surrounds of 5.1.2 and 5.1.4"));
    let _ = std::fs::remove_dir_all(&dir);
}

/// A layout with a channel WAVE has no bit for is written with no mask, and
/// said.
#[test]
fn a_layout_without_mask_bits_says_so() {
    let dir = temp("mask");
    let input = fixture("authored-scene.mlp");
    let out = dir.join("r.wav");
    let o = render(input.to_str().unwrap(), "9.1.6", &out, &[]);
    let said = stderr(&o);
    assert!(o.status.success(), "{said}");
    assert!(
        said.contains(
            "render: WAVE has no channel mask bit for Ltm, Rtm, Lw, Rw; writing an unassigned mask"
        ),
        "{said}"
    );
    let w = Wave::read(&out);
    assert_eq!((w.channels, w.mask), (16, 0));
}

/// A stream without an object programme is refused before anything is
/// written, in words that say what to do instead.
#[test]
fn a_stream_without_objects_is_refused() {
    let dir = temp("none");
    let out = dir.join("r.wav");
    let input = fixture("truehd-51-88k.thd");
    let o = render(input.to_str().unwrap(), "5.1", &out, &[]);
    let said = stderr(&o);
    assert_eq!(o.status.code(), Some(2), "{said}");
    assert!(
        said.contains("--render renders an object programme")
            && said
                .contains("this stream carries none; decode its channels with --format wav or pcm"),
        "{said}"
    );
    assert!(!out.exists());
}

/// What a render cannot do is refused before the stream is read: the object
/// formats, standard output, another presentation, the options of an object
/// file, an order, a warp mode where none is followed, the reports of a
/// decode of channels, a programme, and a layout the renderer does not know.
#[test]
fn what_a_render_cannot_do_is_refused() {
    let dir = temp("refused");
    let out = dir.join("r.wav");
    let input = fixture("authored-scene.mlp");
    let input = input.to_str().unwrap();
    let cases: [(&[&str], &str, &str); 11] = [
        (
            &["--format", "damf"],
            "7.1.4",
            "--format wav (the default), pcm, caf or w64",
        ),
        (
            &["--format", "adm"],
            "7.1.4",
            "--format wav (the default), pcm, caf or w64",
        ),
        (&["-p", "2"], "7.1.4", "presentation 3 of a TrueHD stream"),
        (&["-p", "all"], "7.1.4", "leave out -o -, -p all"),
        (
            &["--no-bed-conform"],
            "7.1.4",
            "--render writes no object file",
        ),
        (
            &["--trim-mode", "stream"],
            "7.1.4",
            "--render writes no object file",
        ),
        (&["--order", "stream"], "7.1.4", "leave out --order"),
        (&["--warp-mode", "normal"], "7.1.4", "render to 5.1 or 2.0"),
        (
            &["--pipeline-stats", "unused.json"],
            "5.1",
            "--render is the object decode, which says what it did on stderr: --pipeline-stats",
        ),
        (&["--no-dither"], "5.1", "do not apply to a TrueHD stream"),
        (
            &["--no-clip-gain"],
            "5.1",
            "a TrueHD stream carries its objects",
        ),
    ];
    for (extra, layout, words) in cases {
        let o = render(input, layout, &out, extra);
        let said = stderr(&o);
        assert_eq!(o.status.code(), Some(2), "{extra:?}: {said}");
        assert!(said.contains(words), "{extra:?}: {said}");
        assert!(!out.exists(), "{extra:?}");
    }
    let o = oadec(&["decode", input, "--render", "7.1.4", "-o", "-"]);
    assert!(stderr(&o).contains("leave out -o -"), "{}", stderr(&o));
    assert!(o.stdout.is_empty());
    let o = render(input, "7.2", &out, &[]);
    let said = stderr(&o);
    assert_eq!(o.status.code(), Some(2));
    assert!(
        said.contains("it knows 2.0, 5.1, 5.1.2, 5.1.4, 7.1, 7.1.2, 7.1.4, 9.1.6"),
        "{said}"
    );
    // the E-AC-3 options of a TrueHD decode are refused once the stream has
    // said what it is; those of a TrueHD decode with an E-AC-3 stream too
    let ec3 = fixture("authored-scene.ec3");
    let o = render(ec3.to_str().unwrap(), "7.1.4", &out, &["--keep-duplicates"]);
    assert!(
        stderr(&o).contains("--keep-duplicates keeps"),
        "{}",
        stderr(&o)
    );
    assert!(!out.exists());
}

/// The directions of a synthetic HRIR set: every 15 degrees of azimuth at
/// ear level and at 30 degrees up, which holds each loudspeaker of the
/// virtual 7.1.4 at its own direction.
fn grid() -> Vec<[f64; 3]> {
    let mut d = Vec::new();
    for elevation in [0.0, 30.0] {
        for k in 0..24 {
            d.push([f64::from(k) * 15.0, elevation, 1.5]);
        }
    }
    d
}

/// Each ear of a direction of the synthetic set: one tap, of a delay and a
/// gain the direction gives it (the near ear first and louder).
fn ears(d: &[f64; 3]) -> [(usize, f32); 2] {
    let lateral = d[0].to_radians().sin() * d[1].to_radians().cos();
    let itd = (12.0 * lateral).round() as i64;
    let gain = |s: f64| (0.5 * (1.0 + 0.7 * s)).sqrt() as f32;
    let up = if d[1] > 0.0 { 3 } else { 0 };
    [
        ((16 + up - itd) as usize, gain(lateral)),
        ((16 + up + itd) as usize, gain(-lateral)),
    ]
}

/// Writes the synthetic set at `rate` as `dir/set.wav` and `dir/set.json`,
/// in oadec's HRIR format (docs/render.md), and returns the WAVE file.
fn write_hrir(dir: &Path, rate: u32) -> PathBuf {
    let taps = 40;
    let directions = grid();
    let mut samples = vec![0f32; directions.len() * taps * 2];
    for (i, d) in directions.iter().enumerate() {
        for (e, (delay, gain)) in ears(d).into_iter().enumerate() {
            samples[(i * taps + delay) * 2 + e] = gain;
        }
    }
    hrir::write(dir, "set", rate, taps, &directions, &samples)
}

/// A binaural render is the 7.1.4 render of the same stream folded to the
/// two ears: each loudspeaker through the responses of its direction, the
/// LFE at its level. With a synthetic set of one tap an ear, each ear of
/// the file is the sum the 7.1.4 file gives, sample for sample, from
/// TrueHD and from E-AC-3 JOC alike; the file is two channels of float
/// with the front pair's mask, as long as the 7.1.4 one, and the run says
/// what it folded through, the direction each loudspeaker took, the LFE and
/// the peak.
#[test]
fn binaural_is_the_714_render_folded_to_the_ears() {
    let dir = temp("binaural");
    let hrir = write_hrir(&dir, 48_000);
    let hrir = hrir.to_str().unwrap();
    // L R C LFE Lrs Rrs Lss Rss Ltf Rtf Ltb Rtb, and where the set holds them
    let at: [Option<[f64; 3]>; 12] = [
        Some([30.0, 0.0, 1.5]),
        Some([330.0, 0.0, 1.5]),
        Some([0.0, 0.0, 1.5]),
        None,
        Some([135.0, 0.0, 1.5]),
        Some([225.0, 0.0, 1.5]),
        Some([90.0, 0.0, 1.5]),
        Some([270.0, 0.0, 1.5]),
        Some([45.0, 30.0, 1.5]),
        Some([315.0, 30.0, 1.5]),
        Some([135.0, 30.0, 1.5]),
        Some([225.0, 30.0, 1.5]),
    ];
    for name in ["authored-scene.mlp", "authored-scene.ec3"] {
        let input = fixture(name);
        let input = input.to_str().unwrap();
        let speakers = dir.join(format!("{name}-714.wav"));
        assert!(render(input, "7.1.4", &speakers, &[]).status.success());
        let feeds = Wave::read(&speakers);
        for (lfe, g) in [
            (None, 10f64.powf(5.5 / 20.0)),
            (Some("-3"), 10f64.powf(-3.0 / 20.0)),
            (Some("off"), 0.0),
        ] {
            let out = dir.join(format!("{name}-bin.wav"));
            let mut extra = vec!["--hrir", hrir];
            if let Some(l) = lfe {
                extra.extend(["--binaural-lfe", l]);
            }
            let o = render(input, "binaural", &out, &extra);
            let said = stderr(&o);
            assert!(o.status.success(), "{name}: {said}");
            assert!(said.contains("render binaural: "), "{said}");
            assert!(
                said.contains("render: binaural, a virtual 7.1.4 through set.wav (48 directions of 40 taps at 48000 Hz, made from made by the test; licence: none)"),
                "{said}"
            );
            assert!(
                said.contains("L 30/0 from 30/0 (0 off), R -30/0 from 330/0 (0 off)")
                    && said.contains("Rtb -135/30 from 225/30 (0 off); at most 0 degrees off"),
                "{said}"
            );
            let lfe_line = match lfe {
                None => "render: the LFE in both ears at +5.5 dB, through no HRIR",
                Some("-3") => "render: the LFE in both ears at -3 dB, through no HRIR",
                _ => "render: the LFE left out",
            };
            assert!(said.contains(lfe_line), "{said}");
            assert!(said.contains("render: peak "), "{said}");
            let w = Wave::read(&out);
            assert_eq!((w.channels, w.subtype, w.bits, w.mask), (2, 3, 32, 0x3));
            assert_eq!(w.frames(), feeds.frames());
            let ch: Vec<Vec<f32>> = (0..12).map(|c| feeds.channel(c)).collect();
            let got = [w.channel(0), w.channel(1)];
            let mut worst = 0f64;
            let mut energy = 0f64;
            for t in 0..w.frames() {
                for (ear, got) in got.iter().enumerate() {
                    let mut want = g * f64::from(ch[3][t]);
                    for (c, d) in at.iter().enumerate() {
                        if let Some(d) = d {
                            let (delay, gain) = ears(d)[ear];
                            if t >= delay {
                                want += f64::from(gain) * f64::from(ch[c][t - delay]);
                            }
                        }
                    }
                    worst = worst.max((f64::from(got[t]) - want).abs());
                    energy += want * want;
                }
            }
            assert!(energy > 1.0, "{name}: a scene that is heard");
            assert!(worst < 1e-6, "{name} {lfe:?}: {worst}");
        }
    }
}

/// A TrueHD stream of an LFE and nine objects round the room, 64 access
/// units at 48 kHz, for what the authored scene does not have: an LFE that
/// sounds. Each element is noise of `bits` bits. Written by `oadec-synth`,
/// with the metadata in the extra data of the first unit.
fn lfe_scene(bits: u32) -> Vec<u8> {
    use oadec_synth::oamd::{
        BasicInfo, BlockTiming, Coords, ElementBody, ElementMd, InfoBlock, ObjectElement, Payload,
        Position, Program, Ramp, RenderInfo, SampleOffset, Timing, put_variable_bits,
    };
    use oadec_synth::{Above, Coding, Family, Layout, Sixteen, UnitPlan, signal::noise, write};

    let (units, elements) = (64, 10);
    let mut layout = Layout::new(Family::TrueHd, 48_000, 2);
    layout.above = vec![Above::new(4), Above::new(2), Above::objects(elements - 8)];
    layout.sixteen = Some(Sixteen {
        channel_count: None,
        content_description: 0b101,
        lfe_only: true,
        assignment: 0,
        isf: 0,
        dynamic_object_count: elements as u8 - 2,
    });
    let samples = layout.samples_per_unit();
    let plain = |n: usize| vec![Coding::default(); n];
    let plan = UnitPlan::uniform(&[samples], &plain(2))
        .over(UnitPlan::uniform(&[samples], &plain(4)))
        .over(UnitPlan::uniform(&[samples], &plain(2)))
        .over(UnitPlan::uniform(&[samples], &plain(elements - 8)));
    let pcm: Vec<Vec<i32>> = (0..elements as u64)
        .map(|c| noise(units * samples, bits, 700 + c))
        .collect();
    let stream = write(&layout, &vec![plan; units], &pcm).expect("the stream");

    let mut objects = vec![vec![InfoBlock::bed(BasicInfo::UNITY)]];
    for (x, y, z) in [
        (0, 0, 0),
        (62, 0, 0),
        (31, 0, 0),
        (0, 31, 0),
        (62, 31, 0),
        (0, 62, 0),
        (62, 62, 0),
        (10, 10, 15),
        (50, 45, 15),
    ] {
        let position = Position {
            coords: Coords::Absolute {
                x,
                y,
                z_positive: true,
                z,
            },
            distance: None,
        };
        objects.push(vec![InfoBlock::full(
            BasicInfo::UNITY,
            RenderInfo {
                position: Some(position),
                ..RenderInfo::CENTRE
            },
        )]);
    }
    let payload = Payload {
        program: Program::DynamicOnly { lfe_present: true },
        elements: vec![ElementMd::new(ElementBody::Object(ObjectElement {
            timing: Timing {
                sample_offset: SampleOffset::Zero,
                blocks: vec![BlockTiming {
                    offset_factor: 0,
                    ramp: Ramp::Code(0),
                }],
            },
            reserved: None,
            objects,
        }))],
        ..Payload::dynamic(elements)
    }
    .write()
    .expect("the payload");

    // an Evolution frame of the one payload, in the extra data of the unit
    let mut w = oadec_synth::bits::BitWriter::new();
    w.put(5, 0);
    w.put(5, 11);
    w.put(5, 1);
    put_variable_bits(&mut w, 8, 16, payload.len() as u64).unwrap();
    w.put_bytes(&payload);
    w.put(5, 0);
    w.put(4, 0b0100);
    w.put(8, 0);
    w.align(8);
    let frame = w.into_bytes();
    let mut extra = (frame.len() as u16).to_be_bytes().to_vec();
    extra.extend(frame);
    // whole words with the parity byte, which the repair writes
    extra.resize((extra.len() + 1).next_multiple_of(2), 0);
    let words = (extra.len() / 2) as u16;

    let first = stream.unit_offsets[1];
    let mut bytes = stream.bytes[..first].to_vec();
    bytes.extend(words.to_be_bytes());
    bytes.extend(extra);
    let head = u16::from_be_bytes([bytes[0], bytes[1]]) & 0xF000;
    let len = (bytes.len() / 2) as u16;
    bytes[..2].copy_from_slice(&(head | len).to_be_bytes());
    bytes.extend(&stream.bytes[first..]);
    // the major syncs say that extra data is an Evolution frame: `flags`,
    // behind the unit's header, the format sync, `format_info` and the
    // signature
    let grown = bytes.len() - stream.bytes.len();
    for (k, &at) in stream.unit_offsets.iter().enumerate() {
        let at = if k == 0 { at } else { at + grown };
        if bytes[at + 4..at + 8] == [0xF8, 0x72, 0x6F, 0xBA] {
            bytes[at + 14] |= 0x10;
        }
    }
    let (_, count) = oadec_truehd::repair_stream(&mut bytes);
    assert_eq!(count, units, "every unit repaired");
    bytes
}

/// `decode - --render binaural`, the stream on standard input.
fn render_fed(stream: &[u8], out: &Path, extra: &[&str]) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_oadec"))
        .args(["decode", "-", "--render", "binaural", "-o"])
        .arg(out)
        .args(extra)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(stream).unwrap();
    child.wait_with_output().unwrap()
}

/// The LFE reaches both ears at its level and nothing else changes with it:
/// a render with it less one without it is the LFE channel of the 7.1.4
/// render times the gain, at 0 dB, at the default and by its other name.
#[test]
fn the_lfe_reaches_both_ears_at_its_level() {
    let dir = temp("binaural-lfe");
    let hrir = write_hrir(&dir, 48_000);
    let hrir = hrir.to_str().unwrap();
    let input = dir.join("lfe.thd");
    std::fs::write(&input, lfe_scene(21)).unwrap();
    let input = input.to_str().unwrap();
    let out = dir.join("o.wav");
    let run = |target: &str, extra: &[&str]| {
        let o = render(input, target, &out, extra);
        assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
        Wave::read(&out)
    };
    let lfe = run("7.1.4", &[]).channel(3);
    let energy = |x: &mut dyn Iterator<Item = f64>| x.map(|v| v * v).sum::<f64>();
    let fed = energy(&mut lfe.iter().map(|&v| f64::from(v)));
    assert!(lfe.iter().any(|v| v.abs() > 0.1), "an LFE that sounds");
    let without = run("binaural", &["--hrir", hrir, "--binaural-lfe", "off"]);
    for (level, db) in [
        (&[][..], 5.5),
        (&["--binaural-lfe", "5.5"][..], 5.5),
        (&["--binaural-lfe", "0"][..], 0.0),
    ] {
        let with = run("binaural", &[&["--hrir", hrir][..], level].concat());
        assert_eq!(with.frames(), lfe.len());
        for ear in 0..2 {
            let added: Vec<f64> = with
                .channel(ear)
                .iter()
                .zip(without.channel(ear))
                .map(|(&a, b)| f64::from(a) - f64::from(b))
                .collect();
            let gain = 10f64.powf(db / 20.0);
            let worst = added
                .iter()
                .zip(&lfe)
                .map(|(a, &v)| (a - gain * f64::from(v)).abs())
                .fold(0.0, f64::max);
            assert!(worst < 1e-6, "{level:?} ear {ear}: {worst}");
            let level_db = 10.0 * (energy(&mut added.into_iter()) / fed).log10();
            assert!((level_db - db).abs() < 0.01, "{level:?}: {level_db}");
        }
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Ears above full scale, in every form: the float file keeps the samples
/// and says how many are above it; integers are the floats rounded and
/// clipped, never wrapped, with as many said clipped as were; and a mono
/// file of each ear, a CAF, Wave64 or headerless file and a stream on
/// standard input hold the same samples.
#[test]
fn ears_above_full_scale_are_the_same_samples_in_every_form() {
    let dir = temp("binaural-loud");
    let hrir = write_hrir(&dir, 48_000);
    let hrir = hrir.to_str().unwrap();
    let stream = lfe_scene(24);
    let input = dir.join("loud.thd");
    std::fs::write(&input, &stream).unwrap();
    let whole = dir.join("whole.wav");
    let o = render(
        input.to_str().unwrap(),
        "binaural",
        &whole,
        &["--hrir", hrir],
    );
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    let w = Wave::read(&whole);
    let ears = [w.channel(0), w.channel(1)];
    assert!(ears[0] != ears[1]);
    for ear in &ears {
        assert!(ear.iter().any(|&v| v > 1.5) && ear.iter().any(|&v| v < -1.5));
    }
    let above = ears.iter().flatten().filter(|v| v.abs() > 1.0).count();
    let kept = format!("render: {above} samples above full scale, kept in the float output");
    assert!(stderr(&o).contains(&kept), "{}", stderr(&o));

    // little-endian, as every container here holds them
    let bytes = |samples: &mut dyn Iterator<Item = f32>, form: &str| {
        let mut clipped = 0;
        let mut b = Vec::new();
        for v in samples {
            let bits = match form {
                "s24" => 24,
                "s32" => 32,
                _ => {
                    b.extend(v.to_le_bytes());
                    continue;
                }
            };
            let full = 2f64.powi(bits - 1);
            let scaled = (f64::from(v) * full).round_ties_even();
            let held = scaled.clamp(-full, full - 1.0);
            clipped += usize::from(held != scaled);
            b.extend(&(held as i32).to_le_bytes()[..bits as usize / 8]);
        }
        (b, clipped)
    };
    for (format, form, split, fed) in [
        ("wav", "s24", false, false),
        ("wav", "s32", true, true),
        ("caf", "s24", true, false),
        ("caf", "f32", false, true),
        ("w64", "s32", false, true),
        ("w64", "f32", true, true),
        ("pcm", "s24", false, true),
        ("pcm", "s32", false, false),
        ("pcm", "f32", true, false),
    ] {
        let case = format!("{format} {form} split {split} fed {fed}");
        let out = dir.join(format!("o.{format}"));
        let mut extra = vec!["--hrir", hrir, "--format", format, "--sample-format", form];
        if split {
            extra.push("--split-mono");
        }
        let o = if fed {
            render_fed(&stream, &out, &extra)
        } else {
            render(input.to_str().unwrap(), "binaural", &out, &extra)
        };
        let said = stderr(&o);
        assert_eq!(o.status.code(), Some(0), "{case}: {said}");
        let files = if split {
            assert!(!out.exists(), "{case}");
            ["L", "R"]
                .iter()
                .zip(&ears)
                .map(|(name, ear)| {
                    let file = dir.join(format!("o.{name}.{format}"));
                    (file, bytes(&mut ear.iter().copied(), form))
                })
                .collect()
        } else {
            let mut both = ears[0].iter().zip(&ears[1]).flat_map(|(&l, &r)| [l, r]);
            vec![(out, bytes(&mut both, form))]
        };
        let mut clipped = 0;
        for (file, (want, n)) in files {
            clipped += n;
            let got = std::fs::read(&file).unwrap();
            let room = got.len().checked_sub(want.len()).expect(&case);
            // a headerless file is its samples and nothing else
            let most = if format == "pcm" { 0 } else { 8191 };
            assert!(room <= most, "{case}: {room} bytes that are no sample");
            let at = (0..=room).find(|&at| got[at..at + want.len()] == want[..]);
            assert!(at.is_some(), "{case}: {}", file.display());
            std::fs::remove_file(file).unwrap();
        }
        if form == "f32" {
            assert!(said.contains(&kept), "{case}: {said}");
        } else {
            assert!(clipped > 0, "{case}");
            let line = format!(
                "warning: {clipped} samples clipped to {}-bit integers",
                &form[1..]
            );
            assert!(said.contains(&line), "{case}: {line}\n{said}");
        }
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A set that measures no direction near a loudspeaker is taken as it is,
/// and said: one warning line names every loudspeaker more than 15 degrees
/// from the direction it takes, with the angle, and the JSON report has the
/// angle of each. The samples and the exit code are those of a set that
/// holds the same responses at the loudspeakers' own directions, which is
/// not warned about.
#[test]
fn a_loudspeaker_far_from_every_measured_direction_is_warned_about() {
    let dir = temp("binaural-sparse");
    let taps = 40;
    let set = |name: &str, directions: &[[f64; 3]], heard: &dyn Fn(&[f64; 3]) -> [f64; 3]| {
        let mut samples = vec![0f32; directions.len() * taps * 2];
        for (i, d) in directions.iter().enumerate() {
            for (e, (delay, gain)) in ears(&heard(d)).into_iter().enumerate() {
                samples[(i * taps + delay) * 2 + e] = gain;
            }
        }
        hrir::write(&dir, name, 48_000, taps, directions, &samples)
    };
    let around = [
        [0.0, 0.0, 1.5],
        [100.0, 0.0, 1.5],
        [180.0, 0.0, 1.5],
        [280.0, 0.0, 1.5],
        [0.0, 90.0, 1.5],
        [0.0, -90.0, 1.5],
    ];
    // the great-circle angle by the haversine, which the engine does not use
    let angle = |a: &[f64; 3], b: &[f64; 3]| {
        let half = |x: f64, y: f64| ((x - y).to_radians() / 2.0).sin().powi(2);
        let across = a[1].to_radians().cos() * b[1].to_radians().cos();
        let h = half(a[1], b[1]) + across * half(a[0], b[0]);
        2.0 * h.sqrt().asin().to_degrees()
    };
    let nearest = |d: &[f64; 3]| {
        let by = |a: &&[f64; 3], b: &&[f64; 3]| angle(d, a).total_cmp(&angle(d, b));
        *around.iter().min_by(by).unwrap()
    };
    let sparse = set("sparse", &around, &|d| *d);
    let full = set("full", &grid(), &nearest);
    let speakers = [
        ("L", 30.0, 0.0),
        ("R", -30.0, 0.0),
        ("C", 0.0, 0.0),
        ("Lrs", 135.0, 0.0),
        ("Rrs", -135.0, 0.0),
        ("Lss", 90.0, 0.0),
        ("Rss", -90.0, 0.0),
        ("Ltf", 45.0, 30.0),
        ("Rtf", -45.0, 30.0),
        ("Ltb", 135.0, 30.0),
        ("Rtb", -135.0, 30.0),
    ];
    for name in ["authored-scene.mlp", "authored-scene.ec3"] {
        let input = fixture(name);
        let input = input.to_str().unwrap();
        let run = |set: &Path| {
            let out = dir.join("o.wav");
            let extra = ["--hrir", set.to_str().unwrap(), "--json"];
            let o = render(input, "binaural", &out, &extra);
            assert_eq!(o.status.code(), Some(0), "{name}: {}", stderr(&o));
            let report: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
            (std::fs::read(&out).unwrap(), stderr(&o), report)
        };
        let (sound, said, report) = run(&sparse);
        let (same, quiet, near) = run(&full);
        assert!(sound == same, "{name}: the warning changed the samples");
        assert!(!quiet.contains("warning: the HRIR set"), "{quiet}");
        // `--report` writes the directions that `--json` prints
        let file = dir.join("report.json");
        let extra = [
            "--hrir",
            sparse.to_str().unwrap(),
            "--report",
            file.to_str().unwrap(),
        ];
        let o = render(input, "binaural", &dir.join("r.wav"), &extra);
        assert_eq!(o.status.code(), Some(0), "{name}: {}", stderr(&o));
        let filed: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        assert_eq!(filed["hrir_directions"], report["hrir_directions"]);

        let rows = report["hrir_directions"].as_array().unwrap();
        let near = near["hrir_directions"].as_array().unwrap();
        assert_eq!((rows.len(), near.len()), (speakers.len(), speakers.len()));
        let mut far = Vec::new();
        for (((speaker, azimuth, elevation), row), near) in speakers.iter().zip(rows).zip(near) {
            let at = [*azimuth, *elevation, 1.5];
            let took = nearest(&at);
            let off = angle(&at, &took);
            assert_eq!(row["speaker"], *speaker);
            assert_eq!(
                (&row["azimuth"], &row["elevation"]),
                (&at[0].into(), &at[1].into())
            );
            assert_eq!(row["measured_azimuth"], took[0]);
            assert_eq!(row["measured_elevation"], took[1]);
            assert!(
                (row["degrees_off"].as_f64().unwrap() - off).abs() < 1e-6,
                "{row}"
            );
            assert_eq!(row["far"], off > 15.0, "{row}");
            assert_eq!(near["far"], false, "{near}");
            if off > 15.0 {
                let two = format!("{off:.2}");
                let short = two.trim_end_matches('0').trim_end_matches('.');
                far.push(format!("{speaker} ({short} off)"));
            }
        }
        // C is at a direction of the set, Lss and Rss 10 degrees from one
        assert_eq!(far.len(), 8);
        let warnings: Vec<&str> = said
            .lines()
            .filter(|l| l.starts_with("warning: the HRIR set"))
            .collect();
        assert_eq!(
            warnings,
            [format!(
                "warning: the HRIR set measures no direction within 15 degrees of {}; each is \
                 heard from the nearest one it has",
                far.join(", ")
            )]
        );
        assert!(said.contains("render: the nearest measured direction of each loudspeaker"));
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A binaural render is refused before the stream is read without a set,
/// with a set at another rate than the stream's (nothing is resampled),
/// with a set that is not one, and with a warp mode; the options of a
/// binaural render are refused anywhere else.
#[test]
fn what_a_binaural_render_cannot_do_is_refused() {
    let dir = temp("binaural-refused");
    let out = dir.join("r.wav");
    let input = fixture("authored-scene.mlp");
    let input = input.to_str().unwrap();
    let o = render(input, "binaural", &out, &[]);
    let said = stderr(&o);
    assert_eq!(o.status.code(), Some(2), "{said}");
    assert!(
        said.contains(
            "folds the render to the two ears through head-related impulse responses, and oadec \
             carries none: give --hrir FILE.wav, a set tools/sofa_to_hrir.py makes"
        ),
        "{said}"
    );
    assert!(!out.exists());
    let slow = dir.join("slow");
    std::fs::create_dir_all(&slow).unwrap();
    let hrir = write_hrir(&slow, 44_100);
    let o = render(input, "binaural", &out, &["--hrir", hrir.to_str().unwrap()]);
    let said = stderr(&o);
    assert_eq!(o.status.code(), Some(2), "{said}");
    assert!(
        said.contains(
            "the HRIR set is at 44100 Hz and the stream at 48000 Hz; oadec does not resample"
        ),
        "{said}"
    );
    assert!(!out.exists());
    let hrir = write_hrir(&dir, 48_000);
    let hrir = hrir.to_str().unwrap();
    let o = render(
        input,
        "binaural",
        &out,
        &["--hrir", hrir, "--warp-mode", "lo-ro"],
    );
    assert!(
        stderr(&o).contains("render to 5.1 or 2.0"),
        "{}",
        stderr(&o)
    );
    let o = render(
        input,
        "binaural",
        &out,
        &["--hrir", hrir, "--binaural-lfe", "loud"],
    );
    assert!(
        stderr(&o).contains("is neither a level in dB (5.5, -3) nor off"),
        "{}",
        stderr(&o)
    );
    // a level whose gain no float holds would make every sample infinite
    let o = render(
        input,
        "binaural",
        &out,
        &["--hrir", hrir, "--binaural-lfe", "800"],
    );
    assert_eq!(o.status.code(), Some(2), "{}", stderr(&o));
    assert!(
        stderr(&o).contains("for '--binaural-lfe")
            && stderr(&o).contains("an LFE level of 800 dB is a gain no 32-bit float sample holds"),
        "{}",
        stderr(&o)
    );
    assert!(!out.exists());
    std::fs::remove_file(dir.join("set.json")).unwrap();
    let o = render(input, "binaural", &out, &["--hrir", hrir]);
    assert!(stderr(&o).contains("set.json"), "{}", stderr(&o));
    assert!(!out.exists());
    for (args, what) in [
        (vec!["--render", "7.1.4", "--hrir", hrir], "--hrir"),
        (vec!["--binaural-lfe", "off"], "--binaural-lfe"),
        (vec!["--hrir", hrir], "--hrir"),
    ] {
        let mut all = vec!["decode", input, "-o", out.to_str().unwrap()];
        all.extend(args);
        let o = oadec(&all);
        let said = stderr(&o);
        assert_eq!(o.status.code(), Some(2), "{what}: {said}");
        assert!(
            said.contains("--hrir and --binaural-lfe are of --render binaural"),
            "{what}: {said}"
        );
        assert!(!out.exists(), "{what}");
    }
}

/// An E-AC-3 stream whose sampling frequency changes part way: a render, of
/// one rate (a WAVE file, responses of one rate), stops there, says where,
/// keeps what it wrote, and the run exits 7, in every layout.
#[test]
fn a_render_stops_where_the_sampling_frequency_changes() {
    let dir = temp("rate");
    let mut b = std::fs::read(fixture("authored-scene.ec3")).unwrap();
    let mut frames = Vec::new();
    let mut at = 0;
    while at + 5 <= b.len() && b[at..at + 2] == [0x0B, 0x77] {
        let len = ((usize::from(b[at + 2] & 7) << 8 | usize::from(b[at + 3])) + 1) * 2;
        // independent frames (strmtyp 0) begin a group
        frames.push((at, len, b[at + 2] >> 6 == 0));
        at += len;
    }
    assert_eq!(at, b.len(), "whole syncframes");
    let groups = frames.iter().filter(|f| f.2).count();
    // from the first group of the second half on, fscod says 44.1 kHz
    let from = frames
        .iter()
        .enumerate()
        .filter(|(_, f)| f.2)
        .nth(groups / 2)
        .unwrap()
        .0;
    for &(at, len, _) in &frames[from..] {
        b[at + 4] = (b[at + 4] & 0x3F) | 0x40;
        oadec_eac3::repair::fix_crcs(&mut b[at..at + len]).unwrap();
    }
    let input = dir.join("rate.ec3");
    std::fs::write(&input, &b).unwrap();
    let hrir = write_hrir(&dir, 48_000);
    for layout in ["2.0", "5.1", "7.1.4", "binaural"] {
        let out = dir.join(format!("{layout}.wav"));
        let mut extra = Vec::new();
        if layout == "binaural" {
            extra.extend(["--hrir", hrir.to_str().unwrap()]);
        }
        let o = render(input.to_str().unwrap(), layout, &out, &extra);
        let said = stderr(&o);
        assert_eq!(o.status.code(), Some(7), "{layout}: {said}");
        // a part of the programme does not take the name asked for
        assert!(!out.exists(), "{layout}: {said}");
        let w = Wave::read(&dir.join(format!("{layout}.partial.wav")));
        assert!(
            said.contains(&format!(
                "stopped at frame group {}: the sampling frequency changed from 48000 Hz to \
                 44100 Hz, which a render cannot follow; {} samples written",
                groups / 2,
                w.frames()
            )),
            "{layout}: {said}"
        );
        assert!(
            said.contains("mid-stream configuration change (the sampling frequency)"),
            "{layout}: {said}"
        );
        // the groups before the change, less the decoder's delay
        assert!(
            w.frames() > (groups / 2 - 1) * 1536 && w.frames() <= groups / 2 * 1536,
            "{layout}: {} frames",
            w.frames()
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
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

/// TrueHD whose major sync and first Object Audio Metadata disagree. Where
/// the metadata has an object more than the audio, the render goes on as
/// the DAMF writer does, the events of that object left out and said. Where
/// an element moves between the two, it is refused before anything is
/// written, rather than play an element's audio where another's metadata
/// puts it.
#[test]
fn a_major_sync_the_metadata_disagrees_with() {
    let dir = temp("sync");
    let stream = std::fs::read(fixture("authored-scene.mlp")).unwrap();
    // bit 227 is the last of the channel count of the 16-channel
    // presentation: the major sync says an object fewer than the metadata
    let fewer = dir.join("fewer.mlp");
    std::fs::write(&fewer, with_major_sync_bit(&stream, 227, false)).unwrap();
    let fewer = fewer.to_str().unwrap();
    let base = dir.join("d");
    let damf = oadec(&[
        "decode",
        fewer,
        "--format",
        "damf",
        "-o",
        base.to_str().unwrap(),
    ]);
    assert!(damf.status.success(), "{}", stderr(&damf));
    for layout in ["7.1.4", "binaural"] {
        let out = dir.join(format!("fewer-{layout}.wav"));
        let hrir = write_hrir(&dir, 48_000);
        let mut extra = Vec::new();
        if layout == "binaural" {
            extra.extend(["--hrir", hrir.to_str().unwrap()]);
        }
        let o = render(fewer, layout, &out, &extra);
        let said = stderr(&o);
        assert_eq!(o.status.code(), damf.status.code(), "{layout}: {said}");
        assert!(
            said.contains(
                "events of elements the programme of the audio does not have (id 20) were left \
                 out: no column of the audio is theirs"
            ),
            "{layout}: {said}"
        );
        assert_eq!(Wave::read(&out).frames(), 96_000, "{layout}");
    }
    // bit 229 says the presentation has no LFE: the major sync's objects
    // begin at column 0, where the metadata has its LFE
    let moved = dir.join("moved.mlp");
    std::fs::write(&moved, with_major_sync_bit(&stream, 229, false)).unwrap();
    let out = dir.join("moved.wav");
    let o = render(moved.to_str().unwrap(), "7.1.4", &out, &[]);
    let said = stderr(&o);
    assert_eq!(o.status.code(), Some(2), "{said}");
    assert!(
        said.contains(
            "the major sync puts object 10 in column 0 of the audio and the first Object Audio \
             Metadata puts bed channel LFE there (12 elements and 12)"
        ),
        "{said}"
    );
    assert!(!out.exists());
    let _ = std::fs::remove_dir_all(&dir);
}

/// `--joc-compat` reaches a render as it reaches a decode to objects (round
/// 10): the default, `dolby`, is not said, and renders what `--joc-compat
/// dolby` renders, which is said; `standard`, the decode of 0.12.0, renders
/// the splice of the JOC fixture spliced to itself otherwise and, as in a
/// decode, has no line of its own. A TrueHD render says nothing of the
/// default, and of a mode given that it changes nothing.
#[test]
fn a_render_takes_joc_compat_as_a_decode_does() {
    let dir = temp("compat");
    let run = |input: &Path, extra: &[&str], name: &str| -> (String, Wave) {
        let out = dir.join(name);
        let o = render(input.to_str().unwrap(), "7.1.4", &out, extra);
        let said = stderr(&o);
        assert!(o.status.success(), "{name}: {said}");
        // what is said, but for the times it took and the name of the file
        let said: String = said
            .lines()
            .filter(|l| !l.starts_with("speed: "))
            .map(|l| match l.rfind(", ") {
                Some(at) if l.ends_with("realtime)") => &l[..at],
                _ => l,
            })
            .map(|l| format!("{}\n", l.replace(name, "OUT")))
            .collect();
        (said, Wave::read(&out))
    };
    // the modes differ where the JOC sequence is spliced
    let once = std::fs::read(fixture("authored-scene.ec3")).unwrap();
    let ec3 = dir.join("twice.ec3");
    std::fs::write(&ec3, [once.as_slice(), once.as_slice()].concat()).unwrap();
    let (said, plain) = run(&ec3, &[], "plain.wav");
    assert!(!said.contains("joc compat"), "{said}");
    let (dolby_said, dolby) = run(&ec3, &["--joc-compat", "dolby"], "dolby.wav");
    let line = "joc compat: dolby (the first frame, a splice and a gap decoded as \
                Dolby Reference Player 4.3 was measured to behave)\n";
    assert_eq!(dolby_said.matches(line).count(), 1, "{dolby_said}");
    assert_eq!(dolby_said.replacen(line, "", 1), said);
    assert!(dolby.data == plain.data, "the default is dolby");
    let (standard_said, standard) = run(&ec3, &["--joc-compat", "standard"], "standard.wav");
    assert_eq!(standard_said, said);
    assert_eq!(standard.frames(), plain.frames());
    assert!(
        standard.data != plain.data,
        "standard renders what dolby renders"
    );
    let mlp = fixture("authored-scene.mlp");
    let (said, _) = run(&mlp, &[], "thd.wav");
    assert!(!said.contains("joc compat"), "{said}");
    let (said, _) = run(&mlp, &["--joc-compat", "dolby"], "thd-dolby.wav");
    assert!(
        said.contains("joc compat: dolby changes nothing here"),
        "{said}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// `--warp-mode none` names no warp mode in an object file, which a render
/// does not write: with `--render` it is refused before the stream is read,
/// at every layout, in words that say what to give instead.
#[test]
fn a_render_refuses_warp_mode_none() {
    let dir = temp("warp-none");
    let out = dir.join("r.wav");
    let hrir = write_hrir(&dir, 48_000);
    for input in ["authored-scene.mlp", "authored-scene.ec3"] {
        let input = fixture(input);
        let input = input.to_str().unwrap();
        for (layout, extra) in [
            ("5.1", vec![]),
            ("2.0", vec![]),
            ("7.1.4", vec![]),
            ("binaural", vec!["--hrir", hrir.to_str().unwrap()]),
        ] {
            let mut args = vec!["--warp-mode", "none"];
            args.extend(&extra);
            let o = render(input, layout, &out, &args);
            let said = stderr(&o);
            assert_eq!(o.status.code(), Some(2), "{layout}: {said}");
            assert!(
                said.contains("--warp-mode none names no warp mode in an object file"),
                "{layout}: {said}"
            );
            assert!(!out.exists(), "{layout}");
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// The warp mode an object output names by default since round 10 is the
/// stream's (`--warp-mode` left out). A render to a layout that follows no
/// mode takes no `--warp-mode`, and that default does not make it one
/// given: 7.1.4 and binaural render without it, and say nothing of a warp
/// mode. A mode given there, `stream` too, is refused, as docs/render.md
/// says ("the other layouts ... take no `--warp-mode`").
#[test]
fn the_default_warp_mode_is_not_a_warp_mode_given() {
    let dir = temp("unasked-mode");
    let hrir = write_hrir(&dir, 48_000);
    let hrir = hrir.to_str().unwrap();
    for input in ["authored-scene.mlp", "authored-scene.ec3"] {
        let input = fixture(input);
        let input = input.to_str().unwrap();
        for (layout, extra) in [("7.1.4", vec![]), ("binaural", vec!["--hrir", hrir])] {
            let out = dir.join(format!("{layout}.wav"));
            let o = render(input, layout, &out, &extra);
            // the path of the output is not something said of a warp mode
            let said = stderr(&o).replace(out.to_str().unwrap(), "OUT");
            assert!(o.status.success(), "{layout}: {said}");
            assert!(!said.contains("warp"), "{layout}: {said}");
            assert!(out.exists(), "{layout}");
            std::fs::remove_file(&out).unwrap();
            let mut given = vec!["--warp-mode", "stream"];
            given.extend(&extra);
            let o = render(input, layout, &out, &given);
            let said = stderr(&o);
            assert_eq!(o.status.code(), Some(2), "{layout}: {said}");
            assert!(
                said.contains(
                    "--warp-mode with --render picks the downmix of a render to 5.1 or 2.0"
                ),
                "{layout}: {said}"
            );
            assert!(!out.exists(), "{layout}");
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// A render takes the trims a TrueHD stream carries (round 10), as it takes
/// those of an E-AC-3 stream (`cli_trim_mode`), through the writer behind
/// the decode. The committed stream, made by Dolby's TrueHD encoder,
/// declares configurations 0, 1 (disabled) and 5: the 2.0, trimmed as its
/// 5.1, says once that it leaves the stereo configuration's trims out; the
/// 5.1 and the 7.1.4 say nothing of them, and no render counts the
/// configurations of a DAMF set as lost.
#[test]
fn a_render_takes_the_trims_of_a_truehd_stream() {
    let dir = temp("trims");
    let input = fixture("trims/authored-scene-trims.thd");
    let input = input.to_str().unwrap();
    for (layout, says) in [("5.1", false), ("2.0", true), ("7.1.4", false)] {
        let out = dir.join(format!("{layout}.wav"));
        let o = render(input, layout, &out, &[]);
        let said = stderr(&o);
        assert!(o.status.success(), "{layout}: {said}");
        assert!(!said.contains("trim configuration"), "{layout}: {said}");
        let line = said.lines().find(|l| l.contains("the programme's trims"));
        assert_eq!(line.is_some(), says, "{layout}: {said}");
        if let Some(line) = line {
            assert!(
                line.contains("1 of 1 changes")
                    && line.contains("the trims of the stereo configuration"),
                "{line}"
            );
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// A render says in its report what it says on stderr of its level: the
/// samples an integer output clipped, or a float one kept above full scale,
/// with their peak and the gain that would avoid it, as the report of a
/// channel decode does; the events say it too, and nothing of the audio or
/// of the exit code changes. The dialogue level of the presentation, which
/// no gain is applied for, is said where it is not the -31 dB of full scale.
#[test]
fn a_render_reports_its_level() {
    let dir = temp("level");
    let hrir = write_hrir(&dir, 48_000);
    let hrir = hrir.to_str().unwrap();
    // the 5 bits of the dialogue level after the channel meaning of the sync
    let level = |code: u8| {
        (0..5).fold(lfe_scene(24), |s, b| {
            with_major_sync_bit(&s, 212 + b, code >> (4 - b) & 1 != 0)
        })
    };
    let input = dir.join("loud.thd");
    let input = input.to_str().unwrap();
    let schema: serde_json::Value = serde_json::from_str(include_str!(
        "../../../docs/schemas/decode-report.schema.json"
    ))
    .unwrap();
    let whole = dir.join("o.wav");
    let mut audio = Vec::new();
    for code in [27, 31, 0] {
        std::fs::write(input, level(code)).unwrap();
        for form in ["f32", "s24"] {
            let extra = ["--hrir", hrir, "--sample-format", form];
            let o = render(input, "binaural", &whole, &extra);
            let said = stderr(&o);
            assert_eq!(o.status.code(), Some(0), "{said}");
            let bytes = std::fs::read(&whole).unwrap();
            let same = audio.iter().find(|(f, _): &&(&str, Vec<u8>)| *f == form);
            match same {
                Some((_, first)) => assert!(*first == bytes, "{code} {form}"),
                None => audio.push((form, bytes)),
            }
            let events = dir.join("events.jsonl");
            let json = [
                &extra[..],
                &["--json", "--events", events.to_str().unwrap()],
            ]
            .concat();
            let o = render(input, "binaural", &whole, &json);
            assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
            let report: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
            let mut errors = Vec::new();
            schema::validate(&schema, &schema, &report, "$", &mut errors);
            assert!(errors.is_empty(), "{errors:?}");
            let (there, not) = match form {
                "f32" => ("above_full_scale", "clipped"),
                _ => ("clipped", "above_full_scale"),
            };
            let found = &report[there];
            assert!(report.get(not).is_none(), "{report}");
            let (samples, peak, gain) = (
                found["samples"].as_u64().unwrap(),
                found["peak_dbfs"].as_f64().unwrap(),
                found["gain_db"].as_f64().unwrap(),
            );
            assert!(samples > 0 && peak > 3.0 && gain < -3.0, "{found}");
            let line = said
                .lines()
                .find(|l| l.contains(&format!("{samples} samples")))
                .expect(&said);
            assert!(line.contains(&format!("(peak {peak:+.2} dBFS)")), "{line}");
            assert!(line.contains(&format!("{gain:.2} dB")), "{line}");
            let kind = if form == "f32" {
                "above_full_scale"
            } else {
                "clipping"
            };
            let rows = std::fs::read_to_string(&events).unwrap();
            assert_eq!(
                rows.lines()
                    .filter(|r| r.contains(&format!("\"{kind}\"")))
                    .count(),
                1,
                "{rows}"
            );
            let output = &report["object_output"];
            assert_eq!(output["render_timing"], "player");
            let line = "render: the presentation states a dialogue level of -27 dB; the gain of -4 dB that a player levels it to -31 dB with is not applied";
            assert_eq!(said.contains(line), code == 27, "{said}");
            assert_eq!(said.contains("dialogue level"), code == 27, "{said}");
            let stated = serde_json::json!({"db": -27, "applied": false});
            assert_eq!(
                output.get("dialogue_level"),
                (code == 27).then_some(&stated)
            );
        }
    }
    std::fs::remove_dir_all(&dir).unwrap();
}
