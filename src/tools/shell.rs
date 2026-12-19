use super::{Call, LIMIT, Tool};
use anyhow::{Result, ensure};
use std::{
    io::{self, Read},
    os::{fd::AsRawFd, unix::process::CommandExt},
    path::Path,
    process::{Command, Stdio},
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::{Duration, Instant},
};

pub(super) const TOOL: Tool = Tool {
    name: "shell",
    description: "Run a non-interactive POSIX command in a fresh /bin/sh from the workspace root. Timeout 60s. Returns exit status, stdout and stderr.",
    fields: &[(
        "command",
        "Pass the command directly to sh -c. Use relative paths and omit cd to the workspace root.",
    )],
    requires_approval: true,
    run,
};

fn run(call: &Call<'_>) -> Result<String> {
    run_command(
        call.root,
        call.field("command")?,
        call.stop,
        Duration::from_secs(60),
    )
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

struct Capture {
    reader: io::PipeReader,
    bytes: Vec<u8>,
    truncated: bool,
}

impl Capture {
    fn pipe() -> io::Result<(Self, io::PipeWriter)> {
        let (reader, writer) = io::pipe()?;
        // We own the read end. Keep both streams and cancellation responsive.
        if unsafe { libc::fcntl(reader.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK) } < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok((
            Self {
                reader,
                bytes: Vec::new(),
                truncated: false,
            },
            writer,
        ))
    }

    fn read_chunk(&mut self, remaining: &mut usize) -> io::Result<bool> {
        let mut buf = [0; 8192];
        match self.reader.read(&mut buf) {
            Ok(n) => {
                let keep = n.min(*remaining);
                self.bytes.extend_from_slice(&buf[..keep]);
                *remaining -= keep;
                self.truncated |= n > keep;
                Ok(n > 0)
            }
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                ) =>
            {
                Ok(false)
            }
            Err(e) => Err(e),
        }
    }

    fn finish(mut self, remaining: &mut usize) -> io::Result<String> {
        // Drain data written between the last read and process exit. Don't wait
        // for background processes that may have inherited the write end.
        while !self.truncated && self.read_chunk(remaining)? {}
        let mut text = String::from_utf8_lossy(&self.bytes).into_owned();
        if self.truncated {
            text.push_str("… [截断]");
        }
        Ok(text)
    }
}

fn run_command(root: &Path, command: &str, stop: &AtomicBool, timeout: Duration) -> Result<String> {
    ensure!(!stop.load(Ordering::Relaxed), "已取消");
    let (mut stdout, out) = Capture::pipe()?;
    let (mut stderr, err) = Capture::pipe()?;
    let mut child = Command::new("/bin/sh")
        .args(["-c", command])
        .current_dir(root)
        .env_remove("OPENAI_API_KEY")
        .env_remove("OPENAI_BASE_URL")
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(out)
        .stderr(err)
        .spawn()?;
    let start = Instant::now();
    let mut remaining = LIMIT;
    let status = (|| -> io::Result<_> {
        loop {
            if let Some(status) = child.try_wait()? {
                return Ok(Some(status));
            }
            if stop.load(Ordering::Relaxed) || start.elapsed() >= timeout {
                return Ok(None);
            }
            let out = stdout.read_chunk(&mut remaining)?;
            let err = stderr.read_chunk(&mut remaining)?;
            if !out && !err {
                thread::sleep(
                    Duration::from_millis(20).min(timeout.saturating_sub(start.elapsed())),
                );
            }
        }
    })();
    let outcome = match status {
        Ok(Some(status)) => status.to_string(),
        other => {
            // The child leads its process group and hasn't been reaped yet.
            unsafe {
                libc::kill(-(child.id() as i32), libc::SIGKILL);
            }
            child.wait()?;
            other?;
            ensure!(!stop.load(Ordering::Relaxed), "已取消");
            "timeout".to_owned()
        }
    };
    let stdout = stdout.finish(&mut remaining)?;
    let stderr = stderr.finish(&mut remaining)?;
    Ok(format!("{outcome}\nstdout:\n{stdout}\nstderr:\n{stderr}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn shell_runs_in_workspace_and_drains_both_pipes() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let run = |cmd| run_command(tmp.path(), cmd, &false.into(), Duration::from_secs(5));
        fs::create_dir(tmp.path().join("sub"))?;
        assert!(run("cd sub && pwd")?.contains("/sub\n"));
        let output = run("printf ok; printf warning >&2; exit 7")?;
        assert_eq!(output, "exit status: 7\nstdout:\nok\nstderr:\nwarning");
        let large = run("yes abc | head -n 20000 >&2; yes def | head -n 20000")?;
        assert!(large.starts_with("exit status: 0"));
        assert_eq!(large.matches("[截断]").count(), 2);
        assert!(large.len() < LIMIT + 100);
        Ok(())
    }

    #[test]
    fn timeout_preserves_partial_output() -> Result<()> {
        let output = run_command(
            Path::new("."),
            "printf started; printf wait >&2; sleep 5",
            &false.into(),
            Duration::from_millis(200),
        )?;
        assert_eq!(output, "timeout\nstdout:\nstarted\nstderr:\nwait");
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
            assert!(
                run_command(Path::new("."), "sleep 5", &stop, Duration::from_secs(60)).is_err()
            );
        });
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
}
