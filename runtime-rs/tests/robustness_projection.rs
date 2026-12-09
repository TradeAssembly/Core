use serde_json::json;
use tradeassembly_runtime::ports::AuthorityContext;
use tradeassembly_runtime::robustness_contracts::{
    RobustnessBudget, RobustnessResult, RobustnessResultContent, RobustnessRunManifest,
    RobustnessRunManifestContent, RobustnessSourceBinding, RobustnessStudyKind,
    ROBUSTNESS_MANIFEST_SCHEMA, ROBUSTNESS_RESULT_SCHEMA,
};
use tradeassembly_runtime::robustness_engine::{
    MonteCarloInput, MonteCarloMode, StudyInput, ROBUSTNESS_ENGINE_VERSION,
};

// The aggregate slice owns the public lib.rs wiring. Re-export the runtime modules so this
// isolated integration test compiles the new adapter without changing that shared file.
mod backtest_contracts {
    pub use tradeassembly_runtime::backtest_contracts::*;
}
mod backtest_report {
    pub use tradeassembly_runtime::backtest_report::*;
}
mod data_strategy {
    pub use tradeassembly_runtime::data_strategy::*;
}
mod strategy_kernel {
    pub use tradeassembly_runtime::strategy_kernel::*;
}
mod domain {
    pub use tradeassembly_runtime::domain::*;
}
mod historical_data {
    pub use tradeassembly_runtime::historical_data::*;
}
mod robustness_contracts {
    pub use tradeassembly_runtime::robustness_contracts::*;
}
mod robustness_engine {
    pub use tradeassembly_runtime::robustness_engine::*;
}

#[path = "../src/robustness_projection.rs"]
#[allow(dead_code)]
mod projection;

fn source() -> RobustnessSourceBinding {
    RobustnessSourceBinding {
        source_run_id: "backtest-1".to_string(),
        source_manifest_hash: "sha256:manifest".to_string(),
        source_result_hash: "sha256:result".to_string(),
        source_report_hash: "sha256:report".to_string(),
        source_dataset_id: "dataset-1".to_string(),
        source_dataset_hash: "sha256:dataset".to_string(),
    }
}

fn assumptions() -> serde_json::Value {
    serde_json::to_value(StudyInput::MonteCarlo(MonteCarloInput {
        path_count: 2,
        confidence_level: 0.9,
        ruin_equity_ratio: 0.5,
        mode: MonteCarloMode::TradeBootstrap,
    }))
    .expect("typed assumptions")
}

fn manifest() -> RobustnessRunManifest {
    RobustnessRunManifest::build(
        RobustnessRunManifestContent {
            schema: ROBUSTNESS_MANIFEST_SCHEMA.to_string(),
            run_id: "robustness-1".to_string(),
            request_hash: "sha256:request".to_string(),
            idempotency_key: "request-1".to_string(),
            study_kind: RobustnessStudyKind::MonteCarlo,
            engine_version: ROBUSTNESS_ENGINE_VERSION.to_string(),
            deterministic_seed: 7,
            source: source(),
            supporting_sources: Vec::new(),
            assumptions: assumptions(),
            budget: RobustnessBudget {
                maximum_samples: 100,
                maximum_grid_points: 10,
                maximum_windows: 10,
                maximum_scenarios: 10,
                maximum_output_bytes: 100_000,
                maximum_attempts: 1,
            },
            authority: AuthorityContext::local_cli(),
            client: "test".to_string(),
            purpose: "research".to_string(),
            first_attempt_id: "robustness-1:attempt:1".to_string(),
        },
        1,
    )
    .expect("manifest")
}

#[test]
fn typed_study_assumptions_are_stable_and_match_the_declared_kind() {
    let first = projection::parse_study(&manifest()).expect("study");
    let second = projection::parse_study(&manifest()).expect("study");
    assert_eq!(first, second);
}

#[test]
fn study_kind_mismatch_fails_closed() {
    let mut value = manifest();
    value.content.study_kind = RobustnessStudyKind::Stress;
    value.manifest_hash = RobustnessRunManifest::build(value.content.clone(), value.created_at_ms)
        .expect("rebuilt manifest")
        .manifest_hash;
    assert_eq!(
        projection::parse_study(&value).expect_err("mismatch"),
        "robustness_study_kind_mismatch"
    );
}

#[test]
fn tampered_manifest_is_rejected_before_projection() {
    let mut value = manifest();
    value.content.assumptions = json!({"study": "stress", "input": {"scenarios": []}});
    assert_eq!(
        value.verify().expect_err("tampered"),
        "robustness_manifest_integrity_failed"
    );
}

