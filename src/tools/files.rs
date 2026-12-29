use super::{Call, LIMIT};
use crate::{
    text::clip,
    workspace::{MAX_FILE, open_text},
};
use anyhow::{Context, Result, ensure};
use std::{
    fs,
    io::{Read, Write},
    os::unix::fs::MetadataExt,
    path::Path,
    sync::atomic::Ordering,
    time::{Duration, Instant},
};
use walkdir::WalkDir;

pub(super) fn load(p: &Path) -> Result<String> {
    let mut s = String::new();
    open_text(p)?.take(MAX_FILE + 1).read_to_string(&mut s)?;
    ensure!(s.len() as u64 <= MAX_FILE, "文件过大");
    Ok(s)
}

pub(super) fn save(p: &Path, content: &str) -> Result<String> {
    ensure!(content.len() as u64 <= MAX_FILE, "文件过大");
    // Replace the target atomically without overwriting the symlink itself.
    let target;
    let p = if p.is_symlink() {
        target = p.canonicalize()?;
        &target
    } else {
        p
    };
    let parent = p.parent().context("无效路径")?;
    fs::create_dir_all(parent)?;
    let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
    if let Ok(md) = p.symlink_metadata() {
        ensure!(
            md.is_file() && md.nlink() == 1,
            "只允许覆盖无硬链接的普通文件"
        );
        tmp.as_file().set_permissions(md.permissions())?;
    }
    tmp.write_all(content.as_bytes())?;
    tmp.persist(p)?;
    Ok(format!("已写入 {} 字节", content.len()))
}

pub(super) fn search(
    call: &Call<'_>,
    mut visit: impl FnMut(&Path, &Path, &mut String),
) -> Result<String> {
    let walk = WalkDir::new(call.root)
        .max_open(8)
        .into_iter()
        .filter_entry(|e| {
            e.depth() == 0
                || !matches!(
                    e.file_name().to_str(),
                    Some(".tt" | ".git" | "target" | "node_modules")
                )
        });
    let mut out = String::new();
    let start = Instant::now();
    for entry in walk {
        ensure!(!call.stop.load(Ordering::Relaxed), "已取消");
        if start.elapsed() > Duration::from_secs(15) {
            out.push_str("[搜索超时]");
            break;
        }
        let Ok(entry) = entry else { continue };
        if !entry.file_type().is_file() {
            continue;
        }
        let path = entry.path().strip_prefix(call.root)?;
        visit(entry.path(), path, &mut out);
        if out.len() >= LIMIT {
            break;
        }
    }
    Ok(clip(&out, LIMIT))
}
