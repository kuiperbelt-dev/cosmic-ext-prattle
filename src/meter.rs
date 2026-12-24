//! The level meter: a few bars that move with the voice, in the bubble and in the window.

use cosmic::iced::{Alignment, Background, Border, Length};
use cosmic::widget::{self, container};
use cosmic::{Element, theme};

const BARS: usize = 7;
const BAR: f32 = 4.0;
const HEIGHT: f32 = 24.0;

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

/// `resting`: nothing is recorded any more, so the bars are low and gray.
pub fn view<'a, M: 'static>(levels: &Levels, resting: bool) -> Element<'a, M> {
    let mut row = widget::Row::new()
        .spacing(BAR / 2.0)
        .align_y(Alignment::Center)
        .height(HEIGHT);
    for level in levels.bars() {
        let level = if resting { 0.0 } else { level };
        let bar = container(widget::Space::new())
            .width(BAR)
            .height(Length::Fixed(BAR + level * (HEIGHT - BAR)));
        row = row.push(bar.class(theme::Container::custom(move |theme| {
            let c = theme.cosmic();
            let color = if resting { c.bg_divider() } else { c.accent_color() };
            cosmic::iced::widget::container::Style {
                background: Some(Background::Color(color.into())),
                border: Border {
                    radius: (BAR / 2.0).into(),
                    ..Default::default()
                },
                ..Default::default()
            }
        })));
    }
    row.into()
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
