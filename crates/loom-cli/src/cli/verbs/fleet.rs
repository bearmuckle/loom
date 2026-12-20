//! Fleet management verbs (`fleet ...`) and one-step device pairing (`pair`).

use std::io::Write;

use loom_core::{Capability, CapabilitySet, DeviceId, DeviceRole, FleetPairingLink, WorkerId};
use loom_local::fleet_store::{FleetProfile, default_fleet_profile_path, save_fleet_profile};
use loom_protocol::{
    CURRENT_PROTOCOL_VERSION, ClientRequest, ControlRequest, FleetRequest, FleetResponse,
    RequestEnvelope, ServerResponse,
};
use serde_json::json;

use crate::cli::{args::Invocation, client::Client};

use super::{Caller, Failure, Outcome, handshake};

fn write_line(out: &mut dyn Write, line: &str) -> Result<(), Failure> {
    writeln!(out, "{line}").map_err(|error| Failure::Internal(format!("write failed: {error}")))
}

pub(super) async fn list<C: Client>(
    client: &mut C,
    invocation: &Invocation,
    out: &mut dyn Write,
) -> Result<Outcome, Failure> {
    let mut caller = Caller::new(client);
    handshake(&mut caller, &invocation.verb).await?;
    let (request_id, response) = caller
        .call(ClientRequest::Fleet(FleetRequest::GetFleetState {
            since_clock: None,
        }))
        .await?;
    let ServerResponse::Fleet(FleetResponse::FleetState {
        state,
        vault_summaries,
        local_worker_id,
    }) = response
    else {
        return Err(Failure::unexpected(request_id, "fleet/GetFleetState"));
    };
    if !invocation.globals.json {
        write_line(out, &format!("fleet_id: {}", state.fleet_id))?;
        write_line(out, &format!("state_clock: {}", state.state_clock))?;
        for entry in state.workers.values() {
            let w = &entry.value;
            let status = if w.retired_at.is_some() {
                "retired"
            } else if w.worker_id == local_worker_id {
                "active (current)"
            } else {
                "active"
            };
            let url = w.preferred_url(None).unwrap_or("-");
            write_line(
                out,
                &format!("{}\t{}\t{}\t{}", w.worker_id, w.name, status, url),
            )?;
        }
    }
    Ok(Outcome::new(
        json!({
            "fleet_id": state.fleet_id,
            "local_worker_id": local_worker_id,
            "state_clock": state.state_clock,
            "workers": state.workers.values().map(|e| &e.value).collect::<Vec<_>>(),
            "vault_summaries": vault_summaries,
        }),
        caller.primary,
    ))
}

pub(super) async fn enroll_worker<C: Client>(
    client: &mut C,
    invocation: &Invocation,
    label: Option<&str>,
    ttl_secs: u32,
    out: &mut dyn Write,
) -> Result<Outcome, Failure> {
    let mut caller = Caller::new(client);
    handshake(&mut caller, &invocation.verb).await?;
    let (request_id, response) = caller
        .call(ClientRequest::Fleet(FleetRequest::CreateWorkerEnrollment {
            ttl_secs,
            label: label.map(str::to_owned),
        }))
        .await?;
    let ServerResponse::Fleet(FleetResponse::WorkerEnrollment {
        enroll_code,
        expires_at,
        sponsor_urls,
    }) = response
    else {
        return Err(Failure::unexpected(
            request_id,
            "fleet/CreateWorkerEnrollment",
        ));
    };
    let sponsor = sponsor_urls
        .first()
        .cloned()
        .or_else(|| invocation.globals.connect.clone())
        .unwrap_or_else(|| "wss://<sponsor-worker>/ws".to_owned());
    let install_cmd = format!(
        "curl -fsSL https://github.com/bearmuckle/loom/releases/latest/download/install.sh \
         | sh -s -- --service --tailscale --join {sponsor} --enroll {enroll_code}"
    );
    if !invocation.globals.json {
        write_line(out, &format!("enroll_code: {enroll_code}"))?;
        write_line(
            out,
            &format!("expires_at_ms: {}", expires_at.as_unix_millis()),
        )?;
        write_line(out, &format!("command: {install_cmd}"))?;
    }
    Ok(Outcome::new(
        json!({
            "enroll_code": enroll_code,
            "expires_at": expires_at,
            "sponsor_urls": sponsor_urls,
            "command": install_cmd,
        }),
        caller.primary,
    ))
}

