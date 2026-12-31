//! 独立的后台命令会话。每个会话持续收集两路输出，读取时取走未读部分。
use std::{
    collections::{HashMap, VecDeque},
    io::{self, Read, Write},
    os::unix::process::CommandExt,
    path::Path,
    process::{Child, ChildStdin, Command, Stdio},
    sync::{Arc, Condvar, LazyLock, Mutex},
    thread,
    time::{Duration, Instant},
};

pub(crate) static SESSIONS: LazyLock<Mutex<BackgroundSessionManager>> =
    LazyLock::new(|| Mutex::new(BackgroundSessionManager::new()));

// 静态管理器不会自动析构，正常退出时显式释放所有会话。
pub(crate) fn shutdown() {
    if let Some(manager) = LazyLock::get(&SESSIONS) {
        manager.lock().unwrap().sessions.clear();
    }
}

#[derive(Default)]
pub struct BackgroundSessionManager {
    next_id: u64,
    sessions: HashMap<u64, Session>,
}

#[derive(Default, Debug, PartialEq, Eq)]
pub struct Output {
    pub stdout: String,
    pub stderr: String,
}

struct Session {
    child: Child,
    stdin: ChildStdin,
    output: Arc<(Mutex<Pending>, Condvar)>,
}

#[derive(Default)]
struct Pending {
    stdout: Stream,
    stderr: Stream,
}

#[derive(Default)]
struct Stream {
    bytes: VecDeque<u8>,
    truncated: bool,
    closed: bool,
}

impl BackgroundSessionManager {
    pub fn new() -> Self {
        Self::default()
    }

    /// 在工作区根目录启动独立的 /bin/sh，立即返回管理器内唯一的会话 ID。
    pub fn start(&mut self, root: &Path, command: &str) -> io::Result<u64> {
        let mut child = Command::new("/bin/sh")
            .args(["-c", command])
            .current_dir(root)
            .env_remove("OPENAI_API_KEY")
            .env_remove("OPENAI_BASE_URL")
            .process_group(0)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let stdout = child.stdout.take().unwrap();
        let stderr = child.stderr.take().unwrap();
        let session = Session {
            stdin: child.stdin.take().unwrap(),
            child,
            output: Arc::default(),
        };
        session.capture(stdout, |p| &mut p.stdout)?;
        session.capture(stderr, |p| &mut p.stderr)?;
        self.next_id += 1;
        self.sessions.insert(self.next_id, session);
        Ok(self.next_id)
    }

    /// 原样写入，不补换行。空字符串只轮询。长驻服务没有响应边界，
    /// 写后最多等 100 ms，迟到的数据留给下次读取。
    pub fn write_stdin(&mut self, id: u64, input: &str) -> io::Result<Output> {
        let session = self
            .sessions
            .get_mut(&id)
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "后台会话不存在"))?;
        if !input.is_empty() {
            session.stdin.write_all(input.as_bytes())?;
        }
        let (lock, ready) = &*session.output;
        let mut pending = lock.lock().unwrap();
        let deadline = Instant::now() + Duration::from_millis(100);
        while !input.is_empty() && !(pending.stdout.closed && pending.stderr.closed) {
            let remaining = deadline.saturating_duration_since(Instant::now());
            let wait = if pending.stdout.bytes.is_empty() && pending.stderr.bytes.is_empty() {
                remaining
            } else {
                remaining.min(Duration::from_millis(10))
            };
            let (state, timeout) = ready.wait_timeout(pending, wait).unwrap();
            pending = state;
            if timeout.timed_out() || Instant::now() >= deadline {
                break;
            }
        }
        let done = pending.stdout.closed && pending.stderr.closed;
        let output = Output {
            stdout: pending.stdout.take(),
            stderr: pending.stderr.take(),
        };
        drop(pending);
        if done && session.child.try_wait()?.is_some() {
            self.sessions.remove(&id);
        }
        Ok(output)
    }
}

impl Session {
    // 分开排空两个管道，避免服务因任一管道写满而阻塞。
    fn capture(
        &self,
        mut reader: impl Read + Send + 'static,
        select: fn(&mut Pending) -> &mut Stream,
    ) -> io::Result<()> {
        let output = self.output.clone();
        thread::Builder::new().spawn(move || {
            let (lock, ready) = &*output;
            let mut buf = [0; 8192];
            loop {
                let read = reader.read(&mut buf);
                let mut pending = lock.lock().unwrap();
                let stream = select(&mut pending);
                match read {
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Ok(0) | Err(_) => stream.closed = true,
                    Ok(n) => stream.append(&buf[..n]),
                }
                ready.notify_one();
                if stream.closed {
                    break;
                }
            }
        })?;
        Ok(())
    }
}

