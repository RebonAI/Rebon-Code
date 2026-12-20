//! ── Batched Windows console input for pasted runs ────────────────
//!
//! On Windows there is no bracketed paste: conhost delivers a paste as
//! ordinary console input records, two per pasted character (key-down
//! and key-up). crossterm's Windows event source reads *one* record per
//! call — `WaitForSingleObject` + `GetNumberOfConsoleInputEvents` +
//! `ReadConsoleInputW` per record — and every one of those console APIs
//! is an IPC round trip to the console host process.
//!
//! Measured against a console stuffed with a synthetic paste (15 000
//! characters = 30 000 records):
//!
//! | read strategy                          | total    | per record |
//! |----------------------------------------|----------|------------|
//! | `event::poll(0)` + `event::read()`     | 1800 ms  | 60.0 us    |
//! | `ReadConsoleInputW` over the whole run |  7.7 ms  |  0.26 us   |
//!
//! And end to end, timing how long the real TUI takes to empty its
//! console queue after a paste lands in it — which is exactly the freeze
//! the user sees:
//!
//! | paste          | one record at a time | batched |
//! |----------------|----------------------|---------|
//! | 2 000 chars    |   249 ms             |  16 ms  |
//! | 12 000 chars   |  1448 ms             |  27 ms  |
//!
//! A few hundred pasted lines is the second row: over a second of frozen
//! prompt, scaling with the size of the paste, which is the "paste hangs for
//! a moment before it finishes" report. The buffer bookkeeping itself is
//! trivial —
//! essentially all of it is console round trips.
//!
//! So: consume the pasted run in one `ReadConsoleInputW`.
//!
//! ## Staying byte-identical to crossterm
//!
//! The risk in reading the queue ourselves is producing events that
//! differ from what crossterm would have produced. Two rules contain it:
//!
//! 1. **Peek before consuming.** `PeekConsoleInputW` is non-destructive,
//!    so we classify first and consume only the longest *prefix* of
//!    records we can translate with certainty. The first record we are
//!    not sure about ends the batch and stays in the queue for crossterm
//!    to read normally. Ordering is preserved because we always take a
//!    prefix and never leave anything of our own behind.
//! 2. **A deliberately narrow alphabet.** [`paste_run_event`] accepts
//!    only what a paste is made of — plain characters, Enter, Tab, with
//!    no Ctrl/Alt — and mirrors `crossterm::event::sys::windows::parse`
//!    for exactly those. Everything else (control codes needing a
//!    keyboard-layout lookup, surrogate halves, Alt codes, function and
//!    navigation keys, mouse, resize, focus) is left to crossterm.
//!    The nested terminal's [TerminalInput] additionally joins UTF-16
//!    surrogate pairs and ConPTY's synthetic Alt-code records.
//!
//! ## Where the batch goes
//!
//! Events land in the runner's existing `stashed_events` queue, which
//! every drain and the outer loop already drain before touching the
//! terminal. The main runner keeps no private batch here. Only the nested
//! terminal reader retains a high surrogate until its matching code unit.
//!
//! One documented seam: crossterm clears its internal surrogate buffer
//! whenever it parses a valid key event, and records we consume never
//! reach it. A *lone, unpaired* high surrogate sitting in that buffer
//! from before a batch could therefore pair with the next surrogate
//! instead of being discarded. Conhost emits surrogates in pairs and we
//! stop the batch at every surrogate record, so this needs malformed
//! console input to bite.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::io;
use std::mem;
use std::sync::OnceLock;
use std::time::Duration;

use ratatui::crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

