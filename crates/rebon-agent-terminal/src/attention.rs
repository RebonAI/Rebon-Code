//! 合并连续重绘，只将稳定、仍在当前屏幕上的请求交给用户。

use std::path::Path;
use std::time::{Duration, Instant};

use alacritty_terminal::grid::Dimensions;
use rebon_permission_relay::attention::{LiveRegistration, LiveStatus, Ticket};

use crate::{Kind, Screen, Status, TermMode};
use rebon_permission_relay::detect::{self, Prompt};

const SAMPLE: Duration = Duration::from_millis(100);
const SETTLE: Duration = Duration::from_millis(350);
const IDLE_SETTLE: Duration = Duration::from_millis(1_500);
const STALLED: Duration = Duration::from_secs(45);
const RETRY: Duration = Duration::from_secs(5);

struct Candidate {
    prompt: Prompt,
    since: Instant,
    visible: bool,
    ticket: Option<Ticket>,
    retry_at: Instant,
}

pub(super) struct Observer {
    session: String,
    agent: String,
    shell: bool,
    native: bool,
    current: Option<Candidate>,
    registration: Option<LiveRegistration>,
    register_at: Instant,
    handled: Option<Prompt>,
    last_prompt_row: usize,
    next_sample: Instant,
    last_activity: Instant,
    dirty: bool,
    bell: bool,
    working: bool,
    turn_started: bool,
    idle_since: Option<Instant>,
    idle: bool,
}

impl Observer {
    pub(super) fn new(session: String, agent: String, native: bool) -> Self {
        let now = Instant::now();
        let shell = matches!(
            agent.to_ascii_lowercase().as_str(),
            "sh" | "bash" | "zsh" | "fish" | "cmd" | "powershell" | "pwsh" | "nu"
        );
        Self {
            session,
            agent,
            native,
            shell,
            current: None,
            registration: None,
            register_at: now,
            handled: None,
            last_prompt_row: 0,
            next_sample: now,
            last_activity: now,
            dirty: true,
            bell: false,
            working: false,
            turn_started: false,
            idle_since: None,
            idle: false,
        }
    }

    pub(super) fn status(&self) -> Status {
        match &self.current {
            Some(active) if active.visible => Status::NeedsInput(active.prompt.kind),
            _ if self.working => Status::Working,
            _ if self.idle => Status::Idle,
            _ => Status::Running,
        }
    }

    #[cfg(test)]
    pub(super) fn is_local_for_test(&self) -> bool {
        self.registration.is_none() && self.current.as_ref().is_none_or(|c| c.ticket.is_none())
    }

    pub(super) fn question(&self) -> Option<&str> {
        self.current
            .as_ref()
            .filter(|p| p.visible)
            .map(|p| p.prompt.text.as_str())
    }

    /// 登记和问题票据相互独立。普通的切换、输入和重新识别不会更换会话 ID。
    pub(super) fn sync_registration(&mut self, inbox: Option<&Path>, cwd: &Path, now: Instant) {
        let Some(inbox) = inbox else {
            self.registration = None;
            return;
        };
        if now < self.register_at {
            return;
        }
        let status = match self.status() {
            Status::Running => LiveStatus::Running,
            Status::Idle => LiveStatus::Idle,
            Status::Working => LiveStatus::Working,
            Status::NeedsInput(kind) => LiveStatus::NeedsInput(kind),
            Status::Exited(_) => unreachable!("the observer tracks only live terminals"),
        };
        let result = match &mut self.registration {
            Some(registration) => registration.update(status),
            None => LiveRegistration::publish(inbox, &self.session, &self.agent, cwd, status)
                .map(|registration| self.registration = Some(registration)),
        };
        if let Err(error) = result {
            self.registration = None;
            self.register_at = now + RETRY;
            tracing::debug!(%error, "terminal registration unavailable");
        }
    }

    pub(super) fn invalidate(&mut self) {
        self.current = None;
        self.idle_since = None;
        self.idle = false;
        self.dirty = true;
        self.bell = false;
    }

    /// 移动光标、切换标签或改变视口需要重新读屏，不表示用户已选择选项。
    pub(super) fn recheck(&mut self, now: Instant) {
        self.dirty = true;
        self.next_sample = now + SAMPLE;
    }

    pub(super) fn on_input(&mut self, bytes: &[u8], now: Instant) {
        // 清掉票据后即使收到同一帧的光标闪烁，也不应让刚处理的问题重新弹出。
        if let Some(active) = self.current.take() {
            self.handled = Some(active.prompt);
        }
        self.last_activity = now;
        self.idle_since = None;
        self.idle = false;
        self.turn_started = !self.shell && (bytes.ends_with(b"\r") || bytes.ends_with(b"\x1b[13u"));
        self.bell = false;
    }

