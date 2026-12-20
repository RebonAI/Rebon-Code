//! Interactive agents run in isolated PTYs. UI clients only select, size and drive sessions.
//! There is no shell expansion or translation through a chat/model provider.

mod attention;
mod process;
mod pty;
pub mod screen;

use std::path::{Path, PathBuf};
use std::time::Instant;

use anyhow::{ensure, Context, Result};
use attention::Observer;
use pty::Terminal;
use rebon_permission_relay::attention::{Delivery, ReplySink};
use rebon_permission_relay::detect::Prompt;
use screen::Screen;

pub use alacritty_terminal::{self as vt, term::TermMode};
pub use rebon_permission_relay::attention::Kind;

/// 仅展示可执行文件名。命令参数可能包含用户提示或令牌，不能进通知或日志。
#[derive(Clone)]
pub struct Command {
    pub program: String,
    pub args: Vec<String>,
    pub cwd: PathBuf,
}

impl Command {
    pub fn name(&self) -> &str {
        Path::new(&self.program)
            .file_stem()
            .and_then(|name| name.to_str())
            .unwrap_or(&self.program)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Running,
    Working,
    Idle,
    NeedsInput(Kind),
    Exited(u32),
}

/// A stable identity within this process. Reordering tabs never reuses a key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SessionId(u64);

impl SessionId {
    pub fn number(self) -> u64 {
        self.0
    }
}

pub struct Session {
    id: SessionId,
    command: Command,
    observer: Observer,
    terminal: Terminal,
}

impl Session {
    pub fn id(&self) -> SessionId {
        self.id
    }

    pub fn name(&self) -> &str {
        self.command.name()
    }

    pub fn cwd(&self) -> &Path {
        &self.command.cwd
    }

    pub fn screen(&self) -> &Screen {
        self.terminal.screen()
    }

    pub fn status(&self) -> Status {
        if let Some(exit) = self.terminal.exit_code() {
            Status::Exited(exit)
        } else {
            self.observer.status()
        }
    }

    pub fn question(&self) -> Option<&str> {
        self.observer.question()
    }

    /// 本地输入有优先权。接收按键后撤回旧提问，不能让迟到的桌面选择落入下一行。
    pub fn write(&mut self, bytes: &[u8]) -> Result<()> {
        self.send_input(bytes, None)
    }

    fn send_input(&mut self, bytes: &[u8], sink: Option<ReplySink>) -> Result<()> {
        if !bytes.is_empty() {
            self.terminal.write_tracked(bytes, sink)?;
            self.terminal.scroll(0);
            self.observer.on_input(bytes, Instant::now());
        }
        Ok(())
    }

    pub fn scroll(&mut self, rows: i32) {
        self.terminal.scroll(rows);
    }

    /// 转发光标移动及终端报告，避免把选中另一行误当作已经同意或拒绝。
    pub fn navigate(&mut self, bytes: &[u8]) -> Result<()> {
        self.terminal.write(bytes)?;
        self.terminal.scroll(0);
        self.defer_reply();
        Ok(())
    }

    pub fn defer_reply(&mut self) {
        self.observer.recheck(Instant::now());
    }

    /// 多行粘贴需要第二次确认时，先撤回桌面选项，保留用户当时看到的画面。
    pub fn hold_for_paste(&mut self) -> Vec<String> {
        self.observer.invalidate();
        self.terminal.screen().lines()
    }

    pub fn paste_if_unchanged(&mut self, expected: &[String], bytes: &[u8]) -> Result<()> {
        self.terminal.pump();
        self.observer.invalidate();
        ensure!(
            self.terminal.accepts_input()
                && !self.screen().is_synchronizing()
                && !self.screen().modes().contains(TermMode::BRACKETED_PASTE)
                && self.screen().lines() == expected,
            "The terminal changed. Review it before pasting again."
        );
        self.write(bytes)
    }

    pub fn report(&mut self, bytes: &[u8]) -> Result<()> {
        self.terminal.write(bytes)
    }

