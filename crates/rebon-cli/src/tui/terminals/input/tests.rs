use super::*;
use KeyCode::*;
use KeyModifiers as Mod;
use MouseButton::{Left as Primary, Right as Secondary};
use MouseEventKind::{Down as Press, Drag, Moved, ScrollDown, Up as Release};

fn press(code: KeyCode, mods: KeyModifiers, mode: TermMode) -> Vec<u8> {
    key_bytes(KeyEvent::new(code, mods), mode).unwrap()
}

#[test]
fn typed_characters_are_forwarded_once_as_utf8() {
    let mode = TermMode::default();
    let text = "你好 é e\u{301} 👩‍💻";
    let bytes: Vec<u8> = text
        .chars()
        .flat_map(|c| press(Char(c), Mod::NONE, mode))
        .collect();
    assert_eq!(bytes, text.as_bytes());
    let mut key = KeyEvent::new(Char('中'), Mod::NONE);
    key.kind = KeyEventKind::Repeat;
    assert_eq!(key_bytes(key, mode).unwrap(), "中".as_bytes());
    key.kind = KeyEventKind::Release;
    assert_eq!(key_bytes(key, mode), None);
    assert_eq!(key_bytes(key, TermMode::REPORT_EVENT_TYPES), None);
}

#[cfg(windows)]
#[test]
fn altgr_symbols_do_not_turn_into_control_sequences() {
    for ch in ['@', '€', '[', '\\'] {
        assert_eq!(
            press(Char(ch), Mod::ALT | Mod::CONTROL, TermMode::default()),
            ch.to_string().into_bytes()
        );
    }
}

#[test]
fn control_meta_and_editing_keys_follow_the_legacy_terminal() {
    let mode = TermMode::default();
    for (ch, expected) in [
        (' ', 0),
        ('c', 3),
        ('D', 4),
        ('[', 27),
        ('/', 31),
        ('?', 127),
    ] {
        assert_eq!(press(Char(ch), Mod::CONTROL, mode), [expected]);
    }
    assert_eq!(press(Char('f'), Mod::ALT | Mod::CONTROL, mode), b"\x1b\x06");
    assert_eq!(press(Char('你'), Mod::ALT, mode), "\x1b你".as_bytes());
    assert_eq!(press(Backspace, Mod::NONE, mode), b"\x7f");
    assert_eq!(press(Backspace, Mod::CONTROL, mode), b"\x08");
    assert_eq!(press(Enter, Mod::ALT, mode), b"\x1b\r");
    assert_eq!(press(Tab, Mod::SHIFT, mode), b"\x1b[Z");
    assert_eq!(press(BackTab, Mod::NONE, mode), b"\x1b[Z");
    assert_eq!(press(Esc, Mod::NONE, mode), b"\x1b");
}

#[test]
fn arrows_navigation_and_function_keys_follow_modes() {
    let app = TermMode::APP_CURSOR;
    assert_eq!(press(Up, Mod::NONE, app), b"\x1bOA");
    assert_eq!(press(Up, Mod::NONE, TermMode::default()), b"\x1b[A");
    assert_eq!(press(End, Mod::NONE, app), b"\x1bOF");
    assert_eq!(press(Left, Mod::CONTROL, app), b"\x1b[1;5D");
    assert_eq!(press(PageDown, Mod::ALT | Mod::SHIFT, app), b"\x1b[6;4~");
    assert_eq!(press(Delete, Mod::NONE, app), b"\x1b[3~");
    for (i, expected) in [
        "OP", "OQ", "OR", "OS", "[15~", "[17~", "[18~", "[19~", "[20~", "[21~", "[23~", "[24~",
    ]
    .iter()
    .enumerate()
    {
        assert_eq!(
            press(F(i as u8 + 1), Mod::NONE, app),
            format!("\x1b{expected}").as_bytes()
        );
    }
    assert_eq!(press(F(1), Mod::ALT, app), b"\x1b[1;3P");
    assert_eq!(press(F(12), Mod::SHIFT, app), b"\x1b[24;2~");
}

#[test]
fn kitty_separates_line_break_from_submit_and_reports_only_subscribed_events() {
    let mode = TermMode::DISAMBIGUATE_ESC_CODES | TermMode::REPORT_EVENT_TYPES;
    assert_eq!(press(Enter, Mod::NONE, mode), b"\r");
    assert_eq!(press(Enter, Mod::SHIFT, mode), b"\x1b[13;2u");
    assert_eq!(press(Esc, Mod::NONE, mode), b"\x1b[27u");
    assert_eq!(press(Char('c'), Mod::CONTROL, mode), b"\x1b[99;5u");
    let mut key = KeyEvent::new_with_kind(Up, Mod::NONE, KeyEventKind::Repeat);
    assert_eq!(key_bytes(key, mode).unwrap(), b"\x1b[1;1:2A");
    key.kind = KeyEventKind::Release;
    assert_eq!(key_bytes(key, mode).unwrap(), b"\x1b[1;1:3A");
    key.code = Enter;
    assert_eq!(key_bytes(key, mode), None);
    assert_eq!(
        key_bytes(
            KeyEvent {
                modifiers: Mod::SHIFT,
                ..key
            },
            mode
        ),
        None
    );
    let all = mode | TermMode::REPORT_ALL_KEYS_AS_ESC | TermMode::REPORT_ASSOCIATED_TEXT;
    assert_eq!(key_bytes(key, all).unwrap(), b"\x1b[13;1:3u");
    assert_eq!(
        press(Char('A'), Mod::SHIFT, all | TermMode::REPORT_ALTERNATE_KEYS),
        b"\x1b[97:65;2;65u"
    );
}

