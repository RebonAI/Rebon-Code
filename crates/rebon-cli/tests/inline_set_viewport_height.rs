//! 应用层实时区域与原生终端历史的交界。测试直接走生产代码与上游 TestBackend。

#[path = "../src/tui/inline_viewport.rs"]
mod inline_viewport;

use ratatui::{
    backend::{Backend, TestBackend},
    buffer::{Buffer, CellWidth},
    layout::Rect,
    text::Line,
    widgets::{Paragraph, Widget},
    Terminal,
};

use inline_viewport::{insert, open, resize, rewind};

fn row(buf: &Buffer, y: u16) -> String {
    let mut text = String::new();
    let mut x = 0;
    while x < buf.area.width {
        let cell = &buf[(x, y)];
        text.push_str(cell.symbol());
        x += cell.cell_width().max(1);
    }
    text.trim_end().to_string()
}

fn history(terminal: &Terminal<TestBackend>) -> Vec<String> {
    let backend = terminal.backend();
    [backend.scrollback(), backend.buffer()]
        .into_iter()
        .flat_map(|buf| (0..buf.area.height).map(|y| row(buf, y)))
        .collect()
}

fn commit(terminal: &mut Terminal<TestBackend>, lines: &[&str]) {
    insert(terminal, lines.len() as u16, |buf| {
        Paragraph::new(lines.iter().copied().map(Line::raw).collect::<Vec<_>>())
            .render(buf.area, buf);
    })
    .unwrap();
}

#[test]
fn opens_at_the_shell_cursor_scrolling_only_for_missing_space() {
    let mut backend = TestBackend::with_lines(["prompt", "row 1 ", "row 2 ", "row 3 ", "      "]);
    backend.set_cursor_position((2, 4)).unwrap();
    let mut terminal = open(backend, 3).unwrap();
    assert_eq!(terminal.get_frame().area(), Rect::new(0, 2, 6, 3));
    assert_eq!(terminal.backend().scrollback().area.height, 2);
    assert_eq!(
        &history(&terminal)[..4],
        ["prompt", "row 1", "row 2", "row 3"]
    );
}

#[test]
fn grow_shrink_and_redraw_clear_only_the_released_live_rows() {
    let mut terminal = open(TestBackend::new(16, 10), 3).unwrap();
    commit(&mut terminal, &["first", "second", "third", "fourth"]);
    resize(&mut terminal, 8).unwrap();
    assert_eq!(terminal.get_frame().area(), Rect::new(0, 2, 16, 8));
    assert_eq!(terminal.backend().scrollback().area.height, 2);
    for _ in 0..4 {
        terminal
            .draw(|frame| frame.render_widget(Paragraph::new(("详情\n").repeat(8)), frame.area()))
            .unwrap();
        resize(&mut terminal, 3).unwrap();
        assert_eq!(terminal.get_frame().area(), Rect::new(0, 2, 16, 3));
        terminal
            .draw(|frame| frame.render_widget("简洁", frame.area()))
            .unwrap();
        let rows = history(&terminal);
        assert_eq!(&rows[..5], ["first", "second", "third", "fourth", "简洁"]);
        assert!(rows[5..].iter().all(String::is_empty), "{rows:?}");
        resize(&mut terminal, 8).unwrap();
    }
    assert_eq!(terminal.backend().scrollback().area.height, 2);
}

#[test]
fn commit_after_shrink_reuses_freed_rows_and_tracks_new_content() {
    let mut terminal = open(TestBackend::new(12, 8), 6).unwrap();
    commit(&mut terminal, &["one", "two"]);
    terminal
        .draw(|frame| frame.render_widget(Paragraph::new("old\n".repeat(6)), frame.area()))
        .unwrap();
    resize(&mut terminal, 3).unwrap();
    commit(&mut terminal, &["three", "four", "five"]);
    terminal
        .draw(|frame| frame.render_widget("input", frame.area()))
        .unwrap();
    assert_eq!(terminal.backend().scrollback().area.height, 0);
    assert_eq!(
        history(&terminal),
        ["one", "two", "three", "four", "five", "input", "", ""]
    );
}

