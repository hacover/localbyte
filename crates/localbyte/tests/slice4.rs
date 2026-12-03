//! Multi-environment tests use only isolated in-memory containers, never Docker/GPU.
use localbyte::{
    config::Config,
    docker::{Backend, Container},
    operations::Operation,
    workstation::{Fleet, Project, Workstation},
};
use localbyte_protocol::{Command, Status};
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

struct Fake {
    service: String,
    container: Mutex<Container>,
    status: Mutex<Status>,
    all: Arc<Mutex<Vec<Arc<Fake>>>>,
    calls: Arc<Mutex<Vec<String>>>,
    block: AtomicBool,
    entered: AtomicBool,
    block_observation: AtomicBool,
    observation_entered: AtomicBool,
    observation_failure: AtomicBool,
    stop_failure: AtomicBool,
    recreate: AtomicBool,
}
impl Backend for Fake {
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
            Command::Stop { .. } => {
                self.calls
                    .lock()
                    .unwrap()
                    .push(format!("server-stop:{}", self.service));
                self.entered.store(true, Ordering::SeqCst);
                while self.block.load(Ordering::SeqCst) {
                    thread::sleep(Duration::from_millis(1));
                }
                if self.stop_failure.load(Ordering::SeqCst) {
                    return Err("owned cleanup unconfirmed".into());
                }
                *self.status.lock().unwrap() = Status::default();
            }
            Command::Status => {
                self.observation_entered.store(true, Ordering::SeqCst);
                while self.block_observation.load(Ordering::SeqCst) {
                    thread::sleep(Duration::from_millis(1));
                }
                if self.observation_failure.load(Ordering::SeqCst) {
                    return Err("status transport failed".into());
                }
            }
            Command::Start { launch } => {
                self.calls
                    .lock()
                    .unwrap()
                    .push(format!("server-start:{}", self.service));
                *self.status.lock().unwrap() = Status {
                    state: "running".into(),
                    pid: Some(123),
                    generation: 1,
                    launch: Some(launch),
                    ..Default::default()
                };
            }
            _ => {}
        }
        Ok(self.status.lock().unwrap().clone())
    }
    fn preflight(&self, _: &Container, _: &localbyte_protocol::Launch) -> Result<(), String> {
        Ok(())
    }
    fn healthy(&self) -> bool {
        true
    }
    fn compose_control(&self, service: Option<&str>, start: bool) -> Result<(), String> {
        self.calls
            .lock()
            .unwrap()
            .push(format!("compose:{}:{}", service.unwrap_or("*"), start));
        for f in self.all.lock().unwrap().iter() {
            if service.is_none_or(|s| f.service == s) {
                let mut c = f.container.lock().unwrap();
                c.running = start;
                if self.recreate.swap(false, Ordering::SeqCst) {
                    c.id = "replacement".into();
                    *f.status.lock().unwrap() = Status::default();
                }
            }
        }
        Ok(())
    }
}
struct Fixture {
    _dir: tempfile::TempDir,
    fleet: Arc<Fleet>,
    fakes: Vec<Arc<Fake>>,
}
impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        for file in ["one.yml", "two.yml", "runner", "model.gguf"] {
            std::fs::write(root.join(file), b"fake").unwrap();
        }
        let mut legacy: Config = toml::from_str(include_str!("single.example.toml")).unwrap();
        legacy.runner_binary = root.join("runner").to_str().unwrap().into();
        legacy.environment.models_host_path = root.to_str().unwrap().into();
        legacy.environment.model = "model.gguf".into();
        let mut w = Workstation {
            node: legacy.node,
            runner_binary: legacy.runner_binary,
            projects: vec![],
            environments: vec![],
        };
        let calls = Arc::new(Mutex::new(vec![]));
        let groups: Vec<_> = (0..2).map(|_| Arc::new(Mutex::new(vec![]))).collect();
        let mut fakes = vec![];
        for (index, (id, project, service, port)) in [
            ("z", "one", "service-z", 8080),
            ("a", "one", "service-a", 8081),
            ("independent", "two", "service-other", 8082),
        ]
        .into_iter()
        .enumerate()
        {
            let mut e = legacy.environment.clone();
            e.id = id.into();
            e.project = project.into();
            e.service = service.into();
            e.compose_file.clear();
            e.project_name.clear();
            e.inference_port = port;
            e.health_url = format!("http://127.0.0.1:{port}/health");
            w.environments.push(e);
            let group = if index < 2 { 0 } else { 1 };
            let f = Arc::new(Fake {
                service: service.into(),
                container: Mutex::new(Container {
                    id: format!("container-{id}"),
                    running: true,
                }),
                status: Mutex::new(Status::default()),
                all: groups[group].clone(),
                calls: calls.clone(),
                block: AtomicBool::new(false),
                entered: AtomicBool::new(false),
                block_observation: AtomicBool::new(false),
                observation_entered: AtomicBool::new(false),
                observation_failure: AtomicBool::new(false),
                stop_failure: AtomicBool::new(false),
                recreate: AtomicBool::new(false),
            });
            groups[group].lock().unwrap().push(f.clone());
            fakes.push(f);
        }
        for id in ["one", "two"] {
            w.projects.push(Project {
                id: id.into(),
                project_name: format!("compose-{id}"),
                compose_file: root.join(format!("{id}.yml")).to_str().unwrap().into(),
            });
        }
        let backends = fakes
            .iter()
            .map(|f| f.clone() as Arc<dyn Backend>)
            .collect();
        Self {
            _dir: dir,
            fleet: Fleet::new(w, backends).unwrap(),
            fakes,
        }
    }
}
fn until(mut predicate: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(8);
    while !predicate() {
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(5));
    }
}
fn wait(fleet: &Fleet, op: Operation) -> Operation {
    until(|| fleet.operation(&op.id).unwrap().state != "running");
    // Records are updated before guard drops; wait until the target gate is actually released.
    until(|| !fleet.snapshot().environments.iter().any(|e| e.busy));
    fleet.operation(&op.id).unwrap()
}
#[test]
fn concurrent_observations_do_not_advertise_mutation_busy() {
    let f = Fixture::new();
    // Reproduce an idle dashboard after a successful stop, with a slow status read.
    let op = f.fleet.submit_environment("a", "stop", None).unwrap();
    assert_eq!(wait(&f.fleet, op).state, "succeeded");
    let fake = &f.fakes[1]; // "a" is observed first in project "one".
    fake.observation_entered.store(false, Ordering::SeqCst);
    fake.block_observation.store(true, Ordering::SeqCst);
    let fleet = f.fleet.clone();
    let observer = thread::spawn(move || fleet.snapshot());
    until(|| fake.observation_entered.load(Ordering::SeqCst));

    let snapshot = f.fleet.snapshot();
    fake.block_observation.store(false, Ordering::SeqCst);
    let observed = observer.join().unwrap();

    for s in [&snapshot, &observed] {
        assert!(s.environments.iter().all(|e| !e.busy));
        assert!(s.projects.iter().all(|p| !p.busy));
        let a = s
            .environments
            .iter()
            .find(|e| e.environment == "a")
            .unwrap();
        assert_eq!(a.operation.as_ref().unwrap().state, "succeeded");
    }
    assert_eq!(observed.environments[0].server, "stopped");
    let op = f.fleet.submit_environment("a", "stop", None).unwrap();
    assert_eq!(wait(&f.fleet, op).state, "succeeded");
}

