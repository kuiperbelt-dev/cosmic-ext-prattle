//! The settings, stored with cosmic-config, and where the app keeps its files.

use cosmic::cosmic_config::{self, CosmicConfigEntry, cosmic_config_derive::CosmicConfigEntry};
use dictation_core::engine::Folders;
use std::path::PathBuf;

#[derive(Debug, Clone, PartialEq, Eq, CosmicConfigEntry, serde::Serialize, serde::Deserialize)]
#[version = 1]
pub struct Config {
    /// The service runs and starts with the session.
    pub enabled: bool,
    /// The PulseAudio name of the microphone. Empty: the system's default.
    pub microphone: String,
    /// Names and terms written the user's way.
    pub words: Vec<String>,
    /// "comma" and "period" said aloud become marks.
    pub spoken_marks: bool,
    pub use_gpu: bool,
    /// A tap of the shortcut listens until the next one, beside holding it.
    pub tap_latches: bool,
    /// Tones when it starts and stops listening.
    pub tones: bool,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            enabled: false,
            microphone: String::new(),
            words: vec![],
            spoken_marks: true,
            use_gpu: true,
            tap_latches: true,
            tones: true,
        }
    }
}

impl Config {
    /// The saved settings, with the default for each one that is missing.
    pub fn load() -> Config {
        cosmic_config::Config::new(crate::APP_ID, Config::VERSION)
            .map(|c| Config::get_entry(&c).unwrap_or_else(|(_, config)| config))
            .unwrap_or_default()
    }
    pub fn save(&self) -> Result<(), cosmic_config::Error> {
        self.write_entry(&cosmic_config::Config::new(crate::APP_ID, Config::VERSION)?)
    }
}

/// Adds what is in `typed`, one word or several with commas or line breaks between them. Words that are there already
/// are skipped. The list stays in alphabetical order.
pub fn add_words(list: &mut Vec<String>, typed: &str) {
    for w in typed.split([',', '\n']).map(str::trim).filter(|w| !w.is_empty()) {
        if !list.iter().any(|have| have == w) {
            list.push(w.to_string());
        }
    }
    list.sort_by_key(|w| w.to_lowercase());
}

fn base(var: &str, fallback: &str) -> PathBuf {
    std::env::var_os(var)
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(fallback))
        .join(crate::BINARY)
}

pub fn folders() -> Folders {
    Folders {
        models: base("XDG_DATA_HOME", ".local/share").join("models"),
        cache: base("XDG_CACHE_HOME", ".cache"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_are_added_once_and_sorted() {
        let mut list = vec!["Klipper".to_string()];
        add_words(&mut list, " Voron, Klipper ,helixScreen\nAFC,, ");
        assert_eq!(list, ["AFC", "helixScreen", "Klipper", "Voron"]);
        add_words(&mut list, "  ");
        assert_eq!(list.len(), 4);
    }
}
