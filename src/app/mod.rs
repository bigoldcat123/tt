//! 应用状态、会话切换和 Agent 任务生命周期。
mod ui;

use crate::{
    agent::{self, Event, Job},
    api::Config,
    message::Kind,
    session::Session,
    skills, workspace,
};
use anyhow::Result;
use std::{
    path::PathBuf,
    sync::mpsc::{SyncSender, TryRecvError},
    time::Instant,
};
use ui::{Editor, Picker};

pub fn run(root: PathBuf) -> Result<()> {
    ui::run(App::open(root)?)
}

struct Approval {
    preview: String,
    respond: SyncSender<bool>,
    offset: usize,
}

/// UI 主线程维护的应用状态。
struct App {
    /// AI 接口、模型和推理强度等配置。
    config: Config,
    /// 项目根目录，供 Agent 执行工具和查找技能。
    root: PathBuf,
    /// 项目下的 `.tt/` 状态目录，用于保存会话和审批配置。
    dir: PathBuf,
    /// 当前打开的会话。
    session: Session,
    /// 输入框中的文本和待发送的图片。
    editor: Editor,
    /// 打开会话选择器时的列表和选中位置。
    picker: Option<Picker>,
    /// 等待用户确认的工具调用及其回复通道。
    approval: Option<Approval>,
    /// 当前 Agent 任务的事件接收端和取消标志。
    job: Option<Job>,
    /// 新消息已保存时，记录下一轮是否需要审批。
    /// 等旧任务停止写入日志后再重放会话，None 表示无需重启。
    restart_with_approval: Option<bool>,
    /// 视图距底部的行数。None 表示新打开的列表在换行排版后对齐首行。
    scroll: Option<usize>,
    /// 当前流式回复中尚未写入会话的文本。
    partial: String,
    summary: String,
    reasoning: String,
    /// 界面显示的提示或错误信息。
    note: String,
    /// 通过 `/skills` 打开的技能列表。
    skill_list: Option<skills::Listing>,
    /// 当前任务的状态文字，如“等待响应”或“生成中”。
    status: String,
    compact: bool,
    started: Instant,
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
            restart_with_approval: None,
            picker: None,
            approval: None,
            scroll: Some(0),
            partial: String::new(),
            summary: String::new(),
            reasoning: String::new(),
            status: String::new(),
            compact: true,
            started: Instant::now(),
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

    fn submit(&mut self) {
        self.clear_note();
        let result = (|| -> Result<()> {
            self.config.validate()?;
            let ask = workspace::approval_required(&self.dir)?;
            let (text, content) = self.editor.message();
            let notice = (!self.partial.is_empty()).then(|| self.interruption_note("已打断"));
            self.session.append_user(text, content, notice)?;
            self.partial.clear();
            self.summary.clear();
            self.reasoning.clear();
            self.editor = Editor::default();
            if let Some(job) = &self.job {
                job.cancel();
                self.approval = None;
                self.restart_with_approval = Some(ask);
                self.status = "正在打断".into();
            } else {
                self.start_job(ask);
            }
            Ok(())
        })();
        if let Err(e) = result {
            self.note = format!("发送失败  {e:#}");
        }
    }

    fn start_job(&mut self, ask: bool) {
        self.started = Instant::now();
        self.status = "等待响应".into();
        self.job = Some(agent::start(
            self.config.clone(),
            self.root.clone(),
            self.session.path.clone(),
            ask,
        ));
    }

    fn interruption_note(&self, reason: &str) -> String {
        let note = if self.partial.is_empty() {
            reason.to_owned()
        } else {
            format!("{reason}\n[未完成] {}", self.partial)
        };
        note.replace(&self.config.key, "[redacted]")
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
                Event::Done(result) => {
                    self.job = None;
                    self.approval = None;
                    if let Some(ask) = self.restart_with_approval.take() {
                        self.start_job(ask);
                    } else if let Err(e) = result {
                        self.session
                            .append(Kind::Notice, self.interruption_note(&format!("{e:#}")))?;
                    }
                    self.partial.clear();
                    self.summary.clear();
                    self.reasoning.clear();
                }
                _ if job.cancelled() => continue,
                Event::Reasoning(s) => {
                    self.status = "思考中".into();
                    self.reasoning.push_str(&s);
                }
                Event::Summary(s) => {
                    self.status = "思考中".into();
                    self.summary.push_str(&s);
                }
                Event::Text(s) => {
                    self.status = "生成中".into();
                    self.partial.push_str(&s);
                }
                Event::Record(kind, text) => {
                    if matches!(kind, Kind::Summary | Kind::Reasoning) {
                        self.summary.clear();
                        self.reasoning.clear();
                    }
                    if kind == Kind::Assistant {
                        self.partial.clear();
                    }
                    self.status = if kind == Kind::Tool && !text.starts_with('↳') {
                        format!("执行 {}", text.split_whitespace().next().unwrap_or(""))
                    } else {
                        "等待响应".into()
                    };
                    let elapsed =
                        (kind == Kind::Assistant).then(|| self.started.elapsed().as_secs());
                    self.session.append_timed(kind, text, elapsed)?;
                }
                Event::Approval(preview, respond) => {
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
