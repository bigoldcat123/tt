//! 管理界面会话，将消息和提示等追加到会话记录 `<会话ID>.jsonl`，
//! 并在内存中缓存最近的记录供界面展示。
//!
//! 收到用户消息时，`session` 先通过 `journal` 创建本轮协议日志并写入用户输入，
//! 再将展示文本和返回的轮次编号 `turn` 写入会话记录。
//! 续聊时，`history` 按磁盘上会话记录中的用户消息顺序，依据 `turn` 逐轮回放
//! 协议日志，重建模型输入，因此界面缓存的大小不会限制模型可恢复的历史。

use crate::{
    journal::Journal,
    message::{Entry, Kind, Usage},
};
use anyhow::{Context, Result};
use serde_json::Value;
use std::{
    collections::VecDeque,
    fs::{self, File, OpenOptions},
    io::{BufRead, BufReader, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};
/// 一个运行的会话 负责持久化当前会话的UI层数据。
pub struct Session {
    /// 界面会话记录文件的路径，对应会话目录下的 `<会话ID>.jsonl`。
    pub path: PathBuf,
    /// 会话标题，默认为“新对话”，有记录后取首条记录首行的前 60 个字符。
    pub title: String,
    /// token的使用程度
    pub usage: Usage,
    /// 供界面展示的近期记录，超出条数或文本大小限制时从队首移除旧记录。
    pub history: VecDeque<Entry>,
    /// `history` 中所有记录的文本所占的 UTF-8 字节总数，用于控制缓存大小。
    bytes: usize,
    /// `path` 对应的会话记录文件句柄，用于持有文件锁并追加界面记录。
    log: File,
}

impl Drop for Session {
    fn drop(&mut self) {
        // A concurrently spawning child can briefly hold a copy of this descriptor.
        let _ = self.log.unlock();
    }
}

pub fn list(dir: &Path) -> Result<Vec<(PathBuf, String)>> {
    let mut files = Vec::new();
    for item in fs::read_dir(dir)? {
        let item = item?;
        let path = item.path();
        if path.extension().is_some_and(|e| e == "jsonl") && item.file_type()?.is_file() {
            let mut lines = BufReader::new(File::open(&path)?).lines();
            let title = match lines.next() {
                Some(line) => {
                    let first: Entry = serde_json::from_str(&line?)?;
                    if first.kind != Kind::User || first.turn.is_none() {
                        continue;
                    }
                    title(&first.text)
                }
                None => "新对话".into(),
            };
            files.push((item.metadata()?.modified()?, path, title));
        }
    }
    files.sort_unstable_by(|a, b| b.cmp(a));
    Ok(files.into_iter().map(|(_, p, t)| (p, t)).collect())
}

fn title(first: &str) -> String {
    first
        .lines()
        .next()
        .unwrap_or("")
        .chars()
        .take(60)
        .collect()
}

impl Session {
    pub fn new(dir: &Path) -> Result<Self> {
        let id = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
        let path = dir.join(format!("{id}.jsonl"));
        OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&path)?;
        Self::load(path)
    }

    pub fn resume(dir: &Path) -> Result<Self> {
        if let Some((path, _)) = list(dir)?.into_iter().next() {
            match Self::load(path) {
                Err(e)
                    if matches!(
                        e.downcast_ref::<fs::TryLockError>(),
                        Some(fs::TryLockError::WouldBlock)
                    ) => {}
                result => return result,
            }
        }
        Self::new(dir)
    }

    pub fn load(path: PathBuf) -> Result<Self> {
        let log = OpenOptions::new().read(true).append(true).open(&path)?;
        log.try_lock()
            .context("无法锁定对话，可能已在另一个终端打开")?;
        let reader = BufReader::new(log.try_clone()?);
        let mut session = Self {
            path,
            title: "新对话".into(),
            history: VecDeque::new(),
            usage: Usage::default(),
            bytes: 0,
            log,
        };
        for line in reader.lines() {
            session.push(serde_json::from_str(&line?)?);
        }
        Ok(session)
    }

    fn push(&mut self, entry: Entry) {
        if let Kind::Usage(usage) = entry.kind {
            self.usage.total = self.usage.total.saturating_add(usage.total);
            self.usage.tracked_input = self.usage.tracked_input.saturating_add(usage.tracked_input);
            self.usage.cached = self.usage.cached.saturating_add(usage.cached);
            return;
        }
        if self.history.is_empty() {
            self.title = title(&entry.text);
        }
        self.bytes += entry.text.len();
        self.history.push_back(entry);
        while self.history.len() > 1 && (self.bytes > 192 * 1024 || self.history.len() > 300) {
            self.bytes -= self.history.pop_front().unwrap().text.len();
        }
    }

    pub fn append(&mut self, kind: Kind, text: String) -> Result<()> {
        if kind == Kind::User {
            return self.append_user(text.clone(), Value::String(text), None);
        }
        self.append_timed(kind, text, None)
    }

    pub fn append_timed(
        &mut self,
        kind: Kind,
        text: String,
        elapsed_secs: Option<u64>,
    ) -> Result<()> {
        self.record(Entry {
            kind,
            elapsed_secs,
            text,
            turn: None,
        })
    }

    pub fn append_user(
        &mut self,
        text: String,
        content: Value,
        prior_notice: Option<String>,
    ) -> Result<()> {
        let turn = Journal::create(&self.path, content)?;
        if let Some(note) = prior_notice {
            self.append(Kind::Notice, note)?;
        }
        self.record(Entry {
            kind: Kind::User,
            text,
            turn: Some(turn),
            elapsed_secs: None,
        })
    }

    fn record(&mut self, entry: Entry) -> Result<()> {
        let mut data = serde_json::to_vec(&entry)?;
        data.push(b'\n');
        self.log.write_all(&data)?;
        self.push(entry);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workspace::state_dir;
    use serde_json::json;

    #[test]
    fn accumulates_usage_without_adding_chat_messages() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let mut session = Session::new(tmp.path())?;
        session.append(Kind::User, "test".into())?;
        for (total, tracked_input, cached) in [(110, 100, 0), (920, 900, 800), (47, 0, 0)] {
            session.append(
                Kind::Usage(Usage {
                    total,
                    tracked_input,
                    cached,
                }),
                String::new(),
            )?;
        }
        assert_eq!(
            session.usage,
            Usage {
                total: 1077,
                tracked_input: 1000,
                cached: 800
            }
        );
        assert_eq!(session.history.len(), 1);
        Ok(())
    }

    #[test]
    fn state_follows_workspace_and_rejects_symlinks() -> Result<()> {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let tmp = tempfile::tempdir()?;
        let root = tmp.path().join("before");
        fs::create_dir(&root)?;
        let dir = state_dir(&root)?;
        assert_eq!(dir, root.join(".tt"));
        assert_eq!(dir.metadata()?.permissions().mode() & 0o777, 0o700);
        assert_eq!(fs::read(dir.join(".gitignore"))?, b"*\n");
        assert!(!dir.join("workspace").exists());
        let mut session = Session::new(&dir)?;
        session.append(Kind::User, "local".into())?;
        drop(session);
        let moved = tmp.path().join("after");
        fs::rename(&root, &moved)?;
        assert_eq!(Session::resume(&state_dir(&moved)?)?.title, "local");
        fs::create_dir(&root)?;
        symlink(moved.join(".tt"), root.join(".tt"))?;
        assert!(state_dir(&root).is_err());
        Ok(())
    }

    #[test]
    fn only_sessions_with_a_turn_journal_are_resumed() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let dir = state_dir(tmp.path())?;
        crate::workspace::set_approval(&dir, true)?;
        assert!(list(&dir)?.is_empty());
        let unlinked = dir.join("1.jsonl");
        let data = r#"{"kind":"user","text":"no events"}"#;
        fs::write(&unlinked, data)?;
        assert!(list(&dir)?.is_empty());
        let mut session = Session::resume(&dir)?;
        assert_ne!(session.path, unlinked);
        session.append(Kind::User, "new".into())?;
        assert_eq!(list(&dir)?, vec![(session.path.clone(), "new".into())]);
        assert_eq!(fs::read_to_string(unlinked)?, data);
        Ok(())
    }

    #[test]
    fn concurrent_terminals() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let a = Session::resume(dir.path())?;
        let b = Session::resume(dir.path())?;
        assert_ne!(a.path, b.path);
        Ok(())
    }

    #[test]
    fn isolated_and_restored() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root_a = tmp.path().join("a");
        let root_b = tmp.path().join("b");
        fs::create_dir(&root_a)?;
        fs::create_dir(&root_b)?;
        let a = state_dir(&root_a)?;
        let b = state_dir(&root_b)?;
        let mut one = Session::new(&a)?;
        one.append(Kind::User, "你好".into())?;
        one.append(Kind::Tool, "secret".into())?;
        let two = Session::new(&a)?;
        assert!(two.history.is_empty());
        assert_eq!(list(&a)?.len(), 2);
        assert!(list(&b)?.is_empty());
        let path = one.path.clone();
        assert!(Session::load(path.clone()).is_err());
        drop(one);
        let restored = Session::load(path)?;
        assert_eq!(restored.history.back().unwrap().text, "secret");
        assert_eq!(
            crate::history::History::load(&restored.path, &false.into())?
                .input
                .items()?,
            json!([{"role":"user","content":"你好"}])
        );
        Ok(())
    }
}
