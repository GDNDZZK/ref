//! MCP manager: one shared client per (server name, config); status tracking; tool lists.

use crate::util::lock;
use ref_config::{Config, McpConfig, ProxyConfig};
use ref_mcp::{McpClient, McpTool, ServerConfig, Transport};
use ref_proto::{MCP_CONNECTED, MCP_CONNECTING, MCP_DISABLED, MCP_FAILED};
use std::collections::{BTreeMap, HashMap};
#[cfg(test)]
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio_util::sync::CancellationToken;
/// How long `close_all` waits for one server to close.
const CLOSE_TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Debug, Clone)]
pub enum McpStatus {
    Connecting,
    Connected,
    Failed(String),
}

struct McpState {
    status: McpStatus,
    client: Option<Arc<McpClient>>,
    tools: Vec<McpTool>,
    closed: bool,
}

pub struct McpServer {
    pub name: String,
    cfg: McpConfig,
    proxy: Option<ProxyConfig>,
    state: Mutex<McpState>,
    ready: tokio::sync::watch::Sender<bool>,
    cancel: CancellationToken,
}

impl McpServer {
    fn lock(&self) -> std::sync::MutexGuard<'_, McpState> {
        lock(&self.state)
    }
    pub fn status(&self) -> McpStatus {
        self.lock().status.clone()
    }
    pub fn tools(&self) -> Vec<McpTool> {
        self.lock().tools.clone()
    }
    pub fn client(&self) -> Option<Arc<McpClient>> {
        self.lock().client.clone()
    }
    pub fn instructions(&self) -> Option<String> {
        self.client()
            .and_then(|c| c.instructions())
            .filter(|s| !s.trim().is_empty())
    }
    pub(crate) async fn wait_ready(&self, timeout: Duration) {
        let mut rx = self.ready.subscribe();
        if tokio::time::timeout(timeout, rx.wait_for(|v| *v))
            .await
            .is_err()
        {
            tracing::warn!(server = %self.name, "MCP server not ready after {timeout:?}");
        }
    }
}

#[derive(Default)]
pub struct McpManager {
    servers: Mutex<HashMap<String, Arc<McpServer>>>,
    #[cfg(test)]
    lookups: AtomicUsize,
    #[cfg(test)]
    starts: AtomicUsize,
    #[cfg(test)]
    status_reads: AtomicUsize,
    #[cfg(test)]
    reconciles: AtomicUsize,
}

fn effective_proxy(sc: &McpConfig, global_proxy: &ProxyConfig) -> Option<ProxyConfig> {
    match sc {
        McpConfig::Local { .. } => None,
        McpConfig::Remote { .. } => Some(global_proxy.clone()),
    }
}

fn key(name: &str, cfg: &McpConfig, proxy: Option<&ProxyConfig>) -> String {
    format!("{name}\u{0}{cfg:?}\u{0}{proxy:?}")
}

/// Request timeout of a server whose config sets none.
const DEFAULT_TIMEOUT_MS: u64 = 30_000;

fn server_config(name: &str, cfg: &McpConfig, proxy: &ProxyConfig) -> ServerConfig {
    let (transport, timeout_ms) = match cfg {
        McpConfig::Local {
            command,
            environment,
            cwd,
            timeout_ms,
            ..
        } => (
            Transport::Local {
                command: command.clone(),
                env: environment.clone(),
                cwd: cwd.clone(),
            },
            *timeout_ms,
        ),
        McpConfig::Remote {
            url,
            headers,
            timeout_ms,
            ..
        } => (
            Transport::Remote {
                url: url.clone(),
                headers: headers.clone(),
                proxy: proxy.clone(),
            },
            *timeout_ms,
        ),
    };
    ServerConfig {
        name: name.to_string(),
        transport,
        timeout: Duration::from_millis(timeout_ms.filter(|t| *t > 0).unwrap_or(DEFAULT_TIMEOUT_MS)),
    }
}

