use super::*;

impl FilePersistence {
    /// Loads the indexed session catalog and its lifecycle sequence cursor.
    pub fn load_sessions(&self) -> Result<Option<SessionManagerState>> {
        if !self.path.exists() {
            return Ok(None);
        }
        let connection = self.connection()?;
        let next_sequence = connection
            .query_row(
                "SELECT next_sequence FROM session_store_meta WHERE singleton = 1",
                [],
                |row| row.get::<_, i64>(0),
            )
            .optional()
            .map_err(|error| {
                persistence_error(format!("could not read session catalog: {error}"), true)
            })?;
        let Some(next_sequence) = next_sequence else {
            return Ok(None);
        };
        let mut statement = connection
            .prepare(
                "SELECT id, workspace_id, name, goal, state, title_source, created_at, updated_at,
                        intended_model, intended_thinking
                 FROM sessions ORDER BY id",
            )
            .map_err(|error| {
                persistence_error(format!("could not prepare session catalog: {error}"), true)
            })?;
        let rows = statement
            .query_map([], |row| {
                Ok((
                    row.get::<_, Vec<u8>>(0)?,
                    row.get::<_, Vec<u8>>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, Option<String>>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, String>(5)?,
                    row.get::<_, i64>(6)?,
                    row.get::<_, i64>(7)?,
                    row.get::<_, Option<String>>(8)?,
                    row.get::<_, Option<String>>(9)?,
                ))
            })
            .map_err(|error| {
                persistence_error(format!("could not read session catalog: {error}"), true)
            })?;
        let mut sessions = BTreeMap::new();
        for row in rows {
            let (
                id,
                workspace_id,
                name,
                goal,
                state,
                title_source,
                created_at,
                updated_at,
                intended_model,
                intended_thinking,
            ) = row.map_err(|error| {
                persistence_error(format!("could not read session catalog: {error}"), true)
            })?;
            let id = AgentSessionId::from_uuid(decode_uuid(&id, "session id")?);
            let workspace_id = WorkspaceId::from_uuid(decode_uuid(&workspace_id, "workspace id")?);
            let snapshot = AgentSessionSnapshot {
                id,
                workspace_id,
                name,
                goal,
                state: parse_session_state(&state)?,
                created_at: decode_timestamp(created_at)?,
                updated_at: decode_timestamp(updated_at)?,
                title_source: parse_session_title_source(&title_source)?,
                intended_model,
                intended_thinking: intended_thinking
                    .as_deref()
                    .map(parse_thinking_level)
                    .transpose()?,
            };
            sessions.insert(id, snapshot);
        }
        Ok(Some(SessionManagerState {
            sessions,
            next_sequence: EventSequence::new(u64::try_from(next_sequence).map_err(|_| {
                LoomError::new(
                    ErrorCode::MalformedPayload,
                    "persisted session sequence is negative",
                    false,
                )
            })?),
        }))
    }

    /// Loads the small, typed workspace catalog.
    pub fn load_workspaces(&self) -> Result<Option<WorkspaceManagerState>> {
        if !self.path.exists() {
            return Ok(None);
        }
        let connection = self.connection()?;
        let mut statement = connection
            .prepare("SELECT id, name, created_at, updated_at FROM workspaces ORDER BY id")
            .map_err(|error| {
                persistence_error(
                    format!("could not prepare workspace catalog: {error}"),
                    true,
                )
            })?;
        let rows = statement
            .query_map([], |row| {
                Ok((
                    row.get::<_, Vec<u8>>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, i64>(3)?,
                ))
            })
            .map_err(|error| {
                persistence_error(format!("could not read workspace catalog: {error}"), true)
            })?;
        let mut workspaces = BTreeMap::new();
        for row in rows {
            let (id, name, created_at, updated_at) = row.map_err(|error| {
                persistence_error(format!("could not read workspace catalog: {error}"), true)
            })?;
            let id = WorkspaceId::from_uuid(decode_uuid(&id, "workspace id")?);
            let workspace = WorkspaceRecord {
                id,
                name,
                created_at: decode_timestamp(created_at)?,
                updated_at: decode_timestamp(updated_at)?,
            };
            workspaces.insert(id, workspace);
        }
        Ok(Some(WorkspaceManagerState { workspaces }))
    }

    /// Loads policy and auto-approval settings by session key, plus the
    /// worker-wide archive-retention policy.
    pub fn load_session_settings(&self) -> Result<DurableSessionSettings> {
        if !self.path.exists() {
            return Ok(DurableSessionSettings::default());
        }
        let archive_retention = self.load_archive_retention_policy()?.unwrap_or_default();
        let connection = self.connection()?;
        let mut statement = connection
            .prepare(
                "SELECT session_id, policy_read, policy_write, policy_command, policy_network,
                             policy_destructive, auto_approve_actions
                      FROM session_settings ORDER BY session_id",
            )
            .map_err(|error| {
                persistence_error(format!("could not prepare session settings: {error}"), true)
            })?;
        let rows = statement
            .query_map([], |row| {
                Ok((
                    row.get::<_, Vec<u8>>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, String>(5)?,
                    row.get::<_, i64>(6)?,
                ))
            })
            .map_err(|error| {
                persistence_error(format!("could not read session settings: {error}"), true)
            })?;
        let mut settings = DurableSessionSettings::default();
        for row in rows {
            let (id, read, write, command, network, destructive, auto_approve) =
                row.map_err(|error| {
                    persistence_error(format!("could not read session settings: {error}"), true)
                })?;
            let id = AgentSessionId::from_uuid(decode_uuid(&id, "session id")?);
            let policy = ApprovalPolicy {
                read: decode_policy_decision(&read, "read")?,
                write: decode_policy_decision(&write, "write")?,
                command: decode_policy_decision(&command, "command")?,
                network: decode_policy_decision(&network, "network")?,
                destructive: decode_policy_decision(&destructive, "destructive")?,
            };
            let auto_approve = match auto_approve {
                0 => false,
                1 => true,
                _ => {
                    return Err(LoomError::new(
                        ErrorCode::MalformedPayload,
                        "persisted auto-approval flag is invalid",
                        false,
                    ));
                }
            };
            settings.approval_policies.insert(id, policy);
            settings.auto_approve_actions.insert(id, auto_approve);
        }
        settings.archive_retention = archive_retention;
        Ok(settings)
    }

    /// Loads known participants and every session grant.
    pub fn load_session_access(
        &self,
    ) -> Result<(BTreeMap<ParticipantId, String>, Vec<SessionGrant>)> {
        if !self.path.exists() {
            return Ok((BTreeMap::new(), Vec::new()));
        }
        let connection = self.connection()?;
        let read_error = |error: rusqlite::Error| {
            persistence_error(format!("could not read session access: {error}"), true)
        };
        let mut participants = BTreeMap::new();
        {
            let mut statement = connection
                .prepare("SELECT participant_id, display_name FROM participants")
                .map_err(read_error)?;
            let rows = statement
                .query_map([], |row| {
                    Ok((row.get::<_, Vec<u8>>(0)?, row.get::<_, String>(1)?))
                })
                .map_err(read_error)?;
            for row in rows {
                let (id, name) = row.map_err(read_error)?;
                participants.insert(
                    ParticipantId::from_uuid(decode_uuid(&id, "participant id")?),
                    name,
                );
            }
        }
        let mut grants = Vec::new();
        let mut statement = connection
            .prepare(
                "SELECT session_id, participant_id, role, granted_by, granted_at, updated_at
                 FROM session_grants ORDER BY session_id, participant_id",
            )
            .map_err(read_error)?;
        let rows = statement
            .query_map([], |row| {
                Ok((
                    row.get::<_, Vec<u8>>(0)?,
                    row.get::<_, Vec<u8>>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, Option<Vec<u8>>>(3)?,
                    row.get::<_, i64>(4)?,
                    row.get::<_, i64>(5)?,
                ))
            })
            .map_err(read_error)?;
        for row in rows {
            let (session_id, participant_id, role, granted_by, granted_at, updated_at) =
                row.map_err(read_error)?;
            let role = SessionRole::parse(&role).ok_or_else(|| {
                LoomError::new(
                    ErrorCode::MalformedPayload,
                    format!("persisted session role '{role}' is invalid"),
                    false,
                )
            })?;
            grants.push(SessionGrant {
                session_id: AgentSessionId::from_uuid(decode_uuid(&session_id, "session id")?),
                participant_id: ParticipantId::from_uuid(decode_uuid(
                    &participant_id,
                    "participant id",
                )?),
                role,
                granted_by: granted_by
                    .map(|id| decode_uuid(&id, "grantor id").map(ParticipantId::from_uuid))
                    .transpose()?,
                granted_at: decode_timestamp(granted_at)?,
                updated_at: decode_timestamp(updated_at)?,
            });
        }
        Ok((participants, grants))
    }

