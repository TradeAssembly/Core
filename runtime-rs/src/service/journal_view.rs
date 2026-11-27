use super::{ServiceResponse, TradeAssemblyService};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

/// Subject alone is insufficient: also verify issuer and tenant via object scope.
pub(super) fn events(service: &TradeAssemblyService) -> Result<Vec<Value>, ServiceResponse> {
    let owner = service
        .invocation_owner()
        .ok_or_else(|| ServiceResponse::error(401, "journal_owner_required", false))?;
    let runtime = service.runtime();
    let records = runtime
        .journal
        .try_events()
        .map_err(|_| ServiceResponse::error(503, "journal_read_unavailable", true))?;
    let mut rows = Vec::new();
    for event in records {
        if let Some(event_owner) = &event.owner {
            if event_owner == &owner {
                rows.push(row(event));
            }
            continue;
        }
        // Legacy writers use local-user for the acting machinery. Ownership is
        // the referenced object's durable scope, never that display actor.
        let mut references = Vec::new();
        for field in ["strategy_id", "strategyId"] {
            if let Some(id) = event.payload.get(field).and_then(Value::as_str) {
                references.push(id);
            }
        }
        if event.event_type == "strategy.created" {
            if let Some(id) = event.payload.get("id").and_then(Value::as_str) {
                references.push(id);
            }
        }
        // Unbound legacy records must not become globally visible.
        if references.is_empty() {
            continue;
        }
        let mut visible = true;
        for id in references {
            let scope = runtime
                .object_authorization
                .scope("strategy", id)
                .map_err(|_| ServiceResponse::error(503, "journal_scope_unavailable", true))?;
            if !scope.is_some_and(|scope| scope.owner == owner) {
                visible = false;
                break;
            }
        }
        if visible {
            rows.push(row(event));
        }
    }
    Ok(rows)
}

fn row(event: crate::ports::journal::JournalEvent) -> Value {
    crate::mcp::redact_sensitive_payload(
        json!({"event_type": event.event_type, "eventType": event.event_type,
        "owner": event.owner, "authority": event.authority,
        "idempotency_key": event.idempotency_key.as_str(), "payload": event.payload}),
    )
}

pub(super) fn export(service: &TradeAssemblyService) -> ServiceResponse {
    let Some(owner) = service.invocation_owner() else {
        return ServiceResponse::error(401, "journal_owner_required", false);
    };
    let events = match events(service) {
        Ok(events) => events,
        Err(error) => return error,
    };
    let canonical = match serde_json_canonicalizer::to_vec(&events) {
        Ok(bytes) => bytes,
        Err(_) => return ServiceResponse::error(503, "journal_export_unavailable", true),
    };
    let binding = match serde_json_canonicalizer::to_vec(&("journal-owner-v1", owner)) {
        Ok(bytes) => bytes,
        Err(_) => return ServiceResponse::error(503, "journal_export_unavailable", true),
    };
    ServiceResponse::ok(json!({
        "schemaVersion": 1, "scope": "authenticated_owner",
        "legacyProjection": "owned_strategy_events_only",
        "ownerSha256": format!("{:x}", Sha256::digest(binding)),
        "eventsSha256": format!("{:x}", Sha256::digest(canonical)),
        "events": events,
    }))
}

pub(super) fn export_page(service: &TradeAssemblyService, request: Value) -> ServiceResponse {
    let Some(owner) = service.invocation_owner() else {
        return ServiceResponse::error(401, "journal_owner_required", false);
    };
    let after = request["afterSequence"].as_i64().unwrap_or(-1);
    let limit = request["limit"].as_u64().unwrap_or(0) as usize;
    let max_bytes = request["maxBytes"].as_u64().unwrap_or(0) as usize;
    if after < 0 || !(1..=100).contains(&limit) || !(1024..=65536).contains(&max_bytes) {
        return ServiceResponse::error(400, "journal_page_bounds_invalid", false);
    }
    let horizon = match request
        .get("horizon")
        .cloned()
        .filter(|value| !value.is_null())
        .map(serde_json::from_value)
        .transpose()
    {
        Ok(horizon) => horizon,
        Err(_) => return ServiceResponse::error(400, "journal_page_horizon_invalid", false),
    };
    let page = match service.runtime().journal.try_owner_page(
        &owner,
        after,
        limit,
        max_bytes,
        horizon.as_ref(),
    ) {
        Ok(page) => page,
        Err(error) if error == "journal_page_record_too_large" => {
            return ServiceResponse::error(413, "journal_page_record_too_large", false)
        }
        Err(_) => return ServiceResponse::error(503, "journal_page_unavailable", true),
    };
    let events: Vec<Value> = page.events.into_iter().map(row).collect();
    let response = json!({
        "schema": "tradeassembly.local-journal-page.v1",
        "scope": "authenticated_owner",
        "afterSequence": after,
        "limit": limit,
        "maxBytes": max_bytes,
        "events": events,
        "next": page.next,
        "horizon": page.horizon,
        "complete": page.complete
    });
    let response_bytes = match serde_json::to_vec(&response) {
        Ok(bytes) => bytes,
        Err(_) => return ServiceResponse::error(503, "journal_page_unavailable", true),
    };
    if response_bytes.len() > max_bytes {
        return ServiceResponse::error(413, "journal_page_size_exceeded", false);
    }
    ServiceResponse::ok(response)
}

pub(super) fn cursor(service: &TradeAssemblyService) -> ServiceResponse {
    let owner = match service.invocation_owner() {
        Some(owner) => owner,
        None => return ServiceResponse::error(401, "journal_owner_required", false),
    };
    let runtime = service.runtime();
    let cursor = match runtime.journal.try_owner_cursor(&owner) {
        Ok(Some(cursor)) => cursor,
        Ok(None) => match runtime.journal.try_events() {
            Ok(events) if events.is_empty() => crate::ports::journal::LocalArchiveCursor {
                schema: "tradeassembly.local-archive-cursor.v1".to_string(),
                stream: "local.journal".to_string(),
                sequence: 0,
                record_hash: format!("sha256:{:x}", Sha256::digest(b"[]")),
                scope: "authenticated_owner".to_string(),
            },
            Ok(_) => return ServiceResponse::error(503, "journal_cursor_unavailable", true),
            Err(_) => return ServiceResponse::error(503, "journal_read_unavailable", true),
        },
        Err(_) => return ServiceResponse::error(503, "journal_cursor_unavailable", true),
    };
    ServiceResponse::ok(json!({
        "schema": cursor.schema,
        "stream": cursor.stream,
        "scope": cursor.scope,
        "sequence": cursor.sequence,
        "recordHash": cursor.record_hash,
        "completeness": if cursor.sequence == 0 {"empty"} else {"available"}
    }))
}
