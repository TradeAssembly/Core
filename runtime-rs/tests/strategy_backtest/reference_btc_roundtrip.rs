//! End-to-end deterministic reference suite:
//! - Full BacktestRunManifest + DatasetSnapshot + backtest_engine::execute + replay
//!   for the synthetic BTC/USD 100->101->104->103 (+2) and 102 (+1) scenarios.
//! - SimBroker idempotency (duplicate client_order_id) and partial fills.
//! - Durable SQLite local service restart recovery & policy-denial fail-closed proof.

use serde_json::{json, Value};
use std::collections::BTreeMap;
use tempfile::tempdir;
use tradeassembly_runtime::backtest_contracts::*;
use tradeassembly_runtime::backtest_engine::{execute, replay};
use tradeassembly_runtime::historical_data::*;
use tradeassembly_runtime::ports::AuthorityContext;
use tradeassembly_runtime::service::TradeAssemblyService;
use tradeassembly_runtime::simbroker::SimBroker;
use tradeassembly_runtime::spec::btc_exit_demo_spec_payload;

const UNIT: i64 = 1_000_000;

fn btc_version(entry: &str, exit: &str) -> Value {
    let mut spec = btc_exit_demo_spec_payload();
    spec["stages"]["evaluate"]["substeps"][0]["config"] = json!({
        "tradeassembly.expression": entry,
        "tradeassembly.quantity": UNIT,
    });
    spec["stages"]["exit_policy"]["substeps"][0]["config"]["tradeassembly.expression"] =
        json!(exit);
    let hash = canonical_hash(&spec, "hash").unwrap();
    json!({
        "id": "version-btc-ref",
        "strategyId": "strat_btc_ref",
        "specHash": hash,
        "spec": spec,
        "immutable": true
    })
}

fn btc_bar(timestamp: &str, open: f64, close: f64) -> HistoricalObservation {
    HistoricalObservation {
        instrument_id: "BTC/USD".to_string(),
        timestamp: timestamp.to_string(),
        data: HistoricalObservationData::Bar(BarObservation {
            open,
            high: open.max(close),
            low: open.min(close),
            close,
            volume: 100.0,
            vwap: None,
            session: None,
        }),
    }
}

fn btc_snapshot(exit_fill_price: f64) -> DatasetSnapshot {
    DatasetSnapshot::build(
        DatasetSnapshotContent {
            schema: DATASET_SNAPSHOT_SCHEMA.to_string(),
            strategy_id: "strat_btc_ref".to_string(),
            strategy_version_id: Some("version-btc-ref".to_string()),
            source: DatasetSourceManifest {
                source_class: DatasetSourceClass::Test,
                plugin_instance_ref: "local-data-1".to_string(),
                plugin_ref: "local-data".to_string(),
                operation_id: "marketdata.bars.read_v1".to_string(),
                plugin_manifest_fingerprint: "sha256:plugin".to_string(),
                capability_graph_revision_id: "graph-1".to_string(),
                capability_graph_fingerprint: "sha256:graph".to_string(),
                source_request_hash: "sha256:request".to_string(),
                upstream_refs: BTreeMap::new(),
            },
            asset_classes: vec![AssetClass::CryptoSpot],
            instruments: vec!["BTC/USD".to_string()],
            data_kind: HistoricalDataKind::Bars,
            granularity: "1m".to_string(),
            time_slice: DatasetTimeSlice {
                start: "2026-01-01T00:00:00Z".to_string(),
                end: "2026-01-01T00:04:00Z".to_string(),
            },
            calendar: "CRYPTO_24X7".to_string(),
            timezone: "UTC".to_string(),
            normalization_policy: DatasetNormalizationPolicy {
                timestamp_unit: "rfc3339".to_string(),
                timezone: "UTC".to_string(),
                duplicate_policy: "reject".to_string(),
                price_adjustment: "none".to_string(),
            },
            quality_policy: DatasetQualityPolicy {
                missing_intervals: QualityDisposition::Reject,
                stale_observations: QualityDisposition::Reject,
                outliers: QualityDisposition::Allow,
                invalid_markets: QualityDisposition::Reject,
                calendar_mismatch: QualityDisposition::Reject,
                corporate_action_gaps: QualityDisposition::Reject,
                missing_derivative_fields: QualityDisposition::Allow,
            },
            quality_findings: vec![],
            observations: vec![
                btc_bar("2026-01-01T00:00:00Z", 100.0, 100.0),
                btc_bar("2026-01-01T00:01:00Z", 101.0, 102.0),
                btc_bar("2026-01-01T00:02:00Z", 102.0, 104.0),
                btc_bar("2026-01-01T00:03:00Z", exit_fill_price, exit_fill_price),
            ],
        },
        1,
    )
    .unwrap()
}

