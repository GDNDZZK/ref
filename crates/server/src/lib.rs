//! ref-server library: the backend of the ref coding agent.

mod agent_switch;
pub mod api;
mod attachments;
pub mod compaction;
pub(crate) mod config_files;
mod convert;
pub mod engine;
pub(crate) mod goal;
pub(crate) mod http;
pub mod hub;
mod images;
pub mod instance;
pub(crate) mod instructions;
pub mod last_open;
mod markdown_preview;
mod mcp;
pub mod mock;
mod models;
mod notify;
pub mod ops;
pub mod peers;
mod prompt;
mod question;
pub mod session;
mod shell_complete;
pub mod stash;
mod store;
mod subscription_patch;
mod subscription_store;
pub mod subscriptions;
pub mod title;
mod toolset;
pub mod update;
pub mod util;
pub mod ws;

use std::net::SocketAddr;
use std::sync::Arc;

pub use hub::{Hub, HubOptions, default_config_dir};

/// A running server (hub + listener task).
pub struct Running {
    pub hub: Arc<Hub>,
    pub addr: SocketAddr,
    pub task: tokio::task::JoinHandle<()>,
}

/// Bind the listener and start serving.
pub async fn start(
    opts: HubOptions,
    bind: &str,
    port: u16,
    auth: ws::Auth,
) -> anyhow::Result<Running> {
    if let Some(dir) = opts.config_dir.clone() {
        let home = opts
            .sandbox_cwd
            .is_none()
            .then(|| opts.home.clone())
            .flatten();
        tokio::task::spawn_blocking(move || {
            let guard = subscription_store::lock_read(&dir)?;
            subscription_store::recover(&guard, home.as_deref())?;
            guard.finish_read()
        })
        .await?
        .map_err(|e| anyhow::anyhow!(e.message))?;
    }
    let listener = tokio::net::TcpListener::bind((bind, port)).await?;
    let addr = listener.local_addr()?;
    let hub = Hub::new(opts);
    let task = tokio::spawn(ws::serve(hub.clone(), listener, Arc::new(auth)));
    Ok(Running { hub, addr, task })
}
