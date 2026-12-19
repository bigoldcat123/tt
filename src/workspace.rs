use anyhow::{Context, Result, bail, ensure};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Component, Path, PathBuf},
};

pub fn state_dir(root: &Path) -> Result<PathBuf> {
    let dir = root.join(".tt");
    private_dir(&dir).with_context(|| format!("无法打开工作目录的会话目录 {}", dir.display()))?;
    // This rule hides both the state and the rule itself from Git in any project.
    match File::create_new(dir.join(".gitignore")) {
        Ok(mut f) => f.write_all(b"*\n")?,
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e.into()),
    }
    Ok(dir)
}

pub fn private_dir(dir: &Path) -> Result<()> {
    match fs::DirBuilder::new().mode(0o700).create(dir) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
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
        && e.kind() != io::ErrorKind::NotFound
    {
        return Err(e.into());
    }
    Ok(())
}

pub const MAX_FILE: u64 = 2 * 1024 * 1024;

pub fn checked(root: &Path, name: &str, create: bool) -> Result<PathBuf> {
    ensure!(!name.is_empty(), "路径不能为空");
    let mut p = root.to_owned();
    for component in Path::new(name).components() {
        match component {
            Component::CurDir => continue,
            Component::Normal(part) => p.push(part),
            _ => bail!("仅允许工作目录内的相对路径"),
        }
        match p.symlink_metadata() {
            Ok(meta) => ensure!(!meta.is_symlink(), "不允许经过符号链接"),
            Err(e) if e.kind() == io::ErrorKind::NotFound && create => {}
            Err(e) => return Err(e.into()),
        }
    }
    Ok(p)
}

pub fn open_text(p: &Path) -> Result<File> {
    let meta = p.symlink_metadata()?;
    ensure!(
        meta.is_file() && meta.len() <= MAX_FILE,
        "只支持 2 MiB 以内的普通文件"
    );
    Ok(File::open(p)?)
}

#[cfg(test)]
mod tests {
    use super::*;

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
        set_approval(&a, false)?;
        set_approval(&a, false)?;
        assert!(!approval_required(&a)?);
        Ok(())
    }
}
