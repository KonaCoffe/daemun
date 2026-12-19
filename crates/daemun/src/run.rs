//! Starts every part of the server and stops them together. Shared by `daemun run` and the
//! Windows service, so both run exactly the same thing.

use std::future::Future;

use daemun_core::api::RunMode;
use daemun_core::config::DataDir;
use daemun_server::admin::{AdminService, StartOptions};
use tokio_util::sync::CancellationToken;

pub struct RunOptions {
    pub port: Option<u16>,
    pub run_mode: RunMode,
}

/// Runs until `shutdown` resolves. `on_ready` is called once the SSH port is bound.
pub fn run_blocking(
    dir: DataDir,
    opts: RunOptions,
    on_ready: impl FnOnce(),
    shutdown: impl Future<Output = ()>,
) -> anyhow::Result<()> {
    let workers = std::thread::available_parallelism()
        .map(|n| n.get().min(8))
        .unwrap_or(2);
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(workers)
        .enable_all()
        .build()?;
    let result = rt.block_on(serve(dir, opts, on_ready, shutdown));
    // A blocking task still waiting on something outside (a pipe another process
    // holds) must not keep the service in StopPending.
    rt.shutdown_timeout(std::time::Duration::from_secs(5));
    result
}

pub async fn serve(
    dir: DataDir,
    opts: RunOptions,
    on_ready: impl FnOnce(),
    shutdown: impl Future<Output = ()>,
) -> anyhow::Result<()> {
    // First, so a second server (or a squatter on the pipe) stops before taking the port.
    let control = daemun_server::control::listen(&daemun_core::ipc::control_address(dir.path()))?;
    let admin = AdminService::start(StartOptions {
        dir,
        port: opts.port,
        run_mode: opts.run_mode,
    })
    .await?;
    on_ready();
    let cancel = CancellationToken::new();
    let control = tokio::spawn(control.serve(admin.clone(), cancel.clone()));
    let web = tokio::spawn(daemun_web::serve(
        admin.clone(),
        admin.config().web,
        cancel.clone(),
    ));

    shutdown.await;
    tracing::info!("shutting down");
    cancel.cancel();
    admin.shutdown().await;
    for (name, task) in [("control pipe", control), ("web console", web)] {
        match task.await {
            Ok(Ok(())) => {}
            Ok(Err(e)) => tracing::warn!(error = %e, "{name} stopped with an error"),
            Err(e) => tracing::warn!(error = %e, "{name} panicked"),
        }
    }
    Ok(())
}
