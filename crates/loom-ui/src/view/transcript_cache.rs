//! Bounded client cache of transcript pages.
//!
//! Reopening a session or scrolling back over it need not fetch a page the
//! client already has. Two kinds of page are safe to keep:
//!
//! - An older page, requested with `before_ordinal`, covers messages that are
//!   already durable and never change.
//! - The newest page is kept under the durable event cursor it was read at, or
//!   under the run's `updated_at` once it has finished when the client holds no
//!   cursor. Every durable change to a run appends an event, so the same cursor
//!   names the same page: a run that is still working invalidates its newest
//!   page with each new message instead of hiding it from the cache.
//!
//! The cache is bounded by page count and by the serialized size of what it
//! holds, and the least recently used page goes first.
//!
//! It also survives a restart of the client or a reload of the browser page:
//! what it holds is written to this device's storage (see `transcript_store`)
//! and read back at start. A page is only ever served for the run, cursor, and
//! stream epoch it was read at, so a stale page cannot be shown for a changed
//! run, and a page older than [`MAX_CACHED_AGE_MS`] is dropped, bounding how
//! long a conversation lingers on the device.

use std::collections::VecDeque;

use loom_core::{AgentSessionId, EventSequence, RunId, Timestamp};
use loom_model::{AgentRunSnapshot, AgentRunState};
use loom_protocol::ActivityDetail;
use serde::{Deserialize, Serialize};

use super::TranscriptPage;

/// The most pages kept.
pub(super) const MAX_CACHED_PAGES: usize = 64;
/// The most serialized message bytes kept across every page.
pub(super) const MAX_CACHED_BYTES: usize = 8 * 1024 * 1024;
/// How long a page may be kept, measured from when it was read. A conversation
/// is not left on the device indefinitely, and a page this old is cheap to
/// fetch again.
pub(super) const MAX_CACHED_AGE_MS: u64 = 30 * 24 * 60 * 60 * 1000;
/// The most serialized bytes written to storage. A browser keeps this in
/// `localStorage`, whose quota is a few MiB for the whole origin.
#[cfg(target_family = "wasm")]
pub(super) const MAX_STORED_BYTES: usize = 2 * 1024 * 1024;
#[cfg(not(target_family = "wasm"))]
pub(super) const MAX_STORED_BYTES: usize = MAX_CACHED_BYTES;
/// The layout of the stored cache; a different one is ignored, not migrated.
const STORED_VERSION: u32 = 1;

/// Which page a lookup names.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(super) struct PageKey {
    pub(super) session_id: AgentSessionId,
    pub(super) run_id: RunId,
    /// `None` is the newest page.
    pub(super) before_ordinal: Option<u64>,
    pub(super) activity_detail: ActivityDetail,
}

/// Why a newest page is still the one the worker would answer with now.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(super) enum PageRevision {
    /// The durable event cursor and stream epoch the page was read at.
    Cursor {
        stream_epoch: Option<String>,
        sequence: EventSequence,
    },
    /// The run's `updated_at` once it had finished.
    Settled(Timestamp),
}

/// The revision of a newest page: the cursor it was read at, or the run's
/// settled `updated_at` for a run the client has no cursor for.
pub(super) fn newest_page_revision(
    cursor: Option<EventSequence>,
    stream_epoch: Option<String>,
    run: Option<&AgentRunSnapshot>,
    run_id: RunId,
) -> Option<PageRevision> {
    cursor
        .map(|sequence| PageRevision::Cursor {
            stream_epoch,
            sequence,
        })
        .or_else(|| settled_revision(run, run_id).map(PageRevision::Settled))
}

/// The run's `updated_at` when it has finished, which is when its newest page
/// may be cached. `None` while the run is still working, or when `run` is not
/// the run the page belongs to.
fn settled_revision(run: Option<&AgentRunSnapshot>, run_id: RunId) -> Option<Timestamp> {
    let run = run.filter(|run| run.id == run_id)?;
    matches!(
        run.state,
        AgentRunState::Completed | AgentRunState::Failed | AgentRunState::Cancelled
    )
    .then_some(run.updated_at)
}

