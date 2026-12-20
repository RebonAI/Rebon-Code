use super::*;
use rebon_permission_relay::attention::{answer_tracked, pending, Kind, ReplyTracker, Ticket};

fn wait_for(terminal: &mut Terminal, condition: impl Fn(&Terminal) -> bool) {
    let start = Instant::now();
    loop {
        terminal.pump();
        if condition(terminal) {
            return;
        }
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "terminal timed out: {:?}, exit={:?}",
            terminal.screen().lines(),
            terminal.exit_code(),
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn contains(terminal: &Terminal, needle: &str) -> bool {
    terminal
        .screen()
        .lines()
        .iter()
        .any(|row| row.contains(needle))
}

fn shell(dir: &Path) -> Result<Terminal> {
    #[cfg(windows)]
    let (program, args) = ("cmd.exe", &["/d", "/q", "/k", "echo", "PTY_READY"][..]);
    #[cfg(unix)]
    let (program, args) = ("/bin/sh", &["-c", "echo PTY_READY; exec /bin/sh"][..]);
    let args = args.iter().map(|arg| arg.to_string()).collect::<Vec<_>>();
    let mut terminal = Terminal::spawn(program, &args, dir, 96, 12, true)?;
    wait_for(&mut terminal, |term| contains(term, "PTY_READY"));
    Ok(terminal)
}

#[test]
fn two_live_ptys_keep_their_input_directories_and_exit_codes_separate() -> Result<()> {
    let first_dir = tempfile::tempdir()?;
    let second_dir = tempfile::tempdir()?;
    std::fs::write(first_dir.path().join("marker.txt"), "FIRST_SESSION\r\n")?;
    std::fs::write(second_dir.path().join("marker.txt"), "OTHER_SESSION\r\n")?;
    let mut first = shell(first_dir.path())?;
    let mut second = shell(second_dir.path())?;
    assert!(first.accepts_input() && second.accepts_input());
    first.write(if cfg!(windows) {
        b"echo FLAGS=%REBON_TERMINAL_LOCAL_ONLY%:%REBON_NESTED_TERMINAL%\r"
    } else {
        b"echo FLAGS=$REBON_TERMINAL_LOCAL_ONLY:$REBON_NESTED_TERMINAL\r"
    })?;
    wait_for(&mut first, |term| contains(term, "FLAGS=1:1"));

    first.resize(112, 16)?;
    assert_eq!(first.screen().size(), (112, 16));
    assert_eq!(second.screen().size(), (96, 12));
    let read_marker: &[u8] = if cfg!(windows) {
        b"type marker.txt\r"
    } else {
        b"cat marker.txt\r"
    };
    first.write(read_marker)?;
    wait_for(&mut first, |term| contains(term, "FIRST_SESSION"));
    second.pump();
    assert!(!contains(&second, "FIRST_SESSION"));
    second.write(read_marker)?;
    wait_for(&mut second, |term| contains(term, "OTHER_SESSION"));

    first.write(b"exit 17\r")?;
    wait_for(&mut first, |term| term.exit_code().is_some());
    assert_eq!(first.exit_code(), Some(17));
    assert!(!first.accepts_input());
    assert!(first.write(b"late").is_err());
    assert_eq!(second.exit_code(), None);
    second.stop()?;
    second.stop()?;
    assert!(!second.accepts_input());
    assert!(second.exit_code().is_some());
    assert!(second.write(b"late").is_err());
    Ok(())
}

#[test]
fn incomplete_pump_defers_prompt_detection_until_the_queue_is_drained() {
    let (tx, output) = mpsc::sync_channel(BUFFERED_CHUNKS);
    let mut terminal = Terminal {
        process: None,
        input: None,
        output,
        screen: Screen::new(40, 3),
        draining: None,
        exit_code: None,
    };
    terminal.screen.feed(b"old? [y/N]");
    for _ in 0..BYTES_PER_PUMP / READ_CHUNK {
        tx.send(Ok(vec![0; READ_CHUNK].into())).unwrap();
    }
    tx.send(Ok(b"\r\x1b[2Knew".as_slice().into())).unwrap();
    assert!(terminal.pump());
    assert!(terminal.screen().is_synchronizing());
    assert!(terminal.pump());
    assert!(!terminal.screen().is_synchronizing());
    assert_eq!(terminal.screen().lines()[0], "new");
}

#[test]
fn fast_exit_does_not_lose_the_final_output() -> Result<()> {
    #[cfg(windows)]
    let (program, args) = ("cmd.exe", &["/d", "/q", "/c", "echo", "LAST_FRAME"][..]);
    #[cfg(unix)]
    let (program, args) = ("/bin/sh", &["-c", "printf LAST_FRAME"][..]);
    let args = args.iter().map(|arg| arg.to_string()).collect::<Vec<_>>();
    let mut term = Terminal::spawn(program, &args, &std::env::temp_dir(), 80, 12, true)?;
    wait_for(&mut term, |t| t.exit_code().is_some());
    assert_eq!(term.exit_code(), Some(0));
    assert!(contains(&term, "LAST_FRAME"), "{:?}", term.screen().lines());
    Ok(())
}

#[test]
fn dropping_a_live_session_unblocks_both_io_threads() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut terminal = shell(dir.path())?;
    let (_, replacement) = mpsc::sync_channel(1);
    let output = std::mem::replace(&mut terminal.output, replacement);
    drop(terminal);
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        assert!(!remaining.is_zero(), "PTY did not close");
        match output.recv_timeout(remaining) {
            Ok(_) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
            Err(mpsc::RecvTimeoutError::Timeout) => panic!("PTY reader or writer leaked"),
        }
    }
    Ok(())
}

