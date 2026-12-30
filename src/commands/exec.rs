use crate::{
    api::Effort,
    app::{App, Update},
    message::Kind,
    session::Session,
};
use anyhow::{Context, Result, bail, ensure};
use serde_json::Value;
use std::{
    io::{self, IsTerminal, Write},
    path::PathBuf,
};

pub fn run(directory: PathBuf, prompt: Option<String>, effort: Option<Effort>) -> Result<()> {
    let prompt = match prompt {
        Some(text) => text,
        None if !io::stdin().is_terminal() => io::read_to_string(io::stdin())?,
        None => bail!("请提供提示词或通过标准输入传入"),
    };
    let prompt = prompt.trim();
    ensure!(!prompt.is_empty(), "提示词不能为空");
    let mut app = App::open(directory, Session::new)?;
    if let Some(effort) = effort {
        app.config.effort = effort;
    }
    let answer = execute(&mut app, prompt)?;
    writeln!(io::stdout().lock(), "{answer}")?;
    Ok(())
}

fn execute(app: &mut App, prompt: &str) -> Result<String> {
    app.submit(prompt.into(), Value::String(prompt.into()))?;
    let mut answer = None;
    while let Some(update) = app.next_update(true)? {
        match update {
            Update::Approval(_, respond) => {
                let _ = respond.send(false);
            }
            Update::Recorded(entry) if entry.kind == Kind::Assistant => {
                answer = Some(entry.text.clone());
            }
            Update::Finished(result) => {
                result?;
                return answer.context("模型没有返回最终回复");
            }
            _ => {}
        }
    }
    bail!("任务未完成")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        agent::mock::{exchange, mock_endpoint, receive},
        history::History,
        workspace,
    };
    use serde_json::json;
    use std::{fs, thread};

    #[test]
    fn saves_full_turn_and_respects_workspace_approval() -> Result<()> {
        for ask in [true, false] {
            let tmp = tempfile::tempdir()?;
            let root = tmp.path();
            fs::write(root.join("input"), "data")?;
            let mut previous = App::open(root.into(), Session::new)?;
            previous.session.append(Kind::User, "previous".into())?;
            workspace::set_approval(&previous.dir, ask)?;
            let previous_path = previous.session.path.clone();
            drop(previous);

            let mut app = App::open(root.into(), Session::new)?;
            let path = app.session.path.clone();
            assert_ne!(path, previous_path);
            let (listener, config) = mock_endpoint()?;
            app.config = config;
            let server = thread::spawn(move || -> Result<_> {
                let first = exchange(
                    &listener,
                    json!([
                        {"type":"message","content":[{"text":"working"}]},
                        {"type":"function_call","call_id":"r","name":"read",
                         "arguments":r#"{"path":"input","line":"1"}"#},
                        {"type":"function_call","call_id":"w","name":"write",
                         "arguments":r#"{"path":"output","content":"ok"}"#}
                    ]),
                )?;
                assert_eq!(first["input"], json!([{"role":"user","content":"run"}]));
                let answer = json!({"type":"message","content":[{"text":"done"}]});
                let mut next = exchange(&listener, json!([answer]))?;
                let items = next["input"].as_array_mut().unwrap();
                assert_eq!(items[4]["output"], "data");
                assert_eq!(items[5]["output"].as_str().unwrap().contains("拒绝"), ask);
                items.push(answer);
                Ok(next["input"].take())
            });
            let result = execute(&mut app, "run")?;
            let expected = server.join().unwrap()?;
            assert_eq!(result, "done");
            assert_eq!(root.join("output").exists(), !ask);
            drop(app);

            let restored = Session::load(path.clone())?;
            let history = &restored.history;
            assert!(history.iter().any(|e| e.text == "working"));
            assert!(history.iter().any(|e| e.kind == Kind::Tool));
            let last = history.back().unwrap();
            assert_eq!(last.text, "done");
            assert!(last.elapsed_secs.is_some());
            assert_eq!(
                History::load(&path, &false.into())?.input.items()?,
                expected
            );
        }
        Ok(())
    }

    #[test]
    fn failed_stream_archives_partial_text_and_returns_error() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let mut app = App::open(tmp.path().into(), Session::new)?;
        let (listener, config) = mock_endpoint()?;
        app.config = config;
        let server = thread::spawn(move || -> Result<()> {
            let (mut conn, _) = receive(&listener)?;
            let delta = json!({"type":"response.output_text.delta","delta":"partial"});
            write!(
                conn,
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\ndata: {delta}\n\n"
            )?;
            Ok(())
        });
        let err = execute(&mut app, "run").unwrap_err();
        server.join().unwrap()?;
        assert!(err.to_string().contains("响应流中断"));
        let last = app.session.history.back().unwrap();
        assert_eq!(last.kind, Kind::Notice);
        assert!(last.text.contains("[未完成] partial"));
        Ok(())
    }
}
