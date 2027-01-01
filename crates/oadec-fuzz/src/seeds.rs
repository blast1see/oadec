//! Seeds: the inputs a target starts from, cut out of whole streams.
//!
//! A target reads a run of access units, a frame, a container or a payload,
//! and the fixtures are whole streams. This cuts a stream into the pieces
//! each target reads, a few of each per stream. A mutation of a real unit
//! gets past the first check and into the syntax behind it; a mutation of
//! noise is refused at the sync word.

use std::collections::BTreeMap;
use std::io;
use std::path::Path;

use oadec_eac3::{FrameHeader, Options};
use oadec_emdf::container::{self, Container};
use oadec_truehd::{AccessUnit, Decoder, Extractor, StreamConfig, Unit};

use crate::masters::Odd;

/// The writer the tests of `oadec-mkv` make their files with.
#[path = "../../oadec-mkv/tests/common/mod.rs"]
mod mkv;
/// And that of `oadec-mp4`.
#[path = "../../oadec-mp4/tests/common/mod.rs"]
mod mp4;

/// Pieces of one kind taken from one stream.
const PIECES: usize = 6;
/// Access units in the run a TrueHD target starts from.
const RUN_UNITS: usize = 8;
/// The most bytes such a run, or a run of frames, takes.
const RUN_BYTES: usize = 8 * 1024;
/// The reads the extractor's seed is handed over in, less one.
const READ: u8 = 16;

/// The OAMD payloads `oadec-synth` keeps as files, embedded when this crate
/// is built so that the seeds hold their bytes whatever directory a run
/// starts in: `(file name, bytes)`.
macro_rules! oamd_files {
    ($dir:literal: $($name:literal),* $(,)?) => {
        &[$((
            $name,
            include_bytes!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../oadec-synth/tests/",
                $dir,
                "/",
                $name
            )) as &[u8],
        )),*]
    };
}

/// The known-answer vectors, one payload per reserved code, and the
/// payloads of round 7's rules of what nothing reads, from
/// `crates/oadec-synth/tests/oamd_seeds` (its README says what each is).
pub const OAMD_WRITTEN: &[(&str, &[u8])] = oamd_files!("oamd_seeds":
    "r7-alternate-id-1.bin",
    "r7-div-code-0.bin",
    "r7-extended-after-second-object.bin",
    "r7-extended-before-object.bin",
    "r7-global-trim-mode-3.bin",
    "r7-nonzero-element-padding.bin",
    "r7-nonzero-trailing-padding.bin",
    "r7-second-trim-element.bin",
    "r7-size-3-and-div-mode-3.bin",
    "r7-trim-height-code-3.bin",
    "r7-trim-reserved-bits.bin",
    "r7-trim-surround-and-height-reserved.bin",
    "r7-trim-surround-code-0.bin",
    "r7-unknown-id-3-discard.bin",
    "r7-unknown-ids-0-4-6-15.bin",
    "r7-zone-7.bin",
    "reserved-alternate-object-data-id-idx-1.bin",
    "reserved-alternate-object-data-id-idx-15.bin",
    "reserved-content-description-0-reserved-data.bin",
    "reserved-global-trim-mode-3.bin",
    "reserved-intermediate-spatial-format-idx-6.bin",
    "reserved-intermediate-spatial-format-idx-7.bin",
    "reserved-oa-element-id-idx-0.bin",
    "reserved-oa-element-id-idx-10.bin",
    "reserved-oa-element-id-idx-11.bin",
    "reserved-oa-element-id-idx-12.bin",
    "reserved-oa-element-id-idx-13.bin",
    "reserved-oa-element-id-idx-14.bin",
    "reserved-oa-element-id-idx-15.bin",
    "reserved-oa-element-id-idx-3.bin",
    "reserved-oa-element-id-idx-4.bin",
    "reserved-oa-element-id-idx-6.bin",
    "reserved-oa-element-id-idx-7.bin",
    "reserved-oa-element-id-idx-8.bin",
    "reserved-oa-element-id-idx-9.bin",
    "reserved-oa-md-version-1.bin",
    "reserved-oa-md-version-10.bin",
    "reserved-oa-md-version-2.bin",
    "reserved-oa-md-version-3.bin",
    "reserved-object-div-code-0.bin",
    "reserved-object-div-mode-3.bin",
    "reserved-object-element-reserved-bits-10101.bin",
    "reserved-object-size-idx-3.bin",
    "reserved-sample-offset-code-3.bin",
    "reserved-trim-element-reserved-bits-11.bin",
    "reserved-trim-height-0.bin",
    "reserved-trim-height-1.bin",
    "reserved-trim-height-2.bin",
    "reserved-trim-height-3.bin",
    "reserved-trim-surround-0.bin",
    "reserved-trim-surround-1.bin",
    "reserved-trim-surround-2.bin",
    "reserved-trim-surround-3.bin",
    "reserved-warp-mode-2.bin",
    "reserved-warp-mode-3.bin",
    "reserved-zone-constraints-idx-6.bin",
    "reserved-zone-constraints-idx-7.bin",
    "vector-v1.bin",
    "vector-v10.bin",
    "vector-v11.bin",
    "vector-v12.bin",
    "vector-v13.bin",
    "vector-v14.bin",
    "vector-v15.bin",
    "vector-v16.bin",
    "vector-v2.bin",
    "vector-v3.bin",
    "vector-v3a.bin",
    "vector-v4.bin",
    "vector-v4a.bin",
    "vector-v5.bin",
    "vector-v6.bin",
    "vector-v7a.bin",
    "vector-v7b.bin",
    "vector-v8.bin",
    "vector-v9.bin",
);

