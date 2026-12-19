use crate::images::Draft;
use anyhow::{Context, Result, ensure};
use percent_encoding::percent_decode_str;
use std::{
    path::{Path, PathBuf},
    process::Command,
};

pub enum Paste {
    Text(String),
    Images(Vec<Draft>),
}

pub fn copy(text: &str) -> Result<()> {
    use std::{io::Write, process::Stdio};
    #[cfg(target_os = "macos")]
    let mut cmd = Command::new("/usr/bin/pbcopy");
    #[cfg(not(target_os = "macos"))]
    let mut cmd = if std::env::var_os("WAYLAND_DISPLAY").is_some() {
        Command::new("wl-copy")
    } else {
        let mut cmd = Command::new("xclip");
        cmd.args(["-selection", "clipboard", "-in"]);
        cmd
    };
    #[cfg(target_os = "macos")]
    cmd.env("LC_ALL", "en_US.UTF-8");
    let mut child = cmd
        .env_remove("OPENAI_API_KEY")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .with_context(|| format!("无法启动 {}", cmd.get_program().to_string_lossy()))?;
    let written = child.stdin.take().unwrap().write_all(text.as_bytes());
    let status = child.wait()?;
    written?;
    ensure!(status.success(), "无法写入系统剪贴板");
    Ok(())
}

fn file(root: &Path, s: &str) -> Option<PathBuf> {
    let path = if let Some(uri) = s.strip_prefix("file://") {
        let local = uri
            .strip_prefix("localhost/")
            .map(|s| format!("/{s}"))
            .unwrap_or_else(|| uri.to_string());
        if !local.starts_with('/') {
            return None;
        }
        PathBuf::from(percent_decode_str(&local).decode_utf8().ok()?.as_ref())
    } else {
        root.join(s)
    };
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    (matches!(ext.as_str(), "png" | "jpg" | "jpeg" | "gif" | "webp") && path.is_file())
        .then_some(path)
}

// Accept only entire lists of local image paths. Never evaluate shell syntax.
fn paths(root: &Path, text: &str) -> Option<Vec<PathBuf>> {
    let text = text.trim();
    if text.is_empty() || text.len() > 32768 {
        return None;
    }
    if let Some(list) = text
        .lines()
        .map(|s| file(root, s.trim()))
        .collect::<Option<Vec<_>>>()
    {
        return Some(list);
    }
    let tokens = shell_words::split(text).ok()?;
    if tokens.is_empty() {
        return None;
    }
    tokens.iter().map(|s| file(root, s)).collect()
}

pub fn pasted(root: &Path, dir: &Path, text: String, remaining: usize) -> Result<Paste> {
    let text = text.replace("\r\n", "\n").replace('\r', "\n");
    if let Some(files) = paths(root, &text) {
        Ok(Paste::Images(Draft::from_files(dir, &files, remaining)?))
    } else {
        Ok(Paste::Text(text))
    }
}

#[cfg(target_os = "macos")]
pub fn system(root: &Path, dir: &Path, remaining: usize) -> Result<Paste> {
    mac_paste(root, dir, remaining, include_str!("pasteboard.js"))
}

#[cfg(target_os = "macos")]
fn mac_paste(root: &Path, dir: &Path, remaining: usize, script: &str) -> Result<Paste> {
    #[derive(serde::Deserialize)]
    struct Clipboard {
        files: Option<Vec<PathBuf>>,
        text: Option<String>,
    }
    let tmp = tempfile::tempdir()?;
    let result = Command::new("/usr/bin/osascript")
        .args(["-l", "JavaScript", "-e", script])
        .arg(tmp.path())
        .env_remove("OPENAI_API_KEY")
        .output()?;
    ensure!(
        result.status.success(),
        "无法读取剪贴板  {}",
        String::from_utf8_lossy(&result.stderr)
    );
    let clipboard: Clipboard = serde_json::from_slice(&result.stdout).context("无法解析剪贴板")?;
    if let Some(text) = clipboard.text {
        ensure!(!text.is_empty(), "剪贴板中没有图片或文字");
        return pasted(root, dir, text, remaining);
    }
    let files = clipboard.files.context("没有图片")?;
    ensure!(!files.is_empty(), "剪贴板为空");
    Ok(Paste::Images(Draft::from_files(dir, &files, remaining)?))
}

