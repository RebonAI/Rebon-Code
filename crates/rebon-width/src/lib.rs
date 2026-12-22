//! 统一终端列宽、字素边界和断行规则。
//!
//! 默认与 Ratatui 0.30 的单元格宽度一致。破折号、中点和框线等东亚歧义字符按
//! 单列计算，半角浊点 U+FF9E 和半角半浊点 U+FF9F 各占一列。输入、消息测量、
//! 绘制与局部重绘使用同一约定，避免光标错位以及展开收起后的残留。
//!
//! CLI 检测到终端把歧义字符画成双列时，使用单列 ASCII 装饰，保留用户原文。
//! [`set_ambiguous_wide`] 只供不依赖 Ratatui 的独立测宽进程使用。
//!
//! [`WidthStr`] 和 [`WidthChar`] 提供与 unicode-width 同名的宽度方法。
//!
//! ```
//! use rebon_width::WidthStr;
//!
//! assert_eq!("ab".width(), 2);
//! ```

use std::ops::Range;
use std::sync::atomic::{AtomicBool, Ordering};

use unicode_linebreak::linebreaks;
use unicode_segmentation::{GraphemeCursor, UnicodeSegmentation};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

/// 单独的宽度开关不发布其他状态，调用方在开始测量前设置一次。
static AMBIGUOUS_WIDE: AtomicBool = AtomicBool::new(false);

/// 为独立测宽进程选择歧义字符列宽。此设置影响整个进程，不能在 Ratatui 中启用，
/// 否则上层测量结果会与上游的缓冲区及差异绘制规则冲突。
pub fn set_ambiguous_wide(wide: bool) {
    AMBIGUOUS_WIDE.store(wide, Ordering::Relaxed);
}

/// 是否按双列测量歧义字符，默认关闭。
pub fn ambiguous_is_wide() -> bool {
    AMBIGUOUS_WIDE.load(Ordering::Relaxed)
}

/// The width of `text` in terminal cells, under the current policy.
pub fn str_width(text: &str) -> usize {
    let width = if ambiguous_is_wide() {
        UnicodeWidthStr::width_cjk(text)
    } else {
        UnicodeWidthStr::width(text)
    };
    // 两个半角浊点的 UTF-8 首字节均为 EF。组合浊点 U+3099/309A 不加宽。
    if text.as_bytes().contains(&0xef) {
        width + text.matches(['\u{ff9e}', '\u{ff9f}']).count()
    } else {
        width
    }
}

/// The width of `ch` in terminal cells, under the current policy.
/// `None` for control characters, as `unicode-width` reports them.
pub fn char_width(ch: char) -> Option<usize> {
    if matches!(ch, '\u{ff9e}' | '\u{ff9f}') {
        Some(1)
    } else if ambiguous_is_wide() {
        UnicodeWidthChar::width_cjk(ch)
    } else {
        UnicodeWidthChar::width(ch)
    }
}

/// Returns `true` for characters that many terminals render as two cells wide
/// despite `unicode-width` reporting one.
pub fn is_likely_wide_in_terminal(ch: char) -> bool {
    // U+23F5..=U+23F7 (⏵⏶⏷) stay excluded: terminals generally render
    // those geometric triangles as one cell, so padding them adds a gap.
    matches!(
        ch,
        '\u{23F8}'
            ..='\u{23FA}' | // Transport/media symbols (⏸⏹⏺)
        '\u{25B6}' |               // ▶ BLACK RIGHT-POINTING TRIANGLE
        '\u{2714}' // ✔ HEAVY CHECK MARK
    )
}

/// Pad symbols for terminals whose rendering disagrees with `unicode-width`.
pub fn pad_wide_symbol(symbols: &str) -> String {
    let extra = symbols
        .chars()
        .filter(|&ch| is_likely_wide_in_terminal(ch))
        .count();
    format!("{symbols}{}", " ".repeat(extra))
}

