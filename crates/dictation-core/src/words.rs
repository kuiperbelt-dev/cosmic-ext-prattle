//! The user's own words, matched by sound.
//! 1. Same letters, other spacing or capitals ("helix screen"): fixed unless the result is also an ordinary word.
//! 2. Nearly the same sound, heard as something the dictionary does not know ("moonreaker"): fixed.
//! 3. Nearly the same sound, heard as ordinary words ("clipper"): fixed only when another listed word is in the sentence.
//!
//! What the user says a word is heard as ("clipper" for Klipper) is always fixed.
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    ffi::{CStr, CString, c_char, c_int, c_void},
    path::Path,
};

/// Share of sounds that may differ, for ordinary words and for words the dictionary does not know.
const NEAR: f32 = 0.2;
const NEAR_UNKNOWN: f32 = 0.3;
/// Share of letters that may differ in a word the dictionary does not know: espeak can guess its vowels wrong.
const NEAR_SPELLED: f32 = 0.15;
/// English word lists, the first that is there counts. Fedora has only `words`, with American and British spellings;
/// on Debian that name leads to whichever list was chosen, so the American one comes first.
const DICTIONARIES: [&str; 2] = ["/usr/share/dict/american-english", "/usr/share/dict/words"];

unsafe extern "C" {
    fn espeak_Initialize(output: c_int, buflength: c_int, path: *const c_char, options: c_int) -> c_int;
    fn espeak_SetVoiceByName(name: *const c_char) -> c_int;
    fn espeak_TextToPhonemes(text: *mut *const c_void, textmode: c_int, phonememode: c_int) -> *const c_char;
}

/// espeak keeps global state, so there is one `Words` per process and it stays on one thread.
pub struct Words {
    list: Vec<(String, Vec<char>)>,
    /// What is heard in place of a listed word, without spaces, and that word's place in `list`.
    also: Vec<(String, usize)>,
    dict: HashSet<String>,
    heard: HashMap<String, Vec<char>>,
}

#[derive(Clone)]
struct Hit {
    rank: f32,
    first: usize,
    count: usize,
    from: usize,
    to: usize,
    word: usize,
    ordinary: bool,
}

/// A listed name without the spaces, hyphens and apostrophes that speech has none of. One with digits stays whole.
fn letters(name: &str) -> String {
    if name.chars().all(|c| c.is_ascii_alphabetic() || " '-".contains(c)) {
        name.chars()
            .filter(char::is_ascii_alphabetic)
            .collect::<String>()
            .to_lowercase()
    } else {
        name.to_lowercase()
    }
}

/// The words of the first list with any, lowercased.
fn word_list(paths: &[&Path]) -> HashSet<String> {
    paths
        .iter()
        .filter_map(|p| std::fs::read_to_string(p).ok())
        .find(|text| !text.is_empty())
        .unwrap_or_default()
        .lines()
        .map(str::to_lowercase)
        .collect()
}

/// The word with a short vowel: "pradle" sounds like "cradle", "praddle" like "saddle". The speech model cannot know
/// which one a name wants.
fn doubled(word: &str) -> Option<String> {
    let c: Vec<char> = word.chars().collect();
    let vowel = |i: usize| c.get(i).is_some_and(|c| "aeiouy".contains(*c));
    let at = (1..c.len()).find(|&i| {
        let ends_in_le = i + 3 == c.len() && c[i + 1..] == ['l', 'e'];
        vowel(i - 1) && !vowel(i) && !"hwx".contains(c[i]) && (vowel(i + 1) || ends_in_le)
    })?;
    Some(c[..=at].iter().chain(&c[at..]).collect())
}

fn distance(a: &[char], b: &[char]) -> usize {
    let mut p: Vec<usize> = (0..=b.len()).collect();
    for (i, x) in a.iter().enumerate() {
        let mut q = vec![i + 1];
        for (j, y) in b.iter().enumerate() {
            q.push((p[j + 1] + 1).min(q[j] + 1).min(p[j] + (x != y) as usize))
        }
        p = q;
    }
    p[b.len()]
}

