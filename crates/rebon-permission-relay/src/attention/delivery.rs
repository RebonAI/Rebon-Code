//! Desktop 写入选项后，终端仍可能已换题、退出，或未能写入 PTY。
//! 回执由提交者短暂持有，与已经被终端消费的提问分开，绝不重发选择。

use std::sync::Mutex;

use super::*;

const RECEIPT: &str = "delivery.json";

/// Sent 只表示已交给执行端，不代表工具运行成功。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Delivery {
    Sent,
    Stale,
    Failed,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Receipt {
    id: String,
    outcome: Delivery,
}

/// 在按问题 ID 命名的回执目录内使用随机代号。即使同名租约被替换，旧发送者
/// 也无法把结果送入新目录，清理方同样只撤回自己创建的代号。
#[derive(Debug)]
struct Address {
    id: String,
    generation: PathBuf,
}

impl Address {
    fn directory(&self) -> &Path {
        self.generation.parent().expect("receipt directory")
    }

    fn inbox(&self) -> &Path {
        self.directory().parent().expect("receipt inbox")
    }

    fn check_paths(&self) -> io::Result<()> {
        require_directory(self.inbox())?;
        require_directory(self.directory())?;
        require_directory(&self.generation)
    }

    fn check_live(&self) -> io::Result<()> {
        self.check_paths()?;
        check_lease(self.directory())
    }

    /// 撤销方先删除租约。若另一方还持有私有暂存文件，目录无法移除，
    /// 由关闭最后一个文件的一方收尾。只有成功移除本代目录者能移除父目录。
    fn finish_cleanup(&self) {
        if self.check_paths().is_err()
            || !matches!(self.directory().join(LEASE).try_exists(), Ok(false))
        {
            return;
        }
        let _ = fs::remove_file(self.generation.join(RECEIPT));
        if fs::remove_dir(&self.generation).is_ok() {
            let _ = fs::remove_dir(self.directory());
        }
    }
}

#[derive(Debug)]
struct Tracking {
    address: Address,
    lease: Option<File>,
}

impl Drop for Tracking {
    fn drop(&mut self) {
        if self.address.check_paths().is_err() {
            return;
        }
        self.lease.take();
        let _ = fs::remove_file(self.address.directory().join(LEASE));
        self.address.finish_cleanup();
    }
}

/// 由 Desktop 持有。租约不续期，超时或丢弃时释放；等待期间无需保留原票据。
#[derive(Debug)]
pub struct ReplyTracker(Mutex<Option<Tracking>>);

impl ReplyTracker {
    /// None 表示尚未收到回执。旧版终端可能一直不回复，超时不能重试批准。
    pub fn poll(&self) -> io::Result<Option<Delivery>> {
        let mut active = self.0.lock().unwrap_or_else(|err| err.into_inner());
        let Some(tracking) = active.as_ref() else {
            return Err(io::Error::new(
                ErrorKind::TimedOut,
                "terminal receipt expired",
            ));
        };
        let address = &tracking.address;
        if let Err(error) = address.check_live() {
            active.take();
            return Err(error);
        }
        let receipt: Receipt =
            match read_json(&address.generation.join(RECEIPT), MAX_RESPONSE_BYTES) {
                Ok(value) => value,
                Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
                Err(error) => return Err(error),
            };
        if receipt.id != address.id {
            return Err(io::Error::new(
                ErrorKind::InvalidData,
                "wrong terminal receipt",
            ));
        }
        Ok(Some(receipt.outcome))
    }
}

/// 先公开回执地址，再沿用原有的原子首答协议。创建租约失败时没有清理权，
/// 也不退回到无回执的答复，避免第二个 Desktop 覆盖或重试已作出的选择。
pub fn answer_tracked(inbox: &Path, notice: &Notice, option: usize) -> io::Result<ReplyTracker> {
    if !valid_id(&notice.id) {
        return Err(io::Error::new(
            ErrorKind::InvalidInput,
            "invalid terminal ID",
        ));
    }
    require_directory(inbox)?;
    let nonce = random_id()?;
    let (directory, lease) = create_lease(inbox, &format!("ack-{}", notice.id))?;
    let generation = directory.join(nonce);
    if let Err(error) = fs::create_dir(&generation) {
        drop(lease);
        remove_record(&directory, &[LEASE]);
        return Err(error);
    }
    let tracking = Tracking {
        address: Address {
            id: notice.id.clone(),
            generation,
        },
        lease: Some(lease),
    };
    answer(inbox, notice, option)?;
    Ok(ReplyTracker(Mutex::new(Some(tracking))))
}

