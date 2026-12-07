//! Linux-only prototype. The unreaped direct child pins the process-group ID.
use localbyte_protocol::*;
use std::{
    collections::VecDeque,
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    os::{
        fd::AsRawFd,
        unix::{
            fs::{FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt},
            net::{UnixListener, UnixStream},
            process::{CommandExt, ExitStatusExt},
        },
    },
    path::{Path, PathBuf},
    process::{Child, Command as ProcessCommand, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

type Result<T> = std::result::Result<T, String>;
fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}
fn signal(pid: u32, sig: i32) -> Result<()> {
    // Only called while the direct child has not been reaped. Even a zombie
    // reserves its PID/PGID, preventing a stale group ID from targeting reuse.
    if unsafe { libc::kill(-(pid as i32), sig) } == 0 {
        Ok(())
    } else {
        let e = io::Error::last_os_error();
        if e.raw_os_error() == Some(libc::ESRCH) {
            Ok(())
        } else {
            Err(err(e))
        }
    }
}
fn exited(pid: u32) -> Result<bool> {
    let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
    if unsafe {
        libc::waitid(
            libc::P_PID,
            pid,
            &mut info,
            libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
        )
    } != 0
    {
        return Err(err(io::Error::last_os_error()));
    }
    Ok(unsafe { info.si_pid() } != 0)
}
fn group_alive(pid: u32) -> Result<bool> {
    for entry in fs::read_dir("/proc").map_err(err)? {
        let entry = entry.map_err(err)?;
        if entry.file_name().to_string_lossy().parse::<u32>().is_err() {
            continue;
        }
        let text = match fs::read_to_string(entry.path().join("stat")) {
            Ok(s) => s,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(err(e)),
        };
        let fields: Vec<_> = text
            .rsplit_once(')')
            .ok_or("invalid proc stat")?
            .1
            .split_whitespace()
            .collect();
        if fields.get(2).and_then(|s| s.parse::<u32>().ok()) == Some(pid)
            && fields.first() != Some(&"Z")
            && fields.first() != Some(&"X")
        {
            return Ok(true);
        }
    }
    Ok(false)
}
struct Supervisor {
    child: Option<Child>,
    status: Status,
    tail: VecDeque<u8>,
    marker: PathBuf,
}
impl Supervisor {
    fn drain(&mut self) {
        if let Some(child) = &mut self.child {
            let mut buf = [0; 4096];
            // Fixed read budget per observation; a noisy child cannot monopolize control.
            for pipe in [
                &mut child.stdout.as_mut().map(|p| p as &mut dyn Read),
                &mut child.stderr.as_mut().map(|p| p as &mut dyn Read),
            ]
            .into_iter()
            .flatten()
            {
                for _ in 0..8 {
                    match pipe.read(&mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            self.tail.extend(&buf[..n]);
                            while self.tail.len() > MAX_DIAGNOSTICS {
                                self.tail.pop_front();
                            }
                        }
                    }
                }
            }
        }
        self.status.diagnostics = String::from_utf8_lossy(self.tail.make_contiguous()).into_owned();
    }
    fn failure(&mut self, e: String) -> String {
        self.status.state = "error".into();
        self.status.error = Some(e.clone());
        e
    }
    fn observe(&mut self) -> Result<()> {
        self.drain();
        if let Some(child) = &self.child
            && exited(child.id())?
        {
            self.finish()?;
        }
        Ok(())
    }
    fn finish(&mut self) -> Result<()> {
        let Some(pid) = self.child.as_ref().map(Child::id) else {
            return Ok(());
        };
        // Clean remaining group members even when the leader exited naturally.
        signal(pid, libc::SIGKILL)?;
        let deadline = Instant::now() + Duration::from_secs(2);
        while group_alive(pid)? {
            self.drain();
            if Instant::now() >= deadline {
                return Err(self.failure("cleanup unconfirmed; ownership retained".into()));
            }
            thread::sleep(Duration::from_millis(10));
        }
        self.drain();
        let exit = self.child.as_mut().unwrap().wait().map_err(err)?;
        self.child = None;
        self.status.pid = None;
        self.status.exit_code = exit.code();
        self.status.exit_signal = exit.signal();
        self.status.state = if exit.success() || self.status.state == "stopping" {
            "stopped"
        } else {
            "error"
        }
        .into();
        if self.status.state == "error" {
            self.status.error = Some(format!("child exited: {exit}"));
        }
        // Failure here blocks future starts, even though process exit was confirmed.
        fs::remove_file(&self.marker)
            .map_err(|e| self.failure(format!("remove ownership marker: {e}")))?;
        Ok(())
    }
    fn start(&mut self, launch: Launch) -> Result<()> {
        self.observe()?;
        if self.child.is_some() {
            return Err("already running; stop before replacement".into());
        }
        if self.marker.exists() {
            return Err("ownership marker exists; manual recovery required".into());
        }
        if !Path::new(&launch.executable).is_absolute() || !Path::new(&launch.cwd).is_absolute() {
            return Err("executable and cwd must be absolute".into());
        }
        if serde_json::to_vec(&launch).map_err(err)?.len() > 8192 {
            return Err("launch exceeds 8192 serialized bytes".into());
        }
        let generation = self.status.generation + 1;
        self.status = Status {
            generation,
            launch: Some(launch.clone()),
            ..Status::default()
        };
        self.tail.clear();
        // Persist uncertainty BEFORE spawning. A runner crash never permits automatic adoption.
        let mut marker = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&self.marker)
            .map_err(err)?;
        marker
            .write_all(format!("{}\n", lifetime()?).as_bytes())
            .and_then(|_| marker.sync_all())
            .map_err(err)?;
        let mut command = ProcessCommand::new(&launch.executable);
        command
            .args(&launch.args)
            .env_clear()
            .envs(&launch.env)
            .current_dir(&launch.cwd)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .process_group(0);
        let child = match command.spawn() {
            Ok(c) => c,
            Err(e) => {
                let cleanup = fs::remove_file(&self.marker).err();
                return Err(self.failure(format!("spawn: {e}; marker cleanup: {cleanup:?}")));
            }
        };
        self.status.pid = Some(child.id());
        self.status.state = "running".into();
        self.child = Some(child);
        let child = self.child.as_ref().unwrap();
        for fd in [
            child.stdout.as_ref().unwrap().as_raw_fd(),
            child.stderr.as_ref().unwrap().as_raw_fd(),
        ] {
            if unsafe { libc::fcntl(fd, libc::F_SETFL, libc::O_NONBLOCK) } == -1 {
                return Err(self.failure(format!(
                    "pipe setup: {} (stop required)",
                    io::Error::last_os_error()
                )));
            }
        }
        Ok(())
    }
    fn stop(&mut self, timeout_ms: u64) -> Result<()> {
        if timeout_ms > 30000 {
            return Err("timeout_ms must be 0..30000".into());
        }
        self.observe()?;
        let Some(pid) = self.child.as_ref().map(Child::id) else {
            return Ok(());
        };
        self.status.state = "stopping".into();
        signal(pid, libc::SIGTERM)?;
        let deadline = Instant::now() + Duration::from_millis(timeout_ms);
        while !exited(pid)? || group_alive(pid)? {
            self.drain();
            if Instant::now() >= deadline {
                self.status.escalated = true;
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        signal(pid, libc::SIGKILL)?;
        let deadline = Instant::now() + Duration::from_secs(2);
        while !exited(pid)? {
            if Instant::now() >= deadline {
                return Err(self.failure("SIGKILL exit unconfirmed".into()));
            }
            thread::sleep(Duration::from_millis(10));
        }
        self.finish()
    }
}

fn frame(reader: &mut impl Read, budget: Duration) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    let deadline = Instant::now() + budget;
    for _ in 0..=MAX_FRAME {
        if Instant::now() >= deadline {
            return Err("frame deadline exceeded".into());
        }
        let mut byte = [0];
        reader.read_exact(&mut byte).map_err(err)?;
        if byte[0] == b'\n' {
            return Ok(bytes);
        }
        bytes.push(byte[0]);
    }
    Err("frame exceeds 65536 bytes".into())
}
fn response(error: Option<String>, status: Option<Status>) -> Response {
    Response {
        protocol: VERSION,
        ok: error.is_none(),
        error,
        status,
    }
}
fn serve(mut stream: UnixStream, state: &Mutex<Supervisor>, quit: &AtomicBool) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(1)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(1)));
    let result = (|| -> Result<Response> {
        let request: Request =
            serde_json::from_slice(&frame(&mut stream, Duration::from_secs(1))?).map_err(err)?;
        if request.protocol != VERSION {
            return Err("incompatible protocol; supported: 1".into());
        }
        let mut state = state.try_lock().map_err(|_| "busy")?;
        if quit.load(Ordering::SeqCst) {
            return Err("shutting down".into());
        }
        let result = state.observe().and_then(|_| match request.command {
            Command::Status => Ok(()),
            Command::Start { launch } => state.start(launch),
            Command::Stop { timeout_ms } => state.stop(timeout_ms),
            Command::Shutdown { timeout_ms } => state
                .stop(timeout_ms)
                .map(|_| quit.store(true, Ordering::SeqCst)),
        });
        if let Err(e) = &result
            && state.child.is_some()
            && e != "already running; stop before replacement"
        {
            state.status.error = Some(e.clone());
        }
        Ok(response(result.err(), Some(state.status.clone())))
    })();
    let reply = result.unwrap_or_else(|e| response(Some(e), None));
    if let Ok(mut bytes) = serde_json::to_vec(&reply) {
        bytes.push(b'\n');
        let _ = stream.write_all(&bytes);
    }
}
// Fixed across all callers and independent of their socket/state directory.
// Supported containers have private /tmp; sharing it deliberately causes a
// conservative conflict, not a second runner. Never unlink the lock inode.
const RUNTIME_DIR: &str = "/tmp/localbyte-runner";
fn runtime_dir() -> PathBuf {
    #[cfg(feature = "test-runtime")]
    if let Some(path) = std::env::var_os("LOCALBYTE_TEST_RUNTIME_DIR") {
        return PathBuf::from(path);
    }
    PathBuf::from(RUNTIME_DIR)
}
fn container_guard() -> Result<File> {
    use std::os::unix::fs::DirBuilderExt;
    let runtime = runtime_dir();
    let runtime = runtime.as_path();
    match fs::DirBuilder::new().mode(0o700).create(runtime) {
        Ok(()) => (),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => (),
        Err(e) => return Err(format!("create fixed runtime directory: {e}")),
    }
    let meta = fs::symlink_metadata(runtime).map_err(err)?;
    if !meta.is_dir() || meta.uid() != unsafe { libc::geteuid() } || meta.mode() & 0o077 != 0 {
        return Err("fixed runtime directory must be owned by current uid and mode 0700".into());
    }
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(runtime.join("runner.lock"))
        .map_err(err)?;
    let meta = lock.metadata().map_err(err)?;
    if !meta.is_file()
        || meta.uid() != unsafe { libc::geteuid() }
        || meta.mode() & 0o077 != 0
        || meta.nlink() != 1
    {
        return Err("invalid fixed runtime lock file".into());
    }
    if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        return Err("runner already active (container lock held)".into());
    }
    Ok(lock)
}
// A PID namespace's init process cannot be replaced without ending the namespace.
// Bind the marker to its start time AND host boot and namespace identities; a
// numeric PID, namespace inode, or boot ID alone can be reused across lifetimes.
fn lifetime() -> Result<String> {
    let boot = fs::read_to_string("/proc/sys/kernel/random/boot_id").map_err(err)?;
    let ns = fs::read_link("/proc/self/ns/pid").map_err(err)?;
    let stat = fs::read_to_string("/proc/1/stat").map_err(err)?;
    let fields: Vec<_> = stat
        .rsplit_once(") ")
        .ok_or("invalid init stat")?
        .1
        .split_whitespace()
        .collect();
    if fields.len() < 20 || fields[0] == "Z" || fields[0] == "X" {
        return Err("invalid init lifetime".into());
    }
    let start: u64 = fields[19].parse().map_err(err)?;
    if start == 0 || boot.trim().is_empty() {
        return Err("invalid lifetime identity".into());
    }
    Ok(format!(
        "localbyte-lifetime-v1 {} {} {}",
        boot.trim(),
        ns.display(),
        start
    ))
}
fn recover_marker(marker: &Path) -> Result<()> {
    let meta = match fs::symlink_metadata(marker) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(err(e)),
    };
    if !meta.is_file()
        || meta.is_symlink()
        || meta.uid() != unsafe { libc::geteuid() }
        || meta.mode() & 0o077 != 0
        || meta.nlink() != 1
        || meta.len() > 256
    {
        return Err("unsafe ownership marker; manual recovery required".into());
    }
    let recorded = fs::read_to_string(marker).map_err(err)?;
    let current = lifetime().map_err(|e| format!("lifetime verification inconclusive: {e}"))?;
    if recorded.trim_end_matches('\n') == current {
        return Err(
            "previous runner lifetime may still have workloads; manual recovery required".into(),
        );
    }
    if !recorded.starts_with("localbyte-lifetime-v1 ") || recorded.lines().count() != 1 {
        return Err("legacy or invalid ownership marker; manual recovery required".into());
    }
    // Only a different boot or namespace-init lifetime proves all processes in
    // the old PID namespace have terminated. Refuse malformed records.
    let parts: Vec<_> = recorded.split_whitespace().collect();
    if parts.len() != 4
        || parts[3].parse::<u64>().ok().filter(|n| *n > 0).is_none()
        || !parts[2].starts_with("pid:[")
        || !parts[2].ends_with(']')
    {
        return Err("invalid ownership marker; manual recovery required".into());
    }
    fs::remove_file(marker).map_err(err)
}
fn daemon(dir: &Path) -> Result<()> {
    // Held until all shutdown cleanup completes; automatic release on exit.
    let _container_guard = container_guard()?;
    let marker = runtime_dir().join("ownership.uncertain");
    fs::create_dir_all(dir).map_err(err)?;
    let meta = fs::symlink_metadata(dir).map_err(err)?;
    if !meta.is_dir() || meta.uid() != unsafe { libc::geteuid() } || meta.mode() & 0o077 != 0 {
        return Err("state directory must be owned by current uid and mode 0700".into());
    }
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(dir.join("runner.lock"))
        .map_err(err)?;
    if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        return Err("runner already active (lock held)".into());
    }
    if dir.join("ownership.uncertain").try_exists().map_err(err)? {
        return Err("legacy state ownership marker; manual recovery required".into());
    }
    recover_marker(&marker)?;
    let socket = dir.join("runner.sock");
    match fs::symlink_metadata(&socket) {
        Ok(m) if m.file_type().is_socket() => fs::remove_file(&socket).map_err(err)?,
        Ok(_) => return Err("refusing to replace non-socket path".into()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => (),
        Err(e) => return Err(err(e)),
    }
    let listener = UnixListener::bind(&socket).map_err(err)?;
    fs::set_permissions(&socket, fs::Permissions::from_mode(0o600)).map_err(err)?;
    listener.set_nonblocking(true).map_err(err)?;
    let quit = Arc::new(AtomicBool::new(false));
    for sig in [libc::SIGTERM, libc::SIGINT] {
        signal_hook::flag::register(sig, quit.clone()).map_err(err)?;
    }
    let state = Arc::new(Mutex::new(Supervisor {
        child: None,
        status: Status::default(),
        tail: VecDeque::new(),
        marker,
    }));
    let active = Arc::new(AtomicUsize::new(0));
    while !quit.load(Ordering::SeqCst) {
        if let Ok(mut state) = state.try_lock()
            && let Err(e) = state.observe()
        {
            state.failure(e);
        }
        match listener.accept() {
            Ok((stream, _)) => {
                if active.load(Ordering::SeqCst) >= 8 {
                    drop(stream);
                    continue;
                }
                active.fetch_add(1, Ordering::SeqCst);
                let (state, quit, active) = (state.clone(), quit.clone(), active.clone());
                thread::spawn(move || {
                    serve(stream, &state, &quit);
                    active.fetch_sub(1, Ordering::SeqCst);
                });
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(10))
            }
            Err(e) => {
                quit.store(true, Ordering::SeqCst);
                eprintln!("accept: {e}");
            }
        }
    }
    while active.load(Ordering::SeqCst) != 0 {
        thread::sleep(Duration::from_millis(10));
    }
    let cleanup = state.lock().map_err(err)?.stop(1000);
    let unlink = fs::remove_file(socket).map_err(err);
    cleanup.and(unlink)
}
fn client(dir: &Path) -> Result<bool> {
    let bytes = frame(&mut io::stdin(), Duration::from_secs(35))?;
    // Validate locally, but send exactly the supplied JSON.
    let _: Request = serde_json::from_slice(&bytes).map_err(err)?;
    let mut stream = UnixStream::connect(dir.join("runner.sock")).map_err(err)?;
    stream
        .set_read_timeout(Some(Duration::from_secs(35)))
        .map_err(err)?;
    stream
        .set_write_timeout(Some(Duration::from_secs(2)))
        .map_err(err)?;
    stream
        .write_all(&bytes)
        .and_then(|_| stream.write_all(b"\n"))
        .map_err(err)?;
    let bytes = frame(&mut stream, Duration::from_secs(35))?;
    let reply: Response = serde_json::from_slice(&bytes).map_err(err)?;
    println!("{}", String::from_utf8_lossy(&bytes));
    if reply.protocol != VERSION {
        return Err("incompatible response version".into());
    }
    Ok(reply.ok)
}
fn main() {
    let args: Vec<_> = std::env::args().collect();
    let result = if args.len() != 3 {
        Err("usage: localbyte-runner daemon|client /absolute/private/state-dir".into())
    } else if !Path::new(&args[2]).is_absolute() {
        Err("state directory must be absolute".into())
    } else {
        match args[1].as_str() {
            "daemon" => daemon(Path::new(&args[2])).map(|_| true),
            "client" => client(Path::new(&args[2])),
            _ => Err("unknown mode".into()),
        }
    };
    match result {
        Ok(true) => (),
        Ok(false) => std::process::exit(2),
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(1);
        }
    }
}