struct Entry {
    key: PageKey,
    /// The revision the page was read at; only set for a newest page.
    revision: Option<PageRevision>,
    bytes: usize,
    /// When the page was read, in Unix milliseconds.
    saved_at: u64,
    page: TranscriptPage,
}

/// The cache as it is written to storage, most recently used page first.
#[derive(Debug, Default, Deserialize, Serialize)]
pub(crate) struct StoredCache {
    version: u32,
    entries: Vec<StoredEntry>,
}

#[derive(Debug, Deserialize, Serialize)]
struct StoredEntry {
    key: PageKey,
    revision: Option<PageRevision>,
    saved_at: u64,
    page: TranscriptPage,
}

fn now_millis() -> u64 {
    Timestamp::now().as_unix_millis()
}

/// Least-recently-used page cache; the front is the most recent.
#[derive(Default)]
pub(super) struct TranscriptPageCache {
    entries: VecDeque<Entry>,
    bytes: usize,
    /// Set when what is stored no longer matches what is held.
    dirty: bool,
    #[cfg(test)]
    hits: usize,
}

impl TranscriptPageCache {
    /// The cache a previous run of the client left on this device, or an empty
    /// one. Tests never read device storage.
    pub(super) fn load() -> Self {
        #[cfg(not(test))]
        if let Some(stored) = super::transcript_store::load() {
            return Self::from_stored(stored, now_millis());
        }
        Self::default()
    }

    /// Rebuilds a cache from what was stored, keeping the order and applying
    /// every limit again, so a file written under other limits, or edited by
    /// hand, cannot grow the cache past them.
    pub(super) fn from_stored(stored: StoredCache, now: u64) -> Self {
        let mut cache = Self::default();
        if stored.version != STORED_VERSION {
            return cache;
        }
        for entry in stored.entries {
            if now.saturating_sub(entry.saved_at) > MAX_CACHED_AGE_MS {
                continue;
            }
            let Ok(encoded) = serde_json::to_vec(&entry.page.0) else {
                continue;
            };
            let bytes = encoded.len();
            let newest = entry.key.before_ordinal.is_none();
            // A newest page without a revision could never be served.
            if bytes > MAX_CACHED_BYTES || (newest && entry.revision.is_none()) {
                continue;
            }
            if cache.entries.len() >= MAX_CACHED_PAGES || cache.bytes + bytes > MAX_CACHED_BYTES {
                break;
            }
            cache.bytes += bytes;
            cache.entries.push_back(Entry {
                key: entry.key,
                revision: entry.revision,
                bytes,
                saved_at: entry.saved_at,
                page: entry.page,
            });
        }
        cache
    }

    /// What to write to storage: the most recently used pages that are still
    /// young enough and fit in `max_bytes`.
    pub(super) fn to_stored(&self, now: u64, max_bytes: usize) -> StoredCache {
        let mut bytes = 0;
        let mut entries = Vec::new();
        for entry in &self.entries {
            if now.saturating_sub(entry.saved_at) > MAX_CACHED_AGE_MS {
                continue;
            }
            if bytes + entry.bytes > max_bytes {
                break;
            }
            bytes += entry.bytes;
            entries.push(StoredEntry {
                key: entry.key,
                revision: entry.revision.clone(),
                saved_at: entry.saved_at,
                page: entry.page.clone(),
            });
        }
        StoredCache {
            version: STORED_VERSION,
            entries,
        }
    }

    /// Whether storage is out of date, clearing the mark.
    pub(super) fn take_dirty(&mut self) -> bool {
        std::mem::take(&mut self.dirty)
    }

    /// Forgets every page.
    pub(super) fn clear(&mut self) {
        self.entries.clear();
        self.bytes = 0;
        self.dirty = true;
    }

