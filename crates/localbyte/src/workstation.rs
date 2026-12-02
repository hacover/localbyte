//! Local configuration expansion and project-scoped, nonwaiting control.
use crate::{
    config::{Config, Environment, Node},
    docker::Backend,
    operations::{Manager, Operation, Selection, Snapshot},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    thread,
};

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

pub(crate) struct ProjectGate(pub AtomicBool);
pub(crate) struct ProjectGuard(Arc<ProjectGate>);
impl ProjectGate {
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self(AtomicBool::new(false)))
    }
    pub(crate) fn acquire(self: &Arc<Self>) -> Result<ProjectGuard, String> {
        self.0
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .map_err(|_| "project busy".to_owned())?;
        Ok(ProjectGuard(self.clone()))
    }
}
impl Drop for ProjectGuard {
    fn drop(&mut self) {
        self.0.0.store(false, Ordering::Release);
    }
}
#[derive(Serialize)]
pub struct ProjectSnapshot {
    #[serde(flatten)]
    pub project: Project,
    pub services: Vec<String>,
    pub busy: bool,
    pub operation: Option<Operation>,
}
#[derive(Serialize)]
pub struct LocalSnapshot {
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
    operations: Mutex<VecDeque<Operation>>,
    next_id: AtomicU64,
}
impl Fleet {
    pub fn new(w: Workstation, backends: Vec<Arc<dyn Backend>>) -> Result<Arc<Self>, String> {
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
                (c.environment.id.clone(), Manager::with_project(c, b, gate))
            })
            .collect();
        Ok(Arc::new(Self {
            node: w.node,
            environments,
            projects,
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
            operations: Mutex::new(VecDeque::new()),
            next_id: AtomicU64::new(1),
        })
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
                busy: gate.0.load(Ordering::Acquire),
                operation: records
                    .iter()
                    .rev()
                    .find(|o| o.action.starts_with(&format!("project/{id}/")))
                    .cloned(),
            })
            .collect();
        LocalSnapshot {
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
        self.environment(id)
            .ok_or("unknown configured environment")?
            .submit_selection(action, selection)
    }
    pub fn operation(&self, id: &str) -> Option<Operation> {
        self.operations
            .lock()
            .unwrap()
            .iter()
            .find(|o| o.id == id)
            .cloned()
            .or_else(|| self.environments.values().find_map(|m| m.operation(id)))
    }
    pub fn submit(
        self: &Arc<Self>,
        project: &str,
        service: Option<&str>,
        action: &str,
    ) -> Result<Operation, String> {
        let (_, gate) = self
            .projects
            .get(project)
            .ok_or("unknown configured project")?;
        let members = self.members(project);
        let affected: Vec<_> = members
            .iter()
            .filter(|m| service.is_none_or(|s| m.config.environment.service == s))
            .cloned()
            .collect();
        if affected.is_empty() {
            return Err("unknown configured service".into());
        }
        if !matches!(action, "start" | "stop") {
            return Err("invalid action".into());
        }
        // Project first, then environments in BTreeMap ID order. No waiting and RAII releases on every failure.
        let project_guard = gate.acquire()?;
        let guards = members
            .iter()
            .map(|m| m.acquire_environment())
            .collect::<Result<Vec<_>, _>>()?;
        let op = Operation {
            id: format!("project:{}", self.next_id.fetch_add(1, Ordering::Relaxed)),
            action: format!("project/{project}/{}/{action}", service.unwrap_or("*")),
            state: "running".into(),
            error: None,
        };
        {
            let mut records = self.operations.lock().unwrap();
            if records.len() == 64 {
                let completed = records
                    .iter()
                    .position(|o| o.state != "running")
                    .ok_or("operation capacity busy")?;
                records.remove(completed);
            }
            records.push_back(op.clone());
        }
        let fleet = self.clone();
        let id = op.id.clone();
        let service = service.map(str::to_owned);
        let start = action == "start";
        thread::spawn(move || {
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
            let mut records = fleet.operations.lock().unwrap();
            let record = records.iter_mut().find(|o| o.id == id).unwrap();
            record.state = if result.is_ok() {
                "succeeded"
            } else {
                "failed"
            }
            .into();
            record.error = result.err();
            drop(records);
            drop(guards);
            drop(project_guard);
        });
        Ok(op)
    }
}