#[test]
fn overlapping_observations_preserve_completed_readiness_and_active() {
    let f = Fixture::new();
    let op = f.fleet.submit_environment("a", "start", None).unwrap();
    assert_eq!(wait(&f.fleet, op).state, "succeeded");
    let baseline = f
        .fleet
        .snapshot()
        .environments
        .into_iter()
        .find(|e| e.environment == "a")
        .unwrap();
    assert_eq!(baseline.server, "ready");
    assert!(baseline.active.is_some());
    let fake = &f.fakes[1];

    // Hold a real read after container inspection, while other dashboard/peer
    // reads must use the last completed observation, not an intermediate state.
    for fail in [false, true] {
        fake.observation_entered.store(false, Ordering::SeqCst);
        fake.block_observation.store(true, Ordering::SeqCst);
        fake.observation_failure.store(fail, Ordering::SeqCst);
        let fleet = f.fleet.clone();
        let observer = thread::spawn(move || fleet.snapshot());
        until(|| fake.observation_entered.load(Ordering::SeqCst));
        let overlapping: Vec<_> = (0..4).map(|_| f.fleet.snapshot()).collect();
        // Always release the held read before assertions, even on regression.
        fake.block_observation.store(false, Ordering::SeqCst);
        let completed = observer.join().unwrap();
        for snapshot in overlapping {
            assert!(snapshot.projects.iter().all(|p| !p.busy));
            let a = snapshot
                .environments
                .iter()
                .find(|e| e.environment == "a")
                .unwrap();
            assert!(!a.busy);
            assert_eq!(a.server, "ready");
            assert_eq!(
                serde_json::to_value(&a.active).unwrap(),
                serde_json::to_value(&baseline.active).unwrap()
            );
            assert_eq!(
                serde_json::to_value(&a.runner).unwrap(),
                serde_json::to_value(&baseline.runner).unwrap()
            );
            assert_eq!(a.error, None);
            assert_eq!(a.operation.as_ref().unwrap().state, "succeeded");
        }
        let a = completed
            .environments
            .iter()
            .find(|e| e.environment == "a")
            .unwrap();
        if fail {
            assert_eq!(a.container, "running");
            assert_eq!(a.server, "unknown");
            assert!(a.active.is_none());
            assert!(a.runner.is_none());
            assert_eq!(a.error.as_deref(), Some("status transport failed"));
        } else {
            assert_eq!(a.server, "ready");
            assert_eq!(
                serde_json::to_value(&a.active).unwrap(),
                serde_json::to_value(&baseline.active).unwrap()
            );
            assert_eq!(
                serde_json::to_value(&a.runner).unwrap(),
                serde_json::to_value(&baseline.runner).unwrap()
            );
        }
    }
    fake.observation_failure.store(false, Ordering::SeqCst);
    let recovered = f.fleet.snapshot();
    let a = recovered
        .environments
        .iter()
        .find(|e| e.environment == "a")
        .unwrap();
    assert_eq!(a.server, "ready");
    assert_eq!(
        serde_json::to_value(&a.active).unwrap(),
        serde_json::to_value(&baseline.active).unwrap()
    );
    assert!(a.error.is_none());
}

