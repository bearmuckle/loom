//! Workers reached over SSH.
//!
//! A worker added as `ssh://[user@]host[:port]` is provisioned on that host,
//! then reached through a local port forward. The node keeps the `ssh://` URL as
//! its identity, so the saved node list, the credential store and the remembered
//! sign-in all key on the address the person typed instead of a tunnel port that
//! changes on every run.
//!
//! [`open`] is called for every connection to such a node, the first and each
//! reconnect. A live tunnel is reused; otherwise the host is provisioned again,
//! which is idempotent and cheap when this version already runs, and a new
//! tunnel replaces the dead one.
//!
//! The worker list in the workspace config is shared with browser clients,
//! which cannot use SSH, so the addresses of SSH workers are remembered by this
//! client alone, in `config_dir()/ssh-workers.json`.

use std::{
    collections::HashMap,
    path::Path,
    sync::{LazyLock, Mutex},
};

use loom_core::LoomError;
use loom_local::ssh::{self, SshTarget, SshTunnel};

/// A forwarded port and the token that opens the worker behind it.
struct Open {
    tunnel: SshTunnel,
    token: String,
}

static TUNNELS: LazyLock<Mutex<HashMap<String, Open>>> = LazyLock::new(Default::default);

/// Whether `url` names an SSH worker.
pub(crate) fn is_ssh_url(url: &str) -> bool {
    url.starts_with("ssh://")
}

/// The WebSocket URL and token for the SSH worker `url`, provisioning the host
/// and opening the tunnel when no live one exists.
pub(crate) fn open(url: &str) -> Result<(String, String), LoomError> {
    let target = SshTarget::parse(url)?;
    let key = target.display();
    let mut tunnels = TUNNELS.lock().unwrap_or_else(|error| error.into_inner());
    if let Some(open) = tunnels.get_mut(&key)
        && open.tunnel.is_alive()
    {
        return Ok((open.tunnel.websocket_url(), open.token.clone()));
    }
    tunnels.remove(&key);
    let worker = ssh::provision_with_system_ssh(&target, &mut |step| {
        log::info!("[loom-ui] {key}: {}", step.label());
    })?;
    log::info!(
        "[loom-ui] {key}: loom-server {} is running{}",
        worker.tag,
        if worker.supervised {
            " under systemd"
        } else {
            " as a detached process; it will not survive a reboot"
        }
    );
    let tunnel = ssh::open_tunnel(&target, None)?;
    let result = (tunnel.websocket_url(), worker.token.clone());
    tunnels.insert(
        key,
        Open {
            tunnel,
            token: worker.token,
        },
    );
    Ok(result)
}

/// The SSH workers this client has connected and not removed.
pub(crate) fn remembered() -> Vec<String> {
    store::load()
}

/// Keeps `url` so the next start reconnects it.
pub(crate) fn remember(url: &str) {
    let mut urls = store::load();
    if !urls.iter().any(|known| known == url) {
        urls.push(url.to_owned());
        store::save(&urls);
    }
}

/// Drops a worker the person removed.
pub(crate) fn forget(url: &str) {
    let mut urls = store::load();
    let before = urls.len();
    urls.retain(|known| known != url);
    if urls.len() != before {
        store::save(&urls);
    }
}

#[cfg(not(test))]
mod store {
    fn path() -> std::path::PathBuf {
        loom_core::config_dir().join("ssh-workers.json")
    }

    pub(super) fn load() -> Vec<String> {
        super::read(&path())
    }

    pub(super) fn save(urls: &[String]) {
        if let Err(error) = super::write(&path(), urls) {
            log::warn!("[loom-ui] could not save the SSH workers: {error}");
        }
    }
}

/// Tests never touch the developer's real config directory. Each test thread
/// has its own list.
#[cfg(test)]
mod store {
    thread_local! {
        static URLS: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
    }

    pub(super) fn load() -> Vec<String> {
        URLS.with(|urls| urls.borrow().clone())
    }

    pub(super) fn save(saved: &[String]) {
        URLS.with(|urls| *urls.borrow_mut() = saved.to_vec());
    }
}

/// A missing or damaged file means no remembered workers.
fn read(path: &Path) -> Vec<String> {
    let Ok(bytes) = std::fs::read(path) else {
        return Vec::new();
    };
    match serde_json::from_slice::<Vec<String>>(&bytes) {
        Ok(urls) => urls.into_iter().filter(|url| is_ssh_url(url)).collect(),
        Err(error) => {
            log::warn!(
                "[loom-ui] could not read the SSH workers from '{}': {error}",
                path.display()
            );
            Vec::new()
        }
    }
}

fn write(path: &Path, urls: &[String]) -> std::io::Result<()> {
    if let Some(directory) = path.parent() {
        std::fs::create_dir_all(directory)?;
    }
    let temporary = path.with_extension("tmp");
    std::fs::write(&temporary, serde_json::to_vec_pretty(urls)?)?;
    std::fs::rename(temporary, path)
}

/// Closes the tunnel to the SSH worker `url`, if one is open.
pub(crate) fn close(url: &str) {
    let Ok(target) = SshTarget::parse(url) else {
        return;
    };
    TUNNELS
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .remove(&target.display());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_ssh_urls() {
        assert!(is_ssh_url("ssh://dev@box"));
        assert!(!is_ssh_url("wss://worker.example/ws"));
        assert!(!is_ssh_url("dev@box"));
    }

    #[test]
    fn remembered_workers_are_listed_once_until_removed() {
        remember("ssh://dev@box");
        remember("ssh://dev@box");
        remember("ssh://dev@other");
        assert_eq!(remembered(), ["ssh://dev@box", "ssh://dev@other"]);
        forget("ssh://dev@box");
        forget("ssh://never-there");
        assert_eq!(remembered(), ["ssh://dev@other"]);
    }

    #[test]
    fn the_list_survives_a_round_trip_and_tolerates_a_damaged_file() {
        let directory = std::env::temp_dir().join(format!("loom-ssh-{}", uuid::Uuid::new_v4()));
        let path = directory.join("ssh-workers.json");
        assert!(read(&path).is_empty());
        write(
            &path,
            &["ssh://dev@box".to_owned(), "wss://not-ssh".to_owned()],
        )
        .unwrap();
        assert_eq!(read(&path), ["ssh://dev@box"]);
        std::fs::write(&path, "not json").unwrap();
        assert!(read(&path).is_empty());
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn an_invalid_target_fails_before_any_connection() {
        let error = open("ssh://-oProxyCommand=x").unwrap_err();
        assert!(error.message.contains("not a valid SSH destination"));
        close("ssh://-oProxyCommand=x");
        close("ssh://never-opened");
    }
}
