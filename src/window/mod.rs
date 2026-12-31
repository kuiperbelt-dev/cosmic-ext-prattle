//! The window: the switch, a place to try it, and the settings. It talks to the service over the socket and keeps
//! working while that is off.

mod setup;
mod view;

use std::os::unix::net::UnixStream;
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::time::Duration;

use cosmic::app::{Core, Task};
use cosmic::iced::platform_specific::shell::wayland::commands::keyboard_shortcuts_inhibit::inhibit_shortcuts;
use cosmic::iced::platform_specific::shell::wayland::keymap::key_to_keysym;
use cosmic::iced::widget::scrollable::{AbsoluteOffset, scroll_to};
use cosmic::iced::{Alignment, Length, Size, Subscription, event, keyboard, window};
use cosmic::widget::{self, ContextDrawer, about::About, text_editor};
use cosmic::{Application, ApplicationExt, Element};
use cosmic_ext_parts::motion;
use dictation_core::download;

use crate::config::{Config, Removed, folders};
use crate::ipc::{self, Event, Request, State, Trouble};
use crate::keys::{self, Setup, Shortcut};
use crate::mic::{self, Microphone};
use crate::{APP_ID, NAME, fl, meter};
use setup::Download;

const REPOSITORY: &str = env!("CARGO_PKG_REPOSITORY");
/// A window this wide has room for the settings and the drawer side by side.
const SHARES_WITH_DRAWER: f32 = 880.0;
/// How often the window looks for a service that is not there.
const LOOK: Duration = Duration::from_millis(500);
/// How often the shortcut and the microphones are read again, for changes made in COSMIC Settings.
const REREAD: Duration = Duration::from_secs(2);

/// The connection that receives the service's events. The focus is reported on it, so it ends with the window.
static WATCH: Mutex<Option<UnixStream>> = Mutex::new(None);
static FOCUSED: AtomicBool = AtomicBool::new(false);

pub fn run() -> cosmic::iced::Result {
    // Closing is asked about: a download ends with the window.
    let settings = cosmic::app::Settings::default()
        .exit_on_close(false)
        .size(Size::new(640.0, 760.0))
        .size_limits(cosmic::iced::Limits::NONE.min_width(400.0).min_height(360.0));
    cosmic::app::run_single_instance::<Window>(settings, Flags)
}

/// No launch arguments: a second start brings the window to the front.
#[derive(Clone)]
pub struct Flags;
impl cosmic::app::CosmicFlags for Flags {
    type SubCommand = String;
    type Args = Vec<String>;
}

#[derive(Debug, Clone)]
pub enum Message {
    Service(Event),
    ServiceGone,
    Focus(bool),
    Enable(bool),
    Talk,
    Edit(text_editor::Action),
    UseShortcut {
        replace: bool,
    },
    /// Waits for new keys, or no longer.
    Record(bool),
    Pressed(
        keyboard::Key,
        keyboard::Location,
        keyboard::key::Physical,
        keyboard::Modifiers,
    ),
    Released(keyboard::key::Physical),
    Held(keyboard::Modifiers),
    /// Takes the keys that run something else.
    TakeKeys,
    Taps(bool),
    Microphone(usize),
    Marks(bool),
    Tones(bool),
    Gpu(bool),
    Page(Page),
    Typed(String),
    TypedHeard(String),
    AddWord,
    RemoveWord(usize),
    /// Puts back the deleted word that a toast tells of.
    UndoRemove(widget::ToastId, usize),
    /// Ctrl+Z.
    UndoKey,
    CloseToast(widget::ToastId),
    Download,
    Repair,
    Downloaded(setup::Step),
    CancelDownload,
    Reread,
    Found {
        shortcut: Option<Shortcut>,
        microphones: Vec<Microphone>,
        default_microphone: String,
    },
    ToggleAbout,
    Scrolled(AbsoluteOffset),
    PageShown,
    Open(String),
    CloseNote,
    /// The window is to close: asks first while a download runs.
    Close,
    CloseKey,
    Quit,
    KeepOpen,
    /// Copies the kept text with this index.
    Copy(usize),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Page {
    Main,
    Words,
}

/// The dictation the Try it box shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Trying {
    No,
    Listening,
    Thinking,
}

