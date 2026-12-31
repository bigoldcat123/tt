mod edit;
mod files;
mod glob;
mod grep;
mod image_view;
mod read;
mod shell;
mod web_fetch;
mod write;
mod write_stdin;

use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};

const LIMIT: usize = 16 * 1024;
type Field = (&'static str, &'static str, &'static str);

const PATH_FIELD: Field = (
    "path",
    "string",
    "Absolute path or path relative to the workspace root",
);

struct Tool {
    name: &'static str,
    description: &'static str,
    fields: &'static [Field],
    requires_approval: bool,
    run: fn(&Call<'_>) -> Result<String>,
}

const TOOLS: &[Tool] = &[
    read::TOOL,
    image_view::TOOL,
    write::TOOL,
    edit::TOOL,
    glob::TOOL,
    grep::TOOL,
    shell::TOOL,
    write_stdin::TOOL,
    web_fetch::TOOL,
];

struct Call<'a> {
    root: &'a Path,
    args: &'a Value,
    stop: &'a AtomicBool,
}

impl Call<'_> {
    fn path(&self) -> Result<PathBuf> {
        Ok(self.root.join(self.field("path")?))
    }

    fn field(&self, key: &str) -> Result<&str> {
        self.args[key]
            .as_str()
            .with_context(|| format!("缺少参数 {key}"))
    }
}

impl Tool {
    fn schema(&self) -> Value {
        let properties: serde_json::Map<_, _> = self
            .fields
            .iter()
            .map(|(name, kind, description)| {
                (
                    name.to_string(),
                    json!({"type":kind,"description":description}),
                )
            })
            .collect();
        let required: Vec<_> = self.fields.iter().map(|(name, _, _)| name).collect();
        json!({
            "type": "function",
            "name": self.name,
            "description": self.description,
            "strict": true,
            "parameters": {
                "type": "object",
                "properties": properties,
                "required": required,
                "additionalProperties": false
            }
        })
    }
}

pub fn schema() -> Vec<Value> {
    TOOLS.iter().map(Tool::schema).collect()
}

pub fn execute(
    root: &Path,
    name: &str,
    args: &Value,
    stop: &AtomicBool,
    approve: Option<&dyn Fn(&str) -> bool>,
) -> Result<String> {
    ensure!(!stop.load(Ordering::Relaxed), "已取消");
    let tool = TOOLS
        .iter()
        .find(|tool| tool.name == name)
        .with_context(|| format!("未知工具 {name}"))?;
    if let Some(approve) = approve
        && tool.requires_approval
    {
        let preview = format!("{name}\n{}", serde_json::to_string_pretty(args)?);
        ensure!(
            approve(&preview) && !stop.load(Ordering::Relaxed),
            "用户拒绝执行，请勿自动重试"
        );
    }
    (tool.run)(&Call { root, args, stop })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::symlink};

    #[test]
    fn project_discovery_skips_local_state() -> Result<()> {
        let root = tempfile::tempdir()?;
        let dir = crate::workspace::state_dir(root.path())?;
        fs::write(dir.join("123.jsonl"), "secret")?;
        let stop = AtomicBool::new(false);
        for (name, args) in [
            ("glob", json!({"pattern":"**/*.jsonl"})),
            ("grep", json!({"pattern":"secret"})),
        ] {
            assert!(execute(root.path(), name, &args, &stop, None)?.is_empty());
        }
        Ok(())
    }

    #[test]
    fn files_and_search() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let stop = AtomicBool::new(false);
        let run = |name: &str, args: Value| execute(tmp.path(), name, &args, &stop, None);
        let file = "dir/test.txt";
        run("write", json!({"path":file,"content":"abc\n你好\nabc"}))?;
        assert!(run("edit", json!({"path":file,"old":"abc","new":"duplicate"})).is_err());
        run("edit", json!({"path":file,"old":"你好","new":"世界"}))?;
        assert_eq!(run("read", json!({"path":file,"line":"2"}))?, "世界\nabc");
        assert_eq!(
            run("grep", json!({"pattern":"^世界$"}))?,
            "dir/test.txt:2:世界\n"
        );
        assert_eq!(
            run("glob", json!({"pattern":"**/*.txt"}))?,
            "dir/test.txt\n"
        );
        Ok(())
    }

    #[test]
    fn file_tools_accept_external_paths_and_follow_links() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path().join("project");
        fs::create_dir(&root)?;
        let stop = AtomicBool::new(false);
        let run = |name: &str, args: Value| execute(&root, name, &args, &stop, None);
        let file = tmp.path().join("text");
        run("write", json!({"path":file,"content":"first"}))?;
        symlink("../text", root.join("link"))?;
        assert_eq!(run("read", json!({"path":"link","line":"1"}))?, "first");
        run("write", json!({"path":"link","content":"second"}))?;
        run("edit", json!({"path":"link","old":"second","new":"third"}))?;
        assert!(root.join("link").is_symlink());
        assert_eq!(run("read", json!({"path":"../text","line":"1"}))?, "third");
        fs::write(tmp.path().join("image.png"), b"\x89PNG\r\n\x1a\n")?;
        assert!(run("image_view", json!({"path":"../image.png"}))?.starts_with("data:image/png;"));
        Ok(())
    }

    #[test]
    fn reject_unapproved_actions() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        let stop = AtomicBool::new(false);
        for name in ["write", "edit", "shell", "write_stdin", "web_fetch"] {
            let error = execute(root, name, &json!({}), &stop, Some(&|_| false)).unwrap_err();
            assert!(error.to_string().contains("拒绝"));
        }

        Ok(())
    }
}
