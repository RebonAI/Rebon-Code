use rebon_permission_relay::attention::{answer, pending};

use super::*;

fn sample() -> (Observer, Screen, Instant) {
    let mut screen = Screen::new(78, 12);
    screen.feed("Apply the change to 中文.txt? [y/N] ".as_bytes());
    (
        Observer::new("session-a".into(), "Test".into(), false),
        screen,
        Instant::now(),
    )
}

#[test]
fn stable_question_is_published_once_and_rechecked_before_any_write() {
    let (mut observer, mut screen, now) = sample();
    let dir = tempfile::tempdir().unwrap();
    let inbox = dir.path();
    let next = now + SETTLE;
    observer.tick(&screen, true, false, Some(inbox), now);
    assert!(pending(inbox).is_empty());
    observer.tick(&screen, true, false, Some(inbox), next);
    let notices = pending(inbox);
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].options, ["Yes", "No"]);
    assert_eq!(observer.status(), Status::NeedsInput(Kind::Confirm));
    observer.tick(&screen, true, false, Some(inbox), next + SAMPLE);
    assert_eq!(pending(inbox), notices);
    answer(inbox, &notices[0], 1).unwrap();
    let (expected, idx, notice_id) = observer
        .tick(&screen, false, false, Some(inbox), next + 2 * SAMPLE)
        .unwrap();
    assert_eq!(notice_id, notices[0].id);
    assert!(pending(inbox).is_empty());
    assert_eq!(verified_reply(&screen, &expected, idx).unwrap(), b"n\r");
    assert!(verified_reply(&screen, &expected, 10).is_none());
    screen.feed(b"\r\x1b[2KAnother action? [y/N]");
    assert!(verified_reply(&screen, &expected, idx).is_none());
}

#[test]
fn local_input_withdraws_even_a_queued_answer_and_suppresses_echo() {
    let (mut observer, screen, now) = sample();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path();
    observer.tick(&screen, true, false, Some(path), now);
    observer.tick(&screen, false, false, Some(path), now + SETTLE);
    let notice = pending(path).pop().unwrap();
    answer(path, &notice, 0).unwrap();
    observer.on_input(b"n\r", now + SETTLE);
    assert!(observer
        .tick(&screen, true, false, Some(path), now + SETTLE * 2)
        .is_none());
    assert!(pending(path).is_empty());
    assert!(answer(path, &notice, 0).is_err());
}

#[test]
fn a_second_identical_question_on_a_new_line_requires_a_new_choice() {
    let (mut observer, mut screen, now) = sample();
    let dir = tempfile::tempdir().unwrap();
    let inbox = dir.path();
    observer.tick(&screen, true, false, Some(inbox), now);
    observer.tick(&screen, false, false, Some(inbox), now + SETTLE);
    let old = pending(inbox).pop().unwrap();
    observer.on_input(b"n\r", now + SETTLE);
    screen.feed("n\r\nApply the change to 中文.txt? [y/N] ".as_bytes());
    observer.tick(&screen, true, false, Some(inbox), now + 2 * SETTLE);
    observer.tick(&screen, false, false, Some(inbox), now + 3 * SETTLE);
    let fresh = pending(inbox).pop().unwrap();
    assert_eq!(old.text, fresh.text);
    assert_ne!(old.id, fresh.id);
    assert!(answer(inbox, &old, 0).is_err());
}

#[test]
fn no_default_answer_for_a_stall_bell_or_an_idle_composer() {
    let (mut observer, _, now) = sample();
    let mut screen = Screen::new(50, 6);
    screen.feed("› ".as_bytes());
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path();
    observer.tick(&screen, true, false, Some(path), now);
    observer.tick(&screen, false, false, Some(path), now + STALLED);
    assert!(
        pending(path).is_empty(),
        "a fresh composer is not a stalled task"
    );
    observer.on_input(b"run\r", now + STALLED);
    observer.tick(&screen, false, false, Some(path), now + STALLED * 2);
    observer.tick(
        &screen,
        false,
        false,
        Some(path),
        now + STALLED * 2 + IDLE_SETTLE,
    );
    let item = pending(path).pop().unwrap();
    assert_eq!(item.kind, Kind::Waiting);
    assert!(item.options.is_empty());
    observer.on_input(b"x", now + STALLED * 3);
    screen.feed(b"\r\x1b[2KCheck the terminal");
    observer.tick(&screen, false, true, Some(path), now + STALLED * 3);
    observer.tick(
        &screen,
        false,
        false,
        Some(path),
        now + STALLED * 3 + IDLE_SETTLE,
    );
    assert_eq!(pending(path).len(), 1);
    drop(observer);
    assert!(pending(path).is_empty());
}

