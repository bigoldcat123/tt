use anyhow::Result;
use std::path::PathBuf;

// 预留无头执行入口，后续只将最终结果写入 stdout。
pub fn run(_directory: PathBuf, _prompt: Option<String>) -> Result<()> {
    Ok(())
}