/// The new shortcut being pressed.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Recording {
    held: keyboard::Modifiers,
    /// The key as COSMIC names it, its keysym, and the button that sent it.
    key: Option<(String, u32, keyboard::key::Physical)>,
    /// These keys cannot be used, and why.
    refused: Option<String>,
    /// These keys run something else: the keys, and what.
    taken: Option<(String, String)>,
}

impl Recording {
    /// The keys pressed so far, as COSMIC's files spell them.
    fn keys(&self) -> String {
        let m = &self.held;
        let mods = [
            (m.logo(), "Super"),
            (m.control(), "Ctrl"),
            (m.alt(), "Alt"),
            (m.shift(), "Shift"),
        ];
        let mut words: Vec<&str> = mods.iter().filter(|(on, _)| *on).map(|(_, name)| *name).collect();
        if let Some((key, ..)) = &self.key {
            words.push(key);
        }
        words.join("+")
    }
}

pub struct Window {
    core: Core,
    config: Config,
    /// The models are there.
    set_up: bool,
    /// None: the service does not run.
    service: Option<State>,
    page: Page,
    trying: Trying,
    levels: meter::Levels,
    /// The microphone hears; until then talking is lost.
    hears: bool,
    /// It sends nothing but silence.
    muted: bool,
    text: text_editor::Content<cosmic::Renderer>,
    shortcut: Option<Shortcut>,
    recording: Option<Recording>,
    microphones: Vec<Microphone>,
    default_microphone: String,
    typed: String,
    typed_heard: String,
    /// The words deleted from the list; a place is empty once its word is back.
    removed: Vec<Option<Removed>>,
    toasts: widget::Toasts<Message>,
    /// Texts that went nowhere, newest first, and the one copied last.
    kept: Vec<String>,
    copied: Option<usize>,
    download: Download,
    note: Option<String>,
    /// The trouble of the service that the note tells of, if it does: it goes when that is over.
    note_of: Option<Trouble>,
    /// The question whether to stop the download is open.
    closing: bool,
    about: About,
    about_open: bool,
    /// How far the page is scrolled.
    scrolled: AbsoluteOffset,
    /// Switched on while the service was still ending.
    start_again: bool,
}

fn about() -> About {
    About::default()
        .name(NAME)
        .icon(widget::icon::from_name(APP_ID))
        .version(env!("CARGO_PKG_VERSION"))
        .author("Preston Brown")
        .license("GPL-3.0-or-later")
        .license_url("https://spdx.org/licenses/GPL-3.0-or-later.html")
        .links([
            (fl!("about-source"), REPOSITORY.to_owned()),
            (
                fl!("about-feedback"),
                concat!("https://kuiperbelt.dev/feedback/#prattle-", env!("CARGO_PKG_VERSION")).to_owned(),
            ),
            (
                format!("{}: Nemotron 3.5 ASR", fl!("about-models")),
                "https://huggingface.co/nvidia/nemotron-3.5-asr-streaming-0.6b".to_owned(),
            ),
            (
                format!("{}: Parakeet TDT v3", fl!("about-models")),
                "https://huggingface.co/nvidia/parakeet-tdt-0.6b-v3".to_owned(),
            ),
        ])
}

/// Whether the drawer goes beside the settings, at a window width and the toolkit's zoom.
fn drawer_beside(width: f32, scale: f32) -> bool {
    width / scale >= SHARES_WITH_DRAWER
}

/// Ctrl+W and Ctrl+Q.
fn closes(key: &keyboard::Key, held: keyboard::Modifiers) -> bool {
    held == keyboard::Modifiers::CTRL && matches!(key.as_ref(), keyboard::Key::Character("w" | "q"))
}

/// Whether a trouble that was told of has ended, by what the service says about itself now.
fn over(t: Trouble, now: &State) -> bool {
    match t {
        Trouble::Blocked => !now.blocked,
        Trouble::StillStarting => now.ready,
        Trouble::ModelsFailed => now.ready && !now.failed,
        _ => false,
    }
}

/// Sends one request on a connection of its own. The service may be off, which is no error here.
fn ask(r: Request) {
    let _ = ipc::connect().and_then(|s| ipc::send(&s, &r));
}

fn report_focus() {
    if let Some(s) = &*WATCH.lock().unwrap_or_else(|e| e.into_inner()) {
        let _ = ipc::send(s, &Request::Focus(FOCUSED.load(SeqCst)));
    }
}

