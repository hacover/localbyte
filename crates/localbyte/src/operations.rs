use crate::{
    config::Config,
    docker::{Backend, Container},
    events::EventBus,
    state::{self, DedupOutcome, DurableOperation, StateStore},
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
use uuid::Uuid;

#[derive(Clone, Debug)]
pub enum SubmitError {
    NotFound(String),
    Busy(String),
    Conflict(String),
    Invalid(String),
    Storage(String),
}
impl SubmitError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::NotFound(_) => "not_found",
            Self::Busy(_) => "environment_busy",
            Self::Conflict(_) => "request_conflict",
            Self::Invalid(_) => "invalid_selection",
            Self::Storage(_) => "storage_unavailable",
        }
    }
    pub fn message(&self) -> &str {
        match self {
            Self::NotFound(m)
            | Self::Busy(m)
            | Self::Conflict(m)
            | Self::Invalid(m)
            | Self::Storage(m) => m,
        }
    }
    pub fn into_message(self) -> String {
        match self {
            Self::NotFound(m)
            | Self::Busy(m)
            | Self::Conflict(m)
            | Self::Invalid(m)
            | Self::Storage(m) => m,
        }
    }
}

#[derive(Clone, Debug, serde::Deserialize, Serialize)]
pub struct Operation {
    pub id: String,
    pub action: String,
    pub state: String,
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node_id: Option<String>,
}
#[derive(Clone, Debug, Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Selection {
    pub version: String,
    pub model: String,
}
#[derive(Clone, Debug, serde::Deserialize, Serialize)]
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
    store: Option<Arc<StateStore>>,
    events: Option<Arc<EventBus>>,
    admission: Mutex<()>,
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
        Self::with_state(config, backend, project_gate, None, None)
    }
    pub(crate) fn with_state(
        config: Config,
        backend: Arc<dyn Backend>,
        project_gate: Arc<crate::workstation::ProjectGate>,
        store: Option<Arc<StateStore>>,
        events: Option<Arc<EventBus>>,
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
            store,
            events,
            admission: Mutex::new(()),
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
        self.submit_selection_with_request(action, selection, None)
            .map_err(SubmitError::into_message)
    }
    pub fn submit_selection_with_request(
        self: &Arc<Self>,
        action: &str,
        selection: Option<Selection>,
        request_id: Option<&str>,
    ) -> Result<Operation, SubmitError> {
        if !matches!(action, "start" | "stop" | "ensure-ready") {
            return Err(SubmitError::Invalid("invalid action".into()));
        }
        if let Some(rid) = request_id {
            state::validate_uuid(rid).map_err(SubmitError::Invalid)?;
        }
        let selected = if action != "stop" {
            let selected = selection.unwrap_or_else(|| Selection {
                version: self.config.environment.version.clone(),
                model: crate::models::model_id(&self.config.environment.model),
            });
            self.config
                .environment
                .launch_selection(&selected.version, &selected.model)
                .map_err(SubmitError::Invalid)?;
            Some(selected)
        } else {
            None
        };
        let target = format!("environment:{}", self.config.environment.id);
        let (op, gate) = if let Some(store) = &self.store {
            let _admission = self.admission.lock().unwrap();
            let fingerprint = state::canonical_fingerprint(&target, action, selected.as_ref());
            if let Some(rid) = request_id {
                match store.check_request(rid, &fingerprint) {
                    DedupOutcome::New => {}
                    DedupOutcome::Existing(existing) => return Ok(existing),
                    DedupOutcome::PayloadConflict => {
                        return Err(SubmitError::Conflict(
                            "request_id already used with different payload".into(),
                        ));
                    }
                }
            }
            let gate = self.acquire().map_err(SubmitError::Busy)?;
            let op_id = Uuid::new_v4().to_string();
            let req_id = request_id
                .map(str::to_owned)
                .unwrap_or_else(|| Uuid::new_v4().to_string());
            let now = state::unix_secs();
            let accepted = DurableOperation {
                id: op_id.clone(),
                node_id: store.node_id().to_owned(),
                request_id: req_id,
                fingerprint,
                target,
                action: action.into(),
                state: "accepted".into(),
                error: None,
                created_at: now,
                updated_at: now,
                boot_id: store.boot_id().to_owned(),
                launch_nonce: None,
            };
            store
                .record_accepted(accepted)
                .map_err(SubmitError::Storage)?;
            let running = store
                .update_operation(&op_id, "running", None, None)
                .map_err(SubmitError::Storage)?;
            (running.to_operation(), gate)
        } else {
            let gate = self.acquire().map_err(SubmitError::Busy)?;
            let op = Operation {
                id: format!(
                    "{}-{}",
                    self.config.environment.id,
                    self.next_id.fetch_add(1, Ordering::Relaxed)
                ),
                action: action.into(),
                state: "running".into(),
                error: None,
                request_id: request_id.map(str::to_owned),
                node_id: None,
            };
            (op, gate)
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
            if action != "ensure-ready" {
                s.server = if action == "start" {
                    "starting"
                } else {
                    "stopping"
                }
                .into();
                s.active = None;
            }
            s.error = None;
            if selected.is_some() {
                s.requested = selected.clone();
            }
            s.operation = Some(op.clone());
        }
        if let Some(events) = &self.events {
            let node_id = self
                .store
                .as_ref()
                .map(|s| s.node_id())
                .unwrap_or(self.config.node.name.as_str());
            events.publish(
                "operation_changed",
                node_id,
                Some(self.config.environment.id.clone()),
                Some(op.id.clone()),
            );
            events.publish(
                "snapshot_changed",
                node_id,
                Some(self.config.environment.id.clone()),
                None,
            );
        }
        let manager = self.clone();
        let id = op.id.clone();
        let action = action.to_owned();
        thread::spawn(move || {
            gate._project.wait_for_observation();
            let (result, launch_nonce) = match action.as_str() {
                "start" => manager.start(selected.as_ref().unwrap()),
                "ensure-ready" => manager.ensure_ready(selected.as_ref().unwrap()),
                _ => (manager.stop(), None),
            };
            let final_state = if result.is_ok() {
                "succeeded"
            } else {
                "failed"
            };
            let mut err_msg = result.err();
            if let Some(store) = &manager.store
                && let Err(store_err) =
                    store.update_operation(&id, final_state, err_msg.clone(), launch_nonce)
            {
                let suffix = format!("storage_unavailable: {store_err}");
                err_msg = Some(match err_msg {
                    Some(prev) => format!("{prev}; {suffix}"),
                    None => suffix,
                });
            }
            let mut records = manager.operations.lock().unwrap();
            let record = records.iter_mut().find(|r| r.id == id).unwrap();
            record.state = final_state.into();
            record.error = err_msg;
            let mut s = manager.snapshot.lock().unwrap();
            s.operation = Some(record.clone());
            if let Some(error) = &record.error {
                s.error = Some(error.clone());
            }
            drop(s);
            drop(records);
            drop(gate);
            if let Some(events) = &manager.events {
                let node_id = manager
                    .store
                    .as_ref()
                    .map(|s| s.node_id())
                    .unwrap_or(manager.config.node.name.as_str());
                events.publish(
                    "operation_changed",
                    node_id,
                    Some(manager.config.environment.id.clone()),
                    Some(id),
                );
                events.publish(
                    "snapshot_changed",
                    node_id,
                    Some(manager.config.environment.id.clone()),
                    None,
                );
            }
        });
        Ok(op)
    }
    pub fn operation(&self, id: &str) -> Option<Operation> {
        if let Some(store) = &self.store
            && let Some(op) = store.get_operation(id)
        {
            return Some(op);
        }
        self.operations
            .lock()
            .unwrap()
            .iter()
            .find(|o| o.id == id)
            .cloned()
    }
    pub fn operation_by_request_id(&self, request_id: &str) -> Option<Operation> {
        if let Some(store) = &self.store
            && let Some(op) = store.get_by_request_id(request_id)
        {
            return Some(op);
        }
        self.operations
            .lock()
            .unwrap()
            .iter()
            .find(|o| o.request_id.as_deref() == Some(request_id))
            .cloned()
    }
    pub fn snapshot(self: &Arc<Self>) -> Snapshot {
        // Serialize observations with controls, without advertising a read as a mutation.
        // Contending readers use the last completed observation, never partial probe state.
        if let Ok(_gate) = self.project_gate.acquire_observation() {
            let _ = self.observe();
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
        s.busy = self.busy.load(Ordering::Acquire) || self.project_gate.is_busy();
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
        let _ = self.observe();
        if let Some(error) = error {
            self.snapshot.lock().unwrap().error = Some(error.clone());
        }
    }
    fn record(&self, container: &str, server: &str, runner: Option<Status>) {
        self.record_observation(container, server, runner, None);
    }
    fn record_observation(
        &self,
        container: &str,
        server: &str,
        runner: Option<Status>,
        error: Option<String>,
    ) {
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
        s.error = error;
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
                self.record_observation("missing", "stopped", None, Some(error.clone()));
            } else {
                self.record_observation("error", "unknown", None, Some(error.clone()));
            }
        })?;
        if !c.running {
            self.record("stopped", "stopped", None);
            return Ok(());
        }
        // Probe off-snapshot: another GET may skip the held observation gate and
        // clone the cache while connect/status/health is in flight. Publish only
        // a completed result, including errors, with one snapshot lock acquisition.
        let result = (|| {
            self.backend.connect(&c, false)?;
            let status = self.backend.request(&c, Command::Status)?;
            let server = if self.observed_ready(&c, &status)? {
                "ready"
            } else if status.state == "running" {
                "unhealthy"
            } else {
                &status.state
            }
            .to_owned();
            Ok::<_, String>((server, status))
        })();
        match result {
            Ok((server, status)) => {
                self.record("running", &server, Some(status));
                Ok(())
            }
            Err(error) => {
                self.record_observation("running", "unknown", None, Some(error.clone()));
                Err(error)
            }
        }
    }
    fn ensure_ready(&self, selected: &Selection) -> (Result<(), String>, Option<String>) {
        // Observe under the admission gates, not from a possibly stale snapshot.
        // Probe errors are uncertain: never replace an unverified running service.
        if let Err(error) = self.observe() {
            return (Err(error), None);
        }
        let snapshot = self.snapshot.lock().unwrap();
        let ready = snapshot.server == "ready"
            && snapshot.active.as_ref().is_some_and(|active| {
                active.version == selected.version && active.model == selected.model
            });
        drop(snapshot);
        if ready {
            (Ok(()), None)
        } else {
            self.start(selected)
        }
    }
    fn start(&self, selected: &Selection) -> (Result<(), String>, Option<String>) {
        let mut launch_nonce = None;
        let result = self.start_inner(selected, &mut launch_nonce);
        if result.is_err() {
            // Re-observe rather than claiming failure implies stopped. A transport/cleanup failure stays unknown.
            if self.observe().is_err() {
                self.record("unknown", "unknown", None);
            }
        }
        (result, launch_nonce)
    }
    fn start_inner(
        &self,
        selected: &Selection,
        launch_nonce: &mut Option<String>,
    ) -> Result<(), String> {
        let e = &self.config.environment;
        let mut launch = e.launch_selection(&selected.version, &selected.model)?;
        // Attribute an uncertain start reply to this attempt, not merely the same model/version.
        let mut nonce = [0u8; 16];
        std::io::Read::read_exact(
            &mut std::fs::File::open("/dev/urandom").map_err(|e| e.to_string())?,
            &mut nonce,
        )
        .map_err(|e| e.to_string())?;
        let nonce_hex: String = nonce.iter().map(|b| format!("{b:02x}")).collect();
        *launch_nonce = Some(nonce_hex.clone());
        launch
            .env
            .insert(crate::config::LAUNCH_ID.into(), nonce_hex);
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