#[test]
fn idle_mutations_are_admitted_during_observation_and_drain_it_before_execution() {
    // Cover service Start, repeated server Stop, and both Compose control scopes.
    for (project_control, action) in [
        (false, "start"),
        (false, "stop"),
        (true, "start"),
        (true, "stop"),
    ] {
        let f = Fixture::new();
        let op = f.fleet.submit_environment("a", "stop", None).unwrap();
        assert_eq!(wait(&f.fleet, op).state, "succeeded");
        let fake = &f.fakes[1];
        fake.calls.lock().unwrap().clear();
        fake.observation_entered.store(false, Ordering::SeqCst);
        fake.block_observation.store(true, Ordering::SeqCst);
        let fleet = f.fleet.clone();
        let observer = thread::spawn(move || fleet.snapshot());
        until(|| fake.observation_entered.load(Ordering::SeqCst));

        let start = Instant::now();
        let accepted = if project_control {
            f.fleet.submit("one", None, action)
        } else {
            f.fleet.submit_environment("a", action, None)
        };
        let elapsed = start.elapsed();
        // Always release the fake read, including when admission regresses.
        if accepted.is_err() {
            fake.block_observation.store(false, Ordering::SeqCst);
            observer.join().unwrap();
            panic!("idle mutation rejected: {accepted:?}");
        }
        let op = accepted.unwrap();
        assert!(elapsed < Duration::from_millis(100));
        // Give the worker a chance to run while the observation is still held.
        thread::sleep(Duration::from_millis(20));
        assert!(
            fake.calls.lock().unwrap().is_empty(),
            "worker raced the observation"
        );
        assert!(
            f.fleet
                .snapshot()
                .projects
                .iter()
                .find(|p| p.project.id == "one")
                .unwrap()
                .busy
        );
        assert!(
            f.fleet
                .submit_environment("z", "stop", None)
                .unwrap_err()
                .contains("busy")
        );
        assert!(
            f.fleet
                .submit("one", None, "stop")
                .unwrap_err()
                .contains("busy")
        );
        assert_eq!(f.fleet.operation(&op.id).unwrap().state, "running");
        fake.block_observation.store(false, Ordering::SeqCst);
        observer.join().unwrap();
        assert_eq!(wait(&f.fleet, op).state, "succeeded");
        assert!(!fake.calls.lock().unwrap().is_empty());
        let snapshot = f.fleet.snapshot();
        let a = snapshot
            .environments
            .iter()
            .find(|e| e.environment == "a")
            .unwrap();
        assert_eq!(
            a.server,
            if !project_control && action == "start" {
                "ready"
            } else {
                "stopped"
            }
        );
        assert!(snapshot.projects.iter().all(|p| !p.busy));
    }
}

