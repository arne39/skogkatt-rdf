//! `skogkatt-rdf-server <configuration file>`

use std::error::Error;
use std::path::Path;
use std::process::ExitCode;
use std::sync::Arc;

use skogkatt_rdf::service::Service;
use skogkatt_rdf::store::Store;
use skogkatt_rdf_server::{Config, router};

fn main() -> ExitCode {
    let arguments: Vec<_> = std::env::args_os().skip(1).collect();
    let [path] = &arguments[..] else {
        eprintln!("usage: skogkatt-rdf-server <configuration file>");
        return ExitCode::from(2);
    };
    match run(Path::new(path)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

#[tokio::main]
async fn run(path: &Path) -> Result<(), Box<dyn Error>> {
    let config = Config::read(path)?;
    let store = Store::open(&config.data)?;
    let service = Arc::new(Service::start(store, config.service())?);
    let listener = tokio::net::TcpListener::bind(config.listen).await?;
    if !config.listen.ip().is_loopback() && config.hosts.is_empty() {
        eprintln!(
            "warning: without hosts in the configuration, any website can reach this server \
             through the browser of someone in its network"
        );
    }
    println!("listening on http://{}", listener.local_addr()?);
    axum::serve(listener, router(service.clone(), &config))
        .with_graceful_shutdown(async {
            stop_requested().await;
            println!("stopping, ask again to stop without waiting");
            tokio::spawn(async {
                // Everything that was confirmed is on disk already.
                stop_requested().await;
                std::process::exit(1);
            });
        })
        .await?;
    // Waits for a running computation.
    tokio::task::spawn_blocking(move || drop(service)).await?;
    Ok(())
}

async fn stop_requested() {
    let interrupt = async {
        if tokio::signal::ctrl_c().await.is_err() {
            std::future::pending::<()>().await;
        }
    };
    #[cfg(unix)]
    let terminate = async {
        use tokio::signal::unix::{SignalKind, signal};
        match signal(SignalKind::terminate()) {
            Ok(mut signal) => {
                signal.recv().await;
            }
            Err(_) => std::future::pending().await,
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        () = interrupt => {}
        () = terminate => {}
    }
}
