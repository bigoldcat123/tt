// The UI transcript is bounded. The model input is reconstructed from the
// entire append-only transcript and its per-turn protocol journals.
use crate::{
    images::Images,
    session::{self, Entry, Kind},
};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    fs::{File, OpenOptions},
    io::{BufRead, BufReader, Read, Seek, SeekFrom, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};

// The input of each request is the ordered prefix ending at input_count.
// Store each item once, even when a long tool loop sends it many times.
#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Record<T> {
    Input { item: T },
    Request { options: T, input_count: usize },
    Event { event: T },
    Tool { item: T },
}

pub struct Journal(File);

fn location(session: &Path, turn: u64) -> Result<PathBuf> {
    let dir = session.parent().context("缺少会话目录")?.join("events");
    let stem = session.file_stem().context("无效会话名")?;
    Ok(dir.join(stem).join(format!("{turn}.jsonl")))
}

impl Journal {
    pub fn create(session: &Path, entry: &Entry) -> Result<u64> {
        let id = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_nanos() as u64;
        let path = location(session, id)?;
        let dir = path.parent().unwrap();
        session::private_dir(dir.parent().unwrap())?;
        session::private_dir(dir)?;
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)?;
        let mut journal = Self(file);
        journal.write(&Record::Input {
            item: entry.user_input(),
        })?;
        Ok(id)
    }

    fn write(&mut self, record: &Record<impl Serialize>) -> Result<()> {
        let mut line = serde_json::to_vec(record)?;
        line.push(b'\n');
        self.0.write_all(&line).context("保存 Responses 事件失败")
    }

    pub fn request(&mut self, options: &Value, input_count: usize) -> Result<()> {
        self.write(&Record::Request {
            options,
            input_count,
        })
    }

    pub fn event(&mut self, event: &Value) -> Result<()> {
        // Replay needs the complete response. Keep terminal failures for diagnostics.
        match event["type"].as_str() {
            Some("response.completed" | "response.failed" | "response.incomplete" | "error") => {
                self.write(&Record::Event { event })
            }
            _ => Ok(()),
        }
    }

    pub fn tool(&mut self, item: &Value) -> Result<()> {
        self.write(&Record::Tool { item })
    }
}

pub struct Input {
    data: tempfile::SpooledTempFile,
    pub count: usize,
}

impl Input {
    fn new(dir: &Path) -> Self {
        Self {
            data: tempfile::spooled_tempfile_in(256 * 1024, dir),
            count: 0,
        }
    }

