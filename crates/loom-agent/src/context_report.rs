//! When a step's context inspection is worth an event.
//!
//! A run assembles context every step, and most steps move the totals by less
//! than a display can show. Only a visible change is journaled and streamed;
//! `InspectAgentContext` always answers with the latest inspection.

use loom_context::ContextInspection;

/// The share of the input budget, in percent, the totals must move by.
const VISIBLE_STEP_PERCENT: u64 = 1;

/// Whether `next` differs visibly from the last reported inspection.
pub(crate) fn is_visible_change(
    reported: Option<&ContextInspection>,
    next: &ContextInspection,
) -> bool {
    let Some(reported) = reported else {
        return true;
    };
    if reported.budget != next.budget
        || reported.compacted != next.compacted
        || covered_history(reported) != covered_history(next)
    {
        return true;
    }
    let basis = next
        .budget
        .effective_input_tokens
        .or(next.budget.context_window)
        .unwrap_or(reported.included_tokens);
    let step = (basis.saturating_mul(VISIBLE_STEP_PERCENT) / 100).max(1);
    reported.included_tokens.abs_diff(next.included_tokens) >= step
        || reported.omitted_tokens.abs_diff(next.omitted_tokens) >= step
}

/// What a compaction summary covers; a new value means a compaction happened.
fn covered_history(inspection: &ContextInspection) -> Option<(usize, &str)> {
    inspection
        .summary
        .as_ref()
        .map(|summary| (summary.source_message_count, summary.source_digest.as_str()))
}

#[cfg(test)]
mod tests {
    use loom_core::{ContextBudget, ContextSummary, Timestamp};

    use super::*;

    fn inspection(included: u64) -> ContextInspection {
        ContextInspection {
            items: Vec::new(),
            total_tokens: included,
            included_tokens: included,
            omitted_tokens: 0,
            budget: ContextBudget {
                context_window: Some(20_000),
                requested_input_tokens: None,
                reserved_output_tokens: 0,
                effective_input_tokens: Some(10_000),
            },
            compacted: false,
            summary: None,
        }
    }

    #[test]
    fn the_first_inspection_and_visible_moves_are_reported() {
        let first = inspection(1_000);
        assert!(is_visible_change(None, &first));
        assert!(!is_visible_change(Some(&first), &inspection(1_099)));
        assert!(is_visible_change(Some(&first), &inspection(1_100)));
        assert!(is_visible_change(Some(&first), &inspection(900)));
        let mut omitted = inspection(1_000);
        omitted.omitted_tokens = 100;
        assert!(is_visible_change(Some(&first), &omitted));
    }

    #[test]
    fn budget_and_compaction_changes_are_reported() {
        let first = inspection(1_000);
        let mut budget = inspection(1_000);
        budget.budget.effective_input_tokens = Some(20_000);
        assert!(is_visible_change(Some(&first), &budget));
        let mut compacted = inspection(1_000);
        compacted.compacted = true;
        assert!(is_visible_change(Some(&first), &compacted));
        let mut summarized = compacted.clone();
        summarized.summary = Some(ContextSummary {
            text: "earlier".to_owned(),
            source_message_count: 4,
            projection_version: 1,
            source_digest: "digest".to_owned(),
            created_at: Timestamp::from_unix_millis(1),
        });
        assert!(is_visible_change(Some(&compacted), &summarized));
        assert!(!is_visible_change(Some(&summarized), &summarized));
    }

    #[test]
    fn without_a_budget_the_reported_total_is_the_basis() {
        let mut first = inspection(1_000);
        first.budget.effective_input_tokens = None;
        first.budget.context_window = None;
        let mut next = first.clone();
        next.included_tokens = 1_009;
        assert!(!is_visible_change(Some(&first), &next));
        next.included_tokens = 1_010;
        assert!(is_visible_change(Some(&first), &next));
    }
}
