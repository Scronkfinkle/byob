//! A headless byob parks until it gets a signal: Ctrl+C or SIGTERM must quit it the way
//! Quit does (ending incognito chats, whose folders go), not kill it on the spot.

#![cfg(unix)]

use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

#[test]
fn sigterm_quits_a_headless_byob_cleanly() {
    let home = tempfile::tempdir().unwrap();
    let runtime = tempfile::tempdir().unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_byob"))
        .args(["--headless", "127.0.0.1:0", "--inference-url", "http://127.0.0.1:9/v1"])
        .env("BYOB_HOME", home.path())
        .env("XDG_RUNTIME_DIR", runtime.path())
        .env("RUST_LOG", "warn")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // Up once it says where the browser UI is.
    let mut lines = BufReader::new(child.stderr.take().unwrap()).lines();
    let up = lines.by_ref().map_while(Result::ok).any(|l| l.contains("browser UI at"));
    assert!(up, "byob didn't start");
    std::thread::spawn(move || lines.for_each(drop));

    nix::sys::signal::kill(nix::unistd::Pid::from_raw(i32::try_from(child.id()).unwrap()), nix::sys::signal::Signal::SIGTERM).unwrap();
    let started = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if started.elapsed() > Duration::from_secs(20) {
            let _ = child.kill();
            panic!("byob didn't quit on SIGTERM");
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    assert_eq!(status.code(), Some(0), "byob was killed instead of quitting: {status:?}");
}