#[test]
fn history_larger_than_a_screen_keeps_exact_order_and_unicode() {
    let lines = [
        "中文a", "粘贴", "e\u{301}", "😄!", "bravo", "", "汉字", "tail",
    ];
    for live in [1, 3, 5] {
        let mut terminal = open(TestBackend::new(16, 5), live).unwrap();
        commit(&mut terminal, &lines);
        terminal
            .draw(|frame| frame.render_widget("next", frame.area()))
            .unwrap();
        let rows = history(&terminal);
        assert_eq!(&rows[..lines.len()], lines);
        assert_eq!(rows[lines.len()], "next");
        assert_eq!(terminal.get_frame().area().height, live);
    }
}

#[test]
fn paged_commit_uses_full_width_offsets_and_a_single_screen_of_cells() {
    let mut terminal = open(TestBackend::new(7, 113), 4).unwrap();
    let total = usize::from(u16::MAX) + 9;
    let mut written = 0;
    let inserted = inline_viewport::insert_pages(&mut terminal, total, |offset, buf| {
        assert_eq!(offset, written);
        assert!(buf.content.len() <= 7 * 113);
        for y in 0..buf.area.height {
            buf.set_string(0, y, written.to_string(), ratatui::style::Style::new());
            written += 1;
        }
    })
    .unwrap();
    assert!(inserted);
    assert_eq!(written, total);
    let rows = history(&terminal);
    assert_eq!(rows.len(), total + 4);
    for (index, actual) in rows[..total].iter().enumerate() {
        assert_eq!(actual, &index.to_string());
    }
}

#[test]
fn commits_keep_color_and_osc8_forced_width_across_a_scroll_boundary() {
    use std::num::NonZeroU16;

    use ratatui::{buffer::CellDiffOption, style::Color};

    let mut terminal = open(TestBackend::new(5, 2), 2).unwrap();
    let link = "\x1b]8;;https://example.test\x07字\x1b]8;;\x07";
    insert(&mut terminal, 3, |buf| {
        buf[(0, 1)]
            .set_symbol(link)
            .set_fg(Color::Green)
            .set_diff_option(CellDiffOption::ForcedWidth(NonZeroU16::new(2).unwrap()));
        buf[(1, 1)].set_symbol("covered");
        buf[(2, 1)].set_symbol("x");
        buf[(0, 2)].set_symbol("z").set_bg(Color::Blue);
    })
    .unwrap();
    let history = terminal.backend().scrollback();
    assert_eq!(history[(0, 1)].fg, Color::Green);
    assert_eq!(history[(1, 1)].symbol(), " ");
    assert_eq!(row(history, 1), format!("{link}x"));
    assert_eq!(history[(0, 2)].bg, Color::Blue);
}

#[test]
fn mixed_commit_sizes_never_duplicate_a_row_or_push_an_old_prompt_into_history() {
    for screen_height in 1..=8 {
        for live in 1..=screen_height {
            let mut terminal = open(TestBackend::new(12, screen_height), live).unwrap();
            let mut expected = Vec::new();
            for count in [1, 3, 8, 2, 17, 1] {
                terminal
                    .draw(|frame| frame.render_widget("editor", frame.area()))
                    .unwrap();
                let first = expected.len();
                expected.extend((first..first + count).map(|index| format!("行{index}")));
                let rows: Vec<_> = expected[first..].iter().map(String::as_str).collect();
                commit(&mut terminal, &rows);
                let actual = history(&terminal);
                assert_eq!(&actual[..expected.len()], expected);
                assert!(actual[expected.len()..].iter().all(String::is_empty));
            }
        }
    }
}

#[test]
fn repeated_full_screen_commits_invalidate_previously_identical_prompt() {
    let mut terminal = open(TestBackend::new(12, 3), 5).unwrap();
    assert_eq!(terminal.get_frame().area().height, 3);
    for line in ["一", "二", "三"] {
        terminal
            .draw(|frame| frame.render_widget("input", frame.area()))
            .unwrap();
        commit(&mut terminal, &[line]);
    }
    terminal
        .draw(|frame| frame.render_widget("input", frame.area()))
        .unwrap();
    assert_eq!(history(&terminal), ["一", "二", "三", "input", "", ""]);
}

