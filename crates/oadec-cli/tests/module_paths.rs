//! No `#[path]` stands inside an inline module of this repository.
//!
//! The path of a module declared in an inline module goes by way of a folder
//! of the inline module's name. Where that folder is not there, Windows takes
//! the `..` off the text of the path and finds the file; Unix does not, and
//! neither the build nor `cargo fmt` gets past it (round 20). A lint run on
//! Windows for a Unix target reads the files as Windows does, so it says
//! nothing: only the text of the source does, and it is read here.

use std::path::{Path, PathBuf};

/// The lines, counted from 1, that give a module's path from inside a block.
/// `cargo fmt --check` holds the indentation, so an attribute that does not
/// start its line is inside one. `cfg_attr` can carry a path as well.
fn paths_in_blocks(source: &str) -> Vec<usize> {
    source
        .lines()
        .enumerate()
        .filter(|(_, line)| {
            let attribute = line.trim_start();
            attribute.len() < line.len()
                && (attribute.starts_with("#[path = ")
                    || attribute.starts_with("#[cfg_attr(") && attribute.contains(" path = "))
        })
        .map(|(k, _)| k + 1)
        .collect()
}

/// Every Rust file under `dir`, but for what a build leaves (`target`,
/// `target-*`).
fn sources(dir: &Path, found: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let entry = entry.unwrap();
        let path = entry.path();
        if entry.file_type().unwrap().is_dir() {
            if !entry.file_name().to_string_lossy().starts_with("target") {
                sources(&path, found);
            }
        } else if path.extension().is_some_and(|x| x == "rs") {
            found.push(path);
        }
    }
}

#[test]
fn no_module_path_is_given_inside_an_inline_module() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut files = Vec::new();
    for folder in ["crates", "docs", "fuzz", "tools"] {
        sources(&root.join(folder), &mut files);
    }
    assert!(
        files.iter().any(|f| f.ends_with("tests/module_paths.rs")),
        "the walk did not come by this file"
    );
    let mut wrong = Vec::new();
    for file in &files {
        for line in paths_in_blocks(&std::fs::read_to_string(file).unwrap()) {
            let name = file.strip_prefix(&root).unwrap().display();
            wrong.push(format!("{name}:{line}"));
        }
    }
    assert!(
        wrong.is_empty(),
        "a #[path] inside an inline module, which Unix looks for in a folder \
         that may not be there; declare the module at the top of the file: {wrong:?}"
    );
}

#[test]
fn a_path_is_told_by_where_it_stands() {
    let source = [
        "#[path = \"a.rs\"]",
        "mod a;",
        "mod inline {",
        "    #[path = \"../b.rs\"]",
        "    mod b;",
        "    #[cfg_attr(windows, path = \"../c.rs\")]",
        "    mod c;",
        "    #[cfg_attr(windows, allow(unused))]",
        "    mod d {}",
        "    // #[path = \"e.rs\"]",
        "}",
    ]
    .join("\n");
    assert_eq!(paths_in_blocks(&source), [4, 6]);
}
