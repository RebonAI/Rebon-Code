//! 将外层终端的事件按当前子终端协商的模式编码。坐标已由调用方换算到视口内。

use ratatui::crossterm::event::{
    KeyCode, KeyEvent, KeyEventKind, KeyEventState, KeyModifiers, MouseButton, MouseEvent,
    MouseEventKind,
};

use super::TermMode;

// xterm 的 Alt、Ctrl 位与 crossterm 的排列顺序相反。
fn modifier_bits(modifiers: KeyModifiers) -> u8 {
    u8::from(modifiers.contains(KeyModifiers::SHIFT))
        | (u8::from(modifiers.contains(KeyModifiers::ALT)) << 1)
        | (u8::from(modifiers.contains(KeyModifiers::CONTROL)) << 2)
}

fn control_char(ch: char) -> char {
    match ch {
        'a'..='z' | 'A'..='Z' => (ch as u8 & 0x1f) as char,
        '@' | '2' | ' ' => '\0',
        '[' | '3' => '\x1b',
        '\\' | '4' => '\x1c',
        ']' | '5' => '\x1d',
        '^' | '~' | '6' => '\x1e',
        '_' | '/' | '-' | '7' => '\x1f',
        '?' | '8' => '\x7f',
        other => other,
    }
}

/// 普通按键只发送一次字符。只有子进程请求了 Kitty 键盘协议，才发送扩展事件。
pub(super) fn key_bytes(mut key: KeyEvent, modes: TermMode) -> Option<Vec<u8>> {
    use KeyCode::*;
    use KeyModifiers as Mod;

    if key.code == BackTab {
        key.code = Tab;
        key.modifiers.insert(Mod::SHIFT);
    }
    // Windows 以 Ctrl+Alt 上报 AltGr 组合产生的符号和多字节字符。
    #[cfg(windows)]
    if key.modifiers.contains(Mod::CONTROL | Mod::ALT)
        && matches!(key.code, Char(c) if !c.is_ascii() || c.is_ascii_punctuation())
    {
        key.modifiers.remove(Mod::CONTROL | Mod::ALT);
    }

    let all = modes.contains(TermMode::REPORT_ALL_KEYS_AS_ESC);
    let disambiguate = all || modes.contains(TermMode::DISAMBIGUATE_ESC_CODES);
    let event = match key.kind {
        KeyEventKind::Release if !modes.contains(TermMode::REPORT_EVENT_TYPES) => return None,
        KeyEventKind::Release if !all && matches!(key.code, Enter | Tab | Backspace) => {
            return None
        }
        KeyEventKind::Release => ":3",
        KeyEventKind::Repeat if modes.contains(TermMode::REPORT_EVENT_TYPES) => ":2",
        _ => "",
    };
    let mods = key.modifiers;
    if !disambiguate && mods.intersects(Mod::SUPER | Mod::HYPER | Mod::META) {
        return None;
    }
    let keypad = key.state.contains(KeyEventState::KEYPAD);
    if all || (disambiguate && keypad && !matches!(key.code, Char(_))) {
        return special_key(key, modes, event, disambiguate);
    }
    if keypad && !disambiguate && mods.is_empty() && modes.contains(TermMode::APP_KEYPAD) {
        let suffix = match key.code {
            Char(c @ '0'..='9') => Some(b'p' + c as u8 - b'0'),
            Char('.') => Some(b'n'),
            Char('+') => Some(b'k'),
            Char('-') => Some(b'm'),
            Char('*') => Some(b'j'),
            Char('/') => Some(b'o'),
            Char(',') => Some(b'l'),
            Char('=') => Some(b'X'),
            Enter => Some(b'M'),
            _ => None,
        };
        if let Some(suffix) = suffix {
            return (key.kind != KeyEventKind::Release).then(|| vec![0x1b, b'O', suffix]);
        }
    }
    let plain = !disambiguate || mods.is_empty();
    let mut utf8 = [0; 4];
    let payload: &[u8] = match key.code {
        Char(ch) if !disambiguate || (mods - Mod::SHIFT).is_empty() => {
            let ch = if mods.contains(Mod::CONTROL) {
                control_char(ch)
            } else {
                ch
            };
            ch.encode_utf8(&mut utf8).as_bytes()
        }
        Enter if plain => b"\r",
        Tab if plain && mods.contains(Mod::SHIFT) => b"\x1b[Z",
        Tab if plain => b"\t",
        Backspace if plain && mods.contains(Mod::CONTROL) => b"\x08",
        Backspace if plain => b"\x7f",
        Esc if !disambiguate => b"\x1b",
        Null => b"\0",
        _ => return special_key(key, modes, event, disambiguate),
    };
    if key.kind == KeyEventKind::Release {
        return None;
    }
    if mods.contains(Mod::ALT) {
        return Some([b"\x1b", payload].concat());
    }
    Some(payload.to_vec())
}

