use super::*;

impl InProcessConnection {
    pub(super) fn repository_dispatch(
        &self,
        request: ClientRequest,
        _request_id: RequestId,
    ) -> Result<ServerResponse> {
        match request {
            ClientRequest::Repository(RepositoryRequest::AttachSessionRepository {
                session_id,
                source,
                path,
                revision,
                reuse_local,
            }) => Ok(ServerResponse::Repository(
                RepositoryResponse::SessionRepositoryAttached(self.attach_session_repository(
                    session_id,
                    source,
                    path,
                    revision,
                    reuse_local,
                )?),
            )),
            ClientRequest::Repository(RepositoryRequest::SearchGitHubRepositories {
                query,
                ..
            }) => self.search_github_repositories(&query),
            ClientRequest::Repository(RepositoryRequest::ListClonedRepositories) => {
                self.list_cloned_repositories()
            }
            ClientRequest::Repository(RepositoryRequest::ListSessionSources { session_ids }) => {
                let readable = self.readable_sessions()?;
                let mut sources = Vec::new();
                for session_id in session_ids.into_iter().take(MAX_SESSION_SOURCES) {
                    if readable
                        .as_ref()
                        .is_some_and(|readable| !readable.contains(&session_id))
                    {
                        continue;
                    }
                    sources.push(loom_core::SessionSource {
                        session_id,
                        source: self.first_session_source(session_id)?,
                    });
                }
                Ok(ServerResponse::Repository(
                    RepositoryResponse::SessionSources { sources },
                ))
            }
            ClientRequest::Repository(RepositoryRequest::ListSessionRepositories {
                session_id,
            }) => {
                self.backend.sessions()?.get(session_id)?;
                Ok(ServerResponse::Repository(
                    RepositoryResponse::SessionRepositories {
                        repositories: self.listed_session_repositories(session_id)?,
                    },
                ))
            }
            ClientRequest::Repository(RepositoryRequest::DetachSessionRepository {
                session_id,
                repository_id,
            }) => {
                self.detach_session_repository(session_id, repository_id)?;
                Ok(ServerResponse::Repository(
                    RepositoryResponse::SessionRepositoryDetached,
                ))
            }
            ClientRequest::Repository(RepositoryRequest::GetSessionVcsStatus {
                session_id,
                repository_id,
            }) => Ok(ServerResponse::Repository(RepositoryResponse::VcsStatus(
                self.session_git(session_id, repository_id)?.status()?,
            ))),
            ClientRequest::Repository(RepositoryRequest::GetSessionVcsDiff {
                session_id,
                repository_id,
                path,
                staged,
            }) => {
                // The render bounds itself to whole hunks, so the payload is
                // the diff the client displays as sent: its patch parses, and
                // its hunks describe the lines that patch holds.
                let diff = self.session_git(session_id, repository_id)?.diff_limited(
                    path.as_deref(),
                    staged,
                    MAX_REVIEW_DIFF_BYTES,
                )?;
                Ok(ServerResponse::Repository(RepositoryResponse::VcsDiff(
                    diff,
                )))
            }
            ClientRequest::Repository(RepositoryRequest::GetSessionVcsBranches {
                session_id,
                repository_id,
            }) => Ok(ServerResponse::Repository(
                RepositoryResponse::VcsBranches {
                    branches: self.session_git(session_id, repository_id)?.branches()?,
                },
            )),
            ClientRequest::Repository(RepositoryRequest::GetSessionVcsConflicts {
                session_id,
                repository_id,
            }) => Ok(ServerResponse::Repository(
                RepositoryResponse::VcsConflicts {
                    paths: self.session_git(session_id, repository_id)?.conflicts()?,
                },
            )),
            _ => unreachable!("request was routed to the wrong dispatch domain"),
        }
    }
}

/// How many sessions one source read may name.
const MAX_SESSION_SOURCES: usize = 256;

impl InProcessConnection {
    /// The session's attached repositories, each with a source that can be
    /// attached again.
    fn listed_session_repositories(
        &self,
        session_id: AgentSessionId,
    ) -> Result<Vec<SessionRepository>> {
        let repositories = self
            .backend
            .session_repositories()?
            .get(&session_id)
            .map(|repositories| repositories.values().cloned().collect());
        let repositories: Vec<SessionRepository> = match repositories {
            Some(repositories) => repositories,
            None => self
                .backend
                .persisted_filesystem_record(session_id)?
                .map(|persisted| persisted.repositories.into_values().collect())
                .unwrap_or_default(),
        };
        // Every listed record carries a source that can be attached again,
        // which a record persisted with a display name does not.
        Ok(repositories
            .into_iter()
            .map(|mut repository| {
                repository.source = self.reported_repository_source(session_id, &repository);
                repository
            })
            .collect())
    }

    /// The first repository source of the session, else its first mounted
    /// folder; `None` when it has neither or does not exist.
    fn first_session_source(&self, session_id: AgentSessionId) -> Result<Option<String>> {
        if self.backend.sessions()?.get(session_id).is_err() {
            return Ok(None);
        }
        if let Some(repository) = self.listed_session_repositories(session_id)?.first() {
            return Ok(Some(repository.source.clone()));
        }
        Ok(self
            .session_mounted_directories(session_id)?
            .into_iter()
            .next()
            .map(|(_, source)| source.display().to_string()))
    }
}