#[test]
fn full_queue_rejects_an_entire_paste_without_blocking_or_truncating_it() {
    let (wake, rx) = mpsc::sync_channel(1);
    let input = Input {
        wake,
        pending: Arc::default(),
    };
    input.enqueue(b"first", Some(pty_size(80, 24))).unwrap();
    input.enqueue(b"second", Some(pty_size(100, 40))).unwrap();
    assert!(input.enqueue(&vec![0; MAX_INPUT], None).is_err());
    rx.try_recv().unwrap();
    assert!(rx.try_recv().is_err());
    let pending = input.pending.lock().unwrap();
    assert_eq!(pending.data, b"firstsecond");
    assert_eq!(pending.resize, Some(pty_size(100, 40)));
}

/// 桌面提交后，原问题票据就会消失，写线程的回执必须独立存活。
fn tracked(inbox: &Path) -> Result<(ReplyTracker, ReplySink)> {
    let mut ticket = Ticket::publish(
        inbox,
        "test",
        "test",
        Kind::Confirm,
        "Allow?",
        &["Yes".into(), "No".into()],
    )?;
    let tracker = answer_tracked(inbox, ticket.notice(), 1)?;
    let id = ticket.notice().id.clone();
    assert_eq!(ticket.poll()?, Some(1));
    let sink = ReplySink::new(inbox, &id).context("missing reply tracker")?;
    Ok((tracker, sink))
}

#[test]
fn merged_replies_confirm_each_flush_and_fail_the_unwritten_tail() -> Result<()> {
    #[derive(Default)]
    struct FailSecondFlush {
        data: Vec<u8>,
        flushes: usize,
    }
    impl Write for FailSecondFlush {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.data.extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            self.flushes += 1;
            if self.flushes == 2 {
                Err(io::ErrorKind::BrokenPipe.into())
            } else {
                Ok(())
            }
        }
    }
    let inbox = tempfile::tempdir()?;
    let (wake, _rx) = mpsc::sync_channel(1);
    let queue = Input {
        pending: Arc::default(),
        wake,
    };
    let (first, a) = tracked(inbox.path())?;
    let (second, b) = tracked(inbox.path())?;
    let (third, c) = tracked(inbox.path())?;
    queue.enqueue(b"before ", None)?;
    queue.enqueue_tracked(b"one\r", None, Some(a))?;
    queue.enqueue(b"between ", None)?;
    queue.enqueue_tracked(b"two\r", None, Some(b))?;
    queue.enqueue_tracked(b"three\r", None, Some(c))?;
    let batch = std::mem::take(&mut *queue.pending.lock().unwrap());
    for tracker in [&first, &second, &third] {
        assert_eq!(tracker.poll()?, None);
    }
    let mut writer = FailSecondFlush::default();
    assert!(batch.write_to(&mut writer).is_err());
    assert_eq!(writer.data, b"before one\rbetween two\r");
    assert_eq!(first.poll()?, Some(Delivery::Sent));
    assert_eq!(second.poll()?, Some(Delivery::Failed));
    assert_eq!(third.poll()?, Some(Delivery::Failed));
    Ok(())
}