#[test]
fn physical_resize_does_not_depend_on_the_last_ime_cursor_or_erase_history() {
    let mut terminal = open(TestBackend::new(20, 9), 4).unwrap();
    commit(&mut terminal, &["banner"]);
    terminal
        .draw(|frame| frame.render_widget(Paragraph::new("old\n".repeat(4)), frame.area()))
        .unwrap();
    terminal.backend_mut().set_cursor_position((7, 4)).unwrap();
    terminal.backend_mut().resize(12, 7);
    resize(&mut terminal, 4).unwrap();
    assert_eq!(terminal.get_frame().area(), Rect::new(0, 1, 12, 4));
    assert_eq!(row(terminal.backend().buffer(), 0), "banner");
    assert!(history(&terminal)[1..].iter().all(String::is_empty));
    terminal.backend_mut().resize(12, 3);
    resize(&mut terminal, 4).unwrap();
    assert_eq!(terminal.get_frame().area(), Rect::new(0, 0, 12, 3));
    terminal.backend_mut().resize(18, 9);
    resize(&mut terminal, 4).unwrap();
    assert_eq!(terminal.get_frame().area(), Rect::new(0, 0, 18, 4));
}

#[test]
fn reset_reanchors_a_page_at_the_new_width_without_intermediate_scroll() {
    let mut terminal = open(TestBackend::new(18, 8), 4).unwrap();
    commit(&mut terminal, &["old", "page"]);
    terminal.backend_mut().resize(14, 6);
    rewind(&mut terminal, 0, 1).unwrap();
    assert_eq!(terminal.get_frame().area(), Rect::new(0, 0, 14, 1));
    assert_eq!(terminal.backend().scrollback().area.height, 0);
    commit(&mut terminal, &["new"]);
    resize(&mut terminal, 3).unwrap();
    assert_eq!(terminal.get_frame().area(), Rect::new(0, 1, 14, 3));
    assert_eq!(history(&terminal), ["new", "", "", "", "", ""]);
}

#[test]
fn switching_pages_does_not_purge_the_shell_scrollback() {
    let mut terminal = open(TestBackend::new(10, 4), 2).unwrap();
    commit(&mut terminal, &["shell", "history", "old", "page"]);
    let earlier = terminal.backend().scrollback().clone();
    assert_eq!(row(&earlier, 0), "shell");
    rewind(&mut terminal, 0, 1).unwrap();
    commit(&mut terminal, &["new", "page"]);
    assert_eq!(terminal.backend().scrollback(), &earlier);
    assert_eq!(
        history(&terminal),
        ["shell", "history", "new", "page", "", ""]
    );
}

#[test]
fn replacing_a_header_keeps_the_shell_history_above_it() {
    let mut terminal = open(TestBackend::new(16, 7), 3).unwrap();
    commit(&mut terminal, &["earlier", "shell", "old", "title"]);
    for width in [12, 16, 12] {
        terminal.backend_mut().resize(width, 7);
        rewind(&mut terminal, 2, 3).unwrap();
        commit(&mut terminal, &["new", "title"]);
        let rows = history(&terminal);
        assert_eq!(rows[0], "earlier");
        assert_eq!(&rows[2..4], ["new", "title"]);
        assert_eq!(terminal.backend().scrollback().area.height, 0);
        assert!(rows[4..].iter().all(String::is_empty), "{rows:?}");
    }
}

#[test]
fn width_change_between_measure_and_paint_defers_the_commit_without_blank_rows() {
    let mut terminal = open(TestBackend::new(12, 5), 2).unwrap();
    commit(&mut terminal, &["one"]);
    terminal.backend_mut().resize(6, 5);
    insert(&mut terminal, 1, |_| panic!("measurement is obsolete")).unwrap();
    assert_eq!(terminal.get_frame().area().y, 1);
    assert_eq!(terminal.backend().scrollback().area.height, 0);
    resize(&mut terminal, 2).unwrap();
    commit(&mut terminal, &["second", "line"]);
    assert_eq!(history(&terminal), ["one", "second", "line", "", ""]);
}

#[test]
fn zero_sized_window_defers_paint_and_recovers() {
    let mut terminal = open(TestBackend::new(0, 0), 4).unwrap();
    insert(&mut terminal, 6, |_| panic!("nothing can be drawn")).unwrap();
    terminal.backend_mut().resize(12, 3);
    resize(&mut terminal, 4).unwrap();
    commit(&mut terminal, &["line"]);
    assert_eq!(history(&terminal), ["line", "", "", ""]);
}
