mod common;
use localbyte_protocol::{MAX_DIAGNOSTICS, Response};
use serde_json::{Value, json};
use std::{
    fs,
    io::{Read, Write},
    os::unix::{fs::PermissionsExt, net::UnixStream},
    path::PathBuf,
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

struct Runner {
    child: Child,
    dir: tempfile::TempDir,
    bin: PathBuf,
    _gate: fs::File,
}
impl Runner {
    fn new() -> Self {
        let gate = common::serialize();
        let bin = std::env::var_os("RUNNER_BIN")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(env!("CARGO_BIN_EXE_localbyte-runner")));
        let dir = if let Some(root) = std::env::var_os("RUNNER_TEST_ROOT") {
            tempfile::Builder::new()
                .prefix("test-")
                .tempdir_in(root)
                .unwrap()
        } else {
            tempfile::tempdir().unwrap()
        };
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let child = Command::new(&bin)
            .arg("daemon")
            .arg(dir.path())
            .spawn()
            .unwrap();
        let mut runner = Self {
            child,
            dir,
            bin,
            _gate: gate,
        };
        let deadline = Instant::now() + Duration::from_secs(3);
        while !runner.dir.path().join("runner.sock").exists() {
            assert!(runner.child.try_wait().unwrap().is_none(), "daemon exited");
            assert!(Instant::now() < deadline, "socket timeout");
            thread::sleep(Duration::from_millis(10));
        }
        runner
    }
    fn request(&self, value: Value) -> Response {
        // Every request uses a NEW process and socket: tests host-client reconnection.
        let mut child = Command::new(&self.bin)
            .arg("client")
            .arg(self.dir.path())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        writeln!(child.stdin.take().unwrap(), "{value}").unwrap();
        let output = child.wait_with_output().unwrap();
        let response: Response = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(output.status.success(), response.ok);
        response
    }
    fn status(&self) -> localbyte_protocol::Status {
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let r = self.request(json!({"protocol":1,"op":"status"}));
            // Observation can overlap the monitor's bounded descendant cleanup.
            // Retrying a read is safe; never replay an uncertain mutation.
            if r.error.as_deref() == Some("busy") && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(10));
                continue;
            }
            assert!(r.ok, "{:?}", r.error);
            return r.status.unwrap();
        }
    }
    fn start(&self, script: &str) -> Response {
        self.request(json!({"protocol":1,"op":"start","launch":{
            "executable":"/bin/sh", "args":["-c",script],
            "env":{"TEST_VALUE":"literal $() ; value"},
            "cwd":self.dir.path(), "version":"fake-v1", "model":"no-gpu"
        }}))
    }
    fn stop(&self, timeout_ms: u64) -> Response {
        self.request(json!({"protocol":1,"op":"stop","timeout_ms":timeout_ms}))
    }
    fn wait_exit(&self) -> localbyte_protocol::Status {
        let deadline = Instant::now() + Duration::from_secs(4);
        loop {
            let s = self.status();
            if s.pid.is_none() {
                return s;
            }
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(20));
        }
    }
}
impl Drop for Runner {
    fn drop(&mut self) {
        // Signal only the exact child owned by this test; daemon handles its workload.
        if self.child.try_wait().ok().flatten().is_none() {
            unsafe {
                libc::kill(self.child.id() as i32, libc::SIGTERM);
            }
            let _ = self.child.wait();
        }
    }
}

#[test]
fn container_singleton_across_state_directories_and_restart() {
    let mut r = Runner::new();
    let other = tempfile::Builder::new()
        .prefix("alternate-")
        .tempdir_in(r.dir.path().parent().unwrap())
        .unwrap();
    fs::set_permissions(other.path(), fs::Permissions::from_mode(0o700)).unwrap();
    assert!(r.start("exec /bin/sleep 30").ok);
    let pid = r.status().pid;
    for directory in [r.dir.path(), other.path()] {
        let blocked = Command::new(&r.bin)
            .arg("daemon")
            .arg(directory)
            .output()
            .unwrap();
        assert!(!blocked.status.success());
        assert!(String::from_utf8_lossy(&blocked.stderr).contains("container lock held"));
        assert_eq!(r.status().pid, pid);
    }
    assert!(!other.path().join("runner.sock").exists());
    assert!(
        r.request(json!({"protocol":1,"op":"shutdown","timeout_ms":1000}))
            .ok
    );
    assert!(r.child.wait().unwrap().success());
    // Same-directory restart, then a different directory after lock release.
    let original = std::mem::replace(&mut r.dir, other);
    for directory in [original.path(), r.dir.path()] {
        r.child = Command::new(&r.bin)
            .arg("daemon")
            .arg(directory)
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        while !directory.join("runner.sock").exists() {
            assert!(r.child.try_wait().unwrap().is_none());
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(10));
        }
        let mut client = Command::new(&r.bin)
            .arg("client")
            .arg(directory)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        writeln!(
            client.stdin.take().unwrap(),
            "{}",
            json!({"protocol":1,"op":"shutdown","timeout_ms":0})
        )
        .unwrap();
        assert!(client.wait_with_output().unwrap().status.success());
        assert!(r.child.wait().unwrap().success());
    }
    // Changing state directory also cannot bypass crash uncertainty after exit.
    fs::write(common::marker(), "simulated uncertain ownership").unwrap();
    let blocked = Command::new(&r.bin)
        .arg("daemon")
        .arg(original.path())
        .output()
        .unwrap();
    fs::remove_file(common::marker()).unwrap();
    assert!(!blocked.status.success());
    assert!(String::from_utf8_lossy(&blocked.stderr).contains("manual recovery"));
}