/// Status of one configured server; `servers` are the running ones.
fn server_status(
    name: &str,
    sc: &McpConfig,
    servers: &[Arc<McpServer>],
) -> ref_proto::McpServerStatus {
    let mut st = ref_proto::McpServerStatus {
        name: name.to_string(),
        status: MCP_DISABLED.into(),
        error: None,
        tools: Vec::new(),
    };
    if !sc.enabled() {
        return st;
    }
    let Some(s) = servers.iter().find(|s| s.name == name) else {
        st.status = MCP_CONNECTING.into();
        return st;
    };
    match s.status() {
        McpStatus::Connected => {
            st.status = MCP_CONNECTED.into();
            let mut tools: Vec<String> = s
                .tools()
                .iter()
                .map(|t| crate::toolset::mcp_tool_name(name, &t.name))
                .collect();
            tools.sort();
            st.tools = tools;
        }
        McpStatus::Connecting => st.status = MCP_CONNECTING.into(),
        McpStatus::Failed(e) => {
            st.status = MCP_FAILED.into();
            st.error = Some(e);
        }
    }
    st
}

impl McpManager {
    #[cfg(test)]
    pub(crate) fn counts(&self) -> [usize; 4] {
        [
            &self.lookups,
            &self.starts,
            &self.status_reads,
            &self.reconciles,
        ]
        .map(|n| n.load(SeqCst))
    }

    /// Servers (enabled) for a config, sorted by name; starts connecting new ones in the background.
    pub(crate) fn servers_for(&self, cfg: &Config) -> Vec<Arc<McpServer>> {
        #[cfg(test)]
        self.lookups.fetch_add(1, SeqCst);
        let mut out = Vec::new();
        let mut map = lock(&self.servers);
        for (name, sc) in &cfg.mcp {
            if !sc.enabled() {
                continue;
            }
            let proxy = effective_proxy(sc, &cfg.proxy);
            let k = key(name, sc, proxy.as_ref());
            if let Some(s) = map.get(&k) {
                out.push(s.clone());
                continue;
            }
            let (tx, _) = tokio::sync::watch::channel(false);
            let server = Arc::new(McpServer {
                name: name.clone(),
                cfg: sc.clone(),
                proxy,
                state: Mutex::new(McpState {
                    status: McpStatus::Connecting,
                    client: None,
                    tools: Vec::new(),
                    closed: false,
                }),
                ready: tx,
                cancel: CancellationToken::new(),
            });
            map.insert(k, server.clone());
            out.push(server.clone());
            let conf = server_config(name, sc, &cfg.proxy);
            tokio::spawn(connect(server, conf));
        }
        out.sort_by(|a, b| a.name.cmp(&b.name));
        out
    }

    /// Starts connecting the enabled servers of a config; their status is read later.
    pub(crate) fn start_servers(&self, cfg: &Config) {
        #[cfg(test)]
        self.starts.fetch_add(1, SeqCst);
        self.servers_for(cfg);
    }

    /// Detailed status of every configured server (sorted by name), with tool names as
    /// exposed to the model.
    pub fn status(&self, cfg: &Config) -> Vec<ref_proto::McpServerStatus> {
        let servers = self.servers_for(cfg);
        cfg.mcp
            .iter()
            .map(|(name, sc)| server_status(name, sc, &servers))
            .collect()
    }

    /// Status lines for GetConfig: (name, status text).
    pub(crate) fn status_lines(&self, cfg: &Config) -> Vec<(String, String)> {
        #[cfg(test)]
        self.status_reads.fetch_add(1, SeqCst);
        self.status(cfg)
            .into_iter()
            .map(|s| {
                let text = match (s.status.as_str(), &s.error) {
                    (MCP_CONNECTED, _) => format!("{MCP_CONNECTED} ({} tools)", s.tools.len()),
                    (MCP_FAILED, Some(e)) => format!("{MCP_FAILED}: {e}"),
                    (other, _) => other.to_string(),
                };
                (s.name, text)
            })
            .collect()
    }

