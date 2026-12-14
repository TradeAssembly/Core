use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::Arc;
use tempfile::NamedTempFile;
use tradeassembly_runtime::backtest_contracts::*;
use tradeassembly_runtime::historical_data::*;
use tradeassembly_runtime::ports::{
    AuthorityContext, ClockPort, IdempotencyKey, PortDescriptor, PortKind, SideEffectContext,
    VersionedPort,
};
use tradeassembly_runtime::service::{backtest_lifecycle, TradeAssemblyService};

fn config(snapshot: &DatasetSnapshot, spec_hash: &str) -> BacktestConfiguration {
    BacktestConfiguration {
        typed_evaluation: None,
        schema: BACKTEST_CONFIGURATION_SCHEMA.to_string(),
        strategy: StrategyVersionBinding {
            strategy_id: "strategy-1".to_string(),
            strategy_version_id: "version-1".to_string(),
            strategy_spec_hash: spec_hash.to_string(),
        },
        dataset: DatasetBinding {
            dataset_id: snapshot.dataset_id.clone(),
            snapshot_ref: snapshot.snapshot_ref.clone(),
            content_hash: snapshot.content_hash.clone(),
            schema: DATASET_SNAPSHOT_SCHEMA.to_string(),
            source_plugin_ref: "tradeassembly.local-data".to_string(),
            source_plugin_instance_ref: "local-data".to_string(),
            source_operation_id: "marketdata.bars.read_v1".to_string(),
            source_manifest_fingerprint: "sha256:plugin".to_string(),
            source_class: "test".to_string(),
            capability_graph_revision_id: "graph-1".to_string(),
            capability_graph_fingerprint: "sha256:graph".to_string(),
            instruments: vec!["BTC/USD".to_string()],
            selected_time_slice: DatasetTimeSlice {
                start: "2026-01-01T00:00:00Z".to_string(),
                end: "2026-01-03T00:00:00Z".to_string(),
            },
            granularity: "1h".to_string(),
            calendar: "CRYPTO_24X7".to_string(),
            timezone: "UTC".to_string(),
            corporate_action_policy: snapshot
                .content
                .normalization_policy
                .price_adjustment
                .clone(),
            benchmark: None,
        },
        capability_graph: CapabilityGraphBinding {
            revision_id: String::new(),
            graph_fingerprint: String::new(),
        },
        capital: CapitalConfiguration {
            starting_cash_micros: 1_000_000,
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
            fixed_fee_micros: 0,
            per_unit_fee_micros: 0,
            notional_fee_bps: 0,
            spread_bps: 0,
            slippage_bps: 0,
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
            maximum_position_notional_micros: 1_000_000,
            maximum_order_quantity_micros: 1_000_000,
            maximum_loss_micros: 1_000_000,
            maximum_open_positions: 1,
        },
        end_of_data: EndOfDataPolicy::MarkToMarket,
        evaluator_version: "kernel-1".to_string(),
        compiler_version: "compiler-1".to_string(),
        plugin_fingerprints: BTreeMap::new(),
        variable_overrides: BTreeMap::new(),
    }
}

