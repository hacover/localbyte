use serde::Deserialize;
use std::{
    collections::BTreeMap,
    net::SocketAddr,
    path::{Component, Path},
};

pub const LAUNCH_ID: &str = "LOCALBYTE_LAUNCH_ID";

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub node: Node,
    pub environment: Environment,
    pub runner_binary: String,
}
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Node {
    pub name: String,
    pub listen: SocketAddr,
    /// Exact authorities (including port), not wildcard DNS names.
    pub allowed_hosts: Vec<String>,
}
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Environment {
    pub id: String,
    pub compose_file: String,
    pub project_name: String,
    pub service: String,
    pub models_host_path: String,
    pub models_container_path: String,
    pub model: String,
    pub version: String,
    pub executable: String,
    pub working_directory: String,
    pub args: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    pub health_url: String,
    pub inference_port: u16,
    #[serde(default = "startup_default")]
    pub startup_timeout_secs: u64,
    #[serde(default = "stop_default")]
    pub stop_timeout_secs: u64,
}
fn startup_default() -> u64 {
    300
}
fn stop_default() -> u64 {
    15
}
fn absolute(s: &str) -> bool {
    Path::new(s).is_absolute()
        && !s.contains('\0')
        && !Path::new(s)
            .components()
            .any(|c| matches!(c, Component::ParentDir))
}
fn identifier(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 128
        && !s.starts_with('-')
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
}
impl Config {
    pub fn load(path: &Path) -> Result<Self, String> {
        let c: Self = toml::from_str(&std::fs::read_to_string(path).map_err(|e| e.to_string())?)
            .map_err(|e| e.to_string())?;
        c.validate()?;
        Ok(c)
    }
    pub fn validate(&self) -> Result<(), String> {
        let e = &self.environment;
        if self.node.name.is_empty() || self.node.name.len() > 128 || self.node.listen.port() == 0 {
            return Err("invalid node name/listen".into());
        }
        if self.node.allowed_hosts.is_empty()
            || self.node.allowed_hosts.iter().any(|h| {
                h.parse::<axum::http::uri::Authority>().is_err()
                    || h.contains('@')
                    || h.contains('*')
                    || h.contains('/')
            })
        {
            return Err("allowed_hosts must contain exact HTTP authorities".into());
        }
        for id in [&e.id, &e.project_name, &e.service, &e.version] {
            if !identifier(id) {
                return Err(format!("invalid identifier: {id}"));
            }
        }
        for p in [
            &e.compose_file,
            &e.models_host_path,
            &e.models_container_path,
            &e.executable,
            &e.working_directory,
            &self.runner_binary,
        ] {
            if !absolute(p) {
                return Err(format!("expected absolute normalized path: {p}"));
            }
        }
        if !(1..=3600).contains(&e.startup_timeout_secs)
            || e.stop_timeout_secs > 30
            || e.inference_port == 0
        {
            return Err("timeout/port out of range".into());
        }
        let u = reqwest::Url::parse(&e.health_url).map_err(|_| "invalid health_url")?;
        if u.scheme() != "http"
            || u.host_str() != Some("127.0.0.1")
            || u.port_or_known_default() != Some(e.inference_port)
            || !u.username().is_empty()
            || u.password().is_some()
            || u.fragment().is_some()
            || u.query().is_some()
            || u.path() != "/health"
        {
            return Err("health_url must be http://127.0.0.1:inference_port/health".into());
        }
        if e.args.iter().any(|a| {
            a.contains('\0')
                || a == "-m"
                || a.starts_with("-m=")
                || a.starts_with("--model")
                || (a.starts_with("-m") && !a.starts_with("--"))
        }) {
            return Err("model flags are reserved; configure model instead".into());
        }
        if e.env.iter().any(|(k, v)| {
            k == LAUNCH_ID || k.is_empty() || k.contains(['=', '\0']) || v.contains('\0')
        }) {
            return Err("invalid environment".into());
        }
        let launch = e.launch()?;
        if serde_json::to_vec(&launch)
            .map_err(|e| e.to_string())?
            .len()
            > 8064
        {
            return Err("launch exceeds runner limit".into());
        }
        if !Path::new(&e.compose_file).is_file() || !Path::new(&self.runner_binary).is_file() {
            return Err("Compose file/runner binary missing".into());
        }
        // Identity checks compare canonical paths, so aliases cannot create a second project.
        Ok(())
    }
}
impl Environment {
    pub fn model_paths(&self) -> Result<(std::path::PathBuf, String), String> {
        let relative = Path::new(&self.model);
        if relative.as_os_str().is_empty()
            || relative
                .components()
                .any(|c| !matches!(c, Component::Normal(_)))
            || relative.extension().and_then(|s| s.to_str()) != Some("gguf")
        {
            return Err("model must be a relative .gguf path without traversal".into());
        }
        let root = std::fs::canonicalize(&self.models_host_path).map_err(|e| e.to_string())?;
        let file = std::fs::canonicalize(root.join(relative)).map_err(|e| e.to_string())?;
        if !file.starts_with(&root) || !file.is_file() {
            return Err("model escapes root or is not a file".into());
        }
        // Reject symlink aliases altogether: container and host must resolve the same file.
        if file != root.join(relative) {
            return Err("model symlink aliases are unsupported".into());
        }
        Ok((
            file,
            Path::new(&self.models_container_path)
                .join(relative)
                .to_string_lossy()
                .into_owned(),
        ))
    }
    pub fn launch(&self) -> Result<localbyte_protocol::Launch, String> {
        let (_, model) = self.model_paths()?;
        let mut args = self.args.clone();
        args.extend(["--model".into(), model]);
        Ok(localbyte_protocol::Launch {
            executable: self.executable.clone(),
            args,
            env: self.env.clone(),
            cwd: self.working_directory.clone(),
            version: self.version.clone(),
            model: self.model.clone(),
        })
    }
}