/// 终端取走选项后持有。没有追踪方时仍照常执行原有答复。
#[derive(Debug)]
pub struct ReplySink {
    address: Address,
    outcome: Delivery,
}

impl ReplySink {
    pub fn new(inbox: &Path, notice_id: &str) -> Option<Self> {
        if !valid_id(notice_id) {
            return None;
        }
        require_directory(inbox).ok()?;
        let directory = inbox.join(format!("ack-{notice_id}"));
        require_directory(&directory).ok()?;
        check_lease(&directory).ok()?;
        let mut generations = fs::read_dir(&directory).ok()?.filter_map(|entry| {
            let entry = entry.ok()?;
            valid_id(entry.file_name().to_str()?).then(|| entry.path())
        });
        let generation = generations.next()?;
        if generations.next().is_some()
            || require_directory(&generation).is_err()
            || generation.join(RECEIPT).try_exists().ok()?
        {
            return None;
        }
        Some(Self {
            address: Address {
                id: notice_id.to_string(),
                generation,
            },
            outcome: Delivery::Failed,
        })
    }

    /// 消费发送端。统一由 Drop 只发送一次，提前返回或任务取消则报告 Failed。
    pub fn finish(mut self, outcome: Delivery) {
        self.outcome = outcome;
    }

    fn report(&self) -> io::Result<()> {
        self.address.check_live()?;
        let mut file = tempfile::NamedTempFile::new_in(&self.address.generation)?;
        file.write_all(&serde_json::to_vec(&Receipt {
            id: self.address.id.clone(),
            outcome: self.outcome,
        })?)?;
        self.address.check_live()?;
        file.persist_noclobber(self.address.generation.join(RECEIPT))
            .map_err(|error| error.error)?;
        Ok(())
    }
}

impl Drop for ReplySink {
    fn drop(&mut self) {
        // 回执已过期或另一方已报告时，绝不能撤销、重发或覆盖终端的选择。
        let _ = self.report();
        self.address.finish_cleanup();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Barrier;

    fn ask(inbox: &Path) -> Ticket {
        Ticket::publish(
            inbox,
            "测试会话",
            "Codex",
            Kind::Confirm,
            "允许修改配置？",
            &["允许".into(), "拒绝".into()],
        )
        .unwrap()
    }

    fn ack(inbox: &Path, id: &str) -> PathBuf {
        inbox.join(format!("ack-{id}"))
    }

    #[test]
    fn a_separate_terminal_can_report_after_the_ticket_is_gone() {
        const FIXTURE: &str = "REBON_TEST_TERMINAL_RECEIPT_ID";
        if let Ok(id) = std::env::var(FIXTURE) {
            let inbox = std::env::current_dir().unwrap();
            assert!(pending(&inbox).is_empty());
            ReplySink::new(&inbox, &id).unwrap().finish(Delivery::Sent);
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let inbox = dir.path();
        let mut ticket = ask(inbox);
        let id = ticket.notice().id.clone();
        let tracker = answer_tracked(inbox, ticket.notice(), 1).unwrap();
        assert_eq!(ticket.poll().unwrap(), Some(1));
        drop(ticket);
        assert_eq!(tracker.poll().unwrap(), None);
        assert!(!inbox.join(&id).exists());
        assert!(live_sessions(inbox).is_empty());
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "attention::delivery::tests::a_separate_terminal_can_report_after_the_ticket_is_gone"])
            .current_dir(inbox)
            .env(FIXTURE, &id)
            .output()
            .unwrap();
        assert!(child.status.success(), "{child:?}");
        assert_eq!(tracker.poll().unwrap(), Some(Delivery::Sent));
        assert!(ReplySink::new(inbox, &id).is_none());
        drop(tracker);
        assert_eq!(fs::read_dir(inbox).unwrap().count(), 0);
    }

