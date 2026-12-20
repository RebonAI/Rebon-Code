use std::time::Duration;

use super::*;

#[test]
fn arbitrary_read_boundaries_preserve_unicode_and_erase_previous_frames() {
    let bytes = "旧的提问?\r\x1b[2K  \x1b[36m你好 e\u{301} 🙂\x1b[0m".as_bytes();
    for split in 0..=bytes.len() {
        let mut screen = Screen::new(30, 2);
        screen.feed(&bytes[..split]);
        screen.feed(&bytes[split..]);
        assert_eq!(screen.lines(), ["  你好 e\u{301} 🙂", ""], "split {split}");
    }
}

#[test]
fn alternate_buffer_and_key_modes_follow_the_program() {
    let mut screen = Screen::new(30, 3);
    screen.feed(b"original\x1b[?1049h\x1b[H\x1b[?2004h\x1b[?1h\x1b[>1unested");
    assert_eq!(screen.lines()[0], "nested");
    assert!(screen.modes().contains(
        TermMode::ALT_SCREEN
            | TermMode::BRACKETED_PASTE
            | TermMode::APP_CURSOR
            | TermMode::DISAMBIGUATE_ESC_CODES
    ));
    screen.feed(b"\x1b[?1049l");
    assert!(!screen.modes().contains(TermMode::ALT_SCREEN));
    assert_eq!(screen.lines()[0], "original");
}

#[test]
fn looking_at_history_never_replays_a_stale_prompt_to_the_detector() {
    let mut screen = Screen::new(24, 2);
    screen.feed(b"Allow? [y/N]\r\nworking\r\ncomplete");
    screen.scroll(i32::MAX);
    assert!(screen.offset() > 0);
    assert_eq!(screen.lines(), ["working", "complete"]);
    screen.feed(b"\r\nnext");
    assert_eq!(screen.lines(), ["complete", "next"]);
    screen.scroll(0);
    assert_eq!(screen.offset(), 0);
    screen.resize(0, 0);
    assert_eq!(screen.size(), (2, 1));
    screen.feed("树".as_bytes());
    assert_eq!(screen.lines().len(), 1);
}

#[test]
fn concealed_text_and_osc_clipboard_are_not_exposed() {
    let mut screen = Screen::new(40, 2);
    screen.feed(b"\x1b[8msecret\x1b[28mvisible\x1b]52;c;?\x07");
    assert_eq!(screen.lines()[0], "      visible");
    assert!(screen.take_replies().is_empty());
    assert!(!screen.take_alert());
}

#[test]
fn terminal_queries_return_in_order_and_use_the_latest_dimensions() {
    let mut screen = Screen::new(1, 1);
    screen.resize(44, 8);
    screen.feed(b"\x1b[5n\x1b[2;4H\x1b[6n\x1b[18t\x1b[14t\x1b]11;?\x07");
    assert_eq!(
        screen.take_replies(),
        b"\x1b[0n\x1b[2;4R\x1b[8;8;44t\x1b[4;128;352t\x1b]11;rgb:0000/0000/0000\x07"
    );
    screen.feed(b"\x1b]4;33;#123456\x07\x1b]4;33;?\x1b\\");
    assert_eq!(screen.take_replies(), b"\x1b]4;33;rgb:1212/3434/5656\x1b\\");
    assert!(screen.take_replies().is_empty());
    assert!(!screen.take_alert());
}

#[test]
fn notifications_are_independent_of_utf8_and_osc_terminator_boundaries() {
    let mut screen = Screen::new(48, 5);
    for signal in [
        "\x07",
        "\x1b]9;请确认\x07",
        "\x1b]777;notify;Codex;Needs input\x1b\\",
        "\x1b]99;i=1;Question\x1b\\",
    ] {
        for byte in signal.as_bytes() {
            screen.feed(std::slice::from_ref(byte));
        }
        assert!(screen.take_alert(), "{signal:?}");
        assert!(!screen.take_alert());
    }
    screen.feed(b"\x1b]0;title\x07\x1b]9;4;1;89\x07\x1b]777;other;text\x07\x1b]99;p=close;id\x07");
    assert!(!screen.take_alert());
}

#[test]
fn synchronized_updates_are_atomic_and_cannot_freeze_on_exit() {
    let mut screen = Screen::new(40, 2);
    screen.feed(b"before\r\x1b[?2026h\x1b[2Kafter");
    assert!(screen.is_synchronizing());
    assert_eq!(screen.lines()[0], "before");
    screen.feed(b"\x1b[?2026l");
    assert!(!screen.is_synchronizing());
    assert_eq!(screen.lines()[0], "after");
    screen.feed(b"\x1b[?2026h!");
    assert!(screen.flush_sync(Instant::now() + Duration::from_secs(5), false));
    assert_eq!(screen.lines()[0], "after!");
    screen.feed(b"\x1b[?2026h?");
    assert!(screen.flush_sync(Instant::now(), true));
    assert_eq!(screen.lines()[0], "after!?");
}