#[test]
fn project_environment_overlap_rejects_without_waiting_and_independent_projects_progress() {
    let f = Fixture::new();
    f.fakes[1].block.store(true, Ordering::SeqCst); // a sorts before z, regardless of config order
    let op = f.fleet.submit("one", None, "stop").unwrap();
    until(|| f.fakes[1].entered.load(Ordering::SeqCst));
    assert!(
        !f.fakes[0].entered.load(Ordering::SeqCst),
        "fixed ID ordering"
    );
    let start = Instant::now();
    assert!(
        f.fleet
            .submit_environment("z", "stop", None)
            .unwrap_err()
            .contains("busy")
    );
    assert!(
        f.fleet
            .submit("one", Some("service-z"), "start")
            .unwrap_err()
            .contains("busy")
    );
    assert!(
        f.fleet
            .submit("one", None, "stop")
            .unwrap_err()
            .contains("busy")
    );
    assert!(start.elapsed() < Duration::from_millis(100));
    let independent = f.fleet.submit("two", None, "stop").unwrap();
    until(|| f.fleet.operation(&independent.id).unwrap().state == "succeeded");
    f.fakes[1].block.store(false, Ordering::SeqCst);
    assert_eq!(wait(&f.fleet, op).state, "succeeded");
    let calls = f.fakes[0].calls.lock().unwrap().clone();
    let compose = calls.iter().rposition(|c| c == "compose:*:false").unwrap();
    for service in ["service-a", "service-z"] {
        assert!(
            calls
                .iter()
                .position(|c| c == &format!("server-stop:{service}"))
                .unwrap()
                < compose
        );
    }
    assert!(!f.fakes[0].container.lock().unwrap().running);
    assert_eq!(f.fakes[0].container.lock().unwrap().id, "container-z");
    let op = f.fleet.submit("one", None, "start").unwrap();
    assert_eq!(wait(&f.fleet, op).state, "succeeded");
    assert!(f.fakes[0].container.lock().unwrap().running);
    assert!(f.fakes[0].status.lock().unwrap().pid.is_none());
    assert!(!calls.iter().any(|c| c.starts_with("server-start:")));
}
#[test]
fn environment_operation_blocks_project_and_service_then_releases_all_gates() {
    let f = Fixture::new();
    f.fakes[0].block.store(true, Ordering::SeqCst);
    let op = f.fleet.submit_environment("z", "stop", None).unwrap();
    until(|| f.fakes[0].entered.load(Ordering::SeqCst));
    for service in [None, Some("service-a"), Some("service-z")] {
        assert!(
            f.fleet
                .submit("one", service, "stop")
                .unwrap_err()
                .contains("busy")
        );
    }
    assert!(
        f.fleet
            .submit_environment("a", "start", None)
            .unwrap_err()
            .contains("busy")
    );
    f.fakes[0].block.store(false, Ordering::SeqCst);
    assert_eq!(wait(&f.fleet, op).state, "succeeded");
    let op = f.fleet.submit("one", Some("service-z"), "stop").unwrap();
    assert_eq!(wait(&f.fleet, op).state, "succeeded");
    assert!(
        f.fakes[1].container.lock().unwrap().running,
        "service stop leaves sibling running"
    );
}
#[test]
fn failed_owned_stop_aborts_compose_does_not_restore_and_releases_gates() {
    let f = Fixture::new();
    f.fakes[0].stop_failure.store(true, Ordering::SeqCst);
    *f.fakes[0].status.lock().unwrap() = Status {
        state: "running".into(),
        pid: Some(123),
        ..Default::default()
    };
    let op = f.fleet.submit("one", None, "stop").unwrap();
    let failed = wait(&f.fleet, op);
    assert_eq!(failed.state, "failed");
    assert!(failed.error.unwrap().contains("cleanup unconfirmed"));
    let calls = f.fakes[0].calls.lock().unwrap().clone();
    assert_eq!(calls, ["server-stop:service-a", "server-stop:service-z"]);
    assert!(f.fakes[0].container.lock().unwrap().running);
    assert!(f.fakes[1].status.lock().unwrap().pid.is_none());
    f.fakes[0].stop_failure.store(false, Ordering::SeqCst);
    let op = f.fleet.submit("one", None, "stop").unwrap();
    assert_eq!(wait(&f.fleet, op).state, "succeeded");
}
#[test]
fn recreation_invalidates_identity_without_starting_or_replaying_server() {
    let f = Fixture::new();
    *f.fakes[0].status.lock().unwrap() = Status {
        state: "running".into(),
        pid: Some(123),
        ..Default::default()
    };
    f.fakes[0].recreate.store(true, Ordering::SeqCst);
    let op = f.fleet.submit("one", Some("service-z"), "start").unwrap();
    let failed = wait(&f.fleet, op);
    assert_eq!(failed.state, "failed");
    assert!(failed.error.unwrap().contains("container changed"));
    let snapshot = f.fleet.snapshot();
    let z = snapshot
        .environments
        .iter()
        .find(|e| e.environment == "z")
        .unwrap();
    assert_eq!(z.server, "stopped");
    assert!(z.active.is_none());
    assert!(z.runner.as_ref().unwrap().pid.is_none());
    assert_eq!(
        f.fakes[0].calls.lock().unwrap().as_slice(),
        ["compose:service-z:true"]
    );
}
#[tokio::test]
async fn multi_environment_http_routes_reject_unknown_input_and_enforce_shared_gates() {
    use axum::{
        body::Body,
        http::{Request, StatusCode},
    };
    use tower::ServiceExt;
    let f = Fixture::new();
    let app = localbyte::api::fleet_router(f.fleet.clone());
    let req = |path: &str, body: &str, origin: &str| {
        Request::builder()
            .method("POST")
            .uri(path)
            .header("host", "localhost:9140")
            .header("origin", origin)
            .header("content-type", "application/json")
            .header("x-localbyte-request", "1")
            .body(Body::from(body.to_owned()))
            .unwrap()
    };
    for (path, body, origin, code) in [
        (
            "/api/v1/local/projects/absent/start",
            "{}",
            "http://localhost:9140",
            StatusCode::NOT_FOUND,
        ),
        (
            "/api/v1/local/projects/one/services/absent/stop",
            "{}",
            "http://localhost:9140",
            StatusCode::NOT_FOUND,
        ),
        (
            "/api/v1/local/projects/one/start",
            "{\"path\":\"/tmp/evil\"}",
            "http://localhost:9140",
            StatusCode::UNPROCESSABLE_ENTITY,
        ),
        (
            "/api/v1/local/projects/one/stop",
            "{}",
            "http://evil",
            StatusCode::FORBIDDEN,
        ),
    ] {
        assert_eq!(
            app.clone()
                .oneshot(req(path, body, origin))
                .await
                .unwrap()
                .status(),
            code
        );
    }
    f.fakes[1].block.store(true, Ordering::SeqCst);
    let response = app
        .clone()
        .oneshot(req(
            "/api/v1/local/projects/one/stop",
            "{}",
            "http://localhost:9140",
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::ACCEPTED);
    until(|| f.fakes[1].entered.load(Ordering::SeqCst));
    for path in [
        "/api/v1/local/environments/a/start",
        "/api/v1/local/environments/z/stop",
        "/api/v1/local/projects/one/services/service-z/start",
    ] {
        assert_eq!(
            app.clone()
                .oneshot(req(path, "{}", "http://localhost:9140"))
                .await
                .unwrap()
                .status(),
            StatusCode::CONFLICT
        );
    }
    f.fakes[1].block.store(false, Ordering::SeqCst);
    until(|| f.fleet.snapshot().projects.iter().all(|p| !p.busy));
    let snapshot = f.fleet.snapshot();
    assert_eq!(snapshot.environments.len(), 3);
    assert_eq!(snapshot.projects.len(), 2);
    for id in ["a", "z"] {
        let e = snapshot
            .environments
            .iter()
            .find(|e| e.environment == id)
            .unwrap();
        assert_eq!(e.container, "stopped");
        assert_eq!(e.server, "stopped");
    }
}
#[test]
fn modern_config_and_legacy_migration_validate_references_and_unique_resources() {
    let f = Fixture::new();
    let root = f._dir.path();
    let text = include_str!("../../../config.example.toml")
        .replace(
            "/ws/localbyte/target/x86_64-unknown-linux-musl/release/localbyte-runner",
            root.join("runner").to_str().unwrap(),
        )
        .replace(
            "/home/user/o/env/llama-cpp/docker-compose.yml",
            root.join("one.yml").to_str().unwrap(),
        )
        .replace("/home/user/o/env/llama-cpp/models", root.to_str().unwrap())
        .replace("Spark-X2.6-4B-Q4_K_M.gguf", "model.gguf");
    let path = root.join("config.toml");
    std::fs::write(&path, &text).unwrap();
    let mut w = Workstation::load(&path).unwrap();
    assert_eq!(w.configs().unwrap()[0].environment.project, "llama");
    w.environments.push(w.environments[0].clone());
    assert!(w.configs().is_err());
    w.environments.pop();
    let mut second = w.environments[0].clone();
    second.id = "another".into();
    second.inference_port = 8081;
    second.health_url = "http://127.0.0.1:8081/health".into();
    w.environments.push(second);
    assert!(w.configs().unwrap_err().contains("project/service"));
    w.environments[1].service = "other-service".into();
    assert_eq!(w.configs().unwrap().len(), 2);
    w.environments[1].inference_port = 8080;
    assert!(w.configs().is_err());
    w.environments.pop();
    w.projects.push(w.projects[0].clone());
    assert!(w.configs().is_err());
    w.projects.pop();
    w.environments[0].project = "unknown".into();
    assert!(w.configs().is_err());
    std::fs::write(
        &path,
        text.replace("project = \"llama\"", "project = \"unknown\""),
    )
    .unwrap();
    assert!(
        Workstation::load(&path)
            .unwrap_err()
            .contains("unknown environment project")
    );
}