    /// Loads every pending session access request.
    pub fn load_access_requests(&self) -> Result<Vec<SessionAccessRequest>> {
        if !self.path.exists() {
            return Ok(Vec::new());
        }
        let connection = self.connection()?;
        let read_error = |error: rusqlite::Error| {
            persistence_error(format!("could not read access requests: {error}"), true)
        };
        let mut statement = connection
            .prepare(
                "SELECT request.request_id, request.session_id, request.participant_id,
                        participant.display_name, request.requested_role, request.note,
                        request.created_at
                 FROM session_access_requests request
                 JOIN participants participant
                   ON participant.participant_id = request.participant_id
                 ORDER BY request.created_at, request.request_id",
            )
            .map_err(read_error)?;
        let rows = statement
            .query_map([], |row| {
                Ok((
                    row.get::<_, Vec<u8>>(0)?,
                    row.get::<_, Vec<u8>>(1)?,
                    row.get::<_, Vec<u8>>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, Option<String>>(5)?,
                    row.get::<_, i64>(6)?,
                ))
            })
            .map_err(read_error)?;
        let mut requests = Vec::new();
        for row in rows {
            let (id, session_id, participant_id, display_name, role, note, created_at) =
                row.map_err(read_error)?;
            let requested_role = SessionRole::parse(&role).ok_or_else(|| {
                LoomError::new(
                    ErrorCode::MalformedPayload,
                    format!("persisted requested role '{role}' is invalid"),
                    false,
                )
            })?;
            requests.push(SessionAccessRequest {
                id: loom_core::AccessRequestId::from_uuid(decode_uuid(&id, "access request id")?),
                session_id: AgentSessionId::from_uuid(decode_uuid(&session_id, "session id")?),
                participant: loom_core::ParticipantIdentity {
                    id: ParticipantId::from_uuid(decode_uuid(&participant_id, "participant id")?),
                    display_name,
                },
                requested_role,
                note,
                created_at: decode_timestamp(created_at)?,
            });
        }
        Ok(requests)
    }

    /// Loads the accepted-action count of every run that has one.
    pub fn load_run_action_sequences(&self) -> Result<BTreeMap<RunId, u64>> {
        if !self.path.exists() {
            return Ok(BTreeMap::new());
        }
        let connection = self.connection()?;
        let read_error = |error: rusqlite::Error| {
            persistence_error(
                format!("could not read run action sequences: {error}"),
                true,
            )
        };
        let mut statement = connection
            .prepare("SELECT run_id, action_sequence FROM run_action_sequences")
            .map_err(read_error)?;
        let rows = statement
            .query_map([], |row| {
                Ok((row.get::<_, Vec<u8>>(0)?, row.get::<_, i64>(1)?))
            })
            .map_err(read_error)?;
        let mut sequences = BTreeMap::new();
        for row in rows {
            let (run_id, sequence) = row.map_err(read_error)?;
            sequences.insert(
                RunId::from_uuid(decode_uuid(&run_id, "run id")?),
                u64::try_from(sequence).unwrap_or_default(),
            );
        }
        Ok(sequences)
    }

    /// Loads the singleton archive-retention policy this worker applies, or
    /// `None` when the database never stored one.
    ///
    /// An absent durable database also reports `None`, which means retention is
    /// disabled.
    pub fn load_archive_retention_policy(&self) -> Result<Option<DurableArchiveRetentionPolicy>> {
        if !self.path.exists() {
            return Ok(None);
        }
        let connection = self.connection()?;
        let row = connection
            .query_row(
                "SELECT retention_ms, force_discard_worktrees, sub_agent_retention_ms
                 FROM archive_retention_policy WHERE singleton = 1",
                [],
                |row| {
                    Ok((
                        row.get::<_, Option<i64>>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, Option<i64>>(2)?,
                    ))
                },
            )
            .optional()
            .map_err(|error| {
                persistence_error(
                    format!("could not read the archive retention policy: {error}"),
                    true,
                )
            })?;
        let Some((retention_ms, force_discard_worktrees, sub_agent_retention_ms)) = row else {
            return Ok(None);
        };
        let sub_agent_retention_ms = sub_agent_retention_ms
            .map(|value| {
                u64::try_from(value).map_err(|_| {
                    LoomError::new(
                        ErrorCode::MalformedPayload,
                        "persisted sub-agent retention window is negative",
                        false,
                    )
                })
            })
            .transpose()?
            .filter(|value| *value > 0);
        let retention_ms = retention_ms
            .map(|retention_ms| {
                u64::try_from(retention_ms).map_err(|_| {
                    LoomError::new(
                        ErrorCode::MalformedPayload,
                        "persisted archive retention window is negative",
                        false,
                    )
                })
            })
            .transpose()?
            .filter(|retention_ms| *retention_ms > 0);
        let force_discard_worktrees = match force_discard_worktrees {
            0 => false,
            1 => true,
            _ => {
                return Err(LoomError::new(
                    ErrorCode::MalformedPayload,
                    "persisted archive retention force-discard flag is invalid",
                    false,
                ));
            }
        };
        Ok(Some(DurableArchiveRetentionPolicy {
            retention_ms,
            force_discard_worktrees,
            sub_agent_retention_ms,
        }))
    }

