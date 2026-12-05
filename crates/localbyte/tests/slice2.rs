use axum::{
    body::Body,
    http::{Request, StatusCode},
};
use localbyte::{
    api,
    config::Config,
    docker::{Backend, Container},
    operations::Manager,
};
use localbyte_protocol::{Command, Status};
use std::{
    io::{Read, Write},
    net::TcpListener,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};
use tower::ServiceExt;

struct Fixture {
    _dir: tempfile::TempDir,
    config: Config,
}
impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("model.gguf"), b"fake").unwrap();
        std::fs::write(dir.path().join("compose.yml"), b"services: {}").unwrap();
        std::fs::write(dir.path().join("runner"), b"fake").unwrap();
        let mut c: Config = toml::from_str(include_str!("single.example.toml")).unwrap();
        c.environment.models_host_path = dir.path().to_str().unwrap().into();
        c.environment.model = "model.gguf".into();
        c.environment.compose_file = dir.path().join("compose.yml").to_str().unwrap().into();
        c.runner_binary = dir.path().join("runner").to_str().unwrap().into();
        c.validate().unwrap();
        Self {
            _dir: dir,
            config: c,
        }
    }
}
struct Fake {
    status: Mutex<Status>,
    running: AtomicBool,
    health: AtomicBool,
    fail_stop: AtomicBool,
    fail_start_reply: AtomicBool,
    fail_connect: AtomicBool,
    conflict: AtomicBool,
    exit_on_health: AtomicBool,
    health_url: Option<String>,
}
impl Fake {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            status: Mutex::new(Status::default()),
            running: AtomicBool::new(false),
            health: AtomicBool::new(true),
            fail_stop: AtomicBool::new(false),
            fail_start_reply: AtomicBool::new(false),
            fail_connect: AtomicBool::new(false),
            conflict: AtomicBool::new(false),
            exit_on_health: AtomicBool::new(false),
            health_url: None,
        })
    }
}
impl Backend for Fake {
    fn container(&self, start: bool) -> Result<Container, String> {
        if start {
            self.running.store(true, Ordering::SeqCst);
        }
        Ok(Container {
            id: "fake-container".into(),
            running: self.running.load(Ordering::SeqCst),
        })
    }
    fn connect(&self, _: &Container, _: bool) -> Result<(), String> {
        if self.fail_connect.load(Ordering::SeqCst) {
            Err("ownership lost".into())
        } else {
            Ok(())
        }
    }
    fn request(&self, _: &Container, command: Command) -> Result<Status, String> {
        let mut s = self.status.lock().unwrap();
        match command {
            Command::Status => {}
            Command::Start { launch } => {
                assert!(s.pid.is_none(), "never replace a live workload");
                s.generation += 1;
                s.pid = Some(42);
                s.state = "running".into();
                s.launch = Some(launch);
                if self.fail_start_reply.load(Ordering::SeqCst) {
                    return Err("lost start reply".into());
                }
            }
            Command::Stop { .. } => {
                if self.fail_stop.load(Ordering::SeqCst) {
                    return Err("cleanup failed".into());
                }
                s.pid = None;
                s.state = "stopped".into();
            }
            _ => panic!("no container/runner shutdown in Slice 2"),
        }
        Ok(s.clone())
    }
    fn preflight(&self, _: &Container, _: &localbyte_protocol::Launch) -> Result<(), String> {
        if self.conflict.load(Ordering::SeqCst) {
            Err("occupied port / unmanaged server".into())
        } else {
            Ok(())
        }
    }
    fn healthy(&self) -> bool {
        if self.exit_on_health.load(Ordering::SeqCst) {
            let mut s = self.status.lock().unwrap();
            s.pid = None;
            s.state = "stopped".into();
        }
        if let Some(url) = &self.health_url {
            return reqwest::blocking::get(url).is_ok_and(|r| r.status().as_u16() == 200);
        }
        self.health.load(Ordering::SeqCst)
    }
}
fn wait(m: &Arc<Manager>, id: &str) -> localbyte::operations::Operation {
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        let op = m.operation(id).unwrap();
        if op.state != "running" {
            return op;
        }
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(10));
    }
}
#[test]
fn inventory_groups_and_launch_revalidation() {
    let f = Fixture::new();
    let root = f._dir.path();
    let put = |name: &str| std::fs::write(root.join(name), b"GGUF fake").unwrap();
    put("split-00001-of-00002.gguf");
    put("split-00002-of-00002.gguf");
    put("missing-00001-of-00002.gguf");
    put("bad-00000-of-00001.gguf");
    put("mixed-00001-of-00001.gguf");
    put("mixed-00002-of-00002.gguf");
    put("malformed-00001-of-00001.gguf");
    put("malformed-00002-of-xxxxx.gguf");
    put("odd-1-of-2.gguf");
    put("empty-00001-of-00002.gguf");
    std::fs::write(root.join("empty-00002-of-00002.gguf"), b"").unwrap();
    std::os::unix::fs::symlink("model.gguf", root.join("alias.gguf")).unwrap();
    std::os::unix::fs::symlink("/etc", root.join("outside")).unwrap();
    let models = localbyte::models::inventory(&f.config.environment).unwrap();
    assert_eq!(models.len(), 2, "{models:?}");
    let group = models.iter().find(|m| m.files.len() == 2).unwrap();
    let launch = f
        .config
        .environment
        .launch_selection("installed", &group.id)
        .unwrap();
    assert_eq!(
        launch.args.last().unwrap(),
        "/workspace/models/split-00001-of-00002.gguf"
    );
    std::fs::remove_file(root.join("split-00002-of-00002.gguf")).unwrap();
    assert!(
        f.config
            .environment
            .launch_selection("installed", &group.id)
            .is_err()
    );
    let id = localbyte::models::model_id("model.gguf");
    std::fs::remove_file(root.join("model.gguf")).unwrap();
    std::os::unix::fs::symlink("/etc/passwd", root.join("model.gguf")).unwrap();
    assert!(
        f.config
            .environment
            .launch_selection("installed", &id)
            .is_err()
    );
    assert!(
        f.config
            .environment
            .launch_selection("/bin/sh", &id)
            .is_err()
    );
}
#[test]
fn switching_versions_models_failure_busy_and_reconnect() {
    use localbyte::operations::Selection;
    let mut f = Fixture::new();
    std::fs::write(f._dir.path().join("second.gguf"), b"fake").unwrap();
    let mut second = f.config.environment.versions[0].clone();
    second.id = "second".into();
    second.executable = "/fake/second-server".into();
    second.args = vec!["--different-literal".into()];
    second.env.clear();
    second.working_directory = "/fake".into();
    f.config.environment.versions.push(second);
    f.config.environment.startup_timeout_secs = 1;
    f.config.validate().unwrap();
    let fake = Fake::new();
    let m = Manager::new(f.config.clone(), fake.clone());
    let op = m.submit("start").unwrap();
    assert_eq!(wait(&m, &op.id).state, "succeeded");
    let select = Selection {
        version: "second".into(),
        model: localbyte::models::model_id("second.gguf"),
    };
    assert!(
        m.submit_selection(
            "start",
            Some(Selection {
                version: "/bin/sh".into(),
                model: select.model.clone()
            })
        )
        .is_err()
    );
    assert_eq!(fake.status.lock().unwrap().generation, 1);
    let op = m.submit_selection("start", Some(select.clone())).unwrap();
    assert_eq!(wait(&m, &op.id).state, "succeeded");
    let s = m.snapshot();
    assert_eq!(s.active.unwrap().version, "second");
    assert_eq!(s.requested.unwrap().model, select.model);
    let state = fake.status.lock().unwrap().clone();
    assert_eq!(state.generation, 2);
    let l = state.launch.unwrap();
    assert_eq!(l.executable, "/fake/second-server");
    assert_eq!(l.cwd, "/fake");
    assert_eq!(&l.args[..1], &["--different-literal"]);
    assert_eq!(l.env.len(), 1, "no per-version defaults merged, only nonce");
    let reconnect = Manager::new(f.config.clone(), fake.clone());
    assert_eq!(reconnect.snapshot().active.unwrap().version, "second");
    assert_eq!(fake.status.lock().unwrap().generation, 2);
    fake.health.store(false, Ordering::SeqCst);
    let op = m.submit("start").unwrap();
    assert!(
        m.submit_selection("start", Some(select))
            .unwrap_err()
            .contains("busy")
    );
    let during = m.snapshot();
    assert!(during.active.is_none());
    assert_eq!(wait(&m, &op.id).state, "failed");
    let after = m.snapshot();
    assert_eq!(after.server, "stopped");
    assert!(after.active.is_none());
    assert!(after.operation.unwrap().error.is_some());
    assert_eq!(fake.status.lock().unwrap().generation, 3, "no rollback");
    assert!(fake.running.load(Ordering::SeqCst));
}
#[test]
fn config_validation_and_model_containment() {
    let f = Fixture::new();
    let mut c;
    let raw = include_str!("single.example.toml").replace("startup_timeout_secs = 300", "");
    let defaults: Config = toml::from_str(&raw).unwrap();
    assert_eq!(defaults.environment.startup_timeout_secs, 300);
    for flag in ["-m", "--model=/tmp/x", "-m/tmp/x"] {
        c = f.config.clone();
        c.environment.versions[0].args.push(flag.into());
        assert!(c.validate().is_err());
    }
    for model in ["../model.gguf", "/tmp/model.gguf", "x.txt", "./model.gguf"] {
        c = f.config.clone();
        c.environment.model = model.into();
        assert!(c.validate().is_err());
    }
    c = f.config.clone();
    c.environment
        .versions
        .push(c.environment.versions[0].clone());
    assert!(c.validate().is_err(), "duplicate version IDs");
    c = f.config.clone();
    c.environment.versions.clear();
    assert!(c.validate().is_err(), "versions required");
    c = f.config.clone();
    c.environment.versions[0].working_directory = "relative".into();
    assert!(c.validate().is_err());
    c = f.config.clone();
    c.environment.versions[0]
        .env
        .insert(localbyte::config::LAUNCH_ID.into(), "spoof".into());
    assert!(c.validate().is_err());
    c = f.config.clone();
    c.environment.health_url = "http://example.org:8080/health".into();
    assert!(c.validate().is_err());
    c = f.config.clone();
    c.environment.startup_timeout_secs = 0;
    assert!(c.validate().is_err());
    c = f.config.clone();
    c.node.allowed_hosts = vec!["*.example.org".into()];
    assert!(c.validate().is_err());
    std::os::unix::fs::symlink("/etc/passwd", f._dir.path().join("escape.gguf")).unwrap();
    c = f.config.clone();
    c.environment.model = "escape.gguf".into();
    assert!(c.validate().is_err());
    assert!(
        toml::from_str::<Config>(&format!(
            "unknown = 1\n{}",
            include_str!("single.example.toml")
        ))
        .is_err()
    );
}
#[test]
fn start_ready_reconnect_stop_leaves_container_and_direct_launch_contract() {
    let f = Fixture::new();
    let fake = Fake::new();
    let m = Manager::new(f.config.clone(), fake.clone());
    assert_eq!(m.snapshot().container, "stopped");
    let op = m.submit("start").unwrap();
    assert_eq!(wait(&m, &op.id).state, "succeeded");
    let s = m.snapshot();
    assert_eq!(s.server, "ready");
    let launch = s.runner.unwrap().launch.unwrap();
    assert_eq!(launch.args[launch.args.len() - 2], "--model");
    assert_eq!(launch.args.last().unwrap(), "/workspace/models/model.gguf");
    let mut env = launch.env.clone();
    assert_eq!(env.remove(localbyte::config::LAUNCH_ID).unwrap().len(), 32);
    assert_eq!(env, f.config.environment.versions[0].env);
    assert_eq!(
        launch.cwd,
        f.config.environment.versions[0].working_directory
    );
    let reconnected = Manager::new(f.config.clone(), fake.clone());
    assert_eq!(reconnected.snapshot().server, "ready");
    assert_eq!(fake.status.lock().unwrap().generation, 1);
    let op = reconnected.submit("start").unwrap();
    assert_eq!(wait(&reconnected, &op.id).state, "succeeded");
    assert_eq!(fake.status.lock().unwrap().generation, 2);
    let op = reconnected.submit("stop").unwrap();
    assert_eq!(wait(&reconnected, &op.id).state, "succeeded");
    assert_eq!(reconnected.snapshot().server, "stopped");
    assert!(fake.running.load(Ordering::SeqCst));
}
#[test]
fn timeout_busy_and_cleanup_failure_are_not_false_success() {
    let mut f = Fixture::new();
    f.config.environment.startup_timeout_secs = 1;
    let fake = Fake::new();
    fake.health.store(false, Ordering::SeqCst);
    let m = Manager::new(f.config.clone(), fake.clone());
    let op = m.submit("start").unwrap();
    assert!(m.submit("stop").unwrap_err().contains("busy"));
    assert!(wait(&m, &op.id).error.unwrap().contains("timed out"));
    assert!(fake.status.lock().unwrap().pid.is_none());
    assert!(fake.running.load(Ordering::SeqCst));
    fake.fail_stop.store(true, Ordering::SeqCst);
    let op = m.submit("start").unwrap();
    assert!(
        wait(&m, &op.id)
            .error
            .unwrap()
            .contains("cleanup unconfirmed")
    );
    assert!(fake.status.lock().unwrap().pid.is_some());
    assert_ne!(m.snapshot().server, "stopped");
    let op = m.submit("start").unwrap();
    assert_eq!(wait(&m, &op.id).state, "failed");
    assert_eq!(fake.status.lock().unwrap().generation, 2);
}
#[test]
fn child_exit_before_readiness_fails_and_does_not_claim_active_model() {
    let f = Fixture::new();
    let fake = Fake::new();
    fake.exit_on_health.store(true, Ordering::SeqCst);
    let m = Manager::new(f.config.clone(), fake.clone());
    let op = m.submit("start").unwrap();
    assert!(
        wait(&m, &op.id)
            .error
            .unwrap()
            .contains("exited before readiness")
    );
    assert_eq!(m.snapshot().server, "stopped");
    assert!(fake.status.lock().unwrap().pid.is_none());
    assert!(fake.running.load(Ordering::SeqCst));
}
#[test]
fn lost_start_reply_is_reconciled_without_replaying_and_conflicts_do_not_launch() {
    let f = Fixture::new();
    let fake = Fake::new();
    fake.fail_start_reply.store(true, Ordering::SeqCst);
    let m = Manager::new(f.config.clone(), fake.clone());
    let op = m.submit("start").unwrap();
    assert_eq!(wait(&m, &op.id).state, "failed");
    assert_eq!(fake.status.lock().unwrap().generation, 1);
    assert!(fake.status.lock().unwrap().pid.is_none());
    fake.conflict.store(true, Ordering::SeqCst);
    let op = m.submit("start").unwrap();
    assert!(wait(&m, &op.id).error.unwrap().contains("occupied"));
    assert_eq!(fake.status.lock().unwrap().generation, 1);
    fake.fail_connect.store(true, Ordering::SeqCst);
    assert_eq!(m.snapshot().server, "unknown");
}
#[test]
fn successful_health_from_fake_http_server_still_requires_owned_liveness() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let stopped = stop.clone();
    listener.set_nonblocking(true).unwrap();
    let server = thread::spawn(move || {
        while !stopped.load(Ordering::SeqCst) {
            if let Ok((mut stream, _)) = listener.accept() {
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
    let f = Fixture::new();
    let mut fake = Fake::new();
    Arc::get_mut(&mut fake).unwrap().health_url = Some(format!("http://{address}/health"));
    let m = Manager::new(f.config.clone(), fake.clone());
    let op = m.submit("start").unwrap();
    assert_eq!(wait(&m, &op.id).state, "succeeded");
    fake.exit_on_health.store(true, Ordering::SeqCst);
    assert_ne!(m.snapshot().server, "ready");
    stop.store(true, Ordering::SeqCst);
    server.join().unwrap();
}
#[tokio::test]
async fn api_switch_and_failed_load_do_not_restore_previous_selection() {
    let mut f = Fixture::new();
    let mut second = f.config.environment.versions[0].clone();
    second.id = "second".into();
    f.config.environment.versions.push(second);
    f.config.environment.startup_timeout_secs = 1;
    let fake = Fake::new();
    let manager = Manager::new(f.config, fake.clone());
    let app = api::router(manager.clone());
    let request = |version: &str| {
        Request::builder().method("POST")
        .uri("/api/v1/local/environments/llama-main/start")
        .header("host", "localhost:9140").header("content-type", "application/json")
        .header("x-localbyte-request", "1")
        .body(Body::from(serde_json::json!({"version":version,"model":localbyte::models::model_id("model.gguf")}).to_string())).unwrap()
    };
    for (i, version) in ["installed", "second"].into_iter().enumerate() {
        let r = app.clone().oneshot(request(version)).await.unwrap();
        assert_eq!(r.status(), StatusCode::ACCEPTED);
        assert_eq!(
            wait(&manager, &format!("llama-main-{}", i + 1)).state,
            "succeeded"
        );
        assert_eq!(manager.snapshot().active.unwrap().version, version);
    }
    fake.health.store(false, Ordering::SeqCst);
    let r = app.clone().oneshot(request("installed")).await.unwrap();
    assert_eq!(r.status(), StatusCode::ACCEPTED);
    let r = app.oneshot(request("second")).await.unwrap();
    assert_eq!(r.status(), StatusCode::CONFLICT);
    assert_eq!(wait(&manager, "llama-main-3").state, "failed");
    let s = manager.snapshot();
    assert_eq!(s.server, "stopped");
    assert!(s.active.is_none());
    assert_eq!(s.requested.unwrap().version, "installed");
    assert_eq!(fake.status.lock().unwrap().generation, 3);
}
#[tokio::test]
async fn http_guards_inputs_operations_and_embedded_assets() {
    let f = Fixture::new();
    let fake = Fake::new();
    fake.health.store(false, Ordering::SeqCst);
    let manager = Manager::new(f.config.clone(), fake.clone());
    let app = api::router(manager.clone());
    let req =
        |method: &str, path: &str, host: &str, origin: Option<&str>, custom: bool, body: &str| {
            let mut builder = Request::builder()
                .method(method)
                .uri(path)
                .header("host", host)
                .header("content-type", "application/json");
            if let Some(origin) = origin {
                builder = builder.header("origin", origin);
            }
            if custom {
                builder = builder.header("x-localbyte-request", "1");
            }
            builder.body(Body::from(body.to_owned())).unwrap()
        };
    for (host, origin, custom) in [
        ("evil.test", None, true),
        ("localhost:9140", Some("http://evil.test"), true),
        ("localhost:9140", Some("null"), true),
        ("localhost:9140", None, false),
    ] {
        let r = app
            .clone()
            .oneshot(req(
                "POST",
                "/api/v1/local/environments/llama-main/start",
                host,
                origin,
                custom,
                "{}",
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::FORBIDDEN);
    }
    for path in [
        "/",
        "/app.js",
        "/style.css",
        "/api/v1/local/snapshot",
        "/api/v1/distribution",
    ] {
        let r = app
            .clone()
            .oneshot(req("GET", path, "localhost:9140", None, false, ""))
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::OK);
        assert!(r.headers().get("content-security-policy").is_some());
        assert!(r.headers().get("access-control-allow-origin").is_none());
    }
    for path in [
        "/api/v1/distribution",
        "/api/v1/distribution/localbyte.tar.gz",
    ] {
        for (host, origin) in [
            ("evil.test", None),
            ("localhost:9140", Some("http://evil.test")),
        ] {
            let response = app
                .clone()
                .oneshot(req("GET", path, host, origin, false, ""))
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::FORBIDDEN);
        }
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(path)
                    .header("host", "localhost:9140")
                    .header("sec-fetch-site", "cross-site")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        let response = app
            .clone()
            .oneshot(req("POST", path, "localhost:9140", None, true, "{}"))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::METHOD_NOT_ALLOWED);
    }
    let unavailable = app
        .clone()
        .oneshot(req(
            "GET",
            "/api/v1/distribution/localbyte.tar.gz",
            "localhost:9140",
            None,
            false,
            "",
        ))
        .await
        .unwrap();
    assert_eq!(unavailable.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(unavailable.headers()["cache-control"], "no-store");
    assert_eq!(unavailable.headers()["x-content-type-options"], "nosniff");
    for path in [
        "/api/v1/distribution/etc/passwd",
        "/api/v1/distribution/config.toml",
        "/api/v1/distribution/node-id",
    ] {
        assert_eq!(
            app.clone()
                .oneshot(req("GET", path, "localhost:9140", None, false, ""))
                .await
                .unwrap()
                .status(),
            StatusCode::NOT_FOUND
        );
    }
    let path = "/api/v1/local/environments/llama-main/start";
    for input in [
        r#"{"version":"unknown","model":"anything"}"#,
        r#"{"version":"installed","model":"../../etc/passwd"}"#,
        r#"{"version":"installed"}"#,
    ] {
        let r = app
            .clone()
            .oneshot(req("POST", path, "localhost:9140", None, true, input))
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::UNPROCESSABLE_ENTITY);
    }
    let r = app
        .clone()
        .oneshot(req(
            "POST",
            path,
            "localhost:9140",
            None,
            true,
            "{\"executable\":\"/bin/sh\"}",
        ))
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let r = app
        .clone()
        .oneshot(req(
            "POST",
            path,
            "localhost:9140",
            None,
            true,
            &"x".repeat(2048),
        ))
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::PAYLOAD_TOO_LARGE);
    let r = app
        .clone()
        .oneshot(req(
            "POST",
            "/api/v1/local/environments/other/start",
            "localhost:9140",
            None,
            true,
            "{}",
        ))
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::NOT_FOUND);
    let r = app
        .clone()
        .oneshot(req(
            "POST",
            path,
            "localhost:9140",
            Some("http://localhost:9140"),
            true,
            &serde_json::json!({"version":"installed", "model": localbyte::models::model_id("model.gguf")}).to_string(),
        ))
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::ACCEPTED);
    let r = app
        .clone()
        .oneshot(req("POST", path, "localhost:9140", None, true, "{}"))
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::CONFLICT);
    let r = app
        .clone()
        .oneshot(req(
            "GET",
            "/api/v1/local/operations/llama-main-1",
            "localhost:9140",
            None,
            false,
            "",
        ))
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    // End the fake operation promptly; never leave background tests running.
    fake.health.store(true, Ordering::SeqCst);
    tokio::task::spawn_blocking(move || wait(&manager, "llama-main-1"))
        .await
        .unwrap();
}
