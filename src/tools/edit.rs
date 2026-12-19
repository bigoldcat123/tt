use super::{Call, PATH_FIELD, Tool, files};
use crate::workspace::checked;
use anyhow::{Result, ensure};

pub(super) const TOOL: Tool = Tool {
    name: "edit",
    description: "Replace exactly one occurrence in a UTF-8 file.",
    fields: &[
        PATH_FIELD,
        ("old", "Unique literal text"),
        ("new", "Replacement"),
    ],
    requires_approval: true,
    run,
};

fn run(call: &Call<'_>) -> Result<String> {
    let path = checked(call.root, call.field("path")?, false)?;
    let old = call.field("old")?;
    let text = files::load(&path)?;
    ensure!(
        !old.is_empty() && text.matches(old).count() == 1,
        "原文必须恰好匹配一次"
    );
    let updated = text.replacen(old, call.field("new")?, 1);
    files::save(&path, &updated)
}
