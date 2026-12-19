use crate::workspace;
use anyhow::{Context, Result, bail, ensure};
use base64::engine::general_purpose::STANDARD;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{self, BufWriter, Read, Write},
    path::{Path, PathBuf},
};
use tempfile::NamedTempFile;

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

fn image_part(url: &str) -> Value {
    json!({"type":"input_image","image_url":url,"detail":"auto"})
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

// Drafts are snapshots. Dropping an unsent placeholder removes its temporary file.
pub struct Draft {
    file: NamedTempFile,
    pub size: usize,
    hash: String,
    mime: &'static str,
}

impl Draft {
    pub fn from_files(dir: &Path, paths: &[PathBuf], mut remaining: usize) -> Result<Vec<Self>> {
        ensure!(
            !paths.is_empty() && paths.len() <= MAX_COUNT,
            "一次最多粘贴 16 张图片"
        );
        paths
            .iter()
            .map(|p| {
                let bytes = load(p, remaining)?;
                remaining -= bytes.len();
                let mime =
                    format(&bytes).with_context(|| format!("不支持的图片 {}", p.display()))?;
                let mut file = NamedTempFile::new_in(dir)?;
                file.write_all(&bytes)?;
                Ok(Self {
                    file,
                    hash: format!("{:x}", Sha256::digest(&bytes)),
                    mime,
                    size: bytes.len(),
                })
            })
            .collect()
    }

    pub fn save(&self, dir: &Path) -> Result<Value> {
        let dir = dir.join("attachments");
        workspace::private_dir(&dir)?;
        let path = dir.join(&self.hash);
        let header = format!("data:image/{};base64,", self.mime);
        if path.try_exists()? {
            let meta = path.symlink_metadata()?;
            let size = header.len() + self.size.div_ceil(3) * 4;
            ensure!(
                meta.is_file() && meta.len() == size as u64,
                "已保存的附件损坏"
            );
        } else {
            let mut file = NamedTempFile::new_in(&dir)?;
            file.write_all(header.as_bytes())?;
            {
                let mut encoder =
                    base64::write::EncoderWriter::new(BufWriter::new(&mut file), &STANDARD);
                io::copy(&mut File::open(self.file.path())?, &mut encoder)?;
                encoder.finish()?.flush()?;
            }
            // Another session may have saved the same image while we encoded it.
            if let Err(e) = file.persist_noclobber(&path)
                && e.error.kind() != io::ErrorKind::AlreadyExists
            {
                return Err(e.error.into());
            }
        }
        Ok(image_part(&format!("attachment://{}", self.hash)))
    }
}

pub struct Images {
    dir: PathBuf,
    history: Vec<String>,
}

impl Images {
    pub fn new(dir: &Path) -> Self {
        Self {
            dir: dir.to_owned(),
            history: Vec::new(),
        }
    }

    fn resolve(&self, url: &str) -> Result<String> {
        let hash = url
            .strip_prefix("attachment://")
            .context("无效的附件引用")?;
        ensure!(
            hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()),
            "无效的附件名称"
        );
        let path = workspace::checked(&self.dir, &format!("attachments/{hash}"), false)
            .with_context(|| format!("无法读取附件 {hash}"))?;
        let meta = path.symlink_metadata()?;
        ensure!(
            meta.is_file() && meta.len() <= (MAX_BYTES.div_ceil(3) * 4 + 32) as u64,
            "无效的附件"
        );
        let data = fs::read_to_string(path)?;
        let (mime, body) = data.split_once(";base64,").context("无效的图片附件")?;
        ensure!(
            matches!(
                mime,
                "data:image/png" | "data:image/jpeg" | "data:image/webp" | "data:image/gif"
            ) && !body.is_empty()
                && body.len().is_multiple_of(4),
            "无效的图片附件"
        );
        Ok(data)
    }

    // Keep references in the journal. Only resolve actual image parts for the API.
    pub fn expand(&mut self, item: &mut Value) -> Result<()> {
        let user = item["role"] == "user";
        let field = if user {
            "content"
        } else if item["type"] == "function_call_output" {
            "output"
        } else {
            return Ok(());
        };
        if let Some(parts) = item.get_mut(field).and_then(Value::as_array_mut) {
            for part in parts {
                if part["type"] != "input_image" {
                    continue;
                }
                let url = part["image_url"].as_str().context("缺少图片引用")?;
                let data = self.resolve(url)?;
                if user {
                    self.history.push(url.into());
                }
                part["image_url"] = Value::String(data);
            }
        }
        Ok(())
    }

    pub fn reread(&self, id: &str) -> Result<Value> {
        let i = id
            .parse::<usize>()?
            .checked_sub(1)
            .context("图片编号从 1 开始")?;
        let url = self.history.get(i).context("当前对话无此历史图片")?;
        Ok(Value::Array(vec![image_part(url)]))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_image_parts_resolve_local_references() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let mut images = Images::new(tmp.path());
        let text = "[image] attachment://../other";
        let mut item = json!({"role":"user","content":[{"type":"input_text","text":text}]});
        images.expand(&mut item)?;
        assert_eq!(item["content"][0]["text"], text);
        assert!(images.reread("1").is_err());
        assert!(images.resolve("attachment://../other").is_err());

        let hash = "a".repeat(64);
        let url = format!("attachment://{hash}");
        let dir = tmp.path().join("attachments");
        fs::create_dir(&dir)?;
        fs::write(dir.join(&hash), "invalid")?;
        assert!(images.resolve(&url).is_err());
        Ok(())
    }
}
