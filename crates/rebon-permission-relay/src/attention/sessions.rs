//! 会话登记独立于提问。没有请求时仍可发现标签，回答问题也不会使标签消失。

use super::*;

const PREFIX: &str = "session-";
const METADATA: &str = "session.json";
const MAX_CWD: usize = 32 * 1024;
const MAX_RECORD: u64 = 2 * MAX_CWD as u64 + 2048;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LiveStatus {
    Running,
    Working,
    Idle,
    NeedsInput(Kind),
}

/// 只发布侧栏需要的元数据，不记录命令行、用户输入和输出内容。
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LiveSession {
    pub id: String,
    pub session: String,
    pub agent: String,
    pub cwd: String,
    pub status: LiveStatus,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    created_ns: u128,
    session: LiveSession,
}

/// 与单个 PTY 同寿命。状态变化时才写入 JSON，空闲期间仅续约。
#[derive(Debug)]
pub struct LiveRegistration {
    directory: PathBuf,
    lease: Option<File>,
    renewed: SystemTime,
    record: Record,
}

impl LiveRegistration {
    pub fn publish(
        inbox: &Path,
        session: &str,
        agent: &str,
        cwd: &Path,
        status: LiveStatus,
    ) -> io::Result<Self> {
        let cwd = std::path::absolute(cwd)?;
        let cwd = cwd
            .to_str()
            .filter(|s| valid_line(s, MAX_CWD))
            .ok_or_else(|| {
                io::Error::new(
                    ErrorKind::InvalidInput,
                    "invalid terminal working directory",
                )
            })?;
        if session.trim().is_empty() || agent.trim().is_empty() {
            return Err(io::Error::new(
                ErrorKind::InvalidInput,
                "missing terminal identity",
            ));
        }
        let now = SystemTime::now();
        let session = LiveSession {
            id: random_id()?,
            session: display_text(session, MAX_SESSION, false),
            agent: display_text(agent, MAX_AGENT, false),
            cwd: cwd.to_owned(),
            status,
        };
        // 提问的子目录名只含 32 位十六进制，独立前缀避免两种记录互相扫描。
        let (directory, lease) = create_lease(inbox, &format!("{PREFIX}{}", session.id))?;
        let registration = Self {
            directory,
            lease: Some(lease),
            renewed: now,
            record: Record {
                created_ns: now
                    .duration_since(SystemTime::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_nanos(),
                session,
            },
        };
        registration.write()?;
        Ok(registration)
    }

    pub fn session(&self) -> &LiveSession {
        &self.record.session
    }

    pub fn update(&mut self, status: LiveStatus) -> io::Result<()> {
        if let Some(lease) = &self.lease {
            // 休眠恢复后只续租当前进程仍然持有的会话，始终沿用原 ID。
            renew(lease, &mut self.renewed)?;
        }
        let before = self.record.session.status;
        if before != status {
            self.record.session.status = status;
            if let Err(error) = self.write() {
                self.record.session.status = before;
                return Err(error);
            }
        }
        Ok(())
    }

    fn write(&self) -> io::Result<()> {
        require_directory(self.directory.parent().expect("session inbox"))?;
        require_directory(&self.directory)?;
        let bytes = serde_json::to_vec(&self.record)?;
        rebon_session::write_private_file_atomically(&self.directory.join(METADATA), &bytes)
    }
}

impl Drop for LiveRegistration {
    fn drop(&mut self) {
        self.lease.take();
        remove_record(&self.directory, &[METADATA, LEASE]);
    }
}

/// 创建顺序稳定。读取端不修改目录，不使用记录中的路径做文件操作。
pub fn live_sessions(inbox: &Path) -> Vec<LiveSession> {
    if require_directory(inbox).is_err() {
        return Vec::new();
    }
    let Ok(entries) = fs::read_dir(inbox) else {
        return Vec::new();
    };
    let mut sessions: Vec<Record> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name();
            let id = name.to_str()?.strip_prefix(PREFIX)?;
            if !valid_id(id) {
                return None;
            }
            let directory = entry.path();
            require_directory(&directory).ok()?;
            check_lease(&directory).ok()?;
            let record: Record = read_json(&directory.join(METADATA), MAX_RECORD).ok()?;
            let row = &record.session;
            (row.id == id
                && valid_line(&row.session, MAX_SESSION)
                && valid_line(&row.agent, MAX_AGENT)
                && valid_line(&row.cwd, MAX_CWD)
                && Path::new(&row.cwd).is_absolute())
            .then_some(record)
        })
        .collect();
    sessions.sort_by(|a, b| {
        a.created_ns
            .cmp(&b.created_ns)
            .then_with(|| a.session.id.cmp(&b.session.id))
    });
    sessions.into_iter().map(|record| record.session).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn publish(inbox: &Path, cwd: &Path, label: &str) -> LiveRegistration {
        LiveRegistration::publish(inbox, label, "codex", cwd, LiveStatus::Running).unwrap()
    }

    #[test]
    fn one_project_can_have_two_sessions_without_any_notices() {
        let inbox = tempfile::tempdir().unwrap();
        let cwd = tempfile::tempdir().unwrap();
        let first = publish(inbox.path(), cwd.path(), "#1 · 99 · 工程");
        let mut second = publish(inbox.path(), cwd.path(), "#2 · 99 · 工程");
        assert!(pending(inbox.path()).is_empty());
        let initial = live_sessions(inbox.path());
        assert_eq!(initial.len(), 2);
        assert!(initial.iter().all(|row| Path::new(&row.cwd) == cwd.path()));
        assert_ne!(first.session().id, second.session().id);
        let id = second.session().id.clone();
        second.update(LiveStatus::Working).unwrap();
        let updated = live_sessions(inbox.path());
        assert!(initial
            .iter()
            .map(|s| &s.id)
            .eq(updated.iter().map(|s| &s.id)));
        assert_eq!(second.session().id, id);
        assert!(updated.contains(first.session()) && updated.contains(second.session()));
        drop(first);
        assert_eq!(
            live_sessions(inbox.path()),
            std::slice::from_ref(second.session())
        );
        drop(second);
        assert!(live_sessions(inbox.path()).is_empty());
    }

    #[test]
    fn a_question_and_its_answer_never_replace_the_session() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path();
        let mut live = publish(path, path, "#1 · 32 · project");
        let id = live.session().id.clone();
        live.update(LiveStatus::NeedsInput(Kind::Confirm)).unwrap();
        let mut ticket = Ticket::publish(
            path,
            &live.session().session,
            &live.session().agent,
            Kind::Confirm,
            "private command body",
            &["Yes".into(), "No".into()],
        )
        .unwrap();
        let shown = pending(path).pop().unwrap();
        let active = live_sessions(path).pop().unwrap();
        assert_eq!(active.session, shown.session);
        assert_eq!(active.status, LiveStatus::NeedsInput(shown.kind));
        let metadata = fs::read_to_string(live.directory.join(METADATA)).unwrap();
        assert!(!metadata.contains("private command body"));
        assert!(!metadata.contains("options"));
        answer(path, &shown, 1).unwrap();
        assert_eq!(ticket.poll().unwrap(), Some(1));
        live.update(LiveStatus::Running).unwrap();
        assert!(pending(path).is_empty());
        assert_eq!(live_sessions(path)[0].id, id);
        drop(live);
        assert!(live_sessions(path).is_empty());
    }

    #[test]
    fn expired_abandoned_or_forged_metadata_is_ignored() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path();
        let mut live = publish(path, path, "one");
        let past = SystemTime::now() - EXPIRES_AFTER;
        live.renewed = past;
        live.lease.as_ref().unwrap().set_modified(past).unwrap();
        assert!(live_sessions(path).is_empty());
        live.update(LiveStatus::Running).unwrap();
        assert_eq!(live_sessions(path).len(), 1);
        let metadata = live.directory.join(METADATA);
        let mut forged = serde_json::to_value(&live.record).unwrap();
        forged["session"]["cwd"] = serde_json::json!("../untrusted");
        fs::write(&metadata, serde_json::to_vec(&forged).unwrap()).unwrap();
        assert!(live_sessions(path).is_empty());
        live.write().unwrap();
        live.lease.take();
        assert!(live_sessions(path).is_empty());
        assert!(
            metadata.exists(),
            "the reader must not clean another host's record"
        );
    }

    #[cfg(unix)]
    #[test]
    fn session_metadata_is_private_and_cannot_redirect_the_reader() {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let dir = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        let live = publish(dir.path(), dir.path(), "one");
        for path in [live.directory.clone(), live.directory.join(METADATA)] {
            assert_eq!(path.metadata().unwrap().permissions().mode() & 0o077, 0);
        }
        symlink(
            &live.directory,
            other.path().join(live.directory.file_name().unwrap()),
        )
        .unwrap();
        assert!(live_sessions(other.path()).is_empty());
    }
}
