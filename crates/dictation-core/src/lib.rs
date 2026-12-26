//! Turning speech into text: the models and where they run, the download of the models, the user's own words and
//! punctuation said aloud. No windows and no Wayland, so the tests run anywhere.

#![cfg_attr(not(test), warn(clippy::print_stderr, clippy::print_stdout))]

#[macro_use]
mod say;
pub mod download;
pub mod engine;
pub mod pieces;
mod race;
pub mod spoken;
pub mod words;

/// A log line on stderr with the UTC time. Lines never hold what was said.
pub fn log(what: impl AsRef<str>) {
    let t = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    let s = t.as_secs();
    say!(
        "{:02}:{:02}:{:02}.{:03}Z {}",
        s / 3600 % 24,
        s / 60 % 60,
        s % 60,
        t.subsec_millis(),
        what.as_ref()
    );
}
