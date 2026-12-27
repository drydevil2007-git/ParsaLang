//! Persian keyboard layout (ISIRI 9147): data tables only, no driver
//! integration yet.
//!
//! Derived from justOS `system/kernel/src/dev/keymap.rs`
//! (https://github.com/justapps-it/justOS), used under GPL-3.0-or-later;
//! see `LICENSE` and `NOTICE.md` at the repository root. The Fa layout
//! itself was contributed to justOS by Diti (justOS PR #28).
//!
//! Keys are USB HID usage codes, so PS/2 and USB keyboards share these
//! tables once ParsaOS has input drivers. Each entry is
//! `(usage, normal, shift, altgr)`; `'\0'` means no character.

/// (usage, normal, shift, altgr)
pub type Entry = (u8, char, char, char);

pub const N: char = '\0';

/// Keys that are the same on every layout.
pub const COMMON: &[Entry] = &[(0x2C, ' ', ' ', ' '), (0x54, '/', '/', N), (0x55, '*', '*', N), (0x56, '-', '-', N), (0x57, '+', '+', N)];

/// Persian (ISIRI 9147), for the keys that are not letters: Persian digits
/// on the number row, and the punctuation of the standard layout. The
/// letters are in `FA_LETTERS`, in the order of the HID usages 0x04..=0x1D.
pub const FA: &[Entry] = &[
    (0x1E, '۱', '!', N),
    (0x1F, '۲', '\u{066C}', '@'),
    (0x20, '۳', '\u{066B}', '#'),
    (0x21, '۴', '\u{FDFC}', '$'),
    (0x22, '۵', '\u{066A}', '%'),
    (0x23, '۶', '×', '^'),
    (0x24, '۷', '،', '&'),
    (0x25, '۸', '*', '\u{2022}'),
    (0x26, '۹', ')', N),
    (0x27, '۰', '(', N),
    (0x2D, '-', '\u{0640}', '_'),
    (0x2E, '=', '+', '\u{2212}'),
    (0x2F, 'ج', '}', N),
    (0x30, 'چ', '{', N),
    (0x31, '\\', '|', '\u{2010}'),
    (0x32, '\\', '|', '\u{2010}'),
    (0x33, 'ک', ':', ';'),
    (0x34, 'گ', '؛', '"'),
    (0x35, '\u{200D}', '÷', '~'),
    (0x36, 'و', '>', ','),
    (0x37, '.', '<', '\''),
    (0x38, '/', '؟', '?'),
    (0x64, '\\', '|', '\u{2010}'),
];

/// The Persian letters on the letter keys (normal, shift, altgr), in the
/// order of the HID usages 0x04..=0x1D (the A..Z positions). Shift gives
/// the vowel marks and the Arabic variants of ISIRI 9147; AltGr gives the
/// zero-width non-joiner on B, which Persian writing needs constantly.
pub const FA_LETTERS: [(char, char, char); 26] = [
    ('ش', 'ؤ', N),                 // A
    ('ذ', '\u{200C}', '\u{200D}'), // B: ZWNJ, ZWJ
    ('ز', 'ژ', N),                 // C
    ('ی', 'ي', 'ى'),               // D
    ('ث', '\u{064D}', '€'),        // E
    ('ب', 'إ', N),                 // F
    ('ل', 'أ', '\u{06C0}'),        // G
    ('ا', 'آ', '\u{0671}'),        // H
    ('ه', '\u{0651}', N),          // I
    ('ت', 'ة', N),                 // J
    ('ن', '»', '\u{FD3E}'),        // K
    ('م', '«', '\u{FD3F}'),        // L
    ('پ', 'ء', '…'),               // M
    ('د', '\u{0654}', '\u{0655}'), // N
    ('خ', ']', N),                 // O
    ('ح', '[', N),                 // P
    ('ض', '\u{0652}', '°'),        // Q
    ('ق', '\u{064B}', N),          // R
    ('س', 'ئ', N),                 // S
    ('ف', '\u{064F}', N),          // T
    ('ع', '\u{064E}', N),          // U
    ('ر', '\u{0670}', '\u{0656}'), // V
    ('ص', '\u{064C}', N),          // W
    ('ط', '\u{0653}', N),          // X
    ('غ', '\u{0650}', N),          // Y
    ('ظ', 'ك', N),                 // Z
];

