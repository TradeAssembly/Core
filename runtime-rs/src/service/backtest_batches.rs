// Copyright (c) 2026 OptionLab LLC. All rights reserved.
//! Durable, bounded execution of explicitly reviewed immutable variants.
//! Child backtests own evaluation, queue claims, cancellation and evidence.
use super::{backtest_lifecycle, data_captures, ServiceResponse, TradeAssemblyService};
use crate::backtest_contracts::{canonical_hash, BacktestConfiguration};
use crate::ports::{AuthorityContext, IdempotencyKey, SideEffectContext};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeSet;

const NS: &str = "backtest_batches_v1";
const KIND: &str = "backtest_batch";
// A technical bound for the existing two-to-five-source comparison contract,
// not a commercial allowance. Desktop admission is a separate host boundary.
const MAX_CASES: usize = 5;

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Batch {
    schema: String,
    batch_id: String,
    strategy_id: String,
    configurations: Vec<BacktestConfiguration>,
    manifest_hash: String,
    shared_inputs_hash: String,
}
fn context(key: &str) -> SideEffectContext {
    SideEffectContext::new(
        AuthorityContext::local_cli(),
        IdempotencyKey::new(key).expect("derived batch key"),
    )
}
fn hash(value: &impl Serialize) -> Result<String, ServiceResponse> {
    canonical_hash(value, "backtest_batch_encoding_invalid")
        .map_err(|code| ServiceResponse::bad_request(&code))
}
fn child_id(batch: &Batch, index: usize) -> String {
    format!("{}:case:{}", batch.batch_id, index + 1)
}

// Versions/graphs are intentionally different. All external data, evaluation
// clocks and execution assumptions must be identical. Capture identities may
// differ by version, but their verified payloads and provider pins may not.
fn shared_inputs(
    service: &TradeAssemblyService,
    configuration: &BacktestConfiguration,
) -> Result<Value, ServiceResponse> {
    let mut value = serde_json::to_value(configuration)
        .map_err(|_| ServiceResponse::bad_request("backtest_batch_encoding_invalid"))?;
    value["strategy"] = json!({"strategyId": configuration.strategy.strategy_id});
    value.as_object_mut().unwrap().remove("capabilityGraph");
    if let Some(binding) = &configuration.typed_evaluation {
        let mut captures = serde_json::Map::new();
        for (node, pin) in &binding.source_captures {
            let receipt = data_captures::current(service, &pin.capture_id)
                .map_err(|code| ServiceResponse::bad_request(&code))?;
            if receipt.receipt_sha256 != pin.receipt_sha256 {
                return Err(ServiceResponse::bad_request(
                    "backtest_batch_capture_changed",
                ));
            }
            captures.insert(
                node.clone(),
                json!({
                    "payloadSha256": receipt.payload_sha256,
                    "acquisition": receipt.acquisition,
                    "replay": receipt.replay,
                    "replayContractSha256": receipt.replay_contract_sha256,
                }),
            );
        }
        let typed = value["typedEvaluation"].as_object_mut().unwrap();
        typed.remove("planRevisionId");
        typed.remove("planRevisionSha256");
        typed.insert("sourceCaptures".into(), Value::Object(captures));
    }
    Ok(value)
}

