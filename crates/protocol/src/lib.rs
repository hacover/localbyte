use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const VERSION: u32 = 1;
pub const MAX_FRAME: usize = 65536;
pub const MAX_DIAGNOSTICS: usize = 8192;

#[derive(Debug, Deserialize, Serialize)]
pub struct Request {
    pub protocol: u32,
    #[serde(flatten)]
    pub command: Command,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum Command {
    Status,
    Start { launch: Launch },
    Stop { timeout_ms: u64 },
    Shutdown { timeout_ms: u64 },
}

#[derive(Debug, Deserialize, Serialize, Clone)]
#[serde(deny_unknown_fields)]
pub struct Launch {
    pub executable: String,
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
    pub cwd: String,
    pub version: String,
    pub model: String,
}

#[derive(Debug, Deserialize, Serialize, Clone)]
pub struct Status {
    pub state: String,
    pub generation: u64,
    pub pid: Option<u32>,
    pub launch: Option<Launch>,
    pub exit_code: Option<i32>,
    pub exit_signal: Option<i32>,
    pub error: Option<String>,
    pub escalated: bool,
    pub diagnostics: String,
}

impl Default for Status {
    fn default() -> Self {
        Self {
            state: "stopped".into(),
            generation: 0,
            pid: None,
            launch: None,
            exit_code: None,
            exit_signal: None,
            error: None,
            escalated: false,
            diagnostics: String::new(),
        }
    }
}

#[derive(Debug, Deserialize, Serialize)]
pub struct Response {
    pub protocol: u32,
    pub ok: bool,
    pub error: Option<String>,
    pub status: Option<Status>,
}
