//! Research-only limit execution. The owning service supplies admitted, durable
//! calculation receipts; this engine never invokes a plugin or broker itself.
use super::*;
use crate::backtest_contracts::{
    BacktestOrderType, TypedCalendarEvidenceKind, TypedOrderPolicyEvidence,
};
use crate::strategy_kernel::limit_orders::{
    self, LimitObservation, Outcome, PolicyRefusal, ProposalAdmission,
};

pub(crate) struct CalculationEvidence {
    pub receipt_sha256: String,
    pub semantic: Value,
}

pub(crate) fn execute(
    manifest: &BacktestRunManifest,
    version: &Value,
    snapshot: &DatasetSnapshot,
    signals: &[crate::strategy_kernel::BooleanSignal],
    mut evidence: TypedBacktestEvidence,
    created_at_ms: i64,
    mut propose: impl FnMut(
        &LimitObservation,
        OrderSide,
        i64,
        i64,
    ) -> Result<(ProposalAdmission, CalculationEvidence), String>,
) -> Result<BacktestResult, String> {
    manifest.verify()?;
    snapshot.verify()?;
    verify_strategy_version(version, manifest)?;
    verify_dataset(snapshot, manifest)?;
    let c = &manifest.content.configuration;
    let model = validate_model(c)?;
    let binding = c
        .typed_evaluation
        .as_ref()
        .ok_or("typed_backtest_binding_required")?;
    validate_typed_crypto_precision(c, snapshot)?;
    let observations = normalized_typed_bars(snapshot, c.liquidity.minimum_volume_micros)?;
    let limits = limit_observations(snapshot, binding, &observations)?;
    let mut receipts = vec![];
    let mut calculations = vec![];
    let mut callback_error = None;
    let mut evidence_bytes = 0_usize;
    let result = limit_orders::run_with_admission(
        &limits,
        signals,
        simulation_config(manifest)?,
        binding.no_trade_warmup_observations(),
        |bar, side, position, cash| {
            let next = propose(bar, side, position, cash).and_then(|(proposal, proof)| {
                if proof.receipt_sha256.len() != 64
                    || !proof
                        .receipt_sha256
                        .bytes()
                        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
                {
                    return Err("typed_backtest_calculation_receipt_invalid".into());
                }
                evidence_bytes = evidence_bytes
                    .checked_add(
                        serde_json::to_vec(&proof.semantic)
                            .map_err(|_| "typed_backtest_calculation_encoding_invalid")?
                            .len(),
                    )
                    .ok_or("typed_backtest_calculation_budget_exceeded")?;
                if evidence_bytes > 8 * 1024 * 1024 {
                    return Err("typed_backtest_calculation_budget_exceeded".into());
                }
                receipts.push(proof.receipt_sha256);
                calculations.push(proof.semantic);
                Ok(proposal)
            });
            next.map_err(|error| {
                callback_error = Some(error);
                crate::strategy_kernel::KernelError::UnsupportedSemantics(
                    "owned calculation unavailable",
                )
            })
        },
    )
    .map_err(|error| callback_error.unwrap_or_else(|| kernel_error(error)))?;
    let orders = result.orders.iter().map(|record| {
        let outcome = match &record.outcome {
            Outcome::Pending => json!({"kind":"pending"}),
            Outcome::RejectedPolicy { reason } => json!({"kind":"rejected_policy","reason":match reason {
                PolicyRefusal::PublishedRiskLimit => "published_risk_limit",
                PolicyRefusal::CloseFeeCashUnavailable => "close_fee_cash_unavailable",
            }}),
            Outcome::Filled { bar_index, price_micros, fee_micros } => json!({"kind":"filled","barIndex":bar_index,"priceMicros":price_micros,"feeMicros":fee_micros}),
            Outcome::RejectedLiquidity { bar_index } => json!({"kind":"rejected_liquidity","barIndex":bar_index}),
            Outcome::RejectedCapital { bar_index } => json!({"kind":"rejected_capital","barIndex":bar_index}),
            Outcome::SessionExpired => json!({"kind":"session_expired"}),
            Outcome::EndOfData => json!({"kind":"unfilled_end_of_data"}),
        };
        json!({"decisionBarIndex":record.intent.decision_bar_index,"side":side_name(record.intent.side),"symbol":record.intent.symbol,"quantityMicros":record.intent.quantity,"limitPriceMicros":record.limit_price_micros,"sessionId":record.session_id,"outcome":outcome})
    }).collect();
    evidence.order_policy = Some(TypedOrderPolicyEvidence {
        schema_version: "tradeassembly.typed-order-policy-evidence.v1".into(),
        model_sha256: crate::data_pipeline::canonical_sha256(model)
            .map_err(|_| "typed_backtest_model_hash_invalid")?,
        calculation_receipts: receipts,
        calculations,
        orders,
    });
    finish(
        manifest,
        snapshot,
        result.kernel,
        observations,
        false,
        created_at_ms,
        Some(evidence),
    )
}

