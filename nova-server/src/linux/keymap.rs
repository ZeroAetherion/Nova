//! Windows virtual-key codes (what every GameStream client sends, whatever
//! its platform) to Linux evdev key codes (`linux/input-event-codes.h`).
//!
//! The mapping is by physical key, as on Windows: the client sends the VK of
//! the key position, and the host's keyboard layout turns it into a character.
//! So a client and host on the same layout type the same text; on different
//! layouts the host's wins — Sunshine's behaviour too.

/// The evdev code for a VK, or `None` for keys with no Linux equivalent
/// (and for the controller VKs, which `input.rs` refuses before asking).
pub fn evdev_for_vk(vk: u8) -> Option<u16> {
    let code = match vk {
        0x08 => 14,  // BACK → KEY_BACKSPACE
        0x09 => 15,  // TAB
        0x0C => 76,  // CLEAR (numpad 5 without NumLock) → KEY_KP5
        0x0D => 28,  // RETURN → KEY_ENTER
        0x10 => 42,  // SHIFT → KEY_LEFTSHIFT
        0x11 => 29,  // CONTROL → KEY_LEFTCTRL
        0x12 => 56,  // MENU → KEY_LEFTALT
        0x13 => 119, // PAUSE
        0x14 => 58,  // CAPITAL → KEY_CAPSLOCK
        0x15 => 122, // KANA / HANGUL → KEY_HANGEUL
        0x19 => 123, // HANJA / KANJI → KEY_HANJA
        0x1B => 1,   // ESCAPE
        0x1C => 92,  // CONVERT → KEY_HENKAN
        0x1D => 94,  // NONCONVERT → KEY_MUHENKAN
        0x20 => 57,  // SPACE
        0x21 => 104, // PRIOR → KEY_PAGEUP
        0x22 => 109, // NEXT → KEY_PAGEDOWN
        0x23 => 107, // END
        0x24 => 102, // HOME
        0x25 => 105, // LEFT
        0x26 => 103, // UP
        0x27 => 106, // RIGHT
        0x28 => 108, // DOWN
        0x29 => 353, // SELECT → KEY_SELECT
        0x2A => 210, // PRINT → KEY_PRINT
        0x2C => 99,  // SNAPSHOT → KEY_SYSRQ (Print Screen)
        0x2D => 110, // INSERT
        0x2E => 111, // DELETE
        0x2F => 138, // HELP
        0x30 => 11,  // 0
        0x31..=0x39 => u16::from(vk - 0x31) + 2, // 1..9 → KEY_1..KEY_9
        0x41..=0x5A => LETTERS[usize::from(vk - 0x41)],
        0x5B => 125, // LWIN → KEY_LEFTMETA
        0x5C => 126, // RWIN → KEY_RIGHTMETA
        0x5D => 127, // APPS → KEY_COMPOSE (the menu key)
        0x5F => 142, // SLEEP
        0x60..=0x69 => NUMPAD[usize::from(vk - 0x60)],
        0x6A => 55,  // MULTIPLY → KEY_KPASTERISK
        0x6B => 78,  // ADD → KEY_KPPLUS
        0x6C => 121, // SEPARATOR → KEY_KPCOMMA
        0x6D => 74,  // SUBTRACT → KEY_KPMINUS
        0x6E => 83,  // DECIMAL → KEY_KPDOT
        0x6F => 98,  // DIVIDE → KEY_KPSLASH
        0x70..=0x79 => u16::from(vk - 0x70) + 59, // F1..F10 → 59..68
        0x7A => 87,  // F11
        0x7B => 88,  // F12
        0x7C..=0x87 => u16::from(vk - 0x7C) + 183, // F13..F24 → 183..194
        0x90 => 69,  // NUMLOCK
        0x91 => 70,  // SCROLL → KEY_SCROLLLOCK
        0xA0 => 42,  // LSHIFT
        0xA1 => 54,  // RSHIFT
        0xA2 => 29,  // LCONTROL
        0xA3 => 97,  // RCONTROL
        0xA4 => 56,  // LMENU → KEY_LEFTALT
        0xA5 => 100, // RMENU → KEY_RIGHTALT (AltGr)
        0xA6 => 158, // BROWSER_BACK → KEY_BACK
        0xA7 => 159, // BROWSER_FORWARD → KEY_FORWARD
        0xA8 => 173, // BROWSER_REFRESH → KEY_REFRESH
        0xA9 => 128, // BROWSER_STOP → KEY_STOP
        0xAA => 217, // BROWSER_SEARCH → KEY_SEARCH
        0xAB => 156, // BROWSER_FAVORITES → KEY_BOOKMARKS
        0xAC => 172, // BROWSER_HOME → KEY_HOMEPAGE
        0xAD => 113, // VOLUME_MUTE → KEY_MUTE
        0xAE => 114, // VOLUME_DOWN
        0xAF => 115, // VOLUME_UP
        0xB0 => 163, // MEDIA_NEXT_TRACK → KEY_NEXTSONG
        0xB1 => 165, // MEDIA_PREV_TRACK → KEY_PREVIOUSSONG
        0xB2 => 166, // MEDIA_STOP → KEY_STOPCD
        0xB3 => 164, // MEDIA_PLAY_PAUSE → KEY_PLAYPAUSE
        0xB4 => 155, // LAUNCH_MAIL → KEY_MAIL
        0xBA => 39,  // OEM_1 ;: → KEY_SEMICOLON
        0xBB => 13,  // OEM_PLUS =+ → KEY_EQUAL
        0xBC => 51,  // OEM_COMMA
        0xBD => 12,  // OEM_MINUS
        0xBE => 52,  // OEM_PERIOD → KEY_DOT
        0xBF => 53,  // OEM_2 /? → KEY_SLASH
        0xC0 => 41,  // OEM_3 `~ → KEY_GRAVE
        0xDB => 26,  // OEM_4 [ → KEY_LEFTBRACE
        0xDC => 43,  // OEM_5 \ → KEY_BACKSLASH
        0xDD => 27,  // OEM_6 ] → KEY_RIGHTBRACE
        0xDE => 40,  // OEM_7 ' → KEY_APOSTROPHE
        0xE2 => 86,  // OEM_102 (ISO <>) → KEY_102ND
        _ => return None,
    };
    Some(code)
}

