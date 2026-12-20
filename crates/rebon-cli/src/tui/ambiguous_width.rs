//! Ratatui 的排版器和差异算法都按窄歧义字符计算。仅切换上层的
//! unicode-width 会使光标与缓冲区不再对齐。检测到双列边框的终端上，
//! 改用单列 ASCII 装饰，用户的文字和嵌套终端的内容保持原样。

#[cfg(windows)]
use std::io::IsTerminal;
use std::io::Stdout;
use std::sync::atomic::{AtomicBool, Ordering};

use ratatui::symbols::border;

static ASCII: AtomicBool = AtomicBool::new(false);

const OVERRIDE_ENV: &str = "REBON_AMBIGUOUS_WIDTH";
#[cfg(windows)]
const PROBE_CHAR: &str = "·";

pub(crate) fn adopt(stdout: &mut Stdout) {
    // 语言区域不能判断终端的实际列宽。无法测量时沿用上游单列布局。
    let wide = from_override().or_else(|| probe(stdout)).unwrap_or(false);
    ASCII.store(wide, Ordering::Relaxed);
}

pub(crate) fn decoration<'a>(glyph: &'a str, ascii: &'a str) -> &'a str {
    if ASCII.load(Ordering::Relaxed) {
        ascii
    } else {
        glyph
    }
}

pub(crate) fn border_set() -> border::Set<'static> {
    if ASCII.load(Ordering::Relaxed) {
        border::Set {
            top_left: "+",
            top_right: "+",
            bottom_left: "+",
            bottom_right: "+",
            vertical_left: "|",
            vertical_right: "|",
            horizontal_top: "-",
            horizontal_bottom: "-",
        }
    } else {
        border::ROUNDED
    }
}

fn from_override() -> Option<bool> {
    let raw = std::env::var(OVERRIDE_ENV).ok()?;
    match parse_override(&raw) {
        Some(wide) => Some(wide),
        None => {
            tracing::warn!(
                value = %raw,
                "rebon: {OVERRIDE_ENV} is neither wide nor narrow; ignoring it"
            );
            None
        }
    }
}

fn parse_override(raw: &str) -> Option<bool> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "wide" | "double" | "2" | "cjk" => Some(true),
        "narrow" | "single" | "1" => Some(false),
        _ => None,
    }
}

/// Print an ambiguous character and read how far the cursor moved.
///
/// Runs on the row the first frame is about to own — inside the alternate
/// screen where there is one, and inside the inline viewport where there
/// is not — so the two cells it borrows are painted over either way. It
/// still puts them back, in case the reading fails and no frame follows.
#[cfg(windows)]
fn probe(stdout: &mut Stdout) -> Option<bool> {
    use ratatui::crossterm::cursor::{MoveTo, MoveToColumn};
    use ratatui::crossterm::execute;
    use ratatui::crossterm::style::Print;

    if !stdout.is_terminal() {
        return None;
    }
    let (start_column, row) = ratatui::crossterm::cursor::position().ok()?;
    if execute!(stdout, MoveTo(0, row), Print(PROBE_CHAR)).is_err() {
        return None;
    }
    let advance = ratatui::crossterm::cursor::position()
        .ok()
        .map(|(column, _)| column);
    // Two spaces rather than an erase to the line end: whatever else is
    // on this row is none of the probe's business.
    let _ = execute!(
        stdout,
        MoveTo(0, row),
        Print("  "),
        MoveToColumn(start_column)
    );
    match advance? {
        1 => Some(false),
        2 => Some(true),
        other => {
            tracing::debug!(
                advance = other,
                "rebon: ambiguous width probe read an implausible cursor advance; falling back"
            );
            None
        }
    }
}

/// Off Windows, reading the cursor back means an escape sequence and a
/// reply from the terminal — a round trip that can go unanswered, on the
/// startup path that must not stall. Keep the upstream default in this case.
#[cfg(not(windows))]
fn probe(_stdout: &mut Stdout) -> Option<bool> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn override_reads_both_ways_and_ignores_nonsense() {
        assert_eq!(parse_override("wide"), Some(true));
        assert_eq!(parse_override(" Double "), Some(true));
        assert_eq!(parse_override("2"), Some(true));
        assert_eq!(parse_override("narrow"), Some(false));
        assert_eq!(parse_override("1"), Some(false));
        assert_eq!(parse_override("maybe"), None);
        assert_eq!(parse_override(""), None);
    }
}