/// Byte ranges of the sentences in `t`: a stop, white space, then a capital.
fn sentences(t: &str) -> Vec<(usize, usize)> {
    let c: Vec<(usize, char)> = t.char_indices().collect();
    let (mut out, mut from) = (vec![], 0);
    for i in 1..c.len() {
        if !c[i].1.is_uppercase() || !c[i - 1].1.is_whitespace() {
            continue;
        }
        if c[..i]
            .iter()
            .rev()
            .find(|x| !x.1.is_whitespace())
            .is_some_and(|x| ".!?".contains(x.1))
        {
            out.push((from, c[i].0));
            from = c[i].0
        }
    }
    out.push((from, t.len()));
    out
}

/// Byte ranges of the words in `t`: letters, and apostrophes after the first letter.
fn tokens(t: &str) -> Vec<(usize, usize)> {
    let (mut out, mut from) = (vec![], None);
    for (i, c) in t.char_indices().chain([(t.len(), ' ')]) {
        match from {
            None if c.is_ascii_alphabetic() => from = Some(i),
            Some(f) if !(c.is_ascii_alphabetic() || c == '\'') => {
                out.push((f, i));
                from = None
            }
            _ => {}
        }
    }
    out
}

impl Default for Words {
    fn default() -> Self {
        Self::new()
    }
}

impl Words {
    pub fn new() -> Words {
        // 1 = no sound output, 0x8000 = report errors instead of exiting.
        let ok = unsafe {
            espeak_Initialize(1, 0, std::ptr::null(), 0x8000) > 0 && espeak_SetVoiceByName(c"en-us".as_ptr()) == 0
        };
        if !ok {
            cosmic_ext_log::warning!(
                "espeak-failed",
                "eSpeak did not start; words are matched by spelling only"
            )
        }
        let dict = word_list(&DICTIONARIES.map(Path::new));
        if dict.is_empty() {
            cosmic_ext_log::warning!(
                "word-list-missing",
                "No English word list (package wamerican or words); listed words change only when another one is near"
            )
        }
        Words {
            list: vec![],
            also: vec![],
            dict,
            heard: HashMap::new(),
        }
    }
    /// Takes a new list. Blank entries are skipped. `heard_as`: for some words, what is heard in their place, with commas
    /// between several.
    pub fn set(&mut self, words: &[String], heard_as: &BTreeMap<String, String>) {
        let wanted: Vec<&str> = words.iter().map(|w| w.trim()).filter(|w| !w.is_empty()).collect();
        self.also = wanted
            .iter()
            .enumerate()
            .flat_map(|(i, w)| {
                let heard = heard_as.get(*w).map_or("", String::as_str);
                heard.split(',').map(move |h| (letters(h.trim()), i))
            })
            .filter(|h| !h.0.is_empty())
            .collect();
        if self.list.iter().map(|w| w.0.as_str()).eq(wanted.iter().copied()) {
            return;
        }
        self.list = wanted.into_iter().map(|w| (w.to_string(), self.sound(w))).collect();
    }
    fn sound(&mut self, w: &str) -> Vec<char> {
        if let Some(s) = self.heard.get(w) {
            return s.clone();
        }
        let mut s = String::new();
        if let Ok(c) = CString::new(w) {
            let mut p = c.as_ptr() as *const c_void;
            while !p.is_null() {
                // 1 = the text is UTF-8, 2 = answer in IPA.
                let r = unsafe { espeak_TextToPhonemes(&mut p, 1, 2) };
                if r.is_null() {
                    break;
                }
                s += &unsafe { CStr::from_ptr(r) }.to_string_lossy();
            }
        }
        let s: Vec<char> = s.chars().filter(|c| !" ˈˌː\u{361}\u{200d}\n_".contains(*c)).collect();
        if self.heard.len() > 50_000 {
            self.heard.clear()
        }
        self.heard.insert(w.into(), s.clone());
        s
    }
    fn known(&self, w: &str) -> bool {
        if self.dict.is_empty() {
            return true;
        }
        let l = w.to_lowercase();
        self.dict.contains(&l) || self.dict.contains(l.trim_end_matches('s'))
    }

