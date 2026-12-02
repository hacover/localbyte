use crate::{
    config::Config,
    docker::{Backend, Container},
};
use localbyte_protocol::{Command, Status};
use serde::Serialize;
use std::{
    collections::VecDeque,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

#[derive(Clone, Debug, Serialize)]
pub struct Operation {
    pub id: String,
    pub action: String,
    pub state: String,
    pub error: Option<String>,
}
#[derive(Clone, Debug, Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Selection {
    pub version: String,
    pub model: String,
}
#[derive(Clone, Debug, Serialize)]
pub struct Snapshot {
    pub node: String,
    pub environment: String,
    pub project: String,
    pub service: String,
    pub version: String,
    pub model: String,
    pub requested: Option<Selection>,
    pub active: Option<Selection>,
    pub versions: Vec<String>,
    pub models: Vec<crate::models::Model>,
    pub inventory_error: Option<String>,
    pub container: String,
    pub server: String,
    pub busy: bool,
    pub error: Option<String>,
    pub runner: Option<Status>,
    pub operation: Option<Operation>,
}
pub struct Manager {
    pub config: Config,
    backend: Arc<dyn Backend>,
    busy: AtomicBool,
    pub(crate) project_gate: Arc<crate::workstation::ProjectGate>,
    next_id: AtomicU64,
    snapshot: Mutex<Snapshot>,
    operations: Mutex<VecDeque<Operation>>,
}
pub(crate) struct EnvironmentGate(Arc<Manager>);
struct Gate {
    _environment: EnvironmentGate,
    _project: crate::workstation::ProjectGuard,
}
impl Drop for EnvironmentGate {
    fn drop(&mut self) {
        self.0.busy.store(false, Ordering::Release);
    }
}
impl Manager {
    pub fn new(config: Config, backend: Arc<dyn Backend>) -> Arc<Self> {
        Self::with_project(config, backend, crate::workstation::ProjectGate::new())
    }
    pub(crate) fn with_project(
        config: Config,
        backend: Arc<dyn Backend>,
        project_gate: Arc<crate::workstation::ProjectGate>,
    ) -> Arc<Self> {
        let e = &config.environment;
        let snapshot = Snapshot {
            node: config.node.name.clone(),
            environment: e.id.clone(),
            project: if e.project.is_empty() {
                e.project_name.clone()
            } else {
                e.project.clone()
            },
            service: e.service.clone(),
            version: e.version.clone(),
            model: e.model.clone(),
            requested: None,
            active: None,
            versions: e.versions.iter().map(|v| v.id.clone()).collect(),
            models: vec![],
            inventory_error: None,
            container: "unknown".into(),
            server: "unknown".into(),
            busy: false,
            error: None,
            runner: None,
            operation: None,
        };
        Arc::new(Self {
            config,
            backend,
            busy: AtomicBool::new(false),
            project_gate,
            next_id: AtomicU64::new(1),
            snapshot: Mutex::new(snapshot),
            operations: Mutex::new(VecDeque::new()),
        })
    }
    fn acquire(self: &Arc<Self>) -> Result<Gate, String> {
        let project = self
            .project_gate
            .acquire()
            .map_err(|_| "environment busy".to_owned())?;
        let environment = self.acquire_environment()?;
        Ok(Gate {
            _environment: environment,
            _project: project,
        })
    }
    pub(crate) fn acquire_environment(self: &Arc<Self>) -> Result<EnvironmentGate, String> {
        self.busy
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .map_err(|_| "environment busy".to_owned())?;
        Ok(EnvironmentGate(self.clone()))
    }
    pub fn submit(self: &Arc<Self>, action: &str) -> Result<Operation, String> {
        self.submit_selection(action, None)
    }
    pub fn submit_selection(
        self: &Arc<Self>,
        action: &str,
        selection: Option<Selection>,
    ) -> Result<Operation, String> {
        let gate = self.acquire()?;
        if !matches!(action, "start" | "stop") {
            return Err("invalid action".into());
        }
        let selected = if action == "start" {
            let selected = selection.unwrap_or_else(|| Selection {
                version: self.config.environment.version.clone(),
                model: crate::models::model_id(&self.config.environment.model),
            });
            self.config
                .environment
                .launch_selection(&selected.version, &selected.model)?;
            Some(selected)
        } else {
            None
        };
        let op = Operation {
            id: format!(
                "{}-{}",
                self.config.environment.id,
                self.next_id.fetch_add(1, Ordering::Relaxed)
            ),
            action: action.into(),
            state: "running".into(),
            error: None,
        };
        {
            let mut records = self.operations.lock().unwrap();
            if records.len() == 64 {
                records.pop_front();
            }
            records.push_back(op.clone());
        }
        {
            let mut s = self.snapshot.lock().unwrap();
            s.server = if action == "start" {
                "starting"
            } else {
                "stopping"
            }
            .into();
            s.error = None;
            s.active = None;
            if selected.is_some() {
                s.requested = selected.clone();
            }
            s.operation = Some(op.clone());
        }
        let manager = self.clone();
        let id = op.id.clone();
        let start = action == "start";
        thread::spawn(move || {
            let result = if start {
                manager.start(selected.as_ref().unwrap())
            } else {
                manager.stop()
            };
            let mut records = manager.operations.lock().unwrap();
            let record = records.iter_mut().find(|r| r.id == id).unwrap();
            record.state = if result.is_ok() {
                "succeeded"
            } else {
                "failed"
            }
            .into();
            record.error = result.err();
            let mut s = manager.snapshot.lock().unwrap();
            s.operation = Some(record.clone());
            if let Some(error) = &record.error {
                s.error = Some(error.clone());
            }
            drop(s);
            drop(gate);
            drop(records);
        });
        Ok(op)
    }
    pub fn operation(&self, id: &str) -> Option<Operation> {
        self.operations
            .lock()
            .unwrap()
            .iter()
            .find(|o| o.id == id)
            .cloned()
    }
    pub fn snapshot(self: &Arc<Self>) -> Snapshot {
        if let Ok(_gate) = self.acquire()
            && let Err(error) = self.observe()
        {
            let mut s = self.snapshot.lock().unwrap();
            if s.container != "missing" && s.container != "stopped" {
                s.server = "unknown".into();
            }
            s.error = Some(error);
            s.runner = None;
            s.active = None;
        }
        let inventory = crate::models::inventory(&self.config.environment);
        let mut s = self.snapshot.lock().unwrap().clone();
        match inventory {
            Ok(models) => {
                s.models = models;
                s.inventory_error = None;
            }
            Err(e) => {
                s.models.clear();
                s.inventory_error = Some(e);
            }
        }
        s.busy = self.busy.load(Ordering::Acquire) || self.project_gate.0.load(Ordering::Acquire);
        s
    }
    pub(crate) fn control_container(&self) -> Result<Container, String> {
        self.backend.container(false)
    }
    pub(crate) fn compose_control(&self, service: Option<&str>, start: bool) -> Result<(), String> {
        self.backend.compose_control(service, start)
    }
    pub(crate) fn stop_for_container(&self) -> Result<(), String> {
        let c = self.backend.container(false)?;
        if !c.running {
            self.record("stopped", "stopped", None);
            return Ok(());
        }
        // Initializing an idle helper is safe only through its existing singleton/ownership checks.
        self.backend.connect(&c, true)?;
        self.stop_confirmed(&c)
    }
    pub(crate) fn refresh_control(&self, error: Option<&String>) {
        if let Err(observation) = self.observe() {
            let mut s = self.snapshot.lock().unwrap();
            s.active = None;
            s.runner = None;
            s.error = Some(observation);
        }
        if let Some(error) = error {
            self.snapshot.lock().unwrap().error = Some(error.clone());
        }
    }
    fn record(&self, container: &str, server: &str, runner: Option<Status>) {
        let mut s = self.snapshot.lock().unwrap();
        s.container = container.into();
        s.server = server.into();
        s.active = if server == "ready" {
            runner
                .as_ref()
                .and_then(|r| r.launch.as_ref())
                .map(|l| Selection {
                    version: l.version.clone(),
                    model: l.model.clone(),
                })
        } else {
            None
        };
        s.runner = runner;
        s.error = None;
    }
    fn observed_ready(&self, c: &Container, s: &Status) -> Result<bool, String> {
        if s.state != "running" || s.pid.is_none() {
            return Ok(false);
        }
        let Some(launch) = s.launch.as_ref() else {
            return Ok(false);
        };
        let Ok(expected) = self
            .config
            .environment
            .launch_selection(&launch.version, &launch.model)
        else {
            return Ok(false);
        };
        if s.launch.as_ref().is_none_or(|l| {
            let mut actual = l.clone();
            actual.env.remove(crate::config::LAUNCH_ID);
            serde_json::to_value(actual).ok() != serde_json::to_value(&expected).ok()
        }) {
            return Ok(false);
        }
        if !self.backend.healthy() {
            return Ok(false);
        }
        // A successful HTTP response alone is insufficient; confirm the same owned generation is still live.
        let after = self.backend.request(c, Command::Status)?;
        Ok(after.state == "running" && after.pid == s.pid && after.generation == s.generation)
    }
    fn observe(&self) -> Result<(), String> {
        let c = self.backend.container(false).inspect_err(|error| {
            if error.starts_with("container missing") {
                self.record("missing", "stopped", None);
            } else {
                self.record("error", "unknown", None);
            }
        })?;
        if !c.running {
            self.record("stopped", "stopped", None);
            return Ok(());
        }
        self.record("running", "unknown", None);
        self.backend.connect(&c, false)?;
        let status = self.backend.request(&c, Command::Status)?;
        let server = if self.observed_ready(&c, &status)? {
            "ready"
        } else if status.state == "running" {
            "unhealthy"
        } else {
            &status.state
        };
        self.record("running", server, Some(status.clone()));
        Ok(())
    }
    fn start(&self, selected: &Selection) -> Result<(), String> {
        let result = self.start_inner(selected);
        if result.is_err() {
            // Re-observe rather than claiming failure implies stopped. A transport/cleanup failure stays unknown.
            if self.observe().is_err() {
                self.record("unknown", "unknown", None);
            }
        }
        result
    }
    fn start_inner(&self, selected: &Selection) -> Result<(), String> {
        let e = &self.config.environment;
        let mut launch = e.launch_selection(&selected.version, &selected.model)?;
        // Attribute an uncertain start reply to this attempt, not merely the same model/version.
        let mut nonce = [0u8; 16];
        std::io::Read::read_exact(
            &mut std::fs::File::open("/dev/urandom").map_err(|e| e.to_string())?,
            &mut nonce,
        )
        .map_err(|e| e.to_string())?;
        launch.env.insert(
            crate::config::LAUNCH_ID.into(),
            nonce.iter().map(|b| format!("{b:02x}")).collect(),
        );
        let c = self.backend.container(true)?;
        self.record("running", "starting", None);
        self.backend.connect(&c, true)?;
        let mut before = self.backend.request(&c, Command::Status)?;
        if before.pid.is_some() && before.state == "running" {
            self.record("running", "stopping", Some(before));
            self.stop_confirmed(&c)?;
            before = self.backend.request(&c, Command::Status)?;
        }
        if before.pid.is_some() || !matches!(before.state.as_str(), "stopped" | "error") {
            return Err("runner has unresolved ownership; replacement refused".into());
        }
        // Revalidate after stopping: selection/mounts may have changed since submission.
        e.launch_selection(&selected.version, &selected.model)?;
        self.backend.preflight(&c, &launch)?;
        let deadline = Instant::now() + Duration::from_secs(e.startup_timeout_secs);
        let mut start_confirmed = false;
        let result = (|| {
            let started = self.backend.request(
                &c,
                Command::Start {
                    launch: launch.clone(),
                },
            )?;
            start_confirmed = true;
            if started.generation != before.generation + 1 {
                return Err("unexpected runner generation".into());
            }
            loop {
                let status = self.backend.request(&c, Command::Status)?;
                if status.generation != started.generation {
                    return Err("runner generation changed during startup".into());
                }
                if status.state != "running" || status.pid.is_none() {
                    return Err(format!(
                        "child exited before readiness: {:?}; {}",
                        status.error, status.diagnostics
                    ));
                }
                if Instant::now() >= deadline {
                    return Err("startup timed out".into());
                }
                if self.observed_ready(&c, &status)? && Instant::now() < deadline {
                    self.record("running", "ready", Some(status));
                    return Ok(());
                }
                thread::sleep(Duration::from_millis(200));
            }
        })();
        if let Err(error) = result {
            if !start_confirmed && error.starts_with("runner rejected:") {
                return Err(error);
            }
            // A mutation with an uncertain reply is never replayed. Only stop a generation attributable to this attempt.
            let cleanup = (|| {
                let status = self.backend.request(&c, Command::Status)?;
                if status.pid.is_none() && status.state == "stopped" {
                    return Ok(());
                }
                if status.generation != before.generation + 1
                    || status.launch.as_ref().is_none_or(|l| {
                        serde_json::to_value(l).ok() != serde_json::to_value(&launch).ok()
                    })
                {
                    return Err("ownership/generation cannot be attributed to this start".into());
                }
                self.stop_confirmed(&c)
            })();
            return match cleanup {
                Ok(()) => Err(error),
                Err(cleanup) => {
                    self.record("running", "unknown", None);
                    Err(format!("{error}; cleanup unconfirmed: {cleanup}"))
                }
            };
        }
        Ok(())
    }
    fn stop_confirmed(&self, c: &Container) -> Result<(), String> {
        let status = self.backend.request(
            c,
            Command::Stop {
                timeout_ms: self.config.environment.stop_timeout_secs * 1000,
            },
        )?;
        if status.pid.is_some() || status.state != "stopped" {
            return Err("runner did not confirm stopped".into());
        }
        self.record("running", "stopped", Some(status));
        Ok(())
    }
    fn stop(&self) -> Result<(), String> {
        let result = (|| {
            let c = self.backend.container(false)?;
            if !c.running {
                self.record("stopped", "stopped", None);
                return Ok(());
            }
            self.backend.connect(&c, false)?;
            self.stop_confirmed(&c)
        })();
        if result.is_err() {
            self.record("unknown", "unknown", None);
        }
        result
    }
}
