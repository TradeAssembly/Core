use super::{ServiceResponse, TradeAssemblyService};
use crate::ports::{AuthorityContext, IdempotencyKey, JournalEvent};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

const EVENT_TYPE: &str = "runtime.environment";
const MAX_EVENTS: usize = 100;

const KINDS: &[&str] = &[
    "runtime_started",
    "runtime_stopping",
    "system_sleep",
    "system_wake",
    "connectivity_lost",
    "connectivity_restored",
    "observation_gap",
];

pub(crate) fn record(service: &TradeAssemblyService, body: Value) -> ServiceResponse {
    let Some(owner) = service.invocation_owner() else {
        return ServiceResponse::error(401, "runtime_event_owner_required", false);
    };
    let Some(event_id) = body.get("eventId").and_then(Value::as_str) else {
        return ServiceResponse::bad_request("runtime_event_id_required");
    };
    let Some(kind) = body.get("kind").and_then(Value::as_str) else {
        return ServiceResponse::bad_request("runtime_event_kind_required");
    };
    if !KINDS.contains(&kind) {
        return ServiceResponse::bad_request("runtime_event_kind_invalid");
    }
    let Some(component) = body.get("component").and_then(Value::as_str) else {
        return ServiceResponse::bad_request("runtime_event_component_required");
    };
    if !matches!(component, "core" | "studio") {
        return ServiceResponse::bad_request("runtime_event_component_invalid");
    }
    let Some(observed_at_ms) = body.get("observedAtMs").and_then(Value::as_i64) else {
        return ServiceResponse::bad_request("runtime_event_observed_at_required");
    };
    if observed_at_ms <= 0 {
        return ServiceResponse::bad_request("runtime_event_observed_at_invalid");
    }
    if let Some(value) = body.get("gapStartedAtMs") {
        let Some(gap) = value.as_i64() else {
            return ServiceResponse::bad_request("runtime_event_gap_started_invalid");
        };
        if gap <= 0 || gap > observed_at_ms {
            return ServiceResponse::bad_request("runtime_event_gap_started_invalid");
        }
    }
    let owner_digest = owner_digest(&owner);
    let idempotency_key =
        match IdempotencyKey::new(format!("runtime-event:{owner_digest}:{event_id}")) {
            Ok(key) => key,
            Err(_) => return ServiceResponse::bad_request("runtime_event_id_invalid"),
        };
    let payload = json!({
        "eventId": event_id,
        "kind": kind,
        "component": component,
        "observedAtMs": observed_at_ms,
        "gapStartedAtMs": body.get("gapStartedAtMs").cloned().unwrap_or(Value::Null),
        "observation": "observed",
        "source": "authenticated_component_report",
        "owner": owner.clone(),
        "cause": if kind == "observation_gap" { json!("unknown") } else { Value::Null },
        "inference": if kind == "observation_gap" { json!("inferred_gap_only") } else { Value::Null },
    });
    let authority = AuthorityContext {
        actor: owner.subject.clone(),
        surface: "runtime-events".to_string(),
        account_mode: "paper".to_string(),
    };
    let journal_id = match service.runtime().journal.record(JournalEvent {
        event_type: EVENT_TYPE.to_string(),
        authority,
        idempotency_key,
        payload: payload.clone(),
        owner: Some(owner),
    }) {
        Ok(id) => id,
        Err(_) => return ServiceResponse::error(503, "runtime_event_record_unavailable", true),
    };
    ServiceResponse::ok(json!({
        "recorded": true,
        "journalId": journal_id,
        "event": payload,
    }))
}

pub(crate) fn list(service: &TradeAssemblyService) -> ServiceResponse {
    let Some(owner) = service.invocation_owner() else {
        return ServiceResponse::error(401, "runtime_event_owner_required", false);
    };
    let events = match service.runtime().journal.try_events() {
        Ok(events) => events,
        Err(_) => return ServiceResponse::error(503, "runtime_event_read_unavailable", true),
    };
    let mut rows = events
        .into_iter()
        .filter(|event| event.event_type == EVENT_TYPE && event.owner.as_ref() == Some(&owner))
        .map(|event| event.payload)
        .collect::<Vec<_>>();
    rows.sort_by_key(|event| {
        event
            .get("observedAtMs")
            .and_then(Value::as_i64)
            .unwrap_or(0)
    });
    if rows.len() > MAX_EVENTS {
        rows.drain(..rows.len() - MAX_EVENTS);
    }
    ServiceResponse::ok(json!({"events": rows, "limit": MAX_EVENTS}))
}

pub(crate) fn ensure_process_started(service: &TradeAssemblyService) {
    let Some(owner) = service.invocation_owner() else {
        return;
    };
    let event_id = format!(
        "core-process-start:{}:{}",
        owner_digest(&owner),
        super::broker_onboarding::process_boot_id()
    );
    let _ = record(
        service,
        json!({
            "eventId": event_id,
            "kind": "runtime_started",
            "component": "core",
            "observedAtMs": super::broker_onboarding::process_started_at_ms(),
            "timestampBasis": "process_first_observed",
        }),
    );
}

fn owner_digest(owner: &crate::ports::ObjectOwner) -> String {
    let bytes = serde_json_canonicalizer::to_vec(owner).unwrap_or_default();
    format!("{:x}", Sha256::digest(bytes))
}
