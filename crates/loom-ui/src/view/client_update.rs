//! Keeping the native client current, and the sidebar notice that says so.
//!
//! The check runs in the background; the download and replacement live in
//! `loom_local::client_update`. A new version is only started when the person
//! asks for it. The browser client is updated by its deployment, so there is
//! nothing to check there.

use std::path::PathBuf;

use super::*;
use crate::theme;

/// What the sidebar says about a newer release.
#[derive(Clone, Debug, Eq, PartialEq)]
// Only the native client checks for updates, so the browser never builds one.
#[cfg_attr(target_family = "wasm", allow(dead_code))]
pub(crate) enum UpdateNotice {
    /// Installed; starting `relaunch` runs it.
    Ready { tag: String, relaunch: PathBuf },
    /// This install is updated by something else, such as a package manager.
    Available { tag: String },
}

#[cfg(not(target_family = "wasm"))]
const FIRST_CHECK: std::time::Duration = std::time::Duration::from_secs(30);
#[cfg(not(target_family = "wasm"))]
const CHECK_INTERVAL: std::time::Duration = std::time::Duration::from_secs(6 * 60 * 60);

impl LoomView {
    /// Checks for a newer release shortly after start and then every six
    /// hours, until one has been installed.
    #[cfg(not(target_family = "wasm"))]
    pub(crate) fn watch_for_client_updates(&mut self, cx: &mut Context<Self>) {
        use loom_local::client_update::{
            ClientUpdate, GitHubReleases, check_for_update, running_version, updatable_install,
        };

        let Some(install) = updatable_install() else {
            return;
        };
        cx.spawn(async move |view, cx| {
            let mut delay = FIRST_CHECK;
            loop {
                cx.background_executor().timer(delay).await;
                delay = CHECK_INTERVAL;
                let target = install.clone();
                let result = cx
                    .background_spawn(async move {
                        check_for_update(&GitHubReleases::default(), &target, running_version())
                    })
                    .await;
                let notice = match result {
                    Ok(Some(ClientUpdate::Installed { tag, relaunch })) => {
                        UpdateNotice::Ready { tag, relaunch }
                    }
                    Ok(Some(ClientUpdate::Available { tag })) => UpdateNotice::Available { tag },
                    Ok(None) => continue,
                    Err(error) => {
                        log::warn!("client update check failed: {}", error.message);
                        continue;
                    }
                };
                let installed = matches!(notice, UpdateNotice::Ready { .. });
                let shown = view.update(cx, |view, cx| {
                    view.client_update = Some(notice);
                    cx.notify();
                });
                if installed || shown.is_err() {
                    return;
                }
            }
        })
        .detach();
    }

    /// Starts the installed release and closes this window. A failure keeps
    /// the client running; the new version is still used on the next start.
    pub(crate) fn restart_into_update(&mut self, cx: &mut Context<Self>) {
        #[cfg(not(target_family = "wasm"))]
        if let Some(UpdateNotice::Ready { relaunch, .. }) = &self.client_update {
            match loom_local::client_update::relaunch(relaunch) {
                Ok(()) => cx.quit(),
                Err(error) => log::warn!("could not restart Loom: {}", error.message),
            }
        }
        cx.notify();
    }

    pub(crate) fn render_client_update_notice(
        &self,
        cx: &mut Context<Self>,
    ) -> Option<gpui_kit::AnyElement> {
        Some(match self.client_update.as_ref()? {
            UpdateNotice::Ready { tag, .. } => Button::new("client-update-restart")
                .label(format!("Restart to update to {tag}"))
                .primary()
                .small()
                .on_click(cx.listener(|view, _, _, cx| view.restart_into_update(cx)))
                .into_any_element(),
            UpdateNotice::Available { tag } => div()
                .text_xs()
                .text_color(theme::muted())
                .child(format!(
                    "Loom {tag} is available. Update it with your package manager."
                ))
                .into_any_element(),
        })
    }
}
