//! The stack of the command.

/// As large as the one Linux gives a process: the one Windows gives, 1 MiB,
/// is not enough for a build without optimisation to read the options of
/// every command.
const STACK: usize = 8 << 20;

fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    let target = |what: &str| std::env::var(format!("CARGO_CFG_TARGET_{what}"));
    if target("OS").as_deref() == Ok("windows") {
        let option = match target("ENV").as_deref() {
            Ok("msvc") => format!("/STACK:{STACK}"),
            _ => format!("-Wl,--stack,{STACK}"),
        };
        println!("cargo::rustc-link-arg-bins={option}");
    }
}
