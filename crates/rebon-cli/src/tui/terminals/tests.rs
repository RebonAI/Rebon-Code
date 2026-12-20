use super::*;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;

fn workspace() -> Workspace {
    let mut ws = Workspace::new(PathBuf::from("C:/工具/演示 👩‍💻"), true, true);
    ws.lang = Language::Zh;
    ws.motion = false;
    ws.transition = None;
    ws
}

fn render(ws: &mut Workspace, width: u16, height: u16) -> Buffer {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|f| view::draw(ws, f)).unwrap();
    terminal.backend().buffer().clone()
}

fn rows(buf: &Buffer) -> Vec<String> {
    use ratatui::buffer::CellWidth;
    (0..buf.area.height)
        .map(|y| {
            let mut text = String::new();
            let mut next = 0;
            for x in 0..buf.area.width {
                if x >= next {
                    let c = &buf[(x, y)];
                    next += c.cell_width().max(1);
                    text.push_str(c.symbol());
                }
            }
            text.trim_end().to_owned()
        })
        .collect()
}

#[test]
fn launcher_handles_narrow_windows_and_multilingual_directory_without_glyph_residue() {
    let mut ws = workspace();
    for w in [1, 2, 8, 12, 18, 19, 25, 38, 55, 76, 125] {
        for h in [1, 2, 3, 4, 5, 6, 7, 8, 9, 12, 15, 18, 32] {
            let buf = render(&mut ws, w, h);
            assert!(buf
                .content()
                .iter()
                .all(|c| !c.symbol().contains(['\x1b', '�'])));
        }
    }
    let before = rows(&render(&mut ws, 88, 22));
    assert!(before.iter().any(|row| row.contains("新建终端")));
    assert!(before.iter().any(|row| row.contains("工具/演示 👩‍💻")));
    ws.event(Event::Key(KeyCode::Down.into())).unwrap();
    ws.event(Event::Key(KeyCode::Right.into())).unwrap();
    ws.event(Event::Paste("--model '我的模型'".into())).unwrap();
    let after = rows(&render(&mut ws, 88, 22));
    assert!(after
        .iter()
        .any(|row| row.contains("codex --model '我的模型'")));
    assert!(ws.event(Event::Key(KeyCode::Esc.into())).unwrap());
}

#[test]
fn animation_changes_only_color_and_respects_disabled_motion() {
    let mut ws = workspace();
    let before = render(&mut ws, 93, 25);
    ws.motion = true;
    ws.changed();
    let during = render(&mut ws, 93, 25);
    assert_eq!(rows(&before), rows(&during));
    if ratatui::crossterm::style::Colored::ansi_color_disabled_memoized() {
        assert_eq!(before, during);
    } else {
        assert_ne!(before, during);
    }
    ws.transition = Some(Instant::now() - Duration::from_secs(1));
    assert_eq!(before, render(&mut ws, 93, 25));
    assert!(ws.transition.is_none());
    ws.motion = false;
    ws.changed();
    assert!(ws.transition.is_none());
}

