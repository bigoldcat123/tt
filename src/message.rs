use serde::{Deserialize, Serialize};
use std::borrow::Cow;

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Part {
    Text { text: String },
    Image { path: String },
}

#[derive(Serialize, Deserialize, Debug, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    User,
    Assistant,
    Tool,
    Todo,
    Notice,
}

#[derive(Serialize, Deserialize, Debug)]
pub struct Entry {
    pub kind: Kind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn: Option<u64>,
    #[serde(flatten)]
    pub body: Body,
}

#[derive(Serialize, Deserialize, Debug)]
#[serde(rename_all = "snake_case")]
pub enum Body {
    Text(String),
    Content(Vec<Part>),
}

impl Entry {
    pub fn display(&self) -> Cow<'_, str> {
        match &self.body {
            Body::Text(text) => Cow::Borrowed(text),
            Body::Content(parts) => {
                let mut index = 0;
                let mut text = String::new();
                for part in parts {
                    match part {
                        Part::Text { text: s } => text.push_str(s),
                        Part::Image { .. } => {
                            index += 1;
                            text.push_str(&format!("[Image #{index}]"));
                        }
                    }
                }
                Cow::Owned(text)
            }
        }
    }

    pub fn size(&self) -> usize {
        match &self.body {
            Body::Text(s) => s.len(),
            Body::Content(parts) => parts
                .iter()
                .map(|p| match p {
                    Part::Text { text } => text.len(),
                    Part::Image { path } => path.len() + 32,
                })
                .sum(),
        }
    }
}
