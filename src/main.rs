//! cosmic-ext-prattle: hold a key and talk, and the words appear at the cursor.
//!
//!   cosmic-ext-prattle           the window: switch, settings and a place to try it
//!   cosmic-ext-prattle serve     the resident service (started with the session)
//!   cosmic-ext-prattle start     listen until the shortcut is let go (bound to Super+D)
//!   cosmic-ext-prattle listen    the process with the speech models (started by the service)
//!   cosmic-ext-prattle quit      stop the service
//!   cosmic-ext-prattle keys install | remove | status

#![cfg_attr(not(test), warn(clippy::print_stderr, clippy::print_stdout))]

#[macro_use]
#[path = "../crates/dictation-core/src/say.rs"]
mod say;
mod carried;
mod config;
mod fl;
mod ipc;
mod keys;
mod meter;
mod mic;
mod service;
mod tones;
mod window;

use std::path::PathBuf;
use std::process::{Command, Stdio};

/// The display name, in one place beside the .desktop and metainfo files.
pub const NAME: &str = "Prattle";
pub const APP_ID: &str = "dev.kuiperbelt.Prattle";
pub const BINARY: &str = env!("CARGO_PKG_NAME");

const USAGE: &str = "usage: cosmic-ext-prattle [serve | start | quit | keys install|remove|status | --version]";

/// This program's file. After an update it is the new one: the system then calls the running one "(deleted)".
pub fn program() -> std::io::Result<PathBuf> {
    let exe = std::env::current_exe()?;
    Ok(exe
        .to_str()
        .and_then(|p| p.strip_suffix(" (deleted)"))
        .map_or(exe.clone(), PathBuf::from))
}

/// Starts another copy of this program that outlives this one.
pub fn spawn(args: &[&str]) -> std::io::Result<()> {
    use std::os::unix::process::CommandExt;
    let mut child = Command::new(program()?)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .process_group(0)
        .spawn()?;
    std::thread::spawn(move || child.wait());
    Ok(())
}

/// The shortcut. With no service to talk to it starts one, or opens the window when dictation is not set up.
fn start() -> std::io::Result<()> {
    if let Ok(s) = ipc::connect() {
        return ipc::send(&s, &ipc::Request::Start);
    }
    let set_up = dictation_core::download::present(&config::folders().models);
    match (set_up, config::Config::load().enabled) {
        (true, true) => spawn(&["serve"]),
        (true, false) => service::say_off(),
        (false, _) => spawn(&[]),
    }
}

/// The CPU code is built for processors from 2013 on.
fn processor_fits() -> bool {
    #[cfg(target_arch = "x86_64")]
    return std::arch::is_x86_feature_detected!("avx2") && std::arch::is_x86_feature_detected!("fma");
    #[cfg(not(target_arch = "x86_64"))]
    true
}

fn main() {
    let args: Vec<String> = std::env::args_os()
        .skip(1)
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    // The service and the window are noted when they start; what runs for a moment is not.
    let start_log = match args.as_slice() {
        [] | ["serve"] => cosmic_ext_log::start,
        _ => cosmic_ext_log::start_quietly,
    };
    start_log(BINARY, env!("CARGO_PKG_VERSION"));
    if !carried::take_over(&args) {
        cosmic_ext_log::info!("login-off", "Starting at login is turned off");
        return;
    }
    let result: Result<(), Box<dyn std::error::Error>> = match args.as_slice() {
        ["serve"] if !processor_fits() => {
            cosmic_ext_log::error!(
                "processor-too-old",
                "This processor has no AVX2, which the speech models need"
            );
            std::process::exit(1)
        }
        ["serve"] => service::serve(),
        ["listen"] => service::work().map_err(Into::into),
        ["start"] => start().map_err(Into::into),
        ["quit"] => ipc::connect()
            .and_then(|s| ipc::send(&s, &ipc::Request::Quit))
            .map_err(Into::into),
        ["keys", rest @ ..] => std::process::exit(keys::run(rest)),
        ["--version" | "-V"] => {
            answer!("{BINARY} {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        ["--help" | "-h"] => {
            answer!("{USAGE}");
            Ok(())
        }
        [] => window::run().map_err(Into::into),
        _ => {
            say!("{USAGE}");
            std::process::exit(2);
        }
    };
    if let Err(e) = result {
        // The kind alone: an error's text may hold a path.
        match e.downcast_ref::<std::io::Error>() {
            Some(e) => cosmic_ext_log::error!("command-failed", "Prattle stopped with an error: {:?}", e.kind()),
            None => cosmic_ext_log::error!("command-failed", "Prattle stopped with an error"),
        }
        std::process::exit(1);
    }
}
