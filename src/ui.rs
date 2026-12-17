mod screen;

use crate::{
    agent::{self, Event, Job},
    api::Config,
    session::{self, Kind, Session},
};
use anyhow::Result;
use crossterm::event::{
    self, KeyCode as Key, KeyEvent, KeyEventKind, KeyModifiers as Mods, MouseEventKind,
};
use std::{
    path::PathBuf,
    sync::mpsc::{SyncSender, TryRecvError},
    time::Duration,
};

const HELP: &str = "  /new         新建独立对话       Ctrl+N\n  /sessions    切换历史对话       Ctrl+L\n  /todo        查看本对话的待办\n  /help        显示快捷键\n  /quit        退出               Ctrl+C\n\n  Enter 发送   Ctrl+J 换行   Ctrl+U 清空输入\n  滚轮或 PgUp / PgDn 滚动   Esc 取消生成或关闭面板";

#[derive(Default)]
struct Editor {
    text: String,
    pos: usize,
}

impl Editor {
    fn insert(&mut self, s: &str) {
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
            Key::Backspace => {
                self.text.drain(prev..self.pos);
                self.pos = prev;
            }
            Key::Delete => {
                self.text.drain(self.pos..next);
            }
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
    scroll: usize,
    partial: String,
    note: String,
    status: String,
}

impl App {
    fn open(root: PathBuf) -> Result<Self> {
        let dir = session::state_dir(&root)?;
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
            editor: Editor::default(),
            job: None,
            picker: None,
            approval: None,
            scroll: 0,
            partial: String::new(),
            status: String::new(),
        })
    }

    fn switch(&mut self, session: Session) {
        self.session = session;
        self.scroll = 0;
        self.note.clear();
        self.editor = Editor::default();
    }

    fn command(&mut self, command: &str) -> Result<bool> {
        self.note.clear();
        self.scroll = 0;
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
                if let Err(e) = self.config.validate() {
                    self.note = e.to_string();
                    self.editor.insert(text);
                    return Ok(false);
                }
                self.session.append(Kind::User, text.into())?;
                self.status = "等待响应".into();
                self.job = Some(agent::start(
                    self.config.clone(),
                    self.root.clone(),
                    self.session.context(),
                    self.session.todo.clone(),
                ));
            }
        }
        Ok(false)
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
            self.scroll = self.scroll.saturating_add_signed(-lines);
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
                Key::Enter if event.modifiers.intersects(Mods::ALT | Mods::SHIFT) => {
                    self.editor.insert("\n")
                }
                Key::Enter => {
                    let text = std::mem::take(&mut self.editor).text;
                    return self.command(text.trim());
                }
                Key::Esc => {
                    self.note.clear();
                    self.scroll = 0;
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
                if app.key(k, screen.page())? {
                    break;
                }
            }
            event::Event::Paste(s) if app.job.is_none() && app.picker.is_none() => {
                app.editor
                    .insert(&s.replace("\r\n", "\n").replace('\r', "\n"));
            }
            event::Event::Mouse(mouse) if app.picker.is_none() => match mouse.kind {
                MouseEventKind::ScrollUp => app.scroll_by(-3),
                MouseEventKind::ScrollDown => app.scroll_by(3),
                _ => continue,
            },
            event::Event::Resize(..) => screen.reset(),
            _ => continue,
        }
        dirty = true;
    }
    Ok(())
}