#[test]
fn source_binding_requires_all_exact_fields() {
    let mut value = source();
    value.source_dataset_hash.clear();
    assert!(!value.validate());
}

#[test]
fn declared_budget_maps_deterministically_without_expansion() {
    let first = projection::map_budget(&manifest()).expect("budget");
    let second = projection::map_budget(&manifest()).expect("budget");
    assert_eq!(first, second);
    assert_eq!(first.max_samples, 100);
}

#[test]
fn public_evidence_is_typed_and_preserves_all_source_hashes() {
    let manifest = manifest();
    let result = RobustnessResult::build(
        RobustnessResultContent {
            schema: ROBUSTNESS_RESULT_SCHEMA.to_string(),
            run_id: manifest.content.run_id.clone(),
            manifest_hash: manifest.manifest_hash.clone(),
            source: manifest.content.source.clone(),
            engine_version: ROBUSTNESS_ENGINE_VERSION.to_string(),
            output: json!({"summary": {"paths": 2}}),
            diagnostics: Vec::new(),
        },
        2,
    )
    .expect("result");
    let evidence = projection::public_evidence(&manifest, &result).expect("evidence");
    assert_eq!(evidence.study_kind, RobustnessStudyKind::MonteCarlo);
    assert!(evidence.measures.contains("simulated outcomes"));
    assert!(evidence
        .limitations
        .iter()
        .any(|value| value.contains("not overfit validation")));
    assert!(evidence
        .limitations
        .iter()
        .any(|value| value.contains("No unavailable holdout")));
    assert_eq!(evidence.manifest_hash, manifest.manifest_hash);
    assert_eq!(evidence.result_hash, result.result_hash);
    assert_eq!(evidence.source.source_run_id, "backtest-1");
    assert_eq!(evidence.source.source_manifest_hash, "sha256:manifest");
    assert_eq!(evidence.source.source_result_hash, "sha256:result");
    assert_eq!(evidence.source.source_report_hash, "sha256:report");
    assert_eq!(evidence.source.source_dataset_hash, "sha256:dataset");
}

use std::collections::BTreeMap;
use tradeassembly_runtime::backtest_contracts::*;
use tradeassembly_runtime::historical_data::DatasetTimeSlice;

fn held_out_configuration() -> BacktestConfiguration {
    BacktestConfiguration {
        typed_evaluation: None,
        schema: BACKTEST_CONFIGURATION_SCHEMA.to_string(),
        strategy: StrategyVersionBinding {
            strategy_id: "strategy_fixture".to_string(),
            strategy_version_id: "version_fixture_1".to_string(),
            strategy_spec_hash: "sha256:spec".to_string(),
        },
        dataset: DatasetBinding {
            dataset_id: "dataset_fixture".to_string(),
            snapshot_ref: "tradeassembly://datasets/dataset_fixture".to_string(),
            content_hash: "sha256:dataset".to_string(),
            schema: "tradeassembly.dataset-snapshot.v1".to_string(),
            source_plugin_ref: "tradeassembly.local-data".to_string(),
            source_plugin_instance_ref: "local-data".to_string(),
            source_operation_id: "marketdata.bars.read_v1".to_string(),
            source_manifest_fingerprint: "sha256:plugin".to_string(),
            source_class: "test".to_string(),
            capability_graph_revision_id: "graph_fixture".to_string(),
            capability_graph_fingerprint: "sha256:graph".to_string(),
            instruments: vec!["BTC/USD".to_string()],
            selected_time_slice: DatasetTimeSlice {
                start: "2026-01-01T00:00:00Z".to_string(),
                end: "2026-01-03T00:00:00Z".to_string(),
            },
            granularity: "1h".to_string(),
            calendar: "CRYPTO_24X7".to_string(),
            timezone: "UTC".to_string(),
            corporate_action_policy: "not_applicable".to_string(),
            benchmark: None,
        },
        capability_graph: CapabilityGraphBinding {
            revision_id: "caprev-1".to_string(),
            graph_fingerprint: "sha256:capability-graph".to_string(),
        },
        capital: CapitalConfiguration {
            starting_cash_micros: 10_000_000_000,
            reporting_currency: "USD".to_string(),
            account_model: AccountModel::Cash,
            maximum_leverage_micros: 1_000_000,
            margin_policy: "none".to_string(),
        },
        execution: ExecutionConfiguration {
            evaluation_timing: EvaluationTiming::BarClose,
            fill_timing: FillTiming::NextBar,
            fill_price_source: PriceSource::Open,
            order_type: BacktestOrderType::Market,
            time_in_force: "day".to_string(),
            fill_policy: FillPolicy::Full,
            reject_on_insufficient_capital: true,
            reject_on_insufficient_liquidity: true,
            stale_data_policy: MissingDataPolicy::Reject,
            missing_data_policy: MissingDataPolicy::Reject,
        },
        costs: CostConfiguration {
            fixed_fee_micros: 100_000,
            per_unit_fee_micros: 10,
            notional_fee_bps: 1,
            spread_bps: 2,
            slippage_bps: 3,
        },
        liquidity: LiquidityConfiguration {
            maximum_participation_bps: 1_000,
            minimum_volume_micros: 1,
        },
        instruments: vec![InstrumentConfiguration {
            instrument_id: "BTC/USD".to_string(),
            instrument_family: "crypto_spot".to_string(),
            quantity_unit: "base_asset".to_string(),
            quantity_scale: 6,
            price_scale: 6,
            contract_multiplier_micros: 1_000_000,
            settlement: "cash".to_string(),
            metadata: BTreeMap::new(),
        }],
        risk: BacktestRiskConfiguration {
            maximum_position_notional_micros: 5_000_000_000,
            maximum_order_quantity_micros: 1_000_000,
            maximum_loss_micros: 1_000_000_000,
            maximum_open_positions: 1,
        },
        end_of_data: EndOfDataPolicy::MarkToMarket,
        evaluator_version: "strategy-kernel-v1".to_string(),
        compiler_version: "strategy-spec-v3-compiler-v1".to_string(),
        plugin_fingerprints: BTreeMap::from([(
            "local-data".to_string(),
            "sha256:plugin".to_string(),
        )]),
        variable_overrides: BTreeMap::new(),
    }
}

