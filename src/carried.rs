//! What goes by the app's ID, taken over from the one before: the settings, and the user's own login item.

use cosmic_ext_new_id::{Carried, LoginItem, carry, carry_login_item, home_folders, xdg};
use dictation_core::log;

/// The ID up to version 0.2.2.
const BEFORE: &str = "io.github.prestonbrown.cosmic_ext_prattle";

/// Call before anything reads the settings. False: this is the service, started at login although the user has turned
/// that off under the earlier ID, and it has to end.
pub fn take_over(args: &[&str]) -> bool {
    if let Carried::Failed(e) = carry(&home_folders(BEFORE, crate::APP_ID)) {
        log(format!("the settings of the earlier version were not taken over: {e}"));
    }
    // Every program of the app comes here, so only a login before any other start finds the item still to be taken
    // over: a service that the window or the shortcut starts never ends here.
    let item = xdg("XDG_CONFIG_HOME", ".config").map(|config| carry_login_item(&config, BEFORE, crate::APP_ID));
    match item {
        Some(Ok(LoginItem::Off)) => args != ["serve"],
        Some(Err(e)) => {
            log(format!("the login item of the earlier version was not taken over: {e}"));
            true
        }
        _ => true,
    }
}