/// The OAMD payloads a Dolby encoder wrote into the fixtures, from
/// `crates/oadec-synth/tests/oamd_anchor`.
pub const OAMD_DOLBY: &[(&str, &[u8])] = oamd_files!("oamd_anchor":
    "joc512-000.bin",
    "scene-ec3-000.bin",
    "scene-ec3-001.bin",
    "scene-ec3-002.bin",
    "scene-ec3-003.bin",
    "scene-ec3-004.bin",
    "scene-ec3-005.bin",
    "scene-ec3-006.bin",
    "scene-ec3-007.bin",
    "scene-ec3-008.bin",
    "scene-ec3-009.bin",
    "scene-ec3-010.bin",
    "scene-ec3-011.bin",
    "scene-ec3-012.bin",
    "scene-ec3-013.bin",
    "scene-ec3-014.bin",
    "scene-mlp-000.bin",
    "scene-mlp-001.bin",
    "scene-mlp-002.bin",
    "scene-mlp-003.bin",
    "scene-mlp-004.bin",
    "scene-mlp-005.bin",
    "scene-mlp-006.bin",
    "scene-mlp-007.bin",
    "scene-mlp-008.bin",
    "scene-mlp-009.bin",
    "scene-mlp-010.bin",
    "scene-mlp-011.bin",
    "scene-mlp-012.bin",
    "scene-mlp-013.bin",
    "scene-mlp-014.bin",
    "scene-mlp-015.bin",
    "scene-mlp-016.bin",
    "scene-mlp-017.bin",
    "scene-mlp-018.bin",
    "scene-mlp-019.bin",
    "scene-mlp-020.bin",
    "scene-mlp-021.bin",
    "scene-mlp-022.bin",
    "scene-mlp-023.bin",
    "scene-mlp-024.bin",
    "scene-mlp-025.bin",
    "scene-mlp-026.bin",
    "scene-mlp-027.bin",
    "scene-mlp-028.bin",
    "scene-mlp-029.bin",
    "scene-mlp-030.bin",
    "scene-mlp-031.bin",
    "scene-mlp-032.bin",
    "scene-mlp-033.bin",
    "scene-mlp-034.bin",
);

/// EMDF containers written out by hand, bit by bit, from ETSI TS 102 366
/// V1.4.1 Annex H.2.1, each in both its carriages: as an Evolution frame and
/// behind the sync word and length of an E-AC-3 skip field. They reach the
/// escapes and the limits no fixture cut does (round 7, P2): a payload id
/// past 0x1F, versions and keys past their escapes, a payload size of five
/// groups that does not fit in 32 bits, a duration of three groups, the
/// reserved bit after `smploffst`, fill that is not zero, and a container
/// whose protection is cut. The vectors and what each field is are in the
/// tests of `oadec-emdf` (`tests/r7_container.rs`) and of `oadec-engine`
/// (`eac3::r7_emdf`).
pub const EMDF_WRITTEN: [(&str, &[u8]); 18] = [
    (
        "escape-id-31-evolution",
        &[0x07, 0xc0, 0x08, 0x0b, 0x0c, 0x08, 0xb4],
    ),
    (
        "escape-id-31-skip-field",
        &[
            0x58, 0x38, 0x00, 0x07, 0x07, 0xc0, 0x08, 0x0b, 0x0c, 0x08, 0xb4,
        ],
    ),
    (
        "escape-id-63-evolution",
        &[0x07, 0xc1, 0x00, 0x20, 0x2c, 0x30, 0x22, 0xd0],
    ),
    (
        "escape-id-63-skip-field",
        &[
            0x58, 0x38, 0x00, 0x08, 0x07, 0xc1, 0x00, 0x20, 0x2c, 0x30, 0x22, 0xd0,
        ],
    ),
    ("version-4-key-12-evolution", &[0xd7, 0xa0, 0x22, 0xd0]),
    (
        "version-4-key-12-skip-field",
        &[0x58, 0x38, 0x00, 0x04, 0xd7, 0xa0, 0x22, 0xd0],
    ),
    (
        "version-7-key-15-evolution",
        &[0xc8, 0xe2, 0x00, 0x45, 0xa0],
    ),
    (
        "version-7-key-15-skip-field",
        &[0x58, 0x38, 0x00, 0x05, 0xc8, 0xe2, 0x00, 0x45, 0xa0],
    ),
    (
        "size-five-groups-evolution",
        &[
            0x00, 0x42, 0x01, 0xfe, 0xff, 0x7f, 0xe0, 0x2a, 0xb0, 0x22, 0xd0,
        ],
    ),
    (
        "size-five-groups-skip-field",
        &[
            0x58, 0x38, 0x00, 0x0b, 0x00, 0x42, 0x01, 0xfe, 0xff, 0x7f, 0xe0, 0x2a, 0xb0, 0x22,
            0xd0,
        ],
    ),
    (
        "duration-three-groups-evolution",
        &[0x00, 0x50, 0x01, 0x00, 0x10, 0x00, 0x20, 0x00, 0x22, 0xd0],
    ),
    (
        "duration-three-groups-skip-field",
        &[
            0x58, 0x38, 0x00, 0x0a, 0x00, 0x50, 0x01, 0x00, 0x10, 0x00, 0x20, 0x00, 0x22, 0xd0,
        ],
    ),
    (
        "reserved-bit-evolution",
        &[0x00, 0x60, 0x16, 0x20, 0x00, 0x22, 0xd0],
    ),
    (
        "reserved-bit-skip-field",
        &[
            0x58, 0x38, 0x00, 0x07, 0x00, 0x60, 0x16, 0x20, 0x00, 0x22, 0xd0,
        ],
    ),
    ("fill-11-evolution", &[0x00, 0x11, 0x6b]),
    (
        "fill-11-skip-field",
        &[0x58, 0x38, 0x00, 0x03, 0x00, 0x11, 0x6b],
    ),
    (
        "protection-cut-evolution",
        &[0x02, 0xc2, 0x04, 0xaa, 0xbb, 0x04, 0x66, 0x00],
    ),
    (
        "protection-cut-skip-field",
        &[
            0x58, 0x38, 0x00, 0x08, 0x02, 0xc2, 0x04, 0xaa, 0xbb, 0x04, 0x66, 0x00,
        ],
    ),
];

