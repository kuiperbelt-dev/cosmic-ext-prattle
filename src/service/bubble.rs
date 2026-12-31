//! The bubble at the bottom of the screen while dictation listens: a level meter and, for apps that do not draw it
//! themselves, the text so far. It takes no keys, and clicks only on its Stop and Discard buttons, which are there while
//! the shortcut is latched.

use std::sync::Mutex;
use std::time::Duration;

use cosmic::app::{Core, Task};
use cosmic::iced::platform_specific::runtime::wayland::CornerRadius;
use cosmic::iced::platform_specific::runtime::wayland::layer_surface::{
    IcedMargin, IcedOutput, SctkLayerSurfaceSettings,
};
use cosmic::iced::platform_specific::shell::commands::corner_radius::corner_radius;
use cosmic::iced::platform_specific::shell::commands::layer_surface::{
    Anchor, KeyboardInteractivity, Layer, destroy_layer_surface, get_layer_surface,
};
use cosmic::iced::{Alignment, Length, Limits, Subscription, window};
use cosmic::widget::{self, container, text};
use cosmic::{Application, Element, executor, theme};
use cosmic_ext_parts::motion;
use tokio::sync::mpsc::UnboundedReceiver;

use crate::config::Config;
use crate::ipc::{self, Event, Request, Trouble};
use crate::{APP_ID, fl, meter};

const NARROW: u32 = 96;
const WIDE: u32 = 560;
/// With the hint how to stop, and the two buttons.
const LATCHED: u32 = 460;
const LATCHED_WIDE: u32 = 860;
const MARGIN: i32 = 56;

/// The bubble's height: room around the theme's buttons, and never lower than 44.
fn height() -> u32 {
    (u32::from(theme::spacing().space_l) + 12).max(44)
}
/// About this many characters fit in the wide bubble. The end of a longer text is shown.
const FITS: usize = 62;
/// How long a message stays.
const READ: Duration = Duration::from_secs(4);
/// How long one with a button stays.
const DECIDE: Duration = Duration::from_secs(8);

static NEWS: Mutex<Option<UnboundedReceiver<Message>>> = Mutex::new(None);

#[derive(Debug, Clone)]
pub enum Message {
    Event(Event),
    /// Whether the text of the dictation that just began belongs in the bubble.
    ShowText(bool),
    /// Puts the text in.
    Stop,
    /// Keeps the text out of the app.
    Discard,
    /// Switches dictation on, from the bubble that says it is off.
    TurnOn,
    /// The message with this number has been up long enough.
    Expired(u64),
}

pub fn run(news: UnboundedReceiver<Message>) -> cosmic::iced::Result {
    *NEWS.lock().unwrap_or_else(|e| e.into_inner()) = Some(news);
    let settings = cosmic::app::Settings::default()
        .no_main_window(true)
        .exit_on_close(false);
    cosmic::app::run::<Bubble>(settings, ())
}

#[derive(Debug, Clone, PartialEq)]
enum Shows {
    Listening {
        text: Option<String>,
        thinking: bool,
        /// How to stop, once the shortcut is latched.
        latched: Option<String>,
    },
    Trouble(Trouble),
}

struct Bubble {
    core: Core,
    surface: Option<window::Id>,
    shows: Option<Shows>,
    levels: meter::Levels,
    /// The microphone hears; until then talking is lost.
    hears: bool,
    /// It sends nothing but silence.
    muted: bool,
    messages: u64,
}

/// The end of `text`, cut at a word when it is longer than `room` characters.
fn tail(text: &str, room: usize) -> String {
    let count = text.chars().count();
    if count <= room {
        return text.to_string();
    }
    let from = text.char_indices().nth(count - room).map_or(0, |(i, _)| i);
    let end = &text[from..];
    let end = end.split_once(' ').map_or(end, |(_, rest)| rest);
    format!("…{end}")
}

/// What to tell the user about it.
pub fn trouble(t: Trouble) -> String {
    match t {
        Trouble::Failed => fl!("trouble-failed"),
        Trouble::StillStarting => fl!("trouble-starting"),
        Trouble::Blocked => fl!("trouble-blocked"),
        Trouble::KeyboardOff => fl!("trouble-keyboard-off"),
        Trouble::NoMicrophone => fl!("trouble-no-microphone"),
        Trouble::Silent => fl!("trouble-silent"),
        Trouble::PasswordField => fl!("trouble-password"),
        Trouble::NoField => fl!("trouble-no-field"),
        Trouble::ModelsFailed => fl!("trouble-models"),
        Trouble::Discarded => fl!("trouble-discarded"),
        Trouble::Off => fl!("trouble-off"),
        Trouble::NoSpeech => fl!("trouble-no-speech"),
    }
}