/// xterm 与 Kitty 共用方向键和功能键的 CSI 参数，普通模式另有 SS3 的短形式。
fn special_key(key: KeyEvent, modes: TermMode, event: &str, disambiguate: bool) -> Option<Vec<u8>> {
    use KeyCode::*;

    let mods = key.modifiers;
    let mut bits = modifier_bits(mods);
    if disambiguate {
        bits |= u8::from(mods.contains(KeyModifiers::SUPER)) << 3
            | u8::from(mods.contains(KeyModifiers::HYPER)) << 4
            | u8::from(mods.contains(KeyModifiers::META)) << 5
            | u8::from(key.state.contains(KeyEventState::CAPS_LOCK)) << 6
            | u8::from(key.state.contains(KeyEventState::NUM_LOCK)) << 7;
    }
    let keypad = disambiguate && key.state.contains(KeyEventState::KEYPAD);
    let (number, suffix) = match key.code {
        Char(c @ '0'..='9') if keypad => (57399 + c as u32 - '0' as u32, 'u'),
        Char('.') if keypad => (57409, 'u'),
        Char('/') if keypad => (57410, 'u'),
        Char('*') if keypad => (57411, 'u'),
        Char('-') if keypad => (57412, 'u'),
        Char('+') if keypad => (57413, 'u'),
        Enter if keypad => (57414, 'u'),
        Char('=') if keypad => (57415, 'u'),
        Char(',') if keypad => (57416, 'u'),
        Left if keypad => (57417, 'u'),
        Right if keypad => (57418, 'u'),
        Up if keypad => (57419, 'u'),
        Down if keypad => (57420, 'u'),
        PageUp if keypad => (57421, 'u'),
        PageDown if keypad => (57422, 'u'),
        Home if keypad => (57423, 'u'),
        End if keypad => (57424, 'u'),
        Insert if keypad => (57425, 'u'),
        Delete if keypad => (57426, 'u'),
        Char(ch) => (ch.to_ascii_lowercase() as u32, 'u'),
        Esc => (27, 'u'),
        Enter => (13, 'u'),
        Tab => (9, 'u'),
        Backspace => (127, 'u'),
        Up => (1, 'A'),
        Down => (1, 'B'),
        Right => (1, 'C'),
        Left => (1, 'D'),
        Home => (1, 'H'),
        End => (1, 'F'),
        KeypadBegin => (1, 'E'),
        Insert => (2, '~'),
        Delete => (3, '~'),
        PageUp => (5, '~'),
        PageDown => (6, '~'),
        // CSI R 也是终端的光标位置应答，扩展模式用 13~ 区分 F3。
        F(3) if disambiguate => (13, '~'),
        F(n @ 1..=4) => (1, char::from(b'P' + n - 1)),
        F(n @ 5..=12) => ([15, 17, 18, 19, 20, 21, 23, 24][usize::from(n - 5)], '~'),
        F(n @ 13..=35) if disambiguate => (57376 + u32::from(n - 13), 'u'),
        _ => return None,
    };
    if number == 1 && suffix.is_ascii_uppercase() && bits == 0 && event.is_empty() {
        let ss3 =
            !disambiguate && (matches!(key.code, F(_)) || modes.contains(TermMode::APP_CURSOR));
        return Some(vec![0x1b, if ss3 { b'O' } else { b'[' }, suffix as u8]);
    }
    let mut encoded = format!("\x1b[{number}");
    if let Char(ch) = key.code {
        if modes.contains(TermMode::REPORT_ALTERNATE_KEYS)
            && mods.contains(KeyModifiers::SHIFT)
            && ch.is_ascii_uppercase()
        {
            encoded.push_str(&format!(":{}", ch as u32));
        }
    }
    let text = match key.code {
        Char(ch)
            if modes
                .contains(TermMode::REPORT_ALL_KEYS_AS_ESC | TermMode::REPORT_ASSOCIATED_TEXT)
                && (mods - KeyModifiers::SHIFT).is_empty()
                && key.kind != KeyEventKind::Release
                && !ch.is_control() =>
        {
            Some(ch)
        }
        _ => None,
    };
    if bits != 0 || !event.is_empty() || text.is_some() {
        encoded.push_str(&format!(";{}{event}", u16::from(bits) + 1));
    }
    if let Some(ch) = text {
        encoded.push_str(&format!(";{}", ch as u32));
    }
    encoded.push(suffix);
    Some(encoded.into_bytes())
}

