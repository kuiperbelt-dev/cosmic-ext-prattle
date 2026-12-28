//! The control socket of the service. Each line is one JSON value.
//!
//! The shortcut's `start`, the window and other programs send `Request`s. A client that asked to `Watch` gets every
//! `Event` from then on, first the current state.

use serde::{Deserialize, Serialize};
use std::io::{self, BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Request {
    /// The shortcut: listen until its Super, Ctrl or Alt key goes up.
    Start,
    /// The window's Talk button: listen until `Stop`, with the text going to the window.
    Try,
    Stop,
    /// Ends a dictation without a text.
    Cancel,
    Watch,
    /// From the window: whether it has the focus.
    Focus(bool),
    /// The settings changed.
    Reload,
    /// Puts text into the focused field for a program that cannot, because only one input method can be connected.
    /// Answered with `Inserted`.
    Insert(String),
    Quit,
    /// The window's connection ended. Not sent: the service tells itself.
    #[serde(skip)]
    Gone,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Event {
    State(State),
    /// Dictation began. `here`: the text goes to the window.
    Listening {
        here: bool,
    },
    /// The microphone hears. Some send nothing but silence for half a second after they are opened.
    Hearing,
    /// The shortcut was tapped: it listens until the next tap of `key`.
    Latched {
        key: String,
    },
    /// The longest recording is nearly reached: it stops in this many seconds.
    Ending(u32),
    /// Loudness, 0 to 1.
    Level(f32),
    Live(String),
    /// The microphone sends nothing but silence, or sends sound after all.
    Muted(bool),
    /// The recording is over and the final text is being made.
    Thinking,
    Final {
        text: String,
        ms: u32,
        here: bool,
    },
    /// A text that could not be put anywhere. The window shows it.
    Kept(String),
    Trouble(Trouble),
    Inserted {
        inserted: bool,
        sensitive: bool,
    },
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct State {
    pub ready: bool,
    /// Another program holds the desktop's one input method slot.
    pub blocked: bool,
    /// The graphics card in use; none: the processor.
    pub gpu: Option<String>,
    /// A graphics card is being tested; until then the processor works.
    pub testing: bool,
    /// The speech models did not load.
    pub failed: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Trouble {
    StillStarting,
    Blocked,
    /// The recorder ended or never started.
    NoMicrophone,
    /// The microphone sends nothing but silence.
    Silent,
    PasswordField,
    /// There is nowhere to put the text; it is kept for the window.
    NoField,
    ModelsFailed,
    /// Dictation is switched off.
    Off,
    /// The typing service ended badly too often and does without the keyboard.
    KeyboardOff,
    /// The dictation ended without a word.
    NoSpeech,
    /// The user discarded the dictation; the text is kept.
    Discarded,
    /// The process with the models ended or hung.
    Failed,
}

/// How many texts that went nowhere are held on to.
const KEPT: usize = 3;

/// Puts `text` at the head of the kept ones. One already there moves up.
pub fn keep(texts: &mut Vec<String>, text: String) {
    texts.retain(|t| *t != text);
    texts.insert(0, text);
    texts.truncate(KEPT);
}

/// Gives a test its own service.
const SOCKET_VAR: &str = "PRATTLE_SOCKET";

pub fn socket_path() -> io::Result<PathBuf> {
    if let Some(p) = std::env::var_os(SOCKET_VAR) {
        return Ok(p.into());
    }
    let dir = std::env::var_os("XDG_RUNTIME_DIR").ok_or_else(|| io::Error::other("XDG_RUNTIME_DIR is not set"))?;
    Ok(PathBuf::from(dir).join(format!("{}.sock", crate::BINARY)))
}

/// Makes this process the service. None when one is running already. The lock is held as long as the file lives.
pub fn claim() -> io::Result<Option<(std::fs::File, UnixListener)>> {
    let socket = socket_path()?;
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(socket.with_extension("lock"))?;
    match lock.try_lock() {
        Ok(()) => {}
        Err(std::fs::TryLockError::WouldBlock) => return Ok(None),
        Err(std::fs::TryLockError::Error(e)) => return Err(e),
    }
    let _ = std::fs::remove_file(&socket);
    Ok(Some((lock, UnixListener::bind(socket)?)))
}

pub fn connect() -> io::Result<UnixStream> {
    UnixStream::connect(socket_path()?)
}

/// Whether the program at the other end belongs to another desktop than this one, such as one nested in a window. Both
/// can share the runtime folder, and with it this socket. A program that names no desktop counts as from this one.
pub fn from_another_desktop(client: &UnixStream) -> bool {
    let of = |pid: &str| {
        std::fs::read(format!("/proc/{pid}/environ"))
            .ok()
            .and_then(|e| display(&e))
    };
    let Ok(peer) = rustix::net::sockopt::socket_peercred(client) else {
        return false;
    };
    matches!(
        (of(&peer.pid.as_raw_nonzero().to_string()), of("self")),
        (Some(theirs), Some(ours)) if theirs != ours
    )
}

/// The Wayland socket that the environment of a process names.
fn display(environ: &[u8]) -> Option<PathBuf> {
    let value = |name: &str| {
        let mut all = environ.split(|b| *b == 0).filter_map(|v| std::str::from_utf8(v).ok());
        all.find_map(|v| v.strip_prefix(name)?.strip_prefix('='))
            .filter(|v| !v.is_empty())
    };
    Some(Path::new(value("XDG_RUNTIME_DIR").unwrap_or_default()).join(value("WAYLAND_DISPLAY")?))
}

pub fn send(mut to: &UnixStream, what: &impl Serialize) -> io::Result<()> {
    let mut line = serde_json::to_vec(what)?;
    line.push(b'\n');
    to.write_all(&line)
}

/// The values that arrive on `from`, until it closes. Lines this version does not know are skipped.
pub fn receive<T: for<'a> Deserialize<'a>>(from: UnixStream) -> impl Iterator<Item = T> {
    BufReader::new(from)
        .lines()
        .map_while(Result::ok)
        .filter_map(|l| serde_json::from_str(&l).ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_lines_other_programs_send_are_understood() {
        let (a, b) = UnixStream::pair().unwrap();
        (&a).write_all(b"\"start\"\nnonsense\n{\"insert\":\"two\\nlines\"}\n")
            .unwrap();
        drop(a);
        assert_eq!(
            receive::<Request>(b).collect::<Vec<_>>(),
            [Request::Start, Request::Insert("two\nlines".into())]
        );
    }

    #[test]
    fn a_desktop_is_known_by_its_wayland_socket() {
        let live = display(b"HOME=/h\0XDG_RUNTIME_DIR=/run/user/1000\0WAYLAND_DISPLAY=wayland-1\0");
        assert_eq!(live, Some("/run/user/1000/wayland-1".into()));
        assert_eq!(
            display(b"WAYLAND_DISPLAY=/run/user/1000/wayland-1\0XDG_RUNTIME_DIR=/tmp/x\0"),
            live
        );
        assert_ne!(
            display(b"XDG_RUNTIME_DIR=/run/user/1000\0WAYLAND_DISPLAY=wayland-11\0"),
            live
        );
        assert_eq!(display(b"XDG_RUNTIME_DIR=/run/user/1000\0WAYLAND_DISPLAY=\0"), None);
        assert_eq!(display(b"OLD_WAYLAND_DISPLAY=wayland-1\0"), None);
    }

    #[test]
    fn a_newer_kept_text_does_not_push_out_the_one_before() {
        let mut kept = vec![];
        for t in ["one", "two", "three", "two", "four"] {
            keep(&mut kept, t.to_string());
        }
        assert_eq!(kept, ["four", "two", "three"]);
    }

    #[test]
    fn an_answer_is_one_line() {
        let (a, b) = UnixStream::pair().unwrap();
        send(
            &a,
            &Event::Inserted {
                inserted: true,
                sensitive: false,
            },
        )
        .unwrap();
        drop(a);
        let lines: Vec<String> = BufReader::new(b).lines().map(Result::unwrap).collect();
        assert_eq!(lines, [r#"{"inserted":{"inserted":true,"sensitive":false}}"#]);
    }
}