use crossterm_winapi::Handle;
use winapi::um::consoleapi::{GetNumberOfConsoleInputEvents, ReadConsoleInputW};
use winapi::um::wincon::{
    PeekConsoleInputW, INPUT_RECORD, KEY_EVENT, KEY_EVENT_RECORD, LEFT_ALT_PRESSED,
    LEFT_CTRL_PRESSED, RIGHT_ALT_PRESSED, RIGHT_CTRL_PRESSED, SHIFT_PRESSED,
};
use winapi::um::winuser::{
    VK_BACK, VK_CONTROL, VK_DELETE, VK_DOWN, VK_END, VK_ESCAPE, VK_F1, VK_F24, VK_HOME, VK_INSERT,
    VK_LEFT, VK_MENU, VK_NEXT, VK_NUMPAD0, VK_NUMPAD9, VK_PRIOR, VK_RETURN, VK_RIGHT, VK_SHIFT,
    VK_TAB, VK_UP,
};
use windows_sys::Win32::Foundation::{WAIT_FAILED, WAIT_TIMEOUT};
use windows_sys::Win32::System::Threading::WaitForSingleObject;

/// Don't bother batching below this many queued records. Ordinary
/// typing never queues more than a couple of records (one key-down plus
/// its key-up), so this keeps every non-paste keystroke on crossterm's
/// well-worn path and confines the fast path to actual bursts. Eight
/// pasted characters is far below the burst detector's own threshold.
const MIN_BATCH_RECORDS: u32 = 16;

/// Upper bound on records consumed per call, so a huge paste is handed
/// over in slices instead of one enormous allocation. The drain loops
/// call back in as soon as the stash empties, so a bigger paste just
/// takes a few more batches.
const MAX_BATCH_RECORDS: usize = 8192;

/// Probes to skip after one comes back empty.
///
/// Asking whether a batch is available costs a console round trip of its
/// own — 16 us here, against 20 us for the single-record read it is
/// trying to replace. The drain loops ask once per event, so a stream
/// that never batches (conpty handing a split paste over a few records
/// at a time) would pay that probe on every event and come out *slower*
/// than before. Backing off after a miss amortises it to noise, and the
/// cost of backing off is only that a burst arriving right afterwards
/// waits a handful of events before batching.
const PROBES_SKIPPED_AFTER_MISS: u32 = 8;

thread_local! {
    /// `Handle::current_in_handle()` opens `CONIN$` with `CreateFileW`
    /// on every call; the event loop is single-threaded, so cache it.
    /// `None` means "opening it failed once" — see [`with_conin`].
    static CONIN: RefCell<Option<Option<Handle>>> = const { RefCell::new(None) };

    /// Remaining probes to skip after a miss. See
    /// [`PROBES_SKIPPED_AFTER_MISS`].
    static SKIP_PROBES: Cell<u32> = const { Cell::new(0) };
}

/// Returns true when this probe should be skipped outright, spending no
/// console call at all.
fn probe_backoff_active() -> bool {
    SKIP_PROBES.with(|skip| {
        let remaining = skip.get();
        if remaining == 0 {
            return false;
        }
        skip.set(remaining - 1);
        true
    })
}

fn note_probe_missed() {
    SKIP_PROBES.with(|skip| skip.set(PROBES_SKIPPED_AFTER_MISS));
}

fn note_probe_hit() {
    SKIP_PROBES.with(|skip| skip.set(0));
}

/// `REBON_PASTE_BATCH=0` puts every read back on crossterm's path.
///
/// Console behaviour varies more than the API suggests — conhost,
/// Windows Terminal, a conpty inside another editor — so keep one way to
/// take this out of the picture without a rebuild, both as an escape
/// hatch and to A/B the same binary.
fn batching_disabled() -> bool {
    static DISABLED: OnceLock<bool> = OnceLock::new();
    *DISABLED
        .get_or_init(|| std::env::var_os("REBON_PASTE_BATCH").is_some_and(|value| value == "0"))
}

/// Run `f` with the cached `CONIN$` handle. Returns `None` when the
/// process has no console input buffer to open (redirected stdin, a
/// detached process), in which case the caller falls back to crossterm —
/// which will fail the same way it does today, at its own call site.
fn with_conin<T>(f: impl FnOnce(&Handle) -> T) -> Option<T> {
    CONIN.with(|cell| {
        let mut slot = cell.borrow_mut();
        let handle = slot.get_or_insert_with(|| Handle::current_in_handle().ok());
        handle.as_ref().map(f)
    })
}

