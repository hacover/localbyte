//! mDNS peer discovery, health probing, cached snapshots, and one-hop forwarding.
use crate::{config::Node, events::EventBus, workstation::LocalSnapshot};
use axum::http::StatusCode;
use mdns_sd::{IfKind, ResolvedService, ServiceDaemon, ServiceEvent, ServiceInfo};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet, hash_map::DefaultHasher},
    ffi::CStr,
    hash::{Hash, Hasher},
    net::{IpAddr, Ipv4Addr},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use uuid::Uuid;

pub const MDNS_SERVICE: &str = "_localbyte._tcp.local.";
pub const MAX_PEERS: usize = 64;
const API_VERSION: &str = "1.1";
const PROBE_DEADLINE: Duration = Duration::from_secs(2);
const PROBE_INTERVAL: Duration = Duration::from_secs(3);
const MAX_PROBE_ADDRESSES: usize = 8;
const MAX_SNAPSHOT_BYTES: usize = 1024 * 1024;
const MAX_FORWARD_BYTES: usize = 64 * 1024;

fn unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

/// Validates wire API compatibility (`1.x` with integer minor version and no leading zeros).
pub fn api_compatible(version: &str) -> bool {
    let Some((major, minor)) = version.split_once('.') else {
        return false;
    };
    major == "1"
        && !minor.is_empty()
        && minor.bytes().all(|b| b.is_ascii_digit())
        && (minor == "0" || !minor.starts_with('0'))
        && minor.parse::<u32>().is_ok()
}

struct IfAddrsGuard(*mut libc::ifaddrs);

impl Drop for IfAddrsGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: `self.0` was allocated by `libc::getifaddrs` and is freed once on drop.
            unsafe { libc::freeifaddrs(self.0) };
        }
    }
}

/// Collects non-loopback IPv4 addresses assigned to the named network interfaces.
pub fn interface_ipv4_addrs(interfaces: &[String]) -> Vec<Ipv4Addr> {
    if interfaces.is_empty() {
        return Vec::new();
    }
    let mut head: *mut libc::ifaddrs = std::ptr::null_mut();
    // SAFETY: `head` is a valid out-pointer for `getifaddrs`; freed via `IfAddrsGuard`.
    if unsafe { libc::getifaddrs(&mut head) } != 0 {
        return Vec::new();
    }
    let _guard = IfAddrsGuard(head);
    let mut addrs = Vec::new();
    let mut cur = head;
    while !cur.is_null() {
        // SAFETY: `cur` is a non-null node in the linked list returned by `getifaddrs`.
        let ifa = unsafe { &*cur };
        if !ifa.ifa_name.is_null() && !ifa.ifa_addr.is_null() {
            // SAFETY: `ifa_name` is a NUL-terminated C string per `getifaddrs` contract.
            if let Ok(name) = unsafe { CStr::from_ptr(ifa.ifa_name) }.to_str()
                && interfaces.iter().any(|allowed| allowed == name)
            {
                // SAFETY: `ifa_addr` points to a valid `sockaddr` header.
                let family = unsafe { (*ifa.ifa_addr).sa_family } as i32;
                if family == libc::AF_INET {
                    // SAFETY: `sa_family == AF_INET` guarantees a `sockaddr_in` payload; unaligned read avoids alignment assumptions.
                    let sin = unsafe {
                        std::ptr::read_unaligned(ifa.ifa_addr.cast::<libc::sockaddr_in>())
                    };
                    let ip = Ipv4Addr::from(u32::from_be(sin.sin_addr.s_addr));
                    if !ip.is_loopback() && !addrs.contains(&ip) {
                        addrs.push(ip);
                    }
                }
            }
        }
        cur = ifa.ifa_next;
    }
    addrs
}

