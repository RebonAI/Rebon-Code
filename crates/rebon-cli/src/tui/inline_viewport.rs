//! 可变高度的内联区域。Ratatui 只绘制当前仍会变化的矩形；
//! 确定不再更新的历史行通过终端自己的换行进入滚动缓冲区。

use std::io::{self, Stdout};

use ratatui::{
    backend::{Backend, ClearType, CrosstermBackend},
    buffer::Buffer,
    layout::{Rect, Size},
    Terminal, TerminalOptions, Viewport,
};

// 横向缩小时上游 Terminal::resize 会清空整个屏幕并把 y 归零。
// 只在这条路径换一对固定画布，将原后端（含历史）交给新画布。
pub(crate) trait InlineBackend: Backend<Error: Send + Sync + 'static> {
    fn placeholder() -> Self;
}

impl InlineBackend for CrosstermBackend<Stdout> {
    fn placeholder() -> Self {
        Self::new(io::stdout())
    }
}

#[cfg(test)]
impl InlineBackend for ratatui::backend::TestBackend {
    fn placeholder() -> Self {
        Self::new(0, 0)
    }
}

fn fixed<B: Backend>(backend: B, area: Rect) -> Result<Terminal<B>, B::Error> {
    Terminal::with_options(
        backend,
        TerminalOptions {
            viewport: Viewport::Fixed(area),
        },
    )
}

fn scroll<B: Backend>(backend: &mut B, size: Size, rows: u16) -> Result<(), B::Error> {
    if rows != 0 {
        backend.set_cursor_position((0, size.height - 1))?;
        backend.append_lines(rows)?;
    }
    Ok(())
}

fn erase_from<B: Backend>(backend: &mut B, top: u16) -> Result<(), B::Error> {
    backend.set_cursor_position((0, top))?;
    backend.clear_region(ClearType::AfterCursor)
}

/// 物理行已清空，下一帧应与空画面比较。
pub(crate) fn discard_frame<B: Backend>(terminal: &mut Terminal<B>) {
    terminal.current_buffer_mut().reset();
    terminal.swap_buffers();
}

pub(crate) fn open<B: Backend>(mut backend: B, height: u16) -> Result<Terminal<B>, B::Error> {
    let size = backend.size()?;
    if size.width == 0 || size.height == 0 {
        return fixed(backend, Rect::ZERO);
    }
    // 只在启动时读取真实光标。后续重排与 IME 光标、最近一次增量绘制的位置无关。
    let start = backend.get_cursor_position()?.y.min(size.height - 1);
    let height = height.clamp(1, size.height);
    let top = start.min(size.height - height);
    scroll(&mut backend, size, start - top)?;
    erase_from(&mut backend, top)?;
    fixed(backend, Rect::new(0, top, size.width, height))
}

fn update_area<B: InlineBackend>(terminal: &mut Terminal<B>, area: Rect) -> Result<(), B::Error> {
    let old = terminal.get_frame().area();
    if area.width < old.width {
        let mut next = fixed(B::placeholder(), area)?;
        std::mem::swap(terminal.backend_mut(), next.backend_mut());
        *terminal = next;
        // 旧 Terminal 的析构会恢复光标，下一帧结束前先保持隐藏。
        terminal.hide_cursor()?;
        erase_from(terminal.backend_mut(), area.y)
    } else if area != old {
        terminal.resize(area)
    } else {
        // 历史行写入可能覆盖了原来的实时画面。即使坐标未变，也要重画相同的输入框。
        discard_frame(terminal);
        Ok(())
    }
}

pub(crate) fn resize<B: InlineBackend>(
    terminal: &mut Terminal<B>,
    height: u16,
) -> Result<u16, B::Error> {
    let size = terminal.size()?;
    if size.width == 0 || size.height == 0 {
        return Ok(0);
    }
    let old = terminal.get_frame().area();
    let height = height.clamp(1, size.height);
    // 先适配操作系统已完成的缩放，再按内容高度增长。展开时优先用下方空间，
    // 收起时保持顶部不动，避免反复切换把空白行挤进滚动历史。
    let start = old.y.min(size.height.saturating_sub(old.height));
    let top = start.min(size.height - height);
    let area = Rect::new(0, top, size.width, height);
    if area != old {
        scroll(terminal.backend_mut(), size, start - top)?;
        if area.bottom() < old.bottom().min(size.height) {
            erase_from(terminal.backend_mut(), area.bottom())?;
        }
        update_area(terminal, area)?;
    }
    Ok(height)
}