fn snapshot() -> DatasetSnapshot {
    DatasetSnapshot::build(
        DatasetSnapshotContent {
            schema: DATASET_SNAPSHOT_SCHEMA.to_string(),
            strategy_id: "strategy-1".to_string(),
            strategy_version_id: Some("version-1".to_string()),
            source: DatasetSourceManifest {
                source_class: DatasetSourceClass::Test,
                plugin_instance_ref: "local-data".to_string(),
                plugin_ref: "tradeassembly.local-data".to_string(),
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
            granularity: "1h".to_string(),
            time_slice: DatasetTimeSlice {
                start: "2026-01-01T00:00:00Z".to_string(),
                end: "2026-01-03T00:00:00Z".to_string(),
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
                corporate_action_gaps: QualityDisposition::Allow,
                missing_derivative_fields: QualityDisposition::Allow,
            },
            quality_findings: vec![],
            observations: vec![HistoricalObservation {
                instrument_id: "BTC/USD".to_string(),
                timestamp: "2026-01-01T00:00:00Z".to_string(),
                data: HistoricalObservationData::Bar(BarObservation {
                    open: 1.0,
                    high: 1.0,
                    low: 1.0,
                    close: 1.0,
                    volume: 1.0,
                    vwap: None,
                    session: None,
                }),
            }],
        },
        1,
    )
    .expect("snapshot")
}

fn prepare(service: &TradeAssemblyService, key: &str) -> Value {
    let mut spec: Value = serde_json::from_slice(
        &fs::read(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../examples/strategy-spec/v3/valid/static-equity.json"),
        )
        .expect("strategy fixture"),
    )
    .expect("strategy JSON");
    spec["stages"]["evaluate"]["substeps"][0]["config"] = json!({
        "tradeassembly.expression": "bar.close > 0",
        "tradeassembly.quantity": 1_000_000
    });
    prepare_with_spec(service, key, spec)
}

fn prepare_with_spec(service: &TradeAssemblyService, key: &str, spec: Value) -> Value {
    let snapshot = snapshot();
    let spec_hash = canonical_hash(&spec, "strategy hash").expect("strategy hash");
    service
        .runtime()
        .dataset_snapshots
        .put(&snapshot, &context(key))
        .expect("snapshot stored");
    service.runtime().storage.put_json("strategy_versions", "strategy-1:1", json!({"id":"version-1","strategyId":"strategy-1","specHash":spec_hash,"spec":spec,"published":true}), &context(key)).expect("version stored");
    json!({"idempotencyKey":key,"client":"test","purpose":"research","configuration":config(&snapshot, &spec_hash)})
}

fn context(key: &str) -> SideEffectContext {
    SideEffectContext::new(
        AuthorityContext::local_cli(),
        IdempotencyKey::new(key).expect("key"),
    )
}
fn service_path() -> (NamedTempFile, String) {
    let file = NamedTempFile::new().expect("db");
    let path = file.path().to_string_lossy().to_string();
    (file, path)
}
fn result(manifest: &BacktestRunManifest) -> BacktestResult {
    result_at(manifest, 2)
}

fn result_at(manifest: &BacktestRunManifest, created_at_ms: i64) -> BacktestResult {
    BacktestResult::build(
        BacktestResultContent {
            typed_evaluation: None,
            schema: BACKTEST_RESULT_SCHEMA.to_string(),
            run_id: manifest.content.run_id.clone(),
            manifest_hash: manifest.manifest_hash.clone(),
            evaluator_version: manifest.content.configuration.evaluator_version.clone(),
            compiler_version: manifest.content.configuration.compiler_version.clone(),
            decisions: vec![],
            orders: vec![],
            fills: vec![],
            positions: vec![],
            ledger: vec![],
            accounting: json!({
                "fills": [],
                "ledger": [],
                "positions": {},
                "endingCashMicros": 1_000_000,
                "marketValueMicros": 0,
                "endingEquityMicros": 1_000_000,
                "realizedPnlMicros": 0,
                "unrealizedPnlMicros": 0,
                "incomeMicros": 0,
                "costsMicros": 0,
                "reconciliationResidualMicros": 0
            }),
            diagnostics: vec![],
        },
        created_at_ms,
    )
    .expect("real result")
}

struct TestClock {
    now_ms: AtomicI64,
}

impl TestClock {
    fn new(now_ms: i64) -> Self {
        Self {
            now_ms: AtomicI64::new(now_ms),
        }
    }

    fn advance(&self, delta_ms: i64) {
        self.now_ms.fetch_add(delta_ms, Ordering::SeqCst);
    }
}

impl VersionedPort for TestClock {
    fn descriptors(&self) -> Vec<PortDescriptor> {
        vec![PortDescriptor::new(PortKind::Clock, "test.clock")]
    }
}

impl ClockPort for TestClock {
    fn now_ms(&self) -> i64 {
        self.now_ms.load(Ordering::SeqCst)
    }
}

fn service_with_clock(path: &str, now_ms: i64) -> (TradeAssemblyService, Arc<TestClock>) {
    let base = TradeAssemblyService::test_local(path);
    let runtime = base.runtime();
    let mut runtime = (*runtime).clone();
    let clock = Arc::new(TestClock::new(now_ms));
    runtime.clock = clock.clone();
    (TradeAssemblyService::from_runtime(path, runtime), clock)
}

fn epoch_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64
}

#[test]
fn process_death_while_backtest_running_reclaims_without_duplicate_result() {
    if std::env::var("TRADEASSEMBLY_BACKTEST_CRASH_CHILD").is_ok() {
        let db = std::env::var("TRADEASSEMBLY_BACKTEST_CRASH_DB").unwrap();
        let ready = std::env::var("TRADEASSEMBLY_BACKTEST_CRASH_READY").unwrap();
        let handoff = std::env::var("TRADEASSEMBLY_BACKTEST_CRASH_HANDOFF").unwrap();
        let service = TradeAssemblyService::test_local_with_handoff(&db, handoff).unwrap();
        let _ = backtest_lifecycle::process_with(&service, "crash-worker", &|_, _| {
            fs::write(&ready, b"running").unwrap();
            loop {
                std::thread::park();
            }
        });
        return;
    }
    let (_file, path) = service_path();
    let service = TradeAssemblyService::test_local(&path);
    let created = backtest_lifecycle::create(&service, prepare(&service, "process-death-1"));
    let run_id = created.body["runId"].as_str().unwrap().to_string();
    let handoff = TradeAssemblyService::test_local_handoff(&path).unwrap();
    drop(service);
    let ready = path.clone() + ".running";
    let _ = fs::remove_file(&ready);
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "backtest_lifecycle::process_death_while_backtest_running_reclaims_without_duplicate_result",
            "--nocapture",
        ])
        .env("TRADEASSEMBLY_BACKTEST_CRASH_CHILD", "1")
        .env("TRADEASSEMBLY_BACKTEST_CRASH_DB", &path)
        .env("TRADEASSEMBLY_BACKTEST_CRASH_HANDOFF", handoff)
        .env("TRADEASSEMBLY_BACKTEST_CRASH_READY", &ready)
        .spawn()
        .unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while !Path::new(&ready).exists() {
        assert!(
            child.try_wait().unwrap().is_none(),
            "child exited before Running"
        );
        if std::time::Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("child did not reach Running");
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let running = TradeAssemblyService::test_local(&path)
        .runtime()
        .backtests
        .get_run(&run_id)
        .unwrap()
        .unwrap();
    assert_eq!(
        running.state,
        tradeassembly_runtime::domain::BacktestRunState::Running
    );
    assert!(running.result.is_none());
    child.kill().unwrap();
    let _ = child.wait();
    let restarted = service_with_clock(&path, epoch_ms() + 31_000).0;
    let completed =
        backtest_lifecycle::process_with(&restarted, "restart-worker", &|manifest, _| {
            Ok(Some(result(manifest)))
        });
    assert_eq!(completed.status, 200, "{:#}", completed.body);
    let run = restarted
        .runtime()
        .backtests
        .get_run(&run_id)
        .unwrap()
        .unwrap();
    assert_eq!(
        run.state,
        tradeassembly_runtime::domain::BacktestRunState::Completed
    );
    assert!(run.result.is_some());
    assert_eq!(restarted.runtime().backtests.list_runs().unwrap().len(), 1);
    assert_eq!(
        restarted
            .runtime()
            .backtests
            .get_result(&run_id)
            .unwrap()
            .unwrap()
            .content
            .run_id,
        run_id
    );
    let repeated = backtest_lifecycle::process_with(&restarted, "restart-worker-again", &|_, _| {
        panic!("completed backtest executed twice")
    });
    assert_eq!(repeated.status, 202, "{:#}", repeated.body);
    assert_eq!(restarted.runtime().backtests.list_runs().unwrap().len(), 1);
    let _ = fs::remove_file(&ready);
    let _ = fs::remove_file(path + ".handoff");
}

