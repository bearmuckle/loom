use super::*;

impl FilePersistence {
    pub fn load_run_activities(&self, run_id: RunId) -> Result<Vec<AgentActivityRecord>> {
        if !self.path.exists() {
            return Ok(Vec::new());
        }
        let connection = self.connection()?;
        Self::load_run_activities_on(&connection, run_id)
    }

    pub(crate) fn load_run_activities_on(
        connection: &Connection,
        run_id: RunId,
    ) -> Result<Vec<AgentActivityRecord>> {
        let mut statement = connection
            .prepare(
                "SELECT ordinal, timeline_ordinal, activity_id, parent_activity_id, step_id, tool_call_id,
                        kind, status, started_at, completed_at, elapsed_ms, data_hash
                 FROM run_activities WHERE run_id=?1 ORDER BY ordinal",
            )
            .map_err(|error| {
                persistence_error(format!("could not prepare run activities: {error}"), true)
            })?;
        let rows = statement
            .query_map([run_id.as_uuid().as_bytes().as_slice()], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, Vec<u8>>(2)?,
                    row.get::<_, Option<Vec<u8>>>(3)?,
                    row.get::<_, Option<Vec<u8>>>(4)?,
                    row.get::<_, Option<Vec<u8>>>(5)?,
                    row.get::<_, String>(6)?,
                    row.get::<_, String>(7)?,
                    row.get::<_, i64>(8)?,
                    row.get::<_, Option<i64>>(9)?,
                    row.get::<_, Option<i64>>(10)?,
                    row.get::<_, Vec<u8>>(11)?,
                ))
            })
            .map_err(|error| {
                persistence_error(format!("could not read run activities: {error}"), true)
            })?
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(|error| {
                persistence_error(format!("could not read run activity row: {error}"), true)
            })?;
        drop(statement);

        let calls = Self::load_run_tool_calls_on(connection, run_id)?
            .into_iter()
            .map(|record| (record.call.id, record.call))
            .collect::<BTreeMap<_, _>>();
        let attempts = Self::load_run_tool_attempts_on(connection, run_id)?
            .into_iter()
            .map(|record| (record.id, record.result))
            .collect::<BTreeMap<_, _>>();
        let mut activities = Vec::with_capacity(rows.len());
        for (
            expected_ordinal,
            (
                ordinal,
                timeline_ordinal,
                activity_id,
                parent_activity_id,
                step_id,
                tool_call_id,
                kind,
                status,
                started_at,
                completed_at,
                elapsed_ms,
                data_hash,
            ),
        ) in rows.into_iter().enumerate()
        {
            if ordinal
                != i64::try_from(expected_ordinal).map_err(|_| {
                    LoomError::new(
                        ErrorCode::MalformedPayload,
                        "persisted activity ordinal is out of range",
                        false,
                    )
                })?
            {
                return Err(LoomError::new(
                    ErrorCode::MalformedPayload,
                    "persisted run activity ordinals are not contiguous",
                    false,
                ));
            }
            let data = decode_content(connection, &data_hash)?;
            let data: AgentActivityData = serde_json::from_str(&data).map_err(|error| {
                LoomError::new(
                    ErrorCode::MalformedPayload,
                    format!("persisted activity data is malformed: {error}"),
                    false,
                )
            })?;
            let tool_call_id = decode_optional_tool_call_id(tool_call_id)?;
            if activity_data_tool_call_id(&data) != tool_call_id {
                return Err(LoomError::new(
                    ErrorCode::MalformedPayload,
                    "persisted activity tool-call index does not match its data",
                    false,
                ));
            }
            let kind = parse_activity_kind(&kind)?;
            if activity_data_kind(&data) != kind {
                return Err(LoomError::new(
                    ErrorCode::MalformedPayload,
                    "persisted activity kind does not match its data",
                    false,
                ));
            }
            let activity_id = ActivityId::from_uuid(decode_uuid(&activity_id, "activity id")?);
            let timeline_ordinal = u64::try_from(timeline_ordinal).map_err(|_| {
                LoomError::new(
                    ErrorCode::MalformedPayload,
                    "persisted activity timeline ordinal is negative",
                    false,
                )
            })?;
            let data = restore_activity_tool_data(data, activity_id, &calls, &attempts)?;
            activities.push(AgentActivityRecord {
                id: activity_id,
                run_id,
                timeline_ordinal,
                parent_id: decode_optional_activity_id(parent_activity_id)?,
                step_id: decode_optional_step_id(step_id)?,
                kind,
                status: parse_activity_status(&status)?,
                started_at: decode_timestamp(started_at)?,
                completed_at: completed_at.map(decode_timestamp).transpose()?,
                elapsed_ms: elapsed_ms
                    .map(|elapsed| {
                        u64::try_from(elapsed).map_err(|_| {
                            LoomError::new(
                                ErrorCode::MalformedPayload,
                                "persisted activity elapsed time is negative",
                                false,
                            )
                        })
                    })
                    .transpose()?,
                data,
            });
        }
        Ok(activities)
    }

    /// Loads only the newest page of activities for a run without decoding
    /// older tool calls, attempts, or activity blobs. Matches the paging
    /// semantics of `newest_activities` in `loom-server`.
    pub fn load_run_activities_page(
        &self,
        run_id: RunId,
        before_timeline_ordinal: Option<u64>,
        limit: usize,
    ) -> Result<(Vec<AgentActivityRecord>, Option<u64>)> {
        if !self.path.exists() {
            return Ok((Vec::new(), None));
        }
        let connection = self.connection()?;
        Self::load_run_activities_page_on(&connection, run_id, before_timeline_ordinal, limit)
    }

    pub(crate) fn load_run_activities_page_on(
        connection: &Connection,
        run_id: RunId,
        before_timeline_ordinal: Option<u64>,
        limit: usize,
    ) -> Result<(Vec<AgentActivityRecord>, Option<u64>)> {
        if limit == 0 {
            return Ok((Vec::new(), None));
        }
        let run_id_bytes = run_id.as_uuid().as_bytes();
        let before_i64 = before_timeline_ordinal
            .map(|before| {
                i64::try_from(before).map_err(|_| {
                    LoomError::invalid_request("activity timeline ordinal is out of range")
                })
            })
            .transpose()?;
        let limit_i64 = i64::try_from(limit).unwrap_or(i64::MAX);

        let positions: Vec<i64> = match before_i64 {
            Some(before) => {
                let mut stmt = connection
                    .prepare(
                        "SELECT timeline_ordinal FROM run_activities
                         WHERE run_id=?1 AND timeline_ordinal < ?2
                         ORDER BY timeline_ordinal DESC LIMIT ?3",
                    )
                    .map_err(|error| {
                        persistence_error(
                            format!("could not prepare run activity page bounds: {error}"),
                            true,
                        )
                    })?;
                let rows = stmt
                    .query_map(params![run_id_bytes.as_slice(), before, limit_i64], |row| {
                        row.get::<_, i64>(0)
                    })
                    .map_err(|error| {
                        persistence_error(
                            format!("could not query run activity page bounds: {error}"),
                            true,
                        )
                    })?;
                rows.collect::<std::result::Result<Vec<_>, _>>()
                    .map_err(|error| {
                        persistence_error(
                            format!("could not read run activity page bound: {error}"),
                            true,
                        )
                    })?
            }
            None => {
                let mut stmt = connection
                    .prepare(
                        "SELECT timeline_ordinal FROM run_activities
                         WHERE run_id=?1
                         ORDER BY timeline_ordinal DESC LIMIT ?2",
                    )
                    .map_err(|error| {
                        persistence_error(
                            format!("could not prepare run activity page bounds: {error}"),
                            true,
                        )
                    })?;
                let rows = stmt
                    .query_map(params![run_id_bytes.as_slice(), limit_i64], |row| {
                        row.get::<_, i64>(0)
                    })
                    .map_err(|error| {
                        persistence_error(
                            format!("could not query run activity page bounds: {error}"),
                            true,
                        )
                    })?;
                rows.collect::<std::result::Result<Vec<_>, _>>()
                    .map_err(|error| {
                        persistence_error(
                            format!("could not read run activity page bound: {error}"),
                            true,
                        )
                    })?
            }
        };

        if positions.is_empty() {
            return Ok((Vec::new(), None));
        }

        let (boundary_i64, older_before) = if positions.len() < limit {
            (None, None)
        } else {
            let boundary = positions[limit - 1];
            let has_older: bool = connection
                .query_row(
                    "SELECT EXISTS(
                        SELECT 1 FROM run_activities
                        WHERE run_id=?1 AND timeline_ordinal < ?2
                     )",
                    params![run_id_bytes.as_slice(), boundary],
                    |row| row.get::<_, i64>(0),
                )
                .map_err(|error| {
                    persistence_error(
                        format!("could not check older run activities: {error}"),
                        true,
                    )
                })?
                != 0;
            let boundary_u64 = u64::try_from(boundary).map_err(|_| {
                LoomError::new(
                    ErrorCode::MalformedPayload,
                    "persisted activity timeline ordinal is negative",
                    false,
                )
            })?;
            (Some(boundary), has_older.then_some(boundary_u64))
        };

        type RawActivityRow = (
            i64,
            Vec<u8>,
            Option<Vec<u8>>,
            Option<Vec<u8>>,
            Option<Vec<u8>>,
            String,
            String,
            i64,
            Option<i64>,
            Option<i64>,
            Vec<u8>,
        );
        let map_row = |row: &rusqlite::Row<'_>| -> rusqlite::Result<RawActivityRow> {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, Vec<u8>>(1)?,
                row.get::<_, Option<Vec<u8>>>(2)?,
                row.get::<_, Option<Vec<u8>>>(3)?,
                row.get::<_, Option<Vec<u8>>>(4)?,
                row.get::<_, String>(5)?,
                row.get::<_, String>(6)?,
                row.get::<_, i64>(7)?,
                row.get::<_, Option<i64>>(8)?,
                row.get::<_, Option<i64>>(9)?,
                row.get::<_, Vec<u8>>(10)?,
            ))
        };

        let rows: Vec<RawActivityRow> = match (boundary_i64, before_i64) {
            (Some(boundary), Some(before)) => {
                let mut stmt = connection
                    .prepare(
                        "SELECT timeline_ordinal, activity_id, parent_activity_id, step_id,
                                tool_call_id, kind, status, started_at, completed_at,
                                elapsed_ms, data_hash
                         FROM run_activities
                         WHERE run_id=?1 AND timeline_ordinal >= ?2 AND timeline_ordinal < ?3
                         ORDER BY ordinal ASC",
                    )
                    .map_err(|error| {
                        persistence_error(
                            format!("could not prepare paged run activities: {error}"),
                            true,
                        )
                    })?;
                let iter = stmt
                    .query_map(params![run_id_bytes.as_slice(), boundary, before], map_row)
                    .map_err(|error| {
                        persistence_error(
                            format!("could not read paged run activities: {error}"),
                            true,
                        )
                    })?;
                iter.collect::<std::result::Result<Vec<_>, _>>()
                    .map_err(|error| {
                        persistence_error(
                            format!("could not read paged run activity row: {error}"),
                            true,
                        )
                    })?
            }
            (Some(boundary), None) => {
                let mut stmt = connection
                    .prepare(
                        "SELECT timeline_ordinal, activity_id, parent_activity_id, step_id,
                                tool_call_id, kind, status, started_at, completed_at,
                                elapsed_ms, data_hash
                         FROM run_activities
                         WHERE run_id=?1 AND timeline_ordinal >= ?2
                         ORDER BY ordinal ASC",
                    )
                    .map_err(|error| {
                        persistence_error(
                            format!("could not prepare paged run activities: {error}"),
                            true,
                        )
                    })?;
                let iter = stmt
                    .query_map(params![run_id_bytes.as_slice(), boundary], map_row)
                    .map_err(|error| {
                        persistence_error(
                            format!("could not read paged run activities: {error}"),
                            true,
                        )
                    })?;
                iter.collect::<std::result::Result<Vec<_>, _>>()
                    .map_err(|error| {
                        persistence_error(
                            format!("could not read paged run activity row: {error}"),
                            true,
                        )
                    })?
            }
            (None, Some(before)) => {
                let mut stmt = connection
                    .prepare(
                        "SELECT timeline_ordinal, activity_id, parent_activity_id, step_id,
                                tool_call_id, kind, status, started_at, completed_at,
                                elapsed_ms, data_hash
                         FROM run_activities
                         WHERE run_id=?1 AND timeline_ordinal < ?2
                         ORDER BY ordinal ASC",
                    )
                    .map_err(|error| {
                        persistence_error(
                            format!("could not prepare paged run activities: {error}"),
                            true,
                        )
                    })?;
                let iter = stmt
                    .query_map(params![run_id_bytes.as_slice(), before], map_row)
                    .map_err(|error| {
                        persistence_error(
                            format!("could not read paged run activities: {error}"),
                            true,
                        )
                    })?;
                iter.collect::<std::result::Result<Vec<_>, _>>()
                    .map_err(|error| {
                        persistence_error(
                            format!("could not read paged run activity row: {error}"),
                            true,
                        )
                    })?
            }
            (None, None) => {
                let mut stmt = connection
                    .prepare(
                        "SELECT timeline_ordinal, activity_id, parent_activity_id, step_id,
                                tool_call_id, kind, status, started_at, completed_at,
                                elapsed_ms, data_hash
                         FROM run_activities
                         WHERE run_id=?1
                         ORDER BY ordinal ASC",
                    )
                    .map_err(|error| {
                        persistence_error(
                            format!("could not prepare paged run activities: {error}"),
                            true,
                        )
                    })?;
                let iter = stmt
                    .query_map([run_id_bytes.as_slice()], map_row)
                    .map_err(|error| {
                        persistence_error(
                            format!("could not read paged run activities: {error}"),
                            true,
                        )
                    })?;
                iter.collect::<std::result::Result<Vec<_>, _>>()
                    .map_err(|error| {
                        persistence_error(
                            format!("could not read paged run activity row: {error}"),
                            true,
                        )
                    })?
            }
        };

        let tool_call_ids: BTreeSet<loom_core::ToolCallId> = rows
            .iter()
            .filter_map(|row| row.4.as_deref())
            .map(|bytes| {
                decode_uuid(bytes, "activity tool-call id").map(loom_core::ToolCallId::from_uuid)
            })
            .collect::<Result<_>>()?;
        let (calls, attempts) =
            Self::load_run_tool_data_for_ids(connection, run_id, &tool_call_ids)?;
        let mut activities = Vec::with_capacity(rows.len());
        for row in rows {
            activities.push(Self::decode_activity_row(
                connection, run_id, row, &calls, &attempts,
            )?);
        }
        Ok((activities, older_before))
    }

    /// Loads the latest persisted activity for a single tool call in O(1) via
    /// the `(run_id, tool_call_id, ordinal)` index.
    pub fn load_run_tool_activity(
        &self,
        run_id: RunId,
        tool_call_id: loom_core::ToolCallId,
    ) -> Result<Option<AgentActivityRecord>> {
        if !self.path.exists() {
            return Ok(None);
        }
        let connection = self.connection()?;
        let run_id_bytes = run_id.as_uuid().as_bytes();
        let tool_call_bytes = tool_call_id.as_uuid().as_bytes();
        let row = connection
            .query_row(
                "SELECT timeline_ordinal, activity_id, parent_activity_id, step_id,
                        tool_call_id, kind, status, started_at, completed_at,
                        elapsed_ms, data_hash
                 FROM run_activities
                 WHERE run_id=?1 AND tool_call_id=?2
                 ORDER BY ordinal DESC LIMIT 1",
                params![run_id_bytes.as_slice(), tool_call_bytes.as_slice()],
                |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, Vec<u8>>(1)?,
                        row.get::<_, Option<Vec<u8>>>(2)?,
                        row.get::<_, Option<Vec<u8>>>(3)?,
                        row.get::<_, Option<Vec<u8>>>(4)?,
                        row.get::<_, String>(5)?,
                        row.get::<_, String>(6)?,
                        row.get::<_, i64>(7)?,
                        row.get::<_, Option<i64>>(8)?,
                        row.get::<_, Option<i64>>(9)?,
                        row.get::<_, Vec<u8>>(10)?,
                    ))
                },
            )
            .optional()
            .map_err(|error| {
                persistence_error(format!("could not read run tool activity: {error}"), true)
            })?;
        let Some(row) = row else {
            return Ok(None);
        };
        let mut ids = BTreeSet::new();
        ids.insert(tool_call_id);
        let (calls, attempts) = Self::load_run_tool_data_for_ids(&connection, run_id, &ids)?;
        Ok(Some(Self::decode_activity_row(
            &connection,
            run_id,
            row,
            &calls,
            &attempts,
        )?))
    }

    #[allow(clippy::type_complexity)]
    fn load_run_tool_data_for_ids(
        connection: &Connection,
        run_id: RunId,
        tool_call_ids: &BTreeSet<loom_core::ToolCallId>,
    ) -> Result<(
        BTreeMap<loom_core::ToolCallId, loom_model::ToolCall>,
        BTreeMap<ActivityId, Option<ToolResult>>,
    )> {
        if tool_call_ids.is_empty() {
            return Ok((BTreeMap::new(), BTreeMap::new()));
        }
        let run_id_bytes = run_id.as_uuid().as_bytes();
        let mut stmt = connection
            .prepare(
                "SELECT name, arguments_hash, attempts
                 FROM run_tool_calls
                 WHERE run_id=?1 AND tool_call_id=?2",
            )
            .map_err(|error| {
                persistence_error(
                    format!("could not prepare run tool call lookup: {error}"),
                    true,
                )
            })?;
        let mut calls = BTreeMap::new();
        let mut attempts = BTreeMap::new();
        for call_id in tool_call_ids {
            let row = stmt
                .query_row(
                    params![
                        run_id_bytes.as_slice(),
                        call_id.as_uuid().as_bytes().as_slice()
                    ],
                    |row| {
                        Ok((
                            row.get::<_, String>(0)?,
                            row.get::<_, Vec<u8>>(1)?,
                            row.get::<_, String>(2)?,
                        ))
                    },
                )
                .optional()
                .map_err(|error| {
                    persistence_error(
                        format!("could not query run tool call {}: {error}", call_id),
                        true,
                    )
                })?;
            let Some((name, arguments_hash, attempts_json)) = row else {
                continue;
            };
            let arguments = decode_content(connection, &arguments_hash)?;
            let arguments = serde_json::from_str(&arguments).map_err(|error| {
                LoomError::new(
                    ErrorCode::MalformedPayload,
                    format!("persisted tool-call arguments are malformed: {error}"),
                    false,
                )
            })?;
            calls.insert(
                *call_id,
                loom_model::ToolCall {
                    id: *call_id,
                    name,
                    arguments,
                },
            );
            for attempt in decode_stored_attempts(&attempts_json)? {
                let activity_id = ActivityId::from_uuid(decode_uuid(
                    &decode_hash_hex(&attempt.activity_id, "tool attempt activity id")?,
                    "tool attempt activity id",
                )?);
                attempts.insert(activity_id, attempt.result);
            }
        }
        Ok((calls, attempts))
    }

    #[allow(clippy::type_complexity)]
    fn decode_activity_row(
        connection: &Connection,
        run_id: RunId,
        row: (
            i64,
            Vec<u8>,
            Option<Vec<u8>>,
            Option<Vec<u8>>,
            Option<Vec<u8>>,
            String,
            String,
            i64,
            Option<i64>,
            Option<i64>,
            Vec<u8>,
        ),
        calls: &BTreeMap<loom_core::ToolCallId, loom_model::ToolCall>,
        attempts: &BTreeMap<ActivityId, Option<ToolResult>>,
    ) -> Result<AgentActivityRecord> {
        let (
            timeline_ordinal,
            activity_id,
            parent_activity_id,
            step_id,
            tool_call_id,
            kind,
            status,
            started_at,
            completed_at,
            elapsed_ms,
            data_hash,
        ) = row;
        let data = decode_content(connection, &data_hash)?;
        let data: AgentActivityData = serde_json::from_str(&data).map_err(|error| {
            LoomError::new(
                ErrorCode::MalformedPayload,
                format!("persisted activity data is malformed: {error}"),
                false,
            )
        })?;
        let tool_call_id = decode_optional_tool_call_id(tool_call_id)?;
        if activity_data_tool_call_id(&data) != tool_call_id {
            return Err(LoomError::new(
                ErrorCode::MalformedPayload,
                "persisted activity tool-call index does not match its data",
                false,
            ));
        }
        let kind = parse_activity_kind(&kind)?;
        if activity_data_kind(&data) != kind {
            return Err(LoomError::new(
                ErrorCode::MalformedPayload,
                "persisted activity kind does not match its data",
                false,
            ));
        }
        let activity_id = ActivityId::from_uuid(decode_uuid(&activity_id, "activity id")?);
        let timeline_ordinal = u64::try_from(timeline_ordinal).map_err(|_| {
            LoomError::new(
                ErrorCode::MalformedPayload,
                "persisted activity timeline ordinal is negative",
                false,
            )
        })?;
        let data = restore_activity_tool_data(data, activity_id, calls, attempts)?;
        Ok(AgentActivityRecord {
            id: activity_id,
            run_id,
            timeline_ordinal,
            parent_id: decode_optional_activity_id(parent_activity_id)?,
            step_id: decode_optional_step_id(step_id)?,
            kind,
            status: parse_activity_status(&status)?,
            started_at: decode_timestamp(started_at)?,
            completed_at: completed_at.map(decode_timestamp).transpose()?,
            elapsed_ms: elapsed_ms
                .map(|elapsed| {
                    u64::try_from(elapsed).map_err(|_| {
                        LoomError::new(
                            ErrorCode::MalformedPayload,
                            "persisted activity elapsed time is negative",
                            false,
                        )
                    })
                })
                .transpose()?,
            data,
        })
    }

    /// Loads logical tool calls without requiring transcript or activity data.
    pub fn load_run_tool_calls(&self, run_id: RunId) -> Result<Vec<AgentToolCallRecord>> {
        if !self.path.exists() {
            return Ok(Vec::new());
        }
        let connection = self.connection()?;
        Self::load_run_tool_calls_on(&connection, run_id)
    }

    pub(crate) fn load_run_tool_calls_on(
        connection: &Connection,
        run_id: RunId,
    ) -> Result<Vec<AgentToolCallRecord>> {
        let mut statement = connection
            .prepare(
                "SELECT session_id, tool_call_id, name, arguments_hash, created_at
                 FROM run_tool_calls WHERE run_id=?1 ORDER BY created_at, tool_call_id",
            )
            .map_err(|error| {
                persistence_error(format!("could not prepare run tool calls: {error}"), true)
            })?;
        let rows = statement
            .query_map([run_id.as_uuid().as_bytes().as_slice()], |row| {
                Ok((
                    row.get::<_, Vec<u8>>(0)?,
                    row.get::<_, Vec<u8>>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, Vec<u8>>(3)?,
                    row.get::<_, i64>(4)?,
                ))
            })
            .map_err(|error| {
                persistence_error(format!("could not query run tool calls: {error}"), true)
            })?
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(|error| {
                persistence_error(format!("could not read run tool call row: {error}"), true)
            })?;
        drop(statement);
        rows.into_iter()
            .map(
                |(session_id, tool_call_id, name, arguments_hash, created_at)| {
                    let arguments = decode_content(connection, &arguments_hash)?;
                    let arguments = serde_json::from_str(&arguments).map_err(|error| {
                        LoomError::new(
                            ErrorCode::MalformedPayload,
                            format!("persisted tool-call arguments are malformed: {error}"),
                            false,
                        )
                    })?;
                    Ok(AgentToolCallRecord {
                        run_id,
                        session_id: AgentSessionId::from_uuid(decode_uuid(
                            &session_id,
                            "tool-call session id",
                        )?),
                        call: loom_model::ToolCall {
                            id: loom_core::ToolCallId::from_uuid(decode_uuid(
                                &tool_call_id,
                                "tool-call id",
                            )?),
                            name,
                            arguments,
                        },
                        created_at: decode_timestamp(created_at)?,
                    })
                },
            )
            .collect()
    }

    /// Loads typed tool execution attempts independently of activity payloads.
    pub fn load_run_tool_attempts(&self, run_id: RunId) -> Result<Vec<AgentToolAttemptRecord>> {
        if !self.path.exists() {
            return Ok(Vec::new());
        }
        let connection = self.connection()?;
        Self::load_run_tool_attempts_on(&connection, run_id)
    }

    pub(crate) fn load_run_tool_attempts_on(
        connection: &Connection,
        run_id: RunId,
    ) -> Result<Vec<AgentToolAttemptRecord>> {
        let mut statement = connection
            .prepare(
                "SELECT session_id, tool_call_id, attempts FROM run_tool_calls
                 WHERE run_id=?1 ORDER BY created_at, tool_call_id",
            )
            .map_err(|error| {
                persistence_error(
                    format!("could not prepare run tool attempts: {error}"),
                    true,
                )
            })?;
        let rows = statement
            .query_map([run_id.as_uuid().as_bytes().as_slice()], |row| {
                Ok((
                    row.get::<_, Vec<u8>>(0)?,
                    row.get::<_, Vec<u8>>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })
            .map_err(|error| {
                persistence_error(format!("could not query run tool attempts: {error}"), true)
            })?
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(|error| {
                persistence_error(
                    format!("could not read run tool attempt row: {error}"),
                    true,
                )
            })?;
        drop(statement);
        let mut records = Vec::new();
        for (session_id, tool_call_id, attempts) in rows {
            let session_id =
                AgentSessionId::from_uuid(decode_uuid(&session_id, "tool-attempt session id")?);
            let call_id = loom_core::ToolCallId::from_uuid(decode_uuid(
                &tool_call_id,
                "tool-attempt tool-call id",
            )?);
            for attempt in decode_stored_attempts(&attempts)? {
                let activity_id = ActivityId::from_uuid(decode_uuid(
                    &decode_hash_hex(&attempt.activity_id, "tool attempt activity id")?,
                    "tool attempt activity id",
                )?);
                records.push(AgentToolAttemptRecord {
                    run_id,
                    session_id,
                    id: activity_id,
                    call_id,
                    attempt_number: attempt.attempt_number,
                    state: parse_tool_attempt_state(&attempt.state)?,
                    started_at: decode_timestamp(attempt.started_at)?,
                    completed_at: attempt.completed_at.map(decode_timestamp).transpose()?,
                    result: attempt.result,
                });
            }
        }
        records.sort_by(|left, right| {
            left.started_at
                .cmp(&right.started_at)
                .then(left.attempt_number.cmp(&right.attempt_number))
        });
        Ok(records)
    }
}
