use super::*;

use ratatui::{backend::TestBackend, Terminal};

fn draw(screen: &Screen, focused: bool) -> Terminal<TestBackend> {
    let (width, height) = screen.size();
    let area = Rect::new(2, 1, width, height);
    let mut terminal = Terminal::new(TestBackend::new(width + 4, height + 2)).unwrap();
    terminal.draw(|f| paint(f, area, screen, focused)).unwrap();
    terminal
}

fn row(terminal: &Terminal<TestBackend>, y: u16) -> String {
    let buf = terminal.backend().buffer();
    (2..buf.area.right() - 2)
        .map(|x| buf[(x, y + 1)].symbol())
        .collect::<String>()
        .trim_end()
        .to_owned()
}

#[test]
fn combines_graphemes_and_retains_original_terminal_columns() {
    let mut screen = Screen::new(22, 2);
    for byte in "中e\u{301}👩‍💻A🇨🇳B\u{200b}C".as_bytes() {
        screen.feed(&[*byte]);
    }
    let terminal = draw(&screen, true);
    let buf = terminal.backend().buffer();
    let symbol = |col: u16| buf[(2 + col, 1)].symbol();
    assert_eq!(symbol(0), "中");
    assert_eq!(symbol(1), " ");
    assert_eq!(symbol(2), "e\u{301}");
    assert_eq!(symbol(3), "👩‍💻");
    assert_eq!(symbol(7), "A");
    assert_eq!(symbol(8), "🇨🇳");
    assert_eq!(symbol(10), "B");
    assert_eq!(symbol(11), "C");
    assert_eq!(terminal.backend().cursor_position(), Position::new(14, 1));
}

#[test]
fn a_wide_glyph_wrapped_at_the_margin_never_overwrites_the_next_row() {
    let mut screen = Screen::new(5, 2);
    screen.feed("abcd汉E".as_bytes());
    let terminal = draw(&screen, true);
    assert_eq!(row(&terminal, 0), "abcd");
    assert_eq!(row(&terminal, 1), "汉 E");
    assert_eq!(terminal.backend().cursor_position(), Position::new(5, 2));

    screen.resize(4, 2);
    screen.feed("\x1b[2J\x1b[Hab字".as_bytes());
    let terminal = draw(&screen, true);
    assert_eq!(row(&terminal, 0), "ab字");
    assert_eq!(row(&terminal, 1), "");
    // 最后一格是宽字符的占位格，光标应在字首。
    assert_eq!(terminal.backend().cursor_position(), Position::new(4, 1));
}

#[test]
fn variation_selector_never_skips_the_next_grid_cell() {
    let mut screen = Screen::new(5, 1);
    screen.feed("♥️x".as_bytes());
    let terminal = draw(&screen, true);
    let buf = terminal.backend().buffer();
    assert_eq!(buf[(2, 1)].symbol(), "♥️");
    assert_eq!(buf[(2, 1)].cell_width(), 1);
    assert_eq!(buf[(3, 1)].symbol(), "x");
}

#[test]
fn respects_rgb_ansi_overrides_and_text_attributes() {
    let mut screen = Screen::new(12, 2);
    screen.feed(b"\x1b]4;1;#123456\x07\x1b[31;104mA\x1b[38;5;171;48;2;8;9;10mB");
    screen.feed(b"\x1b[0;1;2;3;4;7;9;58;5;45mC\x1b[0mD");
    let terminal = draw(&screen, true);
    let buf = terminal.backend().buffer();
    assert_eq!(buf[(2, 1)].fg, Color::Rgb(0x12, 0x34, 0x56));
    assert_eq!(buf[(2, 1)].bg, Color::Indexed(12));
    assert_eq!(buf[(3, 1)].fg, Color::Indexed(171));
    assert_eq!(buf[(3, 1)].bg, Color::Rgb(8, 9, 10));
    assert_eq!(buf[(4, 1)].underline_color, Color::Indexed(45));
    assert_eq!(
        buf[(4, 1)].modifier,
        Modifier::BOLD
            | Modifier::DIM
            | Modifier::ITALIC
            | Modifier::UNDERLINED
            | Modifier::REVERSED
            | Modifier::CROSSED_OUT
    );
    assert_eq!(buf[(5, 1)].fg, Color::Reset);
    assert!(buf[(5, 1)].modifier.is_empty());
}