#[test]
fn terminal_ansi_preserves_dim_when_changing_tabs() {
    use ratatui::{
        backend::Backend,
        style::{Color, Modifier, Style},
    };
    use rebon_agent_terminal::{
        screen::Screen,
        vt::{
            index::{Column, Line},
            term::cell::Flags,
        },
    };

    // Crossterm 会在进程内缓存颜色偏好。两次验收各自隔离，避免污染同进程其他测试。
    const PROBE: &str = "REBON_TEST_TERMINAL_COLOR_MODE";
    let Ok(mode) = std::env::var(PROBE) else {
        for mode in ["mono", "color"] {
            let mut child = std::process::Command::new(std::env::current_exe().unwrap());
            child
                .arg("terminal_ansi_preserves_dim_when_changing_tabs")
                .env(PROBE, mode)
                .env("TERM", "xterm-256color");
            if mode == "mono" {
                child.env("NO_COLOR", "1");
            } else {
                child.env_remove("NO_COLOR");
            }
            let result = child.output().unwrap();
            assert!(result.status.success(), "{mode}: {result:?}");
        }
        return;
    };

    let mut ws = workspace();
    ws.overlay = None;
    let mut outer = Screen::new(140, 40);
    let mut previous = Buffer::empty(Rect::new(0, 0, 140, 40));
    let mut terminal = Terminal::new(TestBackend::new(140, 40)).unwrap();
    for (tab, name) in [("A", "alpha"), ("B", "beta"), ("A", "alpha")] {
        // 切换时首个变化的正文位于第 3 行，下面相同的暗色命令不会重绘。
        let mut inner = Screen::new(140, 38);
        inner.feed(
            format!(
                "\x1b[3;57H\x1b[2m{name}\x1b[14;1H    ▸ Running {:<68}\x1b[0m",
                "Set-Content preview"
            )
            .as_bytes(),
        );
        let frame = terminal
            .draw(|frame| {
                screen::paint(frame, Rect::new(0, 1, 140, 38), &inner, true);
                frame.buffer_mut().set_string(
                    50,
                    0,
                    tab,
                    Style::new().fg(Color::Blue).add_modifier(Modifier::BOLD),
                );
                view::draw(&mut ws, frame);
            })
            .unwrap();
        let mut bytes = Vec::new();
        CrosstermBackend::new(&mut bytes)
            .draw(previous.diff_iter(frame.buffer))
            .unwrap();
        assert!(!bytes.windows(4).any(|seq| seq == b"\x1b[;m"));
        outer.feed(&bytes);
        previous.clone_from(frame.buffer);
        assert_eq!(
            previous[(50, 0)].fg,
            if mode == "mono" {
                Color::Reset
            } else {
                Color::Blue
            }
        );
        for y in 0..38 {
            for x in 0..140 {
                let source = &inner.term().grid()[Line(y)][Column(x)];
                let shown = &outer.term().grid()[Line(y + 1)][Column(x)];
                assert_eq!(source.c, shown.c, "{mode} {name} ({x},{y})");
                assert_eq!(
                    source.flags & Flags::DIM,
                    shown.flags & Flags::DIM,
                    "{mode} {name} ({x},{y})"
                );
            }
        }
    }
}

#[test]
fn invalid_launcher_commands_stay_in_the_launcher_instead_of_running_anything() {
    let mut ws = workspace();
    ws.event(Event::Paste("agent 'unterminated".into()))
        .unwrap();
    assert!(ws.event(Event::Key(KeyCode::Enter.into())).is_err());
    assert!(ws.sessions().is_empty());
    assert!(matches!(ws.overlay, Some(Overlay::Launcher(_))));
    assert!(ws.event(Event::Paste("one\r\ntwo".into())).is_err());
    assert!(ws.event(Event::Paste("界".repeat(12_000))).is_err());
}

#[test]
fn confirm_requires_a_deliberate_choice_and_never_confirms_on_enter() {
    let mut ws = workspace();
    ws.overlay = Some(Overlay::Quit);
    assert!(!ws.event(Event::Key(KeyCode::Enter.into())).unwrap());
    assert!(matches!(ws.overlay, Some(Overlay::Quit)));
    assert!(!ws
        .event(Event::Key(KeyEvent::new_with_kind(
            KeyCode::Char('y'),
            KeyModifiers::NONE,
            KeyEventKind::Repeat
        )))
        .unwrap());
    assert!(!ws.event(Event::Key(KeyCode::Char('y').into())).unwrap());
    assert!(!ws
        .event(Event::Key(KeyEvent::new(
            KeyCode::F(9),
            KeyModifiers::CONTROL
        )))
        .unwrap());
    assert!(ws.event(Event::Key(KeyCode::F(9).into())).unwrap());
}

#[test]
fn zoom_uses_every_cell_and_normal_mode_reserves_only_the_tab_and_key_rows() {
    assert_eq!(
        view::content(Size::new(92, 36), false),
        Rect::new(0, 1, 92, 34)
    );
    assert_eq!(
        view::content(Size::new(92, 36), true),
        Rect::new(0, 0, 92, 36)
    );
    assert_eq!(view::content(Size::new(2, 1), false), Rect::new(0, 0, 2, 1));
}
