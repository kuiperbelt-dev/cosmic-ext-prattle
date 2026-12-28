//! Where a dictated text may go. Key presses in a window without a text field are commands there: a mail program
//! archives and deletes on single letters. So keys go only to programs that are known to take text that way, and
//! everything else waits in the Prattle window.

/// What is known at the moment the text is to go in.
#[derive(Debug, Clone, Copy, Default)]
pub struct Moment {
    /// A text field has the focus.
    pub field: bool,
    /// It is a password field.
    pub secret: bool,
    /// The dictation had a text field to go to.
    pub had_field: bool,
    /// Another window has the focus than when the key went up.
    pub moved: bool,
    /// Another window has the focus than when the dictation began.
    pub other_window: bool,
    /// The user tapped the shortcut in this window to end the dictation.
    pub tapped_here: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Way {
    Field,
    Keys,
    /// The text is kept.
    Nowhere,
}

/// `terminal`: the focused program, which offers no text field, takes text as key presses.
pub fn way(now: Moment, terminal: bool) -> Way {
    if now.secret || now.moved {
        Way::Nowhere
    } else if now.field {
        if now.other_window && !now.tapped_here {
            Way::Nowhere
        } else {
            Way::Field
        }
    } else if !now.had_field && !now.other_window && terminal {
        Way::Keys
    } else {
        Way::Nowhere
    }
}

/// Whether the app shows text that is not final yet. libcosmic's text fields and COSMIC Terminal take such text and
/// draw nothing; other toolkits draw it at the cursor. No app has the focus while a launcher or the panel has it.
pub fn draws_live_text(app: &str) -> bool {
    !app.is_empty() && !is_cosmic(app)
}

/// Whether the app is known to be made with COSMIC's toolkit.
pub fn is_cosmic(app: &str) -> bool {
    [
        "com.system76.",
        "dev.kuiperbelt.",
        "io.github.prestonbrown.cosmic",
        "io.github.cosmic_utils.",
    ]
    .iter()
    .any(|p| app.starts_with(p))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn without_a_text_field_only_programs_that_take_keys_get_them() {
        let none = Moment::default();
        assert_eq!(way(none, false), Way::Nowhere, "a message list, a web page");
        assert_eq!(way(none, true), Way::Keys, "a terminal");
        let lost = Moment {
            had_field: true,
            ..none
        };
        assert_eq!(way(lost, true), Way::Nowhere, "the field went away");
        let switched = Moment {
            other_window: true,
            tapped_here: true,
            ..none
        };
        assert_eq!(way(switched, true), Way::Nowhere, "keys stay out of another window");
    }

    #[test]
    fn a_window_that_came_to_the_front_gets_nothing() {
        let field = Moment {
            field: true,
            had_field: true,
            ..Moment::default()
        };
        assert_eq!(way(field, false), Way::Field);
        let other = Moment {
            other_window: true,
            ..field
        };
        assert_eq!(way(other, false), Way::Nowhere);
        let chosen = Moment {
            tapped_here: true,
            ..other
        };
        assert_eq!(way(chosen, false), Way::Field, "the user went there and tapped");
        assert_eq!(way(Moment { moved: true, ..chosen }, false), Way::Nowhere);
        assert_eq!(way(Moment { secret: true, ..field }, true), Way::Nowhere);
    }

    #[test]
    fn cosmic_apps_need_the_bubble() {
        assert!(!draws_live_text("com.system76.CosmicTerm"));
        assert!(!draws_live_text("io.github.prestonbrown.cosmic_ext_contacts"));
        assert!(!draws_live_text("dev.kuiperbelt.Contacts"));
        assert!(draws_live_text("kitty"));
        assert!(draws_live_text("libreoffice-writer"));
        assert!(!draws_live_text(""), "a launcher or the panel");
    }
}
