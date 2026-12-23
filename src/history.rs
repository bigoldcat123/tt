//! 从会话记录和每轮协议日志重建模型输入。
//!
//! 界面需要可读的文本，模型续聊还需要工具调用 ID 等结构化信息，因此历史分两类保存。
//! - 会话记录 `<会话ID>.jsonl` 保存界面展示的消息和提示等，用户消息的
//!   `turn` 字段指向对应的协议日志。
//! - 协议日志 `events/<会话ID>/<turn>.jsonl` 保存该轮的用户输入、模型输出、
//!   工具调用及其结果。重建时按会话记录中用户消息的顺序逐轮回放，不受界面缓存大小限制。
//!
//! 回放时会解析用户附件，并为缺少结果的工具调用补上中断说明，避免自动重复执行。

use crate::{
    images::resolve_attachments,
    journal::{self, Journal},
    message::{Entry, Kind},
};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{
    fs::File,
    io::{BufRead, BufReader, Read, Seek, SeekFrom, Write},
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
};

pub struct Input {
    data: tempfile::SpooledTempFile,
}

impl Input {
    fn new(dir: &Path) -> Self {
        Self {
            data: tempfile::spooled_tempfile_in(256 * 1024, dir),
        }
    }

    fn push(&mut self, item: &Value) -> Result<()> {
        if self.data.seek(SeekFrom::End(0))? > 0 {
            self.data.write_all(b",")?;
        }
        // Serialize directly into the spool. Avoid a second Base64-sized allocation.
        let mut writer = std::io::BufWriter::new(&mut self.data);
        serde_json::to_writer(&mut writer, item)?;
        writer.flush()?;
        Ok(())
    }

    pub fn payload(&mut self, options: &Value) -> Result<(u64, impl Read + '_)> {
        let mut head = serde_json::to_vec(options)?;
        ensure!(head.pop() == Some(b'}'), "无效请求参数");
        head.extend_from_slice(b",\"input\":[");
        let size = self.data.seek(SeekFrom::End(0))? + head.len() as u64 + 2;
        self.data.rewind()?;
        Ok((
            size,
            std::io::Cursor::new(head)
                .chain(&mut self.data)
                .chain(&b"]}"[..]),
        ))
    }

    #[cfg(test)]
    pub fn items(&mut self) -> Result<Value> {
        let (_, payload) = self.payload(&json!({"test":true}))?;
        Ok(serde_json::from_reader::<_, Value>(payload)?["input"].take())
    }
}

pub struct History {
    pub input: Input,
    journal: Journal,
}

impl History {
    pub fn load(path: &Path, stop: &AtomicBool) -> Result<Self> {
        let dir = path.parent().context("缺少会话目录")?;
        let mut input = Input::new(dir);
        let mut current = None;
        for line in BufReader::new(File::open(path)?).lines() {
            ensure!(!stop.load(Ordering::Relaxed), "已取消");
            let entry: Entry = serde_json::from_str(&line?)?;
            if entry.kind != Kind::User {
                continue;
            }
            let id = entry.turn.context("会话缺少轮次编号")?;
            let journal = journal::location(path, id)?;
            replay(dir, &journal, &mut input, stop)
                .with_context(|| format!("无法恢复完整历史 {}", journal.display()))?;
            current = Some(journal);
        }
        let journal = Journal::open(&current.context("缺少本轮记录")?)?;
        Ok(Self { input, journal })
    }

    pub fn append(&mut self, item: &Value) -> Result<()> {
        self.journal.append(item)?;
        self.input.push(item)
    }
}

