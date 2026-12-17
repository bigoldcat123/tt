use anyhow::{Context, Result, bail, ensure};
use curl::easy::Easy;
use glob::{MatchOptions, Pattern};
use regex_lite::Regex;
use serde_json::{Value, json};
use std::{
    fs::{self, File},
    io::{self, Read, Write},
    os::{
        fd::AsRawFd,
        unix::{fs::MetadataExt, process::CommandExt},
    },
    path::{Component, Path, PathBuf},
    process::{Command, Stdio},
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::{Duration, Instant},
};
use walkdir::WalkDir;

const LIMIT: usize = 16 * 1024;
const MAX_FILE: u64 = 2 * 1024 * 1024;

pub fn schema() -> Vec<Value> {
    fn tool(name: &str, description: &str, fields: &[(&str, &str)]) -> Value {
        let properties: serde_json::Map<_, _> = fields
            .iter()
            .map(|(k, v)| (k.to_string(), json!({"type":"string","description":v})))
            .collect();
        let required: Vec<_> = fields.iter().map(|(k, _)| k).collect();
        json!({"type":"function","name":name,"description":description,"strict":true,
           "parameters":{"type":"object","properties":properties,"required":required,"additionalProperties":false}})
    }
    let path = ("path", "Workspace-relative path");
    vec![
        tool(
            "read_image",
            "Load a previous image from this conversation using its read_image id.",
            &[("id", "Decimal image ID from a past image reference")],
        ),
        tool("list", "List directory entries. Use . for root.", &[path]),
        tool(
            "read",
            "Read UTF-8 file from a 1-based line number, up to 16 KiB.",
            &[
                path,
                ("line", "Starting line as decimal string, normally 1"),
            ],
        ),
        tool(
            "write",
            "Create or replace a UTF-8 file, including parent directories.",
            &[path, ("content", "Complete new content")],
        ),
        tool(
            "edit",
            "Replace exactly one occurrence in a UTF-8 file.",
            &[path, ("old", "Unique literal text"), ("new", "Replacement")],
        ),
        tool(
            "glob",
            "Find files by path pattern. Skips .tt, .git, target and node_modules.",
            &[("pattern", "Glob e.g. **/*.rs")],
        ),
        tool(
            "grep",
            "Search UTF-8 files up to 2 MiB with regex. Same exclusions as glob.",
            &[("pattern", "Regular expression")],
        ),
        tool(
            "shell",
            "Run a non-interactive POSIX command from the workspace root. Each call starts there independently. Timeout 60s.",
            &[(
                "command",
                "Pass the command directly to sh -c. Use relative paths and omit cd to the workspace root.",
            )],
        ),
        tool(
            "web_fetch",
            "Fetch a URL via HTTP GET, no redirects, up to 16 KiB.",
            &[("url", "Full HTTP or HTTPS URL")],
        ),
        tool(
            "todo",
            "Replace this session's task list.",
            &[("items", "Full Markdown checklist, empty to clear")],
        ),
    ]
}

pub fn clip(text: &str, limit: usize) -> String {
    if text.len() <= limit {
        return text.to_owned();
    }
    format!("{}… [截断]", &text[..text.floor_char_boundary(limit)])
}

