//! 为每轮对话维护一份只追加的协议日志 `events/<会话ID>/<turn>.jsonl`。
//!
//! 会话记录 `<会话ID>.jsonl` 供界面展示，显示文本不足以还原工具调用与结果的对应关系。
//! 协议日志保留这些结构化数据，供 `history` 根据用户消息中的 `turn` 恢复模型上下文。
//!
//! 每轮以用户输入开头，后续协议项逐行追加。读取时以换行符为记录结束标记，
//! 忽略末尾未写完的记录，已结束的记录若无法解析则报错。

use crate::workspace;
use anyhow::{Context, Result};
use serde_json::{Value, json};
use std::{
    fs::{File, OpenOptions},
    io::{BufRead, BufReader, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};

pub struct Journal(
    /// 本轮协议日志的文件句柄，用于向会话目录下的 `events/<会话ID>/<turn>.jsonl` 追加记录。
    File,
);

pub fn location(session: &Path, turn: u64) -> Result<PathBuf> {
    let dir = session.parent().context("缺少会话目录")?.join("events");
    let stem = session.file_stem().context("无效会话名")?;
    Ok(dir.join(stem).join(format!("{turn}.jsonl")))
}

impl Journal {
    pub fn open(path: &Path) -> Result<Self> {
        Ok(Self(OpenOptions::new().append(true).open(path)?))
    }

    pub fn create(session: &Path, content: Value) -> Result<u64> {
        let id = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_nanos() as u64;
        let path = location(session, id)?;
        let dir = path.parent().unwrap();
        workspace::private_dir(dir.parent().unwrap())?;
        workspace::private_dir(dir)?;
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)?;
        Self(file).append(&json!({"role":"user","content":content}))?;
        Ok(id)
    }

    pub fn append(&mut self, item: &Value) -> Result<()> {
        let mut line = serde_json::to_vec(item)?;
        line.push(b'\n');
        self.0.write_all(&line).context("保存上下文失败")
    }
}

pub fn read(path: &Path, mut visit: impl FnMut(Value) -> Result<()>) -> Result<()> {
    let mut reader = BufReader::new(File::open(path)?);
    let mut line = Vec::new();
    loop {
        line.clear();
        reader.read_until(b'\n', &mut line)?;
        // Ignore only an unfinished final write, never a corrupt committed line.
        if !line.ends_with(b"\n") {
            return Ok(());
        }
        visit(serde_json::from_slice(&line)?)?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ignore_only_unfinished_final_record() -> Result<()> {
        let mut file = tempfile::NamedTempFile::new()?;
        let user = json!({"role":"user","content":"hello"});
        writeln!(file, "{user}")?;
        file.write_all(b"{")?;
        let mut items = Vec::new();
        read(file.path(), |item| {
            items.push(item);
            Ok(())
        })?;
        assert_eq!(items, [user]);

        // A newline commits the record, so invalid JSON must now fail replay.
        file.write_all(b"\n")?;
        assert!(read(file.path(), |_| Ok(())).is_err());
        Ok(())
    }
}
