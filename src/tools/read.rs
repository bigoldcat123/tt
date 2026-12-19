use super::{Call, LIMIT, PATH_FIELD, Tool, files};
use crate::{text::clip, workspace::checked};
use anyhow::Result;

pub(super) const TOOL: Tool = Tool {
    name: "read",
    description: "Read UTF-8 file from a 1-based line number, up to 16 KiB.",
    fields: &[
        PATH_FIELD,
        ("line", "Starting line as decimal string, normally 1"),
    ],
    requires_approval: false,
    run,
};

fn run(call: &Call<'_>) -> Result<String> {
    let text = files::load(&checked(call.root, call.field("path")?, false)?)?;
    let line = call.args["line"]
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
