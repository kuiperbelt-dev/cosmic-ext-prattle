//! The service's main thread of events: the connection to the typing service, the state of a dictation, and what
//! clients ask for. It sleeps until one of them has something to say.

use std::io;
use std::os::unix::net::UnixStream;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::time::{Duration, Instant};

use cosmic_ext_typing::proto::{Before, FieldState, Outcome};
use dictation_core::engine;

use super::Outlet;
use super::hand::{Focused, Hand};
use super::hear::{Heard, Order};
use super::target::{self, Moment, Way};
use super::worker::Worker;
use crate::config::{Config, folders};
use crate::ipc::{self, Event, Request, State, Trouble};
use crate::keys::{self, Setup, Shortcut};
use crate::tones::{self, Tone};

/// Nobody talks for this long. The key is stuck, or a radio is on.
const MAX_HOLD: Duration = Duration::from_secs(30 * 60);
/// The user is told this long before that.
const WARNING: Duration = Duration::from_secs(15);
/// A shortcut let go sooner than this was tapped.
const TAP: Duration = Duration::from_millis(300);
/// A latched dictation stops when nothing at all was said for this long,
const NOTHING_SAID: Duration = Duration::from_secs(15);
/// or when it has been quiet for this long since.
const QUIET: Duration = Duration::from_secs(60);
/// Without news from the microphone for this long, the computer is too busy to say whether it is quiet.
const NEWS: Duration = Duration::from_secs(2);
/// A level above this is a voice, or at least no silence.
const LOUD: f32 = 0.4;
/// How long the final text may take, beside three times the length of the recording,
const PATIENCE: Duration = Duration::from_secs(30);
/// of which this much at most is still to be written.
const UNWRITTEN: Duration = Duration::from_secs(90);
/// How long a text field gets to come back before its text counts as undeliverable.
const FIELD_BACK: Duration = Duration::from_millis(500);

pub enum In {
    Request(Request, UnixStream),
    /// From the worker with this number.
    Heard(u32, Heard),
    WorkerEnded(u32),
    /// The typing service has said something.
    Typing,
    /// An update has replaced the program's file.
    Updated,
}

/// Why the service ends.
pub enum Ended {
    Quit,
    /// To start again as the updated program.
    Updated,
}

/// Sends to the event thread.
#[derive(Clone)]
pub struct Inbox(Sender<In>);

impl Inbox {
    pub fn new() -> (Inbox, Receiver<In>) {
        let (tx, rx) = channel();
        (Inbox(tx), rx)
    }
    pub fn put(&self, what: In) {
        let _ = self.0.send(what);
    }
}

/// Whether line breaks may go in. In a terminal one runs a command or sends a message. An app that does not report its
/// text may be a terminal, unless it is one of COSMIC's toolkit, whose text fields never do.
fn takes_lines(field: &FieldState) -> bool {
    field.active && !field.terminal && (field.reports_text || target::is_cosmic(&field.app))
}

/// The text as a field should get it. `lines`: see `takes_lines`.
fn fit(text: &str, before: Before, lines: bool) -> String {
    if lines {
        spaced(before, text)
    } else {
        spaced(before, &text.split_whitespace().collect::<Vec<_>>().join(" "))
    }
}

/// `text` with a space in front where one belongs after `before`.
fn spaced(before: Before, text: &str) -> String {
    if before == Before::Text && text.starts_with(|t: char| !t.is_whitespace()) {
        format!(" {text}")
    } else {
        text.to_string()
    }
}

/// What the last dictation left in front of the cursor, if it is still there.
fn follows(last: Option<&(Focused, Before)>, focused: &Focused, touched: bool) -> Option<Before> {
    last.filter(|(window, _)| !touched && window == focused).map(|l| l.1)
}

/// Two parts of what was said, one after the other.
fn follow(first: &str, then: &str) -> String {
    first.to_string() + &spaced(Before::of(first), then)
}

/// What becomes of the text at the end of a dictation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum End {
    /// It goes to the window's box.
    Window,
    /// Nothing was said.
    Nothing,
    /// It is kept, not put into any app.
    Discarded,
    /// It goes into the app, if there is a place for it.
    App,
}

