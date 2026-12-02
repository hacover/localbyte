//! Isolated discovery experiment; no workload operations or authentication.
use clap::Parser;
use mdns_sd::{IfKind, ResolvedService, ServiceDaemon, ServiceEvent, ServiceInfo};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    io::{Read, Write},
    net::{Ipv4Addr, TcpListener},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    thread,
    time::{Duration, Instant},
};
use uuid::Uuid;

const SERVICE: &str = "_localbyte._tcp.local.";
const API: &str = "1.0";

#[derive(Parser)]
#[command(about = "Unauthenticated mDNS experiment; use only on a trusted LAN")]
struct Args {
    /// Explicit UUID: reuse it across restarts, never across machines.
    #[arg(long)]
    node_id: Uuid,
    #[arg(long)]
    name: String,
    /// Required opt-in LAN interface (e.g. wlp3s0).
    #[arg(long)]
    interface: String,
    #[arg(long, default_value_t = 19140)]
    port: u16,
    #[arg(long, default_value_t = 60)]
    seconds: u64,
    /// IPv4 HTTP bind. Keep consistent with selected interface.
    #[arg(long, default_value = "0.0.0.0")]
    bind: Ipv4Addr,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
struct Snapshot {
    node_id: Uuid,
    name: String,
    api_version: String,
}

fn compatible(version: &str) -> bool {
    version
        .split_once('.')
        .is_some_and(|(major, minor)| major == "1" && minor.parse::<u32>().is_ok())
}

// UUID is the logical key; keep distinct service instances so collisions are not hidden.
#[derive(Default)]
struct Peers(BTreeMap<Uuid, BTreeMap<String, ResolvedService>>);
impl Peers {
    fn remove(&mut self, fullname: &str) {
        self.0.retain(|id, instances| {
            if instances.remove(fullname).is_some() {
                println!(
                    "REMOVED node={id} instance={fullname} remaining={}",
                    instances.len()
                );
            }
            !instances.is_empty()
        });
    }
    fn update(&mut self, info: ResolvedService) -> Result<(), String> {
        let id = info
            .get_property_val_str("node_id")
            .ok_or("missing node_id")?
            .parse::<Uuid>()
            .map_err(|_| "invalid UUID")?;
        let version = info
            .get_property_val_str("api_version")
            .ok_or("missing api_version")?;
        if !compatible(version) {
            return Err(format!("incompatible API {version}"));
        }
        if info.get_property_val_str("name").is_none() || info.get_port() == 0 {
            return Err("missing name or invalid SRV port".into());
        }
        // A service may change identity; remove its old mapping before inserting.
        for (old_id, instances) in &mut self.0 {
            if *old_id != id {
                instances.remove(info.get_fullname());
            }
        }
        self.0.retain(|_, instances| !instances.is_empty());
        println!(
            "RESOLVED node={id} name={:?} api={version} port={} addresses={:?}",
            info.get_property_val_str("name"),
            info.get_port(),
            info.get_addresses()
        );
        let instances = self.0.entry(id).or_default();
        instances.insert(info.get_fullname().to_owned(), info);
        println!(
            "PEER node={id} instances={} duplicate_uuid={}",
            instances.len(),
            instances.len() > 1
        );
        Ok(())
    }
}

fn probe(
    client: &reqwest::blocking::Client,
    id: Uuid,
    info: &ResolvedService,
) -> Result<String, String> {
    let deadline = Instant::now() + Duration::from_secs(2);
    // IPv4 only in this spike. Scoped IPv6 is printed but not silently stripped.
    let mut addresses: Vec<_> = info.get_addresses_v4().into_iter().collect();
    addresses.sort();
    let mut errors = Vec::new();
    for ip in addresses.into_iter().take(8) {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        let url = format!("http://{ip}:{}/api/v1/local/snapshot", info.get_port());
        let result = (|| -> Result<(), Box<dyn std::error::Error>> {
            let response = client
                .get(&url)
                .timeout(remaining)
                .send()?
                .error_for_status()?;
            // Bound response size even if an untrusted peer streams without Content-Length.
            let mut body = Vec::new();
            response.take(16_385).read_to_end(&mut body)?;
            if body.len() > 16_384 {
                return Err("snapshot too large".into());
            }
            let snapshot: Snapshot = serde_json::from_slice(&body)?;
            if snapshot.node_id != id || !compatible(&snapshot.api_version) {
                return Err("snapshot identity/version mismatch".into());
            }
            Ok(())
        })();
        match result {
            Ok(()) => return Ok(url),
            Err(error) => errors.push(format!("{url}: {error}")),
        }
    }
    Err(format!(
        "IPv4 probe failed (2s total, max 8 addresses): {errors:?}"
    ))
}

fn serve(
    listener: TcpListener,
    snapshot: Snapshot,
    running: Arc<AtomicBool>,
) -> std::io::Result<()> {
    listener.set_nonblocking(true)?;
    while running.load(Ordering::Relaxed) {
        match listener.accept() {
            Ok((mut stream, _)) => {
                stream.set_read_timeout(Some(Duration::from_millis(200)))?;
                stream.set_write_timeout(Some(Duration::from_millis(200)))?;
                let mut request = [0; 2048];
                let count = stream.read(&mut request).unwrap_or(0);
                let ok = request[..count].starts_with(b"GET /api/v1/local/snapshot HTTP/1.");
                let (status, body) = if ok {
                    ("200 OK", serde_json::to_string(&snapshot)?)
                } else {
                    ("404 Not Found", "{}".into())
                };
                let _ = write!(stream, "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(20))
            }
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args = Args::parse();
    let listener = TcpListener::bind((args.bind, args.port))?;
    let port = listener.local_addr()?.port();
    let running = Arc::new(AtomicBool::new(true));
    let signal = running.clone();
    ctrlc::set_handler(move || signal.store(false, Ordering::Relaxed))?;
    let snapshot = Snapshot {
        node_id: args.node_id,
        name: args.name.clone(),
        api_version: API.into(),
    };
    let mdns = ServiceDaemon::new()?;
    mdns.disable_interface(IfKind::All)?;
    mdns.enable_interface(args.interface.as_str())?;
    mdns.set_ip_check_interval(2)?;
    let monitor = mdns.monitor()?;
    // Per-process instance token permits duplicate-UUID detection, including our own UUID.
    let instance = format!("lb-{}", Uuid::new_v4());
    let host = format!("{instance}.local.");
    let properties = [
        ("node_id", args.node_id.to_string()),
        ("name", args.name),
        ("api_version", API.into()),
    ];
    let info =
        ServiceInfo::new(SERVICE, &instance, &host, "", port, &properties[..])?.enable_addr_auto();
    let fullname = info.get_fullname().to_owned();
    mdns.register(info)?;
    let events = mdns.browse(SERVICE)?;
    let server_running = running.clone();
    let server = thread::spawn(move || serve(listener, snapshot, server_running));
    let client = reqwest::blocking::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_millis(500))
        .timeout(Duration::from_secs(2))
        .build()?;
    println!(
        "START node={} instance={fullname} interface={} port={port}; NOT authentication",
        args.node_id, args.interface
    );
    let end = Instant::now() + Duration::from_secs(args.seconds.min(86400));
    let mut peers = Peers::default();
    let mut next_probe = Instant::now();
    while running.load(Ordering::Relaxed) && Instant::now() < end {
        if let Ok(event) = events.recv_timeout(Duration::from_millis(100)) {
            match event {
                ServiceEvent::ServiceResolved(info) => {
                    let name = info.get_fullname().to_owned();
                    if let Err(error) = peers.update(*info) {
                        // Invalid replacement metadata must not leave an old compatible record live.
                        peers.remove(&name);
                        println!("REJECT instance={name} {error}");
                    }
                }
                ServiceEvent::ServiceRemoved(_, name) => peers.remove(&name),
                _ => {}
            }
        }
        while let Ok(event) = monitor.try_recv() {
            println!("DAEMON {event:?}");
        }
        if Instant::now() >= next_probe {
            for (id, instances) in &peers.0 {
                if instances.len() != 1 {
                    println!("CONFLICT node={id}: refusing probe/online classification");
                    continue;
                }
                let info = instances.values().next().unwrap();
                if info.get_fullname() == fullname {
                    continue;
                }
                match probe(&client, *id, info) {
                    Ok(url) => println!(
                        "PROBE_OK node={id} endpoint={url} (reachable now, unauthenticated)"
                    ),
                    Err(error) => println!("PROBE_FAILED node={id} {error}"),
                }
            }
            next_probe = Instant::now() + Duration::from_secs(3);
        }
    }
    println!(
        "STOP unregister={:?}",
        mdns.unregister(&fullname)?
            .recv_timeout(Duration::from_secs(2))
    );
    // Allow goodbyes to leave before closing multicast sockets.
    thread::sleep(Duration::from_millis(1200));
    println!(
        "SHUTDOWN {:?}",
        mdns.shutdown()?.recv_timeout(Duration::from_secs(2))
    );
    running.store(false, Ordering::Relaxed);
    server.join().map_err(|_| "HTTP thread panicked")??;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn info(id: Uuid, instance: &str, version: &str) -> ResolvedService {
        ServiceInfo::new(
            SERVICE,
            instance,
            "test.local.",
            "127.0.0.1",
            1234,
            &[
                ("node_id", id.to_string()),
                ("name", "test".into()),
                ("api_version", version.into()),
            ][..],
        )
        .unwrap()
        .as_resolved_service()
    }
    #[test]
    fn api_major_is_explicit() {
        for v in ["1", "2.0", "1.x", "01.0", "1.0.0"] {
            assert!(!compatible(v));
        }
        assert!(compatible("1.12"));
    }
    #[test]
    fn dedup_collision_and_removal() {
        let id = Uuid::new_v4();
        let mut peers = Peers::default();
        let first = info(id, "first", API);
        let name = first.get_fullname().to_owned();
        peers.update(first.clone()).unwrap();
        peers.update(first).unwrap();
        assert_eq!(peers.0[&id].len(), 1);
        peers.update(info(id, "second", API)).unwrap();
        assert_eq!(peers.0[&id].len(), 2);
        peers.remove(&name);
        assert_eq!(peers.0[&id].len(), 1);
        assert!(peers.update(info(id, "bad", "2.0")).is_err());
    }
    #[test]
    fn http_probe_validates_identity_and_failure() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let id = Uuid::new_v4();
        let running = Arc::new(AtomicBool::new(true));
        let flag = running.clone();
        let server = thread::spawn(move || {
            serve(
                listener,
                Snapshot {
                    node_id: id,
                    name: "test".into(),
                    api_version: API.into(),
                },
                flag,
            )
        });
        let service = ServiceInfo::new(SERVICE, "test", "test.local.", "127.0.0.1", port, None)
            .unwrap()
            .as_resolved_service();
        let client = reqwest::blocking::Client::builder()
            .no_proxy()
            .build()
            .unwrap();
        assert!(probe(&client, id, &service).is_ok());
        assert!(probe(&client, Uuid::new_v4(), &service).is_err());
        running.store(false, Ordering::Relaxed);
        server.join().unwrap().unwrap();
        assert!(probe(&client, id, &service).is_err());
    }
}
