use super::{Call, Tool};
use anyhow::{Result, ensure};

pub(super) const TOOL: Tool = Tool {
    name: "todo",
    description: "Replace this session's task list.",
    fields: &[("items", "Full Markdown checklist, empty to clear")],
    requires_approval: false,
    run,
};

fn run(call: &Call<'_>) -> Result<String> {
    let items = call.field("items")?;
    ensure!(items.len() <= 4096, "清单超过 4096 字节");
    Ok(items.into())
}