/// `went_in`: some of the dictation is in the app already.
fn end(discard: bool, here: bool, text: &str, went_in: bool) -> End {
    if discard && !text.is_empty() {
        End::Discarded
    } else if !discard && text.is_empty() && !went_in {
        End::Nothing
    } else if here || discard || text.is_empty() {
        End::Window
    } else {
        End::App
    }
}

/// A dictation from its start until its text is delivered.
struct Dictation {
    began: Instant,
    stopped: Option<Instant>,
    /// Started by the window, which also says when to stop.
    by_window: bool,
    /// The text goes to the window.
    here: bool,
    /// The window that had the focus when the key went up.
    meant_for: Focused,
    /// A text field was there at the start.
    into_field: bool,
    /// A second tap or the bubble's Stop ended it.
    tapped: bool,
    /// The text is not wanted in the app. It is still made, and kept.
    discard: bool,
    /// The app shows live text at the cursor.
    inline: bool,
    shown: bool,
    /// The shortcut was tapped: this goes on until the next tap.
    latched: bool,
    /// The microphone hears.
    hears: bool,
    /// When something was last heard.
    spoke: Option<Instant>,
    /// When the microphone last sent sound, loud or not.
    listened: Option<Instant>,
    warned: bool,
    /// Whole sentences that are not in the app yet; for the window, all of them.
    waiting: String,
    /// A piece of it is in the app.
    went_in: bool,
    /// What was in front of the cursor at the start.
    first_after: Before,
    /// How the text ends that this dictation put into the app.
    wrote: Option<Before>,
    /// The window that had the focus at the start.
    started_in: Focused,
}

impl Dictation {
    /// When it has to stop, and after that, when its text has to be there.
    fn deadline(&self) -> Instant {
        match self.stopped {
            None => {
                let longest = self.began + MAX_HOLD;
                let quiet = self.spoke.map_or(self.began + NOTHING_SAID, |t| t + QUIET);
                let known = self.listened.is_none_or(|t| t + NEWS >= quiet);
                if self.latched && known {
                    longest.min(quiet)
                } else {
                    longest
                }
            }
            // A slow processor takes about as long as the recording.
            Some(t) => t + PATIENCE + 3 * t.duration_since(self.began).min(UNWRITTEN),
        }
    }
}

impl Dictation {
    /// What is in front of the cursor.
    fn before(&self, field: &FieldState) -> Before {
        if self.shown {
            // LibreOffice counts the live text as text before the cursor.
            self.wrote.unwrap_or(self.first_after)
        } else if field.reports_text {
            field.before
        } else {
            self.wrote.unwrap_or_default()
        }
    }
    /// What the text would meet if it went in now, with the focus on `focused`.
    fn moment(&self, field: &FieldState, focused: &Focused) -> Moment {
        // A recorder that ended by itself leaves no moment when the key went up.
        let moved = self.stopped.is_some() && self.meant_for != *focused;
        Moment {
            field: field.active,
            secret: field.secret,
            had_field: self.into_field,
            moved,
            other_window: self.started_in != *focused,
            tapped_here: self.tapped,
        }
    }
    fn warning(&self) -> Option<Instant> {
        (!self.warned && self.stopped.is_none()).then(|| self.began + MAX_HOLD - WARNING)
    }
}

pub struct Service {
    hand: Hand,
    now: Option<Dictation>,
    /// The window the last dictation went into, and how its text ended.
    last: Option<(Focused, Before)>,
    state: State,
    /// The window has the focus.
    window_focused: bool,
    config: Config,
    worker: Worker,
    out: Arc<Outlet>,
}

impl Service {
    pub fn new(config: Config, worker: Worker, out: Arc<Outlet>, inbox: Inbox) -> Service {
        let mut s = Service {
            hand: Hand::new(inbox),
            now: None,
            last: None,
            state: State::default(),
            window_focused: false,
            config,
            worker,
            out,
        };
        s.prepare();
        s.state.ready = true;
        s
    }

