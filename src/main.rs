mod agent;
mod api;
mod app;
mod clipboard;
mod history;
mod images;
mod journal;
mod message;
mod session;
mod skills;
mod text;
mod tools;
mod workspace;

use anyhow::{Context, Result, ensure};
use std::{
    env,
    io::{self, IsTerminal},
    path::PathBuf,
};

fn main() -> Result<()> {
    let mut args = env::args_os().skip(1);
    let path = args.next().unwrap_or_else(|| ".".into());
    if path == "-h" || path == "--help" {
        println!(
            "tt [工作目录]\n\nOPENAI_API_KEY   API 密钥\nOPENAI_BASE_URL  API 根地址，默认 https://api.openai.com/v1\nOPENAI_MODEL     默认 gpt-5-mini\n会话与图片保存在工作目录的 .tt/ 下。\n\nShift+Tab 切换推理强度  Ctrl+V 粘贴图片  Ctrl+N 新建  Ctrl+L 会话列表  /help 帮助  Ctrl+C 取消或退出"
        );
        return Ok(());
    }
    ensure!(args.next().is_none(), "用法: tt [工作目录]");
    let root = PathBuf::from(path)
        .canonicalize()
        .context("无法打开工作目录")?;
    ensure!(root.is_dir(), "工作路径必须是目录");
    ensure!(
        io::stdin().is_terminal() && io::stdout().is_terminal(),
        "请在交互式终端运行 tt"
    );
    app::run(root)
}
