//! Bounded CLI adapter. Every invocation uses argv, never shell interpolation.
use crate::config::Config;
use localbyte_protocol::{Command as Rpc, Request, Response, Status, VERSION};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    io::{Read, Write},
    path::Path,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

pub trait Backend: Send + Sync {
    fn container(&self, start: bool) -> Result<Container, String>;
    fn connect(&self, c: &Container, install: bool) -> Result<(), String>;
    fn request(&self, c: &Container, command: Rpc) -> Result<Status, String>;
    fn preflight(&self, c: &Container, launch: &localbyte_protocol::Launch) -> Result<(), String>;
    fn healthy(&self) -> bool;
    fn compose_control(&self, _service: Option<&str>, _start: bool) -> Result<(), String> {
        Err("Compose controls unavailable for this backend".into())
    }
}
#[derive(Clone, Debug)]
pub struct Container {
    pub id: String,
    pub running: bool,
}
pub struct Docker {
    config: Config,
    binary: String,
    client: reqwest::blocking::Client,
}
const STATE: &str = "/tmp/localbyte/state";
const LABEL: &str = "com.docker.compose.";

pub fn run(
    program: &str,
    args: &[&str],
    input: Option<&[u8]>,
    seconds: u64,
) -> Result<String, String> {
    run_checked(program, args, input, seconds, false)
}
fn run_checked(
    program: &str,
    args: &[&str],
    input: Option<&[u8]>,
    seconds: u64,
    allow_rejection: bool,
) -> Result<String, String> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("{program}: {e}"))?;
    let stdout = child.stdout.take().unwrap();
    let stderr = child.stderr.take().unwrap();
    fn capture(r: impl Read) -> Vec<u8> {
        let mut b = Vec::new();
        let _ = r.take(1024 * 1024).read_to_end(&mut b);
        b
    }
    let out = thread::spawn(move || capture(stdout));
    let err = thread::spawn(move || capture(stderr));
    let writer = input.map(|data| {
        let data = data.to_vec();
        let mut stdin = child.stdin.take().unwrap();
        thread::spawn(move || {
            let _ = stdin.write_all(&data);
        })
    });
    let deadline = Instant::now() + Duration::from_secs(seconds);
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break Ok(s),
            Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(20)),
            other => {
                let _ = child.kill();
                let _ = child.wait();
                break Err(format!(
                    "{program} timed out or wait failed: {other:?}; outcome may be unknown"
                ));
            }
        }
    };
    let output = out.join().unwrap_or_default();
    let errors = err.join().unwrap_or_default();
    if let Some(writer) = writer {
        let _ = writer.join();
    }
    let status = status?;
    if !status.success() && !(allow_rejection && status.code() == Some(2)) {
        return Err(format!(
            "{program} failed ({status}): {}{}",
            String::from_utf8_lossy(&errors),
            String::from_utf8_lossy(&output)
        ));
    }
    String::from_utf8(output).map_err(|e| e.to_string())
}
fn compose(args: &[&str]) -> Result<String, String> {
    // Support both official Compose installation forms, but never retry a mutation.
    let (program, prefix) = if run("docker", &["compose", "version", "--short"], None, 10).is_ok() {
        ("docker", vec!["compose"])
    } else {
        let version = run("docker-compose", &["version", "--short"], None, 10)?;
        let major = version
            .trim()
            .trim_start_matches('v')
            .split('.')
            .next()
            .and_then(|v| v.parse::<u32>().ok())
            .ok_or("unrecognized Compose version")?;
        if major < 2 {
            return Err("Compose v2+ required".into());
        }
        ("docker-compose", vec![])
    };
    let mut argv = prefix;
    argv.extend_from_slice(args);
    run(program, &argv, None, 90)
}
#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Inspect {
    id: String,
    state: InspectState,
    config: InspectConfig,
    mounts: Vec<Mount>,
    host_config: HostConfig,
    image: String,
}
#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct InspectState {
    running: bool,
    paused: bool,
    restarting: bool,
}
#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct InspectConfig {
    labels: BTreeMap<String, String>,
}
#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct HostConfig {
    network_mode: String,
    pid_mode: String,
    port_bindings: BTreeMap<String, Option<Vec<PortBinding>>>,
}
#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct PortBinding {
    host_ip: String,
    host_port: String,
}
#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Mount {
    source: String,
    destination: String,
}
impl Docker {
    pub fn new(config: Config) -> Result<Self, String> {
        let bytes = std::fs::read(&config.runner_binary).map_err(|e| e.to_string())?;
        let hash = format!("{:x}", Sha256::digest(&bytes));
        let client = reqwest::blocking::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(2))
            .build()
            .map_err(|e| e.to_string())?;
        Ok(Self {
            config,
            binary: format!("/tmp/localbyte/runner-{hash}"),
            client,
        })
    }
    fn exec(&self, c: &Container, args: &[&str]) -> Result<String, String> {
        let mut a = vec!["exec", &c.id];
        a.extend_from_slice(args);
        run("docker", &a, None, 40)
    }
    fn inspect(&self) -> Result<Inspect, String> {
        let e = &self.config.environment;
        let ids = run(
            "docker",
            &[
                "ps",
                "-aq",
                "--no-trunc",
                "--filter",
                &format!("label={LABEL}project={}", e.project_name),
                "--filter",
                &format!("label={LABEL}service={}", e.service),
            ],
            None,
            15,
        )?;
        let ids: Vec<_> = ids.split_whitespace().collect();
        // Do not create a missing project: without existing labels its identity is unverified.
        if ids.is_empty() {
            return Err(format!(
                "container missing for Compose project {} service {}; create the configured deployment and required external infrastructure manually",
                e.project_name, e.service
            ));
        }
        if ids.len() != 1 {
            return Err(format!(
                "expected exactly one existing Compose service container, found {}; refusing project creation/replicas",
                ids.len()
            ));
        }
        let json = run("docker", &["inspect", ids[0]], None, 15)?;
        let mut values: Vec<Inspect> = serde_json::from_str(&json).map_err(|e| e.to_string())?;
        if values.len() != 1 {
            return Err("unexpected container inspect result".into());
        }
        let i = values.pop().ok_or("empty inspect")?;
        if i.id != ids[0] {
            return Err("container inspect ID mismatch".into());
        }
        validate_identity(&self.config, &i)?;
        Ok(i)
    }
    fn socket(&self, c: &Container) -> bool {
        self.exec(c, &["test", "-S", &format!("{STATE}/runner.sock")])
            .is_ok()
    }
    fn private_dir(&self, c: &Container, path: &str) -> Result<(), String> {
        self.exec(c, &["mkdir", "-p", "-m", "700", path])?;
        let uid = self.exec(c, &["id", "-u"])?;
        let stat = self.exec(c, &["stat", "-c", "%a:%u:%F", path])?;
        if stat.trim() != format!("700:{}:directory", uid.trim()) {
            return Err(format!("unsafe helper directory: {path}"));
        }
        Ok(())
    }
}
fn validate_identity(config: &Config, i: &Inspect) -> Result<(), String> {
    let e = &config.environment;
    let labels = &i.config.labels;
    for (key, expected) in [("project", &e.project_name), ("service", &e.service)] {
        if labels.get(&format!("{LABEL}{key}")) != Some(expected) {
            return Err(format!("Compose {key} mismatch"));
        }
    }
    let canonical = |p: &str| std::fs::canonicalize(p).map_err(|err| err.to_string());
    let files = labels
        .get(&format!("{LABEL}project.config_files"))
        .ok_or("missing Compose config_files label")?;
    if files.contains(',') || canonical(files)? != canonical(&e.compose_file)? {
        return Err("Compose file identity mismatch (multiple files unsupported)".into());
    }
    let dir = labels
        .get(&format!("{LABEL}project.working_dir"))
        .ok_or("missing Compose working_dir label")?;
    if canonical(dir)?
        != canonical(
            Path::new(&e.compose_file)
                .parent()
                .unwrap()
                .to_str()
                .ok_or("non UTF-8 path")?,
        )?
    {
        return Err("Compose working directory mismatch".into());
    }
    validate_container_safety(config, i)
}
fn validate_container_safety(config: &Config, i: &Inspect) -> Result<(), String> {
    let e = &config.environment;
    let canonical = |p: &str| std::fs::canonicalize(p).map_err(|err| err.to_string());
    if i.host_config.network_mode == "host"
        || !i.host_config.pid_mode.is_empty()
        || i.mounts.iter().any(|m| {
            m.destination == "/" || m.destination == "/tmp" || m.destination.starts_with("/tmp/")
        })
    {
        return Err("requires private /tmp, network and PID namespace".into());
    }
    let bindings = i
        .host_config
        .port_bindings
        .get(&format!("{}/tcp", e.inference_port))
        .and_then(Option::as_ref)
        .ok_or("inference port is not published")?;
    if !bindings.iter().any(|b| {
        b.host_port == e.inference_port.to_string()
            && matches!(b.host_ip.as_str(), "" | "0.0.0.0" | "127.0.0.1")
    }) {
        return Err("published health port does not match configured inference port".into());
    }
    let root = canonical(&e.models_host_path)?;
    if !i.mounts.iter().any(|m| {
        m.destination == e.models_container_path
            && canonical(&m.source).ok().as_ref() == Some(&root)
    }) {
        return Err("model bind mount mismatch".into());
    }
    Ok(())
}
impl Backend for Docker {
    fn container(&self, start: bool) -> Result<Container, String> {
        let mut i = self.inspect()?;
        if i.state.paused || i.state.restarting {
            return Err("container paused/restarting".into());
        }
        if start && !i.state.running {
            let e = &self.config.environment;
            let dir = Path::new(&e.compose_file)
                .parent()
                .unwrap()
                .to_str()
                .ok_or("non UTF-8 directory")?;
            // --no-recreate and --no-deps preserve all existing containers and avoid collateral starts.
            compose(&[
                "--project-directory",
                dir,
                "-f",
                &e.compose_file,
                "-p",
                &e.project_name,
                "up",
                "-d",
                "--no-recreate",
                "--no-build",
                "--no-deps",
                &e.service,
            ])?;
            let previous = i.id;
            i = self.inspect()?;
            if i.id != previous {
                return Err("container changed during start; ownership invalidated".into());
            }
            if !i.state.running {
                return Err("Compose did not start container".into());
            }
        }
        // Verify ELF platform and absence of dynamic interpreter before any helper install.
        let arch = run(
            "docker",
            &[
                "image",
                "inspect",
                &i.image,
                "--format",
                "{{.Architecture}}",
            ],
            None,
            15,
        )?;
        validate_elf(
            &std::fs::read(&self.config.runner_binary).map_err(|e| e.to_string())?,
            arch.trim(),
        )?;
        Ok(Container {
            id: i.id,
            running: i.state.running,
        })
    }
    fn connect(&self, c: &Container, install: bool) -> Result<(), String> {
        if !c.running {
            return Err("container stopped".into());
        }
        if !self.socket(c) && !install {
            return Err(
                "runner unavailable; ownership unknown (start may initialize an idle helper)"
                    .into(),
            );
        }
        self.private_dir(c, "/tmp/localbyte")?;
        self.private_dir(c, STATE)?;
        let expected = self.binary.rsplit_once('-').unwrap().1;
        if self.exec(c, &["test", "-e", &self.binary]).is_err() {
            run(
                "docker",
                &[
                    "cp",
                    &self.config.runner_binary,
                    &format!("{}:{}", c.id, self.binary),
                ],
                None,
                30,
            )?;
            self.exec(c, &["chmod", "700", &self.binary])?;
        }
        let sum = self.exec(c, &["sha256sum", &self.binary])?;
        if sum.split_whitespace().next() != Some(expected) {
            return Err("runner binary hash mismatch".into());
        }
        if self.socket(c) {
            match self.request(c, Rpc::Status) {
                Ok(_) => return Ok(()),
                Err(error) if !install => return Err(error),
                Err(_) => {}
            }
        }
        if !install {
            return Err("runner unavailable; ownership unknown".into());
        }
        // A stopped/restarted container can retain a stale socket. Only the runner's
        // fixed lock + uncertainty marker may authorize its replacement. Never unlink
        // paths here and never replay a workload mutation. A live helper keeps its lock.
        run(
            "docker",
            &["exec", "-d", &c.id, &self.binary, "daemon", STATE],
            None,
            15,
        )?;
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if self.socket(c) && self.request(c, Rpc::Status).is_ok() {
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err("runner failed to initialize; inspect singleton/ownership marker, never delete it to retry".into());
            }
            thread::sleep(Duration::from_millis(100));
        }
    }
    fn request(&self, c: &Container, command: Rpc) -> Result<Status, String> {
        let read_only = matches!(command, Rpc::Status);
        let timeout = if read_only {
            5
        } else if matches!(command, Rpc::Start { .. }) {
            10
        } else {
            40
        };
        let data = serde_json::to_string(&Request {
            protocol: VERSION,
            command,
        })
        .map_err(|e| e.to_string())?
            + "\n";
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            // Client exit 2 carries a structured rejection, not an uncertain transport outcome.
            let raw = run_checked(
                "docker",
                &["exec", "-i", &c.id, &self.binary, "client", STATE],
                Some(data.as_bytes()),
                timeout,
                true,
            );
            let raw = raw?;
            let r: Response =
                serde_json::from_str(&raw).map_err(|e| format!("invalid runner response: {e}"))?;
            if r.protocol != VERSION {
                return Err("runner protocol mismatch".into());
            }
            if !r.ok {
                let error = r.error.unwrap_or("runner rejected request".into());
                if read_only && error == "busy" && Instant::now() < deadline {
                    thread::sleep(Duration::from_millis(50));
                    continue;
                }
                return Err(format!("runner rejected: {error}"));
            }
            return r.status.ok_or("missing runner status".into());
        }
    }
    fn preflight(&self, c: &Container, launch: &localbyte_protocol::Launch) -> Result<(), String> {
        let e = &self.config.environment;
        let expected = e.launch_selection(&launch.version, &launch.model)?;
        self.exec(c, &["test", "-x", &expected.executable])?;
        self.exec(c, &["test", "-d", &expected.cwd])?;
        let model = crate::models::inventory(e)?
            .into_iter()
            .find(|m| m.id == launch.model)
            .ok_or("model unavailable")?;
        for file in model.files {
            crate::models::checked_file(e, &file)?;
            let path = Path::new(&e.models_container_path)
                .join(file)
                .to_string_lossy()
                .into_owned();
            self.exec(c, &["test", "-r", &path])?;
            self.exec(c, &["test", "-s", &path])?;
            if self.exec(c, &["readlink", "-f", &path])?.trim() != path {
                return Err("container model symlink alias/escape".into());
            }
        }
        let ps = self.exec(c, &["ps", "-eo", "comm="])?;
        if ps.lines().any(|l| l.trim().starts_with("llama-server")) {
            return Err("unmanaged llama-server present; refusing launch".into());
        }
        for path in ["/proc/net/tcp", "/proc/net/tcp6"] {
            let sockets = self.exec(c, &["cat", path])?;
            if listening(&sockets, e.inference_port) {
                return Err("inference port occupied; refusing launch".into());
            }
        }
        // Host GPU inference may belong to another container. Fail closed if observation is unavailable.
        let gpu = run(
            "nvidia-smi",
            &[
                "--query-compute-apps=pid,process_name,used_memory",
                "--format=csv,noheader",
            ],
            None,
            15,
        )?;
        if !gpu.trim().is_empty() {
            return Err(format!(
                "GPU compute workloads present; refusing launch: {gpu}"
            ));
        }
        Ok(())
    }
    fn compose_control(&self, service: Option<&str>, start: bool) -> Result<(), String> {
        let e = &self.config.environment;
        let dir = Path::new(&e.compose_file)
            .parent()
            .unwrap()
            .to_str()
            .ok_or("non UTF-8 directory")?;
        // Validate every existing project container, including services without a managed server.
        let identities = || -> Result<Vec<String>, String> {
            let raw = run(
                "docker",
                &[
                    "ps",
                    "-aq",
                    "--no-trunc",
                    "--filter",
                    &format!("label={LABEL}project={}", e.project_name),
                ],
                None,
                15,
            )?;
            let mut ids = vec![];
            for id in raw.split_whitespace() {
                let raw = run("docker", &["inspect", id], None, 15)?;
                let values: Vec<Inspect> = serde_json::from_str(&raw).map_err(|e| e.to_string())?;
                if values.len() != 1 {
                    return Err("unexpected project container inspect result".into());
                }
                let i = &values[0];
                if i.id != id || i.state.paused || i.state.restarting {
                    return Err("unexpected project container ID or paused/restarting state".into());
                }
                let labels = &i.config.labels;
                if labels
                    .get(&format!("{LABEL}service"))
                    .is_none_or(|s| !crate::config::identifier(s))
                {
                    return Err("missing/invalid Compose service identity".into());
                }
                if labels.get(&format!("{LABEL}project")) != Some(&e.project_name)
                    || labels
                        .get(&format!("{LABEL}oneoff"))
                        .is_some_and(|v| v.eq_ignore_ascii_case("true"))
                {
                    return Err("unexpected Compose project/oneoff identity".into());
                }
                let file = labels
                    .get(&format!("{LABEL}project.config_files"))
                    .ok_or("missing Compose file label")?;
                let working = labels
                    .get(&format!("{LABEL}project.working_dir"))
                    .ok_or("missing Compose working directory label")?;
                let canonical = |p: &str| {
                    std::fs::canonicalize(p)
                        .map_err(|error| format!("Compose identity path {p}: {error}"))
                };
                if canonical(file)? != canonical(&e.compose_file)?
                    || canonical(working)? != canonical(dir)?
                {
                    return Err("Compose project file/directory identity mismatch".into());
                }
                if service.is_none_or(|s| {
                    labels
                        .get(&format!("{LABEL}service"))
                        .is_some_and(|v| v == s)
                }) {
                    ids.push(i.id.clone());
                }
            }
            ids.sort();
            if ids.is_empty() {
                return Err(
                    "Compose containers missing; refusing unverified project creation".into(),
                );
            }
            Ok(ids)
        };
        let before = identities()?;
        let mut args = vec![
            "--project-directory",
            dir,
            "-f",
            &e.compose_file,
            "-p",
            &e.project_name,
        ];
        if start {
            args.extend(["up", "-d", "--no-recreate", "--no-build"]);
            if service.is_some() {
                args.push("--no-deps");
            }
        } else {
            args.push("stop");
        }
        if let Some(service) = service {
            args.push(service);
        }
        let result = compose(&args);
        // Even a failed/uncertain command is never replayed; compare identities where possible.
        let after = identities()?;
        if before != after {
            return Err("Compose container identity changed; ownership invalidated; refresh status, do not replay".into());
        }
        result.map(|_| ())
    }
    fn healthy(&self) -> bool {
        self.client
            .get(&self.config.environment.health_url)
            .send()
            .is_ok_and(|r| r.status().as_u16() == 200)
    }
}
pub fn listening(s: &str, port: u16) -> bool {
    s.lines().skip(1).any(|l| {
        let f: Vec<_> = l.split_whitespace().collect();
        f.len() > 3
            && f[3] == "0A"
            && f[1]
                .rsplit_once(':')
                .is_some_and(|(_, p)| u16::from_str_radix(p, 16) == Ok(port))
    })
}
pub(crate) fn validate_elf(b: &[u8], arch: &str) -> Result<(), String> {
    let invalid = || {
        "runner must be a matching static 64-bit little-endian Linux ELF (build musl)".to_owned()
    };
    if b.len() < 64 || &b[..4] != b"\x7fELF" || b[4] != 2 || b[5] != 1 {
        return Err(invalid());
    }
    let machine = u16::from_le_bytes([b[18], b[19]]);
    if !matches!((arch, machine), ("amd64", 62) | ("arm64", 183)) {
        return Err(invalid());
    }
    let offset = u64::from_le_bytes(b[32..40].try_into().unwrap()) as usize;
    let size = u16::from_le_bytes(b[54..56].try_into().unwrap()) as usize;
    let count = u16::from_le_bytes(b[56..58].try_into().unwrap()) as usize;
    if size < 56 || count == 0 {
        return Err(invalid());
    }
    for index in 0..count {
        let pos = index
            .checked_mul(size)
            .and_then(|v| offset.checked_add(v))
            .ok_or_else(invalid)?;
        let header = b
            .get(pos..pos.checked_add(size).ok_or_else(invalid)?)
            .ok_or_else(invalid)?;
        match u32::from_le_bytes(header[..4].try_into().unwrap()) {
            3 => return Err(invalid()), // PT_INTERP
            2 => {
                // Static PIE has PT_DYNAMIC, but must not depend on shared libraries.
                let offset = u64::from_le_bytes(header[8..16].try_into().unwrap()) as usize;
                let len = u64::from_le_bytes(header[32..40].try_into().unwrap()) as usize;
                let dynamic = b
                    .get(offset..offset.checked_add(len).ok_or_else(invalid)?)
                    .ok_or_else(invalid)?;
                if !len.is_multiple_of(16)
                    || dynamic
                        .as_chunks::<16>()
                        .0
                        .iter()
                        .any(|entry| u64::from_le_bytes(entry[..8].try_into().unwrap()) == 1)
                {
                    return Err(invalid()); // DT_NEEDED
                }
            }
            _ => {}
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn identity_rejects_mismatched_labels_shared_tmp_and_wrong_model_mount() {
        let d = tempfile::tempdir().unwrap();
        let compose = d.path().join("compose.yml");
        std::fs::write(&compose, "services: {}").unwrap();
        let mut c: Config = toml::from_str(include_str!("../tests/single.example.toml")).unwrap();
        c.environment.compose_file = compose.to_str().unwrap().into();
        c.environment.models_host_path = d.path().to_str().unwrap().into();
        let value = serde_json::json!({
            "Id": "existing-id", "Image": "image-id", "State": {"Running": true, "Paused": false, "Restarting": false},
            "Config": {"Labels": {
                "com.docker.compose.project": "llama-cpp",
                "com.docker.compose.service": "llama-svc-spark-env",
                "com.docker.compose.project.config_files": compose,
                "com.docker.compose.project.working_dir": d.path()
            }},
            "HostConfig": {"NetworkMode": "ollama_net", "PidMode": "", "PortBindings": {"8080/tcp": [{"HostIp": "", "HostPort": "8080"}]}},
            "Mounts": [{"Source": d.path(), "Destination": "/workspace/models"}]
        });
        let valid: Inspect = serde_json::from_value(value.clone()).unwrap();
        validate_identity(&c, &valid).unwrap();
        for (pointer, replacement) in [
            ("/Config/Labels/com.docker.compose.project", "other-project"),
            ("/Config/Labels/com.docker.compose.service", "other-service"),
            (
                "/Config/Labels/com.docker.compose.project.config_files",
                "/etc/passwd",
            ),
            ("/Config/Labels/com.docker.compose.project.working_dir", "/"),
            ("/HostConfig/NetworkMode", "host"),
            ("/HostConfig/PidMode", "host"),
            ("/HostConfig/PortBindings/8080~1tcp/0/HostPort", "9999"),
            ("/Mounts/0/Destination", "/elsewhere"),
        ] {
            let mut bad = value.clone();
            *bad.pointer_mut(pointer).unwrap() = replacement.into();
            assert!(
                validate_identity(&c, &serde_json::from_value(bad).unwrap()).is_err(),
                "{pointer}"
            );
        }
        for destination in ["/", "/tmp", "/tmp/localbyte-runner", "/tmp/localbyte"] {
            let mut bad = value.clone();
            bad["Mounts"]
                .as_array_mut()
                .unwrap()
                .push(serde_json::json!({"Source":"/tmp", "Destination":destination}));
            assert!(validate_identity(&c, &serde_json::from_value(bad).unwrap()).is_err());
        }
    }
    #[test]
    fn detects_ipv4_ipv6_listeners_but_not_established_connections() {
        let sockets = "header\n 0: 00000000:1F90 00000000:0000 0A rest\n";
        assert!(listening(sockets, 8080));
        assert!(!listening(sockets, 8081));
        assert!(!listening(&sockets.replace(" 0A ", " 01 "), 8080));
        assert!(listening(
            "header\n 0: 00000000000000000000000000000000:1F90 00000000000000000000000000000000:0000 0A rest",
            8080
        ));
    }
    #[test]
    fn elf_platform_and_interpreter_are_checked() {
        let mut elf = vec![0; 128];
        elf[..6].copy_from_slice(b"\x7fELF\x02\x01");
        elf[18..20].copy_from_slice(&62u16.to_le_bytes());
        elf[32..40].copy_from_slice(&64u64.to_le_bytes());
        elf[54..56].copy_from_slice(&56u16.to_le_bytes());
        elf[56..58].copy_from_slice(&1u16.to_le_bytes());
        assert!(validate_elf(&elf, "amd64").is_ok());
        assert!(validate_elf(&elf, "arm64").is_err());
        elf[64..68].copy_from_slice(&3u32.to_le_bytes());
        assert!(validate_elf(&elf, "amd64").is_err());
        elf[64..68].copy_from_slice(&2u32.to_le_bytes());
        elf[72..80].copy_from_slice(&112u64.to_le_bytes());
        elf[96..104].copy_from_slice(&16u64.to_le_bytes());
        assert!(validate_elf(&elf, "amd64").is_ok());
        elf[112..120].copy_from_slice(&1u64.to_le_bytes());
        assert!(validate_elf(&elf, "amd64").is_err());
        assert!(validate_elf(b"not ELF", "amd64").is_err());
    }
    #[test]
    fn command_timeout_and_structured_rejection_are_distinct() {
        assert!(
            run("/bin/sleep", &["2"], None, 0)
                .unwrap_err()
                .contains("timed out")
        );
        assert_eq!(
            run("/bin/printf", &["%s", "literal; no shell"], None, 1).unwrap(),
            "literal; no shell"
        );
        assert!(run("/bin/sh", &["-c", "printf rejected; exit 2"], None, 1).is_err());
        assert_eq!(
            run_checked("/bin/sh", &["-c", "printf rejected; exit 2"], None, 1, true).unwrap(),
            "rejected"
        );
    }
}