    /// Runs until the desktop goes away, a client asks to quit or there is an update.
    pub fn run(&mut self, inbox: Receiver<In>) -> io::Result<Ended> {
        let mut next = None;
        loop {
            while let Some(what) = next.take().or_else(|| inbox.try_recv().ok()) {
                self.typing_news();
                match what {
                    In::Request(Request::Quit, _) => {
                        self.worker.end();
                        return Ok(Ended::Quit);
                    }
                    In::Updated if self.now.is_none() && self.out.unused(&self.state) => {
                        self.worker.end();
                        return Ok(Ended::Updated);
                    }
                    In::Request(r, from) => self.request(r, from)?,
                    In::Heard(number, h) if number == self.worker.number => self.heard(h)?,
                    In::WorkerEnded(number) if number == self.worker.number => self.worker_failed("it ended")?,
                    In::Heard(..) | In::WorkerEnded(_) | In::Typing | In::Updated => {}
                }
            }
            self.typing_news();
            self.time_passed()?;
            self.hand.quiet(self.now.is_some());
            let wait = self
                .next_deadline()
                .map(|t| t.saturating_duration_since(Instant::now()) + Duration::from_millis(1));
            next = match wait {
                None => Some(inbox.recv().map_err(io::Error::other)?),
                Some(t) => match inbox.recv_timeout(t) {
                    Ok(what) => Some(what),
                    Err(RecvTimeoutError::Timeout) => None,
                    Err(e) => return Err(io::Error::other(e)),
                },
            };
        }
    }

    /// Takes in what the typing service has said.
    fn typing_news(&mut self) {
        let held = |d: &Dictation| d.stopped.is_none() && !d.latched && !d.by_window;
        // A new service in the middle of a dictation does not know that the shortcut is down.
        if self.hand.news() && self.now.as_ref().is_some_and(held) {
            self.hand.hold(true);
        }
        if self.state.blocked != self.hand.blocked {
            self.state.blocked = self.hand.blocked;
            self.out.state(self.state.clone());
        }
    }

    fn next_deadline(&self) -> Option<Instant> {
        let hold = self.now.as_ref().map(Dictation::deadline);
        let warning = self.now.as_ref().and_then(Dictation::warning);
        [hold, warning].into_iter().flatten().min()
    }

    fn time_passed(&mut self) -> io::Result<()> {
        let now = Instant::now();
        let too_long = self.now.as_ref().is_some_and(|d| now > d.deadline());
        if too_long && self.now.as_ref().is_some_and(|d| d.stopped.is_some()) {
            // A driver that hangs never returns.
            self.worker_failed("the final text did not come")?;
            return Ok(());
        }
        if let Some(d) = &mut self.now
            && d.warning().is_some_and(|t| now >= t)
        {
            d.warned = true;
            self.out.tell(Event::Ending(WARNING.as_secs() as u32));
        }
        let let_go = self.hand.take_let_go();
        if too_long {
            self.stop()?;
        } else if let_go {
            self.let_go()?;
        }
        Ok(())
    }

    fn request(&mut self, r: Request, from: UnixStream) -> io::Result<()> {
        match r {
            Request::Start => self.start(false),
            Request::Try => self.start(true),
            Request::Stop => {
                // A latched dictation is ended where the user is now, as with the second tap.
                if let Some(d) = &mut self.now {
                    d.tapped |= d.latched;
                }
                self.stop()
            }
            Request::Cancel => self.discard(),
            Request::Watch => {
                self.out.watch(from, &self.state);
                Ok(())
            }
            Request::Focus(on) => {
                self.window_focused = on;
                Ok(())
            }
            Request::Reload => {
                self.config = Config::load();
                self.prepare();
                Ok(())
            }
            Request::Insert(text) => {
                // The field belongs to a dictation while it runs.
                let outcome = match &self.now {
                    Some(_) => Outcome::Held,
                    None => self.hand.insert_anywhere(text),
                };
                let (inserted, sensitive) = (outcome == Outcome::Done, outcome == Outcome::Secret);
                let _ = ipc::send(&from, &Event::Inserted { inserted, sensitive });
                Ok(())
            }
            Request::Gone => {
                self.window_focused = false;
                match &self.now {
                    Some(d) if d.by_window => self.stop(),
                    _ => Ok(()),
                }
            }
            Request::Quit => Ok(()),
        }
    }

