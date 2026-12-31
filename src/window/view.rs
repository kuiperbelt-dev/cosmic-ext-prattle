//! What the window shows. Rows and sections are libcosmic's settings widgets, as in COSMIC Settings.

use std::sync::LazyLock;

use cosmic::iced::{Alignment, Length};
use cosmic::widget::{self, settings, text};
use cosmic::{Element, theme};
use dictation_core::download;

use super::setup::Failure;
use super::{Message, Page, Trying, Window};
use crate::keys::{KEY_LABEL, Shortcut, shown};
use crate::{NAME, fl, meter};

/// The sections' widest.
const MAX_WIDTH: f32 = 800.0;
const TRY_HEIGHT: f32 = 120.0;
const MICROPHONE_WIDTH: f32 = 380.0;
/// Microphone names up to this many characters fit the list at its own width.
const SHORT_NAME: usize = 24;
/// The scrolling page.
pub static PAGE: LazyLock<widget::Id> = LazyLock::new(widget::Id::unique);

pub fn view(w: &Window) -> Element<'_, Message> {
    let space = theme::spacing();
    let mut page: Vec<Element<'_, Message>> = vec![];
    if let Some(note) = &w.note {
        page.push(widget::warning(note.as_str()).on_close(Message::CloseNote).into());
    }
    match w.page {
        Page::Words => page.push(words(w)),
        Page::Main if !w.set_up => {
            page.push(setup(w));
            page.push(about_row());
        }
        Page::Main => {
            page.push(switch(w));
            if !w.kept.is_empty() {
                page.push(kept(w));
            }
            if w.config.enabled {
                page.push(try_it(w));
            }
            page.push(options(w));
            page.push(about_row());
        }
    }
    let column = settings::view_column(page)
        .spacing(space.space_m)
        .max_width(MAX_WIDTH + 2.0 * f32::from(space.space_s))
        .padding([0, space.space_s, space.space_m, space.space_s]);
    // A drawer laid over the page rebuilds it at the top, so the scroll place is put back when it shows.
    let page =
        cosmic::iced::widget::sensor(widget::container(column).center_x(Length::Fill)).on_show(|_| Message::PageShown);
    widget::scrollable(page)
        .id(PAGE.clone())
        .on_scroll(|v| Message::Scrolled(v.absolute_offset()))
        .into()
}

fn gigabytes(bytes: u64) -> String {
    format!("{:.1}", bytes as f64 / 1e9)
}

fn setup(w: &Window) -> Element<'_, Message> {
    if !crate::processor_fits() {
        return settings::section()
            .title(fl!("setup-title"))
            .add(text::body(fl!("setup-processor")))
            .into();
    }
    let total = download::total_bytes();
    let have = w.download.have;
    let start = if have > 0 {
        fl!("setup-again")
    } else {
        fl!("setup-download")
    };
    let row = match w.download.bytes {
        Some(done) => {
            let (status, cancel) = if w.download.canceling {
                (fl!("canceling"), None)
            } else {
                let progress = fl!("setup-progress", done = gigabytes(done), total = gigabytes(total));
                (progress, Some(Message::CancelDownload))
            };
            settings::item::builder(fl!("setup-models"))
                .description(status)
                .control(widget::button::standard(fl!("cancel")).on_press_maybe(cancel))
        }
        None => if have > 0 {
            settings::item::builder(fl!("setup-models")).description(fl!(
                "setup-here",
                done = gigabytes(have),
                total = gigabytes(total)
            ))
        } else {
            settings::item::builder(fl!("setup-needs", size = gigabytes(total)))
        }
        .control(widget::button::suggested(start.clone()).on_press(Message::Download)),
    };
    let mut section = settings::section()
        .title(fl!("setup-title"))
        .add(text::body(fl!("setup-body")))
        .add(row);
    if let Some(done) = w.download.bytes {
        section = section.add(widget::determinate_linear(done as f32 / total as f32).width(Length::Fill));
    }
    if let Some(why) = &w.download.failed {
        section = section.add(text::body(match why {
            Failure::Network => fl!("setup-offline", button = start),
            Failure::Space => fl!("setup-space", size = gigabytes(total - have)),
            Failure::Denied => fl!("setup-denied"),
            Failure::Other => fl!("setup-failed"),
        }));
    }
    section.into()
}

