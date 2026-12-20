//! 上游 Ratatui 在布局、单元格和增量重绘中采用相同的窄歧义策略。
//! 这里同时验证应用层测量和实际绘制，避免中文 locale 只改变其中一个环节。

use ratatui::buffer::{Buffer, CellWidth};
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::Line;

fn row(text: &str) -> Buffer {
    let mut buffer = Buffer::empty(Rect::new(0, 0, 18, 1));
    buffer.set_string(0, 0, text, Style::default());
    buffer
}

#[test]
fn measurement_and_incremental_updates_share_the_same_columns() {
    for prefix in ["·", "—", "──", "e\u{301}", "中", "中文", "👩🏽‍💻", "ｶﾞ", "a·漢"]
    {
        let width = rebon_width::str_width(prefix);
        let before = row(&format!("{prefix}ed"));
        let after = row(&format!("{prefix}9 min"));
        assert_eq!(prefix.cell_width() as usize, width, "{prefix}");
        assert_eq!(before[(width as u16, 0)].symbol(), "e", "{prefix}");
        assert_eq!(after[(width as u16, 0)].symbol(), "9", "{prefix}");
        assert_eq!(
            before.diff_iter(&after).next().unwrap().0 as usize,
            width,
            "{prefix}"
        );
        assert!(after.diff_iter(&after).next().is_none());
    }
}

#[test]
fn mixed_text_and_a_shorter_redraw_leave_no_wide_shadow_cells() {
    let before = row("·中文 stopped");
    let after = row("· x");
    assert_eq!(Line::from("·中文").width(), 5);
    assert_eq!(before[(2, 0)].symbol(), " ");
    assert_eq!(before[(4, 0)].symbol(), " ");
    let mut screen = before.clone();
    for (x, y, cell) in before.diff_iter(&after) {
        screen[(x, y)] = cell.clone();
    }
    assert_eq!(screen, after);
}