#[test]
fn verified_lifetime_recovery_requires_explicit_daemon_and_keeps_singleton() {
    let mut r = Runner::new();
    assert!(
        r.request(json!({"protocol":1,"op":"shutdown","timeout_ms":0}))
            .ok
    );
    assert!(r.child.wait().unwrap().success());
    let boot = fs::read_to_string("/proc/sys/kernel/random/boot_id").unwrap();
    let ns = fs::read_link("/proc/self/ns/pid").unwrap();
    let stat = fs::read_to_string("/proc/1/stat").unwrap();
    let start: u64 = stat
        .rsplit_once(") ")
        .unwrap()
        .1
        .split_whitespace()
        .nth(19)
        .unwrap()
        .parse()
        .unwrap();
    fs::write(
        common::marker(),
        format!(
            "localbyte-lifetime-v1 {} {} {}\n",
            boot.trim(),
            ns.display(),
            start
        ),
    )
    .unwrap();
    fs::set_permissions(common::marker(), fs::Permissions::from_mode(0o600)).unwrap();
    let blocked = Command::new(&r.bin)
        .arg("daemon")
        .arg(r.dir.path())
        .output()
        .unwrap();
    assert!(!blocked.status.success());
    assert!(String::from_utf8_lossy(&blocked.stderr).contains("may still have workloads"));
    assert!(common::marker().exists());
    // No daemon is launched merely by creating a marker or stale socket.
    assert!(!r.dir.path().join("runner.sock").exists());
    fs::write(
        common::marker(),
        format!(
            "localbyte-lifetime-v1 {} {} {}\n",
            boot.trim(),
            ns.display(),
            start + 1
        ),
    )
    .unwrap();
    r.child = Command::new(&r.bin)
        .arg("daemon")
        .arg(r.dir.path())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(3);
    while !r.dir.path().join("runner.sock").exists() {
        assert!(r.child.try_wait().unwrap().is_none());
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(10));
    }
    assert!(!common::marker().exists());
    assert_eq!(r.status().state, "stopped");
    let duplicate = Command::new(&r.bin)
        .arg("daemon")
        .arg(r.dir.path())
        .output()
        .unwrap();
    assert!(!duplicate.status.success());
    assert!(String::from_utf8_lossy(&duplicate.stderr).contains("lock held"));
}