impl Stream {
    // 每路保留最近 1 MiB，避免无人轮询的长期服务耗尽内存。
    const LIMIT: usize = 1024 * 1024;

    fn append(&mut self, bytes: &[u8]) {
        self.bytes.extend(bytes);
        if self.bytes.len() > Self::LIMIT {
            self.bytes.drain(..self.bytes.len() - Self::LIMIT);
            self.truncated = true;
        }
    }

    fn take(&mut self) -> String {
        let mut text = String::new();
        if std::mem::take(&mut self.truncated) {
            text.push_str("… [截断]\n");
        }
        let bytes = self.bytes.make_contiguous();
        // 跨读取边界的 UTF-8 字符留到下次拼接。
        let mut end = bytes.len();
        if !self.closed
            && let Some(last) = bytes.utf8_chunks().last()
        {
            let tail = last.invalid();
            if let Err(e) = std::str::from_utf8(tail)
                && e.error_len().is_none()
            {
                end -= tail.len();
            }
        }
        text.push_str(&String::from_utf8_lossy(&bytes[..end]));
        self.bytes.drain(..end);
        text
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        // 仅在子进程尚未回收时使用其进程组 ID，避免误杀复用该 ID 的进程。
        if matches!(self.child.try_wait(), Ok(None)) {
            let _ = Command::new("/bin/kill")
                .args(["-KILL", &format!("-{}", self.child.id())])
                .status();
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interactive_sessions_are_independent() -> io::Result<()> {
        let mut manager = BackgroundSessionManager::new();
        let a = manager.start(
            Path::new("."),
            "while read -r line; do echo \"$line\"; echo err >&2; done",
        )?;
        let b = manager.start(Path::new("."), "cat")?;
        assert_ne!(a, b);
        assert_eq!(
            manager.write_stdin(a, "你好\n")?,
            Output {
                stdout: "你好\n".into(),
                stderr: "err\n".into(),
            }
        );
        assert_eq!(manager.write_stdin(a, "")?, Output::default());
        assert_eq!(manager.write_stdin(b, "abc")?.stdout, "abc");
        assert_eq!(manager.write_stdin(a, "again\n")?.stdout, "again\n");
        Ok(())
    }

    #[test]
    fn poll_collects_delayed_output_until_exit() -> io::Result<()> {
        let mut manager = BackgroundSessionManager::new();
        let id = manager.start(Path::new("."), "sleep 0.1; printf abc; printf xyz >&2")?;
        let deadline = Instant::now() + Duration::from_secs(3);
        let mut result = Output::default();
        loop {
            assert!(Instant::now() < deadline);
            match manager.write_stdin(id, "") {
                Ok(out) => {
                    result.stdout += &out.stdout;
                    result.stderr += &out.stderr;
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => break,
                Err(e) => return Err(e),
            }
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(result.stdout, "abc");
        assert_eq!(result.stderr, "xyz");
        Ok(())
    }

    #[test]
    fn drains_both_pipes_before_polling() -> io::Result<()> {
        let mut manager = BackgroundSessionManager::new();
        let id = manager.start(
            Path::new("."),
            "head -c 200000 /dev/zero >&2; printf ready; read -r line",
        )?;
        let deadline = Instant::now() + Duration::from_secs(3);
        let mut count = 0;
        let mut stdout = String::new();
        while stdout != "ready" || count < 200000 {
            assert!(Instant::now() < deadline);
            let out = manager.write_stdin(id, "")?;
            count += out.stderr.len();
            stdout += &out.stdout;
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(count, 200000);
        Ok(())
    }

    #[test]
    fn preserves_partial_characters_and_marks_overflow() {
        let mut stream = Stream::default();
        let bytes = "你".as_bytes();
        stream.append(&bytes[..2]);
        assert_eq!(stream.take(), "");
        stream.append(&bytes[2..]);
        assert_eq!(stream.take(), "你");
        stream.append(&vec![b'a'; Stream::LIMIT + 1]);
        assert_eq!(
            stream.take(),
            format!("… [截断]\n{}", "a".repeat(Stream::LIMIT))
        );
        assert_eq!(stream.take(), "");
    }
}