fn switch(w: &Window) -> Element<'_, Message> {
    let status = match &w.service {
        _ if !w.config.enabled => fl!("status-off"),
        None => fl!("status-stopped"),
        Some(s) if s.failed => fl!("trouble-models"),
        Some(s) if s.blocked => fl!("status-blocked"),
        Some(s) if !s.ready => fl!("status-starting"),
        Some(s) if s.gpu.is_none() && s.testing => fl!("status-testing"),
        Some(_) => fl!("status-ready"),
    };
    let failed = w.config.enabled && w.service.as_ref().is_some_and(|s| s.failed);
    settings::section()
        .add(
            settings::item::builder(fl!("enabled"))
                .description(status)
                .toggler(w.config.enabled, Message::Enable),
        )
        .add_maybe(failed.then(|| {
            settings::item::builder(fl!("setup-models"))
                .description(fl!("repair-hint"))
                .control(widget::button::standard(fl!("repair")).on_press(Message::Repair))
        }))
        .into()
}

/// Texts that were not put into any app. They stay until Prattle ends.
fn kept(w: &Window) -> Element<'_, Message> {
    let mut section = settings::section().title(fl!("kept-title"));
    for (i, kept) in w.kept.iter().enumerate() {
        let copy = if w.copied == Some(i) {
            fl!("copied")
        } else {
            fl!("copy")
        };
        section = section.add(
            widget::Row::new()
                .spacing(theme::spacing().space_s)
                .align_y(Alignment::Center)
                .push(text::body(kept.as_str()).width(Length::Fill))
                .push(widget::button::standard(copy).on_press(Message::Copy(i))),
        );
    }
    section.into()
}

fn try_it(w: &Window) -> Element<'_, Message> {
    let space = theme::spacing();
    let ready = w.service.as_ref().is_some_and(|s| s.ready);
    let hint = match (&w.trying, &w.shortcut) {
        (Trying::No, Some(Shortcut::Set { keys, lone: false })) => fl!("try-hint", key = keys.as_str()),
        (Trying::No, Some(Shortcut::Set { keys, lone: true })) => fl!("try-hint-tap", key = keys.as_str()),
        (Trying::No, _) => fl!("try-hint-no-key"),
        (Trying::Listening, _) if w.muted => fl!("muted"),
        (Trying::Listening, _) if !w.hears => fl!("status-starting"),
        _ => fl!("listening"),
    };
    let button = match w.trying {
        Trying::No => widget::button::suggested(fl!("try-talk")).on_press_maybe(ready.then_some(Message::Talk)),
        Trying::Listening => widget::button::standard(fl!("try-stop")).on_press(Message::Talk),
        Trying::Thinking => widget::button::standard(fl!("try-stop")),
    };
    let bar = widget::Row::new()
        .spacing(space.space_s)
        .align_y(Alignment::Center)
        .push(text::caption(hint).width(Length::Fill))
        .push(meter::view(
            &w.levels,
            match w.trying {
                Trying::Listening => meter::Doing::Hearing,
                Trying::Thinking => meter::Doing::Working,
                Trying::No => meter::Doing::Resting,
            },
        ))
        .push(button);
    let paper = widget::TextEditor::new(&w.text)
        .on_action(Message::Edit)
        .height(Length::Fixed(TRY_HEIGHT));
    settings::section()
        .title(fl!("try-title"))
        .add(widget::Column::new().spacing(space.space_xs).push(paper).push(bar))
        .into()
}