    /// Loads bounded workspace configuration records by workspace key.
    pub fn load_workspace_configs(&self) -> Result<BTreeMap<WorkspaceId, WorkspaceConfig>> {
        if !self.path.exists() {
            return Ok(BTreeMap::new());
        }
        let connection = self.connection()?;
        let mut statement = connection
            .prepare("SELECT workspace_id, revision, config FROM workspace_configs ORDER BY workspace_id")
            .map_err(|error| {
                persistence_error(format!("could not prepare workspace configs: {error}"), true)
            })?;
        let rows = statement
            .query_map([], |row| {
                Ok((
                    row.get::<_, Vec<u8>>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })
            .map_err(|error| {
                persistence_error(format!("could not read workspace configs: {error}"), true)
            })?;
        let mut configs = BTreeMap::new();
        for row in rows {
            let (id, revision, config) = row.map_err(|error| {
                persistence_error(format!("could not read workspace configs: {error}"), true)
            })?;
            let id = WorkspaceId::from_uuid(decode_uuid(&id, "workspace id")?);
            let revision = u64::try_from(revision).map_err(|_| {
                LoomError::new(
                    ErrorCode::MalformedPayload,
                    "persisted workspace configuration revision is negative",
                    false,
                )
            })?;
            let config: WorkspaceConfig = serde_json::from_str(&config).map_err(|error| {
                LoomError::new(
                    ErrorCode::MalformedPayload,
                    format!("persisted workspace configuration is malformed: {error}"),
                    false,
                )
            })?;
            if config.revision != revision {
                return Err(LoomError::new(
                    ErrorCode::MalformedPayload,
                    "workspace configuration revision does not match its index",
                    false,
                ));
            }
            configs.insert(id, config);
        }
        Ok(configs)
    }

    pub fn load_provider_configs(&self) -> Result<Vec<ProviderConfig>> {
        if !self.path.exists() {
            return Ok(Vec::new());
        }
        let connection = self.connection()?;
        let mut statement = connection
            .prepare("SELECT provider_id, config FROM provider_configs ORDER BY provider_id")
            .map_err(|error| {
                persistence_error(format!("could not prepare provider configs: {error}"), true)
            })?;
        let rows = statement
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .map_err(|error| {
                persistence_error(format!("could not read provider configs: {error}"), true)
            })?;
        let mut configs = Vec::new();
        for row in rows {
            let (provider_id, config) = row.map_err(|error| {
                persistence_error(format!("could not read provider configs: {error}"), true)
            })?;
            let config: ProviderConfig = serde_json::from_str(&config).map_err(|error| {
                LoomError::new(
                    ErrorCode::MalformedPayload,
                    format!("persisted provider configuration is malformed: {error}"),
                    false,
                )
            })?;
            if config.id.as_str() != provider_id {
                return Err(LoomError::new(
                    ErrorCode::MalformedPayload,
                    "provider configuration id does not match its index",
                    false,
                ));
            }
            configs.push(config);
        }
        Ok(configs)
    }

    pub fn load_provider_health(&self) -> Result<BTreeMap<ProviderId, ProviderHealth>> {
        self.load_provider_json_rows("provider_health", "health", "provider health")
    }

    pub fn load_provider_usage_limits(&self) -> Result<BTreeMap<ProviderId, UsageLimits>> {
        self.load_provider_json_rows("provider_usage_limits", "limits", "provider usage limits")
    }

    /// Reads one JSON value per provider from `table`.
    fn load_provider_json_rows<T: DeserializeOwned>(
        &self,
        table: &str,
        value_column: &str,
        label: &str,
    ) -> Result<BTreeMap<ProviderId, T>> {
        if !self.path.exists() {
            return Ok(BTreeMap::new());
        }
        let connection = self.connection()?;
        let mut statement = connection
            .prepare(&format!(
                "SELECT provider_id, {value_column} FROM {table} ORDER BY provider_id"
            ))
            .map_err(|error| {
                persistence_error(format!("could not prepare {label}: {error}"), true)
            })?;
        let rows = statement
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .map_err(|error| persistence_error(format!("could not read {label}: {error}"), true))?;
        let mut values = BTreeMap::new();
        for row in rows {
            let (provider_id, value) = row.map_err(|error| {
                persistence_error(format!("could not read {label}: {error}"), true)
            })?;
            let value = serde_json::from_str(&value).map_err(|error| {
                LoomError::new(
                    ErrorCode::MalformedPayload,
                    format!("persisted {label} is malformed: {error}"),
                    false,
                )
            })?;
            values.insert(ProviderId::new(provider_id), value);
        }
        Ok(values)
    }

    pub fn load_provider_usage(&self) -> Result<UsageLedger> {
        if !self.path.exists() {
            return Ok(UsageLedger::default());
        }
        let connection = self.connection()?;
        let mut statement = connection
            .prepare(
                "SELECT provider_id, model_id, requests, input_tokens, output_tokens,
                        cached_input_tokens, cost_micros
                 FROM provider_usage_totals ORDER BY provider_id, model_id",
            )
            .map_err(|error| {
                persistence_error(
                    format!("could not prepare provider usage totals: {error}"),
                    true,
                )
            })?;
        let rows = statement
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, i64>(3)?,
                    row.get::<_, i64>(4)?,
                    row.get::<_, i64>(5)?,
                    row.get::<_, i64>(6)?,
                ))
            })
            .map_err(|error| {
                persistence_error(
                    format!("could not read provider usage totals: {error}"),
                    true,
                )
            })?;
        let mut ledger = UsageLedger::default();
        for row in rows {
            let (provider_id, model_id, requests, input, output, cached, cost) =
                row.map_err(|error| {
                    persistence_error(
                        format!("could not read provider usage totals: {error}"),
                        true,
                    )
                })?;
            ledger.aggregates.insert(
                ProviderUsageKey {
                    provider: ProviderId::new(provider_id),
                    model: ModelId::new(model_id),
                },
                ProviderUsageSummary {
                    requests: decode_counter(requests, "provider request count")?,
                    input_tokens: decode_counter(input, "provider input token count")?,
                    output_tokens: decode_counter(output, "provider output token count")?,
                    cached_input_tokens: decode_counter(cached, "cached input token count")?,
                    cost_micros: decode_counter(cost, "provider usage cost")?,
                },
            );
        }
        Ok(ledger)
    }

    pub fn load_idempotency_records(
        &self,
    ) -> Result<BTreeMap<RequestId, DurableIdempotencyRecord>> {
        if !self.path.exists() {
            return Ok(BTreeMap::new());
        }
        let connection = self.connection()?;
        let mut statement = connection
            .prepare(
                "SELECT request_id, created_at, expires_at, request_hash, request, response
                 FROM idempotency_records ORDER BY created_at, request_id",
            )
            .map_err(|error| {
                persistence_error(
                    format!("could not prepare idempotency records: {error}"),
                    true,
                )
            })?;
        let rows = statement
            .query_map([], |row| {
                Ok((
                    row.get::<_, Vec<u8>>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, Option<i64>>(2)?,
                    row.get::<_, Vec<u8>>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, String>(5)?,
                ))
            })
            .map_err(|error| {
                persistence_error(format!("could not read idempotency records: {error}"), true)
            })?;
        let mut records = BTreeMap::new();
        for row in rows {
            let (id, created_at, expires_at, request_hash, request, response) =
                row.map_err(|error| {
                    persistence_error(format!("could not read idempotency records: {error}"), true)
                })?;
            let id = RequestId::from_uuid(decode_uuid(&id, "request id")?);
            let actual_hash = Sha256::digest(request.as_bytes());
            if actual_hash.as_slice() != request_hash {
                return Err(LoomError::new(
                    ErrorCode::MalformedPayload,
                    "persisted idempotency request failed its hash check",
                    false,
                ));
            }
            let request = serde_json::from_str(&request).map_err(|error| {
                LoomError::new(
                    ErrorCode::MalformedPayload,
                    format!("persisted idempotency request is malformed: {error}"),
                    false,
                )
            })?;
            let response = serde_json::from_str(&response).map_err(|error| {
                LoomError::new(
                    ErrorCode::MalformedPayload,
                    format!("persisted idempotency response is malformed: {error}"),
                    false,
                )
            })?;
            records.insert(
                id,
                DurableIdempotencyRecord {
                    created_at: decode_timestamp(created_at)?,
                    expires_at: expires_at.map(decode_timestamp).transpose()?,
                    request,
                    response,
                },
            );
        }
        Ok(records)
    }

    /// Removes response-cache rows whose explicit retry horizon has ended.
    pub fn prune_expired_idempotency_records(&self, now: Timestamp) -> Result<usize> {
        let connection = self.connection_for_write()?;
        connection
            .execute(
                "DELETE FROM idempotency_records
                 WHERE expires_at IS NOT NULL AND expires_at <= ?1",
                [encode_timestamp(now)?],
            )
            .map_err(|error| {
                persistence_error(
                    format!("could not prune expired idempotency records: {error}"),
                    true,
                )
            })
    }

    /// Loads every stored person sign-in credential, oldest first.
    pub fn load_person_tokens(&self) -> Result<Vec<StoredPersonToken>> {
        if !self.path.exists() {
            return Ok(Vec::new());
        }
        let connection = self.connection()?;
        let read_error = |error: rusqlite::Error| {
            persistence_error(format!("could not read person tokens: {error}"), true)
        };
        let mut statement = connection
            .prepare(
                "SELECT token_id, digest, participant_id, created_at FROM person_tokens
                 ORDER BY participant_id, created_at, token_id",
            )
            .map_err(read_error)?;
        let rows = statement
            .query_map([], |row| {
                Ok((
                    row.get::<_, Vec<u8>>(0)?,
                    row.get::<_, Vec<u8>>(1)?,
                    row.get::<_, Vec<u8>>(2)?,
                    row.get::<_, i64>(3)?,
                ))
            })
            .map_err(read_error)?;
        let mut tokens = Vec::new();
        for row in rows {
            let (token_id, digest, participant_id, created_at) = row.map_err(read_error)?;
            tokens.push(StoredPersonToken {
                token_id: decode_fixed_bytes(&token_id, "person token id")?,
                digest: decode_fixed_bytes(&digest, "person token digest")?,
                participant_id: ParticipantId::from_uuid(decode_uuid(
                    &participant_id,
                    "participant id",
                )?),
                created_at: decode_timestamp(created_at)?,
            });
        }
        Ok(tokens)
    }

    /// Stores one person credential, replacing the row with the same token id.
    pub fn save_person_token(&self, token: &StoredPersonToken) -> Result<()> {
        let connection = self.connection_for_write()?;
        connection
            .execute(
                "INSERT INTO person_tokens(token_id, digest, participant_id, created_at)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(token_id) DO UPDATE SET
                    digest=excluded.digest,
                    participant_id=excluded.participant_id,
                    created_at=excluded.created_at
                 WHERE person_tokens.digest IS NOT excluded.digest
                    OR person_tokens.participant_id IS NOT excluded.participant_id
                    OR person_tokens.created_at IS NOT excluded.created_at",
                params![
                    token.token_id.as_slice(),
                    token.digest.as_slice(),
                    token.participant_id.as_uuid().as_bytes().as_slice(),
                    encode_timestamp(token.created_at)?,
                ],
            )
            .map_err(|error| {
                persistence_error(format!("could not save person token: {error}"), true)
            })?;
        Ok(())
    }

    /// Removes the person credential with `token_id`, reporting whether one was
    /// stored.
    pub fn delete_person_token(&self, token_id: [u8; 16]) -> Result<bool> {
        let connection = self.connection_for_write()?;
        let removed = connection
            .execute(
                "DELETE FROM person_tokens WHERE token_id = ?1",
                [token_id.as_slice()],
            )
            .map_err(|error| {
                persistence_error(format!("could not delete person token: {error}"), true)
            })?;
        Ok(removed > 0)
    }
}
pub(crate) fn save_session_rows(
    transaction: &Transaction<'_>,
    state: &SessionManagerState,
) -> Result<()> {
    let next_sequence = i64::try_from(state.next_sequence.value()).map_err(|_| {
        LoomError::new(
            ErrorCode::Persistence,
            "session lifecycle sequence exceeds SQLite's integer range",
            false,
        )
    })?;
    transaction
        .execute(
            "INSERT INTO session_store_meta(singleton, next_sequence) VALUES (1, ?1)
             ON CONFLICT(singleton) DO UPDATE SET next_sequence=excluded.next_sequence
             WHERE session_store_meta.next_sequence IS NOT excluded.next_sequence",
            [next_sequence],
        )
        .map_err(|error| {
            persistence_error(format!("could not save session sequence: {error}"), true)
        })?;
    transaction
        .execute_batch(
            "CREATE TEMP TABLE IF NOT EXISTS _loom_wanted_sessions (
                id BLOB PRIMARY KEY NOT NULL
             ) WITHOUT ROWID, STRICT;
             DELETE FROM _loom_wanted_sessions;",
        )
        .map_err(|error| {
            persistence_error(format!("could not stage session catalog: {error}"), true)
        })?;
    for (id, session) in &state.sessions {
        if *id != session.id {
            return Err(LoomError::new(
                ErrorCode::MalformedPayload,
                "session key does not match its snapshot id",
                false,
            ));
        }
        let id = session.id.as_uuid().as_bytes();
        let workspace_id = session.workspace_id.as_uuid().as_bytes();
        transaction
            .execute(
                "INSERT INTO _loom_wanted_sessions(id) VALUES (?1)",
                [id.as_slice()],
            )
            .map_err(|error| {
                persistence_error(format!("could not stage session catalog: {error}"), true)
            })?;
        transaction
            .execute(
                "INSERT INTO sessions(
                     id, workspace_id, name, goal, state, title_source, created_at, updated_at,
                     intended_model, intended_thinking
                 )
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
                 ON CONFLICT(id) DO UPDATE SET
                    workspace_id=excluded.workspace_id,
                    name=excluded.name,
                    goal=excluded.goal,
                    state=excluded.state,
                    title_source=excluded.title_source,
                    created_at=excluded.created_at,
                    updated_at=excluded.updated_at,
                    intended_model=excluded.intended_model,
                    intended_thinking=excluded.intended_thinking
                 WHERE sessions.workspace_id IS NOT excluded.workspace_id
                    OR sessions.name IS NOT excluded.name
                    OR sessions.goal IS NOT excluded.goal
                    OR sessions.state IS NOT excluded.state
                    OR sessions.title_source IS NOT excluded.title_source
                    OR sessions.created_at IS NOT excluded.created_at
                    OR sessions.updated_at IS NOT excluded.updated_at
                    OR sessions.intended_model IS NOT excluded.intended_model
                    OR sessions.intended_thinking IS NOT excluded.intended_thinking",
                params![
                    id.as_slice(),
                    workspace_id.as_slice(),
                    session.name,
                    session.goal,
                    session_state_name(session.state),
                    session_title_source_name(session.title_source),
                    encode_timestamp(session.created_at)?,
                    encode_timestamp(session.updated_at)?,
                    session.intended_model,
                    session.intended_thinking.map(thinking_level_name),
                ],
            )
            .map_err(|error| {
                persistence_error(
                    format!("could not save session {}: {error}", session.id),
                    true,
                )
            })?;
        transaction
            .execute(
                "INSERT OR IGNORE INTO sessions_hierarchy
                    (project_id, session_id, parent_session_id, depth)
                 VALUES (?1, ?1, NULL, 1)",
                [id.as_slice()],
            )
            .map_err(|error| {
                persistence_error(
                    format!(
                        "could not initialize project root for session {}: {error}",
                        session.id
                    ),
                    true,
                )
            })?;
    }
    transaction
        .execute(
            "DELETE FROM sessions
             WHERE NOT EXISTS (
                SELECT 1 FROM _loom_wanted_sessions wanted WHERE wanted.id=sessions.id
             )",
            [],
        )
        .map_err(|error| {
            persistence_error(format!("could not prune session catalog: {error}"), true)
        })?;
    Ok(())
}

