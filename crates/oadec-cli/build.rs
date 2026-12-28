//! The stack of the command.

/// As large as the one a Linux system gives a process unless told otherwise.
/// The one a Windows program gets where it asks for none, 1 MiB, is not
/// enough for a build without optimisation to read the options of every
/// command. Elsewhere nothing is asked for here: on Linux the stack of the
/// first thread grows up to the limit the system sets (`ulimit -s`), whatever
/// the program says, and such a build needs that limit to be large enough.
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
