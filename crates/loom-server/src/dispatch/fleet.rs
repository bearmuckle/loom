//! Request dispatch for the distributed Fleet Mesh (`ClientRequest::Fleet`).

use super::*;
use loom_protocol::{FleetRequest, FleetResponse};

impl InProcessConnection {
    fn require_worker_administrator(&self, action: &str) -> Result<()> {
        let Some(participant) = self.participant() else {
            return Ok(());
        };
        if self
            .backend
            .identity
            .config()
            .is_admin_login(&participant.display_name)
        {
            return Ok(());
        }
        Err(LoomError::new(
            ErrorCode::AuthorizationDenied,
            format!("{action} requires a fleet operator or administrator connection"),
            false,
        ))
    }

    pub(super) fn fleet_dispatch(
        &self,
        request: ClientRequest,
        _request_id: RequestId,
    ) -> Result<ServerResponse> {
        let ClientRequest::Fleet(fleet_request) = request else {
            unreachable!("fleet_dispatch called with non-fleet request");
        };

        // A worker that was retired in its fleet refuses all fleet operations
        // except read-only inspection so clients can see it was retired.
        if self.backend.is_fleet_retired()
            && !matches!(
                fleet_request,
                FleetRequest::GetFleetState { .. } | FleetRequest::SyncFleetState { .. }
            )
        {
            return Err(LoomError::new(
                ErrorCode::AuthorizationDenied,
                "this worker has been retired from its fleet",
                false,
            ));
        }

        match fleet_request {
            FleetRequest::GetFleetState { .. } => {
                let (local_worker_id, state, vault_summaries) =
                    self.backend.fleet_state_for_client();
                Ok(ServerResponse::Fleet(FleetResponse::FleetState {
                    state: Box::new(state),
                    vault_summaries,
                    local_worker_id,
                }))
            }
            FleetRequest::SyncFleetState { state } => {
                // Only peer workers authenticated with the fleet peer token
                // receive encrypted `FleetVault` envelopes in the reply;
                // clients receive the client-safe copy without vault ciphertexts.
                let is_peer = self
                    .auth_session()
                    .is_some_and(|session| session.token_id() == "fleet-peer-sync");
                let (local_worker_id, merged, vault_summaries) =
                    self.backend.sync_fleet_state(*state, is_peer)?;
                Ok(ServerResponse::Fleet(FleetResponse::FleetState {
                    state: Box::new(merged),
                    vault_summaries,
                    local_worker_id,
                }))
            }
            FleetRequest::CreateWorkerEnrollment { ttl_secs, label } => {
                self.require_worker_administrator("creating a worker enrollment code")?;
                let (enroll_code, expires_at, sponsor_urls) =
                    self.backend.create_worker_enrollment(ttl_secs, label)?;
                Ok(ServerResponse::Fleet(FleetResponse::WorkerEnrollment {
                    enroll_code,
                    expires_at,
                    sponsor_urls,
                }))
            }
            FleetRequest::JoinFleet {
                enroll_code,
                worker_id,
                name,
                endpoints,
                signing_pubkey,
                encryption_pubkey,
            } => {
                let state = self.backend.handle_join_fleet(
                    &enroll_code,
                    worker_id,
                    name,
                    endpoints,
                    signing_pubkey,
                    encryption_pubkey,
                )?;
                Ok(ServerResponse::Fleet(FleetResponse::JoinedFleet {
                    state: Box::new(state),
                }))
            }
            FleetRequest::RetireWorker { worker_id } => {
                self.require_worker_administrator("retiring a worker")?;
                let (state, shared_secret_labels) = self.backend.retire_worker(worker_id)?;
                Ok(ServerResponse::Fleet(FleetResponse::WorkerRetired {
                    state: Box::new(state),
                    shared_secret_labels,
                }))
            }
            FleetRequest::UpdateFleetDefaults { defaults } => {
                self.require_worker_administrator("updating fleet defaults")?;
                let state = self.backend.update_fleet_defaults(*defaults)?;
                let (local_worker_id, _, vault_summaries) = self.backend.fleet_state_for_client();
                Ok(ServerResponse::Fleet(FleetResponse::FleetState {
                    state: Box::new(state),
                    vault_summaries,
                    local_worker_id,
                }))
            }
            FleetRequest::SetWorkerOverrides {
                worker_id,
                overrides,
            } => {
                self.require_worker_administrator("updating worker overrides")?;
                let state = self.backend.set_worker_overrides(worker_id, *overrides)?;
                let (local_worker_id, _, vault_summaries) = self.backend.fleet_state_for_client();
                Ok(ServerResponse::Fleet(FleetResponse::FleetState {
                    state: Box::new(state),
                    vault_summaries,
                    local_worker_id,
                }))
            }
            FleetRequest::CreateDeviceEnrollment { ttl_secs, role } => {
                self.require_worker_administrator("creating a device pairing code")?;
                let (enroll_code, expires_at, seed_urls) =
                    self.backend.create_device_enrollment(ttl_secs, role)?;
                Ok(ServerResponse::Fleet(FleetResponse::DeviceEnrollment {
                    enroll_code,
                    expires_at,
                    seed_urls,
                }))
            }
            FleetRequest::RedeemDeviceEnrollment {
                enroll_code,
                device_name,
            } => {
                let (fleet_id, device_id, device_token, state) = self
                    .backend
                    .redeem_device_enrollment(&enroll_code, device_name)?;
                Ok(ServerResponse::Fleet(FleetResponse::DeviceEnrolled {
                    fleet_id,
                    device_id,
                    device_token,
                    state: Box::new(state),
                }))
            }
            FleetRequest::ListDevices => Ok(ServerResponse::Fleet(FleetResponse::Devices {
                devices: self.backend.list_fleet_devices(),
            })),
            FleetRequest::RevokeDevice { device_id } => {
                self.require_worker_administrator("revoking a device")?;
                let state_clock = self.backend.revoke_fleet_device(device_id)?;
                Ok(ServerResponse::Fleet(FleetResponse::DeviceRevoked {
                    device_id,
                    state_clock,
                }))
            }
            FleetRequest::RotateFleetKeys => {
                self.require_worker_administrator("rotating fleet signing keys")?;
                let state = self.backend.rotate_fleet_keys()?;
                Ok(ServerResponse::Fleet(FleetResponse::FleetKeysRotated {
                    state: Box::new(state),
                }))
            }
        }
    }
}