impl FilePersistence {
    /// Permanently removes the given sessions and all of their stored rows.
    ///
    /// The removal is one write transaction, so no caller ever observes a
    /// partially deleted session, and the content queued by the cascade
    /// triggers is collected in the same commit. Returns the number of deleted
    /// `sessions` rows.
    pub fn delete_sessions(&self, session_ids: &BTreeSet<AgentSessionId>) -> Result<usize> {
        if session_ids.is_empty() {
            return Ok(0);
        }
        let connection = self.connection_for_write()?;
        let transaction = connection.unchecked_transaction().map_err(|error| {
            persistence_error(
                format!("could not begin agent session deletion: {error}"),
                true,
            )
        })?;
        let deleted = delete_session_rows(&transaction, session_ids)?;
        collect_unused_content(&transaction, MAX_MANUAL_CONTENT_GC_CANDIDATES)?;
        transaction.commit().map_err(|error| {
            persistence_error(
                format!("could not commit agent session deletion: {error}"),
                true,
            )
        })?;
        Ok(deleted)
    }
}

/// Permanently deletes the given sessions and every row the `sessions` cascade
/// cannot reach on its own.
///
/// Rows protected by `ON DELETE RESTRICT` foreign keys are removed first, in
/// dependency order, so the cascade that deletes the `sessions` rows can never
/// abort because a message, a dependency edge, or a feed row still points at a
/// deleted session. All work happens in the caller's transaction.
///
/// Returns the number of deleted `sessions` rows.
pub(crate) fn delete_session_rows(
    transaction: &Transaction<'_>,
    session_ids: &BTreeSet<AgentSessionId>,
) -> Result<usize> {
    transaction
        .execute_batch(
            "CREATE TEMP TABLE IF NOT EXISTS _loom_deleted_sessions (
                id BLOB PRIMARY KEY NOT NULL
             ) WITHOUT ROWID, STRICT;
             CREATE TEMP TABLE IF NOT EXISTS _loom_deleted_tasks (
                task_id BLOB PRIMARY KEY NOT NULL
             ) WITHOUT ROWID, STRICT;
             CREATE TEMP TABLE IF NOT EXISTS _loom_deleted_workspace_feed (
                sequence INTEGER PRIMARY KEY
             ) WITHOUT ROWID, STRICT;
             DELETE FROM _loom_deleted_sessions;
             DELETE FROM _loom_deleted_tasks;
             DELETE FROM _loom_deleted_workspace_feed;",
        )
        .map_err(|error| {
            persistence_error(
                format!("could not stage deleted agent sessions: {error}"),
                true,
            )
        })?;
    for session_id in session_ids {
        transaction
            .execute(
                "INSERT INTO _loom_deleted_sessions(id) VALUES (?1)",
                [session_id.as_uuid().as_bytes().as_slice()],
            )
            .map_err(|error| {
                persistence_error(
                    format!("could not stage deleted agent sessions: {error}"),
                    true,
                )
            })?;
    }
    // A delegated task belongs to a session through its project, its requester,
    // or its target, so any of those pulls the task into the deletion.
    transaction
        .execute(
            "INSERT INTO _loom_deleted_tasks(task_id)
             SELECT task_id FROM delegated_tasks
             WHERE target_session_id IN (SELECT id FROM _loom_deleted_sessions)
                OR requester_session_id IN (SELECT id FROM _loom_deleted_sessions)
                OR project_id IN (SELECT id FROM _loom_deleted_sessions)",
            [],
        )
        .map_err(|error| {
            persistence_error(
                format!("could not stage deleted delegated tasks: {error}"),
                true,
            )
        })?;
    // `project_agent_messages.task_id` is `ON DELETE RESTRICT`, so a message that
    // only references a deleted task must go before the delegated task cascade.
    transaction
        .execute(
            "DELETE FROM project_agent_messages
             WHERE project_id IN (SELECT id FROM _loom_deleted_sessions)
                OR sender_session_id IN (SELECT id FROM _loom_deleted_sessions)
                OR target_session_id IN (SELECT id FROM _loom_deleted_sessions)
                OR task_id IN (SELECT task_id FROM _loom_deleted_tasks)",
            [],
        )
        .map_err(|error| {
            persistence_error(format!("could not delete agent messages: {error}"), true)
        })?;
    // `delegated_task_dependencies.dependency_task_id` is `ON DELETE RESTRICT`, so
    // an edge survives the cascade only while both of its tasks do. Log the edges
    // whose owning task outlives the dependency before removing them, because a
    // dependency may point at a task from another project.
    let surviving_dependencies = {
        let mut statement = transaction
            .prepare(
                "SELECT dependency.task_id, dependency.dependency_task_id
                 FROM delegated_task_dependencies AS dependency
                 WHERE dependency.dependency_task_id IN (SELECT task_id FROM _loom_deleted_tasks)
                   AND dependency.task_id NOT IN (SELECT task_id FROM _loom_deleted_tasks)",
            )
            .map_err(|error| {
                persistence_error(
                    format!("could not inspect delegated task dependencies: {error}"),
                    true,
                )
            })?;
        let rows = statement
            .query_map([], |row| {
                Ok((row.get::<_, Vec<u8>>(0)?, row.get::<_, Vec<u8>>(1)?))
            })
            .map_err(|error| {
                persistence_error(
                    format!("could not inspect delegated task dependencies: {error}"),
                    true,
                )
            })?;
        rows.collect::<std::result::Result<Vec<_>, _>>()
            .map_err(|error| {
                persistence_error(
                    format!("could not inspect delegated task dependencies: {error}"),
                    true,
                )
            })?
    };
    for (owner, dependency) in surviving_dependencies {
        let owner = TaskId::from_uuid(decode_uuid(&owner, "delegated task id")?);
        let dependency =
            TaskId::from_uuid(decode_uuid(&dependency, "delegated task dependency id")?);
        log::debug!(
            "removing delegated task dependency edge {owner} -> {dependency} because \
             {dependency} belongs to a deleted agent session while {owner} survives"
        );
    }
    transaction
        .execute(
            "DELETE FROM delegated_task_dependencies
             WHERE task_id IN (SELECT task_id FROM _loom_deleted_tasks)
                OR dependency_task_id IN (SELECT task_id FROM _loom_deleted_tasks)",
            [],
        )
        .map_err(|error| {
            persistence_error(
                format!("could not delete delegated task dependencies: {error}"),
                true,
            )
        })?;
    transaction
        .execute(
            "DELETE FROM feed_events
             WHERE session_id IN (SELECT id FROM _loom_deleted_sessions)",
            [],
        )
        .map_err(|error| {
            persistence_error(
                format!("could not delete session feed events: {error}"),
                true,
            )
        })?;
    transaction
        .execute(
            "DELETE FROM feed_session_meta
             WHERE session_id IN (SELECT id FROM _loom_deleted_sessions)",
            [],
        )
        .map_err(|error| {
            persistence_error(
                format!("could not delete session feed cursors: {error}"),
                true,
            )
        })?;
    delete_workspace_feed_rows_for_sessions(transaction, session_ids)?;
    // `session_settings` keys sessions without a foreign key to `sessions`, so
    // the cascade cannot remove the deleted sessions' policy rows.
    transaction
        .execute(
            "DELETE FROM session_settings
             WHERE session_id IN (SELECT id FROM _loom_deleted_sessions)",
            [],
        )
        .map_err(|error| {
            persistence_error(format!("could not delete session settings: {error}"), true)
        })?;
    // Foreign keys are enabled, so this cascades to runs, run messages,
    // activities, tool calls, checkpoints, filesystem records, hierarchy rows,
    // delegated tasks, project worktrees, message sequences, cancellation
    // cascades, and manager waits.
    transaction
        .execute(
            "DELETE FROM sessions WHERE id IN (SELECT id FROM _loom_deleted_sessions)",
            [],
        )
        .map_err(|error| {
            persistence_error(format!("could not delete agent sessions: {error}"), true)
        })
}

