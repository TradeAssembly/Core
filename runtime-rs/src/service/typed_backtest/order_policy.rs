//! Owned, bounded pure-calculation receipts for historical order-policy research.
//! No broker calls, cash reservations, account grants or activation writes.
use super::*;
use crate::ports::{
    CapabilityGraphResolution, CapabilitySelection, LeaseClaim, PluginOperationRequest,
    PluginOperationResponse,
};
use crate::service::{data_binding, order_plans};
use crate::strategy_kernel::{
    limit_orders::{LimitObservation, PolicyRefusal, Proposal, ProposalAdmission},
    OrderSide,
};
use tradeassembly_plugin_sdk::{execution::*, execution_calculation as calc};
const WORK: &str = "typed_backtest_order_calculation_work_v1";
const RECEIPTS: &str = "typed_backtest_order_calculations_v1";
const PENDING: &str = "typed_backtest_order_calculation_pending";

struct Policies {
    entry: order_plans::Policy,
    exit: Option<order_plans::management::ExitPolicy>,
}
fn scope(c: &BacktestConfiguration) -> data_plans::PlanScope {
    data_plans::PlanScope {
        strategy_id: c.strategy.strategy_id.clone(),
        strategy_version_id: c.strategy.strategy_version_id.clone(),
        strategy_spec_hash: c.strategy.strategy_spec_hash.clone(),
    }
}
fn policies(s: &TradeAssemblyService, c: &BacktestConfiguration) -> Result<Policies, String> {
    let model = crate::backtest_engine::order_policy::validate_model(c)?;
    let scope = scope(c);
    let entry = order_plans::published_policy(s, &scope)?;
    let exit = order_plans::management::policy(s, &scope)?;
    if hash(&entry)? != model.policy_sha256
        || entry.time_in_force != "day"
        || exit.as_ref().map(hash).transpose()? != model.exit_policy_sha256
    {
        return Err("typed_backtest_published_order_policy_changed".into());
    }
    if let Some(exit) = &exit {
        order_plans::management::validate_research_reversal_policy(exit)?;
    } else {
        let program =
            data_strategy::program(s, &scope)?.ok_or("typed_backtest_signal_program_required")?;
        if !matches!(
            program.exit,
            crate::data_strategy::Rule::IsTrue {
                value: crate::data_strategy::Operand::Boolean { value: false }
            }
        ) {
            return Err("typed_backtest_managed_exit_policy_required".into());
        }
    }
    Ok(Policies { entry, exit })
}
fn binding(
    s: &TradeAssemblyService,
    c: &BacktestConfiguration,
    p: &Policies,
) -> Result<
    (
        CapabilityGraphResolution,
        CapabilitySelection,
        data_binding::PinnedOperation,
    ),
    String,
