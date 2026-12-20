//! View tests, one file per focused area.
//!
//! # Leave no polling behind
//!
//! A view test that ends with an active run, or with a session the view
//! follows, leaves a session event poll scheduled. That cadence waits on the
//! executor timer, which the test app only moves when a test asks it to, so it
//! does not run after the test body; a test that advances the clock must first
//! clear the run (`view.active_run_id = None;` `view.run_state = None;`) or
//! stop following the session, and `session_follow_tests.rs` shows both. The
//! project tree's workspace feed poll waits on that timer as well, so a test
//! that leaves a project with live children behind arms a cadence the clock
//! never advances.

use super::*;

mod accessibility_tests;
mod agent_question_tests;
mod archived_session_tests;
mod collaboration_tests;
mod connectivity_tests;
mod conversation_open_tests;
mod covering_surface_tests;
mod destructive_approval_tests;
mod dialog_layout_tests;
mod disconnected_screen_render_tests;
mod display_helper_tests;
mod event_resync_tests;
mod github_sign_in_tests;
mod goal_tests;
mod lifecycle_source_action_tests;
mod live_tree_tests;
mod local_source_path_tests;
mod loom_mark_tests;
mod loom_view_render_tests;
mod migration_tests;
mod new_project_pane_tests;
mod notification_tests;
mod offline_tests;
mod pairing_tests;
mod policy_decision_tests;
mod project_action_tests;
mod project_activity_tests;
mod project_list_tests;
mod provider_control_tests;
mod provider_error_tests;
mod provider_mode_tests;
mod render_state_tests;
mod responsive_layout_tests;
mod review_path_tests;
mod review_project_action_tests;
mod run_state_consistency_tests;
mod session_follow_tests;
mod session_header_render_tests;
mod session_load_tests;
mod session_name_tests;
mod session_reference_tests;
mod session_run_action_tests;
mod session_switch_tests;
mod settings_workers_tests;
mod sidebar_navigation_tests;
mod startup_tests;
mod state_toggle_tests;
mod sub_project_tests;
mod tool_detail_tests;
mod touch_keyboard_tests;
mod transcript_action_tests;
mod transcript_paging_tests;
#[cfg(feature = "visual-tests")]
mod visual_render_tests;
mod worker_failure_tests;
mod worker_node_tests;
mod worker_project_tests;
mod worker_resume_tests;

/// Selects a settings page the way its page list does: through the settings
/// layout's state, which the view's section follows.
pub(super) fn select_settings_page(view: &Entity<LoomView>, page_ix: usize, cx: &mut App) {
    let state = view
        .read(cx)
        .settings_state
        .clone()
        .expect("the settings state exists once the view has rendered");
    state.update(cx, |state, cx| {
        state.set_selected_index(
            gpui_kit::component::setting::SelectIndex {
                page_ix,
                group_ix: None,
            },
            cx,
        );
    });
}
