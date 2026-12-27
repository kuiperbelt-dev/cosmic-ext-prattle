//! Where a dictated text may go. Key presses in a window without a text field are commands there: a mail program
//! archives and deletes on single letters. So keys go only to programs that are known to take text that way, and
//! everything else waits in the Prattle window.

use std::path::{Path, PathBuf};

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

/// `takes_keys` is asked only when nothing else decides.
pub fn way(now: Moment, takes_keys: impl FnOnce() -> bool) -> Way {
    if now.secret || now.moved {
        Way::Nowhere
    } else if now.field {
        if now.other_window && !now.tapped_here {
            Way::Nowhere
        } else {
            Way::Field
        }
    } else if !now.had_field && !now.other_window && takes_keys() {
        Way::Keys
    } else {
        Way::Nowhere
    }
}

/// Whether the focused program, which offers no text field, takes text as key presses: a terminal does. `app` is the
/// window's app id. X11 programs do not count: XWayland reads the virtual keyboard's keys with its own key map, and
/// letters arrive as digits and punctuation.
pub fn takes_keys(app: &str) -> bool {
    is_terminal(app, &data_folders())
}

/// Terminals that may run without a desktop entry, as an unpacked download does.
const TERMINALS: [&str; 6] = [
    "kitty",
    "Alacritty",
    "foot",
    "org.wezfurlong.wezterm",
    "com.mitchellh.ghostty",
    "com.system76.CosmicTerm",
];

fn data_folders() -> Vec<PathBuf> {
    let home = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| Path::new(&h).join(".local/share")));
    let system = std::env::var_os("XDG_DATA_DIRS").unwrap_or_else(|| "/usr/local/share:/usr/share".into());
    home.into_iter().chain(std::env::split_paths(&system)).collect()
}

/// Whether the desktop entry of this app, found by its file name or window class, calls it a terminal.
fn is_terminal(app: &str, data: &[PathBuf]) -> bool {
    if app.is_empty() {
        return false;
    }
    if TERMINALS.contains(&app) {
        return true;
    }
    let entries = data
        .iter()
        .filter_map(|d| std::fs::read_dir(d.join("applications")).ok())
        .flatten()
        .filter_map(Result::ok)
        .map(|f| f.path())
        .filter(|p| p.extension().is_some_and(|e| e == "desktop"));
    for path in entries {
        let Ok(entry) = std::fs::read_to_string(&path) else {
            continue;
        };
        // Only the program's own group: actions further down have keys of their own.
        let lines = || {
            entry
                .lines()
                .skip_while(|l| l.trim() != "[Desktop Entry]")
                .skip(1)
                .take_while(|l| !l.starts_with('['))
        };
        let value = |key: &str| lines().find_map(|l| l.strip_prefix(key)?.trim_start().strip_prefix('='));
        let named = path.file_stem().is_some_and(|n| n.eq_ignore_ascii_case(app))
            || value("StartupWMClass").is_some_and(|c| c.trim().eq_ignore_ascii_case(app));
        if named && value("Categories").is_some_and(|c| c.split(';').any(|c| c.trim() == "TerminalEmulator")) {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    const YES: fn() -> bool = || true;
    const NO: fn() -> bool = || false;

    #[test]
    fn without_a_text_field_only_programs_that_take_keys_get_them() {
        let none = Moment::default();
        assert_eq!(way(none, NO), Way::Nowhere, "a message list, a web page");
        assert_eq!(way(none, YES), Way::Keys, "a terminal");
        let lost = Moment {
            had_field: true,
            ..none
        };
        assert_eq!(way(lost, YES), Way::Nowhere, "the field went away");
        let switched = Moment {
            other_window: true,
            tapped_here: true,
            ..none
        };
        assert_eq!(way(switched, YES), Way::Nowhere, "keys stay out of another window");
    }

    #[test]
    fn a_window_that_came_to_the_front_gets_nothing() {
        let field = Moment {
            field: true,
            had_field: true,
            ..Moment::default()
        };
        assert_eq!(way(field, NO), Way::Field);
        let other = Moment {
            other_window: true,
            ..field
        };
        assert_eq!(way(other, NO), Way::Nowhere);
        let chosen = Moment {
            tapped_here: true,
            ..other
        };
        assert_eq!(way(chosen, NO), Way::Field, "the user went there and tapped");
        assert_eq!(way(Moment { moved: true, ..chosen }, NO), Way::Nowhere);
        assert_eq!(way(Moment { secret: true, ..field }, YES), Way::Nowhere);
    }

    #[test]
    fn a_terminal_is_known_by_its_desktop_entry() {
        let dir = tempfile::tempdir().unwrap();
        let apps = dir.path().join("applications");
        std::fs::create_dir(&apps).unwrap();
        let write = |name: &str, text: &str| std::fs::write(apps.join(name), text).unwrap();
        write(
            "org.example.Term.desktop",
            "[Desktop Entry]\nCategories=System;TerminalEmulator;\n",
        );
        write(
            "snap_term.desktop",
            "[Desktop Entry]\nStartupWMClass=term2\nCategories=TerminalEmulator;\n",
        );
        write(
            "org.example.Mail.desktop",
            "[Desktop Entry]\nCategories=Email;\n[Desktop Action x]\nCategories=TerminalEmulator;\n",
        );
        let data = [dir.path().to_path_buf()];
        assert!(is_terminal("org.example.Term", &data));
        assert!(is_terminal("Term2", &data), "by its window class");
        assert!(!is_terminal("org.example.Mail", &data));
        assert!(!is_terminal("unknown", &data));
        assert!(!is_terminal("", &data));
        assert!(is_terminal("kitty", &[]));
    }
}
