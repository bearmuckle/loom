use super::*;
use crate::theme;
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

/// The fleet pairing link carried strictly in the URL `#fragment`
/// (`#join=<url1>,<url2>&enroll=loom_pair_<code>`) so credentials never appear
/// in query strings, server logs, or referrers.
pub(crate) fn fleet_pairing_link(seed_urls: &[String], enroll_code: &str) -> String {
    loom_core::FleetPairingLink::format(PHONE_CLIENT_URL, seed_urls, enroll_code)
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

pub(crate) fn fleet_pairing_outcome(
    seed_urls: &[String],
    enroll_code: &str,
) -> PhonePairingOutcome {
    let reachable: Vec<String> = seed_urls
        .iter()
        .filter(|url| pairable_worker_url(url))
        .cloned()
        .collect();
    if reachable.is_empty() {
        return PhonePairingOutcome::Unavailable(
            "No worker in this fleet advertises a tailnet or public wss:// address yet. \
             Publish a worker with --tailscale or --advertise to pair another device."
                .to_owned(),
        );
    }
    if enroll_code.trim().is_empty() {
        return PhonePairingOutcome::Unavailable(
            "Could not mint a single-use pairing code.".to_owned(),
        );
    }
    let link = fleet_pairing_link(&reachable, enroll_code);
    match qr_runs(&link) {
        Some((size, runs)) => PhonePairingOutcome::Code { link, size, runs },
        None => PhonePairingOutcome::Unavailable(
            "The pairing link is too long for a QR code.".to_owned(),
        ),
    }
}

impl LoomView {
    pub(crate) fn open_phone_pairing(&mut self, _id: u64, cx: &mut Context<Self>) {
        self.open_fleet_device_pairing(cx);
    }

    pub(crate) fn close_phone_pairing(&mut self, cx: &mut Context<Self>) {
        if self.dialogs.phone_pairing.take().is_some() {
            cx.notify();
        }
    }

    pub(crate) fn copy_phone_pairing_link(&mut self, cx: &mut Context<Self>) {
        let Some(PhonePairing {
            outcome: PhonePairingOutcome::Code { link, .. },
            ..
        }) = &self.dialogs.phone_pairing
        else {
            return;
        };
        cx.write_to_clipboard(ClipboardItem::new_string(link.clone()));
        self.record_status("Copied the phone connection link to the clipboard");
        cx.notify();
    }
}

const QR_MODULE_PX: f32 = 5.;
const QR_MIN_MODULE_PX: f32 = 2.;
const QR_QUIET_PX: f32 = 12.;

/// Computes the QR module pixel size so the quiet-zoned QR code always fits
/// inside the available card width on narrow phone screens.
pub(crate) fn qr_module_px(size: usize, viewport_width: Pixels) -> f32 {
    if size == 0 {
        return QR_MODULE_PX;
    }
    // Account for outer backdrop padding (32px), card padding (32px), and the
    // white quiet zone on both sides (24px).
    let available = (f32::from(viewport_width) - 88.).max(120.);
    (available / size as f32).clamp(QR_MIN_MODULE_PX, QR_MODULE_PX)
}

impl LoomView {
    pub(crate) fn render_phone_pairing_dialog(
        &self,
        layout: ResponsiveLayout,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let Some(pairing) = &self.dialogs.phone_pairing else {
            return div().into_any();
        };
        let title = format!("Connect a phone to {}", pairing.worker_name);
        let mut card = div()
            .id("phone-pairing-card")
            .test_support()
            .w_full()
            .max_w(px(420.))
            .p_4()
            .rounded_lg()
            .bg(theme::control())
            .border_1()
            .border_color(theme::border_strong())
            .shadow_lg()
            .flex()
            .flex_col()
            .gap_3()
            .text_color(theme::foreground())
            .child(
                div()
                    .id("phone-pairing-title")
                    .test_support()
                    .aria_label(title.clone())
                    .text_sm()
                    .text_color(theme::foreground())
                    .child(title),
            );
        let mut actions = div().flex().justify_end().gap_2();
        match &pairing.outcome {
            PhonePairingOutcome::Code { size, runs, .. } => {
                let module_px = qr_module_px(*size, window.bounds().size.width);
                let side = *size as f32 * module_px + 2. * QR_QUIET_PX;
                let mut code = div()
                    .id("phone-pairing-code")
                    .test_support()
                    .role(Role::Image)
                    .aria_label("QR code that connects a phone to this worker")
                    .w(px(side))
                    .h(px(side))
                    .p(px(QR_QUIET_PX))
                    .flex_shrink_0()
                    // QR codes must always render literal black modules on a
                    // white quiet zone regardless of dark/light theme.
                    .bg(gpui_kit::rgb(0xffffff))
                    .flex()
                    .flex_col();
                for row in runs {
                    let mut line = div().relative().w_full().h(px(module_px));
                    for (start, length) in row {
                        line = line.child(
                            div()
                                .absolute()
                                .top(px(0.))
                                .left(px(*start as f32 * module_px))
                                .w(px(*length as f32 * module_px))
                                .h(px(module_px))
                                .bg(gpui_kit::rgb(0x000000)),
                        );
                    }
                    code = code.child(line);
                }
                card = card.child(div().flex().justify_center().child(code)).child(
                    div()
                        .id("phone-pairing-note")
                        .test_support()
                        .text_xs()
                        .text_color(theme::muted())
                        .child(
                            "Scan with a phone or browser camera. The single-use code expires \
                                 in 10 minutes and pairs the device with your fleet.",
                        ),
                );
                actions = actions.child(
                    Button::new("phone-pairing-copy")
                        .label("Copy link")
                        .when(layout.touch, |button| button.h(layout.control_size()))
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
                        .text_color(theme::warning())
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
            .p_4()
            .flex()
            .items_center()
            .justify_center()
            .window_rounded()
            .bg(gpui_kit::hsla(0., 0., 0., 0.55))
            .child(
                card.child(
                    actions.child(
                        Button::new("phone-pairing-close")
                            .label("Close")
                            .when(layout.touch, |button| button.h(layout.control_size()))
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.close_phone_pairing(cx);
                            })),
                    ),
                ),
            )
            .into_any()
    }
}
