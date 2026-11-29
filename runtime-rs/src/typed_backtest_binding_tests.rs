use super::*;
use serde_json::{json, Value};

fn legacy_bytes() -> String {
    format!(
        r#"{{"schemaVersion":"tradeassembly.typed-backtest-binding.v1","planRevisionId":"dataplan_original","planRevisionSha256":"{}","sourceCaptures":{{"source":{{"captureId":"capture_original","receiptSha256":"{}"}}}},"eventStartMs":1000,"eventEndMs":153000,"asOfMs":154000,"intervalMs":1000,"maxFramesPerStep":64,"maximumFrames":152,"quantityMicros":1000000,"initialPosition":"flat","knowledgePolicy":"retrospective_capture_cutoff","fillTimestampBasis":"event_start"}}"#,
        "a".repeat(64),
        "b".repeat(64)
    )
}
fn v2() -> Value {
    let mut value: Value = serde_json::from_str(&legacy_bytes()).unwrap();
    value["schemaVersion"] = json!("tradeassembly.typed-backtest-binding.v2");
    value["warmupObservations"] = json!(150);
    value["calendarEvidence"] = json!({"kind":"provider_bar_sessions","calendar":"synthetic","timezone":"UTC","purpose":"research_simulation_only","acknowledgeResearchAssumption":false});
    value
}
#[test]
fn typed_warmup_binding_v1_bytes_and_explicit_field_refusal_are_preserved() {
    let legacy: TypedBacktestBinding = serde_json::from_str(&legacy_bytes()).unwrap();
    assert!(legacy.validate());
    assert_eq!(legacy.no_trade_warmup_observations(), 0);
    assert_eq!(serde_json::to_string(&legacy).unwrap(), legacy_bytes());
    for value in [json!(0), json!(150), Value::Null] {
        let mut raw: Value = serde_json::from_str(&legacy_bytes()).unwrap();
        raw["warmupObservations"] = value;
        assert!(serde_json::from_value::<TypedBacktestBinding>(raw).is_err());
    }
}
#[test]
fn typed_warmup_binding_v2_requires_bounded_explicit_count_and_binds_hash() {
    let raw = v2();
    let binding: TypedBacktestBinding = serde_json::from_value(raw.clone()).unwrap();
    assert!(binding.validate());
    assert_eq!(binding.no_trade_warmup_observations(), 150);
    assert_eq!(serde_json::to_value(&binding).unwrap(), raw);
    let original = canonical_hash(&binding, "fixture_hash").unwrap();
    let mut changed = binding.clone();
    changed.warmup_observations = Some(149);
    assert_ne!(canonical_hash(&changed, "fixture_hash").unwrap(), original);
    for count in [152, 256, u64::MAX] {
        let mut bad = raw.clone();
        bad["warmupObservations"] = json!(count);
        assert!(!serde_json::from_value::<TypedBacktestBinding>(bad)
            .unwrap()
            .validate());
    }
    for value in [Value::Null, json!(-1), json!(1.5), json!("150")] {
        let mut bad = raw.clone();
        bad["warmupObservations"] = value;
        assert!(serde_json::from_value::<TypedBacktestBinding>(bad).is_err());
    }
    for field in ["calendarEvidence", "warmupObservations"] {
        let mut missing = raw.clone();
        missing.as_object_mut().unwrap().remove(field);
        assert!(
            serde_json::from_value::<TypedBacktestBinding>(missing).is_err(),
            "{field}"
        );
    }
    let mut null_calendar = raw.clone();
    null_calendar["calendarEvidence"] = Value::Null;
    assert!(serde_json::from_value::<TypedBacktestBinding>(null_calendar).is_err());
    for value in [Value::Null, raw["calendarEvidence"].clone()] {
        let mut legacy: Value = serde_json::from_str(&legacy_bytes()).unwrap();
        legacy["calendarEvidence"] = value;
        assert!(serde_json::from_value::<TypedBacktestBinding>(legacy).is_err());
    }
    let mut missing = raw.clone();
    missing
        .as_object_mut()
        .unwrap()
        .remove("warmupObservations");
    assert!(serde_json::from_value::<TypedBacktestBinding>(missing).is_err());
    let mut unknown = raw;
    unknown["callerSignals"] = json!([true]);
    assert!(serde_json::from_value::<TypedBacktestBinding>(unknown).is_err());
}

