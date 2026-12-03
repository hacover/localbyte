use crate::operations::{Operation, Selection};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    env,
    fmt::Write as _,
    fs::{self, File, OpenOptions, Permissions},
    io::{Read, Write},
    os::unix::{
        fs::{OpenOptionsExt, PermissionsExt},
        io::AsRawFd,
    },
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{SystemTime, UNIX_EPOCH},
};
use uuid::Uuid;

pub const API_VERSION: &str = "1.1";
pub const MAX_RETAINED_OPERATIONS: usize = 64;
pub const MAX_TOMBSTONES: usize = 4096;

const RESTART_UNKNOWN_ERROR: &str =
    "daemon restarted before completion; observe status, do not replay";

pub fn default_state_dir() -> Result<PathBuf, String> {
    if let Some(xdg) = env::var_os("XDG_STATE_HOME").filter(|v| !v.is_empty()) {
        return Ok(PathBuf::from(xdg).join("localbyte"));
    }
    let home = env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .ok_or_else(|| "neither XDG_STATE_HOME nor HOME is set".to_string())?;
    Ok(PathBuf::from(home)
        .join(".local")
        .join("state")
        .join("localbyte"))
}

pub fn unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

pub fn validate_uuid(s: &str) -> Result<Uuid, String> {
    Uuid::parse_str(s).map_err(|e| format!("invalid uuid: {e}"))
}

