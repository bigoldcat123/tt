use clap::{Parser, Subcommand};
use std::path::PathBuf;

#[derive(Parser)]
#[command(
    version,
    about = "轻量的终端 AI 编程助手，默认启动交互模式",
    after_help = "OPENAI_API_KEY   API 密钥\nOPENAI_BASE_URL  API 根地址，默认 https://api.openai.com/v1\nOPENAI_MODEL     默认 gpt-5-mini"
)]
pub struct Cli {
    /// 工作目录
    #[arg(
        short = 'C',
        long,
        global = true,
        default_value = ".",
        value_name = "目录"
    )]
    pub directory: PathBuf,

    #[command(subcommand)]
    pub command: Option<Command>,
}

#[derive(Subcommand)]
pub enum Command {
    /// 启动交互模式
    #[command(
        after_help = "会话与图片保存在工作目录的 .tt/ 下。\nShift+Tab 切换推理强度  Ctrl+V 粘贴图片  Ctrl+N 新建  Ctrl+L 会话列表  /help 帮助  Ctrl+C 取消或退出"
    )]
    Chat,
    /// 一次性无头执行，仅输出最终结果（暂未实现）
    Exec {
        #[arg(value_name = "提示词")]
        prompt: Option<String>,
    },
}
