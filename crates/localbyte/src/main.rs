use localbyte::{
    api,
    docker::{Backend, Docker},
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
    // reqwest's blocking clients must be constructed outside Tokio's async context.
    let configs = config.configs()?;
    let backends = tokio::task::spawn_blocking(move || {
        configs
            .into_iter()
            .map(|c| Docker::new(c).map(|d| Arc::new(d) as Arc<dyn Backend>))
            .collect::<Result<Vec<_>, _>>()
    })
    .await??;
    let manager = Fleet::new(config, backends)?;
    let listener = tokio::net::TcpListener::bind(listen).await?;
    eprintln!("localbyte listening on {listen}; trusted LAN only, no authentication");
    axum::serve(listener, api::fleet_router(manager))
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await?;
    Ok(())
}