/// Deletes the workspace feed rows that were produced by the deleted sessions.
///
/// Those rows carry no session foreign key, so the affected workspaces have to
/// be scanned and their payloads decoded. The scan is bounded in batches to keep
/// the transaction's memory use independent of the retained feed size.
fn delete_workspace_feed_rows_for_sessions(
    transaction: &Transaction<'_>,
    session_ids: &BTreeSet<AgentSessionId>,
) -> Result<()> {
    const WORKSPACE_FEED_SCAN_BATCH: usize = 512;
    let mut cursor = 0_i64;
    loop {
        let batch = {
            let mut statement = transaction
                .prepare(
                    "SELECT sequence, payload_codec, payload FROM workspace_feed_events
                     WHERE workspace_id IN (
                        SELECT DISTINCT workspace_id FROM sessions
                        WHERE id IN (SELECT id FROM _loom_deleted_sessions)
                     ) AND sequence > ?1
                     ORDER BY sequence LIMIT ?2",
                )
                .map_err(|error| {
                    persistence_error(
                        format!("could not inspect workspace feed events: {error}"),
                        true,
                    )
                })?;
            let rows = statement
                .query_map(params![cursor, WORKSPACE_FEED_SCAN_BATCH as i64], |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, Vec<u8>>(2)?,
                    ))
                })
                .map_err(|error| {
                    persistence_error(
                        format!("could not inspect workspace feed events: {error}"),
                        true,
                    )
                })?;
            rows.collect::<std::result::Result<Vec<_>, _>>()
                .map_err(|error| {
                    persistence_error(
                        format!("could not inspect workspace feed events: {error}"),
                        true,
                    )
                })?
        };
        if batch.is_empty() {
            return Ok(());
        }
        let scanned = batch.len();
        transaction
            .execute("DELETE FROM _loom_deleted_workspace_feed", [])
            .map_err(|error| {
                persistence_error(
                    format!("could not stage deleted workspace feed events: {error}"),
                    true,
                )
            })?;
        for (sequence, payload_codec, payload) in batch {
            cursor = sequence;
            let decoded = decode_feed_payload(payload_codec, payload)?;
            let event: WorkspaceFeedEvent = serde_json::from_slice(&decoded).map_err(|error| {
                LoomError::new(
                    ErrorCode::MalformedPayload,
                    format!("persisted workspace event is malformed: {error}"),
                    false,
                )
            })?;
            if let WorkspaceFeedEvent::Session(envelope) = event
                && session_ids.contains(&envelope.session_id)
            {
                transaction
                    .execute(
                        "INSERT OR IGNORE INTO _loom_deleted_workspace_feed(sequence)
                         VALUES (?1)",
                        [sequence],
                    )
                    .map_err(|error| {
                        persistence_error(
                            format!("could not stage deleted workspace feed events: {error}"),
                            true,
                        )
                    })?;
            }
        }
        transaction
            .execute(
                "DELETE FROM workspace_feed_events
                 WHERE sequence IN (SELECT sequence FROM _loom_deleted_workspace_feed)",
                [],
            )
            .map_err(|error| {
                persistence_error(
                    format!("could not delete workspace feed events: {error}"),
                    true,
                )
            })?;
        if scanned < WORKSPACE_FEED_SCAN_BATCH {
            return Ok(());
        }
    }
}

pub(crate) fn save_session_checkpoint_row(
    transaction: &Transaction<'_>,
    session: &AgentSessionSnapshot,
    next_sequence: EventSequence,
) -> Result<()> {
    let next_sequence = i64::try_from(next_sequence.value()).map_err(|_| {
        LoomError::new(
            ErrorCode::Persistence,
            "session lifecycle sequence exceeds SQLite's integer range",
            false,
        )
    })?;
    transaction
        .execute(
            "INSERT INTO session_store_meta(singleton, next_sequence) VALUES (1, ?1)
             ON CONFLICT(singleton) DO UPDATE SET
                next_sequence=MAX(session_store_meta.next_sequence, excluded.next_sequence)",
            [next_sequence],
        )
        .map_err(|error| {
            persistence_error(format!("could not save session sequence: {error}"), true)
        })?;
    transaction
        .execute(
            "INSERT INTO sessions(
                 id, workspace_id, name, goal, state, title_source, created_at, updated_at,
                 intended_model, intended_thinking
             )
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
             ON CONFLICT(id) DO UPDATE SET
                workspace_id=excluded.workspace_id,
                name=excluded.name,
                goal=excluded.goal,
                state=excluded.state,
                title_source=excluded.title_source,
                created_at=excluded.created_at,
                updated_at=excluded.updated_at,
                intended_model=excluded.intended_model,
                intended_thinking=excluded.intended_thinking
             WHERE sessions.workspace_id IS NOT excluded.workspace_id
                OR sessions.name IS NOT excluded.name
                OR sessions.goal IS NOT excluded.goal
                OR sessions.state IS NOT excluded.state
                OR sessions.title_source IS NOT excluded.title_source
                OR sessions.created_at IS NOT excluded.created_at
                OR sessions.updated_at IS NOT excluded.updated_at
                OR sessions.intended_model IS NOT excluded.intended_model
                OR sessions.intended_thinking IS NOT excluded.intended_thinking",
            params![
                session.id.as_uuid().as_bytes().as_slice(),
                session.workspace_id.as_uuid().as_bytes().as_slice(),
                session.name,
                session.goal,
                session_state_name(session.state),
                session_title_source_name(session.title_source),
                encode_timestamp(session.created_at)?,
                encode_timestamp(session.updated_at)?,
                session.intended_model,
                session.intended_thinking.map(thinking_level_name),
            ],
        )
        .map_err(|error| {
            persistence_error(
                format!("could not save session checkpoint {}: {error}", session.id),
                true,
            )
        })?;
    Ok(())
}