fn reread() -> Task<Message> {
    cosmic::task::future(async {
        tokio::task::spawn_blocking(|| Message::Found {
            shortcut: Setup::from_env().and_then(|s| keys::shortcut(&s)).ok(),
            microphones: mic::list(),
            default_microphone: mic::default_name(),
        })
        .await
        .unwrap_or(Message::Reread)
    })
}

fn open(program: &str, arg: &str) -> std::io::Result<()> {
    let mut child = Command::new(program)
        .arg(arg)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .spawn()?;
    std::thread::spawn(move || child.wait());
    Ok(())
}

impl Window {
    /// Changes a setting, saves it and tells the service.
    fn change(&mut self, how: impl FnOnce(&mut Config)) {
        how(&mut self.config);
        match self.config.save() {
            Ok(()) => ask(Request::Reload),
            Err(e) => {
                cosmic_ext_log::error!("settings-save-failed", "The settings could not be saved");
                self.note = Some(save_failed(&e.to_string()));
            }
        }
    }
    fn enable(&mut self, on: bool) {
        self.change(|c| c.enabled = on);
        if !on {
            ask(Request::Quit);
        } else if self.service.is_none() {
            self.start_service();
        } else {
            self.start_again = true;
        }
    }
    fn start_service(&mut self) {
        if let Err(e) = crate::spawn(&["serve"]) {
            self.note = Some(e.to_string());
        }
    }
    fn use_shortcut(&mut self, replace: bool) {
        match Setup::from_env().and_then(|s| keys::install(&s, replace)) {
            // A key that is taken shows in its row.
            Ok(_) => {}
            Err(e) => self.note = Some(e),
        }
    }
    /// The keys are up again: they become the shortcut, unless something speaks against them.
    fn recorded(&mut self, replace: bool) -> Task<Message> {
        let Some(r) = &mut self.recording else {
            return Task::none();
        };
        let keys = match &r.taken {
            Some((keys, _)) => keys.clone(),
            None => r.keys(),
        };
        if r.taken.is_none() && r.held.is_empty() && r.key.as_ref().is_some_and(|k| keys::needs_modifier(k.1)) {
            *r = Recording {
                refused: Some(keys),
                ..Recording::default()
            };
            return Task::none();
        }
        match Setup::from_env().and_then(|s| keys::change(&s, &keys, replace)) {
            Ok(report) => {
                if let Some(runs) = report.runs {
                    *r = Recording {
                        taken: Some((keys, runs)),
                        ..Recording::default()
                    };
                    return inhibit_shortcuts(false).discard();
                }
            }
            Err(e) => self.note = Some(e),
        }
        self.recording = None;
        Task::batch([inhibit_shortcuts(false).discard(), reread()])
    }
    /// The toast of a deleted word, with Undo.
    fn tell_removed(&mut self, r: Removed) -> Task<Message> {
        let said = fl!("word-deleted", word = r.word.as_str());
        let n = self.removed.len();
        self.removed.push(Some(r));
        let toast = widget::Toast::new(said)
            .action(fl!("undo"), move |id| Message::UndoRemove(id, n))
            .duration(widget::toaster::Duration::Long);
        self.toasts.push(toast).map(cosmic::Action::App)
    }
    fn show_text(&mut self, text: &str) {
        self.text = text_editor::Content::with_text(text);
    }
    fn event(&mut self, e: Event) {
        match e {
            Event::State(s) => {
                if self.service.is_none() {
                    // The bubble may have switched dictation on.
                    self.config = Config::load();
                    report_focus();
                }
                if self.note_of.is_some_and(|t| over(t, &s)) {
                    (self.note, self.note_of) = (None, None);
                }
                self.service = Some(s);
            }
            Event::Listening { here: true } => {
                self.trying = Trying::Listening;
                self.levels = meter::Levels::default();
                self.hears = false;
                self.muted = false;
                self.show_text("");
            }
            Event::Hearing => self.hears = true,
            Event::Muted(muted) => self.muted = muted,
            Event::Level(l) if self.trying == Trying::Listening => self.levels.push(l),
            Event::Live(t) if self.trying == Trying::Listening => self.show_text(&t),
            Event::Kept(t) => {
                ipc::keep(&mut self.kept, t);
                self.copied = None;
            }
            Event::Thinking if self.trying == Trying::Listening => self.trying = Trying::Thinking,
            Event::Final { text, here: true, .. } => {
                self.trying = Trying::No;
                // Not while listening: that would move the Stop button from under the pointer.
                (self.note, self.note_of) = (None, None);
                self.show_text(&text);
            }
            Event::Trouble(t) => {
                self.trying = Trying::No;
                // The kept text's section says these.
                if !matches!(t, Trouble::NoField | Trouble::Discarded) {
                    self.note = Some(crate::service::trouble(t));
                    self.note_of = Some(t);
                }
            }
            _ => {}
        }
    }
}

