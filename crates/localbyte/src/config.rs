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
    #[serde(default)]
    pub state_dir: Option<String>,
    #[serde(default)]
    pub discovery_interfaces: Vec<String>,
}
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Environment {
    pub id: String,
    #[serde(default)]
    pub project: String,
    #[serde(default)]
    pub compose_file: String,
    #[serde(default)]
    pub project_name: String,
    pub service: String,
    pub models_host_path: String,
    pub models_container_path: String,
    pub model: String,
    pub version: String,
    pub versions: Vec<Version>,
    pub health_url: String,
    pub inference_port: u16,
    #[serde(default = "startup_default")]
    pub startup_timeout_secs: u64,
    #[serde(default = "stop_default")]
    pub stop_timeout_secs: u64,
}
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Version {
    pub id: String,
    pub executable: String,
    pub working_directory: String,
    pub args: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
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
pub(crate) fn identifier(s: &str) -> bool {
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
        if let Some(state_dir) = &self.node.state_dir
            && !absolute(state_dir)
        {
            return Err("node.state_dir must be an absolute normalized path".into());
        }
        let mut seen_ifaces = std::collections::BTreeSet::new();
        for iface in &self.node.discovery_interfaces {
            let valid_chars = !iface.is_empty()
                && iface.len() <= 15
                && iface
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b));
            let forbidden = iface == "lo"
                || [
                    "docker",
                    "br-",
                    "veth",
                    "tailscale",
                    "wg",
                    "tun",
                    "tap",
                    "utun",
                ]
                .iter()
                .any(|prefix| iface.starts_with(prefix));
            if !valid_chars || forbidden || !seen_ifaces.insert(iface) {
                return Err(format!("invalid or forbidden discovery interface: {iface}"));
            }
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
        let mut ids = std::collections::BTreeSet::new();
        if e.versions.is_empty() {
            return Err("at least one version required".into());
        }
        for v in &e.versions {
            if !identifier(&v.id)
                || !ids.insert(&v.id)
                || !absolute(&v.executable)
                || !absolute(&v.working_directory)
            {
                return Err("invalid/duplicate version or non-absolute executable/cwd".into());
            }
            if v.args.iter().any(|a| {
                a.contains('\0')
                    || a == "-m"
                    || a.starts_with("-m=")
                    || a.starts_with("--model")
                    || (a.starts_with("-m") && !a.starts_with("--"))
            }) {
                return Err("model flags are reserved; configure model instead".into());
            }
            if v.env.iter().any(|(k, v)| {
                k == LAUNCH_ID || k.is_empty() || k.contains(['=', '\0']) || v.contains('\0')
            }) {
                return Err("invalid environment".into());
            }
            e.launch_selection(&v.id, &crate::models::model_id(&e.model))?;
        }
        e.launch()?;
        if !Path::new(&e.compose_file).is_file() || !Path::new(&self.runner_binary).is_file() {
            return Err("Compose file/runner binary missing".into());
        }
        // Identity checks compare canonical paths, so aliases cannot create a second project.
        Ok(())
    }
}
impl Environment {
    pub fn launch(&self) -> Result<localbyte_protocol::Launch, String> {
        self.launch_selection(&self.version, &crate::models::model_id(&self.model))
    }
    pub fn launch_selection(
        &self,
        version: &str,
        model_id: &str,
    ) -> Result<localbyte_protocol::Launch, String> {
        let v = self
            .versions
            .iter()
            .find(|v| v.id == version)
            .ok_or("unknown configured version")?;
        let model = crate::models::inventory(self)?
            .into_iter()
            .find(|m| m.id == model_id)
            .ok_or("unknown/unavailable model")?;
        let model_path = Path::new(&self.models_container_path)
            .join(&model.path)
            .to_string_lossy()
            .into_owned();
        let mut args = v.args.clone();
        args.extend(["--model".into(), model_path]);
        let launch = localbyte_protocol::Launch {
            executable: v.executable.clone(),
            args,
            env: v.env.clone(),
            cwd: v.working_directory.clone(),
            version: version.into(),
            model: model.id,
        };
        // Reserve room for the daemon's launch nonce within the runner's 8 KiB limit.
        if serde_json::to_vec(&launch)
            .map_err(|e| e.to_string())?
            .len()
            > 8064
        {
            return Err("launch exceeds runner limit".into());
        }
        Ok(launch)
    }
}
