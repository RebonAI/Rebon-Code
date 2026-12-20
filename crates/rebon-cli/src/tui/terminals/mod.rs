//! Live agent terminals. The standalone command and the F6 overlay drive
//! the same workspace. Only this front end knows about Ratatui or shortcuts.

mod events;
mod input;
mod launcher;
mod screen;
mod view;

use std::collections::VecDeque;
use std::io::{IsTerminal, Stdout};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use anyhow::{ensure, Context, Result};
use ratatui::backend::CrosstermBackend;
use ratatui::crossterm::event::{
    Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::layout::{Rect, Size};
use ratatui::Terminal;
use rebon_agent_terminal::{AgentManager, Command, Session, SessionId, Status, TermMode};

use super::effects::{self, TRANSITION};
use super::terminal::TerminalGuard;
use launcher::Launcher;

type Tty = Terminal<CrosstermBackend<Stdout>>;
const FRAME: Duration = Duration::from_millis(16);

#[derive(Clone, Copy)]
enum Language {
    En,
    Zh,
    Ja,
}

impl Language {
    fn current() -> Self {
        let locale = crate::rebon_config::saved_language_locale()
            .or_else(|| std::env::var("LC_ALL").ok())
            .or_else(|| std::env::var("LANG").ok())
            .unwrap_or_default()
            .to_ascii_lowercase();
        if locale.starts_with("zh") {
            Self::Zh
        } else if locale.starts_with("ja") {
            Self::Ja
        } else {
            Self::En
        }
    }

    fn t(self, en: &'static str, zh: &'static str, ja: &'static str) -> &'static str {
        match self {
            Self::En => en,
            Self::Zh => zh,
            Self::Ja => ja,
        }
    }
}

enum Overlay {
    Launcher(Launcher),
    Help,
    Stop(SessionId),
    Quit,
    Paste {
        id: SessionId,
        bytes: Vec<u8>,
        screen: Vec<String>,
    },
}

#[derive(Clone, Copy)]
enum Target {
    Tab(usize),
    Preset(usize),
    Field(bool),
    Shortcut(u8),
    Launch,
    Cancel,
    Confirm,
}

pub(in crate::tui) struct Workspace {
    agents: AgentManager,
    reader: events::Reader,
    focused: Option<SessionId>,
    host_active: bool,
    active: usize,
    root: PathBuf,
    lang: Language,
    embedded: bool,
    local_only: bool,
    parent_waiting: bool,
    zoom: bool,
    literal: bool,
    overlay: Option<Overlay>,
    error: Option<String>,
    size: Size,
    targets: Vec<(Rect, Target)>,
    transition: Option<Instant>,
    motion: bool,
    dirty: bool,
}

impl Workspace {
    pub(in crate::tui) fn new(root: PathBuf, embedded: bool, local_only: bool) -> Self {
        let local_only = local_only || rebon_types::env::env_truthy("REBON_TERMINAL_LOCAL_ONLY");
        let motion = effects::enabled();
        Self {
            agents: if local_only {
                AgentManager::new(None)
            } else {
                AgentManager::default()
            },
            reader: events::Reader::default(),
            focused: None,
            host_active: true,
            active: 0,
            overlay: Some(Overlay::Launcher(Launcher::new(&root))),
            root,
            lang: Language::current(),
            embedded,
            local_only,
            parent_waiting: false,
            zoom: false,
            literal: false,
            error: None,
            size: Size::default(),
            targets: Vec::new(),
            motion,
            transition: motion.then(Instant::now),
            dirty: true,
        }
    }

    fn sessions(&self) -> &[Session] {
        self.agents.sessions()
    }

    fn current(&self) -> Option<&Session> {
        self.sessions().get(self.active)
    }

    fn current_mut(&mut self) -> Option<&mut Session> {
        let id = self.current()?.id();
        self.agents.get_mut(id)
    }

    pub(in crate::tui) fn running(&self) -> bool {
        self.sessions()
            .iter()
            .any(|s| !matches!(s.status(), Status::Exited(_)))
    }

    pub(in crate::tui) fn waiting(&self) -> bool {
        self.sessions()
            .iter()
            .any(|s| matches!(s.status(), Status::NeedsInput(_)))
    }

    pub(in crate::tui) fn pump(&mut self) {
        self.dirty |= self.agents.pump();
    }

    pub(in crate::tui) fn resume(&mut self) {
        self.literal = false;
        self.host_active = true;
        self.changed();
    }

    /// 回到 Rebon 后终端仍可能在修改文件。主会话明确退出时，
    /// 用同一张确认卡显示将停止的进程，继续刷新 PTY 并接收桌面答复。
    pub(in crate::tui) fn confirm_host_exit(
        &mut self,
        terminal: &mut Tty,
        events: &mut VecDeque<Event>,
    ) -> Result<bool> {
        let previous = self.overlay.replace(Overlay::Quit);
        self.error = None;
        self.resume();
        let approved = loop {
            let finished = self.step(terminal, events, false)?;
            // 只有确认按钮和 F9 会同时消耗 Quit 并请求退出。F6 只返回主窗口。
            if finished || !matches!(self.overlay, Some(Overlay::Quit)) {
                break finished && self.overlay.is_none();
            }
        };
        self.host_active = false;
        self.sync_focus();
        self.overlay = previous;
        Ok(approved)
    }

    fn sync_focus(&mut self) {
        let next = self
            .current()
            .filter(|s| {
                self.host_active
                    && self.overlay.is_none()
                    && s.screen().modes().contains(TermMode::FOCUS_IN_OUT)
                    && !matches!(s.status(), Status::Exited(_))
            })
            .map(Session::id);
        if next == self.focused {
            return;
        }
        for (id, bytes) in [(self.focused, b"\x1b[O"), (next, b"\x1b[I")] {
            if let Some(session) = id.and_then(|id| self.agents.get_mut(id)) {
                let _ = session.report(bytes);
            }
        }
        self.focused = next;
    }

    fn changed(&mut self) {
        self.dirty = true;
        self.transition = self.motion.then(Instant::now);
    }

    fn select(&mut self, index: usize) {
        if index < self.sessions().len() {
            self.active = index;
            self.overlay = None;
            self.error = None;
            self.changed();
        }
    }

    fn open(&mut self, command: Command) -> Result<()> {
        let area = view::content(self.size, self.zoom);
        self.agents.spawn(command, area.width, area.height)?;
        self.select(self.sessions().len() - 1);
        Ok(())
    }

    fn launch(&mut self) -> Result<()> {
        if let Some(Overlay::Launcher(form)) = &self.overlay {
            let command = form.resolve(&self.root, self.lang)?;
            self.open(command)?;
        }
        Ok(())
    }

    fn close(&mut self, id: SessionId) -> Result<()> {
        self.agents.close(id)?;
        let n = self.sessions().len();
        if n == 0 {
            self.active = 0;
            self.zoom = false;
            self.overlay = Some(Overlay::Launcher(Launcher::new(&self.root)));
            self.changed();
        } else {
            self.select(self.active.min(n - 1));
        }
        Ok(())
    }

    fn shortcut(&mut self, number: u8) -> Result<bool> {
        let n = self.sessions().len();
        match number {
            1 => self.overlay = Some(Overlay::Help),
            2 => {
                let cwd = self.current().map(Session::cwd).unwrap_or(&self.root);
                self.overlay = Some(Overlay::Launcher(Launcher::new(cwd)));
            }
            3 if n > 0 => self.select((self.active + n - 1) % n),
            4 if n > 0 => self.select((self.active + 1) % n),
            5 => {
                if let Some(index) = (1..=n)
                    .map(|i| (self.active + i) % n)
                    .find(|&i| matches!(self.sessions()[i].status(), Status::NeedsInput(_)))
                {
                    self.select(index);
                    if let Some(session) = self.current_mut() {
                        session.scroll(0);
                    }
                } else if self.parent_waiting {
                    return Ok(true);
                }
            }
            6 if self.embedded || !self.running() => return Ok(true),
            6 => self.overlay = Some(Overlay::Quit),
            7 if n > 0 => self.zoom = !self.zoom,
            8 => {
                if let Some(session) = self.current() {
                    let id = session.id();
                    if matches!(session.status(), Status::Exited(_)) {
                        self.close(id)?;
                    } else {
                        self.overlay = Some(Overlay::Stop(id));
                    }
                }
            }
            _ => {}
        }
        self.changed();
        Ok(false)
    }

    fn cancel(&mut self) -> bool {
        if self.sessions().is_empty() && matches!(self.overlay, Some(Overlay::Launcher(_))) {
            return true;
        }
        self.overlay = self
            .sessions()
            .is_empty()
            .then(|| Overlay::Launcher(Launcher::new(&self.root)));
        false
    }

    fn confirm(&mut self) -> Result<bool> {
        match self.overlay.take() {
            Some(Overlay::Stop(id)) => self.close(id)?,
            Some(Overlay::Quit) => return Ok(true),
            Some(Overlay::Paste { id, bytes, screen }) => {
                self.agents
                    .get_mut(id)
                    .context("terminal closed")?
                    .paste_if_unchanged(&screen, &bytes)?;
            }
            other => self.overlay = other,
        }
        Ok(false)
    }

    fn paste(&mut self, text: &str) -> Result<()> {
        ensure!(
            text.len() <= events::MAX_PASTE_BYTES,
            "{}",
            self.lang.t(
                "Paste is too large",
                "粘贴内容过大",
                "貼り付け内容が大きすぎます"
            )
        );
        if let Some(Overlay::Launcher(launcher)) = &mut self.overlay {
            ensure!(
                !text.chars().any(char::is_control),
                "{}",
                self.lang.t(
                    "Paste a single line",
                    "请粘贴单行内容",
                    "1 行だけ貼り付けてください"
                )
            );
            ensure!(
                launcher.field().insert(text),
                "{}",
                self.lang.t(
                    "Command or path is too long",
                    "命令或目录过长",
                    "コマンドまたはパスが長すぎます"
                )
            );
        } else if self.overlay.is_none() {
            if let Some(session) = self.current_mut() {
                let modes = session.screen().modes();
                let bytes = input::paste_bytes(text, modes);
                if !modes.contains(TermMode::BRACKETED_PASTE) && bytes.contains(&b'\r') {
                    // 旧式 shell 会把换行直接执行。用户明确同意后才允许发送整段粘贴。
                    self.overlay = Some(Overlay::Paste {
                        id: session.id(),
                        bytes,
                        screen: session.hold_for_paste(),
                    });
                } else {
                    session.write(&bytes)?;
                }
            }
        }
        Ok(())
    }

    fn on_key(&mut self, key: KeyEvent) -> Result<bool> {
        let release = key.kind == KeyEventKind::Release;
        let press = key.kind == KeyEventKind::Press;
        if !self.literal {
            if let KeyCode::F(n @ 1..=8) = key.code {
                if key.modifiers.is_empty() {
                    if press && (self.overlay.is_none() || n == 6) {
                        return self.shortcut(n);
                    }
                    return Ok(false);
                }
            }
            if key.modifiers == (KeyModifiers::CONTROL | KeyModifiers::SHIFT)
                && matches!(key.code, KeyCode::Char('v' | 'V'))
            {
                if press && matches!(self.overlay, None | Some(Overlay::Launcher(_))) {
                    self.paste(&arboard::Clipboard::new()?.get_text()?)?;
                }
                return Ok(false);
            }
        }
        if self.overlay.is_some() {
            if release {
                return Ok(false);
            }
            if key.code == KeyCode::Esc
                || (key.code == KeyCode::Char('c') && key.modifiers == KeyModifiers::CONTROL)
            {
                return Ok(self.cancel());
            }
            match &mut self.overlay {
                Some(Overlay::Launcher(_)) if key.code == KeyCode::Enter && press => {
                    self.launch()?
                }
                Some(Overlay::Launcher(form)) => form.key(key),
                Some(Overlay::Help) => return Ok(self.cancel()),
                // 粘贴文本可能以 y 或换行结尾，不能让尾部输入确认停止进程或执行多行命令。
                _ if press && key.modifiers.is_empty() && key.code == KeyCode::F(9) => {
                    return self.confirm()
                }
                _ => {}
            }
            return Ok(false);
        }
        if !self.literal && key.code == KeyCode::Char('g') && key.modifiers == KeyModifiers::CONTROL
        {
            if press {
                self.literal = true;
            }
            return Ok(false);
        }
        if self.literal && release {
            return Ok(false);
        }
        let literal = std::mem::take(&mut self.literal);
        let area = view::content(self.size, self.zoom);
        let Some(session) = self.current_mut() else {
            return Ok(false);
        };
        if !literal
            && key.modifiers == KeyModifiers::SHIFT
            && matches!(key.code, KeyCode::PageUp | KeyCode::PageDown | KeyCode::End)
        {
            if !release {
                let step = i32::from(area.height.saturating_sub(1).max(1));
                session.scroll(match key.code {
                    KeyCode::PageUp => step,
                    KeyCode::PageDown => -step,
                    _ => 0,
                });
            }
        } else if matches!(session.status(), Status::Exited(_)) {
            if press && key.code == KeyCode::Enter {
                let id = session.id();
                self.agents.restart(id, area.width, area.height)?;
                self.changed();
            }
        } else if let Some(bytes) = input::key_bytes(key, session.screen().modes()) {
            if release {
                session.report(&bytes)?;
            } else if matches!(
                key.code,
                KeyCode::Up
                    | KeyCode::Down
                    | KeyCode::Left
                    | KeyCode::Right
                    | KeyCode::Home
                    | KeyCode::End
                    | KeyCode::PageUp
                    | KeyCode::PageDown
                    | KeyCode::Tab
                    | KeyCode::BackTab
            ) {
                session.navigate(&bytes)?;
            } else {
                session.write(&bytes)?;
            }
        }
        Ok(false)
    }

    fn mouse(&mut self, mut mouse: MouseEvent) -> Result<bool> {
        let pos = (mouse.column, mouse.row).into();
        if mouse.kind == MouseEventKind::Down(MouseButton::Left) {
            if let Some((_, target)) = self.targets.iter().find(|(r, _)| r.contains(pos)).copied() {
                match target {
                    Target::Tab(index) => self.select(index),
                    Target::Shortcut(n) => return self.shortcut(n),
                    Target::Preset(i) => {
                        if let Some(Overlay::Launcher(form)) = &mut self.overlay {
                            form.select(i);
                        }
                    }
                    Target::Field(directory) => {
                        if let Some(Overlay::Launcher(form)) = &mut self.overlay {
                            form.directory = directory;
                        }
                    }
                    Target::Launch => self.launch()?,
                    Target::Cancel => return Ok(self.cancel()),
                    Target::Confirm => return self.confirm(),
                }
                return Ok(false);
            }
        }
        let area = view::content(self.size, self.zoom);
        if self.overlay.is_some() || !area.contains(pos) {
            return Ok(false);
        }
        mouse.column -= area.x;
        mouse.row -= area.y;
        let Some(session) = self.current_mut() else {
            return Ok(false);
        };
        let modes = session.screen().modes();
        let scroll = match mouse.kind {
            MouseEventKind::ScrollUp => 3,
            MouseEventKind::ScrollDown => -3,
            _ => 0,
        };
        if scroll != 0
            && (mouse.modifiers.contains(KeyModifiers::SHIFT)
                || session.screen().offset() != 0
                || matches!(session.status(), Status::Exited(_)))
        {
            session.scroll(scroll);
        } else if let Some(bytes) = input::mouse_bytes(mouse, modes) {
            if matches!(mouse.kind, MouseEventKind::Down(_) | MouseEventKind::Up(_)) {
                session.defer_reply();
            }
            session.report(&bytes)?;
        } else if scroll != 0 {
            session.scroll(scroll);
        }
        Ok(false)
    }

    fn event(&mut self, event: Event) -> Result<bool> {
        self.dirty = true;
        match event {
            Event::Key(key) => {
                if key.kind == KeyEventKind::Press {
                    self.error = None;
                }
                return self.on_key(key);
            }
            Event::Paste(text) => self.paste(&text)?,
            Event::Mouse(mouse) => return self.mouse(mouse),
            Event::FocusLost => self.host_active = false,
            Event::FocusGained => self.host_active = true,
            Event::Resize(_, _) => {}
        }
        Ok(false)
    }

    /// 外层事件循环和独立模式共用这个非阻塞步骤。每次只画需要更新的画面。
    pub(in crate::tui) fn step(
        &mut self,
        terminal: &mut Tty,
        events: &mut VecDeque<Event>,
        parent_waiting: bool,
    ) -> Result<bool> {
        // 先处理同一轮已到达的本地输入，防止晚到的桌面回执把本地按键挤进下一题。
        if let Some(event) = self.reader.next_event(events)? {
            match self.event(event) {
                Ok(true) => {
                    self.host_active = false;
                    self.sync_focus();
                    return Ok(true);
                }
                Ok(false) => {}
                Err(error) => {
                    self.zoom = false;
                    self.error = Some(format!("{error:#}"));
                }
            }
        }
        if self.reader.has_pending_input()
            || !events.is_empty()
            || matches!(self.overlay, Some(Overlay::Paste { .. }))
        {
            if let Some(session) = self.current_mut() {
                session.defer_reply();
            }
        }
        self.pump();
        self.sync_focus();
        if self.parent_waiting != parent_waiting {
            self.parent_waiting = parent_waiting;
            self.changed();
        }
        if self.dirty || self.transition.is_some() {
            self.size = terminal.size()?;
            let area = view::content(self.size, self.zoom);
            if let Some(session) = self.current_mut() {
                if let Err(error) = session.resize(area.width, area.height) {
                    self.error = Some(format!("{error:#}"));
                }
            }
            let _frame = super::runner::terminal_capabilities::begin_synchronized_frame();
            terminal.draw(|frame| view::draw(self, frame))?;
            self.dirty = false;
        }
        Ok(false)
    }
}

pub(crate) fn run(agents: Vec<String>, args: Vec<String>, no_desktop: bool) -> Result<()> {
    ensure!(
        agents.len() == 1 || args.is_empty(),
        "arguments after -- require exactly one CLI"
    );
    ensure!(
        std::io::stdin().is_terminal() && std::io::stdout().is_terminal(),
        "agent terminals require an interactive terminal"
    );
    super::apply_saved_theme_for_startup_dialogs();
    let mut guard = TerminalGuard::enter()?;
    guard.set_title("Rebon · Agent terminals");
    let cwd = std::env::current_dir()?;
    let mut workspace = Workspace::new(cwd.clone(), false, no_desktop);
    workspace.size = guard.terminal().size()?;
    let mut errors = Vec::new();
    for agent in agents {
        let command = launcher::command(&agent, args.clone(), cwd.clone())?;
        if let Err(err) = workspace.open(command) {
            errors.push(format!("{err:#}"));
        }
    }
    workspace.select(0);
    if !errors.is_empty() {
        workspace.error = Some(errors.join(" · "));
    }
    let mut events = VecDeque::new();
    while !workspace.step(guard.terminal(), &mut events, false)? {}
    Ok(())
}

#[cfg(test)]
mod tests;
