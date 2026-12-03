use localbyte::{
    api::{self, Coordinator},
    docker::{Backend, Docker},
    events::EventBus,
    metrics::{DEFAULT_SAMPLE_INTERVAL, MetricsSampler, NvmlCollector, SysinfoCollector},
    peers::{self, PeerRegistry},
    state::{self, StateStore},
    workstation::{Fleet, Workstation},
};
use std::{path::PathBuf, sync::Arc};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Blocking Docker/FFI calls cannot always be cancelled. Never let runtime teardown
    // wait forever; interrupted durable operations are observed, not replayed next boot.
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    let result = runtime.block_on(run());
    runtime.shutdown_timeout(std::time::Duration::from_secs(1));
    result
}

async fn run() -> Result<(), Box<dyn std::error::Error>> {
    // Install both handlers before startup so systemd SIGTERM is handled too.
    let mut interrupt = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt())?;
    let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    let mut args = std::env::args().skip(1);
    let path = match (args.next(), args.next(), args.next()) {
        (Some(flag), Some(path), None) if flag == "--config" => PathBuf::from(path),
        (None, None, None) => {
            PathBuf::from(std::env::var("HOME")?).join(".config/localbyte/config.toml")
        }
        _ => return Err("usage: localbyte [--config /absolute/config.toml]".into()),
    };
    let config = Workstation::load(&path)?;
    let listen = config.node.listen;
    let state_dir = match &config.node.state_dir {
        Some(dir) => PathBuf::from(dir),
        None => state::default_state_dir()?,
    };
    let store = StateStore::open(&state_dir)?;
    let events = EventBus::new(store.boot_id().to_owned());

    // reqwest's blocking clients must be constructed outside Tokio's async context.
    let configs = config.configs()?;
    let backends = tokio::task::spawn_blocking(move || {
        configs
            .into_iter()
            .map(|c| Docker::new(c).map(|d| Arc::new(d) as Arc<dyn Backend>))
            .collect::<Result<Vec<_>, _>>()
    })
    .await??;

    let fleet = Fleet::with_state(config, backends, store, events.clone())?;
    let listener = tokio::net::TcpListener::bind(listen).await?;
    let listen_port = listener.local_addr()?.port();
    let peers = PeerRegistry::new(
        fleet.node_id().to_owned(),
        fleet.node.name.clone(),
        events.clone(),
    );
    let probe_task = peers.spawn_probe_loop();
    let metrics_sampler = MetricsSampler::spawn(
        fleet.metrics_store(),
        events.clone(),
        fleet.node_id().to_owned(),
        DEFAULT_SAMPLE_INTERVAL,
        Box::new(SysinfoCollector::new()),
        Box::new(NvmlCollector::new()),
    );
    let mdns = if !fleet.node.discovery_interfaces.is_empty() {
        Some(peers::start_mdns(
            peers.clone(),
            &fleet.node.discovery_interfaces,
            listen_port,
        )?)
    } else {
        None
    };

    let coordinator = Arc::new(Coordinator {
        fleet,
        peers,
        events: events.clone(),
        listen_port,
    });
    eprintln!(
        "localbyte listening on {listen} (node_id={}); trusted LAN only, no authentication",
        coordinator.fleet.node_id()
    );
    let (stop_tx, stop_rx) = tokio::sync::oneshot::channel::<()>();
    let server = axum::serve(listener, api::coordinator_router(coordinator))
        .with_graceful_shutdown(async {
            let _ = stop_rx.await;
        });
    let server = std::future::IntoFuture::into_future(server);
    tokio::pin!(server);
    tokio::select! {
        result = &mut server => { result?; }
        _ = async { tokio::select! { _ = interrupt.recv() => {}, _ = terminate.recv() => {} } } => {
            eprintln!("localbyte shutting down; inference is left running");
            events.close();
            probe_task.abort();
            let _ = stop_tx.send(());
            // SSE is closed explicitly. Slow HTTP clients still cannot hold exit open.
            let _ = tokio::time::timeout(std::time::Duration::from_secs(2), &mut server).await;
        }
    }
    probe_task.abort();
    // Goodbye/FFI cleanup is best effort with an outer deadline, not a workload stop.
    let cleanup = tokio::task::spawn_blocking(move || {
        drop(mdns);
        drop(metrics_sampler);
    });
    let _ = tokio::time::timeout(std::time::Duration::from_secs(5), cleanup).await;
    Ok(())
}
