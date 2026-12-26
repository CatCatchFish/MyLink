//! USB HID Usage key code translation tables:
//! - Windows Set-1 Scancode (+ extended flag) -> USB HID Usage (`KeyCode`)
//! - USB HID Usage (`KeyCode`) -> macOS Carbon Virtual KeyCode (`kVK_*`)

use mylink_core::KeyCode;

/// Converts a Windows Set-1 hardware scancode (plus `extended` flag from `LLKHF_EXTENDED`)
/// and fallback virtual key code into a platform-independent USB HID Usage `KeyCode`.
pub fn win_scancode_to_hid(scan_code: u32, extended: bool, vk: u32) -> Option<KeyCode> {
    // Handle Pause / NumLock / PrintScreen / media keys by VK where scancodes collide.
    match vk {
        // Some keyboards report VK_Fn without a scan code or with an E0 prefix.
        0x70..=0x7B => return Some(KeyCode::keyboard((vk - 0x70 + 0x3A) as u16)),
        0xAD => return Some(KeyCode::consumer(0xE2)), // VK_VOLUME_MUTE
        0xAE => return Some(KeyCode::consumer(0xEA)), // VK_VOLUME_DOWN
        0xAF => return Some(KeyCode::consumer(0xE9)), // VK_VOLUME_UP
        0xB0 => return Some(KeyCode::consumer(0xB5)), // VK_MEDIA_NEXT_TRACK
        0xB1 => return Some(KeyCode::consumer(0xB6)), // VK_MEDIA_PREV_TRACK
        0xB3 => return Some(KeyCode::consumer(0xCD)), // VK_MEDIA_PLAY_PAUSE
        0x13 => return Some(KeyCode::keyboard(0x48)), // VK_PAUSE
        _ => {}
    }

    let sc = scan_code & 0xFF;
    let usage: u16 = if extended {
        match sc {
            0x1C => 0x58, // Keypad Enter
            0x1D => 0xE4, // Right Ctrl
            0x35 => 0x54, // Keypad /
            0x37 => 0x46, // PrintScreen
            0x38 => 0xE6, // Right Alt
            0x47 => 0x4A, // Home
            0x48 => 0x52, // Up Arrow
            0x49 => 0x4B, // Page Up
            0x4B => 0x50, // Left Arrow
            0x4D => 0x4F, // Right Arrow
            0x4F => 0x4D, // End
            0x50 => 0x51, // Down Arrow
            0x51 => 0x4E, // Page Down
            0x52 => 0x49, // Insert
            0x53 => 0x4C, // Delete
            0x5B => 0xE3, // Left Win (GUI)
            0x5C => 0xE7, // Right Win (GUI)
            0x5D => 0x65, // Application / Menu
            _ => return vk_fallback_to_hid(vk),
        }
    } else {
        match sc {
            0x01 => 0x29, // Escape
            0x02 => 0x1E, // 1
            0x03 => 0x1F, // 2
            0x04 => 0x20, // 3
            0x05 => 0x21, // 4
            0x06 => 0x22, // 5
            0x07 => 0x23, // 6
            0x08 => 0x24, // 7
            0x09 => 0x25, // 8
            0x0A => 0x26, // 9
            0x0B => 0x27, // 0
            0x0C => 0x2D, // -
            0x0D => 0x2E, // =
            0x0E => 0x2A, // Backspace
            0x0F => 0x2B, // Tab
            0x10 => 0x14, // Q
            0x11 => 0x1A, // W
            0x12 => 0x08, // E
            0x13 => 0x15, // R
            0x14 => 0x17, // T
            0x15 => 0x1C, // Y
            0x16 => 0x18, // U
            0x17 => 0x0C, // I
            0x18 => 0x12, // O
            0x19 => 0x13, // P
            0x1A => 0x2F, // [
            0x1B => 0x30, // ]
            0x1C => 0x28, // Enter
            0x1D => 0xE0, // Left Ctrl
            0x1E => 0x04, // A
            0x1F => 0x16, // S
            0x20 => 0x07, // D
            0x21 => 0x09, // F
            0x22 => 0x0A, // G
            0x23 => 0x0B, // H
            0x24 => 0x0D, // J
            0x25 => 0x0E, // K
            0x26 => 0x0F, // L
            0x27 => 0x33, // ;
            0x28 => 0x34, // '
            0x29 => 0x35, // `
            0x2A => 0xE1, // Left Shift
            0x2B => 0x31, // \
            0x2C => 0x1D, // Z
            0x2D => 0x1B, // X
            0x2E => 0x06, // C
            0x2F => 0x19, // V
            0x30 => 0x05, // B
            0x31 => 0x11, // N
            0x32 => 0x10, // M
            0x33 => 0x36, // ,
            0x34 => 0x37, // .
            0x35 => 0x38, // /
            0x36 => 0xE5, // Right Shift
            0x37 => 0x55, // Keypad *
            0x38 => 0xE2, // Left Alt
            0x39 => 0x2C, // Space
            0x3A => 0x39, // Caps Lock
            0x3B => 0x3A, // F1
            0x3C => 0x3B, // F2
            0x3D => 0x3C, // F3
            0x3E => 0x3D, // F4
            0x3F => 0x3E, // F5
            0x40 => 0x3F, // F6
            0x41 => 0x40, // F7
            0x42 => 0x41, // F8
            0x43 => 0x42, // F9
            0x44 => 0x43, // F10
            0x45 => 0x53, // Num Lock
            0x46 => 0x47, // Scroll Lock
            0x47 => 0x5F, // Keypad 7
            0x48 => 0x60, // Keypad 8
            0x49 => 0x61, // Keypad 9
            0x4A => 0x56, // Keypad -
            0x4B => 0x5C, // Keypad 4
            0x4C => 0x5D, // Keypad 5
            0x4D => 0x5E, // Keypad 6
            0x4E => 0x57, // Keypad +
            0x4F => 0x59, // Keypad 1
            0x50 => 0x5A, // Keypad 2
            0x51 => 0x5B, // Keypad 3
            0x52 => 0x62, // Keypad 0
            0x53 => 0x63, // Keypad .
            0x56 => 0x64, // Non-US \ and |
            0x57 => 0x44, // F11
            0x58 => 0x45, // F12
            _ => return vk_fallback_to_hid(vk),
        }
    };
    Some(KeyCode::keyboard(usage))
}