    /// The cached page for `key`. A newest page is returned only for the
    /// `revision` it was stored with, and never when `revision` is `None`.
    pub(super) fn get(
        &mut self,
        key: &PageKey,
        revision: Option<&PageRevision>,
    ) -> Option<TranscriptPage> {
        if key.before_ordinal.is_none() && revision.is_none() {
            return None;
        }
        let index = self.entries.iter().position(|entry| {
            entry.key == *key && entry.revision.as_ref() == revision_for(key, revision)
        })?;
        let entry = self.entries.remove(index)?;
        let page = entry.page.clone();
        self.entries.push_front(entry);
        #[cfg(test)]
        {
            self.hits += 1;
        }
        Some(page)
    }

    /// Keeps `page` for `key`, unless it is a newest page of a run that is
    /// still working or it alone exceeds the byte budget.
    pub(super) fn insert(
        &mut self,
        key: PageKey,
        revision: Option<PageRevision>,
        page: &TranscriptPage,
    ) {
        if key.before_ordinal.is_none() && revision.is_none() {
            return;
        }
        let Ok(encoded) = serde_json::to_vec(&page.0) else {
            return;
        };
        let bytes = encoded.len();
        if bytes > MAX_CACHED_BYTES {
            return;
        }
        let revision = revision_for(&key, revision.as_ref()).cloned();
        if let Some(index) = self
            .entries
            .iter()
            .position(|entry| entry.key == key && entry.revision == revision)
            && let Some(old) = self.entries.remove(index)
        {
            self.bytes -= old.bytes;
        }
        // A newer revision of the same newest page replaces the old one.
        if key.before_ordinal.is_none() {
            self.retain(|entry| entry.key != key);
        }
        self.entries.push_front(Entry {
            key,
            revision,
            bytes,
            saved_at: now_millis(),
            page: page.clone(),
        });
        self.bytes += bytes;
        self.dirty = true;
        while self.entries.len() > MAX_CACHED_PAGES || self.bytes > MAX_CACHED_BYTES {
            let Some(evicted) = self.entries.pop_back() else {
                break;
            };
            self.bytes -= evicted.bytes;
        }
    }

    /// Drops every page of `session_id`, for a session that was archived or
    /// deleted.
    pub(super) fn forget_session(&mut self, session_id: AgentSessionId) {
        let before = self.entries.len();
        self.retain(|entry| entry.key.session_id != session_id);
        self.dirty |= self.entries.len() != before;
    }

    fn retain(&mut self, mut keep: impl FnMut(&Entry) -> bool) {
        self.entries.retain(|entry| keep(entry));
        self.bytes = self.entries.iter().map(|entry| entry.bytes).sum();
    }

    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.entries.len()
    }

    #[cfg(test)]
    pub(super) fn bytes(&self) -> usize {
        self.bytes
    }

    #[cfg(test)]
    pub(super) fn hits(&self) -> usize {
        self.hits
    }
}

