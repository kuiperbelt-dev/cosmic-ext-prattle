//! The settings, stored with cosmic-config, and where the app keeps its files.

use cosmic::cosmic_config::{self, CosmicConfigEntry, cosmic_config_derive::CosmicConfigEntry};
use dictation_core::engine::Folders;
use std::collections::BTreeMap;
use std::path::PathBuf;

#[derive(Debug, Clone, PartialEq, Eq, CosmicConfigEntry, serde::Serialize, serde::Deserialize)]
#[version = 1]
pub struct Config {
    /// The service runs and starts with the session.
    pub enabled: bool,
    /// The PulseAudio name of the microphone. Empty: the system's default.
    pub microphone: String,
    /// What it was called when it was chosen, to name it while it is not there.
    pub microphone_label: String,
    /// Names and terms written the user's way.
    pub words: Vec<String>,
    /// For some of them, what is heard in their place, with commas between several.
    pub heard_as: BTreeMap<String, String>,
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
            microphone_label: String::new(),
            words: vec![],
            heard_as: BTreeMap::new(),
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

/// A word taken off the list, with what it was heard as.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Removed {
    pub word: String,
    pub heard: Option<String>,
}

impl Config {
    /// `add_words`, and `heard` as what is heard in place of the one word typed. A word that is there already gets it
    /// added.
    pub fn add_word(&mut self, typed: &str, heard: &str) {
        add_words(&mut self.words, typed);
        let word = typed.trim();
        if !self.words.iter().any(|w| w == word) {
            return;
        }
        let mut all: Vec<String> = self
            .heard_as
            .get(word)
            .map_or("", String::as_str)
            .split(", ")
            .map(str::to_string)
            .collect();
        add_words(&mut all, heard);
        all.retain(|h| !h.is_empty());
        if !all.is_empty() {
            self.heard_as.insert(word.to_string(), all.join(", "));
        }
    }
    pub fn remove_word(&mut self, i: usize) -> Option<Removed> {
        (i < self.words.len()).then(|| {
            let word = self.words.remove(i);
            let heard = self.heard_as.remove(&word);
            Removed { word, heard }
        })
    }
    /// Puts back what `remove_word` took.
    pub fn restore_word(&mut self, r: Removed) {
        add_words(&mut self.words, &r.word);
        if let Some(heard) = r.heard {
            self.heard_as.insert(r.word, heard);
        }
    }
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
    fn what_a_word_is_heard_as_goes_with_it() {
        let mut c = Config::default();
        c.add_word("Klipper", " clipper ");
        c.add_word("Klipper", "cliper, clipper");
        c.add_word("Voron", "");
        assert_eq!(c.words, ["Klipper", "Voron"]);
        assert_eq!(c.heard_as["Klipper"], "cliper, clipper");
        assert!(!c.heard_as.contains_key("Voron"));
        // Several words typed at once: it cannot be told which one is meant.
        c.add_word("AFC, Kalico", "calico");
        assert_eq!(c.words.len(), 4);
        assert_eq!(c.heard_as.len(), 1);
        let before = c.clone();
        let removed = c
            .remove_word(c.words.iter().position(|w| w == "Klipper").unwrap())
            .unwrap();
        assert!(c.heard_as.is_empty());
        c.restore_word(removed);
        assert_eq!(c, before);
    }

    #[test]
    fn words_are_added_once_and_sorted() {
        let mut list = vec!["Klipper".to_string()];
        add_words(&mut list, " Voron, Klipper ,helixScreen\nAFC,, ");
        assert_eq!(list, ["AFC", "helixScreen", "Klipper", "Voron"]);
        add_words(&mut list, "  ");
        assert_eq!(list.len(), 4);
    }
}
