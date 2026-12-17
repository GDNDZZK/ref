//! Instance files: how running backends announce themselves.

use std::path::Path;

use ref_proto::InstanceInfo;

use crate::Endpoint;

/// Reads all instance files (live pids only, newest first). Removes files of dead pids.
pub(crate) fn instances(dir: &Path) -> Vec<InstanceInfo> {
    let mut out = Vec::new();
    let Ok(rd) = std::fs::read_dir(dir) else {
        return out;
    };
    for e in rd.flatten() {
        let p = e.path();
        if p.extension().and_then(|x| x.to_str()) != Some("json") {
            continue;
        }
        let s = match std::fs::read_to_string(&p) {
            Ok(s) => s,
            Err(e) => {
                tracing::debug!("cannot read instance file {}: {e}", p.display());
                continue;
            }
        };
        match serde_json::from_str::<InstanceInfo>(&s) {
            Ok(i) if ref_sys::pid_alive(i.pid) => out.push(i),
            Ok(_) => {
                // Best effort: a stale file left behind is skipped again next time.
                if let Err(e) = std::fs::remove_file(&p) {
                    tracing::debug!("cannot remove stale instance file {}: {e}", p.display());
                }
            }
            Err(e) => tracing::debug!("corrupt instance file {}: {e}", p.display()),
        }
    }
    out.sort_by_key(|i| std::cmp::Reverse(i.started_at));
    out
}

fn ws_url(i: &InstanceInfo) -> String {
    let host = match i.bind.as_str() {
        ref_proto::ANY_V4 | "" | "::" | "[::]" => ref_proto::LOOPBACK_V4.to_string(),
        h if h.contains(':') && !h.starts_with('[') => format!("[{h}]"),
        h => h.to_string(),
    };
    format!("ws://{host}:{}/", i.port)
}

pub(crate) fn endpoint_for(i: &InstanceInfo) -> Endpoint {
    Endpoint {
        url: ws_url(i),
        token: Some(i.token.clone()),
    }
}

pub(crate) fn observer_endpoint_for(i: &InstanceInfo) -> Option<Endpoint> {
    let token = i
        .observer_token
        .as_deref()
        .filter(|t| !t.is_empty())
        .map(str::to_string)?;
    Some(Endpoint {
        url: ws_url(i),
        token: Some(token),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn endpoint_from_instance() {
        let s = r#"{"pid":1,"port":12345,"bind":"0.0.0.0","allow_hosts":["*"],"idle_timeout":0,"started_at":5,"version":"0.1","token":"abc"}"#;
        let i: InstanceInfo = serde_json::from_str(s).unwrap();
        let e = endpoint_for(&i);
        assert_eq!(e.url, "ws://127.0.0.1:12345/");
        assert_eq!(e.token.as_deref(), Some("abc"));
        assert!(serde_json::from_str::<InstanceInfo>("{bad").is_err());
    }

    #[test]
    fn instance_dir_scan() {
        let dir = std::env::temp_dir().join(format!("ref-client-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let me = std::process::id();
        let live = format!(
            r#"{{"pid":{me},"port":1,"bind":"127.0.0.1","allow_hosts":[],"idle_timeout":0,"started_at":1,"version":"x","token":"t"}}"#
        );
        std::fs::write(dir.join("a.json"), live).unwrap();
        let dead = r#"{"pid":2147483000,"port":2,"bind":"127.0.0.1","allow_hosts":[],"idle_timeout":0,"started_at":2,"version":"x","token":"t"}"#;
        std::fs::write(dir.join("b.json"), dead).unwrap();
        let v = instances(&dir);
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].port, 1);
        assert!(!dir.join("b.json").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn observer_endpoint_requires_non_empty_observer_token() {
        let base = r#"{"pid":1,"port":12345,"bind":"0.0.0.0","allow_hosts":["*"],"idle_timeout":0,"started_at":5,"version":"0.1","token":"abc"}"#;
        let missing: InstanceInfo = serde_json::from_str(base).unwrap();
        assert!(observer_endpoint_for(&missing).is_none());

        let empty = r#"{"pid":1,"port":12345,"bind":"0.0.0.0","allow_hosts":["*"],"idle_timeout":0,"started_at":5,"version":"0.1","token":"abc","observer_token":""}"#;
        let empty_info: InstanceInfo = serde_json::from_str(empty).unwrap();
        assert!(observer_endpoint_for(&empty_info).is_none());

        let with_obs = r#"{"pid":1,"port":12345,"bind":"0.0.0.0","allow_hosts":["*"],"idle_timeout":0,"started_at":5,"version":"0.1","token":"abc","observer_token":"obs-secret"}"#;
        let obs_info: InstanceInfo = serde_json::from_str(with_obs).unwrap();
        let ep = observer_endpoint_for(&obs_info).unwrap();
        assert_eq!(ep.url, "ws://127.0.0.1:12345/");
        assert_eq!(ep.token.as_deref(), Some("obs-secret"));
    }
}