    /// `by_window`: the Talk button of the window, which also says when to stop.
    fn start(&mut self, by_window: bool) -> io::Result<()> {
        if let Some(d) = &self.now {
            // The second tap. A press while the shortcut is held is the keyboard repeating itself.
            if !(d.latched || d.by_window) {
                return Ok(());
            }
            if let Some(d) = &mut self.now {
                d.tapped = d.latched;
            }
            return self.stop();
        }
        let trouble = if self.state.failed {
            Some(Trouble::ModelsFailed)
        } else if !self.state.ready || !self.hand.connected() {
            Some(Trouble::StillStarting)
        } else if !by_window && self.hand.field.secret {
            Some(Trouble::PasswordField)
        } else if !by_window && !self.hand.hold(true) {
            Some(if self.hand.keyboard_off {
                Trouble::KeyboardOff
            } else {
                Trouble::Blocked
            })
        } else {
            None
        };
        if let Some(t) = trouble {
            self.out.tell(Event::Trouble(t));
            return Ok(());
        }
        let here = by_window || self.window_focused && !self.hand.field.active;
        let inline = !here && self.hand.field.active && target::draws_live_text(&self.hand.field.app);
        let order = Order::Listen(self.config.clone());
        // One that died a moment ago is replaced.
        if self.worker.send(&order).is_err() {
            self.end_worker();
            if let Err(e) = self.worker.send(&order) {
                cosmic_ext_log::error!(
                    "speech-process-failed",
                    "The speech process did not start: {:?}",
                    e.kind()
                );
                return self.give_up(Trouble::Failed);
            }
        }
        let focused = self.hand.focused();
        // A field that does not report its text still has the last dictation's end in front of the cursor.
        let field = &self.hand.field;
        let wrote = if field.reports_text || !target::is_cosmic(&focused.app) || field.terminal {
            None
        } else {
            follows(self.last.as_ref(), &focused, field.touched)
        };
        cosmic_ext_log::debug!(
            "listening",
            "Listening ({})",
            if here {
                "window"
            } else if self.hand.field.active {
                "text field"
            } else if self.hand.field.terminal {
                "no text field, will type"
            } else {
                "no text field, will keep"
            }
        );
        self.now = Some(Dictation {
            began: Instant::now(),
            stopped: None,
            by_window,
            here,
            meant_for: Focused::default(),
            into_field: self.hand.field.active,
            tapped: false,
            discard: false,
            inline,
            shown: false,
            latched: false,
            hears: false,
            spoke: None,
            listened: None,
            warned: false,
            waiting: String::new(),
            went_in: false,
            first_after: self.hand.field.before,
            wrote,
            started_in: focused,
        });
        self.out.tell(Event::Listening { here });
        if !here {
            self.out.live_text_in_bubble(!inline);
        }
        Ok(())
    }

    /// The shortcut is up again. A tap goes on listening, and so does a lone key, whose way up COSMIC keeps to itself.
    fn let_go(&mut self) -> io::Result<()> {
        let Some(d) = self.now.as_mut().filter(|d| d.stopped.is_none()) else {
            return Ok(());
        };
        if d.began.elapsed() > TAP {
            return self.stop();
        }
        let (keys, lone) = match Setup::from_env().and_then(|s| keys::shortcut(&s)) {
            Ok(Shortcut::Set { keys, lone }) => (keys, lone),
            _ => (String::new(), false),
        };
        if !self.config.tap_latches && !lone {
            return self.stop();
        }
        d.latched = true;
        cosmic_ext_log::debug!("latched", "Tapped: listening until the next tap");
        self.release();
        self.out.tell(Event::Latched { key: keys });
        Ok(())
    }
    /// Ends a dictation whose text is not wanted. The text is still made and kept, so a slip of the hand loses nothing.
    fn discard(&mut self) -> io::Result<()> {
        if self.now.is_none() {
            return Ok(());
        }
        self.clear_live();
        if let Some(d) = &mut self.now {
            (d.discard, d.inline, d.shown) = (true, false, false);
        }
        cosmic_ext_log::debug!("discarded", "Discarded");
        self.stop()
    }
    fn stop(&mut self) -> io::Result<()> {
        let Some(d) = self.now.as_mut().filter(|d| d.stopped.is_none()) else {
            return Ok(());
        };
        d.stopped = Some(Instant::now());
        if std::mem::take(&mut d.hears) && self.config.tones {
            tones::play(Tone::Done);
        }
        d.meant_for = self.hand.focused();
        if d.latched {
            // The user may have gone elsewhere meanwhile.
            d.into_field = self.hand.field.active;
        }
        let sent = self.worker.send(&Order::Stop);
        self.out.tell(Event::Thinking);
        self.release();
        // Without the order, it would go on recording.
        if sent.is_err() {
            self.worker_failed("it takes no orders")
        } else {
            Ok(())
        }
    }

