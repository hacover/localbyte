//! Real HTTP daemon against isolated fake Docker/Compose/NVIDIA executables.
//! No real Docker or GPU command is reachable through this fixture's PATH.
use localbyte::config::Config;
use sha2::{Digest, Sha256};
use std::{
    io::{Read, Write},
    net::TcpListener,
    os::unix::fs::PermissionsExt,
    process::{Child, Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};
struct ChildGuard(Child);
impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
#[test]
fn daemon_with_fake_cli_starts_existing_service_installs_reconnects_and_stops_only_child() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::write(root.join("model.gguf"), b"fake").unwrap();
    std::fs::write(root.join("compose.yml"), b"services: {}").unwrap();
    // Minimal static ELF header; never executed, only inspected by the real adapter.
    let mut elf = vec![0; 128];
    elf[..6].copy_from_slice(b"\x7fELF\x02\x01");
    elf[18..20].copy_from_slice(&62u16.to_le_bytes());
    elf[32..40].copy_from_slice(&64u64.to_le_bytes());
    elf[54..56].copy_from_slice(&56u16.to_le_bytes());
    elf[56..58].copy_from_slice(&1u16.to_le_bytes());
    std::fs::write(root.join("runner"), &elf).unwrap();
    let hash = format!("{:x}", Sha256::digest(&elf));
    let health_listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let health_port = health_listener.local_addr().unwrap().port();
    health_listener.set_nonblocking(true).unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let stopped = stop.clone();
    let health = thread::spawn(move || {
        while !stopped.load(Ordering::SeqCst) {
            if let Ok((mut stream, _)) = health_listener.accept() {
                stream
                    .set_read_timeout(Some(Duration::from_secs(1)))
                    .unwrap();
                let mut b = [0; 4096];
                let _ = stream.read(&mut b);
                let _ = stream.write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}",
                );
            } else {
                thread::sleep(Duration::from_millis(5));
            }
        }
    });
    let listen = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listen.local_addr().unwrap();
    drop(listen);
    let mut config: Config = toml::from_str(include_str!("single.example.toml")).unwrap();
    config.node.listen = address;
    config.node.allowed_hosts = vec![address.to_string()];
    config.environment.compose_file = root.join("compose.yml").to_str().unwrap().into();
    config.environment.models_host_path = root.to_str().unwrap().into();
    config.environment.model = "model.gguf".into();
    config.environment.health_url = format!("http://127.0.0.1:{health_port}/health");
    config.environment.inference_port = health_port;
    config.runner_binary = root.join("runner").to_str().unwrap().into();
    // Config types are deserialize-only; rewrite the example's known fixture fields.
    let text = include_str!("single.example.toml")
        .replace("127.0.0.1:9140", &address.to_string())
        .replace("\"localhost:9140\"", &format!("\"{address}\""))
        .replace(
            "/ws/localbyte/target/x86_64-unknown-linux-musl/release/localbyte-runner",
            &config.runner_binary,
        )
        .replace(
            "/home/user/o/env/llama-cpp/docker-compose.yml",
            &config.environment.compose_file,
        )
        .replace(
            "/home/user/o/env/llama-cpp/models",
            &config.environment.models_host_path,
        )
        .replace("Spark-X2.6-4B-Q4_K_M.gguf", "model.gguf")
        .replace(
            "http://127.0.0.1:8080/health",
            &config.environment.health_url,
        )
        .replace(
            "inference_port = 8080",
            &format!("inference_port = {health_port}"),
        );
    std::fs::write(root.join("config.toml"), text).unwrap();
    config.validate().unwrap();
    std::fs::write(
        root.join("idle-response"),
        serde_json::to_string(&localbyte_protocol::Response {
            protocol: 1,
            ok: true,
            error: None,
            status: Some(localbyte_protocol::Status::default()),
        })
        .unwrap(),
    )
    .unwrap();
    let launch = config.environment.launch().unwrap();
    for (state, pid) in [("stopped", None), ("running", Some(77))] {
        let status = localbyte_protocol::Status {
            state: state.into(),
            pid,
            generation: 1,
            launch: Some(launch.clone()),
            ..Default::default()
        };
        let response = localbyte_protocol::Response {
            protocol: 1,
            ok: true,
            error: None,
            status: Some(status),
        };
        std::fs::write(
            root.join(format!("{state}-response")),
            serde_json::to_string(&response).unwrap(),
        )
        .unwrap();
    }
    for running in [false, true] {
        let inspect = serde_json::json!([{
            "Id":"existing-id", "Image":"existing-image", "State":{"Running":running,"Paused":false,"Restarting":false},
            "Config":{"Labels":{
                "com.docker.compose.project":"llama-cpp", "com.docker.compose.service":"llama-svc-spark-env",
                "com.docker.compose.project.config_files":root.join("compose.yml"), "com.docker.compose.project.working_dir":root
            }},
            "HostConfig":{"NetworkMode":"private", "PidMode":"", "PortBindings":{format!("{health_port}/tcp"):[{"HostIp":"", "HostPort":health_port.to_string()}]}},
            "Mounts":[{"Source":root,"Destination":"/workspace/models"}]
        }]);
        std::fs::write(
            root.join(if running {
                "running-inspect"
            } else {
                "stopped-inspect"
            }),
            inspect.to_string(),
        )
        .unwrap();
    }
    let script = format!(
        r##"#!/bin/sh
set -eu
cd '{}'
printf '%s\n' "$*" >> calls
case "$1" in
ps) if [ -e missing-container ]; then exit 0; elif [ -e replaced ]; then printf 'replacement-id\n'; else printf 'existing-id\n'; fi;;
inspect) if [ -e container-running ]; then /bin/cat running-inspect; else /bin/cat stopped-inspect; fi;;
image) printf 'amd64\n';;
compose)
 shift
 if [ "$1" = version ]; then printf '5.3.1\n'; else
  case " $* " in
   *' stop '*)
    if [ -e fail-stop ]; then printf 'simulated Compose stop failure\n' >&2; exit 1; fi
    /bin/rm -f container-running; : > dead-helper;;
   *' up '*)
    if [ -e missing-network ]; then printf 'network ollama_net declared as external, but could not be found\n' >&2; exit 1; fi
    : > container-running
    if [ -e recreate ]; then /bin/cp replacement-inspect running-inspect; : > replaced; fi;;
   *) exit 95;;
  esac
 fi;;
