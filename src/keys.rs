//! The shortcut: an ordinary custom shortcut of COSMIC that runs `cosmic-ext-prattle start`, so COSMIC Settings and
//! this app show and change the same one. `keys install | remove | status` do it from a terminal.
//!
//! The undo record (a `Receipt`) is stored in the state folder. Later installs merge into it, so
//! `remove` goes back to what the user had before the first install.

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use crate::BINARY;
use cosmic_shortcuts::{Binding, Error, Lookup, Paths, Receipt, Request, Undone};

const RECEIPT_FILE: &str = "shortcuts-receipt";
const DESCRIPTION: &str = "Prattle";
/// The suggested key as COSMIC's files spell it.
pub const KEY: &str = "Super+d";
pub const KEY_LABEL: &str = "Super+D";
const VERB: &str = "start";

/// Directories every session's PATH has.
const SYSTEM_PATH: [&str; 3] = ["/usr/local/bin", "/usr/bin", "/bin"];

/// The command to bind: the bare name when `exe` is the one a system PATH finds, else its
/// absolute path.
pub fn command_base(exe: &Path, system_dirs: &[&str]) -> Result<String, String> {
    let canonical = exe
        .canonicalize()
        .map_err(|e| format!("cannot find the program: {e}"))?;
    let on_path = system_dirs
        .iter()
        .any(|d| Path::new(d).join(BINARY).canonicalize().is_ok_and(|p| p == canonical));
    if on_path {
        return Ok(BINARY.to_owned());
    }
    let text = canonical.to_string_lossy().into_owned();
    if text.chars().any(|c| c.is_whitespace() || "\"'\\".contains(c)) {
        return Err(format!(
            "the program's path has spaces or quotes in it, which a shortcut command cannot hold; install it in {} instead",
            SYSTEM_PATH[0]
        ));
    }
    Ok(text)
}

/// Where everything is, so tests can point it at a scratch folder.
pub struct Setup {
    pub paths: Paths,
    pub receipt: PathBuf,
    /// The command base from [`command_base`].
    pub program: String,
}

impl Setup {
    pub fn from_env() -> Result<Setup, String> {
        let paths = Paths::from_env().ok_or("no HOME or XDG_CONFIG_HOME")?;
        let dir = state_dir().ok_or("no HOME or XDG_STATE_HOME")?;
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        Ok(Setup {
            paths,
            receipt: dir.join(RECEIPT_FILE),
            program: command_base(&exe, &SYSTEM_PATH)?,
        })
    }

    fn command(&self) -> String {
        format!("{} {VERB}", self.program)
    }
}

fn state_dir() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/state")))?;
    Some(base.join(BINARY))
}

fn read_receipt(path: &Path) -> Result<Option<Receipt>, String> {
    match fs::read_to_string(path) {
        Ok(text) => Receipt::from_text(&text)
            .map(Some)
            .map_err(|e| format!("{} is damaged ({e}); it was left alone", path.display())),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("cannot read {}: {e}", path.display())),
    }
}