pub(crate) fn save_workspace_rows(
    transaction: &Transaction<'_>,
    state: &WorkspaceManagerState,
) -> Result<()> {
    transaction
        .execute_batch(
            "CREATE TEMP TABLE IF NOT EXISTS _loom_wanted_workspaces (
                id BLOB PRIMARY KEY NOT NULL
             ) WITHOUT ROWID, STRICT;
             DELETE FROM _loom_wanted_workspaces;",
        )
        .map_err(|error| {
            persistence_error(format!("could not stage workspace catalog: {error}"), true)
        })?;
    for (id, workspace) in &state.workspaces {
        if *id != workspace.id
            || workspace.name.trim().is_empty()
            || workspace.updated_at < workspace.created_at
        {
            return Err(LoomError::new(
                ErrorCode::MalformedPayload,
                "workspace catalog contains an inconsistent record",
                false,
            ));
        }
        let id_bytes = id.as_uuid().as_bytes();
        transaction
            .execute(
                "INSERT INTO _loom_wanted_workspaces(id) VALUES (?1)",
                [id_bytes.as_slice()],
            )
            .map_err(|error| {
                persistence_error(format!("could not stage workspace catalog: {error}"), true)
            })?;
        transaction
            .execute(
                "INSERT INTO workspaces(id, name, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(id) DO UPDATE SET
                    name=excluded.name,
                    created_at=excluded.created_at,
                    updated_at=excluded.updated_at
                 WHERE workspaces.name IS NOT excluded.name
                    OR workspaces.created_at IS NOT excluded.created_at
                    OR workspaces.updated_at IS NOT excluded.updated_at",
                params![
                    id_bytes.as_slice(),
                    workspace.name,
                    encode_timestamp(workspace.created_at)?,
                    encode_timestamp(workspace.updated_at)?,
                ],
            )
            .map_err(|error| {
                persistence_error(format!("could not save workspace {id}: {error}"), true)
            })?;
    }
    transaction
        .execute(
            "DELETE FROM workspaces
             WHERE NOT EXISTS (
                SELECT 1 FROM _loom_wanted_workspaces wanted WHERE wanted.id=workspaces.id
             )",
            [],
        )
        .map_err(|error| {
            persistence_error(format!("could not prune workspace catalog: {error}"), true)
        })?;
    Ok(())
}

pub(crate) fn save_session_settings_rows(
    transaction: &Transaction<'_>,
    settings: &DurableSessionSettings,
) -> Result<()> {
    transaction
        .execute_batch(
            "CREATE TEMP TABLE IF NOT EXISTS _loom_wanted_session_settings (
                session_id BLOB PRIMARY KEY NOT NULL
             ) WITHOUT ROWID, STRICT;
             DELETE FROM _loom_wanted_session_settings;",
        )
        .map_err(|error| {
            persistence_error(format!("could not stage session settings: {error}"), true)
        })?;
    let ids = settings
        .approval_policies
        .keys()
        .chain(settings.auto_approve_actions.keys())
        .copied()
        .collect::<BTreeSet<_>>();
    for id in ids {
        let policy = settings
            .approval_policies
            .get(&id)
            .cloned()
            .unwrap_or_default();
        let auto_approve = settings
            .auto_approve_actions
            .get(&id)
            .copied()
            .unwrap_or_default();
        let session_id = id.as_uuid().as_bytes();
        transaction
            .execute(
                "INSERT INTO _loom_wanted_session_settings(session_id) VALUES (?1)",
                [session_id.as_slice()],
            )
            .map_err(|error| {
                persistence_error(format!("could not stage session settings: {error}"), true)
            })?;
        transaction
            .execute(
                "INSERT INTO session_settings(
                    session_id, policy_read, policy_write, policy_command,
                    policy_network, policy_destructive, auto_approve_actions
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                 ON CONFLICT(session_id) DO UPDATE SET
                    policy_read=excluded.policy_read,
                    policy_write=excluded.policy_write,
                    policy_command=excluded.policy_command,
                    policy_network=excluded.policy_network,
                    policy_destructive=excluded.policy_destructive,
                    auto_approve_actions=excluded.auto_approve_actions
                 WHERE session_settings.policy_read IS NOT excluded.policy_read
                    OR session_settings.policy_write IS NOT excluded.policy_write
                    OR session_settings.policy_command IS NOT excluded.policy_command
                    OR session_settings.policy_network IS NOT excluded.policy_network
                    OR session_settings.policy_destructive IS NOT excluded.policy_destructive
                    OR session_settings.auto_approve_actions IS NOT excluded.auto_approve_actions",
                params![
                    session_id.as_slice(),
                    encode_policy_decision(policy.read),
                    encode_policy_decision(policy.write),
                    encode_policy_decision(policy.command),
                    encode_policy_decision(policy.network),
                    encode_policy_decision(policy.destructive),
                    auto_approve,
                ],
            )
            .map_err(|error| {
                persistence_error(
                    format!("could not save settings for session {id}: {error}"),
                    true,
                )
            })?;
    }
    transaction
        .execute(
            "DELETE FROM session_settings
             WHERE NOT EXISTS (
                SELECT 1 FROM _loom_wanted_session_settings wanted
                WHERE wanted.session_id=session_settings.session_id
             )",
            [],
        )
        .map_err(|error| {
            persistence_error(format!("could not prune session settings: {error}"), true)
        })?;
    // The retention policy is one worker-wide row rather than a per-session
    // setting. It is written here so a state save keeps it in the same
    // transaction as the settings it travels with, and a zero window is stored
    // as `NULL`.
    let retention_ms = settings
        .archive_retention
        .retention_ms
        .filter(|retention_ms| *retention_ms > 0)
        .map(i64::try_from)
        .transpose()
        .map_err(|_| {
            LoomError::new(
                ErrorCode::Persistence,
                "archive retention window exceeds SQLite's integer range",
                false,
            )
        })?;
    let sub_agent_retention_ms = settings
        .archive_retention
        .sub_agent_retention_ms
        .filter(|value| *value > 0)
        .map(i64::try_from)
        .transpose()
        .map_err(|_| {
            LoomError::new(
                ErrorCode::Persistence,
                "sub-agent retention window exceeds SQLite's integer range",
                false,
            )
        })?;
    transaction
        .execute(
            "INSERT INTO archive_retention_policy(
                singleton, retention_ms, force_discard_worktrees, sub_agent_retention_ms
             ) VALUES (1, ?1, ?2, ?3)
             ON CONFLICT(singleton) DO UPDATE SET
                retention_ms=excluded.retention_ms,
                force_discard_worktrees=excluded.force_discard_worktrees,
                sub_agent_retention_ms=excluded.sub_agent_retention_ms
             WHERE archive_retention_policy.retention_ms IS NOT excluded.retention_ms
                OR archive_retention_policy.force_discard_worktrees
                    IS NOT excluded.force_discard_worktrees
                OR archive_retention_policy.sub_agent_retention_ms
                    IS NOT excluded.sub_agent_retention_ms",
            params![
                retention_ms,
                settings.archive_retention.force_discard_worktrees,
                sub_agent_retention_ms
            ],
        )
        .map_err(|error| {
            persistence_error(
                format!("could not save the archive retention policy: {error}"),
                true,
            )
        })?;
    save_session_access_rows(transaction, settings)
}

