//! 独立运行的 Rebon Code 把活跃终端及当前问题交给同一用户的 Desktop。
//!
//! 每次提问独占一个随机目录。终端持有租约，Desktop 只能返回某一项的
//! 序号。键盘输入、切换问题或进程退出时，终端丢弃对应的 [Ticket]。
//! 调用方在实际发送按键前仍须核对当前屏幕和本地保留的按键映射。

use std::fs::{self, File, TryLockError};
use std::io::{self, ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

pub use rebon_session::config_home::terminal_attention_dir as inbox_dir;
use serde::{de::DeserializeOwned, Deserialize, Serialize};

mod delivery;
mod sessions;
pub use delivery::{answer_tracked, Delivery, ReplySink, ReplyTracker};
pub use sessions::{live_sessions, LiveRegistration, LiveSession, LiveStatus};

const REQUEST: &str = "notice.json";
const RESPONSE: &str = "choice.json";
const LEASE: &str = "live";
const RENEW_AFTER: Duration = Duration::from_secs(5);
const EXPIRES_AFTER: Duration = Duration::from_secs(15);
/// 可远程答复的问题正文允许的最大 UTF-8 字节数。
pub const MAX_TEXT_BYTES: usize = 4096;
/// 单个问题最多可回传的选项数。
pub const MAX_OPTIONS: usize = 12;
/// 每个选项允许的最大 UTF-8 字节数。
pub const MAX_OPTION_BYTES: usize = 256;
const MAX_SESSION: usize = 256;
const MAX_AGENT: usize = 128;
const MAX_REQUEST_BYTES: u64 = 16 * 1024;
const MAX_RESPONSE_BYTES: u64 = 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Choice,
    Confirm,
    Question,
    Waiting,
}

/// options 为空时只提醒。任何情况下都不从 Desktop 接收终端输入字节。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Notice {
    pub id: String,
    pub session: String,
    pub agent: String,
    pub kind: Kind,
    pub text: String,
    pub options: Vec<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Published {
    created_ns: u128,
    notice: Notice,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Response {
    id: String,
    session: String,
    option: usize,
}

/// 一个终端上一次尚未处理的提问。正常退出由 Drop 撤回，异常退出由
/// 操作系统释放文件锁，暂停运行超过租约的终端也不能收到旧答复。
#[derive(Debug)]
pub struct Ticket {
    directory: PathBuf,
    notice: Notice,
    lease: Option<File>,
    renewed: SystemTime,
}

impl Ticket {
    pub fn publish(
        inbox: &Path,
        session: &str,
        agent: &str,
        kind: Kind,
        text: &str,
        options: &[String],
    ) -> io::Result<Self> {
        if session.trim().is_empty() || agent.trim().is_empty() {
            return Err(io::Error::new(
                ErrorKind::InvalidInput,
                "missing terminal identity",
            ));
        }
        let mut notice = Notice {
            id: random_id()?,
            session: display_text(session, MAX_SESSION, false),
            agent: display_text(agent, MAX_AGENT, false),
            kind,
            text: display_text(text, MAX_TEXT_BYTES, true),
            options: Vec::new(),
        };
        // 缺失的上下文可能会改变批准的含义，截断或过滤后只能回到终端操作。
        if notice.session == session
            && notice.agent == agent
            && notice.text == text
            && !text.trim().is_empty()
            && kind != Kind::Waiting
            && valid_options(options)
        {
            notice.options = options.to_vec();
        }
        let now = SystemTime::now();
        let published = Published {
            created_ns: now
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos(),
            notice,
        };
        let body = serde_json::to_vec(&published)?;
        if body.len() as u64 > MAX_REQUEST_BYTES {
            return Err(io::Error::new(
                ErrorKind::InvalidInput,
                "terminal notice too large",
            ));
        }

        let (directory, lease) = create_lease(inbox, &published.notice.id)?;
        let ticket = Self {
            directory,
            notice: published.notice,
            lease: Some(lease),
            renewed: now,
        };
        rebon_session::write_private_file_atomically(&ticket.directory.join(REQUEST), &body)?;
        Ok(ticket)
    }

    pub fn notice(&self) -> &Notice {
        &self.notice
    }

    /// 定期轮询以续约。一次提问只交付一个答复，过期或损坏后须重新发布。
    pub fn poll(&mut self) -> io::Result<Option<usize>> {
        let Some(lease) = &self.lease else {
            return Ok(None);
        };
        let result = (|| {
            age(self.renewed)?;
            renew(lease, &mut self.renewed)?;
            let choice: Response =
                match read_json(&self.directory.join(RESPONSE), MAX_RESPONSE_BYTES) {
                    Ok(choice) => choice,
                    Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
                    Err(error) => return Err(error),
                };
            if choice.id != self.notice.id
                || choice.session != self.notice.session
                || choice.option >= self.notice.options.len()
                || read_published(&self.directory)?.notice != self.notice
            {
                return Err(io::Error::new(
                    ErrorKind::InvalidData,
                    "invalid terminal choice",
                ));
            }
            Ok(Some(choice.option))
        })();
        match &result {
            Ok(None) => {}
            Ok(Some(_)) => self.withdraw(true),
            Err(_) => self.withdraw(false),
        }
        result
    }

    fn withdraw(&mut self, consumed: bool) {
        self.lease.take();
        let directory = std::mem::take(&mut self.directory);
        // 本地键盘、换题或退出可能先于下一次轮询。仅未交给执行方的答复
        // 在这里报告失效，成功取走的答复由实际发出按键的一方报告结果。
        if !consumed {
            if let Some(sink) = directory
                .parent()
                .and_then(|inbox| ReplySink::new(inbox, &self.notice.id))
            {
                sink.finish(Delivery::Stale);
            }
        }
        remove_record(&directory, &[REQUEST, RESPONSE, LEASE]);
    }
}

impl Drop for Ticket {
    fn drop(&mut self) {
        self.withdraw(false);
    }
}

/// 按提问时间排序。只读扫描，不替其他进程清理文件。
pub fn pending(inbox: &Path) -> Vec<Notice> {
    if require_directory(inbox).is_err() {
        return Vec::new();
    }
    let Ok(entries) = fs::read_dir(inbox) else {
        return Vec::new();
    };
    let mut notices: Vec<Published> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name();
            let id = name.to_str()?;
            if !valid_id(id) {
                return None;
            }
            let directory = entry.path();
            require_directory(&directory).ok()?;
            if directory.join(RESPONSE).try_exists().ok()? {
                return None;
            }
            let published = read_published(&directory).ok()?;
            (published.notice.id == id).then_some(published)
        })
        .collect();
    notices.sort_by(|a, b| {
        a.created_ns
            .cmp(&b.created_ns)
            .then_with(|| a.notice.id.cmp(&b.notice.id))
    });
    notices
        .into_iter()
        .map(|published| published.notice)
        .collect()
}