pub(super) async fn retire_worker<C: Client>(
    client: &mut C,
    invocation: &Invocation,
    worker_id: WorkerId,
    out: &mut dyn Write,
) -> Result<Outcome, Failure> {
    let mut caller = Caller::new(client);
    handshake(&mut caller, &invocation.verb).await?;
    let (request_id, response) = caller
        .call(ClientRequest::Fleet(FleetRequest::RetireWorker {
            worker_id,
        }))
        .await?;
    let ServerResponse::Fleet(FleetResponse::WorkerRetired {
        state,
        shared_secret_labels,
    }) = response
    else {
        return Err(Failure::unexpected(request_id, "fleet/RetireWorker"));
    };
    if !invocation.globals.json {
        write_line(
            out,
            &format!("retired worker {worker_id} (clock {})", state.state_clock),
        )?;
        if !shared_secret_labels.is_empty() {
            write_line(
                out,
                &format!(
                    "Rotate these external secrets if the host was lost or compromised: {}",
                    shared_secret_labels.join(", ")
                ),
            )?;
        }
    }
    Ok(Outcome::new(
        json!({
            "worker_id": worker_id,
            "state_clock": state.state_clock,
            "shared_secret_labels": shared_secret_labels,
        }),
        caller.primary,
    ))
}

pub(super) async fn devices<C: Client>(
    client: &mut C,
    invocation: &Invocation,
    out: &mut dyn Write,
) -> Result<Outcome, Failure> {
    let mut caller = Caller::new(client);
    handshake(&mut caller, &invocation.verb).await?;
    let (request_id, response) = caller
        .call(ClientRequest::Fleet(FleetRequest::ListDevices))
        .await?;
    let ServerResponse::Fleet(FleetResponse::Devices { devices }) = response else {
        return Err(Failure::unexpected(request_id, "fleet/ListDevices"));
    };
    if !invocation.globals.json {
        for d in &devices {
            let status = if d.revoked_at.is_some() {
                "revoked"
            } else {
                "active"
            };
            write_line(out, &format!("{}\t{}\t{}", d.device_id, d.name, status))?;
        }
    }
    Ok(Outcome::new(json!({ "devices": devices }), caller.primary))
}

pub(super) async fn pair_device<C: Client>(
    client: &mut C,
    invocation: &Invocation,
    ttl_secs: u32,
    out: &mut dyn Write,
) -> Result<Outcome, Failure> {
    let mut caller = Caller::new(client);
    handshake(&mut caller, &invocation.verb).await?;
    let (request_id, response) = caller
        .call(ClientRequest::Fleet(FleetRequest::CreateDeviceEnrollment {
            ttl_secs,
            role: DeviceRole::Operator,
        }))
        .await?;
    let ServerResponse::Fleet(FleetResponse::DeviceEnrollment {
        enroll_code,
        expires_at,
        mut seed_urls,
    }) = response
    else {
        return Err(Failure::unexpected(
            request_id,
            "fleet/CreateDeviceEnrollment",
        ));
    };
    if seed_urls.is_empty()
        && let Some(url) = &invocation.globals.connect
    {
        seed_urls.push(url.clone());
    }
    let link = FleetPairingLink::format("https://loom-ai.org/client/", &seed_urls, &enroll_code);
    if !invocation.globals.json {
        write_line(out, &format!("enroll_code: {enroll_code}"))?;
        write_line(
            out,
            &format!("expires_at_ms: {}", expires_at.as_unix_millis()),
        )?;
        write_line(out, &format!("link: {link}"))?;
    }
    Ok(Outcome::new(
        json!({
            "enroll_code": enroll_code,
            "expires_at": expires_at,
            "seed_urls": seed_urls,
            "link": link,
        }),
        caller.primary,
    ))
}

pub(super) async fn revoke_device<C: Client>(
    client: &mut C,
    invocation: &Invocation,
    device_id: DeviceId,
    out: &mut dyn Write,
) -> Result<Outcome, Failure> {
    let mut caller = Caller::new(client);
    handshake(&mut caller, &invocation.verb).await?;
    let (request_id, response) = caller
        .call(ClientRequest::Fleet(FleetRequest::RevokeDevice {
            device_id,
        }))
        .await?;
    let ServerResponse::Fleet(FleetResponse::DeviceRevoked {
        device_id,
        state_clock,
    }) = response
    else {
        return Err(Failure::unexpected(request_id, "fleet/RevokeDevice"));
    };
    if !invocation.globals.json {
        write_line(
            out,
            &format!("revoked device {device_id} (clock {state_clock})"),
        )?;
    }
    Ok(Outcome::new(
        json!({ "device_id": device_id, "state_clock": state_clock }),
        caller.primary,
    ))
}

