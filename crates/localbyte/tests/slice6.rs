//! Isolated host/GPU metrics and multi-node streaming integration tests for Slice 6.
//! Uses only in-memory fake backends/collectors, tempdir state, and loopback TCP listeners.
use axum::http::StatusCode;
use localbyte::{
    api::{self, Coordinator},
    config::{Config, Environment, Version},
    docker::{Backend, Container},
    events::{EventBus, SseEvent},
    metrics::{
        CpuMetrics, GpuCollector, GpuDeviceMetrics, GpuSectionMetrics, HostCollector,
        MemoryMetrics, MetricAvailability, MetricsSampler, SysinfoCollector,
    },
    models::model_id,
    operations::Operation,
    peers::{PeerRegistry, PeerSnapshotResponse, PeerStatus},
    state::{API_VERSION, StateStore},
    workstation::{Fleet, LocalSnapshot, Project, Workstation},
};
use localbyte_protocol::{Command, Status};
use reqwest::Client;
use std::{
    collections::BTreeMap,
    net::{Ipv4Addr, SocketAddr},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::{net::TcpListener, sync::oneshot, task::JoinHandle};
use uuid::Uuid;

struct FakeBackend {
    container: Mutex<Container>,
    status: Mutex<Status>,
}

impl FakeBackend {
    fn new(id: &str) -> Arc<Self> {
        Arc::new(Self {
            container: Mutex::new(Container {
                id: format!("container-{id}"),
                running: true,
            }),
            status: Mutex::new(Status::default()),
        })
    }
}

impl Backend for FakeBackend {
    fn container(&self, start: bool) -> Result<Container, String> {
        let mut c = self.container.lock().unwrap();
        if start {
            c.running = true;
        }
        Ok(c.clone())
    }

    fn connect(&self, _: &Container, _: bool) -> Result<(), String> {
        Ok(())
    }

    fn request(&self, _: &Container, command: Command) -> Result<Status, String> {
        match command {
            Command::Start { launch } => {
                let mut status = self.status.lock().unwrap();
                let next_gen = status.generation + 1;
                *status = Status {
                    state: "running".into(),
                    pid: Some(4242),
                    generation: next_gen,
                    launch: Some(launch),
                    ..Default::default()
                };
            }
            Command::Stop { .. } => {
                let mut status = self.status.lock().unwrap();
                let generation = status.generation;
                *status = Status {
                    generation,
                    ..Status::default()
                };
            }
            Command::Status | Command::Shutdown { .. } => {}
        }
        Ok(self.status.lock().unwrap().clone())
    }

    fn preflight(&self, _: &Container, _: &localbyte_protocol::Launch) -> Result<(), String> {
        Ok(())
    }

    fn healthy(&self) -> bool {
        true
    }

    fn compose_control(&self, _: Option<&str>, start: bool) -> Result<(), String> {
        self.container.lock().unwrap().running = start;
        if !start {
            let mut status = self.status.lock().unwrap();
            let generation = status.generation;
            *status = Status {
                generation,
                ..Status::default()
            };
        }
        Ok(())
    }
}

struct StubHostCollector {
    cpu: CpuMetrics,
    memory: MemoryMetrics,
}

impl HostCollector for StubHostCollector {
    fn collect(&mut self) -> (CpuMetrics, MemoryMetrics) {
        (self.cpu.clone(), self.memory.clone())
    }
}

struct StubGpuCollector {
    section: GpuSectionMetrics,
}

impl GpuCollector for StubGpuCollector {
    fn collect(&mut self) -> GpuSectionMetrics {
        self.section.clone()
    }
}

struct TestNode {
    _dir: tempfile::TempDir,
    addr: SocketAddr,
    node_id: String,
    env_id: String,
    project_id: String,
    m1_id: String,
    m2_id: String,
    fleet: Arc<Fleet>,
    peers: Arc<PeerRegistry>,
    events: Arc<EventBus>,
    sampler: Option<MetricsSampler>,
    shutdown_tx: Option<oneshot::Sender<()>>,
    server_task: Option<JoinHandle<()>>,
}

impl TestNode {
    async fn spawn(name: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let state_dir = root.join("state");
        let models_dir = root.join("models");
        std::fs::create_dir_all(&models_dir).unwrap();
        std::fs::write(root.join("compose.yml"), b"services: {}").unwrap();
        std::fs::write(root.join("runner"), b"fake-runner").unwrap();
        std::fs::write(models_dir.join("m1.gguf"), b"gguf-model-1").unwrap();
        std::fs::write(models_dir.join("m2.gguf"), b"gguf-model-2").unwrap();

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let mut base: Config = toml::from_str(include_str!("single.example.toml")).unwrap();
        base.node.name = name.to_owned();
        base.node.listen = addr;
        base.node.allowed_hosts = vec![addr.to_string(), format!("localhost:{}", addr.port())];
        base.node.state_dir = Some(state_dir.to_string_lossy().into_owned());
        base.runner_binary = root.join("runner").to_string_lossy().into_owned();

        let env_id = "env-main".to_owned();
        let project_id = "proj-main".to_owned();
        let env = Environment {
            id: env_id.clone(),
            project: project_id.clone(),
            compose_file: String::new(),
            project_name: String::new(),
            service: "svc-main".into(),
            models_host_path: models_dir.to_string_lossy().into_owned(),
            models_container_path: "/workspace/models".into(),
            model: "m1.gguf".into(),
            version: "v1".into(),
            versions: vec![
                Version {
                    id: "v1".into(),
                    executable: "/bin/llama-server-v1".into(),
                    working_directory: "/tmp".into(),
                    args: vec!["--port".into(), "8080".into()],
                    env: BTreeMap::new(),
                },
                Version {
                    id: "v2".into(),
                    executable: "/bin/llama-server-v2".into(),
                    working_directory: "/tmp".into(),
                    args: vec![
                        "--port".into(),
                        "8080".into(),
                        "--ctx-size".into(),
                        "2048".into(),
                    ],
                    env: BTreeMap::new(),
                },
            ],
            health_url: base.environment.health_url.clone(),
            inference_port: base.environment.inference_port,
            startup_timeout_secs: 5,
            stop_timeout_secs: 5,
        };
        let workstation = Workstation {
            node: base.node,
            runner_binary: base.runner_binary,
            projects: vec![Project {
                id: project_id.clone(),
                compose_file: root.join("compose.yml").to_string_lossy().into_owned(),
                project_name: format!("compose-{name}"),
            }],
            environments: vec![env],
        };

        let store = StateStore::open(&state_dir).unwrap();
        let events = EventBus::new(store.boot_id().to_owned());
        let backend = FakeBackend::new(name);
        let fleet = Fleet::with_state(
            workstation,
            vec![backend as Arc<dyn Backend>],
            store,
            events.clone(),
        )
        .unwrap();
        let node_id = fleet.node_id().to_owned();
        let peers = PeerRegistry::new(node_id.clone(), name.into(), events.clone());
        let coordinator = Arc::new(Coordinator {
            fleet: fleet.clone(),
            peers: peers.clone(),
            events: events.clone(),
            listen_port: addr.port(),
        });
        let router = api::coordinator_router(coordinator);
        let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
        let server_task = tokio::spawn(async move {
            let _ = axum::serve(listener, router)
                .with_graceful_shutdown(async {
                    let _ = shutdown_rx.await;
                })
                .await;
        });

        Self {
            _dir: dir,
            addr,
            node_id,
            env_id,
            project_id,
            m1_id: model_id("m1.gguf"),
            m2_id: model_id("m2.gguf"),
            fleet,
            peers,
            events,
            sampler: None,
            shutdown_tx: Some(shutdown_tx),
            server_task: Some(server_task),
        }
    }

    fn attach_metrics(
        &mut self,
        interval: Duration,
        host: Box<dyn HostCollector>,
        gpu: Box<dyn GpuCollector>,
    ) {
        self.sampler = Some(MetricsSampler::spawn(
            self.fleet.metrics_store(),
            self.events.clone(),
            self.node_id.clone(),
            interval,
            host,
            gpu,
        ));
    }

    fn base_url(&self) -> String {
        format!("http://{}", self.addr)
    }

    async fn shutdown_server(&mut self) {
        drop(self.sampler.take());
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
        if let Some(handle) = self.server_task.take() {
            let _ = handle.await;
        }
    }
}

impl Drop for TestNode {
    fn drop(&mut self) {
        drop(self.sampler.take());
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
    }
}

fn http_client() -> Client {
    Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap()
}

async fn post_json(
    client: &Client,
    url: &str,
    body: serde_json::Value,
) -> (StatusCode, serde_json::Value) {
    let resp = client
        .post(url)
        .header("Content-Type", "application/json")
        .header("X-Localbyte-Request", "1")
        .json(&body)
        .send()
        .await
        .unwrap();
    let status = StatusCode::from_u16(resp.status().as_u16()).unwrap();
    let payload: serde_json::Value = resp.json().await.unwrap();
    (status, payload)
}

async fn get_json(client: &Client, url: &str) -> (StatusCode, serde_json::Value) {
    let resp = client.get(url).send().await.unwrap();
    let status = StatusCode::from_u16(resp.status().as_u16()).unwrap();
    let payload: serde_json::Value = resp.json().await.unwrap();
    (status, payload)
}

async fn wait_local_op_idle(client: &Client, node: &TestNode, op_id: &str) -> Operation {
    let op_url = format!("{}/api/v1/local/operations/{op_id}", node.base_url());
    let snap_url = format!("{}/api/v1/local/snapshot", node.base_url());
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        let (status, payload) = get_json(client, &op_url).await;
        assert_eq!(status, StatusCode::OK);
        let op: Operation = serde_json::from_value(payload).unwrap();
        if op.state == "succeeded" {
            let (s_status, s_payload) = get_json(client, &snap_url).await;
            assert_eq!(s_status, StatusCode::OK);
            let snap: LocalSnapshot = serde_json::from_value(s_payload).unwrap();
            if !snap.environments.iter().any(|e| e.busy) && !snap.projects.iter().any(|p| p.busy) {
                return op;
            }
        }
        assert_ne!(op.state, "failed", "operation failed: {op:?}");
        assert!(Instant::now() < deadline, "timed out waiting for {op_id}");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

async fn wait_for_sampled_snapshot(client: &Client, node: &TestNode) -> serde_json::Value {
    let snap_url = format!("{}/api/v1/local/snapshot", node.base_url());
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let (status, payload) = get_json(client, &snap_url).await;
        assert_eq!(status, StatusCode::OK);
        if payload["metrics"]["sampled_at"].is_u64() {
            return payload;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for metrics.sampled_at"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

async fn post_and_wait_local(
    client: &Client,
    node: &TestNode,
    path: &str,
    body: serde_json::Value,
) -> LocalSnapshot {
    let url = format!("{}{path}", node.base_url());
    let (status, resp) = post_json(client, &url, body).await;
    assert_eq!(status, StatusCode::ACCEPTED, "POST {path} failed: {resp}");
    let op: Operation = serde_json::from_value(resp).unwrap();
    let finished = wait_local_op_idle(client, node, &op.id).await;
    assert_eq!(finished.state, "succeeded");

    let (snap_status, snap_val) = get_json(
        client,
        &format!("{}/api/v1/local/snapshot", node.base_url()),
    )
    .await;
    assert_eq!(snap_status, StatusCode::OK);
    serde_json::from_value(snap_val).unwrap()
}

#[tokio::test]
async fn ensure_ready_starts_once_and_preserves_ready_generation() {
    let node = TestNode::spawn("ensure-ready").await;
    let client = http_client();
    let path = format!("/api/v1/local/environments/{}/ensure-ready", node.env_id);
    let first = post_and_wait_local(&client, &node, &path, serde_json::json!({})).await;
    assert_eq!(first.first.server, "ready");
    let generation = first.first.runner.unwrap().generation;
    let second = post_and_wait_local(&client, &node, &path, serde_json::json!({})).await;
    assert_eq!(second.first.server, "ready");
    assert_eq!(second.first.runner.unwrap().generation, generation);
    let request_id = Uuid::new_v4().to_string();
    let url = format!("{}{path}", node.base_url());
    let body = serde_json::json!({"request_id": request_id});
    let (status, first) = post_json(&client, &url, body.clone()).await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let (status, duplicate) = post_json(&client, &url, body).await;
    assert_eq!(status, StatusCode::ACCEPTED);
    assert_eq!(first["id"], duplicate["id"]);
    let (status, conflict) = post_json(
        &client,
        &url,
        serde_json::json!({
            "request_id": request_id, "version": "v2", "model": node.m2_id
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{conflict}");
}

#[tokio::test]
async fn missing_nvml_reports_unsupported_and_does_not_block_workload_lifecycle() {
    let mut node = TestNode::spawn("node-no-nvml").await;
    node.attach_metrics(
        Duration::from_millis(30),
        Box::new(StubHostCollector {
            cpu: CpuMetrics {
                status: MetricAvailability::Available,
                usage_percent: Some(23.5),
                logical_cores: Some(8),
                error: None,
            },
            memory: MemoryMetrics {
                status: MetricAvailability::Available,
                used_bytes: Some(8_589_934_592),
                total_bytes: Some(34_359_738_368),
                error: None,
            },
        }),
        Box::new(StubGpuCollector {
            section: GpuSectionMetrics {
                status: MetricAvailability::Unsupported,
                devices: Vec::new(),
                error: Some("NVML shared library not found".to_owned()),
            },
        }),
    );

    let client = http_client();
    let payload = wait_for_sampled_snapshot(&client, &node).await;

    assert_eq!(payload["metrics"]["status"], "available");
    assert_eq!(payload["metrics"]["cpu"]["status"], "available");
    assert_eq!(payload["metrics"]["cpu"]["logical_cores"], 8);
    assert_eq!(payload["metrics"]["memory"]["status"], "available");
    assert_eq!(
        payload["metrics"]["memory"]["used_bytes"],
        8_589_934_592_u64
    );
    assert_eq!(
        payload["metrics"]["memory"]["total_bytes"],
        34_359_738_368_u64
    );
    assert_eq!(payload["metrics"]["gpus"]["status"], "unsupported");
    assert_eq!(
        payload["metrics"]["gpus"]["error"],
        "NVML shared library not found"
    );
    assert!(
        payload["metrics"]["gpus"]["devices"]
            .as_array()
            .unwrap()
            .is_empty(),
        "unsupported GPU section must not synthesize zero GPU placeholders"
    );

    let snap: LocalSnapshot = serde_json::from_value(payload).unwrap();
    assert!(snap.metrics.sampled_at.is_some());
    assert!(
        (snap.metrics.cpu.usage_percent.unwrap() - 23.5).abs() < 0.01,
        "unexpected cpu usage: {:?}",
        snap.metrics.cpu.usage_percent
    );
    assert!(snap.metrics.gpus.devices.is_empty());

    // Workload lifecycle: start -> switch -> stop environment, then stop -> start project.
    let started = post_and_wait_local(
        &client,
        &node,
        &format!("/api/v1/local/environments/{}/start", node.env_id),
        serde_json::json!({
            "request_id": Uuid::new_v4().to_string(),
            "version": "v1",
            "model": node.m1_id,
        }),
    )
    .await;
    assert_eq!(started.first.server, "ready");
    assert_eq!(started.first.active.as_ref().unwrap().version, "v1");
    assert_eq!(started.first.active.as_ref().unwrap().model, node.m1_id);
    assert_eq!(started.first.runner.as_ref().unwrap().generation, 1);

    let switched = post_and_wait_local(
        &client,
        &node,
        &format!("/api/v1/local/environments/{}/start", node.env_id),
        serde_json::json!({
            "request_id": Uuid::new_v4().to_string(),
            "version": "v2",
            "model": node.m2_id,
        }),
    )
    .await;
    assert_eq!(switched.first.server, "ready");
    assert_eq!(switched.first.active.as_ref().unwrap().version, "v2");
    assert_eq!(switched.first.active.as_ref().unwrap().model, node.m2_id);
    assert_eq!(switched.first.runner.as_ref().unwrap().generation, 2);

    let stopped_env = post_and_wait_local(
        &client,
        &node,
        &format!("/api/v1/local/environments/{}/stop", node.env_id),
        serde_json::json!({ "request_id": Uuid::new_v4().to_string() }),
    )
    .await;
    assert_eq!(stopped_env.first.server, "stopped");
    assert!(stopped_env.first.active.is_none());

    let stopped_proj = post_and_wait_local(
        &client,
        &node,
        &format!("/api/v1/local/projects/{}/stop", node.project_id),
        serde_json::json!({ "request_id": Uuid::new_v4().to_string() }),
    )
    .await;
    assert_eq!(stopped_proj.first.container, "stopped");

    let started_proj = post_and_wait_local(
        &client,
        &node,
        &format!("/api/v1/local/projects/{}/start", node.project_id),
        serde_json::json!({ "request_id": Uuid::new_v4().to_string() }),
    )
    .await;
    assert_eq!(started_proj.first.container, "running");

    node.shutdown_server().await;
}

#[tokio::test]
async fn metrics_collection_failure_isolated_from_snapshot_and_commands() {
    let mut node = TestNode::spawn("node-metrics-fail").await;
    node.attach_metrics(
        Duration::from_millis(30),
        Box::new(StubHostCollector {
            cpu: CpuMetrics {
                status: MetricAvailability::Unavailable,
                usage_percent: None,
                logical_cores: None,
                error: Some("cpu procfs read failed".to_owned()),
            },
            memory: MemoryMetrics {
                status: MetricAvailability::Unavailable,
                used_bytes: None,
                total_bytes: None,
                error: Some("memory procfs read failed".to_owned()),
            },
        }),
        Box::new(StubGpuCollector {
            section: GpuSectionMetrics {
                status: MetricAvailability::Unavailable,
                devices: Vec::new(),
                error: Some("nvml device enumeration failed".to_owned()),
            },
        }),
    );

    let client = http_client();
    let payload = wait_for_sampled_snapshot(&client, &node).await;

    assert_eq!(payload["metrics"]["status"], "unavailable");
    assert_eq!(payload["metrics"]["cpu"]["status"], "unavailable");
    assert!(payload["metrics"]["cpu"]["usage_percent"].is_null());
    assert!(payload["metrics"]["cpu"]["logical_cores"].is_null());
    assert_eq!(payload["metrics"]["cpu"]["error"], "cpu procfs read failed");
    assert_eq!(payload["metrics"]["memory"]["status"], "unavailable");
    assert!(payload["metrics"]["memory"]["used_bytes"].is_null());
    assert!(payload["metrics"]["memory"]["total_bytes"].is_null());
    assert_eq!(
        payload["metrics"]["memory"]["error"],
        "memory procfs read failed"
    );
    assert_eq!(payload["metrics"]["gpus"]["status"], "unavailable");
    assert!(
        payload["metrics"]["gpus"]["devices"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        payload["metrics"]["gpus"]["error"],
        "nvml device enumeration failed"
    );

    // Environment start and stop still succeed cleanly.
    let started = post_and_wait_local(
        &client,
        &node,
        &format!("/api/v1/local/environments/{}/start", node.env_id),
        serde_json::json!({
            "request_id": Uuid::new_v4().to_string(),
            "version": "v1",
            "model": node.m1_id,
        }),
    )
    .await;
    assert_eq!(started.first.server, "ready");
    assert_eq!(started.first.active.as_ref().unwrap().version, "v1");

    let stopped = post_and_wait_local(
        &client,
        &node,
        &format!("/api/v1/local/environments/{}/stop", node.env_id),
        serde_json::json!({ "request_id": Uuid::new_v4().to_string() }),
    )
    .await;
    assert_eq!(stopped.first.server, "stopped");
    assert!(stopped.first.active.is_none());

    node.shutdown_server().await;
}

#[tokio::test]
async fn two_node_metrics_streaming_gpu_uuids_and_stale_on_disconnect() {
    let mut node_a = TestNode::spawn("node-a").await;
    let mut node_b = TestNode::spawn("node-b").await;

    let gpu_0 = GpuDeviceMetrics {
        uuid: "GPU-aaaa-1111".to_owned(),
        index: 0,
        name: "NVIDIA RTX 4090".to_owned(),
        status: MetricAvailability::Available,
        utilization_percent: Some(67),
        vram_used_bytes: Some(10_737_418_240),
        vram_total_bytes: Some(25_769_803_776),
        error: None,
    };
    let gpu_1 = GpuDeviceMetrics {
        uuid: "GPU-bbbb-2222".to_owned(),
        index: 1,
        name: "NVIDIA L40S".to_owned(),
        status: MetricAvailability::Available,
        utilization_percent: Some(15),
        vram_used_bytes: Some(4_294_967_296),
        vram_total_bytes: Some(51_539_607_552),
        error: None,
    };

    node_b.attach_metrics(
        Duration::from_millis(40),
        Box::new(StubHostCollector {
            cpu: CpuMetrics {
                status: MetricAvailability::Available,
                usage_percent: Some(41.2),
                logical_cores: Some(16),
                error: None,
            },
            memory: MemoryMetrics {
                status: MetricAvailability::Available,
                used_bytes: Some(12_884_901_888),
                total_bytes: Some(68_719_476_736),
                error: None,
            },
        }),
        Box::new(StubGpuCollector {
            section: GpuSectionMetrics {
                status: MetricAvailability::Available,
                devices: vec![gpu_0.clone(), gpu_1.clone()],
                error: None,
            },
        }),
    );

    let client = http_client();
    let events_url = format!("{}/api/v1/events", node_b.base_url());
    let mut sse_resp = client
        .get(&events_url)
        .header("origin", format!("http://{}", node_b.addr))
        .send()
        .await
        .unwrap();
    assert_eq!(sse_resp.status().as_u16(), 200);

    // Wait for at least two metrics_changed events to verify boot_id and monotonic revisions.
    let expected_boot = node_b.events.boot_id().to_owned();
    let mut buffer = String::new();
    let mut metrics_events: Vec<SseEvent> = Vec::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < deadline && metrics_events.len() < 2 {
        let chunk = tokio::time::timeout(Duration::from_secs(2), sse_resp.chunk())
            .await
            .expect("timed out waiting for SSE chunk")
            .unwrap()
            .expect("SSE stream closed unexpectedly");
        buffer.push_str(&String::from_utf8_lossy(&chunk));
        while let Some(pos) = buffer.find("\n\n") {
            let frame = buffer[..pos].to_owned();
            buffer.drain(..pos + 2);
            for line in frame.lines() {
                if let Some(json_str) = line.strip_prefix("data:") {
                    let trimmed = json_str.trim();
                    if !trimmed.is_empty()
                        && let Ok(ev) = serde_json::from_str::<SseEvent>(trimmed)
                        && ev.event == "metrics_changed"
                    {
                        metrics_events.push(ev);
                    }
                }
            }
        }
    }
    drop(sse_resp);

    assert!(
        metrics_events.len() >= 2,
        "expected >= 2 metrics_changed events, got: {metrics_events:?}"
    );
    let mut last_rev = 0;
    for ev in &metrics_events {
        assert_eq!(ev.boot_id, expected_boot);
        assert_eq!(ev.node_id, node_b.node_id);
        assert!(
            ev.revision > last_rev,
            "SSE revisions must be strictly monotonic"
        );
        last_rev = ev.revision;
    }

    // Register Node B in Node A's PeerRegistry and probe once.
    node_a.peers.register_static_peer(
        node_b.node_id.clone(),
        "node-b.local.".into(),
        "node-b".into(),
        API_VERSION.into(),
        Ipv4Addr::LOCALHOST,
        node_b.addr.port(),
    );
    node_a.peers.probe_now(&node_b.node_id).await;

    let snap_url = format!(
        "{}/api/v1/nodes/{}/snapshot",
        node_a.base_url(),
        node_b.node_id
    );
    let (status, body) = get_json(&client, &snap_url).await;
    assert_eq!(status, StatusCode::OK);
    let online: PeerSnapshotResponse = serde_json::from_value(body).unwrap();
    assert_eq!(online.status, PeerStatus::Online);
    assert!(!online.stale);
    let online_snap = online.snapshot.expect("online peer must have snapshot");
    let sampled_at = online_snap
        .metrics
        .sampled_at
        .expect("online peer metrics must have sampled_at");
    assert_eq!(online_snap.metrics.status, MetricAvailability::Available);
    assert_eq!(online_snap.metrics.cpu.logical_cores, Some(16));
    assert!((online_snap.metrics.cpu.usage_percent.unwrap() - 41.2).abs() < 0.01);
    assert_eq!(online_snap.metrics.memory.used_bytes, Some(12_884_901_888));
    assert_eq!(online_snap.metrics.memory.total_bytes, Some(68_719_476_736));
    assert_eq!(
        online_snap.metrics.gpus.devices,
        vec![gpu_0.clone(), gpu_1.clone()]
    );

    // Shut down Node B's HTTP server and run 3 probe_now calls on Node A.
    node_b.shutdown_server().await;
    for _ in 0..3 {
        node_a.peers.probe_now(&node_b.node_id).await;
    }

    let (status, body) = get_json(&client, &snap_url).await;
    assert_eq!(status, StatusCode::OK);
    let offline: PeerSnapshotResponse = serde_json::from_value(body).unwrap();
    assert_eq!(offline.status, PeerStatus::Offline);
    assert!(offline.stale);
    let cached = offline
        .snapshot
        .expect("offline peer must retain cached snapshot");
    assert_eq!(cached.metrics.sampled_at, Some(sampled_at));
    assert_eq!(cached.metrics.gpus.devices, vec![gpu_0, gpu_1]);

    // Forwarding commands to an offline peer fails with 503 peer_offline.
    let (status, body) = post_json(
        &client,
        &format!(
            "{}/api/v1/nodes/{}/environments/{}/start",
            node_a.base_url(),
            node_b.node_id,
            node_b.env_id
        ),
        serde_json::json!({ "request_id": Uuid::new_v4().to_string() }),
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(body["code"], "peer_offline");

    node_a.shutdown_server().await;
}

#[test]
fn real_sysinfo_collector_warmup_and_memory_smoke() {
    let mut collector = SysinfoCollector::new();

    let (first_cpu, first_memory) = collector.collect();
    assert_eq!(first_cpu.status, MetricAvailability::Unavailable);
    assert_eq!(first_cpu.usage_percent, None);
    assert!(
        first_cpu
            .error
            .as_deref()
            .is_some_and(|msg| msg.contains("warming up")),
        "expected warmup message, got: {:?}",
        first_cpu.error
    );
    assert_eq!(first_memory.status, MetricAvailability::Available);
    assert!(
        first_memory.total_bytes.is_some_and(|t| t > 0),
        "expected positive total memory, got: {:?}",
        first_memory.total_bytes
    );

    std::thread::sleep(Duration::from_millis(120));

    let (second_cpu, second_memory) = collector.collect();
    assert_eq!(second_cpu.status, MetricAvailability::Available);
    assert!(
        second_cpu
            .usage_percent
            .is_some_and(|u| (0.0..=100.0).contains(&u)),
        "expected cpu usage in 0.0..=100.0, got: {:?}",
        second_cpu.usage_percent
    );
    assert!(
        second_cpu.logical_cores.is_some_and(|n| n > 0),
        "expected positive logical_cores, got: {:?}",
        second_cpu.logical_cores
    );
    assert_eq!(second_memory.status, MetricAvailability::Available);
}