    /// 采样和刷新票据不依赖当前选中的标签。长时间没有变化时不再遍历网格。
    pub(super) fn tick(
        &mut self,
        screen: &Screen,
        changed: bool,
        alert: bool,
        inbox: Option<&Path>,
        now: Instant,
    ) -> Option<(Prompt, usize, String)> {
        self.dirty |= changed || alert;
        if changed {
            self.last_activity = now;
        }
        if alert {
            self.bell = true;
        }
        if now < self.next_sample || screen.is_synchronizing() {
            return None;
        }
        self.next_sample = now + SAMPLE;
        if self.dirty {
            self.dirty = false;
            let lines = screen.logical_lines();
            // 两次授权文案可能完全一致。新的一行是另一轮提问，即使采样间隔内
            // 没有看到中间的空屏也要重新提醒。原地重绘或光标闪烁仍保持静默。
            let last = lines.iter().rposition(|s| !s.is_empty()).unwrap_or(0)
                + screen.term().grid().history_size();
            if last != self.last_prompt_row || self.bell {
                self.handled = None;
                self.last_prompt_row = last;
            }
            self.working = detect::is_working(&lines);
            self.turn_started |= self.working;
            let mut found = current_prompt(screen, &lines);
            // 先检查输入框上方的真实追问。Codex 在回合结束时也会响铃，
            // 空输入框只表示可以继续对话，不能再计入待办或触发停滞提醒。
            if found.is_none() && !self.shell && detect::is_idle_prompt(&lines) {
                self.idle_since.get_or_insert(now);
            } else {
                self.idle_since = None;
                self.idle = false;
                if found.is_none() && self.bell {
                    found = Some(Prompt::notice(Kind::Waiting, "Check the terminal."));
                }
            }
            self.bell = false;
            self.observe(found, now);
        }
        if let Some(since) = self.idle_since {
            if now.saturating_duration_since(since) >= IDLE_SETTLE {
                self.idle = true;
                self.turn_started = false;
            }
            return None;
        }
        if self.current.is_none()
            && self.turn_started
            && !self.working
            && now.saturating_duration_since(self.last_activity) >= STALLED
        {
            self.turn_started = false;
            self.observe(
                Some(Prompt::notice(
                    Kind::Waiting,
                    "No recent output. Check whether the terminal needs input.",
                )),
                now,
            );
        }
        let active = self.current.as_mut()?;
        let delay = if active.prompt.options.is_empty() {
            IDLE_SETTLE
        } else {
            SETTLE
        };
        if now.saturating_duration_since(active.since) < delay {
            return None;
        }
        active.visible = true;
        let inbox = inbox.filter(|_| !self.native)?;
        if now < active.retry_at {
            return None;
        }
        if let Some(ticket) = active.ticket.as_mut() {
            match ticket.poll() {
                Ok(Some(index)) => {
                    return Some((active.prompt.clone(), index, ticket.notice().id.clone()))
                }
                Ok(None) => {}
                Err(error) => {
                    tracing::debug!(%error, "terminal notice expired or unavailable");
                    active.ticket = None;
                    active.retry_at = now + RETRY;
                }
            }
        } else {
            let p = &active.prompt;
            match Ticket::publish(
                inbox,
                &self.session,
                &self.agent,
                p.kind,
                &p.text,
                &p.options,
            ) {
                Ok(ticket) => active.ticket = Some(ticket),
                Err(error) => {
                    tracing::debug!(%error, "could not publish terminal notice");
                    active.retry_at = now + RETRY;
                }
            }
        }
        None
    }

    fn observe(&mut self, found: Option<Prompt>, now: Instant) {
        let Some(prompt) = found else {
            self.current = None;
            self.handled = None;
            return;
        };
        if self
            .handled
            .as_ref()
            .is_some_and(|p| p.same_question(&prompt))
        {
            return;
        }
        self.handled = None;
        if let Some(current) = &mut self.current {
            if current.prompt.same_question(&prompt) {
                current.prompt = prompt;
                return;
            }
        }
        self.current = Some(Candidate {
            prompt,
            since: now,
            visible: false,
            ticket: None,
            retry_at: now,
        });
    }
}

fn current_prompt(screen: &Screen, lines: &[String]) -> Option<Prompt> {
    let prompt = detect::detect(lines)?;
    // 顶部是跨入滚动历史的残行时，不允许只看后半个命令或路径做授权。
    if !prompt.options.is_empty()
        && screen.first_row_is_partial()
        && lines
            .first()
            .is_some_and(|s| !s.trim().is_empty() && prompt.text.contains(s.trim()))
    {
        return Some(Prompt::notice(
            Kind::Question,
            "Review the complete request in the terminal.",
        ));
    }
    Some(prompt)
}

/// 只从刚重新读到的屏幕取得光标和按键。回滚区里的旧菜单永远不能作答。
pub(super) fn verified_reply(screen: &Screen, expected: &Prompt, option: usize) -> Option<Vec<u8>> {
    if screen.is_synchronizing() {
        return None;
    }
    let current = current_prompt(screen, &screen.logical_lines())?;
    if !current.same_question(expected) {
        return None;
    }
    let modes = screen.modes();
    let cursor = modes.contains(TermMode::APP_CURSOR)
        && !modes.intersects(TermMode::DISAMBIGUATE_ESC_CODES | TermMode::REPORT_ALL_KEYS_AS_ESC);
    let keys = current.keys_for(option, cursor)?;
    if !modes.contains(TermMode::REPORT_ALL_KEYS_AS_ESC) {
        return Some(keys);
    }
    // Kitty 的全按键模式仍使用 CSI 方向键，普通字符与回车必须编码为 CSI u。
    let mut encoded = Vec::new();
    let mut rest = keys.as_slice();
    while let [0x1b, b'[', direction @ (b'A' | b'B'), tail @ ..] = rest {
        encoded.extend_from_slice(&[0x1b, b'[', *direction]);
        rest = tail;
    }
    for byte in rest {
        encoded.extend_from_slice(format!("\x1b[{byte}u").as_bytes());
    }
    Some(encoded)
}

#[cfg(test)]
mod tests;
