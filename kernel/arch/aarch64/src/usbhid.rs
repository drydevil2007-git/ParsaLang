//! Milestone 29: USB HID boot-protocol keyboard report decoding
//! (pure logic, host-tested). The xHCI driver (`usb.rs`) reads 8-byte
//! boot keyboard reports from the interrupt-IN endpoint and feeds
//! them here: modifier byte, reserved byte, then six HID usage IDs.
//! Newly pressed usages are translated to characters/Enter/Backspace
//! and pushed into the kernel key ring.

use alloc::vec::Vec;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum KeyEvent {
    Char(char),
    Enter,
    Backspace,
}

/// Parse an 8-byte boot keyboard report into `(six key usages, shift)`.
pub fn parse_report(report: &[u8]) -> Option<([u8; 6], bool)> {
    if report.len() < 8 {
        return None;
    }
    let mut keys = [0u8; 6];
    keys.copy_from_slice(&report[2..8]);
    let shift = report[0] & 0x22 != 0; // LeftShift (bit 1) | RightShift (bit 5)
    Some((keys, shift))
}

/// Usages present in `cur` that were not held in `prev` (press edges).
pub fn newly_pressed(prev: &[u8; 6], cur: &[u8; 6]) -> Vec<u8> {
    let mut out = Vec::new();
    for &k in cur {
        if k >= 0x04 && k <= 0xE7 && !prev.contains(&k) && !out.contains(&k) {
            out.push(k);
        }
    }
    out
}

/// Map a HID usage ID to an ASCII character (US layout, shift/caps).
pub fn usage_to_char(usage: u8, shift: bool, caps: bool) -> Option<char> {
    let upper = shift ^ caps;
    Some(match usage {
        0x04..=0x1D => {
            let base = if upper { b'A' } else { b'a' };
            (base + (usage - 0x04)) as char
        }
        0x1E..=0x27 => {
            let digits = b"1234567890";
            let shifted = b"!@#$%^&*()";
            if shift {
                shifted[(usage - 0x1E) as usize] as char
            } else {
                digits[(usage - 0x1E) as usize] as char
            }
        }
        0x2C => ' ',
        0x2D => if shift { '_' } else { '-' },
        0x2E => if shift { '+' } else { '=' },
        0x2F => if shift { '{' } else { '[' },
        0x30 => if shift { '}' } else { ']' },
        0x31 => if shift { '|' } else { '\\' },
        0x33 => if shift { ':' } else { ';' },
        0x34 => if shift { '"' } else { '\'' },
        0x35 => if shift { '~' } else { '`' },
        0x36 => if shift { '<' } else { ',' },
        0x37 => if shift { '>' } else { '.' },
        0x38 => if shift { '?' } else { '/' },
        _ => return None,
    })
}

/// Translate one newly pressed HID usage into a key event.
pub fn usage_to_event(usage: u8, shift: bool, caps: bool) -> Option<KeyEvent> {
    match usage {
        0x28 => Some(KeyEvent::Enter),
        0x2A => Some(KeyEvent::Backspace),
        0x39 => None, // Caps Lock handled by the caller
        _ => usage_to_char(usage, shift, caps).map(KeyEvent::Char),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_boot_report() {
        let rep = [0x02, 0x00, 0x0B, 0x00, 0x00, 0x00, 0x00, 0x00]; // LeftShift + H
        let (keys, shift) = parse_report(&rep).unwrap();
        assert!(shift);
        assert_eq!(keys[0], 0x0B);
        assert!(parse_report(&rep[..7]).is_none());
        let rep2 = [0x20, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00]; // RightShift
        assert!(parse_report(&rep2).unwrap().1);
    }

    #[test]
    fn press_edges() {
        let prev = [0x04, 0x05, 0, 0, 0, 0];
        let cur = [0x04, 0x06, 0x06, 0, 0, 0];
        assert_eq!(newly_pressed(&prev, &cur), alloc::vec![0x06]);
        assert!(newly_pressed(&prev, &prev).is_empty());
        // 0 and rollover 1 are not key presses
        assert!(newly_pressed(&[0; 6], &[0, 1, 2, 3, 0, 0]).is_empty());
    }

    #[test]
    fn usage_mapping() {
        assert_eq!(usage_to_event(0x04, false, false), Some(KeyEvent::Char('a')));
        assert_eq!(usage_to_event(0x04, true, false), Some(KeyEvent::Char('A')));
        assert_eq!(usage_to_event(0x04, false, true), Some(KeyEvent::Char('A')));
        assert_eq!(usage_to_event(0x1E, true, false), Some(KeyEvent::Char('!')));
        assert_eq!(usage_to_event(0x27, false, false), Some(KeyEvent::Char('0')));
        assert_eq!(usage_to_event(0x28, false, false), Some(KeyEvent::Enter));
        assert_eq!(usage_to_event(0x2A, false, false), Some(KeyEvent::Backspace));
        assert_eq!(usage_to_event(0x2C, false, false), Some(KeyEvent::Char(' ')));
        assert_eq!(usage_to_event(0x33, true, false), Some(KeyEvent::Char(':')));
        assert_eq!(usage_to_event(0x38, true, false), Some(KeyEvent::Char('?')));
        assert_eq!(usage_to_event(0x38, false, false), Some(KeyEvent::Char('/')));
        assert_eq!(usage_to_event(0xE1, false, false), None);
    }
}