#[test]
fn create_is_fsm_driven_and_idempotency_is_request_equivalent() {
    let (_file, path) = service_path();
    let service = TradeAssemblyService::test_local(&path);
    let body = prepare(&service, "create-1");
    let created = backtest_lifecycle::create(&service, body.clone());
    assert_eq!(created.status, 202, "{:#}", created.body);
    assert_eq!(created.body["status"], "queued");
    assert_eq!(created.body["sequence"], 2);
    let duplicate = backtest_lifecycle::create(&service, body.clone());
    assert_eq!(duplicate.status, 201);
    assert_eq!(duplicate.body["runId"], created.body["runId"]);
    let mut conflict = body;
    conflict["configuration"]["costs"]["slippageBps"] = json!(1);
    assert_eq!(backtest_lifecycle::create(&service, conflict).status, 409);
}

#[test]
fn legacy_research_front_door_is_an_exact_durable_backtest_alias() {
    let (_alias_file, alias_path) = service_path();
    let (_canonical_file, canonical_path) = service_path();
    let alias_service = TradeAssemblyService::test_local(&alias_path);
    let canonical_service = TradeAssemblyService::test_local(&canonical_path);
    let alias = alias_service.handle_http(
        "POST",
        "/product/strategies/research-runs/create",
        prepare(&alias_service, "alias-1"),
    );
    let canonical =
        canonical_service.handle_http("POST", "/backtests", prepare(&canonical_service, "alias-1"));
    assert_eq!(alias.status, canonical.status);
    for key in ["runId", "manifestHash", "status", "sequence"] {
        assert_eq!(alias.body[key], canonical.body[key], "alias field {key}");
    }
    assert_eq!(alias.body["status"], "queued");
}

#[test]
fn restart_redelivery_failure_retry_and_real_result_completion() {
    let (_file, path) = service_path();
    let service = TradeAssemblyService::test_local(&path);
    let created = backtest_lifecycle::create(&service, prepare(&service, "retry-1"));
    let run_id = created.body["runId"]
        .as_str()
        .unwrap_or_else(|| panic!("run: {:#}", created.body))
        .to_string();
    drop(service);
    let restarted = TradeAssemblyService::test_local(&path);
    let failed = backtest_lifecycle::process_with(&restarted, "worker-a", &|_, _| {
        Err("backtest_data_insufficient".to_string())
    });
    assert_eq!(failed.body["status"], "failed");
    let retried = backtest_lifecycle::retry(
        &restarted,
        &run_id,
        json!({"idempotencyKey":"retry-command"}),
    );
    assert_eq!(retried.status, 202);
    assert_eq!(retried.body["status"], "queued");
    assert_eq!(retried.body["failureCode"], Value::Null);
    let completed = backtest_lifecycle::process_with(&restarted, "worker-b", &|manifest, _| {
        Ok(Some(result(manifest)))
    });
    assert_eq!(completed.body["status"], "completed");
    let stored = restarted
        .runtime()
        .backtests
        .get_run(&run_id)
        .expect("run read")
        .expect("run");
    assert!(stored.result.is_some());
    assert_eq!(stored.failure_code, None);
    assert_eq!(stored.events.len(), 7);
    assert_eq!(
        restarted
            .runtime()
            .backtests
            .list_events(&run_id)
            .expect("events"),
        stored.events
    );
}

