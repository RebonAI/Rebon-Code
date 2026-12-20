//! 只给界面装饰做短时前景色过渡。不能在 PTY 内容、输入文本或光标上做擦除动画。

use std::time::Duration;

use ratatui::{layout::Rect, Frame};
use tachyonfx::{fx, Interpolation};

pub(super) const TRANSITION: Duration = Duration::from_millis(220);

pub(super) fn enabled() -> bool {
    std::env::var_os("NO_COLOR").is_none()
        && !rebon_types::env::env_truthy("REBON_REDUCED_MOTION")
        && !rebon_design_system::theme::get_active_theme()
            .rebon
            .starts_with("ansi:")
}

pub(super) fn highlight(frame: &mut Frame, area: Rect, elapsed: Duration) {
    let area = frame.area().intersection(area);
    if area.is_empty() || elapsed >= TRANSITION {
        return;
    }
    let theme = rebon_design_system::theme::get_active_theme();
    let mut effect = fx::fade_from_fg(
        rebon_tui::parse_theme_color(theme.rebonShimmer),
        (TRANSITION.as_millis() as u32, Interpolation::QuadOut),
    );
    effect.process(elapsed, frame.buffer_mut(), area);
}