#[test]
fn a_partial_pty_write_is_not_retried_or_acknowledged_as_sent() -> Result<()> {
    let inbox = tempfile::tempdir()?;
    let (tracker, sink) = tracked(inbox.path())?;
    let batch = Batch {
        data: b"n\r".to_vec(),
        resize: None,
        replies: vec![(2, sink)],
    };
    // 固定长度的写入目标只能接收第一个字符，回车会触发 WriteZero。
    let mut slot = [0u8; 1];
    assert_eq!(
        batch.write_to(&mut slot.as_mut_slice()).unwrap_err().kind(),
        io::ErrorKind::WriteZero
    );
    assert_eq!(slot, [b'n']);
    assert_eq!(tracker.poll()?, Some(Delivery::Failed));
    Ok(())
}

#[test]
fn rejected_and_disconnected_queues_never_report_a_sent_answer() -> Result<()> {
    let inbox = tempfile::tempdir()?;
    let (wake, rx) = mpsc::sync_channel(1);
    let input = Input {
        pending: Arc::default(),
        wake,
    };
    input.enqueue(&vec![0; MAX_INPUT], None)?;
    let (full, sink) = tracked(inbox.path())?;
    assert!(input.enqueue_tracked(b"n\r", None, Some(sink)).is_err());
    assert_eq!(full.poll()?, Some(Delivery::Failed));
    drop(rx);
    input.pending.lock().unwrap().data.clear();
    let (closed, sink) = tracked(inbox.path())?;
    assert!(input.enqueue_tracked(b"n\r", None, Some(sink)).is_err());
    assert!(input.pending.lock().unwrap().data.is_empty());
    assert_eq!(closed.poll()?, Some(Delivery::Failed));
    Ok(())
}

#[test]
fn changed_screen_reports_stale_without_writing_to_the_live_shell() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (tracker, sink) = tracked(dir.path())?;
    let mut session = crate::Session {
        id: crate::SessionId(1),
        command: crate::Command {
            program: "shell".into(),
            args: vec![],
            cwd: dir.path().to_owned(),
        },
        observer: crate::attention::Observer::new("test".into(), "test".into(), false),
        terminal: shell(dir.path())?,
    };
    let old =
        rebon_permission_relay::detect::detect(&["Allow execution? [y/N]".to_owned()]).unwrap();
    session.apply_reply(&old, 1, Some(sink));
    assert_eq!(tracker.poll()?, Some(Delivery::Stale));
    assert!(session.terminal.accepts_input());
    Ok(())
}

#[test]
fn tracked_desktop_choice_reaches_a_real_pty_and_reports_delivery() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let inbox = dir.path().join("inbox");
    #[cfg(windows)]
    let (program, argv, file, body) = (
        "cmd.exe",
        &["/d", "/q", "/c", "ask.cmd"][..],
        "ask.cmd",
        "@echo off\r\nset /p choice=Allow test write? [y/N] \r\necho CHOICE-%choice%\r\n",
    );
    #[cfg(unix)]
    let (program, argv, file, body) = (
        "/bin/sh",
        &["ask.sh"][..],
        "ask.sh",
        "printf 'Allow test write? [y/N] '\nread -r choice\nprintf 'CHOICE-%s\\n' \"$choice\"\n",
    );
    std::fs::write(dir.path().join(file), body)?;
    let mut agents = crate::AgentManager::new(Some(inbox.clone()));
    agents.spawn(
        crate::Command {
            program: program.into(),
            args: argv.iter().map(|a| a.to_string()).collect(),
            cwd: dir.path().to_owned(),
        },
        96,
        12,
    )?;
    let deadline = Instant::now() + Duration::from_secs(7);
    let request = loop {
        agents.pump();
        if let Some(request) = pending(&inbox).pop() {
            break request;
        }
        assert!(Instant::now() < deadline, "no live confirmation");
        std::thread::sleep(Duration::from_millis(10));
    };
    assert_eq!(request.options, ["Yes", "No"]);
    let tracker = answer_tracked(&inbox, &request, 1)?;
    assert_eq!(
        tracker.poll()?,
        None,
        "the terminal has not polled the choice yet"
    );
    loop {
        agents.pump();
        if matches!(agents.sessions()[0].status(), crate::Status::Exited(_)) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "command did not receive the reply"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(agents.sessions()[0]
        .screen()
        .lines()
        .iter()
        .any(|s| s.contains("CHOICE-n")));
    assert!(pending(&inbox).is_empty());
    assert_eq!(tracker.poll()?, Some(Delivery::Sent));
    Ok(())
}
