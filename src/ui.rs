mod screen;

use crate::{
    agent::{self, Event, Job},
    api::Config,
    clipboard::{self, Paste},
    images::{Draft, MARK, MAX_BYTES, MAX_COUNT},
    message::Kind,
    session::{self, Session},
    skills, workspace,
};
use anyhow::{Result, ensure};
use crossterm::event::{
    self, KeyCode as Key, KeyEvent, KeyEventKind, KeyModifiers as Mods, MouseEventKind,
};
use serde_json::{Value, json};
use std::{
    borrow::Cow,
    path::{Path, PathBuf},
    sync::mpsc::{SyncSender, TryRecvError},
    time::Duration,
};

const HELP: &str = "  /new         新建独立对话       Ctrl+N\n  /sessions    切换历史对话       Ctrl+L\n  /approval    查看工具权限，on 开启确认，off 完全访问\n  /skills      列出工作目录的 skill，可加关键词查找\n  /todo        查看本对话的待办\n  /help        显示快捷键\n  /quit        退出               Ctrl+C\n\n  Shift+Tab 切换推理强度（low → medium → high）\n  鼠标左键拖选，松开自动复制\n  Ctrl+V 粘贴截图或多张图片   退格删除图片\n  Enter 发送   Ctrl+J 换行   Ctrl+U 清空输入\n  滚轮或 PgUp / PgDn 滚动   Esc 取消生成或关闭面板";

#[derive(Default)]
struct Editor {
    text: String,
    pos: usize,
    images: Vec<Draft>,
}

impl Editor {
    fn display(&self) -> (Cow<'_, str>, usize) {
        if self.images.is_empty() {
            return (Cow::Borrowed(&self.text), self.pos);
        }
        const IMAGE: &str = "[image]";
        let cursor = self.pos
            + self.text[..self.pos].matches(MARK).count() * (IMAGE.len() - MARK.len_utf8());
        (Cow::Owned(self.text.replace(MARK, IMAGE)), cursor)
    }

    fn paste(&mut self, paste: Paste) -> Result<()> {
        match paste {
            Paste::Text(s) => self.insert(&s),
            Paste::Images(images) => {
                ensure!(
                    self.images.len() + images.len() <= MAX_COUNT,
                    "每条消息最多 16 张图片"
                );
                let marks = MARK.to_string().repeat(images.len());
                ensure!(self.text.len() + marks.len() <= 32768, "输入框已满");
                let index = self.text[..self.pos].matches(MARK).count();
                self.images.splice(index..index, images);
                self.text.insert_str(self.pos, &marks);
                self.pos += marks.len();
            }
        }
        Ok(())
    }

    fn content(&self, dir: &Path) -> Result<Value> {
        let mut parts = vec![];
        for (i, text) in self.text.split(MARK).enumerate() {
            if i > 0 {
                parts.push(self.images[i - 1].save(dir)?);
            }
            if !text.is_empty() {
                parts.push(json!({"type":"input_text","text":text}));
            }
        }
        Ok(Value::Array(parts))
    }

    fn remove(&mut self, start: usize, end: usize) {
        if self.text[start..end].starts_with(MARK) {
            self.images.remove(self.text[..start].matches(MARK).count());
        }
        self.text.drain(start..end);
        self.pos = start;
    }

    fn insert(&mut self, s: &str) {
        // Only clipboard image objects can insert the reserved placeholder.
        let clean;
        let s = if s.contains(MARK) {
            clean = s.replace(MARK, "�");
            &clean
        } else {
            s
        };
        let space = 32768 - self.text.len();
        let s = &s[..s.floor_char_boundary(space.min(s.len()))];
        self.text.insert_str(self.pos, s);
        self.pos += s.len();
    }
    fn key(&mut self, key: Key, ctrl: bool) {
        let prev = self.text.floor_char_boundary(self.pos.saturating_sub(1));
        let next = self
            .text
            .ceil_char_boundary((self.pos + 1).min(self.text.len()));
        match key {
            Key::Backspace => self.remove(prev, self.pos),
            Key::Delete => self.remove(self.pos, next),
            Key::Home => self.pos = 0,
            Key::End => self.pos = self.text.len(),
            Key::Left => self.pos = prev,
            Key::Right => self.pos = next,
            Key::Char('u') if ctrl => *self = Self::default(),
            Key::Char('j') if ctrl => self.insert("\n"),
            Key::Char(c) if !ctrl && !c.is_control() => self.insert(&c.to_string()),
            _ => {}
        }
    }
}