/// The inputs of every target, by its name.
#[derive(Debug, Default)]
pub struct Seeds {
    sets: BTreeMap<&'static str, Vec<Vec<u8>>>,
}

/// At most `n` of `all`, spread from the first to the last: the metadata at
/// the head of a programme is not the metadata in the middle of it.
fn spread<T>(mut all: Vec<T>, n: usize) -> Vec<T> {
    if all.len() <= n || n < 2 {
        all.truncate(n);
        return all;
    }
    let last = all.len() - 1;
    let mut keep: Vec<usize> = (0..n).map(|i| i * last / (n - 1)).collect();
    keep.dedup();
    let mut index = 0;
    all.retain(|_| {
        index += 1;
        keep.contains(&(index - 1))
    });
    all
}

impl Seeds {
    /// No seeds yet.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The seeds of `target`; none for a name that is not a target's.
    #[must_use]
    pub fn of(&self, target: &str) -> &[Vec<u8>] {
        self.sets.get(target).map_or(&[], Vec::as_slice)
    }

    /// Seeds in all.
    #[must_use]
    pub fn len(&self) -> usize {
        self.sets.values().map(Vec::len).sum()
    }

    /// No stream has given a seed.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    fn push(&mut self, target: &'static str, seed: Vec<u8>) {
        let set = self.sets.entry(target).or_default();
        if !seed.is_empty() && !set.contains(&seed) {
            set.push(seed);
        }
    }

    /// The payloads of a container the pipeline reads, each a seed of its
    /// parser's.
    fn push_payloads(&mut self, container: &Container) {
        for payload in &container.payloads {
            match payload.id {
                container::PAYLOAD_ID_OAMD => self.push("oamd_parse", payload.data.clone()),
                container::PAYLOAD_ID_JOC => self.push("joc_params", payload.data.clone()),
                _ => {}
            }
        }
    }

    /// Cuts a TrueHD or MLP stream: a run of access units from its first
    /// major sync for the unit parser, for the extractor and for the decoder
    /// at each presentation it carries, and the Evolution frames of a few of
    /// its units with the payloads in them.
    pub fn add_truehd(&mut self, stream: &[u8]) {
        let units = units_of(stream);
        let Some(start) = units.iter().position(|u| u.has_major_sync) else {
            return;
        };
        let mut run = Vec::new();
        for unit in units[start..].iter().take(RUN_UNITS) {
            if !run.is_empty() && run.len() + unit.bytes.len() > RUN_BYTES {
                break;
            }
            run.extend_from_slice(&unit.bytes);
        }
        self.push("truehd_unit", run.clone());
        self.push("truehd_unit_repaired", run.clone());
        self.push("verdict_parity", run.clone());
        self.push("truehd_extract", [&[READ][..], &run].concat());
        // the one pass, under each policy of a change of configuration
        self.push("truehd_multi", [&[0u8][..], &run].concat());
        self.push("truehd_multi", [&[1u8][..], &run].concat());
        // sections of one unit and of seven, under each policy
        self.push("truehd_threads", [&[0u8][..], &run].concat());
        self.push("truehd_threads", [&[13u8][..], &run].concat());
        // the same with nothing changed, and with each bit that says which
        // substreams a presentation has: the last two of byte 12 past
        // `format_info` and the first six of the one after it
        for (k, bit) in [u8::MAX].into_iter().chain(102..110).enumerate() {
            for which in 1..3 {
                let how = if k % 2 == 0 { 0 } else { 13 };
                self.push(
                    "truehd_threads_repaired",
                    [&[bit, which, how][..], &run].concat(),
                );
            }
        }
        self.push("stream_push", [&[7u8][..], &run].concat());
        self.push("pipeline_push", [&[7u8][..], &run].concat());
        // a limit the run passes, and one it stays under
        self.push("spool_merge", [&[0u8][..], &run].concat());
        self.push("spool_merge", [&[255u8][..], &run].concat());
        if let Ok((first, _)) = AccessUnit::parse(&units[start].bytes, None)
            && let Some(sync) = &first.major_sync
        {
            for presentation in 0..4u8 {
                if Decoder::new(sync, usize::from(presentation)).is_ok() {
                    let seed = [&[presentation][..], &run].concat();
                    self.push("truehd_decode", seed.clone());
                    self.push("truehd_decode_repaired", seed);
                }
            }
        }

        let mut config: Option<StreamConfig> = None;
        let mut frames = Vec::new();
        for unit in &units {
            let Ok((parsed, next)) = AccessUnit::parse(&unit.bytes, config.as_ref()) else {
                continue;
            };
            config = Some(next);
            if let Some(frame) = parsed.extra.as_ref().and_then(|e| e.evolution_frame()) {
                frames.push(frame.to_vec());
            }
        }
        for frame in spread(frames, PIECES) {
            if let Ok(container) = container::parse_evolution(&frame) {
                self.push_payloads(&container);
            }
            self.push("emdf_container", frame);
        }
    }

    /// Cuts an AC-3 or E-AC-3 stream: its first frames one by one and as a
    /// run, and the EMDF containers in the skip fields of a few of its frames
    /// with the payloads in them.
    pub fn add_ac3(&mut self, stream: &[u8]) {
        let frames = frames_of(stream);
        let mut run = Vec::new();
        for frame in frames.iter().take(PIECES) {
            self.push("eac3_frame", frame.to_vec());
        }
        for frame in &frames {
            if !run.is_empty() && run.len() + frame.len() > RUN_BYTES {
                break;
            }
            run.extend_from_slice(frame);
        }
        self.push("eac3_program", run.clone());
        if !run.is_empty() {
            self.push("eac3_program_config", [&[0u8][..], &run].concat());
            self.push("stream_push", [&[3u8][..], &run].concat());
            self.push("pipeline_push", [&[3u8][..], &run].concat());
        }
        self.push("verdict_parity", run);

        let mut containers = Vec::new();
        for frame in &frames {
            let mut decoder = oadec_eac3::Decoder::new(Options {
                dither: false,
                tpnp: true,
                ecpl_full: false,
                block_info: true,
                samples: true,
            });
            let mut skip = Vec::new();
            if let Ok(Some(decoded)) = decoder.decode(frame) {
                skip.extend(decoded.skip_fields.concat());
            }
            while let Ok(Some(decoded)) = decoder.flush() {
                skip.extend(decoded.skip_fields.concat());
            }
            // the payload bytes may hold the sync word again; what parses is
            // a container
            for at in 0..skip.len().saturating_sub(3) {
                if skip[at..at + 2] == container::EMDF_SYNCWORD.to_be_bytes()
                    && let Ok((_, declared)) = container::parse_emdf_with_sync(&skip[at..])
                {
                    // the sync word and the length, then the bytes the length
                    // declares
                    containers.push(skip[at..at + 4 + declared].to_vec());
                    break;
                }
            }
        }
        for bytes in spread(containers, PIECES) {
            if let Ok((container, _)) = container::parse_emdf_with_sync(&bytes) {
                self.push_payloads(&container);
            }
            self.push("emdf_container", bytes);
        }
    }

    /// A stream that begins with channels alone and has JOC objects behind
    /// them, for the target that reads the objects: two frames of 5.1, and
    /// those of an authored scene for as long as a run is.
    pub fn add_leading_channels(&mut self) {
        let five = include_bytes!("../../oadec-eac3/tests/fixtures/eac3-51-hybrid-coupled.ec3");
        let scene = include_bytes!("../../oadec-cli/tests/fixtures/authored-scene.ec3");
        let mut run = frames_of(five)[..2].concat();
        for frame in frames_of(scene) {
            if run.len() + frame.len() > RUN_BYTES {
                break;
            }
            run.extend_from_slice(frame);
        }
        self.push("pipeline_push", [&[3u8][..], &run].concat());
    }

    /// Adds the streams `oadec-synth` writes from its recipes and its probes,
    /// each cut to a run, for the target that takes whole streams and asks
    /// every command about them. They carry syntax no fixture does: matrices
    /// of every kind, substreams that say different things of one channel,
    /// frames whose delta bit allocation is in force, and what a standard
    /// forbids or says twice.
    ///
    /// It also adds every OAMD payload of [`OAMD_WRITTEN`] and [`OAMD_DOLBY`]
    /// to `oamd_parse`: payloads no fixture cut reaches (reserved codes,
    /// statuses 10 and 11, beds, extended elements) and the ones a Dolby
    /// encoder wrote.
    pub fn add_written(&mut self) {
        for (_, bytes) in OAMD_WRITTEN.iter().chain(OAMD_DOLBY) {
            self.push("oamd_parse", bytes.to_vec());
        }
        for (_, bytes) in EMDF_WRITTEN {
            self.push("emdf_container", bytes.to_vec());
        }
        self.push("master_damf", crate::masters::damf());
        self.push("master_damf", crate::masters::damf_short());
        self.push("master_adm", crate::masters::adm(Odd::default()));
        for (long, comment, short) in [
            (true, false, false),
            (false, true, false),
            (false, false, true),
            (true, false, true),
        ] {
            let odd = Odd {
                long,
                comment,
                short,
            };
            self.push("master_adm", crate::masters::adm(odd));
        }
        let truehd = oadec_synth::RECIPES
            .iter()
            .chain(oadec_synth::PROBES.iter().map(|probe| &probe.recipe));
        for recipe in truehd {
            let Ok(stream) = recipe.make().stream() else {
                continue;
            };
            let mut run = Vec::new();
            for unit in units_of(&stream.bytes).iter().take(RUN_UNITS) {
                if !run.is_empty() && run.len() + unit.bytes.len() > RUN_BYTES {
                    break;
                }
                run.extend_from_slice(&unit.bytes);
            }
            self.push("verdict_parity", run);
        }
        let ac3 = oadec_synth::AC3_RECIPES
            .iter()
            .chain(oadec_synth::AC3_PROBES.iter().map(|probe| &probe.recipe));
        for recipe in ac3 {
            let (layout, frames) = recipe.make();
            let Ok(stream) = oadec_synth::ac3::write_ac3(&layout, &frames) else {
                continue;
            };
            let whole = RUN_BYTES / stream.frame_bytes.max(1);
            let run = stream.bytes[..(whole.max(1) * stream.frame_bytes).min(stream.bytes.len())]
                .to_vec();
            self.push("verdict_parity", run);
        }
    }

    /// Cuts every stream of a directory, told by its extension, in the order
    /// of the names.
    pub fn from_dir(dir: &Path) -> io::Result<Self> {
        let mut paths: Vec<_> = std::fs::read_dir(dir)?
            .map(|entry| entry.map(|e| e.path()))
            .collect::<io::Result<_>>()?;
        paths.sort();
        let mut seeds = Self::new();
        for path in paths {
            match path.extension().and_then(|e| e.to_str()) {
                Some("thd" | "mlp") => seeds.add_truehd(&std::fs::read(&path)?),
                Some("ac3" | "ec3" | "eac3") => seeds.add_ac3(&std::fs::read(&path)?),
                _ => {}
            }
        }
        seeds.add_written();
        seeds.add_leading_channels();
        seeds.add_matroska();
        seeds.add_mp4();
        Ok(seeds)
    }

    /// Small Matroska files that hold between them everything the reader
    /// has a branch for: each lacing, a stripped header, groups with their
    /// durations, unknown sizes, a list of tracks at the end behind two
    /// `SeekHead`s, tracks that are refused, and timestamps that go back.
    /// The first byte is the target's.
    pub fn add_matroska(&mut self) {
        use mkv::{
            AUDIO, BLOCK, BLOCK_DURATION, BLOCK_GROUP, CLUSTER, CUES, ENCODING, ENCODINGS, INFO,
            Lacing, SEEK_HEAD, SEGMENT, TIMESTAMP, TRACKS, VIDEO, VOID, block, cluster, ebml, el,
            el_unknown, info, simple, track, uint,
        };
        let frames: [&[u8]; 4] = [&[1; 40], &[2; 300], &[3; 7], &[4; 40]];
        let mut files = Vec::new();
        for lacing in [Lacing::None, Lacing::Xiph, Lacing::Fixed, Lacing::Ebml] {
            let laced = match lacing {
                Lacing::None => &frames[..1],
                Lacing::Fixed => &[frames[0], frames[3]],
                _ => &frames[..],
            };
            let tracks = [
                track(1, VIDEO, "V_MPEG4/ISO/AVC", &[]),
                track(2, AUDIO, "A_TRUEHD", &uint(0x23_e383, 833_333)),
            ];
            let group = [
                el(BLOCK, &block(2, 3, lacing, laced)),
                uint(BLOCK_DURATION, 4),
            ];
            let blocks = [
                simple(1, 0, Lacing::None, &[&[9; 60]]),
                simple(2, 0, lacing, laced),
                el(VOID, &[0; 5]),
                el(BLOCK_GROUP, &group.concat()),
            ];
            files.push(mkv::file(
                &tracks,
                &[cluster(50, &blocks), cluster(20, &blocks)],
            ));
        }
        let delay = uint(0x56aa, 6_500_000);
        let speed = el(0x23_314f, &0.5f64.to_be_bytes());
        let stripped = [mkv::stripping(&[0x0b, 0x77]), delay, speed].concat();
        let zlib = el(ENCODINGS, &el(ENCODING, &el(0x5034, &uint(0x4254, 0))));
        let tracks = [
            track(300, AUDIO, "A_EAC3", &stripped),
            track(3, AUDIO, "A_AC3", &zlib),
            track(4, AUDIO, "A_AC3", &el(0x536e, b"name")),
        ];
        let open: Vec<u8> = (0..3)
            .flat_map(|i| {
                let blocks = [
                    uint(TIMESTAMP, i * 10),
                    simple(300, -1, Lacing::Xiph, &frames),
                    simple(4, 0, Lacing::None, &frames[1..2]),
                ];
                el_unknown(CLUSTER, &blocks.concat())
            })
            .collect();
        let head = [info(1_000_000), el(TRACKS, &tracks.concat())].concat();
        let body = [&head[..], &open, &el(CUES, &[0; 20])].concat();
        files.push([ebml(), el_unknown(SEGMENT, &body)].concat());
        // SeekHead, clusters, SeekHead, Info, Tracks
        let seek_head = |id: u32, at: usize| {
            let position = el(0x53ac, &(at as u64).to_be_bytes());
            let seek = [el(0x53ab, &id.to_be_bytes()), position].concat();
            el(SEEK_HEAD, &el(0x4dbb, &seek))
        };
        let clusters = cluster(7, &[simple(4, 0, Lacing::None, &frames[..1])]);
        let len = seek_head(TRACKS, 0).len();
        let second = len + clusters.len();
        let body = [
            seek_head(SEEK_HEAD, second),
            clusters.clone(),
            seek_head(TRACKS, second + len + info(1_000_000).len()),
            head,
        ];
        files.push([ebml(), el(SEGMENT, &body.concat())].concat());
        // SeekHead, Tracks, clusters, and behind them the Info or the second
        // SeekHead the first leads to: a pipe opens this one too. Whole, and
        // cut in what is behind.
        let tracks = el(TRACKS, &tracks.concat());
        let last = len + tracks.len() + clusters.len();
        for (id, behind) in [(INFO, info(2_000_000)), (SEEK_HEAD, seek_head(INFO, 0))] {
            let body = [
                seek_head(id, last),
                tracks.clone(),
                clusters.clone(),
                behind,
            ];
            let whole = [ebml(), el_unknown(SEGMENT, &body.concat())].concat();
            files.push(whole[..whole.len() - 2].to_vec());
            files.push(whole);
        }
        // the longest header the shortest frame may have, and a frame too
        // short for it
        let long = track(1, AUDIO, "A_AC3", &mkv::stripping(&[5; 320]));
        let blocks = [
            simple(1, 0, Lacing::Fixed, &[frames[0]; 9]),
            simple(1, 0, Lacing::Xiph, &frames),
        ];
        files.push(mkv::file(&[long], &[cluster(0, &blocks)]));
        for file in files {
            for first in [0, 200] {
                self.push("mkv_demux", [&[first][..], &file].concat());
            }
        }
    }

    /// Small MP4 files that hold between them everything the reader has a
    /// branch for: the ways to write sizes and offsets, tables before the
    /// media data and behind them, samples of more than one frame, tracks
    /// that are refused, and fragments whose offsets and defaults come from
    /// each place they can. The first byte is the target's.
    pub fn add_mp4(&mut self) {
        use mp4::{
            FROM_MOOF, SIZE, Trak, ac3_frame, bx, dinf, first, fragment, full, hdlr, last, mvex,
            sizes, sound, stsd, syncframe, table, tfdt, tfhd, trun, units, words,
        };
        let units = units();
        let of = sizes(&units);
        let media = units.concat();
        let core: Vec<Vec<u8>> = (0..5).map(ac3_frame).collect();
        let joint: Vec<Vec<u8>> = (1..5u8)
            .map(|i| [syncframe(64, i), syncframe(40, i)].concat())
            .collect();
        let mut files = Vec::new();
        for each in [1, 3] {
            let mut trak = Trak::new(1, b"mlpa", &of, each);
            files.push(first(&[trak.clone()], &[], &media));
            trak.long = true;
            let edits = [1000, u32::MAX, 0x1_0000, 5000, 96, 0x1_0000];
            trak.edts = bx(b"edts", &table(b"elst", 2, &edits));
            trak.in_mdia = full(b"elng", 0, 0, b"tr-TR\0");
            trak.stts = table(b"stts", 2, &[2, 40, 5, 80]);
            files.push(last(&[trak], &[], &media));
        }
        let mut one = Trak::new(1, b"ac-3", &sizes(&core), 2);
        one.sizes = full(b"stsz", 0, 0, &words(&[128, 5]));
        files.push(first(&[one], &[], &core.concat()));
        for (bits, packed) in [
            (4, &[0x68, 0x80][..]),
            (8, &[6, 8, 8]),
            (16, &[0, 6, 0, 8, 0, 8]),
        ] {
            let mut trak = Trak::new(1, b"ec-3", &[6, 8, 8], 2);
            let head = words(&[bits, 3]);
            trak.sizes = full(b"stz2", 0, 0, &[&head, packed].concat());
            let frames = [syncframe(6, 1), syncframe(8, 2), syncframe(8, 3)];
            files.push(last(&[trak], &[], &frames.concat()));
        }
        // two tracks in turn, and others that are refused
        let mut video = Trak::new(1, b"avc1", &[50; 4], 1);
        let mut audio = Trak::new(2, b"ec-3", &sizes(&joint), 1);
        let mut turns = Vec::new();
        for (i, sample) in joint.iter().enumerate() {
            video.offsets[i] = turns.len() as u64;
            turns.extend([0xee; 50]);
            audio.offsets[i] = turns.len() as u64;
            turns.extend(sample);
        }
        let entry = |kind, boxes: &[u8]| stsd(&[bx(kind, &sound(1, 1, boxes))]);
        let mut hidden = Trak::new(3, b"mlpa", &[], 1);
        hidden.stsd = entry(b"mlpa", &bx(b"sinf", &bx(b"frma", b"mlpa")));
        let mut away = Trak::new(4, b"mlpa", &[], 1);
        away.dinf = dinf(0);
        away.hdlr = hdlr(b"soun", b"\x05Sound");
        files.push(first(&[video, audio, hidden, away], &[], &turns));
        // fragments
        let empty = [Trak::new(1, b"avc1", &[], 1), Trak::new(2, b"mlpa", &[], 1)];
        let init = first(&empty, &mvex(&[[1, 1, 1, 50], [2, 1, 40, 0]]), &[]);
        let shared = [&[0xee; 50][..], &media].concat();
        let picture = |flags: u32, base: i64| {
            let run = full(b"trun", 0, 1, &words(&[1, base as u32]));
            [tfhd(1, flags, &[]), run].concat()
        };
        let flagged = |base: i64| {
            let runs = [trun(&of[..3], Some(50), base), trun(&of[3..], None, 0)].concat();
            let sound = [tfhd(2, FROM_MOOF, &[]), tfdt(80), runs].concat();
            vec![picture(FROM_MOOF, base), sound]
        };
        let implied = |base: i64| {
            // the flags of the first
            let run = [words(&[7, 0]), words(&of)].concat();
            let run = full(b"trun", 0, SIZE | 0x4, &run);
            let sound = [tfhd(2, 0x28, &words(&[80, 0])), run].concat();
            vec![picture(0, base), sound]
        };
        let stated = |base: i64| {
            // the flags of each sample
            let entries: Vec<u32> = of.iter().flat_map(|&size| [40, size, 0, 1]).collect();
            let data = [words(&[7, base as u32 + 50 - 9]), words(&entries)].concat();
            let run = full(b"trun", 1, SIZE | 0xd01, &data);
            let base = (init.len() as u64 + 9).to_be_bytes();
            vec![[tfhd(2, 1, &base), run].concat()]
        };
        files.push([&init[..], &fragment(stated, &shared)].concat());
        let two = [fragment(flagged, &shared), fragment(implied, &shared)].concat();
        files.push([&init[..], &two].concat());
        // samples in the tables first, and a cut
        let begun = Trak::new(2, b"mlpa", &of, 2);
        let begun = first(&[begun], &mvex(&[[1, 1, 1, 50], [2, 1, 40, 0]]), &media);
        let whole = [begun, two].concat();
        files.push(whole[..whole.len() - 700].to_vec());
        files.push(whole);
        for file in files {
            for first in [0, 200] {
                self.push("mp4_demux", [&[first][..], &file].concat());
            }
        }
    }

    /// Writes the seeds as a libFuzzer corpus: a directory per target under
    /// `dir`, a file per seed named by a digest of its bytes. Returns the
    /// number of files written.
    pub fn write_corpus(&self, dir: &Path) -> io::Result<usize> {
        let mut written = 0;
        for (target, seeds) in &self.sets {
            let into = dir.join(target);
            std::fs::create_dir_all(&into)?;
            for seed in seeds {
                std::fs::write(into.join(format!("seed-{:016x}", fnv1a(seed))), seed)?;
                written += 1;
            }
        }
        Ok(written)
    }
}