/// Writes the receipt through a temp file, so a crash never leaves half of one.
fn write_receipt(path: &Path, receipt: &Receipt) -> io::Result<()> {
    let dir = path.parent().ok_or_else(|| io::Error::other("no folder"))?;
    fs::create_dir_all(dir)?;
    let tmp = dir.join(format!(".receipt-{}.tmp", std::process::id()));
    let result = (|| {
        let mut f = fs::File::create(&tmp)?;
        f.write_all(receipt.to_text().as_bytes())?;
        f.sync_all()?;
        fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

/// A command of ours: `<anything named after this program> start`.
fn is_ours(command: &str, recorded: &[String]) -> bool {
    recorded.iter().any(|c| c == command)
        || command.split_once(' ').is_some_and(|(program, verb)| {
            verb == VERB && program.rsplit('/').next() == Some(BINARY) && !program.contains(' ')
        })
}

/// The lines `install` prints, and whether anything was refused.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Report {
    pub lines: Vec<String>,
    pub refused: bool,
    /// What the key runs now, when that is why it was refused.
    pub runs: Option<String>,
}

/// Binds Super+D to `start`.
pub fn install(setup: &Setup, replace: bool) -> Result<Report, String> {
    bind(setup, KEY, replace)
}

/// Binds `key` to `start`. The undo record is stored before the shortcut file changes, so a
/// record never lacks a change; when the write fails the record is put back.
fn bind(setup: &Setup, key: &str, replace: bool) -> Result<Report, String> {
    let label = shown(key);
    let stored = read_receipt(&setup.receipt)?;
    let before = stored.clone().unwrap_or_default();
    let binding = Binding::parse(key).map_err(|e| e.to_string())?;
    let owned = before.key_commands(&binding.to_string());
    let command = setup.command();
    let request = Request {
        binding: binding.clone(),
        command: &command,
        description: Some(DESCRIPTION),
        owned: &owned,
    };
    let planned = match cosmic_shortcuts::plan_bind_set(&setup.paths, std::slice::from_ref(&request), replace) {
        Ok(r) => r,
        Err(Error::Taken(conflicts)) => {
            return Ok(Report {
                lines: conflicts
                    .iter()
                    .map(|c| {
                        format!(
                            "{label} is already bound to {} ({}); not replaced, use --replace to take it",
                            c.action,
                            match c.source {
                                cosmic_shortcuts::Source::Custom => "your shortcuts",
                                cosmic_shortcuts::Source::Default => "COSMIC's defaults",
                            }
                        )
                    })
                    .collect(),
                refused: true,
                runs: conflicts.first().map(|c| what_runs(&c.action)),
            });
        }
        Err(e) => return Err(e.to_string()),
    };
    let mut merged = before.clone();
    merged.merge(planned);
    if merged != before {
        write_receipt(&setup.receipt, &merged)
            .map_err(|e| format!("cannot store the undo record, nothing was changed: {e}"))?;
    }
    let done = match cosmic_shortcuts::bind_set(&setup.paths, &[request], replace) {
        Ok(d) => d,
        Err(e) => {
            let why = e.to_string();
            let back = match &stored {
                Some(r) => write_receipt(&setup.receipt, r),
                None => match fs::remove_file(&setup.receipt) {
                    Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
                    _ => Ok(()),
                },
            };
            return Err(match back {
                Ok(()) => why,
                Err(b) => format!("{why}; the undo record could not be put back ({b}), `keys remove` handles it"),
            });
        }
    };
    let mut actual = before;
    actual.merge(done.clone());
    if actual != merged {
        write_receipt(&setup.receipt, &actual)
            .map_err(|e| format!("the shortcut changed but the undo record could not be updated: {e}"))?;
    }
    let shown = setup.command();
    Ok(Report {
        lines: vec![if done.is_empty() {
            format!("{label} already runs `{shown}`")
        } else {
            format!("{label} now runs `{shown}`")
        }],
        refused: false,
        runs: None,
    })
}

/// A shortcut's action in short: the command, or COSMIC's name for it in words.
fn what_runs(action: &str) -> String {
    if let Some(command) = cosmic_shortcuts::spawn_command(action) {
        return command;
    }
    let inner = action.strip_prefix("System(").and_then(|a| a.strip_suffix(')'));
    let mut words = String::new();
    for c in inner.unwrap_or(action).chars() {
        match c {
            c if words.is_empty() => words.push(c),
            c if c.is_ascii_uppercase() => {
                if !words.ends_with(' ') {
                    words.push(' ');
                }
                words.push(c.to_ascii_lowercase());
            }
            '(' => words.push(' '),
            ')' => {}
            c => words.push(c),
        }
    }
    words
}

/// Makes `key` the shortcut in place of the first one there is. What that key ran before comes back.
pub fn change(setup: &Setup, key: &str, replace: bool) -> Result<Report, String> {
    let wanted = Binding::parse(key).map_err(|e| e.to_string())?;
    let before = running(setup)?.into_iter().next();
    let report = bind(setup, key, replace)?;
    let Some((old, command)) = before.filter(|(old, _)| !report.refused && *old != wanted) else {
        return Ok(report);
    };
    let mut record = read_receipt(&setup.receipt)?.unwrap_or_default();
    let name = old.to_string();
    let (mine, rest): (Vec<_>, Vec<_>) = record.keys.into_iter().partition(|k| k.binding == name);
    record.keys = rest;
    if mine.is_empty() {
        // Made in COSMIC Settings: there is nothing to put back.
        cosmic_shortcuts::unbind(&setup.paths, &old, &command).map_err(|e| e.to_string())?;
    } else {
        let mine = Receipt {
            keys: mine,
            ..Receipt::default()
        };
        cosmic_shortcuts::undo(&setup.paths, &mine).map_err(|e| e.to_string())?;
        write_receipt(&setup.receipt, &record).map_err(|e| format!("cannot update the undo record: {e}"))?;
    }
    Ok(report)
}

/// The keys that start dictation, each with its command. One typed in COSMIC Settings may spell the program's path
/// another way.
fn running(setup: &Setup) -> Result<Vec<(Binding, String)>, String> {
    let ours = |action: &str| cosmic_shortcuts::spawn_command(action).filter(|c| is_ours(c, &[setup.command()]));
    let keys = cosmic_shortcuts::keys_where(&setup.paths, |a| ours(a).is_some()).map_err(|e| e.to_string())?;
    Ok(keys.into_iter().filter_map(|(b, _, a)| Some((b, ours(&a)?))).collect())
}

/// Whether COSMIC refuses the key with this keysym as a shortcut without Super, Ctrl, Alt or Shift: the keys that
/// type, and those that change how the keyboard types. The same list as in COSMIC Settings, which would not show such a
/// shortcut.
pub fn needs_modifier(keysym: u32) -> bool {
    matches!(keysym,
        0x20..=0x7e | 0xa0..=0xff              // Latin letters, digits and marks
        | 0x04a1..=0x04df | 0x05ac..=0x05f2 | 0x06a1..=0x06ff | 0x07a1..=0x07f9
        | 0x0cdf..=0x0cfa | 0x0da1..=0x0df9 | 0x0ea1..=0x0efa
        | 0xff09 | 0xfe20 | 0xff89             // Tab
        | 0xff0d | 0xff8d                      // Enter
        | 0xff7e | 0xff14 | 0xff15 | 0xff20    // Mode_switch, Scroll Lock, SysRq, Compose
        | 0xff7f | 0xffe5                      // Num Lock, Caps Lock
        | 0xfe01 | 0xfe08 | 0xfe0a | 0xfe0c | 0xfe0e
        | 0xfed0..=0xfed2 | 0xfed4 | 0xfed5 | 0xfe7a)
}

pub fn remove(setup: &Setup) -> Result<Vec<String>, String> {
    let Some(record) = read_receipt(&setup.receipt)? else {
        return Ok(vec!["Nothing to remove: Prattle has not changed any shortcuts.".into()]);
    };
    cosmic_shortcuts::undo_preview(&setup.paths, &record).map_err(|e| e.to_string())?;
    let report = cosmic_shortcuts::undo(&setup.paths, &record).map_err(|e| e.to_string())?;
    let mut lines = Vec::new();
    for (key, done) in &report.keys {
        lines.push(match done {
            Undone::Restored => format!("{key}: put back"),
            Undone::AlreadyRestored => format!("{key}: already as it was"),
            Undone::ChangedByOther { .. } => format!("{key}: changed by you since, left alone"),
        });
    }
    let mut rest = record;
    rest.keep_left_alone(&report);
    if rest.is_empty() {
        fs::remove_file(&setup.receipt).map_err(|e| format!("cannot delete the undo record: {e}"))?;
    } else {
        write_receipt(&setup.receipt, &rest).map_err(|e| format!("cannot update the undo record: {e}"))?;
        lines.push("Entries you changed since were left as they are.".into());
    }
    Ok(lines)
}

pub fn status(setup: &Setup) -> Result<Vec<String>, String> {
    let record = read_receipt(&setup.receipt)?;
    let binding = Binding::parse(KEY).map_err(|e| e.to_string())?;
    let recorded = record
        .as_ref()
        .map(|r| r.key_commands(&binding.to_string()))
        .unwrap_or_default();
    let state = match cosmic_shortcuts::lookup(&setup.paths, &binding).map_err(|e| e.to_string())? {
        Lookup::Free => "free".to_owned(),
        Lookup::Bound { action, .. }
            if cosmic_shortcuts::spawn_command(&action).is_some_and(|c| is_ours(&c, &recorded)) =>
        {
            "runs Prattle".to_owned()
        }
        Lookup::Bound { action, .. } => format!("bound to {action}"),
        Lookup::Disabled { .. } => "switched off".to_owned(),
    };
    Ok(vec![
        format!("{KEY_LABEL}: {state}"),
        match &record {
            Some(r) => format!("Undo record: {} keys stored", r.keys.len()),
            None => "Undo record: none".to_owned(),
        },
    ])
}

/// The shortcut as the window shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Shortcut {
    /// These keys start dictation. `lone`: one is without Super, Ctrl, Alt or Shift, so COSMIC does not say when it
    /// goes up.
    Set { keys: String, lone: bool },
    /// None does, and Super+D is free.
    Free,
    /// None does, and Super+D runs something else.
    Taken,
}

pub fn shortcut(setup: &Setup) -> Result<Shortcut, String> {
    let all = running(setup)?;
    if !all.is_empty() {
        let names: Vec<String> = all.iter().map(|(b, _)| shown(&b.to_string())).collect();
        return Ok(Shortcut::Set {
            keys: names.join(" / "),
            lone: names.iter().any(|n| !n.contains('+')),
        });
    }
    let binding = Binding::parse(KEY).map_err(|e| e.to_string())?;
    Ok(
        match cosmic_shortcuts::lookup(&setup.paths, &binding).map_err(|e| e.to_string())? {
            Lookup::Bound { .. } => Shortcut::Taken,
            Lookup::Free | Lookup::Disabled { .. } => Shortcut::Free,
        },
    )
}

/// COSMIC's names for F13 to F18, as the usual keyboard layouts have them.
const FUNCTION_KEYS: [(&str, &str); 6] = [
    ("F13", "XF86Tools"),
    ("F14", "XF86Launch5"),
    ("F15", "XF86Launch6"),
    ("F16", "XF86Launch7"),
    ("F17", "XF86Launch8"),
    ("F18", "XF86Launch9"),
];

/// COSMIC's name for the key labeled `label`, if it is one of F13 to F18.
pub fn function_key(label: &str) -> Option<&'static str> {
    FUNCTION_KEYS.iter().find(|(l, _)| *l == label).map(|(_, name)| *name)
}

