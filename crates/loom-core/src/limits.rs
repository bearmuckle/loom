use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct SessionLimits {
    pub max_duration_ms: Option<u64>,
    pub max_input_tokens: Option<u64>,
    pub max_output_tokens: Option<u64>,
    pub max_tool_calls: Option<u64>,
    pub max_cost_micros: Option<u64>,
}

impl SessionLimits {
    pub fn is_unlimited(&self) -> bool {
        self.max_duration_ms.is_none()
            && self.max_input_tokens.is_none()
            && self.max_output_tokens.is_none()
            && self.max_tool_calls.is_none()
            && self.max_cost_micros.is_none()
    }
}

/// The token usage of the read-only decision model (Jev).
///
/// Jev is not the chat model: its tokens are billed and counted apart, so a
/// person can see what the advisory calls cost without having to subtract them
/// from the conversation's own totals. The bucket is empty until a `decide`
/// call is answered.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct DeciderUsage {
    /// The decision model the service reported serving, as it named it. It may
    /// be a version instead of the alias that was asked for, so it is recorded
    /// from the answer rather than from configuration.
    #[serde(default)]
    pub model: String,
    /// How many `decide` calls were answered and counted. A call that failed
    /// leaves the bucket untouched, because it reported no usage.
    #[serde(default)]
    pub calls: u64,
    #[serde(default)]
    pub input_tokens: u64,
    #[serde(default)]
    pub output_tokens: u64,
    #[serde(default)]
    pub cached_input_tokens: u64,
    /// Set when the payload carried no `decider` bucket at all, which is what
    /// a server older than Jev accounting sends. The counts are then unknown
    /// rather than zero. Never serialized.
    #[serde(skip)]
    pub unreported: bool,
}

impl DeciderUsage {
    /// The bucket a usage snapshot decodes to when its payload has no
    /// `decider` field.
    /// Longest decider model name kept, in bytes. The name comes from the
    /// decision service's reply, and the persisted run summary rejects a longer
    /// one, which would stop the run's summary from being saved.
    pub const MAX_MODEL_BYTES: usize = 4096;

    /// `model` cut to [`Self::MAX_MODEL_BYTES`] at a character boundary.
    fn bounded_model(model: &str) -> String {
        let mut end = model.len().min(Self::MAX_MODEL_BYTES);
        while !model.is_char_boundary(end) {
            end -= 1;
        }
        model[..end].to_owned()
    }

    pub fn unreported() -> Self {
        Self {
            unreported: true,
            ..Self::default()
        }
    }
    /// Adds one answered call. The model is overwritten rather than appended to,
    /// because a run pins one decider and a replaced version is the newer fact.
    pub fn add_call(
        &mut self,
        model: &str,
        input_tokens: u64,
        output_tokens: u64,
        cached_input_tokens: u64,
    ) {
        if !model.trim().is_empty() {
            self.model = Self::bounded_model(model);
        }
        self.calls = self.calls.saturating_add(1);
        self.input_tokens = self.input_tokens.saturating_add(input_tokens);
        self.output_tokens = self.output_tokens.saturating_add(output_tokens);
        self.cached_input_tokens = self.cached_input_tokens.saturating_add(cached_input_tokens);
    }

    /// Adds another bucket's totals, keeping the newest non-empty model name.
    pub fn absorb(&mut self, other: &Self) {
        if !other.model.trim().is_empty() {
            self.model = Self::bounded_model(&other.model);
        }
        self.calls = self.calls.saturating_add(other.calls);
        self.input_tokens = self.input_tokens.saturating_add(other.input_tokens);
        self.output_tokens = self.output_tokens.saturating_add(other.output_tokens);
        self.cached_input_tokens = self
            .cached_input_tokens
            .saturating_add(other.cached_input_tokens);
    }

    /// Whether anything was counted, which is what decides if the bucket is
    /// shown at all.
    pub fn is_empty(&self) -> bool {
        self.calls == 0
    }

    pub fn total_tokens(&self) -> u64 {
        self.input_tokens.saturating_add(self.output_tokens)
    }
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct UsageSnapshot {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cached_input_tokens: u64,
    pub tool_calls: u64,
    pub cost_micros: u64,
    pub elapsed_ms: u64,
    /// Jev's own tokens, counted apart from the chat model's. A payload
    /// without the field decodes as [`DeciderUsage::unreported`].
    #[serde(default = "DeciderUsage::unreported")]
    pub decider: DeciderUsage,
}

impl UsageSnapshot {
    pub fn add_tokens(&mut self, input_tokens: u64, output_tokens: u64, cached_input_tokens: u64) {
        self.input_tokens = self.input_tokens.saturating_add(input_tokens);
        self.output_tokens = self.output_tokens.saturating_add(output_tokens);
        self.cached_input_tokens = self.cached_input_tokens.saturating_add(cached_input_tokens);
    }