fn btc_manifest(snapshot: &DatasetSnapshot, version: &Value) -> BacktestRunManifest {
    let configuration = BacktestConfiguration {
        typed_evaluation: None,
        schema: BACKTEST_CONFIGURATION_SCHEMA.to_string(),
        strategy: StrategyVersionBinding {
            strategy_id: "strat_btc_ref".to_string(),
            strategy_version_id: "version-btc-ref".to_string(),
            strategy_spec_hash: version["specHash"].as_str().unwrap().to_string(),
        },
        dataset: DatasetBinding {
            dataset_id: snapshot.dataset_id.clone(),
            snapshot_ref: snapshot.snapshot_ref.clone(),
            content_hash: snapshot.content_hash.clone(),
            schema: DATASET_SNAPSHOT_SCHEMA.to_string(),
            source_plugin_ref: "local-data".to_string(),
            source_plugin_instance_ref: "local-data-1".to_string(),
            source_operation_id: "marketdata.bars.read_v1".to_string(),
            source_manifest_fingerprint: "sha256:plugin".to_string(),
            source_class: "test".to_string(),
            capability_graph_revision_id: "graph-1".to_string(),
            capability_graph_fingerprint: "sha256:graph".to_string(),
            instruments: vec!["BTC/USD".to_string()],
            selected_time_slice: snapshot.content.time_slice.clone(),
            granularity: "1m".to_string(),
            calendar: "CRYPTO_24X7".to_string(),
            timezone: "UTC".to_string(),
            corporate_action_policy: "none".to_string(),
            benchmark: None,
        },
        capability_graph: CapabilityGraphBinding {
            revision_id: "caprev-1".to_string(),
            graph_fingerprint: "sha256:capability-graph".to_string(),
        },
        capital: CapitalConfiguration {
            starting_cash_micros: 1_000 * UNIT,
            reporting_currency: "USD".to_string(),
            account_model: AccountModel::Cash,
            maximum_leverage_micros: UNIT,
            margin_policy: "none".to_string(),
        },
        execution: ExecutionConfiguration {
            evaluation_timing: EvaluationTiming::BarClose,
            fill_timing: FillTiming::NextBar,
            fill_price_source: PriceSource::Open,
            order_type: BacktestOrderType::Market,
            time_in_force: "gtc".to_string(),
            fill_policy: FillPolicy::Full,
            reject_on_insufficient_capital: true,
            reject_on_insufficient_liquidity: true,
            stale_data_policy: MissingDataPolicy::Reject,
            missing_data_policy: MissingDataPolicy::Reject,
        },
        costs: CostConfiguration {
            fixed_fee_micros: 0,
            per_unit_fee_micros: 0,
            notional_fee_bps: 0,
            spread_bps: 0,
            slippage_bps: 0,
        },
        liquidity: LiquidityConfiguration {
            maximum_participation_bps: 10_000,
            minimum_volume_micros: UNIT,
        },
        instruments: vec![InstrumentConfiguration {
            instrument_id: "BTC/USD".to_string(),
            instrument_family: "crypto_spot".to_string(),
            quantity_unit: "base_asset".to_string(),
            quantity_scale: 6,
            price_scale: 6,
            contract_multiplier_micros: UNIT,
            settlement: "cash".to_string(),
            metadata: BTreeMap::new(),
        }],
        risk: BacktestRiskConfiguration {
            maximum_position_notional_micros: 1_000 * UNIT,
            maximum_order_quantity_micros: 10 * UNIT,
            maximum_loss_micros: 1_000 * UNIT,
            maximum_open_positions: 1,
        },
        end_of_data: EndOfDataPolicy::MarkToMarket,
        evaluator_version: "kernel-1".to_string(),
        compiler_version: "compiler-1".to_string(),
        plugin_fingerprints: BTreeMap::new(),
        variable_overrides: BTreeMap::new(),
    };
    let run_id = format!(
        "run-btc-{}",
        snapshot.content.observations[3].timestamp.replace(':', "-")
    );
    BacktestRunManifest::build(
        BacktestRunManifestContent {
            schema: BACKTEST_MANIFEST_SCHEMA.to_string(),
            run_id: run_id.clone(),
            request_hash: "sha256:btc-ref".to_string(),
            idempotency_key: run_id.clone(),
            validation: configuration.validate(),
            configuration,
            authority: AuthorityContext::local_cli(),
            client: "self".to_string(),
            purpose: "research".to_string(),
            evidence_refs: vec![],
            first_attempt_id: format!("{run_id}:attempt:1"),
        },
        1_767_225_840_000,
    )
    .unwrap()
}