/// The names in the microphone's list, and which is chosen.
fn microphone_choices(w: &Window) -> (Vec<String>, usize) {
    let default = w.microphones.iter().find(|m| m.name == w.default_microphone);
    let mut names = vec![match default {
        Some(m) => fl!("microphone-default-is", name = m.label.as_str()),
        None => fl!("microphone-default"),
    }];
    names.extend(w.microphones.iter().map(|m| m.label.clone()));
    let wanted = &w.config.microphone;
    let chosen = if wanted.is_empty() {
        0
    } else if let Some(i) = w.microphones.iter().position(|m| m.name == *wanted) {
        i + 1
    } else {
        let label = Some(&w.config.microphone_label)
            .filter(|l| !l.is_empty())
            .unwrap_or(wanted);
        names.push(fl!("microphone-gone", name = label.as_str()));
        names.len() - 1
    };
    (names, chosen)
}

fn options(w: &Window) -> Element<'_, Message> {
    let (microphones, chosen) = microphone_choices(w);
    let width = if microphones.iter().any(|m| m.chars().count() > SHORT_NAME) {
        Length::Fixed(MICROPHONE_WIDTH)
    } else {
        Length::Shrink
    };
    settings::section()
        .title(fl!("settings-title"))
        .add(shortcut(w))
        // A lone key can only be tapped.
        .add_maybe(
            (!matches!(w.shortcut, Some(Shortcut::Set { lone: true, .. }))).then(|| {
                settings::item::builder(fl!("taps"))
                    .description(fl!("taps-hint"))
                    .toggler(w.config.tap_latches, Message::Taps)
            }),
        )
        // Wide enough for the names, so their list does not run out of the window.
        .add(settings::flex_item(
            fl!("microphone"),
            widget::dropdown(microphones, Some(chosen), Message::Microphone).width(width),
        ))
        .add(
            widget::list::button(
                settings::item::builder(fl!("words"))
                    .description(fl!("words-hint"))
                    .control(
                        widget::Row::new()
                            .spacing(theme::spacing().space_xs)
                            .align_y(Alignment::Center)
                            .push(text::body(fl!("words-count", count = w.config.words.len())))
                            .push(widget::icon::from_name("go-next-symbolic").size(16)),
                    ),
            )
            .on_press(Message::Page(Page::Words)),
        )
        .add(
            settings::item::builder(fl!("marks"))
                .description(fl!("marks-hint"))
                .toggler(w.config.spoken_marks, Message::Marks),
        )
        .add(
            settings::item::builder(fl!("tones"))
                .description(fl!("tones-hint"))
                .toggler(w.config.tones, Message::Tones),
        )
        .add(
            settings::item::builder(fl!("gpu"))
                .description(fl!("gpu-hint"))
                .toggler(w.config.use_gpu, Message::Gpu),
        )
        .into()
}