/// `Super+d` as people write it: a single letter is a capital.
pub fn shown(keys: &str) -> String {
    let (mods, key) = match keys.rsplit_once('+') {
        Some((mods, key)) => (format!("{mods}+"), key),
        None => (String::new(), keys),
    };
    let key = match FUNCTION_KEYS.iter().find(|(_, name)| *name == key) {
        Some((label, _)) => label.to_string(),
        None if key.chars().count() == 1 => key.to_uppercase(),
        None => key.to_string(),
    };
    mods + &key
}

/// The `keys` subcommand. Returns the exit code.
pub fn run(args: &[&str]) -> i32 {
    let setup = match Setup::from_env() {
        Ok(s) => s,
        Err(e) => {
            eprintln!("{BINARY}: {e}");
            return 1;
        }
    };
    let flag = |name: &str| args.iter().skip(1).any(|a| *a == name);
    let known = |allowed: &[&str]| args.iter().skip(1).all(|a| allowed.contains(a));
    let result = match args.first().copied() {
        Some("install") if known(&["--replace"]) => install(&setup, flag("--replace")).map(|r| {
            let code = i32::from(r.refused);
            (r.lines, code)
        }),
        Some("remove") if known(&[]) => remove(&setup).map(|l| (l, 0)),
        Some("status") if known(&[]) => status(&setup).map(|l| (l, 0)),
        _ => {
            eprintln!("usage: {BINARY} keys install [--replace] | remove | status");
            return 2;
        }
    };
    match result {
        Ok((lines, code)) => {
            for l in lines {
                println!("{l}");
            }
            code
        }
        Err(e) => {
            eprintln!("{BINARY}: {e}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Env {
        dir: tempfile::TempDir,
        setup: Setup,
    }

    fn env() -> Env {
        let dir = tempfile::tempdir().unwrap();
        let setup = Setup {
            paths: Paths {
                user: dir.path().join("config/v1"),
                system: vec![dir.path().join("data/v1")],
            },
            receipt: dir.path().join("state/receipt"),
            program: BINARY.into(),
        };
        Env { dir, setup }
    }

    #[test]
    fn the_window_learns_which_key_it_is() {
        let e = env();
        assert_eq!(shortcut(&e.setup), Ok(Shortcut::Free));
        e.put(
            &e.custom_path(),
            r#"{ (modifiers: [Super], key: "d"): Spawn("other") }"#,
        );
        assert_eq!(shortcut(&e.setup), Ok(Shortcut::Taken));
        install(&e.setup, true).unwrap();
        assert_eq!(
            shortcut(&e.setup),
            Ok(Shortcut::Set {
                keys: "Super+D".into(),
                lone: false
            })
        );
        e.put(
            &e.custom_path(),
            r#"{ (modifiers: [Ctrl, Alt], key: "F5"): Spawn("/usr/bin/cosmic-ext-prattle start") }"#,
        );
        assert_eq!(
            shortcut(&e.setup),
            Ok(Shortcut::Set {
                keys: "Ctrl+Alt+F5".into(),
                lone: false
            })
        );
    }

    impl Env {
        fn put(&self, path: &Path, text: &str) {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        fn custom_path(&self) -> PathBuf {
            self.setup.paths.user.join("custom")
        }
        fn custom(&self) -> String {
            fs::read_to_string(self.custom_path()).unwrap_or_default()
        }
    }

    const OURS: &str = "{\n    (modifiers: [Super], key: \"d\", description: Some(\"Prattle\")): Spawn(\"cosmic-ext-prattle start\"),\n}\n";
    const THEIRS: &str = "{\n    (modifiers: [Super], key: \"d\"): Spawn(\"their-picker\"),\n}\n";

    #[test]
    fn install_binds_super_d_to_toggle() {
        let e = env();
        let report = install(&e.setup, false).unwrap();
        assert_eq!(e.custom(), OURS);
        assert!(!report.refused);
        assert_eq!(report.lines, vec!["Super+D now runs `cosmic-ext-prattle start`"]);
        assert!(e.setup.receipt.exists(), "the undo record is stored");
    }

    #[test]
    fn changing_the_key_gives_the_old_one_back() {
        let e = env();
        e.put(&e.custom_path(), THEIRS);
        install(&e.setup, true).unwrap();
        change(&e.setup, "Ctrl+Alt+space", false).unwrap();
        let text = e.custom();
        assert!(
            text.contains("(modifiers: [Super], key: \"d\"): Spawn(\"their-picker\")"),
            "{text}"
        );
        assert!(text.contains("(modifiers: [Ctrl, Alt], key: \"space\", description: Some(\"Prattle\")): Spawn(\"cosmic-ext-prattle start\")"), "{text}");
        remove(&e.setup).unwrap();
        assert_eq!(e.custom(), THEIRS, "the second key is undone too");
    }

    #[test]
    fn a_shortcut_made_in_cosmic_settings_is_moved_not_doubled() {
        let e = env();
        e.put(
            &e.custom_path(),
            "{\n    (modifiers: [Super], key: \"y\"): Spawn(\"cosmic-ext-prattle start\"),\n}\n",
        );
        change(&e.setup, "F13", false).unwrap();
        assert_eq!(e.custom().matches("Spawn(").count(), 1, "{}", e.custom());
        assert_eq!(
            shortcut(&e.setup),
            Ok(Shortcut::Set {
                keys: "F13".into(),
                lone: true
            })
        );
    }

    #[test]
    fn a_taken_key_changes_nothing_and_says_what_it_runs() {
        let e = env();
        install(&e.setup, false).unwrap();
        e.put(
            &e.setup.paths.system[0].join("defaults"),
            "{\n    (modifiers: [Super], key: \"a\"): System(AppLibrary),\n}\n",
        );
        let before = e.custom();
        let report = change(&e.setup, "Super+a", false).unwrap();
        assert!(report.refused);
        assert_eq!(report.runs.as_deref(), Some("App library"));
        assert_eq!(e.custom(), before);
        assert!(!change(&e.setup, "Super+a", true).unwrap().refused);
        assert_eq!(
            shortcut(&e.setup),
            Ok(Shortcut::Set {
                keys: "Super+A".into(),
                lone: false
            })
        );
    }

    #[test]
    fn what_a_key_does_is_said_in_words() {
        assert_eq!(what_runs("Spawn(\"some-picker --all\")"), "some-picker --all");
        assert_eq!(what_runs("SwitchOutput(Down)"), "Switch output down");
        assert_eq!(what_runs("System(WebBrowser)"), "Web browser");
        assert_eq!(what_runs("Close"), "Close");
    }

    #[test]
    fn keys_are_shown_as_people_write_them() {
        for (stored, wanted) in [
            ("Super+d", "Super+D"),
            ("a", "A"),
            ("Ctrl+Alt+space", "Ctrl+Alt+space"),
            ("XF86Tools", "F13"),
            ("Super+XF86Launch9", "Super+F18"),
        ] {
            assert_eq!(shown(stored), wanted);
        }
    }

    #[test]
    fn choosing_the_same_key_again_keeps_it() {
        let e = env();
        install(&e.setup, false).unwrap();
        change(&e.setup, "Super+d", false).unwrap();
        assert_eq!(e.custom(), OURS);
    }

    #[test]
    fn only_keys_that_do_not_type_work_alone() {
        for (name, keysym, needs) in [
            ("F13", 0xffca, false),
            ("Pause", 0xff13, false),
            ("Menu", 0xff67, false),
            ("ISO_Level3_Shift (AltGr)", 0xfe03, false),
            ("Multi_key (Compose)", 0xff20, true),
            ("a", 0x61, true),
            ("semicolon", 0x3b, true),
            ("Caps_Lock", 0xffe5, true),
        ] {
            assert_eq!(needs_modifier(keysym), needs, "{name}");
        }
    }

    #[test]
    fn installing_twice_changes_nothing_the_second_time() {
        let e = env();
        install(&e.setup, false).unwrap();
        let record = fs::read_to_string(&e.setup.receipt).unwrap();
        let report = install(&e.setup, false).unwrap();
        assert_eq!(e.custom(), OURS);
        assert_eq!(report.lines, vec!["Super+D already runs `cosmic-ext-prattle start`"]);
        assert_eq!(fs::read_to_string(&e.setup.receipt).unwrap(), record);
    }

    #[test]
    fn remove_takes_the_key_away_and_the_record_with_it() {
        let e = env();
        install(&e.setup, false).unwrap();
        let lines = remove(&e.setup).unwrap();
        assert!(!e.custom().contains("Spawn"), "{}", e.custom());
        assert!(!e.setup.receipt.exists());
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert!(lines[0].ends_with("put back"), "{lines:?}");
    }

    #[test]
    fn remove_with_no_record_says_so_and_touches_nothing() {
        let e = env();
        e.put(&e.custom_path(), THEIRS);
        let lines = remove(&e.setup).unwrap();
        assert_eq!(lines, vec!["Nothing to remove: Prattle has not changed any shortcuts."]);
        assert_eq!(e.custom(), THEIRS);
    }

    #[test]
    fn a_key_the_user_already_uses_is_refused_and_left_alone() {
        let e = env();
        e.put(&e.custom_path(), THEIRS);
        let report = install(&e.setup, false).unwrap();
        assert!(report.refused);
        assert_eq!(
            report.lines,
            vec![
                "Super+D is already bound to Spawn(\"their-picker\") (your shortcuts); not replaced, use --replace to take it"
            ]
        );
        assert_eq!(e.custom(), THEIRS);
        assert!(!e.setup.receipt.exists(), "nothing changed, so no record");
    }

    #[test]
    fn replace_takes_the_key_and_remove_gives_it_back() {
        let e = env();
        e.put(&e.custom_path(), THEIRS);
        let report = install(&e.setup, true).unwrap();
        assert!(!report.refused, "{:?}", report.lines);
        assert!(e.custom().contains("cosmic-ext-prattle start"));
        remove(&e.setup).unwrap();
        assert_eq!(e.custom(), THEIRS);
    }

    #[test]
    fn a_key_in_cosmics_defaults_is_refused_without_replace() {
        let e = env();
        e.put(
            &e.setup.paths.system[0].join("defaults"),
            "{\n    (modifiers: [Super], key: \"d\"): Disable,\n    (modifiers: [Super], key: \"a\"): Spawn(\"x\"),\n}\n",
        );
        // A default of Disable is not a use of the key.
        let report = install(&e.setup, false).unwrap();
        assert!(!report.refused, "{:?}", report.lines);
        let f = env();
        f.put(
            &f.setup.paths.system[0].join("defaults"),
            "{\n    (modifiers: [Super], key: \"d\"): System(Launcher),\n}\n",
        );
        let report = install(&f.setup, false).unwrap();
        assert!(report.refused);
        assert!(report.lines[0].contains("COSMIC's defaults"), "{:?}", report.lines);
        assert!(f.custom().is_empty());
    }

    #[test]
    fn remove_leaves_a_key_the_user_changed_since() {
        let e = env();
        install(&e.setup, false).unwrap();
        e.put(&e.custom_path(), THEIRS);
        let lines = remove(&e.setup).unwrap();
        assert_eq!(e.custom(), THEIRS, "their later binding stays");
        assert!(lines.iter().any(|l| l.contains("changed by you since")), "{lines:?}");
    }

    #[test]
    fn status_tells_free_ours_and_taken_apart() {
        let e = env();
        assert_eq!(status(&e.setup).unwrap()[0], "Super+D: free");
        install(&e.setup, false).unwrap();
        let s = status(&e.setup).unwrap();
        assert_eq!(s[0], "Super+D: runs Prattle");
        assert_eq!(s[1], "Undo record: 1 keys stored");
        let t = env();
        t.put(&t.custom_path(), THEIRS);
        assert_eq!(
            status(&t.setup).unwrap()[0],
            "Super+D: bound to Spawn(\"their-picker\")"
        );
    }

    #[test]
    fn another_verb_of_this_program_is_not_ours() {
        let e = env();
        e.put(
            &e.custom_path(),
            "{\n    (modifiers: [Super], key: \"d\"): Spawn(\"cosmic-ext-prattle hide\"),\n}\n",
        );
        assert_eq!(
            status(&e.setup).unwrap()[0],
            "Super+D: bound to Spawn(\"cosmic-ext-prattle hide\")"
        );
    }

    #[test]
    fn a_damaged_record_is_reported_and_left_alone() {
        let e = env();
        e.put(&e.setup.receipt, "not a record");
        let err = install(&e.setup, false).unwrap_err();
        assert!(err.contains("is damaged"), "{err}");
        assert_eq!(fs::read_to_string(&e.setup.receipt).unwrap(), "not a record");
        assert!(e.custom().is_empty());
    }

    #[test]
    fn the_command_is_the_bare_name_only_when_a_system_path_finds_this_program() {
        let e = env();
        let bin = e.dir.path().join("bin");
        fs::create_dir_all(&bin).unwrap();
        let exe = bin.join(BINARY);
        fs::write(&exe, "").unwrap();
        let other = bin.to_string_lossy().into_owned();
        assert_eq!(command_base(&exe, &[other.as_str()]).unwrap(), BINARY);
        let elsewhere = command_base(&exe, &["/nonexistent"]).unwrap();
        assert_eq!(elsewhere, exe.canonicalize().unwrap().to_string_lossy());
    }

    #[test]
    fn a_path_a_shortcut_cannot_hold_is_refused() {
        let e = env();
        let dir = e.dir.path().join("with space");
        fs::create_dir_all(&dir).unwrap();
        let exe = dir.join(BINARY);
        fs::write(&exe, "").unwrap();
        let err = command_base(&exe, &[]).unwrap_err();
        assert!(err.contains("spaces or quotes"), "{err}");
    }

    #[test]
    fn a_path_install_binds_the_absolute_path_and_status_still_recognizes_it() {
        let mut e = env();
        e.setup.program = "/opt/tools/cosmic-ext-prattle".into();
        install(&e.setup, false).unwrap();
        assert!(e.custom().contains("Spawn(\"/opt/tools/cosmic-ext-prattle start\")"));
        assert_eq!(status(&e.setup).unwrap()[0], "Super+D: runs Prattle");
    }
}
