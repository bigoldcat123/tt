use super::{LIMIT, checked, clip, open_text};
use anyhow::Result;
use serde::Serialize;
use std::{
    io::{BufRead, BufReader, Read},
    path::Path,
};
use walkdir::WalkDir;

const DIRS: [&str; 2] = ["tt/skills", ".agents"];

#[derive(Serialize)]
pub struct Skill {
    pub name: String,
    pub description: String,
    pub path: String,
}

// Stop at the closing delimiter, even when the skill has a large body.
fn front_matter(path: &Path) -> Result<String> {
    let mut reader = BufReader::new(open_text(path)?.take(LIMIT as u64));
    let mut header = String::new();
    reader.read_line(&mut header)?;
    if header.trim_start_matches('\u{feff}').trim_end() != "---" {
        return Ok(String::new());
    }
    header.clear();
    loop {
        let start = header.len();
        if reader.read_line(&mut header)? == 0 {
            return Ok(String::new());
        }
        if header[start..].trim_end() == "---" {
            header.truncate(start);
            return Ok(header);
        }
    }
}

fn field(header: &str, key: &str) -> Option<String> {
    let mut lines = header.lines();
    let value = lines.find_map(|line| line.strip_prefix(key))?.trim();
    let block;
    let text = if matches!(value, ">" | ">-" | ">+" | "|" | "|-" | "|+") {
        block = lines
            .take_while(|s| s.is_empty() || s.starts_with(' '))
            .map(str::trim)
            .collect::<Vec<_>>()
            .join(" ");
        block.trim()
    } else {
        value
            .strip_prefix('"')
            .and_then(|s| s.strip_suffix('"'))
            .or_else(|| value.strip_prefix('\'')?.strip_suffix('\''))
            .unwrap_or(value)
            .trim()
    };
    (!text.is_empty()).then(|| text.to_owned())
}

fn discover(root: &Path) -> impl Iterator<Item = Skill> {
    DIRS.into_iter()
        .filter_map(move |dir| checked(root, dir, false).ok())
        .flat_map(|dir| {
            WalkDir::new(dir)
                .follow_root_links(false)
                .sort_by_file_name()
        })
        .filter_map(|entry| entry.ok())
        .filter(|entry| entry.file_type().is_file() && entry.file_name() == "SKILL.md")
        .filter_map(move |entry| {
            let path = entry.path().strip_prefix(root).ok()?;
            let dir = path.parent()?;
            let fallback = dir.file_name()?.to_str()?;
            let header = front_matter(entry.path()).ok()?;
            Some(Skill {
                name: field(&header, "name:").unwrap_or_else(|| fallback.into()),
                description: field(&header, "description:").unwrap_or_default(),
                path: dir.to_str()?.to_owned(),
            })
        })
}

pub struct Listing {
    pub items: Vec<Skill>,
    pub truncated: bool,
}

pub fn list(root: &Path, query: &str) -> Listing {
    let query = query.trim().to_lowercase();
    let mut items = Vec::new();
    let mut remaining = LIMIT;
    for skill in discover(root) {
        let path = format!("{}/SKILL.md", skill.path);
        if !query.is_empty()
            && ![&skill.name, &skill.description, &path]
                .iter()
                .any(|s| s.to_lowercase().contains(&query))
        {
            continue;
        }
        let size = skill.name.len() + skill.description.len() + path.len();
        if size > remaining && !items.is_empty() {
            return Listing {
                items,
                truncated: true,
            };
        }
        remaining = remaining.saturating_sub(size);
        items.push(skill);
    }
    Listing {
        items,
        truncated: false,
    }
}

pub fn empty_message() -> String {
    format!("./{} 下未找到匹配的 SKILL.md", DIRS.join("、./"))
}

pub(super) fn catalog(root: &Path) -> Vec<Skill> {
    // The Responses API accepts up to 200 local skill directories.
    discover(root)
        .take(200)
        .map(|mut skill| {
            skill.name = clip(&skill.name, 128);
            skill.description = clip(&skill.description, 512);
            skill
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::symlink};

    #[test]
    fn only_discovers_workspace_skills_and_skips_links() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path().join("project");
        for dir in [
            "tt/skills/global",
            ".agents/skills/global",
            "project/.tt/skills/hidden",
            "project/other",
        ] {
            let dir = tmp.path().join(dir);
            fs::create_dir_all(&dir)?;
            fs::write(dir.join("SKILL.md"), "outside")?;
        }
        assert!(catalog(&root).is_empty());
        assert!(!root.join("tt").exists());
        assert!(!root.join(".agents").exists());

        symlink(tmp.path().join(".agents"), root.join(".agents"))?;
        symlink(tmp.path().join("tt"), root.join("tt"))?;
        assert!(catalog(&root).is_empty());
        fs::remove_file(root.join("tt"))?;
        fs::create_dir(root.join("tt"))?;
        let dir = root.join("tt/skills");
        symlink(tmp.path().join("tt/skills"), &dir)?;
        assert!(catalog(&root).is_empty());
        fs::remove_file(&dir)?;

        fs::create_dir_all(dir.join("team/review"))?;
        fs::write(dir.join("team/review/SKILL.md"), "body")?;
        fs::write(dir.join("README.md"), "ignore")?;
        symlink(root.join("other"), dir.join("link"))?;
        symlink(root.join("other/SKILL.md"), dir.join("SKILL.md"))?;
        assert_eq!(
            serde_json::to_value(catalog(&root))?,
            serde_json::json!([{"name":"review", "description":"", "path":"tt/skills/team/review"}])
        );
        Ok(())
    }

    #[test]
    fn metadata_stays_inside_front_matter() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let dir = tmp.path().join("tt/skills/a");
        fs::create_dir_all(&dir)?;
        let file = dir.join("SKILL.md");
        fs::write(
            &file,
            "\u{feff}---\r\nname: 'lint'\r\ndescription: >-\r\n  检查代码\r\n  Rust 项目\r\n---\r\nprivate",
        )?;
        let results = list(tmp.path(), "rust");
        assert_eq!(results.items[0].name, "lint");
        assert_eq!(results.items[0].description, "检查代码 Rust 项目");
        assert!(list(tmp.path(), "private").items.is_empty());
        fs::write(file, "---\nname: private\n")?;
        assert_eq!(catalog(tmp.path())[0].name, "a");
        Ok(())
    }
}
