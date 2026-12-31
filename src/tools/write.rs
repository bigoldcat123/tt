use super::{Call, PATH_FIELD, Tool, files};
use anyhow::Result;

pub(super) const TOOL: Tool = Tool {
    name: "write",
    description: "Create or replace a UTF-8 file, including parent directories.",
    fields: &[PATH_FIELD, ("content", "string", "Complete new content")],
    requires_approval: true,
    run,
};

fn run(call: &Call<'_>) -> Result<String> {
    let path = call.path()?;
    files::save(&path, call.field("content")?)
}
