//! 交互和无头模式共用的会话、任务生命周期与存档。
use crate::{
    agent::{self, Event, Job},
    api::Config,
    message::{Entry, Kind},
    session::Session,
    workspace,
};
use anyhow::{Context, Result, anyhow, ensure};
use serde_json::Value;
use std::{
    path::{Path, PathBuf},
    sync::mpsc::{SyncSender, TryRecvError},
    time::Instant,
};

/// 交互和无头模式共用的应用状态，负责管理会话、提交输入、管理 Agent 任务并保存执行记录。
pub struct App {
    /// 当前会话使用的模型和 API 配置。
    pub config: Config,
    /// 解析后的工作目录，供工具执行和技能发现使用。
    pub root: PathBuf,
    /// 工作目录下的 `.tt/` 目录，保存会话和审批设置。
    pub dir: PathBuf,
    /// 当前打开并持有文件锁的会话。
    pub session: Session,
    /// 当前任务的事件接收端和取消句柄，空闲时为 `None`。
    pub job: Option<Job>,
    /// 当前任务的启动时间，用于计算回复耗时。
    pub started: Instant,
    /// 尚未形成完整消息的流式回复，任务中断时随中断说明存档。
    pub partial: String,
    // 新输入已保存。等旧任务停止写日志后再重放会话。
    restart_with_approval: Option<bool>,
}

/// 应用处理 Agent 事件后返回给调用方的状态变化，供交互界面刷新或无头命令提取结果。
pub enum Update<'a> {
    /// 新增的回复文本已追加到 `App::partial`。
    Text,
    /// 本次收到的推理摘要片段。
    Summary(String),
    /// 本次收到的推理文本片段。
    Reasoning(String),
    /// 已写入会话的完整记录，调用方无需重复存档。
    Recorded(&'a Entry),
    /// 待审批的操作预览和回复通道。交互模式由用户决定，无头模式自动拒绝。
    Approval(String, SyncSender<bool>),
    /// 旧任务已停止，已根据打断时提交的新输入启动下一轮任务。
    Restarted,
    /// 本轮任务已结束，包含成功、取消或执行失败的结果。
    Finished(Result<()>),
}

impl App {
    /// 初始化工作目录，调用方通过 `Session::new` 或 `Session::resume` 选择会话。
    pub fn open(directory: PathBuf, open_session: fn(&Path) -> Result<Session>) -> Result<Self> {
        let root = directory.canonicalize().context("无法打开工作目录")?;
        ensure!(root.is_dir(), "工作路径必须是目录");
        let dir = workspace::state_dir(&root)?;
        let session = open_session(&dir)?;
        Ok(Self {
            root,
            dir,
            session,
            config: Config::load(),
            job: None,
            started: Instant::now(),
            partial: String::new(),
            restart_with_approval: None,
        })
    }

    pub fn submit(&mut self, text: String, content: Value) -> Result<()> {
        self.config.validate()?;
        let ask = workspace::approval_required(&self.dir)?;
        let notice = (!self.partial.is_empty()).then(|| self.interruption_note("已打断"));
        self.session.append_user(text, content, notice)?;
        self.partial.clear();
        if let Some(job) = &self.job {
            job.cancel();
            self.restart_with_approval = Some(ask);
        } else {
            self.start_job(ask);
        }
        Ok(())
    }

    pub fn cancel(&mut self) {
        self.restart_with_approval = None;
        if let Some(job) = &self.job {
            job.cancel();
        }
    }

    fn start_job(&mut self, ask: bool) {
        self.started = Instant::now();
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

    fn finish(&mut self, result: Result<()>) -> Result<Update<'_>> {
        self.job = None;
        if let Some(ask) = self.restart_with_approval.take() {
            self.partial.clear();
            self.start_job(ask);
            return Ok(Update::Restarted);
        }
        let result = match result {
            Ok(()) => Ok(()),
            Err(error) => {
                let reason = format!("{error:#}");
                self.session
                    .append(Kind::Notice, self.interruption_note(&reason))?;
                Err(anyhow!(reason.replace(&self.config.key, "[redacted]")))
            }
        };
        self.partial.clear();
        Ok(Update::Finished(result))
    }

    /// TUI 非阻塞轮询，无头模式阻塞等待。完整记录在返回前已写入会话。
    pub fn next_update(&mut self, wait: bool) -> Result<Option<Update<'_>>> {
        while let Some(job) = &self.job {
            let event = if wait {
                job.events.recv().ok()
            } else {
                match job.events.try_recv() {
                    Ok(event) => Some(event),
                    Err(TryRecvError::Empty) => return Ok(None),
                    Err(TryRecvError::Disconnected) => None,
                }
            }
            .unwrap_or_else(|| Event::Done(Err(anyhow!("工作线程已退出"))));

            return Ok(Some(match event {
                Event::Done(result) => self.finish(result)?,
                Event::Usage(usage) => {
                    self.session.append(Kind::Usage(usage), String::new())?;
                    continue;
                }
                _ if job.cancelled() => continue,
                Event::Text(s) => {
                    self.partial.push_str(&s);
                    Update::Text
                }
                Event::Summary(s) => Update::Summary(s),
                Event::Reasoning(s) => Update::Reasoning(s),
                Event::Approval(preview, respond) => Update::Approval(preview, respond),
                Event::Record(kind, text) => {
                    if matches!(kind, Kind::Assistant | Kind::Notice) {
                        self.partial.clear();
                    }
                    let elapsed =
                        (kind == Kind::Assistant).then(|| self.started.elapsed().as_secs());
                    self.session.append_timed(kind, text, elapsed)?;
                    Update::Recorded(self.session.history.back().expect("刚追加的会话记录"))
                }
            }));
        }
        Ok(None)
    }
}
