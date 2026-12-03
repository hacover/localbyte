//! Local configuration expansion and project-scoped, nonwaiting control.
use crate::{
    config::{Config, Environment, Node},
    docker::Backend,
    events::EventBus,
    metrics::{HostMetrics, MetricsStore},
    operations::{Manager, Operation, Selection, Snapshot, SubmitError},
    state::{self, DedupOutcome, DurableOperation, StateStore},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    path::Path,
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    thread,
};
use uuid::Uuid;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Project {
    pub id: String,
    pub compose_file: String,
    pub project_name: String,
}
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Workstation {
    pub node: Node,
    pub runner_binary: String,
    pub projects: Vec<Project>,
    pub environments: Vec<Environment>,
}
impl Workstation {
    pub fn load(path: &Path) -> Result<Self, String> {
        let text = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
        let value: toml::Value = toml::from_str(&text).map_err(|e| e.to_string())?;
        let result = if value.get("environment").is_some() {
            let c: Config = toml::from_str(&text).map_err(|e| e.to_string())?;
            Self {
                node: c.node,
                runner_binary: c.runner_binary,
                projects: vec![Project {
                    id: c.environment.project_name.clone(),
                    compose_file: c.environment.compose_file.clone(),
                    project_name: c.environment.project_name.clone(),
                }],
                environments: vec![Environment {
                    project: c.environment.project_name.clone(),
                    compose_file: String::new(),
                    project_name: String::new(),
                    ..c.environment
                }],
            }
        } else {
            toml::from_str(&text).map_err(|e| e.to_string())?
        };
        result.configs()?;
        Ok(result)
    }
    pub fn configs(&self) -> Result<Vec<Config>, String> {
        if self.projects.is_empty() || self.environments.is_empty() {
            return Err("at least one project and environment required".into());
        }
        let mut ids = BTreeSet::new();
        let mut names = BTreeSet::new();
        let mut files = BTreeSet::new();
        for p in &self.projects {
            if !crate::config::identifier(&p.id)
                || !ids.insert(&p.id)
                || !names.insert(&p.project_name)
                || !files.insert(
                    std::fs::canonicalize(&p.compose_file)
                        .map_err(|e| format!("Compose file {}: {e}", p.compose_file))?,
                )
            {
                return Err("invalid/duplicate project ID, name or Compose file".into());
            }
        }
        let mut environments = BTreeSet::new();
        let mut services = BTreeSet::new();
        let mut ports = BTreeSet::new();
        let mut result = vec![];
        for e in &self.environments {
            let p = self
                .projects
                .iter()
                .find(|p| p.id == e.project)
                .ok_or("unknown environment project")?;
            if !e.compose_file.is_empty() || !e.project_name.is_empty() {
                return Err("Compose identity belongs in projects, not environments".into());
            }
            if !environments.insert(&e.id)
                || !services.insert((&e.project, &e.service))
                || !ports.insert(e.inference_port)
            {
                return Err(
                    "duplicate environment ID, project/service or published health port".into(),
                );
            }
            let c = Config {
                node: self.node.clone(),
                runner_binary: self.runner_binary.clone(),
                environment: Environment {
                    compose_file: p.compose_file.clone(),
                    project_name: p.project_name.clone(),
                    ..e.clone()
                },
            };
            c.validate()?;
            result.push(c);
        }
        if self
            .projects
            .iter()
            .any(|p| !self.environments.iter().any(|e| e.project == p.id))
        {
            return Err("each project requires a configured environment".into());
        }
        Ok(result)
    }
}