#[cfg(not(target_os = "macos"))]
pub fn system(root: &Path, dir: &Path, remaining: usize) -> Result<Paste> {
    use std::io::{Read, Write};
    use std::process::Stdio;
    let wayland = std::env::var_os("WAYLAND_DISPLAY").is_some();
    let read = |target: &str, limit: usize| -> Result<Vec<u8>> {
        let mut cmd = if wayland {
            Command::new("wl-paste")
        } else {
            Command::new("xclip")
        };
        if wayland {
            if target == "TARGETS" {
                cmd.arg("--list-types");
            } else {
                cmd.args(["--no-newline", "--type", target]);
            }
        } else {
            cmd.args(["-selection", "clipboard", "-o", "-t", target]);
        }
        let mut child = cmd
            .env_remove("OPENAI_API_KEY")
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .context("请安装 wl-clipboard (Wayland) 或 xclip (X11)")?;
        let mut bytes = Vec::new();
        let read = child
            .stdout
            .take()
            .unwrap()
            .take(limit as u64 + 1)
            .read_to_end(&mut bytes);
        let status = child.wait()?;
        ensure!(read? <= limit, "剪贴板内容超过大小限制");
        ensure!(status.success(), "无法读取剪贴板");
        Ok(bytes)
    };
    let types = String::from_utf8(read("TARGETS", 65536)?)?;
    let target = [
        "text/uri-list",
        "x-special/gnome-copied-files",
        "image/png",
        "image/jpeg",
        "image/webp",
        "image/gif",
        "UTF8_STRING",
        "text/plain;charset=utf-8",
        "text/plain",
    ]
    .into_iter()
    .find(|t| types.lines().any(|v| v.trim() == *t))
    .context("剪贴板中没有图片或文字")?;
    if target.starts_with("image/") {
        let mut tmp = tempfile::NamedTempFile::new()?;
        tmp.write_all(&read(target, remaining)?)?;
        Ok(Paste::Images(Draft::from_files(
            dir,
            &[tmp.path().into()],
            remaining,
        )?))
    } else {
        let mut text = String::from_utf8(read(target, 32768)?)?;
        if target == "x-special/gnome-copied-files" {
            text = text.lines().skip(1).collect::<Vec<_>>().join("\n");
        }
        pasted(root, dir, text, remaining)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_lists_and_text() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        let files = vec![root.join("图 A.png"), root.join("2.jpeg")];
        for file in &files {
            std::fs::write(file, [])?;
        }
        for text in [
            "图 A.png\n2.jpeg".to_string(),
            "'图 A.png' 2.jpeg".into(),
            "图\\ A.png 2.jpeg".into(),
            format!(
                "file://{}/图%20A.png\nfile://{}/2.jpeg",
                root.display(),
                root.display()
            ),
        ] {
            assert_eq!(paths(root, &text), Some(files.clone()));
        }
        for text in [
            "",
            "explain 2.jpeg",
            "2.jpeg\nhello",
            "https://example.org/img.png",
        ] {
            assert!(paths(root, text).is_none());
        }
        Ok(())
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn private_mac_pasteboard_with_two_items() -> Result<()> {
        // Do not access the user's general pasteboard in tests.
        let script=include_str!("pasteboard.js").replace("const items = $.NSPasteboard.generalPasteboard.pasteboardItems",r#"
            const pb = $.NSPasteboard.pasteboardWithUniqueName
            const png = $.NSData.alloc.initWithBase64EncodedStringOptions('iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=',0)
            const a = $.NSPasteboardItem.alloc.init
            const b = $.NSPasteboardItem.alloc.init
            a.setDataForType(png,'public.png')
            a.setDataForType($.NSImage.alloc.initWithData(png).TIFFRepresentation,'public.tiff')
            b.setDataForType($.NSImage.alloc.initWithData(png).TIFFRepresentation,'public.tiff')
            pb.writeObjects($([a,b]))
            const items = pb.pasteboardItems
        "#);
        assert!(!script.contains("generalPasteboard"));
        let tmp = tempfile::tempdir()?;
        let Paste::Images(drafts) = mac_paste(tmp.path(), tmp.path(), 1024 * 1024, &script)? else {
            panic!()
        };
        assert_eq!(drafts.len(), 2);
        Ok(())
    }
}