    pub fn resize(&mut self, cols: u16, rows: u16) -> Result<()> {
        if self.terminal.exit_code().is_none()
            && self.screen().size() != screen::dimensions(cols, rows)
        {
            self.terminal.resize(cols, rows)?;
            self.observer.recheck(Instant::now());
        }
        Ok(())
    }

    fn pump(&mut self, inbox: Option<&Path>, now: Instant) -> bool {
        let changed = self.service(inbox, now);
        let live = inbox.filter(|_| self.terminal.accepts_input());
        self.observer
            .sync_registration(live, &self.command.cwd, now);
        changed
    }

    fn service(&mut self, inbox: Option<&Path>, now: Instant) -> bool {
        let before = self.status();
        let changed = self.terminal.pump();
        if !self.terminal.accepts_input() {
            self.observer.invalidate();
        } else {
            let alert = self.terminal.take_alert();
            let answer = self
                .observer
                .tick(self.terminal.screen(), changed, alert, inbox, now);
            if let Some((prompt, index, id)) = answer {
                let sink = inbox.and_then(|path| ReplySink::new(path, &id));
                self.apply_reply(&prompt, index, sink);
                return true;
            }
        }
        changed || before != self.status()
    }

    fn apply_reply(&mut self, prompt: &Prompt, index: usize, sink: Option<ReplySink>) {
        // 收到答复后再读取一次 PTY。只允许当前屏幕生成的有限按键；
        // 旧问题、已结束的进程及尚未完成的重绘都不能接收本次答复。
        self.terminal.pump();
        let keys = self
            .terminal
            .accepts_input()
            .then(|| attention::verified_reply(self.screen(), prompt, index))
            .flatten();
        let Some(keys) = keys else {
            if let Some(sink) = sink {
                sink.finish(Delivery::Stale);
            }
            self.observer.invalidate();
            return;
        };
        if let Err(error) = self.send_input(&keys, sink) {
            tracing::warn!(%error, "terminal could not accept the selected option");
            self.observer.invalidate();
        }
    }
}

/// Runs every terminal, including hidden tabs. A UI can be detached and reopened
/// without moving the child processes or pausing their prompt detection.
pub struct AgentManager {
    sessions: Vec<Session>,
    next_id: u64,
    inbox: Option<PathBuf>,
}

impl Default for AgentManager {
    fn default() -> Self {
        let local = std::env::var("REBON_TERMINAL_LOCAL_ONLY").as_deref() == Ok("1");
        Self::new((!local).then(rebon_permission_relay::attention::inbox_dir))
    }
}

impl AgentManager {
    /// Pass `None` for an entirely local workspace without Desktop forwarding.
    pub fn new(inbox: Option<PathBuf>) -> Self {
        Self {
            sessions: Vec::new(),
            next_id: 1,
            inbox,
        }
    }

    pub fn spawn(&mut self, command: Command, cols: u16, rows: u16) -> Result<SessionId> {
        let terminal = Terminal::spawn(
            &command.program,
            &command.args,
            &command.cwd,
            cols,
            rows,
            self.inbox.is_none(),
        )
        .with_context(|| format!("could not start {}", command.name()))?;
        let id = SessionId(self.next_id);
        self.next_id += 1;
        // 用实际启动的本版本 rebon 提供原生结构化问答，避免一份授权同时出现两张卡。
        let native = std::env::current_exe().is_ok_and(|exe| exe == Path::new(&command.program));
        let mut label = format!("#{} · {}", id.number(), std::process::id());
        if let Some(folder) = command
            .cwd
            .file_name()
            .and_then(|s| s.to_str())
            .filter(|s| {
                s.len() <= 80 && !rebon_permission_relay::detect::contains_sensitive_text(s)
            })
        {
            label.push_str(" · ");
            label.push_str(folder);
        }
        let mut observer = Observer::new(label, command.name().to_owned(), native);
        if terminal.accepts_input() {
            observer.sync_registration(self.inbox.as_deref(), &command.cwd, Instant::now());
        }
        self.sessions.push(Session {
            id,
            command,
            observer,
            terminal,
        });
        Ok(id)
    }

    pub fn sessions(&self) -> &[Session] {
        &self.sessions
    }

