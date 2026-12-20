//! 单会话 PTY。界面只消费已就绪的数据，不执行管道读写，也不等待子进程退出。

use std::io::{self, Read, Write};
use std::path::Path;
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{ensure, Context, Result};
use portable_pty::{native_pty_system, MasterPty, PtySize};
use rebon_permission_relay::attention::{Delivery, ReplySink};

use crate::process::{self, Process};
use crate::screen::{dimensions, Screen};

const READ_CHUNK: usize = 16 * 1024;
const BUFFERED_CHUNKS: usize = 32;
const MAX_INPUT: usize = 2 * 1024 * 1024;
const BYTES_PER_PUMP: usize = 64 * 1024;
const DRAIN_TIMEOUT: Duration = Duration::from_secs(2);

type Output = Result<Box<[u8]>>;

fn pty_size(cols: u16, rows: u16) -> PtySize {
    let (cols, rows) = dimensions(cols, rows);
    PtySize {
        cols,
        rows,
        pixel_width: cols * 8,
        pixel_height: rows * 16,
    }
}

fn read_output(mut reader: Box<dyn Read + Send>, tx: mpsc::SyncSender<Output>) {
    let mut buf = [0; READ_CHUNK];
    loop {
        match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                if tx.send(Ok(buf[..n].into())).is_err() {
                    // ConPTY 关闭时还会写出最后一帧。即使标签已销毁也要读到 EOF，
                    // 否则 ClosePseudoConsole 可能一直等待输出管道腾出空间。
                    #[cfg(windows)]
                    let _ = io::copy(&mut reader, &mut io::sink());
                    break;
                }
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) if e.kind() == io::ErrorKind::BrokenPipe => break,
            Err(e) => {
                let _ = tx.send(Err(e).context("reading agent terminal"));
                break;
            }
        }
    }
}

#[derive(Default)]
struct Batch {
    data: Vec<u8>,
    resize: Option<PtySize>,
    /// 每个回执绑定其按键结束位置。合批后不能让后一条答复覆盖前一条。
    replies: Vec<(usize, ReplySink)>,
}

impl Batch {
    fn write_to(self, writer: &mut dyn Write) -> io::Result<()> {
        let mut start = 0;
        for (end, sink) in self.replies {
            writer.write_all(&self.data[start..end])?;
            writer.flush()?;
            // 仅表示按键已经交给 PTY；不代表 CLI 接受了选项或命令执行成功。
            sink.finish(Delivery::Sent);
            start = end;
        }
        if start < self.data.len() {
            writer.write_all(&self.data[start..])?;
            writer.flush()?;
        }
        Ok(())
    }
}

/// 合并键入和连续的尺寸变化，以字节数限制积压。后台线程做 I/O 时不持锁。
struct Input {
    pending: Arc<Mutex<Batch>>,
    wake: mpsc::SyncSender<()>,
}

impl Input {
    fn start(
        master: Box<dyn MasterPty + Send>,
        mut writer: Box<dyn Write + Send>,
        tx: mpsc::SyncSender<Output>,
    ) -> Result<Self> {
        let (wake, rx) = mpsc::sync_channel(1);
        let pending = Arc::new(Mutex::new(Batch::default()));
        let queue = Arc::clone(&pending);
        std::thread::Builder::new()
            .name("agent-input".into())
            .spawn(move || {
                let mut failure = None;
                while rx.recv().is_ok() {
                    let batch = std::mem::take(&mut *queue.lock().unwrap());
                    if let Some(size) = batch.resize {
                        if let Err(e) = master.resize(size) {
                            failure = Some(e.context("resizing agent terminal"));
                            break;
                        }
                    }
                    if let Err(e) = batch.write_to(&mut *writer) {
                        failure = Some(anyhow::Error::new(e).context("writing agent terminal"));
                        break;
                    }
                }
                // 先关入口，再取走故障期间排队的答复。未完成的 ReplySink 析构
                // 会写失败回执，必须在释放队列锁后、可能阻塞的通知/清理之前。
                drop(rx);
                let abandoned = std::mem::take(&mut *queue.lock().unwrap());
                drop(abandoned);
                if let Some(error) = failure {
                    let _ = tx.send(Err(error));
                }
                drop(writer);
                // 某些系统关闭 PTY 会阻塞。主控端始终由后台线程释放。
                drop(master);
            })?;
        Ok(Self { pending, wake })
    }

    fn enqueue(&self, bytes: &[u8], size: Option<PtySize>) -> Result<()> {
        self.enqueue_tracked(bytes, size, None)
    }

    fn enqueue_tracked(
        &self,
        bytes: &[u8],
        size: Option<PtySize>,
        reply: Option<ReplySink>,
    ) -> Result<()> {
        ensure!(reply.is_none() || !bytes.is_empty(), "empty terminal reply");
        let mut batch = self.pending.lock().unwrap();
        ensure!(
            bytes.len() <= MAX_INPUT - batch.data.len(),
            "agent input queue full"
        );
        // 唤醒时持锁，接收方只能在以下整个批次追加完成后读取。
        // 已断连时不把答复留在不可消费的队列里。
        match self.wake.try_send(()) {
            Ok(()) | Err(mpsc::TrySendError::Full(())) => {}
            Err(mpsc::TrySendError::Disconnected(())) => anyhow::bail!("agent input closed"),
        }
        batch.data.extend_from_slice(bytes);
        if let Some(sink) = reply {
            let end = batch.data.len();
            batch.replies.push((end, sink));
        }
        if size.is_some() {
            batch.resize = size;
        }
        Ok(())
    }
}