fn checked(root: &Path, name: &str, create: bool) -> Result<PathBuf> {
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

fn load(p: &Path) -> Result<String> {
    let meta = p.symlink_metadata()?;
    ensure!(
        meta.is_file() && meta.len() <= MAX_FILE,
        "只支持 2 MiB 以内的普通文件"
    );
    let mut s = String::new();
    File::open(p)?.take(MAX_FILE + 1).read_to_string(&mut s)?;
    ensure!(s.len() as u64 <= MAX_FILE, "文件过大");
    Ok(s)
}

fn save(p: &Path, content: &str) -> Result<()> {
    ensure!(content.len() as u64 <= MAX_FILE, "文件过大");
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
    Ok(())
}

fn search(root: &Path, pattern: &str, grep: bool, stop: &AtomicBool) -> Result<String> {
    let re = grep.then(|| Regex::new(pattern)).transpose()?;
    let glob = (!grep).then(|| Pattern::new(pattern)).transpose()?;
    let opts = MatchOptions {
        require_literal_separator: true,
        ..MatchOptions::new()
    };
    let walk = WalkDir::new(root)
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
        ensure!(!stop.load(Ordering::Relaxed), "已取消");
        if start.elapsed() > Duration::from_secs(15) {
            out.push_str("[搜索超时]");
            break;
        }
        let Ok(entry) = entry else { continue };
        if !entry.file_type().is_file() {
            continue;
        }
        let path = entry.path().strip_prefix(root)?;
        if let Some(re) = &re {
            let Ok(s) = load(entry.path()) else {
                continue;
            };
            if s.contains('\0') {
                continue;
            }
            for (i, line) in s.lines().enumerate() {
                if re.is_match(line) {
                    out.push_str(&format!(
                        "{}:{}:{}\n",
                        path.display(),
                        i + 1,
                        clip(line, 512)
                    ));
                    if out.len() >= LIMIT {
                        break;
                    }
                }
            }
        } else if glob.as_ref().unwrap().matches_path_with(path, opts) {
            out.push_str(&format!("{}\n", path.display()));
        }
        if out.len() >= LIMIT {
            break;
        }
    }
    Ok(clip(&out, LIMIT))
}

// Match only a literal workspace path. Keep expansions and the command body intact.
pub fn without_workspace_cd<'a>(root: &Path, command: &'a str) -> Option<&'a str> {
    let path = root.to_str()?;
    let blanks = [' ', '\t'];
    let args = command
        .trim_start_matches(blanks)
        .strip_prefix("cd ")?
        .trim_start_matches(blanks);
    let rest = match args.chars().next()? {
        '\'' if !path.contains('\'') => args[1..].strip_prefix(path)?.strip_prefix('\'')?,
        '"' if !path.contains(['"', '$', '`', '\\']) => {
            args[1..].strip_prefix(path)?.strip_prefix('"')?
        }
        _ => args.strip_prefix(shell_words::quote(path).as_ref())?,
    };
    let rest = rest.trim_start_matches(blanks);
    let body = rest
        .strip_prefix("&&")
        .or_else(|| rest.strip_prefix("& "))?
        .trim_start_matches(blanks);
    (!body.is_empty() && !body.starts_with(['-', '&', '|', ';', '#'])).then_some(body)
}

fn shell(root: &Path, command: &str, stop: &AtomicBool) -> Result<String> {
    let (mut reader, writer) = io::pipe()?;
    let fd = reader.as_raw_fd();
    // The pipe is owned here. Nonblocking reads keep cancellation responsive even
    // when a subprocess is silent or produces more output than the pipe holds.
    if unsafe { libc::fcntl(fd, libc::F_SETFL, libc::O_NONBLOCK) } < 0 {
        return Err(io::Error::last_os_error().into());
    }
    let mut child = Command::new("/bin/sh")
        .args(["-c", command])
        .current_dir(root)
        .env_remove("OPENAI_API_KEY")
        .env_remove("OPENAI_BASE_URL")
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(writer.try_clone()?)
        .stderr(writer)
        .spawn()?;
    let start = Instant::now();
    let mut bytes = Vec::new();
    let mut buf = [0u8; 8192];
    let mut truncated = false;
    let status = loop {
        if stop.load(Ordering::Relaxed) || start.elapsed() >= Duration::from_secs(60) {
            // The child leads its own process group and has not been reaped yet.
            unsafe {
                libc::kill(-(child.id() as i32), libc::SIGKILL);
            }
            child.wait()?;
            bail!("命令已取消或超时");
        }
        match reader.read(&mut buf) {
            Ok(n) if n > 0 => {
                let keep = n.min(LIMIT - bytes.len());
                bytes.extend_from_slice(&buf[..keep]);
                truncated |= n > keep;
                continue;
            }
            Err(e)
                if e.kind() != io::ErrorKind::WouldBlock
                    && e.kind() != io::ErrorKind::Interrupted =>
            {
                let _ = child.kill();
                let _ = child.wait();
                return Err(e.into());
            }
            _ => {}
        }
        if let Some(status) = child.try_wait()? {
            break status;
        }
        thread::sleep(Duration::from_millis(20));
    };
    // Drain bytes written between the final nonblocking read and process exit.
    while let Ok(n @ 1..) = reader.read(&mut buf) {
        let keep = n.min(LIMIT - bytes.len());
        bytes.extend_from_slice(&buf[..keep]);
        truncated |= n > keep;
        if truncated {
            break;
        }
    }
    Ok(format!(
        "{status}\n{}{}",
        String::from_utf8_lossy(&bytes),
        if truncated { "… [截断]" } else { "" }
    ))
}

