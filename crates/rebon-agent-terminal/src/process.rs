//! 子进程只接收程序、参数和工作目录。进程树的寿命与会话绑定。

use std::io;
use std::path::Path;
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

use anyhow::{ensure, Context, Result};
use portable_pty::{Child, CommandBuilder, SlavePty};
use rebon_permission_relay::{HOST_PID_ENV, INBOX_ENV, OWNER_ENV};
use rebon_tools_core::ProcessTreeGuard;

#[cfg(windows)]
mod windows;

pub(crate) fn command(program: &str, args: &[String], cwd: &Path) -> Result<CommandBuilder> {
    ensure!(!program.trim().is_empty(), "missing agent executable");
    ensure!(
        !program.contains('\0') && !args.iter().any(|arg| arg.contains('\0')),
        "agent program or argument contains NUL"
    );
    ensure!(cwd.is_dir(), "invalid agent directory: {}", cwd.display());
    let cwd = std::path::absolute(cwd)?;
    #[cfg(windows)]
    let mut command = windows::resolve(program, &cwd)?;
    #[cfg(not(windows))]
    let mut command = CommandBuilder::new(program);
    command.cwd(cwd);
    command.args(args);
    prepare_environment(&mut command);
    Ok(command)
}

fn prepare_environment(command: &mut CommandBuilder) {
    // 每个标签页都是一个新的交互会话。不能让嵌套 CLI 的授权写回父会话。
    for marker in [
        INBOX_ENV,
        OWNER_ENV,
        HOST_PID_ENV,
        "REBON_TERMINAL_ID",
        "REBON_APP_PID",
        "CLAUDECODE",
        "CLAUDE_PID",
        "CLAUDE_CODE_CHILD_SESSION",
        "CLAUDE_CODE_SESSION_ID",
        "CLAUDE_CODE_SESSION_ATTENDED",
        "CLAUDE_CODE_MESSAGING_SOCKET",
        "CLAUDE_CODE_MESSAGING_TOKEN",
        "CLAUDE_CODE_SSE_PORT",
        "CLAUDE_CODE_ENTRYPOINT",
        "CODEX_THREAD_ID",
    ] {
        command.env_remove(marker);
    }
    // Windows 上 portable-pty 会用注册表覆盖当前终端的 PATH，保留用户选定的工具链。
    #[cfg(windows)]
    if let Some(path) = std::env::var_os("PATH") {
        command.env("PATH", path);
    }
    command.env("REBON_NESTED_TERMINAL", "1");
    command.env("TERM", "xterm-256color");
    command.env("COLORTERM", "truecolor");
    command.env("TERM_PROGRAM", "rebon");
}

#[cfg(windows)]
fn guard(child: &dyn Child) -> io::Result<ProcessTreeGuard> {
    let handle = child
        .as_raw_handle()
        .ok_or_else(|| io::Error::other("missing process handle"))?;
    ProcessTreeGuard::for_raw_handle(handle, false)
}

#[cfg(unix)]
fn guard(child: &dyn Child) -> io::Result<ProcessTreeGuard> {
    // portable-pty 在 exec 前调用 setsid，子进程的 PID 即进程组 ID。
    let pid = child
        .process_id()
        .ok_or_else(|| io::Error::other("missing process id"))?;
    ProcessTreeGuard::for_process_group(pid)
}

pub(crate) struct Process {
    tree: Arc<Mutex<Option<ProcessTreeGuard>>>,
    done: mpsc::Receiver<io::Result<u32>>,
}

impl Process {
    pub(crate) fn spawn(slave: &dyn SlavePty, command: CommandBuilder) -> Result<Self> {
        let mut child = slave.spawn_command(command)?;
        let (tx, done) = mpsc::channel();
        let tree = match guard(child.as_ref()) {
            Ok(tree) => Some(tree),
            Err(error) => {
                // Windows 上瞬间退出的命令可能在分配 Job 前就已完成。
                if let Ok(Some(status)) = child.try_wait() {
                    let _ = tx.send(Ok(status.exit_code()));
                    return Ok(Self {
                        tree: Arc::default(),
                        done,
                    });
                }
                let _ = child.kill();
                let _ = child.wait();
                return Err(error).context("cannot supervise the agent process tree");
            }
        };
        let tree = Arc::new(Mutex::new(tree));
        let owner = Arc::clone(&tree);
        // 独立回收，不依赖 UI 是否仍在轮询该标签。退出后立即释放进程组，
        // 防止已复用的 PID 被之后的关闭操作误伤。
        std::thread::Builder::new()
            .name("agent-wait".into())
            .spawn(move || {
                let result = child.wait().map(|status| status.exit_code());
                owner.lock().unwrap().take();
                let _ = tx.send(result);
            })?;
        Ok(Self { tree, done })
    }

    pub(crate) fn poll(&self) -> Result<Option<u32>> {
        match self.done.try_recv() {
            Ok(status) => Ok(Some(status?)),
            Err(mpsc::TryRecvError::Empty) => Ok(None),
            Err(mpsc::TryRecvError::Disconnected) => anyhow::bail!("agent waiter stopped"),
        }
    }

    pub(crate) fn is_running(&self) -> bool {
        // 退出线程正在回收时宁可拒绝输入，也不要让界面等待进程清理。
        self.tree.try_lock().is_ok_and(|tree| tree.is_some())
    }

    pub(crate) fn stop(&self) -> Result<u32> {
        if let Some(tree) = self.tree.lock().unwrap().as_mut() {
            tree.terminate().context("cannot stop agent process tree")?;
        }
        let status = self.done.recv_timeout(Duration::from_millis(500))?;
        Ok(status?)
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        // 即使调用方因渲染错误或 panic 离开，也让守卫立即终止进程树。
        self.tree.lock().unwrap().take();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn isolates_parent_sessions_but_leaves_user_settings_intact() {
        let mut child = CommandBuilder::new("agent");
        for key in [
            INBOX_ENV,
            OWNER_ENV,
            HOST_PID_ENV,
            "REBON_TERMINAL_ID",
            "REBON_APP_PID",
            "CODEX_THREAD_ID",
            "CLAUDECODE",
        ] {
            child.env(key, "parent");
        }
        child.env("CLAUDE_CONFIG_DIR", "custom");
        prepare_environment(&mut child);
        for key in [
            INBOX_ENV,
            OWNER_ENV,
            HOST_PID_ENV,
            "REBON_TERMINAL_ID",
            "REBON_APP_PID",
            "CODEX_THREAD_ID",
            "CLAUDECODE",
        ] {
            assert_eq!(child.get_env(key), None);
        }
        for (key, value) in [
            ("REBON_NESTED_TERMINAL", "1"),
            ("TERM", "xterm-256color"),
            ("COLORTERM", "truecolor"),
            ("CLAUDE_CONFIG_DIR", "custom"),
        ] {
            assert_eq!(child.get_env(key).unwrap(), value);
        }
    }

    #[test]
    fn validates_inputs_before_opening_the_pty() {
        let cwd = tempfile::tempdir().unwrap();
        assert!(command("", &[], cwd.path()).is_err());
        assert!(command("agent\0", &[], cwd.path()).is_err());
        assert!(command("agent", &["x\0y".to_owned()], cwd.path()).is_err());
        assert!(command("agent", &[], &cwd.path().join("missing")).is_err());
    }
}