/// 只接受用户看见的那一份提问。多个 Desktop 同时响应时首个提交者胜出。
pub fn answer(inbox: &Path, notice: &Notice, option: usize) -> io::Result<()> {
    if !valid_id(&notice.id) || option >= notice.options.len() || notice.kind == Kind::Waiting {
        return Err(io::Error::new(
            ErrorKind::InvalidInput,
            "invalid terminal option",
        ));
    }
    require_directory(inbox)?;
    let directory = inbox.join(&notice.id);
    require_directory(&directory)?;
    if read_published(&directory)?.notice != *notice {
        return Err(io::Error::new(
            ErrorKind::InvalidData,
            "terminal question changed",
        ));
    }
    let reply = Response {
        id: notice.id.clone(),
        session: notice.session.clone(),
        option,
    };
    // 先私有暂存，再原子发布。不能用覆盖式 rename，否则第二个窗口会改写选择。
    let mut staged = tempfile::NamedTempFile::new_in(&directory)?;
    staged.write_all(&serde_json::to_vec(&reply)?)?;
    let path = directory.join(RESPONSE);
    let saved = staged
        .persist_noclobber(&path)
        .map_err(|error| error.error)?;
    drop(saved);
    // 用户可能恰好在写入期间从本地回答，撤回时目录因暂存文件而未能删除。
    if !directory.join(REQUEST).try_exists()? && path.try_exists()? {
        let _ = fs::remove_file(path);
        let _ = fs::remove_dir(directory);
        return Err(io::Error::new(
            ErrorKind::NotFound,
            "terminal question withdrawn",
        ));
    }
    Ok(())
}

fn age(since: SystemTime) -> io::Result<Duration> {
    match since.elapsed() {
        Ok(age) if age < EXPIRES_AFTER => Ok(age),
        _ => Err(io::Error::new(
            ErrorKind::TimedOut,
            "terminal question expired",
        )),
    }
}

fn random_id() -> io::Result<String> {
    let mut bytes = [0u8; 16];
    getrandom::getrandom(&mut bytes).map_err(|error| io::Error::other(error.to_string()))?;
    Ok(format!("{:032x}", u128::from_be_bytes(bytes)))
}

/// 每条记录拥有单独的私有目录。只有成功创建目录的一方才有权清理它。
fn create_lease(inbox: &Path, name: &str) -> io::Result<(PathBuf, File)> {
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.recursive(true).create(inbox)?;
    require_directory(inbox)?;
    let directory = inbox.join(name);
    builder.recursive(false).create(&directory)?;
    let lock = File::create_new(directory.join(LEASE)).and_then(|file| {
        file.try_lock()?;
        Ok(file)
    });
    match lock {
        Ok(file) => Ok((directory, file)),
        Err(error) => {
            remove_record(&directory, &[LEASE]);
            Err(error)
        }
    }
}