    /// Reconciles running MCP servers against the active `configs`:
    /// removes and asynchronously closes servers that were removed, disabled, modified,
    /// or are in `McpStatus::Failed`, then starts connecting enabled servers.
    pub(crate) fn reconcile(
        &self,
        configs: &BTreeMap<String, Config>,
        summary_cwd: Option<&str>,
    ) -> Vec<(String, String)> {
        #[cfg(test)]
        self.reconciles.fetch_add(1, SeqCst);
        let mut to_close = Vec::new();
        {
            let mut map = lock(&self.servers);
            map.retain(|_, s| {
                if matches!(s.status(), McpStatus::Failed(_)) {
                    to_close.push(s.clone());
                    return false;
                }
                let wanted = configs.values().any(|cfg| {
                    cfg.mcp.get(&s.name).is_some_and(|sc| {
                        let expected_proxy = effective_proxy(sc, &cfg.proxy);
                        sc.enabled() && sc == &s.cfg && expected_proxy == s.proxy
                    })
                });
                if !wanted {
                    to_close.push(s.clone());
                }
                wanted
            });
        }
        for s in to_close {
            if let Some(client) = take_for_close(&s) {
                let name = s.name.clone();
                tokio::spawn(async move { close_client(&name, client).await });
            }
        }
        let mut lines = Vec::new();
        for (cwd, cfg) in configs {
            if summary_cwd == Some(cwd.as_str()) {
                // status_lines starts servers and reports from those same handles.
                lines = self.status_lines(cfg);
            } else {
                self.start_servers(cfg);
            }
        }
        lines
    }

    pub(crate) async fn close_all(&self) {
        let all: Vec<Arc<McpServer>> = lock(&self.servers).drain().map(|(_, v)| v).collect();
        for s in all {
            if let Some(c) = take_for_close(&s) {
                close_client(&s.name, c).await;
            }
        }
    }
}

fn take_for_close(server: &McpServer) -> Option<Arc<McpClient>> {
    let client = {
        let mut st = server.lock();
        st.closed = true;
        st.client.take()
    };
    server.cancel.cancel();
    client
}

async fn close_client(name: &str, client: Arc<McpClient>) {
    if tokio::time::timeout(CLOSE_TIMEOUT, client.close())
        .await
        .is_err()
    {
        tracing::warn!(server = %name, "MCP server did not close in {CLOSE_TIMEOUT:?}");
    }
}