#[test]
fn completed_report_accepts_an_immutable_dataset_from_an_earlier_strategy_version() {
    let (_file, path) = service_path();
    let service = TradeAssemblyService::test_local(&path)
        .with_studio_base_url("http://127.0.0.1:3002/")
        .expect("studio origin");
    let mut request = prepare(&service, "dataset-reuse-report");
    let spec = request["configuration"]["strategy"]["strategySpecHash"]
        .as_str()
        .expect("strategy spec hash")
        .to_string();
    let mut version_spec: Value = serde_json::from_slice(
        &fs::read(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../examples/strategy-spec/v3/valid/static-equity.json"),
        )
        .expect("strategy fixture"),
    )
    .expect("strategy JSON");
    version_spec["stages"]["evaluate"]["substeps"][0]["config"] = json!({
        "tradeassembly.expression": "bar.close > 0",
        "tradeassembly.quantity": 1_000_000
    });
    service
        .runtime()
        .storage
        .put_json(
            "strategy_versions",
            "strategy-1:2",
            json!({
                "id": "version-2",
                "strategyId": "strategy-1",
                "specHash": spec,
                "spec": version_spec,
                "published": true,
            }),
            &context("dataset-reuse-version"),
        )
        .expect("newer version stored");
    request["configuration"]["strategy"]["strategyVersionId"] = json!("version-2");

    let expected_spec_hash = request["configuration"]["strategy"]["strategySpecHash"].clone();
    let created = backtest_lifecycle::create(&service, request);
    assert_eq!(created.status, 202, "{:#}", created.body);
    let completed = backtest_lifecycle::process(&service, "worker-a");
    assert_eq!(completed.status, 200, "{:#}", completed.body);
    assert_eq!(completed.body["status"], "completed", "{}", completed.body);
    assert_eq!(
        completed.body["report"]["run"]["strategyVersionId"],
        "version-2"
    );
    assert_eq!(
        completed.body["report"]["provenance"]["strategyVersionId"],
        "version-2"
    );
    assert_eq!(
        completed.body["report"]["provenance"]["strategySpecHash"],
        expected_spec_hash
    );
    assert_eq!(
        completed.body["report"]["provenance"]["sourceClass"],
        "test"
    );
    assert_eq!(
        completed.body["report"]["provenance"]["sourcePluginInstanceRef"],
        "local-data"
    );
    assert_eq!(
        completed.body["report"]["provenance"]["sourceOperationId"],
        "marketdata.bars.read_v1"
    );
    assert_eq!(completed.body["report"]["provenance"]["granularity"], "1h");
    assert_eq!(
        completed.body["report"]["provenance"]["strategyExecutionSummary"]["status"],
        "verified"
    );
    let run_id = created.body["runId"].as_str().expect("created run ID");
    let read = backtest_lifecycle::get(&service, run_id);
    assert_eq!(read.status, 200, "{}", read.body);
    let navigation = read.body["navigation"].clone();
    assert_eq!(
        navigation["href"],
        format!(
            "http://127.0.0.1:3002/app/strategies/strategy-1/research?view=backtest&runId={run_id}"
        )
    );
    assert_eq!(
        backtest_lifecycle::report(&service, run_id).body["navigation"],
        navigation
    );
    assert_eq!(
        backtest_lifecycle::export(&service, run_id, "reportJson").body["navigation"],
        navigation
    );
    let replayed = backtest_lifecycle::replay(&service, run_id);
    assert_eq!(replayed.status, 200, "{}", replayed.body);
    assert_eq!(replayed.body["navigation"], navigation);
}

#[test]
fn cancellation_wins_over_a_late_worker_result() {
    let (_file, path) = service_path();
    let service = TradeAssemblyService::test_local(&path);
    let created = backtest_lifecycle::create(&service, prepare(&service, "cancel-1"));
    let run_id = created.body["runId"]
        .as_str()
        .unwrap_or_else(|| panic!("run: {:#}", created.body))
        .to_string();
    let outcome = backtest_lifecycle::process_with(&service, "worker-c", &|manifest, _| {
        let canceled = backtest_lifecycle::cancel(
            &service,
            &manifest.content.run_id,
            json!({"idempotencyKey":"cancel-command"}),
        );
        assert_eq!(canceled.body["status"], "canceled");
        Ok(Some(result(manifest)))
    });
    assert_eq!(outcome.status, 409);
    assert_eq!(outcome.body["detail"], "backtest_worker_lease_lost");
    assert_eq!(
        backtest_lifecycle::get(&service, &run_id).body["status"],
        "canceled"
    );
    let stored = service
        .runtime()
        .backtests
        .get_run(&run_id)
        .expect("run read")
        .expect("run");
    assert!(stored.result.is_none());
    assert!(service
        .runtime()
        .backtests
        .get_result(&run_id)
        .expect("result read")
        .is_none());
}

#[test]
fn unsupported_strategy_semantics_are_rejected_before_manifest_or_queue_creation() {
    let (_file, path) = service_path();
    let service = TradeAssemblyService::test_local(&path);
    prepare(&service, "unsupported-1");
    let version = service
        .runtime()
        .storage
        .get_json("strategy_versions", "strategy-1:1")
        .expect("version read")
        .expect("version");
    let mut spec = version["spec"].clone();
    spec["stages"]["order_strategy"]["policy"]["allowed_order_types"] = json!(["limit"]);
    let body = prepare_with_spec(&service, "unsupported-1", spec);

    let response = backtest_lifecycle::create(&service, body);

    assert_eq!(response.status, 400, "{:#}", response.body);
    assert_eq!(
        response.body["detail"],
        "backtest_strategy_semantics_unsupported"
    );
    assert!(service
        .runtime()
        .backtests
        .list_runs()
        .expect("runs")
        .is_empty());
    assert!(service
        .runtime()
        .storage
        .list_json("backtest_manifests_v1")
        .expect("manifests")
        .is_empty());
}

#[test]
fn conditional_order_semantics_are_rejected_before_manifest_or_queue_creation() {
    let (_file, path) = service_path();
    let service = TradeAssemblyService::test_local(&path);
    prepare(&service, "unsupported-conditional-1");
    let version = service
        .runtime()
        .storage
        .get_json("strategy_versions", "strategy-1:1")
        .expect("version read")
        .expect("version");
    let mut spec = version["spec"].clone();
    spec["stages"]["order_strategy"]["policy"]["conditional_orders_allowed"] = json!(true);
    let body = prepare_with_spec(&service, "unsupported-conditional-1", spec);

    let response = backtest_lifecycle::create(&service, body);

    assert_eq!(response.status, 400, "{:#}", response.body);
    assert_eq!(
        response.body["detail"],
        "backtest_strategy_semantics_unsupported"
    );
    assert!(service
        .runtime()
        .backtests
        .list_runs()
        .expect("runs")
        .is_empty());
    assert!(service
        .runtime()
        .storage
        .list_json("backtest_manifests_v1")
        .expect("manifests")
        .is_empty());
}

