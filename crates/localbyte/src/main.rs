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

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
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
    let _probe_task = peers.spawn_probe_loop();
    let _metrics_sampler = MetricsSampler::spawn(
        fleet.metrics_store(),
        events.clone(),
        fleet.node_id().to_owned(),
        DEFAULT_SAMPLE_INTERVAL,
        Box::new(SysinfoCollector::new()),
        Box::new(NvmlCollector::new()),
    );
    let _mdns = if !fleet.node.discovery_interfaces.is_empty() {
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
        events,
        listen_port,
    });
    eprintln!(
        "localbyte listening on {listen} (node_id={}); trusted LAN only, no authentication",
        coordinator.fleet.node_id()
    );
    axum::serve(listener, api::coordinator_router(coordinator))
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await?;
    Ok(())
}
