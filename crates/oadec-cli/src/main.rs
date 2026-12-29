//! `oadec` command-line entry point.

use std::process::ExitCode;

fn main() -> ExitCode {
    // on a stack as large as `build.rs` asks for
    oadec_cli::run(std::env::args_os())
}
