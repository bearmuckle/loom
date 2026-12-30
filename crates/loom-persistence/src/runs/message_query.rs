use super::*;

impl FilePersistence {
    /// Loads the newest bounded page of message headers. Use the returned
    /// ordinal as `before_ordinal` to continue toward earlier conversation items.
    pub fn load_run_message_page(
        &self,
        run_id: RunId,
        before_ordinal: Option<u64>,
        limit: usize,
    ) -> Result<Vec<DurableRunMessageHeader>> {
        if !(1..=MAX_RUN_MESSAGE_PAGE_SIZE).contains(&limit) {
            return Err(LoomError::invalid_request(format!(
                "run message page size must be between 1 and {MAX_RUN_MESSAGE_PAGE_SIZE}"
            )));
        }
        if !self.path.exists() {
            return Ok(Vec::new());
        }
        let before_ordinal = before_ordinal
            .map(i64::try_from)
            .transpose()
            .map_err(|_| LoomError::invalid_request("message cursor is out of range"))?;
        let limit = i64::try_from(limit)
            .map_err(|_| LoomError::invalid_request("message page size is out of range"))?;
        let connection = self.connection()?;
        let mut statement = connection
            .prepare(
                "SELECT m.ordinal, m.timeline_ordinal, m.role,
                        COALESCE(
                            (SELECT raw_size FROM content_objects WHERE hash=m.content_hash),
                            0
                        ),
                        m.name, m.tool_call_id, m.tool_calls, m.fragments,
                        m.reasoning_content, m.provider_session
                 FROM run_messages m
                 WHERE m.run_id=?1 AND (?2 IS NULL OR m.ordinal < ?2)
                 ORDER BY m.ordinal DESC LIMIT ?3",
            )
            .map_err(|error| {
                persistence_error(format!("could not prepare run message page: {error}"), true)
            })?;
        let rows = statement
            .query_map(
                params![
                    run_id.as_uuid().as_bytes().as_slice(),
                    before_ordinal,
                    limit
                ],
                |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, i64>(3)?,
                        row.get::<_, Option<String>>(4)?,
                        row.get::<_, Option<Vec<u8>>>(5)?,
                        row.get::<_, String>(6)?,
                        row.get::<_, String>(7)?,
                        row.get::<_, Option<String>>(8)?,
                        row.get::<_, Option<String>>(9)?,
                    ))
                },
            )
            .map_err(|error| {
                persistence_error(format!("could not query run message page: {error}"), true)
            })?;
        rows.map(|row| {
            let (
                ordinal,
                timeline_ordinal,
                role,
                content_bytes,
                name,
                tool_call_id,
                tool_calls,
                fragments,
                reasoning_content,
                provider_session,
            ) = row.map_err(|error| {
                persistence_error(format!("could not read run message header: {error}"), true)
            })?;
            let ordinal = u64::try_from(ordinal).map_err(|_| {
                LoomError::new(
                    ErrorCode::MalformedPayload,
                    "persisted message ordinal is negative",
                    false,
                )
            })?;
            let timeline_ordinal = u64::try_from(timeline_ordinal).map_err(|_| {
                LoomError::new(
                    ErrorCode::MalformedPayload,
                    "persisted message timeline ordinal is negative",
                    false,
                )
            })?;
            let content_bytes = u64::try_from(content_bytes).map_err(|_| {
                LoomError::new(
                    ErrorCode::MalformedPayload,
                    "persisted message content size is negative",
                    false,
                )
            })?;
            let fragment_bytes = fragment_total(&decode_stored_fragments(&fragments)?).unwrap_or(0);
            let tool_calls: Vec<loom_model::ToolCall> =
                serde_json::from_str(&tool_calls).map_err(|error| {
                    LoomError::new(
                        ErrorCode::MalformedPayload,
                        format!("persisted message tool calls are malformed: {error}"),
                        false,
                    )
                })?;
            Ok(DurableRunMessageHeader {
                ordinal,
                timeline_ordinal,
                role: parse_message_role(&role)?,
                content_bytes: content_bytes.max(fragment_bytes),
                name,
                tool_call_id: decode_optional_tool_call_id(tool_call_id)?,
                tool_calls,
                reasoning_content,
                provider_session,
            })
        })
        .collect()
    }

    /// Appends an immutable byte fragment to an assistant message. Repeating an
    /// identical fragment is safe; gaps, overlaps, and conflicting retries fail.
    ///
    /// A streamed assistant turn reaches storage before the run assigns its
    /// finished message a timeline ordinal, so the row this creates claims one
    /// above every item the run already persisted, messages and activities
    /// alike. Without the reservation the row would default to ordinal zero and
    /// collide with the transcript's first message, which made a run restored
    /// from that state hold two timeline items on one ordinal. The run's own
    /// checkpoint replaces the reserved value with the ordained one.
    pub fn append_run_message_fragment(
        &self,
        run_id: RunId,
        session_id: AgentSessionId,
        message_ordinal: u64,
        fragment_ordinal: u64,
        byte_offset: u64,
        content: &[u8],
    ) -> Result<()> {
        if content.is_empty() || content.len() > MAX_MESSAGE_FRAGMENT_BYTES {
            return Err(LoomError::invalid_request(format!(
                "message fragments must contain between 1 and {MAX_MESSAGE_FRAGMENT_BYTES} bytes"
            )));
        }
        if std::str::from_utf8(content).is_err() {
            return Err(LoomError::invalid_request(
                "message fragments must end on UTF-8 character boundaries",
            ));
        }
        let message_ordinal_value = i64::try_from(message_ordinal)
            .map_err(|_| LoomError::invalid_request("message ordinal is out of range"))?;
        let byte_length = u64::try_from(content.len())
            .map_err(|_| LoomError::invalid_request("message fragment is too large"))?;
        byte_offset
            .checked_add(byte_length)
            .ok_or_else(|| LoomError::invalid_request("message byte range overflows"))?;
        let connection = self.connection_for_write()?;
        let transaction = connection.unchecked_transaction().map_err(|error| {
            persistence_error(
                format!("could not begin message fragment transaction: {error}"),
                true,
            )
        })?;
        let owner: Option<Vec<u8>> = transaction
            .query_row(
                "SELECT session_id FROM run_summaries WHERE run_id=?1",
                [run_id.as_uuid().as_bytes().as_slice()],
                |row| row.get(0),
            )
            .optional()
            .map_err(|error| {
                persistence_error(format!("could not verify message run: {error}"), true)
            })?;
        if owner.as_deref() != Some(session_id.as_uuid().as_bytes().as_slice()) {
            return Err(LoomError::new(
                ErrorCode::WorkspaceAccessDenied,
                "message fragment does not belong to the run's session",
                false,
            ));
        }
        let run_id_bytes = run_id.as_uuid().as_bytes();
        let session_id_bytes = session_id.as_uuid().as_bytes();
        transaction
            .execute(
                "INSERT INTO run_messages(
                    run_id, session_id, ordinal, timeline_ordinal, role, content_hash, name,
                    tool_call_id, tool_calls, fragments
                 ) VALUES (
                    ?1, ?2, ?3,
                    (SELECT COALESCE(MAX(timeline_ordinal), -1) + 1 FROM (
                        SELECT timeline_ordinal FROM run_messages WHERE run_id = ?1
                        UNION ALL
                        SELECT timeline_ordinal FROM run_activities WHERE run_id = ?1
                    )),
                    'assistant', NULL, NULL, NULL, '[]', '[]'
                 )
                 ON CONFLICT(run_id, ordinal) DO NOTHING",
                params![
                    run_id_bytes.as_slice(),
                    session_id_bytes.as_slice(),
                    message_ordinal_value
                ],
            )
            .map_err(|error| {
                persistence_error(format!("could not create streamed message: {error}"), true)
            })?;
        let (role, fragments_payload): (String, String) = transaction
            .query_row(
                "SELECT role, fragments FROM run_messages WHERE run_id=?1 AND ordinal=?2",
                params![run_id_bytes.as_slice(), message_ordinal_value],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .map_err(|error| {
                persistence_error(format!("could not verify streamed message: {error}"), true)
            })?;
        if role != "assistant" {
            return Err(LoomError::invalid_request(
                "message fragments can only be appended to assistant messages",
            ));
        }
        let base_size: Option<i64> = transaction
            .query_row(
                "SELECT COALESCE(content.raw_size, 0)
                 FROM run_messages message
                 LEFT JOIN content_objects content ON content.hash=message.content_hash
                 WHERE message.run_id=?1 AND message.ordinal=?2",
                params![run_id_bytes.as_slice(), message_ordinal_value],
                |row| row.get(0),
            )
            .optional()
            .map_err(|error| {
                persistence_error(
                    format!("could not read message content size: {error}"),
                    true,
                )
            })?;
        let base_offset = u64::try_from(base_size.unwrap_or(0)).map_err(|_| {
            LoomError::new(
                ErrorCode::MalformedPayload,
                "persisted message content size is negative",
                false,
            )
        })?;
        let content_hash = store_content(&transaction, content)?;
        let content_hash = encode_hash_hex(&content_hash);
        let mut fragments = decode_stored_fragments(&fragments_payload)?;
        if let Some(existing) = fragments
            .iter()
            .find(|fragment| fragment.fragment_ordinal == fragment_ordinal)
        {
            if existing.byte_offset == byte_offset
                && existing.byte_length == byte_length
                && existing.content_hash == content_hash
            {
                transaction.commit().map_err(|error| {
                    persistence_error(
                        format!("could not commit repeated message fragment: {error}"),
                        true,
                    )
                })?;
                return Ok(());
            }
            return Err(LoomError::invalid_request(
                "message fragment retry conflicts with the committed fragment",
            ));
        }
        let (expected_fragment_ordinal, expected_byte_offset) = fragments
            .iter()
            .max_by_key(|fragment| fragment.fragment_ordinal)
            .map(|tail| {
                (
                    tail.fragment_ordinal.checked_add(1),
                    tail.byte_offset.checked_add(tail.byte_length),
                )
            })
            .unwrap_or((Some(0), Some(base_offset)));
        if expected_fragment_ordinal != Some(fragment_ordinal)
            || expected_byte_offset != Some(byte_offset)
        {
            let expected = format!(
                "fragment {} at byte offset {}",
                expected_fragment_ordinal
                    .map_or_else(|| "overflow".to_owned(), |value| value.to_string()),
                expected_byte_offset
                    .map_or_else(|| "overflow".to_owned(), |value| value.to_string()),
            );
            return Err(LoomError::invalid_request(format!(
                "run {run_id} message {message_ordinal} message fragments must be appended contiguously in order (expected {expected}, got fragment {fragment_ordinal} at byte offset {byte_offset})"
            )));
        }
        fragments.push(StoredFragment {
            fragment_ordinal,
            byte_offset,
            byte_length,
            content_hash,
        });
        fragments.sort_by_key(|fragment| fragment.fragment_ordinal);
        let fragments_payload = serde_json::to_string(&fragments).map_err(|error| {
            persistence_error(
                format!("could not encode message fragments: {error}"),
                false,
            )
        })?;
        transaction
            .execute(
                "UPDATE run_messages SET fragments=?3 WHERE run_id=?1 AND ordinal=?2",
                params![
                    run_id_bytes.as_slice(),
                    message_ordinal_value,
                    fragments_payload
                ],
            )
            .map_err(|error| {
                persistence_error(format!("could not append message fragment: {error}"), true)
            })?;
        transaction.commit().map_err(|error| {
            persistence_error(format!("could not commit message fragment: {error}"), true)
        })
    }

    /// Returns the next sequence and byte offset for appending to an assistant
    /// message, including fragments committed before a process restart.
    pub fn next_run_message_fragment_position(
        &self,
        run_id: RunId,
        message_ordinal: u64,
    ) -> Result<(u64, u64)> {
        let message_ordinal = i64::try_from(message_ordinal)
            .map_err(|_| LoomError::invalid_request("message ordinal is out of range"))?;
        let connection = self.connection()?;
        let payload: Option<String> = connection
            .query_row(
                "SELECT fragments FROM run_messages WHERE run_id=?1 AND ordinal=?2",
                params![run_id.as_uuid().as_bytes().as_slice(), message_ordinal],
                |row| row.get(0),
            )
            .optional()
            .map_err(|error| {
                persistence_error(
                    format!("could not read message fragment cursor: {error}"),
                    true,
                )
            })?;
        if let Some(payload) = payload {
            let mut fragments = decode_stored_fragments(&payload)?;
            fragments.sort_by_key(|fragment| fragment.fragment_ordinal);
            if let Some(tail) = fragments.last() {
                return Ok((
                    tail.fragment_ordinal.checked_add(1).ok_or_else(|| {
                        LoomError::new(
                            ErrorCode::MalformedPayload,
                            "persisted message fragment ordinal is out of range",
                            false,
                        )
                    })?,
                    tail.byte_offset
                        .checked_add(tail.byte_length)
                        .ok_or_else(|| {
                            LoomError::new(
                                ErrorCode::MalformedPayload,
                                "persisted message fragment offset is out of range",
                                false,
                            )
                        })?,
                ));
            }
        }
        let base_size: Option<i64> = connection
            .query_row(
                "SELECT COALESCE(content.raw_size, 0)
                 FROM run_messages message
                 LEFT JOIN content_objects content ON content.hash=message.content_hash
                 WHERE message.run_id=?1 AND message.ordinal=?2",
                params![run_id.as_uuid().as_bytes().as_slice(), message_ordinal],
                |row| row.get(0),
            )
            .optional()
            .map_err(|error| {
                persistence_error(
                    format!("could not read message content size: {error}"),
                    true,
                )
            })?;
        let byte_offset = base_size.unwrap_or(0);
        Ok((
            0,
            u64::try_from(byte_offset).map_err(|_| {
                LoomError::new(
                    ErrorCode::MalformedPayload,
                    "persisted message content size is negative",
                    false,
                )
            })?,
        ))
    }

    /// Reads a bounded byte range from a completed message or its committed
    /// fragments, without returning the rest of the conversation.
    pub fn load_run_message_content_range(
        &self,
        run_id: RunId,
        message_ordinal: u64,
        byte_offset: u64,
        length: usize,
    ) -> Result<Vec<u8>> {
        if length > MAX_CONTENT_RANGE_BYTES {
            return Err(LoomError::invalid_request(format!(
                "message content range exceeds {MAX_CONTENT_RANGE_BYTES} bytes"
            )));
        }
        let message_ordinal = i64::try_from(message_ordinal)
            .map_err(|_| LoomError::invalid_request("message ordinal is out of range"))?;
        let byte_offset_bytes = byte_offset;
        let byte_offset = i64::try_from(byte_offset_bytes)
            .map_err(|_| LoomError::invalid_request("message byte offset is out of range"))?;
        let connection = self.connection()?;
        let content_hash: Option<Vec<u8>> = connection
            .query_row(
                "SELECT content_hash FROM run_messages WHERE run_id=?1 AND ordinal=?2",
                params![run_id.as_uuid().as_bytes().as_slice(), message_ordinal],
                |row| row.get(0),
            )
            .optional()
            .map_err(|error| {
                persistence_error(format!("could not locate message content: {error}"), true)
            })?
            .ok_or_else(|| LoomError::invalid_request("run message does not exist"))?;
        if let Some(content_hash) = content_hash {
            let start = usize::try_from(byte_offset)
                .map_err(|_| LoomError::invalid_request("message byte offset is out of range"))?;
            let content_size: i64 = connection
                .query_row(
                    "SELECT raw_size FROM content_objects WHERE hash=?1",
                    [&content_hash],
                    |row| row.get(0),
                )
                .map_err(|error| {
                    persistence_error(
                        format!("could not read message content size: {error}"),
                        true,
                    )
                })?;
            let content_size = usize::try_from(content_size).map_err(|_| {
                LoomError::new(
                    ErrorCode::MalformedPayload,
                    "persisted message content size is invalid",
                    false,
                )
            })?;
            let mut output = load_content_range(&connection, &content_hash, start, length)?;
            if output.len() < length {
                let content_end = u64::try_from(content_size).map_err(|_| {
                    LoomError::new(
                        ErrorCode::MalformedPayload,
                        "persisted message content is too large",
                        false,
                    )
                })?;
                let fragment_start = byte_offset_bytes.max(content_end);
                output.extend(load_run_message_fragments(
                    &connection,
                    run_id,
                    u64::try_from(message_ordinal).map_err(|_| {
                        LoomError::invalid_request("message ordinal is out of range")
                    })?,
                    fragment_start,
                    length - output.len(),
                )?);
            }
            return Ok(output);
        }
        load_run_message_fragments(
            &connection,
            run_id,
            u64::try_from(message_ordinal)
                .map_err(|_| LoomError::invalid_request("message ordinal is out of range"))?,
            byte_offset_bytes,
            length,
        )
    }

    /// Atomically checkpoints one worker run, its owner filesystem, and the
    /// captured event-feed state without enumerating or pruning other catalogs.
    pub fn save_run_checkpoint(&self, write: DurableRunCheckpointWrite<'_>) -> Result<()> {
        self.save_run_checkpoint_inner(write, None)
    }

    pub(crate) fn save_run_checkpoint_inner(
        &self,
        write: DurableRunCheckpointWrite<'_>,
        project_manager_wait: Option<&ProjectManagerWaitRecord>,
    ) -> Result<()> {
        let run_id = write.summary.snapshot.id;
        if write.session.id != write.summary.snapshot.session_id
            || write
                .activities
                .iter()
                .any(|activity| activity.run_id != run_id)
            || write.filesystem.is_some_and(|filesystem| {
                filesystem.session_id != write.summary.snapshot.session_id
            })
            || write
                .message_delta
                .is_some_and(|delta| delta.reset && delta.start_ordinal != 0)
        {
            return Err(LoomError::invalid_request(
                "run checkpoint records must belong to the same run and session, and transcript resets must start at ordinal zero",
            ));
        }
        let summaries = BTreeMap::from([(run_id, write.summary.clone())]);
        let runtime_configs = BTreeMap::from([(run_id, write.runtime_config.clone())]);
        let context_checkpoints = BTreeMap::from([(run_id, write.context_checkpoint.cloned())]);
        let plans = BTreeMap::from([(run_id, write.plan.clone())]);
        let connection = self.connection_for_write()?;
        let transaction = connection.unchecked_transaction().map_err(|error| {
            persistence_error(
                format!("could not begin run checkpoint transaction: {error}"),
                true,
            )
        })?;
        let messages = if let Some(delta) = write.message_delta {
            if delta.reset {
                transaction
                    .execute(
                        "DELETE FROM run_messages WHERE run_id=?1",
                        [run_id.as_uuid().as_bytes().as_slice()],
                    )
                    .map_err(|error| {
                        persistence_error(format!("could not reset run transcript: {error}"), true)
                    })?;
            }
            BTreeMap::from([(run_id, delta.messages.clone())])
        } else {
            BTreeMap::from([(run_id, write.messages.to_vec())])
        };
        let message_offsets = write.message_delta.map(|delta| {
            BTreeMap::from([(run_id, if delta.reset { 0 } else { delta.start_ordinal })])
        });
        let activities = BTreeMap::from([(run_id, write.activities.to_vec())]);
        save_session_checkpoint_row(&transaction, write.session, write.session_next_sequence)?;
        save_run_summary_rows(&transaction, &summaries)?;
        save_run_attempt_rows(&transaction, &summaries)?;
        save_run_execution_state_rows(&transaction, &summaries)?;
        if write
            .summary
            .execution_state
            .as_ref()
            .is_some_and(|execution| execution.pending_project_join.is_none())
        {
            transaction
                .execute(
                    "UPDATE project_manager_waits
                     SET status='consumed', updated_at=MAX(updated_at, ?3)
                     WHERE run_id=?1 AND attempt_id=?2 AND status='resuming'",
                    params![
                        run_id.as_uuid().as_bytes().as_slice(),
                        write
                            .summary
                            .snapshot
                            .attempt_id
                            .as_uuid()
                            .as_bytes()
                            .as_slice(),
                        encode_timestamp(write.summary.snapshot.updated_at)?,
                    ],
                )
                .map_err(|error| {
                    persistence_error(
                        format!("could not consume completed project manager wait: {error}"),
                        true,
                    )
                })?;
        }
        save_run_runtime_config_rows(&transaction, &runtime_configs)?;
        save_run_context_checkpoint_rows(&transaction, &context_checkpoints)?;
        save_run_plan_rows(&transaction, &plans, Some(&summaries))?;
        if let Some(activity_deltas) = write.activity_deltas {
            save_run_activity_deltas(&transaction, run_id, activity_deltas, &summaries)?;
        } else {
            save_run_activity_rows(&transaction, &activities)?;
            save_run_tool_rows(&transaction, &activities, Some(&summaries))?;
        }
        if let Some(wait) = project_manager_wait {
            create_project_manager_wait_on(&transaction, wait)?;
        }
        save_run_message_rows(
            &transaction,
            &messages,
            message_offsets.as_ref(),
            write.message_delta.is_none(),
        )?;
        if let Some(filesystem) = write.filesystem {
            save_filesystem_records(&transaction, std::slice::from_ref(filesystem))?;
        }
        if write.prune_feed {
            save_feed_rows(&transaction, write.feed)?;
        } else {
            save_feed_rows_incremental(&transaction, write.feed)?;
        }
        // Content garbage collection runs once per checkpoint transaction, so
        // candidates staged by any of the row writes above are collected in
        // the same commit instead of on the next write.
        collect_unused_content(&transaction, MAX_CONTENT_GC_CANDIDATES_PER_WRITE)?;
        transaction.commit().map_err(|error| {
            persistence_error(
                format!("could not commit run checkpoint transaction: {error}"),
                true,
            )
        })
    }
}
