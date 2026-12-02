//! Isolated multi-node, durability, and SSE integration tests for Slice 5.
//! Uses only in-memory fake backends, tempdir state, and loopback TCP listeners.
use axum::{
    Json, Router,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    routing::{get, post},
};
use localbyte::{
    api::{self, Coordinator},
    config::{Config, Environment, Version},
    docker::{Backend, Container},
    events::{EventBus, SseEvent},
    models::model_id,
    operations::Operation,
    peers::{NodeSummary, PeerRegistry, PeerSnapshotResponse, PeerStatus},
    state::{self, API_VERSION, DurableOperation, MAX_RETAINED_OPERATIONS, StateStore},
    workstation::{Fleet, LocalSnapshot, Project, Workstation},
};
use localbyte_protocol::{Command, Status};
use reqwest::Client;
use serde::Deserialize;
use std::{
    collections::{BTreeMap, HashMap},
    net::{Ipv4Addr, SocketAddr},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::{net::TcpListener, sync::oneshot, task::JoinHandle};
use uuid::Uuid;

struct FakeBackend {
    container: Mutex<Container>,
    status: Mutex<Status>,
    block: AtomicBool,
    entered: AtomicBool,
    start_calls: AtomicUsize,
}

impl FakeBackend {
    fn new(id: &str) -> Arc<Self> {
        Arc::new(Self {
            container: Mutex::new(Container {
                id: format!("container-{id}"),
                running: true,
            }),
            status: Mutex::new(Status::default()),
            block: AtomicBool::new(false),
            entered: AtomicBool::new(false),
            start_calls: AtomicUsize::new(0),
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
                self.start_calls.fetch_add(1, Ordering::SeqCst);
                self.entered.store(true, Ordering::SeqCst);
                while self.block.load(Ordering::SeqCst) {
                    std::thread::sleep(Duration::from_millis(2));
                }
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
                self.entered.store(true, Ordering::SeqCst);
                while self.block.load(Ordering::SeqCst) {
                    std::thread::sleep(Duration::from_millis(2));
                }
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

struct TestNode {
    _dir: tempfile::TempDir,
    state_dir: std::path::PathBuf,
    addr: SocketAddr,
    node_id: String,
    env_id: String,
    project_id: String,
    m1_id: String,
    m2_id: String,
    backend: Arc<FakeBackend>,
    peers: Arc<PeerRegistry>,
    events: Arc<EventBus>,
    shutdown_tx: Option<oneshot::Sender<()>>,
    server_task: Option<JoinHandle<()>>,
}

impl TestNode {
    async fn spawn(name: &str, timeout: Option<Duration>) -> Self {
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
            vec![backend.clone() as Arc<dyn Backend>],
            store,
            events.clone(),
        )
        .unwrap();
        let node_id = fleet.node_id().to_owned();
        let peers = match timeout {
            Some(t) => {
                PeerRegistry::new_with_timeout(node_id.clone(), name.into(), events.clone(), t)
            }
            None => PeerRegistry::new(node_id.clone(), name.into(), events.clone()),
        };
        let coordinator = Arc::new(Coordinator {
            fleet,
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
            state_dir,
            addr,
            node_id,
            env_id,
            project_id,
            m1_id: model_id("m1.gguf"),
            m2_id: model_id("m2.gguf"),
            backend,
            peers,
            events,
            shutdown_tx: Some(shutdown_tx),
            server_task: Some(server_task),
        }
    }

    fn base_url(&self) -> String {
        format!("http://{}", self.addr)
    }

    async fn shutdown_server(&mut self) {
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
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
    }
}

#[derive(Deserialize)]
struct NodesPayload {
    local_node_id: String,
    boot_id: String,
    revision: u64,
    nodes: Vec<NodeSummary>,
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

async fn wait_until<F, Fut>(mut predicate: F)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let deadline = Instant::now() + Duration::from_secs(8);
    while !predicate().await {
        assert!(Instant::now() < deadline, "timed out waiting for condition");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

async fn wait_remote_op_succeeded(
    client: &Client,
    coordinator_base: &str,
    target_node_id: &str,
    op_id: &str,
) -> Operation {
    let op_url = format!("{coordinator_base}/api/v1/nodes/{target_node_id}/operations/{op_id}");
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        let (status, payload) = get_json(client, &op_url).await;
        assert_eq!(status, StatusCode::OK, "op poll failed: {payload}");
        let op: Operation = serde_json::from_value(payload).unwrap();
        if op.state == "succeeded" {
            return op;
        }
        assert_ne!(op.state, "failed", "operation failed: {op:?}");
        assert!(
            Instant::now() < deadline,
            "timed out waiting for op {op_id}"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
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

#[test]
fn persistent_node_id_daemon_lock_restart_recovery_and_corrupt_store() {
    let dir = tempfile::tempdir().unwrap();
    let state_dir = dir.path().join("state");

    // 1. Persists node-id across drop and reopen.
    let store = StateStore::open(&state_dir).unwrap();
    let first_node_id = store.node_id().to_owned();
    assert!(state_dir.join("node-id").is_file());

    // 2. Concurrent open fails with lock busy error while first is alive.
    let lock_err = StateStore::open(&state_dir)
        .err()
        .expect("concurrent open must fail");
    assert!(
        lock_err.contains("lock busy"),
        "unexpected lock error: {lock_err}"
    );
    drop(store);

    let reopened = StateStore::open(&state_dir).unwrap();
    assert_eq!(reopened.node_id(), first_node_id);
    drop(reopened);

    // 3. Pre-seeded accepted/running operations transition to unknown without replay.
    let accepted_id = Uuid::new_v4().to_string();
    let accepted_req = Uuid::new_v4().to_string();
    let running_id = Uuid::new_v4().to_string();
    let running_req = Uuid::new_v4().to_string();

    for (op_id, req_id, state) in [
        (&accepted_id, &accepted_req, "accepted"),
        (&running_id, &running_req, "running"),
    ] {
        let op = DurableOperation {
            id: op_id.clone(),
            node_id: first_node_id.clone(),
            request_id: req_id.clone(),
            fingerprint: state::canonical_fingerprint("environment:env-main", "start", None),
            target: "environment:env-main".into(),
            action: "start".into(),
            state: state.into(),
            error: None,
            created_at: 100,
            updated_at: 100,
            boot_id: "prior-boot".into(),
            launch_nonce: None,
        };
        std::fs::write(
            state_dir.join("operations").join(format!("{op_id}.json")),
            serde_json::to_vec(&op).unwrap(),
        )
        .unwrap();
    }

    let recovered = StateStore::open(&state_dir).unwrap();
    for (op_id, req_id) in [(&accepted_id, &accepted_req), (&running_id, &running_req)] {
        let by_id = recovered.get_operation(op_id).unwrap();
        let by_req = recovered.get_by_request_id(req_id).unwrap();
        assert_eq!(by_id.state, "unknown");
        assert_eq!(by_req.state, "unknown");
        assert_eq!(by_req.id, *op_id);
        assert!(by_id.error.as_deref().unwrap_or("").contains("restarted"));
    }
    drop(recovered);

    // 4. Corrupt JSON in operations/ fails closed.
    std::fs::write(
        state_dir.join("operations").join("corrupt.json"),
        b"{not valid json",
    )
    .unwrap();
    let corrupt_err = StateStore::open(&state_dir)
        .err()
        .expect("corrupt store must fail closed");
    assert!(
        corrupt_err.contains("corrupt operation file"),
        "unexpected error: {corrupt_err}"
    );
}

#[tokio::test]
async fn durable_acceptance_dedup_before_busy_payload_conflict_and_tombstone_retention() {
    let mut node = TestNode::spawn("node-dedup", None).await;
    let client = http_client();
    let start_url = format!(
        "{}/api/v1/local/environments/{}/start",
        node.base_url(),
        node.env_id
    );
    let stop_url = format!(
        "{}/api/v1/local/environments/{}/stop",
        node.base_url(),
        node.env_id
    );

    node.backend.block.store(true, Ordering::SeqCst);
    let u1 = Uuid::new_v4().to_string();
    let u1_payload = serde_json::json!({
        "request_id": u1,
        "version": "v1",
        "model": node.m1_id,
    });
    let (status, body) = post_json(&client, &start_url, u1_payload.clone()).await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let op1: Operation = serde_json::from_value(body).unwrap();

    wait_until(|| async { node.backend.entered.load(Ordering::SeqCst) }).await;

    // While running/blocked: identical request_id + payload returns 202 with same op1.id before busy check.
    let (status, body) = post_json(&client, &start_url, u1_payload.clone()).await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let op1_dup: Operation = serde_json::from_value(body).unwrap();
    assert_eq!(op1_dup.id, op1.id);

    // Same request_id with different version -> 409 request_conflict.
    let (status, body) = post_json(
        &client,
        &start_url,
        serde_json::json!({
            "request_id": u1,
            "version": "v2",
            "model": node.m1_id,
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["code"], "request_conflict");

    // Same request_id with stop action -> 409 request_conflict.
    let (status, body) =
        post_json(&client, &stop_url, serde_json::json!({ "request_id": u1 })).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["code"], "request_conflict");

    // New request_id while blocked -> 409 environment_busy.
    let u2 = Uuid::new_v4().to_string();
    let (status, body) = post_json(
        &client,
        &start_url,
        serde_json::json!({ "request_id": u2, "version": "v1", "model": node.m1_id }),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["code"], "environment_busy");

    // Unblock and wait for op1 completion.
    node.backend.block.store(false, Ordering::SeqCst);
    let finished = wait_local_op_idle(&client, &node, &op1.id).await;
    assert_eq!(finished.state, "succeeded");

    // Advance unix timestamp past op1.created_at so eviction deterministically selects op1 first.
    let op1_sec = state::unix_secs();
    while state::unix_secs() <= op1_sec {
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    // Run 65 more distinct operations (> MAX_RETAINED_OPERATIONS=64) so op1 moves to tombstones.json.
    for i in 0..=MAX_RETAINED_OPERATIONS {
        let rid = Uuid::new_v4().to_string();
        let (url, payload) = if i % 2 == 0 {
            (&stop_url, serde_json::json!({ "request_id": rid }))
        } else {
            (
                &start_url,
                serde_json::json!({ "request_id": rid, "version": "v1", "model": node.m1_id }),
            )
        };
        let (st, resp) = post_json(&client, url, payload).await;
        assert_eq!(st, StatusCode::ACCEPTED, "iteration {i} failed: {resp}");
        let op: Operation = serde_json::from_value(resp).unwrap();
        wait_local_op_idle(&client, &node, &op.id).await;
    }

    let tombstones_json = std::fs::read_to_string(node.state_dir.join("tombstones.json")).unwrap();
    assert!(
        tombstones_json.contains(&op1.id),
        "op1 must be evicted into tombstones.json"
    );

    let calls_before = node.backend.start_calls.load(Ordering::SeqCst);
    let (status, body) = post_json(&client, &start_url, u1_payload).await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let replayed: Operation = serde_json::from_value(body).unwrap();
    assert_eq!(replayed.id, op1.id);
    assert_eq!(
        node.backend.start_calls.load(Ordering::SeqCst),
        calls_before,
        "tombstone dedup must not execute a new backend start"
    );

    let (status, body) = post_json(
        &client,
        &start_url,
        serde_json::json!({ "request_id": u1, "version": "v2", "model": node.m2_id }),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["code"], "request_conflict");

    node.shutdown_server().await;
}

#[tokio::test]
async fn two_node_bidirectional_remote_start_switch_stop_and_project_controls() {
    let mut node_a = TestNode::spawn("node-a", None).await;
    let mut node_b = TestNode::spawn("node-b", None).await;
    let client = http_client();

    node_a.peers.register_static_peer(
        node_b.node_id.clone(),
        "node-b.local.".into(),
        "node-b".into(),
        API_VERSION.into(),
        Ipv4Addr::LOCALHOST,
        node_b.addr.port(),
    );
    node_b.peers.register_static_peer(
        node_a.node_id.clone(),
        "node-a.local.".into(),
        "node-a".into(),
        API_VERSION.into(),
        Ipv4Addr::LOCALHOST,
        node_a.addr.port(),
    );

    node_a.peers.probe_now(&node_b.node_id).await;
    node_b.peers.probe_now(&node_a.node_id).await;

    // Verify GET /api/v1/nodes on Node A lists local and Node B online + non-stale.
    let (status, payload) = get_json(&client, &format!("{}/api/v1/nodes", node_a.base_url())).await;
    assert_eq!(status, StatusCode::OK);
    let nodes: NodesPayload = serde_json::from_value(payload).unwrap();
    assert_eq!(nodes.local_node_id, node_a.node_id);
    assert_eq!(nodes.boot_id, node_a.events.boot_id());
    assert!(nodes.revision >= 1);
    let local_summary = nodes
        .nodes
        .iter()
        .find(|n| n.node_id == node_a.node_id)
        .unwrap();
    assert!(local_summary.is_local);
    assert_eq!(local_summary.status, PeerStatus::Online);
    let b_summary = nodes
        .nodes
        .iter()
        .find(|n| n.node_id == node_b.node_id)
        .unwrap();
    assert!(!b_summary.is_local);
    assert_eq!(b_summary.status, PeerStatus::Online);
    assert!(!b_summary.stale);

    // From Node A: start Node B with v1/m1.
    let req1 = Uuid::new_v4().to_string();
    let (status, body) = post_json(
        &client,
        &format!(
            "{}/api/v1/nodes/{}/environments/{}/start",
            node_a.base_url(),
            node_b.node_id,
            node_b.env_id
        ),
        serde_json::json!({
            "request_id": req1,
            "version": "v1",
            "model": node_b.m1_id,
        }),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let op1: Operation = serde_json::from_value(body).unwrap();
    wait_remote_op_succeeded(&client, &node_a.base_url(), &node_b.node_id, &op1.id).await;

    node_a.peers.probe_now(&node_b.node_id).await;
    let (status, snap_val) = get_json(
        &client,
        &format!(
            "{}/api/v1/nodes/{}/snapshot",
            node_a.base_url(),
            node_b.node_id
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let b_snap: PeerSnapshotResponse = serde_json::from_value(snap_val).unwrap();
    let active_1 = b_snap
        .snapshot
        .as_ref()
        .unwrap()
        .first
        .active
        .as_ref()
        .unwrap();
    assert_eq!(active_1.version, "v1");
    assert_eq!(active_1.model, node_b.m1_id);
    assert_eq!(
        b_snap
            .snapshot
            .as_ref()
            .unwrap()
            .first
            .runner
            .as_ref()
            .unwrap()
            .generation,
        1
    );

    // From Node A: switch Node B to v2/m2 -> generation increments to 2.
    let req2 = Uuid::new_v4().to_string();
    let (status, body) = post_json(
        &client,
        &format!(
            "{}/api/v1/nodes/{}/environments/{}/start",
            node_a.base_url(),
            node_b.node_id,
            node_b.env_id
        ),
        serde_json::json!({
            "request_id": req2,
            "version": "v2",
            "model": node_b.m2_id,
        }),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let op2: Operation = serde_json::from_value(body).unwrap();
    wait_remote_op_succeeded(&client, &node_a.base_url(), &node_b.node_id, &op2.id).await;

    node_a.peers.probe_now(&node_b.node_id).await;
    let (status, snap_val) = get_json(
        &client,
        &format!(
            "{}/api/v1/nodes/{}/snapshot",
            node_a.base_url(),
            node_b.node_id
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let b_snap2: PeerSnapshotResponse = serde_json::from_value(snap_val).unwrap();
    let first2 = &b_snap2.snapshot.as_ref().unwrap().first;
    assert_eq!(first2.active.as_ref().unwrap().version, "v2");
    assert_eq!(first2.active.as_ref().unwrap().model, node_b.m2_id);
    assert_eq!(first2.runner.as_ref().unwrap().generation, 2);

    // From Node B: start then stop Node A's server, then stop & start Node A's project.
    let (status, body) = post_json(
        &client,
        &format!(
            "{}/api/v1/nodes/{}/environments/{}/start",
            node_b.base_url(),
            node_a.node_id,
            node_a.env_id
        ),
        serde_json::json!({
            "request_id": Uuid::new_v4().to_string(),
            "version": "v1",
            "model": node_a.m1_id,
        }),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let a_start_op: Operation = serde_json::from_value(body).unwrap();
    wait_remote_op_succeeded(&client, &node_b.base_url(), &node_a.node_id, &a_start_op.id).await;

    let (status, body) = post_json(
        &client,
        &format!(
            "{}/api/v1/nodes/{}/environments/{}/stop",
            node_b.base_url(),
            node_a.node_id,
            node_a.env_id
        ),
        serde_json::json!({ "request_id": Uuid::new_v4().to_string() }),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let a_stop_op: Operation = serde_json::from_value(body).unwrap();
    wait_remote_op_succeeded(&client, &node_b.base_url(), &node_a.node_id, &a_stop_op.id).await;

    for action in ["stop", "start"] {
        let (status, body) = post_json(
            &client,
            &format!(
                "{}/api/v1/nodes/{}/projects/{}/{}",
                node_b.base_url(),
                node_a.node_id,
                node_a.project_id,
                action
            ),
            serde_json::json!({ "request_id": Uuid::new_v4().to_string() }),
        )
        .await;
        assert_eq!(status, StatusCode::ACCEPTED);
        let proj_op: Operation = serde_json::from_value(body).unwrap();
        wait_remote_op_succeeded(&client, &node_b.base_url(), &node_a.node_id, &proj_op.id).await;
    }

    node_b.peers.probe_now(&node_a.node_id).await;
    let (status, a_snap_val) = get_json(
        &client,
        &format!(
            "{}/api/v1/nodes/{}/snapshot",
            node_b.base_url(),
            node_a.node_id
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let a_snap: PeerSnapshotResponse = serde_json::from_value(a_snap_val).unwrap();
    assert_eq!(a_snap.snapshot.unwrap().first.container, "running");

    // Local endpoints never forward; unknown environment returns 404.
    let (status, _) = post_json(
        &client,
        &format!(
            "{}/api/v1/local/environments/nonexistent/start",
            node_a.base_url()
        ),
        serde_json::json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    node_a.shutdown_server().await;
    node_b.shutdown_server().await;
}

#[tokio::test]
async fn peer_disconnect_three_probe_offline_stale_cache_and_offline_rejection() {
    let mut node_a = TestNode::spawn("node-a", None).await;
    let mut node_b = TestNode::spawn("node-b", None).await;
    let client = http_client();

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
    let initial: PeerSnapshotResponse = serde_json::from_value(body).unwrap();
    assert_eq!(initial.status, PeerStatus::Online);
    assert!(!initial.stale);
    assert!(initial.snapshot.is_some());

    // Shut down Node B cleanly so the listener closes immediately.
    node_b.shutdown_server().await;

    // 1st and 2nd probe failures do NOT transition to offline yet.
    for attempt in 1..=2 {
        node_a.peers.probe_now(&node_b.node_id).await;
        let (st, val) = get_json(&client, &snap_url).await;
        assert_eq!(st, StatusCode::OK);
        let resp: PeerSnapshotResponse = serde_json::from_value(val).unwrap();
        assert_ne!(
            resp.status,
            PeerStatus::Offline,
            "attempt {attempt} must not mark peer offline yet"
        );
    }

    // 3rd probe failure transitions to offline with stale cached snapshot preserved.
    node_a.peers.probe_now(&node_b.node_id).await;
    let (status, body) = get_json(&client, &snap_url).await;
    assert_eq!(status, StatusCode::OK);
    let offline: PeerSnapshotResponse = serde_json::from_value(body).unwrap();
    assert_eq!(offline.status, PeerStatus::Offline);
    assert!(offline.stale);
    assert!(offline.last_seen.is_some());
    assert!(offline.snapshot.is_some());
    assert_eq!(
        offline.snapshot.unwrap().node_id,
        initial.snapshot.unwrap().node_id
    );

    // Commands to offline peer fail immediately with 503 peer_offline.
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

#[derive(Clone)]
struct MockSlowPeer {
    peer_id: String,
    post_count: Arc<AtomicUsize>,
    recorded_ops: Arc<Mutex<HashMap<String, Operation>>>,
}

#[tokio::test]
async fn uncertain_command_timeout_reconciles_without_replay() {
    let mut node_a = TestNode::spawn("node-a", Some(Duration::from_millis(120))).await;
    let peer_id = Uuid::new_v4().to_string();
    let state = MockSlowPeer {
        peer_id: peer_id.clone(),
        post_count: Arc::new(AtomicUsize::new(0)),
        recorded_ops: Arc::new(Mutex::new(HashMap::new())),
    };

    let mock_router = Router::new()
        .route(
            "/api/v1/local/snapshot",
            get(|State(s): State<MockSlowPeer>| async move {
                Json(serde_json::json!({
                    "api_version": API_VERSION,
                    "node_id": s.peer_id,
                    "boot_id": "mock-boot",
                    "revision": 1,
                    "observed_at": state::unix_secs(),
                    "node": "mock-peer",
                    "environment": "env-main",
                    "project": "proj-main",
                    "service": "svc-main",
                    "version": "v1",
                    "model": "m1.gguf",
                    "requested": null,
                    "active": null,
                    "versions": ["v1"],
                    "models": [],
                    "inventory_error": null,
                    "container": "running",
                    "server": "stopped",
                    "busy": false,
                    "error": null,
                    "runner": null,
                    "operation": null,
                    "projects": [],
                    "environments": []
                }))
            }),
        )
        .route(
            "/api/v1/local/environments/{id}/start",
            post(
                |State(s): State<MockSlowPeer>, Json(body): Json<serde_json::Value>| async move {
                    s.post_count.fetch_add(1, Ordering::SeqCst);
                    let req_id = body["request_id"].as_str().unwrap().to_owned();
                    let op = Operation {
                        id: Uuid::new_v4().to_string(),
                        action: "start".into(),
                        state: "succeeded".into(),
                        error: None,
                        request_id: Some(req_id.clone()),
                        node_id: Some(s.peer_id.clone()),
                    };
                    s.recorded_ops.lock().unwrap().insert(req_id, op.clone());
                    tokio::time::sleep(Duration::from_millis(400)).await;
                    (StatusCode::ACCEPTED, Json(op))
                },
            ),
        )
        .route(
            "/api/v1/local/requests/{request_id}",
            get(
                |State(s): State<MockSlowPeer>, Path(req_id): Path<String>| async move {
                    match s.recorded_ops.lock().unwrap().get(&req_id).cloned() {
                        Some(op) => (StatusCode::OK, Json(serde_json::to_value(op).unwrap())),
                        None => (
                            StatusCode::NOT_FOUND,
                            Json(serde_json::json!({ "error": "not found", "code": "not_found" })),
                        ),
                    }
                },
            ),
        )
        .with_state(state.clone());

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mock_addr = listener.local_addr().unwrap();
    let (mock_tx, mock_rx) = oneshot::channel::<()>();
    let mock_task = tokio::spawn(async move {
        let _ = axum::serve(listener, mock_router)
            .with_graceful_shutdown(async {
                let _ = mock_rx.await;
            })
            .await;
    });

    node_a.peers.register_static_peer(
        peer_id.clone(),
        "mock-peer.local.".into(),
        "mock-peer".into(),
        API_VERSION.into(),
        Ipv4Addr::LOCALHOST,
        mock_addr.port(),
    );
    node_a.peers.probe_now(&peer_id).await;

    let client = http_client();
    let r1 = Uuid::new_v4().to_string();
    let (status, body) = post_json(
        &client,
        &format!(
            "{}/api/v1/nodes/{}/environments/env-main/start",
            node_a.base_url(),
            peer_id
        ),
        serde_json::json!({ "request_id": r1 }),
    )
    .await;
    assert_eq!(status, StatusCode::GATEWAY_TIMEOUT);
    assert_eq!(body["code"], "peer_timeout_uncertain");
    assert_eq!(
        state.post_count.load(Ordering::SeqCst),
        1,
        "timed-out forward must never retry"
    );

    // Wait past the mock peer's 400ms handler sleep and reconcile via GET requests/{R1}.
    tokio::time::sleep(Duration::from_millis(350)).await;
    let (status, body) = get_json(
        &client,
        &format!(
            "{}/api/v1/nodes/{}/requests/{}",
            node_a.base_url(),
            peer_id,
            r1
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let reconciled: Operation = serde_json::from_value(body).unwrap();
    assert_eq!(reconciled.request_id.as_deref(), Some(r1.as_str()));
    assert_eq!(reconciled.state, "succeeded");
    assert_eq!(state.post_count.load(Ordering::SeqCst), 1);

    let _ = mock_tx.send(());
    let _ = mock_task.await;
    node_a.shutdown_server().await;
}

#[tokio::test]
async fn duplicate_uuid_conflict_and_incompatible_api_major_rejected() {
    let mut node_a = TestNode::spawn("node-a", None).await;
    let client = http_client();

    // 1. Two distinct instances with the same peer node_id -> Conflict + 409 identity_conflict.
    let dup_peer_id = Uuid::new_v4().to_string();
    node_a.peers.register_static_peer(
        dup_peer_id.clone(),
        "dup-1.local.".into(),
        "dup-1".into(),
        API_VERSION.into(),
        Ipv4Addr::LOCALHOST,
        19001,
    );
    node_a.peers.register_static_peer(
        dup_peer_id.clone(),
        "dup-2.local.".into(),
        "dup-2".into(),
        API_VERSION.into(),
        Ipv4Addr::LOCALHOST,
        19002,
    );

    let (status, body) = get_json(&client, &format!("{}/api/v1/nodes", node_a.base_url())).await;
    assert_eq!(status, StatusCode::OK);
    let nodes: NodesPayload = serde_json::from_value(body).unwrap();
    let dup_summary = nodes
        .nodes
        .iter()
        .find(|n| n.node_id == dup_peer_id)
        .unwrap();
    assert_eq!(dup_summary.status, PeerStatus::Conflict);

    let (status, body) = post_json(
        &client,
        &format!(
            "{}/api/v1/nodes/{}/environments/{}/start",
            node_a.base_url(),
            dup_peer_id,
            node_a.env_id
        ),
        serde_json::json!({ "request_id": Uuid::new_v4().to_string() }),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["code"], "identity_conflict");

    // 2. Remote instance claiming local_node_id -> Conflict + 409 identity_conflict.
    node_a.peers.register_static_peer(
        node_a.node_id.clone(),
        "imposter.local.".into(),
        "imposter".into(),
        API_VERSION.into(),
        Ipv4Addr::LOCALHOST,
        19003,
    );
    let (_, body) = get_json(&client, &format!("{}/api/v1/nodes", node_a.base_url())).await;
    let nodes: NodesPayload = serde_json::from_value(body).unwrap();
    let local_conflict = nodes
        .nodes
        .iter()
        .find(|n| n.node_id == node_a.node_id && !n.is_local)
        .unwrap();
    assert_eq!(local_conflict.status, PeerStatus::Conflict);

    let err = node_a
        .peers
        .forward_post(
            &node_a.node_id,
            &format!("environments/{}/start", node_a.env_id),
            serde_json::json!({ "request_id": Uuid::new_v4().to_string() }),
        )
        .await
        .unwrap_err();
    assert_eq!(err.status, StatusCode::CONFLICT);
    assert_eq!(err.code, "identity_conflict");

    // 3. Peer with incompatible API major version "2.0" -> Incompatible + 503 peer_offline.
    let incompat_id = Uuid::new_v4().to_string();
    node_a.peers.register_static_peer(
        incompat_id.clone(),
        "v2-peer.local.".into(),
        "v2-peer".into(),
        "2.0".into(),
        Ipv4Addr::LOCALHOST,
        19004,
    );
    let (_, body) = get_json(&client, &format!("{}/api/v1/nodes", node_a.base_url())).await;
    let nodes: NodesPayload = serde_json::from_value(body).unwrap();
    let incompat_summary = nodes
        .nodes
        .iter()
        .find(|n| n.node_id == incompat_id)
        .unwrap();
    assert_eq!(incompat_summary.status, PeerStatus::Incompatible);

    let (status, body) = post_json(
        &client,
        &format!(
            "{}/api/v1/nodes/{}/environments/{}/start",
            node_a.base_url(),
            incompat_id,
            node_a.env_id
        ),
        serde_json::json!({ "request_id": Uuid::new_v4().to_string() }),
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(body["code"], "peer_offline");

    node_a.shutdown_server().await;
}

#[tokio::test]
async fn sse_events_deliver_updates_and_enforce_origin_guards() {
    let mut node = TestNode::spawn("node-sse", None).await;
    let client = http_client();
    let events_url = format!("{}/api/v1/events", node.base_url());

    // Origin, Sec-Fetch-Site, and Host guards must return 403.
    let mut bad_origin_headers = HeaderMap::new();
    bad_origin_headers.insert("origin", "http://evil.test".parse().unwrap());
    let resp = client
        .get(&events_url)
        .headers(bad_origin_headers)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 403);

    let mut cross_site_headers = HeaderMap::new();
    cross_site_headers.insert("sec-fetch-site", "cross-site".parse().unwrap());
    let resp = client
        .get(&events_url)
        .headers(cross_site_headers)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 403);

    let mut foreign_host_headers = HeaderMap::new();
    foreign_host_headers.insert("host", "evil.test".parse().unwrap());
    let resp = client
        .get(&events_url)
        .headers(foreign_host_headers)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 403);

    // Open streaming SSE connection with allowed Host/Origin.
    let mut sse_resp = client
        .get(&events_url)
        .header("origin", format!("http://{}", node.addr))
        .send()
        .await
        .unwrap();
    assert_eq!(sse_resp.status().as_u16(), 200);

    // Trigger a local operation.
    let (status, body) = post_json(
        &client,
        &format!(
            "{}/api/v1/local/environments/{}/start",
            node.base_url(),
            node.env_id
        ),
        serde_json::json!({
            "request_id": Uuid::new_v4().to_string(),
            "version": "v1",
            "model": node.m1_id,
        }),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let op: Operation = serde_json::from_value(body).unwrap();

    // Read SSE chunks until operation_changed and snapshot_changed events arrive.
    let expected_boot = node.events.boot_id().to_owned();
    let mut buffer = String::new();
    let mut parsed_events: Vec<SseEvent> = Vec::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < deadline {
        let has_op = parsed_events.iter().any(|e| {
            e.event == "operation_changed" && e.operation_id.as_deref() == Some(op.id.as_str())
        });
        let has_snap = parsed_events.iter().any(|e| e.event == "snapshot_changed");
        if has_op && has_snap {
            break;
        }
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
                    {
                        parsed_events.push(ev);
                    }
                }
            }
        }
    }

    assert!(
        parsed_events
            .iter()
            .any(|e| e.event == "operation_changed"
                && e.operation_id.as_deref() == Some(op.id.as_str())),
        "expected operation_changed event, got: {parsed_events:?}"
    );
    assert!(
        parsed_events.iter().any(|e| e.event == "snapshot_changed"),
        "expected snapshot_changed event, got: {parsed_events:?}"
    );
    let mut last_rev = 0;
    for ev in &parsed_events {
        assert_eq!(ev.boot_id, expected_boot);
        assert!(
            ev.revision > last_rev,
            "revisions must be strictly monotonic"
        );
        last_rev = ev.revision;
    }

    wait_local_op_idle(&client, &node, &op.id).await;
    drop(sse_resp);
    node.shutdown_server().await;
}