impl Application for Window {
    type Executor = cosmic::executor::Default;
    type Flags = Flags;
    type Message = Message;
    const APP_ID: &'static str = APP_ID;

    fn core(&self) -> &Core {
        &self.core
    }
    fn core_mut(&mut self) -> &mut Core {
        &mut self.core
    }
    fn init(mut core: Core, _: Flags) -> (Self, Task<Message>) {
        crate::fl::init();
        motion::follow_preference();
        core.set_header_title(NAME.into());
        let config = Config::load();
        let mut download = Download::default();
        download.look();
        let mut w = Window {
            core,
            set_up: download::present(&folders().models),
            config,
            service: None,
            page: Page::Main,
            trying: Trying::No,
            levels: meter::Levels::default(),
            hears: false,
            muted: false,
            text: text_editor::Content::new(),
            shortcut: None,
            recording: None,
            microphones: vec![],
            default_microphone: String::new(),
            typed: String::new(),
            typed_heard: String::new(),
            removed: vec![],
            toasts: widget::Toasts::new(Message::CloseToast),
            kept: vec![],
            copied: None,
            download,
            closing: false,
            note: None,
            note_of: None,
            about: about(),
            about_open: false,
            scrolled: AbsoluteOffset::default(),
            start_again: false,
        };
        // A second `serve` ends by itself when one is running.
        if w.config.enabled && w.set_up && ipc::connect().is_err() {
            let _ = crate::spawn(&["serve"]);
        }
        let title = match w.core.main_window_id() {
            Some(id) => w.set_window_title(NAME.into(), id),
            None => Task::none(),
        };
        (w, Task::batch([title, reread()]))
    }
    /// A second start lands here.
    fn dbus_activation(&mut self, _: cosmic::dbus_activation::Message) -> Task<Message> {
        self.core.main_window_id().map_or_else(Task::none, window::gain_focus)
    }
    /// Asked for only while the drawer is on screen.
    fn context_drawer(&self) -> ContextDrawer<'_, Message> {
        // `About` draws a comment of two lines at the left, so the drawer adds it itself.
        let about = widget::about(&self.about, |url| Message::Open(url.to_owned()));
        let comments = widget::text::body(fl!("about-comments"))
            .width(Length::Fill)
            .align_x(Alignment::Center);
        widget::context_drawer(
            widget::column::with_children(vec![about, comments.into()]).spacing(cosmic::theme::spacing().space_m),
            Message::ToggleAbout,
        )
    }
    fn on_window_resize(&mut self, id: window::Id, width: f32, _: f32) {
        if self.core.main_window_id() == Some(id) {
            self.core.window.context_is_overlay = !drawer_beside(width, self.core.scale_factor());
            // Brings the toolkit's own narrow-window flag up to date.
            self.core.set_show_context(self.about_open);
        }
    }
    fn on_app_exit(&mut self) -> Option<Message> {
        Some(Message::Close)
    }
    fn dialog(&self) -> Option<Element<'_, Message>> {
        self.closing.then(|| {
            widget::dialog()
                .title(fl!("close-title"))
                .body(fl!("close-body"))
                .primary_action(widget::button::suggested(fl!("close-keep")).on_press(Message::KeepOpen))
                .secondary_action(widget::button::standard(fl!("close-stop")).on_press(Message::Quit))
                .into()
        })
    }
    fn on_escape(&mut self) -> Task<Message> {
        if std::mem::take(&mut self.closing) {
            return Task::none();
        }
        if self.trying == Trying::Listening {
            return self.update(Message::Talk);
        }
        if self.recording.is_some() {
            return self.update(Message::Record(false));
        }
        if self.about_open {
            return self.update(Message::ToggleAbout);
        } else {
            self.page = Page::Main;
        }
        Task::none()
    }
    fn subscription(&self) -> Subscription<Message> {
        let focus = event::listen_with(|e, _, _| match e {
            event::Event::Window(window::Event::Focused) => Some(Message::Focus(true)),
            event::Event::Window(window::Event::Unfocused) => Some(Message::Focus(false)),
            event::Event::Window(window::Event::CloseRequested) => Some(Message::Close),
            event::Event::Keyboard(keyboard::Event::KeyPressed { key, modifiers, .. }) if closes(&key, modifiers) => {
                Some(Message::CloseKey)
            }
            event::Event::Keyboard(keyboard::Event::KeyPressed { key, modifiers, .. })
                if modifiers == keyboard::Modifiers::CTRL && key.as_ref() == keyboard::Key::Character("z") =>
            {
                Some(Message::UndoKey)
            }
            _ => None,
        });
        let keys = if self.recording.as_ref().is_some_and(|r| r.taken.is_none()) {
            event::listen_with(key_event)
        } else {
            Subscription::none()
        };
        Subscription::batch([
            keys,
            focus,
            service_events(),
            cosmic::iced::time::every(REREAD).map(|_| Message::Reread),
        ])
    }
    fn update(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::Service(e) => self.event(e),
            Message::ServiceGone => {
                self.service = None;
                if std::mem::take(&mut self.start_again) && self.config.enabled {
                    self.start_service();
                }
                self.trying = Trying::No;
            }
            Message::Focus(on) => {
                FOCUSED.store(on, SeqCst);
                report_focus();
                if !on && self.recording.as_ref().is_some_and(|r| r.taken.is_none()) {
                    return self.update(Message::Record(false));
                }
            }
            Message::Enable(on) => self.enable(on),
            Message::Talk => ask(if self.trying == Trying::No {
                Request::Try
            } else {
                Request::Stop
            }),
            // Keys pressed for the shortcut are not text.
            Message::Edit(_) if self.recording.is_some() => {}
            Message::Edit(action) => self.text.perform(action),
            Message::UseShortcut { replace } => {
                self.use_shortcut(replace);
                return reread();
            }
            Message::Record(on) => {
                self.recording = on.then(Recording::default);
                // COSMIC lets the window have keys that are shortcuts now.
                return inhibit_shortcuts(on).discard();
            }
            Message::Held(held) => {
                if let Some(r) = self.recording.as_mut().filter(|r| r.key.is_none()) {
                    r.held = held;
                }
            }
            Message::Pressed(key, location, button, held) => {
                if let Some(r) = self.recording.as_mut().filter(|r| r.key.is_none()) {
                    match key_name(key, location, button) {
                        Some((name, sym)) => {
                            (r.key, r.held, r.refused) = (Some((name, sym, button)), held, None);
                        }
                        None => r.refused = Some(String::new()),
                    }
                }
            }
            Message::Released(button) => {
                if self
                    .recording
                    .as_ref()
                    .and_then(|r| r.key.as_ref())
                    .is_some_and(|k| k.2 == button)
                {
                    return self.recorded(false);
                }
            }
            Message::TakeKeys => return self.recorded(true),
            Message::Taps(on) => self.change(|c| c.tap_latches = on),
            Message::Microphone(i) => {
                // The first entry is the system's default. One past the list is the chosen one that is not there.
                let chosen = match i.checked_sub(1) {
                    None => Some((String::new(), String::new())),
                    Some(i) => self.microphones.get(i).map(|m| (m.name.clone(), m.label.clone())),
                };
                if let Some((name, label)) = chosen {
                    self.change(|c| (c.microphone, c.microphone_label) = (name, label));
                }
            }
            Message::Marks(on) => self.change(|c| c.spoken_marks = on),
            Message::Tones(on) => self.change(|c| c.tones = on),
            Message::Gpu(on) => self.change(|c| c.use_gpu = on),
            Message::Page(p) => self.page = p,
            Message::Typed(t) => self.typed = t,
            Message::TypedHeard(t) => self.typed_heard = t,
            Message::AddWord => {
                if self.typed.trim().is_empty() {
                    return Task::none();
                }
                let typed = std::mem::take(&mut self.typed);
                let heard = std::mem::take(&mut self.typed_heard);
                self.change(|c| c.add_word(&typed, &heard));
            }
            Message::RemoveWord(i) => {
                let mut gone = None;
                self.change(|c| gone = c.remove_word(i));
                if let Some(r) = gone {
                    return self.tell_removed(r);
                }
            }
            Message::UndoRemove(id, n) => {
                self.toasts.remove(id);
                if let Some(r) = self.removed.get_mut(n).and_then(Option::take) {
                    self.change(|c| c.restore_word(r));
                }
            }
            Message::UndoKey => {
                // In a field with text in it, Ctrl+Z is the field's.
                if self.page == Page::Words
                    && self.typed.is_empty()
                    && self.typed_heard.is_empty()
                    && let Some(r) = self.removed.iter_mut().rev().find_map(Option::take)
                {
                    self.change(|c| c.restore_word(r));
                    // The toast would still say that it is deleted.
                    self.toasts = widget::Toasts::new(Message::CloseToast);
                }
            }
            Message::CloseToast(id) => self.toasts.remove(id),
            Message::Download => return self.download.start(false),
            Message::Repair => {
                // The service that could not load them ends; a new one starts when the files are right.
                ask(Request::Quit);
                self.set_up = false;
                return self.download.start(true);
            }
            Message::CancelDownload => self.download.cancel(),
            Message::Downloaded(step) => {
                self.closing &= matches!(step, setup::Step::Bytes(_));
                if self.download.step(step) {
                    // The shortcut is offered in its row, and set only with a press there.
                    self.set_up = true;
                    self.enable(true);
                    return reread();
                }
            }
            Message::Reread => return reread(),
            Message::Found {
                shortcut,
                microphones,
                default_microphone,
            } => {
                self.shortcut = shortcut;
                self.microphones = microphones;
                self.default_microphone = default_microphone;
            }
            Message::ToggleAbout => {
                self.about_open = !self.about_open;
                self.core.set_show_context(self.about_open);
            }
            Message::Scrolled(to) => self.scrolled = to,
            Message::PageShown => return scroll_to(view::PAGE.clone(), self.scrolled.into()),
            Message::Open(url) => {
                if let Err(e) = open("xdg-open", &url) {
                    self.note = Some(e.to_string());
                }
            }
            Message::CloseNote => self.note = None,
            // While new keys are recorded, they are not commands.
            Message::CloseKey if self.recording.is_some() => {}
            Message::CloseKey => return self.update(Message::Close),
            Message::Close => {
                if self.download.bytes.is_none() {
                    return self.update(Message::Quit);
                }
                self.closing = true;
            }
            Message::Quit => return cosmic::iced::exit(),
            Message::KeepOpen => self.closing = false,
            Message::Copy(i) => {
                if let Some(text) = self.kept.get(i) {
                    self.copied = Some(i);
                    return cosmic::iced::clipboard::write(text.clone());
                }
            }
        }
        Task::none()
    }
    fn view(&self) -> Element<'_, Message> {
        widget::toaster(&self.toasts, view::view(self))
    }
}