impl Bubble {
    fn show(&mut self, what: Shows) -> Task<Message> {
        let (width, clicks) = match &what {
            Shows::Listening { text, latched, .. } => match (text.is_some() || self.muted, latched) {
                (false, None) => (NARROW, false),
                (true, None) => (WIDE, false),
                (false, Some(_)) => (LATCHED, true),
                (true, Some(_)) => (LATCHED_WIDE, true),
            },
            Shows::Trouble(t) => (WIDE, *t == Trouble::Off),
        };
        let gone = self.hide();
        self.shows = Some(what);
        let id = window::Id::unique();
        self.surface = Some(id);
        let surface = get_layer_surface(SctkLayerSurfaceSettings {
            id,
            layer: Layer::Overlay,
            keyboard_interactivity: KeyboardInteractivity::None,
            input_zone: if clicks { None } else { Some(Vec::new()) },
            anchor: Anchor::BOTTOM,
            output: IcedOutput::Active,
            namespace: APP_ID.to_string(),
            margin: IcedMargin {
                bottom: MARGIN,
                ..IcedMargin::default()
            },
            size: Some((Some(width), Some(height()))),
            exclusive_zone: 0,
            size_limits: Limits::NONE,
        });
        let r = height() / 2;
        let round = CornerRadius {
            top_left: r,
            top_right: r,
            bottom_left: r,
            bottom_right: r,
        };
        Task::batch([gone, surface.chain(corner_radius(id, Some(round)).discard())])
    }
    /// Shows how to stop, or that it is about to, with a cancel button.
    fn hint(&mut self, hint: String) -> Task<Message> {
        match self.shows.take() {
            Some(Shows::Listening {
                text,
                thinking: false,
                latched: None,
            }) => self.show(Shows::Listening {
                text,
                thinking: false,
                latched: Some(hint),
            }),
            // The bubble has its size already.
            Some(Shows::Listening { text, thinking, .. }) => {
                self.shows = Some(Shows::Listening {
                    text,
                    thinking,
                    latched: Some(hint),
                });
                Task::none()
            }
            other => {
                self.shows = other;
                Task::none()
            }
        }
    }
    fn hide(&mut self) -> Task<Message> {
        self.shows = None;
        self.surface.take().map_or_else(Task::none, destroy_layer_surface)
    }
    fn event(&mut self, e: Event) -> Task<Message> {
        match e {
            // The window shows its own dictations.
            Event::Listening { here: true } => return self.hide(),
            Event::Listening { here: false } => {
                self.levels = meter::Levels::default();
                self.hears = false;
                self.muted = false;
                self.messages += 1;
            }
            Event::Hearing => self.hears = true,
            Event::Muted(muted) => {
                self.muted = muted;
                // The narrow bubble has no room to say it.
                if let Some(shows @ Shows::Listening { .. }) = self.shows.clone() {
                    return self.show(shows);
                }
            }
            Event::Level(l) => self.levels.push(l),
            Event::Live(t) => {
                if let Some(Shows::Listening { text: Some(text), .. }) = &mut self.shows {
                    *text = t;
                }
            }
            Event::Thinking => {
                if let Some(Shows::Listening { thinking, latched, .. }) = &mut self.shows {
                    *thinking = true;
                    if let Some(hint) = latched {
                        *hint = fl!("finishing");
                    }
                }
            }
            Event::Latched { key } => {
                let hint = if key.is_empty() {
                    fl!("latched-any")
                } else {
                    fl!("latched", key = key.as_str())
                };
                return self.hint(hint);
            }
            Event::Ending(_) => return self.hint(fl!("ending")),
            Event::Final { .. } => return self.hide(),
            Event::Trouble(t) => {
                self.messages += 1;
                let n = self.messages;
                let stays = if t == Trouble::Off { DECIDE } else { READ };
                let later = cosmic::task::future(async move {
                    tokio::time::sleep(stays).await;
                    Message::Expired(n)
                });
                return Task::batch([self.show(Shows::Trouble(t)), later]);
            }
            Event::State(_) | Event::Kept(_) | Event::Inserted { .. } => {}
        }
        Task::none()
    }
}

impl Application for Bubble {
    type Executor = executor::Default;
    type Flags = ();
    type Message = Message;
    const APP_ID: &'static str = APP_ID;