struct Picker {
    items: Vec<(PathBuf, String)>,
    index: usize,
}

struct Approval {
    preview: String,
    respond: SyncSender<bool>,
    offset: usize,
}

struct App {
    config: Config,
    root: PathBuf,
    dir: PathBuf,
    session: Session,
    editor: Editor,
    picker: Option<Picker>,
    approval: Option<Approval>,
    job: Option<Job>,
    // None aligns a newly opened list to its first row after wrapping.
    scroll: Option<usize>,
    partial: String,
    note: String,
    skill_list: Option<skills::Listing>,
    status: String,
}

impl App {
    fn open(root: PathBuf) -> Result<Self> {
        let dir = workspace::state_dir(&root)?;
        let session = Session::resume(&dir)?;
        let config = Config::load();
        let note = config
            .validate()
            .err()
            .map(|e| e.to_string())
            .unwrap_or_default();
        Ok(Self {
            root,
            dir,
            session,
            config,
            note,
            skill_list: None,
            editor: Editor::default(),
            job: None,
            picker: None,
            approval: None,
            scroll: Some(0),
            partial: String::new(),
            status: String::new(),
        })
    }

    fn clear_note(&mut self) {
        self.note.clear();
        self.skill_list = None;
        self.scroll = Some(0);
    }

    fn switch(&mut self, session: Session) {
        self.session = session;
        self.clear_note();
        self.editor = Editor::default();
    }

    fn paste(&mut self, text: Option<String>) {
        let remaining = MAX_BYTES
            - self
                .editor
                .images
                .iter()
                .map(|image| image.size)
                .sum::<usize>();
        let paste = match text {
            Some(s) => clipboard::pasted(&self.root, &self.dir, s, remaining),
            None => clipboard::system(&self.root, &self.dir, remaining),
        };
        self.clear_note();
        self.note = match paste.and_then(|paste| self.editor.paste(paste)) {
            Ok(()) => String::new(),
            Err(e) => format!("粘贴失败  {e:#}"),
        };
    }

    fn approval_command(&self, command: &str) -> Result<String> {
        let mut args = command.split_whitespace().skip(1);
        match (args.next(), args.next()) {
            (None, None) => {}
            (Some("on"), None) => workspace::set_approval(&self.dir, true)?,
            (Some("off"), None) => workspace::set_approval(&self.dir, false)?,
            _ => return Ok("用法  /approval [on|off]".into()),
        }
        Ok(if workspace::approval_required(&self.dir)? {
            "当前目录已开启确认。写入、编辑、Shell 和网页请求需逐次允许。\n/approval off 恢复完全访问"
                .into()
        } else {
            "当前目录为完全访问。所有工具直接执行，无需确认。\n/approval on 开启确认".into()
        })
    }