/// FNV-1a over `bytes`, 64 bits: a name for a seed, not a check on it.
#[must_use]
pub fn fnv1a(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |hash, &byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
    })
}

fn units_of(stream: &[u8]) -> Vec<Unit> {
    let mut extractor = Extractor::new();
    extractor.push(stream);
    let mut units = Vec::new();
    while let Ok(Some(unit)) = extractor.next_unit() {
        units.push(unit);
    }
    if let Ok((rest, _)) = extractor.finish() {
        units.extend(rest);
    }
    units
}

/// The syncframes of a stream, one after another from its first byte.
fn frames_of(stream: &[u8]) -> Vec<&[u8]> {
    let mut frames = Vec::new();
    let mut at = 0;
    while let Some(rest) = stream.get(at..)
        && let Ok(header) = FrameHeader::parse(rest)
        && let Some(frame) = rest.get(..header.frame_bytes)
        && !frame.is_empty()
    {
        frames.push(frame);
        at += frame.len();
    }
    frames
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::TARGETS;
    use oadec_emdf::joc::{Joc, SparseReading};
    use oadec_emdf::oamd::Oamd;

    fn fixtures() -> Seeds {
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../oadec-cli/tests/fixtures");
        Seeds::from_dir(Path::new(dir)).expect("the fixtures are in the repository")
    }

    #[test]
    fn the_fixtures_give_every_target_seeds() {
        let seeds = fixtures();
        for (name, _) in TARGETS {
            assert!(!seeds.of(name).is_empty(), "{name} has no seed");
        }
        assert!(seeds.of("no such target").is_empty());
        // nothing is cut for a target that does not exist
        let known: usize = TARGETS.iter().map(|(name, _)| seeds.of(name).len()).sum();
        assert_eq!(known, seeds.len());
    }

    /// A seed its own parser refuses starts every run at the door.
    #[test]
    fn each_seed_is_read_by_the_parser_it_is_for() {
        let seeds = fixtures();
        for seed in seeds.of("truehd_unit") {
            let (unit, _) = AccessUnit::parse(seed, None).expect("a run starts at a major sync");
            assert!(unit.major_sync.is_some());
        }
        for seed in seeds.of("truehd_extract") {
            assert_eq!(seed[0], READ);
            assert!(units_of(&seed[1..]).len() >= 2, "a run is more than a unit");
        }
        for seed in seeds.of("truehd_decode") {
            let units = units_of(&seed[1..]);
            let (first, _) = AccessUnit::parse(&units[0].bytes, None).unwrap();
            let mut decoder =
                Decoder::new(first.major_sync.as_ref().unwrap(), usize::from(seed[0])).unwrap();
            let mut samples = 0;
            for unit in &units {
                samples += decoder
                    .decode(&unit.bytes)
                    .expect("a fixture decodes")
                    .pcm
                    .len();
            }
            assert!(samples > 0);
        }
        // Two of the hand-written containers are refused in both carriages,
        // as they are written to be: a payload size past 32 bits, and a
        // protection that is cut. A third is refused as an Evolution frame:
        // the reserved bit after an E-AC-3 `smploffst` is the `read_more`
        // bit of the Evolution field, which then reads on into what follows.
        // Every other container seed opens.
        let broken = [
            "size-five-groups-evolution",
            "size-five-groups-skip-field",
            "protection-cut-evolution",
            "protection-cut-skip-field",
            "reserved-bit-evolution",
        ];
        // The list is what may be refused; each of the four written to be
        // refused is refused, in both carriages, and for what it was
        // written for: the cut protection as `ProtectionTruncated` by the
        // parser of its own carriage, the size past 32 bits as another
        // error (round 7 fix, P2).
        for name in &broken[..4] {
            let (_, bytes) = EMDF_WRITTEN
                .iter()
                .find(|(n, _)| n == name)
                .unwrap_or_else(|| panic!("{name} is not written"));
            let evolution = container::parse_evolution(bytes);
            let skip_field = container::parse_emdf_with_sync(bytes);
            assert!(
                evolution.is_err() && skip_field.is_err(),
                "{name} opens: {:?} {:?}",
                evolution.map(|_| ()),
                skip_field.map(|_| ())
            );
            let own = if name.ends_with("-evolution") {
                evolution.err()
            } else {
                skip_field.err()
            };
            let cut = matches!(own, Some(container::ContainerError::ProtectionTruncated(_)));
            assert_eq!(
                cut,
                name.starts_with("protection-cut-"),
                "{name}: {}",
                own.map(|e| e.to_string()).unwrap_or_default()
            );
        }
        for seed in seeds.of("emdf_container") {
            if container::parse_evolution(seed).is_err()
                && container::parse_emdf_with_sync(seed).is_err()
            {
                let name = EMDF_WRITTEN
                    .iter()
                    .find(|(_, bytes)| *bytes == seed.as_slice())
                    .map(|(name, _)| *name);
                assert!(
                    name.is_some_and(|n| broken.contains(&n)),
                    "a container seed that does not open: {name:?}"
                );
            }
        }
        for (name, bytes) in EMDF_WRITTEN {
            assert!(
                seeds
                    .of("emdf_container")
                    .iter()
                    .any(|seed| seed.as_slice() == bytes),
                "{name} is not among the seeds"
            );
        }
        // The written OAMD payloads include some the parser may refuse
        // whole: three reserved codes after which the payload cannot be
        // aligned (round 6 decision), and the two vectors sent in the array
        // order round 6 did not keep (element N-1 first), which are not
        // meant for the parser. Every other OAMD seed parses.
        let refused = [
            "reserved-sample-offset-code-3.bin",
            "reserved-intermediate-spatial-format-idx-6.bin",
            "reserved-intermediate-spatial-format-idx-7.bin",
            "vector-v3a.bin",
            "vector-v4a.bin",
        ];
        for seed in seeds.of("oamd_parse") {
            if Oamd::parse(seed).is_err() {
                let name = OAMD_WRITTEN
                    .iter()
                    .find(|(_, bytes)| *bytes == seed.as_slice())
                    .map(|(name, _)| *name);
                assert!(
                    name.is_some_and(|n| refused.contains(&n)),
                    "an OAMD seed the parser refuses: {name:?}"
                );
            }
        }
        for seed in seeds.of("joc_params") {
            Joc::parse(seed, SparseReading::Measured).expect("a payload of a fixture parses");
        }
        for seed in seeds.of("eac3_frame") {
            let header = FrameHeader::parse(seed).expect("a frame of a fixture");
            assert_eq!(header.frame_bytes, seed.len());
        }
        for seed in seeds.of("eac3_program") {
            assert!(frames_of(seed).len() >= 2, "a run is more than a frame");
        }
    }

    #[test]
    fn both_carriages_of_a_container_and_both_payloads_are_among_the_seeds() {
        let seeds = fixtures();
        let containers = seeds.of("emdf_container");
        assert!(
            containers
                .iter()
                .any(|c| container::parse_evolution(c).is_ok())
        );
        assert!(
            containers
                .iter()
                .any(|c| container::parse_emdf_with_sync(c).is_ok())
        );
        // object metadata rides in both carriages, JOC in the second only
        assert!(seeds.of("oamd_parse").len() >= 2);
        assert!(!seeds.of("joc_params").is_empty());
    }

    /// One of the seeds has channels alone before its objects: a reader that is
    /// asked for them is told where the objects come in, one that is not
    /// refuses the stream.
    #[test]
    fn r22_p2_a_seed_begins_with_channels_alone() {
        use oadec_engine::object_stream::{
            ObjectError, ObjectEvent, ObjectFinding, ObjectSink, ObjectStreamOptions, SinkResult,
            decode_object_reader,
        };
        struct Begins(usize);
        impl ObjectSink for Begins {
            fn on_event(&mut self, event: ObjectEvent<'_>) -> SinkResult {
                if let ObjectEvent::Finding(ObjectFinding::ObjectsBegin { .. }) = event {
                    self.0 += 1;
                }
                Ok(())
            }
        }
        let begins = |seed: &[u8]| {
            let mut options = ObjectStreamOptions::default();
            let refused = decode_object_reader(&seed[1..], &options, &mut Begins(0));
            options.leading_channels = true;
            let mut sink = Begins(0);
            let end = decode_object_reader(&seed[1..], &options, &mut sink);
            matches!(refused, Err(ObjectError::NoObjects)) && end.is_ok() && sink.0 == 1
        };
        let seeds = fixtures();
        let of: Vec<_> = seeds.of("pipeline_push").iter().collect();
        assert_eq!(of.iter().filter(|seed| begins(seed)).count(), 1);
    }

    #[test]
    fn a_seed_is_cut_once_however_often_its_stream_is_given() {
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../oadec-cli/tests/fixtures");
        let stream = std::fs::read(Path::new(dir).join("truehd-20-44k.thd")).unwrap();
        let mut seeds = Seeds::new();
        seeds.add_truehd(&stream);
        let once = seeds.len();
        seeds.add_truehd(&stream);
        assert!(once > 0);
        assert_eq!(seeds.len(), once);
    }

    #[test]
    fn spreading_keeps_the_ends_and_the_order() {
        assert_eq!(spread((0..10).collect(), 4), [0, 3, 6, 9]);
        assert_eq!(spread((0..3).collect(), 6), [0, 1, 2]);
        assert_eq!(spread((0..100).collect(), 2), [0, 99]);
        assert_eq!(spread((0..5).collect(), 1), [0]);
        assert_eq!(spread(Vec::<u8>::new(), 3), Vec::<u8>::new());
    }

    #[test]
    fn a_stream_that_is_no_stream_gives_nothing() {
        let mut seeds = Seeds::new();
        seeds.add_truehd(&[0x55; 4096]);
        seeds.add_ac3(&[0x55; 4096]);
        seeds.add_truehd(&[]);
        seeds.add_ac3(&[]);
        assert!(seeds.is_empty());
    }

    /// Each has a track that is read, and all but the one that is cut are
    /// read to their end without a word.
    #[test]
    fn the_mp4_seeds_are_files_that_are_read() {
        use std::io::Read;
        let mut cut = 0;
        for seed in fixtures().of("mp4_demux") {
            let demux = oadec_mp4::Demux::probe_seekable(std::io::Cursor::new(&seed[1..]));
            let demux = demux.expect("it opens");
            let track = demux.tracks().iter().find(|t| t.unsupported.is_none());
            let key = track.expect("one is read").key();
            let mut reader = demux.select(key).unwrap();
            let mut bytes = Vec::new();
            cut += u32::from(reader.read_to_end(&mut bytes).is_err());
            assert!(!bytes.is_empty());
        }
        // the one that is cut, twice
        assert_eq!(cut, 2);
    }

    /// Tables that a file has and a pipe does not hold are no difference
    /// between the two that would matter.
    #[test]
    fn a_pipe_may_refuse_the_tables_of_an_mp4_file() {
        let count = oadec_mp4::limits::TABLES as usize / 4 + 1;
        let trak = mp4::Trak::new(1, b"mlpa", &vec![8; count], count);
        let file = mp4::first(&[trak], &[], &mp4::unit(8, true, 0));
        let demux = oadec_mp4::Demux::probe(&file[..]).unwrap();
        let key = demux.tracks()[0].key();
        let refused = demux.select(key);
        assert!(matches!(
            refused,
            Err(oadec_mp4::Error::TablesTooLarge { .. })
        ));
        crate::targets::mp4_demux(&[&[255], &file[..]].concat());
    }

    #[test]
    fn the_corpus_is_a_directory_per_target() {
        let seeds = fixtures();
        let dir = std::env::temp_dir().join(format!("oadec-fuzz-corpus-{}", std::process::id()));
        let written = seeds.write_corpus(&dir).unwrap();
        assert_eq!(written, seeds.len());
        for (name, _) in TARGETS {
            let files = std::fs::read_dir(dir.join(name)).unwrap().count();
            assert_eq!(files, seeds.of(name).len(), "{name}");
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