pub(crate) struct ProjectGate {
    state: Mutex<ProjectGateState>,
    observation_done: Condvar,
}
#[derive(Default)]
struct ProjectGateState {
    observing: bool,
    mutating: bool,
}
pub(crate) struct ProjectGuard {
    gate: Arc<ProjectGate>,
    mutation: bool,
}
impl ProjectGate {
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(ProjectGateState::default()),
            observation_done: Condvar::new(),
        })
    }
    pub(crate) fn acquire(self: &Arc<Self>) -> Result<ProjectGuard, String> {
        self.acquire_kind(true)
    }
    pub(crate) fn acquire_observation(self: &Arc<Self>) -> Result<ProjectGuard, String> {
        self.acquire_kind(false)
    }
    pub(crate) fn is_busy(&self) -> bool {
        self.state.lock().unwrap().mutating
    }
    fn acquire_kind(self: &Arc<Self>, mutation: bool) -> Result<ProjectGuard, String> {
        let mut state = self.state.lock().unwrap();
        if state.mutating || (!mutation && state.observing) {
            return Err("project busy".into());
        }
        if mutation {
            // Reserve immediately, even during a read. Only the worker waits for
            // that read, so admission never queues competing mutations.
            state.mutating = true;
        } else {
            state.observing = true;
        }
        Ok(ProjectGuard {
            gate: self.clone(),
            mutation,
        })
    }
}
impl ProjectGuard {
    /// Drain the pre-existing observation before any mutation backend access.
    /// The reservation prevents new observations from starving this worker.
    pub(crate) fn wait_for_observation(&self) {
        assert!(self.mutation);
        let state = self.gate.state.lock().unwrap();
        drop(
            self.gate
                .observation_done
                .wait_while(state, |s| s.observing)
                .unwrap(),
        );
    }
}
impl Drop for ProjectGuard {
    fn drop(&mut self) {
        let mut state = self.gate.state.lock().unwrap();
        if self.mutation {
            state.mutating = false;
        } else {
            state.observing = false;
            self.gate.observation_done.notify_all();
        }
    }
}
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct ProjectSnapshot {
    #[serde(flatten)]
    pub project: Project,
    pub services: Vec<String>,
    pub busy: bool,
    pub operation: Option<Operation>,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct LocalSnapshot {
    #[serde(default)]
    pub api_version: String,
    #[serde(default)]
    pub node_id: String,
    #[serde(default)]
    pub boot_id: String,
    #[serde(default)]
    pub revision: u64,
    #[serde(default)]
    pub observed_at: u64,
    #[serde(default)]
    pub metrics: HostMetrics,
    // Retain the original single-environment fields for existing clients.
    #[serde(flatten)]
    pub first: Snapshot,
    pub projects: Vec<ProjectSnapshot>,
    pub environments: Vec<Snapshot>,
}
pub struct Fleet {
    pub node: Node,
    pub environments: BTreeMap<String, Arc<Manager>>,
    projects: BTreeMap<String, (Project, Arc<ProjectGate>)>,
    store: Option<Arc<StateStore>>,
    events: Arc<EventBus>,
    metrics: Arc<MetricsStore>,
    ephemeral_node_id: String,
    admission: Mutex<()>,
    operations: Mutex<VecDeque<Operation>>,
    next_id: AtomicU64,
}
impl Fleet {
    pub fn new(w: Workstation, backends: Vec<Arc<dyn Backend>>) -> Result<Arc<Self>, String> {
        let events = EventBus::new(Uuid::new_v4().to_string());
        Self::build(w, backends, None, events)
    }
    pub fn with_state(
        w: Workstation,
        backends: Vec<Arc<dyn Backend>>,
        store: Arc<StateStore>,
        events: Arc<EventBus>,
    ) -> Result<Arc<Self>, String> {
        Self::build(w, backends, Some(store), events)
    }
    fn build(
        w: Workstation,
        backends: Vec<Arc<dyn Backend>>,
        store: Option<Arc<StateStore>>,
        events: Arc<EventBus>,
    ) -> Result<Arc<Self>, String> {
        let configs = w.configs()?;
        if backends.len() != configs.len() {
            return Err("backend count mismatch".into());
        }
        let projects: BTreeMap<_, _> = w
            .projects
            .into_iter()
            .map(|p| (p.id.clone(), (p, ProjectGate::new())))
            .collect();
        let environments = configs
            .into_iter()
            .zip(backends)
            .map(|(c, b)| {
                let gate = projects[&c.environment.project].1.clone();
                (
                    c.environment.id.clone(),
                    Manager::with_state(c, b, gate, store.clone(), Some(events.clone())),
                )
            })
            .collect();
        Ok(Arc::new(Self {
            node: w.node,
            environments,
            projects,
            store,
            events,
            metrics: MetricsStore::new(),
            ephemeral_node_id: Uuid::new_v4().to_string(),
            admission: Mutex::new(()),
            operations: Mutex::new(VecDeque::new()),
            next_id: AtomicU64::new(1),
        }))
    }
    pub fn single(m: Arc<Manager>) -> Arc<Self> {
        let e = &m.config.environment;
        let project = Project {
            id: if e.project.is_empty() {
                e.project_name.clone()
            } else {
                e.project.clone()
            },
            compose_file: e.compose_file.clone(),
            project_name: e.project_name.clone(),
        };
        Arc::new(Self {
            node: m.config.node.clone(),
            projects: BTreeMap::from([(project.id.clone(), (project, m.project_gate.clone()))]),
            environments: BTreeMap::from([(e.id.clone(), m)]),
            store: None,
            events: EventBus::new(Uuid::new_v4().to_string()),
            metrics: MetricsStore::new(),
            ephemeral_node_id: Uuid::new_v4().to_string(),
            admission: Mutex::new(()),
            operations: Mutex::new(VecDeque::new()),
            next_id: AtomicU64::new(1),
        })
    }
    pub fn node_id(&self) -> &str {
        self.store
            .as_ref()
            .map(|s| s.node_id())
            .unwrap_or(&self.ephemeral_node_id)
    }
    pub fn events(&self) -> &Arc<EventBus> {
        &self.events
    }
    pub fn metrics_store(&self) -> Arc<MetricsStore> {
        self.metrics.clone()
    }
    pub fn snapshot(&self) -> LocalSnapshot {
        let environments: Vec<_> = self.environments.values().map(|m| m.snapshot()).collect();
        let records = self.operations.lock().unwrap();
        let projects = self
            .projects
            .iter()
            .map(|(id, (p, gate))| ProjectSnapshot {
                project: p.clone(),
                services: self
                    .members(id)
                    .iter()
                    .map(|m| m.config.environment.service.clone())
                    .collect(),
                busy: gate.is_busy(),
                operation: records
                    .iter()
                    .rev()
                    .find(|o| o.action.starts_with(&format!("project/{id}/")))
                    .cloned()
                    .or_else(|| {
                        self.store
                            .as_ref()
                            .and_then(|s| s.recent_project_operation(id))
                    }),
            })
            .collect();
        LocalSnapshot {
            api_version: state::API_VERSION.into(),
            node_id: self.node_id().to_owned(),
            boot_id: self.events.boot_id().to_owned(),
            revision: self.events.revision(),
            observed_at: state::unix_secs(),
            metrics: self.metrics.current(),
            first: environments[0].clone(),
            projects,
            environments,
        }
    }
    fn members(&self, id: &str) -> Vec<Arc<Manager>> {
        self.environments
            .values()
            .filter(|m| {
                let e = &m.config.environment;
                e.project == id || (e.project.is_empty() && e.project_name == id)
            })
            .cloned()
            .collect()
    }
    pub fn environment(&self, id: &str) -> Option<Arc<Manager>> {
        self.environments.get(id).cloned()
    }
    pub fn submit_environment(
        &self,
        id: &str,
        action: &str,
        selection: Option<Selection>,
    ) -> Result<Operation, String> {
        self.submit_environment_with_request(id, action, selection, None)
            .map_err(SubmitError::into_message)
    }
    pub fn submit_environment_with_request(
        &self,
        id: &str,
        action: &str,
        selection: Option<Selection>,
        request_id: Option<&str>,
    ) -> Result<Operation, SubmitError> {
        self.environment(id)
            .ok_or_else(|| SubmitError::NotFound("unknown configured environment".into()))?
            .submit_selection_with_request(action, selection, request_id)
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
            .or_else(|| self.environments.values().find_map(|m| m.operation(id)))
    }
    pub fn operation_by_request_id(&self, request_id: &str) -> Option<Operation> {
        self.store
            .as_ref()
            .and_then(|s| s.get_by_request_id(request_id))
            .or_else(|| {
                self.operations
                    .lock()
                    .unwrap()
                    .iter()
                    .find(|o| o.request_id.as_deref() == Some(request_id))
                    .cloned()
            })
            .or_else(|| {
                self.environments
                    .values()
                    .find_map(|m| m.operation_by_request_id(request_id))
            })
    }
    pub fn submit(
        self: &Arc<Self>,
        project: &str,
        service: Option<&str>,
        action: &str,
    ) -> Result<Operation, String> {
        self.submit_with_request(project, service, action, None)
            .map_err(SubmitError::into_message)
    }
    pub fn submit_with_request(
        self: &Arc<Self>,
        project: &str,
        service: Option<&str>,
        action: &str,
        request_id: Option<&str>,
    ) -> Result<Operation, SubmitError> {
        let (_, gate) = self
            .projects
            .get(project)
            .ok_or_else(|| SubmitError::NotFound("unknown configured project".into()))?;
        let members = self.members(project);
        let affected: Vec<_> = members
            .iter()
            .filter(|m| service.is_none_or(|s| m.config.environment.service == s))
            .cloned()
            .collect();
        if affected.is_empty() {
            return Err(SubmitError::NotFound("unknown configured service".into()));
        }
        if !matches!(action, "start" | "stop") {
            return Err(SubmitError::Invalid("invalid action".into()));
        }
        if let Some(rid) = request_id {
            state::validate_uuid(rid).map_err(SubmitError::Invalid)?;
        }
        let target = format!("project/{project}/{}", service.unwrap_or("*"));
        let full_action = format!("{target}/{action}");
        let (op, project_guard, guards) = if let Some(store) = &self.store {
            let _admission = self.admission.lock().unwrap();
            let fingerprint = state::canonical_fingerprint(&target, action, None);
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
            // Project first, then environments in BTreeMap ID order. No waiting and RAII releases on every failure.
            let project_guard = gate.acquire().map_err(SubmitError::Busy)?;
            let guards = members
                .iter()
                .map(|m| m.acquire_environment())
                .collect::<Result<Vec<_>, _>>()
                .map_err(SubmitError::Busy)?;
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
                action: full_action,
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
            (running.to_operation(), project_guard, guards)
        } else {
            // Project first, then environments in BTreeMap ID order. No waiting and RAII releases on every failure.
            let project_guard = gate.acquire().map_err(SubmitError::Busy)?;
            let guards = members
                .iter()
                .map(|m| m.acquire_environment())
                .collect::<Result<Vec<_>, _>>()
                .map_err(SubmitError::Busy)?;
            let op = Operation {
                id: format!("project:{}", self.next_id.fetch_add(1, Ordering::Relaxed)),
                action: full_action,
                state: "running".into(),
                error: None,
                request_id: request_id.map(str::to_owned),
                node_id: None,
            };
            (op, project_guard, guards)
        };
        {
            let mut records = self.operations.lock().unwrap();
            if records.len() == 64 {
                let completed = records
                    .iter()
                    .position(|o| o.state != "running")
                    .ok_or_else(|| SubmitError::Busy("operation capacity busy".into()))?;
                records.remove(completed);
            }
            records.push_back(op.clone());
        }
        self.events.publish(
            "operation_changed",
            self.node_id(),
            Some(project.to_owned()),
            Some(op.id.clone()),
        );
        self.events
            .publish("snapshot_changed", self.node_id(), None, None);
        let fleet = self.clone();
        let id = op.id.clone();
        let project_id = project.to_owned();
        let service = service.map(str::to_owned);
        let start = action == "start";
        thread::spawn(move || {
            project_guard.wait_for_observation();
            let result = (|| {
                // Validate all affected containers before disrupting any owned server.
                let before = affected
                    .iter()
                    .map(|m| m.control_container())
                    .collect::<Result<Vec<_>, _>>()?;
                if !start {
                    for m in &affected {
                        m.stop_for_container()?;
                    }
                }
                for (m, previous) in affected.iter().zip(&before) {
                    if m.control_container()?.id != previous.id {
                        return Err(
                            "container changed before Compose operation; ownership invalidated"
                                .into(),
                        );
                    }
                }
                affected[0].compose_control(service.as_deref(), start)?;
                for (m, previous) in affected.iter().zip(before) {
                    let after = m.control_container()?;
                    if after.id != previous.id {
                        return Err("container changed during Compose operation; ownership invalidated; refresh status, do not replay".into());
                    }
                    if after.running != start {
                        return Err("Compose did not confirm requested container state".into());
                    }
                }
                Ok::<_, String>(())
            })();
            for m in &affected {
                m.refresh_control(result.as_ref().err());
            }
            let final_state = if result.is_ok() {
                "succeeded"
            } else {
                "failed"
            };
            let mut err_msg = result.err();
            if let Some(store) = &fleet.store
                && let Err(store_err) =
                    store.update_operation(&id, final_state, err_msg.clone(), None)
            {
                let suffix = format!("storage_unavailable: {store_err}");
                err_msg = Some(match err_msg {
                    Some(prev) => format!("{prev}; {suffix}"),
                    None => suffix,
                });
            }
            let mut records = fleet.operations.lock().unwrap();
            let record = records.iter_mut().find(|o| o.id == id).unwrap();
            record.state = final_state.into();
            record.error = err_msg;
            drop(records);
            drop(guards);
            drop(project_guard);
            fleet.events.publish(
                "operation_changed",
                fleet.node_id(),
                Some(project_id),
                Some(id),
            );
            fleet
                .events
                .publish("snapshot_changed", fleet.node_id(), None, None);
        });
        Ok(op)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::docker::Container;
    use localbyte_protocol::{Command, Status};

    struct DummyBackend;
    impl Backend for DummyBackend {
        fn container(&self, _: bool) -> Result<Container, String> {
            Ok(Container {
                id: "dummy".into(),
                running: false,
            })
        }
        fn connect(&self, _: &Container, _: bool) -> Result<(), String> {
            Ok(())
        }
        fn request(&self, _: &Container, _: Command) -> Result<Status, String> {
            Ok(Status::default())
        }
        fn preflight(&self, _: &Container, _: &localbyte_protocol::Launch) -> Result<(), String> {
            Ok(())
        }
        fn healthy(&self) -> bool {
            false
        }
    }

    #[test]
    fn local_snapshot_serde_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::write(root.join("compose.yml"), b"services: {}").unwrap();
        std::fs::write(root.join("runner"), b"fake").unwrap();
        std::fs::write(root.join("model.gguf"), b"fake").unwrap();
        let mut c: Config = toml::from_str(include_str!("../tests/single.example.toml")).unwrap();
        c.runner_binary = root.join("runner").to_str().unwrap().into();
        c.environment.compose_file = root.join("compose.yml").to_str().unwrap().into();
        c.environment.models_host_path = root.to_str().unwrap().into();
        c.environment.model = "model.gguf".into();
        let fleet = Fleet::single(Manager::new(c, Arc::new(DummyBackend)));
        let snap = fleet.snapshot();
        let json = serde_json::to_vec(&snap).unwrap();
        let decoded: LocalSnapshot = serde_json::from_slice(&json).unwrap();
        assert_eq!(decoded.node_id, snap.node_id);
        assert_eq!(decoded.api_version, "1.1");
        assert_eq!(decoded.environments.len(), 1);
        assert_eq!(decoded.projects.len(), 1);
        assert_eq!(decoded.first.environment, "llama-main");
        assert_eq!(decoded.metrics, HostMetrics::default());
        assert_eq!(
            decoded.metrics.status,
            crate::metrics::MetricAvailability::Unavailable
        );
    }
}