pub(crate) fn validate_model(
    c: &crate::backtest_contracts::BacktestConfiguration,
) -> Result<&crate::backtest_contracts::order_policy::ResearchOrderPolicyModel, String> {
    let binding = c
        .typed_evaluation
        .as_ref()
        .ok_or("typed_backtest_binding_required")?;
    let model = binding
        .order_policy_model
        .as_ref()
        .ok_or("typed_backtest_order_policy_model_required")?;
    model.validate()?;
    validate_typed_cash_model(c)?;
    if !binding.validate()
        || c.execution.order_type != BacktestOrderType::Limit
        || c.execution.fill_policy != FillPolicy::Full
        || c.end_of_data != EndOfDataPolicy::MarkToMarket
        || model.metadata.instrument_id != c.instruments[0].instrument_id
        || model.metadata.instrument_family != c.instruments[0].instrument_family
        || model.metadata.quote_currency.required()?.code != c.capital.reporting_currency
        || serde_json::to_value(model.metadata.quantity_unit.required()?)
            .map_err(|_| "typed_backtest_metadata_invalid")?
            != json!(c.instruments[0].quantity_unit)
    {
        return Err("typed_backtest_limit_model_unsupported".into());
    }
    if binding
        .calendar_evidence
        .as_ref()
        .is_none_or(|e| e.kind != TypedCalendarEvidenceKind::ProviderBarSessions)
    {
        return Err("typed_backtest_limit_provider_sessions_required".into());
    }
    Ok(model)
}

fn limit_observations(
    snapshot: &DatasetSnapshot,
    binding: &crate::backtest_contracts::TypedBacktestBinding,
    bars: &[MarketObservation],
) -> Result<Vec<LimitObservation>, String> {
    let evidence = binding
        .calendar_evidence
        .as_ref()
        .ok_or("typed_backtest_calendar_evidence_required")?;
    if evidence.kind != TypedCalendarEvidenceKind::ProviderBarSessions
        || evidence.calendar != snapshot.content.calendar
        || evidence.timezone != snapshot.content.timezone
        || bars.len() != snapshot.content.observations.len()
        || bars.len() as u64
            != (binding.event_end_ms - binding.event_start_ms) as u64 / binding.interval_ms
    {
        return Err("typed_backtest_limit_provider_sessions_required".into());
    }
    snapshot
        .content
        .observations
        .iter()
        .zip(bars)
        .map(|(row, bar)| {
            let HistoricalObservationData::Bar(source) = &row.data else {
                return Err("typed_backtest_data_kind_unsupported".into());
            };
            let session = source
                .session
                .as_ref()
                .ok_or("typed_backtest_session_evidence_required")?;
            let parse = |s: &str| {
                chrono::DateTime::parse_from_rfc3339(s)
                    .map(|v| v.timestamp_millis())
                    .map_err(|_| "typed_backtest_session_invalid")
            };
            let (start, end) = binding.fill_bounds(parse(&row.timestamp)?)?;
            let session_start = parse(&session.start)?;
            let session_end = parse(&session.end)?;
            if start != binding.event_start_ms + bar.bar_index as i64 * binding.interval_ms as i64
                || end != start + binding.interval_ms as i64
                || session.calendar != evidence.calendar
                || session.source_ref.is_empty()
                || session_start > start
                || session_end < end
                || session_start >= session_end
            {
                return Err("typed_backtest_outside_provider_session".into());
            }
            // Source refs can differ per bar. Session identity is its calendar and
            // exact interval; the owning snapshot retains each source reference.
            let session_id = crate::data_pipeline::canonical_sha256(&(
                session.calendar.as_str(),
                session_start,
                session_end,
            ))
            .map_err(|_| "typed_backtest_session_hash_invalid")?;
            Ok(LimitObservation {
                bar: bar.clone(),
                high: exact_typed_micros(source.high)?,
                low: exact_typed_micros(source.low)?,
                event_end_ms: end,
                session_id,
            })
        })
        .collect()
}
