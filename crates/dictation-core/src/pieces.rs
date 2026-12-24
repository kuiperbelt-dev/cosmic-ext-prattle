//! A long dictation goes in piece by piece. A piece ends where a sentence does, which the model's text tells better
//! than a pause: people also stop to think in the middle of one.

use std::time::Duration;

use crate::spoken;

const RATE: usize = 16_000;
/// Shorter dictations stay whole: the more the model hears, the better it writes.
const LEAST: usize = 20 * RATE;
/// A pause this long is worth a look.
const PAUSE: usize = RATE / 2;
/// After this long the speaker has stopped, and not in the middle of a sentence.
const STOPPED: usize = 3 * RATE;
/// Without a pause it is looked at when this much has come in,
const LONG: usize = 35 * RATE;
/// and cut between any two words from here on.
const TOO_LONG: usize = 60 * RATE;
/// The least between two looks.
const AGAIN: usize = 5 * RATE;
/// On a slow computer it is more: one part looking, this many parts not.
const SELDOM: u32 = 4;
/// A cut falls into a silence of this length,
const GAP: usize = RATE / 5;
/// with this share of the loudest moment's power at most: 20 dB less.
const QUIET: f32 = 0.01;

/// A word and where it starts, in samples.
#[derive(Debug, Clone, PartialEq)]
pub struct Word {
    pub text: String,
    pub from: usize,
}

#[derive(Debug, PartialEq)]
pub struct Cut {
    /// Goes in now.
    pub text: String,
    /// What has been said since.
    pub rest: String,
    /// Where the next piece starts.
    pub at: usize,
}

/// Whether to look for the end of a sentence in the `len` samples since the last cut. It has been quiet for `quiet`
/// of them.
pub fn due(len: usize, quiet: usize) -> bool {
    len >= LEAST && (quiet >= PAUSE || len >= LONG)
}

/// How much more has to come in before the next look, when one took this long.
pub fn wait(took: Duration) -> usize {
    AGAIN.max(((took * SELDOM).as_secs_f32() * RATE as f32) as usize)
}

/// Where to cut `sound`, in which the model heard `words`: after the last sentence that is over. It has been
/// quiet for the last `quiet` samples. None: not yet.
pub fn cut(words: &[Word], sound: &[f32], quiet: usize) -> Option<Cut> {
    let loudest = sound.chunks(GAP).map(power).fold(0.0, f32::max);
    let after = |i: usize| {
        let until = words.get(i + 1).map_or(sound.len(), |next| next.from);
        let (at, power) = quietest(sound, words[i].from, until)?;
        Some((at, power / loudest.max(f32::MIN_POSITIVE)))
    };
    // The model ends its text with a period wherever the sound stops, so the last word says nothing.
    let sure = words.len().saturating_sub(usize::from(quiet < STOPPED));
    let sentence = (0..sure).rev().find_map(|i| {
        let next = words.get(i + 1).map(|w| w.text.as_str());
        let (at, power) = after(i).filter(|_| ends_sentence(&words[i].text, next))?;
        (power <= QUIET).then_some((i, at))
    });
    let (i, at) = sentence.or_else(|| {
        // Some people never stop. The last words may still change.
        let some = (words.len() / 2..words.len().saturating_sub(3)).filter(|_| sound.len() >= TOO_LONG);
        some.filter_map(|i| after(i).map(|(at, power)| (i, at, power)))
            .min_by(|a, b| a.2.total_cmp(&b.2))
            .map(|(i, at, _)| (i, at))
    })?;
    Some(Cut {
        text: join(&words[..=i]),
        rest: join(&words[i + 1..]),
        at,
    })
}

fn ends_sentence(word: &str, next: Option<&str>) -> bool {
    // A mark said aloud belongs to the words before it.
    word.trim_end_matches(['"', '”', '\'', ')']).ends_with(['.', '?', '!']) && !next.is_some_and(spoken::may_be_mark)
}

fn join(words: &[Word]) -> String {
    words.iter().map(|w| w.text.trim()).collect::<Vec<_>>().join(" ")
}

