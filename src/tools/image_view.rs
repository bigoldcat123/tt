use super::{Call, PATH_FIELD, Tool};
use crate::{images, workspace};
use anyhow::Result;

pub(super) const TOOL: Tool = Tool {
    name: "image_view",
    description: "View a workspace image (PNG, JPEG, WebP or static GIF, up to 16 MiB).",
    fields: &[PATH_FIELD],
    requires_approval: false,
    run,
};

fn run(call: &Call<'_>) -> Result<String> {
    let path = workspace::checked(call.root, call.field("path")?, false)?;
    images::data_url(&path)
}
