use anyhow::{Context, Result, bail, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use std::{
    fs::File,
    io::Read,
    path::{Path, PathBuf},
};

pub const MAX_COUNT: usize = 16;
pub const MAX_BYTES: usize = 16 * 1024 * 1024;
pub const MARK: char = '\u{fffc}';

fn format(bytes: &[u8]) -> Result<&'static str> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Ok("png")
    } else if bytes.starts_with(b"\xff\xd8\xff") {
        Ok("jpeg")
    } else if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") {
        Ok("webp")
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        ensure!(
            !bytes
                .windows(11)
                .any(|w| w == b"NETSCAPE2.0" || w == b"ANIMEXTS1.0"),
            "不支持动态 GIF"
        );
        Ok("gif")
    } else {
        bail!("仅支持 PNG、JPEG、WebP、静态 GIF")
    }
}

fn load(path: &Path, limit: usize) -> Result<Vec<u8>> {
    let meta = path
        .metadata()
        .with_context(|| format!("找不到图片 {}", path.display()))?;
    ensure!(meta.is_file(), "图片必须是普通文件");
    ensure!(meta.len() <= limit as u64, "图片总大小超过 16 MiB");
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    File::open(path)?
        .take(limit as u64 + 1)
        .read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= limit, "图片总大小超过 16 MiB");
    Ok(bytes)
}

pub fn data_url(path: &Path) -> Result<String> {
    Ok(Draft::from_bytes(&load(path, MAX_BYTES)?)?.url)
}

pub struct Draft {
    pub url: String,
    pub size: usize,
}

impl Draft {
    pub fn from_bytes(bytes: &[u8]) -> Result<Self> {
        let mut url = format!("data:image/{};base64,", format(bytes)?);
        STANDARD.encode_string(bytes, &mut url);
        Ok(Self {
            url,
            size: bytes.len(),
        })
    }

    pub fn from_files(paths: &[PathBuf], mut remaining: usize) -> Result<Vec<Self>> {
        ensure!(
            !paths.is_empty() && paths.len() <= MAX_COUNT,
            "一次最多粘贴 16 张图片"
        );
        paths
            .iter()
            .map(|p| {
                let bytes = load(p, remaining)?;
                remaining -= bytes.len();
                Self::from_bytes(&bytes).with_context(|| format!("不支持的图片 {}", p.display()))
            })
            .collect()
    }
}