    /// Counts one answered `decide` call in its own bucket, so the chat model's
    /// totals and the session limits keep measuring the chat model.
    pub fn add_decider(
        &mut self,
        model: &str,
        input_tokens: u64,
        output_tokens: u64,
        cached_input_tokens: u64,
    ) {
        self.decider
            .add_call(model, input_tokens, output_tokens, cached_input_tokens);
    }

    pub fn add_tool_call(&mut self) {
        self.tool_calls = self.tool_calls.saturating_add(1);
    }

    pub fn add_cost_micros(&mut self, cost_micros: u64) {
        self.cost_micros = self.cost_micros.saturating_add(cost_micros);
    }

    pub fn total_tokens(&self) -> u64 {
        self.input_tokens.saturating_add(self.output_tokens)
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LimitKind {
    Duration,
    ContextTokens,
    InputTokens,
    OutputTokens,
    ToolCalls,
    Cost,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct LimitStatus {
    pub limits: SessionLimits,
    pub usage: UsageSnapshot,
    pub exceeded: Vec<LimitKind>,
}

impl LimitStatus {
    pub fn new(limits: SessionLimits, usage: UsageSnapshot) -> Self {
        let mut exceeded = Vec::new();
        if limits
            .max_duration_ms
            .is_some_and(|limit| usage.elapsed_ms >= limit)
        {
            exceeded.push(LimitKind::Duration);
        }
        if limits
            .max_input_tokens
            .is_some_and(|limit| usage.input_tokens >= limit)
        {
            exceeded.push(LimitKind::InputTokens);
        }
        if limits
            .max_output_tokens
            .is_some_and(|limit| usage.output_tokens >= limit)
        {
            exceeded.push(LimitKind::OutputTokens);
        }
        if limits
            .max_tool_calls
            .is_some_and(|limit| usage.tool_calls >= limit)
        {
            exceeded.push(LimitKind::ToolCalls);
        }
        if limits
            .max_cost_micros
            .is_some_and(|limit| usage.cost_micros >= limit)
        {
            exceeded.push(LimitKind::Cost);
        }
        Self {
            limits,
            usage,
            exceeded,
        }
    }

    pub fn is_exceeded(&self) -> bool {
        !self.exceeded.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn usage_counts_saturate_and_unlimited_limits_are_detected() {
        assert!(SessionLimits::default().is_unlimited());
        assert!(
            !SessionLimits {
                max_cost_micros: Some(1),
                ..Default::default()
            }
            .is_unlimited()
        );
        let mut usage = UsageSnapshot {
            input_tokens: u64::MAX,
            tool_calls: u64::MAX,
            cost_micros: u64::MAX,
            ..Default::default()
        };
        usage.add_tokens(1, 4, 2);
        usage.add_tool_call();
        usage.add_cost_micros(1);
        assert_eq!(usage.input_tokens, u64::MAX);
        assert_eq!(usage.tool_calls, u64::MAX);
        assert_eq!(usage.cost_micros, u64::MAX);
        assert_eq!(usage.total_tokens(), u64::MAX);
        assert_eq!(usage.cached_input_tokens, 2);
    }

    #[test]
    fn a_usage_payload_without_a_decider_bucket_is_unreported() {
        let old: UsageSnapshot = serde_json::from_str(
            r#"{"input_tokens":1,"output_tokens":2,"cached_input_tokens":0,"tool_calls":0,"cost_micros":0,"elapsed_ms":0}"#,
        )
        .unwrap();
        assert!(old.decider.unreported);

        let new: UsageSnapshot = serde_json::from_str(
            r#"{"input_tokens":1,"output_tokens":2,"cached_input_tokens":0,"tool_calls":0,"cost_micros":0,"elapsed_ms":0,"decider":{"calls":0}}"#,
        )
        .unwrap();
        assert!(!new.decider.unreported);
        assert!(!UsageSnapshot::default().decider.unreported);
        let encoded = serde_json::to_value(DeciderUsage::unreported()).unwrap();
        assert!(encoded.get("unreported").is_none());
    }

    #[test]
    fn a_decider_model_name_is_cut_to_the_stored_limit() {
        let mut usage = DeciderUsage::default();
        // A multi-byte character straddles the limit, so the cut moves back to
        // the character boundary instead of splitting it.
        let long = format!(
            "{}é{}",
            "a".repeat(DeciderUsage::MAX_MODEL_BYTES - 1),
            "b".repeat(10)
        );
        usage.add_call(&long, 1, 1, 0);
        assert_eq!(usage.model.len(), DeciderUsage::MAX_MODEL_BYTES - 1);
        assert!(usage.model.bytes().all(|byte| byte == b'a'));

        let mut total = DeciderUsage::default();
        let other = DeciderUsage {
            model: "x".repeat(DeciderUsage::MAX_MODEL_BYTES + 5),
            calls: 1,
            ..DeciderUsage::default()
        };
        total.absorb(&other);
        assert_eq!(total.model.len(), DeciderUsage::MAX_MODEL_BYTES);

        usage.add_call("jev-1.13", 0, 0, 0);
        assert_eq!(usage.model, "jev-1.13");
    }

    #[test]
    fn decider_usage_is_counted_apart_from_the_chat_model() {
        let mut usage = UsageSnapshot::default();
        assert!(usage.decider.is_empty());
        usage.add_decider("jev-1.13", 12, 3, 1);
        usage.add_decider("jev-1.14", 20, 4, 0);

        // The chat model's totals, and therefore the session limits that read
        // them, are untouched by a decision call.
        assert_eq!(usage.input_tokens, 0);
        assert_eq!(usage.output_tokens, 0);
        assert_eq!(usage.total_tokens(), 0);

        assert_eq!(usage.decider.calls, 2);
        assert_eq!(usage.decider.model, "jev-1.14");
        assert_eq!(usage.decider.input_tokens, 32);
        assert_eq!(usage.decider.output_tokens, 7);
        assert_eq!(usage.decider.cached_input_tokens, 1);
        assert_eq!(usage.decider.total_tokens(), 39);
    }

    #[test]
    fn a_blank_model_name_never_clears_the_recorded_one() {
        let mut decider = DeciderUsage::default();
        decider.add_call("jev-1.13", 1, 1, 0);
        decider.add_call("   ", 2, 2, 0);

        assert_eq!(decider.model, "jev-1.13");
        assert_eq!(decider.calls, 2);
        assert_eq!(decider.total_tokens(), 6);
    }

    #[test]
    fn a_session_bucket_sums_the_runs_and_keeps_a_named_model() {
        let mut session = DeciderUsage::default();
        session.absorb(&DeciderUsage {
            model: "jev-1.13".to_owned(),
            calls: 2,
            input_tokens: 30,
            output_tokens: 6,
            cached_input_tokens: 0,
            unreported: false,
        });
        // A session total that sums several runs may carry no model name, which
        // must not clear the one a run named.
        session.absorb(&DeciderUsage {
            calls: 1,
            input_tokens: 5,
            output_tokens: 1,
            ..Default::default()
        });

        assert_eq!(session.model, "jev-1.13");
        assert_eq!(session.calls, 3);
        assert_eq!(session.input_tokens, 35);
        assert_eq!(session.total_tokens(), 42);
    }

    #[test]
    fn limit_status_checks_duration_and_each_usage_budget() {
        let status = LimitStatus::new(
            SessionLimits {
                max_duration_ms: Some(5),
                max_input_tokens: Some(3),
                max_output_tokens: Some(4),
                max_tool_calls: Some(2),
                max_cost_micros: Some(9),
            },
            UsageSnapshot {
                elapsed_ms: 5,
                input_tokens: 3,
                output_tokens: 4,
                tool_calls: 2,
                cost_micros: 9,
                ..Default::default()
            },
        );
        assert_eq!(
            status.exceeded,
            vec![
                LimitKind::Duration,
                LimitKind::InputTokens,
                LimitKind::OutputTokens,
                LimitKind::ToolCalls,
                LimitKind::Cost,
            ]
        );
        assert!(status.is_exceeded());
        assert!(
            !LimitStatus::new(SessionLimits::default(), UsageSnapshot::default()).is_exceeded()
        );
    }

    #[test]
    fn limit_status_reports_each_explicitly_exceeded_budget() {
        let limits = SessionLimits {
            max_input_tokens: Some(2),
            max_tool_calls: Some(1),
            ..Default::default()
        };
        let usage = UsageSnapshot {
            input_tokens: 2,
            tool_calls: 1,
            ..Default::default()
        };

        let status = LimitStatus::new(limits, usage);

        assert_eq!(
            status.exceeded,
            vec![LimitKind::InputTokens, LimitKind::ToolCalls]
        );
    }
}
