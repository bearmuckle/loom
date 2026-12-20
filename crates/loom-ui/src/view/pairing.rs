use super::*;
use qrcodegen::{QrCode, QrCodeEcc};

/// The hosted browser client a scanned code opens.
pub(crate) const PHONE_CLIENT_URL: &str = "https://loom-ai.org/client/";

/// The dialog that shows a worker's connection as a QR code, so a phone joins
/// it by scanning instead of copying a URL and a token.
pub(crate) struct PhonePairing {
    pub(crate) worker_name: String,
    pub(crate) outcome: PhonePairingOutcome,
}

pub(crate) enum PhonePairingOutcome {
    Code {
        link: String,
        size: usize,
        /// Per row, the `(start, length)` runs of dark modules.
        runs: QrRuns,
    },
    Unavailable(String),
}

/// Whether a phone could reach a worker at `url`: a `ws://` or `wss://` address
/// that is not this machine's own loopback.
pub(crate) fn pairable_worker_url(url: &str) -> bool {
    let Some(rest) = url
        .strip_prefix("wss://")
        .or_else(|| url.strip_prefix("ws://"))
    else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let host = if let Some(bracketed) = authority.strip_prefix('[') {
        bracketed.split(']').next().unwrap_or_default()
    } else {
        authority
            .rsplit_once(':')
            .map_or(authority, |(host, _)| host)
    };
    !host.is_empty()
        && !host.eq_ignore_ascii_case("localhost")
        && host != "::1"
        && !host.starts_with("127.")
        && host != "0.0.0.0"
}