/// COSMIC's name of a key, and its keysym.
fn key_name(
    key: keyboard::Key,
    location: keyboard::Location,
    button: keyboard::key::Physical,
) -> Option<(String, u32)> {
    if let Some(sym) = key_to_keysym(key, location) {
        return Some((xkbcommon::xkb::keysym_get_name(sym.raw().into()), sym.raw()));
    }
    // The toolkit has no name for what F13 and up send.
    let keyboard::key::Physical::Code(code) = button else {
        return None;
    };
    let name = keys::function_key(&format!("{code:?}"))?;
    let sym = xkbcommon::xkb::keysym_from_name(name, xkbcommon::xkb::KEYSYM_NO_FLAGS);
    Some((name.to_string(), sym.raw()))
}

fn key_event(e: event::Event, _: event::Status, _: window::Id) -> Option<Message> {
    use keyboard::Event::{KeyPressed, KeyReleased, ModifiersChanged};
    use keyboard::key::{Key, Named};
    let modifier = |k: &Key| matches!(k, Key::Named(Named::Super | Named::Alt | Named::Control | Named::Shift));
    match e {
        event::Event::Keyboard(KeyPressed {
            key,
            location,
            physical_key,
            modifiers,
            ..
        }) if !modifier(&key) => match key {
            Key::Named(Named::Escape) if modifiers.is_empty() => Some(Message::Record(false)),
            key => Some(Message::Pressed(key, location, physical_key, modifiers)),
        },
        event::Event::Keyboard(KeyReleased { key, physical_key, .. }) if !modifier(&key) => {
            Some(Message::Released(physical_key))
        }
        event::Event::Keyboard(ModifiersChanged(m)) => Some(Message::Held(m)),
        _ => None,
    }
}