/// Computes deduplicated HTTP `Host` authorities from config and discovery interface IPv4s.
pub fn allowed_authorities(node: &Node, listen_port: u16) -> Vec<String> {
    let mut out = Vec::new();
    for host in &node.allowed_hosts {
        if !out.contains(host) {
            out.push(host.clone());
        }
    }
    for ip in interface_ipv4_addrs(&node.discovery_interfaces) {
        if node.listen.ip().is_unspecified() || node.listen.ip() == IpAddr::V4(ip) {
            let authority = format!("{ip}:{listen_port}");
            if !out.contains(&authority) {
                out.push(authority);
            }
        }
    }
    out
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PeerStatus {
    Probing,
    Online,
    Offline,
    Incompatible,
    Conflict,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct NodeSummary {
    pub node_id: String,
    pub name: String,
    pub api_version: String,
    pub is_local: bool,
    pub status: PeerStatus,
    pub stale: bool,
    pub last_seen: Option<u64>,
    pub endpoint: Option<String>,
    pub error: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PeerSnapshotResponse {
    pub node_id: String,
    pub name: String,
    pub is_local: bool,
    pub status: PeerStatus,
    pub stale: bool,
    pub last_seen: Option<u64>,
    pub error: Option<String>,
    pub snapshot: Option<LocalSnapshot>,
}

#[derive(Clone, Debug)]
pub struct DiscoveredInstance {
    pub fullname: String,
    pub name: String,
    pub api_version: String,
    pub port: u16,
    pub addresses: Vec<Ipv4Addr>,
}

#[derive(Clone, Debug)]
pub struct ForwardError {
    pub status: StatusCode,
    pub code: &'static str,
    pub message: String,
}

struct PeerEntry {
    node_id: String,
    name: String,
    api_version: String,
    status: PeerStatus,
    stale: bool,
    last_seen: Option<u64>,
    active_endpoint: Option<String>,
    cached_snapshot: Option<LocalSnapshot>,
    error: Option<String>,
    consecutive_failures: u32,
    next_probe_after: Option<Instant>,
    instances: BTreeMap<String, DiscoveredInstance>,
}

struct InFlightGuard<'a> {
    in_flight: &'a Mutex<BTreeSet<String>>,
    node_id: String,
}

impl Drop for InFlightGuard<'_> {
    fn drop(&mut self) {
        self.in_flight.lock().unwrap().remove(&self.node_id);
    }
}

pub struct PeerRegistry {
    local_node_id: String,
    local_name: String,
    events: Arc<EventBus>,
    self_instance_label: String,
    self_fullname: Mutex<String>,
    peers: Mutex<BTreeMap<String, PeerEntry>>,
    in_flight: Mutex<BTreeSet<String>>,
    probe_client: reqwest::Client,
    forward_client: reqwest::Client,
    forward_timeout: Duration,
}

impl PeerRegistry {
    /// Creates a registry with the default 5-second forwarding timeout.
    pub fn new(local_node_id: String, local_name: String, events: Arc<EventBus>) -> Arc<Self> {
        Self::new_with_timeout(local_node_id, local_name, events, Duration::from_secs(5))
    }

    /// Creates a registry with an explicit forwarding timeout.
    pub fn new_with_timeout(
        local_node_id: String,
        local_name: String,
        events: Arc<EventBus>,
        forward_timeout: Duration,
    ) -> Arc<Self> {
        let self_instance_label = format!("lb-{}", Uuid::new_v4());
        let initial_fullname = format!("{self_instance_label}.{MDNS_SERVICE}");
        let probe_client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_millis(500))
            .timeout(PROBE_DEADLINE)
            .build()
            .expect("failed to build probe HTTP client");
        let forward_client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(forward_timeout)
            .timeout(forward_timeout)
            .build()
            .expect("failed to build forward HTTP client");
        Arc::new(Self {
            local_node_id,
            local_name,
            events,
            self_instance_label,
            self_fullname: Mutex::new(initial_fullname),
            peers: Mutex::new(BTreeMap::new()),
            in_flight: Mutex::new(BTreeSet::new()),
            probe_client,
            forward_client,
            forward_timeout,
        })
    }

    pub fn local_node_id(&self) -> &str {
        &self.local_node_id
    }

    pub fn self_instance(&self) -> &str {
        &self.self_instance_label
    }

    pub fn set_self_fullname(&self, fullname: String) {
        *self.self_fullname.lock().unwrap() = fullname;
    }

    fn is_self_fullname(&self, fullname: &str) -> bool {
        *self.self_fullname.lock().unwrap() == fullname
    }

    /// Inserts or updates a discovered mDNS service instance for `node_id`.
    pub fn upsert_instance(&self, node_id: String, instance: DiscoveredInstance) {
        if self.is_self_fullname(&instance.fullname) {
            return;
        }
        let detached_from = {
            let mut peers = self.peers.lock().unwrap();
            let detached_from = detach_instance(
                &mut peers,
                &self.local_node_id,
                &instance.fullname,
                Some(&node_id),
            );
            let is_new = !peers.contains_key(&node_id);
            if is_new && peers.len() >= MAX_PEERS {
                drop(peers);
                if let Some(prev_id) = detached_from {
                    self.events.publish("peer_changed", &prev_id, None, None);
                }
                return;
            }
            let entry = peers.entry(node_id.clone()).or_insert_with(|| PeerEntry {
                node_id: node_id.clone(),
                name: instance.name.clone(),
                api_version: instance.api_version.clone(),
                status: PeerStatus::Probing,
                stale: false,
                last_seen: None,
                active_endpoint: None,
                cached_snapshot: None,
                error: None,
                consecutive_failures: 0,
                next_probe_after: None,
                instances: BTreeMap::new(),
            });
            entry.instances.insert(instance.fullname.clone(), instance);
            reconcile_entry_status(&self.local_node_id, entry, is_new);
            detached_from
        };

        if let Some(prev_id) = detached_from {
            self.events.publish("peer_changed", &prev_id, None, None);
        }
        self.events.publish("peer_changed", &node_id, None, None);
    }

    /// Removes a disappeared mDNS instance by its full service name.
    pub fn remove_instance(&self, fullname: &str) {
        let affected = {
            let mut peers = self.peers.lock().unwrap();
            detach_instance(&mut peers, &self.local_node_id, fullname, None)
        };
        if let Some(node_id) = affected {
            self.events.publish("peer_changed", &node_id, None, None);
        }
    }

    /// Registers a static peer endpoint (primarily for deterministic testing).
    pub fn register_static_peer(
        &self,
        node_id: String,
        instance: String,
        name: String,
        api_version: String,
        ip: Ipv4Addr,
        port: u16,
    ) {
        self.upsert_instance(
            node_id,
            DiscoveredInstance {
                fullname: instance,
                name,
                api_version,
                port,
                addresses: vec![ip],
            },
        );
    }

    /// Probes a peer immediately, ignoring any active failure backoff.
    pub async fn probe_now(&self, node_id: &str) {
        self.probe_peer(node_id, true).await;
    }

    /// Probes a peer if eligible and not currently in failure backoff.
    pub async fn probe_once(&self, node_id: &str) {
        self.probe_peer(node_id, false).await;
    }

    async fn probe_peer(&self, node_id: &str, ignore_backoff: bool) {
        if node_id == self.local_node_id {
            return;
        }
        {
            let mut active = self.in_flight.lock().unwrap();
            if !active.insert(node_id.to_owned()) {
                return;
            }
        }
        let _guard = InFlightGuard {
            in_flight: &self.in_flight,
            node_id: node_id.to_owned(),
        };

        let candidate = {
            let peers = self.peers.lock().unwrap();
            let Some(entry) = peers.get(node_id) else {
                return;
            };
            if matches!(
                entry.status,
                PeerStatus::Conflict | PeerStatus::Incompatible
            ) || entry.instances.len() != 1
            {
                return;
            }
            if !ignore_backoff
                && let Some(after) = entry.next_probe_after
                && Instant::now() < after
            {
                return;
            }
            entry.instances.values().next().cloned()
        };
        let Some(instance) = candidate else {
            return;
        };

        let result = self.fetch_peer_snapshot(node_id, &instance).await;
        let (emit_peer, emit_snapshot) =
            self.apply_probe_result(node_id, &instance.fullname, result);

        if emit_peer {
            self.events.publish("peer_changed", node_id, None, None);
        }
        if emit_snapshot {
            self.events.publish("snapshot_changed", node_id, None, None);
        }
    }

    async fn fetch_peer_snapshot(
        &self,
        expected_node_id: &str,
        instance: &DiscoveredInstance,
    ) -> Result<(String, LocalSnapshot), String> {
        let mut addrs = instance.addresses.clone();
        addrs.sort();
        addrs.dedup();
        if addrs.is_empty() {
            return Err("no IPv4 addresses available".into());
        }
        let deadline = Instant::now() + PROBE_DEADLINE;
        let mut errors = Vec::new();
        for ip in addrs.into_iter().take(MAX_PROBE_ADDRESSES) {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                errors.push("probe deadline exceeded".into());
                break;
            }
            let endpoint = format!("http://{ip}:{}", instance.port);
            let url = format!("{endpoint}/api/v1/local/snapshot");
            match self
                .probe_single_address(expected_node_id, &url, remaining)
                .await
            {
                Ok(snapshot) => return Ok((endpoint, snapshot)),
                Err(err) => errors.push(format!("{url}: {err}")),
            }
        }
        Err(errors.join("; "))
    }

    async fn probe_single_address(
        &self,
        expected_node_id: &str,
        url: &str,
        timeout: Duration,
    ) -> Result<LocalSnapshot, String> {
        let response = self
            .probe_client
            .get(url)
            .timeout(timeout)
            .send()
            .await
            .map_err(|e| e.to_string())?
            .error_for_status()
            .map_err(|e| e.to_string())?;
        let body = read_capped_bytes(response, MAX_SNAPSHOT_BYTES)
            .await
            .map_err(|e| e.to_string())?;
        let snapshot: LocalSnapshot =
            serde_json::from_slice(&body).map_err(|e| format!("invalid snapshot JSON: {e}"))?;
        if snapshot.node_id != expected_node_id {
            return Err(format!(
                "snapshot node_id mismatch (expected {expected_node_id}, got {})",
                snapshot.node_id
            ));
        }
        if !api_compatible(&snapshot.api_version) {
            return Err(format!(
                "incompatible snapshot api_version {}",
                snapshot.api_version
            ));
        }
        Ok(snapshot)
    }

    fn apply_probe_result(
        &self,
        node_id: &str,
        instance_fullname: &str,
        result: Result<(String, LocalSnapshot), String>,
    ) -> (bool, bool) {
        let mut peers = self.peers.lock().unwrap();
        let Some(entry) = peers.get_mut(node_id) else {
            return (false, false);
        };
        if matches!(
            entry.status,
            PeerStatus::Conflict | PeerStatus::Incompatible
        ) || entry.instances.len() != 1
            || !entry.instances.contains_key(instance_fullname)
        {
            return (false, false);
        }

        match result {
            Ok((endpoint, snapshot)) => {
                let prev_status = entry.status;
                let prev_name = entry.name.clone();
                let prev_stale = entry.stale;
                if !snapshot.first.node.is_empty() {
                    entry.name = snapshot.first.node.clone();
                }
                entry.api_version = snapshot.api_version.clone();
                let snapshot_changed = snapshot_differs(entry.cached_snapshot.as_ref(), &snapshot);
                entry.status = PeerStatus::Online;
                entry.stale = false;
                entry.consecutive_failures = 0;
                entry.next_probe_after = None;
                entry.last_seen = Some(unix_secs());
                entry.active_endpoint = Some(endpoint);
                entry.cached_snapshot = Some(snapshot);
                entry.error = None;
                let peer_changed =
                    prev_status != PeerStatus::Online || prev_name != entry.name || prev_stale;
                (peer_changed, snapshot_changed)
            }
            Err(err) => {
                let prev_status = entry.status;
                let prev_stale = entry.stale;
                entry.consecutive_failures = entry.consecutive_failures.saturating_add(1);
                entry.error = Some(err);
                if entry.consecutive_failures >= 3 {
                    entry.status = PeerStatus::Offline;
                    entry.stale = entry.cached_snapshot.is_some();
                    entry.active_endpoint = None;
                    entry.next_probe_after =
                        Some(Instant::now() + probe_backoff(node_id, entry.consecutive_failures));
                    let peer_changed =
                        prev_status != PeerStatus::Offline || prev_stale != entry.stale;
                    (peer_changed, false)
                } else {
                    (false, false)
                }
            }
        }
    }

    /// Spawns a background task probing all peers concurrently every 3 seconds.
    pub fn spawn_probe_loop(self: &Arc<Self>) -> tokio::task::JoinHandle<()> {
        let registry = Arc::clone(self);
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(PROBE_INTERVAL);
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                interval.tick().await;
                let node_ids: Vec<String> = {
                    let peers = registry.peers.lock().unwrap();
                    peers.keys().cloned().collect()
                };
                let mut tasks = tokio::task::JoinSet::new();
                for node_id in node_ids {
                    let reg = Arc::clone(&registry);
                    tasks.spawn(async move {
                        reg.probe_once(&node_id).await;
                    });
                }
                while tasks.join_next().await.is_some() {}
            }
        })
    }

    /// Lists the local node first, followed by discovered peers sorted by `node_id`.
    pub fn list_nodes(&self) -> Vec<NodeSummary> {
        let mut nodes = vec![NodeSummary {
            node_id: self.local_node_id.clone(),
            name: self.local_name.clone(),
            api_version: API_VERSION.into(),
            is_local: true,
            status: PeerStatus::Online,
            stale: false,
            last_seen: Some(unix_secs()),
            endpoint: None,
            error: None,
        }];
        let peers = self.peers.lock().unwrap();
        for entry in peers.values() {
            nodes.push(NodeSummary {
                node_id: entry.node_id.clone(),
                name: entry.name.clone(),
                api_version: entry.api_version.clone(),
                is_local: false,
                status: entry.status,
                stale: entry.stale,
                last_seen: entry.last_seen,
                endpoint: entry.active_endpoint.clone(),
                error: entry.error.clone(),
            });
        }
        nodes
    }

    /// Returns the cached snapshot and status metadata for a peer node.
    pub fn peer_snapshot(&self, node_id: &str) -> Option<PeerSnapshotResponse> {
        let peers = self.peers.lock().unwrap();
        peers.get(node_id).map(|entry| PeerSnapshotResponse {
            node_id: entry.node_id.clone(),
            name: entry.name.clone(),
            is_local: false,
            status: entry.status,
            stale: entry.stale,
            last_seen: entry.last_seen,
            error: entry.error.clone(),
            snapshot: entry.cached_snapshot.clone(),
        })
    }

    fn resolve_forward_endpoint(&self, node_id: &str) -> Result<String, ForwardError> {
        let peers = self.peers.lock().unwrap();
        if node_id == self.local_node_id {
            if let Some(entry) = peers.get(node_id)
                && entry.status == PeerStatus::Conflict
            {
                return Err(ForwardError {
                    status: StatusCode::CONFLICT,
                    code: "identity_conflict",
                    message: entry
                        .error
                        .clone()
                        .unwrap_or_else(|| "duplicate node_id detected on network".into()),
                });
            }
            return Err(ForwardError {
                status: StatusCode::BAD_REQUEST,
                code: "invalid_target",
                message: "cannot forward request to local node".into(),
            });
        }
        let Some(entry) = peers.get(node_id) else {
            return Err(ForwardError {
                status: StatusCode::NOT_FOUND,
                code: "not_found",
                message: format!("unknown peer node {node_id}"),
            });
        };
        if entry.status == PeerStatus::Conflict {
            return Err(ForwardError {
                status: StatusCode::CONFLICT,
                code: "identity_conflict",
                message: entry
                    .error
                    .clone()
                    .unwrap_or_else(|| "duplicate node_id detected on network".into()),
            });
        }
        if entry.status != PeerStatus::Online {
            return Err(ForwardError {
                status: StatusCode::SERVICE_UNAVAILABLE,
                code: "peer_offline",
                message: entry
                    .error
                    .clone()
                    .unwrap_or_else(|| "peer is not online".into()),
            });
        }
        entry.active_endpoint.clone().ok_or_else(|| ForwardError {
            status: StatusCode::SERVICE_UNAVAILABLE,
            code: "peer_offline",
            message: "peer has no active endpoint".into(),
        })
    }

    /// Forwards a single non-retried JSON POST to `/api/v1/local/{local_subpath}` on `node_id`.
    pub async fn forward_post(
        &self,
        node_id: &str,
        local_subpath: &str,
        body: serde_json::Value,
    ) -> Result<(StatusCode, serde_json::Value), ForwardError> {
        let endpoint = self.resolve_forward_endpoint(node_id)?;
        let subpath = local_subpath.trim_start_matches('/');
        let url = format!("{endpoint}/api/v1/local/{subpath}");
        let req = self
            .forward_client
            .post(url)
            .header("Content-Type", "application/json")
            .header("X-Localbyte-Request", "1")
            .json(&body)
            .timeout(self.forward_timeout);
        execute_forward(req).await
    }

    /// Forwards a GET request to `/api/v1/local/{local_subpath}` on `node_id`.
    pub async fn forward_get(
        &self,
        node_id: &str,
        local_subpath: &str,
    ) -> Result<(StatusCode, serde_json::Value), ForwardError> {
        let endpoint = self.resolve_forward_endpoint(node_id)?;
        let subpath = local_subpath.trim_start_matches('/');
        let url = format!("{endpoint}/api/v1/local/{subpath}");
        let req = self.forward_client.get(url).timeout(self.forward_timeout);
        execute_forward(req).await
    }
}

