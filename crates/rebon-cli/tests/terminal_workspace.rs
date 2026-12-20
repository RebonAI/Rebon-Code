//! Run the shipped dispatcher in one PTY and a small offline agent in a second.
//! The Desktop side uses the production inbox API, without a network or model.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use portable_pty::{native_pty_system, Child, CommandBuilder, MasterPty, PtySize};
use rebon_agent_terminal::screen::Screen;
use rebon_permission_relay::attention::{answer, pending, Kind};

#[test]
fn offline_agent() {
    if std::env::var_os("REBON_WORKSPACE_FIXTURE").is_none() {
        return;
    }
    let id = std::process::id();
    println!("\nReady · 中文 e\u{301} 🙂");
    print!("Allow edit for process {id}? [y/N] ");
    std::io::stdout().flush().unwrap();
    let mut choice = String::new();
    std::io::stdin().read_line(&mut choice).unwrap();
    if choice.trim() == "y" {
        std::fs::write(format!("{id}.txt"), "用户确认").unwrap();
    }
    println!("ANSWER-{id}-{}", choice.trim());
}

struct Host {
    child: Box<dyn Child + Send + Sync>,
    master: Box<dyn MasterPty + Send>,
    writer: Box<dyn Write + Send>,
    bytes: mpsc::Receiver<Vec<u8>>,
    screen: Screen,
    root: tempfile::TempDir,
}

impl Host {
    fn new(local: bool) -> Result<Self> {
        Self::start(local, None)
    }

    fn start(local: bool, parent_surface: Option<&str>) -> Result<Self> {
        Self::spawn(local, parent_surface, true)
    }

    fn spawn(local: bool, parent_surface: Option<&str>, trusted: bool) -> Result<Self> {
        let root = tempfile::tempdir()?;
        let mut cmd = CommandBuilder::new(env!("CARGO_BIN_EXE_rebon"));
        cmd.cwd(root.path());
        cmd.env("REBON_CONFIG_DIR", root.path().join("config"));
        cmd.env("REBON_LOG_DIR", root.path().join("logs"));
        cmd.env("REBON_WORKSPACE_FIXTURE", "1");
        cmd.env("REBON_REDUCED_MOTION", "1");
        cmd.env("REBON_MODEL_TABLE_URL", "http://127.0.0.1:1/disabled");
        cmd.env("RUST_LOG", "info");
        cmd.env("LANG", "en_US.UTF-8");
        cmd.env_remove("LC_ALL");
        cmd.env_remove("REBON_TERMINAL_LOCAL_ONLY");
        cmd.env_remove("REBON_APP_PID");
        cmd.env_remove("REBON_TERMINAL_ID");
        if let Some(mode) = parent_surface {
            let project = root.path().join("work");
            let config = root.path().join("config");
            std::fs::create_dir(&project)?;
            std::fs::create_dir(&config)?;
            // 子进程的 current_dir 会解析临时目录的符号链接。macOS 上
            // /var 和 /private/var 必须指向同一个测试项目，信任检查仍由 CLI 执行。
            let physical_project = project.canonicalize()?;
            let key = rebon_session::cwd_identity(&physical_project.to_string_lossy());
            let settings = serde_json::json!({
                "hasCompletedOnboarding":true, "activeCustomProvider":"offline", "update":{"disabled":true},
                "customProviders":[{
                    "name":"offline", "format":"openai", "model":"offline-test",
                    "baseUrl":"http://127.0.0.1:1/v1", "apiKey":"test-only"
                }],
                "projects": {key:{"hasTrustDialogAccepted":trusted}}
            });
            std::fs::write(config.join("config.json"), settings.to_string())?;
            std::fs::write(
                config.join("settings.json"),
                r#"{"plugins":{"updater":{"enabled":false}}}"#,
            )?;
            cmd.cwd(&project);
            cmd.env("USERPROFILE", root.path());
            cmd.env("HOME", root.path());
            if local {
                cmd.env("REBON_TERMINAL_LOCAL_ONLY", "1");
            }
            cmd.args(["--local", "--ui-mode", mode]);
        } else {
            cmd.arg("terminals");
            if local {
                cmd.arg("--no-desktop");
            }
            cmd.arg(std::env::current_exe()?);
            cmd.args([
                "--",
                "--exact",
                "offline_agent",
                "--nocapture",
                "--test-threads=1",
            ]);
        }
        let pair = native_pty_system().openpty(PtySize {
            rows: 24,
            cols: 96,
            ..PtySize::default()
        })?;
        let mut reader = pair.master.try_clone_reader()?;
        let writer = pair.master.take_writer()?;
        let (tx, bytes) = mpsc::channel();
        std::thread::spawn(move || {
            let mut buf = [0; 8192];
            while let Ok(n) = reader.read(&mut buf) {
                if n == 0 || tx.send(buf[..n].to_vec()).is_err() {
                    break;
                }
            }
        });
        let child = pair.slave.spawn_command(cmd)?;
        drop(pair.slave);
        Ok(Self {
            child,
            master: pair.master,
            writer,
            bytes,
            screen: Screen::new(96, 24),
            root,
        })
    }

