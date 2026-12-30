//! Puts text into other programs. The typing service does that (`vendor/cosmic-ext-typing`); other apps share it. This
//! is the connection to it, with what it last said about the focused text field.

use std::path::PathBuf;
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::time::{Duration, Instant};

use cosmic_ext_typing::client::{Client, Lines};
use cosmic_ext_typing::proto::{Ask, FieldState, Line, Outcome};

use super::input::{In, Inbox};

/// The service answers within half a second, and a computer may be busy.
const ANSWER: Duration = Duration::from_secs(3);
/// When the service could not be started, it is tried again after this long.
const AGAIN: Duration = Duration::from_secs(5);
/// Text typed as keys takes a few milliseconds for each character.
const PER_KEY: Duration = Duration::from_millis(10);

/// The focused window. Two values are equal when they are the same window; the default means that none is known.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Focused {
    /// The service counts the windows, and another one counts anew.
    connection: u32,
    window: u32,
    pub app: String,
}

type Opened = (Client, Lines);

pub struct Hand {
    inbox: Inbox,
    to: Option<Client>,
    from: Receiver<Line>,
    coming: Option<Receiver<Opened>>,
    connection: u32,
    pub field: FieldState,
    /// Another program is the desktop's input method.
    pub blocked: bool,
    /// The service ended badly too often. It cannot tell when the shortcut is let go.
    pub keyboard_off: bool,
    let_go: bool,
    held: bool,
    quiet: bool,
}

/// In the package's own folder, or beside a program that was built here.
fn program() -> PathBuf {
    let exe = std::env::current_exe().unwrap_or_default();
    let packaged = exe.with_file_name("../lib").join(crate::BINARY).join("typing");
    if packaged.exists() {
        packaged
    } else {
        exe.with_file_name("typing")
    }
}

impl Hand {
    /// Connects in the background. The service starts if it does not run.
    pub fn new(inbox: Inbox) -> Hand {
        let mut h = Hand {
            inbox,
            to: None,
            from: channel().1,
            coming: None,
            connection: 0,
            field: FieldState::default(),
            blocked: false,
            keyboard_off: false,
            let_go: false,
            held: false,
            quiet: false,
        };
        h.open();
        h
    }

    fn attach(&mut self, (client, lines): (Client, Lines)) {
        let (tx, rx) = channel();
        let inbox = self.inbox.clone();
        std::thread::spawn(move || {
            for line in lines {
                if tx.send(line).is_err() {
                    return;
                }
                inbox.put(In::Typing);
            }
            drop(tx);
            inbox.put(In::Typing);
        });
        self.from = rx;
        self.connection += 1;
        (self.held, self.quiet, self.keyboard_off) = (false, false, false);
        self.to = Some(client);
        self.ask(Ask::Watch);
    }