#[test]
fn a_redelivered_higher_fence_prevents_the_stale_worker_from_committing() {
    let (_file, path) = service_path();
    let (service, clock) = service_with_clock(&path, 1_000);
    let created = backtest_lifecycle::create(&service, prepare(&service, "fence-1"));
    let run_id = created.body["runId"].as_str().expect("run id").to_string();

    let stale = backtest_lifecycle::process_with(&service, "worker-a", &|manifest, _| {
        clock.advance(30_001);
        let current = backtest_lifecycle::process_with(&service, "worker-b", &|manifest, _| {
            Ok(Some(result_at(manifest, 2)))
        });
        assert_eq!(current.status, 200, "{:#}", current.body);
        Ok(Some(result_at(manifest, 3)))
    });

    assert_eq!(stale.status, 409, "{:#}", stale.body);
    assert_eq!(stale.body["detail"], "backtest_worker_lease_lost");
    let run = service
        .runtime()
        .backtests
        .get_run(&run_id)
        .expect("run read")
        .expect("run");
    assert_eq!(
        run.state,
        tradeassembly_runtime::domain::BacktestRunState::Completed
    );
    assert_eq!(run.result.expect("result").created_at_ms, 2);
    let attempt = service
        .runtime()
        .backtests
        .get_attempt(&run.current_attempt_id)
        .expect("attempt read")
        .expect("attempt");
    assert_eq!(attempt.fencing_token, 2);
}

#[test]
fn immutable_result_write_conflict_cannot_mark_the_run_completed() {
    let (_file, path) = service_path();
    let service = TradeAssemblyService::test_local(&path);
    let created = backtest_lifecycle::create(&service, prepare(&service, "result-conflict-1"));
    let run_id = created.body["runId"].as_str().expect("run id").to_string();
    service
        .runtime()
        .storage
        .put_json(
            "backtest_results_v1",
            &run_id,
            json!({"conflicting": true}),
            &context("poison-result"),
        )
        .expect("conflicting result stored");

    let response = backtest_lifecycle::process_with(&service, "worker-a", &|manifest, _| {
        Ok(Some(result(manifest)))
    });

    assert_eq!(response.status, 409, "{:#}", response.body);
    assert_eq!(response.body["detail"], "backtest_result_write_conflict");
    let run = service
        .runtime()
        .backtests
        .get_run(&run_id)
        .expect("run read")
        .expect("run");
    assert_eq!(
        run.state,
        tradeassembly_runtime::domain::BacktestRunState::Failed
    );
    assert!(run.result.is_none());
    assert_eq!(
        run.failure_code.as_deref(),
        Some("backtest_result_write_conflict")
    );
}

#[test]
fn tampered_embedded_result_is_rejected_on_run_reads() {
    let (_file, path) = service_path();
    let service = TradeAssemblyService::test_local(&path);
    let created = backtest_lifecycle::create(&service, prepare(&service, "tamper-run-1"));
    let run_id = created.body["runId"].as_str().expect("run id").to_string();
    let completed = backtest_lifecycle::process_with(&service, "worker-a", &|manifest, _| {
        Ok(Some(result(manifest)))
    });
    assert_eq!(completed.status, 200, "{:#}", completed.body);
    let mut stored = service
        .runtime()
        .storage
        .get_json("backtest_runs_v2", &run_id)
        .expect("raw run read")
        .expect("raw run");
    stored["result"]["content"]["accounting"]["startingCashMicros"] = json!(999);
    service
        .runtime()
        .storage
        .put_json("backtest_runs_v2", &run_id, stored, &context("tamper-run"))
        .expect("tampered run stored");

    assert_eq!(
        service.runtime().backtests.get_run(&run_id),
        Err("backtest_result_integrity_failed".to_string())
    );
    let response = backtest_lifecycle::get(&service, &run_id);
    assert_eq!(response.status, 500, "{:#}", response.body);
}

#[test]
fn expired_executor_without_result_does_not_retry_or_release_a_newer_fence() {
    let (_file, path) = service_path();
    let (service, clock) = service_with_clock(&path, 1_000);
    let created = backtest_lifecycle::create(&service, prepare(&service, "late-defer"));
    let run_id = created.body["runId"].as_str().unwrap().to_string();
    let late = backtest_lifecycle::process_with(&service, "worker-old", &|_, _| {
        clock.advance(30_001);
        let current = service
            .runtime()
            .queue
            .claim_partition(
                "backtest_runs_v1",
                &run_id,
                "worker-new",
                clock.now_ms(),
                30_000,
            )
            .unwrap();
        assert_eq!(current.len(), 1);
        // The current delivery remains leased after the late old executor exits.
        assert_eq!(current[0].fencing_token, 2);
        Ok(None)
    });
    assert_eq!(late.status, 409, "{}", late.body);
    assert_eq!(late.body["detail"], "backtest_worker_lease_lost");
    assert!(service
        .runtime()
        .queue
        .claim_partition(
            "backtest_runs_v1",
            &run_id,
            "worker-third",
            clock.now_ms(),
            30_000,
        )
        .unwrap()
        .is_empty());
    clock.advance(30_001);
    let new_delivery = service
        .runtime()
        .queue
        .claim_partition(
            "backtest_runs_v1",
            &run_id,
            "worker-restart",
            clock.now_ms(),
            30_000,
        )
        .unwrap()
        .into_iter()
        .next();
    assert_eq!(new_delivery.unwrap().fencing_token, 3);
    assert!(service
        .runtime()
        .backtests
        .get_result(&run_id)
        .unwrap()
        .is_none());
}

