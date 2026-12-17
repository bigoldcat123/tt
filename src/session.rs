use crate::images::{Images, Part};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::borrow::Cow;
use std::{
    collections::VecDeque,
    env,
    fs::{self, File, OpenOptions},
    io::{BufRead, BufReader, Write},
    os::unix::{
        ffi::OsStrExt,
        fs::{DirBuilderExt, OpenOptionsExt},
    },
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Serialize, Deserialize, Debug, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    User,
    Assistant,
    Tool,
    Todo,
    Notice,
}

#[derive(Serialize, Deserialize, Debug)]
pub struct Entry {
    pub kind: Kind,
    #[serde(flatten)]
    body: Body,
}

#[derive(Serialize, Deserialize, Debug)]
#[serde(rename_all = "snake_case")]
enum Body {
    Text(String),
    Content(Vec<Part>),
}

pub struct Turn {
    pub input: Vec<Value>,
    pub images: Images,
}

impl Entry {
    pub fn display(&self) -> Cow<'_, str> {
        match &self.body {
            Body::Text(text) => Cow::Borrowed(text),
            Body::Content(parts) => {
                let mut index = 0;
                let mut text = String::new();
                for part in parts {
                    match part {
                        Part::Text { text: s } => text.push_str(s),
                        Part::Image { .. } => {
                            index += 1;
                            text.push_str(&format!("[Image #{index}]"));
                        }
                    }
                }
                Cow::Owned(text)
            }
        }
    }

    fn size(&self) -> usize {
        match &self.body {
            Body::Text(s) => s.len(),
            Body::Content(parts) => parts
                .iter()
                .map(|p| match p {
                    Part::Text { text } => text.len(),
                    Part::Image { path } => path.len() + 32,
                })
                .sum(),
        }
    }
}

pub struct Session {
    pub path: PathBuf,
    pub title: String,
    pub history: VecDeque<Entry>,
    pub todo: String,
    bytes: usize,
    log: File,
}

impl Drop for Session {
    fn drop(&mut self) {
        // A concurrently spawning child can briefly hold a copy of this descriptor.
        let _ = self.log.unlock();
    }
}

pub fn state_dir(root: &Path) -> Result<PathBuf> {
    let base = env::var_os("TT_HOME")
        .map(PathBuf::from)
        .or_else(|| env::var_os("XDG_STATE_HOME").map(|p| PathBuf::from(p).join("tt")))
        .or_else(|| env::var_os("HOME").map(|p| PathBuf::from(p).join(".local/state/tt")))
        .context("请设置 TT_HOME 或 HOME")?;
    workspace(&base, root)
}

fn workspace(base: &Path, root: &Path) -> Result<PathBuf> {
    // A stable short directory name even for long or non-UTF8 paths.
    let bytes = root.as_os_str().as_bytes();
    let id = bytes.iter().fold(0xcbf29ce484222325u64, |h, b| {
        (h ^ u64::from(*b)).wrapping_mul(0x100000001b3)
    });
    let dir = base.join(format!("{id:016x}"));
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&dir)?;
    let marker = dir.join("workspace");
    match File::create_new(&marker) {
        Ok(mut f) => f.write_all(bytes)?,
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            ensure!(fs::read(marker)? == bytes, "工作目录标识冲突");
        }
        Err(e) => return Err(e.into()),
    }
    Ok(dir)
}

// A marker in the workspace state directory enables per-action approval.
pub fn approval_required(dir: &Path) -> Result<bool> {
    Ok(dir.join("require-approval").try_exists()?)
}

pub fn set_approval(dir: &Path, enabled: bool) -> Result<()> {
    let path = dir.join("require-approval");
    if enabled {
        OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .open(path)?;
    } else if let Err(e) = fs::remove_file(path)
        && e.kind() != std::io::ErrorKind::NotFound
    {
        return Err(e.into());
    }
    Ok(())
}

pub fn list(dir: &Path) -> Result<Vec<(PathBuf, String)>> {
    let mut files = Vec::new();
    for item in fs::read_dir(dir)? {
        let item = item?;
        let path = item.path();
        if path.extension().is_some_and(|e| e == "jsonl") && item.file_type()?.is_file() {
            let mut lines = BufReader::new(File::open(&path)?).lines();
            let title = match lines.next() {
                Some(line) => title(&serde_json::from_str::<Entry>(&line?)?.display()),
                None => "新对话".into(),
            };
            files.push((item.metadata()?.modified()?, path, title));
        }
    }
    files.sort_unstable_by(|a, b| b.cmp(a));
    Ok(files.into_iter().map(|(_, p, t)| (p, t)).collect())
}

fn title(first: &str) -> String {
    first
        .lines()
        .next()
        .unwrap_or("")
        .chars()
        .take(60)
        .collect()
}