    #[test]
    fn dropping_a_pending_choice_reports_stale_but_cancelling_execution_reports_failed() {
        let dir = tempfile::tempdir().unwrap();
        let inbox = dir.path();
        let ticket = ask(inbox);
        let stale = answer_tracked(inbox, ticket.notice(), 0).unwrap();
        drop(ticket);
        assert_eq!(stale.poll().unwrap(), Some(Delivery::Stale));

        let mut ticket = ask(inbox);
        let failed = answer_tracked(inbox, ticket.notice(), 1).unwrap();
        assert_eq!(ticket.poll().unwrap(), Some(1));
        assert_eq!(failed.poll().unwrap(), None);
        let sink = ReplySink::new(inbox, &ticket.notice().id).unwrap();
        std::thread::spawn(move || drop(sink)).join().unwrap();
        assert_eq!(failed.poll().unwrap(), Some(Delivery::Failed));
        assert_eq!(stale.poll().unwrap(), Some(Delivery::Stale));
    }

    #[test]
    fn only_one_desktop_and_one_result_win() {
        let dir = tempfile::tempdir().unwrap();
        let inbox = dir.path();
        let mut ticket = ask(inbox);
        let barrier = Barrier::new(2);
        let submit = |index| {
            barrier.wait();
            answer_tracked(inbox, ticket.notice(), index)
        };
        let (left, right) = std::thread::scope(|scope| {
            let first = scope.spawn(|| submit(0));
            let second = scope.spawn(|| submit(1));
            (first.join().unwrap(), second.join().unwrap())
        });
        let (index, tracker, loser) = match (left, right) {
            (Ok(t), Err(err)) => (0, t, err),
            (Err(err), Ok(t)) => (1, t, err),
            _ => panic!("expected exactly one accepted choice"),
        };
        assert_eq!(loser.kind(), ErrorKind::AlreadyExists);
        assert_eq!(ticket.poll().unwrap(), Some(index));
        let first = ReplySink::new(inbox, &ticket.notice().id).unwrap();
        let second = ReplySink::new(inbox, &ticket.notice().id).unwrap();
        let receipt = first.address.generation.join(RECEIPT);
        first.finish(Delivery::Sent);
        second.finish(Delivery::Stale);
        assert_eq!(tracker.poll().unwrap(), Some(Delivery::Sent));
        assert_eq!(
            read_json::<serde_json::Value>(&receipt, MAX_RESPONSE_BYTES).unwrap(),
            serde_json::json!({"id": ticket.notice().id, "outcome": "sent"})
        );
    }

    #[test]
    fn submission_errors_cannot_replace_an_older_choice_or_clean_another_owner() {
        let dir = tempfile::tempdir().unwrap();
        let inbox = dir.path();
        let mut ticket = ask(inbox);
        let notice = ticket.notice();
        let mut wrong = notice.clone();
        wrong.text.push('!');
        assert_eq!(
            answer_tracked(inbox, &wrong, 0).unwrap_err().kind(),
            ErrorKind::InvalidData
        );
        assert_eq!(
            answer_tracked(inbox, notice, 2).unwrap_err().kind(),
            ErrorKind::InvalidInput
        );
        assert!(!ack(inbox, &notice.id).exists());
        assert!(ReplySink::new(inbox, &notice.id).is_none());
        answer(inbox, notice, 1).unwrap();
        assert_eq!(
            answer_tracked(inbox, notice, 0).unwrap_err().kind(),
            ErrorKind::AlreadyExists
        );
        assert!(ReplySink::new(inbox, &notice.id).is_none());
        assert!(!ack(inbox, &notice.id).exists());
        assert_eq!(ticket.poll().unwrap(), Some(1));

        let ticket = ask(inbox);
        let occupied = ack(inbox, &ticket.notice().id);
        fs::create_dir(&occupied).unwrap();
        fs::write(occupied.join(LEASE), "not ours").unwrap();
        assert!(answer_tracked(inbox, ticket.notice(), 1).is_err());
        assert_eq!(
            fs::read_to_string(occupied.join(LEASE)).unwrap(),
            "not ours"
        );
    }

