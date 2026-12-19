use super::{Call, PATH_FIELD, Tool, files};
use crate::workspace::checked;
use anyhow::Result;

pub(super) const TOOL: Tool = Tool {
    name: "write",
    description: "Create or replace a UTF-8 file, including parent directories.",
    fields: &[PATH_FIELD, ("content", "Complete new content")],
    requires_approval: true,
    run,
};

fn run(call: &Call<'_>) -> Result<String> {
    let path = checked(call.root, call.field("path")?, true)?;
    files::save(&path, call.field("content")?)
}
