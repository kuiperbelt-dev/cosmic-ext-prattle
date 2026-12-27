//! Which app has the focus, to know whether it draws the live text itself. COSMIC says so in
//! `zcosmic_toplevel_info_v1`; without that protocol the answer is an empty name.

use std::sync::Mutex;

use cosmic_protocols::toplevel_info::v1::client::{
    zcosmic_toplevel_handle_v1::{self, ZcosmicToplevelHandleV1},
    zcosmic_toplevel_info_v1::{self, ZcosmicToplevelInfoV1},
};
use wayland_client::globals::{GlobalListContents, registry_queue_init};
use wayland_client::protocol::wl_registry::{self, WlRegistry};
use wayland_client::{Connection, Dispatch, QueueHandle, event_created_child};
use wayland_protocols::ext::foreign_toplevel_list::v1::client::{
    ext_foreign_toplevel_handle_v1::{self, ExtForeignToplevelHandleV1},
    ext_foreign_toplevel_list_v1::{self, ExtForeignToplevelListV1},
};

static FOCUSED: Mutex<Focused> = Mutex::new(Focused {
    window: 0,
    app: String::new(),
});

/// The focused window. Two values are equal when they are the same window; the default means that none is known.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Focused {
    window: u32,
    pub app: String,
}

pub fn focused() -> Focused {
    FOCUSED.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// Whether the app shows text that is not final yet. libcosmic's text fields and COSMIC Terminal take such text and
/// draw nothing; other toolkits draw it at the cursor. No app has the focus while a launcher or the panel has it.
pub fn draws_live_text(app: &str) -> bool {
    !app.is_empty() && !is_cosmic(app)
}

/// Whether the app is known to be made with COSMIC's toolkit.
pub fn is_cosmic(app: &str) -> bool {
    [
        "com.system76.",
        "dev.kuiperbelt.",
        "io.github.prestonbrown.cosmic",
        "io.github.cosmic_utils.",
    ]
    .iter()
    .any(|p| app.starts_with(p))
}

struct Window {
    handle: ExtForeignToplevelHandleV1,
    cosmic: ZcosmicToplevelHandleV1,
    /// Never used twice, unlike the ids of the protocol.
    number: u32,
    app: String,
    active: bool,
}

struct Watcher {
    info: ZcosmicToplevelInfoV1,
    windows: Vec<Window>,
    count: u32,
}

impl Watcher {
    fn publish(&self) {
        let focused = self.windows.iter().find(|w| w.active);
        *FOCUSED.lock().unwrap_or_else(|e| e.into_inner()) = focused
            .map(|w| Focused {
                window: w.number,
                app: w.app.clone(),
            })
            .unwrap_or_default();
    }
    fn window(&mut self, handle: &ExtForeignToplevelHandleV1) -> Option<&mut Window> {
        self.windows.iter_mut().find(|w| w.handle == *handle)
    }
}

/// Keeps `app` current for the life of the process.
pub fn watch() {
    std::thread::spawn(|| {
        if let Err(e) = listen() {
            dictation_core::log(format!("the focused app is not known: {e}"));
            *FOCUSED.lock().unwrap_or_else(|e| e.into_inner()) = Focused::default();
        }
    });
}

fn listen() -> Result<(), Box<dyn std::error::Error>> {
    let conn = Connection::connect_to_env()?;
    let (globals, mut queue) = registry_queue_init::<Watcher>(&conn)?;
    let qh = queue.handle();
    let info = globals.bind(&qh, 2..=3, ())?;
    let _list: ExtForeignToplevelListV1 = globals.bind(&qh, 1..=1, ())?;
    let mut watcher = Watcher {
        info,
        windows: vec![],
        count: 0,
    };
    loop {
        queue.blocking_dispatch(&mut watcher)?;
        watcher.publish();
    }
}

impl Dispatch<WlRegistry, GlobalListContents> for Watcher {
    fn event(
        _: &mut Self,
        _: &WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
impl Dispatch<ExtForeignToplevelListV1, ()> for Watcher {
    fn event(
        s: &mut Self,
        _: &ExtForeignToplevelListV1,
        e: ext_foreign_toplevel_list_v1::Event,
        _: &(),
        _: &Connection,
        q: &QueueHandle<Self>,
    ) {
        if let ext_foreign_toplevel_list_v1::Event::Toplevel { toplevel } = e {
            s.count += 1;
            s.windows.push(Window {
                cosmic: s.info.get_cosmic_toplevel(&toplevel, q, toplevel.clone()),
                handle: toplevel,
                number: s.count,
                app: String::new(),
                active: false,
            });
        }
    }
    event_created_child!(Watcher, ExtForeignToplevelListV1, [
        ext_foreign_toplevel_list_v1::EVT_TOPLEVEL_OPCODE => (ExtForeignToplevelHandleV1, ()),
    ]);
}
impl Dispatch<ExtForeignToplevelHandleV1, ()> for Watcher {
    fn event(
        s: &mut Self,
        h: &ExtForeignToplevelHandleV1,
        e: ext_foreign_toplevel_handle_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match e {
            ext_foreign_toplevel_handle_v1::Event::AppId { app_id } => {
                if let Some(w) = s.window(h) {
                    w.app = app_id;
                }
            }
            ext_foreign_toplevel_handle_v1::Event::Closed => {
                if let Some(i) = s.windows.iter().position(|w| w.handle == *h) {
                    s.windows.remove(i).cosmic.destroy();
                }
                h.destroy();
            }
            _ => {}
        }
    }
}
impl Dispatch<ZcosmicToplevelInfoV1, ()> for Watcher {
    fn event(
        _: &mut Self,
        _: &ZcosmicToplevelInfoV1,
        _: zcosmic_toplevel_info_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
impl Dispatch<ZcosmicToplevelHandleV1, ExtForeignToplevelHandleV1> for Watcher {
    fn event(
        s: &mut Self,
        _: &ZcosmicToplevelHandleV1,
        e: zcosmic_toplevel_handle_v1::Event,
        of: &ExtForeignToplevelHandleV1,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let zcosmic_toplevel_handle_v1::Event::State { state } = e else {
            return;
        };
        // An array of native-endian u32.
        let active = state.chunks_exact(4).any(|b| {
            u32::from_ne_bytes([b[0], b[1], b[2], b[3]]) == zcosmic_toplevel_handle_v1::State::Activated as u32
        });
        if let Some(w) = s.window(of) {
            w.active = active;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cosmic_apps_need_the_bubble() {
        assert!(!draws_live_text("com.system76.CosmicTerm"));
        assert!(!draws_live_text("io.github.prestonbrown.cosmic_ext_contacts"));
        assert!(!draws_live_text("dev.kuiperbelt.Contacts"));
        assert!(draws_live_text("kitty"));
        assert!(draws_live_text("libreoffice-writer"));
        assert!(!draws_live_text(""), "a launcher or the panel");
    }
}