cp) : > installed;;
exec)
 shift
 mode=''
 if [ "$1" = -i ] || [ "$1" = -d ]; then mode="$1"; shift; fi
 [ "$1" = existing-id ]; shift
 case "$1" in
 test)
  case "$2" in -S) [ -e socket ];; -e) [ -e installed ];; -x|-d|-r|-s) exit 0;; *) exit 99;; esac;;
 readlink) printf '%s\n' "$3";;
 mkdir|chmod) exit 0;;
 id) printf '0\n';;
 stat) printf '700:0:directory\n';;
 sha256sum) printf '{}  helper\n';;
 ps) printf 'bash\n';;
 cat) printf 'header\n';;
 /tmp/localbyte/runner-*)
  if [ "$mode" = -d ]; then /bin/rm -f dead-helper; : > socket; exit 0; fi
  if [ -e dead-helper ]; then printf 'stale socket: connection refused\n' >&2; exit 1; fi
  read -r request
  printf '%s\n' "$request" >> requests
  case "$request" in
   *'"op":"start"'*) : > child-running; : > ever-started; /bin/cat running-response;;
   *'"op":"stop"'*) /bin/rm -f child-running; /bin/cat stopped-response;;
   *'"op":"status"'*) if [ -e child-running ]; then /bin/cat running-response; elif [ -e ever-started ]; then /bin/cat stopped-response; else /bin/cat idle-response; fi;;
   *) exit 98;;
  esac;;
 *) printf 'unexpected exec: %s\n' "$*" >&2; exit 97;;
 esac;;
