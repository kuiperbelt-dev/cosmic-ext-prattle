//! Punctuation said aloud, as people do for phone keyboards: "period", "comma", "question mark", "exclamation point",
//! "new line", "new paragraph". The models punctuate by themselves, so the word comes as ", period." or ". Period. Next".
//! A word used as an ordinary noun ("a short period of time", "the comma") stays.

const SAID: [(&[&str], &str); 8] = [
    (&["period"], "."),
    (&["full", "stop"], "."),
    (&["comma"], ","),
    (&["question", "mark"], "?"),
    (&["exclamation", "point"], "!"),
    (&["exclamation", "mark"], "!"),
    (&["new", "line"], "\n"),
    (&["new", "paragraph"], "\n\n"),
];
/// Before the words, these mean the thing itself is talked about.
const NOUN: [&str; 22] = [
    "a", "an", "the", "this", "that", "each", "every", "any", "no", "one", "another", "first", "last", "second", "my",
    "your", "his", "her", "its", "our", "their", "of",
];
/// "a trial period", "the waiting period": words that go with the noun. Adjective endings are handled in `kind_of_period`.
const PERIODS: [&str; 34] = [
    "time",
    "trial",
    "grace",
    "notice",
    "rest",
    "test",
    "break",
    "transition",
    "probation",
    "holding",
    "blackout",
    "class",
    "lunch",
    "free",
    "short",
    "long",
    "brief",
    "same",
    "whole",
    "entire",
    "dark",
    "early",
    "late",
    "later",
    "new",
    "old",
    "good",
    "bad",
    "hard",
    "tough",
    "peak",
    "study",
    "third",
    "fourth",
];
const STOPS: &str = ".,?!";

/// Whether the words up to `i` describe a stretch of time, so that a following "period" is the noun.
/// When in doubt it is: a mark left as a word is easier to put right than a word that vanished.
fn kind_of_period(w: &[&str], i: usize) -> bool {
    let b = bare(w[i - 1]);
    let two_back = if i > 1 { bare(w[i - 2]) } else { Default::default() };
    PERIODS.contains(&b.as_str())
        || ["a", "an"].contains(&two_back.as_str())
        || [
            "ing", "ary", "ory", "ian", "al", "ic", "ous", "ful", "ent", "ant", "ive", "est", "less", "able", "ible",
        ]
        .iter()
        .any(|e| b.len() > e.len() + 2 && b.ends_with(e))
}

fn bare(w: &str) -> String {
    w.trim_matches(|c: char| STOPS.contains(c)).to_lowercase()
}
fn stopped(w: &str) -> bool {
    w.ends_with(|c| STOPS.contains(c))
}

/// The command starting at word `i`, as its symbol and length in words.
fn command(w: &[&str], i: usize, after_command: bool) -> Option<(&'static str, usize)> {
    let (said, sym) = SAID.iter().find(|(s, _)| {
        i + s.len() <= w.len()
            && s.iter()
                .enumerate()
                .all(|(k, x)| bare(w[i + k]) == *x && (k + 1 == s.len() || !stopped(w[i + k])))
    })?;
    let end = i + said.len();
    let before = (i > 0).then(|| w[i - 1]);
    let next = w.get(end).copied();
    if !after_command && before.is_some_and(|b| NOUN.contains(&bare(b).as_str())) {
        return None;
    }
    let apart = after_command || before.is_some_and(stopped);
    let closed = stopped(w[end - 1]) || next.is_none();
    let yes = match *sym {
        "." => {
            (apart || stopped(w[end - 1]) && before.is_some() && !kind_of_period(w, i))
                && (closed || next.is_some_and(|n| n.starts_with(char::is_uppercase)))
        }
        // "a period, comma or dash" is a list of names.
        "," => (apart || closed) && next.is_some() && !next.is_some_and(|n| ["or", "and"].contains(&bare(n).as_str())),
        "?" | "!" => {
            before.is_some() && !next.is_some_and(|n| ["is", "was", "are", "or", "and"].contains(&bare(n).as_str()))
        }
        _ => apart || closed,
    };
    yes.then_some((*sym, said.len()))
}

/// Whether a mark said aloud can start with this word.
pub fn may_be_mark(word: &str) -> bool {
    let word = word.trim_matches(|c: char| !c.is_alphanumeric()).to_lowercase();
    SAID.iter().any(|(said, _)| said[0] == word)
}

pub fn punctuate(text: &str) -> String {
    let w: Vec<&str> = text.split_whitespace().collect();
    let (mut out, mut i, mut after, mut capital) = (String::new(), 0, false, false);
    while i < w.len() {
        if let Some((sym, n)) = command(&w, i, after) {
            // The said mark replaces the one the model put there by itself. A line break keeps it.
            if sym.starts_with('\n') {
                while out.ends_with(' ') {
                    out.pop();
                }
            } else {
                while out.ends_with(|c| STOPS.contains(c) || c == ' ') {
                    out.pop();
                }
            }
            out += sym;
            capital = sym != ",";
            (after, i) = (true, i + n);
            continue;
        }
        if !out.is_empty() && !out.ends_with('\n') {
            out.push(' ')
        }
        let mut c = w[i].chars();
        match c.next() {
            Some(f) if capital => {
                out.extend(f.to_uppercase());
                out += c.as_str()
            }
            _ => out += w[i],
        }
        (after, capital, i) = (false, false, i + 1);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::punctuate;
    #[test]
    fn said_marks_become_marks() {
        for (heard, want) in [
            (
                "rebase onto main and push to GitHub, period. Actually wait. No, make that the 24th, period. I sliced it.",
                "rebase onto main and push to GitHub. Actually wait. No, make that the 24th. I sliced it.",
            ),
            (
                "Hi Sarah, comma thanks for the file. Period. I will look at it tomorrow. Period.",
                "Hi Sarah, thanks for the file. I will look at it tomorrow.",
            ),
            ("Hi Sarah Comma, thanks", "Hi Sarah, thanks"),
            (
                "Hi Sarah, thanks for the Voron parts period. Are you around?",
                "Hi Sarah, thanks for the Voron parts. Are you around?",
            ),
            ("I will look at the file period.", "I will look at the file."),
            (
                "Are you coming tonight? Question mark. I hope so. Exclamation point.",
                "Are you coming tonight? I hope so!",
            ),
            (
                "That is great exclamation mark, see you soon, period.",
                "That is great! See you soon.",
            ),
            (
                "Dear John, comma. New line. Thank you. Period. New paragraph. the printer works.",
                "Dear John,\nThank you.\n\nThe printer works.",
            ),
        ] {
            assert_eq!(punctuate(heard), want)
        }
    }
    #[test]
    fn the_same_words_as_nouns_stay() {
        for t in [
            "We waited for a short period of time. It was a difficult period.",
            "It was a turbulent period. The trial period. We are in the waiting period. That was the Victorian period.",
            "In winter, period dramas do well.",
            "Put a comma after the name. The question mark is missing.",
            "Use a period, comma or dash.",
            "Start a new line for each item. She wrote a new paragraph.",
            "New line cooks start on Monday.",
        ] {
            assert_eq!(punctuate(t), t)
        }
    }
}
