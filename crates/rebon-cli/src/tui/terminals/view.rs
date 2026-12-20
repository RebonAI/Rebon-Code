//! 页签、启动器和状态栏使用 Rebon 主题。动画只改变这些控件的颜色，
//! 子终端的字符、位置以及颜色全部由 VT 屏幕决定。

use ratatui::{
    crossterm::style::Colored,
    layout::{Margin, Rect, Size},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Clear, Paragraph},
    Frame,
};
use rebon_agent_terminal::{Kind, Status};
use rebon_design_system::theme::{get_active_theme, Theme};
use rebon_tui::{chip_style, parse_theme_color as color};
use rebon_width::{truncate_to_ellipsis, WidthStr};
use unicode_segmentation::UnicodeSegmentation;

use super::launcher::{Field, Launcher, PRESETS};
use super::{screen, Language, Overlay, Target, Workspace, TRANSITION};
use crate::tui::ambiguous_width::{border_set, decoration};

pub(super) fn content(size: Size, zoom: bool) -> Rect {
    if zoom || size.height < 3 {
        return Rect::new(0, 0, size.width, size.height);
    }
    Rect::new(0, 1, size.width, size.height - 2)
}

fn row(area: Rect, index: u16) -> Rect {
    Rect::new(
        area.x,
        area.y.saturating_add(index),
        area.width,
        u16::from(index < area.height),
    )
}

fn text(frame: &mut Frame, rect: Rect, label: &str, style: Style) {
    if rect.is_empty() {
        return;
    }
    let visible = truncate_to_ellipsis(label, rect.width.into());
    frame.render_widget(Span::styled(visible, style), rect);
}

fn bold(color: Color) -> Style {
    Style::new().fg(color).add_modifier(Modifier::BOLD)
}

fn status_label(status: Status, lang: Language, t: &Theme) -> (String, Style) {
    let (label, style) = match status {
        Status::Running => (lang.t("Live", "运行中", "起動中"), t.success),
        Status::Idle => (lang.t("Idle", "空闲", "待機中"), t.inactive),
        Status::Working => (lang.t("Working", "执行中", "実行中"), t.rebon),
        Status::NeedsInput(Kind::Confirm) => (lang.t("Confirm", "待确认", "確認待ち"), t.warning),
        Status::NeedsInput(Kind::Question) => (lang.t("Question", "待回答", "回答待ち"), t.warning),
        Status::NeedsInput(Kind::Choice) => (lang.t("Choose", "待选择", "選択待ち"), t.warning),
        Status::NeedsInput(Kind::Waiting) => (lang.t("Waiting", "等待输入", "入力待ち"), t.warning),
        Status::Exited(code) => {
            return (
                format!("{} {code}  Enter ↻", lang.t("Exited", "已退出", "終了")),
                chip_style(if code == 0 { t.inactive } else { t.error }),
            )
        }
    };
    (label.to_owned(), chip_style(style))
}