/// A..Z in VK order.
const LETTERS: [u16; 26] = [
    30, 48, 46, 32, 18, 33, 34, 35, 23, 36, 37, 38, 50, // A..M
    49, 24, 25, 16, 19, 31, 20, 22, 47, 17, 45, 21, 44, // N..Z
];

/// NUMPAD0..NUMPAD9.
const NUMPAD: [u16; 10] = [82, 79, 80, 81, 75, 76, 77, 71, 72, 73];

/// Every evdev key the keyboard device declares (`UI_SET_KEYBIT`).
pub fn all_keys() -> Vec<u16> {
    let mut keys: Vec<u16> = (0..=u8::MAX).filter_map(evdev_for_vk).collect();
    keys.sort_unstable();
    keys.dedup();
    keys
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn common_keys_map_to_their_evdev_codes() {
        // (VK, evdev, name)
        for (vk, code, name) in [
            (0x41, 30, "A"),
            (0x5A, 44, "Z"),
            (0x51, 16, "Q"),
            (0x30, 11, "0"),
            (0x31, 2, "1"),
            (0x39, 10, "9"),
            (0x0D, 28, "Enter"),
            (0x1B, 1, "Esc"),
            (0x20, 57, "Space"),
            (0x25, 105, "Left"),
            (0x28, 108, "Down"),
            (0x70, 59, "F1"),
            (0x79, 68, "F10"),
            (0x7B, 88, "F12"),
            (0x87, 194, "F24"),
            (0x60, 82, "KP0"),
            (0x69, 73, "KP9"),
            (0xA3, 97, "RCtrl"),
            (0xA5, 100, "AltGr"),
            (0x5B, 125, "LWin"),
            (0xC0, 41, "`"),
            (0xDE, 40, "'"),
        ] {
            assert_eq!(evdev_for_vk(vk), Some(code), "{name} (VK 0x{vk:02X})");
        }
    }

    #[test]
    fn unmapped_and_controller_vks_have_no_code() {
        for vk in [0x00, 0x01, 0x07, 0x0A, 0x88, 0x8F, 0xC3, 0xDA, 0xFF] {
            assert_eq!(evdev_for_vk(vk), None, "VK 0x{vk:02X}");
        }
    }

    #[test]
    fn the_declared_key_set_covers_every_mapping_once() {
        let keys = all_keys();
        assert!(keys.windows(2).all(|w| w[0] < w[1]));
        for vk in 0..=u8::MAX {
            if let Some(code) = evdev_for_vk(vk) {
                assert!(keys.binary_search(&code).is_ok());
                assert!(code < 0x2ff, "KEY_MAX");
            }
        }
        // Every letter, digit and F-key is distinct.
        let letters: std::collections::HashSet<_> = (0x41..=0x5A).filter_map(evdev_for_vk).collect();
        assert_eq!(letters.len(), 26);
    }
}