pub(crate) struct Terminal {
    // 守卫先于输入端释放，避免 Unix 写端析构时的 EOF 被子进程当成用户输入。
    process: Option<Process>,
    input: Option<Input>,
    output: mpsc::Receiver<Output>,
    screen: Screen,
    draining: Option<(u32, Instant)>,
    exit_code: Option<u32>,
}

impl Terminal {
    pub(crate) fn spawn(
        program: &str,
        args: &[String],
        cwd: &Path,
        cols: u16,
        rows: u16,
        local_only: bool,
    ) -> Result<Self> {
        let mut command = process::command(program, args, cwd)?;
        if local_only {
            command.env("REBON_TERMINAL_LOCAL_ONLY", "1");
        }
        let pair = native_pty_system()
            .openpty(pty_size(cols, rows))
            .context("opening PTY")?;
        let reader = pair.master.try_clone_reader()?;
        let writer = pair.master.take_writer()?;
        let (tx, output) = mpsc::sync_channel(BUFFERED_CHUNKS);
        let read_tx = tx.clone();
        std::thread::Builder::new()
            .name("agent-output".into())
            .spawn(move || read_output(reader, read_tx))?;
        let process = Process::spawn(pair.slave.as_ref(), command)
            .with_context(|| format!("cannot start agent {program}"))?;
        drop(pair.slave);
        let input = Input::start(pair.master, writer, tx)?;
        Ok(Self {
            process: Some(process),
            input: Some(input),
            output,
            screen: Screen::new(cols, rows),
            draining: None,
            exit_code: None,
        })
    }

    /// 限制单次消费量，避免高吞吐的一个标签阻塞其他标签或用户输入。
    pub(crate) fn pump(&mut self) -> bool {
        if self.exit_code.is_some() {
            return false;
        }
        let mut bytes = 0;
        let mut eof = false;
        let mut failed = false;
        let mut buffered = true;
        for _ in 0..BUFFERED_CHUNKS {
            match self.output.try_recv() {
                Ok(Ok(chunk)) => {
                    self.screen.feed(&chunk);
                    bytes += chunk.len();
                    if bytes >= BYTES_PER_PUMP {
                        break;
                    }
                }
                Ok(Err(error)) => {
                    tracing::warn!(%error, "agent terminal I/O failed");
                    failed = true;
                }
                Err(mpsc::TryRecvError::Empty) => {
                    buffered = false;
                    break;
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    buffered = false;
                    eof = true;
                    break;
                }
            }
        }
        // 用尽单帧预算时，清除旧菜单的控制序列可能还在队列中。下一次
        // 真正读空队列前，禁止用当前画面提交桌面答复。
        self.screen.set_buffered_output(buffered);

        if let Some(process) = &self.process {
            let status = match process.poll() {
                Ok(Some(code)) => Some(code),
                Ok(None) if failed => Some(1),
                Ok(None) => None,
                Err(error) => {
                    tracing::warn!(%error, "agent process wait failed");
                    Some(1)
                }
            };
            if let Some(code) = status {
                self.process.take();
                self.input.take();
                self.draining = Some((code, Instant::now()));
            }
        }

        // 子进程的退出通知可能早于读线程最后一块数据。排空之后才发布退出码。
        if let Some((code, since)) = self.draining {
            if eof || (bytes == 0 && since.elapsed() >= DRAIN_TIMEOUT) {
                self.exit_code = Some(code);
                self.draining = None;
            }
        }
        let finished = self.exit_code.is_some();
        let flushed = self.screen.flush_sync(Instant::now(), finished);
        let replies = self.screen.take_replies();
        if let Some(input) = &self.input {
            if !replies.is_empty() {
                if let Err(error) = input.enqueue(&replies, None) {
                    tracing::warn!(%error, "could not answer terminal query");
                }
            }
        }
        bytes > 0 || flushed || finished || failed
    }

    pub(crate) fn screen(&self) -> &Screen {
        &self.screen
    }

    pub(crate) fn take_alert(&mut self) -> bool {
        self.screen.take_alert()
    }

    pub(crate) fn accepts_input(&self) -> bool {
        self.input.is_some() && self.process.as_ref().is_some_and(Process::is_running)
    }

    pub(crate) fn write(&mut self, data: &[u8]) -> Result<()> {
        self.write_tracked(data, None)
    }

    pub(crate) fn write_tracked(&mut self, data: &[u8], sink: Option<ReplySink>) -> Result<()> {
        self.input
            .as_ref()
            .filter(|_| self.accepts_input())
            .context("agent is no longer running")?
            .enqueue_tracked(data, None, sink)
    }

    pub(crate) fn resize(&mut self, cols: u16, rows: u16) -> Result<()> {
        let size = pty_size(cols, rows);
        if self.screen.size() == (size.cols, size.rows) {
            return Ok(());
        }
        if let Some(input) = &self.input {
            input.enqueue(&[], Some(size))?;
        }
        self.screen.resize(size.cols, size.rows);
        Ok(())
    }

    pub(crate) fn scroll(&mut self, delta: i32) {
        self.screen.scroll(delta);
    }

    pub(crate) fn exit_code(&self) -> Option<u32> {
        self.exit_code
    }

    pub(crate) fn stop(&mut self) -> Result<()> {
        if let Some(process) = &self.process {
            self.exit_code = Some(process.stop()?);
            self.process.take();
            self.input.take();
        } else if let Some((code, _)) = self.draining.take() {
            self.exit_code = Some(code);
        }
        self.screen.set_buffered_output(false);
        self.screen.flush_sync(Instant::now(), true);
        Ok(())
    }
}

#[cfg(test)]
mod tests;
