use anyhow::{Context, Result, bail, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{Read, Write},
    path::{Path, PathBuf},
};
use tempfile::NamedTempFile;

pub const MAX_COUNT: usize = 16;
pub const MAX_BYTES: usize = 16 * 1024 * 1024;
pub const MARK: char = '\u{fffc}';

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Part {
    Text { text: String },
    Image { path: String },
}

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

fn reference(bytes: &[u8]) -> Result<String> {
    Ok(format!(
        "attachments/{:x}.{}",
        Sha256::digest(bytes),
        format(bytes)?
    ))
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
    path: String,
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
                let path =
                    reference(&bytes).with_context(|| format!("不支持的图片 {}", p.display()))?;
                let mut file = NamedTempFile::new_in(dir)?;
                file.write_all(&bytes)?;
                Ok(Self {
                    file,
                    path,
                    size: bytes.len(),
                })
            })
            .collect()
    }

    pub fn save(&self, dir: &Path) -> Result<Part> {
        crate::session::private_dir(&dir.join("attachments"))?;
        let destination = dir.join(&self.path);
        match fs::hard_link(self.file.path(), &destination) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                ensure!(
                    reference(&load(&destination, self.size)?)? == self.path,
                    "已保存的附件损坏"
                );
            }
            Err(e) => return Err(e.into()),
        }
        Ok(Part::Image {
            path: self.path.clone(),
        })
    }
}

pub struct Images {
    dir: PathBuf,
    history: Vec<String>,
}

impl Images {
    pub fn new(dir: &Path) -> Self {
        Self {
            dir: dir.into(),
            history: vec![],
        }
    }

    fn image(&self, path: &str) -> Result<String> {
        let name = path
            .strip_prefix("attachments/")
            .context("无效的附件引用")?;
        ensure!(
            name.len() > 64
                && name.as_bytes()[..64].iter().all(u8::is_ascii_hexdigit)
                && matches!(&name[64..], ".png" | ".jpeg" | ".webp" | ".gif"),
            "无效的附件名称"
        );
        let bytes = load(&self.dir.join(path), MAX_BYTES)?;
        ensure!(reference(&bytes)? == path, "附件内容与哈希不匹配");
        let mut url = format!("data:image/{};base64,", format(&bytes)?);
        STANDARD.encode_string(&bytes, &mut url);
        Ok(url)
    }

    // Only our local input records contain attachment references. API output
    // items (including opaque reasoning fields) never go through this conversion.
    pub fn expand(&mut self, item: &mut Value) -> Result<()> {
        let user = item["role"] == "user";
        let field = if user { "content" } else { "output" };
        if let Some(parts) = item.get_mut(field).and_then(Value::as_array_mut) {
            for part in parts {
                if part["type"] != "input_image" {
                    continue;
                }
                let path = part
                    .as_object_mut()
                    .and_then(|obj| obj.remove("attachment"))
                    .context("缺少附件引用")?;
                let path = path.as_str().context("附件路径无效")?;
                part["image_url"] = Value::String(self.image(path)?);
                if user {
                    self.history.push(path.into());
                }
            }
        }
        Ok(())
    }

    pub fn reread(&self, id: &str) -> Result<Value> {
        let i = id
            .parse::<usize>()?
            .checked_sub(1)
            .context("图片编号从 1 开始")?;
        let path = self.history.get(i).context("当前对话无此历史图片")?.clone();
        Ok(json!([{"type":"input_image","attachment":path,"detail":"auto"}]))
    }
}
