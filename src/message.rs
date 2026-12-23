use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, Debug, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    User,
    Assistant,
    Summary,
    Reasoning,
    #[serde(alias = "todo")]
    Tool,
    Notice,
}

#[derive(Serialize, Deserialize, Debug)]
pub struct Entry {
    pub kind: Kind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub elapsed_secs: Option<u64>,
    pub text: String,
}
