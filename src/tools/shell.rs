use super::{Call, LIMIT, Tool};
use crate::background::SESSIONS;
use anyhow::{Context, Result, ensure};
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
    description: "Run a POSIX command in a fresh /bin/sh from the workspace root. Foreground commands time out after 60s and return exit status, stdout and stderr. Background commands return a session ID immediately for use with write_stdin. Run readiness checks in a separate foreground call.",
    fields: &[
        (
            "command",
            "string",
            "Pass the command directly to sh -c. Use relative paths.",
        ),
        (
            "description",
            "string",
            "Briefly describe what the command does in one line in the user's language. Shown directly to the user.",
        ),
        (
            "background",
            "boolean",
            "Always set true for servers, watchers, long-running commands, and background tasks. Run the command directly without nohup, disown, setsid, or a trailing &. Set false to wait for a foreground command to finish and return its result.",
        ),
    ],
    requires_approval: true,
    run,
};

fn run(call: &Call<'_>) -> Result<String> {
    let command = call.field("command")?;
    let background = call.args["background"]
        .as_bool()
        .context("必须提供布尔参数 background")?;
    if background {
        let mut sessions = SESSIONS.lock().unwrap();
        ensure!(!call.stop.load(Ordering::Relaxed), "已取消");
        return Ok(sessions.start(call.root, command)?.to_string());
    }
    run_command(call.root, command, call.stop, Duration::from_secs(60))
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
    fn background_is_required_and_must_be_boolean() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let mut args = serde_json::json!({"command": "printf ok", "description": "测试"});
        let execute = |args: &serde_json::Value| {
            crate::tools::execute(tmp.path(), "shell", args, &false.into(), None)
        };
        let expected = "exit status: 0\nstdout:\nok\nstderr:\n";
        assert!(execute(&args).is_err());
        args["background"] = false.into();
        assert_eq!(execute(&args)?, expected);
        args["background"] = "true".into();
        assert!(execute(&args).is_err());
        Ok(())
    }

    #[test]
    fn background_returns_a_live_session_in_the_workspace() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        fs::write(tmp.path().join("marker"), "ready")?;
        let args = serde_json::json!({
            "command": "read -r line && cat marker",
            "description": "测试后台会话",
            "background": true
        });
        let id = crate::tools::execute(tmp.path(), "shell", &args, &false.into(), None)?.parse()?;
        let mut sessions = SESSIONS.lock().unwrap();
        let mut output = sessions.write_stdin(id, "go\n")?.stdout;
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            assert!(Instant::now() < deadline);
            match sessions.write_stdin(id, "") {
                Ok(out) => output += &out.stdout,
                Err(e) if e.kind() == io::ErrorKind::NotFound => break,
                Err(e) => return Err(e.into()),
            }
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(output, "ready");
        Ok(())
    }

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
}