#[test]
fn lifecycle_reconnect_errors_and_escalation() {
    let mut r = Runner::new();
    assert_eq!(r.status().state, "stopped");
    let singleton = Command::new(&r.bin)
        .arg("daemon")
        .arg(r.dir.path())
        .output()
        .unwrap();
    assert!(!singleton.status.success());
    assert!(String::from_utf8_lossy(&singleton.stderr).contains("lock held"));
    assert!(!r.request(json!({"protocol":2,"op":"status"})).ok);
    // Unmanaged sibling must survive all managed stops.
    let mut unmanaged = Command::new("/bin/sleep").arg("30").spawn().unwrap();
    assert!(
        r.start(
            "printf '%s\\n' \"$TEST_VALUE\"; pwd; trap 'exit 0' TERM; while :; do sleep 0.05; done"
        )
        .ok
    );
    let initial = r.status();
    assert_eq!(initial.generation, 1);
    assert_eq!(initial.launch.as_ref().unwrap().model, "no-gpu");
    assert!(!r.start("exit 0").ok);
    thread::sleep(Duration::from_millis(100));
    let status = r.status();
    assert_eq!(status.pid, initial.pid);
    assert!(status.diagnostics.contains("literal $() ; value"));
    assert!(status.diagnostics.contains(r.dir.path().to_str().unwrap()));
    assert!(!r.stop(30001).ok);
    let stopped = r.stop(1000);
    assert!(stopped.ok, "{:?}", stopped.error);
    assert!(!stopped.status.unwrap().escalated);
    assert!(unmanaged.try_wait().unwrap().is_none());
    unmanaged.kill().unwrap();
    unmanaged.wait().unwrap();
    assert!(
        r.start("trap '' TERM; echo armed; while :; do sleep 0.05; done")
            .ok
    );
    thread::sleep(Duration::from_millis(100));
    let now = Instant::now();
    let stopped = r.stop(100);
    assert!(stopped.ok, "{:?}", stopped.error);
    let status = stopped.status.unwrap();
    assert!(status.escalated);
    assert_eq!(status.exit_signal, Some(libc::SIGKILL));
    assert!(now.elapsed() < Duration::from_secs(3));
    assert!(r.stop(0).ok);
    assert!(r.start("echo deliberate-error >&2; exit 7").ok);
    let status = r.wait_exit();
    assert_eq!(status.exit_code, Some(7));
    assert_eq!(status.state, "error");
    assert!(status.diagnostics.contains("deliberate-error"));
    assert!(!r.request(json!({"protocol":1,"op":"start","launch":{
        "executable":"/does/not/exist", "args":[], "env":{}, "cwd":"/tmp", "version":"bad", "model":"none"
    }})).ok);
    assert!(r.status().error.unwrap().contains("spawn"));
    // Natural leader exit must kill the remaining owned group, without PGID reuse.
    assert!(r.start("sleep 30 & echo $! > descendant; exit 0").ok);
    r.wait_exit();
    let pid: u32 = fs::read_to_string(r.dir.path().join("descendant"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    if let Ok(stat) = fs::read_to_string(format!("/proc/{pid}/stat")) {
        assert_eq!(
            stat.rsplit_once(')').unwrap().1.split_whitespace().next(),
            Some("Z")
        );
    }
    assert!(
        r.start(
            "i=0; while [ $i -lt 10000 ]; do printf '0123456789abcdef'; i=$((i+1)); done; exit 0"
        )
        .ok
    );
    let status = r.wait_exit();
    assert!(status.diagnostics.len() <= MAX_DIAGNOSTICS);
    assert_eq!(status.diagnostics.len(), MAX_DIAGNOSTICS);
    assert!(
        r.request(json!({"protocol":1,"op":"shutdown","timeout_ms":1000}))
            .ok
    );
    assert!(r.child.wait().unwrap().success());
    assert!(!r.dir.path().join("runner.sock").exists());
}

#[test]
fn daemon_sigterm_cleans_owned_workload() {
    let mut r = Runner::new();
    assert!(
        r.start("trap 'exit 0' TERM; echo armed; while :; do sleep 0.05; done")
            .ok
    );
    thread::sleep(Duration::from_millis(100));
    let pid = r.status().pid.unwrap();
    unsafe {
        libc::kill(r.child.id() as i32, libc::SIGTERM);
    }
    assert!(r.child.wait().unwrap().success());
    assert!(!std::path::Path::new(&format!("/proc/{pid}")).exists());
    assert!(!r.dir.path().join("runner.sock").exists());
    assert!(!common::marker().exists());
}

#[test]
fn wire_bounds_timeout_busy_and_uncertain_ownership() {
    let mut r = Runner::new();
    // A client sending no newline is disconnected after a bounded read timeout.
    let mut slow = UnixStream::connect(r.dir.path().join("runner.sock")).unwrap();
    slow.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
    slow.write_all(b"{").unwrap();
    let mut response = String::new();
    slow.read_to_string(&mut response).unwrap();
    assert!(!serde_json::from_str::<Response>(&response).unwrap().ok);
    let mut raw = UnixStream::connect(r.dir.path().join("runner.sock")).unwrap();
    raw.write_all(&vec![b'x'; 65537]).unwrap();
    let mut response = String::new();
    raw.read_to_string(&mut response).unwrap();
    assert!(response.contains("frame exceeds"));
    assert!(
        r.start("trap '' TERM; echo armed; while :; do sleep 0.05; done")
            .ok
    );
    thread::sleep(Duration::from_millis(100));
    let mut stopper = Command::new(&r.bin)
        .arg("client")
        .arg(r.dir.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    writeln!(
        stopper.stdin.take().unwrap(),
        "{}",
        json!({"protocol":1,"op":"stop","timeout_ms":700})
    )
    .unwrap();
    thread::sleep(Duration::from_millis(100));
    let busy = r.request(json!({"protocol":1,"op":"start","launch":{
        "executable":"/bin/true","args":[],"env":{},"cwd":"/tmp","version":"v","model":"m"
    }}));
    assert_eq!(busy.error.as_deref(), Some("busy"));
    assert!(stopper.wait_with_output().unwrap().status.success());
    assert!(
        r.request(json!({"protocol":1,"op":"shutdown","timeout_ms":0}))
            .ok
    );
    r.child.wait().unwrap();
    // Simulate crash residue WITHOUT orphaning a real workload.
    fs::write(common::marker(), "simulated crash").unwrap();
    let blocked = Command::new(&r.bin)
        .arg("daemon")
        .arg(r.dir.path())
        .output()
        .unwrap();
    assert!(!blocked.status.success());
    fs::remove_file(common::marker()).unwrap();
    assert!(String::from_utf8_lossy(&blocked.stderr).contains("manual recovery"));
}