fn percent_encode(value: &str) -> String {
    let mut encoded = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            encoded.push(char::from(byte));
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

/// The link the hosted client reads `remote` and `token` from.
pub(crate) fn phone_link(worker_url: &str, token: &str) -> String {
    format!(
        "{PHONE_CLIENT_URL}?remote={}&token={}",
        percent_encode(worker_url),
        percent_encode(token)
    )
}

/// Per row, the `(start, length)` runs of dark modules.
type QrRuns = Vec<Vec<(usize, usize)>>;

/// The dark-module runs of a QR code for `text`, or `None` when it does not fit.
pub(crate) fn qr_runs(text: &str) -> Option<(usize, QrRuns)> {
    let code = QrCode::encode_text(text, QrCodeEcc::Low).ok()?;
    let size = usize::try_from(code.size()).ok()?;
    let mut rows = Vec::with_capacity(size);
    for y in 0..size as i32 {
        let mut runs = Vec::new();
        let mut start = None;
        for x in 0..=size as i32 {
            let dark = x < size as i32 && code.get_module(x, y);
            match (dark, start) {
                (true, None) => start = Some(x as usize),
                (false, Some(begin)) => {
                    runs.push((begin, x as usize - begin));
                    start = None;
                }
                _ => {}
            }
        }
        rows.push(runs);
    }
    Some((size, rows))
}

pub(crate) fn pairing_outcome(
    worker_url: Option<&str>,
    token: Option<String>,
) -> PhonePairingOutcome {
    let Some(url) = worker_url.filter(|url| pairable_worker_url(url)) else {
        return PhonePairingOutcome::Unavailable(
            "This worker is only reachable from this machine. Publish it on your tailnet or a \
             public address to connect a phone."
                .to_owned(),
        );
    };
    let Some(token) = token.filter(|token| !token.trim().is_empty()) else {
        return PhonePairingOutcome::Unavailable(
            "This client does not hold an access token for this worker. Remove it and connect \
             again with its token to pair a phone."
                .to_owned(),
        );
    };
    let link = phone_link(url, token.trim());
    match qr_runs(&link) {
        Some((size, runs)) => PhonePairingOutcome::Code { link, size, runs },
        None => {
            PhonePairingOutcome::Unavailable("The connection is too long for a QR code.".to_owned())
        }
    }
}

impl LoomView {
    /// The access token this client uses for the worker at `url`, if it holds one.
    fn worker_access_token(&self, url: &str, remote_startup: bool) -> Option<String> {
        #[cfg(not(target_family = "wasm"))]
        {
            let _ = remote_startup;
            let stored = PeerCredentialStore::new()
                .get(self.workspace_id, url)
                .ok()
                .flatten();
            stored.or_else(|| {
                self.startup
                    .as_ref()
                    .filter(|startup| startup.url == url)
                    .map(|startup| startup.token.clone())
            })
        }
        #[cfg(target_family = "wasm")]
        {
            let _ = url;
            remote_startup.then(|| self.node_token_initial.clone())
        }
    }

    pub(crate) fn open_phone_pairing(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(node) = self.worker_nodes.iter().find(|node| node.id == id) else {
            return;
        };
        let worker_name = worker_node_display_name(node);
        let url = node.url.clone();
        let remote_startup = node.remote_startup;
        // Only a worker a phone can reach has its token read, so a worker that
        // could never be paired does not touch the credential store.
        let token = url
            .as_deref()
            .filter(|url| pairable_worker_url(url))
            .and_then(|url| self.worker_access_token(url, remote_startup));
        self.phone_pairing = Some(PhonePairing {
            worker_name,
            outcome: pairing_outcome(url.as_deref(), token),
        });
        cx.notify();
    }

    pub(crate) fn close_phone_pairing(&mut self, cx: &mut Context<Self>) {
        if self.phone_pairing.take().is_some() {
            cx.notify();
        }
    }

    pub(crate) fn copy_phone_pairing_link(&mut self, cx: &mut Context<Self>) {
        let Some(PhonePairing {
            outcome: PhonePairingOutcome::Code { link, .. },
            ..
        }) = &self.phone_pairing
        else {
            return;
        };
        cx.write_to_clipboard(ClipboardItem::new_string(link.clone()));
        self.record_status("Copied the phone connection link to the clipboard");
        cx.notify();
    }
}

const QR_MODULE_PX: f32 = 5.;
const QR_QUIET_PX: f32 = 12.;

impl LoomView {
    pub(crate) fn render_phone_pairing_dialog(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(pairing) = &self.phone_pairing else {
            return div().into_any();
        };
        let title = format!("Connect a phone to {}", pairing.worker_name);
        let mut card = div()
            .id("phone-pairing-card")
            .test_support()
            .w(px(420.))
            .max_w_full()
            .p_4()
            .rounded_lg()
            .bg(rgb(0x1b1d24))
            .border_1()
            .border_color(rgb(0x3b4555))
            .shadow_lg()
            .flex()
            .flex_col()
            .gap_3()
            .text_color(rgb(0xe5e7eb))
            .child(
                div()
                    .id("phone-pairing-title")
                    .test_support()
                    .aria_label(title.clone())
                    .text_sm()
                    .text_color(rgb(0xf3f4f6))
                    .child(title),
            );
        let mut actions = div().flex().justify_end().gap_1();
        match &pairing.outcome {
            PhonePairingOutcome::Code { size, runs, .. } => {
                let side = *size as f32 * QR_MODULE_PX + 2. * QR_QUIET_PX;
                let mut code = div()
                    .id("phone-pairing-code")
                    .test_support()
                    .role(Role::Image)
                    .aria_label("QR code that connects a phone to this worker")
                    .w(px(side))
                    .h(px(side))
                    .p(px(QR_QUIET_PX))
                    .flex_shrink_0()
                    .bg(rgb(0xffffff))
                    .flex()
                    .flex_col();
                for row in runs {
                    let mut line = div().relative().w_full().h(px(QR_MODULE_PX));
                    for (start, length) in row {
                        line = line.child(
                            div()
                                .absolute()
                                .top(px(0.))
                                .left(px(*start as f32 * QR_MODULE_PX))
                                .w(px(*length as f32 * QR_MODULE_PX))
                                .h(px(QR_MODULE_PX))
                                .bg(rgb(0x000000)),
                        );
                    }
                    code = code.child(line);
                }
                card = card.child(div().flex().justify_center().child(code)).child(
                    div()
                        .id("phone-pairing-note")
                        .test_support()
                        .text_xs()
                        .text_color(rgb(0x8f98a6))
                        .child(
                            "Scan with the phone camera. The code carries this worker's \
                                 access token: keep it private, and close this when done.",
                        ),
                );
                actions = actions.child(
                    Button::new("phone-pairing-copy")
                        .label("Copy link")
                        .on_click(cx.listener(|view, _, _, cx| {
                            view.copy_phone_pairing_link(cx);
                        })),
                );
            }
            PhonePairingOutcome::Unavailable(reason) => {
                card = card.child(
                    div()
                        .id("phone-pairing-unavailable")
                        .test_support()
                        .role(Role::Alert)
                        .aria_label(reason.clone())
                        .text_sm()
                        .text_color(rgb(0xfcd34d))
                        .child(reason.clone()),
                );
            }
        }
        div()
            .id("phone-pairing-dialog")
            .test_support()
            .occlude()
            .absolute()
            .top(px(0.))
            .left(px(0.))
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .window_rounded()
            .bg(gpui_kit::hsla(0., 0., 0., 0.55))
            .child(
                card.child(
                    actions.child(Button::new("phone-pairing-close").label("Close").on_click(
                        cx.listener(|view, _, _, cx| {
                            view.close_phone_pairing(cx);
                        }),
                    )),
                ),
            )
            .into_any()
    }
}
