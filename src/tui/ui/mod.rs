//! 终端事件循环、快捷键和命令分发。
mod editor;
mod picker;
mod screen;

use super::Tui;
use crate::{session::Session, skills, workspace};
use anyhow::Result;
use crossterm::event::{
    self, KeyCode as Key, KeyEvent, KeyEventKind, KeyModifiers as Mods, MouseEventKind,
};
pub(super) use editor::Editor;
pub(super) use picker::Picker;
use std::time::Duration;

const HELP: &str = "  /new         新建独立对话       Ctrl+N\n  /sessions    切换历史对话       Ctrl+L\n  /approval    查看工具权限，on 开启确认，off 完全访问\n  /skills      列出工作目录的 skill，可加关键词查找\n  /help        显示快捷键\n  /quit        退出               Ctrl+C\n\n  Ctrl+O 切换压缩 / 完整模式\n  Shift+Tab 切换推理强度（low → medium → high）\n  鼠标左键拖选，松开自动复制\n  Ctrl+V 粘贴截图或多张图片   退格删除图片\n  Enter 发送   Ctrl+J 换行   Ctrl+U 清空输入\n  生成时可继续输入，按 Enter 打断并发送新消息\n  滚轮或 PgUp / PgDn 滚动   Esc 取消生成或关闭面板";

impl Tui {
    fn paste(&mut self, text: Option<String>) {
        self.clear_note();
        if let Err(e) = self.editor.paste_from(&self.core.root, text) {
            self.note = format!("粘贴失败  {e:#}");
        }
    }

    fn approval_command(&self, command: &str) -> Result<String> {
        let mut args = command.split_whitespace().skip(1);
        match (args.next(), args.next()) {
            (None, None) => {}
            (Some("on"), None) => workspace::set_approval(&self.core.dir, true)?,
            (Some("off"), None) => workspace::set_approval(&self.core.dir, false)?,
            _ => return Ok("用法  /approval [on|off]".into()),
        }
        Ok(if workspace::approval_required(&self.core.dir)? {
            "当前目录已开启确认。写入、编辑、Shell 和网页请求需逐次允许。\n/approval off 恢复完全访问"
                .into()
        } else {
            "当前目录为完全访问。所有工具直接执行，无需确认。\n/approval on 开启确认".into()
        })
    }

    fn command(&mut self, command: &str) -> Result<bool> {
        self.clear_note();
        match command {
            "/new" | "/sessions" | "/quit" if self.core.job.is_some() => {
                self.note = "请先按 Esc 停止当前任务".into();
            }
            "/new" => {
                if !self.core.session.history.is_empty() {
                    self.switch(Session::new(&self.core.dir)?);
                }
            }
            "/sessions" => {
                self.picker = Picker::open(&self.core.dir, &self.core.session.path)?;
            }
            cmd if cmd.split_whitespace().next() == Some("/approval") => {
                self.note = self
                    .approval_command(cmd)
                    .unwrap_or_else(|e| format!("无法访问权限设置  {e}"));
            }
            cmd if cmd.split_whitespace().next() == Some("/skills") => {
                let list = skills::list(&self.core.root, &cmd["/skills".len()..]);
                if list.items.is_empty() {
                    self.note = skills::empty_message();
                } else {
                    self.skill_list = Some(list);
                    self.scroll = None;
                }
            }
            "/help" => self.note = HELP.into(),
            "/quit" => return Ok(true),
            "" => {}
            text => {
                self.editor.insert(text);
                self.submit();
            }
        }
        Ok(false)
    }

    // Positive values move down the visible panel. History is indexed from the bottom.
    fn scroll_by(&mut self, lines: isize) {
        if let Some(approval) = &mut self.approval {
            approval.offset = approval.offset.saturating_add_signed(lines);
        } else {
            self.scroll = Some(
                self.scroll
                    .unwrap_or_default()
                    .saturating_add_signed(-lines),
            );
        }
    }

