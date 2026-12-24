//! Types text with a virtual keyboard, for windows that offer no text input.

use std::fs::File;
use std::io::{self, Write};
use std::os::fd::AsFd;
use std::time::Duration;

use wayland_client::protocol::wl_seat::WlSeat;
use wayland_client::{Connection, Dispatch, EventQueue};
use wayland_protocols_misc::zwp_virtual_keyboard_v1::client::{
    zwp_virtual_keyboard_manager_v1::ZwpVirtualKeyboardManagerV1, zwp_virtual_keyboard_v1::ZwpVirtualKeyboardV1,
};

/// Keycodes of ordinary printing keys. Chromium acts on the keycodes of Escape, BackSpace, Tab and Return whatever
/// they are mapped to.
fn slots() -> impl Iterator<Item = u32> {
    (10..=21).chain(24..=35).chain(38..=49).chain(51..=61)
}

/// The text in parts that each fit on one key map, with the characters of that map.
fn parts(text: &str) -> Vec<(Vec<char>, &str)> {
    let room = slots().count();
    let (mut out, mut chars, mut from) = (vec![], Vec::new(), 0);
    for (i, c) in text.char_indices() {
        if !chars.contains(&c) {
            if chars.len() == room {
                out.push((std::mem::take(&mut chars), &text[from..i]));
                from = i;
            }
            chars.push(c);
        }
    }
    if from < text.len() {
        out.push((chars, &text[from..]));
    }
    out
}

fn keymap(chars: &[char]) -> String {
    let codes: String = slots()
        .take(chars.len())
        .enumerate()
        .map(|(i, k)| format!("<K{i}> = {k};\n"))
        .collect();
    let syms: String = chars
        .iter()
        .enumerate()
        .map(|(i, c)| format!("key <K{i}> {{[ U{:04X} ]}};\n", *c as u32))
        .collect();
    format!(
        "xkb_keymap {{\nxkb_keycodes \"d\" {{ minimum = 8; maximum = 255; {codes} }};\nxkb_types \"d\" {{ include \"complete\" }};\nxkb_compatibility \"d\" {{ include \"complete\" }};\nxkb_symbols \"d\" {{ {syms} }};\n}};\n\0"
    )
}

pub fn type_text<S>(
    conn: &Connection,
    queue: &mut EventQueue<S>,
    state: &mut S,
    manager: &ZwpVirtualKeyboardManagerV1,
    seat: &WlSeat,
    text: &str,
) -> io::Result<()>
where
    S: Dispatch<ZwpVirtualKeyboardV1, ()> + 'static,
{
    let keyboard = manager.create_virtual_keyboard(seat, &queue.handle(), ());
    let mut time = 0;
    for (chars, part) in parts(text) {
        let map = keymap(&chars);
        let mut file = File::from(rustix::fs::memfd_create("keymap", rustix::fs::MemfdFlags::CLOEXEC)?);
        file.write_all(map.as_bytes())?;
        keyboard.keymap(1, file.as_fd(), map.len() as u32);
        queue.roundtrip(state).map_err(io::Error::other)?;
        for c in part.chars() {
            let Some(code) = chars.iter().position(|x| *x == c).and_then(|i| slots().nth(i)) else {
                continue;
            };
            // A Wayland key is the X keycode less 8.
            keyboard.key(time, code - 8, 1);
            keyboard.key(time + 1, code - 8, 0);
            time += 2;
            conn.flush().map_err(io::Error::other)?;
            std::thread::sleep(Duration::from_millis(1));
        }
        queue.roundtrip(state).map_err(io::Error::other)?;
    }
    keyboard.destroy();
    queue.roundtrip(state).map_err(io::Error::other)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_text_with_many_characters_is_split_between_key_maps() {
        assert_eq!(parts("aba"), [(vec!['a', 'b'], "aba")]);
        assert_eq!(parts(""), []);
        // 47 keys: ten digits, 26 letters and 11 Greek letters fill one map; the next letter needs a second.
        let first = "0123456789abcdefghijklmnopqrstuvwxyzαβγδεζηθικλ";
        let got = parts("0123456789abcdefghijklmnopqrstuvwxyzαβγδεζηθικλaμa");
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].1, format!("{first}a"));
        assert_eq!(got[1], (vec!['μ', 'a'], "μa"));
    }

    #[test]
    fn the_key_map_names_each_character() {
        let map = keymap(&['é', '漢']);
        assert!(map.contains("<K0> = 10;") && map.contains("<K1> = 11;"));
        assert!(map.contains("key <K0> {[ U00E9 ]};") && map.contains("key <K1> {[ U6F22 ]};"));
        assert!(map.ends_with('\0'));
    }
}