    fn release(&mut self) {
        self.hand.hold(false);
    }

    /// Puts text where `way` says. True when it arrived there.
    fn put(&mut self, text: &str, way: Way) -> bool {
        let window = self.hand.focused();
        let done = way != Way::Nowhere && self.hand.put(text.to_string(), way == Way::Keys);
        if done && way == Way::Field {
            self.last = (!text.is_empty()).then(|| (window, Before::of(text)));
        }
        done
    }

    fn heard(&mut self, h: Heard) -> io::Result<()> {
        match h {
            Heard::Idle => {
                if self.now.is_none() {
                    self.end_worker()
                }
            }
            Heard::Gpu { name, testing } => {
                (self.state.gpu, self.state.testing) = (name, testing);
                self.out.state(self.state.clone());
            }
            Heard::Hearing => {
                if let Some(d) = self.now.as_mut().filter(|d| d.stopped.is_none()) {
                    d.hears = true;
                    if self.config.tones {
                        tones::play(Tone::Listening);
                    }
                    self.out.tell(Event::Hearing);
                }
            }
            Heard::Level(l) => {
                if let Some(d) = &mut self.now {
                    d.listened = Some(Instant::now());
                    if l > LOUD {
                        d.spoke = d.listened;
                    }
                }
                self.out.tell(Event::Level(l))
            }
            Heard::Muted(muted) => {
                if self.now.as_ref().is_some_and(|d| d.stopped.is_none()) {
                    self.out.tell(Event::Muted(muted));
                }
            }
            Heard::Live(text) => {
                if let Some(d) = &mut self.now {
                    d.spoke = Some(Instant::now());
                    if d.inline && d.latched && self.hand.focused() != d.started_in {
                        // The field with the live text is behind; the bubble shows it from here on.
                        (d.inline, d.shown) = (false, false);
                        self.out.live_text_in_bubble(true);
                    }
                }
                if let Some(d) = &mut self.now
                    && d.inline
                    && self.hand.field.active
                    && !self.hand.field.secret
                {
                    self.hand.live(text.clone());
                    d.shown = true;
                }
                let text = match &self.now {
                    Some(d) if d.here => follow(&d.waiting, &text),
                    _ => text,
                };
                self.out.tell(Event::Live(text));
            }
            Heard::Trouble(t) => {
                if t == Trouble::ModelsFailed {
                    self.state.failed = true;
                    self.out.state(self.state.clone());
                }
                self.give_up(t)?;
            }
            Heard::Piece(text) => self.piece(&text)?,
            Heard::Final(text) => self.deliver(&text)?,
        }
        Ok(())
    }

    /// Whole sentences go in while the user talks on, if that disturbs nobody. Otherwise they wait for the next ones or
    /// the end.
    fn piece(&mut self, text: &str) -> io::Result<()> {
        let Some(d) = &mut self.now else { return Ok(()) };
        d.waiting = follow(&d.waiting, text);
        // Typed letters would be shortcuts while the user holds the modifiers of theirs.
        if d.here || d.stopped.is_some() || !self.hand.field.active && !d.latched {
            return Ok(());
        }
        let field = &self.hand.field;
        let way = target::way(d.moment(field, &self.hand.focused()), field.terminal);
        if way == Way::Nowhere {
            return Ok(());
        }
        let text = fit(&d.waiting, d.before(field), takes_lines(field));
        let done = self.put(&text, way);
        if let Some(d) = self.now.as_mut().filter(|_| done) {
            d.wrote = Some(Before::of(&text));
            d.went_in = true;
            d.waiting.clear();
            d.shown = false;
        }
        cosmic_ext_log::debug!("piece-inserted", "A piece went in: {done}");
        Ok(())
    }

