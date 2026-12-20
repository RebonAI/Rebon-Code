//! 子终端的 VT 状态。渲染与提示识别共用这块网格，但只有渲染受回滚位置影响。

use std::sync::{Arc, Mutex};
use std::time::Instant;

use alacritty_terminal::event::{Event, EventListener, WindowSize};
use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::index::{Column, Line};
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::term::{Config, Osc52, Term, TermMode};
use alacritty_terminal::vte::ansi::{NamedColor, Processor, Rgb};

mod osc;
use osc::Osc;

const HISTORY: usize = 2_048;
const MAX_REPLIES: usize = 512;

// ConPTY 用有符号坐标，VT 换行至少需要两列。限制异常尺寸，避免分配巨型网格。
pub(crate) fn dimensions(cols: u16, rows: u16) -> (u16, u16) {
    (cols.clamp(2, 1_024), rows.clamp(1, 512))
}

struct Size(u16, u16);

impl Dimensions for Size {
    fn total_lines(&self) -> usize {
        self.screen_lines()
    }

    fn screen_lines(&self) -> usize {
        self.1.into()
    }

    fn columns(&self) -> usize {
        self.0.into()
    }
}

#[derive(Default)]
struct Events {
    alert: bool,
    queries: Vec<Event>,
}

/// 只接收终端协议查询和响铃。子进程不能借 OSC 52 访问宿主剪贴板。
#[derive(Clone, Default)]
pub struct Listener(Arc<Mutex<Events>>);

impl EventListener for Listener {
    fn send_event(&self, event: Event) {
        match event {
            Event::Bell => self.0.lock().unwrap().alert = true,
            Event::PtyWrite(_) | Event::ColorRequest(..) | Event::TextAreaSizeRequest(_) => {
                let mut events = self.0.lock().unwrap();
                if events.queries.len() < MAX_REPLIES {
                    events.queries.push(event);
                }
            }
            _ => {}
        }
    }
}

/// 单个 PTY 的主屏和备用屏。处理器跨读取保留半个字符及未完的控制序列。
pub struct Screen {
    term: Term<Listener>,
    processor: Processor,
    osc: Osc,
    listener: Listener,
    buffered_output: bool,
}

impl Screen {
    pub fn new(cols: u16, rows: u16) -> Self {
        let (cols, rows) = dimensions(cols, rows);
        let listener = Listener::default();
        let config = Config {
            scrolling_history: HISTORY,
            kitty_keyboard: true,
            osc52: Osc52::Disabled,
            ..Config::default()
        };
        Self {
            term: Term::new(config, &Size(cols, rows), listener.clone()),
            processor: Processor::new(),
            osc: Osc::default(),
            listener,
            buffered_output: false,
        }
    }

    pub fn term(&self) -> &Term<Listener> {
        &self.term
    }

    pub fn size(&self) -> (u16, u16) {
        (self.term.columns() as u16, self.term.screen_lines() as u16)
    }

    pub fn modes(&self) -> TermMode {
        *self.term.mode()
    }

    pub fn offset(&self) -> usize {
        self.term.grid().display_offset()
    }

    pub fn feed(&mut self, bytes: &[u8]) {
        self.osc.feed(bytes, |data| {
            for chunk in rebon_tools_core::terminal_utf8::vt_chunks(data) {
                self.processor.advance(&mut self.term, chunk);
            }
        });
    }

    pub fn is_synchronizing(&self) -> bool {
        self.buffered_output || self.processor.sync_timeout().sync_timeout().is_some()
    }

    pub(crate) fn set_buffered_output(&mut self, buffered: bool) {
        self.buffered_output = buffered;
    }

    /// 未配对的 DEC 2026 不能永久冻结界面。退出时即使未到期也提交末帧。
    pub fn flush_sync(&mut self, now: Instant, finished: bool) -> bool {
        if self
            .processor
            .sync_timeout()
            .sync_timeout()
            .is_some_and(|due| finished || due <= now)
        {
            self.processor.stop_sync(&mut self.term);
            true
        } else {
            false
        }
    }

    pub fn resize(&mut self, cols: u16, rows: u16) {
        let (cols, rows) = dimensions(cols, rows);
        self.term.resize(Size(cols, rows));
    }