fn renew(lease: &File, renewed: &mut SystemTime) -> io::Result<()> {
    let now = SystemTime::now();
    if !now
        .duration_since(*renewed)
        .is_ok_and(|age| age < RENEW_AFTER)
    {
        lease.set_modified(now)?;
        *renewed = now;
    }
    Ok(())
}

fn remove_record(directory: &Path, files: &[&str]) {
    if directory
        .parent()
        .is_some_and(|inbox| require_directory(inbox).is_ok())
        && require_directory(directory).is_ok()
    {
        for file in files {
            let _ = fs::remove_file(directory.join(file));
        }
        // 不递归清理，保留并发写入方的临时文件，由它自行收尾。
        let _ = fs::remove_dir(directory);
    }
}

fn check_lease(directory: &Path) -> io::Result<()> {
    let lease = open_file(&directory.join(LEASE))?;
    age(lease.metadata()?.modified()?)?;
    // 读取方只尝试共享锁，多个 Desktop 同时扫描也不会把彼此当成发布者。
    match lease.try_lock_shared() {
        Err(TryLockError::WouldBlock) => {}
        Err(TryLockError::Error(error)) => return Err(error),
        Ok(()) => return Err(io::Error::new(ErrorKind::NotFound, "terminal disconnected")),
    }
    Ok(())
}

fn read_published(directory: &Path) -> io::Result<Published> {
    check_lease(directory)?;
    let published: Published = read_json(&directory.join(REQUEST), MAX_REQUEST_BYTES)?;
    let notice = &published.notice;
    if !valid_id(&notice.id)
        || !valid_line(&notice.session, MAX_SESSION)
        || !valid_line(&notice.agent, MAX_AGENT)
        || notice.text.len() > MAX_TEXT_BYTES
        || notice.text.chars().any(|ch| ch != '\n' && unsafe_char(ch))
        || !valid_options(&notice.options)
        || (!notice.options.is_empty()
            && (notice.kind == Kind::Waiting || notice.text.trim().is_empty()))
    {
        return Err(io::Error::new(
            ErrorKind::InvalidData,
            "invalid terminal question",
        ));
    }
    Ok(published)
}

fn valid_id(id: &str) -> bool {
    id.len() == 32
        && id
            .bytes()
            .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
}

fn valid_options(options: &[String]) -> bool {
    options.len() <= MAX_OPTIONS
        && options
            .iter()
            .all(|option| valid_line(option, MAX_OPTION_BYTES))
}

fn valid_line(text: &str, limit: usize) -> bool {
    text.len() <= limit && !text.trim().is_empty() && !text.chars().any(unsafe_char)
}

fn unsafe_char(ch: char) -> bool {
    ch.is_control()
        || ch == char::REPLACEMENT_CHARACTER
        || matches!(ch, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

fn display_text(text: &str, limit: usize, multiline: bool) -> String {
    let mut value = String::with_capacity(text.len().min(limit));
    for ch in text.chars() {
        let ch = if unsafe_char(ch) && !(multiline && ch == '\n') {
            '…'
        } else {
            ch
        };
        if value.len() + ch.len_utf8() > limit {
            value.truncate(value.floor_char_boundary(limit - '…'.len_utf8()));
            value.push('…');
            break;
        }
        value.push(ch);
    }
    value
}

fn plain_metadata(path: &Path) -> io::Result<fs::Metadata> {
    let metadata = fs::symlink_metadata(path)?;
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        // Windows 的 junction 也会重定向路径，不能只检查符号链接。
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(io::Error::new(
                ErrorKind::InvalidData,
                "redirected terminal path",
            ));
        }
    }
    Ok(metadata)
}

fn require_directory(path: &Path) -> io::Result<()> {
    if plain_metadata(path)?.is_dir() {
        Ok(())
    } else {
        Err(io::Error::new(
            ErrorKind::InvalidData,
            "invalid terminal inbox",
        ))
    }
}

fn open_file(path: &Path) -> io::Result<File> {
    if !plain_metadata(path)?.is_file() {
        return Err(io::Error::new(
            ErrorKind::InvalidData,
            "invalid terminal file",
        ));
    }
    File::open(path)
}

fn read_json<T: DeserializeOwned>(path: &Path, max: u64) -> io::Result<T> {
    let file = open_file(path)?;
    let mut bytes = Vec::new();
    file.take(max + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > max {
        return Err(io::Error::new(
            ErrorKind::InvalidData,
            "terminal file too large",
        ));
    }
    serde_json::from_slice(&bytes).map_err(|error| io::Error::new(ErrorKind::InvalidData, error))
}

#[cfg(test)]
mod tests;