    fn core(&self) -> &Core {
        &self.core
    }
    fn core_mut(&mut self) -> &mut Core {
        &mut self.core
    }
    fn init(core: Core, _: ()) -> (Self, Task<Message>) {
        crate::fl::init();
        motion::follow_preference();
        (
            Bubble {
                core,
                surface: None,
                shows: None,
                levels: Default::default(),
                hears: false,
                muted: false,
                messages: 0,
            },
            Task::none(),
        )
    }
    fn subscription(&self) -> Subscription<Message> {
        use cosmic::iced::futures::{SinkExt, channel::mpsc::Sender};
        struct News;
        Subscription::run_with(std::any::TypeId::of::<News>(), |_| {
            cosmic::iced::stream::channel(32, |mut to: Sender<Message>| async move {
                let Some(mut news) = NEWS.lock().unwrap_or_else(|e| e.into_inner()).take() else {
                    return;
                };
                while let Some(m) = news.recv().await {
                    if to.send(m).await.is_err() {
                        return;
                    }
                }
            })
        })
    }
    fn update(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::Event(e) => self.event(e),
            Message::ShowText(on) => {
                let latched = match self.shows.take() {
                    Some(Shows::Listening { latched, .. }) => latched,
                    _ => None,
                };
                self.show(Shows::Listening {
                    text: on.then(String::new),
                    thinking: false,
                    latched,
                })
            }
            Message::Stop | Message::Discard => {
                let request = match message {
                    Message::Stop => Request::Stop,
                    _ => Request::Cancel,
                };
                let _ = ipc::connect().and_then(|s| ipc::send(&s, &request));
                Task::none()
            }
            Message::TurnOn => {
                let mut config = Config::load();
                config.enabled = true;
                if config
                    .save()
                    .map_err(|e| e.to_string())
                    .and_then(|()| crate::spawn(&["serve"]).map_err(|e| e.to_string()))
                    .is_err()
                {
                    cosmic_ext_log::error!("turn-on-failed", "Dictation could not be turned on");
                }
                std::process::exit(0)
            }
            // Nothing else runs in the process that says dictation is off.
            Message::Expired(n) if n == self.messages && self.shows == Some(Shows::Trouble(Trouble::Off)) => {
                std::process::exit(0)
            }
            Message::Expired(n) if n == self.messages => self.hide(),
            Message::Expired(_) => Task::none(),
        }
    }
    fn view(&self) -> Element<'_, Message> {
        widget::Space::new().into()
    }
    fn view_window(&self, _: window::Id) -> Element<'_, Message> {
        let mut row = widget::Row::new()
            .spacing(theme::spacing().space_xs)
            .align_y(Alignment::Center);
        match &self.shows {
            None => return widget::Space::new().into(),
            Some(Shows::Trouble(t)) => {
                // A crossed-out microphone only when the microphone is the trouble.
                let icon = match t {
                    Trouble::NoMicrophone | Trouble::Silent => "microphone-sensitivity-muted-symbolic",
                    _ => "dialog-information-symbolic",
                };
                row = row
                    .push(widget::icon::from_name(icon).size(16))
                    .push(text::body(trouble(*t)))
                    .push_maybe(
                        (*t == Trouble::Off)
                            .then(|| widget::button::suggested(fl!("turn-on")).on_press(Message::TurnOn)),
                    );
            }
            Some(Shows::Listening {
                text: live,
                thinking,
                latched,
            }) => {
                let doing = if *thinking {
                    meter::Doing::Working
                } else {
                    meter::Doing::Hearing
                };
                row = row.push(meter::view(&self.levels, doing));
                let muted = self.muted.then(|| fl!("muted"));
                if let Some(live) = live.as_ref().or(muted.as_ref()) {
                    let line = if let Some(muted) = &muted {
                        muted.clone()
                    } else if live.is_empty() && !self.hears {
                        fl!("status-starting")
                    } else if live.is_empty() {
                        fl!("listening")
                    } else {
                        tail(live, FITS)
                    };
                    row = row.push(
                        text::body(line)
                            .wrapping(cosmic::iced::core::text::Wrapping::None)
                            .width(Length::Fill),
                    );
                }
                let live = live.is_some() || self.muted;
                if let Some(hint) = latched {
                    // With live text, that line says it already.
                    let hint = if self.hears || live {
                        text::caption(hint.as_str())
                    } else {
                        text::caption(fl!("status-starting"))
                    };
                    row = row
                        .push(if live { hint } else { hint.width(Length::Fill) })
                        .push_maybe(
                            (!thinking).then(|| widget::button::standard(fl!("try-stop")).on_press(Message::Stop)),
                        )
                        .push(widget::button::text(fl!("discard")).on_press(Message::Discard));
                }
            }
        }
        container(row)
            .padding([0, theme::spacing().space_s])
            .center_x(Length::Fill)
            .center_y(Length::Fill)
            .clip(true)
            .class(theme::Container::custom(|theme| {
                let c = theme.cosmic();
                cosmic::iced::widget::container::Style {
                    text_color: Some(c.on_bg_color().into()),
                    icon_color: Some(c.on_bg_color().into()),
                    background: Some(cosmic::iced::Background::Color(c.bg_color().into())),
                    border: cosmic::iced::Border {
                        color: c.bg_divider().into(),
                        width: 1.0,
                        radius: (height() as f32 / 2.0).into(),
                    },
                    ..Default::default()
                }
            }))
            .into()
    }
    fn style(&self) -> Option<cosmic::iced::theme::Style> {
        // Clear around the round ends.
        let c = theme::active();
        let on = c.cosmic().on_bg_color().into();
        Some(cosmic::iced::theme::Style {
            background_color: cosmic::iced::Color::TRANSPARENT,
            text_color: on,
            icon_color: on,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_long_text_shows_its_end_from_a_whole_word() {
        assert_eq!(tail("short", 10), "short");
        assert_eq!(tail("one two three four", 10), "…four");
        assert_eq!(tail("ééééé ààà", 5), "…ààà");
    }
}
