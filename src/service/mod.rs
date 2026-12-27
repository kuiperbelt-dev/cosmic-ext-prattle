//! `serve`: the resident service. One thread owns the desktop connection (`input`), one takes clients on the socket,
//! and libcosmic draws the bubble (`bubble`). The models live in a process of their own (`worker`, `hear`).

mod bubble;
mod cores;
mod focus;
mod hear;
mod input;
mod models;
mod target;
mod typing;
mod worker;

use std::os::unix::net::UnixStream;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use dictation_core::{download, log};
use tokio::sync::mpsc::UnboundedSender;

use crate::config::{Config, folders};
use crate::ipc::{self, Event, Request, State, Trouble};
pub use bubble::trouble;
pub use hear::work;
use input::{In, Inbox, Service};
use worker::Worker;

/// A window that does not read for this long is not waited for.
const SLOW_CLIENT: Duration = Duration::from_millis(200);

/// Where the service's news goes: the bubble, and every client that watches.
pub struct Outlet {
    bubble: UnboundedSender<bubble::Message>,
    watchers: Mutex<Vec<UnixStream>>,
    /// The last texts that were not put anywhere, newest first, for a window opened later. Only ever in memory.
    kept: Mutex<Vec<String>>,
}

impl Outlet {
    fn tell(&self, e: Event) {
        self.watchers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|w| ipc::send(w, &e).is_ok());
        if let Event::Kept(text) = &e {
            ipc::keep(&mut self.kept.lock().unwrap_or_else(|e| e.into_inner()), text.clone());
        }
        let _ = self.bubble.send(bubble::Message::Event(e));
    }
    fn state(&self, s: State) {
        self.tell(Event::State(s));
    }
    fn live_text_in_bubble(&self, on: bool) {
        let _ = self.bubble.send(bubble::Message::ShowText(on));
    }
    fn watch(&self, from: UnixStream, state: &State) {
        let _ = from.set_write_timeout(Some(SLOW_CLIENT));
        let kept = self.kept.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let ok = ipc::send(&from, &Event::State(state.clone())).is_ok()
            && kept
                .into_iter()
                .rev()
                .all(|text| ipc::send(&from, &Event::Kept(text)).is_ok());
        if ok {
            self.watchers.lock().unwrap_or_else(|e| e.into_inner()).push(from);
        }
    }
}

/// The bubble of the shortcut while dictation is switched off, with a button to turn it on. It ends by itself.
pub fn say_off() -> std::io::Result<()> {
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(ipc::socket_path()?.with_extension("off.lock"))?;
    // One bubble, however often the shortcut is pressed.
    if lock.try_lock().is_err() {
        return Ok(());
    }
    let (bubble, news) = tokio::sync::mpsc::unbounded_channel();
    let _ = bubble.send(bubble::Message::Event(Event::Trouble(Trouble::Off)));
    bubble::run(news).map_err(std::io::Error::other)
}

pub fn serve() -> Result<(), Box<dyn std::error::Error>> {
    let config = Config::load();
    if !config.enabled {
        log("dictation is switched off");
        return Ok(());
    }
    let folders = folders();
    if !download::present(&folders.models) {
        log("the speech models are not downloaded; open Prattle to get them");
        return Ok(());
    }
    let Some((_lock, listener)) = ipc::claim()? else {
        log("already running");
        return Ok(());
    };
    // SAFETY: no other thread runs yet.
    unsafe {
        // libcosmic starts one worker per core otherwise.
        std::env::set_var("TOKIO_WORKER_THREADS", "2");
    }
    let (bubble, news) = tokio::sync::mpsc::unbounded_channel();
    let out = Arc::new(Outlet {
        bubble,
        watchers: Mutex::default(),
        kept: Mutex::default(),
    });
    let (inbox, received, woken) = Inbox::new()?;
    let mut service = Service::connect(config, Worker::new(inbox.clone()), out)?;
    focus::watch();
    std::thread::spawn(move || {
        for client in listener.incoming().filter_map(Result::ok) {
            let inbox = inbox.clone();
            std::thread::spawn(move || {
                let Ok(answers) = client.try_clone() else { return };
                let mut watches_focus = false;
                let stranger = ipc::from_another_desktop(&client);
                for r in ipc::receive::<Request>(client) {
                    let Ok(to) = answers.try_clone() else { break };
                    if stranger && matches!(r, Request::Start | Request::Try | Request::Insert(_)) {
                        log("refused a request from another desktop");
                        let (inserted, sensitive) = (false, false);
                        let _ = ipc::send(&to, &Event::Inserted { inserted, sensitive });
                        continue;
                    }
                    watches_focus |= matches!(r, Request::Focus(_));
                    inbox.put(In::Request(r, to));
                }
                if watches_focus {
                    inbox.put(In::Request(Request::Gone, answers));
                }
            });
        }
    });
    std::thread::spawn(move || {
        let status = match service.run(received, woken) {
            Ok(()) => 0,
            Err(e) => {
                log(format!("stopped: {e}"));
                1
            }
        };
        if let Ok(socket) = ipc::socket_path() {
            let _ = std::fs::remove_file(socket);
        }
        // The other threads hold nothing that needs saving, and the models take long to take apart.
        std::process::exit(status);
    });
    bubble::run(news)?;
    Ok(())
}