fn tabs(ws: &mut Workspace, frame: &mut Frame, area: Rect, t: &Theme) {
    let mut left = area.x;
    let lang = ws.lang;
    let total = ws.sessions().len();
    let title = if area.width >= 44 { " REBON " } else { " R " };
    text(frame, area, title, bold(color(t.rebon)));
    left += (title.len() as u16).min(area.width);
    let room = area.right().saturating_sub(left);
    let plus = room.saturating_sub(3);
    let capacity = (plus / 16).max(1) as usize;
    let first = (ws.active + 1).saturating_sub(capacity);
    let visible = total.saturating_sub(first).min(capacity);
    let width = (plus / visible.max(1) as u16).min(22);
    if total == 0 {
        text(
            frame,
            Rect::new(left, area.y, plus, 1),
            lang.t(" Agent terminals", " Agent 终端", " エージェント端末"),
            Style::new().fg(color(t.inactive)),
        );
    }
    for i in first..first + visible {
        let session = &ws.sessions()[i];
        let (mark, hue) = match session.status() {
            Status::NeedsInput(_) => ("!", t.warning),
            Status::Exited(_) => ("-", t.inactive),
            Status::Working => ("*", t.rebon),
            Status::Idle => (decoration("○", "o"), t.inactive),
            Status::Running => (decoration("•", "."), t.success),
        };
        let rect = Rect::new(left, area.y, width, 1);
        let style = if ws.active == i {
            chip_style(t.rebon).add_modifier(Modifier::BOLD)
        } else {
            Style::new().fg(color(t.inactive))
        };
        let prefix = format!(" {mark} ");
        let name = format!("{} {}", session.id().number(), session.name());
        let name = truncate_to_ellipsis(&name, width.saturating_sub(4).into());
        frame.buffer_mut().set_style(rect, style);
        frame.render_widget(
            Line::from(vec![
                Span::styled(prefix, style.fg(color(hue))),
                Span::styled(name, style),
            ]),
            rect,
        );
        ws.targets.push((rect, Target::Tab(i)));
        left += width;
    }
    if room >= 3 && ws.overlay.is_none() {
        let add = Rect::new(area.right() - 3, area.y, 3, 1);
        text(frame, add, " + ", bold(color(t.rebon)));
        ws.targets.push((add, Target::Shortcut(2)));
    }
}

fn footer(ws: &mut Workspace, frame: &mut Frame, area: Rect, t: &Theme) {
    let lang = ws.lang;
    if let Some(error) = &ws.error {
        text(frame, area, &format!(" ! {error}"), bold(color(t.error)));
        return;
    }
    if ws.overlay.is_some() {
        let hint = match ws.overlay {
            Some(Overlay::Launcher(_)) => lang.t(
                "  ↑ ↓  Select    →  Edit arguments    Ctrl+U  Clear    F6  Back",
                "  ↑ ↓  选择    →  编辑启动参数    Ctrl+U  清空    F6  返回",
                "  ↑ ↓  選択    →  引数を編集    Ctrl+U  消去    F6  戻る",
            ),
            _ => lang.t("  Esc  Cancel", "  Esc  取消", "  Esc  キャンセル"),
        };
        text(frame, area, hint, Style::new().fg(color(t.inactive)));
        return;
    }
    if ws.literal {
        text(
            frame,
            area,
            lang.t(
                " Send next key directly",
                " 下一个键将直通终端",
                " 次のキーを端末に送信",
            ),
            chip_style(t.permission),
        );
        return;
    }
    let mut left = area.x;
    if let Some(s) = ws.current() {
        let (label, style) = status_label(s.status(), lang, t);
        let scroll = s.screen().offset();
        let label = if scroll == 0 {
            format!(" {label} ")
        } else {
            format!(" ↑{scroll} ")
        };
        text(frame, area, &label, style);
        left += (label.width() as u16).min(area.width);
    }
    let waiting = ws
        .sessions()
        .iter()
        .filter(|s| matches!(s.status(), Status::NeedsInput(_)))
        .count();
    let back = if ws.parent_waiting {
        lang.t("Rebon !", "主会话 !", "Rebon !")
    } else if ws.embedded {
        lang.t("Back", "返回", "戻る")
    } else {
        lang.t("Quit", "退出", "終了")
    };
    let mut actions = vec![
        (6, back),
        (2, lang.t("New", "新建", "新規")),
        (1, lang.t("Help", "帮助", "ヘルプ")),
    ];
    if waiting > 0 {
        actions.insert(0, (5, lang.t("Pending", "待处理", "未処理")));
    }
    if ws.sessions().len() > 1 {
        actions.push((4, lang.t("Next", "切换", "次へ")));
    }
    actions.push((7, lang.t("Focus", "全屏", "全画面")));
    actions.push((8, lang.t("Close", "关闭", "閉じる")));
    for (n, label) in actions {
        let key = format!("  F{n} ");
        let label = if n == 5 {
            format!("{label} {waiting}")
        } else {
            label.to_owned()
        };
        let width = key.len() as u16 + label.width() as u16;
        if width > area.right().saturating_sub(left) {
            break;
        }
        let rect = Rect::new(left, area.y, width, 1);
        let accent = if n == 5 || (n == 6 && ws.parent_waiting) {
            t.warning
        } else {
            t.rebon
        };
        frame.render_widget(
            Line::from(vec![
                Span::styled(key, bold(color(accent))),
                Span::styled(label, Style::new().fg(color(t.inactive))),
            ]),
            rect,
        );
        ws.targets.push((rect, Target::Shortcut(n)));
        left += width;
    }
}