pub fn create(service: &TradeAssemblyService, body: Value) -> ServiceResponse {
    match prepare(service, &body) {
        Ok(batch) => {
            if service
                .bind_inherited_object(KIND, &batch.batch_id, "strategy", &batch.strategy_id)
                .is_err()
            {
                return ServiceResponse::object_unavailable();
            }
            let value = match serde_json::to_value(&batch) {
                Ok(value) => value,
                Err(_) => return ServiceResponse::bad_request("backtest_batch_encoding_invalid"),
            };
            let runtime = service.runtime();
            match runtime.storage.put_json_if_absent(
                NS,
                &batch.batch_id,
                value.clone(),
                &context(&batch.batch_id),
            ) {
                Ok(_) => match runtime.storage.get_json(NS, &batch.batch_id) {
                    Ok(Some(stored)) if stored == value => get(service, &batch.batch_id),
                    Ok(Some(_)) => ServiceResponse::conflict("backtest_batch_request_conflict"),
                    _ => ServiceResponse::conflict("backtest_batch_storage_failed"),
                },
                Err(_) => ServiceResponse::conflict("backtest_batch_request_conflict"),
            }
        }
        Err(response) => response,
    }
}
fn prepare(service: &TradeAssemblyService, body: &Value) -> Result<Batch, ServiceResponse> {
    let requests = body
        .get("requests")
        .and_then(Value::as_array)
        .filter(|cases| (2..=MAX_CASES).contains(&cases.len()))
        .ok_or_else(|| {
            ServiceResponse::bad_request("backtest_batch_requires_two_to_five_variants")
        })?;
    let key = body
        .get("idempotencyKey")
        .and_then(Value::as_str)
        .and_then(|key| IdempotencyKey::new(key).ok())
        .ok_or_else(|| ServiceResponse::bad_request("backtest_batch_idempotency_required"))?;
    // Batch review names exact saved versions; compatibility requests must
    // never inherit the ordinary single-run "latest version" fallback.
    for request in requests {
        // Child requests are reconstructed from immutable configurations. Do
        // not accept request-only context that would be lost on restart.
        if [
            "evaluationEpoch",
            "evaluation_epoch",
            "authorityContext",
            "authority_context",
        ]
        .iter()
        .any(|field| request.get(*field).is_some())
        {
            return Err(ServiceResponse::bad_request(
                "backtest_batch_context_override_unsupported",
            ));
        }
        let selected = request
            .get("configuration")
            .and_then(|configuration| configuration.get("strategy"))
            .and_then(|strategy| strategy.get("strategyVersionId"))
            .or_else(|| request.get("strategyVersionId"))
            .or_else(|| request.get("strategy_version_id"));
        if selected
            .and_then(Value::as_str)
            .is_none_or(|id| id.trim().is_empty())
        {
            return Err(ServiceResponse::bad_request(
                "backtest_batch_version_required",
            ));
        }
    }
    let configurations = requests
        .iter()
        .map(|request| backtest_lifecycle::prepare_configuration(service, request))
        .collect::<Result<Vec<_>, _>>()?;
    let strategy_id = configurations[0].strategy.strategy_id.clone();
    let expected = shared_inputs(service, &configurations[0])?;
    let mut versions = BTreeSet::new();
    for configuration in &configurations {
        if !versions.insert(&configuration.strategy.strategy_version_id) {
            return Err(ServiceResponse::bad_request(
                "backtest_batch_duplicate_variant",
            ));
        }
        if shared_inputs(service, configuration)? != expected {
            return Err(ServiceResponse::bad_request("backtest_batch_inputs_differ"));
        }
    }
    let identity = hash(
        &json!({"owner":service.invocation_owner(),"strategyId":strategy_id,"key":key.as_str()}),
    )?;
    let mut batch = Batch {
        schema: "tradeassembly.backtest-batch.v1".into(),
        batch_id: format!("backtest_batch_{}", identity.trim_start_matches("sha256:")),
        strategy_id,
        manifest_hash: String::new(),
        shared_inputs_hash: hash(&expected)?,
        configurations,
    };
    batch.manifest_hash = fingerprint(&batch)?;
    Ok(batch)
}
fn fingerprint(batch: &Batch) -> Result<String, ServiceResponse> {
    hash(
        &json!({"schema":batch.schema,"batchId":batch.batch_id,"strategyId":batch.strategy_id,
        "sharedInputsHash":batch.shared_inputs_hash,"configurations":batch.configurations}),
    )
}
fn verify_child(
    service: &TradeAssemblyService,
    id: &str,
    configuration: &BacktestConfiguration,
) -> Result<(), ServiceResponse> {
    service.require_object("backtest_run", id)?;
    match service.runtime().backtests.get_manifest(id) {
        Ok(Some(manifest))
            if manifest.verify().is_ok()
                && manifest.content.run_id == id
                && &manifest.content.configuration == configuration =>
        {
            Ok(())
        }
        _ => Err(ServiceResponse::conflict("backtest_batch_child_changed")),
    }
}
fn load(service: &TradeAssemblyService, id: &str) -> Result<Batch, ServiceResponse> {
    service.require_object(KIND, id)?;
    let value = service
        .runtime()
        .storage
        .get_json(NS, id)
        .map_err(|_| ServiceResponse::conflict("backtest_batch_storage_failed"))?
        .ok_or_else(|| ServiceResponse::bad_request("backtest_batch_not_found"))?;
    let batch: Batch = serde_json::from_value(value)
        .map_err(|_| ServiceResponse::conflict("backtest_batch_integrity_failed"))?;
    if batch.schema != "tradeassembly.backtest-batch.v1"
        || batch.batch_id != id
        || !(2..=MAX_CASES).contains(&batch.configurations.len())
        || fingerprint(&batch)? != batch.manifest_hash
    {
        return Err(ServiceResponse::conflict("backtest_batch_integrity_failed"));
    }
    service.require_object("strategy", &batch.strategy_id)?;
    Ok(batch)
}
pub fn get(service: &TradeAssemblyService, id: &str) -> ServiceResponse {
    let batch = match load(service, id) {
        Ok(batch) => batch,
        Err(response) => return response,
    };
    let mut runs = Vec::new();
    for (index, configuration) in batch.configurations.iter().enumerate() {
        let id = child_id(&batch, index);
        let run = match service.runtime().backtests.get_run(&id) {
            Ok(Some(_)) => {
                if let Err(response) = verify_child(service, &id, configuration) {
                    return response;
                }
                let response = backtest_lifecycle::get(service, &id);
                if response.status != 200 {
                    return response;
                }
                response.body
            }
            Ok(None) => json!({"runId":id,"status":"not_started"}),
            Err(_) => return ServiceResponse::conflict("backtest_batch_storage_failed"),
        };
        runs.push(
            json!({"strategyVersionId":configuration.strategy.strategy_version_id,"run":run}),
        );
    }
    let state = if runs.iter().all(|case| case["run"]["status"] == "completed") {
        "completed"
    } else if runs.iter().any(|case| case["run"]["status"] == "failed") {
        "failed"
    } else if runs.iter().any(|case| case["run"]["status"] == "canceled") {
        "canceled"
    } else if runs
        .iter()
        .all(|case| case["run"]["status"] == "not_started")
    {
        "queued"
    } else {
        "running"
    };
    let admitted = match super::research_admission::admitted(
        service,
        crate::ports::ResearchAdmissionKind::VariantBatch,
        &batch.batch_id,
        &batch.manifest_hash,
    ) {
        Ok(admitted) => admitted,
        Err(code) => return ServiceResponse::conflict(&code),
    };
    ServiceResponse::ok(
        json!({"batchId":id,"state":state,"manifest":batch,"cases":runs,"admitted":admitted}),
    )
}
/// One bounded action per call; child queue leases fence concurrent workers.
/// Losing a response or restarting reuses the same manifest and child identity.
pub fn process(service: &TradeAssemblyService, id: &str) -> ServiceResponse {
    let batch = match load(service, id) {
        Ok(batch) => batch,
        Err(response) => return response,
    };
    if let Err(code) = super::research_admission::reserve(
        service,
        crate::ports::ResearchAdmissionKind::VariantBatch,
        &batch.batch_id,
        &batch.manifest_hash,
    ) {
        return super::research_admission::refusal(&code);
    }
    for (index, configuration) in batch.configurations.iter().enumerate() {
        let run_id = child_id(&batch, index);
        match service.runtime().backtests.get_run(&run_id) {
            Ok(Some(run)) => {
                if let Err(response) = verify_child(service, &run_id, configuration) {
                    return response;
                }
                use crate::domain::BacktestRunState;
                if matches!(
                    run.state,
                    BacktestRunState::Failed | BacktestRunState::Canceled
                ) {
                    return get(service, id);
                }
                if run.state == BacktestRunState::Completed {
                    continue;
                }
                let response =
                    backtest_lifecycle::process_run(service, "backtest-batch-worker", &run_id);
                if response.status >= 400 {
                    return response;
                }
            }
            Ok(None) => {
                let response = backtest_lifecycle::create(
                    service,
                    json!({
                        "configuration":configuration,"runId":run_id,
                        "idempotencyKey":run_id,"purpose":"reviewed_variant_batch",
                    }),
                );
                if response.status >= 400 {
                    return response;
                }
            }
            Err(_) => return ServiceResponse::conflict("backtest_batch_storage_failed"),
        }
        break;
    }
    get(service, id)
}

pub fn list(service: &TradeAssemblyService, body: &Value) -> ServiceResponse {
    let Some(strategy_id) = body.get("strategyId").and_then(Value::as_str) else {
        return ServiceResponse::bad_request("backtest_batch_strategy_required");
    };
    if let Err(response) = service.require_object("strategy", strategy_id) {
        return response;
    }
    let rows = match service.runtime().storage.list_json(NS) {
        Ok(rows) => rows,
        Err(_) => return ServiceResponse::conflict("backtest_batch_storage_failed"),
    };
    let mut batches = Vec::new();
    for (id, value) in rows {
        if value["strategyId"] != strategy_id || !service.object_is_visible(KIND, &id) {
            continue;
        }
        let response = get(service, &id);
        if response.status != 200 {
            return response;
        }
        batches.push(response.body);
    }
    let capacity = super::research_admission::status(
        service,
        crate::ports::ResearchAdmissionKind::VariantBatch,
    );
    ServiceResponse::ok(json!({"batches":batches,"capacity":capacity}))
}