/// Number of records waiting in the console input queue.
fn queued_records(handle: &Handle) -> io::Result<u32> {
    let mut count: u32 = 0;
    let ok = unsafe { GetNumberOfConsoleInputEvents(**handle, &mut count) };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(count)
}

/// Non-destructive look at the head of the queue.
fn peek_records(handle: &Handle, buffer: &mut [INPUT_RECORD]) -> io::Result<usize> {
    let mut read: u32 = 0;
    let ok = unsafe {
        PeekConsoleInputW(
            **handle,
            buffer.as_mut_ptr(),
            buffer.len() as u32,
            &mut read,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(read as usize)
}

/// Consume exactly `count` records. Safe to call without blocking only
/// because a peek just confirmed at least that many are queued and
/// nothing else in the process reads `CONIN$`.
fn consume_records(handle: &Handle, buffer: &mut [INPUT_RECORD]) -> io::Result<usize> {
    let mut read: u32 = 0;
    let ok = unsafe {
        ReadConsoleInputW(
            **handle,
            buffer.as_mut_ptr(),
            buffer.len() as u32,
            &mut read,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(read as usize)
}

/// Virtual key codes crossterm maps to something other than a plain
/// character. Any of them ends the batch: either the key is not paste
/// content at all, or reproducing crossterm's mapping would mean
/// duplicating its keyboard-layout lookup.
fn is_reserved_virtual_key(vk: i32) -> bool {
    matches!(vk, VK_SHIFT | VK_CONTROL | VK_MENU | VK_BACK | VK_ESCAPE)
        || matches!(
            vk,
            VK_LEFT | VK_UP | VK_RIGHT | VK_DOWN | VK_PRIOR | VK_NEXT | VK_HOME | VK_END
        )
        || matches!(vk, VK_DELETE | VK_INSERT)
        || (VK_F1..=VK_F24).contains(&vk)
}

/// What a batch should do with one console record.
#[derive(Debug, PartialEq)]
enum RecordOutcome {
    /// The event crossterm would have produced.
    Emit(Event),
    /// crossterm consumes this record and produces nothing. Consuming it
    /// silently is what keeps the batch going; stopping here instead is
    /// what made batching useless on real text (see [`paste_run_event`]).
    Skip,
    /// Not ours to translate — leave it, and everything after it, queued.
    Stop,
}

/// Translate one console record into the event crossterm would produce.
///
/// The accepted alphabet is exactly what a pasted run contains: plain
/// characters, Enter, and Tab, none of them carrying Ctrl or Alt. For
/// those, crossterm's parser reduces to: modifiers from the control-key
/// state (Shift only, once Ctrl/Alt are excluded), `KeyCode` from the
/// virtual key code, kind from the key-down flag, and `KeyEventState`
/// left at `NONE` — which is what this reproduces.
///
/// The one record that produces *nothing* and must still not end the
/// batch is the standalone Shift key. Pasting `:` or `{` or `(` makes
/// conhost synthesize a `VK_SHIFT` press around the character, so a rule
/// that stops at every untranslatable record stops at every shifted
/// character — on a page of JSON that is roughly a quarter of the text,
/// and it leaves runs averaging eight records where the batch needs
/// sixteen. Measured on a 1 019-line paste: stopping there covers 57% of
/// records in runs of mean length 8.5; skipping it covers 99.9% in runs
/// of mean length 4 226. crossterm maps `VK_SHIFT` (and `VK_CONTROL`,
/// which never reaches here because the control-key-state check above
/// already rejects it) to `None` — it consumes the record and emits no
/// event, which is exactly what `Skip` does.
fn paste_run_event(record: &KEY_EVENT_RECORD) -> RecordOutcome {
    let control_key_state = record.dwControlKeyState;

    // Alt is crossterm's Alt-code path — a key-up carrying the composed
    // character, reconstructed across several records — so every record
    // announcing Alt is left whole for crossterm.
    if control_key_state & (LEFT_ALT_PRESSED | RIGHT_ALT_PRESSED) != 0 {
        return RecordOutcome::Stop;
    }

    let vk = record.wVirtualKeyCode as i32;

    // A modifier's own press/release. crossterm emits nothing for either,
    // whatever else is held, and the state they announce is already set
    // on every record that follows — so dropping them changes no event we
    // produce, while stopping at them would end the batch at every
    // shifted character.
    if vk == VK_SHIFT || vk == VK_CONTROL {
        return RecordOutcome::Skip;
    }

    let shift = control_key_state & SHIFT_PRESSED != 0;
    let ctrl = control_key_state & (LEFT_CTRL_PRESSED | RIGHT_CTRL_PRESSED) != 0;
    let mut modifiers = KeyModifiers::NONE;
    if shift {
        modifiers |= KeyModifiers::SHIFT;
    }
    if ctrl {
        modifiers |= KeyModifiers::CONTROL;
    }

    let code = if vk == VK_RETURN {
        // Ctrl is deliberately allowed here. conhost delivers a pasted
        // `\n` as Ctrl+Enter, so refusing Ctrl outright ended the batch
        // once per pasted line — a 1 019-line paste broke into 1 019
        // fragments, each too short to batch. crossterm maps `VK_RETURN`
        // to `Enter` unconditionally, modifiers and character ignored,
        // so reproducing it needs no layout lookup.
        KeyCode::Enter
    } else if vk == VK_TAB {
        // Shift+Tab is `BackTab` and is navigation, not paste content.
        if shift {
            return RecordOutcome::Stop;
        }
        KeyCode::Tab
    } else if is_reserved_virtual_key(vk) {
        return RecordOutcome::Stop;
    } else {
        // Ctrl with an ordinary key is a shortcut, and crossterm resolves
        // its character through a `ToUnicodeEx` keyboard-layout lookup.
        // Only the two virtual keys above are decided without one.
        if ctrl {
            return RecordOutcome::Stop;
        }
        // `u_char` is a UTF-16 code unit. Control codes (0x00..=0x1f)
        // send crossterm through a `ToUnicodeEx` keyboard-layout lookup,
        // and surrogate halves need its cross-record pairing buffer;
        // hand both back.
        let unit = unsafe { *record.uChar.UnicodeChar() };
        match unit {
            0x0020..=0xD7FF | 0xE000..=0xFFFF => match char::from_u32(u32::from(unit)) {
                Some(ch) => KeyCode::Char(ch),
                None => return RecordOutcome::Stop,
            },
            _ => return RecordOutcome::Stop,
        }
    };

    let kind = if record.bKeyDown != 0 {
        KeyEventKind::Press
    } else {
        KeyEventKind::Release
    };
    RecordOutcome::Emit(Event::Key(KeyEvent::new_with_kind(code, modifiers, kind)))
}

/// 按下和释放记录可能交替出现，也可能跨两次 ReadConsoleInputW。
/// 只合并按下的 UTF-16 码元。ConPTY 的模拟 Alt 数字输入是个例外，
/// 真正的字符在 VK_MENU 抬起时提交。
#[derive(Default)]
pub(in crate::tui) struct TerminalInput {
    high: Option<u16>,
}

impl TerminalInput {
    fn accepts(key: &KEY_EVENT_RECORD) -> bool {
        let vk = i32::from(key.wVirtualKeyCode);
        let unit = unsafe { *key.uChar.UnicodeChar() };
        // Windows Terminal 在无法直接输入某个字符时，会给每个 UTF-16 码元
        // 依次注入 Alt 按下、数字小键盘、带值的 Alt 抬起。中间记录不产生文本。
        if vk == VK_MENU && (unit == 0 || key.bKeyDown == 0 && unit >= 0x20) {
            return true;
        }
        let ctrl = key.dwControlKeyState & (LEFT_CTRL_PRESSED | RIGHT_CTRL_PRESSED) != 0;
        let alt = key.dwControlKeyState & (LEFT_ALT_PRESSED | RIGHT_ALT_PRESSED) != 0;
        if alt && !ctrl && unit == 0 && (VK_NUMPAD0..=VK_NUMPAD9).contains(&vk) {
            return true;
        }
        !ctrl && !alt && (0xd800..=0xdfff).contains(&unit)
    }

    fn push(&mut self, key: &KEY_EVENT_RECORD, out: &mut VecDeque<Event>) {
        let unit = unsafe { *key.uChar.UnicodeChar() };
        let alt_code =
            i32::from(key.wVirtualKeyCode) == VK_MENU && key.bKeyDown == 0 && unit >= 0x20;
        if (0xd800..=0xdfff).contains(&unit) {
            if key.bKeyDown == 0 && !alt_code {
                return;
            }
            if unit < 0xdc00 {
                self.high = Some(unit);
            } else if let Some(first) = self.high.take() {
                if let Some(Ok(ch)) = char::decode_utf16([first, unit]).next() {
                    out.push_back(Event::Key(KeyCode::Char(ch).into()));
                }
            }
        } else if alt_code {
            self.high = None;
            if let Some(ch) = char::from_u32(u32::from(unit)) {
                out.push_back(Event::Key(KeyCode::Char(ch).into()));
            }
        } else if let RecordOutcome::Emit(event) = paste_run_event(key) {
            self.high = None;
            out.push_back(event);
        }
    }

    /// 等待原始记录，避免先用 Crossterm 消费一半代理项。粘贴的末尾短片段与
    /// 长段走相同解码器；导航、组合键和鼠标仍由 Crossterm 处理。
    pub(in crate::tui) fn refill(
        &mut self,
        out: &mut VecDeque<Event>,
        timeout: Duration,
    ) -> io::Result<()> {
        use ratatui::crossterm::event;
        debug_assert!(out.is_empty());
        let mut wait = timeout;
        if !batching_disabled() {
            let handled = with_conin(|handle| -> io::Result<bool> {
                if !timeout.is_zero() {
                    // handle 的生命周期由 with_conin 覆盖，等待不消费任何记录。
                    let status = unsafe {
                        WaitForSingleObject(**handle as isize, timeout.as_millis() as u32)
                    };
                    match status {
                        WAIT_TIMEOUT => return Ok(true),
                        WAIT_FAILED => return Err(io::Error::last_os_error()),
                        _ => wait = Duration::ZERO,
                    }
                }
                let records = read_prefix(handle, 1, true)?;
                for record in &records {
                    self.push(unsafe { record.Event.KeyEvent() }, out);
                }
                Ok(!records.is_empty())
            });
            if handled.transpose()?.unwrap_or(false) {
                return Ok(());
            }
        }
        if event::poll(wait)? {
            self.high = None;
            out.push_back(event::read()?);
        }
        Ok(())
    }
}

/// 只取能解码的连续前缀。按实际读取数解析，短读不会提前改变代理项状态，
/// 也不会把后续快捷键拼进粘贴。
fn read_prefix(handle: &Handle, minimum: u32, utf16: bool) -> io::Result<Vec<INPUT_RECORD>> {
    let queued = queued_records(handle)?;
    if queued < minimum {
        return Ok(Vec::new());
    }
    let window = (queued as usize).min(MAX_BATCH_RECORDS);
    let mut records: Vec<INPUT_RECORD> = vec![unsafe { mem::zeroed() }; window];
    let peeked = peek_records(handle, &mut records)?;
    let count = records[..peeked]
        .iter()
        .take_while(|record| {
            if record.EventType != KEY_EVENT {
                return false;
            }
            let key = unsafe { record.Event.KeyEvent() };
            (utf16 && TerminalInput::accepts(key))
                || !matches!(paste_run_event(key), RecordOutcome::Stop)
        })
        .count();
    if count < minimum as usize {
        return Ok(Vec::new());
    }
    let consumed = consume_records(handle, &mut records[..count])?;
    records.truncate(consumed);
    Ok(records)
}

/// Pull the queued pasted run into `out` in one console read.
///
/// Returns the number of events appended — `0` means "nothing batchable
/// was waiting", and the caller proceeds through crossterm exactly as
/// before. Only ever called with an empty `out`, so a batch can never
/// jump ahead of an already-stashed event.
pub(super) fn refill_stashed_events(out: &mut VecDeque<Event>) -> io::Result<usize> {
    if !out.is_empty() || batching_disabled() || probe_backoff_active() {
        return Ok(0);
    }

    let Some(result) = with_conin(|handle| -> io::Result<usize> {
        let records = read_prefix(handle, MIN_BATCH_RECORDS, false)?;
        if records.is_empty() {
            note_probe_missed();
            return Ok(0);
        }
        note_probe_hit();
        out.extend(records.iter().filter_map(|record| {
            match paste_run_event(unsafe { record.Event.KeyEvent() }) {
                RecordOutcome::Emit(event) => Some(event),
                _ => None,
            }
        }));
        Ok(out.len())
    }) else {
        return Ok(0);
    };

    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key_record(ch: char, down: bool, vk: i32, control_key_state: u32) -> KEY_EVENT_RECORD {
        let mut record: KEY_EVENT_RECORD = unsafe { mem::zeroed() };
        record.bKeyDown = i32::from(down);
        record.wRepeatCount = 1;
        record.wVirtualKeyCode = vk as u16;
        record.dwControlKeyState = control_key_state;
        unsafe {
            *record.uChar.UnicodeChar_mut() = ch as u16;
        }
        record
    }

    fn plain(ch: char) -> KEY_EVENT_RECORD {
        key_record(ch, true, 0x41, 0)
    }

    #[test]
    fn plain_character_matches_crossterms_press_event() {
        assert_eq!(
            paste_run_event(&plain('a')),
            RecordOutcome::Emit(Event::Key(KeyEvent::new_with_kind(
                KeyCode::Char('a'),
                KeyModifiers::NONE,
                KeyEventKind::Press,
            )))
        );
    }

    #[test]
    fn key_up_record_becomes_a_release_event() {
        let record = key_record('a', false, 0x41, 0);
        assert_eq!(
            paste_run_event(&record),
            RecordOutcome::Emit(Event::Key(KeyEvent::new_with_kind(
                KeyCode::Char('a'),
                KeyModifiers::NONE,
                KeyEventKind::Release,
            )))
        );
    }

    #[test]
    fn shift_is_carried_but_uppercase_comes_from_the_record() {
        let record = key_record('A', true, 0x41, SHIFT_PRESSED);
        assert_eq!(
            paste_run_event(&record),
            RecordOutcome::Emit(Event::Key(KeyEvent::new_with_kind(
                KeyCode::Char('A'),
                KeyModifiers::SHIFT,
                KeyEventKind::Press,
            )))
        );
    }

    #[test]
    fn enter_and_tab_are_paste_content() {
        assert_eq!(
            paste_run_event(&key_record('\r', true, VK_RETURN, 0)),
            RecordOutcome::Emit(Event::Key(KeyEvent::new_with_kind(
                KeyCode::Enter,
                KeyModifiers::NONE,
                KeyEventKind::Press,
            )))
        );
        assert_eq!(
            paste_run_event(&key_record('\t', true, VK_TAB, 0)),
            RecordOutcome::Emit(Event::Key(KeyEvent::new_with_kind(
                KeyCode::Tab,
                KeyModifiers::NONE,
                KeyEventKind::Press,
            )))
        );
    }

    #[test]
    fn control_and_alt_combinations_are_left_to_crossterm() {
        for state in [
            LEFT_CTRL_PRESSED,
            RIGHT_CTRL_PRESSED,
            LEFT_ALT_PRESSED,
            RIGHT_ALT_PRESSED,
        ] {
            assert_eq!(
                paste_run_event(&key_record('c', true, 0x43, state)),
                RecordOutcome::Stop
            );
        }
    }

    #[test]
    fn editing_and_navigation_keys_end_the_batch() {
        for vk in [
            VK_BACK, VK_ESCAPE, VK_LEFT, VK_UP, VK_RIGHT, VK_DOWN, VK_HOME, VK_END, VK_DELETE,
            VK_INSERT, VK_PRIOR, VK_NEXT, VK_F1, VK_F24, VK_MENU,
        ] {
            assert_eq!(
                paste_run_event(&key_record('\0', true, vk, 0)),
                RecordOutcome::Stop,
                "vk {vk:#x} must be left to crossterm"
            );
        }
        // Shift+Tab is BackTab, which crossterm maps differently.
        assert_eq!(
            paste_run_event(&key_record('\t', true, VK_TAB, SHIFT_PRESSED)),
            RecordOutcome::Stop
        );
    }

    #[test]
    fn a_pasted_newline_arrives_as_ctrl_enter_and_still_batches() {
        // conhost delivers every `\n` in a paste as Ctrl+Enter. Refusing
        // Ctrl outright ended the batch once per pasted line. crossterm
        // maps VK_RETURN to Enter whatever is held, so this is the same
        // event it would have produced.
        assert_eq!(
            paste_run_event(&key_record('\n', true, VK_RETURN, LEFT_CTRL_PRESSED)),
            RecordOutcome::Emit(Event::Key(KeyEvent::new_with_kind(
                KeyCode::Enter,
                KeyModifiers::CONTROL,
                KeyEventKind::Press,
            )))
        );
        assert_eq!(
            paste_run_event(&key_record('\n', false, VK_RETURN, RIGHT_CTRL_PRESSED)),
            RecordOutcome::Emit(Event::Key(KeyEvent::new_with_kind(
                KeyCode::Enter,
                KeyModifiers::CONTROL,
                KeyEventKind::Release,
            )))
        );
        // Ctrl with any other key still needs crossterm's layout lookup.
        assert_eq!(
            paste_run_event(&key_record('\u{1}', true, 0x41, LEFT_CTRL_PRESSED)),
            RecordOutcome::Stop
        );
        // Alt wins over everything: that is the Alt-code path.
        assert_eq!(
            paste_run_event(&key_record('\n', true, VK_RETURN, LEFT_ALT_PRESSED)),
            RecordOutcome::Stop
        );
    }

    #[test]
    fn the_shift_key_itself_is_swallowed_rather_than_ending_the_batch() {
        // conhost brackets every shifted character in a paste with the
        // Shift key's own press and release. crossterm maps both to no
        // event at all, so consuming them silently keeps the run going
        // instead of chopping the paste into eight-record fragments.
        for down in [true, false] {
            assert_eq!(
                paste_run_event(&key_record('\0', down, VK_SHIFT, SHIFT_PRESSED)),
                RecordOutcome::Skip
            );
        }
        assert_eq!(
            paste_run_event(&key_record('\0', true, VK_SHIFT, 0)),
            RecordOutcome::Skip
        );
        // Same for the Ctrl key's own record: crossterm emits nothing.
        assert_eq!(
            paste_run_event(&key_record('\0', true, VK_CONTROL, LEFT_CTRL_PRESSED)),
            RecordOutcome::Skip
        );
        // Alt still wins: that record belongs to the Alt-code path.
        assert_eq!(
            paste_run_event(&key_record('\0', true, VK_SHIFT, LEFT_ALT_PRESSED)),
            RecordOutcome::Stop
        );
    }

    #[test]
    fn surrogate_halves_and_control_codes_are_left_to_crossterm() {
        let mut high = plain('a');
        unsafe {
            *high.uChar.UnicodeChar_mut() = 0xD83D;
        }
        assert_eq!(paste_run_event(&high), RecordOutcome::Stop);

        let mut control_code = plain('a');
        unsafe {
            *control_code.uChar.UnicodeChar_mut() = 0x01;
        }
        assert_eq!(paste_run_event(&control_code), RecordOutcome::Stop);
    }

    #[test]
    fn terminal_utf16_pairs_survive_interleaved_key_up_and_split_reads() {
        let mut input = TerminalInput::default();
        let mut queue = VecDeque::new();
        for ch in ['🙂', '👩', '💻'] {
            for &unit in ch.encode_utf16(&mut [0; 2]).iter() {
                for down in [true, false] {
                    let mut record = key_record(' ', down, 0, 0);
                    unsafe {
                        *record.uChar.UnicodeChar_mut() = unit;
                    }
                    input.push(&record, &mut queue);
                }
            }
            assert_eq!(
                queue.pop_front(),
                Some(Event::Key(KeyCode::Char(ch).into()))
            );
            assert!(queue.is_empty());
        }
    }

    #[test]
    fn conpty_alt_code_commits_each_surrogate_on_menu_release() {
        let mut input = TerminalInput::default();
        let mut queue = VecDeque::new();
        for unit in "é🙂".encode_utf16() {
            let mut commit = key_record('\0', false, VK_MENU, 0);
            unsafe {
                *commit.uChar.UnicodeChar_mut() = unit;
            }
            for record in [
                key_record('\0', true, VK_MENU, LEFT_ALT_PRESSED),
                key_record('\0', true, VK_NUMPAD0, LEFT_ALT_PRESSED),
                key_record('\0', false, VK_NUMPAD0, LEFT_ALT_PRESSED),
                commit,
            ] {
                assert!(TerminalInput::accepts(&record));
                input.push(&record, &mut queue);
            }
        }
        let expected: VecDeque<_> = "é🙂"
            .chars()
            .map(|ch| Event::Key(KeyCode::Char(ch).into()))
            .collect();
        assert_eq!(queue, expected);
        assert!(!TerminalInput::accepts(&key_record(
            'x',
            true,
            0x58,
            LEFT_ALT_PRESSED
        )));
    }

    #[test]
    fn non_ascii_characters_still_batch() {
        // CJK arrives as a single BMP code unit and is ordinary paste
        // content; the burst drain stashes it for the IME path itself.
        assert_eq!(
            paste_run_event(&plain('中')),
            RecordOutcome::Emit(Event::Key(KeyEvent::new_with_kind(
                KeyCode::Char('中'),
                KeyModifiers::NONE,
                KeyEventKind::Press,
            )))
        );
    }

    #[test]
    fn a_miss_backs_the_probe_off_and_a_hit_clears_it() {
        note_probe_missed();
        // Exactly `PROBES_SKIPPED_AFTER_MISS` probes are skipped, then
        // probing resumes.
        for i in 0..PROBES_SKIPPED_AFTER_MISS {
            assert!(probe_backoff_active(), "probe {i} should be skipped");
        }
        assert!(!probe_backoff_active());
        assert!(!probe_backoff_active());

        note_probe_missed();
        assert!(probe_backoff_active());
        note_probe_hit();
        assert!(!probe_backoff_active());
    }

    #[test]
    fn a_non_empty_stash_is_never_reordered() {
        let mut out = VecDeque::from(vec![Event::Key(KeyEvent::new_with_kind(
            KeyCode::Char('x'),
            KeyModifiers::NONE,
            KeyEventKind::Press,
        ))]);
        assert_eq!(refill_stashed_events(&mut out).unwrap(), 0);
        assert_eq!(out.len(), 1);
    }
}