fn panel(frame: &mut Frame, area: Rect, title: &str, height: u16, t: &Theme) -> Rect {
    let width = area.width.min(66);
    let height = area.height.min(height);
    let rect = Rect::new(
        area.x + (area.width - width) / 2,
        area.y + (area.height - height) / 2,
        width,
        height,
    );
    frame.render_widget(Clear, rect);
    if rect.height < 5 || rect.width < 12 {
        return rect;
    }
    let block = Block::bordered()
        .border_set(border_set())
        .title(Span::styled(format!(" {title} "), bold(color(t.rebon))))
        .border_style(Style::new().fg(color(t.subtle)));
    let inner = block.inner(rect);
    frame.render_widget(block, rect);
    inner.inner(Margin::new(if inner.width > 20 { 2 } else { 0 }, 0))
}

fn edit(
    frame: &mut Frame,
    area: Rect,
    label: &str,
    field: &Field,
    hint: &str,
    selected: bool,
    t: &Theme,
) {
    if area.is_empty() {
        return;
    }
    let inset = if area.width < 19 { 0 } else { 10 };
    let mut start = 0;
    let mut prefix = field.text[..field.cursor].width();
    let width = usize::from(area.width - inset);
    if selected {
        for (i, glyph) in field.text[..field.cursor].grapheme_indices(true) {
            if prefix < width {
                break;
            }
            start = i + glyph.len();
            prefix = prefix.saturating_sub(glyph.width());
        }
    }
    let style = if selected {
        chip_style(t.rebon)
    } else {
        Style::new().fg(color(t.inactive))
    };
    if inset > 0 {
        text(frame, area, label, style);
    }
    let rect = Rect::new(area.x + inset, area.y, area.width - inset, 1);
    frame.buffer_mut().set_style(rect, style);
    let content = if field.text.is_empty() {
        hint
    } else {
        &field.text[start..]
    };
    let fg = if field.text.is_empty() {
        t.inactive
    } else {
        t.text
    };
    frame.render_widget(Span::styled(content, style.fg(color(fg))), rect);
    if selected {
        frame.set_cursor_position((rect.x + prefix.min(width - 1) as u16, rect.y));
    }
}

fn launcher(
    form: &Launcher,
    lang: Language,
    frame: &mut Frame,
    rect: Rect,
    t: &Theme,
    targets: &mut Vec<(Rect, Target)>,
) {
    if rect.is_empty() {
        return;
    }
    let rows = rect.height.saturating_sub(5).min(PRESETS.len() as u16) as usize;
    let first = (form.preset + 1).saturating_sub(rows);
    let mut y = u16::from(rect.height > 10);
    for (i, &(name, cmd)) in PRESETS.iter().enumerate().skip(first).take(rows) {
        let rect = row(rect, y);
        let chosen = form.preset == i && form.command.text.is_empty();
        let style = if chosen {
            chip_style(t.rebon).add_modifier(Modifier::BOLD)
        } else {
            Style::new().fg(color(t.text))
        };
        let name = format!(" {} {name}", if chosen { "›" } else { " " });
        frame.buffer_mut().set_style(rect, style);
        text(frame, rect, &name, style);
        if rect.width > 35 {
            let token = Rect::new(rect.x + 23, rect.y, rect.width - 23, 1);
            text(frame, token, cmd, style.fg(color(t.inactive)));
        }
        targets.push((rect, Target::Preset(i)));
        y += 1;
    }
    if rect.height > y + 4 {
        y += 1;
    }
    if rect.height >= 3 {
        let help = lang.t(
            "Type a CLI or use ↑ ↓   Tab  directory",
            "直接输入命令或用 ↑ ↓ 选择   Tab 切换路径",
            "コマンドを入力、↑ ↓ で選択   Tab でパスへ",
        );
        text(
            frame,
            row(rect, y),
            help,
            Style::new().fg(color(t.inactive)),
        );
        y += 1;
    }
    let cmd = row(rect, y);
    let cwd = row(rect, y + 1);
    edit(
        frame,
        cmd,
        lang.t("Command", "命令", "コマンド"),
        &form.command,
        PRESETS[form.preset].1,
        !form.directory,
        t,
    );
    edit(
        frame,
        cwd,
        lang.t("Folder", "目录", "フォルダ"),
        &form.cwd,
        ".",
        form.directory,
        t,
    );
    targets.extend([(cmd, Target::Field(false)), (cwd, Target::Field(true))]);
    if rect.height >= y + 3 {
        let actions = row(rect, rect.height - 1);
        buttons(
            frame,
            actions,
            lang.t(" Enter  Start ", " Enter  启动 ", " Enter  開始 "),
            Target::Launch,
            lang,
            t,
            targets,
        );
    }
}