pub(super) fn paste_bytes(text: &str, modes: TermMode) -> Vec<u8> {
    let bracketed = modes.contains(TermMode::BRACKETED_PASTE);
    let mut bytes = Vec::with_capacity(text.len() + 12);
    if bracketed {
        bytes.extend_from_slice(b"\x1b[200~");
    }
    // 按字符过滤 C0/C1，不能按字节删掉合法 UTF-8 续字节。剪贴板里的 ESC
    // 或 CSI 不能提前终止括号粘贴，裸粘贴也不能夹带 Ctrl+C 等控制键。
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\r' | '\n' => {
                if ch == '\r' {
                    chars.next_if_eq(&'\n');
                }
                bytes.push(if bracketed { b'\n' } else { b'\r' });
            }
            '\t' => bytes.push(b'\t'),
            c if c.is_control() => {}
            c => bytes.extend_from_slice(c.encode_utf8(&mut [0; 4]).as_bytes()),
        }
    }
    if bracketed {
        bytes.extend_from_slice(b"\x1b[201~");
    }
    bytes
}

fn button_code(button: MouseButton) -> u8 {
    match button {
        MouseButton::Left => 0,
        MouseButton::Middle => 1,
        MouseButton::Right => 2,
    }
}

pub(super) fn mouse_bytes(mouse: MouseEvent, modes: TermMode) -> Option<Vec<u8>> {
    use MouseEventKind::*;
    if !modes.intersects(TermMode::MOUSE_MODE) {
        // 普通屏幕的滚轮交给宿主翻历史，备用屏只在开启 DECSET 1007 时模拟方向键。
        if !modes.contains(TermMode::ALT_SCREEN | TermMode::ALTERNATE_SCROLL) {
            return None;
        }
        let code = match mouse.kind {
            ScrollUp => KeyCode::Up,
            ScrollDown => KeyCode::Down,
            _ => return None,
        };
        return key_bytes(KeyEvent::from(code), modes);
    }
    let sgr = modes.contains(TermMode::SGR_MOUSE);
    let code = match mouse.kind {
        Down(button) => button_code(button),
        Up(button) if sgr => button_code(button),
        Up(_) => 3,
        Drag(button) if modes.intersects(TermMode::MOUSE_DRAG | TermMode::MOUSE_MOTION) => {
            32 | button_code(button)
        }
        Moved if modes.contains(TermMode::MOUSE_MOTION) => 35,
        Drag(_) | Moved => return None,
        ScrollUp => 64,
        ScrollDown => 65,
        ScrollLeft => 66,
        ScrollRight => 67,
    } | (modifier_bits(mouse.modifiers) << 2);
    let x = u32::from(mouse.column) + 1;
    let y = u32::from(mouse.row) + 1;
    if sgr {
        let suffix = if matches!(mouse.kind, Up(_)) {
            'm'
        } else {
            'M'
        };
        return Some(format!("\x1b[<{code};{x};{y}{suffix}").into_bytes());
    }
    // X10 每个坐标只占一个字节。DECSET 1005 将上限扩展为两字节 UTF-8。
    let utf8 = modes.contains(TermMode::UTF8_MOUSE);
    if x.max(y) > if utf8 { 2015 } else { 223 } {
        return None;
    }
    let mut bytes = vec![0x1b, b'[', b'M', code + 32];
    for value in [x + 32, y + 32] {
        if utf8 {
            bytes.extend_from_slice(char::from_u32(value)?.encode_utf8(&mut [0; 4]).as_bytes());
        } else {
            bytes.push(value as u8);
        }
    }
    Some(bytes)
}

#[cfg(test)]
mod tests;
