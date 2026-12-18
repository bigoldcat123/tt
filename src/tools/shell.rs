use super::LIMIT;
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    io::{self, Read},
    os::{
        fd::AsRawFd,
        unix::process::{CommandExt, ExitStatusExt},
    },
    path::Path,
    process::{Command, Stdio},
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::{Duration, Instant},
};

#[derive(Deserialize)]
pub struct Action<'a> {
    #[serde(borrow)]
    pub commands: Vec<&'a str>,
    pub timeout_ms: Option<u64>,
    pub max_output_length: Option<usize>,
}

#[derive(Clone, Serialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum Outcome {
    Exit { exit_code: i32 },
    Timeout,
}

#[derive(Clone, Serialize)]
pub struct Output {
    stdout: String,
    stderr: String,
    pub outcome: Outcome,
}

impl Output {
    pub fn error(message: &str) -> Self {
        Self {
            stdout: String::new(),
            stderr: message.into(),
            outcome: Outcome::Exit { exit_code: 1 },
        }
    }

    // The protocol limit counts characters across both streams, not bytes.
    pub fn limit(&mut self, remaining: &mut usize) {
        for text in [&mut self.stdout, &mut self.stderr] {
            if let Some((end, _)) = text.char_indices().nth(*remaining) {
                text.truncate(end);
                *remaining = 0;
            } else {
                *remaining -= text.chars().count();
            }
        }
    }
}

pub fn response(id: &str, max_length: Option<usize>, output: Vec<Output>) -> Value {
    let mut item = json!({"type":"shell_call_output","call_id":id,"output":output});
    if let Some(max) = max_length {
        item["max_output_length"] = json!(max);
    }
    item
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

pub fn run(root: &Path, command: &str, stop: &AtomicBool, timeout: Duration) -> Result<Output> {
    ensure!(!stop.load(Ordering::Relaxed), "已取消");
    if timeout.is_zero() {
        return Ok(Output {
            stdout: String::new(),
            stderr: String::new(),
            outcome: Outcome::Timeout,
        });
    }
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
        Ok(Some(status)) => Outcome::Exit {
            exit_code: status
                .code()
                .unwrap_or_else(|| 128 + status.signal().unwrap_or(0)),
        },
        other => {
            // The child leads its process group and hasn't been reaped yet.
            unsafe {
                libc::kill(-(child.id() as i32), libc::SIGKILL);
            }
            child.wait()?;
            other?;
            ensure!(!stop.load(Ordering::Relaxed), "已取消");
            Outcome::Timeout
        }
    };
    Ok(Output {
        stdout: stdout.finish(&mut remaining)?,
        stderr: stderr.finish(&mut remaining)?,
        outcome,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn shell_runs_in_workspace_and_drains_both_pipes() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let run_command = |cmd| run(tmp.path(), cmd, &false.into(), Duration::from_secs(5));
        fs::create_dir(tmp.path().join("sub"))?;
        assert!(run_command("cd sub && pwd")?.stdout.ends_with("/sub\n"));
        let output = run_command("printf ok; printf warning >&2; exit 7")?;
        assert_eq!(output.stdout, "ok");
        assert_eq!(output.stderr, "warning");
        assert!(matches!(output.outcome, Outcome::Exit { exit_code: 7 }));
        let large = run_command("yes abc | head -n 20000 >&2; yes def | head -n 20000")?;
        assert!(matches!(large.outcome, Outcome::Exit { exit_code: 0 }));
        assert!(large.stderr.ends_with("[截断]") && large.stdout.ends_with("[截断]"));
        assert!(large.stdout.len() + large.stderr.len() < LIMIT + 100);
        Ok(())
    }

    #[test]
    fn timeout_preserves_partial_output() -> Result<()> {
        let output = run(
            Path::new("."),
            "printf started; printf wait >&2; sleep 5",
            &false.into(),
            Duration::from_millis(200),
        )?;
        let item = response("t", None, vec![output]);
        assert_eq!(
            item,
            json!({"type":"shell_call_output","call_id":"t","output":[
                {"stdout":"started","stderr":"wait","outcome":{"type":"timeout"}}
            ]})
        );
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
            assert!(run(Path::new("."), "sleep 5", &stop, Duration::from_secs(60)).is_err());
        });
    }
}