    /// Ends a dictation that brings no text.
    fn give_up(&mut self, why: Trouble) -> io::Result<()> {
        self.release();
        self.clear_live();
        if let Some(d) = self.now.take().filter(|d| !d.here && !d.waiting.is_empty()) {
            self.out.tell(Event::Kept(d.waiting));
        }
        self.out.tell(Event::Trouble(why));
        Ok(())
    }
    /// Shows what an earlier test of the graphics cards found, and has it done if there was none.
    fn prepare(&mut self) {
        let known = engine::remembered(&folders());
        let wanted = self.config.use_gpu;
        if self.worker.runs() || wanted && known.is_none() {
            let _ = self.worker.send(&Order::Prepare(self.config.clone()));
        } else {
            self.state.gpu = known.flatten().filter(|_| wanted);
            self.out.state(self.state.clone());
        }
    }
    fn end_worker(&mut self) {
        self.worker.end();
        // Its last news come too late now.
        self.worker.number += 1;
        if std::mem::take(&mut self.state.testing) {
            self.out.state(self.state.clone());
        }
    }
    fn worker_failed(&mut self, how: &str) -> io::Result<()> {
        cosmic_ext_log::error!("speech-process-failed", "The speech process failed: {how}");
        self.end_worker();
        if self.now.is_none() {
            return Ok(());
        }
        // The driver of the graphics card is the likeliest cause, so the card has to pass the test again.
        engine::forget(&folders());
        self.give_up(Trouble::Failed)
    }
    /// Takes the live text out of the field again.
    fn clear_live(&mut self) {
        if self.now.as_ref().is_some_and(|d| d.shown) {
            self.hand.live(String::new());
        }
    }

