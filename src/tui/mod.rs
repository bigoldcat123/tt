//! 交互式终端的界面状态。
mod ui;

use crate::{
    app::{App, Update},
    message::Kind,
    session::Session,
    skills,
};
use anyhow::Result;
use std::{path::PathBuf, sync::mpsc::SyncSender};
use ui::{Editor, Picker};

pub fn run(root: PathBuf) -> Result<()> {
    ui::run(Tui::open(root)?)
}

/// 交互界面中待确认的工具调用，保存操作预览、滚动位置和向 Agent 回复审批结果的通道。
struct Approval {
    preview: String,
    respond: SyncSender<bool>,
    offset: usize,
}

/// 终端交互状态，负责输入编辑、会话选择、审批和消息展示，将任务执行与存档交给 `App`。
struct Tui {
    core: App,
    editor: Editor,
    picker: Option<Picker>,
    approval: Option<Approval>,
    /// 视图距底部的行数。None 表示新打开的列表在换行排版后对齐首行。
    scroll: Option<usize>,
    summary: String,
    reasoning: String,
    note: String,
    skill_list: Option<skills::Listing>,
    status: String,
    compact: bool,
}

impl Tui {
    fn open(root: PathBuf) -> Result<Self> {
        let app = App::open(root, Session::resume)?;
        let note = app
            .config
            .validate()
            .err()
            .map(|e| e.to_string())
            .unwrap_or_default();
        Ok(Self {
            core: app,
            note,
            skill_list: None,
            editor: Editor::default(),
            picker: None,
            approval: None,
            scroll: Some(0),
            summary: String::new(),
            reasoning: String::new(),
            status: String::new(),
            compact: true,
        })
    }

    fn clear_note(&mut self) {
        self.note.clear();
        self.skill_list = None;
        self.scroll = Some(0);
    }

    fn switch(&mut self, session: Session) {
        self.core.session = session;
        self.clear_note();
        self.editor = Editor::default();
    }

    fn submit(&mut self) {
        self.clear_note();
        let (text, content) = self.editor.message();
        let interrupting = self.core.job.is_some();
        if let Err(e) = self.core.submit(text, content) {
            self.note = format!("发送失败  {e:#}");
            return;
        }
        self.summary.clear();
        self.reasoning.clear();
        self.editor = Editor::default();
        self.approval = None;
        self.status = if interrupting {
            "正在打断"
        } else {
            "等待响应"
        }
        .into();
    }

    fn poll_job(&mut self) -> Result<bool> {
        let mut changed = false;
        while let Some(update) = self.core.next_update(false)? {
            changed = true;
            match update {
                Update::Finished(_) | Update::Restarted => {
                    self.approval = None;
                    self.summary.clear();
                    self.reasoning.clear();
                    self.status = "等待响应".into();
                }
                Update::Reasoning(s) => {
                    self.status = "思考中".into();
                    self.reasoning.push_str(&s);
                }
                Update::Summary(s) => {
                    self.status = "思考中".into();
                    self.summary.push_str(&s);
                }
                Update::Text => self.status = "生成中".into(),
                Update::Recorded(entry) => {
                    if matches!(entry.kind, Kind::Summary | Kind::Reasoning | Kind::Notice) {
                        self.summary.clear();
                        self.reasoning.clear();
                    }
                    self.status = if entry.kind == Kind::Tool && !entry.text.starts_with('↳') {
                        format!("执行 {}", entry.text.split("  ").next().unwrap_or(""))
                    } else {
                        "等待响应".into()
                    };
                }
                Update::Approval(preview, respond) => {
                    self.approval = Some(Approval {
                        preview,
                        respond,
                        offset: 0,
                    });
                }
            }
        }
        Ok(changed)
    }
}