fn vk_fallback_to_hid(vk: u32) -> Option<KeyCode> {
    let usage: u16 = match vk {
        0xA0 => 0xE1, // VK_LSHIFT
        0xA1 => 0xE5, // VK_RSHIFT
        0xA2 => 0xE0, // VK_LCONTROL
        0xA3 => 0xE4, // VK_RCONTROL
        0xA4 => 0xE2, // VK_LMENU
        0xA5 => 0xE6, // VK_RMENU
        0x5B => 0xE3, // VK_LWIN
        0x5C => 0xE7, // VK_RWIN
        _ => return None,
    };
    Some(KeyCode::keyboard(usage))
}

/// Converts a USB HID Keyboard Usage `KeyCode` to a macOS Carbon Virtual KeyCode (`kVK_*`).
pub fn hid_to_mac_vk(code: KeyCode) -> Option<u16> {
    if code.page() != KeyCode::PAGE_KEYBOARD {
        return None;
    }
    let vk: u16 = match code.usage() {
        0x04 => 0x00, // A
        0x05 => 0x0B, // B
        0x06 => 0x08, // C
        0x07 => 0x02, // D
        0x08 => 0x0E, // E
        0x09 => 0x03, // F
        0x0A => 0x05, // G
        0x0B => 0x04, // H
        0x0C => 0x22, // I
        0x0D => 0x26, // J
        0x0E => 0x28, // K
        0x0F => 0x25, // L
        0x10 => 0x2E, // M
        0x11 => 0x2D, // N
        0x12 => 0x1F, // O
        0x13 => 0x23, // P
        0x14 => 0x0C, // Q
        0x15 => 0x0F, // R
        0x16 => 0x01, // S
        0x17 => 0x11, // T
        0x18 => 0x20, // U
        0x19 => 0x09, // V
        0x1A => 0x0D, // W
        0x1B => 0x07, // X
        0x1C => 0x10, // Y
        0x1D => 0x06, // Z
        0x1E => 0x12, // 1
        0x1F => 0x13, // 2
        0x20 => 0x14, // 3
        0x21 => 0x15, // 4
        0x22 => 0x17, // 5
        0x23 => 0x16, // 6
        0x24 => 0x1A, // 7
        0x25 => 0x1C, // 8
        0x26 => 0x19, // 9
        0x27 => 0x1D, // 0
        0x28 => 0x24, // Return
        0x29 => 0x35, // Escape
        0x2A => 0x33, // Delete (Backspace)
        0x2B => 0x30, // Tab
        0x2C => 0x31, // Space
        0x2D => 0x1B, // -
        0x2E => 0x18, // =
        0x2F => 0x21, // [
        0x30 => 0x1E, // ]
        0x31 => 0x2A, // \
        0x33 => 0x29, // ;
        0x34 => 0x27, // '
        0x35 => 0x32, // `
        0x36 => 0x2B, // ,
        0x37 => 0x2F, // .
        0x38 => 0x2C, // /
        0x39 => 0x39, // Caps Lock
        0x3A => 0x7A, // F1
        0x3B => 0x78, // F2
        0x3C => 0x63, // F3
        0x3D => 0x76, // F4
        0x3E => 0x60, // F5
        0x3F => 0x61, // F6
        0x40 => 0x62, // F7
        0x41 => 0x64, // F8
        0x42 => 0x65, // F9
        0x43 => 0x6D, // F10
        0x44 => 0x67, // F11
        0x45 => 0x6F, // F12
        0x49 => 0x72, // Help / Insert
        0x4A => 0x73, // Home
        0x4B => 0x74, // Page Up
        0x4C => 0x75, // Forward Delete
        0x4D => 0x77, // End
        0x4E => 0x79, // Page Down
        0x4F => 0x7C, // Right Arrow
        0x50 => 0x7B, // Left Arrow
        0x51 => 0x7D, // Down Arrow
        0x52 => 0x7E, // Up Arrow
        0x53 => 0x47, // Keypad Clear (NumLock)
        0x54 => 0x4B, // Keypad /
        0x55 => 0x43, // Keypad *
        0x56 => 0x4E, // Keypad -
        0x57 => 0x45, // Keypad +
        0x58 => 0x4C, // Keypad Enter
        0x59 => 0x53, // Keypad 1
        0x5A => 0x54, // Keypad 2
        0x5B => 0x55, // Keypad 3
        0x5C => 0x56, // Keypad 4
        0x5D => 0x57, // Keypad 5
        0x5E => 0x58, // Keypad 6
        0x5F => 0x59, // Keypad 7
        0x60 => 0x5B, // Keypad 8
        0x61 => 0x5C, // Keypad 9
        0x62 => 0x52, // Keypad 0
        0x63 => 0x41, // Keypad .
        0x64 => 0x0A, // ISO Section
        0xE0 => 0x3B, // Left Control
        0xE1 => 0x38, // Left Shift
        0xE2 => 0x3A, // Left Option (Alt)
        0xE3 => 0x37, // Left Command (GUI)
        0xE4 => 0x3E, // Right Control
        0xE5 => 0x3C, // Right Shift
        0xE6 => 0x3D, // Right Option (Alt)
        0xE7 => 0x36, // Right Command (GUI)
        _ => return None,
    };
    Some(vk)
}

