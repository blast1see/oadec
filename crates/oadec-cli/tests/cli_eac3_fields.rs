//! `oadec eac3-fields --json`, the hidden command that says where each part of
//! every E-AC-3 syncframe sits. The positions are checked against the frame's
//! own bytes and against the syntax of ETSI TS 102 366 V1.4.1 (Annex E), not
//! against a second reading by the same parser: the sync word is `0x0B77` at
//! bit 0, `dialnorm` is the 5 bits after the 45 bits of `syncinfo` and the
//! start of `bsi` (clause E.1.2.2), `frmsiz` is the frame's length in words
//! minus one, `crc2` is the last 16 bits of the frame, and a skip field is
//! `skipl` bytes long.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::Value;

fn fixture(crate_dir: &str, name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join(crate_dir)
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

fn fields(path: &Path) -> Value {
    let out = oadec(&["eac3-fields", "--json", path.to_str().unwrap()]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).expect("JSON")
}

fn bits(bytes: &[u8], at: usize, n: usize) -> u64 {
    (0..n).fold(0, |v, i| {
        let p = at + i;
        (v << 1) | u64::from(bytes[p / 8] >> (7 - p % 8) & 1)
    })
}

fn range(v: &Value) -> (usize, usize) {
    let a = v.as_array().expect("a range");
    (
        a[0].as_u64().unwrap() as usize,
        a[1].as_u64().unwrap() as usize,
    )
}

#[test]
fn every_frame_of_the_authored_scene_is_listed_with_its_bytes() {
    let path = fixture("oadec-cli", "authored-scene.ec3");
    let data = std::fs::read(&path).unwrap();
    let doc = fields(&path);
    assert_eq!(doc["schema"], "oadec-eac3-fields/1");
    let frames = doc["frames"].as_array().unwrap();
    assert_eq!(frames.len(), 63);
    assert_eq!(doc["sync_errors"], 0);
    let mut next = 0u64;
    for f in frames {
        assert_eq!(
            f["offset"].as_u64().unwrap(),
            next,
            "frames follow each other"
        );
        next += f["bytes"].as_u64().unwrap();
    }
    assert_eq!(next as usize, data.len());
}

#[test]
fn the_fixed_bsi_fields_stand_where_the_syntax_puts_them() {
    let path = fixture("oadec-cli", "authored-scene.ec3");
    let data = std::fs::read(&path).unwrap();
    for f in fields(&path)["frames"].as_array().unwrap() {
        let off = f["offset"].as_u64().unwrap() as usize;
        let frame = &data[off..off + f["bytes"].as_u64().unwrap() as usize];
        let bsi = &f["bsi"];
        assert_eq!(range(&bsi["syncword"]["span"]), (0, 16));
        assert_eq!(bits(frame, 0, 16), 0x0B77);
        assert_eq!(range(&bsi["frmsiz"]["span"]), (21, 32));
        assert_eq!(bits(frame, 21, 11) as usize, frame.len() / 2 - 1);
        // syncinfo (16) + strmtyp 2 + substreamid 3 + frmsiz 11 + fscod 2 +
        // numblkscod 2 + acmod 3 + lfeon 1 + bsid 5 = 45 (clause E.1.2.2)
        assert_eq!(range(&bsi["dialnorm"]["span"]), (45, 50));
        // `oadec info` reads dialnorm 26 from this stream's parsed bsi; here
        // it is read at the position the syntax gives
        assert_eq!(bits(frame, 45, 5), 26);
        assert_eq!(bsi["dialnorm"]["value"], 26);
        assert!(f.get("bsi_disagrees").is_none());
    }
}

#[test]
fn blocks_skip_fields_containers_and_the_tail_nest_as_the_syntax_says() {
    let path = fixture("oadec-cli", "authored-scene.ec3");
    let data = std::fs::read(&path).unwrap();
    for f in fields(&path)["frames"].as_array().unwrap() {
        let off = f["offset"].as_u64().unwrap() as usize;
        let frame = &data[off..off + f["bytes"].as_u64().unwrap() as usize];
        let n = frame.len() * 8;
        let fl = &f["fields"];
        assert_eq!(fl["crc_ok"], true);
        let blocks = fl["blocks"].as_array().unwrap();
        assert_eq!(blocks.len(), 6);
        let mut prev_end = None;
        let mut skips = Vec::new();
        for b in blocks {
            if let Some(p) = prev_end {
                assert_eq!(
                    b["start"].as_u64().unwrap() as usize,
                    p,
                    "blocks are contiguous"
                );
            }
            let end = b["end"].as_u64().unwrap() as usize;
            let (ms, me) = range(&b["mantissas"]);
            assert_eq!(me, end, "the mantissas close the block");
            if !b["skip"].is_null() {
                let (s, e) = range(&b["skip"]);
                let (ls, le) = range(&b["skipl"]["span"]);
                assert_eq!(le - ls, 9);
                assert_eq!(
                    bits(frame, ls, 9) as usize * 8,
                    e - s,
                    "skipl counts the bytes"
                );
                assert_eq!(ls, b["skiple"]["bit"].as_u64().unwrap() as usize + 1);
                assert_eq!(s, le);
                assert_eq!(ms, e, "the mantissas follow the skip field");
                skips.push((s, e));
            } else {
                assert!(ms <= end);
            }
            prev_end = Some(end);
        }
        let audio_end = fl["audio_end"].as_u64().unwrap() as usize;
        assert_eq!(Some(audio_end), prev_end);
        let containers = fl["emdf"].as_array().unwrap();
        assert_eq!(containers.len(), 1, "one EMDF container a frame");
        for c in containers {
            let (cs, ce) = range(&c["span"]);
            assert!(
                skips.iter().any(|&(s, e)| s <= cs && ce <= e),
                "inside a skip field"
            );
            assert_eq!(bits(frame, cs, 16), 0x5838, "EMDF sync word (clause H.2.1)");
            assert_eq!(
                bits(frame, cs + 16, 16) as usize * 8 + 32,
                ce - cs,
                "declared length"
            );
            let (bs, be) = range(&c["body"]);
            for p in c["payloads"].as_array().unwrap() {
                let (ps, pe) = range(&p["span"]);
                assert!(bs <= ps && pe <= be && (pe - ps) % 8 == 0);
            }
            let (ps, pe) = range(&c["protection"]["primary"]);
            assert_eq!(pe - ps, 32, "primary code 2 is 32 bits (Table H.2.5)");
            let (ss, se) = range(&c["protection"]["secondary"]);
            assert_eq!(
                (ss, se - ss),
                (pe, 8),
                "secondary code 1 is 8 bits, after the primary"
            );
            assert_eq!(se, be, "the protection closes the container");
        }
        let tail = &fl["tail"];
        assert_eq!(range(&tail["crc2"]), (n - 16, n));
        assert_eq!(tail["crcrsv"]["bit"].as_u64().unwrap() as usize, n - 17);
        assert_eq!(tail["auxdatae"]["bit"].as_u64().unwrap() as usize, n - 18);
        assert_eq!(tail["auxdatae"]["value"], 0);
        assert_eq!(range(&fl["waste"]), (audio_end, n - 18));
        // 3/2 with LFE at 48 kHz: bsmod 3, copyrightb 1, origbs 1, dsurexmod 2
        // (acmod >= 6), audprodie 1, sourcefscod 1 = 9 bits after infomdate
        // (clause E.1.2.2)
        let at = fl["infomdate"]["bit"].as_u64().unwrap() as usize;
        assert_eq!(fl["infomdate"]["value"], 1);
        assert_eq!(bits(frame, at, 1), 1);
        assert_eq!(range(&fl["infomdat"]), (at + 1, at + 10));
        assert!(range(&fl["infomdat"]).1 <= fl["bsi_end"].as_u64().unwrap() as usize);
    }
}

#[test]
fn a_frame_without_informational_metadata_has_no_infomdat_span() {
    let path = fixture("oadec-eac3", "eac3-20-coupled.ec3");
    let data = std::fs::read(&path).unwrap();
    for f in fields(&path)["frames"].as_array().unwrap() {
        let off = f["offset"].as_u64().unwrap() as usize;
        let frame = &data[off..];
        let fl = &f["fields"];
        let at = fl["infomdate"]["bit"].as_u64().unwrap() as usize;
        assert_eq!(bits(frame, at, 1), 0);
        assert!(fl["infomdat"].is_null());
    }
}

#[test]
fn an_ac3_frame_is_listed_without_fields() {
    let doc = fields(&fixture("oadec-eac3", "ac3-20-coupled.ac3"));
    for f in doc["frames"].as_array().unwrap() {
        assert_eq!(f["syntax"], "ac3");
        assert!(f.get("fields").is_none());
    }
}

#[test]
fn dependent_substreams_are_counted_in_their_group() {
    let doc = fields(&fixture("oadec-eac3", "eac3-71-tones.ec3"));
    let frames = doc["frames"].as_array().unwrap();
    let parts: Vec<u64> = frames.iter().map(|f| f["part"].as_u64().unwrap()).collect();
    assert!(
        parts.contains(&1),
        "the 7.1 stream carries a dependent substream"
    );
    for (i, f) in frames.iter().enumerate() {
        if f["part"] == 1 {
            assert_eq!(frames[i - 1]["group"], f["group"]);
        }
    }
}

#[test]
fn the_command_insists_on_json_and_is_hidden() {
    let path = fixture("oadec-cli", "authored-scene.ec3");
    let out = oadec(&["eac3-fields", path.to_str().unwrap()]);
    assert_eq!(out.status.code(), Some(2));
    let help = oadec(&["--help"]);
    assert!(!String::from_utf8_lossy(&help.stdout).contains("eac3-fields"));
}
