//! `--log <file>`: a plain-text trace of what the device threads see and do
//! (button events, the action taken, prompt playback), for tracking down a
//! problem. Off unless asked for; nothing is written otherwise.

use std::io::Write;
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

static FILE: OnceLock<(Instant, Mutex<std::fs::File>)> = OnceLock::new();

pub fn open(path: &str) {
    if let Ok(f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = FILE.set((Instant::now(), Mutex::new(f)));
        line(format_args!("log started"));
    }
}

pub fn line(a: std::fmt::Arguments) {
    if let Some((t, f)) = FILE.get() {
        if let Ok(mut f) = f.lock() {
            let _ = writeln!(f, "{:9.3} {a}", t.elapsed().as_secs_f32());
        }
    }
}

/// One line in the `--log` file, if there is one.
#[macro_export]
macro_rules! trace {
    ($($a:tt)*) => { $crate::tracelog::line(format_args!($($a)*)) };
}