#[test]
fn reference_btc_usd_backtest_engine_and_replay_equivalence() {
    let version = btc_version("bar.close == 100000000", "bar.close >= 104000000");

    // 1. Canonical 100 -> 101 -> 104 -> 103 (+2 gain).
    let snap_2 = btc_snapshot(103.0);
    let man_2 = btc_manifest(&snap_2, &version);
    let res_2 = execute(&man_2, &version, &snap_2, 1_767_225_900_000).expect("execute +2");
    assert_eq!(res_2.content.fills.len(), 2);
    assert_eq!(res_2.content.fills[0]["priceMicros"], 101 * UNIT);
    assert_eq!(res_2.content.fills[1]["priceMicros"], 103 * UNIT);
    assert_eq!(res_2.content.accounting["realizedPnlMicros"], 2 * UNIT);
    assert_eq!(res_2.content.accounting["endingCashMicros"], 1_002 * UNIT);
    assert!(res_2.content.positions.is_empty());

    // Replay equivalence check against canonical manifest/snapshot/version.
    let replayed = replay(&man_2, &version, &snap_2, &res_2).expect("replay +2");
    assert_eq!(replayed.result_hash, res_2.result_hash);
    assert_eq!(replayed.content.fills, res_2.content.fills);

    // 2. Perturbation: exit fill 102 -> +1 gain.
    let snap_1 = btc_snapshot(102.0);
    let man_1 = btc_manifest(&snap_1, &version);
    let res_1 = execute(&man_1, &version, &snap_1, 1_767_225_900_000).expect("execute +1");
    assert_eq!(res_1.content.fills.len(), 2);
    assert_eq!(res_1.content.fills[1]["priceMicros"], 102 * UNIT);
    assert_eq!(res_1.content.accounting["realizedPnlMicros"], UNIT);
    assert_eq!(res_1.content.accounting["endingCashMicros"], 1_001 * UNIT);
}

#[test]
fn simbroker_duplicate_idempotency_and_partial_fills() {
    let mut broker = SimBroker::new(2);
    let plan = json!({
        "mode": "paper",
        "symbol": "BTC/USD",
        "side": "buy",
        "quantity": 1.0,
    });
    let first = broker
        .create_order(plan.clone(), Some("idem-btc-001"))
        .expect("first submission");
    let duplicate = broker
        .create_order(plan, Some("idem-btc-001"))
        .expect("duplicate submission must be idempotent");
    assert_eq!(first["order_id"], duplicate["order_id"]);
    assert_eq!(broker.health()["orders"], 1);

    let order_id = first["order_id"].as_str().unwrap();
    let events = broker.get_order_events(order_id);
    let list = events["body"].as_array().unwrap();
    assert_eq!(list.len(), 3); // accepted + partially_filled + filled
    assert_eq!(list[0]["status"], "accepted");
    assert_eq!(list[1]["status"], "partially_filled");
    assert_eq!(list[1]["filled_qty"], "0.5");
    assert_eq!(list[2]["status"], "filled");
    assert_eq!(list[2]["filled_qty"], "1");
}

#[test]
fn local_service_policy_denial_and_durable_recovery_across_restart() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("btc-ref-recovery.db");
    let db_str = db_path.to_string_lossy().to_string();

    // First service instance: persist a strategy and verify live execution policy denies unapproved live activation.
    {
        let service = TradeAssemblyService::test_local(&db_str);
        let created = service.handle_http(
            "POST",
            "/product/strategies/create",
            json!({
                "name": "Durable BTC Ref",
                "idempotencyKey": "btc-ref-create"
            }),
        );
        assert_eq!(created.status, 201, "{:#}", created.body);

        // Policy denial: unapproved live execution submission must fail closed (403 finance_authority_denied).
        let denied = service.handle_http(
            "POST",
            "/product/run-center/run-once",
            json!({
                "activationId": "activation-btc-live",
                "strategyId": created.body["id"],
                "strategyVersionId": created.body["latestVersionId"],
                "symbol": "BTC/USD",
                "submitOrders": true,
                "accountMode": "live",
                "idempotencyKey": "btc-ref-live-deny",
                "authorityContext": {"actor": "local-user", "surface": "http", "accountMode": "live"}
            }),
        );
        assert_eq!(
            denied.status, 403,
            "live submission must fail closed: {:#}",
            denied.body
        );
        assert_eq!(denied.body["error"]["code"], "finance_authority_denied");
    }

    // Second service instance (simulating restart): durable SQLite recovers persisted strategy state.
    {
        let service = TradeAssemblyService::test_local(&db_str);
        let listed = service.handle_http("GET", "/strategies", json!({}));
        assert_eq!(listed.status, 200, "{:#}", listed.body);
        let strategies = listed.body.as_array().expect("strategies array");
        assert!(
            strategies.iter().any(|s| s["name"] == "Durable BTC Ref"),
            "persisted strategy must survive restart: {strategies:?}"
        );
    }
}
