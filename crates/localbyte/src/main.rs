use localbyte::{api, config::Config, docker::Docker, operations::Manager};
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
    let config = Config::load(&path)?;
    let listen = config.node.listen;
    // reqwest's blocking client must be constructed outside Tokio's async context.
    let copy = config.clone();
    let backend = tokio::task::spawn_blocking(move || Docker::new(copy)).await??;
    let manager = Manager::new(config, Arc::new(backend));
    let listener = tokio::net::TcpListener::bind(listen).await?;
    eprintln!("localbyte listening on {listen}; trusted LAN only, no authentication");
    axum::serve(listener, api::router(manager))
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await?;
    Ok(())
}
