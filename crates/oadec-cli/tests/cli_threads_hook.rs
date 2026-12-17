//! `decode --threads N` with N of 2 and more has the threads of the decode
//! tell no panic of their own (`oadec_engine::threads::quiet_threads`): the
//! command line installs the process hook on its first threaded decode.
//! That hook passes every other panic to the hook that was in force before.
//! The test is a file of its own: the hook is the whole process's.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

/// Where the hook in force lives, which tells one hook from another.
fn hook_in_force() -> *const () {
    let hook = std::panic::take_hook();
    let at = std::ptr::from_ref(&*hook).cast::<()>();
    std::panic::set_hook(hook);
    at
}

#[test]
fn the_command_line_quiets_the_threads_of_a_decode_on_threads() {
    let input = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/authored-scene.mlp");
    let dir = std::env::temp_dir().join(format!("oadec-cli-threads-hook-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let out = dir.join("out.pcm");
    let told = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&told);
    std::panic::set_hook(Box::new(move |_| {
        count.fetch_add(1, Ordering::Relaxed);
    }));
    for (run, (threads, changed)) in [
        (None, false),
        (Some("1"), false),
        (Some("2"), true),
        (Some("16"), false),
    ]
    .into_iter()
    .enumerate()
    {
        let before = hook_in_force();
        let mut args = vec![
            "oadec",
            "decode",
            input.to_str().unwrap(),
            "-p",
            "3",
            "--format",
            "pcm",
        ];
        args.extend(["-o", out.to_str().unwrap()]);
        args.extend(threads.iter().flat_map(|n| ["--threads", n]));
        let code = oadec_cli::run(&args);
        assert_eq!(
            format!("{code:?}"),
            format!("{:?}", std::process::ExitCode::SUCCESS),
            "{threads:?}"
        );
        assert_eq!(hook_in_force() != before, changed, "{threads:?}");
        if matches!(threads, Some("2" | "16")) {
            assert!(
                oadec_engine::threads::worker_panic_was_quieted(),
                "{threads:?}"
            );
            assert_eq!(told.load(Ordering::Relaxed), run, "{threads:?}");
        }
        // The initial hook still tells each panic of another thread once.
        let _ = std::thread::spawn(|| panic!("told once")).join();
        assert_eq!(told.load(Ordering::Relaxed), run + 1, "{threads:?}");
    }
    let _ = std::panic::take_hook();
    let _ = std::fs::remove_dir_all(&dir);
}
