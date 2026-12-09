// Test-only pure result projection. These synthetic proposals do not qualify
// calculator admission or the published research-to-Paper service boundary.
fn qualify_limit_result_projection(
    s: &crate::service::TradeAssemblyService,
    run: &str,
    snapshot: &crate::historical_data::DatasetSnapshot,
    prior: &crate::backtest_contracts::BacktestResult,
) {
    use crate::backtest_contracts::*;
    use crate::strategy_kernel::limit_orders::{PolicyRefusal, Proposal, ProposalAdmission};
    use crate::strategy_kernel::{BooleanSignal, OrderSide};
    let original = s.runtime().backtests.get_manifest(run).unwrap().unwrap();
    let mut content = original.content.clone();
    let c = &mut content.configuration;
    let version = s
        .runtime()
        .storage
        .list_json("strategy_versions")
        .unwrap()
        .into_iter()
        .map(|(_, v)| v)
        .find(|v| v["id"] == c.strategy.strategy_version_id)
        .unwrap();
    c.execution.order_type = BacktestOrderType::Limit;
    let mut bare = c.clone();
    assert_eq!(
        crate::backtest_engine::validate_typed_model(&bare).unwrap_err(),
        "typed_backtest_order_policy_model_required"
    );
    let b = c.typed_evaluation.as_mut().unwrap();
    let available = |value: Value| json!({"status":"available","value":value});
    b.schema_version = "tradeassembly.typed-backtest-binding.v3".into();
    b.quantity_micros = 0;
    b.warmup_observations = Some(0);
    b.calendar_evidence = Some(TypedCalendarEvidence {
        kind: TypedCalendarEvidenceKind::ProviderBarSessions,
        calendar: c.dataset.calendar.clone(),
        timezone: c.dataset.timezone.clone(),
        purpose: TypedCalendarPurpose::ResearchSimulationOnly,
        acknowledge_research_assumption: false,
        acknowledge_each_bar_instead_of_session_triggers: false,
    });
    b.order_policy_model = Some(serde_json::from_value(json!({
        "schemaVersion":"tradeassembly.research-order-policy-model.v1",
        "policySha256":"c".repeat(64),"calculationSha256":"d".repeat(64),"exitPolicySha256":null,
        "metadata":{
            "schemaVersion":"tradeassembly.execution_instrument_metadata.v1",
            "instrumentId":"SPY","providerSymbol":"SPY","assetClass":"equity","instrumentFamily":"equity",
            "time":{"observedAtMs":b.event_start_ms,"knownAtMs":b.as_of_ms,"basis":"host_acquired"},
            "quantityUnit":available(json!("shares")),"multiplier":available(json!("1")),
            "quoteCurrency":available(json!({"code":"USD","decimals":2})),
            "minimumQuantity":available(json!("0.001")),"quantityIncrement":available(json!("0.001")),
            "priceIncrement":available(json!("0.01")),"tradable":available(json!(true)),
            "expiresAtMs":available(Value::Null),"standardDeliverable":available(json!(true))
        },
        "accountModel":"isolated_long_only_cash","quoteModel":"completed_bar_close_with_declared_half_spread",
        "halfSpreadMicros":10000,"fillModel":"full_limit_next_observation_within_day_session",
        "acknowledgeResearchAssumptions":true
    })).unwrap());
    assert_eq!(
        crate::backtest_engine::validate_typed_model(c).unwrap_err(),
        "typed_backtest_order_policy_adapter_required"
    );
    content.validation = content.configuration.validate();
    let manifest = BacktestRunManifest::build(content, original.created_at_ms).unwrap();
    let signals = (0..6)
        .map(|i| BooleanSignal {
            entry: Some(i < 2),
            exit: Some(i == 3),
        })
        .collect::<Vec<_>>();
    let mut evidence = prior.content.typed_evaluation.clone().unwrap();
    // Authored engine inputs, not a second native publisher qualification.
    evidence.signals = signals.iter().map(|s| json!({"entry":{"status":"ready","value":s.entry.unwrap()},"exit":{"status":"ready","value":s.exit.unwrap()}})).collect();
    evidence.warming_frames = 0;
    let execute = || {
        crate::backtest_engine::order_policy::execute(
            &manifest,
            &version,
            snapshot,
            &signals,
            evidence.clone(),
            prior.created_at_ms,
            |bar, side, position, cash| {
                let proposal = Proposal {
                    quantity: 1_000_000,
                    limit_price_micros: if side == OrderSide::Buy {
                        100_000_000
                    } else {
                        1_000_000_000
                    },
                };
                let semantic = json!({"fixture":"explicit-limit-result-projection","barIndex":bar.bar.bar_index,"positionMicros":position,"cashMicros":cash,"quantityMicros":proposal.quantity,"limitPriceMicros":proposal.limit_price_micros});
                let receipt_sha256 = crate::data_pipeline::canonical_sha256(&semantic)
                    .map_err(|_| "fixture_semantic_hash_invalid")?;
                Ok((
                    if bar.bar.bar_index == 0 {
                        ProposalAdmission::Refuse {
                            proposal,
                            reason: PolicyRefusal::PublishedRiskLimit,
                        }
                    } else {
                        ProposalAdmission::Admit(proposal)
                    },
                    crate::backtest_engine::order_policy::CalculationEvidence {
                        receipt_sha256,
                        semantic,
                    },
                ))
            },
        )
    };
    let result = execute().unwrap();
    result.verify().unwrap();
    assert_eq!(
        execute().unwrap(),
        result,
        "pure result replay must retain all policy outcomes"
    );
    let policy = result
        .content
        .typed_evaluation
        .as_ref()
        .unwrap()
        .order_policy
        .as_ref()
        .unwrap();
    assert_eq!(policy.orders.len(), 3);
    assert_eq!(policy.calculations.len(), 3);
    assert_eq!(policy.calculation_receipts.len(), 3);
    assert_eq!(policy.orders[0]["outcome"]["kind"], "rejected_policy");
    assert_eq!(policy.orders[1]["outcome"]["kind"], "filled");
    assert_eq!(policy.orders[1]["outcome"]["barIndex"], 2);
    assert_eq!(policy.orders[2]["outcome"]["kind"], "unfilled_end_of_data");
    assert_eq!(policy.orders[2]["limitPriceMicros"], 1_000_000_000);
    assert_eq!(result.content.fills.len(), 1);
    assert_eq!(
        result.content.accounting["endingEquityMicros"],
        1_005_720_000_i64
    );
    assert_eq!(policy.calculations[0]["cashMicros"], 1_000_000_000_i64);
    assert_eq!(policy.calculations[1]["cashMicros"], 1_000_000_000_i64);
    assert_eq!(policy.calculations[2]["cashMicros"], 909_720_000_i64);
    // A declared Limit request must never enter the legacy market simulator.
    bare.execution.order_type = BacktestOrderType::Limit;
    assert!(crate::backtest_engine::validate_typed_model(&bare).is_err());
}
