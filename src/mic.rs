//! Microphones: the list for the settings, and recording from one.

use std::io::{self, Read};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub const RATE: usize = 16_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Microphone {
    pub name: String,
    pub label: String,
}

/// The microphones PulseAudio or PipeWire offers. What a speaker plays can be recorded too, and is left out.
pub fn list() -> Vec<Microphone> {
    let out = Command::new("pactl")
        .args(["-f", "json", "list", "sources"])
        .stdin(Stdio::null())
        .output();
    out.map(|o| parse(&o.stdout)).unwrap_or_default()
}

/// The PulseAudio name of the system's default microphone. Empty when none is told.
pub fn default_name() -> String {
    let out = Command::new("pactl")
        .arg("get-default-source")
        .stdin(Stdio::null())
        .output();
    out.map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default()
}

fn parse(json: &[u8]) -> Vec<Microphone> {
    let all: Vec<serde_json::Value> = serde_json::from_slice(json).unwrap_or_default();
    all.iter()
        .filter_map(|s| {
            let name = s["name"].as_str()?;
            let monitor = s["monitor_source"].as_str().is_some_and(|m| !m.is_empty())
                || s["properties"]["device.class"] == "monitor"
                || name.ends_with(".monitor");
            (!monitor).then(|| Microphone {
                name: name.to_string(),
                label: s["description"].as_str().unwrap_or(name).to_string(),
            })
        })
        .collect()
}

/// What the sound server still holds when the recording stops arrives within this time.
const TAIL: Duration = Duration::from_millis(120);

/// A recording in progress: 16 kHz mono sound arrives on `sound` until `stop` is set or it fails. The reading thread
/// watches `stop` itself, so nothing said later is recorded however busy the listener is.
pub struct Recorder {
    child: Arc<Mutex<Child>>,
    pub sound: Receiver<Vec<f32>>,
}

/// Replaces the recorder in tests: a shell command that writes 16 kHz mono s16le to stdout.
const RECORDER_VAR: &str = "PRATTLE_RECORDER";

impl Recorder {
    pub fn start(microphone: &str, stop: Arc<AtomicBool>) -> io::Result<Recorder> {
        let cmd = match std::env::var_os(RECORDER_VAR) {
            Some(test) => {
                let mut c = Command::new("sh");
                c.arg("-c").arg(test);
                c
            }
            None => {
                let mut c = Command::new("parec");
                c.args(["--format=s16le", "--rate=16000", "--channels=1", "--latency-msec=30"]);
                c.arg(format!("--client-name={}", crate::NAME));
                if !microphone.is_empty() {
                    c.arg(format!("--device={microphone}"));
                }
                c
            }
        };
        Recorder::run(cmd, stop)
    }
    /// A recorder that hears what a test sends.
    #[cfg(test)]
    pub fn fed(sound: Receiver<Vec<f32>>) -> io::Result<Recorder> {
        let child = Arc::new(Mutex::new(Command::new("true").spawn()?));
        Ok(Recorder { child, sound })
    }
    fn run(mut cmd: Command, stop: Arc<AtomicBool>) -> io::Result<Recorder> {
        let mut child = cmd
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let mut out = child.stdout.take().ok_or_else(|| io::Error::other("no output"))?;
        let (tx, sound) = channel();
        let child = Arc::new(Mutex::new(child));
        let recorder = child.clone();
        std::thread::spawn(move || {
            let (mut buf, mut odd) = ([0u8; 3200], None);
            let mut stopped = None::<Instant>;
            while let Ok(n @ 1..) = out.read(&mut buf) {
                if stopped.is_some_and(|t| t.elapsed() > TAIL) {
                    return;
                }
                if stopped.is_none() && stop.load(SeqCst) {
                    stopped = Some(Instant::now());
                    finish(&recorder);
                }
                let bytes: Vec<u8> = odd.take().into_iter().chain(buf[..n].iter().copied()).collect();
                if bytes.len() % 2 == 1 {
                    odd = bytes.last().copied();
                }
                let samples = bytes
                    .chunks_exact(2)
                    .map(|b| i16::from_le_bytes([b[0], b[1]]) as f32 / 32768.0);
                if tx.send(samples.collect()).is_err() {
                    return;
                }
            }
        });
        Ok(Recorder { child, sound })
    }
}

/// Asks the recorder to send what it still has and end.
fn finish(child: &Mutex<Child>) {
    let mut child = child.lock().unwrap_or_else(|e| e.into_inner());
    // Once waited for, its process id may belong to another program.
    if let Ok(None) = child.try_wait() {
        let _ = rustix::process::kill_process(rustix::process::Pid::from_child(&child), rustix::process::Signal::TERM);
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        let mut child = self.child.lock().unwrap_or_else(|e| e.into_inner());
        let _ = child.kill();
        let _ = child.wait();
    }
}

/// Loudness for a meter, 0 to 1: quiet speech shows, and loud speech stays below the top.
pub fn level(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let power = samples.iter().map(|s| s * s).sum::<f32>() / samples.len() as f32;
    let db = 10.0 * power.max(1e-10).log10();
    ((db + 50.0) / 45.0).clamp(0.0, 1.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn speakers_are_not_microphones() {
        let json = br#"[
            {"name":"out.monitor","description":"Monitor of Speaker","monitor_source":"out","properties":{"device.class":"monitor"}},
            {"name":"in.usb","description":"USB Microphone","monitor_source":"","properties":{"device.class":"sound"}},
            {"name":"in.bare"}]"#;
        let got = parse(json);
        assert_eq!(got.len(), 2);
        assert_eq!(
            (got[0].name.as_str(), got[0].label.as_str()),
            ("in.usb", "USB Microphone")
        );
        assert_eq!(got[1].label, "in.bare");
        assert_eq!(parse(b"not json"), []);
    }

    #[test]
    fn a_busy_listener_does_not_prolong_the_recording() {
        // Ignores the request to end, like a recorder that hangs.
        let mut cmd = Command::new("sh");
        cmd.args([
            "-c",
            "trap '' TERM; while :; do head -c 320 /dev/zero; sleep 0.01; done",
        ]);
        let stop = Arc::new(AtomicBool::new(false));
        let r = Recorder::run(cmd, stop.clone()).unwrap();
        assert_eq!(r.sound.recv_timeout(Duration::from_secs(10)).unwrap().len() % 160, 0);
        stop.store(true, SeqCst);
        std::thread::sleep(Duration::from_millis(800));
        let late: usize = r.sound.try_iter().map(|s| s.len()).sum();
        assert!(late <= 160 * 40, "{late} samples came after the stop");
        assert_eq!(r.sound.try_recv(), Err(std::sync::mpsc::TryRecvError::Disconnected));
    }

    #[test]
    fn silence_shows_nothing_and_full_sound_fills_the_meter() {
        assert_eq!(level(&[0.0; 100]), 0.0);
        assert_eq!(level(&[1.0; 100]), 1.0);
        // An amplitude of 0.0316 is -30 dB: 20 of the 45 dB between -50 and -5.
        assert!((level(&[0.031_622_8; 100]) - 0.4444).abs() < 0.001);
    }
}