/// Saves `settings`' participant directory, then its session grants and access
/// requests.
///
/// The directory is upserted and only the people who left are removed: a person
/// who is still there keeps the rows that belong to them, including the
/// credentials a GitHub sign-in issued, which a full rewrite of the directory
/// would delete with them. Grants and access requests are rewritten as a whole,
/// because those sets are small and a revoke has to remove rows. A grant for a
/// session that is not stored is skipped, so a session deleted concurrently
/// cannot fail the write.
fn save_session_access_rows(
    transaction: &Transaction<'_>,
    settings: &DurableSessionSettings,
) -> Result<()> {
    let write_error = |error: rusqlite::Error| {
        persistence_error(format!("could not save session access: {error}"), true)
    };
    transaction
        .execute_batch(
            "CREATE TEMP TABLE IF NOT EXISTS _loom_wanted_participants (
                participant_id BLOB PRIMARY KEY NOT NULL
             ) WITHOUT ROWID, STRICT;
             DELETE FROM _loom_wanted_participants;",
        )
        .map_err(|error| {
            persistence_error(format!("could not stage participants: {error}"), true)
        })?;
    for (id, name) in &settings.participants {
        let participant_id = id.as_uuid().as_bytes();
        transaction
            .execute(
                "INSERT INTO _loom_wanted_participants(participant_id) VALUES (?1)",
                [participant_id.as_slice()],
            )
            .map_err(write_error)?;
        transaction
            .execute(
                "INSERT INTO participants(participant_id, display_name) VALUES (?1, ?2)
                 ON CONFLICT(participant_id) DO UPDATE SET display_name=excluded.display_name
                 WHERE participants.display_name IS NOT excluded.display_name",
                params![participant_id.as_slice(), name],
            )
            .map_err(write_error)?;
    }
    // A person who is no longer in the directory leaves with everything that
    // hangs off them, while a person who is still there keeps it.
    transaction
        .execute(
            "DELETE FROM participants
             WHERE NOT EXISTS (
                SELECT 1 FROM _loom_wanted_participants wanted
                WHERE wanted.participant_id=participants.participant_id
             )",
            [],
        )
        .map_err(write_error)?;
    transaction
        .execute("DELETE FROM session_grants", [])
        .map_err(write_error)?;
    for grant in &settings.session_grants {
        transaction
            .execute(
                "INSERT INTO session_grants(
                    session_id, participant_id, role, granted_by, granted_at, updated_at
                 )
                 SELECT ?1, ?2, ?3, ?4, ?5, ?6
                 WHERE EXISTS (SELECT 1 FROM sessions WHERE id = ?1)
                   AND EXISTS (SELECT 1 FROM participants WHERE participant_id = ?2)",
                params![
                    grant.session_id.as_uuid().as_bytes().as_slice(),
                    grant.participant_id.as_uuid().as_bytes().as_slice(),
                    grant.role.as_str(),
                    grant.granted_by.map(|id| id.as_uuid().as_bytes().to_vec()),
                    encode_timestamp(grant.granted_at)?,
                    encode_timestamp(grant.updated_at.max(grant.granted_at))?,
                ],
            )
            .map_err(write_error)?;
    }
    transaction
        .execute("DELETE FROM session_access_requests", [])
        .map_err(write_error)?;
    for request in &settings.access_requests {
        transaction
            .execute(
                "INSERT INTO session_access_requests(
                    request_id, session_id, participant_id, requested_role, note, created_at
                 )
                 SELECT ?1, ?2, ?3, ?4, ?5, ?6
                 WHERE EXISTS (SELECT 1 FROM sessions WHERE id = ?2)
                   AND EXISTS (SELECT 1 FROM participants WHERE participant_id = ?3)",
                params![
                    request.id.as_uuid().as_bytes().as_slice(),
                    request.session_id.as_uuid().as_bytes().as_slice(),
                    request.participant.id.as_uuid().as_bytes().as_slice(),
                    request.requested_role.as_str(),
                    request.note,
                    encode_timestamp(request.created_at)?,
                ],
            )
            .map_err(write_error)?;
    }
    Ok(())
}

/// Upserts run action sequences. Runs it after the run summaries of the same
/// transaction; a sequence for a run that is not stored is skipped.
pub(crate) fn save_run_action_sequence_rows(
    transaction: &Transaction<'_>,
    sequences: &BTreeMap<RunId, u64>,
) -> Result<()> {
    for (run_id, sequence) in sequences {
        transaction
            .execute(
                "INSERT INTO run_action_sequences(run_id, action_sequence)
                 SELECT ?1, ?2 WHERE EXISTS (SELECT 1 FROM run_summaries WHERE run_id = ?1)
                 ON CONFLICT(run_id) DO UPDATE SET action_sequence = excluded.action_sequence
                 WHERE run_action_sequences.action_sequence IS NOT excluded.action_sequence",
                params![
                    run_id.as_uuid().as_bytes().as_slice(),
                    i64::try_from(*sequence).unwrap_or(i64::MAX),
                ],
            )
            .map_err(|error| {
                persistence_error(
                    format!("could not save run action sequences: {error}"),
                    true,
                )
            })?;
    }
    Ok(())
}

pub(crate) fn save_workspace_config_rows(
    transaction: &Transaction<'_>,
    configs: &BTreeMap<WorkspaceId, WorkspaceConfig>,
) -> Result<()> {
    transaction
        .execute_batch(
            "CREATE TEMP TABLE IF NOT EXISTS _loom_wanted_workspace_configs (
                workspace_id BLOB PRIMARY KEY NOT NULL
             ) WITHOUT ROWID, STRICT;
             DELETE FROM _loom_wanted_workspace_configs;",
        )
        .map_err(|error| {
            persistence_error(format!("could not stage workspace configs: {error}"), true)
        })?;
    for (id, config) in configs {
        let revision = i64::try_from(config.revision).map_err(|_| {
            LoomError::new(
                ErrorCode::Persistence,
                "workspace configuration revision exceeds SQLite's integer range",
                false,
            )
        })?;
        let payload = serde_json::to_string(config).map_err(|error| {
            persistence_error(
                format!("could not encode workspace configuration: {error}"),
                false,
            )
        })?;
        if payload.len() > 16_384 {
            return Err(LoomError::new(
                ErrorCode::Persistence,
                "workspace configuration exceeds the maximum supported size",
                false,
            ));
        }
        let id_bytes = id.as_uuid().as_bytes();
        transaction
            .execute(
                "INSERT INTO _loom_wanted_workspace_configs(workspace_id) VALUES (?1)",
                [id_bytes.as_slice()],
            )
            .map_err(|error| {
                persistence_error(format!("could not stage workspace configs: {error}"), true)
            })?;
        transaction
            .execute(
                "INSERT INTO workspace_configs(workspace_id, revision, config)
                 VALUES (?1, ?2, ?3)
                 ON CONFLICT(workspace_id) DO UPDATE SET
                    revision=excluded.revision,
                    config=excluded.config
                 WHERE workspace_configs.revision IS NOT excluded.revision
                    OR workspace_configs.config IS NOT excluded.config",
                params![id_bytes.as_slice(), revision, payload],
            )
            .map_err(|error| {
                persistence_error(
                    format!("could not save config for workspace {id}: {error}"),
                    true,
                )
            })?;
    }
    transaction
        .execute(
            "DELETE FROM workspace_configs
             WHERE NOT EXISTS (
                SELECT 1 FROM _loom_wanted_workspace_configs wanted
                WHERE wanted.workspace_id=workspace_configs.workspace_id
             )",
            [],
        )
        .map_err(|error| {
            persistence_error(format!("could not prune workspace configs: {error}"), true)
        })?;
    Ok(())
}

pub(crate) fn save_provider_config_rows(
    transaction: &Transaction<'_>,
    configs: &BTreeMap<ProviderId, ProviderConfig>,
) -> Result<()> {
    for (id, config) in configs {
        if id != &config.id {
            return Err(LoomError::new(
                ErrorCode::MalformedPayload,
                "provider config key does not match its id",
                false,
            ));
        }
    }
    save_provider_json_rows(
        transaction,
        "provider_configs",
        "config",
        configs.iter(),
        65_536,
    )
}

pub(crate) fn save_provider_health_rows(
    transaction: &Transaction<'_>,
    health: &BTreeMap<ProviderId, ProviderHealth>,
) -> Result<()> {
    save_provider_json_rows(
        transaction,
        "provider_health",
        "health",
        health.iter(),
        16_384,
    )
}

pub(crate) fn save_provider_usage_limit_rows(
    transaction: &Transaction<'_>,
    limits: &BTreeMap<ProviderId, UsageLimits>,
) -> Result<()> {
    save_provider_json_rows(
        transaction,
        "provider_usage_limits",
        "limits",
        limits.iter(),
        16_384,
    )
}

