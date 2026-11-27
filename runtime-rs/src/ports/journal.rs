// Copyright (c) 2026 OptionLab LLC. All rights reserved.

use crate::ports::{AuthorityContext, IdempotencyKey, ObjectOwner, VersionedPort};
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Debug, PartialEq)]
pub struct JournalEvent {
    pub event_type: String,
    pub authority: AuthorityContext,
    pub idempotency_key: IdempotencyKey,
    pub payload: Value,
    pub owner: Option<ObjectOwner>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LocalArchiveCursor {
    pub schema: String,
    pub stream: String,
    pub sequence: i64,
    pub record_hash: String,
    pub scope: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct JournalPage {
    pub events: Vec<JournalEvent>,
    pub event_cursors: Vec<LocalArchiveCursor>,
    pub next: Option<LocalArchiveCursor>,
    pub horizon: Option<LocalArchiveCursor>,
    pub complete: bool,
}

pub type LegacyVisibility<'a> = dyn Fn(&JournalEvent) -> Result<bool, String> + 'a;

pub trait JournalPort: VersionedPort {
    fn record(&self, event: JournalEvent) -> Result<String, String>;
    fn try_events(&self) -> Result<Vec<JournalEvent>, String>;
    fn events(&self) -> Vec<JournalEvent>;
    /// Actual durable sequence for this owner's latest verified journal event.
    /// Never manufacture a count-based cursor for adapters without sequences.
    fn try_owner_cursor(&self, _owner: &ObjectOwner) -> Result<Option<LocalArchiveCursor>, String> {
        Err("journal_cursor_unsupported".to_string())
    }
    fn try_visible_owner_cursor(
        &self,
        owner: &ObjectOwner,
        _legacy: Option<&LegacyVisibility<'_>>,
    ) -> Result<Option<LocalArchiveCursor>, String> {
        self.try_owner_cursor(owner)
    }
    /// Bounded owner-scoped traversal. Adapters without a durable ordered
    /// sequence must refuse this contract rather than invent a count cursor.
    fn try_owner_page(
        &self,
        _owner: &ObjectOwner,
        _after_sequence: i64,
        _limit: usize,
        _max_bytes: usize,
        _horizon: Option<&LocalArchiveCursor>,
        _legacy_visibility: Option<&LegacyVisibility<'_>>,
    ) -> Result<JournalPage, String> {
        Err("journal_page_unsupported".to_string())
    }
}
