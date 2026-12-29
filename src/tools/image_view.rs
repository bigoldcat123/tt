use super::{Call, PATH_FIELD, Tool};
use crate::images;
use anyhow::Result;

pub(super) const TOOL: Tool = Tool {
    name: "image_view",
    description: "View an image (PNG, JPEG, WebP or static GIF, up to 16 MiB).",
    fields: &[PATH_FIELD],
    requires_approval: false,
    run,
};

fn run(call: &Call<'_>) -> Result<String> {
    let path = call.path()?;
    images::data_url(&path)
}
