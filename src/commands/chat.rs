use crate::tui;
use anyhow::{Result, ensure};
use std::{
    io::{self, IsTerminal},
    path::PathBuf,
};

pub fn run(directory: PathBuf) -> Result<()> {
    ensure!(
        io::stdin().is_terminal() && io::stdout().is_terminal(),
        "请在交互式终端运行 tt"
    );
    tui::run(directory)
}