pub fn canonical_fingerprint(target: &str, action: &str, selection: Option<&Selection>) -> String {
    let canonical = serde_json::json!({
        "target": target,
        "action": action,
        "selection": selection,
    });
    let bytes = serde_json::to_vec(&canonical).expect("canonical JSON serialization cannot fail");
    let digest = Sha256::digest(bytes);
    let mut hex = String::with_capacity(64);
    for byte in digest {
        let _ = write!(hex, "{byte:02x}");
    }
    hex
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DurableOperation {
    pub id: String,
    pub node_id: String,
    pub request_id: String,
    pub fingerprint: String,
    pub target: String,
    pub action: String,
    pub state: String,
    pub error: Option<String>,
    pub created_at: u64,
    pub updated_at: u64,
    pub boot_id: String,
    #[serde(default)]
    pub launch_nonce: Option<String>,
}

impl DurableOperation {
    pub fn to_operation(&self) -> Operation {
        Operation {
            id: self.id.clone(),
            action: self.action.clone(),
            state: self.state.clone(),
            error: self.error.clone(),
            request_id: Some(self.request_id.clone()),
            node_id: Some(self.node_id.clone()),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DedupTombstone {
    pub request_id: String,
    pub operation_id: String,
    pub target: String,
    pub action: String,
    pub fingerprint: String,
    pub state: String,
    pub error: Option<String>,
    pub created_at: u64,
}

impl DedupTombstone {
    pub fn to_operation(&self, node_id: &str) -> Operation {
        Operation {
            id: self.operation_id.clone(),
            action: self.action.clone(),
            state: self.state.clone(),
            error: self.error.clone(),
            request_id: Some(self.request_id.clone()),
            node_id: Some(node_id.to_owned()),
        }
    }
}

#[derive(Debug)]
pub enum DedupOutcome {
    New,
    Existing(Operation),
    PayloadConflict,
}

struct Inner {
    operations: HashMap<String, DurableOperation>,
    by_request_id: HashMap<String, String>,
    tombstones: Vec<DedupTombstone>,
}

// Explicit unlock matters in a multithreaded process: a concurrent fork can
// temporarily inherit even a CLOEXEC descriptor until exec. Closing only our
// copy would leave the flock held by that unrelated child.
struct DaemonLock(File);

impl Drop for DaemonLock {
    fn drop(&mut self) {
        // SAFETY: this guard owns the open descriptor and exclusive flock.
        unsafe {
            libc::flock(self.0.as_raw_fd(), libc::LOCK_UN);
        }
    }
}

pub struct StateStore {
    _lock_file: DaemonLock,
    dir: PathBuf,
    ops_dir: PathBuf,
    tombstones_path: PathBuf,
    node_id: String,
    boot_id: String,
    inner: Mutex<Inner>,
}

impl StateStore {
    pub fn open(dir: &Path) -> Result<Arc<Self>, String> {
        let ops_dir = dir.join("operations");
        let lock_path = dir.join("daemon.lock");
        let node_id_path = dir.join("node-id");
        let tombstones_path = dir.join("tombstones.json");

        ensure_not_symlink(dir)?;
        ensure_dir_0700(dir)?;
        ensure_not_symlink(&ops_dir)?;
        ensure_dir_0700(&ops_dir)?;

        ensure_not_symlink(&lock_path)?;
        ensure_not_symlink(&node_id_path)?;
        ensure_not_symlink(&tombstones_path)?;

        let lock_file = acquire_daemon_lock(&lock_path)?;
        let node_id = load_or_create_node_id(dir, &node_id_path)?;
        let boot_id = Uuid::new_v4().to_string();

        let tombstones = load_tombstones(&tombstones_path)?;
        let mut operations = HashMap::new();
        let mut by_request_id = HashMap::new();

        for mut op in load_operations(&ops_dir)? {
            // Complete an interrupted eviction if a tombstone was persisted before unlinking.
            if tombstones.iter().any(|t| t.operation_id == op.id) {
                let stale_path = ops_dir.join(format!("{}.json", op.id));
                let _ = fs::remove_file(stale_path);
                continue;
            }
            if matches!(op.state.as_str(), "accepted" | "running") {
                op.state = "unknown".into();
                op.error = Some(RESTART_UNKNOWN_ERROR.into());
                op.updated_at = unix_secs();
                persist_operation(&ops_dir, &op)?;
            }
            if by_request_id
                .insert(op.request_id.clone(), op.id.clone())
                .is_some()
            {
                return Err(format!(
                    "duplicate request_id in stored operations: {}",
                    op.request_id
                ));
            }
            if operations.insert(op.id.clone(), op).is_some() {
                return Err("duplicate operation id in stored operations".into());
            }
        }

        Ok(Arc::new(Self {
            _lock_file: lock_file,
            dir: dir.to_path_buf(),
            ops_dir,
            tombstones_path,
            node_id,
            boot_id,
            inner: Mutex::new(Inner {
                operations,
                by_request_id,
                tombstones,
            }),
        }))
    }

    pub fn node_id(&self) -> &str {
        &self.node_id
    }

    pub fn boot_id(&self) -> &str {
        &self.boot_id
    }

    pub fn check_request(&self, request_id: &str, fingerprint: &str) -> DedupOutcome {
        let inner = self.inner.lock().unwrap();
        if let Some(op_id) = inner.by_request_id.get(request_id)
            && let Some(op) = inner.operations.get(op_id)
        {
            return if op.fingerprint == fingerprint {
                DedupOutcome::Existing(op.to_operation())
            } else {
                DedupOutcome::PayloadConflict
            };
        }
        if let Some(tomb) = inner.tombstones.iter().find(|t| t.request_id == request_id) {
            return if tomb.fingerprint == fingerprint {
                DedupOutcome::Existing(tomb.to_operation(&self.node_id))
            } else {
                DedupOutcome::PayloadConflict
            };
        }
        DedupOutcome::New
    }

    pub fn record_accepted(&self, op: DurableOperation) -> Result<(), String> {
        validate_safe_id(&op.id)?;
        if op.request_id.is_empty() {
            return Err("operation request_id must not be empty".into());
        }

        let mut inner = self.inner.lock().unwrap();
        if inner.operations.contains_key(&op.id) {
            return Err(format!("duplicate operation id: {}", op.id));
        }
        if inner.by_request_id.contains_key(&op.request_id)
            || inner
                .tombstones
                .iter()
                .any(|t| t.request_id == op.request_id)
        {
            return Err(format!("duplicate request_id: {}", op.request_id));
        }

        while inner
            .operations
            .values()
            .filter(|existing| is_terminal_state(&existing.state))
            .count()
            >= MAX_RETAINED_OPERATIONS
        {
            let Some(oldest_id) = inner
                .operations
                .values()
                .filter(|existing| is_terminal_state(&existing.state))
                .min_by(|a, b| (a.created_at, a.id.as_str()).cmp(&(b.created_at, b.id.as_str())))
                .map(|existing| existing.id.clone())
            else {
                break;
            };

            if inner.tombstones.len() >= MAX_TOMBSTONES {
                return Err("storage_unavailable: dedup tombstone capacity reached".into());
            }

            let evicted = inner
                .operations
                .get(&oldest_id)
                .expect("oldest terminal operation exists")
                .clone();
            let tombstone = DedupTombstone {
                request_id: evicted.request_id.clone(),
                operation_id: evicted.id.clone(),
                target: evicted.target.clone(),
                action: evicted.action.clone(),
                fingerprint: evicted.fingerprint.clone(),
                state: evicted.state.clone(),
                error: evicted.error.clone(),
                created_at: evicted.created_at,
            };

            inner.tombstones.push(tombstone);
            let tomb_bytes = serde_json::to_vec(&inner.tombstones).map_err(|e| e.to_string())?;
            if let Err(err) = atomic_write(&self.dir, &self.tombstones_path, &tomb_bytes) {
                inner.tombstones.pop();
                return Err(err);
            }

            let evicted_path = self.ops_dir.join(format!("{oldest_id}.json"));
            match fs::remove_file(&evicted_path) {
                Ok(()) => {}
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                Err(err) => {
                    return Err(format!(
                        "failed to remove evicted operation {}: {err}",
                        evicted_path.display()
                    ));
                }
            }

            inner.operations.remove(&oldest_id);
            inner.by_request_id.remove(&evicted.request_id);
        }

        if inner.operations.len() >= MAX_RETAINED_OPERATIONS * 4 {
            return Err("storage_unavailable: unresolved operation capacity reached".into());
        }

        persist_operation(&self.ops_dir, &op)?;
        inner
            .by_request_id
            .insert(op.request_id.clone(), op.id.clone());
        inner.operations.insert(op.id.clone(), op);
        Ok(())
    }

    pub fn update_operation(
        &self,
        id: &str,
        state: &str,
        error: Option<String>,
        launch_nonce: Option<String>,
    ) -> Result<DurableOperation, String> {
        let mut inner = self.inner.lock().unwrap();
        let mut updated = inner
            .operations
            .get(id)
            .cloned()
            .ok_or_else(|| format!("unknown operation: {id}"))?;
        updated.state = state.to_owned();
        updated.error = error;
        if let Some(nonce) = launch_nonce {
            updated.launch_nonce = Some(nonce);
        }
        updated.updated_at = unix_secs();

        persist_operation(&self.ops_dir, &updated)?;
        inner.operations.insert(id.to_owned(), updated.clone());
        Ok(updated)
    }

    pub fn get_operation(&self, id: &str) -> Option<Operation> {
        let inner = self.inner.lock().unwrap();
        if let Some(op) = inner.operations.get(id) {
            return Some(op.to_operation());
        }
        inner
            .tombstones
            .iter()
            .find(|t| t.operation_id == id)
            .map(|t| t.to_operation(&self.node_id))
    }

    pub fn get_by_request_id(&self, request_id: &str) -> Option<Operation> {
        let inner = self.inner.lock().unwrap();
        if let Some(op_id) = inner.by_request_id.get(request_id)
            && let Some(op) = inner.operations.get(op_id)
        {
            return Some(op.to_operation());
        }
        inner
            .tombstones
            .iter()
            .find(|t| t.request_id == request_id)
            .map(|t| t.to_operation(&self.node_id))
    }

    pub fn recent_project_operation(&self, project_id: &str) -> Option<Operation> {
        let prefix = format!("project/{project_id}/");
        let inner = self.inner.lock().unwrap();
        inner
            .operations
            .values()
            .filter(|op| op.action.starts_with(&prefix))
            .max_by(|a, b| {
                (a.updated_at, a.created_at, a.id.as_str()).cmp(&(
                    b.updated_at,
                    b.created_at,
                    b.id.as_str(),
                ))
            })
            .map(DurableOperation::to_operation)
    }
}

fn is_terminal_state(state: &str) -> bool {
    matches!(state, "succeeded" | "failed")
}

fn validate_safe_id(id: &str) -> Result<(), String> {
    if id.is_empty()
        || id == "."
        || id == ".."
        || id.contains('/')
        || id.contains('\\')
        || id.starts_with(".tmp.")
    {
        return Err(format!("invalid operation id: {id}"));
    }
    Ok(())
}

fn ensure_not_symlink(path: &Path) -> Result<(), String> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => {
            Err(format!("refusing symlink state path: {}", path.display()))
        }
        Ok(_) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(format!("failed to stat {}: {err}", path.display())),
    }
}

fn ensure_dir_0700(dir: &Path) -> Result<(), String> {
    fs::create_dir_all(dir).map_err(|e| format!("failed to create {}: {e}", dir.display()))?;
    ensure_not_symlink(dir)?;
    fs::set_permissions(dir, Permissions::from_mode(0o700))
        .map_err(|e| format!("failed to set permissions on {}: {e}", dir.display()))
}

fn acquire_daemon_lock(lock_path: &Path) -> Result<DaemonLock, String> {
    let lock_file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(lock_path)
        .map_err(|e| format!("failed to open {}: {e}", lock_path.display()))?;
    // SAFETY: `lock_file` is an open, owned file descriptor for the duration of this call,
    // and `libc::flock` performs no pointer dereferences.
    let rc = unsafe { libc::flock(lock_file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    if rc != 0 {
        let err = std::io::Error::last_os_error();
        return match err.raw_os_error() {
            Some(code) if code == libc::EWOULDBLOCK || code == libc::EAGAIN => {
                Err("daemon state lock busy".into())
            }
            _ => Err(format!("failed to lock {}: {err}", lock_path.display())),
        };
    }
    Ok(DaemonLock(lock_file))
}

fn read_no_follow(path: &Path) -> Result<Option<Vec<u8>>, String> {
    match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
    {
        Ok(mut file) => {
            let mut buf = Vec::new();
            file.read_to_end(&mut buf)
                .map_err(|e| format!("failed to read {}: {e}", path.display()))?;
            Ok(Some(buf))
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(format!("failed to open {}: {err}", path.display())),
    }
}

fn load_or_create_node_id(dir: &Path, path: &Path) -> Result<String, String> {
    if let Some(bytes) = read_no_follow(path)? {
        let raw = std::str::from_utf8(&bytes)
            .map_err(|e| format!("invalid utf-8 in {}: {e}", path.display()))?;
        let uuid = validate_uuid(raw.trim())
            .map_err(|e| format!("corrupt node-id in {}: {e}", path.display()))?;
        return Ok(uuid.to_string());
    }
    let node_id = Uuid::new_v4().to_string();
    atomic_write(dir, path, node_id.as_bytes())?;
    Ok(node_id)
}

fn load_tombstones(path: &Path) -> Result<Vec<DedupTombstone>, String> {
    let Some(bytes) = read_no_follow(path)? else {
        return Ok(Vec::new());
    };
    let tombstones: Vec<DedupTombstone> = serde_json::from_slice(&bytes)
        .map_err(|e| format!("corrupt tombstones in {}: {e}", path.display()))?;
    for tomb in &tombstones {
        if tomb.request_id.is_empty() || tomb.operation_id.is_empty() || tomb.fingerprint.is_empty()
        {
            return Err(format!("invalid tombstone structure in {}", path.display()));
        }
    }
    Ok(tombstones)
}

fn load_operations(ops_dir: &Path) -> Result<Vec<DurableOperation>, String> {
    let entries =
        fs::read_dir(ops_dir).map_err(|e| format!("failed to read {}: {e}", ops_dir.display()))?;
    let mut ops = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|e| format!("failed to read dir entry: {e}"))?;
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if name_str.starts_with(".tmp.") || !name_str.ends_with(".json") {
            continue;
        }
        let path = entry.path();
        ensure_not_symlink(&path)?;
        let bytes = read_no_follow(&path)?
            .ok_or_else(|| format!("operation disappeared during load: {}", path.display()))?;
        let op: DurableOperation = serde_json::from_slice(&bytes)
            .map_err(|e| format!("corrupt operation file {}: {e}", path.display()))?;
        validate_safe_id(&op.id)?;
        if op.request_id.is_empty() || op.fingerprint.is_empty() {
            return Err(format!("invalid operation structure in {}", path.display()));
        }
        ops.push(op);
    }
    Ok(ops)
}

fn persist_operation(ops_dir: &Path, op: &DurableOperation) -> Result<(), String> {
    let bytes = serde_json::to_vec(op).map_err(|e| e.to_string())?;
    let target = ops_dir.join(format!("{}.json", op.id));
    atomic_write(ops_dir, &target, &bytes)
}

fn atomic_write(dir: &Path, target: &Path, bytes: &[u8]) -> Result<(), String> {
    let tmp_path = dir.join(format!(".tmp.{}", Uuid::new_v4()));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&tmp_path)
        .map_err(|e| format!("failed to create {}: {e}", tmp_path.display()))?;

    let write_res = (|| -> Result<(), String> {
        file.write_all(bytes)
            .map_err(|e| format!("failed to write {}: {e}", tmp_path.display()))?;
        file.sync_all()
            .map_err(|e| format!("failed to sync {}: {e}", tmp_path.display()))?;
        Ok(())
    })();
    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }
    drop(file);

    if let Err(err) = fs::rename(&tmp_path, target) {
        let _ = fs::remove_file(&tmp_path);
        return Err(format!(
            "failed to rename {} to {}: {err}",
            tmp_path.display(),
            target.display()
        ));
    }

    let dir_file =
        File::open(dir).map_err(|e| format!("failed to open {} for sync: {e}", dir.display()))?;
    dir_file
        .sync_all()
        .map_err(|e| format!("failed to sync {}: {e}", dir.display()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;
    use tempfile::TempDir;

    fn sample_op(
        store: &StateStore,
        id: &str,
        request_id: &str,
        action: &str,
        state: &str,
        created_at: u64,
    ) -> DurableOperation {
        DurableOperation {
            id: id.into(),
            node_id: store.node_id().into(),
            request_id: request_id.into(),
            fingerprint: canonical_fingerprint("project/alpha", action, None),
            target: "project/alpha".into(),
            action: action.into(),
            state: state.into(),
            error: None,
            created_at,
            updated_at: created_at,
            boot_id: store.boot_id().into(),
            launch_nonce: None,
        }
    }

    #[test]
    fn release_is_not_delayed_by_a_concurrent_fork_before_exec() {
        let dir = TempDir::new().unwrap();
        let store = StateStore::open(dir.path()).unwrap();
        let mut pipe = [0; 2];
        // SAFETY: child uses only async-signal-safe libc calls after fork; the
        // pipe holds it before exec to reproduce the descriptor inheritance race.
        unsafe {
            assert_eq!(libc::pipe2(pipe.as_mut_ptr(), libc::O_CLOEXEC), 0);
            let pid = libc::fork();
            assert!(pid >= 0);
            if pid == 0 {
                libc::close(pipe[1]);
                let mut byte = 0u8;
                libc::read(pipe[0], (&mut byte as *mut u8).cast(), 1);
                libc::_exit(0);
            }
            libc::close(pipe[0]);
            drop(store);
            let reopened = StateStore::open(dir.path());
            libc::write(pipe[1], b"x".as_ptr().cast(), 1);
            libc::close(pipe[1]);
            let mut status = 0;
            assert_eq!(libc::waitpid(pid, &mut status, 0), pid);
            assert!(
                reopened.is_ok(),
                "forked child must not retain released daemon lock"
            );
        }
    }

    #[test]
    fn persistent_node_id_and_exclusive_daemon_lock() {
        let dir = TempDir::new().unwrap();
        let store1 = StateStore::open(dir.path()).unwrap();
        let node_id = store1.node_id().to_string();
        let boot_id_1 = store1.boot_id().to_string();
        assert!(validate_uuid(&node_id).is_ok());
        assert!(validate_uuid(&boot_id_1).is_ok());

        let busy_err = match StateStore::open(dir.path()) {
            Ok(_) => panic!("second lock acquisition should fail while first store is open"),
            Err(err) => err,
        };
        assert_eq!(busy_err, "daemon state lock busy");

        drop(store1);
        let store2 = StateStore::open(dir.path()).unwrap();
        assert_eq!(store2.node_id(), node_id);
        assert_ne!(store2.boot_id(), boot_id_1);

        let dir_mode = fs::metadata(dir.path()).unwrap().permissions().mode() & 0o777;
        assert_eq!(dir_mode, 0o700);
        let node_mode = fs::metadata(dir.path().join("node-id"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(node_mode, 0o600);
    }

    #[test]
    fn startup_recovery_marks_in_flight_operations_unknown_without_replay() {
        let dir = TempDir::new().unwrap();
        {
            let store = StateStore::open(dir.path()).unwrap();
            store
                .record_accepted(sample_op(
                    &store,
                    "op-accepted",
                    "req-accepted",
                    "project/alpha/start",
                    "accepted",
                    10,
                ))
                .unwrap();
            store
                .record_accepted(sample_op(
                    &store,
                    "op-running",
                    "req-running",
                    "project/alpha/start",
                    "running",
                    20,
                ))
                .unwrap();
            store
                .record_accepted(sample_op(
                    &store,
                    "op-done",
                    "req-done",
                    "project/alpha/stop",
                    "succeeded",
                    30,
                ))
                .unwrap();
            store
                .record_accepted(sample_op(
                    &store,
                    "op-fail",
                    "req-fail",
                    "project/alpha/stop",
                    "failed",
                    40,
                ))
                .unwrap();
        }

        let reopened = StateStore::open(dir.path()).unwrap();
        let accepted = reopened.get_operation("op-accepted").unwrap();
        assert_eq!(accepted.state, "unknown");
        assert_eq!(
            accepted.error.as_deref(),
            Some("daemon restarted before completion; observe status, do not replay")
        );

        let running = reopened.get_operation("op-running").unwrap();
        assert_eq!(running.state, "unknown");
        assert_eq!(
            running.error.as_deref(),
            Some("daemon restarted before completion; observe status, do not replay")
        );

        assert_eq!(
            reopened.get_operation("op-done").unwrap().state,
            "succeeded"
        );
        assert_eq!(reopened.get_operation("op-fail").unwrap().state, "failed");

        // Verify persisted on disk as unknown as well.
        let disk_raw = fs::read_to_string(dir.path().join("operations/op-running.json")).unwrap();
        let disk_op: DurableOperation = serde_json::from_str(&disk_raw).unwrap();
        assert_eq!(disk_op.state, "unknown");
        assert_eq!(
            disk_op.error.as_deref(),
            Some("daemon restarted before completion; observe status, do not replay")
        );
    }

    #[test]
    fn corrupt_operation_or_tombstone_file_fails_closed() {
        let dir_op = TempDir::new().unwrap();
        drop(StateStore::open(dir_op.path()).unwrap());
        fs::write(dir_op.path().join("operations/corrupt.json"), "{not json").unwrap();
        assert!(StateStore::open(dir_op.path()).is_err());

        let dir_tomb = TempDir::new().unwrap();
        drop(StateStore::open(dir_tomb.path()).unwrap());
        fs::write(dir_tomb.path().join("tombstones.json"), "{corrupt").unwrap();
        assert!(StateStore::open(dir_tomb.path()).is_err());

        let dir_node = TempDir::new().unwrap();
        drop(StateStore::open(dir_node.path()).unwrap());
        fs::write(dir_node.path().join("node-id"), "not-a-uuid").unwrap();
        assert!(StateStore::open(dir_node.path()).is_err());

        let dir_sym = TempDir::new().unwrap();
        let real_target = dir_sym.path().join("real");
        fs::create_dir_all(&real_target).unwrap();
        let link_path = dir_sym.path().join("state-link");
        symlink(&real_target, &link_path).unwrap();
        assert!(StateStore::open(&link_path).is_err());

        // Orphaned .tmp.* files in operations/ are ignored.
        let dir_tmp = TempDir::new().unwrap();
        drop(StateStore::open(dir_tmp.path()).unwrap());
        fs::write(dir_tmp.path().join("operations/.tmp.1234.json"), "{partial").unwrap();
        assert!(StateStore::open(dir_tmp.path()).is_ok());
    }

    #[test]
    fn dedup_and_tombstone_retention_preserves_unresolved_records() {
        let dir = TempDir::new().unwrap();
        let store = StateStore::open(dir.path()).unwrap();

        // Insert unresolved operations that must never be evicted.
        store
            .record_accepted(sample_op(
                &store,
                "op-unresolved-running",
                "req-unresolved-running",
                "project/alpha/start",
                "running",
                1,
            ))
            .unwrap();
        store
            .record_accepted(sample_op(
                &store,
                "op-unresolved-unknown",
                "req-unresolved-unknown",
                "project/alpha/start",
                "unknown",
                2,
            ))
            .unwrap();

        let total_terminal = MAX_RETAINED_OPERATIONS + 10;
        for i in 0..total_terminal {
            let op_id = format!("op-term-{i:04}");
            let req_id = format!("req-term-{i:04}");
            let mut op = sample_op(
                &store,
                &op_id,
                &req_id,
                "project/alpha/start",
                "accepted",
                100 + i as u64,
            );
            op.launch_nonce = None;
            store.record_accepted(op).unwrap();
            let final_state = if i % 2 == 0 { "succeeded" } else { "failed" };
            let err = if final_state == "failed" {
                Some("boom".into())
            } else {
                None
            };
            store
                .update_operation(&op_id, final_state, err, Some(format!("nonce-{i}")))
                .unwrap();
        }

        // Unresolved records remain intact.
        assert_eq!(
            store.get_operation("op-unresolved-running").unwrap().state,
            "running"
        );
        assert_eq!(
            store.get_operation("op-unresolved-unknown").unwrap().state,
            "unknown"
        );
        assert!(
            dir.path()
                .join("operations/op-unresolved-running.json")
                .exists()
        );
        assert!(
            dir.path()
                .join("operations/op-unresolved-unknown.json")
                .exists()
        );

        // Oldest 10 terminal operations were evicted to tombstones.
        let matching_fp = canonical_fingerprint("project/alpha", "project/alpha/start", None);
        let conflict_fp = canonical_fingerprint("project/alpha", "project/alpha/stop", None);
        for i in 0..10 {
            let op_id = format!("op-term-{i:04}");
            let req_id = format!("req-term-{i:04}");
            assert!(!dir.path().join(format!("operations/{op_id}.json")).exists());
            match store.check_request(&req_id, &matching_fp) {
                DedupOutcome::Existing(op) => assert_eq!(op.id, op_id),
                other => panic!("expected DedupOutcome::Existing, got {other:?}"),
            }
            assert!(matches!(
                store.check_request(&req_id, &conflict_fp),
                DedupOutcome::PayloadConflict
            ));
            assert_eq!(store.get_operation(&op_id).unwrap().id, op_id);
            assert_eq!(store.get_by_request_id(&req_id).unwrap().id, op_id);
        }

        // Verify persistence after reopening.
        drop(store);
        let reopened = StateStore::open(dir.path()).unwrap();
        assert_eq!(
            reopened
                .get_operation("op-unresolved-unknown")
                .unwrap()
                .state,
            "unknown"
        );
        assert!(matches!(
            reopened.check_request("req-term-0000", &matching_fp),
            DedupOutcome::Existing(_)
        ));
        assert!(matches!(
            reopened.check_request("req-term-0000", &conflict_fp),
            DedupOutcome::PayloadConflict
        ));
    }

    #[test]
    fn canonical_fingerprint_and_recent_project_operation() {
        let sel = Selection {
            version: "v1".into(),
            model: "qwen".into(),
        };
        let fp1 = canonical_fingerprint("project/p1", "project/p1/start", Some(&sel));
        let fp2 = canonical_fingerprint("project/p1", "project/p1/start", Some(&sel));
        let fp3 = canonical_fingerprint("project/p1", "project/p1/stop", None);
        assert_eq!(fp1.len(), 64);
        assert_eq!(fp1, fp2);
        assert_ne!(fp1, fp3);

        let dir = TempDir::new().unwrap();
        let store = StateStore::open(dir.path()).unwrap();
        store
            .record_accepted(sample_op(
                &store,
                "op-other",
                "req-other",
                "project/beta/start",
                "succeeded",
                500,
            ))
            .unwrap();
        store
            .record_accepted(sample_op(
                &store,
                "op-a",
                "req-a",
                "project/alpha/start",
                "succeeded",
                100,
            ))
            .unwrap();
        store
            .record_accepted(sample_op(
                &store,
                "op-b",
                "req-b",
                "project/alpha/stop",
                "succeeded",
                200,
            ))
            .unwrap();
        assert_eq!(store.recent_project_operation("alpha").unwrap().id, "op-b");
        assert!(store.recent_project_operation("gamma").is_none());
    }
}