fn batch_request(service: &TradeAssemblyService, key: &str) -> Value {
    let first = prepare(service, &format!("{key}-fixture"));
    let mut version = service
        .runtime()
        .storage
        .get_json("strategy_versions", "strategy-1:1")
        .unwrap()
        .unwrap();
    version["id"] = json!("version-2");
    version["spec"]["stages"]["evaluate"]["substeps"][0]["config"]["tradeassembly.expression"] =
        json!("bar.close > 100000000");
    version["specHash"] = json!(canonical_hash(&version["spec"], "hash").unwrap());
    service
        .runtime()
        .storage
        .put_json(
            "strategy_versions",
            "strategy-1:2",
            version.clone(),
            &context(&format!("{key}-version")),
        )
        .unwrap();
    let mut second = first.clone();
    second["configuration"]["strategy"]["strategyVersionId"] = json!("version-2");
    second["configuration"]["strategy"]["strategySpecHash"] = version["specHash"].clone();
    json!({"requests":[first,second],"idempotencyKey":key})
}

#[test]
fn variant_batch_reuses_children_and_recovers_after_restart() {
    let (_file, path) = service_path();
    let service = TradeAssemblyService::test_local(&path);
    let request = batch_request(&service, "variant-batch-restart");
    let created = service.handle_http("POST", "/backtest-batches", request.clone());
    assert_eq!(created.status, 200, "{}", created.body);
    assert_eq!(created.body["state"], "queued");
    assert!(service.runtime().backtests.list_runs().unwrap().is_empty());
    let id = created.body["batchId"].as_str().unwrap();
    let advance = format!("/backtest-batches/{id}/process");
    let first = service.handle_http("POST", &advance, json!({}));
    assert_eq!(first.status, 200, "{}", first.body);
    assert_eq!(service.runtime().backtests.list_runs().unwrap().len(), 1);
    let restored = TradeAssemblyService::test_local(&path);
    let duplicate = restored.handle_http("POST", "/backtest-batches", request.clone());
    assert_eq!(duplicate.status, 200, "{}", duplicate.body);
    assert_eq!(duplicate.body["batchId"], created.body["batchId"]);
    let mut state = duplicate;
    for _ in 0..6 {
        state = restored.handle_http("POST", &advance, json!({}));
        assert_eq!(state.status, 200, "{}", state.body);
        if state.body["state"] == "completed" {
            break;
        }
    }
    assert_eq!(state.body["state"], "completed", "{}", state.body);
    assert_eq!(restored.runtime().backtests.list_runs().unwrap().len(), 2);
    let repeated = restored.handle_http("POST", &advance, json!({}));
    assert_eq!(repeated.body, state.body);
    assert_eq!(restored.runtime().backtests.list_runs().unwrap().len(), 2);
    let listed = restored.handle_http(
        "GET",
        "/backtest-batches",
        json!({"strategyId":"strategy-1"}),
    );
    assert_eq!(listed.body["batches"].as_array().unwrap().len(), 1);
    // Same idempotency key cannot silently replace the reviewed configuration.
    let mut changed = request;
    for case in changed["requests"].as_array_mut().unwrap() {
        case["configuration"]["costs"]["slippageBps"] = json!(1);
    }
    assert_eq!(
        restored
            .handle_http("POST", "/backtest-batches", changed)
            .status,
        409
    );
}

#[test]
fn variant_batch_refuses_confounded_or_duplicate_variants_before_child_admission() {
    let (_file, path) = service_path();
    let service = TradeAssemblyService::test_local(&path);
    let request = batch_request(&service, "variant-batch-invalid");
    let implicit = service.handle_http(
        "POST",
        "/backtest-batches",
        json!({
            "idempotencyKey":"implicit-batch-version",
            "requests":[{"strategyId":"strategy-1","datasetId":"dataset-1"}, request["requests"][1]]
        }),
    );
    assert_eq!(
        implicit.body["error"]["code"], "backtest_batch_version_required",
        "{}",
        implicit.body
    );

    for field in [
        "evaluationEpoch",
        "evaluation_epoch",
        "authorityContext",
        "authority_context",
    ] {
        let mut overridden = request.clone();
        overridden["idempotencyKey"] = json!(format!("invalid-override-{field}"));
        overridden["requests"][0][field] = json!("request-only-context");
        let denied = service.handle_http("POST", "/backtest-batches", overridden);
        assert_eq!(
            denied.body["error"]["code"],
            "backtest_batch_context_override_unsupported"
        );
    }
    let mut changed = request.clone();
    changed["idempotencyKey"] = json!("invalid-confounded-batch");
    changed["requests"][1]["configuration"]["costs"]["slippageBps"] = json!(1);
    let denied = service.handle_http("POST", "/backtest-batches", changed);
    assert_eq!(
        denied.body["error"]["code"], "backtest_batch_inputs_differ",
        "{}",
        denied.body
    );
    let mut duplicate = request;
    duplicate["idempotencyKey"] = json!("invalid-duplicate-batch");
    duplicate["requests"][1] = duplicate["requests"][0].clone();
    let denied = service.handle_http("POST", "/backtest-batches", duplicate);
    assert_eq!(
        denied.body["error"]["code"], "backtest_batch_duplicate_variant",
        "{}",
        denied.body
    );
    assert!(service.runtime().backtests.list_runs().unwrap().is_empty());
    assert!(service
        .runtime()
        .storage
        .list_json("backtest_batches_v1")
        .unwrap()
        .is_empty());
}