fn shortcut(w: &Window) -> Element<'_, Message> {
    let buttons = |list: Vec<Element<'static, Message>>| {
        widget::Row::with_children(list)
            .spacing(theme::spacing().space_xs)
            .align_y(Alignment::Center)
    };
    let cancel = || {
        widget::button::standard(fl!("cancel"))
            .on_press(Message::Record(false))
            .into()
    };
    let row = settings::item::builder(fl!("shortcut"));
    if let Some(r) = &w.recording {
        let pressed = r.keys();
        return if let Some((keys, runs)) = &r.taken {
            // Cancel stays where it was while the keys were pressed, so a second click cannot take them.
            row.description(fl!("shortcut-runs", key = shown(keys), what = runs.as_str()))
                .control(buttons(vec![
                    widget::button::suggested(fl!("shortcut-replace"))
                        .on_press(Message::TakeKeys)
                        .into(),
                    cancel(),
                ]))
        } else if let Some(keys) = &r.refused {
            row.description(if keys.is_empty() {
                fl!("shortcut-unknown")
            } else {
                fl!("shortcut-refused", key = shown(keys))
            })
            .control(buttons(vec![cancel()]))
        } else if pressed.is_empty() {
            row.description(fl!("shortcut-press")).control(buttons(vec![cancel()]))
        } else {
            row.description(fl!("shortcut-press"))
                .control(buttons(vec![text::body(shown(&pressed)).into(), cancel()]))
        }
        .into();
    }
    let change = |label| widget::button::standard(label).on_press(Message::Record(true)).into();
    match &w.shortcut {
        Some(Shortcut::Set { keys, lone }) => row
            .description(match (lone, w.config.tap_latches) {
                (true, _) => fl!("shortcut-tap"),
                (false, true) => fl!("shortcut-hold-or-tap"),
                (false, false) => fl!("shortcut-hold"),
            })
            .control(buttons(vec![
                text::body(keys.clone()).into(),
                change(fl!("shortcut-change")),
            ])),
        Some(Shortcut::Taken) => row
            .description(fl!("shortcut-taken", key = KEY_LABEL))
            .control(buttons(vec![
                change(fl!("shortcut-other")),
                widget::button::standard(fl!("shortcut-replace"))
                    .on_press(Message::UseShortcut { replace: true })
                    .into(),
            ])),
        Some(Shortcut::Free) => row.description(fl!("shortcut-none")).control(buttons(vec![
            change(fl!("shortcut-other")),
            widget::button::suggested(fl!("shortcut-use", key = KEY_LABEL))
                .on_press(Message::UseShortcut { replace: false })
                .into(),
        ])),
        None => row
            .description(fl!("shortcut-none"))
            .control(buttons(vec![change(fl!("shortcut-change"))])),
    }
    .into()
}

fn words(w: &Window) -> Element<'_, Message> {
    let space = theme::spacing();
    // COSMIC Settings' head of a page inside a page: the way back, then the title.
    let back = widget::button::text(NAME)
        .leading_icon(widget::icon::from_name("go-previous-symbolic").size(16))
        .padding(0)
        .on_press(Message::Page(Page::Main));
    let head = widget::Column::new()
        .spacing(space.space_xxxs)
        .push(back)
        .push(text::title3(fl!("words")));
    let add = widget::Row::new()
        .spacing(space.space_s)
        .align_y(Alignment::Center)
        .push(
            widget::text_input(fl!("words-add"), w.typed.as_str())
                .on_input(Message::Typed)
                .on_submit(|_| Message::AddWord)
                .width(Length::Fill),
        )
        .push(
            widget::text_input(fl!("words-heard"), w.typed_heard.as_str())
                .on_input(Message::TypedHeard)
                .on_submit(|_| Message::AddWord)
                .width(Length::Fill),
        )
        .push(
            widget::button::suggested(fl!("words-add-button"))
                .on_press_maybe((!w.typed.trim().is_empty()).then_some(Message::AddWord)),
        );
    let mut list = settings::section();
    if w.config.words.is_empty() {
        list = list.add(text::body(fl!("words-none")));
    }
    for (i, word) in w.config.words.iter().enumerate() {
        let remove =
            widget::button::icon(widget::icon::from_name("edit-delete-symbolic")).on_press(Message::RemoveWord(i));
        let mut item = settings::item::builder(word.as_str());
        if let Some(heard) = w.config.heard_as.get(word) {
            item = item.description(fl!("words-also", heard = heard.as_str()));
        }
        list = list.add(item.control(remove));
    }
    widget::Column::new()
        .spacing(space.space_m)
        .push(head)
        .push(text::body(fl!("words-about")))
        .push(add)
        .push(list)
        .into()
}

fn about_row<'a>() -> Element<'a, Message> {
    settings::section()
        .add(widget::list::button(text::body(fl!("menu-about", name = NAME))).on_press(Message::ToggleAbout))
        .into()
}