    /// Takes in what has arrived. True: the service is a new one, which knows of no dictation yet.
    pub fn news(&mut self) -> bool {
        while self.to.is_some() {
            match self.from.try_recv() {
                Ok(line) => self.note(line),
                Err(std::sync::mpsc::TryRecvError::Empty) => return false,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    cosmic_ext_log::warning!("typing-service-lost", "The typing service ended; connecting again");
                    self.to = None;
                    self.field = FieldState::default();
                    self.open();
                }
            }
        }
        match self.coming.as_ref().map(Receiver::try_recv) {
            Some(Ok(opened)) => {
                self.coming = None;
                self.attach(opened);
                true
            }
            _ => false,
        }
    }

    /// Until it works: a busy computer may need longer than one try waits.
    fn open(&mut self) {
        let (tx, rx) = channel();
        self.coming = Some(rx);
        let inbox = self.inbox.clone();
        std::thread::spawn(move || {
            let mut missing = false;
            loop {
                match Client::open(&program()) {
                    Ok(opened) => {
                        if missing {
                            cosmic_ext_log::info!("typing-service-back", "The typing service answers again");
                        }
                        break drop(tx.send(opened));
                    }
                    Err(e) if !std::mem::replace(&mut missing, true) => cosmic_ext_log::warning!(
                        "typing-service-missing",
                        "The typing service did not start, trying again: {:?}",
                        e.kind()
                    ),
                    Err(_) => {}
                }
                std::thread::sleep(AGAIN);
            }
            inbox.put(In::Typing);
        });
    }

    fn note(&mut self, line: Line) {
        match line {
            Line::Field(f) => self.field = f,
            Line::Blocked { on } => self.blocked = on,
            Line::LetGo => (self.let_go, self.held) = (true, false),
            Line::KeyboardOff => self.keyboard_off = true,
            _ => {}
        }
    }

    fn ask(&mut self, what: Ask) -> Option<u64> {
        self.to.as_ref()?.ask(what).ok()
    }

    /// Asks and waits for the answer. Whatever else arrives meanwhile is noted.
    fn answer(&mut self, what: Ask) -> Outcome {
        let keys = match &what {
            Ask::Type { text, .. } => text.chars().count() as u32,
            _ => 0,
        };
        let Some(number) = self.ask(what) else {
            return Outcome::NotDelivered;
        };
        let until = Instant::now() + ANSWER + PER_KEY * keys;
        loop {
            match self.from.recv_timeout(until.saturating_duration_since(Instant::now())) {
                Ok(Line::Answer { n, outcome }) if n == number => return outcome,
                Ok(line) => self.note(line),
                Err(_) => {
                    cosmic_ext_log::error!("typing-service-silent", "No answer from the typing service");
                    return Outcome::NotDelivered;
                }
            }
        }
    }

    pub fn connected(&self) -> bool {
        self.to.is_some()
    }

    pub fn focused(&self) -> Focused {
        if self.field.window == 0 {
            return Focused::default();
        }
        Focused {
            connection: self.connection,
            window: self.field.window,
            app: self.field.app.clone(),
        }
    }

    /// A window switch leaves a moment without a field.
    pub fn wait_for_field(&mut self, limit: Duration) {
        let until = Instant::now() + limit;
        while !self.field.active {
            match self.from.recv_timeout(until.saturating_duration_since(Instant::now())) {
                Ok(line) => self.note(line),
                Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => return,
            }
        }
    }

    /// Starts or stops watching for the way up of the shortcut. False: that cannot be watched.
    pub fn hold(&mut self, on: bool) -> bool {
        if on {
            self.let_go = false;
            self.held = self.answer(Ask::Hold { on }) == Outcome::Done;
        } else if std::mem::take(&mut self.held) {
            self.ask(Ask::Hold { on });
        }
        self.held || self.let_go || !on
    }

    /// Whether the shortcut was let go since the last time.
    pub fn take_let_go(&mut self) -> bool {
        std::mem::take(&mut self.let_go)
    }

    /// No abbreviation of another app expands during a dictation.
    pub fn quiet(&mut self, on: bool) {
        if self.quiet != on && self.ask(Ask::Quiet { on }).is_some() {
            self.quiet = on;
        }
    }

    /// Text that is not final, at the cursor. An empty one clears it.
    pub fn live(&mut self, text: String) {
        let window = Some(self.field.window);
        self.ask(Ask::Live { text, window });
    }

    /// Puts text into the text field of the window that has the focus now, or types it there as keys.
    pub fn put(&mut self, text: String, as_keys: bool) -> bool {
        let window = Some(self.field.window);
        self.answer(if as_keys {
            Ask::Type { text, window, back: 0 }
        } else {
            Ask::Insert {
                text,
                window,
                back: 0,
                careful: false,
            }
        }) == Outcome::Done
    }

    /// For another program, wherever the focus is.
    pub fn insert_anywhere(&mut self, text: String) -> Outcome {
        self.answer(Ask::Insert {
            text,
            window: None,
            back: 0,
            careful: false,
        })
    }
}