#[test]
fn held_out_sources_require_disjoint_periods_and_unchanged_selected_strategy() {
    let training = held_out_configuration();
    let mut held_out = training.clone();
    held_out.dataset.selected_time_slice.start = "2026-01-04T00:00:00Z".into();
    held_out.dataset.selected_time_slice.end = "2026-01-05T00:00:00Z".into();
    held_out.dataset.dataset_id = "held-out-period".into();
    assert_eq!(
        projection::verify_walk_forward_pair(&training, &held_out),
        Ok(())
    );
    assert!(projection::verify_walk_forward_pair(&training, &training).is_err());
    assert!(projection::verify_walk_forward_pair(&held_out, &training).is_err());
    let mut overlap = held_out.clone();
    overlap.dataset.selected_time_slice.start = training.dataset.selected_time_slice.end.clone();
    assert!(projection::verify_walk_forward_pair(&training, &overlap).is_err());
    // Normalize offsets before comparing, not the lexical timestamp spelling.
    overlap.dataset.selected_time_slice.start = "2026-01-03T01:00:00+02:00".into();
    assert!(projection::verify_walk_forward_pair(&training, &overlap).is_err());
    let mut changed = held_out.clone();
    changed
        .variable_overrides
        .insert("threshold".into(), serde_json::json!(2));
    assert!(projection::verify_walk_forward_pair(&training, &changed).is_err());
    changed = held_out.clone();
    changed.strategy.strategy_version_id = "different-selected-version".into();
    assert!(projection::verify_walk_forward_pair(&training, &changed).is_err());
    changed = held_out.clone();
    changed.costs.slippage_bps += 1;
    assert!(projection::verify_walk_forward_pair(&training, &changed).is_err());
    changed = held_out;
    changed.dataset.selected_time_slice.start = "unverifiable".into();
    assert!(projection::verify_walk_forward_pair(&training, &changed).is_err());
}

#[test]
fn typed_held_out_periods_use_evaluated_bounds_and_keep_execution_assumptions() {
    let mut training = held_out_configuration();
    training.typed_evaluation = Some(TypedBacktestBinding {
        schema_version: "tradeassembly.typed-backtest-binding.v1".into(),
        plan_revision_id: "plan".into(),
        plan_revision_sha256: "sha256:plan".into(),
        source_captures: BTreeMap::new(),
        event_start_ms: 1000,
        event_end_ms: 2000,
        as_of_ms: 4000,
        interval_ms: 100,
        max_frames_per_step: 10,
        maximum_frames: 10,
        quantity_micros: 100,
        initial_position: "flat".into(),
        knowledge_policy: "retrospective".into(),
        fill_timestamp_basis: "event_end".into(),
        warmup_observations: None,
        calendar_evidence: None,
        order_policy_model: None,
    });
    let mut held_out = training.clone();
    let typed = held_out.typed_evaluation.as_mut().unwrap();
    typed.event_start_ms = 2000;
    typed.event_end_ms = 3000;
    // Typed intervals may abut: the training interval ends where holdout starts.
    assert_eq!(
        projection::verify_walk_forward_pair(&training, &held_out),
        Ok(())
    );
    held_out.typed_evaluation.as_mut().unwrap().event_start_ms = 1999;
    assert!(projection::verify_walk_forward_pair(&training, &held_out).is_err());
    held_out.typed_evaluation.as_mut().unwrap().event_start_ms = 2000;
    held_out
        .typed_evaluation
        .as_mut()
        .unwrap()
        .plan_revision_sha256 = "sha256:other".into();
    // A later capture has a separately verified data plan. Its immutable
    // strategy and execution assumptions must remain unchanged.
    assert_eq!(
        projection::verify_walk_forward_pair(&training, &held_out),
        Ok(())
    );
    held_out.typed_evaluation.as_mut().unwrap().quantity_micros += 1;
    assert!(projection::verify_walk_forward_pair(&training, &held_out).is_err());
}