#[test]
fn codex_completion_is_idle_not_a_second_request_even_after_a_bell_or_long_pause() {
    use rebon_permission_relay::attention::live_sessions;
    let (mut observer, mut screen, now) = sample();
    let dir = tempfile::tempdir().unwrap();
    let inbox = dir.path();
    observer.tick(&screen, true, false, Some(inbox), now);
    observer.tick(&screen, false, false, Some(inbox), now + SETTLE);
    assert_eq!(pending(inbox).len(), 1);
    observer.on_input(b"\r", now + SETTLE);
    screen.feed("\x1b[2J\x1b[HWorking (esc to interrupt)\r\n› Ask Codex to do anything".as_bytes());
    observer.tick(&screen, true, false, Some(inbox), now + 2 * SETTLE);
    assert_eq!(observer.status(), Status::Working);
    screen.feed("\x1b[2J\x1b[H• VERIFIED 已核验\r\n\r\n› Ask Codex to do anything\r\n\r\n  local\r\n  ← for agents · ? for shortcuts".as_bytes());
    let finish = now + 3 * SETTLE;
    observer.tick(&screen, true, true, Some(inbox), finish);
    assert_ne!(observer.status(), Status::Idle, "ignore brief redraws");
    for delay in [IDLE_SETTLE, STALLED, 2 * STALLED] {
        observer.tick(
            &screen,
            delay == STALLED,
            false,
            Some(inbox),
            finish + delay,
        );
        observer.sync_registration(Some(inbox), inbox, finish + delay);
        assert_eq!(observer.status(), Status::Idle);
        assert!(observer.question().is_none());
        assert!(pending(inbox).is_empty());
        assert_eq!(live_sessions(inbox)[0].status, LiveStatus::Idle);
    }
    observer.on_input(b"next\r", finish + 3 * STALLED);
    assert_ne!(observer.status(), Status::Idle);
}

#[test]
fn a_real_followup_above_the_idle_composer_still_needs_an_answer() {
    let (mut observer, mut screen, now) = sample();
    let dir = tempfile::tempdir().unwrap();
    let path = Some(dir.path());
    observer.on_input(b"run\r", now);
    screen.feed(
        "\x1b[2J\x1b[H• 你想用哪个项目？\r\n\r\n› Ask Codex to do anything\r\n  ? for shortcuts"
            .as_bytes(),
    );
    observer.tick(&screen, true, true, path, now);
    observer.tick(&screen, false, false, path, now + IDLE_SETTLE);
    assert_eq!(observer.status(), Status::NeedsInput(Kind::Question));
    assert!(pending(dir.path())[0].text.contains("哪个项目"));
}

#[test]
fn never_answer_a_synchronized_partial_screen_or_a_different_selection() {
    let (_, mut screen, _) = sample();
    let p = detect::detect(&screen.lines()).unwrap();
    screen.feed(b"\x1b[?2026h\r\x1b[2K");
    assert!(verified_reply(&screen, &p, 0).is_none());
    screen.feed(b"\x1b[?2026l");
    assert!(verified_reply(&screen, &p, 0).is_none());
    screen.feed("Apply patch?\r\n› 1. Yes\r\n  2. No\r\nPress enter to confirm".as_bytes());
    let p = detect::detect(&screen.lines()).unwrap();
    assert_eq!(verified_reply(&screen, &p, 1).unwrap(), b"\x1b[B\r");
    screen.feed("\x1b[2;1H  1. Yes\x1b[3;1H› 2. No".as_bytes());
    assert_eq!(verified_reply(&screen, &p, 1).unwrap(), b"\r");
    screen.feed(b"\x1b[3;1H\x1b[2K  2. Always");
    assert!(verified_reply(&screen, &p, 1).is_none());
}