pub(super) async fn rotate_keys<C: Client>(
    client: &mut C,
    invocation: &Invocation,
    out: &mut dyn Write,
) -> Result<Outcome, Failure> {
    let mut caller = Caller::new(client);
    handshake(&mut caller, &invocation.verb).await?;
    let (request_id, response) = caller
        .call(ClientRequest::Fleet(FleetRequest::RotateFleetKeys))
        .await?;
    let ServerResponse::Fleet(FleetResponse::FleetKeysRotated { state }) = response else {
        return Err(Failure::unexpected(request_id, "fleet/RotateFleetKeys"));
    };
    if !invocation.globals.json {
        write_line(
            out,
            &format!(
                "rotated fleet signing keys for {} (clock {})",
                state.fleet_id, state.state_clock
            ),
        )?;
    }
    Ok(Outcome::new(
        json!({
            "fleet_id": state.fleet_id,
            "state_clock": state.state_clock,
        }),
        caller.primary,
    ))
}

/// Local verb `loom-cli pair <link> [--device-name <name>]`: redeems a
/// single-use `#join=...&enroll=...` link against the first reachable seed
/// worker and saves the fleet profile to `<config_dir>/fleet.json`.
pub(super) fn pair_local(
    invocation: &Invocation,
    raw_link: &str,
    device_name: Option<&str>,
    out: &mut dyn Write,
) -> Result<Outcome, Failure> {
    let parsed =
        FleetPairingLink::parse(raw_link).map_err(|error| Failure::Usage(error.message))?;
    let name = device_name
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| {
            std::env::var("HOSTNAME")
                .ok()
                .filter(|h| !h.trim().is_empty())
                .map(|h| format!("loom-cli ({h})"))
                .unwrap_or_else(|| "loom-cli".to_owned())
        });
    let allow_insecure = invocation.globals.allow_insecure_remote;

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| Failure::Internal(format!("could not start async runtime: {error}")))?;

    let mut last_error = None;
    let mut enrolled = None;
    for seed_url in &parsed.seed_urls {
        let res = runtime.block_on(async {
            let mut transport = loom_local::WebSocketTransport::new(seed_url.clone(), "")
                .with_insecure_remote_allowed(allow_insecure);
            if let Some(ca) = &invocation.globals.ca_file {
                transport = transport.with_ca_certificate_file(ca)?;
            }
            let mut conn = transport.connect().await?;
            let neg = conn
                .request(RequestEnvelope::new(ClientRequest::Control(
                    ControlRequest::Negotiate {
                        client_version: CURRENT_PROTOCOL_VERSION,
                        capabilities: CapabilitySet::new([
                            Capability::ReadFleet,
                            Capability::ManageFleet,
                        ]),
                    },
                )))
                .await?;
            neg.result?;
            let resp = conn
                .request(RequestEnvelope::new(ClientRequest::Fleet(
                    FleetRequest::RedeemDeviceEnrollment {
                        enroll_code: parsed.enroll_code.clone(),
                        device_name: name.clone(),
                    },
                )))
                .await?;
            resp.result
        });
        match res {
            Ok(ServerResponse::Fleet(FleetResponse::DeviceEnrolled {
                fleet_id,
                device_id,
                device_token,
                state,
            })) => {
                enrolled = Some((fleet_id, device_id, device_token, *state));
                break;
            }
            Ok(_) => {
                last_error = Some("unexpected response from seed worker".to_owned());
            }
            Err(error) => {
                last_error = Some(error.message);
            }
        }
    }

    let Some((fleet_id, device_id, device_token, state)) = enrolled else {
        return Err(Failure::Internal(last_error.unwrap_or_else(|| {
            "could not reach any seed worker in pairing link".to_owned()
        })));
    };

    let profile = FleetProfile::from_enrolled(fleet_id.clone(), device_id, device_token, &state);
    let profile_path = default_fleet_profile_path();
    save_fleet_profile(&profile_path, &profile)
        .map_err(|error| Failure::Internal(error.message))?;

    if !invocation.globals.json {
        write_line(
            out,
            &format!("Paired with fleet {fleet_id} as device {device_id}"),
        )?;
        write_line(out, &format!("Saved profile: {}", profile_path.display()))?;
        write_line(
            out,
            &format!("Known workers: {}", profile.cached_workers.len()),
        )?;
    }
    Ok(Outcome::new(
        json!({
            "fleet_id": fleet_id,
            "device_id": device_id,
            "profile_path": profile_path,
            "workers": profile.cached_workers.len(),
        }),
        None,
    ))
}