    pub fn get_mut(&mut self, id: SessionId) -> Option<&mut Session> {
        self.sessions.iter_mut().find(|session| session.id == id)
    }

    /// Service all PTYs even if a previous tab changed, so busy output on one
    /// cannot starve another tab of replies or Desktop heartbeats.
    pub fn pump(&mut self) -> bool {
        let now = Instant::now();
        let mut changed = false;
        for session in &mut self.sessions {
            changed |= session.pump(self.inbox.as_deref(), now);
        }
        changed
    }

    pub fn close(&mut self, id: SessionId) -> Result<()> {
        let index = self
            .sessions
            .iter()
            .position(|s| s.id == id)
            .context("terminal closed")?;
        let session = &mut self.sessions[index];
        if session.terminal.exit_code().is_none() {
            session.terminal.stop()?;
        }
        self.sessions.remove(index);
        Ok(())
    }

    pub fn restart(&mut self, id: SessionId, cols: u16, rows: u16) -> Result<SessionId> {
        let index = self
            .sessions
            .iter()
            .position(|s| s.id == id)
            .context("terminal closed")?;
        ensure!(
            self.sessions[index].terminal.exit_code().is_some(),
            "terminal still running"
        );
        let new = self.spawn(self.sessions[index].command.clone(), cols, rows)?;
        self.sessions.swap_remove(index);
        Ok(new)
    }
}

#[cfg(test)]
mod registration_tests {
    use super::*;
    use rebon_permission_relay::attention::{live_sessions, pending};
    use std::time::Duration;

    fn shell(cwd: &Path) -> Command {
        #[cfg(windows)]
        let (program, args) = (
            "cmd.exe",
            &["/d", "/q", "/k", "echo", "private-argument"][..],
        );
        #[cfg(unix)]
        let (program, args) = (
            "/bin/sh",
            &["-c", "echo private-argument; exec /bin/sh"][..],
        );
        Command {
            program: program.to_string(),
            args: args.iter().map(|arg| arg.to_string()).collect(),
            cwd: cwd.to_owned(),
        }
    }

    #[test]
    fn closing_and_restarting_real_ptys_retires_their_registrations() -> Result<()> {
        let cwd = tempfile::tempdir()?;
        let inbox = cwd.path().join("inbox");
        let mut agents = AgentManager::new(Some(inbox.clone()));
        let a = agents.spawn(shell(cwd.path()), 96, 12)?;
        let b = agents.spawn(shell(cwd.path()), 96, 12)?;
        let before = live_sessions(&inbox);
        assert_eq!(before.len(), 2);
        assert!(pending(&inbox).is_empty());
        assert!(before
            .iter()
            .all(|s| !s.session.contains("private-argument")));
        agents.close(b)?;
        let remaining = live_sessions(&inbox);
        assert_eq!(remaining.len(), 1);
        assert!(remaining[0].session.starts_with("#1 · "));
        agents.get_mut(a).unwrap().write(b"exit 3\r")?;
        let deadline = Instant::now() + Duration::from_secs(5);
        while !matches!(agents.get_mut(a).unwrap().status(), Status::Exited(_)) {
            agents.pump();
            assert!(Instant::now() < deadline, "PTY did not exit");
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(live_sessions(&inbox).is_empty());
        let c = agents.restart(a, 96, 12)?;
        let restarted = live_sessions(&inbox);
        assert_eq!(restarted.len(), 1);
        assert!(restarted[0]
            .session
            .starts_with(&format!("#{} · ", c.number())));
        assert!(before.iter().all(|old| old.id != restarted[0].id));
        drop(agents);
        assert!(live_sessions(&inbox).is_empty());
        Ok(())
    }

    #[test]
    fn local_only_sessions_do_not_create_the_inbox() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut agents = AgentManager::new(None);
        let id = agents.spawn(shell(dir.path()), 96, 12)?;
        agents.pump();
        assert!(agents.get_mut(id).unwrap().observer.is_local_for_test());
        agents.close(id)?;
        assert_eq!(std::fs::read_dir(dir.path())?.count(), 0);
        Ok(())
    }
}