> {
    let model = c
        .typed_evaluation
        .as_ref()
        .and_then(|b| b.order_policy_model.as_ref())
        .ok_or("typed_backtest_order_policy_model_required")?;
    let result = order_plans::calculation_binding(
        s,
        &scope(c),
        &c.capability_graph.revision_id,
        "backtest",
        &p.entry,
        &model.metadata,
    )?;
    if hash(&result.2)? != model.calculation_sha256
        || result.0.graph_fingerprint != c.capability_graph.graph_fingerprint
    {
        return Err("typed_backtest_calculator_binding_changed".into());
    }
    Ok(result)
}
pub(super) fn validate(s: &TradeAssemblyService, c: &BacktestConfiguration) -> Result<(), String> {
    let p = policies(s, c)?;
    binding(s, c, &p)?;
    Ok(())
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Receipt {
    schema_version: String,
    owner_sha256: String,
    run_id: String,
    generation: String,
    manifest_hash: String,
    model_sha256: String,
    bar_index: usize,
    side: String,
    input: calc::CalculationInput,
    calculation_binding: data_binding::PinnedOperation,
    response: Option<PluginOperationResponse>,
    output: calc::CalculationOutput,
    refusal: Option<String>,
    receipt_sha256: String,
}
fn seal(r: &mut Receipt) -> Result<(), String> {
    r.receipt_sha256.clear();
    r.receipt_sha256 = hash(r)?;
    Ok(())
}
fn micros(value: Decimal) -> Result<i64, String> {
    value
        .multiply("1000000".parse()?)?
        .round(0, Rounding::Exact)?
        .to_string()
        .parse()
        .map_err(|_| "typed_backtest_calculation_precision_invalid".into())
}
fn decimal(value: i64) -> Result<Decimal, String> {
    value
        .to_string()
        .parse::<Decimal>()?
        .checked_divide("1000000".parse()?, 6, Rounding::Exact)
}
fn lease_current(s: &TradeAssemblyService, lease: &LeaseClaim) -> Result<(), String> {
    s.require_background_worker_current()?;
    if s.runtime().leases.current(&lease.resource)?.as_ref() != Some(lease)
        || s.runtime().clock.trusted_now_ms()? >= lease.expires_at_ms
    {
        return Err("typed_backtest_calculation_lease_lost".into());
    }
    Ok(())
}
fn admit(
    p: &Policies,
    input: &calc::CalculationInput,
    output: &calc::CalculationOutput,
    side: OrderSide,
    key: &str,
) -> Result<Option<String>, String> {
    if side == OrderSide::Sell {
        let exit = p
            .exit
            .as_ref()
            .ok_or("typed_backtest_managed_exit_policy_required")?;
        let (limit, allowed) = order_plans::management::research_reversal_close(
            exit,
            &input.metadata,
            &input.quote,
            output.quantity,
            input.available_cash,
        )?;
        if output.limit_price != limit {
            return Err("typed_backtest_close_calculation_changed".into());
        }
        return Ok((!allowed).then(|| "close_fee_cash_unavailable".into()));
    }
    let m = &input.metadata;
    let order = BrokerOrderV2 {
        schema_version: OrderVersion::V2,
        instrument: InstrumentIdentity {
            instrument_id: m.instrument_id.clone(),
            provider_symbol: m.provider_symbol.clone(),
            asset_class: m.asset_class.clone(),
            instrument_family: m.instrument_family.clone(),
            quantity_unit: m.quantity_unit.required()?.clone(),
            multiplier: *m.multiplier.required()?,
            quote_currency: input.account.currency.code.clone(),
        },
        position_action: p.entry.position_action.clone(),
        quantity: output.quantity,
        pricing: PriceInstruction::Limit {
            limit_price: output.limit_price,
        },
        time_in_force: p.entry.time_in_force.clone(),
        client_order_id: format!("research-{}", &key[..40]),
    };
    let facts = order_plans::ProposalRiskInputs {
        account: &input.account,
        metadata: m,
        quote: &input.quote,
        unreserved_cash: input.available_cash,
        gross_floor: *input.account.gross_exposure.required()?,
    };
    match order_plans::validate_proposal_risk(&p.entry, &facts, &order, input.available_cash) {
        Ok(_) => Ok(None),
        Err(code) if code == "order_plan_risk_limit_exceeded" => {
            Ok(Some("published_risk_limit".into()))
        }
        Err(code) => Err(code),
    }
}
fn projection(
    r: &Receipt,
) -> Result<
    (
        ProposalAdmission,
        crate::backtest_engine::order_policy::CalculationEvidence,
    ),
    String,
> {
    let proposal = Proposal {
        quantity: micros(r.output.quantity)?,
        limit_price_micros: micros(r.output.limit_price)?,
    };
    let admission = match r.refusal.as_deref() {
        None => ProposalAdmission::Admit(proposal),
        Some("published_risk_limit") => ProposalAdmission::Refuse {
            proposal,
            reason: PolicyRefusal::PublishedRiskLimit,
        },
        Some("close_fee_cash_unavailable") => ProposalAdmission::Refuse {
            proposal,
            reason: PolicyRefusal::CloseFeeCashUnavailable,
        },
        _ => return Err("typed_backtest_calculation_refusal_invalid".into()),
    };
    Ok((
        admission,
        crate::backtest_engine::order_policy::CalculationEvidence {
            receipt_sha256: r.receipt_sha256.clone(),
            semantic: json!({"kind":if r.side == "buy" {"pinned_pure_calculator"} else {"published_managed_close"},"barIndex":r.bar_index,"side":r.side,"modelSha256":r.model_sha256,"input":r.input,"output":r.output,"refusal":r.refusal}),
        },
    ))
}
/// With a lease, persist at most one missing calculation and defer. Without a
/// lease, consume retained receipts only; final replay must remain pure.
#[expect(
    clippy::too_many_arguments,
    reason = "Keep replay inputs and the optional write lease explicit at the policy boundary."
)]
pub(super) fn execute(
    s: &TradeAssemblyService,
    m: &BacktestRunManifest,
    version: &Value,
    snapshot: &DatasetSnapshot,
    state: &Progress,
    evidence: TypedBacktestEvidence,
    signals: &[crate::strategy_kernel::BooleanSignal],
    created_at_ms: i64,
    lease: Option<&LeaseClaim>,
    work_key: Option<&str>,
) -> Result<Option<BacktestResult>, String> {
    let who = owner(s, m)?;
    let c = &m.content.configuration;
    let p = policies(s, c)?;
    let b = c
        .typed_evaluation
        .as_ref()
        .ok_or("typed_backtest_binding_required")?;
    let model = b
        .order_policy_model
        .as_ref()
        .ok_or("typed_backtest_order_policy_model_required")?;
    let model_sha = hash(model)?;
    if state.evaluation_run_id.is_empty() || state.evaluation_run_id.len() > 200 {
        return Err("typed_backtest_calculation_generation_invalid".into());
    }
    let work_id = work_key
        .map(|key| hash(&(&who, &m.manifest_hash, &state.evaluation_run_id, key)))
        .transpose()?;
    let target = work_id
        .as_ref()
        .map(|key| s.runtime().storage.get_json(WORK, key))
        .transpose()?
        .flatten();
    let target = target
        .as_ref()
        .map(|raw| {
            raw.get("calculationKey")
                .and_then(Value::as_str)
                .filter(|key| key.len() == 64)
                .ok_or("typed_backtest_calculation_work_invalid")
        })
        .transpose()?;
    let result = crate::backtest_engine::order_policy::execute(
        m,
        version,
        snapshot,
        signals,
        evidence,
        created_at_ms,
        |bar: &LimitObservation, side, position, cash| {
            if owner(s, m)? != who {
                return Err("typed_backtest_run_not_owned".into());
            }
            let side_name = if side == OrderSide::Buy {
                "buy"
            } else {
                "sell"
            };
            let input = model.calculation_input(
                bar.event_end_ms,
                b.as_of_ms,
                bar.bar.close,
                cash,
                position,
                p.entry.parameters.clone(),
            )?;
            let key = hash(&(
                &who,
                &m.content.run_id,
                &state.evaluation_run_id,
                &m.manifest_hash,
                bar.bar.bar_index,
                side_name,
            ))?;
            if let Some(raw) = s.runtime().storage.get_json(RECEIPTS, &key)? {
                let r: Receipt = serde_json::from_value(raw)
                    .map_err(|_| "typed_backtest_calculation_receipt_invalid")?;
                let mut verified = r.clone();
                seal(&mut verified)?;
                if verified != r
                    || r.schema_version != "tradeassembly.research-calculation-receipt.v1"
                    || r.owner_sha256 != who
                    || r.run_id != m.content.run_id
                    || r.generation != state.evaluation_run_id
                    || r.manifest_hash != m.manifest_hash
                    || hash(&r.calculation_binding)? != model.calculation_sha256
                    || r.model_sha256 != model_sha
                    || r.bar_index != bar.bar.bar_index
                    || r.side != side_name
                    || r.input != input
                    || r.refusal != admit(&p, &input, &r.output, side, &key)?
                {
                    return Err("typed_backtest_calculation_receipt_changed".into());
                }
                if side == OrderSide::Buy {
                    let expected_correlation = hash(&(
                        "tradeassembly.research-calculation.v1",
                        &key,
                        &r.calculation_binding,
                        &input,
                    ))?;
                    let response = r
                        .response
                        .as_ref()
                        .ok_or("typed_backtest_calculation_response_missing")?;
                    if response.correlation_id != expected_correlation
                        || response.schema_ref != calc::OUTPUT_SCHEMA
                        || response.reconciliation_required
                        || response.freshness_state != "fresh"
                        || !response.deterministic
                        || !response.replayable
                    {
                        return Err("typed_backtest_calculation_response_invalid".into());
                    }
                    if serde_json::from_value::<calc::CalculationOutput>(response.payload.clone())
                        .map_err(|_| "typed_backtest_calculation_response_invalid")?
                        != r.output
                    {
                        return Err("typed_backtest_calculation_response_changed".into());
                    }
                } else if r.response.is_some() {
                    return Err("typed_backtest_close_response_invalid".into());
                }
                if target == Some(key.as_str()) {
                    return Err(PENDING.into());
                }
                return projection(&r);
            }
            let lease = lease.ok_or("typed_backtest_original_calculation_missing")?;
            if target.is_some_and(|target| target != key) {
                return Err("typed_backtest_calculation_work_changed".into());
            }
            if let Some(work_id) = &work_id {
                if target.is_none() {
                    lease_current(s, lease)?;
                    let ctx = context(m, &format!("typed-research-work:{work_id}"))?;
                    if s.runtime().storage.put_json_batch(
                        &[StorageWrite::new(
                            WORK,
                            work_id,
                            json!({"calculationKey":key}),
                            ctx,
                        )],
                        &[StorageExpectation::new(WORK, work_id, None)],
                    )? != ComparePutOutcome::Updated
                    {
                        return Err("typed_backtest_calculation_work_conflict".into());
                    }
                }
            }

            lease_current(s, lease)?;
            let (graph, selected, pin) = binding(s, c, &p)?;
            let context = context(m, &format!("typed-research-calculation:{key}"))?;
            let (response, output) = if side == OrderSide::Buy {
                let correlation =
                    hash(&("tradeassembly.research-calculation.v1", &key, &pin, &input))?;
                let request = PluginOperationRequest {
                    correlation_id: correlation.clone(),
                    plugin_instance_ref: selected.plugin_instance_ref.clone(),
                    plugin_ref: selected.plugin_ref.clone(),
                    manifest_fingerprint: selected.manifest_fingerprint.clone(),
                    operation_id: selected.operation_id.clone(),
                    capability: selected.operation.capability.clone(),
                    capability_graph_revision_id: c.capability_graph.revision_id.clone(),
                    capability_graph_fingerprint: graph.graph_fingerprint,
                    strategy_id: c.strategy.strategy_id.clone(),
                    strategy_version_id: c.strategy.strategy_version_id.clone(),
                    strategy_spec_hash: c.strategy.strategy_spec_hash.clone(),
                    activation_id: String::new(),
                    attempt_id: correlation.clone(),
                    evaluation_tick_id: correlation,
                    mode: "backtest".into(),
                    purpose: selected.operation.purpose.clone(),
                    account_ref: None,
                    timeout_ms: 15000,
                    fencing_token: None,
                    input: serde_json::to_value(&input)
                        .map_err(|_| "typed_backtest_calculation_encoding_invalid")?,
                    evidence_refs: state.receipts.clone(),
                };
                let (response, output) = order_plans::invoke_calculation(s, &request, &context)?;
                if !response.deterministic || !response.replayable {
                    return Err("typed_backtest_calculation_replayability_required".into());
                }
                (Some(response), output)
            } else {
                let quantity = decimal(position)?;
                let (limit, _) = order_plans::management::research_reversal_close(
                    p.exit
                        .as_ref()
                        .ok_or("typed_backtest_managed_exit_policy_required")?,
                    &input.metadata,
                    &input.quote,
                    quantity,
                    input.available_cash,
                )?;
                (
                    None,
                    calc::CalculationOutput {
                        schema_version: calc::OutputVersion::V1,
                        quantity,
                        limit_price: limit,
                        reason_codes: vec!["published_reversal_close".into()],
                    },
                )
            };
            lease_current(s, lease)?;
            if owner(s, m)? != who
                || binding(s, c, &p)?.2 != pin
                || hash(&policies(s, c)?.entry)? != model.policy_sha256
            {
                return Err("typed_backtest_calculation_sources_changed".into());
            }
            let refusal = admit(&p, &input, &output, side, &key)?;
            let mut receipt = Receipt {
                schema_version: "tradeassembly.research-calculation-receipt.v1".into(),
                owner_sha256: who.clone(),
                run_id: m.content.run_id.clone(),
                generation: state.evaluation_run_id.clone(),
                manifest_hash: m.manifest_hash.clone(),
                model_sha256: model_sha.clone(),
                bar_index: bar.bar.bar_index,
                side: side_name.into(),
                input,
                calculation_binding: pin,
                response,
                output,
                refusal,
                receipt_sha256: String::new(),
            };
            seal(&mut receipt)?;
            projection(&receipt)?;
            let raw = serde_json::to_value(&receipt)
                .map_err(|_| "typed_backtest_calculation_encoding_invalid")?;
            if serde_json::to_vec(&raw)
                .map_err(|_| "typed_backtest_calculation_encoding_invalid")?
                .len()
                > 512 * 1024
            {
                return Err("typed_backtest_calculation_receipt_budget_exceeded".into());
            }
            if s.runtime().storage.put_json_batch(
                &[StorageWrite::new(RECEIPTS, &key, raw, context)],
                &[StorageExpectation::new(RECEIPTS, &key, None)],
            )? != ComparePutOutcome::Updated
            {
                return Err("typed_backtest_calculation_receipt_conflict".into());
            }
            Err(PENDING.into())
        },
    );
    match result {
        Err(code) if code == PENDING => Ok(None),
        Ok(_) if target.is_some() => Err("typed_backtest_calculation_work_changed".into()),
        other => other.map(Some),
    }
}
