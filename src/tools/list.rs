use super::{Call, LIMIT, PATH_FIELD, Tool};
use crate::{text::clip, workspace::checked};
use anyhow::Result;
use std::fs;

pub(super) const TOOL: Tool = Tool {
    name: "list",
    description: "List directory entries. Use . for root.",
    fields: &[PATH_FIELD],
    requires_approval: false,
    run,
};

fn run(call: &Call<'_>) -> Result<String> {
    let mut result = String::new();
    for entry in fs::read_dir(checked(call.root, call.field("path")?, false)?)? {
        let entry = entry?;
        if entry.file_name() == ".tt" {
            continue;
        }
        result.push_str(&entry.file_name().to_string_lossy());
        if entry.file_type()?.is_dir() {
            result.push('/');
        }
        result.push('\n');
        if result.len() >= LIMIT {
            break;
        }
    }
    Ok(clip(&result, LIMIT))
}