fn buttons(
    frame: &mut Frame,
    area: Rect,
    label: &str,
    action: Target,
    lang: Language,
    t: &Theme,
    targets: &mut Vec<(Rect, Target)>,
) {
    let left = Rect::new(
        area.x,
        area.y,
        area.width.min(label.width() as u16),
        area.height,
    );
    let right = Rect::new(left.right(), area.y, area.width - left.width, area.height);
    text(
        frame,
        left,
        label,
        chip_style(t.rebon).add_modifier(Modifier::BOLD),
    );
    text(
        frame,
        right,
        lang.t("   Esc  Cancel", "   Esc  取消", "   Esc  キャンセル"),
        Style::new().fg(color(t.inactive)),
    );
    targets.extend([(left, action), (right, Target::Cancel)]);
}

fn help(frame: &mut Frame, area: Rect, lang: Language, t: &Theme) {
    let entries = [
        (
            "F2",
            lang.t(
                "New agent or shell",
                "新建 Agent 或命令行",
                "エージェントを追加",
            ),
        ),
        (
            "F3 / F4",
            lang.t(
                "Previous / next tab",
                "上一个 / 下一个标签页",
                "前 / 次のタブ",
            ),
        ),
        (
            "F5",
            lang.t(
                "Jump to the next request",
                "跳转到下一个待处理请求",
                "次の未処理の質問",
            ),
        ),
        (
            "F6",
            lang.t(
                "Back to Rebon or quit",
                "返回 Rebon 或退出",
                "Rebon に戻る、または終了",
            ),
        ),
        (
            "F7",
            lang.t(
                "Toggle full terminal",
                "切换无边框全屏终端",
                "全画面の切り替え",
            ),
        ),
        ("F8", lang.t("Close tab", "关闭标签页", "タブを閉じる")),
        (
            "Shift+PgUp/Dn",
            lang.t("Scroll history", "查看滚动历史", "履歴をスクロール"),
        ),
        (
            "Shift+End",
            lang.t("Return to live screen", "回到底部", "最新の画面へ"),
        ),
        (
            "Ctrl+Shift+V",
            lang.t("Paste text", "粘贴文本", "テキストを貼り付け"),
        ),
        (
            "Ctrl+G",
            lang.t(
                "Send next shortcut to the CLI",
                "将下一个快捷键直通 CLI",
                "次のキーを CLI に送る",
            ),
        ),
        (
            "Enter",
            lang.t(
                "Restart an exited tab",
                "重新启动已退出的会话",
                "終了したタブを再起動",
            ),
        ),
        ("Esc", lang.t("Close help", "关闭帮助", "ヘルプを閉じる")),
    ];
    for (i, (key, description)) in entries.iter().enumerate() {
        let line = Line::from(vec![
            Span::styled(format!(" {key:<16}"), bold(color(t.rebon))),
            Span::styled(*description, Style::new().fg(color(t.text))),
        ]);
        frame.render_widget(line, row(area, i as u16));
    }
}

