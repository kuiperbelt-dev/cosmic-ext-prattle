//! The first start under the new ID, as the program does it, in a made-up home.

use std::fs;
use std::path::Path;
use std::process::Command;

const OLD: &str = "io.github.prestonbrown.cosmic_ext_prattle";
const NEW: &str = "dev.kuiperbelt.Prattle";

fn put(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

fn read(path: &Path) -> String {
    fs::read_to_string(path).unwrap_or_default()
}

fn prattle(home: &Path, argument: &str) -> bool {
    Command::new(env!("CARGO_BIN_EXE_cosmic-ext-prattle"))
        .arg(argument)
        .env_clear()
        .env("HOME", home)
        .env("XDG_RUNTIME_DIR", home)
        .status()
        .unwrap()
        .success()
}

/// Settings with dictation on, and a login item that the user has turned off.
fn earlier(home: &Path) {
    let config = home.join(".config");
    put(&config.join(format!("cosmic/{OLD}/v1/enabled")), "true");
    put(&config.join(format!("cosmic/{OLD}/v1/words")), "[\"Voron\"]");
    put(
        &config.join(format!("autostart/{OLD}.desktop")),
        "[Desktop Entry]\nHidden=true\n",
    );
}

#[test]
fn any_first_start_takes_the_settings_and_the_login_item_along() {
    let home = tempfile::tempdir().unwrap();
    earlier(home.path());
    assert!(prattle(home.path(), "--version"));
    let config = home.path().join(".config");
    for id in [OLD, NEW] {
        assert_eq!(read(&config.join(format!("cosmic/{id}/v1/words"))), "[\"Voron\"]");
        let item = read(&config.join(format!("autostart/{id}.desktop")));
        assert!(item.contains("Hidden=true"), "{id}");
    }
}

#[test]
fn a_login_start_that_the_user_had_turned_off_ends() {
    let home = tempfile::tempdir().unwrap();
    earlier(home.path());
    // Models of the right size, as empty files that take no space: without the login item's word the service
    // would go on, make its lock file and fail for want of a desktop.
    let models = home.path().join(".local/share/cosmic-ext-prattle/models");
    fs::create_dir_all(&models).unwrap();
    for model in dictation_core::download::ALL {
        let file = fs::File::create(models.join(model.name)).unwrap();
        file.set_len(model.bytes).unwrap();
    }
    assert!(prattle(home.path(), "serve"));
    let item = home.path().join(format!(".config/autostart/{NEW}.desktop"));
    assert!(read(&item).contains("Hidden=true"));
    assert!(!home.path().join("cosmic-ext-prattle.lock").exists());
}
