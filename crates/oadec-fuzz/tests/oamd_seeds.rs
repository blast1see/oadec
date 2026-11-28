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
