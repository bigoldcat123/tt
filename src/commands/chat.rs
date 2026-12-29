use crate::tui;
use anyhow::{Context, Result, ensure};
use std::{
    io::{self, IsTerminal},
    path::PathBuf,
};

pub fn run(directory: PathBuf) -> Result<()> {
    let root = directory.canonicalize().context("无法打开工作目录")?;
    ensure!(root.is_dir(), "工作路径必须是目录");
    ensure!(
        io::stdin().is_terminal() && io::stdout().is_terminal(),
        "请在交互式终端运行 tt"
    );
    tui::run(root)
}