#[test]
fn selection_toggles_inverse_without_destroying_base_colors() {
    let mut src = VtCell {
        fg: VtColor::Indexed(91),
        ..VtCell::default()
    };
    for (inverse, selected) in [(false, true), (true, true), (true, false)] {
        src.flags.set(Flags::INVERSE, inverse);
        let mut cell = Cell::default();
        apply_style(&mut cell, &src, &Colors::default(), selected);
        assert_eq!(
            cell.modifier.contains(Modifier::REVERSED),
            inverse ^ selected
        );
        assert_eq!(cell.fg, Color::Indexed(91));
    }
}

#[test]
fn hidden_text_tabs_and_osc_payloads_are_not_reprinted() {
    let mut screen = Screen::new(35, 2);
    screen.feed("\x1b[8m密钥\x1b[0m!\t".as_bytes());
    screen.feed(b"\x1b]8;;https://example.com\x07link\x1b]8;;\x07\x1b]52;c;YWJj\x07");
    let terminal = draw(&screen, true);
    assert_eq!(row(&terminal, 0), "    !   link");
    assert!(terminal
        .backend()
        .buffer()
        .content
        .iter()
        .all(|c| !c.symbol().chars().any(char::is_control)));
}

#[test]
fn clips_wide_glyphs_and_cursor_at_the_viewport_edge() {
    let mut screen = Screen::new(6, 2);
    screen.feed("a漢b".as_bytes());
    let mut terminal = Terminal::new(TestBackend::new(6, 2)).unwrap();
    terminal
        .draw(|f| {
            f.buffer_mut()
                .set_string(0, 0, "######", ratatui::style::Style::default());
            paint(f, Rect::new(2, 0, 2, 1), &screen, true);
            paint(f, Rect::new(5, 2, 0, 0), &screen, true);
        })
        .unwrap();
    terminal.backend().assert_buffer_lines(["##a ##", "      "]);
    assert!(!terminal.backend().cursor_visible());
}

#[test]
fn alternate_screen_scroll_history_and_cursor_visibility_are_independent() {
    let mut screen = Screen::new(8, 2);
    screen.feed(b"one\r\ntwo\r\nthree");
    screen.scroll(1);
    let terminal = draw(&screen, true);
    assert_eq!(row(&terminal, 0), "one");
    assert_eq!(row(&terminal, 1), "two");
    assert!(!terminal.backend().cursor_visible());
    screen.scroll(0);
    screen.feed(b"\x1b[?1049h\x1b[Halt\x1b[?25l");
    let alt = draw(&screen, true);
    assert_eq!(row(&alt, 0), "alt");
    assert!(!alt.backend().cursor_visible());
    screen.feed(b"\x1b[?25h\x1b[?1049l");
    let terminal = draw(&screen, true);
    assert_eq!(row(&terminal, 0), "two");
    assert_eq!(row(&terminal, 1), "three");
    assert!(terminal.backend().cursor_visible());
    assert_eq!(terminal.backend().cursor_position(), Position::new(7, 2));
    assert!(!draw(&screen, false).backend().cursor_visible());
}

#[test]
fn rewrites_and_erases_clear_wide_and_annotated_content() {
    let mut screen = Screen::new(9, 2);
    screen.feed("\x1b[44m测试abc".as_bytes());
    let mut terminal = draw(&screen, true);
    screen.feed(b"\r\x1b[0m\x1b[Kdone");
    terminal
        .draw(|f| paint(f, Rect::new(2, 1, 9, 2), &screen, true))
        .unwrap();
    assert_eq!(row(&terminal, 0), "done");
    assert!(terminal
        .backend()
        .buffer()
        .content
        .iter()
        .all(|cell| cell.bg == Color::Reset));
}