/// USB Consumer usages to macOS NX_KEYTYPE values.
pub fn mac_system_key(code: KeyCode) -> Option<u16> {
    if code.page() != KeyCode::PAGE_CONSUMER {
        return None;
    }
    Some(match code.usage() {
        0xE9 => 0,
        0xEA => 1, // Volume
        0x6F => 2,
        0x70 => 3, // Brightness
        0xE2 => 7, // Mute
        0xCD => 16,
        0xB5 => 17,
        0xB6 => 18, // Play, next, previous
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn function_row_prefers_vk_and_preserves_media_keys() {
        for i in 0..12 {
            for (scan, extended) in [(0, false), (0x20, true), (0x20, false)] {
                let key = win_scancode_to_hid(scan, extended, 0x70 + i).unwrap();
                assert_eq!(key, KeyCode::keyboard(0x3a + i as u16));
                assert!(hid_to_mac_vk(key).is_some());
                assert_eq!(mac_system_key(key), None);
            }
        }
        for (vk, nx) in [
            (0xad, 7),
            (0xae, 1),
            (0xaf, 0),
            (0xb0, 17),
            (0xb1, 18),
            (0xb3, 16),
        ] {
            assert_eq!(
                mac_system_key(win_scancode_to_hid(0, true, vk).unwrap()),
                Some(nx)
            );
        }
    }

    #[test]
    fn maps_common_windows_keys_to_mac_vk() {
        // Windows 'C' scancode 0x2E -> HID 0x06 -> macOS kVK_ANSI_C (0x08)
        let hid_c = win_scancode_to_hid(0x2E, false, 0x43).unwrap();
        assert_eq!(hid_c, KeyCode::keyboard(0x06));
        assert_eq!(hid_to_mac_vk(hid_c), Some(0x08));

        // Windows Left Ctrl scancode 0x1D -> HID LEFT_CTRL -> macOS kVK_Control (0x3B)
        let hid_lctrl = win_scancode_to_hid(0x1D, false, 0xA2).unwrap();
        assert_eq!(hid_lctrl, KeyCode::LEFT_CTRL);
        assert_eq!(hid_to_mac_vk(hid_lctrl), Some(0x3B));

        // Windows Extended Right Arrow scancode 0x4D -> HID 0x4F -> macOS kVK_RightArrow (0x7C)
        let hid_right = win_scancode_to_hid(0x4D, true, 0x27).unwrap();
        assert_eq!(hid_to_mac_vk(hid_right), Some(0x7C));
    }
}