#[test]
fn native_child_only_shows_local_badge() {
    let (_, screen, _) = sample();
    let mut observer = Observer::new("s".into(), "Rebon".into(), true);
    let now = Instant::now();
    let dir = tempfile::tempdir().unwrap();
    observer.tick(&screen, true, false, Some(dir.path()), now);
    observer.tick(&screen, false, false, Some(dir.path()), now + SETTLE);
    assert!(observer.question().is_some());
    assert!(pending(dir.path()).is_empty());
}

#[test]
fn wrapped_paths_are_part_of_the_request_identity_and_partial_rows_are_read_only() {
    let mut first = Screen::new(14, 6);
    first.feed(b"Write /work/a/settings.json? [y/N]");
    let full = first.logical_lines();
    assert_eq!(full[0], "Write /work/a/settings.json? [y/N]");
    let question = current_prompt(&first, &full).unwrap();
    assert_eq!(verified_reply(&first, &question, 0).unwrap(), b"y\r");
    let mut next = Screen::new(14, 6);
    next.feed(b"Write /work/b/settings.json? [y/N]");
    assert!(verified_reply(&next, &question, 0).is_none());
    let mut cut = Screen::new(14, 2);
    cut.feed(b"Write /work/b/settings.json? [y/N]");
    assert!(cut.first_row_is_partial());
    assert!(current_prompt(&cut, &cut.logical_lines())
        .unwrap()
        .options
        .is_empty());
}

#[test]
fn navigation_and_resize_preserve_ticket_but_use_the_current_cursor() {
    let mut observer = Observer::new("session-b".into(), "Test".into(), false);
    let now = Instant::now();
    let mut screen = Screen::new(55, 7);
    screen.feed("Apply patch?\r\n› 1. Yes\r\n  2. No\r\nPress enter to confirm".as_bytes());
    let dir = tempfile::tempdir().unwrap();
    let inbox = dir.path();
    observer.tick(&screen, true, false, Some(inbox), now);
    observer.tick(&screen, false, false, Some(inbox), now + SETTLE);
    let requests = pending(inbox);
    assert_eq!(requests.len(), 1);
    observer.recheck(now + SETTLE);
    screen.feed("\x1b[2;1H  1. Yes\x1b[3;1H› 2. No".as_bytes());
    screen.resize(61, 7);
    observer.tick(&screen, true, false, Some(inbox), now + 2 * SETTLE);
    assert_eq!(pending(inbox), requests);
    answer(inbox, &requests[0], 0).unwrap();
    let (p, index, _) = observer
        .tick(&screen, false, false, Some(inbox), now + 3 * SETTLE)
        .unwrap();
    assert_eq!(verified_reply(&screen, &p, index).unwrap(), b"\x1b[A\r");
}

#[test]
fn ordinary_output_after_a_bell_clears_the_notice() {
    let mut observer = Observer::new("s".into(), "a".into(), false);
    let mut screen = Screen::new(60, 5);
    let now = Instant::now();
    observer.tick(&screen, true, true, None, now);
    observer.tick(&screen, false, false, None, now + IDLE_SETTLE);
    assert_eq!(observer.status(), Status::NeedsInput(Kind::Waiting));
    screen.feed(b"complete");
    observer.tick(&screen, true, false, None, now + IDLE_SETTLE + SAMPLE);
    assert_eq!(observer.status(), Status::Running);
}

#[test]
fn a_quiet_interactive_shell_is_not_a_stalled_agent() {
    let mut observer = Observer::new("s".into(), "pwsh".into(), false);
    let mut screen = Screen::new(60, 5);
    let now = Instant::now();
    observer.on_input(b"pwd\r", now);
    screen.feed(b"PS C:\\work>");
    observer.tick(&screen, true, false, None, now);
    observer.tick(&screen, false, false, None, now + STALLED);
    observer.tick(&screen, false, false, None, now + STALLED + IDLE_SETTLE);
    assert_eq!(observer.status(), Status::Running);
    screen.feed(b"\r\nSave log? [y/N]");
    observer.tick(&screen, true, false, None, now + 2 * STALLED);
    observer.tick(&screen, false, false, None, now + 2 * STALLED + SETTLE);
    assert_eq!(observer.status(), Status::NeedsInput(Kind::Confirm));
}
