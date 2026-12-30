//! Turning speech into text: the models and where they run, the download of the models, the user's own words and
//! punctuation said aloud. No windows and no Wayland, so the tests run anywhere.

#![cfg_attr(not(test), warn(clippy::print_stderr, clippy::print_stdout))]

pub mod download;
pub mod engine;
pub mod pieces;
mod race;
pub mod spoken;
pub mod words;