/// The service's events, for as long as the window is open: connects again whenever the service comes back.
fn service_events() -> Subscription<Message> {
    use cosmic::iced::futures::{SinkExt, channel::mpsc::Sender};
    struct Events;
    Subscription::run_with(std::any::TypeId::of::<Events>(), |_| {
        cosmic::iced::stream::channel(32, |mut to: Sender<Message>| async move {
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
            std::thread::spawn(move || {
                loop {
                    let watch = ipc::connect().and_then(|s| {
                        ipc::send(&s, &Request::Watch)?;
                        Ok((s.try_clone()?, s))
                    });
                    if let Ok((keep, events)) = watch {
                        *WATCH.lock().unwrap_or_else(|e| e.into_inner()) = Some(keep);
                        for e in ipc::receive(events) {
                            if tx.send(Message::Service(e)).is_err() {
                                return;
                            }
                        }
                        *WATCH.lock().unwrap_or_else(|e| e.into_inner()) = None;
                        if tx.send(Message::ServiceGone).is_err() {
                            return;
                        }
                    }
                    if tx.is_closed() {
                        return;
                    }
                    std::thread::sleep(LOOK);
                }
            });
            while let Some(m) = rx.recv().await {
                if to.send(m).await.is_err() {
                    return;
                }
            }
        })
    })
}