    fn inbox(&self) -> PathBuf {
        self.root.path().join("config/terminal-attention-v1")
    }

    fn send(&mut self, bytes: &[u8]) -> Result<()> {
        self.writer.write_all(bytes)?;
        self.writer.flush()?;
        Ok(())
    }

    fn launch_fixture(&mut self) -> Result<()> {
        self.wait(|s| s.contains("New terminal"))?;
        let command = format!(
            r#""{}" --exact offline_agent --nocapture --test-threads=1"#,
            std::env::current_exe()?.display()
        );
        self.send(command.as_bytes())?;
        self.wait(|s| s.contains("threads=1"))?;
        self.send(b"\r")
    }

    fn wait(&mut self, accept: impl Fn(&str) -> bool) -> Result<String> {
        let start = Instant::now();
        loop {
            if let Ok(bytes) = self.bytes.recv_timeout(Duration::from_millis(20)) {
                self.screen.feed(&bytes);
                let replies = self.screen.take_replies();
                if !replies.is_empty() {
                    self.send(&replies)?;
                }
            }
            self.screen.flush_sync(Instant::now(), false);
            let visible = self.screen.lines().join("\n");
            if accept(&visible) {
                return Ok(visible);
            }
            if start.elapsed() > Duration::from_secs(8) || self.child.try_wait()?.is_some() {
                bail!("terminal did not reach expected screen:\n{visible}");
            }
        }
    }

    fn finish(&mut self) -> Result<()> {
        self.wait(|s| s.contains("Exited 0"))?;
        self.send(b"\x1b[17~")?; // F6
        self.wait_for_exit()
    }

    fn wait_for_exit(&mut self) -> Result<()> {
        self.wait_for_status(0)
    }