/// Width of one character as [`truncate_to_width`] and
/// [`truncate_to_ellipsis`] measure it.
///
/// Deliberately a wider set than [`is_likely_wide_in_terminal`], which
/// leaves the geometric triangles U+23F5..=U+23F7 out because padding
/// them opens a gap. Cutting a row one cell early costs nothing, so
/// this side counts them. The two rules sit together so the difference
/// is visible rather than hidden a crate apart.
///
/// Public because a surface that cuts its own rows a different way — say
/// one that truncates a path with no ellipsis, or a filename from the
/// left — still has to measure a character the same way, and a second
/// copy of this table would be a second answer.
pub fn terminal_char_width(ch: char) -> usize {
    if matches!(
        ch,
        '\u{23F5}'
            ..='\u{23FA}' | // Transport/media symbols (⏵⏶⏷⏸⏹⏺)
        '\u{25B6}' |               // ▶ BLACK RIGHT-POINTING TRIANGLE
        '\u{2714}' // ✔ HEAVY CHECK MARK
    ) {
        2
    } else {
        char_width(ch).unwrap_or(0)
    }
}

/// 将任意字节偏移向前对齐到完整字素簇，避免把重音、肤色或 ZWJ 表情拆开。
pub fn floor_grapheme_boundary(text: &str, offset: usize) -> usize {
    let offset = text.floor_char_boundary(offset);
    if offset == 0 || offset == text.len() {
        return offset;
    }
    // 使用完整字符串作为上下文，只检查光标附近，不必每次按键都扫描整个前缀。
    let mut cursor = GraphemeCursor::new(offset, text.len(), true);
    if cursor.is_boundary(text, 0) == Ok(true) {
        offset
    } else {
        cursor.prev_boundary(text, 0).ok().flatten().unwrap_or(0)
    }
}

/// 返回视觉列对应的字节偏移。列号落在双列字素中间时停在字素之前。
pub fn byte_offset_at_column(line: &str, mut column: usize) -> usize {
    for (offset, symbol) in line.grapheme_indices(true) {
        let width = str_width(symbol);
        if width > column {
            return offset;
        }
        column -= width;
    }
    line.len()
}

/// 按终端列宽迭代可见行在原字符串中的 UTF-8 范围，保留显式空行和末尾换行。
/// 测量、绘制和光标定位必须使用同一组范围，否则双列字素在行尾会被裁掉。
pub fn wrapped_line_ranges(text: &str, width: usize) -> impl Iterator<Item = Range<usize>> + '_ {
    line_ranges(text, width, false)
}

/// 逐列折行原样保留缩进和空格，供终端输出及代码差异使用。
pub fn hard_wrapped_lines(text: &str, width: usize) -> impl Iterator<Item = &str> {
    line_ranges(text, width, true).map(|range| &text[range])
}

fn line_ranges(text: &str, width: usize, hard: bool) -> impl Iterator<Item = Range<usize>> + '_ {
    let width = width.max(1);
    let mut offset = 0;
    text.split('\n').flat_map(move |line| {
        let start = offset;
        offset += line.len() + 1;
        let logical = line.strip_suffix('\r').unwrap_or(line);
        wrap_logical_line(logical, width, hard)
            .map(move |range| start + range.start..start + range.end)
    })
}

