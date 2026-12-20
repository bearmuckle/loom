//! Deploying a worker over SSH.
//!
//! SSH is only how a worker gets onto a machine. Entering
//! `ssh://[user@]host[:port]` installs it there and publishes it on the
//! person's tailnet; the client then keeps and connects to the `wss://` address
//! like any other worker, and SSH is not used again.

use loom_core::LoomError;
use loom_local::ssh::{self, FleetJoinConfig, SshTarget};

/// Whether `url` names a host to deploy to.
pub(crate) fn is_ssh_url(url: &str) -> bool {
    url.starts_with("ssh://")
}

/// The address and token to connect with: `url` and `token` as given, or, for
/// an `ssh://` address, those of the worker deployed there.
pub(crate) fn resolve(url: String, token: String) -> Result<(String, String), LoomError> {
    resolve_with_fleet_join(url, token, None)
}

/// Like [`resolve`], and when `fleet_join` is `Some`, enrolls the newly
/// provisioned SSH worker into the active fleet automatically.
pub(crate) fn resolve_with_fleet_join(
    url: String,
    token: String,
    fleet_join: Option<&FleetJoinConfig>,
) -> Result<(String, String), LoomError> {
    if !is_ssh_url(&url) {
        return Ok((url, token));
    }
    let target = SshTarget::parse(&url)?;
    let host = target.display();
    let runner = ssh::SystemSsh;
    let source = loom_local::worker::GitHubReleases::default();
    let worker =
        ssh::provision_with_fleet_join(&runner, &source, &target, fleet_join, &mut |step| {
            log::info!("[loom-ui] {host}: {}", step.label());
        })?;
    log::info!(
        "[loom-ui] {host}: loom-server {} is running at {}{}",
        worker.tag,
        worker.url,
        if worker.supervised {
            ""
        } else {
            " as a detached process; it will not survive a reboot"
        }
    );
    Ok((worker.url, worker.token))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_ordinary_address_is_used_as_given() {
        assert!(is_ssh_url("ssh://dev@box"));
        assert!(!is_ssh_url("wss://worker.example/ws"));
        assert_eq!(
            resolve("wss://worker.example/ws".to_owned(), "t".to_owned()).unwrap(),
            ("wss://worker.example/ws".to_owned(), "t".to_owned())
        );
    }

    #[test]
    fn an_invalid_target_fails_before_any_connection() {
        let error = resolve("ssh://-oProxyCommand=x".to_owned(), String::new()).unwrap_err();
        assert!(error.message.contains("not a valid SSH destination"));
    }
}
