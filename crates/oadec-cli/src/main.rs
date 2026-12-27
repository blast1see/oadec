//! `oadec` command-line entry point.

use std::process::ExitCode;

/// The stack a command runs on, as large as the one Linux gives a process:
/// the one Windows gives, 1 MiB, is not enough for a build without
/// optimisation to read the options of every command. The thread is called
/// what the first one is, by which the progress line knows it.
const STACK: usize = 8 << 20;

fn main() -> ExitCode {
    let command = std::thread::Builder::new()
        .name("main".to_string())
        .stack_size(STACK)
        .spawn(|| oadec_cli::run(std::env::args_os()));
    match command.map(std::thread::JoinHandle::join) {
        Ok(Ok(code)) => code,
        Ok(Err(panic)) => std::panic::resume_unwind(panic),
        Err(error) => {
            eprintln!("oadec: no thread to run on: {error}");
            ExitCode::from(2)
        }
    }
}
