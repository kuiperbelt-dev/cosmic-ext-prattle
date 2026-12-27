//! The service's main thread of events: the connection to the desktop as an input method, the state of a dictation,
//! and what clients ask for. It sleeps until one of them has something to say.

use std::collections::VecDeque;
use std::io::{self, Read, Write};
use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

use dictation_core::{engine, log};
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use wayland_client::protocol::{wl_registry, wl_seat::WlSeat};
use wayland_client::{Connection, Dispatch, EventQueue, QueueHandle, WEnum, delegate_noop};
use wayland_protocols::wp::text_input::zv3::client::zwp_text_input_v3::{ContentHint, ContentPurpose};
use wayland_protocols_misc::{
    zwp_input_method_v2::client::{
        zwp_input_method_keyboard_grab_v2::{self as grab, ZwpInputMethodKeyboardGrabV2},
        zwp_input_method_manager_v2::ZwpInputMethodManagerV2,
        zwp_input_method_v2::{self as im, ZwpInputMethodV2},
    },
    zwp_virtual_keyboard_v1::client::{
        zwp_virtual_keyboard_manager_v1::ZwpVirtualKeyboardManagerV1, zwp_virtual_keyboard_v1::ZwpVirtualKeyboardV1,
    },
};

use super::focus::{self, Focused};
use super::hear::{Heard, Order};
use super::target::{self, Moment, Way};
use super::worker::Worker;
use super::{Outlet, typing};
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
/// How often to try for the input method slot while another program has it.
const RETRY: Duration = Duration::from_secs(5);
/// What a field says within this time of getting text is its answer to that.
const ECHO: Duration = Duration::from_millis(500);
/// How long a text field gets to come back before its text counts as undeliverable.
const FIELD_BACK: Duration = Duration::from_millis(500);

pub enum In {
    Request(Request, UnixStream),
    /// From the worker with this number.
    Heard(u32, Heard),
    WorkerEnded(u32),
}

/// Sends to the event thread and wakes it.
#[derive(Clone)]
pub struct Inbox {
    tx: Sender<In>,
    wake: Arc<UnixStream>,
}

impl Inbox {
    pub fn new() -> io::Result<(Inbox, Receiver<In>, UnixStream)> {
        let (tx, rx) = channel();
        let (wake, woken) = UnixStream::pair()?;
        wake.set_nonblocking(true)?;
        woken.set_nonblocking(true)?;
        Ok((
            Inbox {
                tx,
                wake: Arc::new(wake),
            },
            rx,
            woken,
        ))
    }
    pub fn put(&self, what: In) {
        let _ = self.tx.send(what);
        // A full pipe wakes it as well.
        let _ = (&*self.wake).write(&[1]);
    }
}

/// Shift, Ctrl, Alt and Super in the masks of a key map.
const HOLDABLE: u32 = 1 | 4 | 8 | 64;

/// Tells from the modifiers when the shortcut is let go: any that was down at the start is up again.
#[derive(Debug, Default)]
struct Hold {
    first: Option<u32>,
}
impl Hold {
    fn let_go(&mut self, depressed: u32) -> bool {
        let now = depressed & HOLDABLE;
        let first = *self.first.get_or_insert(now);
        first == 0 || now & first != first
    }
}

/// What the focused text field said about itself. It counts from the next `Done`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Field {
    active: bool,
    before_cursor: Option<char>,
    reports_text: bool,
    secret: bool,
}

impl Field {
    /// Whether line breaks may go in. In a terminal one runs a command or sends a message. An app that does not report
    /// its text may be a terminal, unless it is one of COSMIC's toolkit, whose text fields never do.
    fn takes_lines(&self, app: &str, terminal: bool) -> bool {
        self.active && !terminal && (self.reports_text || focus::is_cosmic(app))
    }

    /// The text as this field should get it. `before`: the character in front of the cursor. `lines`: see
    /// `takes_lines`.
    fn fit(&self, text: &str, before: Option<char>, lines: bool) -> String {
        let text = if lines {
            text.to_string()
        } else {
            text.split_whitespace().collect::<Vec<_>>().join(" ")
        };
        spaced(before, &text)
    }
}

/// `text` with a space in front where one belongs after `before`.
fn spaced(before: Option<char>, text: &str) -> String {
    match before {
        Some(c) if !c.is_whitespace() && !"([{“‘\"'".contains(c) && text.starts_with(|t: char| !t.is_whitespace()) =>
        {
            format!(" {text}")
        }
        _ => text.to_string(),
    }
}