fn fetch(url: &str, stop: &AtomicBool) -> Result<String> {
    ensure!(
        url.starts_with("https://") || url.starts_with("http://"),
        "仅支持 HTTP(S)"
    );
    let mut http = Easy::new();
    http.url(url)?;
    http.timeout(Duration::from_secs(20))?;
    http.progress(true)?;
    let mut body = Vec::new();
    let mut truncated = false;
    let result = {
        let mut t = http.transfer();
        t.progress_function(|_, _, _, _| !stop.load(Ordering::Relaxed))?;
        t.write_function(|data| {
            let n = data.len().min(LIMIT - body.len());
            body.extend_from_slice(&data[..n]);
            truncated = n < data.len();
            Ok(n)
        })?;
        t.perform()
    };
    if !truncated {
        result?;
    }
    Ok(format!(
        "HTTP {}\n{}{}",
        http.response_code()?,
        String::from_utf8_lossy(&body),
        if truncated { "… [截断]" } else { "" }
    ))
}

pub fn execute(
    root: &Path,
    name: &str,
    args: &Value,
    stop: &AtomicBool,
    approve: Option<&dyn Fn(&str) -> bool>,
) -> Result<String> {
    let field = |key: &str| {
        args[key]
            .as_str()
            .with_context(|| format!("缺少参数 {key}"))
    };
    ensure!(!stop.load(Ordering::Relaxed), "已取消");
    if let Some(approve) = approve
        && matches!(name, "write" | "edit" | "shell" | "web_fetch")
    {
        let preview = format!("{name}\n{}", serde_json::to_string_pretty(args)?);
        ensure!(
            approve(&preview) && !stop.load(Ordering::Relaxed),
            "用户拒绝执行，请勿自动重试"
        );
    }
    match name {
        "list" => {
            let mut result = String::new();
            for entry in fs::read_dir(checked(root, field("path")?, false)?)? {
                let entry = entry?;
                if entry.file_name() == ".tt" {
                    continue;
                }
                result.push_str(&entry.file_name().to_string_lossy());
                if entry.file_type()?.is_dir() {
                    result.push('/');
                }
                result.push('\n');
                if result.len() >= LIMIT {
                    break;
                }
            }
            Ok(clip(&result, LIMIT))
        }
        "read" => {
            let text = load(&checked(root, field("path")?, false)?)?;
            let line = args["line"]
                .as_str()
                .unwrap_or("1")
                .parse::<usize>()?
                .max(1);
            let offset = if line == 1 {
                0
            } else {
                text.match_indices('\n')
                    .nth(line - 2)
                    .map_or(text.len(), |(i, _)| i + 1)
            };
            Ok(clip(&text[offset..], LIMIT))
        }
        "write" | "edit" => {
            let path = checked(root, field("path")?, name == "write")?;
            let text = if name == "edit" {
                let old = field("old")?;
                let text = load(&path)?;
                ensure!(
                    !old.is_empty() && text.matches(old).count() == 1,
                    "原文必须恰好匹配一次"
                );
                text.replacen(old, field("new")?, 1)
            } else {
                field("content")?.to_owned()
            };
            save(&path, &text)?;
            Ok(format!("已写入 {} 字节", text.len()))
        }
        "glob" | "grep" => search(root, field("pattern")?, name == "grep", stop),
        "shell" => shell(root, field("command")?, stop),
        "web_fetch" => fetch(field("url")?, stop),
        "todo" => {
            let items = field("items")?;
            ensure!(items.len() <= 4096, "清单超过 4096 字节");
            Ok(items.into())
        }
        _ => bail!("未知工具 {name}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn project_discovery_skips_local_state() -> Result<()> {
        let root = tempfile::tempdir()?;
        let dir = crate::session::state_dir(root.path())?;
        fs::write(dir.join("123.jsonl"), "secret")?;
        let stop = AtomicBool::new(false);
        for (name, args) in [
            ("list", json!({"path":"."})),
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
        assert_eq!(run("list", json!({"path":"."}))?, "dir/\n");
        assert_eq!(run("todo", json!({"items":"- [ ] todo"}))?, "- [ ] todo");
        Ok(())
    }

    #[test]
    fn reject_escapes_and_unapproved_actions() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path().join("project");
        fs::create_dir(&root)?;
        symlink(tmp.path(), root.join("outside"))?;
        let stop = AtomicBool::new(false);
        for path in ["../x", "outside/x", "/tmp/x"] {
            assert!(
                execute(
                    &root,
                    "write",
                    &json!({"path":path,"content":"no"}),
                    &stop,
                    None
                )
                .is_err()
            );
        }
        for name in ["shell", "write", "edit", "web_fetch"] {
            let error = execute(&root, name, &json!({}), &stop, Some(&|_| false)).unwrap_err();
            assert!(error.to_string().contains("拒绝"));
        }
        assert!(!tmp.path().join("x").exists());
        Ok(())
    }

    #[test]
    fn only_strips_literal_workspace_cd() {
        let root = Path::new("/tmp/project");
        for prefix in [
            "cd /tmp/project && ",
            "cd '/tmp/project' & ",
            "cd \"/tmp/project\"&&",
        ] {
            let body = "printf '%s' \"$PWD\" && cat 'my file'";
            assert_eq!(
                without_workspace_cd(root, &format!("{prefix}{body}")),
                Some(body)
            );
        }
        for command in [
            "cd /tmp/project/sub && pwd",
            "cd /tmp/project2 && pwd",
            "cd sub && pwd",
            "cd /tmp/project || exit",
            "cd /tmp/project &> log",
            "echo 'cd /tmp/project && pwd'",
        ] {
            assert_eq!(without_workspace_cd(root, command), None);
        }
        let special = Path::new("/tmp/$USER dir");
        assert_eq!(
            without_workspace_cd(special, "cd '/tmp/$USER dir' && pwd"),
            Some("pwd")
        );
        assert_eq!(
            without_workspace_cd(special, "cd \"/tmp/$USER dir\" && pwd"),
            None
        );
    }

    #[test]
    fn shell_runs_in_workspace_and_caps_output() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let stop = AtomicBool::new(false);
        fs::write(tmp.path().join("test"), "ok")?;
        fs::create_dir(tmp.path().join("sub"))?;
        assert!(shell(tmp.path(), "cd sub && pwd", &stop)?.ends_with("/sub\n"));
        let output = shell(tmp.path(), "cat test; echo warning >&2; exit 7", &stop)?;
        assert!(output.contains("7") && output.contains("okwarning"));
        let large = shell(tmp.path(), "yes abc | head -n 20000", &stop)?;
        assert!(large.ends_with("[截断]") && large.len() < LIMIT + 100);
        Ok(())
    }

    #[test]
    fn cancel_running_shell() {
        let stop = AtomicBool::new(false);
        thread::scope(|s| {
            s.spawn(|| {
                thread::sleep(Duration::from_millis(100));
                stop.store(true, Ordering::Relaxed);
            });
            assert!(shell(Path::new("."), "sleep 5", &stop).is_err());
        });
    }

    #[test]
    fn fetch_local_page() -> Result<()> {
        let server = std::net::TcpListener::bind("127.0.0.1:0")?;
        let url = format!("http://{}/", server.local_addr()?);
        let worker = thread::spawn(move || -> Result<()> {
            let (mut client, _) = server.accept()?;
            let mut buf = [0; 2048];
            let n = client.read(&mut buf)?;
            assert!(buf[..n].starts_with(b"GET / HTTP"));
            client.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nhello")?;
            Ok(())
        });
        let text = fetch(&url, &AtomicBool::new(false))?;
        assert_eq!(text, "HTTP 200\nhello");
        worker.join().unwrap()
    }
}