#[test]
fn price_parameter_projection_uses_compiled_thresholds_and_rejects_overrides() {
    use std::collections::BTreeMap;
    let mut spec: serde_json::Value = serde_json::from_str(include_str!(
        "../../examples/strategy-spec/v3/valid/static-equity.json"
    ))
    .unwrap();
    spec["stages"]["evaluate"]["substeps"][0]["config"] = json!({
        "tradeassembly.expression":"bar.close > 99000000",
        "tradeassembly.quantity":170
    });
    spec["stages"]["exit_policy"]["substeps"][0]["config"]["tradeassembly.expression"] =
        json!("bar.close < 98000000");
    spec["variables"]["unused"] = json!({
        "type":"integer", "default":999,
        "stage_ref":"evaluate", "substep_ref":"evaluate_signal",
        "options":[], "runtime_override_allowed":true
    });
    let mut version = json!({"spec":spec});
    let parameters = projection::numeric_parameters(&version, &BTreeMap::new(), false).unwrap();
    assert_eq!(
        parameters,
        BTreeMap::from([
            ("price.entry.threshold_micros".into(), 99_000_000.0),
            ("price.exit.threshold_micros".into(), 98_000_000.0),
            ("price.quantity_micros".into(), 170.0),
        ])
    );
    version["spec"]["stages"]["evaluate"]["substeps"][0]["config"]["tradeassembly.expression"] =
        json!("bar.close > 101000000");
    assert_eq!(
        projection::numeric_parameters(&version, &BTreeMap::new(), false).unwrap()
            ["price.entry.threshold_micros"],
        101_000_000.0
    );
    assert!(projection::numeric_parameters(
        &version,
        &BTreeMap::from([("minimum_price".into(), json!(1))]),
        false
    )
    .is_err());
    version["spec"]["stages"]["evaluate"]["substeps"][0]["config"]["tradeassembly.expression"] =
        json!("bar.close > 9007199254740993");
    assert_eq!(
        projection::numeric_parameters(&version, &BTreeMap::new(), false).unwrap_err(),
        "robustness_source_parameter_precision_unsupported"
    );
}

#[test]
fn typed_parameter_projection_uses_executed_literals_not_unrelated_defaults() {
    use std::collections::BTreeMap;
    let mut version = json!({"spec":{"variables":{"unused":{"default":999}},"stages":{"evaluate":{
        "enabled":true,"substeps":[{"config":{"tradeassembly.data_strategy":{
            "version":1,"nodes":[],"bindings":[],"tradeInstruments":[],
            "entry":{"kind":"compare","left":{"kind":"number","value":2.0},"op":"greater","right":{"kind":"number","value":0.0}},
            "exit":{"kind":"is_true","value":{"kind":"boolean","value":false}}
        }}}]
    }}}});
    let values = projection::numeric_parameters(&version, &BTreeMap::new(), true).unwrap();
    assert_eq!(
        values,
        BTreeMap::from([
            ("typed.entry.left".into(), 2.0),
            ("typed.entry.right".into(), 0.0)
        ])
    );
    version["spec"]["stages"]["evaluate"]["substeps"][0]["config"]["tradeassembly.data_strategy"]
        ["entry"]["right"]["value"] = json!(4.0);
    assert_eq!(
        projection::numeric_parameters(&version, &BTreeMap::new(), true).unwrap()
            ["typed.entry.right"],
        4.0
    );
    assert!(projection::numeric_parameters(
        &version,
        &BTreeMap::from([("unused".into(), json!(3))]),
        true
    )
    .is_err());
    assert!(projection::numeric_parameters(&version, &BTreeMap::new(), false).is_err());
    version["spec"]["stages"]["evaluate"]["enabled"] = json!(false);
    assert!(projection::numeric_parameters(&version, &BTreeMap::new(), true).is_err());
}