fn detach_instance(
    peers: &mut BTreeMap<String, PeerEntry>,
    local_node_id: &str,
    fullname: &str,
    skip_node_id: Option<&str>,
) -> Option<String> {
    let target_id = peers
        .iter()
        .find(|(id, entry)| {
            skip_node_id.is_none_or(|skip| *id != skip) && entry.instances.contains_key(fullname)
        })
        .map(|(id, _)| id.clone())?;

    let should_remove = {
        let entry = peers.get_mut(&target_id).unwrap();
        entry.instances.remove(fullname);
        if entry.instances.is_empty() {
            if target_id == local_node_id {
                true
            } else {
                entry.status = PeerStatus::Offline;
                entry.stale = entry.cached_snapshot.is_some();
                entry.active_endpoint = None;
                entry.error = Some("peer disappeared from discovery".into());
                false
            }
        } else {
            reconcile_entry_status(local_node_id, entry, false);
            false
        }
    };
    if should_remove {
        peers.remove(&target_id);
    }
    Some(target_id)
}

fn reconcile_entry_status(local_node_id: &str, entry: &mut PeerEntry, is_new: bool) {
    if entry.node_id == local_node_id {
        entry.status = PeerStatus::Conflict;
        entry.active_endpoint = None;
        entry.error = Some("duplicate node_id detected on network".into());
        return;
    }
    if entry.instances.len() > 1 {
        entry.status = PeerStatus::Conflict;
        entry.active_endpoint = None;
        entry.error = Some("duplicate node_id instances discovered".into());
        return;
    }
    let Some(remaining) = entry.instances.values().next().cloned() else {
        return;
    };
    entry.name = remaining.name;
    entry.api_version = remaining.api_version;
    if !api_compatible(&entry.api_version) {
        entry.status = PeerStatus::Incompatible;
        entry.active_endpoint = None;
        entry.error = Some(format!("incompatible api_version {}", entry.api_version));
    } else if is_new
        || matches!(
            entry.status,
            PeerStatus::Conflict | PeerStatus::Incompatible | PeerStatus::Offline
        )
    {
        entry.status = PeerStatus::Probing;
        entry.consecutive_failures = 0;
        entry.next_probe_after = None;
        entry.error = None;
    }
}