    fn deliver(&mut self, text: &str) -> io::Result<()> {
        self.release();
        let Some(d) = &self.now else { return Ok(()) };
        let (here, into_field, discard, went_in) = (d.here, d.into_field, d.discard, d.went_in);
        let text = follow(&d.waiting, text);
        let same = self.hand.focused() == d.started_in;
        let ms = d.stopped.map_or(0, |t| t.elapsed().as_millis() as u32);
        match end(discard, here, &text, went_in) {
            End::App => {}
            End::Nothing => {
                self.clear_live();
                self.now = None;
                self.out.tell(Event::Final { text, ms, here });
                self.out.tell(Event::Trouble(Trouble::NoSpeech));
                return Ok(());
            }
            End::Window => {
                self.clear_live();
                self.now = None;
                // A discarded dictation of which nothing was made shows nothing.
                let text = if discard { String::new() } else { text };
                self.out.tell(Event::Final { text, ms, here });
                return Ok(());
            }
            End::Discarded => {
                self.clear_live();
                self.now = None;
                let nothing = String::new();
                self.out.tell(Event::Final {
                    text: nothing,
                    ms,
                    here,
                });
                self.out.tell(Event::Kept(text));
                self.out.tell(Event::Trouble(Trouble::Discarded));
                return Ok(());
            }
        }
        if into_field {
            self.hand.wait_for_field(FIELD_BACK);
        }
        let field = &self.hand.field;
        let before = match &self.now {
            Some(d) if same => d.before(field),
            _ => field.before,
        };
        let way = match &self.now {
            Some(d) => target::way(d.moment(field, &self.hand.focused()), field.terminal),
            None => Way::Nowhere,
        };
        let fitted = fit(&text, before, takes_lines(field));
        let done = self.put(&fitted, way);
        self.now = None;
        self.out.tell(Event::Final {
            text: text.clone(),
            ms,
            here,
        });
        if !done {
            self.out.tell(Event::Kept(text));
            self.out.tell(Event::Trouble(Trouble::NoField));
        }
        let how = match way {
            Way::Field if done => "put into the text field",
            Way::Keys if done => "typed as keys",
            _ => "not delivered, kept",
        };
        if done {
            cosmic_ext_log::debug!("delivered", "{how}, {ms} ms after letting go");
        } else {
            cosmic_ext_log::warning!("not-delivered", "The text could not be put in and is kept in Prattle");
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_fits_the_field() {
        assert_eq!(fit("Two\nlines", Before::Text, true), " Two\nlines");
        assert_eq!(fit("Next", Before::Space, true), "Next");
        assert_eq!(fit("Next", Before::Opening, true), "Next");
        assert_eq!(
            fit("\n\nNew", Before::Text, true),
            "\n\nNew",
            "no space before a line break"
        );
        assert_eq!(fit("rm -r\nall", Before::Unknown, false), "rm -r all");
        assert_eq!(fit("", Before::Text, true), "");

        let lines = |app: &str, reports_text, terminal| {
            let app = app.to_string();
            takes_lines(&FieldState {
                app,
                active: true,
                reports_text,
                terminal,
                ..FieldState::default()
            })
        };
        let editor = "com.system76.CosmicEdit";
        assert!(lines(editor, false, false), "reports nothing, but is no terminal");
        assert!(!lines("com.system76.CosmicTerm", false, true));
        assert!(!lines("org.example.Term", true, true));
        assert!(lines("org.gnome.gedit", true, false));
        assert!(!lines("org.example.Unknown", false, false), "it may be a terminal");
        assert!(!lines("", false, false));
    }

    #[test]
    fn the_next_dictation_follows_the_last_one_until_the_field_changes() {
        let here = Focused::default();
        let last = (here.clone(), Before::Text);
        assert_eq!(follows(Some(&last), &here, false), Some(Before::Text));
        assert_eq!(follows(Some(&last), &here, true), None, "typed, or the cursor moved");
        assert_eq!(follows(None, &here, false), None);
    }

    #[test]
    fn parts_follow_each_other() {
        assert_eq!(follow("One.", "Two."), "One. Two.");
        assert_eq!(follow("One.\n\n", "Two."), "One.\n\nTwo.");
        assert_eq!(follow("", "Two."), "Two.");
        assert_eq!(follow("One.", ""), "One.");
    }

    #[test]
    fn a_discarded_text_is_kept_and_nothing_said_is_told() {
        assert_eq!(end(true, false, "See you Saturday.", false), End::Discarded);
        assert_eq!(end(true, true, "See you Saturday.", false), End::Discarded);
        assert_eq!(end(false, false, "See you Saturday.", false), End::App);
        assert_eq!(end(false, true, "See you Saturday.", false), End::Window);
        assert_eq!(end(false, false, "", false), End::Nothing);
        assert_eq!(end(false, true, "", false), End::Nothing);
        assert_eq!(end(false, false, "", true), End::Window, "it went in while talking");
        assert_eq!(end(true, false, "", false), End::Window, "discarded: nothing to say");
    }

    #[test]
    fn what_is_before_the_cursor() {
        let terminal = FieldState::default();
        let editor = FieldState {
            before: Before::Space,
            reports_text: true,
            ..FieldState::default()
        };
        let mut d = dictation(Instant::now());
        assert_eq!(d.before(&terminal), Before::Unknown);
        assert_eq!(d.before(&editor), Before::Space);
        d.wrote = Some(Before::Text);
        assert_eq!(d.before(&terminal), Before::Text);
        assert_eq!(d.before(&editor), Before::Space, "the user typed meanwhile");
        // The editor counts the live text.
        d.shown = true;
        assert_eq!(d.before(&editor), Before::Text);
        d.wrote = None;
        d.first_after = Before::Start;
        assert_eq!(d.before(&editor), Before::Start, "an empty document");
    }

    fn dictation(began: Instant) -> Dictation {
        Dictation {
            began,
            stopped: None,
            by_window: false,
            here: false,
            meant_for: Focused::default(),
            into_field: true,
            tapped: false,
            discard: false,
            inline: false,
            shown: false,
            latched: true,
            hears: true,
            spoke: None,
            listened: None,
            warned: false,
            waiting: String::new(),
            went_in: false,
            first_after: Before::Unknown,
            wrote: None,
            started_in: Focused::default(),
        }
    }

    #[test]
    fn a_long_dictation_ends_after_quiet_or_half_an_hour() {
        let began = Instant::now();
        let min = |m: u64| Duration::from_secs(60 * m);
        let mut d = dictation(began);
        assert_eq!(d.deadline(), began + Duration::from_secs(15), "nothing said");
        d.spoke = Some(began + min(10));
        d.listened = Some(began + min(11));
        assert_eq!(d.deadline(), began + min(11));
        d.listened = Some(began + min(10));
        assert_eq!(d.deadline(), began + min(30), "no news is no silence");
        d.spoke = Some(began + min(29) + Duration::from_secs(30));
        assert_eq!(d.deadline(), began + min(30));
        d.stopped = Some(began + min(20));
        assert_eq!(d.deadline(), began + min(25), "30 s and three times 90 s");
    }
}
