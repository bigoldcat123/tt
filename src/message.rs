use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Default, Debug, PartialEq, Serialize, Deserialize)]
pub struct Usage {
    pub total: u64,
    /// 仅累计提供缓存明细的请求，避免把未知命中率当作零。
    pub tracked_input: u64,
    pub cached: u64,
}

#[derive(Serialize, Deserialize, Debug, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    User,
    Assistant,
    Summary,
    Reasoning,
    Tool,
    Notice,
    Usage(Usage),
}

/// 界面会话中的一条记录，对应会话文件 `<会话ID>.jsonl` 中的一行。
///
/// `Session` 保存并缓存这些记录供界面展示。`History` 按用户记录中的 `turn`
/// 查找并回放对应的协议日志，重建模型输入。
#[derive(Serialize, Deserialize, Debug)]
pub struct Entry {
    /// 记录类型，供界面区分用户消息、助手回复、工具信息和提示等。
    pub kind: Kind,
    /// 用户消息对应的轮次编号，用于定位协议日志。其他类型的记录留空。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn: Option<u64>,
    /// 从本轮开始到收到助手回复所用的秒数，供界面显示本轮耗时。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub elapsed_secs: Option<u64>,
    /// 界面展示的文本内容。
    pub text: String,
}
