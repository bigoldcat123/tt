use super::{Call, LIMIT, Tool, files};
use crate::text::clip;
use anyhow::Result;
use regex_lite::Regex;

pub(super) const TOOL: Tool = Tool {
    name: "grep",
    description: "Search UTF-8 files up to 2 MiB with regex. Same exclusions as glob.",
    fields: &[("pattern", "string", "Regular expression")],
    requires_approval: false,
    run,
};

fn run(call: &Call<'_>) -> Result<String> {
    let re = Regex::new(call.field("pattern")?)?;
    files::search(call, |file, path, out| {
        let Ok(s) = files::load(file) else {
            return;
        };
        if s.contains('\0') {
            return;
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
    })
}