/// 把已知属于当前页面的行收回给实时区域，保留其上方的 shell 输出。
pub(crate) fn rewind<B: InlineBackend>(
    terminal: &mut Terminal<B>,
    top: u16,
    height: u16,
) -> Result<u16, B::Error> {
    let size = terminal.size()?;
    if size.width == 0 || size.height == 0 {
        return Ok(0);
    }
    let top = top.min(size.height - 1);
    let height = height.clamp(1, size.height - top);
    erase_from(terminal.backend_mut(), top)?;
    update_area(terminal, Rect::new(0, top, size.width, height))?;
    Ok(height)
}

/// 一次性绘制静态横幅。通常只占几行，窗口在提交时变矮也不能漏掉后半段。
pub(crate) fn insert<B: InlineBackend>(
    terminal: &mut Terminal<B>,
    height: u16,
    paint: impl FnOnce(&mut Buffer),
) -> Result<(), B::Error> {
    let mut pending = Some(paint);
    let mut cells = Vec::new().into_iter();
    insert_pages(terminal, usize::from(height), |_, page| {
        if let Some(paint) = pending.take() {
            if page.area.height == height {
                return paint(page);
            }
            let mut banner = Buffer::empty(Rect {
                height,
                ..page.area
            });
            paint(&mut banner);
            cells = banner.content.into_iter();
        }
        page.content.clear();
        page.content
            .extend(cells.by_ref().take(page.area.area() as usize));
    })?;
    Ok(())
}

/// 按实际屏幕大小分页，缓冲区与屏幕同宽、最多一屏高。虚拟行号使用 usize，
/// 不因单批历史超过 65,535 行而溢出。尺寸已经变化时返回 false，留待下一帧提交。
pub(crate) fn insert_pages<B: InlineBackend>(
    terminal: &mut Terminal<B>,
    height: usize,
    mut paint: impl FnMut(usize, &mut Buffer),
) -> Result<bool, B::Error> {
    if height == 0 {
        return Ok(true);
    }
    let size = terminal.size()?;
    let area = terminal.get_frame().area();
    // 窗口可能在量高和提交之间又被拖动。宽度改变时本次行数已过期，
    // 不写空行，也不调用 paint，由下一帧按新宽度重新测量。
    if size.width == 0 || size.height == 0 || area.width != size.width {
        return Ok(false);
    }
    let live = area.height.clamp(1, size.height);
    let mut top = area.y.min(size.height - live);
    let page_height = height.min(usize::from(size.height)) as u16;
    let blank = Buffer::empty(Rect::new(0, 0, size.width, page_height));
    let mut page = Buffer::empty(blank.area);
    let backend = terminal.backend_mut();
    erase_from(backend, top)?;
    let mut offset = 0;
    while offset < height {
        let rows = (height - offset).min(usize::from(page_height)) as u16;
        page.resize(Rect {
            height: rows,
            ..blank.area
        });
        paint(offset, &mut page);
        let overflow = rows.saturating_sub(size.height - top);
        scroll(backend, size, overflow)?;
        top -= overflow;
        // diff_iter 只发每个宽字素的首格，保留颜色和链接，不打印占位空格。
        backend.draw(
            blank
                .diff_iter(&page)
                .map(|(x, y, cell)| (x, top + y, cell)),
        )?;
        top += rows;
        offset += usize::from(rows);
    }
    // 最后一屏为实时内容留出空间。先绘制、再滚动，满高时历史也不会丢。
    let next_top = top.min(size.height - live);
    scroll(backend, size, top - next_top)?;
    backend.flush()?;
    update_area(terminal, Rect::new(0, next_top, size.width, live))?;
    Ok(true)
}
