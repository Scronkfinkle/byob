//! `byob-cli`: byob from a terminal on Windows.
//!
//! `byob.exe` is a windowed program there, so opening it doesn't open a terminal too. The
//! price: started from a terminal, it can't write to it (`byob --help` prints nothing, and
//! `byob --headless` runs on without a word). `byob-cli.exe`, next to it in the download, is a
//! console program that runs `byob.exe` with the same arguments and this terminal's input and
//! output, waits for it, and exits as it does; Ctrl+C stops it. Elsewhere `byob` is already a
//! terminal program, and this just runs it.
#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable))]

use std::path::PathBuf;
use std::process::{Command, ExitCode};
use std::sync::{Arc, Mutex, PoisonError};

/// byob's file, next to this one.
fn byob() -> Result<PathBuf, String> {
    let me = std::env::current_exe().map_err(|e| format!("couldn't find where byob-cli is: {e}"))?;
    let name = if cfg!(windows) { "byob.exe" } else { "byob" };
    let path = me.with_file_name(name);
    if path.is_file() { Ok(path) } else { Err(format!("there's no {name} next to {}", me.display())) }
}

fn run() -> Result<ExitCode, String> {
    let path = byob()?;
    let child = Command::new(&path).args(std::env::args_os().skip(1)).spawn().map_err(|e| format!("couldn't start {}: {e}", path.display()))?;
    let child = Arc::new(Mutex::new(child));
    // Ctrl+C reaches this console program, not byob (it has no console): stop byob too.
    let on_stop = Arc::clone(&child);
    if let Err(e) = ctrlc::set_handler(move || {
        let _ = on_stop.lock().unwrap_or_else(PoisonError::into_inner).kill();
    }) {
        eprintln!("byob-cli: Ctrl+C won't stop byob: {e}");
    }
    loop {
        let status = child.lock().unwrap_or_else(PoisonError::into_inner).try_wait().map_err(|e| format!("waiting for byob: {e}"))?;
        if let Some(status) = status {
            return Ok(match status.code() {
                Some(0) => ExitCode::SUCCESS,
                Some(code) => ExitCode::from(u8::try_from(code).unwrap_or(1)),
                None => ExitCode::FAILURE,
            });
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

fn main() -> ExitCode {
    run().unwrap_or_else(|e| {
        eprintln!("byob-cli: {e}");
        ExitCode::FAILURE
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn byob_is_looked_for_next_to_this_program() {
        let err = super::byob().unwrap_err();
        assert!(err.contains("next to"), "{err}");
    }
}