    pub fn push(&mut self, item: &Value) -> Result<()> {
        self.data.seek(SeekFrom::End(0))?;
        if self.count > 0 {
            self.data.write_all(b",")?;
        }
        // Serialize directly into the spool. Avoid a second Base64-sized allocation.
        let mut writer = std::io::BufWriter::new(&mut self.data);
        serde_json::to_writer(&mut writer, item)?;
        writer.flush()?;
        self.count += 1;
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
    pub journal: Journal,
    pub images: Images,
}

impl History {
    pub fn load(path: &Path, stop: &AtomicBool) -> Result<Self> {
        let dir = path.parent().context("缺少会话目录")?;
        let mut input = Input::new(dir);
        let mut images = Images::new(dir);
        let mut current = None;
        for line in BufReader::new(File::open(path)?).lines() {
            ensure!(!stop.load(Ordering::Relaxed), "已取消");
            let entry: Entry = serde_json::from_str(&line?)?;
            if entry.kind != Kind::User {
                continue;
            }
            let id = entry.turn.context("会话缺少轮次编号")?;
            let journal = location(path, id)?;
            replay(&journal, &mut input, &mut images, stop)
                .with_context(|| format!("无法恢复完整历史 {}", journal.display()))?;
            current = Some(journal);
        }
        let journal = Journal(
            OpenOptions::new()
                .append(true)
                .open(current.context("缺少本轮记录")?)?,
        );
        Ok(Self {
            input,
            images,
            journal,
        })
    }
}

fn replay(path: &Path, input: &mut Input, images: &mut Images, stop: &AtomicBool) -> Result<()> {
    let mut pending = Vec::new();
    let mut seen_input = false;
    let mut reader = BufReader::new(File::open(path)?);
    let mut line = Vec::new();
    loop {
        line.clear();
        if reader.read_until(b'\n', &mut line)? == 0 {
            break;
        }
        ensure!(!stop.load(Ordering::Relaxed), "已取消");
        // Ignore only an unfinished final write, never a corrupt committed record.
        if !line.ends_with(b"\n") {
            break;
        }
        match serde_json::from_slice::<Record<Value>>(&line)? {
            Record::Input { mut item } => {
                ensure!(!seen_input, "重复用户输入");
                seen_input = true;
                images.expand(&mut item)?;
                input.push(&item)?;
            }
            Record::Event { event } if event["type"] == "response.completed" => {
                let output = event["response"]["output"]
                    .as_array()
                    .context("缺少 output")?;
                for item in output {
                    if item["type"] == "shell_call" {
                        // Old journals may group several independent commands in one
                        // call. Translate only the replayed input, never the journal.
                        let id = item["call_id"].as_str().context("缺少 call_id")?;
                        let commands = item["action"]["commands"]
                            .as_array()
                            .context("缺少历史命令")?;
                        ensure!(!commands.is_empty(), "历史 Shell 调用缺少命令");
                        let mut ids = Vec::new();
                        for (i, command) in commands.iter().enumerate() {
                            let call_id = if i == 0 {
                                id.to_owned()
                            } else {
                                format!("call_tt_{}", input.count)
                            };
                            input.push(&json!({
                                "type":"function_call","name":"shell","call_id":call_id,
                                "arguments":json!({"command":command}).to_string()
                            }))?;
                            ids.push(call_id);
                        }
                        pending.push(ids);
                        continue;
                    }
                    if item["type"] == "function_call" {
                        let id = item["call_id"].as_str().context("缺少 call_id")?;
                        pending.push(vec![id.to_owned()]);
                    }
                    input.push(item)?;
                }
            }
            Record::Tool { mut item } => {
                let id = item["call_id"].as_str().context("工具结果缺少 call_id")?;
                let pos = pending
                    .iter()
                    .position(|ids| ids[0] == id)
                    .context("工具结果没有匹配的调用")?;
                let ids = pending.remove(pos);
                if item["type"] == "shell_call_output" {
                    let results = item["output"].as_array().context("缺少历史命令结果")?;
                    ensure!(results.len() == ids.len(), "历史命令与结果数量不匹配");
                    for (id, result) in ids.into_iter().zip(results) {
                        input.push(&json!({"type":"function_call_output","call_id":id,
                            "output":result.to_string()}))?;
                    }
                } else {
                    images.expand(&mut item)?;
                    input.push(&item)?;
                }
            }
            // Ignore legacy deltas, request metadata and failed responses.
            _ => {}
        }
    }
    ensure!(seen_input, "缺少用户输入");
    // A crash or cancellation must not trigger another execution of a side effect.
    for id in pending.into_iter().flatten() {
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
    fn journal_only_saves_terminal_events() -> Result<()> {
        let mut file = tempfile::tempfile()?;
        let mut journal = Journal(file.try_clone()?);
        for kind in [
            "response.created",
            "response.output_text.delta",
            "response.refusal.delta",
            "response.function_call_arguments.delta",
            "response.output_text.done",
            "response.output_item.done",
        ] {
            journal.event(&json!({"type":kind}))?;
        }
        assert_eq!(file.metadata()?.len(), 0);

        let events = [
            json!({"type":"response.completed","response":{"id":"resp_1","output":[{"type":"message"}],"usage":{"total_tokens":42}}}),
            json!({"type":"response.failed","response":{"error":{"message":"failed"}}}),
            json!({"type":"response.incomplete","response":{"status":"incomplete"}}),
            json!({"type":"error","message":"error"}),
        ];
        for event in &events {
            journal.event(event)?;
        }
        file.rewind()?;
        let mut lines = BufReader::new(file).lines();
        for event in events {
            let line = lines.next().unwrap()?;
            assert_eq!(
                serde_json::from_str::<Value>(&line)?,
                json!({"kind":"event","event":event})
            );
        }
        assert!(lines.next().is_none());
        Ok(())
    }

    #[test]
    fn no_history_cutoff_and_no_duplicate_stream_text() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let mut session = Session::new(tmp.path())?;
        let path = session.path.clone();
        session.append(Kind::User, "first".into())?;
        let mut history = History::load(&path, &false.into())?;
        let reasoning = json!({"type":"reasoning","id":"rs","encrypted_content":"opaque","summary":[{"type":"summary_text","text":"summary"}]});
        let message = json!({"id":"m","phase":"final_answer","type":"message","role":"assistant","content":[{"type":"output_text","text":"response","annotations":[]}],"status":"completed"});
        // Older journals stored deltas alongside the complete response.
        history.journal.write(&Record::Event {
            event: json!({"type":"response.output_text.delta","delta":"response"}),
        })?;
        history.journal.event(&json!({"type":"response.completed","response":{"output":[reasoning,message],"usage":{"total_tokens":42}}}))?;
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
    fn legacy_shell_calls_replay_as_functions() -> Result<()> {
        for interrupted in [false, true] {
            let tmp = tempfile::tempdir()?;
            let mut session = Session::new(tmp.path())?;
            session.append(Kind::User, "shell".into())?;
            let mut history = History::load(&session.path, &false.into())?;
            let commands = ["touch a", "touch b"];
            let call = json!({"type":"shell_call","call_id":"legacy",
                "action":{"commands":commands, "max_output_length":1024}});
            history
                .journal
                .event(&json!({"type":"response.completed","response":{"output":[call]}}))?;
            let results = json!([
                {"stdout":"one","stderr":"","outcome":{"type":"exit","exit_code":0}},
                {"stdout":"","stderr":"two","outcome":{"type":"timeout"}}
            ]);
            if !interrupted {
                history.journal.tool(
                    &json!({"type":"shell_call_output","call_id":"legacy","output":results}),
                )?;
            }
            drop(history);
            session.append(Kind::User, "next".into())?;
            let items = History::load(&session.path, &false.into())?.input.items()?;
            assert_eq!(items[1]["call_id"], "legacy");
            assert_ne!(items[1]["call_id"], items[2]["call_id"]);
            for (i, cmd) in commands.iter().enumerate() {
                let (call, result) = (&items[i + 1], &items[i + 3]);
                assert_eq!(call["type"], "function_call");
                assert_eq!(call["name"], "shell");
                assert_eq!(call["arguments"], json!({"command":cmd}).to_string());
                assert_eq!(result["type"], "function_call_output");
                assert_eq!(result["call_id"], call["call_id"]);
                if interrupted {
                    assert!(result["output"].as_str().unwrap().contains("Interrupted"));
                } else {
                    assert_eq!(result["output"], results[i].to_string());
                }
            }
            assert_eq!(items[5]["content"], "next");
            assert!(!tmp.path().join("a").exists() && !tmp.path().join("b").exists());
        }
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
        history
            .journal
            .event(&json!({"type":"response.completed","response":{"output":[call]}}))?;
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