fn power(sound: &[f32]) -> f32 {
    sound.iter().map(|s| s * s).sum::<f32>() / sound.len().max(1) as f32
}

/// The middle of the quietest stretch of `GAP` between two places, and its power.
fn quietest(sound: &[f32], from: usize, until: usize) -> Option<(usize, f32)> {
    let last = until.min(sound.len()).checked_sub(GAP)?;
    (from..=last)
        .step_by(GAP / 10)
        .map(|at| (at + GAP / 2, power(&sound[at..at + GAP])))
        .min_by(|a, b| a.1.total_cmp(&b.1))
}

#[cfg(test)]
mod tests {
    use super::*;

    const S: usize = RATE;

    /// Words at these seconds, and sound that is loud from each word's start for 0.4 s and silent otherwise.
    fn said(words: &[(&str, f32)], secs: usize) -> (Vec<Word>, Vec<f32>) {
        let mut sound = vec![0.0; secs * S];
        let words = words.iter().map(|(text, at)| {
            let from = (at * S as f32) as usize;
            sound[from..from + S * 2 / 5].fill(0.3);
            Word {
                text: text.to_string(),
                from,
            }
        });
        let words = words.collect();
        (words, sound)
    }

    #[test]
    fn a_cut_falls_after_the_last_sentence_that_goes_on() {
        let (w, s) = said(
            &[
                ("One.", 0.0),
                ("Two", 1.0),
                ("three.", 2.0),
                ("But", 4.0),
                ("then.", 5.0),
            ],
            6,
        );
        let c = cut(&w, &s, S / 2).unwrap();
        assert_eq!((c.text.as_str(), c.rest.as_str()), ("One. Two three.", "But then."));
        assert!(
            (S * 5 / 2..=S * 4).contains(&c.at),
            "in the pause from 2.4 to 4 s: {}",
            c.at
        );
    }

    #[test]
    fn a_pause_in_a_sentence_does_not_end_it() {
        // The period is the model's: the sound stopped there.
        let (w, s) = said(&[("In", 0.0), ("his", 1.0), ("hands.", 2.0)], 4);
        assert_eq!(cut(&w, &s, S), None);
        let (w, s) = said(&[("In", 0.0), ("his", 1.0), ("hands.", 2.0)], 7);
        let c = cut(&w, &s, 4 * S).unwrap();
        assert_eq!((c.text.as_str(), c.rest.as_str()), ("In his hands.", ""));
    }

    #[test]
    fn no_cut_through_sound_or_before_a_mark_said_aloud() {
        // "Mr. Speaker" without a pause.
        let (w, s) = said(&[("Dear", 0.0), ("Mr.", 1.0), ("Speaker", 1.4), ("I", 3.0)], 4);
        assert_eq!(cut(&w, &s, 0), None);
        let (w, s) = said(&[("Done.", 0.0), ("Period.", 1.0), ("Next", 2.0)], 3);
        assert_eq!(cut(&w, &s, 0).unwrap().text, "Done. Period.");
        let (w, s) = said(&[("Done.", 0.0), ("New", 1.0), ("paragraph", 2.0)], 3);
        assert_eq!(cut(&w, &s, 0), None);
    }

    #[test]
    fn a_minute_without_an_end_is_cut_at_a_pause() {
        let mut words: Vec<_> = (0..60).map(|i| ("and", i as f32)).collect();
        let (w, s) = said(&words, 59 + 1);
        let c = cut(&w, &s, 0).unwrap();
        assert!(c.at >= 30 * S && c.at < 58 * S, "{}", c.at);
        words.truncate(50);
        let (w, s) = said(&words, 50);
        assert_eq!(cut(&w, &s, 0), None, "not yet");
    }

    #[test]
    fn a_look_comes_at_a_pause_after_twenty_seconds() {
        assert!(!due(19 * S, S));
        assert!(due(20 * S, S / 2));
        assert!(!due(30 * S, S / 4));
        assert!(due(35 * S, 0));
        assert_eq!(wait(Duration::from_millis(100)), 5 * S);
        assert_eq!(wait(Duration::from_secs(2)), 8 * S);
    }
}