/// The character the last dictation left in front of the cursor, if it is still there.
fn follows(last: Option<&(Focused, char)>, focused: &Focused, touched: bool) -> Option<char> {
    last.filter(|(window, _)| !touched && window == focused).map(|l| l.1)
}

/// Two parts of what was said, one after the other.
fn follow(first: &str, then: &str) -> String {
    first.to_string() + &spaced(first.chars().next_back(), then)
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

#[derive(Default)]
struct Wayland {
    seat: Option<WlSeat>,
    methods: Option<ZwpInputMethodManagerV2>,
    keyboards: Option<ZwpVirtualKeyboardManagerV1>,
    said: Field,
    field: Field,
    serial: u32,
    unavailable: bool,
    forward: Option<ZwpVirtualKeyboardV1>,
    mapped: bool,
    hold: Hold,
    let_go: bool,
    /// When text was last put into a field, and whether the field has said anything since that a user's typing, a
    /// moved cursor or another field would make it say.
    committed: Option<Instant>,
    touched: bool,
}

impl Dispatch<wl_registry::WlRegistry, ()> for Wayland {
    fn event(
        s: &mut Self,
        r: &wl_registry::WlRegistry,
        e: wl_registry::Event,
        _: &(),
        _: &Connection,
        q: &QueueHandle<Self>,
    ) {
        let wl_registry::Event::Global { name, interface, .. } = e else {
            return;
        };
        match interface.as_str() {
            "wl_seat" if s.seat.is_none() => s.seat = Some(r.bind(name, 1, q, ())),
            "zwp_input_method_manager_v2" => s.methods = Some(r.bind(name, 1, q, ())),
            "zwp_virtual_keyboard_manager_v1" => s.keyboards = Some(r.bind(name, 1, q, ())),
            _ => {}
        }
    }
}
impl Dispatch<ZwpInputMethodV2, ()> for Wayland {
    fn event(s: &mut Self, _: &ZwpInputMethodV2, e: im::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        match e {
            im::Event::Activate => {
                s.said = Field {
                    active: true,
                    ..Field::default()
                }
            }
            im::Event::Deactivate => s.said = Field::default(),
            im::Event::SurroundingText { text, cursor, .. } => {
                s.said.reports_text = true;
                s.said.before_cursor = text.get(..cursor as usize).and_then(|t| t.chars().next_back());
            }
            im::Event::ContentType { hint, purpose } => {
                let hint = match hint {
                    WEnum::Value(h) => h.bits(),
                    WEnum::Unknown(bits) => bits,
                };
                s.said.secret = hint & (ContentHint::HiddenText | ContentHint::SensitiveData).bits() != 0
                    || matches!(purpose, WEnum::Value(ContentPurpose::Password | ContentPurpose::Pin));
            }
            im::Event::Done => {
                s.touched |= s.committed.is_none_or(|t| t.elapsed() > ECHO);
                s.serial += 1;
                s.field = s.said.clone();
            }
            im::Event::Unavailable => s.unavailable = true,
            _ => {}
        }
    }
}
impl Dispatch<ZwpInputMethodKeyboardGrabV2, ()> for Wayland {
    fn event(
        s: &mut Self,
        _: &ZwpInputMethodKeyboardGrabV2,
        e: grab::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        // Everything is passed on: an app that never hears Super go up ignores typing afterwards.
        let Some(forward) = &s.forward else { return };
        match e {
            grab::Event::Keymap { format, fd, size } => {
                forward.keymap(format.into(), fd.as_fd(), size);
                s.mapped = true;
            }
            grab::Event::Key { time, key, state, .. } if s.mapped => forward.key(time, key, state.into()),
            grab::Event::Modifiers {
                mods_depressed,
                mods_latched,
                mods_locked,
                group,
                ..
            } => {
                if s.mapped {
                    forward.modifiers(mods_depressed, mods_latched, mods_locked, group);
                }
                s.let_go |= s.hold.let_go(mods_depressed);
            }
            _ => {}
        }
    }
}
delegate_noop!(Wayland: ignore WlSeat);
delegate_noop!(Wayland: ZwpInputMethodManagerV2);
delegate_noop!(Wayland: ZwpVirtualKeyboardManagerV1);
delegate_noop!(Wayland: ZwpVirtualKeyboardV1);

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
    /// The character in front of the cursor at the start.
    first_after: Option<char>,
    /// The last character this dictation put into the app.
    wrote: Option<char>,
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
    /// The character in front of the cursor, if it is known.
    fn before(&self, field: &Field) -> Option<char> {
        if self.shown {
            // LibreOffice counts the live text as text before the cursor.
            self.wrote.or(self.first_after)
        } else if field.reports_text {
            field.before_cursor
        } else {
            self.wrote
        }
    }
    /// What the text would meet if it went in now, with the focus on `focused`.
    fn moment(&self, field: &Field, focused: &Focused) -> Moment {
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
    conn: Connection,
    queue: EventQueue<Wayland>,
    w: Wayland,
    method: Option<ZwpInputMethodV2>,
    grab: Option<ZwpInputMethodKeyboardGrabV2>,
    retry: Option<Instant>,
    now: Option<Dictation>,
    /// Text for other programs that waits for a text field.
    inserts: VecDeque<(String, UnixStream, Instant)>,
    /// The window the last dictation went into, and its last character.
    last: Option<(Focused, char)>,
    state: State,
    /// The window has the focus.
    window_focused: bool,
    config: Config,
    worker: Worker,
    out: Arc<Outlet>,
}

fn other(e: impl std::fmt::Display) -> io::Error {
    io::Error::other(e.to_string())
}

impl Service {
    pub fn connect(config: Config, worker: Worker, out: Arc<Outlet>) -> io::Result<Service> {
        let conn = Connection::connect_to_env().map_err(other)?;
        let mut queue = conn.new_event_queue();
        let qh = queue.handle();
        conn.display().get_registry(&qh, ());
        let mut w = Wayland::default();
        queue.roundtrip(&mut w).map_err(other)?;
        let (Some(seat), Some(_), Some(keyboards)) = (&w.seat, &w.methods, &w.keyboards) else {
            return Err(other("this desktop does not let programs insert text"));
        };
        w.forward = Some(keyboards.create_virtual_keyboard(seat, &qh, ()));
        let mut s = Service {
            conn,
            queue,
            w,
            method: None,
            grab: None,
            retry: None,
            now: None,
            inserts: VecDeque::new(),
            last: None,
            state: State::default(),
            window_focused: false,
            config,
            worker,
            out,
        };
        s.take_slot()?;
        s.prepare();
        s.state.ready = true;
        Ok(s)
    }

    /// Connects as the desktop's input method. Only one program can be that at a time.
    fn take_slot(&mut self) -> io::Result<()> {
        let (Some(seat), Some(methods)) = (&self.w.seat, &self.w.methods) else {
            return Ok(());
        };
        self.w.unavailable = false;
        (self.w.said, self.w.field, self.w.serial) = Default::default();
        let method = methods.get_input_method(seat, &self.queue.handle(), ());
        self.roundtrip()?;
        if self.w.unavailable {
            method.destroy();
            if self.retry.is_none() {
                log("another program is connected as the input method; trying again until it is gone");
            }
            self.retry = Some(Instant::now() + RETRY);
        } else {
            self.method = Some(method);
            self.retry = None;
        }
        if self.state.blocked != self.w.unavailable {
            self.state.blocked = self.w.unavailable;
            self.out.state(self.state.clone());
        }
        Ok(())
    }

    fn roundtrip(&mut self) -> io::Result<()> {
        self.queue.roundtrip(&mut self.w).map(|_| ()).map_err(other)
    }

    /// Runs until the desktop goes away or a client asks to quit.
    pub fn run(&mut self, inbox: Receiver<In>, mut woken: UnixStream) -> io::Result<()> {
        loop {
            self.queue.dispatch_pending(&mut self.w).map_err(other)?;
            while let Ok(what) = inbox.try_recv() {
                match what {
                    In::Request(Request::Quit, _) => {
                        self.worker.end();
                        return Ok(());
                    }
                    In::Request(r, from) => self.request(r, from)?,
                    In::Heard(number, h) if number == self.worker.number => self.heard(h)?,
                    In::WorkerEnded(number) if number == self.worker.number => self.worker_failed("it ended")?,
                    In::Heard(..) | In::WorkerEnded(_) => {}
                }
            }
            self.time_passed()?;
            self.queue.flush().map_err(other)?;
            let Some(read) = self.queue.prepare_read() else {
                continue;
            };
            let wait = self.next_deadline().map(|t| {
                let left = t.saturating_duration_since(Instant::now()) + Duration::from_millis(1);
                Timespec {
                    tv_sec: left.as_secs() as _,
                    tv_nsec: left.subsec_nanos() as _,
                }
            });
            let (desktop, inbox_woken) = {
                let fd = read.connection_fd();
                let mut fds = [PollFd::new(&fd, PollFlags::IN), PollFd::new(&woken, PollFlags::IN)];
                match poll(&mut fds, wait.as_ref()) {
                    Ok(_) | Err(rustix::io::Errno::INTR) => {}
                    Err(e) => return Err(e.into()),
                }
                (!fds[0].revents().is_empty(), !fds[1].revents().is_empty())
            };
            if desktop {
                match read.read() {
                    Ok(_) => {}
                    Err(wayland_client::backend::WaylandError::Io(e)) if e.kind() == io::ErrorKind::WouldBlock => {}
                    Err(e) => return Err(other(e)),
                }
            } else {
                drop(read);
            }
            if inbox_woken {
                let mut bytes = [0; 256];
                while matches!(woken.read(&mut bytes), Ok(n) if n > 0) {}
            }
        }
    }

    fn next_deadline(&self) -> Option<Instant> {
        let hold = self.now.as_ref().map(Dictation::deadline);
        let warning = self.now.as_ref().and_then(Dictation::warning);
        [hold, warning, self.retry, self.inserts.front().map(|i| i.2)]
            .into_iter()
            .flatten()
            .min()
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
        let let_go = std::mem::take(&mut self.w.let_go);
        if too_long {
            self.stop()?;
        } else if let_go {
            self.let_go()?;
        }
        if self.retry.is_some_and(|t| now > t) {
            self.take_slot()?;
        }
        while let Some((_, _, until)) = self.inserts.front() {
            // The keyboard belongs to a dictation while it runs, and so does the field.
            let can = self.w.field.active && self.now.is_none();
            if !can && now <= *until {
                break;
            }
            let Some((text, from, _)) = self.inserts.pop_front() else {
                break;
            };
            let sensitive = self.w.field.secret;
            let inserted = can && self.commit(&text)?;
            let _ = ipc::send(&from, &Event::Inserted { inserted, sensitive });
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
                self.inserts.push_back((text, from, Instant::now() + FIELD_BACK));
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
        // Events that came with the key press may still be on the way.
        self.roundtrip()?;
        let trouble = if self.state.failed {
            Some(Trouble::ModelsFailed)
        } else if !self.state.ready {
            Some(Trouble::StillStarting)
        } else if !by_window && self.method.is_none() {
            Some(Trouble::Blocked)
        } else if !by_window && self.w.field.secret {
            Some(Trouble::PasswordField)
        } else {
            None
        };
        if let Some(t) = trouble {
            self.out.tell(Event::Trouble(t));
            return Ok(());
        }
        let here = by_window || self.window_focused && !self.w.field.active;
        let inline = !here && self.w.field.active && focus::draws_live_text(&focus::focused().app);
        let order = Order::Listen(self.config.clone());
        // One that died a moment ago is replaced.
        if self.worker.send(&order).is_err() {
            self.end_worker();
            if let Err(e) = self.worker.send(&order) {
                log(format!("the speech process did not start: {e}"));
                return self.give_up(Trouble::Failed);
            }
        }
        if !by_window && let Some(method) = &self.method {
            (self.w.hold, self.w.let_go, self.w.mapped) = (Hold::default(), false, false);
            self.grab = Some(method.grab_keyboard(&self.queue.handle(), ()));
        }
        let focused = focus::focused();
        // A field that does not report its text still has the last dictation's end in front of the cursor.
        let wrote = if self.w.field.reports_text || !focus::is_cosmic(&focused.app) || target::takes_keys(&focused.app)
        {
            None
        } else {
            follows(self.last.as_ref(), &focused, self.w.touched)
        };
        log(format!(
            "listening ({})",
            if here {
                "window"
            } else if self.w.field.active {
                "text field"
            } else if target::takes_keys(&focused.app) {
                "no text field, will type"
            } else {
                "no text field, will keep"
            }
        ));
        self.now = Some(Dictation {
            began: Instant::now(),
            stopped: None,
            by_window,
            here,
            meant_for: Focused::default(),
            into_field: self.w.field.active,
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
            first_after: self.w.field.before_cursor,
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
        log("tapped: listening until the next tap");
        self.release()?;
        self.out.tell(Event::Latched { key: keys });
        Ok(())
    }
    /// Ends a dictation whose text is not wanted. The text is still made and kept, so a slip of the hand loses nothing.
    fn discard(&mut self) -> io::Result<()> {
        if self.now.is_none() {
            return Ok(());
        }
        self.clear_live()?;
        if let Some(d) = &mut self.now {
            (d.discard, d.inline, d.shown) = (true, false, false);
        }
        log("discarded");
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
        d.meant_for = focus::focused();
        if d.latched {
            // The user may have gone elsewhere meanwhile.
            d.into_field = self.w.field.active;
        }
        let sent = self.worker.send(&Order::Stop);
        self.out.tell(Event::Thinking);
        self.release()?;
        // Without the order, it would go on recording.
        if sent.is_err() {
            self.worker_failed("it takes no orders")
        } else {
            Ok(())
        }
    }

    fn release(&mut self) -> io::Result<()> {
        if let Some(g) = self.grab.take() {
            g.release();
            self.roundtrip()?;
        }
        Ok(())
    }

    fn wrote_to(&mut self, window: Focused, text: &str) {
        self.last = text.chars().next_back().map(|c| (window, c));
        (self.w.committed, self.w.touched) = (Some(Instant::now()), false);
    }

    /// Puts text into the focused field, which must be there. True when it still was afterwards.
    fn commit(&mut self, text: &str) -> io::Result<bool> {
        let Some(method) = &self.method else { return Ok(false) };
        method.commit_string(text.to_string());
        method.commit(self.w.serial);
        self.roundtrip()?;
        Ok(self.w.field.active)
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
                    if d.inline && d.latched && focus::focused() != d.started_in {
                        // The field with the live text is behind; the bubble shows it from here on.
                        (d.inline, d.shown) = (false, false);
                        self.out.live_text_in_bubble(true);
                    }
                }
                if let (Some(d), Some(method)) = (&mut self.now, &self.method)
                    && d.inline
                    && self.w.field.active
                    && !self.w.field.secret
                {
                    let end = text.len() as i32;
                    method.set_preedit_string(text.clone(), end, end);
                    method.commit(self.w.serial);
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
        if d.here || d.stopped.is_some() || !self.w.field.active && !d.latched {
            return Ok(());
        }
        let focused = focus::focused();
        let way = target::way(d.moment(&self.w.field, &focused), || target::takes_keys(&focused.app));
        if way == Way::Nowhere {
            return Ok(());
        }
        let lines = self.w.field.takes_lines(&focused.app, target::takes_keys(&focused.app));
        let text = self.w.field.fit(&d.waiting, d.before(&self.w.field), lines);
        let done = match way {
            Way::Field => self.commit(&text)?,
            _ => self.type_keys(&text)?,
        };
        if done && way == Way::Field {
            self.wrote_to(focused, &text);
        }
        if let Some(d) = self.now.as_mut().filter(|_| done) {
            d.wrote = text.chars().next_back();
            d.went_in = true;
            d.waiting.clear();
            d.shown = false;
        }
        log(format!("a piece went in: {done}"));
        Ok(())
    }

    /// Ends a dictation that brings no text.
    fn give_up(&mut self, why: Trouble) -> io::Result<()> {
        self.release()?;
        self.clear_live()?;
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
        log(format!("the speech process failed: {how}"));
        self.end_worker();
        if self.now.is_none() {
            return Ok(());
        }
        // The driver of the graphics card is the likeliest cause, so the card has to pass the test again.
        engine::forget(&folders());
        self.give_up(Trouble::Failed)
    }
    /// Takes the live text out of the field again.
    fn clear_live(&mut self) -> io::Result<()> {
        if self.now.as_ref().is_some_and(|d| d.shown)
            && self.w.field.active
            && let Some(method) = &self.method
        {
            method.commit(self.w.serial);
            self.roundtrip()?;
        }
        Ok(())
    }

    /// False when the desktop has no virtual keyboard.
    fn type_keys(&mut self, text: &str) -> io::Result<bool> {
        let (Some(keyboards), Some(seat)) = (self.w.keyboards.clone(), self.w.seat.clone()) else {
            return Ok(false);
        };
        typing::type_text(&self.conn, &mut self.queue, &mut self.w, &keyboards, &seat, text)?;
        Ok(true)
    }

    fn deliver(&mut self, text: &str) -> io::Result<()> {
        self.release()?;
        self.roundtrip()?;
        let Some(d) = &self.now else { return Ok(()) };
        let (here, into_field, discard, went_in) = (d.here, d.into_field, d.discard, d.went_in);
        let text = follow(&d.waiting, text);
        let same = focus::focused() == d.started_in;
        let ms = d.stopped.map_or(0, |t| t.elapsed().as_millis() as u32);
        match end(discard, here, &text, went_in) {
            End::App => {}
            End::Nothing => {
                self.clear_live()?;
                self.now = None;
                self.out.tell(Event::Final { text, ms, here });
                self.out.tell(Event::Trouble(Trouble::NoSpeech));
                return Ok(());
            }
            End::Window => {
                self.clear_live()?;
                self.now = None;
                // A discarded dictation of which nothing was made shows nothing.
                let text = if discard { String::new() } else { text };
                self.out.tell(Event::Final { text, ms, here });
                return Ok(());
            }
            End::Discarded => {
                self.clear_live()?;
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
        // A window switch leaves a moment without a field.
        let until = Instant::now() + FIELD_BACK;
        while into_field && !self.w.field.active && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(20));
            self.roundtrip()?;
        }
        let before = match &self.now {
            Some(d) if same => d.before(&self.w.field),
            _ => self.w.field.before_cursor,
        };
        let focused = focus::focused();
        let way = match &self.now {
            Some(d) => target::way(d.moment(&self.w.field, &focused), || target::takes_keys(&focused.app)),
            None => Way::Nowhere,
        };
        let lines = self.w.field.takes_lines(&focused.app, target::takes_keys(&focused.app));
        let fitted = self.w.field.fit(&text, before, lines);
        let done = match way {
            Way::Field => self.commit(&fitted)?,
            Way::Keys => self.type_keys(&fitted)?,
            Way::Nowhere => false,
        };
        if done && way == Way::Field {
            self.wrote_to(focused, &fitted);
        }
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
        log(format!("{how}, {ms} ms after letting go"));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn letting_go_of_any_held_modifier_stops() {
        let mut h = Hold::default();
        assert!(!h.let_go(64), "Super is down");
        assert!(!h.let_go(64 | 1), "Shift joined");
        assert!(!h.let_go(64 | 2), "Caps Lock says nothing");
        assert!(h.let_go(1), "Super went up");
        let mut h = Hold::default();
        assert!(!h.let_go(4 | 8));
        assert!(h.let_go(4), "Alt of Ctrl+Alt went up");
        assert!(Hold::default().let_go(0), "a quick tap: all up already");
    }

    #[test]
    fn text_fits_the_field() {
        let field = |reports_text| Field {
            active: true,
            reports_text,
            ..Field::default()
        };
        assert_eq!(field(true).fit("Two\nlines", Some('.'), true), " Two\nlines");
        assert_eq!(field(true).fit("Next", Some(' '), true), "Next");
        assert_eq!(field(true).fit("Next", Some('('), true), "Next");
        assert_eq!(
            field(true).fit("\n\nNew", Some('.'), true),
            "\n\nNew",
            "no space before a line break"
        );
        assert_eq!(field(false).fit("rm -r\nall", None, false), "rm -r all");
        assert_eq!(field(true).fit("", Some('.'), true), "");

        let editor = "com.system76.CosmicEdit";
        assert!(
            field(false).takes_lines(editor, false),
            "reports nothing, but is no terminal"
        );
        assert!(!field(false).takes_lines("com.system76.CosmicTerm", true));
        assert!(!field(true).takes_lines("org.example.Term", true));
        assert!(field(true).takes_lines("org.gnome.gedit", false));
        assert!(
            !field(false).takes_lines("org.example.Unknown", false),
            "it may be a terminal"
        );
        assert!(!field(false).takes_lines("", false));
        assert!(!Field::default().takes_lines(editor, false), "typed as keys");
    }

    #[test]
    fn the_next_dictation_follows_the_last_one_until_the_field_changes() {
        let here = Focused::default();
        let last = (here.clone(), '.');
        assert_eq!(follows(Some(&last), &here, false), Some('.'));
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
        let terminal = Field::default();
        let editor = Field {
            before_cursor: Some('x'),
            reports_text: true,
            ..Field::default()
        };
        let mut d = dictation(Instant::now());
        assert_eq!(d.before(&terminal), None);
        assert_eq!(d.before(&editor), Some('x'));
        d.wrote = Some('.');
        assert_eq!(d.before(&terminal), Some('.'));
        assert_eq!(d.before(&editor), Some('x'), "the user typed meanwhile");
        // The x is the end of the live text.
        d.shown = true;
        assert_eq!(d.before(&editor), Some('.'));
        d.wrote = None;
        assert_eq!(d.before(&editor), None, "an empty document");
        d.first_after = Some(' ');
        assert_eq!(d.before(&editor), Some(' '));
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
            first_after: None,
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
