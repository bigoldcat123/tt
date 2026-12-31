use super::{Call, Tool, files};
use anyhow::Result;
use glob::{MatchOptions, Pattern};

pub(super) const TOOL: Tool = Tool {
    name: "glob",
    description: "Find files by path pattern. Skips .tt, .git, target and node_modules.",
    fields: &[("pattern", "string", "Glob e.g. **/*.rs")],
    requires_approval: false,
    run,
};

fn run(call: &Call<'_>) -> Result<String> {
    let pattern = Pattern::new(call.field("pattern")?)?;
    let opts = MatchOptions {
        require_literal_separator: true,
        ..MatchOptions::new()
    };
    files::search(call, |_, path, out| {
        if pattern.matches_path_with(path, opts) {
            out.push_str(&format!("{}\n", path.display()));
        }
    })
}