    fn command(&mut self, command: &str) -> Result<bool> {
        self.clear_note();
        match command {
            "/new" => {
                if !self.session.history.is_empty() {
                    self.switch(Session::new(&self.dir)?);
                }
            }
            "/sessions" => {
                let items = session::list(&self.dir)?;
                let index = items
                    .iter()
                    .position(|i| i.0 == self.session.path)
                    .unwrap_or(0);
                if !items.is_empty() {
                    self.picker = Some(Picker { items, index });
                }
            }
            cmd if cmd.split_whitespace().next() == Some("/approval") => {
                self.note = self
                    .approval_command(cmd)
                    .unwrap_or_else(|e| format!("无法访问权限设置  {e}"));
            }
            cmd if cmd.split_whitespace().next() == Some("/skills") => {
                let list = skills::list(&self.root, &cmd["/skills".len()..]);
                if list.items.is_empty() {
                    self.note = skills::empty_message();
                } else {
                    self.skill_list = Some(list);
                    self.scroll = None;
                }
            }
            "/todo" => {
                self.note = if self.session.todo.is_empty() {
                    "暂无待办".into()
                } else {
                    self.session.todo.clone()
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

    fn submit(&mut self) {
        self.clear_note();
        let result = (|| -> Result<()> {
            self.config.validate()?;
            let ask = workspace::approval_required(&self.dir)?;
            if self.editor.images.is_empty() {
                self.session
                    .append(Kind::User, self.editor.text.trim().into())?;
            } else {
                self.session.append_user(
                    self.editor.display().0.into_owned(),
                    self.editor.content(&self.dir)?,
                )?;
            }
            self.editor = Editor::default();
            self.status = "等待响应".into();
            self.job = Some(agent::start(
                self.config.clone(),
                self.root.clone(),
                self.session.path.clone(),
                self.session.todo.clone(),
                ask,
            ));
            Ok(())
        })();
        if let Err(e) = result {
            self.note = format!("发送失败  {e:#}");
        }
    }

    fn poll_job(&mut self) -> Result<bool> {
        let mut changed = false;
        while let Some(job) = &self.job {
            let event = match job.events.try_recv() {
                Ok(event) => event,
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    Event::Done(Err(anyhow::anyhow!("工作线程已退出")))
                }
            };
            changed = true;
            match event {
                Event::Text(s) => {
                    self.status = "生成中".into();
                    self.partial.push_str(&s);
                }
                Event::Record(kind, text) => {
                    if kind == Kind::Assistant {
                        self.partial.clear();
                    }
                    self.status = if kind == Kind::Tool && !text.starts_with('↳') {
                        format!("执行 {}", text.split_whitespace().next().unwrap_or(""))
                    } else {
                        "等待响应".into()
                    };
                    self.session.append(kind, text)?;
                }
                Event::Approval(preview, respond) => {
                    if job.cancelled() {
                        continue;
                    }
                    self.approval = Some(Approval {
                        preview,
                        respond,
                        offset: 0,
                    });
                }
                Event::Done(result) => {
                    self.job = None;
                    self.approval = None;
                    if let Err(e) = result {
                        let partial = std::mem::take(&mut self.partial);
                        let note = if partial.is_empty() {
                            format!("{e:#}")
                        } else {
                            format!("{e:#}\n[未完成] {partial}")
                        };
                        self.session
                            .append(Kind::Notice, note.replace(&self.config.key, "[redacted]"))?;
                    }
                    self.partial.clear();
                }
            }
        }
        Ok(changed)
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
        if let Some(picker) = &mut self.picker {
            match key {
                Key::Up => picker.index = picker.index.saturating_sub(1),
                Key::Down => picker.index = (picker.index + 1).min(picker.items.len() - 1),
                Key::Enter => {
                    let path = picker.items[picker.index].0.clone();
                    if path != self.session.path {
                        match Session::load(path) {
                            Ok(session) => self.switch(session),
                            Err(e) => self.note = e.to_string(),
                        }
                    }
                    self.picker = None;
                }
                Key::Esc | Key::Char('c') if cancel || key == Key::Esc => self.picker = None,
                _ => {}
            }
        } else if let Some(job) = &self.job
            && (cancel || key == Key::Esc)
        {
            job.cancel();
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
        } else if self.job.is_none() {
            match key {
                _ if cancel => return Ok(true),
                Key::Char('n') if ctrl => return self.command("/new"),
                Key::Char('l') if ctrl => return self.command("/sessions"),
                Key::BackTab | Key::Tab
                    if event.modifiers == Mods::SHIFT
                        || (key == Key::BackTab && event.modifiers.is_empty()) =>
                {
                    self.config.effort = self.config.effort.next();
                }
                Key::Enter if event.modifiers.intersects(Mods::ALT | Mods::SHIFT) => {
                    self.editor.insert("\n")
                }
                Key::Char('v') if ctrl => self.paste(None),
                Key::Enter if !self.editor.images.is_empty() => self.submit(),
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

pub fn run(root: PathBuf) -> Result<()> {
    let mut app = App::open(root)?;
    let mut screen = screen::Screen::enter()?;
    let mut dirty = true;
    loop {
        dirty |= app.poll_job()?;
        if dirty {
            screen.render(&mut app)?;
            dirty = false;
        }
        if app.job.is_some() && !event::poll(Duration::from_millis(40))? {
            continue;
        }
        match event::read()? {
            event::Event::Key(k) if k.kind != KeyEventKind::Release => {
                screen.clear_selection();
                if app.key(k, screen.page())? {
                    break;
                }
            }
            event::Event::Paste(s) if app.job.is_none() && app.picker.is_none() => {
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
    use base64::{Engine, engine::general_purpose::STANDARD};
    use std::fs;

    #[test]
    fn skills_command_searches_locally_and_refreshes() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let mut app = App::open(tmp.path().into())?;
        app.command("/skills")?;
        assert!(!app.note.contains("tt/skills"));
        assert!(app.note.contains("./.agents"));
        let local = app.root.join(".agents/release");
        fs::create_dir_all(&local)?;
        fs::write(local.join("SKILL.md"), "发布步骤")?;
        app.command("/skills release")?;
        assert_eq!(
            app.skill_list.as_ref().unwrap().items[0].path,
            ".agents/release/SKILL.md"
        );
        fs::remove_file(local.join("SKILL.md"))?;
        let dir = app.root.join(".agents/skills/check");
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
        assert!(app.job.is_none() && app.session.history.is_empty());
        Ok(())
    }

    #[test]
    fn shift_tab_cycles_effort_without_changing_draft() -> Result<()> {
        use crate::api::Effort;
        let tmp = tempfile::tempdir()?;
        let mut app = App::open(tmp.path().into())?;
        app.editor.insert("草稿");
        assert_eq!(app.config.effort, Effort::Medium);
        for (key, mods, expected) in [
            (Key::Tab, Mods::NONE, Effort::Medium),
            (Key::BackTab, Mods::SHIFT, Effort::High),
            (Key::BackTab, Mods::NONE, Effort::Low),
            (Key::Tab, Mods::SHIFT, Effort::Medium),
        ] {
            assert!(!app.key(KeyEvent::new(key, mods), 10)?);
            assert_eq!(app.config.effort, expected);
        }
        assert_eq!(app.editor.text, "草稿");
        assert_eq!(app.editor.pos, "草稿".len());
        Ok(())
    }

    #[test]
    fn paste_edit_persist_and_reread() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let dir = tmp.path();
        let first = dir.join("one.png");
        let second = dir.join("two.png");
        let png=STANDARD.decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=")?;
        fs::write(&first, &png)?;
        fs::write(&second, &png)?;
        let mut editor = Editor::default();
        editor.insert("左边");
        editor.paste(clipboard::pasted(
            dir,
            dir,
            "one.png\ntwo.png".into(),
            MAX_BYTES,
        )?)?;
        editor.insert("右边");
        assert_eq!(editor.display().0, "左边[image][image]右边");
        editor.key(Key::Left, false);
        editor.key(Key::Left, false);
        editor.key(Key::Backspace, false);
        assert_eq!(editor.display().0, "左边[image]右边");
        editor.key(Key::Left, false);
        editor.paste(clipboard::pasted(dir, dir, "one.png".into(), MAX_BYTES)?)?;
        editor.insert("中间");
        assert_eq!(editor.display().0, "左边[image]中间[image]右边");
        fs::remove_file(&first)?;
        fs::remove_file(&second)?;
        let mut s = Session::new(dir)?;
        s.append_user(editor.display().0.into_owned(), editor.content(dir)?)?;
        let hash = "431ced6916a2a21a156e38701afe55bbd7f88969fbbfc56d7fe099d47f265460";
        let url = format!("attachment://{hash}");
        let data = format!("data:image/png;base64,{}", STANDARD.encode(&png));
        let attachments = dir.join("attachments");
        assert_eq!(fs::read_dir(&attachments)?.count(), 1);
        assert_eq!(fs::read_to_string(attachments.join(hash))?, data);

        let turn_id = s.history[0].turn.unwrap();
        let entry: Value = serde_json::from_slice(&fs::read(&s.path)?)?;
        assert_eq!(
            entry,
            json!({"kind":"user","turn":turn_id,"text":"左边[image]中间[image]右边"})
        );
        let journal = crate::journal::location(&s.path, turn_id)?;
        let input: Value = serde_json::from_slice(&fs::read(journal)?)?;
        let image = json!({"type":"input_image","image_url":url,"detail":"auto"});
        assert_eq!(
            input,
            json!({"role":"user","content":[
                {"type":"input_text","text":"左边"}, image,
                {"type":"input_text","text":"中间"}, image,
                {"type":"input_text","text":"右边"}
            ]})
        );
        let path = s.path.clone();
        drop(s);
        let mut s = Session::load(path)?;
        assert_eq!(s.history[0].text, editor.display().0);
        let mut turn = crate::history::History::load(&s.path, &false.into())?;
        let first = turn.input.items()?;
        let parts = first[0]["content"].as_array().unwrap();
        assert_eq!(parts.len(), 5);
        assert_eq!(parts[0]["text"], "左边");
        assert_eq!(parts[1]["image_url"], data);
        assert_eq!(parts[2]["text"], "中间");
        assert_eq!(parts[3], parts[1]);
        assert_eq!(parts[4]["text"], "右边");
        s.append(Kind::User, "再次查看".into())?;
        let mut turn = crate::history::History::load(&s.path, &false.into())?;
        assert_eq!(turn.input.items()?[0], first[0]);
        assert!(turn.read_image("0").is_err());
        assert!(turn.read_image("3").is_err());
        turn.append(&mut json!({
            "type":"function_call","name":"read_image","arguments":r#"{"id":"2"}"#,"call_id":"img"
        }))?;
        let mut result = serde_json::json!({"type":"function_call_output","call_id":"img","output":turn.read_image("2")?});
        assert_eq!(result["output"][0], image);
        turn.append(&mut result)?;
        assert_eq!(result["output"][0], parts[3]);
        let journal = crate::journal::location(&s.path, s.history.back().unwrap().turn.unwrap())?;
        let on_disk = fs::read_to_string(journal)?;
        assert!(!on_disk.contains("base64"));
        let saved: Value = serde_json::from_str(on_disk.lines().last().unwrap())?;
        assert_eq!(saved["output"][0], image);
        assert!(turn.read_image("3").is_err());
        s.append(Kind::User, "继续".into())?;
        let restored = crate::history::History::load(&s.path, &false.into())?
            .input
            .items()?;
        assert_eq!(restored[3], result);
        assert_eq!(restored[4]["content"], "继续");
        fs::remove_file(attachments.join(hash))?;
        assert!(crate::history::History::load(&s.path, &false.into()).is_err());
        let mut other = Session::new(dir)?;
        other.append(Kind::User, "new".into())?;
        assert!(
            crate::history::History::load(&other.path, &false.into())?
                .read_image("1")
                .is_err()
        );
        Ok(())
    }

    #[test]
    fn failed_batch_and_cancel_remove_drafts() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let dir = tmp.path();
        fs::write(dir.join("one.png"), b"\x89PNG\r\n\x1a\n")?;
        fs::write(dir.join("bad.png"), b"not an image")?;
        assert!(clipboard::pasted(dir, dir, "one.png bad.png".into(), MAX_BYTES).is_err());
        assert!(clipboard::pasted(dir, dir, "one.png one.png".into(), 10).is_err());
        assert_eq!(fs::read_dir(dir)?.count(), 2);
        let mut editor = Editor::default();
        editor.paste(clipboard::pasted(dir, dir, "one.png".into(), MAX_BYTES)?)?;
        assert_eq!(fs::read_dir(dir)?.count(), 3);
        editor.key(Key::Home, false);
        editor.key(Key::Delete, false);
        assert_eq!(fs::read_dir(dir)?.count(), 2);
        assert!(editor.images.is_empty());
        Ok(())
    }
}