fn snapshot_differs(previous: Option<&LocalSnapshot>, current: &LocalSnapshot) -> bool {
    let Some(prev) = previous else {
        return true;
    };
    if prev.revision != current.revision
        || prev.boot_id != current.boot_id
        || prev.observed_at != current.observed_at
    {
        return true;
    }
    serde_json::to_vec(prev).ok() != serde_json::to_vec(current).ok()
}

fn probe_backoff(node_id: &str, consecutive_failures: u32) -> Duration {
    let shift = consecutive_failures.saturating_sub(3).min(4);
    let base = Duration::from_secs(3)
        .saturating_mul(1u32 << shift)
        .min(Duration::from_secs(30));
    let mut hasher = DefaultHasher::new();
    node_id.hash(&mut hasher);
    consecutive_failures.hash(&mut hasher);
    unix_secs().hash(&mut hasher);
    let jitter_ms = hasher.finish() % 500;
    base + Duration::from_millis(jitter_ms)
}

enum CappedReadError {
    Transport(reqwest::Error),
    TooLarge(usize),
}

impl std::fmt::Display for CappedReadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Transport(err) => write!(f, "{err}"),
            Self::TooLarge(limit) => write!(f, "response exceeded {limit} bytes"),
        }
    }
}

async fn read_capped_bytes(
    mut response: reqwest::Response,
    max_bytes: usize,
) -> Result<Vec<u8>, CappedReadError> {
    if response
        .content_length()
        .is_some_and(|len| len > max_bytes as u64)
    {
        return Err(CappedReadError::TooLarge(max_bytes));
    }
    let mut buf = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(CappedReadError::Transport)? {
        if buf.len().saturating_add(chunk.len()) > max_bytes {
            return Err(CappedReadError::TooLarge(max_bytes));
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(buf)
}

async fn execute_forward(
    request: reqwest::RequestBuilder,
) -> Result<(StatusCode, serde_json::Value), ForwardError> {
    let response = request.send().await.map_err(|err| ForwardError {
        status: StatusCode::GATEWAY_TIMEOUT,
        code: "peer_timeout_uncertain",
        message: format!("peer request failed or timed out: {err}"),
    })?;
    let status =
        StatusCode::from_u16(response.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
    let body = read_capped_bytes(response, MAX_FORWARD_BYTES)
        .await
        .map_err(|err| match err {
            CappedReadError::Transport(e) => ForwardError {
                status: StatusCode::GATEWAY_TIMEOUT,
                code: "peer_timeout_uncertain",
                message: format!("peer response read failed or timed out: {e}"),
            },
            CappedReadError::TooLarge(limit) => ForwardError {
                status: StatusCode::BAD_GATEWAY,
                code: "invalid_peer_response",
                message: format!("peer response exceeded {limit} bytes"),
            },
        })?;
    let json = serde_json::from_slice(&body).map_err(|err| ForwardError {
        status: StatusCode::BAD_GATEWAY,
        code: "invalid_peer_response",
        message: format!("peer returned invalid JSON: {err}"),
    })?;
    Ok((status, json))
}

pub struct MdnsHandle {
    mdns: Option<ServiceDaemon>,
    fullname: String,
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Drop for MdnsHandle {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(handle) = self.thread.take() {
            let deadline = Instant::now() + Duration::from_millis(250);
            while !handle.is_finished() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(10));
            }
            if handle.is_finished() {
                let _ = handle.join();
            }
        }
        if let Some(mdns) = self.mdns.take() {
            if let Ok(rx) = mdns.unregister(&self.fullname) {
                let _ = rx.recv_timeout(Duration::from_secs(2));
            }
            std::thread::sleep(Duration::from_millis(200));
            if let Ok(rx) = mdns.shutdown() {
                let _ = rx.recv_timeout(Duration::from_secs(2));
            }
        }
    }
}

/// Starts mDNS registration and browsing on the configured opt-in interfaces.
pub fn start_mdns(
    registry: Arc<PeerRegistry>,
    interfaces: &[String],
    listen_port: u16,
) -> Result<MdnsHandle, String> {
    let mdns = ServiceDaemon::new().map_err(|e| e.to_string())?;
    mdns.disable_interface(IfKind::All)
        .map_err(|e| e.to_string())?;
    for iface in interfaces {
        mdns.enable_interface(iface.as_str())
            .map_err(|e| e.to_string())?;
    }
    mdns.set_ip_check_interval(2).map_err(|e| e.to_string())?;

    let instance = registry.self_instance().to_owned();
    let host = format!("{instance}.local.");
    let properties = [
        ("node_id", registry.local_node_id().to_owned()),
        ("name", registry.local_name.clone()),
        ("api_version", API_VERSION.into()),
    ];
    let info = ServiceInfo::new(
        MDNS_SERVICE,
        &instance,
        &host,
        "",
        listen_port,
        &properties[..],
    )
    .map_err(|e| e.to_string())?
    .enable_addr_auto();
    let fullname = info.get_fullname().to_owned();
    registry.set_self_fullname(fullname.clone());

    mdns.register(info).map_err(|e| e.to_string())?;
    let events = mdns.browse(MDNS_SERVICE).map_err(|e| e.to_string())?;

    let stop = Arc::new(AtomicBool::new(false));
    let thread_stop = Arc::clone(&stop);
    let thread = std::thread::spawn(move || {
        while !thread_stop.load(Ordering::Acquire) {
            if let Ok(event) = events.recv_timeout(Duration::from_millis(100)) {
                match event {
                    ServiceEvent::ServiceResolved(resolved) => {
                        handle_resolved(&registry, &resolved);
                    }
                    ServiceEvent::ServiceRemoved(_, removed_fullname) => {
                        registry.remove_instance(&removed_fullname);
                    }
                    _ => {}
                }
            }
        }
    });

    Ok(MdnsHandle {
        mdns: Some(mdns),
        fullname,
        stop,
        thread: Some(thread),
    })
}

fn handle_resolved(registry: &PeerRegistry, info: &ResolvedService) {
    let fullname = info.get_fullname().to_owned();
    let Some(node_id) = info.get_property_val_str("node_id") else {
        registry.remove_instance(&fullname);
        return;
    };
    if Uuid::parse_str(node_id).is_err() {
        registry.remove_instance(&fullname);
        return;
    }
    let Some(name) = info.get_property_val_str("name") else {
        registry.remove_instance(&fullname);
        return;
    };
    let Some(api_version) = info.get_property_val_str("api_version") else {
        registry.remove_instance(&fullname);
        return;
    };
    let port = info.get_port();
    if name.is_empty() || port == 0 {
        registry.remove_instance(&fullname);
        return;
    }
    let mut addresses: Vec<Ipv4Addr> = info.get_addresses_v4().into_iter().collect();
    addresses.sort();
    registry.upsert_instance(
        node_id.to_owned(),
        DiscoveredInstance {
            fullname,
            name: name.to_owned(),
            api_version: api_version.to_owned(),
            port,
            addresses,
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        operations::{Operation, Snapshot},
        workstation::ProjectSnapshot,
    };
    use axum::{Json, Router, routing::get};
    use std::sync::atomic::AtomicUsize;
    use tokio::net::TcpListener;

    fn test_node(listen: &str, allowed_hosts: Vec<&str>, interfaces: Vec<String>) -> Node {
        Node {
            name: "local-node".into(),
            listen: listen.parse().unwrap(),
            allowed_hosts: allowed_hosts.into_iter().map(str::to_owned).collect(),
            state_dir: None,
            discovery_interfaces: interfaces,
        }
    }

    fn dummy_snapshot(
        node_id: &str,
        node_name: &str,
        api_version: &str,
        revision: u64,
    ) -> LocalSnapshot {
        let first = Snapshot {
            node: node_name.into(),
            environment: "env-1".into(),
            project: "proj-1".into(),
            service: "svc-1".into(),
            version: "v1".into(),
            model: "m1".into(),
            requested: None,
            active: None,
            versions: vec!["v1".into()],
            models: vec![],
            inventory_error: None,
            container: "running".into(),
            server: "ready".into(),
            busy: false,
            error: None,
            runner: None,
            operation: Some(Operation {
                id: "op-1".into(),
                action: "start".into(),
                state: "succeeded".into(),
                error: None,
                request_id: None,
                node_id: Some(node_id.into()),
            }),
        };
        LocalSnapshot {
            api_version: api_version.into(),
            node_id: node_id.into(),
            boot_id: "boot-remote".into(),
            revision,
            observed_at: 1_700_000_000 + revision,
            metrics: Default::default(),
            first: first.clone(),
            projects: Vec::<ProjectSnapshot>::new(),
            environments: vec![first],
        }
    }

    #[test]
    fn api_compatible_checks() {
        for valid in ["1.0", "1.1", "1.12", "1.999"] {
            assert!(api_compatible(valid), "expected {valid} to be compatible");
        }
        for invalid in [
            "",
            "1",
            "1.",
            "2.0",
            "0.1",
            "01.0",
            "1.00",
            "1.01",
            "1.x",
            "1.+1",
            "1.0.0",
            "1.4294967296",
        ] {
            assert!(
                !api_compatible(invalid),
                "expected {invalid} to be incompatible"
            );
        }
    }

    #[test]
    fn dedup_and_duplicate_uuid_conflict_including_self() {
        let bus = EventBus::new("boot-1".into());
        let local_id = Uuid::new_v4().to_string();
        let peer_id = Uuid::new_v4().to_string();
        let reg = PeerRegistry::new(local_id.clone(), "local".into(), bus);

        // Self-announcement is ignored.
        let self_full = format!("{}.{MDNS_SERVICE}", reg.self_instance());
        reg.set_self_fullname(self_full.clone());
        reg.upsert_instance(
            local_id.clone(),
            DiscoveredInstance {
                fullname: self_full,
                name: "local".into(),
                api_version: "1.1".into(),
                port: 19140,
                addresses: vec![Ipv4Addr::new(192, 168, 1, 10)],
            },
        );
        assert_eq!(reg.list_nodes().len(), 1);

        // Foreign instance claiming local_id triggers Conflict immediately.
        let rogue_full = format!("lb-{}.{MDNS_SERVICE}", Uuid::new_v4());
        reg.upsert_instance(
            local_id.clone(),
            DiscoveredInstance {
                fullname: rogue_full.clone(),
                name: "impostor".into(),
                api_version: "1.1".into(),
                port: 19140,
                addresses: vec![Ipv4Addr::new(192, 168, 1, 99)],
            },
        );
        let nodes = reg.list_nodes();
        assert_eq!(nodes.len(), 2);
        assert!(nodes[0].is_local);
        assert_eq!(nodes[0].status, PeerStatus::Online);
        assert!(!nodes[1].is_local);
        assert_eq!(nodes[1].node_id, local_id);
        assert_eq!(nodes[1].status, PeerStatus::Conflict);
        assert_eq!(
            nodes[1].error.as_deref(),
            Some("duplicate node_id detected on network")
        );

        // Removing the rogue instance clears the self-conflict entry.
        reg.remove_instance(&rogue_full);
        assert_eq!(reg.list_nodes().len(), 1);

        // Dedup same fullname for peer_id.
        let inst1 = format!("lb-{}.{MDNS_SERVICE}", Uuid::new_v4());
        reg.upsert_instance(
            peer_id.clone(),
            DiscoveredInstance {
                fullname: inst1.clone(),
                name: "peer".into(),
                api_version: "1.1".into(),
                port: 19140,
                addresses: vec![Ipv4Addr::new(10, 0, 0, 2)],
            },
        );
        reg.upsert_instance(
            peer_id.clone(),
            DiscoveredInstance {
                fullname: inst1.clone(),
                name: "peer".into(),
                api_version: "1.1".into(),
                port: 19140,
                addresses: vec![Ipv4Addr::new(10, 0, 0, 2), Ipv4Addr::new(10, 0, 0, 3)],
            },
        );
        let peer = reg
            .list_nodes()
            .into_iter()
            .find(|n| n.node_id == peer_id)
            .unwrap();
        assert_eq!(peer.status, PeerStatus::Probing);

        // Second distinct fullname for peer_id causes Conflict.
        let inst2 = format!("lb-{}.{MDNS_SERVICE}", Uuid::new_v4());
        reg.upsert_instance(
            peer_id.clone(),
            DiscoveredInstance {
                fullname: inst2,
                name: "peer-dup".into(),
                api_version: "1.1".into(),
                port: 19140,
                addresses: vec![Ipv4Addr::new(10, 0, 0, 4)],
            },
        );
        let peer = reg
            .list_nodes()
            .into_iter()
            .find(|n| n.node_id == peer_id)
            .unwrap();
        assert_eq!(peer.status, PeerStatus::Conflict);

        // Removing inst1 leaves 1 instance and transitions back to Probing (or Incompatible).
        reg.remove_instance(&inst1);
        let peer = reg
            .list_nodes()
            .into_iter()
            .find(|n| n.node_id == peer_id)
            .unwrap();
        assert_eq!(peer.status, PeerStatus::Probing);
    }

    #[tokio::test]
    async fn three_probe_offline_retains_stale_snapshot() {
        let bus = EventBus::new("boot-probe".into());
        let local_id = Uuid::new_v4().to_string();
        let peer_id = Uuid::new_v4().to_string();
        let reg = PeerRegistry::new(local_id, "local".into(), bus);

        let fail_mode = Arc::new(AtomicBool::new(false));
        let hits = Arc::new(AtomicUsize::new(0));
        let app_fail = Arc::clone(&fail_mode);
        let app_hits = Arc::clone(&hits);
        let pid = peer_id.clone();

        let app = Router::new().route(
            "/api/v1/local/snapshot",
            get(move || {
                let fail = app_fail.load(Ordering::Acquire);
                let rev = app_hits.fetch_add(1, Ordering::AcqRel) as u64 + 1;
                let id = pid.clone();
                async move {
                    if fail {
                        (
                            StatusCode::INTERNAL_SERVER_ERROR,
                            Json(serde_json::json!({})),
                        )
                    } else {
                        let snap = dummy_snapshot(&id, "remote-b", "1.1", rev);
                        (StatusCode::OK, Json(serde_json::to_value(snap).unwrap()))
                    }
                }
            }),
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });

        reg.register_static_peer(
            peer_id.clone(),
            "static-peer".into(),
            "remote-b".into(),
            "1.1".into(),
            Ipv4Addr::LOCALHOST,
            port,
        );
        reg.probe_now(&peer_id).await;

        let snap_resp = reg.peer_snapshot(&peer_id).unwrap();
        assert_eq!(snap_resp.status, PeerStatus::Online);
        assert!(!snap_resp.stale);
        assert!(snap_resp.last_seen.is_some());
        assert_eq!(snap_resp.snapshot.as_ref().unwrap().revision, 1);

        // Failures 1 and 2 keep Online (3-probe hysteresis).
        fail_mode.store(true, Ordering::Release);
        reg.probe_now(&peer_id).await;
        assert_eq!(
            reg.peer_snapshot(&peer_id).unwrap().status,
            PeerStatus::Online
        );
        reg.probe_now(&peer_id).await;
        assert_eq!(
            reg.peer_snapshot(&peer_id).unwrap().status,
            PeerStatus::Online
        );

        // Failure 3 marks Offline + stale, retaining cached snapshot & last_seen.
        reg.probe_now(&peer_id).await;
        let after_3 = reg.peer_snapshot(&peer_id).unwrap();
        assert_eq!(after_3.status, PeerStatus::Offline);
        assert!(after_3.stale);
        assert!(after_3.last_seen.is_some());
        assert_eq!(after_3.snapshot.as_ref().unwrap().revision, 1);

        server.abort();
    }

    #[test]
    fn allowed_authorities_merges_interface_ips() {
        let non_loopback_iface = first_non_loopback_ipv4_iface();
        let mut ifaces = Vec::new();
        if let Some((ref iface_name, _)) = non_loopback_iface {
            ifaces.push(iface_name.clone());
        }

        // Unspecified listen IP merges interface IPv4s and deduplicates preserving order.
        let mut base_hosts = vec!["localhost:19140".to_owned(), "localhost:19140".to_owned()];
        if let Some((_, ip)) = &non_loopback_iface {
            base_hosts.push(format!("{ip}:19140"));
        }
        let node_unspec = Node {
            name: "local-node".into(),
            listen: "0.0.0.0:19140".parse().unwrap(),
            allowed_hosts: base_hosts,
            state_dir: None,
            discovery_interfaces: ifaces.clone(),
        };
        let auths = allowed_authorities(&node_unspec, 19140);
        assert_eq!(auths[0], "localhost:19140");
        let unique: BTreeSet<_> = auths.iter().collect();
        assert_eq!(unique.len(), auths.len());
        if let Some((_, ip)) = &non_loopback_iface {
            assert!(auths.contains(&format!("{ip}:19140")));
        }

        // Specific listen IP only adds matching interface IPv4, not unrelated ones.
        let node_loopback = test_node("127.0.0.1:19140", vec!["127.0.0.1:19140"], ifaces);
        let auths_loopback = allowed_authorities(&node_loopback, 19140);
        assert_eq!(auths_loopback, vec!["127.0.0.1:19140".to_owned()]);
    }

    #[tokio::test]
    async fn forward_post_and_get_errors_and_single_attempt_timeout() {
        use axum::{http::HeaderMap, routing::post};

        let bus = EventBus::new("boot-fwd".into());
        let local_id = Uuid::new_v4().to_string();
        let peer_id = Uuid::new_v4().to_string();
        let reg = PeerRegistry::new_with_timeout(
            local_id.clone(),
            "local".into(),
            bus,
            Duration::from_millis(150),
        );

        // Unknown -> 404 not_found
        let err = reg
            .forward_get(&peer_id, "operations/op-1")
            .await
            .unwrap_err();
        assert_eq!(err.status, StatusCode::NOT_FOUND);
        assert_eq!(err.code, "not_found");

        let slow_mode = Arc::new(AtomicBool::new(false));
        let post_calls = Arc::new(AtomicUsize::new(0));
        let app_slow = Arc::clone(&slow_mode);
        let app_calls = Arc::clone(&post_calls);
        let pid = peer_id.clone();

        let app = Router::new()
            .route(
                "/api/v1/local/snapshot",
                get(move || {
                    let id = pid.clone();
                    async move {
                        let snap = dummy_snapshot(&id, "remote-b", "1.1", 1);
                        (StatusCode::OK, Json(serde_json::to_value(snap).unwrap()))
                    }
                }),
            )
            .route(
                "/api/v1/local/environments/env-1/start",
                post(
                    move |headers: HeaderMap, Json(body): Json<serde_json::Value>| {
                        let slow = app_slow.load(Ordering::Acquire);
                        app_calls.fetch_add(1, Ordering::AcqRel);
                        async move {
                            assert_eq!(
                                headers
                                    .get("x-localbyte-request")
                                    .and_then(|v| v.to_str().ok()),
                                Some("1")
                            );
                            assert_eq!(
                                headers.get("content-type").and_then(|v| v.to_str().ok()),
                                Some("application/json")
                            );
                            if slow {
                                tokio::time::sleep(Duration::from_millis(400)).await;
                            }
                            (
                                StatusCode::ACCEPTED,
                                Json(serde_json::json!({ "echo": body })),
                            )
                        }
                    },
                ),
            );

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });

        reg.register_static_peer(
            peer_id.clone(),
            "inst-1".into(),
            "remote-b".into(),
            "1.1".into(),
            Ipv4Addr::LOCALHOST,
            port,
        );

        // Before probing (Probing status) -> 503 peer_offline.
        let err = reg
            .forward_post(&peer_id, "environments/env-1/start", serde_json::json!({}))
            .await
            .unwrap_err();
        assert_eq!(err.status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(err.code, "peer_offline");

        // Probe to Online, then forward POST succeeds.
        reg.probe_now(&peer_id).await;
        let (status, json) = reg
            .forward_post(
                &peer_id,
                "environments/env-1/start",
                serde_json::json!({"version": "v1"}),
            )
            .await
            .unwrap();
        assert_eq!(status, StatusCode::ACCEPTED);
        assert_eq!(json["echo"]["version"], "v1");
        assert_eq!(post_calls.load(Ordering::Acquire), 1);

        // Timeout yields 504 peer_timeout_uncertain and never retries POST.
        slow_mode.store(true, Ordering::Release);
        let err = reg
            .forward_post(&peer_id, "environments/env-1/start", serde_json::json!({}))
            .await
            .unwrap_err();
        assert_eq!(err.status, StatusCode::GATEWAY_TIMEOUT);
        assert_eq!(err.code, "peer_timeout_uncertain");
        assert_eq!(post_calls.load(Ordering::Acquire), 2);

        // Duplicate instance -> 409 identity_conflict.
        reg.register_static_peer(
            peer_id.clone(),
            "inst-2".into(),
            "remote-b".into(),
            "1.1".into(),
            Ipv4Addr::LOCALHOST,
            port,
        );
        let err = reg
            .forward_post(&peer_id, "environments/env-1/start", serde_json::json!({}))
            .await
            .unwrap_err();
        assert_eq!(err.status, StatusCode::CONFLICT);
        assert_eq!(err.code, "identity_conflict");

        server.abort();
    }

    fn first_non_loopback_ipv4_iface() -> Option<(String, Ipv4Addr)> {
        let mut head: *mut libc::ifaddrs = std::ptr::null_mut();
        if unsafe { libc::getifaddrs(&mut head) } != 0 {
            return None;
        }
        let _guard = IfAddrsGuard(head);
        let mut cur = head;
        while !cur.is_null() {
            let ifa = unsafe { &*cur };
            if !ifa.ifa_name.is_null() && !ifa.ifa_addr.is_null() {
                let family = unsafe { (*ifa.ifa_addr).sa_family } as i32;
                if family == libc::AF_INET {
                    let sin = unsafe {
                        std::ptr::read_unaligned(ifa.ifa_addr.cast::<libc::sockaddr_in>())
                    };
                    let ip = Ipv4Addr::from(u32::from_be(sin.sin_addr.s_addr));
                    if !ip.is_loopback()
                        && let Ok(name) = unsafe { CStr::from_ptr(ifa.ifa_name) }.to_str()
                    {
                        return Some((name.to_owned(), ip));
                    }
                }
            }
            cur = ifa.ifa_next;
        }
        None
    }
}