pub(crate) fn save_usage_totals(transaction: &Transaction<'_>, ledger: &UsageLedger) -> Result<()> {
    transaction
        .execute_batch(
            "CREATE TEMP TABLE IF NOT EXISTS _loom_wanted_usage_totals (
                provider_id TEXT NOT NULL,
                model_id TEXT NOT NULL,
                PRIMARY KEY(provider_id, model_id)
             ) WITHOUT ROWID, STRICT;
             DELETE FROM _loom_wanted_usage_totals;",
        )
        .map_err(|error| {
            persistence_error(
                format!("could not stage provider usage totals: {error}"),
                true,
            )
        })?;
    for (key, summary) in &ledger.aggregates {
        transaction
            .execute(
                "INSERT INTO _loom_wanted_usage_totals(provider_id, model_id) VALUES (?1, ?2)",
                params![key.provider.as_str(), key.model.as_str()],
            )
            .map_err(|error| {
                persistence_error(
                    format!("could not stage provider usage totals: {error}"),
                    true,
                )
            })?;
        transaction
            .execute(
                "INSERT INTO provider_usage_totals(
                    provider_id, model_id, requests, input_tokens, output_tokens,
                    cached_input_tokens, cost_micros
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                 ON CONFLICT(provider_id, model_id) DO UPDATE SET
                    requests=excluded.requests,
                    input_tokens=excluded.input_tokens,
                    output_tokens=excluded.output_tokens,
                    cached_input_tokens=excluded.cached_input_tokens,
                    cost_micros=excluded.cost_micros
                 WHERE provider_usage_totals.requests IS NOT excluded.requests
                    OR provider_usage_totals.input_tokens IS NOT excluded.input_tokens
                    OR provider_usage_totals.output_tokens IS NOT excluded.output_tokens
                    OR provider_usage_totals.cached_input_tokens IS NOT excluded.cached_input_tokens
                    OR provider_usage_totals.cost_micros IS NOT excluded.cost_micros",
                params![
                    key.provider.as_str(),
                    key.model.as_str(),
                    encode_counter(summary.requests, "provider request count")?,
                    encode_counter(summary.input_tokens, "provider input token count")?,
                    encode_counter(summary.output_tokens, "provider output token count")?,
                    encode_counter(summary.cached_input_tokens, "cached input token count")?,
                    encode_counter(summary.cost_micros, "provider usage cost")?,
                ],
            )
            .map_err(|error| {
                persistence_error(
                    format!("could not save provider usage totals: {error}"),
                    true,
                )
            })?;
    }
    transaction
        .execute(
            "DELETE FROM provider_usage_totals
             WHERE NOT EXISTS (
                SELECT 1 FROM _loom_wanted_usage_totals wanted
                WHERE wanted.provider_id=provider_usage_totals.provider_id
                  AND wanted.model_id=provider_usage_totals.model_id
             )",
            [],
        )
        .map_err(|error| {
            persistence_error(
                format!("could not prune provider usage totals: {error}"),
                true,
            )
        })?;
    Ok(())
}

pub(crate) fn save_idempotency_rows(
    transaction: &Transaction<'_>,
    records: &BTreeMap<RequestId, DurableIdempotencyRecord>,
) -> Result<()> {
    transaction
        .execute_batch(
            "CREATE TEMP TABLE IF NOT EXISTS _loom_wanted_idempotency (
                request_id BLOB PRIMARY KEY NOT NULL
             ) WITHOUT ROWID, STRICT;
             DELETE FROM _loom_wanted_idempotency;",
        )
        .map_err(|error| {
            persistence_error(
                format!("could not stage idempotency records: {error}"),
                true,
            )
        })?;
    for (id, record) in records {
        let request = serde_json::to_string(&record.request).map_err(|error| {
            persistence_error(
                format!("could not encode idempotency request: {error}"),
                false,
            )
        })?;
        let response = serde_json::to_string(&record.response).map_err(|error| {
            persistence_error(
                format!("could not encode idempotency response: {error}"),
                false,
            )
        })?;
        if request.len() > MAX_IDEMPOTENCY_PAYLOAD_BYTES
            || response.len() > MAX_IDEMPOTENCY_PAYLOAD_BYTES
        {
            return Err(LoomError::new(
                ErrorCode::Persistence,
                "idempotency request or response exceeds the maximum supported size",
                false,
            ));
        }
        let id_bytes = id.as_uuid().as_bytes();
        let request_hash = Sha256::digest(request.as_bytes());
        transaction
            .execute(
                "INSERT INTO _loom_wanted_idempotency(request_id) VALUES (?1)",
                [id_bytes.as_slice()],
            )
            .map_err(|error| {
                persistence_error(
                    format!("could not stage idempotency records: {error}"),
                    true,
                )
            })?;
        transaction
            .execute(
                "INSERT INTO idempotency_records(
                    request_id, created_at, expires_at, request_hash, request, response
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT(request_id) DO UPDATE SET
                    created_at=excluded.created_at,
                    expires_at=excluded.expires_at,
                    request_hash=excluded.request_hash,
                    request=excluded.request,
                    response=excluded.response
                 WHERE idempotency_records.created_at IS NOT excluded.created_at
                    OR idempotency_records.expires_at IS NOT excluded.expires_at
                    OR idempotency_records.request_hash IS NOT excluded.request_hash
                    OR idempotency_records.request IS NOT excluded.request
                    OR idempotency_records.response IS NOT excluded.response",
                params![
                    id_bytes.as_slice(),
                    encode_timestamp(record.created_at)?,
                    record.expires_at.map(encode_timestamp).transpose()?,
                    request_hash.as_slice(),
                    request,
                    response,
                ],
            )
            .map_err(|error| {
                persistence_error(
                    format!("could not save idempotency record {id}: {error}"),
                    true,
                )
            })?;
    }
    transaction
        .execute(
            "DELETE FROM idempotency_records
             WHERE NOT EXISTS (
                SELECT 1 FROM _loom_wanted_idempotency wanted
                WHERE wanted.request_id=idempotency_records.request_id
             )",
            [],
        )
        .map_err(|error| {
            persistence_error(
                format!("could not prune idempotency records: {error}"),
                true,
            )
        })?;
    Ok(())
}

pub(crate) fn save_provider_json_rows<'a, T, I>(
    transaction: &Transaction<'_>,
    table: &str,
    value_column: &str,
    rows: I,
    maximum_bytes: usize,
) -> Result<()>
where
    T: Serialize + 'a,
    I: IntoIterator<Item = (&'a ProviderId, &'a T)>,
{
    transaction
        .execute_batch(
            "CREATE TEMP TABLE IF NOT EXISTS _loom_wanted_providers (
                provider_id TEXT PRIMARY KEY NOT NULL
             ) WITHOUT ROWID, STRICT;
             DELETE FROM _loom_wanted_providers;",
        )
        .map_err(|error| persistence_error(format!("could not stage {table}: {error}"), true))?;
    for (id, value) in rows {
        if id.as_str().trim().is_empty() {
            return Err(LoomError::new(
                ErrorCode::MalformedPayload,
                "provider record has an empty id",
                false,
            ));
        }
        let payload = serde_json::to_string(value).map_err(|error| {
            persistence_error(format!("could not encode {table} record: {error}"), false)
        })?;
        if payload.len() > maximum_bytes {
            return Err(LoomError::new(
                ErrorCode::Persistence,
                format!("{table} record exceeds the maximum supported size"),
                false,
            ));
        }
        transaction
            .execute(
                "INSERT INTO _loom_wanted_providers(provider_id) VALUES (?1)",
                [id.as_str()],
            )
            .map_err(|error| {
                persistence_error(format!("could not stage {table}: {error}"), true)
            })?;
        let upsert = format!(
            "INSERT INTO {table}(provider_id, {value_column}) VALUES (?1, ?2)
             ON CONFLICT(provider_id) DO UPDATE SET {value_column}=excluded.{value_column}
             WHERE {table}.{value_column} IS NOT excluded.{value_column}"
        );
        transaction
            .execute(&upsert, params![id.as_str(), payload])
            .map_err(|error| persistence_error(format!("could not save {table}: {error}"), true))?;
    }
    let prune = format!(
        "DELETE FROM {table} WHERE NOT EXISTS (
            SELECT 1 FROM _loom_wanted_providers wanted
            WHERE wanted.provider_id={table}.provider_id
        )"
    );
    transaction
        .execute(&prune, [])
        .map_err(|error| persistence_error(format!("could not prune {table}: {error}"), true))?;
    Ok(())
}