    fn wait_for_status(&mut self, expected: u32) -> Result<()> {
        let start = Instant::now();
        loop {
            while let Ok(bytes) = self.bytes.try_recv() {
                self.screen.feed(&bytes);
                let replies = self.screen.take_replies();
                if !replies.is_empty() && self.child.try_wait()?.is_none() {
                    self.send(&replies)?;
                }
            }
            if let Some(status) = self.child.try_wait()? {
                assert_eq!(status.exit_code(), expected);
                return Ok(());
            }
            if start.elapsed() > Duration::from_secs(10) {
                let log = std::fs::read_to_string(self.root.path().join("logs/rebon.log"))
                    .unwrap_or_default();
                let last = log.lines().rev().take(16).collect::<Vec<_>>();
                bail!(
                    "host failed to leave workspace:\n{}\n{}",
                    self.screen.lines().join("\n"),
                    last.join("\n")
                );
            }
            std::thread::sleep(Duration::from_millis(15));
        }
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn process_id(s: &str) -> Result<&str> {
    s.split_once("Allow edit for process ")
        .and_then(|(_, tail)| tail.split_once('?'))
        .map(|(id, _)| id)
        .filter(|id| id.parse::<u32>().is_ok())
        .context("missing agent id")
}

fn edited(root: &Path, id: &str) -> PathBuf {
    root.join(format!("{id}.txt"))
}

#[test]
fn trust_gate_is_visible_on_desktop_but_requires_confirmation_in_the_original_terminal(
) -> Result<()> {
    let mut host = Host::spawn(false, Some("screen"), false)?;
    let inbox = host.inbox();
    host.wait(|s| s.contains("Trust Directory") && !pending(&inbox).is_empty())?;
    let request = pending(&inbox).pop().unwrap();
    assert_eq!(request.kind, Kind::Confirm);
    assert!(request.options.is_empty());
    assert!(answer(&inbox, &request, 0).is_err());
    host.send(b"\x1b")?;
    host.wait_for_status(1)?;
    assert!(pending(&inbox).is_empty());
    Ok(())
}

#[test]
fn nested_cli_applies_only_the_explicit_desktop_choice() -> Result<()> {
    let mut host = Host::new(false)?;
    let inbox = host.inbox();
    let visible = host.wait(|s| s.contains(" [y/N]") && !pending(&inbox).is_empty())?;
    let id = process_id(&visible)?;
    assert!(visible.contains("中文"));
    let notices = pending(&inbox);
    assert_eq!(notices.len(), 1);
    let request = &notices[0];
    assert_eq!(request.kind, Kind::Confirm);
    assert_eq!(request.options, ["Yes", "No"]);
    assert_eq!(process_id(&request.text)?, id);
    let path = edited(host.root.path(), id);
    assert!(!path.exists());
    answer(&inbox, request, 0)?;
    host.wait(|s| s.contains(&format!("ANSWER-{id}-y")))?;
    assert_eq!(std::fs::read_to_string(path)?, "用户确认");
    assert!(pending(&inbox).is_empty());
    assert!(answer(&inbox, request, 0).is_err());
    host.finish()
}

#[test]
fn local_only_keeps_input_and_resize_inside_the_terminal() -> Result<()> {
    let mut host = Host::new(true)?;
    let visible = host.wait(|s| s.contains(" [y/N]") && s.contains("Confirm"))?;
    let id = process_id(&visible)?;
    assert!(!host.inbox().exists());
    host.master.resize(PtySize {
        rows: 27,
        cols: 108,
        ..PtySize::default()
    })?;
    host.screen.resize(108, 27);
    host.send(b"n\r")?;
    host.wait(|s| s.contains(&format!("ANSWER-{id}-n")))?;
    assert!(!edited(host.root.path(), id).exists());
    assert!(!host.inbox().exists());
    host.finish()
}

#[test]
fn a_background_tab_receives_only_its_own_reply_and_switching_preserves_each_screen() -> Result<()>
{
    let mut host = Host::new(false)?;
    let inbox = host.inbox();
    let first = host.wait(|s| s.contains("[y/N]") && pending(&inbox).len() == 1)?;
    let first_id = process_id(&first)?;
    host.send(b"\x1bOQ")?; // F2
    host.launch_fixture()?;
    let second = host.wait(|s| s.contains("[y/N]") && pending(&inbox).len() == 2)?;
    let second_id = process_id(&second)?;
    assert_ne!(first_id, second_id);

    let items = pending(&inbox);
    let background = items
        .iter()
        .find(|n| n.text.contains(&format!("process {first_id}?")))
        .unwrap();
    answer(&inbox, background, 0)?;
    let file = edited(host.root.path(), first_id);
    host.wait(|s| {
        s.contains(&format!("process {second_id}?")) && file.exists() && pending(&inbox).len() == 1
    })?;
    assert!(!edited(host.root.path(), second_id).exists());
    host.send(b"\x1bOR")?; // F3
    host.wait(|s| s.contains(&format!("ANSWER-{first_id}-y")) && s.contains("Exited 0"))?;
    host.send(b"\x1b[15~")?; // F5
    host.wait(|s| s.contains(&format!("process {second_id}?")))?;
    host.send(b"n\r")?;
    host.wait(|s| s.contains(&format!("ANSWER-{second_id}-n")))?;
    assert!(pending(&inbox).is_empty());
    assert!(!edited(host.root.path(), second_id).exists());
    host.finish()
}

#[test]
fn hidden_child_keeps_working_and_a_cancelled_host_exit_preserves_the_pending_request() -> Result<()>
{
    let mut host = Host::start(false, Some("screen"))?;
    host.wait(|s| s.contains("offline-test"))?;
    host.send(b"\x1b[17~")?;
    host.launch_fixture()?;
    let inbox = host.inbox();
    let visible = host.wait(|s| s.contains("[y/N]") && !pending(&inbox).is_empty())?;
    let id = process_id(&visible)?;
    let notice = pending(&inbox).pop().unwrap();
    host.send(b"\x1b[17~")?;
    host.wait(|s| s.contains("offline-test") && s.contains("needs input"))?;
    host.send(b"\x03")?;
    host.wait(|s| s.contains("Ctrl+C again"))?;
    host.send(b"\x03")?;
    host.wait(|s| s.contains("Stop all running agents"))?;
    host.send(b"\x1b")?;
    host.wait(|s| s.contains("offline-test") && !s.contains("Stop all running agents"))?;
    assert_eq!(pending(&inbox), std::slice::from_ref(&notice));
    answer(&inbox, &notice, 0)?;
    let written = edited(&host.root.path().join("work"), id);
    host.wait(|_| written.exists())?;
    host.send(b"\x1b[17~")?;
    host.wait(|s| s.contains(&format!("ANSWER-{id}-y")) && s.contains("Exited 0"))?;
    host.send(b"\x1b[17~")?;
    host.wait(|s| s.contains("offline-test"))?;
    host.send(b"\x03")?;
    host.wait(|s| s.contains("Ctrl+C again"))?;
    host.send(b"\x03")?;
    host.wait_for_exit()
}

#[cfg(windows)]
#[test]
fn a_multiline_paste_cannot_confirm_itself_or_answer_a_desktop_question() -> Result<()> {
    let mut host = Host::new(false)?;
    let inbox = host.inbox();
    let visible = host.wait(|s| s.contains("[y/N]") && !pending(&inbox).is_empty())?;
    let id = process_id(&visible)?;
    let notice = pending(&inbox).pop().unwrap();
    host.send("一段文本 abc🙂\r\ny\r".as_bytes())?;
    host.wait(|s| s.contains("F9") && s.contains("Paste?"))?;
    assert!(pending(&inbox).is_empty());
    assert!(answer(&inbox, &notice, 0).is_err());
    assert!(!edited(host.root.path(), id).exists());
    host.send(b"\x1b")?;
    host.wait(|s| s.contains("[y/N]") && !s.contains("Paste?"))?;
    host.send(b"n\r")?;
    host.wait(|s| s.contains(&format!("ANSWER-{id}-n")))?;
    host.finish()
}

#[test]
fn f6_and_details_return_to_the_original_composer_in_both_surfaces() -> Result<()> {
    for mode in ["screen", "inline"] {
        let mut host = Host::start(true, Some(mode))?;
        host.wait(|s| s.contains("offline-test"))?;
        host.send("draft中文".as_bytes())?;
        host.wait(|s| s.contains("draft中文"))?;
        host.send(b"\x1b[17~")?; // F6
        host.wait(|s| s.contains("New terminal"))?;
        host.send(b"\x1b[17~")?;
        host.wait(|s| s.contains("draft中文") && !s.contains("New terminal"))?;
        host.send(b"\x0f")?; // Ctrl+O
        let detail = host.wait(|s| s.contains("collapse") && s.contains("draft中文"))?;
        assert_eq!(detail.matches("draft中文").count(), 1);
        host.send(b"\x05")?; // Ctrl+E
        let collapsed = host.wait(|s| !s.contains("collapse") && s.contains("draft中文"))?;
        assert_eq!(collapsed.matches("draft中文").count(), 1);
        // 草稿非空时第一次 Ctrl+C 只清空输入，后两次才是正常的退出手势。
        host.send(b"\x03")?;
        host.wait(|s| !s.contains("draft中文"))?;
        host.send(b"\x03")?;
        host.wait(|s| s.contains("Ctrl+C again")).context(mode)?;
        std::thread::sleep(Duration::from_millis(100));
        host.send(b"\x03")?;
        host.wait_for_exit().context(mode)?;
    }
    Ok(())
}