#[test]
fn variant_batch_keeps_owner_authority_on_create_read_and_process() {
    use tradeassembly_runtime::ports::{ObjectOwner, ObjectScope};
    let (_file, path) = service_path();
    let base = TradeAssemblyService::test_local(&path);
    let request = batch_request(&base, "variant-batch-owner");
    let owner = ObjectOwner {
        issuer: "https://batch.example".into(),
        subject: "alice".into(),
        tenant_ref: "personal:https://batch.example:alice".into(),
    };
    for (kind, id) in [
        ("strategy", "strategy-1"),
        (
            "dataset_snapshot",
            request["requests"][0]["configuration"]["dataset"]["datasetId"]
                .as_str()
                .unwrap(),
        ),
    ] {
        base.runtime()
            .object_authorization
            .bind(
                &ObjectScope {
                    object_type: kind.into(),
                    object_id: id.into(),
                    owner: owner.clone(),
                    parent_type: None,
                    parent_id: None,
                },
                &context(&format!("batch-owner-{kind}")),
            )
            .unwrap();
    }
    let alice = base.for_authenticated_invocation("https://batch.example", "alice", None, None);
    let bob = base.for_authenticated_invocation("https://batch.example", "bob", None, None);
    assert!(
        bob.handle_http("POST", "/backtest-batches", request.clone())
            .status
            >= 400
    );
    let created = alice.handle_http("POST", "/backtest-batches", request);
    assert_eq!(created.status, 200, "{}", created.body);
    let id = created.body["batchId"].as_str().unwrap();
    assert!(
        bob.handle_http("GET", &format!("/backtest-batches/{id}"), json!({}))
            .status
            >= 400
    );
    assert!(
        bob.handle_http(
            "POST",
            &format!("/backtest-batches/{id}/process"),
            json!({})
        )
        .status
            >= 400
    );
    let denied = bob.call_mcp_tool(
        "tradeassembly.backtest.batch.process",
        json!({"batch_id":id}),
    );
    assert_eq!(denied["isError"], true, "{denied}");
    let denied = bob.execute_graphql(json!({
        "operationName":"ProcessBacktestBatch", "query":"mutation ProcessBacktestBatch($batchId: String!) { processBacktestBatch(batchId: $batchId) }",
        "variables":{"batchId":id}
    }));
    assert!(denied.get("errors").is_some(), "{denied}");
    assert!(base.runtime().backtests.list_runs().unwrap().is_empty());
    let advanced = alice.handle_http(
        "POST",
        &format!("/backtest-batches/{id}/process"),
        json!({}),
    );
    assert_eq!(advanced.status, 200, "{}", advanced.body);
    let child = advanced.body["cases"][0]["run"]["runId"].as_str().unwrap();
    assert!(child.contains(":case:"));
    let read = alice.handle_http("GET", &format!("/backtests/{child}"), json!({}));
    assert_eq!(read.status, 200, "{}", read.body);
    assert_eq!(read.body["runId"], child);
    assert!(
        bob.handle_http("GET", &format!("/backtests/{child}"), json!({}))
            .status
            >= 400
    );
}

#[test]
fn variant_batch_graphql_and_mcp_share_the_durable_http_identity() {
    let (_file, path) = service_path();
    let service = TradeAssemblyService::test_local(&path);
    let request = batch_request(&service, "variant-batch-surfaces");
    let created = service.execute_graphql(json!({
        "operationName":"CreateBacktestBatch",
        "query":"mutation CreateBacktestBatch($request: JSON!) { createBacktestBatch(request: $request) }",
        "variables":{"request":request}
    }));
    assert!(created.get("errors").is_none(), "{created}");
    let id = created["data"]["createBacktestBatch"]["batchId"]
        .as_str()
        .unwrap();
    let duplicate = service.call_mcp_tool(
        "tradeassembly.backtest.batch.create",
        json!({
            "requests":request["requests"],"idempotency_key":request["idempotencyKey"]
        }),
    );
    assert_eq!(duplicate["isError"], false, "{duplicate}");
    assert_eq!(duplicate["structuredContent"]["batchId"], id);
    let advanced = service.call_mcp_tool(
        "tradeassembly.backtest.batch.process",
        json!({"batch_id":id}),
    );
    assert_eq!(advanced["isError"], false, "{advanced}");
    assert_eq!(service.runtime().backtests.list_runs().unwrap().len(), 1);
    let restored = TradeAssemblyService::test_local(&path);
    let read = restored.execute_graphql(json!({
        "operationName":"BacktestBatch", "query":"query BacktestBatch($batchId: String!) { backtestBatch(batchId: $batchId) }",
        "variables":{"batchId":id}
    }));
    assert!(read.get("errors").is_none(), "{read}");
    assert_eq!(
        read["data"]["backtestBatch"]["cases"],
        advanced["structuredContent"]["cases"]
    );
    let listed = restored.call_mcp_tool(
        "tradeassembly.backtest.batch.list",
        json!({"strategy_id":"strategy-1"}),
    );
    assert_eq!(listed["isError"], false, "{listed}");
    assert_eq!(listed["structuredContent"]["batches"][0]["batchId"], id);
}

#[test]
fn variant_batch_command_surfaces_keep_research_authority_and_advance_semantics() {
    use tradeassembly_runtime::control_plane::{graphql_envelope, http_envelope, mcp_envelope};
    let create = http_envelope(
        "http",
        "POST",
        "/backtest-batches",
        &json!({"idempotencyKey":"reviewed"}),
    )
    .unwrap();
    assert_eq!(create.command_name, "backtest.batch.create");
    assert_eq!(create.side_effect_class, "research");
    let graphql = graphql_envelope(&json!({"operationName":"CreateBacktestBatch", "query":"mutation CreateBacktestBatch { createBacktestBatch }", "variables":{"request":{"idempotencyKey":"reviewed"}}})).unwrap();
    let mcp = mcp_envelope(
        "tradeassembly.backtest.batch.create",
        &json!({"idempotency_key":"reviewed"}),
    )
    .unwrap();
    assert_eq!(graphql.command_name, create.command_name);
    assert_eq!(mcp.command_name, create.command_name);
    assert_eq!(graphql.side_effect_class, "research");
    assert_eq!(mcp.side_effect_class, "research");
    let first = http_envelope(
        "http",
        "POST",
        "/backtest-batches/batch/process",
        &json!({}),
    )
    .unwrap();
    let second = http_envelope(
        "http",
        "POST",
        "/backtest-batches/batch/process",
        &json!({}),
    )
    .unwrap();
    assert_eq!(first.command_name, "backtest.batch.process");
    assert_ne!(first.command_id, second.command_id);
    let explicit = json!({"idempotencyKey":"one-advance"});
    let first =
        http_envelope("http", "POST", "/backtest-batches/batch/process", &explicit).unwrap();
    let second =
        http_envelope("http", "POST", "/backtest-batches/batch/process", &explicit).unwrap();
    assert_eq!(first.command_id, second.command_id);
}