    /// The text with the user's words put right, and what was changed.
    pub fn fix(&mut self, text: &str) -> (String, Vec<(String, String)>) {
        let (mut out, mut changes) = (String::new(), vec![]);
        if self.list.is_empty() {
            return (text.into(), changes);
        }
        for (a, b) in sentences(text) {
            out += &self.fix_sentence(&text[a..b], &mut changes)
        }
        (out, changes)
    }
    fn fix_sentence(&mut self, s: &str, changes: &mut Vec<(String, String)>) -> String {
        let t = tokens(s);
        let mut hits = vec![];
        for i in 0..t.len() {
            for count in 1..=3.min(t.len() - i) {
                let (from, mut to) = (t[i].0, t[i + count - 1].1);
                if !s[from..to]
                    .chars()
                    .all(|c| c.is_ascii_alphabetic() || " '-".contains(c))
                {
                    continue;
                }
                if s[from..to].ends_with("'s") {
                    to -= 2
                }
                let said = &s[from..to];
                let flat: String = said
                    .chars()
                    .filter(|c| c.is_ascii_alphabetic())
                    .collect::<String>()
                    .to_lowercase();
                if let Some(&(_, word)) = self.also.iter().find(|h| h.0 == flat) {
                    // The user said so: before every guess.
                    hits.push(Hit {
                        rank: -1.0,
                        first: i,
                        count,
                        from,
                        to,
                        word,
                        ordinary: false,
                    });
                    continue;
                }
                if let Some(word) = self.list.iter().position(|w| letters(&w.0) == flat) {
                    let ordinary = count == 1 && self.dict.contains(&flat);
                    hits.push(Hit {
                        rank: if ordinary { 0.01 } else { 0.0 },
                        first: i,
                        count,
                        from,
                        to,
                        word,
                        ordinary,
                    });
                    continue;
                }
                if flat.len() < 4 {
                    continue;
                }
                let p = self.sound(said);
                let ordinary = said.split(' ').all(|w| self.known(w));
                let short = (!ordinary && count == 1).then(|| doubled(&flat)).flatten();
                let short = short.map(|w| self.sound(&w));
                for (word, (name, q)) in self.list.iter().enumerate() {
                    if !ordinary && flat.len() >= 6 {
                        let (a, b): (Vec<char>, Vec<char>) =
                            (flat.chars().collect(), name.to_lowercase().chars().collect());
                        let d = distance(&a, &b) as f32 / a.len().max(b.len()) as f32;
                        if d <= NEAR_SPELLED {
                            hits.push(Hit {
                                rank: d - 0.02 * count as f32,
                                first: i,
                                count,
                                from,
                                to,
                                word,
                                ordinary,
                            });
                            continue;
                        }
                    }
                    if q.len() < 4 {
                        continue;
                    }
                    let far = |p: &[char]| distance(p, q) as f32 / p.len().max(q.len()) as f32;
                    let as_written = Some(far(&p)).filter(|d| *d <= if ordinary { NEAR } else { NEAR_UNKNOWN });
                    let d = as_written.or_else(|| short.as_deref().map(far).filter(|d| *d <= NEAR));
                    if let Some(d) = d {
                        hits.push(Hit {
                            rank: d - 0.02 * count as f32,
                            first: i,
                            count,
                            from,
                            to,
                            word,
                            ordinary,
                        })
                    }
                }
            }
        }
        // Certain ones first: they vouch for the ones that could also be ordinary words.
        let mut sure: HashSet<usize> = hits.iter().filter(|h| !h.ordinary).map(|h| h.word).collect();
        hits.sort_by(|a, b| a.ordinary.cmp(&b.ordinary).then(a.rank.total_cmp(&b.rank)));
        let (mut used, mut todo) = (HashSet::new(), vec![]);
        for h in hits {
            if (h.first..h.first + h.count).any(|i| used.contains(&i)) {
                continue;
            }
            if h.ordinary && !sure.iter().any(|w| *w != h.word) {
                continue;
            }
            used.extend(h.first..h.first + h.count);
            sure.insert(h.word);
            if s[h.from..h.to] != self.list[h.word].0 {
                todo.push(h)
            }
        }
        todo.sort_by_key(|h| h.from);
        let (mut out, mut at) = (String::new(), 0);
        for h in todo {
            let w = &self.list[h.word].0;
            changes.push((s[h.from..h.to].to_string(), w.clone()));
            out += &s[at..h.from];
            out += w;
            at = h.to;
        }
        out + &s[at..]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_doubled_consonant_makes_the_vowel_short() {
        assert_eq!(doubled("pradle").as_deref(), Some("praddle"));
        assert_eq!(doubled("voron").as_deref(), Some("vorron"));
        assert_eq!(doubled("prattle"), None);
        assert_eq!(doubled("klipp"), None);
        assert_eq!(doubled("a"), None);
    }

    #[test]
    fn the_american_list_wins_and_the_mixed_one_stands_in() {
        let dir = std::env::temp_dir().join(format!("word-lists-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (american, mixed, missing) = (dir.join("american-english"), dir.join("words"), dir.join("none"));
        std::fs::write(&american, "Color\n").unwrap();
        std::fs::write(&mixed, "color\ncolour\n").unwrap();
        let of = |paths: &[&Path]| {
            let mut words: Vec<String> = word_list(paths).into_iter().collect();
            words.sort();
            words
        };
        assert_eq!(of(&[&american, &mixed]), ["color"]);
        assert_eq!(of(&[&missing, &mixed]), ["color", "colour"]);
        assert!(of(&[&missing, &missing]).is_empty());
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// One test: espeak has global state and cargo runs tests on several threads.
    #[test]
    fn names_are_fixed_and_ordinary_text_is_left_alone() {
        let list = |w: &[&str]| w.iter().map(|w| w.to_string()).collect::<Vec<_>>();
        let none = Default::default();
        let mut w = Words::new();
        w.set(
            &list(&[
                "HelixScreen",
                "Klipper",
                "KlipperScreen",
                " ",
                "Moonraker",
                "Voron",
                "PID",
            ]),
            &none,
        );
        for (said, want) in [
            (
                "Helix screen talks to Clipper through Moonraker. So if the Voron's nozzle won't hold 245 degrees, check the PID tuning in the printer.cfg.",
                "HelixScreen talks to Klipper through Moonraker. So if the Voron's nozzle won't hold 245 degrees, check the PID tuning in the printer.cfg.",
            ),
            (
                "Helix screen talks to clipper through moonraker, so if the boron's nozzle won't hold, check the pid-tuning.",
                "HelixScreen talks to Klipper through Moonraker, so if the Voron's nozzle won't hold, check the PID-tuning.",
            ),
            ("Is moonreaker up?", "Is Moonraker up?"),
            ("It goes through Moonrager.", "It goes through Moonraker."),
            (
                "Moonraker restarts clipper screen.",
                "Moonraker restarts KlipperScreen.",
            ),
            // The name in one sentence does not vouch for the next.
            (
                "Moonraker is up. The clipper sailed.",
                "Moonraker is up. The clipper sailed.",
            ),
            (
                "The clipper sailed past the screen door, and boron is a chemical element.",
                "The clipper sailed past the screen door, and boron is a chemical element.",
            ),
            (
                "The helix on the screen — a “café” piece.",
                "The helix on the screen — a “café” piece.",
            ),
            ("", ""),
        ] {
            assert_eq!(w.fix(said).0, want)
        }
        w.set(&list(&["Home Assistant", "K-Touch", "RP2040"]), &none);
        assert_eq!(w.fix("I use home assistant.").0, "I use Home Assistant.");
        assert_eq!(w.fix("The rp is fine.").0, "The rp is fine.");
        w.set(&list(&["Kalico"]), &none);
        assert_eq!(w.fix("Helix screen runs kaliko.").0, "Helix screen runs Kalico.");
        w.set(&list(&["Prattle"]), &none);
        for (said, want) in [
            ("How's Pradle working right now?", "How's Prattle working right now?"),
            (
                "They prattle in the cradle by the saddle.",
                "They prattle in the cradle by the saddle.",
            ),
            ("Mr. Pratt and Ms. Brandel left.", "Mr. Pratt and Ms. Brandel left."),
        ] {
            assert_eq!(w.fix(said).0, want)
        }
        // What the user says it hears always changes, alone in its sentence and as two words.
        let heard = [("Klipper", "clipper, clippers"), ("KuiperBelt", "cooper belt")]
            .map(|(w, h)| (w.to_string(), h.to_string()))
            .into();
        w.set(&list(&["Klipper", "KuiperBelt"]), &heard);
        assert_eq!(
            w.fix("The clipper is up. We saw the Cooper Belt. The copper pipe held.")
                .0,
            "The Klipper is up. We saw the KuiperBelt. The copper pipe held."
        );
        w.set(&list(&["Klipper", "KuiperBelt"]), &none);
        assert_eq!(w.fix("The clipper is up.").0, "The clipper is up.");
        w.set(&[], &none);
        assert_eq!(w.fix("Helix screen runs kaliko.").0, "Helix screen runs kaliko.");
    }
}
