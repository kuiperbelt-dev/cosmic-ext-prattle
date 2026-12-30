//! Two short tones: rising when the microphone hears, falling when listening ends.

use std::io::{self, Write};
use std::process::{Command, Stdio};

const RATE: usize = 48_000;
/// Seconds per note.
const NOTE: f32 = 0.075;
/// Of full scale.
const LOUD: f32 = 0.18;
const LOW: f32 = 659.26;
const HIGH: f32 = 987.77;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    Listening,
    Done,
}

/// Replaces the player in tests: a shell command that takes 48 kHz mono s16le on stdin.
const PLAYER_VAR: &str = "PRATTLE_PLAYER";

/// Plays in the background. A computer without sound output goes without.
pub fn play(tone: Tone) {
    std::thread::spawn(move || {
        if let Err(e) = run(tone) {
            cosmic_ext_log::warning!("tone-failed", "No tone was played: {:?}", e.kind());
        }
    });
}

fn run(tone: Tone) -> io::Result<()> {
    let mut cmd = match std::env::var_os(PLAYER_VAR) {
        Some(test) => {
            let mut c = Command::new("sh");
            c.arg("-c").arg(test);
            c
        }
        None => {
            let mut c = Command::new("pacat");
            c.args([
                "--playback",
                "--raw",
                "--format=s16le",
                "--channels=1",
                "--latency-msec=30",
            ]);
            c.arg(format!("--rate={RATE}"))
                .arg(format!("--client-name={}", crate::NAME));
            c
        }
    };
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    let bytes: Vec<u8> = samples(tone).iter().flat_map(|s| s.to_le_bytes()).collect();
    let written = child.stdin.take().map_or(Ok(()), |mut i| i.write_all(&bytes));
    child.wait()?;
    written
}

fn samples(tone: Tone) -> Vec<i16> {
    let notes = match tone {
        Tone::Listening => [LOW, HIGH],
        Tone::Done => [HIGH, LOW],
    };
    let n = (NOTE * RATE as f32) as usize;
    notes
        .iter()
        .flat_map(|pitch| {
            (0..n).map(move |i| {
                let at = i as f32 / n as f32;
                // Each note swells and fades from and to nothing, so it does not click.
                let swell = (std::f32::consts::PI * at.sqrt()).sin();
                let wave = (std::f32::consts::TAU * pitch * i as f32 / RATE as f32).sin();
                (wave * swell * LOUD * f32::from(i16::MAX)) as i16
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// How often the wave goes up through zero: once per swing.
    fn swings(s: &[i16]) -> usize {
        s.windows(2).filter(|w| w[0] < 0 && w[1] >= 0).count()
    }

    #[test]
    fn listening_rises_and_done_falls() {
        // 0.15 s at 48 kHz.
        let (up, down) = (samples(Tone::Listening), samples(Tone::Done));
        assert_eq!((up.len(), down.len()), (7200, 7200));
        assert!(swings(&up[..3600]) + 15 < swings(&up[3600..]));
        assert!(swings(&down[..3600]) > swings(&down[3600..]) + 15);
    }

    #[test]
    fn a_tone_starts_and_ends_quietly() {
        let s = samples(Tone::Listening);
        assert!(s[0].abs() < 50 && s[7199].abs() < 200);
        let peak = s.iter().map(|x| x.abs()).max().unwrap();
        assert!((4000..=6000).contains(&peak), "{peak}");
    }
}