    pub fn scroll(&mut self, delta: i32) {
        let scroll = match delta {
            0 => Scroll::Bottom,
            n => Scroll::Delta(n.clamp(-(HISTORY as i32), HISTORY as i32)),
        };
        self.term.scroll_display(scroll);
    }

    /// 始终读取当前页的物理行，保留前导空白，跳过宽字符占位格。
    pub fn lines(&self) -> Vec<String> {
        self.read_rows(false)
    }

    /// 只有 VT 明确标记为自动续行时才拼回上一行。硬换行是选项和问题的边界。
    pub(crate) fn logical_lines(&self) -> Vec<String> {
        self.read_rows(true)
    }

    pub(crate) fn first_row_is_partial(&self) -> bool {
        let grid = self.term.grid();
        grid.history_size() > 0
            && grid[Line(-1)][Column(grid.columns() - 1)]
                .flags
                .contains(Flags::WRAPLINE)
    }

    fn read_rows(&self, join_wrapped: bool) -> Vec<String> {
        let grid = self.term.grid();
        let mut lines = Vec::with_capacity(grid.screen_lines());
        let mut text = String::new();
        for line in 0..grid.screen_lines() {
            let row = &grid[Line(line as i32)];
            for cell in row {
                if cell
                    .flags
                    .intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER)
                {
                    continue;
                }
                if cell.flags.contains(Flags::HIDDEN) || cell.c.is_control() {
                    text.push(' ');
                    if cell.flags.contains(Flags::WIDE_CHAR) {
                        text.push(' ');
                    }
                } else {
                    text.push(cell.c);
                    if let Some(marks) = cell.zerowidth() {
                        text.extend(marks);
                    }
                }
            }
            if !join_wrapped
                || line + 1 == grid.screen_lines()
                || !row[Column(grid.columns() - 1)]
                    .flags
                    .contains(Flags::WRAPLINE)
            {
                text.truncate(text.trim_end_matches(' ').len());
                lines.push(std::mem::take(&mut text));
            }
        }
        lines
    }

    pub fn take_alert(&mut self) -> bool {
        let bell = std::mem::take(&mut self.listener.0.lock().unwrap().alert);
        self.osc.take_alert() || bell
    }

    /// 位置、颜色与尺寸查询按到达顺序回到同一子进程，不经过宿主输入逻辑。
    pub fn take_replies(&mut self) -> Vec<u8> {
        let queries = std::mem::take(&mut self.listener.0.lock().unwrap().queries);
        let (num_cols, num_lines) = self.size();
        let mut replies = Vec::new();
        for event in queries {
            let reply = match event {
                Event::PtyWrite(text) => text,
                Event::ColorRequest(index, format) => {
                    let color = self.term.colors()[index].unwrap_or_else(|| default_rgb(index));
                    format(color)
                }
                Event::TextAreaSizeRequest(format) => format(WindowSize {
                    num_lines,
                    num_cols,
                    cell_width: 8,
                    cell_height: 16,
                }),
                _ => continue,
            };
            replies.extend_from_slice(reply.as_bytes());
        }
        replies
    }
}

// 终端没有暴露宿主调色板时，报告标准 256 色色立方和深色背景。
fn default_rgb(index: usize) -> Rgb {
    const BASIC: [u32; 16] = [
        0x000000, 0xcd0000, 0x00cd00, 0xcdcd00, 0x0000ee, 0xcd00cd, 0x00cdcd, 0xe5e5e5, 0x7f7f7f,
        0xff0000, 0x00ff00, 0xffff00, 0x5c5cff, 0xff00ff, 0x00ffff, 0xffffff,
    ];
    let [r, g, b] = match index {
        0..=15 => {
            let [_, r, g, b] = BASIC[index].to_be_bytes();
            [r, g, b]
        }
        16..=231 => {
            let cube = index - 16;
            [cube / 36, cube / 6 % 6, cube % 6].map(|i| [0, 95, 135, 175, 215, 255][i])
        }
        232..=255 => [8 + 10 * (index as u8 - 232); 3],
        i if i == NamedColor::Background as usize => [0; 3],
        _ => [0xe5; 3],
    };
    Rgb { r, g, b }
}

#[cfg(test)]
mod tests;