fn wrap_logical_line(
    line: &str,
    width: usize,
    hard: bool,
) -> impl Iterator<Item = Range<usize>> + '_ {
    let ascii = !hard && line.is_ascii();
    let mut graphemes = line.grapheme_indices(true).peekable();
    let mut breaks = linebreaks(line).map(|(byte, _)| byte).peekable();
    let mut start = 0;
    let mut used = 0;
    let mut last_break = None;
    let mut finished = false;
    std::iter::from_fn(move || {
        if finished {
            return None;
        }
        // UTF-8 字节数是列宽的上界。短行无需逐个字素和断行位置扫描。
        if line.len() <= width {
            finished = true;
            return Some(0..line.len());
        }
        while let Some(&(byte, symbol)) = graphemes.peek() {
            let cells = str_width(symbol);
            if used > 0 && cells > width.saturating_sub(used) {
                let previous = start;
                if !hard && symbol.chars().all(char::is_whitespace) {
                    // 恰好溢出行尾的分隔空格不占用下一行的首列。
                    graphemes.next();
                    start = byte + symbol.len();
                    used = 0;
                    last_break = None;
                    finished = start == line.len();
                    return Some(previous..byte);
                }
                // 优先在最近的合法位置换行。续行已经扫描过的字素只结转列宽，
                // 不回退迭代器，长单词和无空格的中文段落都只需线性扫描。
                let (end, committed) = last_break.take().unwrap_or((byte, used));
                start = end;
                used -= committed;
                return Some(previous..end);
            }
            graphemes.next();
            used += cells;
            if hard {
                continue;
            }
            let end = byte + symbol.len();
            // 路径、选项和标识符中的 ASCII 标点不另起一行，避免预览与展开时断点漂移。
            let can_break = if ascii {
                symbol.as_bytes()[0].is_ascii_whitespace()
            } else {
                while breaks.next_if(|&offset| offset < end).is_some() {}
                breaks.next_if_eq(&end).is_some()
                    && (!symbol.is_ascii()
                        || symbol.as_bytes()[0].is_ascii_whitespace()
                        || line
                            .as_bytes()
                            .get(end)
                            .is_some_and(|next| !next.is_ascii()))
            };
            if can_break && used > 0 {
                last_break = Some((end, used));
            }
        }
        finished = true;
        Some(start..line.len())
    })
}

/// 用三个句点标记截断，宽度不足时只保留能容纳的句点。
pub fn truncate_to_width(text: &str, max_width: usize) -> String {
    truncate_with_marker(text, max_width, "...")
}

/// 用省略号标记截断。宽歧义模式下省略号本身占两列。
pub fn truncate_to_ellipsis(text: &str, max_width: usize) -> String {
    truncate_with_marker(text, max_width, "…")
}

fn truncate_with_marker(text: &str, max_width: usize, marker: &str) -> String {
    if max_width == 0 {
        return String::new();
    }
    if str_width(text) <= max_width {
        return text.to_string();
    }
    let Some(budget) = max_width.checked_sub(str_width(marker)) else {
        return ".".repeat(max_width);
    };
    let mut end = 0;
    let mut used = 0usize;
    for symbol in text.graphemes(true) {
        // 单字符沿用终端特殊符号的保守列宽，多码点字素按整体计宽。
        let first = symbol.chars().next().expect("nonempty grapheme");
        let width = if first.len_utf8() == symbol.len() {
            terminal_char_width(first)
        } else {
            str_width(symbol)
        };
        if width > budget - used {
            break;
        }
        used += width;
        end += symbol.len();
    }
    format!("{}{marker}", &text[..end])
}

/// Display width of a string, under the process-wide policy.
///
/// Named after `unicode_width::UnicodeWidthStr` so swapping the import is
/// the whole edit at a call site.
pub trait WidthStr {
    /// Width in terminal cells.
    fn width(&self) -> usize;
}

impl WidthStr for str {
    fn width(&self) -> usize {
        str_width(self)
    }
}

/// Display width of a character, under the process-wide policy.
pub trait WidthChar {
    /// Width in terminal cells, or `None` for a control character.
    fn width(self) -> Option<usize>;
}