*) exit 96;;
esac
"##,
        root.display(),
        hash
    );
    std::fs::write(root.join("docker"), script).unwrap();
    std::fs::write(root.join("nvidia-smi"), "#!/bin/sh\nexit 0\n").unwrap();
    for name in ["docker", "nvidia-smi"] {
        std::fs::set_permissions(root.join(name), std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    // Optional packaged-binary validation; every dependency remains fixture-isolated.
    let daemon_binary = std::env::var_os("LOCALBYTE_TEST_DAEMON")
        .unwrap_or_else(|| env!("CARGO_BIN_EXE_localbyte").into());
    let spawn_daemon = || {
        Command::new(&daemon_binary)
            .args(["--config", root.join("config.toml").to_str().unwrap()])
            .env("PATH", root)
            .env("XDG_STATE_HOME", root.join("state"))
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap()
    };
    let mut daemon = ChildGuard(spawn_daemon());
    let client = reqwest::blocking::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(3))
        .build()
        .unwrap();
    let base = format!("http://{address}/api/v1/local");
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if client.get(format!("{base}/snapshot")).send().is_ok() {
            break;
        }
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(20));
    }
    let startup_calls = std::fs::read_to_string(root.join("calls")).unwrap();
    assert!(
        !startup_calls
            .lines()
            .any(|line| line.starts_with("compose ")
                || line.starts_with("cp ")
                || line.starts_with("exec -d ")),
        "a fresh daemon must only observe, never restore containers/helpers/workloads"
    );
    assert!(!root.join("child-running").exists());
    for action in ["start", "stop"] {
        let response = client
            .post(format!("{base}/environments/llama-main/{action}"))
            .header("X-Localbyte-Request", "1")
            .header("Content-Type", "application/json")
            .body("{}")
            .send()
            .unwrap();
        assert_eq!(response.status().as_u16(), 202);
        let operation: serde_json::Value = serde_json::from_str(&response.text().unwrap()).unwrap();
        let id = operation["id"].as_str().unwrap();
        loop {
            let response = client
                .get(format!("{base}/operations/{id}"))
                .send()
                .unwrap();
            let op: serde_json::Value = serde_json::from_str(&response.text().unwrap()).unwrap();
            if op["state"] != "running" {
                assert_eq!(op["state"], "succeeded", "{op}");
                break;
            }
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(20));
        }
        if action == "start" {
            for signal in [libc::SIGINT, libc::SIGTERM] {
                let before: serde_json::Value = client
                    .get(format!("{base}/snapshot"))
                    .send()
                    .unwrap()
                    .json()
                    .unwrap();
                // Leave both an SSE connection and an incomplete HTTP request open.
                let mut sse = std::net::TcpStream::connect(address).unwrap();
                sse.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
                write!(
                    sse,
                    "GET /api/v1/events HTTP/1.1\r\nHost: {address}\r\n\r\n"
                )
                .unwrap();
                let mut headers = [0; 1024];
                assert!(sse.read(&mut headers).unwrap() > 0);
                let mut slow = std::net::TcpStream::connect(address).unwrap();
                slow.write_all(b"GET / HTTP/1.1\r\n").unwrap();
                let requests_before = std::fs::read_to_string(root.join("requests")).unwrap();
                let mutations = |text: &str| {
                    text.lines()
                        .filter(|l| !l.contains("\"op\":\"status\""))
                        .count()
                };
                let deadline = Instant::now() + Duration::from_secs(9);
                // SAFETY: this PID is our own guarded fake-daemon child, never a workload.
                assert_eq!(unsafe { libc::kill(daemon.0.id() as i32, signal) }, 0);
                loop {
                    if let Some(status) = daemon.0.try_wait().unwrap() {
                        assert!(status.success());
                        break;
                    }
                    assert!(
                        Instant::now() < deadline,
                        "shutdown exceeded bound with SSE/slow HTTP"
                    );
                    thread::sleep(Duration::from_millis(20));
                }
                assert!(
                    root.join("child-running").exists(),
                    "daemon exit must not stop inference"
                );
                daemon = ChildGuard(spawn_daemon());
                let deadline = Instant::now() + Duration::from_secs(10);
                let after: serde_json::Value = loop {
                    if let Ok(response) = client.get(format!("{base}/snapshot")).send()
                        && let Ok(snapshot) = response.json()
                    {
                        break snapshot;
                    }
                    assert!(Instant::now() < deadline);
                    thread::sleep(Duration::from_millis(20));
                };
                assert_eq!(before["node_id"], after["node_id"]);
                assert_ne!(before["boot_id"], after["boot_id"]);
                assert_eq!(after["environments"][0]["server"], "ready");
                assert_eq!(
                    before["environments"][0]["runner"],
                    after["environments"][0]["runner"]
                );
                let requests_after = std::fs::read_to_string(root.join("requests")).unwrap();
                assert_eq!(
                    mutations(&requests_before),
                    mutations(&requests_after),
                    "restart must not replay mutations"
                );
            }
        }
    }
    assert!(root.join("container-running").exists());
    assert!(!root.join("child-running").exists());
    let calls = std::fs::read_to_string(root.join("calls")).unwrap();
    assert!(calls.contains("up -d --no-recreate --no-build --no-deps llama-svc-spark-env"));
    assert_eq!(calls.lines().filter(|l| l.starts_with("cp ")).count(), 1);
    assert_eq!(
        calls
            .lines()
            .filter(|l| l.starts_with("exec -d existing-id /tmp/localbyte/runner-"))
            .count(),
        1
    );
    assert_eq!(
        calls
            .lines()
            .filter(|l| l.starts_with("compose ") && l.contains("up -d"))
            .count(),
        1
    );
    assert!(
        !calls
            .lines()
            .any(|l| l.starts_with("stop ") || l.contains(" down") || l.contains(" restart"))
    );
    // Exercise actual project/service HTTP routes and real CLI adapter, still fully isolated.
    let control = |target: &str, action: &str, expected: &str| {
        let response = client
            .post(format!("{base}/projects/llama-cpp{target}/{action}"))
            .header("X-Localbyte-Request", "1")
            .header("Content-Type", "application/json")
            .body("{}")
            .send()
            .unwrap();
        assert_eq!(response.status().as_u16(), 202);
        let op: serde_json::Value = serde_json::from_str(&response.text().unwrap()).unwrap();
        let id = op["id"].as_str().unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let response = client
                .get(format!("{base}/operations/{id}"))
                .send()
                .unwrap();
            let op: serde_json::Value = serde_json::from_str(&response.text().unwrap()).unwrap();
            if op["state"] != "running" {
                assert_eq!(op["state"], expected, "{op}");
                return op;
            }
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(20));
        }
    };
    std::fs::write(root.join("fail-stop"), "").unwrap();
    let failed = control("/services/llama-svc-spark-env", "stop", "failed");
    assert!(
        failed["error"]
            .as_str()
            .unwrap()
            .contains("simulated Compose stop failure")
    );
    assert!(root.join("container-running").exists());
    assert!(
        !root.join("child-running").exists(),
        "failed Compose stop never restores inference"
    );
    std::fs::remove_file(root.join("fail-stop")).unwrap();
    for target in ["/services/llama-svc-spark-env", ""] {
        control(target, "stop", "succeeded");
        assert!(!root.join("container-running").exists());
        // The same stopped inspect object/ID still exists: stop, never down/remove.
        assert!(root.join("stopped-inspect").exists());
        control(target, "start", "succeeded");
        assert!(root.join("container-running").exists());
        assert!(
            !root.join("child-running").exists(),
            "container start must not start inference"
        );
    }
    control("", "stop", "succeeded");
    std::fs::write(root.join("missing-network"), "").unwrap();
    let failed = control("/services/llama-svc-spark-env", "start", "failed");
    assert!(
        failed["error"]
            .as_str()
            .unwrap()
            .contains("network ollama_net declared as external")
    );
    std::fs::remove_file(root.join("missing-network")).unwrap();
    control("", "start", "succeeded"); // failure released every gate, without replay
    let original = std::fs::read_to_string(root.join("running-inspect")).unwrap();
    std::fs::write(
        root.join("replacement-inspect"),
        original.replace("existing-id", "replacement-id"),
    )
    .unwrap();
    std::fs::write(root.join("recreate"), "").unwrap();
    let failed = control("/services/llama-svc-spark-env", "start", "failed");
    assert!(
        failed["error"]
            .as_str()
            .unwrap()
            .contains("identity changed")
    );
    assert!(!root.join("child-running").exists());
    std::fs::write(root.join("missing-container"), "").unwrap();
    let failed = control("/services/llama-svc-spark-env", "start", "failed");
    assert!(
        failed["error"]
            .as_str()
            .unwrap()
            .contains("container missing")
    );
    let response = client.get(format!("{base}/snapshot")).send().unwrap();
    let snapshot: serde_json::Value = serde_json::from_str(&response.text().unwrap()).unwrap();
    assert_eq!(snapshot["environments"][0]["container"], "missing");
    assert_eq!(
        snapshot["environments"][0]["active"],
        serde_json::Value::Null
    );
    let calls = std::fs::read_to_string(root.join("calls")).unwrap();
    assert!(
        calls
            .lines()
            .any(|l| l.contains(" stop llama-svc-spark-env"))
    );
    assert!(calls.lines().any(|l| l.ends_with(" stop")));
    assert!(
        !calls
            .lines()
            .any(|l| l.contains(" down") || l.starts_with("rm "))
    );
    drop(daemon);
    stop.store(true, Ordering::SeqCst);
    health.join().unwrap();
}