#[test]
fn typed_calendar_evidence_is_closed_research_only_and_part_of_binding_hash() {
    let raw = v2();
    let binding: TypedBacktestBinding = serde_json::from_value(raw.clone()).unwrap();
    let original = canonical_hash(&binding, "fixture_hash").unwrap();
    let mut changed = binding.clone();
    changed.calendar_evidence.as_mut().unwrap().calendar = "different".into();
    assert_ne!(canonical_hash(&changed, "fixture_hash").unwrap(), original);
    for (field, value) in [
        ("kind", json!("infer")),
        ("purpose", json!("paper_trading")),
        ("tradingEligibilityGranted", json!(true)),
    ] {
        let mut wrong = raw.clone();
        wrong["calendarEvidence"][field] = value;
        assert!(serde_json::from_value::<TypedBacktestBinding>(wrong).is_err());
    }
    let mut unacknowledged = raw;
    unacknowledged["calendarEvidence"]["kind"] = json!("declared_dataset_calendar");
    assert!(
        !serde_json::from_value::<TypedBacktestBinding>(unacknowledged)
            .unwrap()
            .validate()
    );
}

fn order_policy_v3() -> Value {
    let available = |value: Value| json!({"status":"available","value":value});
    let mut raw = v2();
    raw["schemaVersion"] = json!("tradeassembly.typed-backtest-binding.v3");
    raw["quantityMicros"] = json!(0);
    raw["orderPolicyModel"] = json!({
        "schemaVersion":"tradeassembly.research-order-policy-model.v1",
        "policySha256":"c".repeat(64), "calculationSha256":"d".repeat(64),
        "exitPolicySha256":null,
        "metadata": {
            "schemaVersion":"tradeassembly.execution_instrument_metadata.v1",
            "instrumentId":"SPY", "providerSymbol":"SPY", "assetClass":"equity", "instrumentFamily":"equity",
            "time":{"observedAtMs":1000,"knownAtMs":1000,"basis":"host_acquired"},
            "quantityUnit":available(json!("shares")), "multiplier":available(json!("1")),
            "quoteCurrency":available(json!({"code":"USD","decimals":2})),
            "minimumQuantity":available(json!("0.001")), "quantityIncrement":available(json!("0.001")),
            "priceIncrement":available(json!("0.01")), "tradable":available(json!(true)),
            "expiresAtMs":available(Value::Null), "standardDeliverable":available(json!(true))
        },
        "accountModel":"isolated_long_only_cash",
        "quoteModel":"completed_bar_close_with_declared_half_spread",
        "halfSpreadMicros":10000,
        "fillModel":"full_limit_next_observation_within_day_session",
        "acknowledgeResearchAssumptions":true
    });
    raw
}

#[test]
fn typed_order_policy_v3_is_explicit_and_cannot_change_legacy_binding_bytes() {
    let raw = order_policy_v3();
    let binding: TypedBacktestBinding = serde_json::from_value(raw.clone()).unwrap();
    assert!(binding.validate());
    assert_eq!(serde_json::to_value(&binding).unwrap(), raw);
    for mut legacy in [
        serde_json::from_str::<Value>(&legacy_bytes()).unwrap(),
        v2(),
    ] {
        let original = serde_json::to_string(
            &serde_json::from_value::<TypedBacktestBinding>(legacy.clone()).unwrap(),
        )
        .unwrap();
        for extra in [Value::Null, raw["orderPolicyModel"].clone()] {
            legacy["orderPolicyModel"] = extra;
            assert!(serde_json::from_value::<TypedBacktestBinding>(legacy.clone()).is_err());
        }
        legacy.as_object_mut().unwrap().remove("orderPolicyModel");
        assert_eq!(
            serde_json::to_string(&serde_json::from_value::<TypedBacktestBinding>(legacy).unwrap())
                .unwrap(),
            original
        );
    }
    for field in ["warmupObservations", "calendarEvidence", "orderPolicyModel"] {
        let mut absent = raw.clone();
        absent.as_object_mut().unwrap().remove(field);
        assert!(serde_json::from_value::<TypedBacktestBinding>(absent).is_err());
        let mut null = raw.clone();
        null[field] = Value::Null;
        assert!(serde_json::from_value::<TypedBacktestBinding>(null).is_err());
    }
    let mut fixed = binding.clone();
    fixed.quantity_micros = 1000000;
    assert!(!fixed.validate());
    let original = canonical_hash(&binding, "fixture").unwrap();
    for field in ["policySha256", "calculationSha256", "exitPolicySha256"] {
        let mut changed = raw.clone();
        changed["orderPolicyModel"][field] = json!("e".repeat(64));
        let changed: TypedBacktestBinding = serde_json::from_value(changed).unwrap();
        assert!(changed.validate());
        assert_ne!(canonical_hash(&changed, "fixture").unwrap(), original);
    }
}