    fn key(&mut self, event: KeyEvent, page: usize) -> Result<bool> {
        let key = event.code;
        let ctrl = event.modifiers.contains(Mods::CONTROL);
        let cancel = ctrl && key == Key::Char('c');
        if self.handle_picker_key(key, cancel) {
            return Ok(false);
        }
        if self.core.job.is_some() && (cancel || key == Key::Esc) {
            self.core.cancel();
            self.approval = None;
            self.status = "正在取消".into();
        } else if key == Key::PageUp {
            self.scroll_by(-(page as isize));
        } else if key == Key::PageDown {
            self.scroll_by(page as isize);
        } else if let Some(a) = &mut self.approval {
            match key {
                Key::Char(c @ ('y' | 'n')) => {
                    let _ = a.respond.send(c == 'y');
                    self.approval = None;
                }
                Key::Down => a.offset += 1,
                Key::Up => a.offset = a.offset.saturating_sub(1),
                _ => {}
            }
        } else {
            match key {
                _ if cancel => return Ok(true),
                Key::Char('o') if ctrl => {
                    self.compact = !self.compact;
                    self.scroll = Some(0);
                }
                Key::Char('n') if ctrl => return self.command("/new"),
                Key::Char('l') if ctrl => return self.command("/sessions"),
                Key::BackTab | Key::Tab
                    if self.core.job.is_none()
                        && (event.modifiers == Mods::SHIFT
                            || (key == Key::BackTab && event.modifiers.is_empty())) =>
                {
                    self.core.config.effort = self.core.config.effort.next();
                }
                Key::Enter if event.modifiers.intersects(Mods::ALT | Mods::SHIFT) => {
                    self.editor.insert("\n")
                }
                Key::Char('v') if ctrl => self.paste(None),
                Key::Enter if self.editor.has_images() => self.submit(),
                Key::Enter => {
                    let text = std::mem::take(&mut self.editor).text;
                    return self.command(text.trim());
                }
                Key::Esc => {
                    self.clear_note();
                }
                _ => self.editor.key(key, ctrl),
            }
        }
        Ok(false)
    }
}