/// An older page does not change, so it carries no revision.
fn revision_for<'a>(key: &PageKey, revision: Option<&'a PageRevision>) -> Option<&'a PageRevision> {
    if key.before_ordinal.is_none() {
        revision
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use loom_model::{MessageRole, ModelMessage};

    use super::*;

    /// The session every test key shares unless it sets its own.
    static SESSION: std::sync::LazyLock<AgentSessionId> =
        std::sync::LazyLock::new(AgentSessionId::new);

    fn key(run_id: RunId, before_ordinal: Option<u64>) -> PageKey {
        PageKey {
            session_id: *SESSION,
            run_id,
            before_ordinal,
            activity_detail: ActivityDetail::default(),
        }
    }

    fn page(n: u64) -> TranscriptPage {
        (Vec::new(), Some(n), false)
    }

    fn big_page(n: u64, text_len: usize) -> TranscriptPage {
        (
            vec![(
                n,
                n,
                ModelMessage::new(MessageRole::User, "x".repeat(text_len)),
            )],
            Some(n),
            true,
        )
    }

    fn at(millis: u64) -> PageRevision {
        PageRevision::Settled(Timestamp::from_unix_millis(millis))
    }

    fn cursor(sequence: u64) -> PageRevision {
        PageRevision::Cursor {
            stream_epoch: Some("epoch".to_owned()),
            sequence: EventSequence::new(sequence),
        }
    }

    fn run_snapshot(id: RunId, state: AgentRunState, updated_at: u64) -> AgentRunSnapshot {
        AgentRunSnapshot {
            id,
            attempt_id: loom_core::RunAttemptId::new(),
            control_revision: 1,
            session_id: *SESSION,
            task: "task".to_owned(),
            jev: None,
            model: loom_model::ModelId::new("deterministic/demo"),
            state,
            started_at: Timestamp::from_unix_millis(1),
            updated_at: Timestamp::from_unix_millis(updated_at),
            completed_at: None,
            summary: None,
            evidence: Vec::new(),
            approval_policy: None,
        }
    }

    #[test]
    fn the_newest_page_needs_a_settled_run() {
        let run = RunId::new();
        let mut cache = TranscriptPageCache::default();
        cache.insert(key(run, None), None, &page(1));
        assert_eq!(cache.len(), 0, "a run with no revision is not kept");
        assert!(cache.get(&key(run, None), None).is_none());

        cache.insert(key(run, None), Some(at(10)), &page(1));
        assert_eq!(cache.len(), 1);
        assert_eq!(cache.get(&key(run, None), Some(&at(10))), Some(page(1)));
        assert!(
            cache.get(&key(run, None), None).is_none(),
            "a run with no revision must refetch"
        );
    }

    /// A run that is still working changes its newest page only by journaling
    /// an event, so the cursor it was read at keeps the page reusable across a
    /// session switch.
    #[test]
    fn a_working_run_keeps_its_newest_page_for_its_cursor() {
        let run = RunId::new();
        let mut cache = TranscriptPageCache::default();
        cache.insert(key(run, None), Some(cursor(40)), &page(1));
        assert_eq!(cache.get(&key(run, None), Some(&cursor(40))), Some(page(1)));
        assert!(
            cache.get(&key(run, None), Some(&cursor(41))).is_none(),
            "a new message moves the cursor, so the page is refetched"
        );
        let mut other_epoch = cursor(40);
        if let PageRevision::Cursor { stream_epoch, .. } = &mut other_epoch {
            *stream_epoch = Some("another epoch".to_owned());
        }
        assert!(
            cache.get(&key(run, None), Some(&other_epoch)).is_none(),
            "a page of another journal stream is not this one"
        );
    }

    #[test]
    fn the_newest_page_revision_prefers_the_cursor() {
        let run = run_snapshot(RunId::new(), AgentRunState::Executing, 5);
        assert_eq!(
            newest_page_revision(
                Some(EventSequence::new(7)),
                Some("epoch".to_owned()),
                Some(&run),
                run.id
            ),
            Some(cursor(7))
        );
        assert_eq!(
            newest_page_revision(None, None, Some(&run), run.id),
            None,
            "a working run with no cursor has no revision"
        );
        let settled = run_snapshot(RunId::new(), AgentRunState::Completed, 9);
        assert_eq!(
            newest_page_revision(None, None, Some(&settled), settled.id),
            Some(at(9))
        );
        assert_eq!(
            newest_page_revision(None, None, Some(&settled), RunId::new()),
            None,
            "another run's snapshot says nothing about this page"
        );
    }

    #[test]
    fn a_changed_revision_is_a_miss_and_replaces_the_entry() {
        let run = RunId::new();
        let mut cache = TranscriptPageCache::default();
        cache.insert(key(run, None), Some(at(10)), &page(1));
        assert!(cache.get(&key(run, None), Some(&at(11))).is_none());
        cache.insert(key(run, None), Some(at(11)), &page(2));
        assert_eq!(cache.len(), 1);
        assert!(cache.get(&key(run, None), Some(&at(10))).is_none());
        assert_eq!(cache.get(&key(run, None), Some(&at(11))), Some(page(2)));
    }

    #[test]
    fn an_older_page_hits_by_run_and_ordinal_whatever_the_revision() {
        let run = RunId::new();
        let mut cache = TranscriptPageCache::default();
        cache.insert(key(run, Some(5)), None, &page(3));
        assert_eq!(cache.get(&key(run, Some(5)), None), Some(page(3)));
        assert_eq!(cache.get(&key(run, Some(5)), Some(&at(99))), Some(page(3)));
        assert!(cache.get(&key(run, Some(6)), None).is_none());
        assert!(cache.get(&key(RunId::new(), Some(5)), None).is_none());
        let mut other_detail = key(run, Some(5));
        other_detail.activity_detail = ActivityDetail::Replies;
        assert!(cache.get(&other_detail, None).is_none());
    }

    #[test]
    fn evicts_the_least_recently_used_page_past_the_count_bound() {
        let run = RunId::new();
        let mut cache = TranscriptPageCache::default();
        for n in 1..=MAX_CACHED_PAGES as u64 {
            cache.insert(key(run, Some(n)), None, &page(n));
        }
        // Touch the oldest so the next oldest is evicted instead.
        assert!(cache.get(&key(run, Some(1)), None).is_some());
        cache.insert(key(run, Some(1000)), None, &page(1000));
        assert_eq!(cache.len(), MAX_CACHED_PAGES);
        assert!(cache.get(&key(run, Some(1)), None).is_some());
        assert!(cache.get(&key(run, Some(2)), None).is_none());
    }

    #[test]
    fn evicts_to_stay_inside_the_byte_budget() {
        let run = RunId::new();
        let mut cache = TranscriptPageCache::default();
        let chunk = MAX_CACHED_BYTES / 4;
        for n in 1..=6u64 {
            cache.insert(key(run, Some(n)), None, &big_page(n, chunk));
            assert!(cache.bytes() <= MAX_CACHED_BYTES);
        }
        assert!(cache.len() < 6, "the oldest pages were evicted");
        assert!(cache.get(&key(run, Some(6)), None).is_some());
        assert!(cache.get(&key(run, Some(1)), None).is_none());
    }

    #[test]
    fn a_page_larger_than_the_whole_budget_is_not_kept() {
        let run = RunId::new();
        let mut cache = TranscriptPageCache::default();
        cache.insert(key(run, Some(1)), None, &big_page(1, MAX_CACHED_BYTES + 1));
        assert_eq!(cache.len(), 0);
        assert_eq!(cache.bytes(), 0);
    }

    #[test]
    fn forgetting_a_session_drops_only_its_pages_and_their_bytes() {
        let run = RunId::new();
        let mut kept = key(run, Some(1));
        kept.session_id = AgentSessionId::new();
        let mut gone = key(run, Some(2));
        gone.session_id = AgentSessionId::new();
        let mut cache = TranscriptPageCache::default();
        cache.insert(kept, None, &big_page(1, 100));
        cache.insert(gone, None, &big_page(2, 100));
        let before = cache.bytes();
        cache.forget_session(gone.session_id);
        assert_eq!(cache.len(), 1);
        assert!(cache.bytes() < before && cache.bytes() > 0);
        assert!(cache.get(&kept, None).is_some());
        assert!(cache.get(&gone, None).is_none());
    }

    /// What survives a trip through storage, as a restart would see it.
    fn restart(cache: &TranscriptPageCache, now: u64, max_bytes: usize) -> TranscriptPageCache {
        let stored = cache.to_stored(now, max_bytes);
        let encoded = serde_json::to_vec(&stored).unwrap();
        TranscriptPageCache::from_stored(serde_json::from_slice(&encoded).unwrap(), now)
    }

    #[test]
    fn pages_survive_a_restart_and_keep_serving_their_revision() {
        let run = RunId::new();
        let mut cache = TranscriptPageCache::default();
        cache.insert(key(run, Some(5)), None, &page(5));
        cache.insert(key(run, None), Some(cursor(9)), &page(9));
        assert!(cache.take_dirty());
        let mut reloaded = restart(&cache, now_millis(), MAX_STORED_BYTES);
        assert_eq!(reloaded.len(), 2);
        assert!(reloaded.get(&key(run, Some(5)), None).is_some());
        // The newest page is served only for the cursor it was read at.
        assert!(reloaded.get(&key(run, None), Some(&cursor(9))).is_some());
        assert!(reloaded.get(&key(run, None), Some(&cursor(10))).is_none());
        assert!(reloaded.get(&key(run, None), None).is_none());
    }

    #[test]
    fn a_stored_page_older_than_the_age_limit_is_dropped() {
        let run = RunId::new();
        let mut cache = TranscriptPageCache::default();
        cache.insert(key(run, Some(1)), None, &page(1));
        let saved_at = cache.entries[0].saved_at;
        let young = restart(&cache, saved_at + MAX_CACHED_AGE_MS, MAX_STORED_BYTES);
        assert_eq!(young.len(), 1);
        let old = restart(&cache, saved_at + MAX_CACHED_AGE_MS + 1, MAX_STORED_BYTES);
        assert_eq!(old.len(), 0);
    }

    #[test]
    fn what_is_stored_fits_the_byte_limit_and_keeps_the_newest_pages() {
        let run = RunId::new();
        let mut cache = TranscriptPageCache::default();
        for n in 1..=4u64 {
            cache.insert(key(run, Some(n)), None, &big_page(n, 1000));
        }
        let one = cache.entries[0].bytes;
        let reloaded = restart(&cache, now_millis(), one * 2 + 1);
        assert_eq!(reloaded.len(), 2);
        assert!(reloaded.bytes() <= one * 2 + 1);
        let mut reloaded = reloaded;
        // The two most recently used pages are the ones kept.
        assert!(reloaded.get(&key(run, Some(4)), None).is_some());
        assert!(reloaded.get(&key(run, Some(3)), None).is_some());
        assert!(reloaded.get(&key(run, Some(1)), None).is_none());
    }

    #[test]
    fn a_stored_cache_is_held_to_the_current_limits() {
        let run = RunId::new();
        let mut cache = TranscriptPageCache::default();
        for n in 0..(MAX_CACHED_PAGES as u64 + 10) {
            cache.insert(key(run, Some(n)), None, &page(n));
        }
        let mut stored = cache.to_stored(now_millis(), MAX_STORED_BYTES);
        // A file written under looser limits, or edited, cannot grow the cache.
        let extra = stored.entries.last().map(|entry| StoredEntry {
            key: key(run, Some(9999)),
            revision: None,
            saved_at: entry.saved_at,
            page: page(9999),
        });
        stored.entries.extend(extra);
        let reloaded = TranscriptPageCache::from_stored(stored, now_millis());
        assert!(reloaded.len() <= MAX_CACHED_PAGES);
    }

    #[test]
    fn a_store_of_another_version_or_a_newest_page_without_a_revision_is_ignored() {
        let run = RunId::new();
        let mut cache = TranscriptPageCache::default();
        cache.insert(key(run, Some(1)), None, &page(1));
        let mut stored = cache.to_stored(now_millis(), MAX_STORED_BYTES);
        stored.version += 1;
        assert_eq!(
            TranscriptPageCache::from_stored(stored, now_millis()).len(),
            0
        );
        let mut stored = cache.to_stored(now_millis(), MAX_STORED_BYTES);
        stored.entries.push(StoredEntry {
            key: key(run, None),
            revision: None,
            saved_at: now_millis(),
            page: page(2),
        });
        assert_eq!(
            TranscriptPageCache::from_stored(stored, now_millis()).len(),
            1,
            "the unservable newest page is dropped"
        );
    }

    #[test]
    fn only_a_change_marks_the_cache_for_writing_and_clearing_empties_it() {
        let run = RunId::new();
        let mut cache = TranscriptPageCache::default();
        assert!(!cache.take_dirty());
        cache.insert(key(run, Some(1)), None, &page(1));
        assert!(cache.take_dirty());
        assert!(!cache.take_dirty());
        // A hit changes nothing that is stored.
        let _ = cache.get(&key(run, Some(1)), None);
        assert!(!cache.take_dirty());
        cache.forget_session(AgentSessionId::new());
        assert!(!cache.take_dirty());
        cache.clear();
        assert_eq!(cache.len(), 0);
        assert!(cache.take_dirty());
    }
}