#[test]
fn keypad_respects_the_child_protocol() {
    let mut key = KeyEvent::from(Char('9'));
    key.state = KeyEventState::KEYPAD;
    assert_eq!(key_bytes(key, TermMode::default()).unwrap(), b"9");
    assert_eq!(key_bytes(key, TermMode::APP_KEYPAD).unwrap(), b"\x1bOy");
    assert_eq!(
        key_bytes(key, TermMode::REPORT_ALL_KEYS_AS_ESC).unwrap(),
        b"\x1b[57408u"
    );
    key.code = Enter;
    assert_eq!(key_bytes(key, TermMode::APP_KEYPAD).unwrap(), b"\x1bOM");
    assert_eq!(
        key_bytes(key, TermMode::DISAMBIGUATE_ESC_CODES).unwrap(),
        b"\x1b[57414u"
    );
}

#[test]
fn paste_normalizes_line_endings_and_cannot_inject_escape_or_control_keys() {
    let text = "中\r\n文\n\t👩‍💻\re\u{301}";
    assert_eq!(
        paste_bytes(text, TermMode::default()),
        "中\r文\r\t👩‍💻\re\u{301}".as_bytes()
    );
    let mode = TermMode::BRACKETED_PASTE;
    assert_eq!(
        paste_bytes(text, mode),
        "\x1b[200~中\n文\n\t👩‍💻\ne\u{301}\x1b[201~".as_bytes()
    );
    let mixed = "a\x1b[201~b\u{009b}201~c\0\x03\x7f";
    assert_eq!(paste_bytes(mixed, mode), b"\x1b[200~a[201~b201~c\x1b[201~");
    assert_eq!(paste_bytes(mixed, TermMode::NONE), b"a[201~b201~c");
}

fn mouse(kind: MouseEventKind, column: u16, row: u16) -> MouseEvent {
    MouseEvent {
        kind,
        column,
        row,
        modifiers: Mod::NONE,
    }
}

#[test]
fn sgr_mouse_tracks_requested_buttons_and_uses_one_based_coordinates() {
    let click = TermMode::MOUSE_REPORT_CLICK | TermMode::SGR_MOUSE;
    let drag = TermMode::MOUSE_DRAG | TermMode::SGR_MOUSE;
    let motion = TermMode::MOUSE_MOTION | TermMode::SGR_MOUSE;
    assert_eq!(
        mouse_bytes(mouse(Press(Primary), 0, 0), TermMode::NONE),
        None
    );
    assert_eq!(
        mouse_bytes(mouse(Press(Primary), 0, 0), click).unwrap(),
        b"\x1b[<0;1;1M"
    );
    let mut up = mouse(Release(Secondary), 300, 5);
    up.modifiers = Mod::CONTROL | Mod::SHIFT;
    assert_eq!(mouse_bytes(up, click).unwrap(), b"\x1b[<22;301;6m");
    let held = mouse(Drag(Secondary), 3, 9);
    assert_eq!(mouse_bytes(held, click), None);
    assert_eq!(mouse_bytes(held, drag).unwrap(), b"\x1b[<34;4;10M");
    let moved = mouse(Moved, 4, 5);
    assert_eq!(mouse_bytes(moved, drag), None);
    assert_eq!(mouse_bytes(moved, motion).unwrap(), b"\x1b[<35;5;6M");
}

#[test]
fn legacy_mouse_coordinates_do_not_wrap() {
    let legacy = TermMode::MOUSE_REPORT_CLICK;
    assert_eq!(
        mouse_bytes(mouse(Release(Secondary), 222, 0), legacy).unwrap(),
        b"\x1b[M#\xff!"
    );
    assert_eq!(mouse_bytes(mouse(Press(Primary), 223, 0), legacy), None);
    let utf8 = legacy | TermMode::UTF8_MOUSE;
    assert_eq!(
        mouse_bytes(mouse(Press(Primary), 223, 0), utf8).unwrap(),
        "\x1b[M \u{100}!".as_bytes()
    );
    assert_eq!(mouse_bytes(mouse(Press(Primary), 2015, 0), utf8), None);
}

#[test]
fn untracked_wheel_is_local_except_for_alternate_scroll() {
    let wheel = mouse(ScrollDown, 0, 0);
    let alternate = TermMode::ALT_SCREEN | TermMode::ALTERNATE_SCROLL;
    assert_eq!(mouse_bytes(wheel, TermMode::default()), None);
    assert_eq!(mouse_bytes(wheel, TermMode::ALT_SCREEN), None);
    assert_eq!(mouse_bytes(wheel, alternate).unwrap(), b"\x1b[B");
    assert_eq!(
        mouse_bytes(wheel, alternate | TermMode::APP_CURSOR).unwrap(),
        b"\x1bOB"
    );
    let tracked = alternate | TermMode::MOUSE_DRAG | TermMode::SGR_MOUSE;
    assert_eq!(mouse_bytes(wheel, tracked).unwrap(), b"\x1b[<65;1;1M");
}