pub(super) fn draw(ws: &mut Workspace, frame: &mut Frame) {
    let t = get_active_theme();
    let lang = ws.lang;
    let area = frame.area();
    ws.targets.clear();
    if area.is_empty() {
        return;
    }
    let body = content(area.as_size(), ws.zoom);
    if let Some(session) = ws.current() {
        screen::paint(
            frame,
            body,
            session.screen(),
            ws.overlay.is_none() && !matches!(session.status(), Status::Exited(_)),
        );
    }
    let header = row(area, 0);
    let bottom = row(area, area.height - 1);
    if !ws.zoom && area.height >= 3 {
        tabs(ws, frame, header, &t);
        footer(ws, frame, bottom, &t);
    }
    let mut accent = header;
    if let Some(overlay) = &ws.overlay {
        ws.targets.clear();
        let bounds = if area.height < 8 { area } else { body };
        match overlay {
            Overlay::Launcher(form) => {
                let title = if ws.local_only {
                    lang.t(
                        "New terminal · local only",
                        "新建终端 · 仅本机",
                        "新しい端末 · ローカルのみ",
                    )
                } else {
                    lang.t("New terminal", "新建终端", "新しい端末")
                };
                let rect = panel(frame, bounds, title, 16, &t);
                launcher(form, lang, frame, rect, &t, &mut ws.targets);
                accent = row(rect, 1);
            }
            Overlay::Help => {
                let rect = panel(
                    frame,
                    bounds,
                    lang.t("Shortcuts", "快捷键", "ショートカット"),
                    14,
                    &t,
                );
                help(frame, rect, lang, &t);
            }
            action => {
                let prompt = match action {
                    Overlay::Quit => lang.t(
                        "Stop all running agents and quit?",
                        "停止所有运行中的 Agent 并退出？",
                        "すべてのエージェントを停止して終了しますか？",
                    ),
                    Overlay::Stop(_) => lang.t(
                        "Stop this agent and close its terminal?",
                        "停止此 Agent 并关闭终端？",
                        "このエージェントを停止して閉じますか？",
                    ),
                    _ => lang.t(
                        "This CLI may run pasted lines immediately. Paste?",
                        "当前 CLI 可能立即执行多行文本，仍要粘贴吗？",
                        "複数行が即時実行される可能性があります。貼り付けますか？",
                    ),
                };
                let rect = panel(frame, bounds, lang.t("Confirm", "确认", "確認"), 6, &t);
                frame.render_widget(
                    Paragraph::new(prompt)
                        .style(bold(color(t.warning)))
                        .wrap(ratatui::widgets::Wrap { trim: false }),
                    rect,
                );
                if rect.height >= 2 {
                    buttons(
                        frame,
                        row(rect, rect.height - 1),
                        lang.t(" F9  Confirm ", " F9  确认 ", " F9  確認 "),
                        Target::Confirm,
                        lang,
                        &t,
                        &mut ws.targets,
                    );
                }
            }
        }
        if let Some(error) = &ws.error {
            text(frame, bottom, &format!(" ! {error}"), bold(color(t.error)));
        }
    }
    if let Some(start) = ws.transition {
        let elapsed = start.elapsed();
        if elapsed >= TRANSITION || ws.zoom || accent.is_empty() || area.height < 3 {
            ws.transition = None;
        } else {
            super::effects::highlight(frame, accent, elapsed);
        }
    }
    // NO_COLOR 下，Crossterm 0.29 的 SetColors 会发出空参数 ESC[;m，
    // 将刚设置的 DIM、粗体等一并复位。先统一整个画面的颜色（含页签），
    // 让后端只发送真正需要的字符和属性差异，保留用户的无色偏好。
    if Colored::ansi_color_disabled_memoized() {
        for cell in &mut frame.buffer_mut().content {
            cell.fg = Color::Reset;
            cell.bg = Color::Reset;
            cell.underline_color = Color::Reset;
        }
    }
}