/// relay event
fn replay(dir: &Path, path: &Path, input: &mut Input, stop: &AtomicBool) -> Result<()> {
    let mut pending = Vec::new();
    let mut seen_input = false;
    journal::read(path, |mut item| {
        ensure!(!stop.load(Ordering::Relaxed), "已取消");
        if item["role"] == "user" {
            ensure!(!seen_input, "重复用户输入");
            seen_input = true;
            resolve_attachments(dir, &mut item)?;
            return input.push(&item);
        }
        ensure!(seen_input, "缺少用户输入");
        match item["type"].as_str() {
            Some("function_call") => {
                let id = item["call_id"].as_str().context("缺少 call_id")?;
                pending.push(id.to_owned());
            }
            Some("function_call_output") => {
                let id = item["call_id"].as_str().context("工具结果缺少 call_id")?;
                let pos = pending
                    .iter()
                    .position(|call| call == id)
                    .context("工具结果没有匹配的调用")?;
                pending.remove(pos);
            }
            _ => ensure!(
                item["type"].is_string() || item["role"].is_string(),
                "无效的上下文项"
            ),
        }
        input.push(&item)
    })?;
    ensure!(seen_input, "缺少用户输入");
    // A crash or cancellation must not trigger another execution of a side effect.
    for id in pending {
        input.push(&json!({"type":"function_call_output","call_id":id,
            "output":"Interrupted. No result was recorded. Execution status unknown. Do not automatically retry."}))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::Session;

    #[test]
    fn resume_existing_jsonl_and_append_a_turn() -> Result<()> {
        use std::fs;
        let tmp = tempfile::tempdir()?;
        let dir = tmp.path().join(".tt");
        let events = dir.join("events/123");
        fs::create_dir_all(&events)?;
        // Keep the fixture independent of the current serializers.
        let transcript = r#"{"kind":"user","turn":42,"text":"hello"}
{"kind":"assistant","text":"hi"}
{"kind":"todo","text":"review"}
"#;
        let journal = r#"{"role":"user","content":"hello"}
{"type":"message","content":[{"type":"output_text","text":"hi"}]}
"#;
        fs::write(dir.join("123.jsonl"), transcript)?;
        fs::write(events.join("42.jsonl"), journal)?;
        let mut session = Session::resume(&dir)?;
        assert_eq!(session.title, "hello");
        let legacy = session.history.back().unwrap();
        assert_eq!(legacy.kind, Kind::Tool);
        assert_eq!(legacy.text, "review");
        session.append(Kind::User, "next".into())?;
        let turn = session.history.back().unwrap().turn.unwrap();
        let log = fs::read_to_string(&session.path)?;
        assert_eq!(
            serde_json::from_str::<Value>(log.strip_prefix(transcript).unwrap())?,
            json!({"kind":"user","turn":turn,"text":"next"})
        );
        assert_eq!(
            serde_json::from_slice::<Value>(&fs::read(events.join(format!("{turn}.jsonl")))?)?,
            json!({"role":"user","content":"next"})
        );
        let items = History::load(&session.path, &false.into())?.input.items()?;
        assert_eq!(
            items,
            json!([
                {"role":"user","content":"hello"},
                {"type":"message","content":[{"type":"output_text","text":"hi"}]},
                {"role":"user","content":"next"}
            ])
        );
        assert_eq!(fs::read_to_string(events.join("42.jsonl"))?, journal);
        Ok(())
    }

    #[test]
    fn replay_preserves_items_beyond_ui_history() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let mut session = Session::new(tmp.path())?;
        let path = session.path.clone();
        session.append(Kind::User, "first".into())?;
        let mut history = History::load(&path, &false.into())?;
        let reasoning = json!({"type":"reasoning","id":"rs","encrypted_content":"opaque","summary":[{"type":"summary_text","text":"summary"}]});
        let message = json!({"id":"m","phase":"final_answer","type":"message","role":"assistant","content":[{"type":"output_text","text":"response","annotations":[]}],"status":"completed"});
        history.journal.append(&reasoning)?;
        history.journal.append(&message)?;
        session.append(Kind::Assistant, "response".into())?;
        drop(history);
        // Force the UI window to evict the first message and exceed the old 1 MiB cap.
        for i in 0..320 {
            session.append(Kind::User, format!("{i} {}", "x".repeat(3500)))?;
        }
        drop(session);
        let restored = Session::load(path)?;
        assert!(restored.history.len() < 300);
        let mut history = History::load(&restored.path, &false.into())?;
        assert!(history.input.data.is_rolled());
        let items = history.input.items()?;
        assert_eq!(items.as_array().unwrap().len(), 323);
        assert_eq!(items[0]["content"], "first");
        assert_eq!(items[1], reasoning);
        assert_eq!(items[2], message);
        assert!(items[322]["content"].as_str().unwrap().starts_with("319 "));
        Ok(())
    }

    #[test]
    fn incomplete_calls_do_not_rerun() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let mut session = Session::new(tmp.path())?;
        let path = session.path.clone();
        session.append(Kind::User, "call".into())?;
        let mut history = History::load(&path, &false.into())?;
        let call =
            json!({"type":"function_call","name":"shell","arguments":"{}","call_id":"unfinished"});
        history.journal.append(&call)?;
        drop(history);
        session.append(Kind::User, "next".into())?;
        let items = History::load(&path, &false.into())?.input.items()?;
        assert_eq!(items[0]["content"], "call");
        assert_eq!(items[1], call);
        assert_eq!(items[2]["type"], "function_call_output");
        assert_eq!(items[2]["call_id"], "unfinished");
        assert!(items[2]["output"].as_str().unwrap().contains("Interrupted"));
        assert_eq!(items[3]["content"], "next");
        Ok(())
    }
}
