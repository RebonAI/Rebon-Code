//! 仅在 OSC 序列跨包时保留状态，普通显示内容直接交给 VT 处理器。

const ESC: u8 = 0x1b;
const LIMIT: usize = 64 * 1024;

/// vte 在 std 模式会无上限地累积 OSC 内容，即使剪贴板被禁用也是如此。
/// 输入可以来自外部 CLI；只转交完整且长度受限的控制序列。
#[derive(Default)]
pub(super) struct Osc {
    pending: Vec<u8>,
    alert: bool,
}

impl Osc {
    pub(super) fn take_alert(&mut self) -> bool {
        std::mem::take(&mut self.alert)
    }

    pub(super) fn feed(&mut self, mut data: &[u8], mut emit: impl FnMut(&[u8])) {
        while let Some((&byte, rest)) = data.split_first() {
            if self.pending.is_empty() {
                if let Some(start) = data.windows(2).position(|pair| pair == b"\x1b]") {
                    emit(&data[..start]);
                    self.pending.extend_from_slice(b"\x1b]");
                    data = &data[start + 2..];
                    continue;
                }
                // 末尾的 ESC 也许是跨包的 OSC 起点。
                if let Some(prefix) = data.strip_suffix(b"\x1b") {
                    emit(prefix);
                    self.pending.push(ESC);
                } else {
                    emit(data);
                }
                return;
            }

            if self.pending.len() == 1 {
                if byte == b']' {
                    self.pending.push(byte);
                    data = rest;
                } else {
                    emit(&self.pending);
                    self.pending.clear();
                }
                continue;
            }

            if self.pending.last() == Some(&ESC) {
                if byte == b'\\' {
                    self.pending.pop();
                    self.complete(b"\x1b\\", &mut emit);
                    data = rest;
                } else {
                    // ESC 另起一条指令。舍弃未完成的旧串，重新解释当前字节。
                    self.pending.truncate(1);
                }
                continue;
            }

            match byte {
                0x07 => self.complete(b"\x07", &mut emit),
                0x18 | 0x1a => self.pending.clear(),
                // 超限后只保留一个溢出标记，继续寻找终止符。
                ESC => self.pending.push(byte),
                _ if self.pending.len() <= LIMIT => self.pending.push(byte),
                _ => {}
            }
            data = rest;
        }
    }

    fn complete(&mut self, suffix: &[u8], emit: &mut impl FnMut(&[u8])) {
        if self.pending.len() <= LIMIT {
            self.alert |= is_notification(&self.pending[2..]);
            self.pending.extend_from_slice(suffix);
            emit(&self.pending);
        }
        self.pending.clear();
    }
}

fn is_notification(body: &[u8]) -> bool {
    // 只记录提醒信号，不把程序提供的标题、链接或通知正文转发给宿主。
    let nonblank = |s: &[u8]| s.iter().any(|b| !b.is_ascii_whitespace() && *b != b';');
    let mut fields = body.splitn(3, |b| *b == b';');
    match (fields.next(), fields.next(), fields.next()) {
        // Windows Terminal 的 OSC 9;4 进度和其他 ConEmu 子命令也用 9。
        (Some(b"9"), Some(first), _) => !first.iter().all(u8::is_ascii_digit) && nonblank(first),
        (Some(b"777"), Some(b"notify"), Some(text)) => nonblank(text),
        (Some(b"99"), Some(meta), Some(text)) => {
            !meta
                .split(|b| *b == b':')
                .any(|field| matches!(field, b"p=close" | b"p=?" | b"p=alive" | b"p=icon"))
                && nonblank(text)
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ordinary_bytes_are_identical_for_every_split() {
        let input = "你\x1b[32m好\x1b]11;?\x07\x1b]9;通知\x1b\\ok\x1b[0m".as_bytes();
        for n in 0..=input.len() {
            let mut osc = Osc::default();
            let mut output = Vec::new();
            for block in [&input[..n], &input[n..]] {
                osc.feed(block, |data| output.extend_from_slice(data));
            }
            assert_eq!(output, input);
            assert!(osc.take_alert());
        }
    }

    #[test]
    fn oversized_or_cancelled_notifications_do_not_escape_or_trigger_alerts() {
        let mut osc = Osc::default();
        let mut output = Vec::new();
        osc.feed(b"start\x1b]9;bad\x18\x1b]777;notify;", |s| {
            output.extend_from_slice(s)
        });
        osc.feed(&vec![b'x'; LIMIT * 4], |_| panic!("oversized OSC leaked"));
        assert!(osc.pending.len() <= LIMIT + 1);
        osc.feed(b"\x1b\\\x1b]9;bad\x1b[2Kend", |s| {
            output.extend_from_slice(s)
        });
        assert!(!osc.take_alert());
        assert_eq!(output, b"start\x1b[2Kend");
    }
}
