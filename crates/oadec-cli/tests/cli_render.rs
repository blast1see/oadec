//! `decode --render LAYOUT`: the object programme of the two authored-scene
//! fixtures rendered to loudspeakers as it is decoded.
//!
//! The scene places one tone at each of a few points of the room
//! (`tests/fixtures/README.md`), so where each tone ends up says whether the
//! decode, its metadata timeline and the renderer meet: the front left tone
//! in L alone, the top centre one shared by the four top loudspeakers of
//! 7.1.4, the rear centre one by the back pair. The command line around it is
//! held to what the other decodes refuse and say.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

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
    assert_eq!((w.channels, w.mask), (8, 0x560F));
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
/// file, an order, a warp mode where nothing is downmixed, the reports of a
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
            "--format wav (the default) or pcm",
        ),
        (
            &["--format", "adm"],
            "7.1.4",
            "--format wav (the default) or pcm",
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
        (&["--json"], "5.1", "--json, --report"),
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
