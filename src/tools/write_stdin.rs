use super::{Call, Tool};
use crate::background::SESSIONS;
use anyhow::{Context, Result, ensure};
use std::sync::atomic::Ordering;

pub(super) const TOOL: Tool = Tool {
    name: "write_stdin",
    description: "Send input to a background shell session and return unread stdout and stderr. Poll again for delayed output.",
    fields: &[
        (
            "session_id",
            "integer",
            "Session ID returned by shell with background=true.",
        ),
        (
            "input",
            "string",
            "Text to write verbatim, including any desired newline. Pass an empty string to read without writing.",
        ),
    ],
    requires_approval: true,
    run,
};

fn run(call: &Call<'_>) -> Result<String> {
    let id = call.args["session_id"]
        .as_u64()
        .context("必须提供非负整数参数 session_id")?;
    let input = call.field("input")?;
    let mut sessions = SESSIONS.lock().unwrap();
    ensure!(!call.stop.load(Ordering::Relaxed), "已取消");
    let output = sessions.write_stdin(id, input)?;
    Ok(format!(
        "stdout:\n{}\nstderr:\n{}",
        output.stdout, output.stderr
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::execute;
    use serde_json::json;
    use std::{
        thread,
        time::{Duration, Instant},
    };

    #[test]
    fn poll_then_write_to_background_shell() -> Result<()> {
        let root = tempfile::tempdir()?;
        let stop = false.into();
        let args = json!({
            "command": "printf ready; read -r line && printf '%s' \"$line\" >&2",
            "description": "测试后台读写",
            "background": true
        });
        let id: u64 = execute(root.path(), "shell", &args, &stop, None)?.parse()?;
        let send = |input: &str| {
            execute(
                root.path(),
                "write_stdin",
                &json!({"session_id": id, "input": input}),
                &stop,
                None,
            )
        };
        let deadline = Instant::now() + Duration::from_secs(3);
        let empty = "stdout:\n\nstderr:\n";
        let read_response = |input: &str| -> Result<String> {
            let mut output = send(input)?;
            while output == empty {
                assert!(Instant::now() < deadline);
                thread::sleep(Duration::from_millis(5));
                output = send("")?;
            }
            Ok(output)
        };
        assert_eq!(read_response("")?, "stdout:\nready\nstderr:\n");
        assert_eq!(send("")?, empty);
        assert_eq!(read_response("hello\n")?, "stdout:\n\nstderr:\nhello");
        Ok(())
    }
}