    #[test]
    fn a_disconnected_or_expired_desktop_does_not_cancel_or_replay_the_choice() {
        let dir = tempfile::tempdir().unwrap();
        let inbox = dir.path();
        let mut ticket = ask(inbox);
        let tracker = answer_tracked(inbox, ticket.notice(), 0).unwrap();
        let sink = ReplySink::new(inbox, &ticket.notice().id).unwrap();
        {
            let guard = tracker.0.lock().unwrap();
            guard
                .as_ref()
                .unwrap()
                .lease
                .as_ref()
                .unwrap()
                .set_modified(SystemTime::now() - EXPIRES_AFTER)
                .unwrap();
        }
        assert!(ReplySink::new(inbox, &ticket.notice().id).is_none());
        sink.finish(Delivery::Sent);
        assert_eq!(tracker.poll().unwrap_err().kind(), ErrorKind::TimedOut);
        assert!(!ack(inbox, &ticket.notice().id).exists());
        assert_eq!(ticket.poll().unwrap(), Some(0));
        assert_eq!(ticket.poll().unwrap(), None);

        let mut ticket = ask(inbox);
        let tracker = answer_tracked(inbox, ticket.notice(), 1).unwrap();
        drop(tracker);
        assert_eq!(ticket.poll().unwrap(), Some(1));
        assert!(ReplySink::new(inbox, &ticket.notice().id).is_none());
        assert_eq!(fs::read_dir(inbox).unwrap().count(), 0);
    }

    #[test]
    fn a_late_sink_does_not_write_to_a_replacement_lease() {
        let dir = tempfile::tempdir().unwrap();
        let inbox = dir.path();
        let mut ticket = ask(inbox);
        let tracker = answer_tracked(inbox, ticket.notice(), 1).unwrap();
        assert_eq!(ticket.poll().unwrap(), Some(1));
        let id = &ticket.notice().id;
        let old = ReplySink::new(inbox, id).unwrap();
        drop(tracker);
        let (directory, _lock) = create_lease(inbox, &format!("ack-{id}")).unwrap();
        let other = directory.join(random_id().unwrap());
        fs::create_dir(&other).unwrap();
        old.finish(Delivery::Sent);
        assert_eq!(fs::read_dir(other).unwrap().count(), 0);
        assert_eq!(fs::read_dir(directory).unwrap().count(), 2);
    }

    #[test]
    fn raw_paths_and_forged_receipts_are_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let inbox = dir.path();
        let mut ticket = ask(inbox);
        let mut forged = ticket.notice().clone();
        for invalid in ["../escape", "C:\\windows", "a:b", "./", ""] {
            forged.id = invalid.into();
            assert_eq!(
                answer_tracked(inbox, &forged, 0).unwrap_err().kind(),
                ErrorKind::InvalidInput
            );
            assert!(ReplySink::new(inbox, invalid).is_none());
        }
        let tracker = answer_tracked(inbox, ticket.notice(), 1).unwrap();
        assert_eq!(ticket.poll().unwrap(), Some(1));
        let sink = ReplySink::new(inbox, &ticket.notice().id).unwrap();
        let target = sink.address.generation.join(RECEIPT);
        for bytes in [
            vec![b' '; MAX_RESPONSE_BYTES as usize + 1],
            br#"{"id":"wrong","outcome":"sent"}"#.to_vec(),
            serde_json::to_vec(&serde_json::json!({
                "id": ticket.notice().id, "outcome": "sent", "keys": "y\r"
            }))
            .unwrap(),
        ] {
            fs::write(&target, bytes).unwrap();
            assert_eq!(tracker.poll().unwrap_err().kind(), ErrorKind::InvalidData);
        }
    }

    #[test]
    fn racing_publication_and_tracker_drop_cannot_recreate_an_inbox() {
        let dir = tempfile::tempdir().unwrap();
        let inbox = dir.path();
        for iteration in 0..12 {
            let mut ticket = ask(inbox);
            let tracker = answer_tracked(inbox, ticket.notice(), 1).unwrap();
            assert_eq!(ticket.poll().unwrap(), Some(1));
            // 分别覆盖构造回执端、已有回执端提交两个时刻与撤回相遇。
            let id = &ticket.notice().id;
            let ready = (iteration % 2 == 0).then(|| ReplySink::new(inbox, id).unwrap());
            let start = Barrier::new(2);
            std::thread::scope(|scope| {
                scope.spawn(|| {
                    start.wait();
                    if let Some(sink) = ready.or_else(|| ReplySink::new(inbox, id)) {
                        sink.finish(Delivery::Sent);
                    }
                });
                start.wait();
                drop(tracker);
            });
            assert_eq!(fs::read_dir(inbox).unwrap().count(), 0);
        }
    }
}