pub(super) fn run(mut app: Tui) -> Result<()> {
    let mut screen = screen::Screen::enter()?;
    let mut dirty = true;
    let mut last_second = 0;
    loop {
        dirty |= app.poll_job()?;
        if app.compact && app.core.job.is_some() {
            let second = app.core.started.elapsed().as_secs();
            dirty |= second != last_second;
            last_second = second;
        }
        if dirty {
            screen.render(&mut app)?;
            dirty = false;
        }
        if app.core.job.is_some() && !event::poll(Duration::from_millis(40))? {
            continue;
        }
        match event::read()? {
            event::Event::Key(k) if k.kind != KeyEventKind::Release => {
                screen.clear_selection();
                if app.key(k, screen.page())? {
                    break;
                }
            }
            event::Event::Paste(s) if app.approval.is_none() && app.picker.is_none() => {
                screen.clear_selection();
                app.paste(Some(s));
            }
            event::Event::Mouse(mouse) => match mouse.kind {
                MouseEventKind::ScrollUp | MouseEventKind::ScrollDown if app.picker.is_none() => {
                    screen.clear_selection();
                    app.scroll_by(if mouse.kind == MouseEventKind::ScrollUp {
                        -3
                    } else {
                        3
                    });
                }
                _ => screen.mouse(mouse),
            },
            event::Event::Resize(..) => screen.reset(),
            _ => continue,
        }
        dirty = true;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::mock::{exchange, mock_endpoint, receive};
    use crate::message::Kind;
    use anyhow::ensure;
    use serde_json::{Value, json};
    use std::{fs, io::Write, thread, time::Instant};

    fn poll_until(app: &mut Tui, ready: impl Fn(&Tui) -> bool) -> Result<()> {
        let start = Instant::now();
        while !ready(app) {
            ensure!(start.elapsed() < Duration::from_secs(5), "等待工作线程超时");
            app.poll_job()?;
            thread::sleep(Duration::from_millis(5));
        }
        Ok(())
    }

    #[test]
    fn retries_without_summary_and_remembers_rejection() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let mut app = Tui::open(tmp.path().into())?;
        let (listener, config) = mock_endpoint()?;
        app.core.config = config;
        app.command("第一轮")?;
        let (mut stream, mut first) = receive(&listener)?;
        let error = json!({"error":{"message":"Unsupported parameter: reasoning.summary"}});
        write!(
            stream,
            "HTTP/1.1 400 Bad Request\r\nConnection: close\r\n\r\n{error}"
        )?;
        drop(stream);
        assert_eq!(
            first["reasoning"]
                .as_object_mut()
                .unwrap()
                .remove("summary"),
            Some(json!("auto"))
        );
        let answer = json!([{"type":"message","content":[{"type":"output_text","text":"完成"}]}]);
        let mut fallback = answer.clone();
        fallback[0]["reasoning_content"] = json!("检查文件");
        assert_eq!(exchange(&listener, fallback)?, first);
        poll_until(&mut app, |app| app.core.job.is_none())?;
        assert_eq!(app.core.session.history[1].kind, Kind::Reasoning);
        assert_eq!(app.core.session.history[1].text, "检查文件");
        app.command("第二轮")?;
        let next = exchange(&listener, answer)?;
        assert_eq!(next["reasoning"], json!({"effort":"high"}));
        poll_until(&mut app, |app| app.core.job.is_none())?;
        assert_eq!(app.core.session.history.len(), 5);
        Ok(())
    }

    #[test]
    fn streams_reasoning_without_duplicating_completed_content() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let mut app = Tui::open(tmp.path().into())?;
        let (listener, config) = mock_endpoint()?;
        app.core.config = config;
        app.command("检查")?;
        let (mut stream, _) = receive(&listener)?;
        write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n"
        )?;
        for event in [
            json!({"type":"response.reasoning_content.delta","delta":"检查"}),
            json!({"delta":{"reasoning_content":"文件"}}),
            json!({"type":"response.output_text.delta","delta":"完成"}),
        ] {
            write!(stream, "data: {event}\n\n")?;
        }
        poll_until(&mut app, |app| app.core.partial == "完成")?;
        assert_eq!(app.reasoning, "检查文件");
        let completed = json!({"type":"response.completed","response":{
            "usage":{"input_tokens":2415,"total_tokens":2427,"input_tokens_details":{"cached_tokens":2368}},
            "reasoning_content":"检查文件",
            "output":[{"type":"message","content":[{"type":"output_text","text":"完成"}]}]
        }});
        write!(stream, "data: {completed}\n\n")?;
        drop(stream);
        poll_until(&mut app, |app| app.core.job.is_none())?;
        assert!(app.reasoning.is_empty());
        let path = app.core.session.path.clone();
        drop(app);
        let restored = Session::load(path)?;
        assert_eq!(restored.usage.total, 2427);
        assert_eq!(restored.usage.tracked_input, 2415);
        assert_eq!(restored.usage.cached, 2368);
        assert_eq!(restored.history.len(), 3);
        assert_eq!(restored.history[1].kind, Kind::Reasoning);
        assert_eq!(restored.history[1].text, "检查文件");
        assert_eq!(restored.history[2].text, "完成");
        Ok(())
    }

    #[test]
    fn streams_and_restores_one_summary_before_answer() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let mut app = Tui::open(tmp.path().into())?;
        let (listener, config) = mock_endpoint()?;
        app.core.config = config;
        app.command("检查")?;
        let (mut stream, _) = receive(&listener)?;
        write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n"
        )?;
        for (index, text) in [(0, "阅读"), (0, "文件"), (1, "运行测试")] {
            let delta = json!({"type":"response.reasoning_summary_text.delta","summary_index":index,"delta":text});
            write!(stream, "data: {delta}\n\n")?;
        }
        let expected = "阅读文件\n\n运行测试";
        poll_until(&mut app, |app| app.summary == expected)?;
        assert_eq!(app.status, "思考中");
        let completed = json!({"type":"response.completed","response":{"output":[
            {"type":"reasoning","encrypted_content":"opaque","reasoning_content":"备用内容","summary":[
                {"type":"summary_text","text":"阅读文件"},{"type":"summary_text","text":"运行测试"}
            ]},
            {"type":"message","content":[{"type":"output_text","text":"完成"}]}
        ]}});
        write!(stream, "data: {completed}\n\n")?;
        drop(stream);
        poll_until(&mut app, |app| app.core.job.is_none())?;
        assert!(app.summary.is_empty());
        let path = app.core.session.path.clone();
        drop(app);
        let restored = Session::load(path)?;
        assert_eq!(restored.history.len(), 3);
        assert_eq!(restored.history[1].kind, Kind::Summary);
        assert_eq!(restored.history[1].text, expected);
        assert_eq!(restored.history[2].text, "完成");
        Ok(())
    }

    #[test]
    fn enter_interrupts_stream_and_replays_followups_once() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let mut app = Tui::open(tmp.path().into())?;
        let (listener, config) = mock_endpoint()?;
        app.core.config = config;
        let server = thread::spawn(move || -> Result<Value> {
            let (mut stream, _) = receive(&listener)?;
            let summary =
                json!({"type":"response.reasoning_summary_text.delta","delta":"检查文件"});
            let delta = json!({"type":"response.output_text.delta","delta":"半句话"});
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\ndata: {summary}\n\ndata: {delta}\n\n"
            )?;
            // Keep the first response open until the client interrupts it.
            exchange(
                &listener,
                json!([{
                    "type":"message","content":[{"type":"output_text","text":"新回答"}]
                }]),
            )
        });
        let enter = KeyEvent::new(Key::Enter, Mods::NONE);
        app.command("原问题")?;
        poll_until(&mut app, |app| app.core.partial == "半句话")?;
        assert_eq!(app.summary, "检查文件");
        app.key(enter, 10)?;
        app.key(KeyEvent::new(Key::Char('改'), Mods::NONE), 10)?;
        app.key(KeyEvent::new(Key::Char('j'), Mods::CONTROL), 10)?;
        app.paste(Some("简短些".into()));
        app.key(KeyEvent::new(Key::Backspace, Mods::NONE), 10)?;
        assert_eq!(app.editor.text, "改\n简短");
        assert!(!app.core.job.as_ref().unwrap().cancelled());
        assert_eq!(app.core.session.history.len(), 1);

        app.key(enter, 10)?;
        assert!(app.core.job.as_ref().unwrap().cancelled());
        assert!(
            app.summary.is_empty() && app.core.partial.is_empty() && app.editor.text.is_empty()
        );
        app.paste(Some("用中文".into()));
        app.key(enter, 10)?;
        app.paste(Some("下一条草稿".into()));
        poll_until(&mut app, |app| app.core.job.is_none())?;
        assert_eq!(app.editor.text, "下一条草稿");
        let history = &app.core.session.history;
        assert_eq!(history.len(), 5);
        assert_eq!(history[1].kind, Kind::Notice);
        assert!(history[1].text.contains("[未完成] 半句话"));
        assert_eq!(history[4].text, "新回答");
        let request = server.join().unwrap()?;
        assert_eq!(
            request["input"],
            json!([
                {"role":"user","content":"原问题"},
                {"role":"user","content":"改\n简短"},
                {"role":"user","content":"用中文"}
            ])
        );
        Ok(())
    }

    #[test]
    fn escape_stops_pending_restart_and_preserves_draft() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let mut app = Tui::open(tmp.path().into())?;
        let (_listener, config) = mock_endpoint()?;
        app.core.config = config;
        app.command("原问题")?;
        let path = app.core.session.path.clone();
        for command in ["/new", "/sessions", "/quit", "/help"] {
            assert!(!app.command(command)?);
            assert!(app.picker.is_none());
            assert_eq!(app.core.session.path, path);
            assert!(!app.core.job.as_ref().unwrap().cancelled());
        }
        app.command("补充")?;
        app.editor.insert("草稿");
        app.key(KeyEvent::new(Key::Esc, Mods::NONE), 10)?;
        poll_until(&mut app, |app| app.core.job.is_none())?;
        assert_eq!(app.editor.text, "草稿");
        assert_eq!(app.core.session.history[1].text, "补充");
        Ok(())
    }

    #[test]
    fn skills_command_searches_locally_and_refreshes() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let mut app = Tui::open(tmp.path().into())?;
        app.command("/skills")?;
        assert!(!app.note.contains("tt/skills"));
        assert!(app.note.contains("./.agents"));
        let local = app.core.root.join(".agents/release");
        fs::create_dir_all(&local)?;
        fs::write(local.join("SKILL.md"), "发布步骤")?;
        app.command("/skills release")?;
        assert_eq!(
            app.skill_list.as_ref().unwrap().items[0].path,
            ".agents/release/SKILL.md"
        );
        fs::remove_file(local.join("SKILL.md"))?;
        let dir = app.core.root.join(".agents/skills/check");
        fs::create_dir_all(&dir)?;
        fs::write(
            dir.join("SKILL.md"),
            "---\nname: Review\ndescription: 检查代码\n---\n正文",
        )?;
        for query in ["/skills", "/skills review", "/skills 检查", "/skills check"] {
            app.command(query)?;
            let skill = &app.skill_list.as_ref().unwrap().items[0];
            assert_eq!(skill.name, "Review");
            assert_eq!(skill.description, "检查代码");
            assert_eq!(skill.path, ".agents/skills/check/SKILL.md");
        }
        app.command("/skills missing")?;
        assert!(app.skill_list.is_none());
        assert!(app.note.contains("未找到"));
        fs::remove_file(dir.join("SKILL.md"))?;
        app.command("/skills")?;
        assert!(app.note.contains("未找到"));
        assert!(app.core.job.is_none() && app.core.session.history.is_empty());
        Ok(())
    }

    #[test]
    fn shift_tab_cycles_effort_without_changing_draft() -> Result<()> {
        use crate::api::Effort;
        let tmp = tempfile::tempdir()?;
        let mut app = Tui::open(tmp.path().into())?;
        app.editor.insert("草稿");
        assert_eq!(app.core.config.effort, Effort::Medium);
        for (key, mods, expected) in [
            (Key::Tab, Mods::NONE, Effort::Medium),
            (Key::BackTab, Mods::SHIFT, Effort::High),
            (Key::BackTab, Mods::NONE, Effort::Low),
            (Key::Tab, Mods::SHIFT, Effort::Medium),
        ] {
            assert!(!app.key(KeyEvent::new(key, mods), 10)?);
            assert_eq!(app.core.config.effort, expected);
        }
        assert_eq!(app.editor.text, "草稿");
        assert_eq!(app.editor.display().1, "草稿".len());
        Ok(())
    }
}
