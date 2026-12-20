//! 按 PTY 的物理列绘制。宿主只接收解析后的单元格，不执行子进程的控制序列。

use std::num::NonZeroU16;

use ratatui::{
    buffer::{Buffer, Cell, CellDiffOption, CellWidth},
    layout::{Position, Rect},
    style::{Color, Modifier},
    widgets::Clear,
    Frame,
};
use rebon_agent_terminal::{
    screen::Screen,
    vt::{
        grid::Indexed,
        index::{Column, Line, Point},
        term::{
            cell::{Cell as VtCell, Flags},
            color::Colors,
        },
        vte::ansi::{Color as VtColor, CursorShape, NamedColor},
    },
};
use unicode_segmentation::UnicodeSegmentation;

pub(super) fn paint(frame: &mut Frame, area: Rect, screen: &Screen, show_cursor: bool) {
    let clip = frame.area().intersection(area);
    if clip.is_empty() {
        return;
    }
    frame.render_widget(Clear, clip);
    let term = screen.term();
    let content = term.renderable_content();
    let (cols, rows) = screen.size();
    let cursor = content.cursor;
    let focused = show_cursor && content.display_offset == 0;
    let mut row = RowText::default();
    let buf = frame.buffer_mut();
    for y in clip.top()..clip.bottom().min(area.y.saturating_add(rows)) {
        // 回滚时，首行在 Alacritty 的坐标系中为负数。
        let line = Line(i32::from(y - area.y) - content.display_offset as i32);
        let cells = &term.grid()[line];
        row.clear();
        for col in 0..cols {
            let column = Column(usize::from(col));
            let src = &cells[column];
            row.push(src, col);
            let x = area.x.saturating_add(col);
            if x < clip.left() || x >= clip.right() {
                continue;
            }
            let selected = content.selection.is_some_and(|selection| {
                let indexed = Indexed {
                    point: Point::new(line, column),
                    cell: src,
                };
                let shape = if focused {
                    cursor.shape
                } else {
                    CursorShape::Hidden
                };
                selection.contains_cell(&indexed, cursor.point, shape)
            });
            apply_style(&mut buf[(x, y)], src, content.colors, selected);
        }
        row.draw(buf, y, area.x, cols, clip);
    }

    if focused && cursor.shape != CursorShape::Hidden {
        let position = Position::new(
            area.x.saturating_add(cursor.point.column.0 as u16),
            area.y.saturating_add(cursor.point.line.0 as u16),
        );
        if clip.contains(position) {
            frame.set_cursor_position(position);
        }
    }
}

/// Alacritty 可把一个 ZWJ 表情分配到多个网格单元。按行合成字素簇，
/// 保留每个网格单元的起始列，避免下一字符跟着合并后的显示宽度左移。
#[derive(Default)]
struct RowText {
    text: String,
    columns: Vec<(usize, u16)>,
}

impl RowText {
    fn clear(&mut self) {
        self.text.clear();
        self.columns.clear();
    }

    fn push(&mut self, cell: &VtCell, col: u16) {
        if cell.flags.contains(Flags::WIDE_CHAR_SPACER) {
            return;
        }
        self.columns.push((self.text.len(), col));
        if cell
            .flags
            .intersects(Flags::HIDDEN | Flags::LEADING_WIDE_CHAR_SPACER)
            || cell.c.is_control()
        {
            self.text.push(' ');
            return;
        }
        self.text.push(cell.c);
        if let Some(marks) = cell.zerowidth() {
            self.text.extend(marks.iter().filter(|ch| !ch.is_control()));
        }
    }

    fn draw(&mut self, buf: &mut Buffer, y: u16, origin: u16, cols: u16, clip: Rect) {
        self.columns.push((self.text.len(), cols));
        let mut index = 0;
        // 行尾空白的背景、下划线等已按物理单元绘制，跳过空白区的分词。
        for (start, glyph) in self.text.trim_end_matches(' ').grapheme_indices(true) {
            // U+200B 等独立零宽标记在 VT 中附着于前一个单元，不另占列。
            let next = start + glyph.len();
            if self.columns[index].0 >= next {
                continue;
            }
            let col = self.columns[index].1;
            while self.columns[index].0 < next {
                index += 1;
            }
            let end = self.columns[index].1;
            let x = origin.saturating_add(col);
            if x >= clip.right() {
                break;
            }
            if x < clip.left() || end > clip.right() - origin || glyph == " " {
                continue;
            }
            let width = glyph.cell_width();
            if width == 0 || width > clip.right() - x {
                continue;
            }
            let cell = &mut buf[(x, y)];
            cell.set_symbol(glyph);
            // VS16 会让某些单列符号被 Ratatui 判为双列。不能让 diff 跳过
            // 子终端实际已写入的下一格。字素变短时，余下列仍保持为空格。
            if let Some(span) = NonZeroU16::new(end - col).filter(|span| width > span.get()) {
                cell.set_diff_option(CellDiffOption::ForcedWidth(span));
            }
        }
    }
}

fn apply_style(dest: &mut Cell, src: &VtCell, palette: &Colors, selected: bool) {
    dest.fg = color(src.fg, palette);
    dest.bg = color(src.bg, palette);
    let flags = src.flags;
    let modifiers = &mut dest.modifier;
    modifiers.set(
        Modifier::REVERSED,
        flags.contains(Flags::INVERSE) ^ selected,
    );
    if flags.contains(Flags::HIDDEN) {
        return;
    }
    modifiers.set(Modifier::BOLD, flags.contains(Flags::BOLD));
    modifiers.set(Modifier::DIM, flags.contains(Flags::DIM));
    modifiers.set(Modifier::ITALIC, flags.contains(Flags::ITALIC));
    modifiers.set(
        Modifier::UNDERLINED,
        flags.intersects(Flags::ALL_UNDERLINES),
    );
    modifiers.set(Modifier::CROSSED_OUT, flags.contains(Flags::STRIKEOUT));
    if let Some(underline) = src.underline_color() {
        dest.underline_color = color(underline, palette);
    }
}

fn color(source: VtColor, palette: &Colors) -> Color {
    let (custom, fallback) = match source {
        VtColor::Spec(rgb) => return Color::Rgb(rgb.r, rgb.g, rgb.b),
        VtColor::Indexed(index) => (palette[usize::from(index)], Color::Indexed(index)),
        VtColor::Named(name) => {
            let fallback = if name <= NamedColor::BrightWhite {
                Color::Indexed(name as u8)
            } else if (NamedColor::DimBlack..=NamedColor::DimWhite).contains(&name) {
                Color::Indexed(name.to_bright() as u8)
            } else {
                Color::Reset
            };
            (palette[name], fallback)
        }
    };
    custom.map_or(fallback, |rgb| Color::Rgb(rgb.r, rgb.g, rgb.b))
}

#[cfg(test)]
mod tests;