#[test]
fn typed_order_policy_model_refuses_undeclared_unknown_or_unbounded_assumptions() {
    let raw = order_policy_v3();
    for (field, value) in [
        ("accountModel", json!("broker_cash")),
        ("quoteModel", json!("provider_quote")),
        ("fillModel", json!("market_at_close")),
        ("authority", json!("paper")),
    ] {
        let mut bad = raw.clone();
        bad["orderPolicyModel"][field] = value;
        assert!(serde_json::from_value::<TypedBacktestBinding>(bad).is_err());
    }
    for (field, value) in [
        ("policySha256", json!("unknown")),
        ("calculationSha256", json!("unknown")),
        ("exitPolicySha256", json!("unknown")),
        ("halfSpreadMicros", json!(-1)),
        ("halfSpreadMicros", json!(i64::MAX)),
        ("acknowledgeResearchAssumptions", json!(false)),
    ] {
        let mut bad = raw.clone();
        bad["orderPolicyModel"][field] = value;
        assert!(!serde_json::from_value::<TypedBacktestBinding>(bad)
            .unwrap()
            .validate());
    }
    let mut unavailable = raw.clone();
    unavailable["orderPolicyModel"]["metadata"]["priceIncrement"] =
        json!({"status":"unavailable","reason":"missing"});
    assert!(!serde_json::from_value::<TypedBacktestBinding>(unavailable)
        .unwrap()
        .validate());
    let mut imprecise = raw;
    imprecise["orderPolicyModel"]["metadata"]["priceIncrement"]["value"] = json!("0.0000001");
    assert!(!serde_json::from_value::<TypedBacktestBinding>(imprecise)
        .unwrap()
        .validate());
}

#[test]
fn typed_order_policy_calculation_inputs_use_only_current_modeled_cash_and_completed_close() {
    use tradeassembly_plugin_sdk::execution_snapshot::{HoldingSide, QuoteOrigin};
    let binding: TypedBacktestBinding = serde_json::from_value(order_policy_v3()).unwrap();
    let model = binding.order_policy_model.unwrap();
    let input = model
        .calculation_input(
            2000,
            154000,
            100000000,
            90000000,
            400000,
            json!({"quantity":"0.4"}),
        )
        .unwrap();
    assert_eq!(input.available_cash, "90".parse().unwrap());
    assert_eq!(
        *input.account.cash_balance.required().unwrap(),
        "90".parse().unwrap()
    );
    assert_eq!(
        *input.account.gross_exposure.required().unwrap(),
        "40".parse().unwrap()
    );
    let positions = input.account.positions.required().unwrap();
    assert_eq!(positions.len(), 1);
    assert_eq!(positions[0].side, HoldingSide::Long);
    assert_eq!(positions[0].quantity, "0.4".parse().unwrap());
    assert!(input.account.open_orders.required().unwrap().is_empty());
    assert_eq!(input.quote.origin, QuoteOrigin::ExplicitModel);
    assert!(*input.quote.indicative.required().unwrap());
    assert_eq!(
        *input.quote.bid.required().unwrap(),
        "99.99".parse().unwrap()
    );
    assert_eq!(
        *input.quote.ask.required().unwrap(),
        "100.01".parse().unwrap()
    );
    assert_eq!(input.quote.time.observed_at_ms, 2000);
    assert_eq!(input.quote.time.known_at_ms, 154000);
    let flat = model
        .calculation_input(2000, 154000, 100000000, 90000000, 0, json!({}))
        .unwrap();
    assert!(flat.account.positions.required().unwrap().is_empty());
    for (end, cutoff, close, cash, position) in [
        (2000, 1999, 100000000, 90000000, 0),
        (500, 600, 100000000, 90000000, 0),
        (2000, 154000, 10000, 90000000, 0),
        (2000, 154000, i64::MAX, 90000000, 0),
        (2000, 154000, 100000000, -1, 0),
        (2000, 154000, 100000000, 90000000, -1),
    ] {
        assert!(model
            .calculation_input(end, cutoff, close, cash, position, json!({}))
            .is_err());
    }
}

#[test]
fn explicit_bar_cadence_assumption_is_v3_only_and_changes_retained_identity() {
    let raw = order_policy_v3();
    let original: TypedBacktestBinding = serde_json::from_value(raw.clone()).unwrap();
    assert_eq!(serde_json::to_value(&original).unwrap(), raw);
    let mut changed = raw;
    changed["calendarEvidence"]["acknowledgeEachBarInsteadOfSessionTriggers"] = json!(true);
    let acknowledged: TypedBacktestBinding = serde_json::from_value(changed.clone()).unwrap();
    assert!(acknowledged.validate());
    assert_eq!(serde_json::to_value(&acknowledged).unwrap(), changed);
    assert_ne!(
        canonical_hash(&acknowledged, "fixture_hash").unwrap(),
        canonical_hash(&original, "fixture_hash").unwrap()
    );
    let mut old = v2();
    old["calendarEvidence"]["acknowledgeEachBarInsteadOfSessionTriggers"] = json!(true);
    assert!(!serde_json::from_value::<TypedBacktestBinding>(old)
        .unwrap()
        .validate());
    changed["calendarEvidence"]["kind"] = json!("declared_dataset_calendar");
    changed["calendarEvidence"]["acknowledgeResearchAssumption"] = json!(true);
    assert!(!serde_json::from_value::<TypedBacktestBinding>(changed)
        .unwrap()
        .validate());
}