#[test]
fn host_research_admission_is_shared_by_http_and_mcp_and_preserves_admitted_work() {
    use std::sync::{atomic::AtomicU64, Barrier};
    use tradeassembly_runtime::ports::{
        ObjectOwner, ObjectScope, ResearchAdmissionKind, ResearchCapacityPort,
    };
    struct Limit(AtomicU64);
    impl ResearchCapacityPort for Limit {
        fn maximum_starts(
            &self,
            _: &ObjectOwner,
            _: ResearchAdmissionKind,
        ) -> Result<Option<u64>, String> {
            Ok(Some(self.0.load(Ordering::SeqCst)))
        }
    }
    let (_file, path) = service_path();
    let base = TradeAssemblyService::test_local(&path);
    let request = batch_request(&base, "admission-surfaces");
    let owner = ObjectOwner {
        issuer: "https://batch.example".into(),
        subject: "alice".into(),
        tenant_ref: "personal:https://batch.example:alice".into(),
    };
    for (kind, id) in [
        ("strategy", "strategy-1"),
        (
            "dataset_snapshot",
            request["requests"][0]["configuration"]["dataset"]["datasetId"]
                .as_str()
                .unwrap(),
        ),
    ] {
        base.runtime()
            .object_authorization
            .bind(
                &ObjectScope {
                    object_type: kind.into(),
                    object_id: id.into(),
                    owner: owner.clone(),
                    parent_type: None,
                    parent_id: None,
                },
                &context(&format!("admission-owner-{kind}")),
            )
            .unwrap();
    }
    let limit = Arc::new(Limit(AtomicU64::new(1)));
    let mut runtime = (*base.runtime()).clone();
    runtime.research_capacity = Some(limit.clone());
    let service = TradeAssemblyService::from_runtime(&path, runtime).for_authenticated_invocation(
        "https://batch.example",
        "alice",
        None,
        None,
    );
    let mut ids = Vec::new();
    for key in ["batch-one", "batch-two"] {
        let mut body = request.clone();
        body["idempotencyKey"] = json!(key);
        let created = service.handle_http("POST", "/backtest-batches", body);
        assert_eq!(created.status, 200, "{}", created.body);
        ids.push(created.body["batchId"].as_str().unwrap().to_string());
    }
    assert!(service
        .runtime()
        .storage
        .list_json("research_usage_v1")
        .unwrap()
        .is_empty());
    let barrier = Arc::new(Barrier::new(2));
    let handles: Vec<_> = ids
        .iter()
        .cloned()
        .enumerate()
        .map(|(index, id)| {
            let service = service.clone();
            let barrier = barrier.clone();
            std::thread::spawn(move || {
                barrier.wait();
                let admitted = if index == 0 {
                    service
                        .handle_http(
                            "POST",
                            &format!("/backtest-batches/{id}/process"),
                            json!({}),
                        )
                        .status
                        == 200
                } else {
                    service.call_mcp_tool(
                        "tradeassembly.backtest.batch.process",
                        json!({"batch_id":id}),
                    )["isError"]
                        == false
                };
                (id, admitted)
            })
        })
        .collect();
    let results: Vec<_> = handles
        .into_iter()
        .map(|handle| handle.join().unwrap())
        .collect();
    assert_eq!(
        results.iter().filter(|(_, admitted)| *admitted).count(),
        1,
        "{results:?}"
    );
    assert_eq!(service.runtime().backtests.list_runs().unwrap().len(), 1);
    limit.0.store(0, Ordering::SeqCst);
    let winner = &results.iter().find(|(_, admitted)| *admitted).unwrap().0;
    let resumed = service.execute_graphql(json!({
        "operationName":"ProcessBacktestBatch", "query":"mutation ProcessBacktestBatch { processBacktestBatch }",
        "variables":{"batchId":winner}
    }));
    assert!(resumed.get("errors").is_none(), "{resumed}");
    assert_eq!(
        service
            .runtime()
            .storage
            .list_json("research_usage_v1")
            .unwrap()[0]
            .1["starts"],
        1
    );
    let loser = &results.iter().find(|(_, admitted)| !*admitted).unwrap().0;
    let refused = service.call_mcp_tool(
        "tradeassembly.backtest.batch.process",
        json!({"batch_id":loser,"idempotency_key":"retry-after-upgrade"}),
    );
    assert_eq!(refused["isError"], true, "{refused}");
    assert_eq!(refused["structuredContent"]["error"]["retryable"], true);
    assert_eq!(service.runtime().backtests.list_runs().unwrap().len(), 1);
    limit.0.store(2, Ordering::SeqCst);
    let upgraded = service.call_mcp_tool(
        "tradeassembly.backtest.batch.process",
        json!({"batch_id":loser,"idempotency_key":"retry-after-upgrade"}),
    );
    assert_eq!(upgraded["isError"], false, "{upgraded}");
    assert_eq!(
        service
            .runtime()
            .storage
            .list_json("research_usage_v1")
            .unwrap()[0]
            .1["starts"],
        2
    );
}