/// What is said when the settings were not saved; `said` is the system's own words.
fn save_failed(said: &str) -> String {
    if said.contains("No space left") || said.contains("quota") {
        fl!("trouble-save-full")
    } else if said.contains("Permission denied") || said.contains("Read-only") {
        fl!("trouble-save-denied")
    } else {
        fl!("trouble-save")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use keyboard::Modifiers;

    #[test]
    fn a_full_disk_and_a_locked_folder_stay_said() {
        let said = |kind: i32| std::io::Error::from_raw_os_error(kind).to_string();
        assert_eq!(save_failed(&said(28)), "The settings were not saved. The disk is full.");
        assert_eq!(
            save_failed(&said(13)),
            "The settings were not saved. Your settings folder is write-protected."
        );
        assert_eq!(save_failed("invalid config name"), "The settings were not saved.");
    }

    #[test]
    fn the_drawer_is_beside_the_settings_only_where_both_fit() {
        assert!(drawer_beside(880.0, 1.0));
        assert!(!drawer_beside(879.0, 1.0));
        assert!(!drawer_beside(460.0, 1.0));
        // 1100 px zoomed by 1.5 has room for 733.
        assert!(!drawer_beside(1100.0, 1.5));
    }

    #[test]
    fn ctrl_w_and_ctrl_q_close() {
        let key = |c: &str| keyboard::Key::Character(c.into());
        assert!(closes(&key("w"), Modifiers::CTRL));
        assert!(closes(&key("q"), Modifiers::CTRL));
        assert!(!closes(&key("w"), Modifiers::empty()));
        assert!(!closes(&key("q"), Modifiers::CTRL | Modifiers::SHIFT));
        assert!(!closes(&key("e"), Modifiers::CTRL));
    }

    #[test]
    fn a_note_about_the_service_goes_when_its_trouble_does() {
        let ready = State {
            ready: true,
            ..State::default()
        };
        assert!(over(Trouble::Blocked, &ready));
        assert!(!over(
            Trouble::Blocked,
            &State {
                blocked: true,
                ..ready.clone()
            }
        ));
        assert!(over(Trouble::StillStarting, &ready));
        assert!(!over(Trouble::StillStarting, &State::default()));
        assert!(!over(Trouble::NoSpeech, &ready), "not about the service");
    }

    #[test]
    fn pressed_keys_are_spelled_as_cosmic_does() {
        let r = |held, key: Option<&str>| Recording {
            held,
            key: key.map(|k| {
                (
                    k.to_string(),
                    0,
                    keyboard::key::Physical::Code(keyboard::key::Code::KeyD),
                )
            }),
            ..Recording::default()
        };
        assert_eq!(r(Modifiers::LOGO, Some("d")).keys(), "Super+d");
        assert_eq!(
            r(Modifiers::SHIFT | Modifiers::ALT | Modifiers::CTRL, Some("F5")).keys(),
            "Ctrl+Alt+Shift+F5"
        );
        assert_eq!(r(Modifiers::empty(), Some("F13")).keys(), "F13");
        assert_eq!(r(Modifiers::LOGO, None).keys(), "Super", "so far");
    }
}
