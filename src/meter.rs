//! The level meter: a few bars that move with the voice, in the bubble and in the window.

use std::f32::consts::TAU;
use std::time::{Duration, Instant};

use cosmic::cosmic_theme::palette::Srgba;
use cosmic::iced::advanced::widget::{Tree, tree};
use cosmic::iced::advanced::{Clipboard, Layout, Renderer as _, Shell, Widget, layout, mouse, renderer};
use cosmic::iced::{Background, Border, Event, Length, Rectangle, Size, window};
use cosmic::{Element, Renderer, Theme};
use cosmic_ext_parts::motion::{self, Glide};

const BARS: usize = 7;
const BAR: f32 = 4.0;
const GAP: f32 = BAR / 2.0;
const HEIGHT: f32 = 24.0;
const WIDTH: f32 = BARS as f32 * BAR + (BARS - 1) as f32 * GAP;

/// How far a bar is behind a level that goes up, and behind one that goes down.
const RISING: Duration = Duration::from_millis(30);
const FALLING: Duration = Duration::from_millis(120);
/// The wave: how high it goes (of 1), how long it takes, over how long it sets in, and between its frames.
const WAVE: f32 = 0.25;
const PERIOD: Duration = Duration::from_millis(1200);
const SETS_IN: Duration = Duration::from_millis(200);
const WAVE_FRAME: Duration = Duration::from_millis(33);
/// A bar this close above the wave has joined it. One frame of the wave moves less.
const JOINED: f32 = 0.05;

/// The latest levels, newest last.
#[derive(Debug, Clone, Default)]
pub struct Levels([f32; BARS]);

impl Levels {
    pub fn push(&mut self, level: f32) {
        self.0.rotate_left(1);
        self.0[BARS - 1] = level;
    }
    /// The bar heights, 0 to 1: the newest level in the middle, older ones to both sides.
    fn bars(&self) -> [f32; BARS] {
        let middle = BARS / 2;
        std::array::from_fn(|i| self.0[BARS - 1 - i.abs_diff(middle)])
    }
}

/// What the meter shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Doing {
    /// The bars follow the voice.
    Hearing,
    /// The text is being worked out: a low gray wave runs through the bars.
    Working,
    /// Nothing goes on: the bars are low, gray and still.
    Resting,
}

pub fn view<'a, M: 'a>(levels: &Levels, doing: Doing) -> Element<'a, M> {
    Element::new(Meter {
        levels: levels.bars(),
        doing,
    })
}

struct Meter {
    levels: [f32; BARS],
    doing: Doing,
}

#[derive(Default)]
struct Moving {
    bars: [Glide; BARS],
    /// Since when the wave has run.
    wave: Option<Instant>,
}

/// The height of bar `i`, 0 to 1, when the wave has run for `time`.
fn wave(i: usize, time: Duration) -> f32 {
    let turns = time.as_secs_f32() / PERIOD.as_secs_f32() - i as f32 / BARS as f32;
    WAVE * (turns * TAU).sin().max(0.0)
}

impl<M> Widget<M, Theme, Renderer> for Meter {
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<Moving>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(Moving::default())
    }

    fn size(&self) -> Size<Length> {
        Size::new(Length::Fixed(WIDTH), Length::Fixed(HEIGHT))
    }

    fn layout(&mut self, _: &mut Tree, _: &Renderer, limits: &layout::Limits) -> layout::Node {
        layout::atomic(limits, WIDTH, HEIGHT)
    }

    fn update(
        &mut self,
        tree: &mut Tree,
        event: &Event,
        _: Layout<'_>,
        _: mouse::Cursor,
        _: &Renderer,
        _: &mut dyn Clipboard,
        shell: &mut Shell<'_, M>,
        _: &Rectangle,
    ) {
        let Event::Window(window::Event::RedrawRequested(now)) = event else {
            return;
        };
        let now = *now;
        let moving = tree.state.downcast_mut::<Moving>();
        // With less motion asked for there is no wave.
        if self.doing == Doing::Working && !motion::still() {
            let since = *moving.wave.get_or_insert(now);
            let set_in = motion::part(since, SETS_IN, now);
            let mut falling = false;
            for (i, bar) in moving.bars.iter_mut().enumerate() {
                let to = set_in * wave(i, now.saturating_duration_since(since));
                if bar.at() > to + JOINED {
                    falling |= bar.toward(to, FALLING, now);
                } else {
                    bar.toward(to, Duration::ZERO, now);
                }
            }
            if falling {
                shell.request_redraw();
            } else {
                shell.request_redraw_at(now + WAVE_FRAME);
            }
        } else {
            moving.wave = None;
            let mut gliding = false;
            for (bar, level) in moving.bars.iter_mut().zip(self.levels) {
                let to = if self.doing == Doing::Hearing { level } else { 0.0 };
                let lag = if to > bar.at() { RISING } else { FALLING };
                gliding |= bar.toward(to, lag, now);
            }
            if gliding {
                shell.request_redraw();
            }
        }
    }

    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut Renderer,
        theme: &Theme,
        _: &renderer::Style,
        layout: Layout<'_>,
        _: mouse::Cursor,
        _: &Rectangle,
    ) {
        let c = theme.cosmic();
        let color = match self.doing {
            Doing::Hearing => c.accent_color(),
            // Clear enough to be seen moving, and still quieter than the voice.
            Doing::Working => Srgba {
                alpha: 0.6,
                ..c.on_bg_color()
            },
            Doing::Resting => c.bg_divider(),
        };
        let bounds = layout.bounds();
        for (i, bar) in tree.state.downcast_ref::<Moving>().bars.iter().enumerate() {
            let height = BAR + bar.at().clamp(0.0, 1.0) * (HEIGHT - BAR);
            renderer.fill_quad(
                renderer::Quad {
                    bounds: Rectangle {
                        x: bounds.x + i as f32 * (BAR + GAP),
                        y: bounds.y + (HEIGHT - height) / 2.0,
                        width: BAR,
                        height,
                    },
                    border: Border {
                        radius: (BAR / 2.0).into(),
                        ..Default::default()
                    },
                    ..Default::default()
                },
                Background::Color(color.into()),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_newest_level_is_in_the_middle() {
        let mut l = Levels::default();
        for x in [0.1, 0.2, 0.3, 0.4] {
            l.push(x);
        }
        assert_eq!(l.bars(), [0.1, 0.2, 0.3, 0.4, 0.3, 0.2, 0.1]);
    }
}
