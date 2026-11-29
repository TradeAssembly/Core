//! Management authority for one durable Paper position.
use super::*;

pub(crate) const CONTROL: &str = "/product/strategies/positions/control";
pub(crate) const PREVIEW: &str = "/product/strategies/positions/reassignment-preview";
const RECEIPTS: &str = "execution_managed_ownership_receipts_v1";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Manager {
    Strategy,
    Operator,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Record {
    manager: Manager,
    generation: u64,
    changed_at_ms: i64,
    receipt_sha256: String,
    journal_ref: String,
}

#[derive(Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum Action {
    TakeOver,
    Reassign,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ControlCommand {
    position_id: String,
    activation_id: String,
    expected_generation: u64,
    expected_state_sha256: String,
    action: Action,
    reassignment_evidence: Option<ReassignmentEvidence>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ReassignmentEvidence {
    account_collection_id: String,
    metadata_collection_id: String,
    quote_collection_id: String,
}

struct ReassignmentChecks {
    result: Value,
    expectations: Vec<StorageExpectation>,
}

pub(super) fn is_initial_generation(generation: &u64) -> bool {
    *generation == 0
}

pub(super) fn generation(position: &Position) -> u64 {
    position
        .operator_control
        .as_ref()
        .map_or(0, |record| record.generation)
}

pub(super) fn strategy_controls(position: &Position) -> bool {
    position
        .operator_control
        .as_ref()
        .is_none_or(|record| record.manager == Manager::Strategy)
}

pub(super) fn require_current(position: &Position, expected: u64) -> Result<(), String> {
    if !strategy_controls(position) {
        return Err("managed_position_unmanaged".into());
    }
    if generation(position) != expected {
        return Err("managed_ownership_generation_stale".into());
    }
    Ok(())
}

fn has_pending_close(position: &Position) -> bool {
    !position.reservations.is_empty()
        || position
            .provisional_closes
            .as_ref()
            .is_some_and(|items| !items.is_empty())
}

fn resolve_command(
    s: &TradeAssemblyService,
    body: &Value,
) -> Result<(ControlCommand, Value, Position, OrderPlan), String> {
    if s.invocation_owner().is_none() || s.invocation_actor_kind != "user" {
        return Err("managed_position_not_available".into());
    }
    let command: ControlCommand = serde_json::from_value(body["control"].clone())
        .map_err(|_| "managed_ownership_command_invalid")?;
    let (raw, position) =
        load(s, &command.position_id).map_err(|_| "managed_position_not_available")?;
    let entry = read_owned(s, &position.entry_plan_id)?;
    if command.activation_id != position.activation_id || entry.command.mode != "paper" {
        return Err("managed_position_not_available".into());
    }
    Ok((command, raw, position, entry))
}

pub(crate) fn preflight(
    s: &TradeAssemblyService,
    path: &str,
    body: &Value,
) -> Option<ServiceResponse> {
    if !matches!(path, CONTROL | PREVIEW) {
        return None;
    }
    resolve_command(s, body)
        .err()
        .map(|_| ServiceResponse::object_unavailable())
}

fn check_transition(position: &Position, command: &ControlCommand) -> Result<Decimal, String> {
    if command.expected_generation != generation(position)
        || command.expected_state_sha256 != position.state_sha256
    {
        return Err("managed_ownership_confirmation_stale".into());
    }
    if has_pending_close(position) {
        return Err("managed_ownership_reconciliation_required".into());
    }
    let remaining = position
        .quantity
        .checked_subtract(position.closed_quantity)?;
    if !remaining.positive() {
        return Err("managed_position_already_closed".into());
    }
    if (command.action == Action::TakeOver) != strategy_controls(position) {
        return Err("managed_ownership_state_changed".into());
    }
    Ok(remaining)
}

fn check_reassignment(
    s: &TradeAssemblyService,
    position: &Position,
    entry: &OrderPlan,
    command: &ControlCommand,
    remaining: Decimal,
) -> Result<ReassignmentChecks, String> {
    let evidence = command
        .reassignment_evidence
        .as_ref()
        .ok_or("managed_ownership_evidence_required")?;
    assert_provisional_close_evidence(s, position)?;
    verify_entry(s, entry, position)?;
    let activation = &position.activation_id;
    let runtime = s.runtime();
    let mut expectations = [
        "execution_activations",
        "execution_controls",
        "execution_reconciliation",
    ]
    .into_iter()
    .map(|namespace| {
        runtime
            .storage
            .get_json(namespace, activation)
            .map(|value| StorageExpectation::new(namespace, activation, value))
    })
    .collect::<Result<Vec<_>, String>>()?;
    let (run, config) = management_run(s, activation)?;
    expectations.push(StorageExpectation::new(
        "execution_runs",
        format!("run_{activation}"),
        Some(run),
    ));
    expectations.push(StorageExpectation::new(
        "execution_configs",
        config["configId"]
            .as_str()
            .ok_or("managed_config_missing")?,
        Some(config.clone()),
    ));
    if policy(s, &entry.command.scope)?.as_ref() != Some(&position.policy) {
        return Err("managed_policy_changed".into());
    }
    let mut input = entry.command.clone();
    input.account_collection_id = evidence.account_collection_id.clone();
    input.metadata_collection_id = evidence.metadata_collection_id.clone();
    input.quote_collection_id = evidence.quote_collection_id.clone();
    let current = observations(s, position, entry, &input)?;
    let taken_over_at = position
        .operator_control
        .as_ref()
        .ok_or("managed_ownership_confirmation_stale")?
        .changed_at_ms;
    if current.account.time.known_at_ms < taken_over_at
        || current.quote.time.known_at_ms < taken_over_at
        || current.metadata.time.known_at_ms < taken_over_at
    {
        return Err("managed_ownership_evidence_predates_handoff".into());
    }
    if remaining.compare(entry.policy.max_quantity)?.is_gt()
        || remaining
            .compare(*current.metadata.minimum_quantity.required()?)?
            .is_lt()
        || !remaining.is_multiple(*current.metadata.quantity_increment.required()?)?
    {
        return Err("managed_ownership_risk_limit".into());
    }
    let available =
        settlement::funding_floor(s, &entry.account_key, funding_capacity(&current.account)?)?.0;
    let raw = runtime
        .storage
        .get_json(CASH, &entry.account_key)?
        .ok_or("managed_cash_ledger_missing")?;
    let reserved = ledger_owned(s, raw.clone())?
        .reservations
        .values()
        .try_fold(Decimal::ZERO, |sum, value| sum.checked_add(*value))?;
    if available
        .checked_subtract(reserved)?
        .compare(position.policy.fee_cash_cap)?
        .is_lt()
    {
        return Err("managed_fee_cash_unavailable".into());
    }
    expectations.push(StorageExpectation::new(CASH, &entry.account_key, Some(raw)));
    Ok(ReassignmentChecks {
        result: json!({
            "strategyId": entry.command.scope.strategy_id,
            "strategyVersionId": entry.command.scope.strategy_version_id,
            "accountMode": "paper",
            "reconciliation": "clear",
            "risk": "verified",
            "evidenceRefs": current.receipts,
            "validUntilMs": current.valid_until,
        }),
        expectations,
    })
}

fn refresh_evidence(
    s: &TradeAssemblyService,
    position: &Position,
    entry: &OrderPlan,
    command_id: &str,
) -> Result<ReassignmentEvidence, String> {
    let (_, config) = management_run(s, &position.activation_id)?;
    let management: automation::Config = serde_json::from_value(
        config["typedExecution"]["automaticExecution"]["management"].clone(),
    )
    .map_err(|_| "managed_ownership_evidence_configuration_required")?;
    management.validate()?;
    let collect = |role: &str, schema: &str| -> Result<String, String> {
        let source = entry
            .policy
            .source_nodes
            .get(role)
            .ok_or("managed_ownership_evidence_configuration_required")?;
        let response = s.handle_http(
            "POST",
            "/product/strategies/data-collections/create",
            json!({
                "collection": {
                    "scope": entry.command.scope,
                    "capabilityGraphRevision": entry.command.capability_graph_revision,
                    "acquisitionNode": source,
                    "mode": "paper",
                    "responseSchemaRef": schema,
                    "input": management.input(role, &entry.order.instrument.instrument_id)?,
                },
                "accountMode": "paper",
                "idempotencyKey": format!("{command_id}:reassign:{role}"),
            }),
        );
        response.body["collection"]["collectionId"]
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| {
                crate::service::service_error_code(&response.body)
                    .unwrap_or_else(|| "managed_ownership_evidence_unavailable".into())
            })
    };
    Ok(ReassignmentEvidence {
        account_collection_id: collect("account_data", ACCOUNT_SCHEMA)?,
        metadata_collection_id: collect("instrument_metadata", METADATA_SCHEMA)?,
        quote_collection_id: collect("pricing_quote", QUOTE_SCHEMA)?,
    })
}

fn apply(
    s: &TradeAssemblyService,
    original: (Value, Position),
    entry: &OrderPlan,
    command: &ControlCommand,
    context: &SideEffectContext,
    command_id: &str,
    checks: Option<ReassignmentChecks>,
) -> Result<Value, String> {
    let (raw, mut position) = original;
    let (checked, mut expectations) = checks.map_or_else(
        || (None, Vec::new()),
        |checks| (Some(checks.result), checks.expectations),
    );
    let now = s.runtime().clock.trusted_now_ms()?;
    if checked.as_ref().is_some_and(|checks| {
        checks["validUntilMs"]
            .as_i64()
            .is_none_or(|until| until <= now)
    }) {
        return Err("managed_ownership_evidence_expired".into());
    }
    let generation = generation(&position)
        .checked_add(1)
        .ok_or("managed_ownership_generation_exhausted")?;
    let receipt = hash(&(
        command_id,
        command,
        &position.state_sha256,
        generation,
        now,
        &checked,
    ))?;
    let (manager, event) = match command.action {
        Action::TakeOver => (Manager::Operator, "position_taken_over"),
        Action::Reassign => (Manager::Strategy, "position_reassigned"),
    };
    position.generation = position
        .generation
        .checked_add(1)
        .filter(|seq| *seq <= 10000)
        .ok_or("managed_generation_exhausted")?;
    let event_id = format!("{}:{}", position.position_id, position.generation);
    position.operator_control = Some(Record {
        manager,
        generation,
        changed_at_ms: now,
        receipt_sha256: receipt.clone(),
        journal_ref: event_id.clone(),
    });
    seal(&mut position)?;
    let result = json!({
        "ok": true,
        "item": item(&position, entry)?,
        "journalRef": event_id,
        "receiptSha256": receipt,
        "checks": checked,
        "executionAuthorityGranted": false,
    });
    let writes = [
        StorageWrite::new(
            POSITIONS,
            &position.position_id,
            value(&position)?,
            context.clone(),
        ),
        StorageWrite::new(
            JOURNAL,
            &event_id,
            journal(&position, event, &receipt),
            context.clone(),
        ),
        StorageWrite::new(
            RECEIPTS,
            command_id,
            json!({"requestSha256":hash(command)?,"result":result}),
            context.clone(),
        ),
    ];
    expectations.extend([
        StorageExpectation::new(POSITIONS, &position.position_id, Some(raw)),
        StorageExpectation::new(JOURNAL, &event_id, None),
        StorageExpectation::new(RECEIPTS, command_id, None),
    ]);
    if s.runtime().storage.put_json_batch(&writes, &expectations)? != ComparePutOutcome::Updated {
        return Err("managed_ownership_confirmation_stale".into());
    }
    Ok(result)
}

pub(crate) fn response(s: &TradeAssemblyService, path: &str, body: Value) -> ServiceResponse {
    let result = (|| {
        let (mut command, raw, position, entry) = resolve_command(s, &body)?;
        let command_id = body["controlPlaneCommandId"]
            .as_str()
            .ok_or("managed_ownership_command_invalid")?;
        if path == CONTROL {
            if let Some(receipt) = s.runtime().storage.get_json(RECEIPTS, command_id)? {
                if receipt["requestSha256"] != hash(&command)?
                    || receipt["result"]["item"]["positionId"] != position.position_id
                {
                    return Err("managed_ownership_receipt_conflict".into());
                }
                return Ok(receipt["result"].clone());
            }
        }
        let remaining = check_transition(&position, &command)?;
        let envelope = crate::control_plane::http_envelope("http", "POST", path, &body)?;
        if envelope.authority.account_mode != "paper"
            || envelope.target_object.as_deref() != Some(position.position_id.as_str())
        {
            return Err("managed_scope_or_mode_mismatch".into());
        }
        if path == PREVIEW
            && command.action == Action::Reassign
            && command.reassignment_evidence.is_none()
        {
            command.reassignment_evidence =
                Some(refresh_evidence(s, &position, &entry, command_id)?);
        }
        let checks = match command.action {
            Action::Reassign => Some(check_reassignment(
                s, &position, &entry, &command, remaining,
            )?),
            Action::TakeOver if command.reassignment_evidence.is_none() && path == CONTROL => None,
            _ => return Err("managed_ownership_command_invalid".into()),
        };
        if path == PREVIEW {
            return Ok(json!({
                "ok": true,
                "item": item(&position, &entry)?,
                "checks": checks.map(|checks| checks.result),
                "reassignmentEvidence": command.reassignment_evidence,
            }));
        }
        let key = IdempotencyKey::new(
            body["controlPlaneIdempotencyKey"]
                .as_str()
                .ok_or("managed_key_required")?,
        )?;
        let ctx = SideEffectContext::new(envelope.authority, key);
        apply(
            s,
            (raw, position),
            &entry,
            &command,
            &ctx,
            command_id,
            checks,
        )
    })();
    match result {
        Ok(value) => ServiceResponse::ok(value),
        Err(code) if code == "managed_position_not_available" => {
            ServiceResponse::object_unavailable()
        }
        Err(code) => ServiceResponse::conflict(&code),
    }
}

fn item(position: &Position, entry: &OrderPlan) -> Result<Value, String> {
    let remaining = position
        .quantity
        .checked_subtract(position.closed_quantity)?;
    let state = if !remaining.positive() {
        "closed"
    } else if strategy_controls(position) {
        "managed"
    } else {
        "unmanaged"
    };
    Ok(json!({
        "positionId": position.position_id, "activationId": position.activation_id,
        "strategyVersionId": entry.command.scope.strategy_version_id,
        "instrument": entry.order.instrument.provider_symbol,
        "quantity": remaining.to_string(), "accountMode": "paper",
        "state": state, "ownershipGeneration": generation(position),
        "stateSha256": position.state_sha256, "reconciliationRequired": has_pending_close(position),
        "lastOwnershipReceiptSha256": position.operator_control.as_ref().map(|control| &control.receipt_sha256),
        "lastOwnershipJournalRef": position.operator_control.as_ref().map(|control| &control.journal_ref),
    }))
}

pub(crate) fn list(s: &TradeAssemblyService, activation_id: &str) -> Result<Vec<Value>, String> {
    if activation_id.is_empty() {
        return Ok(Vec::new());
    }
    s.require_object("execution_activation", activation_id)
        .map_err(|_| "managed_activation_not_available")?;
    let owner = owner(s)?;
    s.runtime()
        .storage
        .list_json(POSITIONS)?
        .into_iter()
        .filter(|(_, row)| row["activationId"] == activation_id && row["ownerSha256"] == owner)
        .map(|(id, _)| {
            let (_, position) = load(s, &id)?;
            item(&position, &read_owned(s, &position.entry_plan_id)?)
        })
        .collect()
}
