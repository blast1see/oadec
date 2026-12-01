//! The OAMD payloads `oadec-synth` keeps as files are seeds of `oamd_parse`,
//! byte for byte, and reach the corpus `write_corpus` writes.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use oadec_fuzz::seeds::{OAMD_DOLBY, OAMD_WRITTEN, Seeds};

fn synth_tests() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../oadec-synth/tests")
}

/// Every `.bin` of a directory, by name, with its bytes as they are on disk.
fn files(dir: &str) -> Vec<(String, Vec<u8>)> {
    let mut out: Vec<(String, Vec<u8>)> = std::fs::read_dir(synth_tests().join(dir))
        .expect("the payload directory")
        .map(|e| e.expect("an entry").path())
        .filter(|p| p.extension().is_some_and(|x| x == "bin"))
        .map(|p| {
            let name = p.file_name().unwrap().to_string_lossy().into_owned();
            let bytes = std::fs::read(&p).unwrap();
            (name, bytes)
        })
        .collect();
    out.sort();
    out
}

fn fixtures() -> Seeds {
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../oadec-cli/tests/fixtures");
    Seeds::from_dir(Path::new(dir)).expect("the fixtures are in the repository")
}

#[test]
fn the_embedded_payloads_are_the_files_on_disk() {
    for (dir, embedded) in [("oamd_seeds", OAMD_WRITTEN), ("oamd_anchor", OAMD_DOLBY)] {
        let on_disk = files(dir);
        let names: Vec<&str> = embedded.iter().map(|(n, _)| *n).collect();
        let disk_names: Vec<&str> = on_disk.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(
            names, disk_names,
            "{dir}: the embedded list and the directory"
        );
        for ((name, bytes), (_, disk)) in embedded.iter().zip(&on_disk) {
            assert_eq!(*bytes, disk.as_slice(), "{dir}/{name}");
        }
    }
}

#[test]
fn every_payload_file_is_a_seed_of_oamd_parse() {
    let seeds = fixtures();
    let set = seeds.of("oamd_parse");
    let mut all = files("oamd_seeds");
    all.extend(files("oamd_anchor"));
    let missing: Vec<&str> = all
        .iter()
        .filter(|(_, bytes)| !set.contains(bytes))
        .map(|(name, _)| name.as_str())
        .collect();
    assert!(missing.is_empty(), "not among the seeds: {missing:?}");

    let distinct: BTreeSet<&[u8]> = all.iter().map(|(_, b)| b.as_slice()).collect();
    let from_files = set
        .iter()
        .filter(|s| distinct.contains(s.as_slice()))
        .count();
    eprintln!(
        "oamd_parse: {} seeds; {} payload files, {} distinct payloads, {} of the seeds from them, {} cut from the fixtures alone",
        set.len(),
        all.len(),
        distinct.len(),
        from_files,
        set.len() - from_files
    );
    assert_eq!(from_files, distinct.len());
}

#[test]
fn the_corpus_holds_a_file_per_oamd_seed() {
    let seeds = fixtures();
    let dir = std::env::temp_dir().join(format!("oadec-fuzz-oamd-corpus-{}", std::process::id()));
    seeds.write_corpus(&dir).unwrap();
    let written: Vec<Vec<u8>> = std::fs::read_dir(dir.join("oamd_parse"))
        .unwrap()
        .map(|e| std::fs::read(e.unwrap().path()).unwrap())
        .collect();
    std::fs::remove_dir_all(&dir).unwrap();
    eprintln!("oamd_parse corpus: {} files", written.len());
    assert_eq!(written.len(), seeds.of("oamd_parse").len());
    for (name, bytes) in OAMD_WRITTEN.iter().chain(OAMD_DOLBY) {
        assert!(
            written.iter().any(|w| w.as_slice() == *bytes),
            "{name} is not in the corpus"
        );
    }
}

/// The round 7 seeds, each with what `Oamd::parse` makes of it: every one
/// parses (none is meant to be refused), and each carries what its name
/// says, as `Oamd::unread_elements` and `Oamd::reserved_values` read it.
#[test]
fn r7_seeds_parse_as_named() {
    use oadec_emdf::oamd::Oamd;
    let r7: Vec<&(&str, &[u8])> = OAMD_WRITTEN
        .iter()
        .filter(|(name, _)| name.starts_with("r7-"))
        .collect();
    assert_eq!(r7.len(), 16, "the round 7 seeds");
    for (name, bytes) in r7 {
        let oamd = Oamd::parse(bytes).unwrap_or_else(|e| panic!("{name} does not parse: {e}"));
        let u = oamd.unread_elements();
        let r = oamd.reserved_values();
        let carries = match *name {
            "r7-alternate-id-1.bin" => u.alternate_ids.len() == 1,
            "r7-div-code-0.bin" => r.divergence_codes == 1,
            "r7-extended-after-second-object.bin" => {
                u.repeated.len() == 1 && u.unread_extended.len() == 1
            }
            "r7-extended-before-object.bin" => u.unread_extended.len() == 1,
            "r7-global-trim-mode-3.bin" => r.global_trim_modes == 1,
            "r7-nonzero-element-padding.bin" => u.nonzero_padding.len() == 1,
            "r7-nonzero-trailing-padding.bin" => u.nonzero_trailing_padding,
            "r7-second-trim-element.bin" => u.repeated.len() == 1,
            "r7-size-3-and-div-mode-3.bin" => r.sizes == 1 && r.divergences == 1,
            "r7-trim-height-code-3.bin" | "r7-trim-surround-code-0.bin" => r.trim_codes == 1,
            "r7-trim-reserved-bits.bin" => u.nonzero_trim_reserved == 1,
            "r7-trim-surround-and-height-reserved.bin" => r.trim_codes == 2,
            "r7-unknown-id-3-discard.bin" => {
                u.unknown.len() == 1 && u.unknown[0].id == 3 && u.unknown[0].discard_unknown
            }
            "r7-unknown-ids-0-4-6-15.bin" => {
                u.unknown.iter().map(|e| e.id).collect::<Vec<_>>() == [0, 4, 6, 15]
            }
            "r7-zone-7.bin" => r.zones == 1,
            other => panic!("{other}: a round 7 seed with no expectation"),
        };
        assert!(carries, "{name}: {u:?} {r:?}");
    }
}