async fn connect(server: Arc<McpServer>, conf: ServerConfig) {
    let res = tokio::select! {
        biased;
        _ = server.cancel.cancelled() => None,
        r = async {
            let client = McpClient::connect(&conf).await?;
            let tools = client.list_tools().await?;
            anyhow::Ok((client, tools))
        } => Some(r),
    };
    let Some(res) = res else {
        let mut st = server.lock();
        if matches!(st.status, McpStatus::Connecting) {
            st.status = McpStatus::Failed("MCP server closed".into());
        }
        drop(st);
        server.ready.send_replace(true);
        return;
    };
    let (client, tools) = match res {
        Ok(pair) => pair,
        Err(e) => {
            tracing::warn!(server = %server.name, "MCP connect failed: {e:#}");
            server.lock().status = McpStatus::Failed(format!("{e:#}"));
            server.ready.send_replace(true);
            return;
        }
    };
    let client = Arc::new(client);
    let mut rx = client.tools_changed();
    let was_closed = {
        let mut st = server.lock();
        if st.closed {
            true
        } else {
            st.status = McpStatus::Connected;
            st.client = Some(client.clone());
            st.tools = tools;
            false
        }
    };
    server.ready.send_replace(true);
    if was_closed {
        close_client(&server.name, client).await;
        return;
    }
    tracing::info!(server = %server.name, "MCP server connected");
    let weak = Arc::downgrade(&client);
    drop(client);
    while rx.changed().await.is_ok() {
        let Some(c) = weak.upgrade() else { break };
        match c.list_tools().await {
            Ok(t) => server.lock().tools = t,
            Err(e) => tracing::warn!(server = %server.name, "MCP tools refresh failed: {e:#}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn proxy_affects_remote_key_and_config_only() {
        let local = McpConfig::Local {
            command: vec!["echo".into()],
            environment: BTreeMap::new(),
            cwd: None,
            enabled: true,
            timeout_ms: None,
        };
        let remote = McpConfig::Remote {
            url: "https://example.com/mcp".into(),
            headers: BTreeMap::new(),
            enabled: true,
            timeout_ms: None,
        };
        let p1 = ProxyConfig::System;
        let p2 = ProxyConfig::Custom("http://127.0.0.1:8080".into());

        assert_eq!(
            key("l", &local, effective_proxy(&local, &p1).as_ref()),
            key("l", &local, effective_proxy(&local, &p2).as_ref()),
        );
        assert_ne!(
            key("r", &remote, effective_proxy(&remote, &p1).as_ref()),
            key("r", &remote, effective_proxy(&remote, &p2).as_ref()),
        );
        match server_config("r", &remote, &p2).transport {
            Transport::Remote { proxy, .. } => assert_eq!(proxy, p2),
            other => panic!("expected Remote transport, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn reconcile_reconnects_remote_on_proxy_change_without_disturbing_local() {
        let local = McpConfig::Local {
            command: vec!["echo".into()],
            environment: BTreeMap::new(),
            cwd: None,
            enabled: true,
            timeout_ms: None,
        };
        let remote = McpConfig::Remote {
            url: "http://mcp-proxy-test.invalid/mcp".into(),
            headers: BTreeMap::new(),
            enabled: true,
            timeout_ms: None,
        };
        let mgr = McpManager::default();
        let (tx1, _) = tokio::sync::watch::channel(true);
        let local_srv = Arc::new(McpServer {
            name: "local".into(),
            cfg: local.clone(),
            proxy: None,
            state: Mutex::new(McpState {
                status: McpStatus::Connected,
                client: None,
                tools: Vec::new(),
                closed: false,
            }),
            ready: tx1,
            cancel: CancellationToken::new(),
        });
        let (tx2, _) = tokio::sync::watch::channel(true);
        let old_remote = Arc::new(McpServer {
            name: "remote".into(),
            cfg: remote.clone(),
            proxy: Some(ProxyConfig::System),
            state: Mutex::new(McpState {
                status: McpStatus::Connected,
                client: None,
                tools: Vec::new(),
                closed: false,
            }),
            ready: tx2,
            cancel: CancellationToken::new(),
        });
        {
            let mut map = lock(&mgr.servers);
            map.insert(key("local", &local, None), local_srv.clone());
            map.insert(
                key("remote", &remote, Some(&ProxyConfig::System)),
                old_remote.clone(),
            );
        }

        let mut next_cfg = Config {
            proxy: ProxyConfig::Invalid("reconcile test".into()),
            ..Config::default()
        };
        next_cfg.mcp.insert("local".into(), local.clone());
        next_cfg.mcp.insert("remote".into(), remote.clone());
        let configs = BTreeMap::from([("work".into(), next_cfg)]);
        assert!(mgr.reconcile(&configs, None).is_empty());

        assert!(!local_srv.lock().closed);
        assert!(!local_srv.cancel.is_cancelled());
        assert!(old_remote.lock().closed);
        assert!(old_remote.cancel.is_cancelled());
        {
            let map = lock(&mgr.servers);
            let kept_local = map.get(&key("local", &local, None)).expect("local kept");
            assert!(Arc::ptr_eq(kept_local, &local_srv));
            assert!(!map.contains_key(&key("remote", &remote, Some(&ProxyConfig::System))));
            let new_remote = map
                .get(&key(
                    "remote",
                    &remote,
                    Some(&ProxyConfig::Invalid("reconcile test".into())),
                ))
                .expect("new remote inserted");
            assert!(!Arc::ptr_eq(new_remote, &old_remote));
            assert_eq!(
                new_remote.proxy,
                Some(ProxyConfig::Invalid("reconcile test".into()))
            );
        }
        mgr.close_all().await;
    }
}
