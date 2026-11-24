//! Local, opted-in scheduled financial phases. Every child uses normal C3/C5.
//! This is not exposed through the computation-only remote scheduler contract.
use super::*;
use crate::service::{data_evaluation, data_plans, order_plans, session_schedules};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::time::{Duration, Instant};
const NS: &str = "typed_execution_cycles_v1";
pub(crate) const INTERNAL: &str = "internal:typed-financial-cycle";
const OBSERVATION_TURN_BUDGET: Duration = Duration::from_secs(10);
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ObservationAcquisition {
    BoundedIndependentReadsV1,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "snake_case",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum InputValue {
    Literal { value: Value },
    TradeInstrumentId {},
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AutomaticConfig {
    /// Explicit opt-in. Absence preserves the one-phase legacy wire behavior.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observation_acquisition: Option<ObservationAcquisition>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_health_refresh: Option<super::automatic_health::Config>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub management: Option<crate::service::order_plans::management::automation::Config>,
    pub source_inputs: BTreeMap<String, BTreeMap<String, InputValue>>,
    pub max_subjects_per_occurrence: usize,
}
impl AutomaticConfig {
    pub fn validate(&self) -> Result<(), String> {
        if let Some(health) = &self.account_health_refresh {
            health.validate()?;
        }
        if let Some(management) = &self.management {
            management.validate()?;
        }
        if self.max_subjects_per_occurrence == 0
            || self.max_subjects_per_occurrence > 32
            || self
                .source_inputs
                .keys()
                .map(String::as_str)
                .collect::<Vec<_>>()
                != vec!["account_data", "instrument_metadata", "pricing_quote"]
            || serde_json::to_vec(self)
                .map_err(|_| "typed_cycle_config_invalid")?
                .len()
                > 16384
        {
            return Err("typed_cycle_config_invalid".into());
        }
        for input in self.source_inputs.values() {
            if input.len() > 32 {
                return Err("typed_cycle_config_invalid".into());
            }
            for (name, value) in input {
                if name.is_empty()
                    || name.len() > 128
                    || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
                    || matches!(
                        name.as_str(),
                        "config" | "credentials" | "authority" | "accountRef" | "account_ref"
                    )
                {
                    return Err("typed_cycle_input_binding_invalid".into());
                }
                if let InputValue::Literal { value } = value {
                    crate::service::data_captures::capturable_payload(value)?;
                }
            }
        }
        Ok(())
    }
    fn input(&self, role: &str, instrument: &str) -> Result<Value, String> {
        let fields = self
            .source_inputs
            .get(role)
            .ok_or("typed_cycle_input_binding_missing")?;
        Ok(Value::Object(
            fields
                .iter()
                .map(|(k, v)| {
                    (
                        k.clone(),
                        match v {
                            InputValue::Literal { value } => value.clone(),
                            InputValue::TradeInstrumentId {} => json!(instrument),
                        },
                    )
                })
                .collect(),
        ))
    }
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Command {
    pub scope: data_plans::PlanScope,
    pub activation_id: String,
    pub occurrence_id: String,
    pub plan_revision_id: String,
    pub signal_receipt_sha256: String,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct State {
    schema_version: String,
    owner_sha256: String,
    command: Command,
    config_sha256: String,
    phase: u8,
    status: String,
    collections: BTreeMap<String, String>,
    plan_id: Option<String>,
    submission: Option<Value>,
    error: Option<String>,
    state_sha256: String,
}
fn digest<T: Serialize>(v: &T) -> Result<String, String> {
    crate::data_pipeline::canonical_sha256(v).map_err(|_| "typed_cycle_encoding_invalid".into())
}
fn seal(s: &mut State) -> Result<(), String> {
    s.state_sha256.clear();
    s.state_sha256 = digest(s)?;
    Ok(())
}
fn owner(s: &TradeAssemblyService) -> Result<String, String> {
    digest(&s.invocation_owner().ok_or("typed_cycle_owner_required")?)
}
fn load(s: &TradeAssemblyService, id: &str) -> Result<Option<(Value, State)>, String> {
    let Some(raw) = s.runtime().storage.get_json(NS, id)? else {
        return Ok(None);
    };
    let state: State =
        serde_json::from_value(raw.clone()).map_err(|_| "typed_cycle_state_invalid")?;
    let mut check = state.clone();
    seal(&mut check)?;
    if state.schema_version != "tradeassembly.typed_execution_cycle.v1"
        || state.owner_sha256 != owner(s)?
        || state.phase > 7
        || check.state_sha256 != state.state_sha256
    {
        return Err("typed_cycle_state_invalid".into());
    }
    Ok(Some((raw, state)))
}
// Private scheduling witness only. It never approves a plan or replaces C5.
fn prepared_state(
    s: &TradeAssemblyService,
    c: &Command,
    config_sha256: &str,
) -> Result<Option<State>, String> {
    let Some((_, state)) = load(s, &digest(c)?)? else {
        return Ok(None);
    };
    if state.command != *c
        || state.config_sha256 != config_sha256
        || state.phase != 5
        || state.status != "running"
        || state.error.is_some()
        || state.submission.is_some()
        || state.plan_id.is_none()
    {
        return Ok(None);
    }
    Ok(Some(state))
}
pub(crate) fn prepared_plan_for_health(
    s: &TradeAssemblyService,
    c: &Command,
    config_sha256: &str,
) -> Result<Option<order_plans::OrderPlan>, String> {
    let Some(state) = prepared_state(s, c, config_sha256)? else {
        return Ok(None);
    };
    let source = order_plans::submission::source(s, state.plan_id.as_deref().unwrap())?;
    let original = source.historical()?;
    if original.valid_until_ms <= s.runtime().clock.trusted_now_ms()?
        || !order_plans::transport::status(s, &original.plan_id)?["release"].is_null()
        || source.state()?.is_some()
    {
        return Ok(None);
    }
    let signal = source.verified_signal()?;
    if signal.plan_revision_id() != c.plan_revision_id {
        return Ok(None);
    }
    // Normal current source, signal, reservation, release, expiry and risk checks.
    let plan = source.snapshot_with_signal(&signal)?;
    if plan.management.is_some()
        || plan.command.scope != c.scope
        || plan.command.signal_receipt_sha256 != c.signal_receipt_sha256
        || state.collections.get("account_data") != Some(&plan.command.account_collection_id)
        || state.collections.get("instrument_metadata")
            != Some(&plan.command.metadata_collection_id)
        || state.collections.get("pricing_quote") != Some(&plan.command.quote_collection_id)
        || plan.valid_until_ms <= s.runtime().clock.trusted_now_ms()?
    {
        return Ok(None);
    }
    Ok(Some(plan))
}
fn summary(id: &str, state: &State, next: Option<i64>) -> Value {
    let reason = state
        .error
        .as_deref()
        .unwrap_or(match state.status.as_str() {
            "skipped" => "entry_condition_not_met",
            "complete" => "evaluation_completed",
            "running" => "evaluation_in_progress",
            "uncertain" => "effect_requires_reconciliation",
            _ => "evaluation_blocked",
        });
    json!({"cycleId":id,"status":state.status,"phase":state.phase,"planId":state.plan_id,"error":state.error,"reason":reason,"stateSha256":state.state_sha256,"signalReceiptSha256":state.command.signal_receipt_sha256,"strategyVersionId":state.command.scope.strategy_version_id,"nextAttemptAtMs":next,"executionAuthorityGranted":false})
}
fn persist(
    s: &TradeAssemblyService,
    id: &str,
    old: Value,
    state: &mut State,
) -> Result<(), String> {
    seal(state)?;
    let ctx = SideEffectContext::new(
        AuthorityContext::local_cli(),
        IdempotencyKey::new(format!("typed-cycle:{id}:{}", state.phase))?,
    );
    if s.runtime().storage.put_json_batch(
        &[StorageWrite::new(
            NS,
            id,
            serde_json::to_value(state).map_err(|_| "typed_cycle_encoding_invalid")?,
            ctx,
        )],
        &[StorageExpectation::new(NS, id, Some(old))],
    )? != ComparePutOutcome::Updated
    {
        return Err("typed_cycle_conflict".into());
    }
    Ok(())
}
pub(crate) fn automatic(config: &Value) -> Result<AutomaticConfig, String> {
    let c: typed::ConfigCommand = serde_json::from_value(config["typedExecution"].clone())
        .map_err(|_| "typed_cycle_config_invalid")?;
    let a = c.automatic_execution.ok_or("typed_cycle_not_enabled")?;
    a.validate()?;
    Ok(a)
}
fn observation_continuation(enabled: bool, phase: u8, status: &str) -> bool {
    enabled && matches!(phase, 2..=3) && status == "running"
}
/// Legacy mode advances one phase. Explicit bounded observation mode may perform
/// the remaining independent reads, committing each original child separately.
/// It never prepares, reprices, approves or submits a plan inside the read batch.
pub(crate) fn advance(s: &TradeAssemblyService, c: Command) -> Result<Value, String> {
    let _timing = order_plans::financial_timing("cycle.advance");
    s.require_object("execution_activation", &c.activation_id)
        .map_err(|_| "typed_cycle_not_available")?;
    let id = digest(&c)?;
    if let Some((_, old)) = load(s, &id)? {
        if old.command != c {
            return Err("typed_cycle_identity_conflict".into());
        }
        if matches!(
            old.status.as_str(),
            "complete" | "skipped" | "blocked" | "uncertain"
        ) {
            return Ok(summary(&id, &old, None));
        }
    }
    let health =
        super::automatic_health::advance_activation(s, &c.activation_id, &c.scope, Some(&c))?;
    if !health.ready {
        // No financial phase has advanced. The scheduler retains this same child
        // until this future deadline rather than recording a synthetic result.
        return Ok(json!({"cycleId":id,"status":"running","phase":0,
            "nextAttemptAtMs":health.next_attempt_at_ms.max(s.runtime().clock.now_ms().saturating_add(1)),
            "accountHealthRefresh":health.projection,"executionAuthorityGranted":false}));
    }
    // Health IO may have outlived a background stop/pause. This private
    // context restricts only the worker; finite manual phases remain valid.
    s.require_background_worker_current()?;
    // Pure validation only: immutable package bytes are shared within this one
    // phase, while owner/instance/grant/configuration/clock reads remain current.
    // The scoped service never escapes, and the actual child uses the original
    // runtime so acquisition and financial admission reverify independently.
    let (config, automatic, plan, receipt, occurrence) =
        crate::service::package_validation::with_round(s, |s| {
            let (_run, config) = order_plans::measured("cycle.run", || {
                order_plans::decision::run_in_round(s, &c.activation_id)
            })?;
            let automatic = automatic(&config)?;
            let (plan, receipt) = order_plans::measured("cycle.signal", || {
                data_evaluation::indexed_receipt(s, &c.signal_receipt_sha256)
            })?;
            if plan.revision_id != c.plan_revision_id
                || plan.content.scope != c.scope
                || config["strategyId"] != c.scope.strategy_id
                || config["strategyVersionId"] != c.scope.strategy_version_id
                || config["strategySpecHash"] != c.scope.strategy_spec_hash
                || config["capabilityGraphRevisionId"]
                    != plan.content.plan.request.capability_graph_revision
            {
                return Err("typed_cycle_binding_mismatch".into());
            }
            // Scheduling a fixed program retains a selection-plan provenance
            // record, but does not turn that program into a dynamic selection.
            // Only exact fixed-program adapters may omit the selection-head step.
            if config["selectionPolicy"] == "published_static" {
                if let Some(source) = &plan.content.selection_source {
                    let published = super::super::data_strategy::program(s, &c.scope)?;
                    // indexed_receipt/current already rebuilds and verifies
                    // selection_sha256, including the published static selector
                    // digest. That map is not a set of dynamic selection receipts.
                    if published.as_ref() != Some(&source.resolved_program)
                        || !source.command.selection_receipts.is_empty()
                        || source.managed_position_id.is_some()
                        || source.managed_position_sha256.is_some()
                    {
                        return Err("typed_cycle_static_program_mismatch".into());
                    }
                }
            }
            if let Some(management) = &automatic.management {
                order_plans::measured("cycle.reversal", || {
                    order_plans::management::automation::validate_entry_reversal_sources(
                        s, &plan, &receipt, management,
                    )
                })?;
            }
            let occurrence = order_plans::measured("cycle.schedule", || {
                session_schedules::current(s, &c.occurrence_id)
            })?;
            if occurrence.command.scope != c.scope
                || occurrence.command.mode != "paper"
                || occurrence.command.capability_graph_revision
                    != plan.content.plan.request.capability_graph_revision
            {
                return Err("typed_cycle_occurrence_mismatch".into());
            }
            Ok((config, automatic, plan, receipt, occurrence))
        })?;
    let now = s.runtime().clock.trusted_now_ms()?;
    let open = occurrence
        .occurrence
        .execution_open_at_ms
        .ok_or("typed_cycle_execution_window_missing")?;
    let close = occurrence
        .occurrence
        .execution_close_at_ms
        .ok_or("typed_cycle_execution_window_missing")?;
    let frame = receipt.signals.last().ok_or("typed_cycle_signal_missing")?;
    if frame.trade_instruments.len() != 1 {
        return Err("typed_cycle_single_subject_required".into());
    }
    let instrument = &frame.trade_instruments[0].instrument_id;
    let source_config = digest(&config)?;
    let ctx = SideEffectContext::new(
        AuthorityContext::local_cli(),
        IdempotencyKey::new(format!("typed-cycle-create:{id}"))?,
    );
    if load(s, &id)?.is_none() {
        let mut state = State {
            schema_version: "tradeassembly.typed_execution_cycle.v1".into(),
            owner_sha256: owner(s)?,
            command: c.clone(),
            config_sha256: source_config.clone(),
            phase: 0,
            status: "running".into(),
            collections: BTreeMap::new(),
            plan_id: None,
            submission: None,
            error: None,
            state_sha256: String::new(),
        };
        seal(&mut state)?;
        s.runtime().storage.put_json_if_absent(
            NS,
            &id,
            serde_json::to_value(state).map_err(|_| "typed_cycle_encoding_invalid")?,
            &ctx,
        )?;
    }
    let (mut old, mut state) = load(s, &id)?.ok_or("typed_cycle_state_missing")?;
    if state.config_sha256 != source_config {
        return Err("typed_cycle_config_changed".into());
    }
    if now < open {
        return Ok(summary(&id, &state, Some(open)));
    }
    if now >= close {
        state.status = "blocked".into();
        state.error = Some("typed_cycle_execution_window_closed".into());
        persist(s, &id, old, &mut state)?;
        return Ok(summary(&id, &state, None));
    }
    match &frame.entry {
        crate::data_strategy::SignalValue::Ready { value: false } => {
            state.status = "skipped".into();
            persist(s, &id, old, &mut state)?;
            return Ok(summary(&id, &state, None));
        }
        crate::data_strategy::SignalValue::Ready { value: true } => {}
        _ => return Err("typed_cycle_signal_unavailable".into()),
    }
    let policy = order_plans::published_policy(s, &c.scope)?;
    let batch = automatic.observation_acquisition.is_some();
    let observation_turn = batch && matches!(state.phase, 1..=3);
    let turn_started = Instant::now();
    loop {
        if observation_turn && (!matches!(state.phase, 1..=3) || state.status != "running") {
            return Ok(summary(&id, &state, None));
        }
        if batch && matches!(state.phase, 1..=3) {
            if turn_started.elapsed() >= OBSERVATION_TURN_BUDGET {
                return Ok(summary(
                    &id,
                    &state,
                    Some(s.runtime().clock.trusted_now_ms()?.saturating_add(1)),
                ));
            }
            s.require_background_worker_current()?;
            let health = super::automatic_health::advance_activation(
                s,
                &c.activation_id,
                &c.scope,
                Some(&c),
            )?;
            if !health.ready {
                let mut result = summary(&id, &state, Some(health.next_attempt_at_ms));
                result["accountHealthRefresh"] = health.projection;
                return Ok(result);
            }
            // Reads retain their normal C3 scope, credentials, graph and response
            // checks. Re-read mutable activation/config/control state between IOs.
            s.require_background_worker_current()?;
            let (_, current) = order_plans::decision::run(s, &c.activation_id)?;
            if digest(&current)? != source_config {
                return Err("typed_cycle_config_changed".into());
            }
            let now = s.runtime().clock.trusted_now_ms()?;
            if now >= close {
                state.status = "blocked".into();
                state.error = Some("typed_cycle_execution_window_closed".into());
                persist(s, &id, old, &mut state)?;
                return Ok(summary(&id, &state, None));
            }
            if turn_started.elapsed() >= OBSERVATION_TURN_BUDGET {
                return Ok(summary(&id, &state, Some(now.saturating_add(1))));
            }
        }
        let phase = state.phase;
        let (path, mut body) = match phase {
            0 if config["selectionPolicy"] == "selected_receipt_head" => (
                order_plans::SELECT,
                json!({"scope":c.scope,"selection":{"activationId":c.activation_id,"planRevisionId":c.plan_revision_id}}),
            ),
            0 => {
                state.phase = 1;
                persist(s, &id, old, &mut state)?;
                return Ok(summary(&id, &state, None));
            }
            1..=3 => {
                let (role, schema) = match phase {
                    1 => (
                        "account_data",
                        tradeassembly_plugin_sdk::execution_snapshot::ACCOUNT_SCHEMA,
                    ),
                    2 => (
                        "instrument_metadata",
                        tradeassembly_plugin_sdk::execution_snapshot::METADATA_SCHEMA,
                    ),
                    _ => (
                        "pricing_quote",
                        tradeassembly_plugin_sdk::execution_snapshot::QUOTE_SCHEMA,
                    ),
                };
                let node = policy
                    .source_nodes
                    .get(role)
                    .ok_or("typed_cycle_source_missing")?;
                (
                    "/product/strategies/data-collections/create",
                    json!({"collection":{"scope":c.scope,"capabilityGraphRevision":plan.content.plan.request.capability_graph_revision,"acquisitionNode":node,"mode":"paper","responseSchemaRef":schema,"input":automatic.input(role,instrument)?}}),
                )
            }
            4 => (
                order_plans::PREPARE,
                json!({"orderPlan":{"scope":c.scope,"capabilityGraphRevision":plan.content.plan.request.capability_graph_revision,"mode":"paper","reserveCash":true,"signalReceiptSha256":c.signal_receipt_sha256,"accountCollectionId":state.collections.get("account_data").ok_or("typed_cycle_collection_missing")?,"metadataCollectionId":state.collections.get("instrument_metadata").ok_or("typed_cycle_collection_missing")?,"quoteCollectionId":state.collections.get("pricing_quote").ok_or("typed_cycle_collection_missing")?}}),
            ),
            5 => (
                order_plans::DECIDE,
                json!({"scope":c.scope,"decision":{"planId":state.plan_id.as_ref().ok_or("typed_cycle_plan_missing")?,"activationId":c.activation_id}}),
            ),
            6 => (
                order_plans::SUBMIT,
                json!({"scope":c.scope,"submission":state.submission.as_ref().ok_or("typed_cycle_submission_missing")?}),
            ),
            _ => return Err("typed_cycle_phase_invalid".into()),
        };
        // The retained phase reconstructs this exact separately authorized child.
        // Repeating the phase repeats its original idempotency key, never a new order.
        let key = format!("typed-cycle:{id}:{phase}");
        body["accountMode"] = json!("paper");
        body["idempotencyKey"] = json!(key);
        let response = s.handle_http("POST", path, body);
        if response.status != 200 {
            state.error = Some(
                crate::service::service_error_code(&response.body)
                    .unwrap_or_else(|| "typed_cycle_child_failed".into()),
            );
            let uncertain = if phase == 6 {
                if let Some(id) = &state.plan_id {
                    order_plans::submission::source(s, id)?
                        .state()?
                        .is_some_and(|record| {
                            matches!(
                                record.phase,
                                order_plans::submission::Phase::Sending
                                    | order_plans::submission::Phase::Unknown
                                    | order_plans::submission::Phase::Open
                                    | order_plans::submission::Phase::PartiallyFilled
                                    | order_plans::submission::Phase::Consumed
                            )
                        })
                } else {
                    false
                }
            } else {
                false
            };
            state.status = if uncertain { "uncertain" } else { "blocked" }.into();
        } else {
            match phase {
                1..=3 => {
                    let role = match phase {
                        1 => "account_data",
                        2 => "instrument_metadata",
                        _ => "pricing_quote",
                    };
                    state.collections.insert(
                        role.into(),
                        response.body["collection"]["collectionId"]
                            .as_str()
                            .ok_or("typed_cycle_collection_result_invalid")?
                            .into(),
                    );
                }
                4 => {
                    state.plan_id = Some(
                        response.body["planId"]
                            .as_str()
                            .ok_or("typed_cycle_plan_result_invalid")?
                            .into(),
                    )
                }
                5 => {
                    let plan_id = state.plan_id.as_ref().ok_or("typed_cycle_plan_missing")?;
                    let key = format!("run_{}", c.activation_id);
                    let old_run = s
                        .runtime()
                        .storage
                        .get_json("execution_runs", &key)?
                        .ok_or("typed_cycle_run_missing")?;
                    let mut fresh_run = old_run.clone();
                    if fresh_run["orderPlanApprovals"][plan_id]["planId"] != *plan_id {
                        return Err("typed_cycle_approval_missing".into());
                    }
                    let window = json!({"schemaVersion":"tradeassembly.execution_window_constraint.v1","scope":c.scope,"occurrenceId":c.occurrence_id,"scheduleReceiptSha256":occurrence.receipt_sha256,"openAtMs":open,"closeAtMs":close});
                    if !fresh_run["orderPlanApprovals"][plan_id]["executionWindow"].is_null()
                        && fresh_run["orderPlanApprovals"][plan_id]["executionWindow"] != window
                    {
                        return Err("typed_cycle_window_changed".into());
                    }
                    fresh_run["orderPlanApprovals"][plan_id]["executionWindow"] = window;
                    if s.runtime().storage.put_json_batch(
                        &[StorageWrite::new(
                            "execution_runs",
                            &key,
                            fresh_run,
                            ctx.clone(),
                        )],
                        &[
                            StorageExpectation::new("execution_runs", &key, Some(old_run)),
                            StorageExpectation::new(order_plans::submission::STATE, plan_id, None),
                        ],
                    )? != ComparePutOutcome::Updated
                    {
                        return Err("typed_cycle_approval_conflict".into());
                    }
                    state.submission = Some(response.body["submission"].clone());
                }
                6 => state.status = "complete".into(),
                _ => {}
            }
            state.phase += 1;
        }
        persist(s, &id, old.clone(), &mut state)?;
        if !observation_continuation(batch, state.phase, &state.status) {
            return Ok(summary(&id, &state, None));
        }
        // Resume from the durable cursor, including after a process interruption.
        // Original phase-specific C3/idempotency keys and receipts are unchanged.
        (old, state) = load(s, &id)?.ok_or("typed_cycle_state_missing")?;
        if state.command != c || state.config_sha256 != source_config {
            return Err("typed_cycle_config_changed".into());
        }
    }
}
pub(crate) fn response(s: &TradeAssemblyService, body: &Value) -> ServiceResponse {
    let result = serde_json::from_value(body["cycle"].clone())
        .map_err(|_| "typed_cycle_command_invalid".to_string())
        .and_then(|c| advance(s, c));
    match result {
        Ok(v) => ServiceResponse::ok(v),
        Err(e) => ServiceResponse::conflict(&e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn automatic_cycle_inputs_are_explicit_bounded_and_non_executable() {
        let value = json!({"sourceInputs":{"account_data":{},"instrument_metadata":{"instrumentId":{"kind":"trade_instrument_id"}},"pricing_quote":{"instrumentId":{"kind":"trade_instrument_id"}}},"maxSubjectsPerOccurrence":1});
        let config: AutomaticConfig = serde_json::from_value(value.clone()).unwrap();
        config.validate().unwrap();
        assert_eq!(serde_json::to_value(&config).unwrap(), value);
        assert_eq!(
            config.input("pricing_quote", "SPY").unwrap(),
            json!({"instrumentId":"SPY"})
        );
        for fault in ["missing", "bound", "authority"] {
            let mut bad = value.clone();
            match fault {
                "missing" => {
                    bad["sourceInputs"]
                        .as_object_mut()
                        .unwrap()
                        .remove("account_data");
                }
                "bound" => bad["maxSubjectsPerOccurrence"] = json!(0),
                _ => {
                    bad["sourceInputs"]["account_data"]["authority"] =
                        json!({"kind":"literal","value":true})
                }
            };
            let bad: AutomaticConfig = serde_json::from_value(bad).unwrap();
            assert!(bad.validate().is_err());
        }
    }
    #[test]
    fn observation_batch_is_explicit_versioned_and_never_continues_financial_phases() {
        let base = json!({"sourceInputs":{"account_data":{},"instrument_metadata":{},"pricing_quote":{}},"maxSubjectsPerOccurrence":1});
        let old: AutomaticConfig = serde_json::from_value(base.clone()).unwrap();
        assert!(old.observation_acquisition.is_none());
        let mut opted_in = base.clone();
        opted_in["observationAcquisition"] = json!("bounded_independent_reads_v1");
        let current: AutomaticConfig = serde_json::from_value(opted_in.clone()).unwrap();
        current.validate().unwrap();
        assert_ne!(digest(&old).unwrap(), digest(&current).unwrap());
        assert_eq!(serde_json::to_value(current).unwrap(), opted_in);
        opted_in["observationAcquisition"] = json!("unbounded_or_future_version");
        assert!(serde_json::from_value::<AutomaticConfig>(opted_in).is_err());
        for phase in 0..=7 {
            assert!(!observation_continuation(false, phase, "running"));
            assert_eq!(
                observation_continuation(true, phase, "running"),
                matches!(phase, 2..=3)
            );
            assert!(!observation_continuation(true, phase, "blocked"));
        }
        assert_eq!(OBSERVATION_TURN_BUDGET, Duration::from_secs(10));
    }
    #[test]
    fn legacy_typed_config_preserves_absent_automatic_field() {
        let value = json!({"scope":{"strategyId":"s","strategyVersionId":"v","strategySpecHash":"h"},"capabilityGraphRevision":"g","brokerRequirementRef":"b"});
        let config: typed::ConfigCommand = serde_json::from_value(value.clone()).unwrap();
        assert_eq!(serde_json::to_value(config).unwrap(), value);
    }

    #[test]
    fn prepared_health_hint_uses_exact_sealed_phase_five_owner_command_and_config() {
        let directory = tempfile::tempdir().unwrap();
        let db = directory.path().join("prepared-hint.sqlite");
        let db = db.to_str().unwrap();
        let service =
            TradeAssemblyService::from_runtime(db, crate::adapters::local::test_runtime(db))
                .for_authenticated_invocation("fixture", "prepared-owner", None, None);
        let command = Command {
            scope: data_plans::PlanScope {
                strategy_id: "s".into(),
                strategy_version_id: "v".into(),
                strategy_spec_hash: "h".into(),
            },
            activation_id: "a".into(),
            occurrence_id: "o".into(),
            plan_revision_id: "p".into(),
            signal_receipt_sha256: "r".into(),
        };
        let id = digest(&command).unwrap();
        let mut state = State {
            schema_version: "tradeassembly.typed_execution_cycle.v1".into(),
            owner_sha256: owner(&service).unwrap(),
            command: command.clone(),
            config_sha256: "config".into(),
            phase: 5,
            status: "running".into(),
            collections: BTreeMap::new(),
            plan_id: Some("reserved-plan".into()),
            submission: None,
            error: None,
            state_sha256: String::new(),
        };
        seal(&mut state).unwrap();
        let projected = summary(&id, &state, None);
        assert_eq!(projected["reason"], "evaluation_in_progress");
        assert_eq!(projected["stateSha256"], state.state_sha256);
        assert_eq!(projected["signalReceiptSha256"], "r");
        assert_eq!(projected["strategyVersionId"], "v");
        let mut skipped = state.clone();
        skipped.status = "skipped".into();
        seal(&mut skipped).unwrap();
        assert_eq!(
            summary(&id, &skipped, None)["reason"],
            "entry_condition_not_met"
        );
        skipped.status = "uncertain".into();
        skipped.error = Some("provider_response_unknown".into());
        seal(&mut skipped).unwrap();
        assert_eq!(
            summary(&id, &skipped, None)["reason"],
            "provider_response_unknown"
        );
        let context = SideEffectContext::new(
            AuthorityContext::local_cli(),
            IdempotencyKey::new("prepared-hint-test").unwrap(),
        );
        service
            .runtime()
            .storage
            .put_json(NS, &id, serde_json::to_value(&state).unwrap(), &context)
            .unwrap();
        assert!(prepared_state(&service, &command, "config")
            .unwrap()
            .is_some());
        assert!(prepared_state(&service, &command, "changed")
            .unwrap()
            .is_none());
        let mut other_command = command.clone();
        other_command.occurrence_id = "other".into();
        assert!(prepared_state(&service, &other_command, "config")
            .unwrap()
            .is_none());
        for fault in [
            "phase",
            "terminal",
            "error",
            "submission",
            "missing_plan",
            "command",
            "owner",
            "seal",
        ] {
            let mut changed = state.clone();
            match fault {
                "phase" => changed.phase = 6,
                "terminal" => changed.status = "blocked".into(),
                "error" => changed.error = Some("refused".into()),
                "submission" => changed.submission = Some(json!({})),
                "missing_plan" => changed.plan_id = None,
                "command" => changed.command.occurrence_id = "other".into(),
                "owner" => changed.owner_sha256 = "other".into(),
                _ => {}
            }
            seal(&mut changed).unwrap();
            if fault == "seal" {
                changed.state_sha256 = "bad".into();
            }
            service
                .runtime()
                .storage
                .put_json(NS, &id, serde_json::to_value(changed).unwrap(), &context)
                .unwrap();
            let result = prepared_state(&service, &command, "config");
            assert!(result.is_err() || result.unwrap().is_none(), "{fault}");
        }
        service
            .runtime()
            .storage
            .put_json(NS, &id, serde_json::to_value(&state).unwrap(), &context)
            .unwrap();
        let restarted =
            TradeAssemblyService::from_runtime(db, crate::adapters::local::test_runtime(db))
                .for_authenticated_invocation("fixture", "prepared-owner", None, None);
        assert!(prepared_state(&restarted, &command, "config")
            .unwrap()
            .is_some());
        // A sealed pending cycle alone is never enough: the actual plan/source
        // reader must still reject this unbacked plan rather than granting a hint.
        assert!(prepared_plan_for_health(&restarted, &command, "config").is_err());
        assert!(restarted
            .runtime()
            .storage
            .list_json("execution_order_plan_submissions_v2")
            .unwrap()
            .is_empty());
    }
}
