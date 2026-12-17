use crate::{history::Journal, images::Part};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::borrow::Cow;
use std::{
    collections::VecDeque,
    fs::{self, File, OpenOptions},
    io::{BufRead, BufReader, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn: Option<u64>,
    #[serde(flatten)]
    body: Body,
}

#[derive(Serialize, Deserialize, Debug)]
#[serde(rename_all = "snake_case")]
enum Body {
    Text(String),
    Content(Vec<Part>),
}

impl Entry {
    pub fn user_input(&self) -> Value {
        match &self.body {
            Body::Text(text) => json!({"role":"user","content":text}),
            Body::Content(parts) => {
                let content: Vec<_> = parts
                    .iter()
                    .map(|part| match part {
                        Part::Text { text } => json!({"type":"input_text","text":text}),
                        Part::Image { path } => {
                            json!({"type":"input_image","attachment":path,"detail":"auto"})
                        }
                    })
                    .collect();
                json!({"role":"user","content":content})
            }
        }
    }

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
    let dir = root.join(".tt");
    private_dir(&dir).with_context(|| format!("无法打开工作目录的会话目录 {}", dir.display()))?;
    // This rule hides both the state and the rule itself from Git in any project.
    match File::create_new(dir.join(".gitignore")) {
        Ok(mut f) => f.write_all(b"*\n")?,
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e.into()),
    }
    Ok(dir)
}

pub fn private_dir(dir: &Path) -> Result<()> {
    match fs::DirBuilder::new().mode(0o700).create(dir) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            ensure!(
                dir.symlink_metadata()?.is_dir(),
                "{} 必须是实际目录，不能是符号链接",
                dir.display()
            );
        }
        Err(e) => return Err(e.into()),
    }
    Ok(())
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
                Some(line) => {
                    let first: Entry = serde_json::from_str(&line?)?;
                    if first.kind != Kind::User || first.turn.is_none() {
                        continue;
                    }
                    title(&first.display())
                }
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
            turn: None,
            kind,
            body: Body::Text(text),
        })
    }

    pub fn append_parts(&mut self, parts: Vec<Part>) -> Result<()> {
        self.record(Entry {
            turn: None,
            kind: Kind::User,
            body: Body::Content(parts),
        })
    }

    fn record(&mut self, mut entry: Entry) -> Result<()> {
        if entry.kind == Kind::User {
            entry.turn = Some(Journal::create(&self.path, &entry)?);
        }
        let mut data = serde_json::to_vec(&entry)?;
        data.push(b'\n');
        self.log.write_all(&data)?;
        self.push(entry);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn state_follows_workspace_and_rejects_symlinks() -> Result<()> {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let tmp = tempfile::tempdir()?;
        let root = tmp.path().join("before");
        fs::create_dir(&root)?;
        let dir = state_dir(&root)?;
        assert_eq!(dir, root.join(".tt"));
        assert_eq!(dir.metadata()?.permissions().mode() & 0o777, 0o700);
        assert_eq!(fs::read(dir.join(".gitignore"))?, b"*\n");
        assert!(!dir.join("workspace").exists());
        let mut session = Session::new(&dir)?;
        session.append(Kind::User, "local".into())?;
        drop(session);
        let moved = tmp.path().join("after");
        fs::rename(&root, &moved)?;
        assert_eq!(Session::resume(&state_dir(&moved)?)?.title, "local");
        fs::create_dir(&root)?;
        symlink(moved.join(".tt"), root.join(".tt"))?;
        assert!(state_dir(&root).is_err());
        Ok(())
    }

    #[test]
    fn only_sessions_with_a_turn_journal_are_resumed() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let dir = state_dir(tmp.path())?;
        let unlinked = dir.join("1.jsonl");
        let data = r#"{"kind":"user","text":"no events"}"#;
        fs::write(&unlinked, data)?;
        assert!(list(&dir)?.is_empty());
        let mut session = Session::resume(&dir)?;
        assert_ne!(session.path, unlinked);
        session.append(Kind::User, "new".into())?;
        assert_eq!(list(&dir)?, vec![(session.path.clone(), "new".into())]);
        assert_eq!(fs::read_to_string(unlinked)?, data);
        Ok(())
    }

    #[test]
    fn approval_is_opt_in_per_workspace() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root_a = tmp.path().join("a");
        let root_b = tmp.path().join("b");
        fs::create_dir(&root_a)?;
        fs::create_dir(&root_b)?;
        let a = state_dir(&root_a)?;
        let b = state_dir(&root_b)?;
        assert!(!approval_required(&a)?);
        set_approval(&a, true)?;
        set_approval(&a, true)?;
        assert!(approval_required(&state_dir(&root_a)?)?);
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
        let root_a = tmp.path().join("a");
        let root_b = tmp.path().join("b");
        fs::create_dir(&root_a)?;
        fs::create_dir(&root_b)?;
        let a = state_dir(&root_a)?;
        let b = state_dir(&root_b)?;
        let mut one = Session::new(&a)?;
        one.append(Kind::User, "你好".into())?;
        one.append(Kind::Todo, "test".into())?;
        one.append(Kind::Tool, "secret".into())?;
        let two = Session::new(&a)?;
        assert!(two.history.is_empty() && two.todo.is_empty());
        assert_eq!(list(&a)?.len(), 2);
        assert!(list(&b)?.is_empty());
        let path = one.path.clone();
        assert!(Session::load(path.clone()).is_err());
        drop(one);
        let restored = Session::load(path)?;
        assert_eq!(restored.todo, "test");
        assert_eq!(
            crate::history::History::load(&restored.path, &false.into())?
                .input
                .items()?,
            json!([{"role":"user","content":"你好"}])
        );
        Ok(())
    }
}
