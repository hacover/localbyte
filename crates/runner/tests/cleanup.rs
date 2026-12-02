mod common;
use serde_json::{Value, json};
use std::{
    fs,
    io::Write,
    os::unix::fs::PermissionsExt,
    path::PathBuf,
    process::{Command, Stdio},
    thread,
    time::Duration,
};

// Marker removal failures must not be reported as a successful stop or permit replacement.
#[test]
fn cleanup_error_blocks_replacement() {
    let _gate = common::serialize();
    let bin = std::env::var_os("RUNNER_BIN")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_BIN_EXE_localbyte-runner")));
    let root = std::env::var_os("RUNNER_TEST_ROOT").unwrap_or_else(|| "/tmp".into());
    let dir = tempfile::Builder::new()
        .prefix("cleanup-")
        .tempdir_in(root)
        .unwrap();
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
    let mut daemon = Command::new(&bin)
        .arg("daemon")
        .arg(dir.path())
        .spawn()
        .unwrap();
    let request = |value: Value| -> Value {
        let mut c = Command::new(&bin)
            .arg("client")
            .arg(dir.path())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        writeln!(c.stdin.take().unwrap(), "{value}").unwrap();
        serde_json::from_slice(&c.wait_with_output().unwrap().stdout).unwrap()
    };
    for _ in 0..100 {
        if dir.path().join("runner.sock").exists() {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    let launch = json!({"protocol":1,"op":"start","launch":{"executable":"/bin/sleep","args":["30"],"env":{},"cwd":"/tmp","version":"fake","model":"none"}});
    let started = request(launch.clone());
    if started["ok"] != true {
        unsafe {
            libc::kill(daemon.id() as i32, libc::SIGTERM);
        }
        daemon.wait().unwrap();
        panic!("start failed: {started}");
    }
    let marker = std::path::Path::new(common::MARKER);
    fs::remove_file(marker).unwrap();
    fs::create_dir(marker).unwrap();
    let stopped = request(json!({"protocol":1,"op":"stop","timeout_ms":100}));
    let replacement = request(launch);
    fs::remove_dir(marker).unwrap();
    let shutdown = request(json!({"protocol":1,"op":"shutdown","timeout_ms":0}));
    daemon.wait().unwrap();
    assert_eq!(stopped["ok"], false);
    assert_eq!(stopped["status"]["state"], "error");
    assert_eq!(stopped["status"]["pid"], Value::Null);
    assert!(
        stopped["error"]
            .as_str()
            .unwrap()
            .contains("remove ownership marker")
    );
    assert_eq!(replacement["ok"], false);
    assert_eq!(shutdown["ok"], true);
}