impl WidthChar for char {
    fn width(self) -> Option<usize> {
        char_width(self)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::RwLock;

    use super::*;

    /// `AMBIGUOUS_WIDE` is process-wide, and `…` (U+2026) is East Asian
    /// Ambiguous. Tests that rely on the default narrow policy take a shared
    /// read lock so they still run concurrently with each other, while the
    /// policy-flipping test takes the exclusive write lock and always resets
    /// the flag on drop.
    static POLICY_LOCK: RwLock<()> = RwLock::new(());

    struct ResetPolicy;
    impl Drop for ResetPolicy {
        fn drop(&mut self) {
            set_ambiguous_wide(false);
        }
    }

    /// The setting is process-wide, so the test that flips it holds the
    /// exclusive write lock — concurrent tests measuring `…` would otherwise
    /// observe the temporary wide policy.
    #[test]
    fn ambiguous_characters_follow_the_policy_and_nothing_else_moves() {
        let _write = POLICY_LOCK.write().unwrap_or_else(|e| e.into_inner());
        let _reset = ResetPolicy;
        // Both of the characters terminal session rows are built from, and
        // a CJK quote, which is ambiguous too.
        let ambiguous = "—·“";
        // Unambiguous neighbours: ASCII is always one, a CJK ideograph is
        // always two, and a combining mark is always zero.
        let settled = "a漢\u{0301}";

        set_ambiguous_wide(false);
        assert!(!ambiguous_is_wide());
        assert_eq!(str_width(ambiguous), 3);
        assert_eq!(char_width('—'), Some(1));
        assert_eq!(str_width(settled), 3);

        set_ambiguous_wide(true);
        assert!(ambiguous_is_wide());
        assert_eq!(str_width(ambiguous), 6);
        assert_eq!(char_width('—'), Some(2));
        assert_eq!(str_width(settled), 3, "only the ambiguous block moves");

        // The traits read the same setting as the functions.
        assert_eq!(WidthStr::width(ambiguous), 6);
        assert_eq!(WidthChar::width('·'), Some(2));

        set_ambiguous_wide(false);
        assert_eq!(WidthStr::width(ambiguous), 3);
        assert_eq!(WidthChar::width('·'), Some(1));
    }

    #[test]
    fn terminal_wide_exceptions_match_the_pinned_set() {
        for ch in ['\u{23F8}', '\u{23F9}', '\u{23FA}', '\u{25B6}', '\u{2714}'] {
            assert!(is_likely_wide_in_terminal(ch), "{ch}");
        }
        for ch in [
            '\u{23F5}', '\u{23F6}', '\u{23F7}', '\u{23FB}', '\u{25B5}', '\u{25B7}', '\u{2713}',
            '\u{2715}', 'a', '漢',
        ] {
            assert!(!is_likely_wide_in_terminal(ch), "{ch}");
        }
    }

    #[test]
    fn terminal_symbol_padding_adds_one_space_per_exception() {
        assert_eq!(pad_wide_symbol("a⏸▶✔z"), "a⏸▶✔z   ");
    }

    #[test]
    fn terminal_symbol_padding_leaves_other_characters_unchanged() {
        assert_eq!(pad_wide_symbol("a⏵漢"), "a⏵漢");
    }

    #[test]
    fn a_control_character_has_no_width() {
        let _read = POLICY_LOCK.read().unwrap_or_else(|e| e.into_inner());
        assert_eq!(char_width('\u{1}'), None);
    }

    #[test]
    fn halfwidth_sound_marks_match_terminal_cells() {
        let _read = POLICY_LOCK.read().unwrap_or_else(|e| e.into_inner());
        assert_eq!(char_width('ﾞ'), Some(1));
        assert_eq!(char_width('ﾟ'), Some(1));
        assert_eq!(str_width("ｶﾞﾊﾟ"), 4);
        assert_eq!(str_width("ｶ\u{3099}ﾊ\u{309a}"), 2);
        assert_eq!(truncate_to_ellipsis("ｶﾞﾊﾟ", 3), "ｶﾞ…");
    }

    #[test]
    fn truncation_keeps_short_text_and_marks_what_it_cut() {
        let _read = POLICY_LOCK.read().unwrap_or_else(|e| e.into_inner());
        assert_eq!(truncate_to_width("hello", 10), "hello");
        assert_eq!(truncate_to_width("hello world", 8), "hello...");
        assert_eq!(truncate_to_width("hello", 0), "");
        // Below the ellipsis's own width there is only room for dots.
        assert_eq!(truncate_to_width("hello", 2), "..");
    }

    #[test]
    fn truncation_never_leaves_half_a_grapheme() {
        let _read = POLICY_LOCK.read().unwrap_or_else(|e| e.into_inner());
        for symbol in ["e\u{301}", "👩🏽‍💻", "🇨🇳", "❤️", "👍🏾"] {
            let text = format!("{symbol}abcdef");
            let width = str_width(symbol);
            assert_eq!(truncate_to_width(&text, width + 3), format!("{symbol}..."));
            assert_eq!(truncate_to_ellipsis(&text, width + 1), format!("{symbol}…"));
            assert_eq!(truncate_to_width(&text, width + 2), "...");
            assert_eq!(truncate_to_ellipsis(&text, width), "…");
        }
    }

    #[test]
    fn byte_offsets_snap_to_extended_graphemes() {
        let _read = POLICY_LOCK.read().unwrap_or_else(|e| e.into_inner());
        let text = "a中e\u{301}👩🏽‍💻🇨🇳🇯🇵❤️b";
        for (start, symbol) in text.grapheme_indices(true) {
            for byte in start..start + symbol.len() {
                assert_eq!(floor_grapheme_boundary(text, byte), start, "byte {byte}");
            }
        }
        assert_eq!(floor_grapheme_boundary(text, usize::MAX), text.len());
        assert_eq!(floor_grapheme_boundary("", 3), 0);
    }

    #[test]
    fn wrapped_ranges_match_screen_columns_and_utf8_offsets() {
        let _read = POLICY_LOCK.read().unwrap_or_else(|e| e.into_inner());
        fn rows(text: &str, width: usize) -> Vec<&str> {
            wrapped_line_ranges(text, width)
                .map(|range| &text[range])
                .collect()
        }
        assert_eq!(rows("你好世界", 3), ["你", "好", "世", "界"]);
        assert_eq!(rows("a\r\n\n👩🏽‍💻e\u{301}\n", 3), ["a", "", "👩🏽‍💻e\u{301}", ""]);
        assert_eq!(rows("ab cd", 2), ["ab", "cd"]);
        assert_eq!(rows("hello world", 10), ["hello ", "world"]);
        assert_eq!(rows("/src/main-rs", 6), ["/src/m", "ain-rs"]);
        assert_eq!(rows("FAIL-xxxxxxxx-TAIL", 10), ["FAIL-xxxxx", "xxx-TAIL"]);
        assert_eq!(byte_offset_at_column("👩🏽‍💻b", 1), 0);
        assert_eq!(byte_offset_at_column("👩🏽‍💻b", 2), "👩🏽‍💻".len());
    }

    #[test]
    fn long_unbroken_output_roundtrips_without_missing_columns() {
        let _read = POLICY_LOCK.read().unwrap_or_else(|e| e.into_inner());
        let text = "中文👩🏽‍💻e\u{301}ｶﾞ".repeat(4096);
        let mut end = 0;
        for range in wrapped_line_ranges(&text, 17) {
            assert_eq!(range.start, end);
            assert!(!range.is_empty());
            assert!(str_width(&text[range.clone()]) <= 17);
            end = range.end;
        }
        assert_eq!(end, text.len());
    }

    #[test]
    fn hard_wrapping_keeps_spaces_and_does_not_split_an_emoji() {
        let _read = POLICY_LOCK.read().unwrap_or_else(|e| e.into_inner());
        let text = "ab  👩🏽‍💻  中文";
        let rows = hard_wrapped_lines(text, 3).collect::<Vec<_>>();
        assert_eq!(rows, ["ab ", " 👩🏽‍💻", "  ", "中", "文"]);
        assert_eq!(rows.concat(), text);
    }

    /// The two wide-character rules disagree on purpose, and truncation
    /// is the side that counts the triangles.
    #[test]
    fn truncation_counts_a_triangle_the_padding_rule_leaves_alone() {
        let _read = POLICY_LOCK.read().unwrap_or_else(|e| e.into_inner());
        assert!(!is_likely_wide_in_terminal('\u{23F5}'));
        assert_eq!(terminal_char_width('\u{23F5}'), 2);
        assert_eq!(terminal_char_width('a'), 1);
    }

    /// A double-width character is measured in cells, not in chars.
    #[test]
    fn truncation_measures_wide_characters_in_cells() {
        let _read = POLICY_LOCK.read().unwrap_or_else(|e| e.into_inner());
        assert_eq!(truncate_to_width("漢字漢字", 8), "漢字漢字");
        assert_eq!(truncate_to_width("漢字漢字", 7), "漢字...");
    }

    /// The one-cell ellipsis spends one column on the marker, not three,
    /// so it keeps two more characters than its `...` sibling at the
    /// same width.
    #[test]
    fn the_one_cell_ellipsis_keeps_what_the_three_dot_one_cuts() {
        let _read = POLICY_LOCK.read().unwrap_or_else(|e| e.into_inner());
        assert_eq!(truncate_to_ellipsis("hello", 10), "hello");
        assert_eq!(truncate_to_ellipsis("hello", 5), "hello");
        assert_eq!(truncate_to_ellipsis("hello world", 8), "hello w…");
    }

    /// Nothing fits in no columns, and the `…` marker is itself one cell
    /// wide, so neither the input nor the marker may come back.
    #[test]
    fn zero_width_truncates_to_nothing_rather_than_overflowing() {
        let _read = POLICY_LOCK.read().unwrap_or_else(|e| e.into_inner());
        assert_eq!(truncate_to_ellipsis("hello", 0), "");
        assert_eq!(truncate_to_ellipsis("", 0), "");
        // One column holds the marker and nothing else.
        assert_eq!(truncate_to_ellipsis("hello", 1), "…");
    }

    /// Once a row is being cut, `⏵` costs two cells — the wide rule,
    /// not the narrower padding set `is_likely_wide_in_terminal`
    /// answers for. Using the padding set here keeps one character too
    /// many and overruns the column.
    ///
    /// The fits-check above it stays on the plain policy, which is the
    /// same asymmetry [`truncate_to_width`] has: deciding *whether* to
    /// cut asks the terminal's own width, deciding *where* asks the
    /// pessimistic one.
    #[test]
    fn the_ellipsis_form_counts_a_triangle_as_two_cells_once_it_cuts() {
        let _read = POLICY_LOCK.read().unwrap_or_else(|e| e.into_inner());
        // Five by the plain policy, so nothing is cut.
        assert_eq!(truncate_to_ellipsis("\u{23F5}abcd", 5), "\u{23F5}abcd");
        // Cutting to four leaves three columns: the triangle takes two
        // of them, so only one character follows it.
        assert_eq!(truncate_to_ellipsis("\u{23F5}abcd", 4), "\u{23F5}a…");
        // The narrower rule would keep two and overrun by one.
        assert_ne!(truncate_to_ellipsis("\u{23F5}abcd", 4), "\u{23F5}ab…");
    }

    /// Wide characters are measured in cells here too, and a cut that
    /// would land mid-character stops before it.
    #[test]
    fn the_ellipsis_form_measures_wide_characters_in_cells() {
        let _read = POLICY_LOCK.read().unwrap_or_else(|e| e.into_inner());
        assert_eq!(truncate_to_ellipsis("漢字漢字", 8), "漢字漢字");
        assert_eq!(truncate_to_ellipsis("漢字漢字", 7), "漢字漢…");
        assert_eq!(truncate_to_ellipsis("漢字漢字", 6), "漢字…");
    }
}
