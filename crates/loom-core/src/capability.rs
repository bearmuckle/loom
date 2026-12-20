use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Capability {
    CreateAgentSession,
    ReadAgentSession,
    ControlAgentSession,
    DeleteAgentSession,
    /// Allows a client to export a project's stored state from this worker or
    /// import one into it.
    MigrateProject,
    /// Allows a client to change the archive-retention policy this worker
    /// applies. Reading the policy stays on [`Capability::ReadWorkerNodeStatus`].
    ConfigureArchiveRetention,
    SubscribeSessionEvents,
    SubscribeWorkspaceEvents,
    StartAgentRun,
    ReadAgentRun,
    ReadAgentRunMessages,
    ControlAgentRun,
    PauseAgentRun,
    ResumeAgentRun,
    ForkAgentSession,
    RetryFromCheckpoint,
    ApproveAgentAction,
    ListProviders,
    ConfigureProviders,
    ReadProviderHealth,
    ReadUsage,
    InspectContext,
    ReadWorkspaceConfig,
    OpenSessionTerminal,
    ControlSessionTerminal,
    ReadSessionTask,
    StartSessionTask,
    ControlSessionTask,
    ConfigureApprovalPolicy,
    ManageCheckpoints,
    ReadVcsStatus,
    ReadVcsDiff,
    ReadSessionTaskEvidence,
    ReadWorkerNodeStatus,
    JsonProtocol,
    ManageWorkspaces,
    ManageSessionRepositories,
    BrowseGitHubRepositories,
    ReadSessionFilesystem,
    WriteSessionFilesystem,
    ReadProject,
    /// Allows a project run to receive the server-bound delegation tool when
    /// its persisted run grant also permits delegation.
    CreateProjectChild,
    /// Enables depth-two managers to create depth-three agents after rollout validation.
    CreateNestedProjectChild,
    CreateProjectWorktree,
    ControlProjectChild,
    SendProjectAgentMessage,
    SendProjectBranchMessage,
    ReadProjectAgentMessages,
    ReadProjectChildReview,
    IntegrateProjectChild,
    CleanupProjectChildWorktree,
    /// Allows reading a session roster: who has access, their role, and their
    /// aggregated presence.
    ReadSessionRoster,
    /// Allows granting, promoting, demoting, and revoking session access. The
    /// backend additionally requires the caller to own the session.
    ManageSessionAccess,
    /// Allows sending peer chat to the people in a session. The backend
    /// additionally requires the participant role.
    SendPeerMessage,
    /// Allows a person to request access to a session, or a higher role in
    /// it, and to withdraw that request. Needs only a bound identity.
    RequestSessionAccess,
    /// Allows a connection to start a GitHub sign-in and poll its status. A
    /// connection accepted without a credential may negotiate this capability
    /// before it is bound to a person; see the pre-login state described in
    /// `docs/protocol.md`.
    GitHubSignIn,
    /// Allows creating, probing, and driving sessions backed by an external
    /// Agent Client Protocol (ACP) harness such as Antigravity (`agy acp`).
    /// Clients and workers that do not negotiate this capability refuse ACP
    /// sessions rather than assuming native durability or policy semantics.
    AcpAgentSessions,
    /// Allows reading and gossiping the fleet roster, defaults, and device list.
    ReadFleet,
    /// Allows enrolling/retiring workers, enrolling/revoking devices, and
    /// changing fleet defaults or per-worker overrides.
    ManageFleet,
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(transparent)]
pub struct CapabilitySet(BTreeSet<Capability>);

impl CapabilitySet {
    pub fn new(capabilities: impl IntoIterator<Item = Capability>) -> Self {
        Self(capabilities.into_iter().collect())
    }

    pub fn contains(&self, capability: Capability) -> bool {
        self.0.contains(&capability)
    }

    pub fn intersection(&self, other: &Self) -> Self {
        Self(self.0.intersection(&other.0).copied().collect())
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// A fingerprint of the members, stable across builds that name them the
    /// same: FNV-1a over the capability names in set order.
    pub fn digest(&self) -> u64 {
        self.0
            .iter()
            .flat_map(|capability| format!("{capability:?};").into_bytes())
            .fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
                (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
            })
    }

    pub fn iter(&self) -> impl Iterator<Item = &Capability> {
        self.0.iter()
    }
}

impl FromIterator<Capability> for CapabilitySet {
    fn from_iter<T: IntoIterator<Item = Capability>>(iter: T) -> Self {
        Self::new(iter)
    }
}

#[cfg(test)]
mod tests {
    use super::{Capability, CapabilitySet};

    #[test]
    fn a_digest_follows_the_members_and_not_their_order() {
        let one = CapabilitySet::new([Capability::ReadAgentSession, Capability::ReadVcsStatus]);
        let same = CapabilitySet::new([Capability::ReadVcsStatus, Capability::ReadAgentSession]);
        assert_eq!(one.digest(), same.digest());
        assert_ne!(
            one.digest(),
            CapabilitySet::new([Capability::ReadVcsStatus]).digest()
        );
    }

    #[test]
    fn capability_sets_deduplicate_and_intersect_in_order() {
        let first = CapabilitySet::new([
            Capability::ReadAgentSession,
            Capability::ReadVcsStatus,
            Capability::ReadAgentSession,
        ]);
        let second = [Capability::ReadVcsStatus, Capability::StartAgentRun]
            .into_iter()
            .collect::<CapabilitySet>();

        assert!(first.contains(Capability::ReadAgentSession));
        assert!(!first.contains(Capability::StartAgentRun));
        assert_eq!(
            first
                .intersection(&second)
                .iter()
                .copied()
                .collect::<Vec<_>>(),
            vec![Capability::ReadVcsStatus]
        );
        assert!(CapabilitySet::default().is_empty());
        assert!(!first.is_empty());
        assert_eq!(
            serde_json::from_str::<CapabilitySet>("[\"read_agent_session\"]")
                .unwrap()
                .iter()
                .copied()
                .collect::<Vec<_>>(),
            vec![Capability::ReadAgentSession]
        );
    }

    #[test]
    fn github_sign_in_is_a_negotiable_capability() {
        let set = CapabilitySet::new([Capability::GitHubSignIn]);
        assert!(set.contains(Capability::GitHubSignIn));
        assert_eq!(
            serde_json::to_string(&Capability::GitHubSignIn).unwrap(),
            "\"git_hub_sign_in\""
        );
        assert_eq!(
            serde_json::from_str::<CapabilitySet>("[\"git_hub_sign_in\"]").unwrap(),
            set
        );
    }

    #[test]
    fn acp_agent_sessions_is_a_negotiable_capability() {
        let set = CapabilitySet::new([Capability::AcpAgentSessions]);
        assert!(set.contains(Capability::AcpAgentSessions));
        assert_eq!(
            serde_json::to_string(&Capability::AcpAgentSessions).unwrap(),
            "\"acp_agent_sessions\""
        );
        assert_eq!(
            serde_json::from_str::<CapabilitySet>("[\"acp_agent_sessions\"]").unwrap(),
            set
        );
    }
}