impl Session {
    pub fn new(dir: &Path) -> Result<Self> {
        let id = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
        let path = dir.join(format!("{id}.jsonl"));
        OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&path)?;
        Self::load(path)
    }

    pub fn resume(dir: &Path) -> Result<Self> {
        if let Some((path, _)) = list(dir)?.into_iter().next() {
            match Self::load(path) {
                Err(e)
                    if matches!(
                        e.downcast_ref::<fs::TryLockError>(),
                        Some(fs::TryLockError::WouldBlock)
                    ) => {}
                result => return result,
            }
        }
        Self::new(dir)
    }

    pub fn load(path: PathBuf) -> Result<Self> {
        let log = OpenOptions::new().read(true).append(true).open(&path)?;
        log.try_lock()
            .context("无法锁定对话，可能已在另一个终端打开")?;
        let reader = BufReader::new(log.try_clone()?);
        let mut session = Self {
            path,
            title: "新对话".into(),
            history: VecDeque::new(),
            todo: String::new(),
            bytes: 0,
            log,
        };
        for line in reader.lines() {
            session.push(serde_json::from_str(&line?)?);
        }
        Ok(session)
    }

    fn push(&mut self, entry: Entry) {
        if self.history.is_empty() {
            self.title = title(&entry.display());
        }
        if entry.kind == Kind::Todo {
            self.todo = entry.display().into_owned();
        }
        self.bytes += entry.size();
        self.history.push_back(entry);
        while self.history.len() > 1 && (self.bytes > 192 * 1024 || self.history.len() > 300) {
            self.bytes -= self.history.pop_front().unwrap().size();
        }
    }

    pub fn append(&mut self, kind: Kind, text: String) -> Result<()> {
        self.record(Entry {
            kind,
            body: Body::Text(text),
        })
    }

    pub fn append_parts(&mut self, parts: Vec<Part>) -> Result<()> {
        self.record(Entry {
            kind: Kind::User,
            body: Body::Content(parts),
        })
    }

    fn record(&mut self, entry: Entry) -> Result<()> {
        let mut data = serde_json::to_vec(&entry)?;
        data.push(b'\n');
        self.log.write_all(&data)?;
        self.push(entry);
        Ok(())
    }

    pub fn context(&self) -> Turn {
        let mut entries = vec![];
        let mut budget = 64 * 1024;
        for entry in self.history.iter().rev() {
            if !matches!(entry.kind, Kind::User | Kind::Assistant) {
                continue;
            }
            if entry.size() > budget {
                break;
            }
            budget -= entry.size();
            entries.push(entry);
        }
        while entries.last().is_some_and(|entry| entry.kind != Kind::User) {
            entries.pop();
        }
        let mut input = vec![];
        let mut images = Images::default();
        images.dir = self.path.parent().unwrap().to_owned();
        for (index, entry) in entries.into_iter().enumerate().rev() {
            let role = if entry.kind == Kind::User {
                "user"
            } else {
                "assistant"
            };
            let content = match &entry.body {
                Body::Text(text) => Cow::Borrowed(text.as_str()),
                Body::Content(parts) if index == 0 => {
                    // Materialize only the newest images, on the worker thread.
                    images.current = parts.clone();
                    Cow::Borrowed("")
                }
                Body::Content(parts) => {
                    let mut text = String::new();
                    for part in parts {
                        match part {
                            Part::Text { text: s } => text.push_str(s),
                            Part::Image { path } => {
                                images.history.push(path.clone());
                                text.push_str(&format!(
                                    "[past image: read_image id={}]",
                                    images.history.len()
                                ));
                            }
                        }
                    }
                    Cow::Owned(text)
                }
            };
            input.push(json!({"role":role,"content":content}));
        }
        Turn { input, images }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn approval_is_opt_in_per_workspace() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let a = workspace(tmp.path(), Path::new("/a"))?;
        let b = workspace(tmp.path(), Path::new("/b"))?;
        assert!(!approval_required(&a)?);
        set_approval(&a, true)?;
        set_approval(&a, true)?;
        assert!(approval_required(&workspace(tmp.path(), Path::new("/a"))?)?);
        assert!(!approval_required(&b)?);
        assert!(list(&a)?.is_empty());
        set_approval(&a, false)?;
        set_approval(&a, false)?;
        assert!(!approval_required(&a)?);
        Ok(())
    }

    #[test]
    fn concurrent_terminals() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let a = Session::resume(dir.path())?;
        let b = Session::resume(dir.path())?;
        assert_ne!(a.path, b.path);
        Ok(())
    }

    #[test]
    fn isolated_and_restored() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let a = workspace(tmp.path(), Path::new("/a"))?;
        let b = workspace(tmp.path(), Path::new("/b"))?;
        let mut one = Session::new(&a)?;
        one.append(Kind::User, "你好".into())?;
        one.append(Kind::Todo, "test".into())?;
        one.append(Kind::Tool, "secret".into())?;
        let two = Session::new(&a)?;
        assert!(two.context().input.is_empty() && two.todo.is_empty());
        assert_eq!(list(&a)?.len(), 2);
        assert!(list(&b)?.is_empty());
        let path = one.path.clone();
        assert!(Session::load(path.clone()).is_err());
        drop(one);
        let restored = Session::load(path)?;
        assert_eq!(restored.todo, "test");
        assert_eq!(
            restored.context().input,
            vec![json!({"role":"user","content":"你好"})]
        );
        Ok(())
    }
}
